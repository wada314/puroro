//! HTTP/2 flow-control backpressure and early-response handling.
//!
//! `h2::SendStream::send_data` buffers unboundedly inside `h2` when called
//! without reserving capacity. These tests verify that:
//! 1. With a 1KiB peer window and no `release_capacity`, both client and server
//!    bidi sends block on `WINDOW_UPDATE` (backpressure reaches the outbound
//!    stream instead of draining every message into `h2`'s internal buffer).
//! 2. Once the peer reads and releases capacity, the remaining frames arrive
//!    and the RPC stays healthy (and finishes with `grpc-status: 0` trailers).
//! 3. Large requests on unary, server-streaming, and client-streaming still
//!    observe an early server gRPC error status without stalling or losing the
//!    status to a flow-control/reset error.

use ::allocator_api2::alloc::Global;
use ::bytes::Bytes;
use ::futures::channel::mpsc;
use ::futures::stream::{self, StreamExt as _};
use ::h2::RecvStream;
use ::h2::client::Builder as ClientBuilder;
use ::h2::server::{Builder as ServerBuilder, SendResponse};
use ::http::{HeaderMap, HeaderValue, Request as HttpRequest, Response as HttpResponse, header};
use ::puroro::{Message, StringMut as _};
use ::puroro_rpc::codegen::{Service, invoke_bidi, invoke_unimplemented};
use ::puroro_rpc::h2::{self, Channel};
use ::puroro_rpc::transport::{ByteChunkStream, ResponseWriter};
use ::puroro_rpc::{Code, Metadata, Request, Response, Server, Status};
use ::puroro_sample_generated::{Point, Task};
use ::std::future::poll_fn;
use ::std::net::SocketAddr;
use ::std::sync::atomic::{AtomicUsize, Ordering};
use ::std::sync::{Arc, Mutex};
use ::std::time::{Duration, Instant};
use ::tokio::net::{TcpListener, TcpStream};
use ::tokio::sync::oneshot;
use ::tokio::time::timeout;

const WINDOW: u32 = 1024;
const BIDI_PATH: &str = "/sample.PointEcho/Bidi";
const UNARY_PATH: &str = "/sample.TaskService/EarlyError";
const STREAM_PATH: &str = "/sample.TaskService/EarlyErrorStream";
const CLIENT_STREAM_PATH: &str = "/sample.PointEcho/EarlyErrorSum";
const LATER_X: i32 = 4242;
const LATER_Y: i32 = 7;

fn point(x: i32, y: i32) -> Point<Global> {
    let mut message = Point::new();
    *message.x_mut() = x;
    *message.y_mut() = y;
    message
}

fn large_task() -> Task<Global> {
    let mut task = Task::new();
    // Exceed the 65,535-byte default HTTP/2 initial stream window so the client
    // is guaranteed to hit flow control even before the peer's SETTINGS frame
    // shrinks the window to `WINDOW`.
    task.title_mut().set(&"x".repeat(70 * 1024));
    task
}

fn frame_len(x: i32, y: i32) -> usize {
    let mut payload = Vec::new();
    Message::encode(&point(x, y), &mut payload);
    5 + payload.len()
}

fn filler_count() -> usize {
    let one = frame_len(1, 1);
    // Plenty of frames past the 1KiB window so backpressure must stall the
    // producer well before the final `later` message is pulled.
    (WINDOW as usize / one) + 16
}

fn complete_points(buf: &[u8]) -> Vec<(i32, i32)> {
    let mut index = 0;
    let mut points = Vec::new();
    while buf.len().saturating_sub(index) >= 5 {
        if buf[index] != 0 {
            break;
        }
        let len = u32::from_be_bytes(buf[index + 1..index + 5].try_into().expect("len")) as usize;
        let total = 5 + len;
        if buf.len() - index < total {
            break;
        }
        let payload = &buf[index + 5..index + total];
        let mut message = Point::new();
        Message::merge_from(&mut message, &mut &payload[..]).expect("decode point");
        points.push((message.x(), message.y()));
        index += total;
    }
    points
}

fn has_later(buf: &[u8]) -> bool {
    complete_points(buf)
        .into_iter()
        .any(|(x, y)| x == LATER_X && y == LATER_Y)
}

/// Read what is already buffered. Do not release window.
async fn take_without_release(body: &mut RecvStream, buf: &mut Vec<u8>) -> Result<(), ::h2::Error> {
    let started = Instant::now();
    loop {
        match timeout(Duration::from_millis(50), body.data()).await {
            Ok(Some(Ok(chunk))) => buf.extend_from_slice(&chunk),
            Ok(Some(Err(err))) => return Err(err),
            Ok(None) => return Ok(()),
            Err(_) => {
                if !buf.is_empty() || started.elapsed() > Duration::from_secs(1) {
                    return Ok(());
                }
            }
        }
    }
}

async fn read_until_later(body: &mut RecvStream, buf: &mut Vec<u8>) {
    let started = Instant::now();
    loop {
        if has_later(buf) {
            return;
        }
        if started.elapsed() > Duration::from_secs(2) {
            panic!(
                "later message did not arrive after the peer read ({} bytes)",
                buf.len()
            );
        }
        match timeout(Duration::from_millis(200), body.data()).await {
            Ok(Some(Ok(chunk))) => {
                let len = chunk.len();
                buf.extend_from_slice(&chunk);
                body.flow_control().release_capacity(len).expect("release");
            }
            Ok(Some(Err(err))) => {
                panic!("stream ended with error before the later message: {err}")
            }
            Ok(None) => panic!("stream ended before the later message"),
            Err(_) => {}
        }
    }
}

fn build_flood_messages() -> Vec<Result<Point<Global>, Status>> {
    let mut messages = Vec::with_capacity(filler_count() + 1);
    for _ in 0..filler_count() {
        messages.push(Ok(point(1, 1)));
    }
    messages.push(Ok(point(LATER_X, LATER_Y)));
    messages
}

fn send_early_error_trailers(mut respond: SendResponse<Bytes>, code: Code, message: &str) {
    let response = HttpResponse::builder()
        .status(200)
        .header(header::CONTENT_TYPE, "application/grpc")
        .body(())
        .expect("response");
    let mut send = respond.send_response(response, false).expect("headers");
    let mut trailers = HeaderMap::new();
    trailers.insert(
        "grpc-status",
        HeaderValue::from_str(&(code as i32).to_string()).expect("status header"),
    );
    trailers.insert(
        "grpc-message",
        HeaderValue::from_str(message).expect("message header"),
    );
    send.send_trailers(trailers).expect("trailers");
}

struct FloodService {
    pulled: Arc<AtomicUsize>,
    drained: Mutex<Option<oneshot::Sender<()>>>,
}

impl Service<Global> for FloodService {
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
        let messages = build_flood_messages();
        let pulled = Arc::clone(&self.pulled);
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
                let mut inbound = request.into_body();
                ::tokio::spawn(async move {
                    while inbound.next().await.is_some() {}
                    if let Some(drained) = drained {
                        let _ = drained.send(());
                    }
                });
                let response_stream = stream::iter(messages).inspect(move |_| {
                    pulled.fetch_add(1, Ordering::SeqCst);
                });
                Ok(Response::new(response_stream))
            },
        )
        .await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bidi_request_survives_full_send_window() {
    let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let (ready_tx, ready_rx) = oneshot::channel::<()>();
    let (got_tx, got_rx) = oneshot::channel::<()>();
    let (done_tx, done_rx) = oneshot::channel::<()>();

    let messages = build_flood_messages();
    let total = messages.len();
    let pulled = Arc::new(AtomicUsize::new(0));
    let pulled_server = Arc::clone(&pulled);

    let server = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        let mut builder = ServerBuilder::new();
        builder.initial_window_size(WINDOW);
        let mut conn = builder.handshake::<_, Bytes>(tcp).await.expect("handshake");
        let (request, mut respond) = conn.accept().await.expect("stream").expect("request");
        let mut body = request.into_body();
        let response = HttpResponse::builder()
            .status(200)
            .header(header::CONTENT_TYPE, "application/grpc")
            .body(())
            .expect("response");
        let send = respond.send_response(response, false).expect("headers");
        ::tokio::spawn(async move {
            let _ = poll_fn(|cx| conn.poll_closed(cx)).await;
        });

        ready_rx.await.expect("client ready");

        let mut buf = Vec::new();
        take_without_release(&mut body, &mut buf)
            .await
            .unwrap_or_else(|err| panic!("request stream errored while held: {err}"));
        assert!(
            !buf.is_empty(),
            "nothing arrived before the peer read; the request send did not start"
        );
        assert!(
            buf.len() <= WINDOW as usize,
            "delivered {} bytes before a window update",
            buf.len()
        );
        assert!(
            !has_later(&buf),
            "later request arrived before the peer read"
        );
        let pulled_before = pulled_server.load(Ordering::SeqCst);
        assert!(
            pulled_before < total,
            "backpressure did not stall the request stream: pulled {pulled_before}/{total} before WINDOW_UPDATE"
        );

        body.flow_control()
            .release_capacity(buf.len())
            .expect("release");
        read_until_later(&mut body, &mut buf).await;
        assert_eq!(
            pulled_server.load(Ordering::SeqCst),
            total,
            "all queued request messages should have been pulled after WINDOW_UPDATE"
        );
        got_tx.send(()).expect("later request arrived");
        // Stay up until the client has checked the response is still open.
        // Dropping `send` here would reset the stream first.
        let _response_open = send;
        let _ = done_rx.await;
        drop(_response_open);
    };

    let client = async move {
        let client = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");
        let (req_tx, req_rx) = mpsc::unbounded::<Result<Point<Global>, Status>>();
        let req_stream = req_rx.inspect(move |_| {
            pulled.fetch_add(1, Ordering::SeqCst);
        });

        let response = client
            .call_bidi::<_, Point<_>, Point<_>>(BIDI_PATH, Request::new(req_stream), Global)
            .await
            .expect("bidi open");
        let mut inbound = response.into_body();

        // Response headers arrived, so the server's SETTINGS(initial_window_size = 1KiB)
        // has already been applied on this HTTP/2 connection before we send DATA.
        for msg in messages {
            req_tx.unbounded_send(msg).expect("queue request");
        }

        // Request stream stays open (`req_tx` held). The peer has not read.
        match timeout(Duration::from_millis(200), inbound.next()).await {
            Err(_) => {}
            Ok(item) => panic!("response ended while the request was still held: {item:?}"),
        }
        ready_tx.send(()).expect("signal");

        got_rx.await.expect("server saw the later request");
        match timeout(Duration::from_millis(150), inbound.next()).await {
            Err(_) => {}
            Ok(item) => panic!("response ended after the peer read, request still held: {item:?}"),
        }
        drop(req_tx);
        let _ = done_tx.send(());
        drop(client);
    };

    ::tokio::join!(server, client);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bidi_response_survives_full_send_window() {
    let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let pulled = Arc::new(AtomicUsize::new(0));
    let pulled_client = Arc::clone(&pulled);
    let total = filler_count() + 1;
    let (drained_tx, drained_rx) = oneshot::channel::<()>();
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(FloodService {
            pulled,
            drained: Mutex::new(Some(drained_tx)),
        })
        .build();

    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        h2::serve_connection(&server, tcp).await.expect("serve");
    };

    let client_task = async move {
        let tcp = TcpStream::connect(addr).await.expect("connect");
        let mut builder = ClientBuilder::new();
        builder.initial_window_size(WINDOW);
        let (mut send_req, conn) = builder.handshake::<_, Bytes>(tcp).await.expect("handshake");
        ::tokio::spawn(async move {
            if let Err(err) = conn.await {
                eprintln!("client connection ended: {err}");
            }
        });
        poll_fn(|cx| send_req.poll_ready(cx)).await.expect("ready");
        let request = HttpRequest::builder()
            .method("POST")
            .uri(BIDI_PATH)
            .header(header::CONTENT_TYPE, "application/grpc")
            .header("te", "trailers")
            .body(())
            .expect("request");
        let (response_fut, mut send) = send_req.send_request(request, false).expect("open");
        let response = response_fut.await.expect("headers");
        assert_eq!(response.status(), 200);
        let mut body = response.into_body();

        let mut buf = Vec::new();
        take_without_release(&mut body, &mut buf)
            .await
            .unwrap_or_else(|err| panic!("response ended while the request was still held: {err}"));
        assert!(
            !buf.is_empty(),
            "no response bytes before the peer read; the response send did not start"
        );
        assert!(
            buf.len() <= WINDOW as usize,
            "delivered {} bytes before a window update",
            buf.len()
        );
        assert!(
            !has_later(&buf),
            "later response arrived before the peer read"
        );
        let pulled_before = pulled_client.load(Ordering::SeqCst);
        assert!(
            pulled_before < total,
            "backpressure did not stall the server response stream: pulled {pulled_before}/{total} before WINDOW_UPDATE"
        );

        body.flow_control()
            .release_capacity(buf.len())
            .expect("release");
        read_until_later(&mut body, &mut buf).await;
        assert_eq!(
            pulled_client.load(Ordering::SeqCst),
            total,
            "all response messages should have been pulled after WINDOW_UPDATE"
        );

        // Drain any remaining DATA and verify OK trailers arrive cleanly.
        while let Some(chunk) = timeout(Duration::from_secs(2), body.data())
            .await
            .expect("response DATA drain timed out")
        {
            let chunk = chunk.expect("response DATA chunk");
            body.flow_control()
                .release_capacity(chunk.len())
                .expect("release");
        }
        let trailers = timeout(Duration::from_secs(2), body.trailers())
            .await
            .expect("trailers timed out")
            .expect("trailers error")
            .expect("missing grpc trailers");
        assert_eq!(
            trailers.get("grpc-status").and_then(|v| v.to_str().ok()),
            Some("0"),
            "expected OK grpc-status trailer"
        );

        // Close the request half cleanly and wait for the server to drain it
        // before tearing down the HTTP/2 connection.
        send.send_data(Bytes::new(), true).expect("half-close");
        drop(send);
        timeout(Duration::from_secs(2), drained_rx)
            .await
            .expect("server request drain timed out")
            .expect("server request drain dropped");
        drop(send_req);
    };

    let ((), ()) = ::tokio::join!(
        async {
            timeout(Duration::from_secs(5), server_task)
                .await
                .expect("server_task timed out");
        },
        client_task,
    );
}

async fn run_unary_early_error(drop_request_body: bool) {
    let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let (done_tx, done_rx) = oneshot::channel::<()>();

    let server = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        let mut builder = ServerBuilder::new();
        builder.initial_window_size(WINDOW);
        let mut conn = builder.handshake::<_, Bytes>(tcp).await.expect("handshake");
        let (request, respond) = conn.accept().await.expect("stream").expect("request");
        let body = request.into_body();
        ::tokio::spawn(async move {
            let _ = poll_fn(|cx| conn.poll_closed(cx)).await;
        });

        send_early_error_trailers(respond, Code::Unimplemented, "unknown method");
        if drop_request_body {
            // Triggers RST_STREAM on the unfinished request stream.
            drop(body);
            let _ = done_rx.await;
        } else {
            // Holds the request stream without releasing capacity (no WINDOW_UPDATE).
            let _held = body;
            let _ = done_rx.await;
            drop(_held);
        }
    };

    let client = async move {
        let client = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");
        let err = timeout(
            Duration::from_secs(2),
            client.call_unary::<Task<Global>, Point<Global>>(
                UNARY_PATH,
                Request::new(large_task()),
                Global,
            ),
        )
        .await
        .expect("unary timed out waiting on flow control")
        .expect_err("expected early server error");
        assert_eq!(err.code(), Code::Unimplemented);
        assert_eq!(err.message(), "unknown method");
        let _ = done_tx.send(());
        drop(client);
    };

    ::tokio::join!(server, client);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unary_large_request_receives_early_error_status() {
    run_unary_early_error(true).await;
    run_unary_early_error(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn server_streaming_large_request_receives_early_error_status() {
    let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let (done_tx, done_rx) = oneshot::channel::<()>();

    let server = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        let mut builder = ServerBuilder::new();
        builder.initial_window_size(WINDOW);
        let mut conn = builder.handshake::<_, Bytes>(tcp).await.expect("handshake");
        let (request, respond) = conn.accept().await.expect("stream").expect("request");
        let _held_body = request.into_body();
        ::tokio::spawn(async move {
            let _ = poll_fn(|cx| conn.poll_closed(cx)).await;
        });

        send_early_error_trailers(respond, Code::PermissionDenied, "denied before body");
        let _ = done_rx.await;
        drop(_held_body);
    };

    let client = async move {
        let client = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");
        let response = timeout(
            Duration::from_secs(2),
            client.call_server_streaming::<Task<Global>, Point<Global>>(
                STREAM_PATH,
                Request::new(large_task()),
                Global,
            ),
        )
        .await
        .expect("server-streaming open timed out")
        .expect("response headers");
        let mut inbound = response.into_body();
        let err = timeout(Duration::from_secs(2), inbound.next())
            .await
            .expect("server-streaming status timed out")
            .expect("expected error item")
            .expect_err("expected PermissionDenied");
        assert_eq!(err.code(), Code::PermissionDenied);
        assert_eq!(err.message(), "denied before body");
        let _ = done_tx.send(());
        drop(client);
    };

    ::tokio::join!(server, client);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_streaming_receives_early_error_while_request_window_full() {
    let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let (done_tx, done_rx) = oneshot::channel::<()>();

    let server = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        let mut builder = ServerBuilder::new();
        builder.initial_window_size(WINDOW);
        let mut conn = builder.handshake::<_, Bytes>(tcp).await.expect("handshake");
        let (request, respond) = conn.accept().await.expect("stream").expect("request");
        let _held_body = request.into_body();
        ::tokio::spawn(async move {
            let _ = poll_fn(|cx| conn.poll_closed(cx)).await;
        });

        send_early_error_trailers(respond, Code::InvalidArgument, "rejected early");
        let _ = done_rx.await;
        drop(_held_body);
    };

    let client = async move {
        let client = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");
        let (_hold_tx, hold_rx) = mpsc::unbounded::<Result<Point<Global>, Status>>();
        let req_stream = stream::iter(build_flood_messages()).chain(hold_rx);

        let err = timeout(
            Duration::from_secs(2),
            client.call_client_streaming::<_, Point<Global>, Point<Global>>(
                CLIENT_STREAM_PATH,
                Request::new(req_stream),
                Global,
            ),
        )
        .await
        .expect("client-streaming timed out waiting on blocked send task")
        .expect_err("expected InvalidArgument");
        assert_eq!(err.code(), Code::InvalidArgument);
        assert_eq!(err.message(), "rejected early");
        let _ = done_tx.send(());
        drop(client);
    };

    ::tokio::join!(server, client);
}
