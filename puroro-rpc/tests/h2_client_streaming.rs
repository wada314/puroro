//! Client-streaming HTTP/2 loopback: stream of requests, one response.

use ::allocator_api2::alloc::Global;
use ::futures::StreamExt as _;
use ::futures::stream;
use ::puroro_rpc::codegen::{Service, invoke_client_streaming, invoke_unimplemented};
use ::puroro_rpc::h2::{self, Channel};
use ::puroro_rpc::transport::{ByteChunkStream, ResponseWriter};
use ::puroro_rpc::{Code, Metadata, Request, Response, Server, Status, Streaming};
use ::puroro_sample_generated::Point;
use ::std::boxed::Box;
use ::std::net::SocketAddr;
use ::tokio::net::TcpListener;

const SUM_PATH: &str = "/sample.PointEcho/Sum";

struct PointSumService;

impl Service<Global> for PointSumService {
    fn handles_path(&self, path: &str) -> bool {
        path == SUM_PATH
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
        if path != SUM_PATH {
            return invoke_unimplemented(path, writer).await;
        }
        invoke_client_streaming::<_, Point<_>, Point<_>, _, _>(
            request_alloc,
            metadata,
            chunks,
            writer,
            |request| async move { sum_points(request).await },
        )
        .await
    }
}

async fn sum_points(
    request: Request<Streaming<Point<Global>>>,
) -> Result<Response<Point<Global>>, Status> {
    let mut inbound = request.into_body();
    let mut x = 0;
    let mut y = 0;
    while let Some(item) = inbound.next().await {
        let msg = item?;
        if msg.x() < 0 {
            return Err(Status::new(Code::InvalidArgument, "negative x"));
        }
        x += msg.x();
        y += msg.y();
    }
    let mut reply = Point::new();
    *reply.x_mut() = x;
    *reply.y_mut() = y;
    Ok(Response::new(reply))
}

fn point(x: i32, y: i32) -> Point<Global> {
    let mut p = Point::new();
    *p.x_mut() = x;
    *p.y_mut() = y;
    p
}

async fn bind_loopback() -> (TcpListener, SocketAddr) {
    let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    (listener, addr)
}

#[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn loopback_client_streaming_sums_requests() {
    let (listener, addr) = bind_loopback().await;
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(PointSumService)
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
        let requests = stream::iter(vec![Ok(point(1, 2)), Ok(point(3, 4))]);
        let reply = client
            .call_client_streaming::<_, Point<_>, Point<_>>(
                SUM_PATH,
                Request::new(requests),
                Global,
            )
            .await
            .expect("sum")
            .into_body();
        assert_eq!((reply.x(), reply.y()), (4, 6));
        drop(client);
    };

    ::tokio::join!(server_task, client_task);
}

#[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn loopback_client_streaming_handler_status() {
    let (listener, addr) = bind_loopback().await;
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(PointSumService)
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
        let requests = stream::iter(vec![Ok(point(-2, 1))]);
        let err = client
            .call_client_streaming::<_, Point<_>, Point<_>>(
                SUM_PATH,
                Request::new(requests),
                Global,
            )
            .await
            .expect_err("negative");
        assert_eq!(err.code(), Code::InvalidArgument);
        drop(client);
    };

    ::tokio::join!(server_task, client_task);
}

fn point_in(bump: &::bumpalo::Bump, x: i32, y: i32) -> Point<&::bumpalo::Bump> {
    let mut p = Point::new_in(bump);
    *p.x_mut() = x;
    *p.y_mut() = y;
    p
}

#[::tokio::test(flavor = "current_thread")]
async fn loopback_client_streaming_bump_requests_and_response() {
    use ::bumpalo::Bump;
    use ::core::cell::Cell;
    use ::std::rc::Rc;

    let (listener, addr) = bind_loopback().await;
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(PointSumService)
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
        let req_bump = Bump::new();
        let resp_bump = Bump::new();
        let yielded = Rc::new(Cell::new(0_usize));
        let yielded_in_stream = Rc::clone(&yielded);
        // Borrow `&req_bump` (non-`'static`) and capture `Rc<Cell<_>>` (`!Send`).
        let req_bump_ref = &req_bump;
        let requests = stream::iter([(1, 2), (3, 4), (5, 6)]).map(move |(x, y)| {
            yielded_in_stream.set(yielded_in_stream.get() + 1);
            Ok(point_in(req_bump_ref, x, y))
        });

        let reply: Point<&Bump> = client
            .call_client_streaming(SUM_PATH, Request::new(requests), &resp_bump)
            .await
            .expect("sum with bump")
            .into_body();
        assert_eq!((reply.x(), reply.y()), (9, 12));
        assert_eq!(yielded.get(), 3);
        drop(reply);
        drop(client);
    };

    ::tokio::join!(server_task, client_task);
}

#[::tokio::test(flavor = "current_thread")]
async fn loopback_client_streaming_request_stream_error_is_deterministic() {
    use ::bumpalo::Bump;
    use ::std::sync::Mutex;
    use ::std::time::Duration;
    use ::tokio::sync::oneshot;
    use ::tokio::time::timeout;

    struct NotifySumService {
        first_seen: Mutex<Option<oneshot::Sender<()>>>,
    }

    impl Service<Global> for NotifySumService {
        fn handles_path(&self, path: &str) -> bool {
            path == SUM_PATH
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
            if path != SUM_PATH {
                return invoke_unimplemented(path, writer).await;
            }
            let first_seen = self
                .first_seen
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .take();
            invoke_client_streaming::<_, Point<_>, Point<_>, _, _>(
                request_alloc,
                metadata,
                chunks,
                writer,
                |request| async move {
                    let mut inbound = request.into_body();
                    if let Some(item) = inbound.next().await {
                        let _ = item?;
                        if let Some(tx) = first_seen {
                            let _ = tx.send(());
                        }
                    }
                    while let Some(item) = inbound.next().await {
                        let _ = item?;
                    }
                    Ok(Response::new(point(0, 0)))
                },
            )
            .await
        }
    }

    let (listener, addr) = bind_loopback().await;
    let (first_tx, first_rx) = oneshot::channel();
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(NotifySumService {
            first_seen: Mutex::new(Some(first_tx)),
        })
        .build();

    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        let _ = h2::serve_connection(&server, tcp).await;
    };

    let client_task = async move {
        let client = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");
        let req_bump = Bump::new();
        let resp_bump = Bump::new();
        // Send one frame, wait until the server has observed it on the wire,
        // then emit a request-stream `Err(Status)`.
        let requests =
            stream::once(async { Ok(point_in(&req_bump, 1, 2)) }).chain(stream::once(async move {
                let _ = timeout(Duration::from_secs(2), first_rx)
                    .await
                    .expect("server did not observe first frame");
                Err(Status::new(Code::Aborted, "client stream failed"))
            }));

        let err = timeout(
            Duration::from_secs(2),
            client.call_client_streaming::<_, Point<&Bump>, Point<&Bump>>(
                SUM_PATH,
                Request::new(requests),
                &resp_bump,
            ),
        )
        .await
        .expect("call_client_streaming timed out")
        .expect_err("expected request stream error");
        assert_eq!(err.code(), Code::Aborted);
        assert!(
            err.message().contains("client stream failed"),
            "unexpected message: {:?}",
            err.message()
        );
        drop(client);
    };

    ::tokio::join!(server_task, client_task);
}

#[::tokio::test(flavor = "current_thread")]
async fn loopback_client_streaming_early_server_error_with_open_bump_stream() {
    use ::bumpalo::Bump;
    use ::futures::channel::mpsc;
    use ::std::time::Duration;
    use ::tokio::time::timeout;

    let (listener, addr) = bind_loopback().await;
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(PointSumService)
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
        let req_bump = Bump::new();
        let resp_bump = Bump::new();
        let (_hold_tx, hold_rx) = mpsc::unbounded::<Result<Point<&Bump>, Status>>();
        let requests = stream::once(async { Ok(point_in(&req_bump, -2, 1)) }).chain(hold_rx);

        let err = timeout(
            Duration::from_secs(2),
            client.call_client_streaming::<_, Point<&Bump>, Point<&Bump>>(
                SUM_PATH,
                Request::new(requests),
                &resp_bump,
            ),
        )
        .await
        .expect("timed out waiting for early server error")
        .expect_err("negative x");
        assert_eq!(err.code(), Code::InvalidArgument);
        assert!(
            err.message().contains("negative x"),
            "unexpected message: {:?}",
            err.message()
        );
        drop(_hold_tx);
        drop(client);
    };

    ::tokio::join!(server_task, client_task);
}

#[test]
fn call_client_streaming_future_is_send_when_inputs_are_send() {
    use ::core::future::Future;

    fn assert_send<F: Future + Send>(_: &F) {}

    fn check(channel: &Channel) {
        let requests = stream::iter([Ok(point(1, 2))]);
        let fut = channel.call_client_streaming::<_, Point<Global>, Point<Global>>(
            SUM_PATH,
            Request::new(requests),
            Global,
        );
        assert_send(&fut);
    }

    let _ = check;
}

#[::tokio::test(flavor = "current_thread")]
async fn loopback_client_streaming_empty_stream_with_bump() {
    use ::bumpalo::Bump;

    let (listener, addr) = bind_loopback().await;
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(PointSumService)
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
        let reply: Point<&Bump> = client
            .call_client_streaming::<_, Point<&Bump>, Point<&Bump>>(
                SUM_PATH,
                Request::new(stream::empty()),
                &resp_bump,
            )
            .await
            .expect("empty sum")
            .into_body();
        assert_eq!((reply.x(), reply.y()), (0, 0));
        drop(reply);
        drop(client);
    };

    ::tokio::join!(server_task, client_task);
}

#[::tokio::test(flavor = "current_thread")]
async fn loopback_client_streaming_transport_reset_prefers_early_server_status() {
    use ::bumpalo::Bump;
    use ::bytes::Bytes;
    use ::core::future::poll_fn;
    use ::h2::server::Builder as ServerBuilder;
    use ::http::{Response as HttpResponse, header};
    use ::puroro::StringMut as _;
    use ::puroro_sample_generated::Task;
    use ::std::time::Duration;
    use ::tokio::sync::oneshot;
    use ::tokio::time::timeout;

    let (listener, addr) = bind_loopback().await;
    let (done_tx, done_rx) = oneshot::channel::<()>();

    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        let mut builder = ServerBuilder::new();
        builder.initial_window_size(1024);
        let mut conn = builder.handshake::<_, Bytes>(tcp).await.expect("handshake");
        let (request, mut respond) = conn.accept().await.expect("accept").expect("request");
        let body = request.into_body();
        ::tokio::spawn(async move {
            let _ = poll_fn(|cx| conn.poll_closed(cx)).await;
        });

        let response = HttpResponse::builder()
            .status(200)
            .header(header::CONTENT_TYPE, "application/grpc")
            .header("grpc-status", "7")
            .header("grpc-message", "reset early")
            .body(())
            .expect("response");
        respond.send_response(response, true).expect("send");
        // Drop the request body to trigger RST_STREAM while the client is
        // sending large frames against the 1 KiB window.
        drop(body);
        let _ = done_rx.await;
    };

    let client_task = async move {
        let client = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");
        let req_bump = Bump::new();
        let resp_bump = Bump::new();
        let big_title = "x".repeat(70 * 1024);
        let req_bump_ref = &req_bump;
        let big_title_ref = &big_title;
        let requests = stream::iter(0..4).map(move |_| {
            let mut task = Task::new_in(req_bump_ref);
            task.title_mut().set(big_title_ref);
            Ok(task)
        });

        let err = timeout(
            Duration::from_secs(2),
            client.call_client_streaming::<_, Task<&Bump>, Task<&Bump>>(
                SUM_PATH,
                Request::new(requests),
                &resp_bump,
            ),
        )
        .await
        .expect("timed out waiting for early status after RST_STREAM")
        .expect_err("expected PermissionDenied");
        assert_eq!(err.code(), Code::PermissionDenied);
        assert!(
            err.message().contains("reset early"),
            "unexpected message: {:?}",
            err.message()
        );
        let _ = done_tx.send(());
        drop(client);
    };

    ::tokio::join!(server_task, client_task);
}
