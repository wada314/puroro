#![cfg(feature = "h2")]
//! Integration tests for HTTP/2 server connection draining, inbound HTTP
//! header validation, and the bounded `h2::serve` worker pool.

use ::allocator_api2::alloc::Global;
use ::bytes::Bytes;
use ::core::future::poll_fn;
use ::core::num::NonZeroUsize;
use ::core::time::Duration;
use ::futures::stream::StreamExt as _;
use ::h2::Ping;
use ::h2::client as h2_client;
use ::http::{HeaderValue, Method, Request as HttpRequest, StatusCode, header};
use ::puroro::{Message, StringMut as _};
use ::puroro_rpc::h2::{self, Channel};
use ::puroro_rpc::{
    ByteChunkStream, Code, Metadata, Request, Response, ResponseWriter, Server, Service, Status,
    decode_frame, encode_frame, invoke_client_streaming, invoke_unary, invoke_unimplemented,
};
use ::puroro_sample_generated::Task;
use ::std::boxed::Box;
use ::std::io::ErrorKind;
use ::std::net::SocketAddr;
use ::std::sync::{Arc, Mutex};
use ::std::thread;
use ::std::vec::Vec;
use ::tokio::io::{self, AsyncReadExt as _, AsyncWriteExt as _};
use ::tokio::net::{TcpListener, TcpStream};
use ::tokio::sync::{Barrier, oneshot};
use ::tokio::time::{sleep, timeout};

const GATED_LARGE_PATH: &str = "/sample.Lifecycle/GatedLarge";
const GATED_CS_PATH: &str = "/sample.Lifecycle/GatedClientStream";
const CHECK_METADATA_PATH: &str = "/sample.Lifecycle/CheckMetadata";
const BARRIER_ECHO_PATH: &str = "/sample.Lifecycle/BarrierEcho";
const LARGE_PAYLOAD_LEN: usize = 128 * 1024;
/// HTTP/2 GOAWAY frame: length=8, type=0x07, flags=0, stream_id=0,
/// last_stream_id=0, error_code=NO_ERROR (0).
const GOAWAY_NO_ERROR_FRAME: [u8; 17] = [
    0x00, 0x00, 0x08, 0x07, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00,
];
const H2_CLIENT_PREFACE_LEN: usize = 24;
const H2_FRAME_HEADER_LEN: usize = 9;

fn task_with_title(title: &str) -> Task<Global> {
    let mut task = Task::new();
    task.title_mut().set(title);
    task
}

fn frame_task(title: &str) -> Bytes {
    let mut payload = Vec::new();
    Message::encode(&task_with_title(title), &mut payload);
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

struct FrameBoundaryState {
    preface_remaining: usize,
    header_filled: usize,
    header: [u8; H2_FRAME_HEADER_LEN],
    payload_remaining: usize,
}

impl FrameBoundaryState {
    fn new() -> Self {
        Self {
            preface_remaining: H2_CLIENT_PREFACE_LEN,
            header_filled: 0,
            header: [0; H2_FRAME_HEADER_LEN],
            payload_remaining: 0,
        }
    }

    fn at_boundary(&self) -> bool {
        self.preface_remaining == 0 && self.header_filled == 0 && self.payload_remaining == 0
    }

    /// Consume a prefix of `data` without crossing a frame boundary, returning
    /// the number of bytes consumed so callers can inject a frame cleanly
    /// between HTTP/2 frames.
    fn consume_until_boundary(&mut self, data: &[u8]) -> usize {
        let mut offset = 0;
        while offset < data.len() {
            if self.preface_remaining > 0 {
                let take = self.preface_remaining.min(data.len() - offset);
                self.preface_remaining -= take;
                offset += take;
                if self.preface_remaining == 0 {
                    return offset;
                }
                continue;
            }
            if self.payload_remaining > 0 {
                let take = self.payload_remaining.min(data.len() - offset);
                self.payload_remaining -= take;
                offset += take;
                if self.payload_remaining == 0 {
                    return offset;
                }
                continue;
            }
            let need = H2_FRAME_HEADER_LEN - self.header_filled;
            let take = need.min(data.len() - offset);
            self.header[self.header_filled..self.header_filled + take]
                .copy_from_slice(&data[offset..offset + take]);
            self.header_filled += take;
            offset += take;
            if self.header_filled == H2_FRAME_HEADER_LEN {
                self.payload_remaining = ((self.header[0] as usize) << 16)
                    | ((self.header[1] as usize) << 8)
                    | (self.header[2] as usize);
                self.header_filled = 0;
                if self.payload_remaining == 0 {
                    return offset;
                }
            }
        }
        offset
    }
}

/// Start a loopback TCP proxy to `server_addr` that injects a client->server
/// `GOAWAY(last_stream_id=0, NO_ERROR)` frame at a clean HTTP/2 frame boundary
/// once `trigger_goaway` resolves, then signals `goaway_sent`.
async fn spawn_goaway_proxy(
    server_addr: SocketAddr,
    mut trigger_goaway: oneshot::Receiver<()>,
    goaway_sent: oneshot::Sender<()>,
) -> SocketAddr {
    let (proxy_listener, proxy_addr) = bind_loopback().await;
    ::tokio::spawn(async move {
        let Ok((client_tcp, _)) = proxy_listener.accept().await else {
            return;
        };
        let Ok(upstream_tcp) = TcpStream::connect(server_addr).await else {
            return;
        };
        let (mut client_read, mut client_write) = client_tcp.into_split();
        let (mut upstream_read, mut upstream_write) = upstream_tcp.into_split();

        let s2c = ::tokio::spawn(async move {
            let _ = io::copy(&mut upstream_read, &mut client_write).await;
        });

        let mut buf = [0u8; 8192];
        let mut framing = FrameBoundaryState::new();
        let mut goaway_pending = false;
        let mut trigger_open = true;
        let mut goaway_sent = Some(goaway_sent);

        loop {
            if goaway_pending && framing.at_boundary() {
                if upstream_write
                    .write_all(&GOAWAY_NO_ERROR_FRAME)
                    .await
                    .is_err()
                    || upstream_write.flush().await.is_err()
                {
                    break;
                }
                goaway_pending = false;
                if let Some(tx) = goaway_sent.take() {
                    let _ = tx.send(());
                }
            }

            let read_res = if trigger_open {
                ::tokio::select! {
                    biased;
                    res = &mut trigger_goaway => {
                        trigger_open = false;
                        if res.is_ok() {
                            goaway_pending = true;
                        }
                        continue;
                    }
                    read_res = client_read.read(&mut buf) => read_res,
                }
            } else {
                client_read.read(&mut buf).await
            };

            let n = match read_res {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            let mut slice = &buf[..n];
            while !slice.is_empty() {
                let step = framing.consume_until_boundary(slice);
                if upstream_write.write_all(&slice[..step]).await.is_err() {
                    break;
                }
                slice = &slice[step..];
                if goaway_pending
                    && framing.at_boundary()
                    && upstream_write
                        .write_all(&GOAWAY_NO_ERROR_FRAME)
                        .await
                        .is_ok()
                    && upstream_write.flush().await.is_ok()
                {
                    goaway_pending = false;
                    if let Some(tx) = goaway_sent.take() {
                        let _ = tx.send(());
                    }
                }
            }
            if upstream_write.flush().await.is_err() {
                break;
            }
        }
        let _ = upstream_write.shutdown().await;
        let _ = s2c.await;
    });
    proxy_addr
}

struct LifecycleService {
    entered: Mutex<Option<oneshot::Sender<()>>>,
    release: Mutex<Option<oneshot::Receiver<()>>>,
    reply_len: usize,
    barrier: Option<Arc<Barrier>>,
}

impl LifecycleService {
    fn gated(
        entered: oneshot::Sender<()>,
        release: oneshot::Receiver<()>,
        reply_len: usize,
    ) -> Self {
        Self {
            entered: Mutex::new(Some(entered)),
            release: Mutex::new(Some(release)),
            reply_len,
            barrier: None,
        }
    }

    fn with_barrier(barrier: Arc<Barrier>) -> Self {
        Self {
            entered: Mutex::new(None),
            release: Mutex::new(None),
            reply_len: 0,
            barrier: Some(barrier),
        }
    }
}

impl Service<Global> for LifecycleService {
    fn handles_path(&self, path: &str) -> bool {
        matches!(
            path,
            GATED_LARGE_PATH | GATED_CS_PATH | CHECK_METADATA_PATH | BARRIER_ECHO_PATH
        )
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
            GATED_LARGE_PATH => {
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
                let reply_len = self.reply_len;
                invoke_unary::<_, Task<_>, Task<_>, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| async move {
                        let req_task = request.into_body();
                        if let Some(tx) = entered {
                            let _ = tx.send(());
                        }
                        if let Some(rx) = release {
                            let _ = rx.await;
                        }
                        let title = if reply_len > 0 {
                            "x".repeat(reply_len)
                        } else {
                            req_task.title().get().to_owned()
                        };
                        Ok(Response::new(task_with_title(&title)))
                    },
                )
                .await
            }
            GATED_CS_PATH => {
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
                invoke_client_streaming::<_, Task<_>, Task<_>, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| async move {
                        let mut inbound = request.into_body();
                        let mut count = 0_usize;
                        if let Some(first) = inbound.next().await {
                            let _task = first?;
                            count += 1;
                        }
                        if let Some(tx) = entered {
                            let _ = tx.send(());
                        }
                        if let Some(rx) = release {
                            let _ = rx.await;
                        }
                        while let Some(item) = inbound.next().await {
                            let _task = item?;
                            count += 1;
                        }
                        Ok(Response::new(task_with_title(&format!("count={count}"))))
                    },
                )
                .await
            }
            CHECK_METADATA_PATH => {
                invoke_unary::<_, Task<_>, Task<_>, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| async move {
                        let headers = request.metadata().as_header_map();
                        if headers.contains_key(header::CONTENT_TYPE) {
                            return Err(Status::new(
                                Code::Internal,
                                "content-type leaked into metadata",
                            ));
                        }
                        if headers.contains_key(header::TE) {
                            return Err(Status::new(Code::Internal, "te leaked into metadata"));
                        }
                        let custom = headers
                            .get("x-custom")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("");
                        Ok(Response::new(task_with_title(custom)))
                    },
                )
                .await
            }
            BARRIER_ECHO_PATH => {
                let barrier = self.barrier.clone();
                invoke_unary::<_, Task<_>, Task<_>, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| async move {
                        if let Some(barrier) = barrier {
                            barrier.wait().await;
                        }
                        Ok(Response::new(request.into_body()))
                    },
                )
                .await
            }
            _ => invoke_unimplemented(path, writer).await,
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn goaway_while_unary_handler_gated_flushes_large_response_intact() {
    let (listener, server_addr) = bind_loopback().await;
    let (entered_tx, entered_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel();
    let (trigger_goaway_tx, trigger_goaway_rx) = oneshot::channel();
    let (goaway_sent_tx, goaway_sent_rx) = oneshot::channel();

    let server = Server::builder()
        .request_allocator(Global)
        .add_service(LifecycleService::gated(
            entered_tx,
            release_rx,
            LARGE_PAYLOAD_LEN,
        ))
        .build();

    let proxy_addr = spawn_goaway_proxy(server_addr, trigger_goaway_rx, goaway_sent_tx).await;

    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        h2::serve_connection(&server, tcp).await
    };

    let client_task = async move {
        let tcp = TcpStream::connect(proxy_addr).await.expect("connect proxy");
        let (mut send_req, mut conn) = h2_client::handshake(tcp).await.expect("handshake");
        let mut ping_pong = conn.ping_pong().expect("ping_pong");
        let conn_task = ::tokio::spawn(conn);

        poll_fn(|cx| send_req.poll_ready(cx)).await.expect("ready");
        let req = HttpRequest::builder()
            .method(Method::POST)
            .uri(GATED_LARGE_PATH)
            .header(header::CONTENT_TYPE, "application/grpc")
            .header("te", "trailers")
            .body(())
            .expect("req");
        let (resp_fut, mut send_stream) = send_req.send_request(req, false).expect("send_request");
        send_stream
            .send_data(frame_task("hello"), true)
            .expect("send_data");

        timeout(Duration::from_secs(5), entered_rx)
            .await
            .expect("entered timeout")
            .expect("entered");

        // Inject GOAWAY, then confirm the server processed it via PING before
        // releasing the handler gate.
        trigger_goaway_tx.send(()).expect("trigger goaway");
        timeout(Duration::from_secs(5), goaway_sent_rx)
            .await
            .expect("goaway_sent timeout")
            .expect("goaway_sent");
        timeout(Duration::from_secs(5), ping_pong.ping(Ping::opaque()))
            .await
            .expect("ping timeout")
            .expect("ping pong");

        release_tx.send(()).expect("release");

        let resp = timeout(Duration::from_secs(5), resp_fut)
            .await
            .expect("resp timeout")
            .expect("resp");
        assert_eq!(resp.status(), StatusCode::OK);
        let mut body = resp.into_body();
        let mut received = Vec::new();
        while let Some(chunk) = timeout(Duration::from_secs(5), body.data())
            .await
            .expect("data timeout")
        {
            let chunk = chunk.expect("chunk");
            let len = chunk.len();
            received.extend_from_slice(&chunk);
            body.flow_control().release_capacity(len).unwrap();
        }
        let trailers = timeout(Duration::from_secs(5), body.trailers())
            .await
            .expect("trailers timeout")
            .expect("trailers")
            .expect("some trailers");
        assert_eq!(trailers.get("grpc-status").unwrap(), "0");

        let payload = decode_frame(&received).expect("decode_frame");
        let reply = Task::<Global>::decode(payload).expect("decode Task");
        assert_eq!(reply.title().get().len(), LARGE_PAYLOAD_LEN);
        assert!(reply.title().get().bytes().all(|b| b == b'x'));

        drop(body);
        drop(send_stream);
        drop(ping_pong);
        drop(send_req);
        let _ = conn_task.await;
    };

    let (server_res, ()) = ::tokio::join!(
        async {
            timeout(Duration::from_secs(5), server_task)
                .await
                .expect("server_task timeout")
        },
        client_task,
    );
    server_res.expect("serve_connection should exit cleanly after GOAWAY drain");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn goaway_while_streaming_request_in_flight_completes_intact() {
    let (listener, server_addr) = bind_loopback().await;
    let (entered_tx, entered_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel();
    let (trigger_goaway_tx, trigger_goaway_rx) = oneshot::channel();
    let (goaway_sent_tx, goaway_sent_rx) = oneshot::channel();

    let server = Server::builder()
        .request_allocator(Global)
        .add_service(LifecycleService::gated(entered_tx, release_rx, 0))
        .build();

    let proxy_addr = spawn_goaway_proxy(server_addr, trigger_goaway_rx, goaway_sent_tx).await;

    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        h2::serve_connection(&server, tcp).await
    };

    let client_task = async move {
        let tcp = TcpStream::connect(proxy_addr).await.expect("connect proxy");
        let (mut send_req, mut conn) = h2_client::handshake(tcp).await.expect("handshake");
        let mut ping_pong = conn.ping_pong().expect("ping_pong");
        let conn_task = ::tokio::spawn(conn);

        poll_fn(|cx| send_req.poll_ready(cx)).await.expect("ready");
        let req = HttpRequest::builder()
            .method(Method::POST)
            .uri(GATED_CS_PATH)
            .header(header::CONTENT_TYPE, "application/grpc")
            .header("te", "trailers")
            .body(())
            .expect("req");
        let (resp_fut, mut send_stream) = send_req.send_request(req, false).expect("send_request");
        // Send message 1 without END_STREAM so `open_bodies` stays active.
        send_stream
            .send_data(frame_task("one"), false)
            .expect("send msg 1");

        timeout(Duration::from_secs(5), entered_rx)
            .await
            .expect("entered timeout")
            .expect("entered");

        // Inject GOAWAY and wait for PING fence while the request body is still open.
        trigger_goaway_tx.send(()).expect("trigger goaway");
        timeout(Duration::from_secs(5), goaway_sent_rx)
            .await
            .expect("goaway_sent timeout")
            .expect("goaway_sent");
        timeout(Duration::from_secs(5), ping_pong.ping(Ping::opaque()))
            .await
            .expect("ping timeout")
            .expect("ping pong");

        // Now send message 2 with END_STREAM and release the handler gate.
        send_stream
            .send_data(frame_task("two"), true)
            .expect("send msg 2");
        release_tx.send(()).expect("release");

        let resp = timeout(Duration::from_secs(5), resp_fut)
            .await
            .expect("resp timeout")
            .expect("resp");
        assert_eq!(resp.status(), StatusCode::OK);
        let mut body = resp.into_body();
        let mut received = Vec::new();
        while let Some(chunk) = timeout(Duration::from_secs(5), body.data())
            .await
            .expect("data timeout")
        {
            let chunk = chunk.expect("chunk");
            let len = chunk.len();
            received.extend_from_slice(&chunk);
            body.flow_control().release_capacity(len).unwrap();
        }
        let trailers = timeout(Duration::from_secs(5), body.trailers())
            .await
            .expect("trailers timeout")
            .expect("trailers")
            .expect("some trailers");
        assert_eq!(trailers.get("grpc-status").unwrap(), "0");

        let payload = decode_frame(&received).expect("decode_frame");
        let reply = Task::<Global>::decode(payload).expect("decode Task");
        assert_eq!(reply.title().get(), "count=2");

        drop(body);
        drop(send_stream);
        drop(ping_pong);
        drop(send_req);
        let _ = conn_task.await;
    };

    let (server_res, ()) = ::tokio::join!(
        async {
            timeout(Duration::from_secs(5), server_task)
                .await
                .expect("server_task timeout")
        },
        client_task,
    );
    server_res.expect("serve_connection should complete cleanly after streaming GOAWAY drain");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_validation_rejects_non_post_and_invalid_content_type_preserving_siblings() {
    let (listener, addr) = bind_loopback().await;
    let (entered_tx, entered_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel();

    let server = Server::builder()
        .request_allocator(Global)
        .add_service(LifecycleService::gated(entered_tx, release_rx, 0))
        .build();

    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        h2::serve_connection(&server, tcp).await
    };

    let client_task = async move {
        let tcp = TcpStream::connect(addr).await.expect("connect");
        let (mut send_req, conn) = h2_client::handshake(tcp).await.expect("handshake");
        let conn_task = ::tokio::spawn(conn);

        // Open sibling stream 1 (valid gated unary request).
        poll_fn(|cx| send_req.poll_ready(cx)).await.expect("ready");
        let sibling_req = HttpRequest::builder()
            .method(Method::POST)
            .uri(GATED_LARGE_PATH)
            .header(header::CONTENT_TYPE, "application/grpc")
            .header("te", "trailers")
            .body(())
            .expect("sibling req");
        let (sibling_resp_fut, mut sibling_send) =
            send_req.send_request(sibling_req, false).expect("sibling");
        sibling_send
            .send_data(frame_task("sibling-ok"), true)
            .expect("sibling data");
        timeout(Duration::from_secs(5), entered_rx)
            .await
            .expect("entered timeout")
            .expect("entered");

        // GET with application/grpc -> 405 Allow: POST
        {
            poll_fn(|cx| send_req.poll_ready(cx)).await.expect("ready");
            let req = HttpRequest::builder()
                .method(Method::GET)
                .uri(CHECK_METADATA_PATH)
                .header(header::CONTENT_TYPE, "application/grpc")
                .body(())
                .expect("req");
            let (resp_fut, _) = send_req.send_request(req, true).expect("get");
            let resp = timeout(Duration::from_secs(5), resp_fut)
                .await
                .expect("get timeout")
                .expect("get resp");
            assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);
            assert_eq!(
                resp.headers()
                    .get(header::ALLOW)
                    .and_then(|v| v.to_str().ok()),
                Some("POST")
            );
            assert!(resp.body().is_end_stream());
        }

        // PUT without content-type -> 405 (method validated before content-type)
        {
            poll_fn(|cx| send_req.poll_ready(cx)).await.expect("ready");
            let req = HttpRequest::builder()
                .method(Method::PUT)
                .uri(CHECK_METADATA_PATH)
                .body(())
                .expect("req");
            let (resp_fut, _) = send_req.send_request(req, true).expect("put");
            let resp = timeout(Duration::from_secs(5), resp_fut)
                .await
                .expect("put timeout")
                .expect("put resp");
            assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);
            assert_eq!(
                resp.headers()
                    .get(header::ALLOW)
                    .and_then(|v| v.to_str().ok()),
                Some("POST")
            );
            assert!(resp.body().is_end_stream());
        }

        // POST without content-type -> 415
        {
            poll_fn(|cx| send_req.poll_ready(cx)).await.expect("ready");
            let req = HttpRequest::builder()
                .method(Method::POST)
                .uri(CHECK_METADATA_PATH)
                .body(())
                .expect("req");
            let (resp_fut, _) = send_req.send_request(req, true).expect("no ct");
            let resp = timeout(Duration::from_secs(5), resp_fut)
                .await
                .expect("no ct timeout")
                .expect("no ct resp");
            assert_eq!(resp.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
            assert!(resp.body().is_end_stream());
        }

        // POST with text/plain and half-open DATA -> 415
        {
            poll_fn(|cx| send_req.poll_ready(cx)).await.expect("ready");
            let req = HttpRequest::builder()
                .method(Method::POST)
                .uri(CHECK_METADATA_PATH)
                .header(header::CONTENT_TYPE, "text/plain")
                .body(())
                .expect("req");
            let (resp_fut, mut send_stream) =
                send_req.send_request(req, false).expect("text/plain");
            send_stream
                .send_data(Bytes::from_static(b"not-grpc"), false)
                .expect("send bad data");
            let resp = timeout(Duration::from_secs(5), resp_fut)
                .await
                .expect("text/plain timeout")
                .expect("text/plain resp");
            assert_eq!(resp.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
            assert!(resp.body().is_end_stream());
        }

        // POST with application/grpc-web -> 415
        {
            poll_fn(|cx| send_req.poll_ready(cx)).await.expect("ready");
            let req = HttpRequest::builder()
                .method(Method::POST)
                .uri(CHECK_METADATA_PATH)
                .header(header::CONTENT_TYPE, "application/grpc-web")
                .body(())
                .expect("req");
            let (resp_fut, _) = send_req.send_request(req, true).expect("grpc-web");
            let resp = timeout(Duration::from_secs(5), resp_fut)
                .await
                .expect("grpc-web timeout")
                .expect("grpc-web resp");
            assert_eq!(resp.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
        }

        // POST with duplicate content-type -> 415
        {
            poll_fn(|cx| send_req.poll_ready(cx)).await.expect("ready");
            let mut req = HttpRequest::builder()
                .method(Method::POST)
                .uri(CHECK_METADATA_PATH)
                .body(())
                .expect("req");
            req.headers_mut().append(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/grpc"),
            );
            req.headers_mut()
                .append(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
            let (resp_fut, _) = send_req.send_request(req, true).expect("dup ct");
            let resp = timeout(Duration::from_secs(5), resp_fut)
                .await
                .expect("dup ct timeout")
                .expect("dup ct resp");
            assert_eq!(resp.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
        }

        // Valid POST with application/grpc+proto, te: trailers, x-custom: hello
        for ct in ["application/grpc+proto", "application/grpc; charset=utf-8"] {
            poll_fn(|cx| send_req.poll_ready(cx)).await.expect("ready");
            let req = HttpRequest::builder()
                .method(Method::POST)
                .uri(CHECK_METADATA_PATH)
                .header(header::CONTENT_TYPE, ct)
                .header(header::TE, "trailers")
                .header("x-custom", "hello")
                .body(())
                .expect("req");
            let (resp_fut, mut send_stream) = send_req.send_request(req, false).expect("valid");
            send_stream
                .send_data(frame_task("ignored"), true)
                .expect("send valid");
            let resp = timeout(Duration::from_secs(5), resp_fut)
                .await
                .expect("valid timeout")
                .expect("valid resp");
            assert_eq!(resp.status(), StatusCode::OK, "content-type: {ct}");
            let mut body = resp.into_body();
            let mut received = Vec::new();
            while let Some(chunk) = body.data().await {
                let chunk = chunk.expect("chunk");
                let len = chunk.len();
                received.extend_from_slice(&chunk);
                body.flow_control().release_capacity(len).unwrap();
            }
            let trailers = body.trailers().await.expect("trailers").expect("some");
            assert_eq!(
                trailers.get("grpc-status").unwrap(),
                "0",
                "content-type: {ct} (metadata leak?)"
            );
            let reply =
                Task::<Global>::decode(decode_frame(&received).expect("frame")).expect("decode");
            assert_eq!(reply.title().get(), "hello");
        }

        // Release gated sibling stream 1 and verify it finishes intact.
        release_tx.send(()).expect("release sibling");
        let resp = timeout(Duration::from_secs(5), sibling_resp_fut)
            .await
            .expect("sibling timeout")
            .expect("sibling resp");
        assert_eq!(resp.status(), StatusCode::OK);
        let mut body = resp.into_body();
        let mut received = Vec::new();
        while let Some(chunk) = body.data().await {
            let chunk = chunk.expect("chunk");
            let len = chunk.len();
            received.extend_from_slice(&chunk);
            body.flow_control().release_capacity(len).unwrap();
        }
        let trailers = body.trailers().await.expect("trailers").expect("some");
        assert_eq!(trailers.get("grpc-status").unwrap(), "0");
        let reply =
            Task::<Global>::decode(decode_frame(&received).expect("frame")).expect("decode");
        assert_eq!(reply.title().get(), "sibling-ok");

        drop(body);
        drop(sibling_send);
        drop(send_req);
        let _ = conn_task.await;
    };

    let (server_res, ()) = ::tokio::join!(
        async {
            timeout(Duration::from_secs(5), server_task)
                .await
                .expect("server_task timeout")
        },
        client_task,
    );
    server_res.expect("serve_connection should exit cleanly");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serve_multiplexes_many_concurrent_tcp_connections_across_worker_pool() {
    let parallelism = thread::available_parallelism()
        .map(NonZeroUsize::get)
        .unwrap_or(1);
    let conn_count = parallelism.saturating_mul(2).clamp(8, 64);

    // Reserve an ephemeral port, then spawn `h2::serve` on it. Retry if another
    // process grabs the port in the brief window before `serve` re-binds.
    let (addr, serve_task) = {
        let mut chosen = None;
        for _ in 0..5 {
            let (listener, addr) = bind_loopback().await;
            drop(listener);
            let barrier = Arc::new(Barrier::new(conn_count));
            let server = Server::builder()
                .request_allocator(Global)
                .add_service(LifecycleService::with_barrier(barrier))
                .build();
            let handle = ::tokio::spawn(h2::serve(server, addr));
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
                    Err(e) if e.kind() == ErrorKind::ConnectionRefused => {
                        sleep(Duration::from_millis(10)).await;
                    }
                    Err(_) => break,
                }
            }
            if ready {
                chosen = Some((addr, handle));
                break;
            }
            handle.abort();
            let _ = handle.await;
        }
        chosen.expect("failed to start h2::serve on loopback port")
    };

    let mut handles = Vec::with_capacity(conn_count);
    for i in 0..conn_count {
        handles.push(::tokio::spawn(async move {
            let channel = Channel::connect(format!("http://{addr}"))
                .await
                .expect("connect");
            let expected = format!("conn-{i}");
            let reply = channel
                .call_unary::<Task<Global>, Task<Global>>(
                    BARRIER_ECHO_PATH,
                    Request::new(task_with_title(&expected)),
                    Global,
                )
                .await
                .expect("barrier unary")
                .into_body();
            assert_eq!(reply.title().get(), expected);

            // Follow-up RPC on the same connection confirms it stays healthy.
            let follow_up = channel
                .call_unary::<Task<Global>, Task<Global>>(
                    CHECK_METADATA_PATH,
                    Request::new(task_with_title("ignored")),
                    Global,
                )
                .await
                .expect("follow-up unary")
                .into_body();
            assert_eq!(follow_up.title().get(), "");
            drop(channel);
        }));
    }

    timeout(Duration::from_secs(10), async {
        for handle in handles {
            handle.await.expect("client task panicked");
        }
    })
    .await
    .expect("concurrent connections timed out waiting on barrier");

    serve_task.abort();
    let _ = serve_task.await;
}
