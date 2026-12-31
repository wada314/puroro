//! Bidirectional streaming loopback.
//!
//! Half completion is a matrix. Each scripted scenario sets `request_held`
//! on the step that observes the terminal `Streaming` item: `true` means the
//! client still holds the request sender.
//!
//! `None` used to be asserted only after that sender was dropped. Dropping it
//! also drops the send task's chunk-channel clone, so an OK response
//! half-close — which has to end `Streaming` while the clone is still alive —
//! never ran. An `Err` item does not need that close, so a request-stream
//! failure or a non-OK trailer did not catch the hang either.
//!
//! A concurrent unary Cancel while a bidi call is open is separate: it checks
//! that one stream does not freeze the connection.

use ::allocator_api2::alloc::Global;
use ::futures::channel::mpsc;
use ::futures::stream::StreamExt as _;
use ::puroro_rpc::codegen::{Service, invoke_bidi, invoke_unary, invoke_unimplemented};
use ::puroro_rpc::h2::{self, Channel};
use ::puroro_rpc::transport::{ByteChunkStream, ResponseWriter, decode_frames};
use ::puroro_rpc::{Code, Metadata, Request, Response, Server, Status, Streaming};
use ::puroro_sample_generated::Point;
use ::std::boxed::Box;
use ::std::net::SocketAddr;
use ::std::sync::Mutex;
use ::std::time::Duration;
use ::tokio::net::TcpListener;
use ::tokio::sync::oneshot;
use ::tokio::time::timeout;

const BIDI_PATH: &str = "/sample.PointEcho/Bidi";
const CANCEL_PATH: &str = "/sample.PointEcho/Cancel";
const ECHO_PATH: &str = "/sample.PointEcho/Echo";

const ECHO_HELLO: (i32, i32) = (1, 1);
const OK_HELLO: (i32, i32) = (7, 8);
const FAIL_HELLO: (i32, i32) = (4, 5);
const FAIL_MESSAGE: &str = "server failed after message";

const STEP_TIMEOUT: Duration = Duration::from_secs(2);

/// How the server finishes the response half, independent of the request
/// half unless the plan says otherwise.
#[derive(Clone, Copy)]
enum ResponsePlan {
    /// Hello, then one reply per request. The response ends when the request
    /// stream ends. A request `Err` is forwarded and ends the response.
    EchoUntilRequestEnds,
    /// Hello, then OK half-close. The request body is only drained.
    OkAfterHello,
    /// Hello, then a non-OK status. The request body is only drained.
    StatusAfterHello,
}

#[derive(Clone, Copy)]
enum ClientStep {
    Send(i32, i32),
    FailRequest(&'static str),
    HalfClose,
    ExpectPoint(i32, i32),
    /// `request_held` is checked against the client sender, not inferred.
    ExpectStatus {
        code: Code,
        message: &'static str,
        request_held: bool,
    },
    ExpectEnded {
        request_held: bool,
    },
}

struct Scenario<'a> {
    name: &'a str,
    plan: ResponsePlan,
    /// `call_bidi` drops `SendStream` after a request-side `Err`, which can
    /// reset the HTTP/2 stream. The client script is still required to finish.
    server_may_reset: bool,
    steps: &'a [ClientStep],
}

struct BidiService {
    plan: ResponsePlan,
    drained: Mutex<Option<oneshot::Sender<()>>>,
}

impl BidiService {
    fn echo() -> Self {
        Self {
            plan: ResponsePlan::EchoUntilRequestEnds,
            drained: Mutex::new(None),
        }
    }
}

impl Service<Global> for BidiService {
    fn handles_path(&self, path: &str) -> bool {
        matches!(path, ECHO_PATH | CANCEL_PATH | BIDI_PATH)
    }

    async fn call<'a>(
        &'a self,
        path: &'a str,
        request_alloc: Global,
        metadata: Metadata,
        chunks: ByteChunkStream,
        writer: Box<dyn ResponseWriter + 'a>,
    ) -> Result<(), Status>
    where
        Global: 'a,
    {
        match path {
            ECHO_PATH => {
                invoke_unary::<_, Point<_>, Point<_>, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| async move {
                        let alloc = request.alloc();
                        let inner = request.into_body();
                        let mut reply = Point::new_in(alloc);
                        *reply.x_mut() = inner.x() + 10;
                        *reply.y_mut() = inner.y() + 10;
                        Ok(Response::new(reply))
                    },
                )
                .await
            }
            CANCEL_PATH => {
                invoke_unary::<_, Point<Global>, Point<Global>, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |_request| async move {
                        Err::<Response<Point<Global>>, _>(Status::new(
                            Code::Cancelled,
                            "cancelled by Cancel RPC",
                        ))
                    },
                )
                .await
            }
            BIDI_PATH => {
                let plan = self.plan;
                let drained = self
                    .drained
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .take();
                invoke_bidi::<_, Point<_>, Point<_>, _, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| async move {
                        match plan {
                            ResponsePlan::EchoUntilRequestEnds => {
                                let mut inbound = request.into_body();
                                let (tx, rx) = mpsc::unbounded::<Result<Point<Global>, Status>>();
                                tx.unbounded_send(Ok(point(ECHO_HELLO.0, ECHO_HELLO.1)))
                                    .expect("hello");
                                ::tokio::spawn(async move {
                                    while let Some(item) = inbound.next().await {
                                        match item {
                                            Ok(msg) => {
                                                let reply = point(msg.x() * 10, msg.y() * 10);
                                                if tx.unbounded_send(Ok(reply)).is_err() {
                                                    break;
                                                }
                                            }
                                            Err(status) => {
                                                let _ = tx.unbounded_send(Err(status));
                                                break;
                                            }
                                        }
                                    }
                                    drop(tx);
                                    signal_drained(drained);
                                });
                                Ok(Response::new(rx))
                            }
                            ResponsePlan::OkAfterHello | ResponsePlan::StatusAfterHello => {
                                let mut inbound = request.into_body();
                                ::tokio::spawn(async move {
                                    while inbound.next().await.is_some() {}
                                    signal_drained(drained);
                                });
                                let (tx, rx) = mpsc::unbounded::<Result<Point<Global>, Status>>();
                                let hello = if matches!(plan, ResponsePlan::StatusAfterHello) {
                                    FAIL_HELLO
                                } else {
                                    OK_HELLO
                                };
                                tx.unbounded_send(Ok(point(hello.0, hello.1)))
                                    .expect("hello");
                                if matches!(plan, ResponsePlan::StatusAfterHello) {
                                    tx.unbounded_send(Err(Status::new(
                                        Code::Internal,
                                        FAIL_MESSAGE,
                                    )))
                                    .expect("fail");
                                }
                                drop(tx);
                                Ok(Response::new(rx))
                            }
                        }
                    },
                )
                .await
            }
            _ => invoke_unimplemented(path, writer).await,
        }
    }
}

fn signal_drained(drained: Option<oneshot::Sender<()>>) {
    if let Some(drained) = drained {
        let _ = drained.send(());
    }
}

fn point(x: i32, y: i32) -> Point<Global> {
    let mut message = Point::new();
    *message.x_mut() = x;
    *message.y_mut() = y;
    message
}

async fn bind_loopback() -> (TcpListener, SocketAddr) {
    let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    (listener, addr)
}

async fn next_within(
    name: &str,
    inbound: &mut Streaming<Point<Global>>,
) -> Option<Result<Point<Global>, Status>> {
    match timeout(STEP_TIMEOUT, inbound.next()).await {
        Ok(item) => item,
        Err(_) => panic!("{name}: response still pending after {STEP_TIMEOUT:?}"),
    }
}

fn check_held(name: &str, step: &str, actual: bool, expected: bool) {
    assert_eq!(actual, expected, "{name}: {step} request_held");
}

async fn run_scenario(scenario: Scenario<'_>) {
    let (listener, addr) = bind_loopback().await;
    let (drained_tx, drained_rx) = oneshot::channel();
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(BidiService {
            plan: scenario.plan,
            drained: Mutex::new(Some(drained_tx)),
        })
        .build();

    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        h2::serve_connection(&server, tcp)
            .await
            .expect("serve conn");
    };

    let client_task = async move {
        let client = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");
        let (req_tx, req_rx) = mpsc::unbounded::<Result<Point<Global>, Status>>();
        let mut req_tx = Some(req_tx);
        let response = client
            .call_bidi::<_, Point<_>, Point<_>>(BIDI_PATH, Request::new(req_rx), Global)
            .await
            .expect("bidi open");
        let mut inbound = response.into_body();
        let mut request_held = true;

        for step in scenario.steps {
            match *step {
                ClientStep::Send(x, y) => {
                    assert!(request_held, "{}: send after half-close", scenario.name);
                    req_tx
                        .as_ref()
                        .expect("sender")
                        .unbounded_send(Ok(point(x, y)))
                        .expect("send");
                }
                ClientStep::FailRequest(message) => {
                    assert!(
                        request_held,
                        "{}: fail request after half-close",
                        scenario.name
                    );
                    req_tx
                        .as_ref()
                        .expect("sender")
                        .unbounded_send(Err(Status::new(Code::Unavailable, message)))
                        .expect("inject request err");
                }
                ClientStep::HalfClose => {
                    drop(req_tx.take());
                    request_held = false;
                }
                ClientStep::ExpectPoint(x, y) => {
                    let message = next_within(scenario.name, &mut inbound)
                        .await
                        .unwrap_or_else(|| panic!("{}: stream ended", scenario.name))
                        .unwrap_or_else(|status| panic!("{}: status {status}", scenario.name));
                    assert_eq!((message.x(), message.y()), (x, y), "{}", scenario.name);
                }
                ClientStep::ExpectStatus {
                    code,
                    message,
                    request_held: expected_held,
                } => {
                    check_held(scenario.name, "status", request_held, expected_held);
                    let status = next_within(scenario.name, &mut inbound)
                        .await
                        .unwrap_or_else(|| panic!("{}: stream ended", scenario.name))
                        .expect_err("status");
                    assert_eq!(status.code(), code, "{}", scenario.name);
                    assert!(
                        status.message().contains(message),
                        "{}: message {:?}",
                        scenario.name,
                        status.message()
                    );
                }
                ClientStep::ExpectEnded {
                    request_held: expected_held,
                } => {
                    check_held(scenario.name, "end", request_held, expected_held);
                    match next_within(scenario.name, &mut inbound).await {
                        None => {}
                        Some(Ok(message)) => panic!(
                            "{}: unexpected message ({}, {})",
                            scenario.name,
                            message.x(),
                            message.y()
                        ),
                        Some(Err(status)) => {
                            panic!("{}: unexpected status {status}", scenario.name)
                        }
                    }
                }
            }
        }

        if request_held {
            drop(req_tx.take());
        }
        // A request-side `Err` resets the HTTP/2 stream instead of half-closing
        // it. The server's request read may not finish; the assertion is the
        // status item above, not a clean drain.
        if !scenario.server_may_reset {
            timeout(STEP_TIMEOUT, drained_rx)
                .await
                .unwrap_or_else(|_| panic!("{}: request drain still pending", scenario.name))
                .unwrap_or_else(|_| panic!("{}: request drain dropped", scenario.name));
        }
        drop(client);
    };

    if scenario.server_may_reset {
        ::tokio::select! {
            () = client_task => {}
            () = server_task => {}
        }
    } else {
        ::tokio::join!(server_task, client_task);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bidi_request_half_close_then_response_end() {
    run_scenario(Scenario {
        name: "request half-close first",
        plan: ResponsePlan::EchoUntilRequestEnds,
        server_may_reset: false,
        steps: &[
            ClientStep::ExpectPoint(ECHO_HELLO.0, ECHO_HELLO.1),
            ClientStep::Send(2, 3),
            ClientStep::ExpectPoint(20, 30),
            ClientStep::HalfClose,
            ClientStep::ExpectEnded {
                request_held: false,
            },
        ],
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bidi_ok_half_close_while_request_idle() {
    // No further request is queued. The send task is blocked in `next` and
    // still holds its chunk-channel clone.
    run_scenario(Scenario {
        name: "OK half-close while request idle",
        plan: ResponsePlan::OkAfterHello,
        server_may_reset: false,
        steps: &[
            ClientStep::ExpectPoint(OK_HELLO.0, OK_HELLO.1),
            ClientStep::ExpectEnded { request_held: true },
        ],
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bidi_ok_half_close_while_request_still_sending() {
    run_scenario(Scenario {
        name: "OK half-close while request still sending",
        plan: ResponsePlan::OkAfterHello,
        server_may_reset: false,
        steps: &[
            ClientStep::ExpectPoint(OK_HELLO.0, OK_HELLO.1),
            ClientStep::Send(9, 9),
            ClientStep::ExpectEnded { request_held: true },
        ],
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bidi_status_after_message_while_request_held() {
    run_scenario(Scenario {
        name: "status after message while request held",
        plan: ResponsePlan::StatusAfterHello,
        server_may_reset: false,
        steps: &[
            ClientStep::ExpectPoint(FAIL_HELLO.0, FAIL_HELLO.1),
            ClientStep::ExpectStatus {
                code: Code::Internal,
                message: FAIL_MESSAGE,
                request_held: true,
            },
        ],
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bidi_request_error_while_response_open() {
    run_scenario(Scenario {
        name: "request error while response open",
        plan: ResponsePlan::EchoUntilRequestEnds,
        server_may_reset: true,
        steps: &[
            ClientStep::ExpectPoint(ECHO_HELLO.0, ECHO_HELLO.1),
            ClientStep::FailRequest("client request send failed"),
            ClientStep::ExpectStatus {
                code: Code::Unavailable,
                message: "client request send failed",
                request_held: true,
            },
        ],
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bidi_late_request_error_does_not_reopen_after_ok() {
    // OK half-close already ended `Streaming`. A later request `Err` must
    // not show up as a new item.
    run_scenario(Scenario {
        name: "late request error after OK",
        plan: ResponsePlan::OkAfterHello,
        server_may_reset: true,
        steps: &[
            ClientStep::ExpectPoint(OK_HELLO.0, OK_HELLO.1),
            ClientStep::ExpectEnded { request_held: true },
            ClientStep::FailRequest("late request error"),
            ClientStep::ExpectEnded { request_held: true },
        ],
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn loopback_bidi_does_not_freeze_unary_cancel() {
    let (listener, addr) = bind_loopback().await;
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(BidiService::echo())
        .build();

    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        h2::serve_connection(&server, tcp)
            .await
            .expect("serve conn");
    };

    let client_task = async move {
        let client = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");

        let (req_tx, req_rx) = mpsc::unbounded::<Result<Point<Global>, Status>>();
        let (gate_tx, gate_rx) = oneshot::channel::<()>();

        let bidi = {
            let client = &client;
            async move {
                let response = client
                    .call_bidi::<_, Point<_>, Point<_>>(BIDI_PATH, Request::new(req_rx), Global)
                    .await
                    .expect("bidi");
                let mut inbound = response.into_body();
                let first = inbound.next().await.expect("hello").expect("ok");
                assert_eq!((first.x(), first.y()), ECHO_HELLO);
                // Hold the bidi open until Cancel finishes.
                let _ = gate_rx.await;
                drop(req_tx);
                let _ = inbound.next().await;
            }
        };

        let cancel = {
            let client = &client;
            async move {
                let err = client
                    .call_unary::<Point<Global>, Point<Global>>(
                        CANCEL_PATH,
                        Request::new(point(0, 0)),
                        Global,
                    )
                    .await
                    .expect_err("cancel status");
                assert_eq!(err.code(), Code::Cancelled);
                let _ = gate_tx.send(());
            }
        };

        ::tokio::join!(bidi, cancel);
        drop(client);
    };

    ::tokio::join!(server_task, client_task);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn loopback_unary_cancelled_status() {
    let (listener, addr) = bind_loopback().await;
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(BidiService::echo())
        .build();

    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        h2::serve_connection(&server, tcp)
            .await
            .expect("serve conn");
    };

    let client_task = async move {
        let client = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");
        let err = client
            .call_unary::<Point<Global>, Point<Global>>(
                CANCEL_PATH,
                Request::new(point(1, 1)),
                Global,
            )
            .await
            .expect_err("cancelled");
        assert_eq!(err.code(), Code::Cancelled);
        assert!(err.message().contains("cancelled"));
        drop(client);
    };

    ::tokio::join!(server_task, client_task);
}

#[tokio::test(flavor = "current_thread")]
async fn loopback_bidi_client_bump_response() {
    use ::bumpalo::Bump;

    let (listener, addr) = bind_loopback().await;
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(BidiService::echo())
        .build();

    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        h2::serve_connection(&server, tcp)
            .await
            .expect("serve conn");
    };

    let client_task = async move {
        let client = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");
        let bump = Bump::new();
        let (req_tx, req_rx) = mpsc::unbounded::<Result<Point<Global>, Status>>();

        let mut inbound = client
            .call_bidi::<_, Point<Global>, Point<&Bump>>(BIDI_PATH, Request::new(req_rx), &bump)
            .await
            .expect("bidi")
            .into_body();

        let first = inbound.next().await.expect("hello").expect("ok");
        assert_eq!((first.x(), first.y()), ECHO_HELLO);

        req_tx
            .unbounded_send(Ok(point(4, 9)))
            .expect("send follow-up");
        let echoed = inbound.next().await.expect("echo").expect("ok");
        assert_eq!((echoed.x(), echoed.y()), (40, 90));

        drop(req_tx);
        assert!(inbound.next().await.is_none());
        drop(inbound);
        drop(client);
    };

    ::tokio::join!(server_task, client_task);
}

fn point_in(bump: &::bumpalo::Bump, x: i32, y: i32) -> Point<&::bumpalo::Bump> {
    let mut message = Point::new_in(bump);
    *message.x_mut() = x;
    *message.y_mut() = y;
    message
}

#[tokio::test(flavor = "current_thread")]
async fn open_bidi_bump_requests_with_reset_and_bump_response() {
    use ::bumpalo::Bump;

    let (listener, addr) = bind_loopback().await;
    let (drained_tx, drained_rx) = oneshot::channel();
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(BidiService {
            plan: ResponsePlan::EchoUntilRequestEnds,
            drained: Mutex::new(Some(drained_tx)),
        })
        .build();

    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        h2::serve_connection(&server, tcp)
            .await
            .expect("serve conn");
    };

    let client_task = async move {
        let client = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");
        let mut req_bump = Bump::new();
        let resp_bump = Bump::new();

        let (mut tx, resp) = client
            .open_bidi::<Point<&Bump>>(BIDI_PATH, Metadata::new(), &resp_bump)
            .await
            .expect("open_bidi");
        let mut inbound = resp.await.expect("headers").into_body();

        let first = timeout(STEP_TIMEOUT, inbound.next())
            .await
            .expect("hello timeout")
            .expect("hello")
            .expect("ok");
        assert_eq!((first.x(), first.y()), ECHO_HELLO);

        for i in 1..=5 {
            let req = point_in(&req_bump, i, i + 10);
            tx.send(&req).await.expect("send");
            drop(req);
            req_bump.reset();

            let echoed = timeout(STEP_TIMEOUT, inbound.next())
                .await
                .expect("echo timeout")
                .expect("echo")
                .expect("ok");
            assert_eq!((echoed.x(), echoed.y()), (i * 10, (i + 10) * 10));
        }

        tx.close().await.expect("close");
        assert!(
            timeout(STEP_TIMEOUT, inbound.next())
                .await
                .expect("end timeout")
                .is_none()
        );
        timeout(STEP_TIMEOUT, drained_rx)
            .await
            .expect("drain timeout")
            .expect("drain dropped");
        drop(inbound);
        drop(client);
    };

    ::tokio::join!(server_task, client_task);
}

#[tokio::test(flavor = "current_thread")]
async fn open_bidi_client_speaks_first_before_response_headers() {
    use ::bumpalo::Bump;

    struct ClientFirstBidiService;

    impl Service<Global> for ClientFirstBidiService {
        fn handles_path(&self, path: &str) -> bool {
            path == BIDI_PATH
        }

        async fn call<'a>(
            &'a self,
            path: &'a str,
            request_alloc: Global,
            metadata: Metadata,
            chunks: ByteChunkStream,
            writer: Box<dyn ResponseWriter + 'a>,
        ) -> Result<(), Status>
        where
            Global: 'a,
        {
            if path != BIDI_PATH {
                return invoke_unimplemented(path, writer).await;
            }
            invoke_bidi::<_, Point<_>, Point<_>, _, _, _>(
                request_alloc,
                metadata,
                chunks,
                writer,
                |request| async move {
                    let mut inbound = request.into_body();
                    // Wait for the first request message BEFORE returning response headers.
                    let first =
                        inbound.next().await.transpose()?.ok_or_else(|| {
                            Status::new(Code::InvalidArgument, "missing first msg")
                        })?;
                    let first_reply = point(first.x() * 10, first.y() * 10);
                    let (tx, rx) = mpsc::unbounded::<Result<Point<Global>, Status>>();
                    tx.unbounded_send(Ok(first_reply)).expect("first reply");
                    ::tokio::spawn(async move {
                        while let Some(item) = inbound.next().await {
                            match item {
                                Ok(msg) => {
                                    let reply = point(msg.x() * 10, msg.y() * 10);
                                    if tx.unbounded_send(Ok(reply)).is_err() {
                                        break;
                                    }
                                }
                                Err(status) => {
                                    let _ = tx.unbounded_send(Err(status));
                                    break;
                                }
                            }
                        }
                    });
                    Ok(Response::new(rx))
                },
            )
            .await
        }
    }

    let (listener, addr) = bind_loopback().await;
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(ClientFirstBidiService)
        .build();

    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        h2::serve_connection(&server, tcp)
            .await
            .expect("serve conn");
    };

    let client_task = async move {
        let client = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");
        let mut req_bump = Bump::new();
        let resp_bump = Bump::new();

        let (mut tx, resp) = client
            .open_bidi::<Point<&Bump>>(BIDI_PATH, Metadata::new(), &resp_bump)
            .await
            .expect("open_bidi");

        let first_req = point_in(&req_bump, 3, 5);
        tx.send(&first_req).await.expect("send first");
        drop(first_req);
        req_bump.reset();

        let mut inbound = timeout(STEP_TIMEOUT, resp)
            .await
            .expect("headers timeout")
            .expect("headers")
            .into_body();
        let first_reply = timeout(STEP_TIMEOUT, inbound.next())
            .await
            .expect("first reply timeout")
            .expect("first reply")
            .expect("ok");
        assert_eq!((first_reply.x(), first_reply.y()), (30, 50));

        let second_req = point_in(&req_bump, 7, 8);
        tx.send(&second_req).await.expect("send second");
        drop(second_req);
        req_bump.reset();
        tx.close().await.expect("close");

        let second_reply = timeout(STEP_TIMEOUT, inbound.next())
            .await
            .expect("second reply timeout")
            .expect("second reply")
            .expect("ok");
        assert_eq!((second_reply.x(), second_reply.y()), (70, 80));
        assert!(
            timeout(STEP_TIMEOUT, inbound.next())
                .await
                .expect("end timeout")
                .is_none()
        );
        drop(inbound);
        drop(client);
    };

    ::tokio::join!(server_task, client_task);
}

#[tokio::test(flavor = "current_thread")]
async fn open_bidi_early_server_ok_and_error_while_sender_held() {
    use ::bumpalo::Bump;

    // Case A: OK half-close while `BidiSender` is still held (using `.response()`).
    {
        let (listener, addr) = bind_loopback().await;
        let (drained_tx, drained_rx) = oneshot::channel();
        let server = Server::builder()
            .request_allocator(Global)
            .add_service(BidiService {
                plan: ResponsePlan::OkAfterHello,
                drained: Mutex::new(Some(drained_tx)),
            })
            .build();

        let server_task = async move {
            let (tcp, _) = listener.accept().await.expect("accept");
            h2::serve_connection(&server, tcp)
                .await
                .expect("serve conn");
        };

        let client_task = async move {
            let client = Channel::connect(format!("http://{addr}"))
                .await
                .expect("connect");
            let resp_bump = Bump::new();
            let (tx, resp) = client
                .open_bidi::<Point<&Bump>>(BIDI_PATH, Metadata::new(), &resp_bump)
                .await
                .expect("open_bidi");
            let mut inbound = timeout(STEP_TIMEOUT, resp.response())
                .await
                .expect("headers timeout")
                .expect("headers")
                .into_body();
            let hello = timeout(STEP_TIMEOUT, inbound.next())
                .await
                .expect("hello timeout")
                .expect("hello")
                .expect("ok");
            assert_eq!((hello.x(), hello.y()), OK_HELLO);
            assert!(
                timeout(STEP_TIMEOUT, inbound.next())
                    .await
                    .expect("end timeout")
                    .is_none()
            );
            drop(tx);
            timeout(STEP_TIMEOUT, drained_rx)
                .await
                .expect("drain timeout")
                .expect("drain dropped");
            drop(inbound);
            drop(client);
        };

        ::tokio::join!(server_task, client_task);
    }

    // Case B: Non-OK status after hello while `BidiSender` is still held.
    {
        let (listener, addr) = bind_loopback().await;
        let (drained_tx, drained_rx) = oneshot::channel();
        let server = Server::builder()
            .request_allocator(Global)
            .add_service(BidiService {
                plan: ResponsePlan::StatusAfterHello,
                drained: Mutex::new(Some(drained_tx)),
            })
            .build();

        let server_task = async move {
            let (tcp, _) = listener.accept().await.expect("accept");
            h2::serve_connection(&server, tcp)
                .await
                .expect("serve conn");
        };

        let client_task = async move {
            let client = Channel::connect(format!("http://{addr}"))
                .await
                .expect("connect");
            let resp_bump = Bump::new();
            let (tx, resp) = client
                .open_bidi::<Point<&Bump>>(BIDI_PATH, Metadata::new(), &resp_bump)
                .await
                .expect("open_bidi");
            let mut inbound = timeout(STEP_TIMEOUT, resp)
                .await
                .expect("headers timeout")
                .expect("headers")
                .into_body();
            let hello = timeout(STEP_TIMEOUT, inbound.next())
                .await
                .expect("hello timeout")
                .expect("hello")
                .expect("ok");
            assert_eq!((hello.x(), hello.y()), FAIL_HELLO);
            let status = timeout(STEP_TIMEOUT, inbound.next())
                .await
                .expect("status timeout")
                .expect("status item")
                .expect_err("status");
            assert_eq!(status.code(), Code::Internal);
            assert!(
                status.message().contains(FAIL_MESSAGE),
                "unexpected message: {:?}",
                status.message()
            );
            drop(tx);
            timeout(STEP_TIMEOUT, drained_rx)
                .await
                .expect("drain timeout")
                .expect("drain dropped");
            drop(inbound);
            drop(client);
        };

        ::tokio::join!(server_task, client_task);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn open_bidi_dropping_response_aborts_sender_and_trailers_only_error() {
    use ::bumpalo::Bump;
    use ::h2::server as h2_server;
    use ::http::{Response as HttpResponse, header};

    // Case A: Dropping `BidiResponse` before awaiting aborts `send_task` immediately.
    {
        let (listener, addr) = bind_loopback().await;
        let (release_tx, release_rx) = oneshot::channel::<()>();
        let server = async move {
            let (tcp, _) = listener.accept().await.expect("accept");
            let mut conn = h2_server::handshake(tcp).await.expect("handshake");
            if let Some(Ok((_req, _respond))) = conn.accept().await {
                let _ = release_rx.await;
            }
        };

        let client = async move {
            let client = Channel::connect(format!("http://{addr}"))
                .await
                .expect("connect");
            let req_bump = Bump::new();
            let resp_bump = Bump::new();
            let (mut tx, resp) = client
                .open_bidi::<Point<&Bump>>(BIDI_PATH, Metadata::new(), &resp_bump)
                .await
                .expect("open_bidi");
            drop(resp);
            let err = tx
                .send(&point_in(&req_bump, 1, 2))
                .await
                .expect_err("sender should fail immediately after dropping BidiResponse");
            assert_eq!(err.code(), Code::Unavailable);
            let _ = release_tx.send(());
            drop(client);
        };

        ::tokio::join!(server, client);
    }

    // Case B: Trailers-Only non-OK response aborts `send_task` and surfaces status.
    {
        let (listener, addr) = bind_loopback().await;
        let server = async move {
            let (tcp, _) = listener.accept().await.expect("accept");
            let mut conn = h2_server::handshake(tcp).await.expect("handshake");
            if let Some(Ok((req, mut respond))) = conn.accept().await {
                drop(req);
                let response = HttpResponse::builder()
                    .status(200)
                    .header(header::CONTENT_TYPE, "application/grpc")
                    .header("grpc-status", "7")
                    .header("grpc-message", "denied early")
                    .body(())
                    .expect("response");
                respond.send_response(response, true).expect("send");
            }
            while let Some(res) = conn.accept().await {
                if res.is_err() {
                    break;
                }
            }
        };

        let client = async move {
            let client = Channel::connect(format!("http://{addr}"))
                .await
                .expect("connect");
            let req_bump = Bump::new();
            let resp_bump = Bump::new();
            let (mut tx, resp) = client
                .open_bidi::<Point<&Bump>>(BIDI_PATH, Metadata::new(), &resp_bump)
                .await
                .expect("open_bidi");
            let err = timeout(STEP_TIMEOUT, resp)
                .await
                .expect("headers timeout")
                .expect_err("expected Trailers-Only PermissionDenied");
            assert_eq!(err.code(), Code::PermissionDenied);
            assert!(
                err.message().contains("denied early"),
                "unexpected message: {:?}",
                err.message()
            );
            let send_err = tx
                .send(&point_in(&req_bump, 1, 2))
                .await
                .expect_err("sender should fail immediately after Trailers-Only error");
            assert_eq!(send_err.code(), Code::Unavailable);
            drop(client);
        };

        ::tokio::join!(server, client);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn open_bidi_bump_heap_payload_resets_arena() {
    use ::bumpalo::Bump;
    use ::puroro::StringMut as _;
    use ::puroro_sample_generated::Task;

    const TASK_BIDI_PATH: &str = "/sample.TaskEcho/Bidi";

    struct TaskEchoBidiService;

    impl Service<Global> for TaskEchoBidiService {
        fn handles_path(&self, path: &str) -> bool {
            path == TASK_BIDI_PATH
        }

        async fn call<'a>(
            &'a self,
            path: &'a str,
            request_alloc: Global,
            metadata: Metadata,
            chunks: ByteChunkStream,
            writer: Box<dyn ResponseWriter + 'a>,
        ) -> Result<(), Status>
        where
            Global: 'a,
        {
            if path != TASK_BIDI_PATH {
                return invoke_unimplemented(path, writer).await;
            }
            invoke_bidi::<_, Task<_>, Task<_>, _, _, _>(
                request_alloc,
                metadata,
                chunks,
                writer,
                |request| async move {
                    let mut inbound = request.into_body();
                    let (tx, rx) = mpsc::unbounded::<Result<Task<Global>, Status>>();
                    ::tokio::spawn(async move {
                        while let Some(item) = inbound.next().await {
                            match item {
                                Ok(msg) => {
                                    let mut reply = Task::new();
                                    reply.owner_id_mut().set("owner");
                                    reply
                                        .title_mut()
                                        .set(&format!("echo:{}", msg.title().unwrap_or_default()));
                                    if tx.unbounded_send(Ok(reply)).is_err() {
                                        break;
                                    }
                                }
                                Err(status) => {
                                    let _ = tx.unbounded_send(Err(status));
                                    break;
                                }
                            }
                        }
                    });
                    Ok(Response::new(rx))
                },
            )
            .await
        }
    }

    let (listener, addr) = bind_loopback().await;
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(TaskEchoBidiService)
        .build();

    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        h2::serve_connection(&server, tcp)
            .await
            .expect("serve conn");
    };

    let client_task = async move {
        let client = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");
        let mut req_bump = Bump::new();
        let resp_bump = Bump::new();

        let (mut tx, resp) = client
            .open_bidi::<Task<&Bump>>(TASK_BIDI_PATH, Metadata::new(), &resp_bump)
            .await
            .expect("open_bidi");

        let mut inbound = timeout(STEP_TIMEOUT, resp)
            .await
            .expect("headers timeout")
            .expect("headers")
            .into_body();

        for i in 0..4 {
            // Long enough to exceed SSO inline capacity and allocate in `req_bump`.
            let title = format!("task-{i}-{}", "a".repeat(64));
            let mut task = Task::new_in(&req_bump);
            task.owner_id_mut().set("owner");
            task.title_mut().set(&title);
            assert!(
                req_bump.allocated_bytes() > 0,
                "expected heap allocation in request bump arena"
            );
            tx.send(&task).await.expect("send task");
            drop(task);
            req_bump.reset();

            let reply = timeout(STEP_TIMEOUT, inbound.next())
                .await
                .expect("reply timeout")
                .expect("reply")
                .expect("ok");
            assert_eq!(reply.title().unwrap_or_default(), format!("echo:{title}"));
        }

        tx.close().await.expect("close");
        assert!(
            timeout(STEP_TIMEOUT, inbound.next())
                .await
                .expect("end timeout")
                .is_none()
        );
        drop(inbound);
        drop(client);
    };

    ::tokio::join!(server_task, client_task);
}

#[tokio::test(flavor = "current_thread")]
async fn open_bidi_outbound_backpressure_stalls_sender_on_small_window() {
    use ::bumpalo::Bump;
    use ::bytes::Bytes;
    use ::core::future::poll_fn;
    use ::h2::server::Builder as ServerBuilder;
    use ::http::{HeaderMap, HeaderValue, Response as HttpResponse, header};
    use ::puroro::StringMut as _;
    use ::puroro_sample_generated::Task;
    use ::std::vec::Vec;

    const WINDOW: u32 = 1024;
    const TOTAL: usize = 32;

    let (listener, addr) = bind_loopback().await;
    let (release_tx, release_rx) = oneshot::channel::<()>();

    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        let mut builder = ServerBuilder::new();
        builder.initial_window_size(WINDOW);
        let mut conn = builder.handshake::<_, Bytes>(tcp).await.expect("handshake");
        let (request, mut respond) = conn.accept().await.expect("accept").expect("request");
        let mut body = request.into_body();
        let response = HttpResponse::builder()
            .status(200)
            .header(header::CONTENT_TYPE, "application/grpc")
            .body(())
            .expect("response");
        let mut send = respond.send_response(response, false).expect("headers");
        ::tokio::spawn(async move {
            let _ = poll_fn(|cx| conn.poll_closed(cx)).await;
        });

        release_rx.await.expect("release");

        let mut received = Vec::new();
        while let Some(chunk) = timeout(STEP_TIMEOUT, body.data())
            .await
            .expect("body data timeout")
        {
            let chunk = chunk.expect("chunk");
            let len = chunk.len();
            received.extend_from_slice(&chunk);
            body.flow_control()
                .release_capacity(len)
                .expect("release capacity");
        }
        let frames = decode_frames(&received).expect("decode frames");
        assert_eq!(frames.len(), TOTAL);

        let mut trailers = HeaderMap::new();
        trailers.insert("grpc-status", HeaderValue::from_static("0"));
        send.send_trailers(trailers).expect("trailers");
    };

    let client_task = async move {
        let client = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");
        let mut req_bump = Bump::new();
        let resp_bump = Bump::new();
        let (mut tx, resp) = client
            .open_bidi::<Task<&Bump>>(BIDI_PATH, Metadata::new(), &resp_bump)
            .await
            .expect("open_bidi");

        // Wait for headers so the server's SETTINGS(initial_window_size = 1024)
        // has been applied before pushing frames.
        let mut inbound = timeout(STEP_TIMEOUT, resp)
            .await
            .expect("headers timeout")
            .expect("headers")
            .into_body();

        let payload = "x".repeat(256);
        let mut stalled_at = None;
        for i in 0..TOTAL {
            let mut task = Task::new_in(&req_bump);
            task.owner_id_mut().set("owner");
            task.title_mut().set(&payload);
            match timeout(Duration::from_millis(150), tx.send(&task)).await {
                Ok(Ok(())) => {
                    drop(task);
                    req_bump.reset();
                }
                Ok(Err(status)) => panic!("unexpected send error before stall: {status}"),
                Err(_) => {
                    drop(task);
                    req_bump.reset();
                    stalled_at = Some(i);
                    break;
                }
            }
        }
        let resume_from = stalled_at.expect("expected backpressure to stall BidiSender::send");
        assert!(resume_from < TOTAL);

        release_tx.send(()).expect("signal release");
        for _ in resume_from..TOTAL {
            let mut task = Task::new_in(&req_bump);
            task.owner_id_mut().set("owner");
            task.title_mut().set(&payload);
            timeout(STEP_TIMEOUT, tx.send(&task))
                .await
                .expect("send after release timeout")
                .expect("send after release");
            drop(task);
            req_bump.reset();
        }
        timeout(STEP_TIMEOUT, tx.close())
            .await
            .expect("close timeout")
            .expect("close");
        assert!(
            timeout(STEP_TIMEOUT, inbound.next())
                .await
                .expect("end timeout")
                .is_none()
        );
        drop(inbound);
        drop(client);
    };

    ::tokio::join!(server_task, client_task);
}

#[tokio::test(flavor = "current_thread")]
async fn open_bidi_surfaces_exact_transport_error_from_send_task() {
    use ::bumpalo::Bump;
    use ::core::future::poll_fn;
    use ::h2::Reason;
    use ::h2::server as h2_server;
    use ::http::{Response as HttpResponse, header};
    use ::tokio::time::sleep;

    let (listener, addr) = bind_loopback().await;
    let (headers_tx, headers_rx) = oneshot::channel::<()>();
    let (reset_tx, reset_rx) = oneshot::channel::<()>();

    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        let mut conn = h2_server::handshake(tcp).await.expect("handshake");
        let (request, mut respond) = conn.accept().await.expect("accept").expect("request");
        let response = HttpResponse::builder()
            .status(200)
            .header(header::CONTENT_TYPE, "application/grpc")
            .body(())
            .expect("response");
        let mut send = respond.send_response(response, false).expect("headers");
        ::tokio::spawn(async move {
            let _ = poll_fn(|cx| conn.poll_closed(cx)).await;
        });

        headers_rx.await.expect("client received headers");
        send.send_reset(Reason::REFUSED_STREAM);
        drop(request);
        let _ = reset_tx.send(());
    };

    let client_task = async move {
        let client = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");
        let req_bump = Bump::new();
        let resp_bump = Bump::new();
        let (mut tx, resp) = client
            .open_bidi::<Point<&Bump>>(BIDI_PATH, Metadata::new(), &resp_bump)
            .await
            .expect("open_bidi");
        let _inbound = timeout(STEP_TIMEOUT, resp)
            .await
            .expect("headers timeout")
            .expect("headers")
            .into_body();
        headers_tx.send(()).expect("signal headers");
        reset_rx.await.expect("reset signal");

        let mut first_err = None;
        for _ in 0..32 {
            match tx.send(&point_in(&req_bump, 1, 2)).await {
                Ok(()) => sleep(Duration::from_millis(5)).await,
                Err(status) => {
                    first_err = Some(status);
                    break;
                }
            }
        }
        let first_err = first_err.expect("expected exact transport error from send_task");
        assert_eq!(first_err.code(), Code::Unavailable);
        assert!(
            first_err.message().contains("http/2:"),
            "expected h2 transport error, got: {:?}",
            first_err.message()
        );

        let second_err = tx
            .send(&point_in(&req_bump, 3, 4))
            .await
            .expect_err("expected cached transport error");
        assert_eq!(second_err, first_err);

        let close_err = tx
            .close()
            .await
            .expect_err("expected cached transport error on close");
        assert_eq!(close_err, first_err);
        drop(_inbound);
        drop(client);
    };

    ::tokio::join!(server_task, client_task);
}

#[tokio::test(flavor = "current_thread")]
async fn open_bidi_trailers_only_ok_and_non_unpin_alloc() {
    use ::allocator_api2::alloc::{AllocError, Allocator, Layout};
    use ::core::future::poll_fn;
    use ::core::marker::PhantomPinned;
    use ::core::ptr::NonNull;
    use ::h2::server as h2_server;
    use ::http::{Response as HttpResponse, header};

    #[derive(Clone, Default)]
    struct NonUnpinAlloc(PhantomPinned);

    // SAFETY: delegates directly to `Global`.
    unsafe impl Allocator for NonUnpinAlloc {
        fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
            Global.allocate(layout)
        }

        unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
            unsafe { Global.deallocate(ptr, layout) }
        }
    }

    let (listener, addr) = bind_loopback().await;
    let (done_tx, done_rx) = oneshot::channel::<()>();

    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        let mut conn = h2_server::handshake(tcp).await.expect("handshake");
        let (request, mut respond) = conn.accept().await.expect("accept").expect("request");
        let _held_req = request.into_body();
        ::tokio::spawn(async move {
            let _ = poll_fn(|cx| conn.poll_closed(cx)).await;
        });

        let response = HttpResponse::builder()
            .status(200)
            .header(header::CONTENT_TYPE, "application/grpc")
            .header("grpc-status", "0")
            .body(())
            .expect("response");
        respond.send_response(response, true).expect("send");
        let _ = done_rx.await;
        drop(_held_req);
    };

    let client_task = async move {
        let client = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");
        let (tx, resp) = client
            .open_bidi::<Point<NonUnpinAlloc>>(BIDI_PATH, Metadata::new(), NonUnpinAlloc::default())
            .await
            .expect("open_bidi");

        let mut inbound = timeout(STEP_TIMEOUT, resp.response())
            .await
            .expect("headers timeout")
            .expect("Trailers-Only OK headers")
            .into_body();
        // While `tx` is still held, Trailers-Only OK ends the response stream.
        assert!(
            timeout(STEP_TIMEOUT, inbound.message())
                .await
                .expect("end timeout")
                .expect("end ok")
                .is_none()
        );
        // `send_task` was NOT aborted by Trailers-Only OK, so `close()` succeeds.
        timeout(STEP_TIMEOUT, tx.close())
            .await
            .expect("close timeout")
            .expect("close should succeed after Trailers-Only OK");
        let _ = done_tx.send(());
        drop(inbound);
        drop(client);
    };

    ::tokio::join!(server_task, client_task);
}
