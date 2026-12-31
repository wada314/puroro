//! Integration tests for `h2::serve_io`, `h2::serve_listener`,
//! `h2::serve_with_shutdown`, and `h2::serve_listener_with_shutdown`.

use ::allocator_api2::alloc::{Allocator, Global};
use ::bumpalo::Bump;
use ::bytes::Bytes;
use ::core::cell::Cell;
use ::core::future::poll_fn;
use ::core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use ::core::time::Duration;
use ::futures::stream;
use ::h2::RecvStream;
use ::h2::client as h2_client;
use ::http::{Method, Request as HttpRequest, Response as HttpResponse, StatusCode, header};
use ::puroro::{Message, StringMut as _};
use ::puroro_rpc::codegen::{Service, invoke_server_streaming, invoke_unary, invoke_unimplemented};
use ::puroro_rpc::h2::{self, Channel};
use ::puroro_rpc::transport::{
    ByteChunkStream, ResponseWriter, decode_frame, decode_frames, encode_frame,
};
use ::puroro_rpc::{ArenaPool, LocalArenaPool, Metadata, Request, Response, Server, Status};
use ::puroro_sample_generated::Task;
use ::std::boxed::Box;
use ::std::io::ErrorKind;
use ::std::net::SocketAddr;
use ::std::rc::Rc;
use ::std::sync::{Arc, Mutex};
use ::std::vec;
use ::std::vec::Vec;
use ::tokio::io::duplex;
use ::tokio::net::{TcpListener, TcpStream};
use ::tokio::sync::oneshot;
use ::tokio::task::{self, LocalSet};
use ::tokio::time::{sleep, timeout};

const ECHO_PATH: &str = "/sample.IoShutdown/Echo";
const STREAM_PATH: &str = "/sample.IoShutdown/Stream";
const GATED_PATH: &str = "/sample.IoShutdown/Gated";

fn make_task<A: Allocator + Clone>(alloc: A, owner: &str, title: &str) -> Task<A> {
    let mut task = Task::new_in(alloc);
    task.owner_id_mut().set(owner);
    task.title_mut().set(title);
    task
}

fn frame_task(owner: &str, title: &str) -> Bytes {
    let task = make_task(Global, owner, title);
    let payload = Message::encode_to_vec(&task);
    let mut framed = Vec::new();
    encode_frame(&payload, &mut framed);
    Bytes::from(framed)
}

async fn bind_loopback() -> (TcpListener, SocketAddr) {
    let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .expect("bind loopback");
    let addr = listener.local_addr().expect("local_addr");
    (listener, addr)
}

async fn read_grpc_body(resp: HttpResponse<RecvStream>, label: &str) -> Vec<u8> {
    assert_eq!(resp.status(), StatusCode::OK, "{label}");
    let mut body = resp.into_body();
    let mut received = Vec::new();
    while let Some(chunk) = timeout(Duration::from_secs(5), body.data())
        .await
        .unwrap_or_else(|_| panic!("{label}: data timeout"))
    {
        let chunk = chunk.unwrap_or_else(|e| panic!("{label}: chunk error: {e}"));
        let len = chunk.len();
        received.extend_from_slice(&chunk);
        body.flow_control().release_capacity(len).unwrap();
    }
    let trailers = timeout(Duration::from_secs(5), body.trailers())
        .await
        .unwrap_or_else(|_| panic!("{label}: trailers timeout"))
        .unwrap_or_else(|e| panic!("{label}: trailers error: {e}"))
        .unwrap_or_else(|| panic!("{label}: missing trailers"));
    assert_eq!(
        trailers.get("grpc-status").and_then(|v| v.to_str().ok()),
        Some("0"),
        "{label}: unexpected grpc-status"
    );
    received
}

async fn read_grpc_task(resp: HttpResponse<RecvStream>, label: &str) -> Task<Global> {
    let received = read_grpc_body(resp, label).await;
    let payload = decode_frame(&received).unwrap_or_else(|e| panic!("{label}: decode_frame: {e}"));
    Task::<Global>::decode(payload).unwrap_or_else(|e| panic!("{label}: decode Task: {e}"))
}

async fn send_task_request(
    send_req: &mut h2_client::SendRequest<Bytes>,
    path: &str,
    owner: &str,
    title: &str,
) -> HttpResponse<RecvStream> {
    poll_fn(|cx| send_req.poll_ready(cx)).await.expect("ready");
    let req = HttpRequest::builder()
        .method(Method::POST)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/grpc")
        .header("te", "trailers")
        .body(())
        .expect("request");
    let (resp_fut, mut send_stream) = send_req.send_request(req, false).expect("send_request");
    send_stream
        .send_data(frame_task(owner, title), true)
        .expect("send_data");
    timeout(Duration::from_secs(5), resp_fut)
        .await
        .expect("resp timeout")
        .expect("resp")
}

struct DropFlag(Arc<AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

struct GlobalService {
    entered: Mutex<Option<oneshot::Sender<()>>>,
    release: Mutex<Option<oneshot::Receiver<()>>>,
    dropped: Option<Arc<AtomicBool>>,
}

impl GlobalService {
    fn plain() -> Self {
        Self {
            entered: Mutex::new(None),
            release: Mutex::new(None),
            dropped: None,
        }
    }

    fn gated_with_drop_flag(
        entered: oneshot::Sender<()>,
        release: oneshot::Receiver<()>,
        dropped: Arc<AtomicBool>,
    ) -> Self {
        Self {
            entered: Mutex::new(Some(entered)),
            release: Mutex::new(Some(release)),
            dropped: Some(dropped),
        }
    }
}

impl Service<Global> for GlobalService {
    fn handles_path(&self, path: &str) -> bool {
        matches!(path, ECHO_PATH | STREAM_PATH | GATED_PATH)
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
                invoke_unary::<_, Task<_>, Task<_>, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| async move { Ok(Response::new(request.into_body())) },
                )
                .await
            }
            STREAM_PATH => {
                invoke_server_streaming::<_, Task<_>, Task<_>, _, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| async move {
                        let req = request.into_body();
                        let title = req.title().unwrap_or_default();
                        let items = vec![
                            Ok(make_task(
                                Global,
                                req.owner_id().unwrap_or_default(),
                                &format!("{title}-1"),
                            )),
                            Ok(make_task(
                                Global,
                                req.owner_id().unwrap_or_default(),
                                &format!("{title}-2"),
                            )),
                        ];
                        Ok(Response::new(stream::iter(items)))
                    },
                )
                .await
            }
            GATED_PATH => {
                let entered = self
                    .entered
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .take();
                let release = self
                    .release
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .take();
                let dropped = self.dropped.clone();
                invoke_unary::<_, Task<_>, Task<_>, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| async move {
                        let _guard = dropped.map(DropFlag);
                        let req = request.into_body();
                        if let Some(tx) = entered {
                            let _ = tx.send(());
                        }
                        if let Some(rx) = release {
                            let _ = rx.await;
                        }
                        Ok(Response::new(req))
                    },
                )
                .await
            }
            _ => invoke_unimplemented(path, writer).await,
        }
    }
}

struct LocalBumpService {
    calls: Rc<Cell<usize>>,
    max_alloc_bytes: Rc<Cell<usize>>,
}

impl<'a> Service<&'a Bump> for LocalBumpService {
    fn handles_path(&self, path: &str) -> bool {
        path == ECHO_PATH
    }

    async fn call<'c>(
        &'c self,
        path: &'c str,
        request_alloc: &'a Bump,
        metadata: Metadata,
        chunks: ByteChunkStream,
        writer: Box<dyn ResponseWriter + 'c>,
    ) -> Result<(), Status>
    where
        &'a Bump: 'c,
    {
        if path != ECHO_PATH {
            return invoke_unimplemented(path, writer).await;
        }
        invoke_unary::<_, Task<_>, Task<_>, _, _>(
            request_alloc,
            metadata,
            chunks,
            writer,
            |request| async move {
                let alloc = request.alloc();
                let req = request.into_body();
                self.calls.set(self.calls.get() + 1);
                let reply = make_task(
                    alloc,
                    req.owner_id().unwrap_or_default(),
                    &format!("local:{}", req.title().unwrap_or_default()),
                );
                let used = alloc.allocated_bytes();
                if used > self.max_alloc_bytes.get() {
                    self.max_alloc_bytes.set(used);
                }
                Ok(Response::new(reply))
            },
        )
        .await
    }
}

struct ArenaPoolService {
    entered: Mutex<Option<oneshot::Sender<()>>>,
    release: Mutex<Option<oneshot::Receiver<()>>>,
}

impl<'a> Service<&'a Bump> for ArenaPoolService {
    fn handles_path(&self, path: &str) -> bool {
        matches!(path, ECHO_PATH | GATED_PATH)
    }

    async fn call<'c>(
        &'c self,
        path: &'c str,
        request_alloc: &'a Bump,
        metadata: Metadata,
        chunks: ByteChunkStream,
        writer: Box<dyn ResponseWriter + 'c>,
    ) -> Result<(), Status>
    where
        &'a Bump: 'c,
    {
        match path {
            ECHO_PATH => {
                invoke_unary::<_, Task<_>, Task<_>, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| async move {
                        let alloc = request.alloc();
                        let req = request.into_body();
                        Ok(Response::new(make_task(
                            alloc,
                            req.owner_id().unwrap_or_default(),
                            req.title().unwrap_or_default(),
                        )))
                    },
                )
                .await
            }
            GATED_PATH => {
                let entered = self
                    .entered
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .take();
                let release = self
                    .release
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .take();
                invoke_unary::<_, Task<_>, Task<_>, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| async move {
                        let alloc = request.alloc();
                        let req = request.into_body();
                        if let Some(tx) = entered {
                            let _ = tx.send(());
                        }
                        if let Some(rx) = release {
                            let _ = rx.await;
                        }
                        Ok(Response::new(make_task(
                            alloc,
                            req.owner_id().unwrap_or_default(),
                            req.title().unwrap_or_default(),
                        )))
                    },
                )
                .await
            }
            _ => invoke_unimplemented(path, writer).await,
        }
    }
}

#[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serve_io_over_duplex_with_global_server() {
    let (client_io, server_io) = duplex(16 * 1024);
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(GlobalService::plain())
        .build();

    let server_task = async move { h2::serve_io(&server, server_io).await };
    let client_task = async move {
        let (mut send_req, conn) = h2_client::handshake(client_io).await.expect("handshake");
        let conn_task = ::tokio::spawn(async move {
            let _ = conn.await;
        });

        let unary_resp = send_task_request(&mut send_req, ECHO_PATH, "alice", "hello").await;
        let unary_reply = read_grpc_task(unary_resp, "duplex global unary").await;
        assert_eq!(unary_reply.owner_id().unwrap_or_default(), "alice");
        assert_eq!(unary_reply.title().unwrap_or_default(), "hello");

        let stream_resp = send_task_request(&mut send_req, STREAM_PATH, "bob", "item").await;
        let raw_stream = read_grpc_body(stream_resp, "duplex global stream").await;
        let frames = decode_frames(&raw_stream).expect("decode_frames");
        assert_eq!(frames.len(), 2);
        let first = Task::<Global>::decode(frames[0]).expect("decode first");
        let second = Task::<Global>::decode(frames[1]).expect("decode second");
        assert_eq!(first.title().unwrap_or_default(), "item-1");
        assert_eq!(second.title().unwrap_or_default(), "item-2");

        drop(send_req);
        let _ = timeout(Duration::from_secs(5), conn_task).await;
    };

    let (server_res, ()) = ::tokio::join!(
        async {
            timeout(Duration::from_secs(5), server_task)
                .await
                .expect("server exit timeout")
        },
        client_task,
    );
    server_res.expect("serve_io ok");
}

#[::tokio::test(flavor = "current_thread")]
async fn serve_io_over_duplex_with_local_bump_server() {
    let bump = Bump::new();
    let calls = Rc::new(Cell::new(0_usize));
    let max_alloc_bytes = Rc::new(Cell::new(0_usize));
    let calls_check = Rc::clone(&calls);
    let max_alloc_check = Rc::clone(&max_alloc_bytes);

    let (client_io, server_io) = duplex(16 * 1024);
    let local = LocalSet::new();
    local
        .run_until(async {
            let server = Server::builder()
                .local()
                .request_allocator(&bump)
                .add_service(LocalBumpService {
                    calls,
                    max_alloc_bytes,
                })
                .build();

            let server_task = async move { h2::serve_io(&server, server_io).await };
            let client_task = async move {
                let (mut send_req, conn) =
                    h2_client::handshake(client_io).await.expect("handshake");
                let conn_task = task::spawn_local(async move {
                    let _ = conn.await;
                });

                let resp =
                    send_task_request(&mut send_req, ECHO_PATH, "local-owner", &"x".repeat(512))
                        .await;
                let reply = read_grpc_task(resp, "duplex local bump unary").await;
                assert_eq!(reply.owner_id().unwrap_or_default(), "local-owner");
                assert_eq!(
                    reply.title().unwrap_or_default(),
                    format!("local:{}", "x".repeat(512))
                );

                drop(send_req);
                let _ = timeout(Duration::from_secs(5), conn_task).await;
            };

            let (server_res, ()) = ::tokio::join!(
                async {
                    timeout(Duration::from_secs(5), server_task)
                        .await
                        .expect("server exit timeout")
                },
                client_task,
            );
            server_res.expect("local serve_io ok");
        })
        .await;

    assert_eq!(calls_check.get(), 1);
    assert!(max_alloc_check.get() >= 512);
}

#[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serve_listener_serves_prebound_ephemeral_port() {
    let (listener, addr) = bind_loopback().await;
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(GlobalService::plain())
        .build();

    let serve_task = ::tokio::spawn(h2::serve_listener(server, listener));

    let channel = Channel::connect(format!("http://{addr}"))
        .await
        .expect("connect");
    let reply = channel
        .call_unary::<Task<Global>, Task<Global>>(
            ECHO_PATH,
            Request::new(make_task(Global, "prebound", "ping")),
            Global,
        )
        .await
        .expect("unary")
        .into_body();
    assert_eq!(reply.owner_id().unwrap_or_default(), "prebound");
    assert_eq!(reply.title().unwrap_or_default(), "ping");

    drop(channel);
    serve_task.abort();
    let _ = serve_task.await;
}

#[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serve_listener_with_shutdown_drains_inflight_and_idle_connections_and_stops_accepting() {
    let (listener, addr) = bind_loopback().await;
    let (entered_tx, entered_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel();
    let (shutdown_tx, shutdown_rx) = oneshot::channel();

    let inits = Arc::new(AtomicUsize::new(0));
    let resets = Arc::new(AtomicUsize::new(0));
    let inits_c = Arc::clone(&inits);
    let resets_c = Arc::clone(&resets);
    let pool = Arc::new(ArenaPool::new(
        move || {
            inits_c.fetch_add(1, Ordering::Release);
            Bump::new()
        },
        move |b: &mut Bump| {
            resets_c.fetch_add(1, Ordering::Release);
            b.reset();
        },
    ));
    let pool_check = Arc::clone(&pool);

    let server = Server::builder()
        .request_allocator_provider(pool)
        .add_service(ArenaPoolService {
            entered: Mutex::new(Some(entered_tx)),
            release: Mutex::new(Some(release_rx)),
        })
        .build();

    let serve_task = ::tokio::spawn(h2::serve_listener_with_shutdown(
        server,
        listener,
        async move {
            let _ = shutdown_rx.await;
        },
    ));

    // Connection 1: run one unary RPC, then keep the channel idle.
    let idle_channel = Channel::connect(format!("http://{addr}"))
        .await
        .expect("connect idle");
    let warmup = idle_channel
        .call_unary::<Task<Global>, Task<Global>>(
            ECHO_PATH,
            Request::new(make_task(Global, "idle", "warmup")),
            Global,
        )
        .await
        .expect("warmup unary")
        .into_body();
    assert_eq!(warmup.title().unwrap_or_default(), "warmup");

    // Connection 2: start an in-flight gated unary RPC.
    let active_channel = Channel::connect(format!("http://{addr}"))
        .await
        .expect("connect active");
    let active_client = active_channel.clone();
    let inflight_task = ::tokio::spawn(async move {
        active_client
            .call_unary::<Task<Global>, Task<Global>>(
                GATED_PATH,
                Request::new(make_task(Global, "inflight", "drain-me")),
                Global,
            )
            .await
    });

    timeout(Duration::from_secs(5), entered_rx)
        .await
        .expect("entered timeout")
        .expect("entered");

    // Fire shutdown while the gated RPC is active and both channels stay open.
    shutdown_tx.send(()).expect("send shutdown");

    // Wait briefly for the accept loop to drop the listener, then confirm new
    // connections are rejected while the server is still draining.
    let mut rejected = false;
    for _ in 0..50 {
        match TcpStream::connect(addr).await {
            Ok(stream) => {
                drop(stream);
                sleep(Duration::from_millis(10)).await;
            }
            Err(_) => {
                rejected = true;
                break;
            }
        }
    }
    assert!(
        rejected,
        "listener kept accepting connections after shutdown"
    );
    assert!(
        !serve_task.is_finished(),
        "server exited before in-flight RPC finished draining"
    );

    release_tx.send(()).expect("release gated rpc");
    let reply = timeout(Duration::from_secs(5), inflight_task)
        .await
        .expect("inflight timeout")
        .expect("inflight join")
        .expect("inflight ok")
        .into_body();
    assert_eq!(reply.owner_id().unwrap_or_default(), "inflight");
    assert_eq!(reply.title().unwrap_or_default(), "drain-me");

    // Both `idle_channel` and `active_channel` are intentionally still open;
    // graceful shutdown must complete via GOAWAY without waiting for clients.
    timeout(Duration::from_secs(5), serve_task)
        .await
        .expect("serve_listener_with_shutdown drain timeout")
        .expect("serve task join")
        .expect("serve_listener_with_shutdown ok");

    assert_eq!(resets.load(Ordering::Acquire), 2);
    assert_eq!(pool_check.idle_len(), inits.load(Ordering::Acquire));

    drop(active_channel);
    drop(idle_channel);
}

#[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serve_with_shutdown_exits_cleanly_after_handling_requests() {
    let mut chosen = None;
    for _ in 0..5 {
        let (listener, addr) = bind_loopback().await;
        drop(listener);
        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let server = Server::builder()
            .request_allocator(Global)
            .add_service(GlobalService::plain())
            .build();
        let handle = ::tokio::spawn(h2::serve_with_shutdown(server, addr, async move {
            let _ = shutdown_rx.await;
        }));
        let mut ready = false;
        for _ in 0..50 {
            if handle.is_finished() {
                break;
            }
            match TcpStream::connect(addr).await {
                Ok(stream) => {
                    drop(stream);
                    ready = true;
                    break;
                }
                Err(err) if err.kind() == ErrorKind::ConnectionRefused => {
                    sleep(Duration::from_millis(10)).await;
                }
                Err(_) => break,
            }
        }
        if ready {
            chosen = Some((addr, shutdown_tx, handle));
            break;
        }
        handle.abort();
        let _ = handle.await;
    }
    let (addr, shutdown_tx, serve_task) =
        chosen.expect("failed to start h2::serve_with_shutdown on loopback port");

    let channel = Channel::connect(format!("http://{addr}"))
        .await
        .expect("connect");
    for i in 0..3 {
        let expected = format!("msg-{i}");
        let reply = channel
            .call_unary::<Task<Global>, Task<Global>>(
                ECHO_PATH,
                Request::new(make_task(Global, "shutdown-test", &expected)),
                Global,
            )
            .await
            .expect("unary")
            .into_body();
        assert_eq!(reply.title().unwrap_or_default(), expected);
    }

    shutdown_tx.send(()).expect("shutdown");
    timeout(Duration::from_secs(5), serve_task)
        .await
        .expect("serve_with_shutdown timeout")
        .expect("serve join")
        .expect("serve_with_shutdown ok");
    drop(channel);
}

#[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serve_listener_with_shutdown_pre_signaled_exits_immediately() {
    let (listener, addr) = bind_loopback().await;
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(GlobalService::plain())
        .build();

    timeout(
        Duration::from_secs(2),
        h2::serve_listener_with_shutdown(server, listener, async {}),
    )
    .await
    .expect("pre-signaled shutdown timeout")
    .expect("pre-signaled shutdown ok");

    let connect_res = TcpStream::connect(addr).await;
    assert!(
        connect_res.is_err(),
        "listener should be closed after pre-signaled shutdown"
    );
}

#[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serve_listener_with_shutdown_does_not_hang_on_unhandshaked_tcp() {
    let (listener, addr) = bind_loopback().await;
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(GlobalService::plain())
        .build();

    let serve_task = ::tokio::spawn(h2::serve_listener_with_shutdown(
        server,
        listener,
        async move {
            let _ = shutdown_rx.await;
        },
    ));

    // Open a raw TCP socket that never sends an HTTP/2 preface.
    let raw_tcp = TcpStream::connect(addr).await.expect("raw connect");

    // Also open a healthy HTTP/2 channel and complete one RPC.
    let channel = Channel::connect(format!("http://{addr}"))
        .await
        .expect("connect");
    let reply = channel
        .call_unary::<Task<Global>, Task<Global>>(
            ECHO_PATH,
            Request::new(make_task(Global, "ok", "healthy")),
            Global,
        )
        .await
        .expect("healthy unary")
        .into_body();
    assert_eq!(reply.title().unwrap_or_default(), "healthy");

    shutdown_tx.send(()).expect("shutdown");
    timeout(Duration::from_secs(5), serve_task)
        .await
        .expect("shutdown hung on unhandshaked TCP connection")
        .expect("serve join")
        .expect("serve_listener_with_shutdown ok");

    drop(raw_tcp);
    drop(channel);
}

#[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serve_listener_with_shutdown_abort_during_drain_cancels_workers() {
    let (listener, addr) = bind_loopback().await;
    let (entered_tx, entered_rx) = oneshot::channel();
    let (_release_tx, release_rx) = oneshot::channel();
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let handler_dropped = Arc::new(AtomicBool::new(false));

    let server = Server::builder()
        .request_allocator(Global)
        .add_service(GlobalService::gated_with_drop_flag(
            entered_tx,
            release_rx,
            Arc::clone(&handler_dropped),
        ))
        .build();

    let serve_task = ::tokio::spawn(h2::serve_listener_with_shutdown(
        server,
        listener,
        async move {
            let _ = shutdown_rx.await;
        },
    ));

    let channel = Channel::connect(format!("http://{addr}"))
        .await
        .expect("connect");
    let call_task = ::tokio::spawn(async move {
        let _ = channel
            .call_unary::<Task<Global>, Task<Global>>(
                GATED_PATH,
                Request::new(make_task(Global, "abort", "mid-drain")),
                Global,
            )
            .await;
    });

    timeout(Duration::from_secs(5), entered_rx)
        .await
        .expect("entered timeout")
        .expect("entered");

    // Enter drain phase with the gated RPC still suspended.
    shutdown_tx.send(()).expect("shutdown");
    sleep(Duration::from_millis(50)).await;
    assert!(
        !serve_task.is_finished(),
        "server should still be draining while RPC is gated"
    );
    assert!(
        !handler_dropped.load(Ordering::SeqCst),
        "handler should still be alive during drain"
    );

    // Abort mid-drain and confirm the worker cancels and drops the handler.
    serve_task.abort();
    let _ = serve_task.await;

    let mut dropped = false;
    for _ in 0..100 {
        if handler_dropped.load(Ordering::SeqCst) {
            dropped = true;
            break;
        }
        sleep(Duration::from_millis(10)).await;
    }
    assert!(
        dropped,
        "handler was not cancelled/dropped after mid-drain abort"
    );

    call_task.abort();
    let _ = call_task.await;
}

#[::tokio::test(flavor = "current_thread")]
async fn serve_io_with_shutdown_local_arena_pool_and_channel_from_io() {
    let local = LocalSet::new();
    local
        .run_until(async {
            let (server_io, client_io) = duplex(64 * 1024);
            let (entered_tx, entered_rx) = oneshot::channel();
            let (release_tx, release_rx) = oneshot::channel();
            let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();

            let inits = Rc::new(Cell::new(0_usize));
            let resets = Rc::new(Cell::new(0_usize));
            let inits_c = Rc::clone(&inits);
            let resets_c = Rc::clone(&resets);
            let pool = Rc::new(LocalArenaPool::new(
                move || {
                    inits_c.set(inits_c.get() + 1);
                    Bump::new()
                },
                move |b: &mut Bump| {
                    resets_c.set(resets_c.get() + 1);
                    b.reset();
                },
            ));
            let pool_check = Rc::clone(&pool);

            let server = Server::builder()
                .local()
                .request_allocator_provider(pool)
                .add_service(ArenaPoolService {
                    entered: Mutex::new(Some(entered_tx)),
                    release: Mutex::new(Some(release_rx)),
                })
                .build();

            let serve_task = task::spawn_local(async move {
                h2::serve_io_with_shutdown(&server, server_io, async move {
                    let _ = shutdown_rx.await;
                })
                .await
            });

            let channel = Channel::from_io(client_io).await.expect("Channel::from_io");
            let inflight_channel = channel.clone();
            let inflight = task::spawn_local(async move {
                inflight_channel
                    .call_unary::<Task<Global>, Task<Global>>(
                        GATED_PATH,
                        Request::new(make_task(Global, "local", "graceful")),
                        Global,
                    )
                    .await
            });

            timeout(Duration::from_secs(5), entered_rx)
                .await
                .expect("entered timeout")
                .expect("entered");

            shutdown_tx.send(()).expect("shutdown");
            sleep(Duration::from_millis(20)).await;
            assert!(
                !serve_task.is_finished(),
                "serve_io_with_shutdown exited before in-flight RPC completed"
            );

            // Release the in-flight RPC and verify graceful shutdown drains it
            // cleanly before exiting.
            release_tx.send(()).expect("release");
            let reply = timeout(Duration::from_secs(5), inflight)
                .await
                .expect("inflight timeout")
                .expect("inflight join")
                .expect("inflight ok")
                .into_body();
            assert_eq!(reply.owner_id().unwrap_or_default(), "local");
            assert_eq!(reply.title().unwrap_or_default(), "graceful");

            timeout(Duration::from_secs(5), serve_task)
                .await
                .expect("serve_io_with_shutdown drain timeout")
                .expect("serve task join")
                .expect("serve_io_with_shutdown ok");

            // After graceful shutdown finishes, new RPCs on the channel fail.
            let after_err = channel
                .call_unary::<Task<Global>, Task<Global>>(
                    ECHO_PATH,
                    Request::new(make_task(Global, "after", "rejected")),
                    Global,
                )
                .await
                .expect_err("expected post-shutdown RPC failure");
            assert!(!after_err.is_ok());

            assert_eq!(inits.get(), 1);
            assert_eq!(resets.get(), 1);
            assert_eq!(pool_check.idle_len(), 1);
        })
        .await;
}
