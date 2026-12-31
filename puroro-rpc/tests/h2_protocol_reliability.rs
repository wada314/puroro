//! Protocol interoperability, error mapping, percent-encoding, inbound flow
//! control, `max_decoding_message_size`, `max_encoding_message_size`, and
//! `conn_mux` stream-cleanup tests.

use ::allocator_api2::alloc::Global;
use ::bytes::Bytes;
use ::core::future::poll_fn;
use ::core::pin::Pin;
use ::core::sync::atomic::{AtomicUsize, Ordering};
use ::core::task::{Context, Poll};
use ::core::time::Duration;
use ::futures::Stream;
use ::futures::channel::mpsc;
use ::futures::stream::{self, StreamExt as _};
use ::h2::client as h2_client;
use ::h2::server as h2_server;
use ::http::{Method, Request as HttpRequest, Response as HttpResponse, StatusCode, header};
use ::puroro::{Message, StringMut as _};
use ::puroro_rpc::codegen::{
    Service, invoke_bidi, invoke_client_streaming, invoke_server_streaming, invoke_unary,
    invoke_unimplemented,
};
use ::puroro_rpc::h2::{self, Channel};
use ::puroro_rpc::transport::{ByteChunkStream, ResponseWriter, encode_frame};
use ::puroro_rpc::{
    Code, DEFAULT_MAX_DECODING_MESSAGE_SIZE, DEFAULT_MAX_ENCODING_MESSAGE_SIZE, Metadata, Request,
    Response, Server, Status,
};
use ::puroro_sample_generated::{Point, Task};
use ::std::boxed::Box;
use ::std::net::SocketAddr;
use ::std::sync::{Arc, Mutex};
use ::std::vec::Vec;
use ::tokio::net::{TcpListener, TcpStream};
use ::tokio::sync::oneshot;
use ::tokio::time::{sleep, timeout};

const ECHO_TASK_PATH: &str = "/sample.Reliability/EchoTask";
const STREAM_TASK_PATH: &str = "/sample.Reliability/StreamTask";
const CLIENT_STREAM_TASK_PATH: &str = "/sample.Reliability/ClientStreamTask";
const BIDI_TASK_PATH: &str = "/sample.Reliability/BidiTask";
const ECHO_CS_TASK_PATH: &str = "/sample.Reliability/EchoClientStreamTask";
const ECHO_BIDI_TASK_PATH: &str = "/sample.Reliability/EchoBidiTask";
const FAIL_TASK_PATH: &str = "/sample.Reliability/FailTask";
const FAIL_STREAM_PATH: &str = "/sample.Reliability/FailStream";
const MISSING_PATH: &str = "/sample.Reliability/Missing";

fn task_with_title(title: &str) -> Task<Global> {
    let mut task = Task::new();
    task.owner_id_mut().set("owner");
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

struct ReliabilityService {
    error_message: &'static str,
    pause_gate: Mutex<Option<oneshot::Receiver<()>>>,
    pause_entered: Mutex<Option<oneshot::Sender<()>>>,
}

impl ReliabilityService {
    fn plain() -> Self {
        Self {
            error_message: "handler error",
            pause_gate: Mutex::new(None),
            pause_entered: Mutex::new(None),
        }
    }

    fn with_error(error_message: &'static str) -> Self {
        Self {
            error_message,
            pause_gate: Mutex::new(None),
            pause_entered: Mutex::new(None),
        }
    }

    fn with_bidi_pause(entered: oneshot::Sender<()>, release: oneshot::Receiver<()>) -> Self {
        Self {
            error_message: "handler error",
            pause_gate: Mutex::new(Some(release)),
            pause_entered: Mutex::new(Some(entered)),
        }
    }
}

impl Service<Global> for ReliabilityService {
    fn handles_path(&self, path: &str) -> bool {
        matches!(
            path,
            ECHO_TASK_PATH
                | FAIL_TASK_PATH
                | STREAM_TASK_PATH
                | FAIL_STREAM_PATH
                | CLIENT_STREAM_TASK_PATH
                | BIDI_TASK_PATH
                | ECHO_CS_TASK_PATH
                | ECHO_BIDI_TASK_PATH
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
            ECHO_TASK_PATH => {
                invoke_unary::<_, Task<_>, Task<_>, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| async move { Ok(Response::new(request.into_body())) },
                )
                .await
            }
            FAIL_TASK_PATH => {
                let err_msg = self.error_message;
                invoke_unary::<_, Task<Global>, Task<Global>, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |_request| async move { Err(Status::new(Code::InvalidArgument, err_msg)) },
                )
                .await
            }
            STREAM_TASK_PATH => {
                invoke_server_streaming::<_, Task<_>, Task<_>, _, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| async move {
                        let task = request.into_body();
                        Ok(Response::new(stream::iter(vec![Ok(task)])))
                    },
                )
                .await
            }
            FAIL_STREAM_PATH => {
                let err_msg = self.error_message;
                invoke_server_streaming::<_, Task<_>, Task<_>, _, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| async move {
                        let task = request.into_body();
                        Ok(Response::new(stream::iter(vec![
                            Ok(task),
                            Err(Status::new(Code::Internal, err_msg)),
                        ])))
                    },
                )
                .await
            }
            CLIENT_STREAM_TASK_PATH => {
                let err_msg = self.error_message;
                invoke_client_streaming::<_, Task<_>, Task<_>, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| async move {
                        let mut inbound = request.into_body();
                        let mut count = 0_usize;
                        while let Some(item) = inbound.next().await {
                            let task = item?;
                            if task.title().unwrap_or_default() == "fail" {
                                return Err(Status::new(Code::FailedPrecondition, err_msg));
                            }
                            count += 1;
                        }
                        Ok(Response::new(task_with_title(&format!("count={count}"))))
                    },
                )
                .await
            }
            BIDI_TASK_PATH => {
                let entered = self
                    .pause_entered
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .take();
                let gate = self
                    .pause_gate
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .take();
                invoke_bidi::<_, Task<_>, Task<_>, _, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| async move {
                        let response_stream = stream::once(async move {
                            if let Some(tx) = entered {
                                let _ = tx.send(());
                            }
                            if let Some(rx) = gate {
                                let _ = rx.await;
                            }
                            let mut inbound = request.into_body();
                            let mut count = 0_usize;
                            while let Some(item) = inbound.next().await {
                                let _task = item?;
                                count += 1;
                            }
                            Ok(task_with_title(&format!("count={count}")))
                        });
                        Ok(Response::new(response_stream))
                    },
                )
                .await
            }
            ECHO_CS_TASK_PATH => {
                invoke_client_streaming::<_, Task<_>, Task<_>, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| async move {
                        let mut inbound = request.into_body();
                        let last = inbound.next().await.transpose()?.unwrap_or_default();
                        while inbound.next().await.is_some() {}
                        Ok(Response::new(last))
                    },
                )
                .await
            }
            ECHO_BIDI_TASK_PATH => {
                invoke_bidi::<_, Task<_>, Task<_>, _, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| async move {
                        let mut inbound = request.into_body();
                        let first = inbound.next().await.transpose()?.unwrap_or_default();
                        while inbound.next().await.is_some() {}
                        Ok(Response::new(stream::iter(vec![Ok(first)])))
                    },
                )
                .await
            }
            _ => invoke_unimplemented(path, writer).await,
        }
    }
}

#[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn trailers_only_non_ok_across_all_four_rpc_shapes() {
    let (listener, addr) = bind_loopback().await;
    // "100% 拒否\n詳細\tend" percent-encoded in gRPC trailer/header form.
    let encoded_msg = "100%25%20%E6%8B%92%E5%90%A6%0A%E8%A9%B3%E7%B4%B0%09end";
    let expected_msg = "100% 拒否\n詳細\tend";

    let server = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        let mut conn = h2_server::handshake(tcp).await.expect("handshake");
        for _ in 0..4 {
            let (request, mut respond) = conn.accept().await.expect("accept ok").expect("request");
            drop(request);
            let response = HttpResponse::builder()
                .status(200)
                .header(header::CONTENT_TYPE, "application/grpc")
                .header("grpc-status", "7")
                .header("grpc-message", encoded_msg)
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
        let channel = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");

        let err = channel
            .call_unary::<Point<Global>, Point<Global>>(
                "/s/Unary",
                Request::new(point(1, 2)),
                Global,
            )
            .await
            .expect_err("unary error");
        assert_eq!(err.code(), Code::PermissionDenied);
        assert_eq!(err.message(), expected_msg);

        let err = channel
            .call_server_streaming::<Point<Global>, Point<Global>>(
                "/s/ServerStream",
                Request::new(point(1, 2)),
                Global,
            )
            .await
            .expect_err("server-streaming error");
        assert_eq!(err.code(), Code::PermissionDenied);
        assert_eq!(err.message(), expected_msg);

        let err = channel
            .call_client_streaming::<_, Point<Global>, Point<Global>>(
                "/s/ClientStream",
                Request::new(stream::iter(vec![Ok(point(1, 2))])),
                Global,
            )
            .await
            .expect_err("client-streaming error");
        assert_eq!(err.code(), Code::PermissionDenied);
        assert_eq!(err.message(), expected_msg);

        let (_tx, rx) = mpsc::unbounded::<Result<Point<Global>, Status>>();
        let err = channel
            .call_bidi::<_, Point<Global>, Point<Global>>("/s/Bidi", Request::new(rx), Global)
            .await
            .expect_err("bidi error");
        assert_eq!(err.code(), Code::PermissionDenied);
        assert_eq!(err.message(), expected_msg);

        drop(channel);
    };

    ::tokio::join!(server, client);
}

#[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn trailers_only_ok_on_streaming_calls_yields_empty_stream() {
    let (listener, addr) = bind_loopback().await;

    let server = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        let mut conn = h2_server::handshake(tcp).await.expect("handshake");
        for _ in 0..2 {
            let (request, mut respond) = conn.accept().await.expect("accept ok").expect("request");
            drop(request);
            let response = HttpResponse::builder()
                .status(200)
                .header(header::CONTENT_TYPE, "application/grpc")
                .header("grpc-status", "0")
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
        let channel = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");

        let mut ss = channel
            .call_server_streaming::<Point<Global>, Point<Global>>(
                "/s/ServerStream",
                Request::new(point(1, 2)),
                Global,
            )
            .await
            .expect("server-streaming ok")
            .into_body();
        assert!(
            timeout(Duration::from_secs(2), ss.next())
                .await
                .expect("ss timeout")
                .is_none()
        );

        let (req_tx, req_rx) = mpsc::unbounded::<Result<Point<Global>, Status>>();
        let mut bidi = channel
            .call_bidi::<_, Point<Global>, Point<Global>>("/s/Bidi", Request::new(req_rx), Global)
            .await
            .expect("bidi ok")
            .into_body();
        // Even with `req_tx` held open, Trailers-Only OK ends the response stream.
        assert!(
            timeout(Duration::from_secs(2), bidi.next())
                .await
                .expect("bidi timeout")
                .is_none()
        );
        drop(req_tx);
        drop(channel);
    };

    ::tokio::join!(server, client);
}

#[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn server_emits_single_frame_trailers_only_for_empty_errors() {
    let (listener, addr) = bind_loopback().await;
    let err_msg = "100% 日本語エラー\n行2\t終わり";
    let server = Server::builder()
        .request_allocator(Global)
        .max_decoding_message_size(256)
        .add_service(ReliabilityService::with_error(err_msg))
        .build();

    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        h2::serve_connection(&server, tcp).await.expect("serve");
    };

    let client_task = async move {
        let tcp = TcpStream::connect(addr).await.expect("connect");
        let (mut send_req, conn) = h2_client::handshake(tcp).await.expect("handshake");
        ::tokio::spawn(async move {
            let _ = conn.await;
        });

        let cases = [
            (MISSING_PATH, frame_task("ok"), "12", None),
            (
                FAIL_TASK_PATH,
                frame_task("ok"),
                "3",
                Some(
                    "100%25 %E6%97%A5%E6%9C%AC%E8%AA%9E%E3%82%A8%E3%83%A9%E3%83%BC%0A%E8%A1%8C2%09%E7%B5%82%E3%82%8F%E3%82%8A",
                ),
            ),
            (ECHO_TASK_PATH, frame_task(&"a".repeat(512)), "8", None),
        ];

        for (path, body_bytes, expected_status, expected_encoded_msg) in cases {
            poll_fn(|cx| send_req.poll_ready(cx)).await.expect("ready");
            let req = HttpRequest::builder()
                .method(Method::POST)
                .uri(path)
                .header(header::CONTENT_TYPE, "application/grpc")
                .header("te", "trailers")
                .body(())
                .expect("request");
            let (resp_fut, mut send_stream) = send_req.send_request(req, false).expect("open");
            send_stream.send_data(body_bytes, true).expect("send");

            let resp = resp_fut.await.expect("response headers");
            assert_eq!(resp.status(), StatusCode::OK);
            assert!(
                resp.body().is_end_stream(),
                "{path}: expected single-frame Trailers-Only response (END_STREAM on initial HEADERS)"
            );
            assert_eq!(
                resp.headers()
                    .get("grpc-status")
                    .and_then(|v| v.to_str().ok()),
                Some(expected_status),
                "{path}: grpc-status mismatch"
            );
            if let Some(expected_msg) = expected_encoded_msg {
                assert_eq!(
                    resp.headers()
                        .get("grpc-message")
                        .and_then(|v| v.to_str().ok()),
                    Some(expected_msg),
                    "{path}: grpc-message encoding mismatch"
                );
            }
        }
        drop(send_req);
    };

    ::tokio::join!(server_task, client_task);
}

#[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_status_invalid_content_type_and_missing_trailers_map_to_grpc_errors() {
    let (listener, addr) = bind_loopback().await;

    let server = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        let mut conn = h2_server::handshake(tcp).await.expect("handshake");

        // 1-2: HTTP 404 (unary + server-streaming)
        for _ in 0..2 {
            let (_req, mut respond) = conn.accept().await.unwrap().unwrap();
            let resp = HttpResponse::builder()
                .status(StatusCode::NOT_FOUND)
                .header(header::CONTENT_TYPE, "text/plain")
                .body(())
                .unwrap();
            let mut send = respond.send_response(resp, false).unwrap();
            send.send_data(Bytes::from_static(b"not found"), true)
                .unwrap();
        }
        // 3: HTTP 503
        {
            let (_req, mut respond) = conn.accept().await.unwrap().unwrap();
            let resp = HttpResponse::builder()
                .status(StatusCode::SERVICE_UNAVAILABLE)
                .body(())
                .unwrap();
            respond.send_response(resp, true).unwrap();
        }
        // 4: HTTP 401
        {
            let (_req, mut respond) = conn.accept().await.unwrap().unwrap();
            let resp = HttpResponse::builder()
                .status(StatusCode::UNAUTHORIZED)
                .body(())
                .unwrap();
            respond.send_response(resp, true).unwrap();
        }
        // 5: HTTP 400
        {
            let (_req, mut respond) = conn.accept().await.unwrap().unwrap();
            let resp = HttpResponse::builder()
                .status(StatusCode::BAD_REQUEST)
                .body(())
                .unwrap();
            respond.send_response(resp, true).unwrap();
        }
        // 6-7: HTTP 200 with non-gRPC content-type (unary + server-streaming)
        for _ in 0..2 {
            let (_req, mut respond) = conn.accept().await.unwrap().unwrap();
            let resp = HttpResponse::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "text/plain")
                .body(())
                .unwrap();
            let mut send = respond.send_response(resp, false).unwrap();
            send.send_data(Bytes::from_static(b"plain text"), true)
                .unwrap();
        }
        // 8-10: HTTP 200 application/grpc, valid frame, END_STREAM with no trailers (unary, server-streaming, bidi)
        for _ in 0..3 {
            let (_req, mut respond) = conn.accept().await.unwrap().unwrap();
            let resp = HttpResponse::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/grpc")
                .body(())
                .unwrap();
            let mut send = respond.send_response(resp, false).unwrap();
            send.send_data(frame_task("hello"), true).unwrap();
        }

        while let Some(res) = conn.accept().await {
            if res.is_err() {
                break;
            }
        }
    };

    let client = async move {
        let channel = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");

        let err = channel
            .call_unary::<Task<Global>, Task<Global>>(
                ECHO_TASK_PATH,
                Request::new(task_with_title("a")),
                Global,
            )
            .await
            .expect_err("404 unary");
        assert_eq!(err.code(), Code::Unimplemented);

        let err = channel
            .call_server_streaming::<Task<Global>, Task<Global>>(
                STREAM_TASK_PATH,
                Request::new(task_with_title("a")),
                Global,
            )
            .await
            .expect_err("404 stream");
        assert_eq!(err.code(), Code::Unimplemented);

        for (expected, label) in [
            (Code::Unavailable, "503"),
            (Code::Unauthenticated, "401"),
            (Code::Internal, "400"),
        ] {
            let err = channel
                .call_unary::<Task<Global>, Task<Global>>(
                    ECHO_TASK_PATH,
                    Request::new(task_with_title("a")),
                    Global,
                )
                .await
                .expect_err(label);
            assert_eq!(err.code(), expected, "{label}");
        }

        let err = channel
            .call_unary::<Task<Global>, Task<Global>>(
                ECHO_TASK_PATH,
                Request::new(task_with_title("a")),
                Global,
            )
            .await
            .expect_err("text/plain unary");
        assert_eq!(err.code(), Code::Unknown);

        let err = channel
            .call_server_streaming::<Task<Global>, Task<Global>>(
                STREAM_TASK_PATH,
                Request::new(task_with_title("a")),
                Global,
            )
            .await
            .expect_err("text/plain stream");
        assert_eq!(err.code(), Code::Unknown);

        let err = channel
            .call_unary::<Task<Global>, Task<Global>>(
                ECHO_TASK_PATH,
                Request::new(task_with_title("a")),
                Global,
            )
            .await
            .expect_err("missing trailers unary");
        assert_eq!(err.code(), Code::Unknown);

        let mut ss = channel
            .call_server_streaming::<Task<Global>, Task<Global>>(
                STREAM_TASK_PATH,
                Request::new(task_with_title("a")),
                Global,
            )
            .await
            .expect("headers")
            .into_body();
        assert_eq!(
            ss.next()
                .await
                .unwrap()
                .unwrap()
                .title()
                .unwrap_or_default(),
            "hello"
        );
        let err = ss.next().await.unwrap().expect_err("missing trailers ss");
        assert_eq!(err.code(), Code::Unknown);

        let (tx, rx) = mpsc::unbounded::<Result<Task<Global>, Status>>();
        let mut bidi = channel
            .call_bidi::<_, Task<Global>, Task<Global>>(BIDI_TASK_PATH, Request::new(rx), Global)
            .await
            .expect("headers")
            .into_body();
        assert_eq!(
            bidi.next()
                .await
                .unwrap()
                .unwrap()
                .title()
                .unwrap_or_default(),
            "hello"
        );
        let err = bidi
            .next()
            .await
            .unwrap()
            .expect_err("missing trailers bidi");
        assert_eq!(err.code(), Code::Unknown);

        drop(tx);
        drop(channel);
    };

    ::tokio::join!(server, client);
}

#[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn grpc_message_percent_encoding_round_trip_in_trailers() {
    let (listener, addr) = bind_loopback().await;
    let err_msg = "100% 失敗\n次の行\tタブ";
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(ReliabilityService::with_error(err_msg))
        .build();

    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        h2::serve_connection(&server, tcp).await.expect("serve");
    };

    let client_task = async move {
        let channel = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");

        let err = channel
            .call_unary::<Task<Global>, Task<Global>>(
                FAIL_TASK_PATH,
                Request::new(task_with_title("req")),
                Global,
            )
            .await
            .expect_err("unary error");
        assert_eq!(err.code(), Code::InvalidArgument);
        assert_eq!(err.message(), err_msg);

        let err = channel
            .call_client_streaming::<_, Task<Global>, Task<Global>>(
                CLIENT_STREAM_TASK_PATH,
                Request::new(stream::iter(vec![Ok(task_with_title("fail"))])),
                Global,
            )
            .await
            .expect_err("client-streaming error");
        assert_eq!(err.code(), Code::FailedPrecondition);
        assert_eq!(err.message(), err_msg);

        let mut stream = channel
            .call_server_streaming::<Task<Global>, Task<Global>>(
                FAIL_STREAM_PATH,
                Request::new(task_with_title("first")),
                Global,
            )
            .await
            .expect("headers")
            .into_body();
        assert_eq!(
            stream
                .next()
                .await
                .unwrap()
                .unwrap()
                .title()
                .unwrap_or_default(),
            "first"
        );
        let err = stream.next().await.unwrap().expect_err("stream error");
        assert_eq!(err.code(), Code::Internal);
        assert_eq!(err.message(), err_msg);

        drop(channel);
    };

    ::tokio::join!(server_task, client_task);
}

#[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn inbound_backpressure_stalls_peer_until_handler_consumes() {
    let (listener, addr) = bind_loopback().await;
    let (entered_tx, entered_rx) = oneshot::channel::<()>();
    let (release_tx, release_rx) = oneshot::channel::<()>();
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(ReliabilityService::with_bidi_pause(entered_tx, release_rx))
        .build();

    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        h2::serve_connection(&server, tcp).await.expect("serve");
    };

    let client_task = async move {
        let channel = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");

        let total = 100_usize;
        let payload = "x".repeat(2048);
        let messages: Vec<Result<Task<Global>, Status>> =
            (0..total).map(|_| Ok(task_with_title(&payload))).collect();
        let pulled = Arc::new(AtomicUsize::new(0));
        let pulled_counter = Arc::clone(&pulled);
        let req_stream = stream::iter(messages).inspect(move |_| {
            pulled_counter.fetch_add(1, Ordering::SeqCst);
        });

        let mut inbound = channel
            .call_bidi::<_, Task<Global>, Task<Global>>(
                BIDI_TASK_PATH,
                Request::new(req_stream),
                Global,
            )
            .await
            .expect("bidi open")
            .into_body();

        entered_rx.await.expect("handler entered");
        sleep(Duration::from_millis(200)).await;
        let pulled_before = pulled.load(Ordering::SeqCst);
        assert!(
            pulled_before < total,
            "inbound backpressure did not stall client producer: pulled {pulled_before}/{total} while handler was paused"
        );

        release_tx.send(()).expect("release handler");
        let reply = timeout(Duration::from_secs(5), inbound.next())
            .await
            .expect("reply timeout")
            .expect("reply item")
            .expect("reply ok");
        assert_eq!(reply.title().unwrap_or_default(), format!("count={total}"));
        assert!(inbound.next().await.is_none());
        assert_eq!(pulled.load(Ordering::SeqCst), total);

        drop(channel);
    };

    ::tokio::join!(server_task, client_task);
}

#[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn multi_window_single_message_succeeds() {
    let (listener, addr) = bind_loopback().await;
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(ReliabilityService::plain())
        .build();

    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        h2::serve_connection(&server, tcp).await.expect("serve");
    };

    let client_task = async move {
        let channel = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");
        let big = "m".repeat(150 * 1024);

        let reply = timeout(
            Duration::from_secs(5),
            channel.call_unary::<Task<Global>, Task<Global>>(
                ECHO_TASK_PATH,
                Request::new(task_with_title(&big)),
                Global,
            ),
        )
        .await
        .expect("unary timeout")
        .expect("unary ok")
        .into_body();
        assert_eq!(reply.title().unwrap_or_default().len(), big.len());

        let mut stream = timeout(
            Duration::from_secs(5),
            channel.call_server_streaming::<Task<Global>, Task<Global>>(
                STREAM_TASK_PATH,
                Request::new(task_with_title(&big)),
                Global,
            ),
        )
        .await
        .expect("stream open timeout")
        .expect("stream open ok")
        .into_body();
        let item = timeout(Duration::from_secs(5), stream.next())
            .await
            .expect("stream item timeout")
            .expect("stream item")
            .expect("stream ok");
        assert_eq!(item.title().unwrap_or_default().len(), big.len());
        assert!(stream.next().await.is_none());

        drop(channel);
    };

    ::tokio::join!(server_task, client_task);
}

#[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn max_decoding_message_size_enforced_on_server_and_client() {
    assert_eq!(DEFAULT_MAX_DECODING_MESSAGE_SIZE, 4 * 1024 * 1024);

    // Buffered Server::handle check (unary + streaming)
    let small_server = Server::builder()
        .request_allocator(Global)
        .max_decoding_message_size(256)
        .add_service(ReliabilityService::plain())
        .build();
    let oversized_frame = frame_task(&"x".repeat(300));
    assert_eq!(
        small_server
            .handle(ECHO_TASK_PATH, Metadata::new(), &oversized_frame)
            .grpc_status_code(),
        Code::ResourceExhausted
    );
    assert_eq!(
        small_server
            .handle(BIDI_TASK_PATH, Metadata::new(), &oversized_frame)
            .grpc_status_code(),
        Code::ResourceExhausted
    );

    // Live h2 server limit check across unary, server-streaming, client-streaming, bidi
    let (listener, addr) = bind_loopback().await;
    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        h2::serve_connection(&small_server, tcp)
            .await
            .expect("serve");
    };
    let client_task = async move {
        let channel = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");

        let err = channel
            .call_unary::<Task<Global>, Task<Global>>(
                ECHO_TASK_PATH,
                Request::new(task_with_title(&"x".repeat(300))),
                Global,
            )
            .await
            .expect_err("unary limit");
        assert_eq!(err.code(), Code::ResourceExhausted);

        let err = channel
            .call_server_streaming::<Task<Global>, Task<Global>>(
                STREAM_TASK_PATH,
                Request::new(task_with_title(&"x".repeat(300))),
                Global,
            )
            .await
            .expect_err("ss limit");
        assert_eq!(err.code(), Code::ResourceExhausted);

        let err = channel
            .call_client_streaming::<_, Task<Global>, Task<Global>>(
                CLIENT_STREAM_TASK_PATH,
                Request::new(stream::iter(vec![Ok(task_with_title(&"x".repeat(300)))])),
                Global,
            )
            .await
            .expect_err("cs limit");
        assert_eq!(err.code(), Code::ResourceExhausted);

        let (tx, rx) = mpsc::unbounded::<Result<Task<Global>, Status>>();
        tx.unbounded_send(Ok(task_with_title(&"x".repeat(300))))
            .unwrap();
        let mut bidi = channel
            .call_bidi::<_, Task<Global>, Task<Global>>(BIDI_TASK_PATH, Request::new(rx), Global)
            .await
            .expect("bidi headers")
            .into_body();
        let err = bidi.next().await.unwrap().expect_err("bidi limit");
        assert_eq!(err.code(), Code::ResourceExhausted);
        drop(tx);
        drop(channel);
    };
    ::tokio::join!(server_task, client_task);

    // Live h2 client limit check across unary, server-streaming, client-streaming, bidi
    let (listener, addr) = bind_loopback().await;
    let big_server = Server::builder()
        .request_allocator(Global)
        .add_service(ReliabilityService::plain())
        .build();
    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        // Client closes after rejecting oversized responses before reading trailers.
        let _ = timeout(
            Duration::from_secs(5),
            h2::serve_connection(&big_server, tcp),
        )
        .await
        .expect("big_server timed out");
    };
    let client_task = async move {
        let channel = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect")
            .max_decoding_message_size(256);

        let err = channel
            .call_unary::<Task<Global>, Task<Global>>(
                ECHO_TASK_PATH,
                Request::new(task_with_title(&"y".repeat(300))),
                Global,
            )
            .await
            .expect_err("client unary limit");
        assert_eq!(err.code(), Code::ResourceExhausted);

        let mut ss = channel
            .call_server_streaming::<Task<Global>, Task<Global>>(
                STREAM_TASK_PATH,
                Request::new(task_with_title(&"y".repeat(300))),
                Global,
            )
            .await
            .expect("client ss headers")
            .into_body();
        let err = ss.next().await.unwrap().expect_err("client ss limit");
        assert_eq!(err.code(), Code::ResourceExhausted);
        drop(ss);

        let err = channel
            .call_client_streaming::<_, Task<Global>, Task<Global>>(
                ECHO_CS_TASK_PATH,
                Request::new(stream::iter(vec![Ok(task_with_title(&"y".repeat(300)))])),
                Global,
            )
            .await
            .expect_err("client cs limit");
        assert_eq!(err.code(), Code::ResourceExhausted);

        let mut bidi = channel
            .call_bidi::<_, Task<Global>, Task<Global>>(
                ECHO_BIDI_TASK_PATH,
                Request::new(stream::iter(vec![Ok(task_with_title(&"y".repeat(300)))])),
                Global,
            )
            .await
            .expect("client bidi headers")
            .into_body();
        let err = bidi.next().await.unwrap().expect_err("client bidi limit");
        assert_eq!(err.code(), Code::ResourceExhausted);
        drop(bidi);
        drop(channel);
    };
    ::tokio::join!(server_task, client_task);
}

#[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn max_encoding_message_size_enforced_on_server_and_client() {
    assert_eq!(DEFAULT_MAX_ENCODING_MESSAGE_SIZE, usize::MAX);

    let title = "z".repeat(120);
    let exact_task = task_with_title(&title);
    let exact_len = Message::encode_to_vec(&exact_task).len();
    let exact_frame = frame_task(&title);
    let small_task = task_with_title("ok");
    assert!(Message::encode_to_vec(&small_task).len() < exact_len);

    // Buffered Server::handle check (unary + bidi)
    let buffered_tight = Server::builder()
        .request_allocator(Global)
        .max_encoding_message_size(exact_len - 1)
        .add_service(ReliabilityService::plain())
        .build();
    assert_eq!(
        buffered_tight
            .handle(ECHO_TASK_PATH, Metadata::new(), &exact_frame)
            .grpc_status_code(),
        Code::ResourceExhausted
    );
    assert_eq!(
        buffered_tight
            .handle(ECHO_BIDI_TASK_PATH, Metadata::new(), &exact_frame)
            .grpc_status_code(),
        Code::ResourceExhausted
    );

    let buffered_exact = Server::builder()
        .request_allocator(Global)
        .max_encoding_message_size(exact_len)
        .add_service(ReliabilityService::plain())
        .build();
    assert_eq!(
        buffered_exact
            .handle(ECHO_TASK_PATH, Metadata::new(), &exact_frame)
            .grpc_status_code(),
        Code::Ok
    );
    assert_eq!(
        buffered_exact
            .handle(ECHO_BIDI_TASK_PATH, Metadata::new(), &exact_frame)
            .grpc_status_code(),
        Code::Ok
    );

    // 1. Live h2 server exact limit succeeds across all 4 RPC shapes and open_bidi.
    let (listener, addr) = bind_loopback().await;
    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        h2::serve_connection(&buffered_exact, tcp)
            .await
            .expect("serve");
    };
    let title_c = title.clone();
    let client_task = async move {
        let channel = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");

        let reply = channel
            .call_unary::<Task<Global>, Task<Global>>(
                ECHO_TASK_PATH,
                Request::new(task_with_title(&title_c)),
                Global,
            )
            .await
            .expect("server exact unary")
            .into_body();
        assert_eq!(reply.title().unwrap_or_default(), title_c);

        let mut ss = channel
            .call_server_streaming::<Task<Global>, Task<Global>>(
                STREAM_TASK_PATH,
                Request::new(task_with_title(&title_c)),
                Global,
            )
            .await
            .expect("server exact ss headers")
            .into_body();
        assert_eq!(
            ss.next()
                .await
                .unwrap()
                .expect("server exact ss")
                .title()
                .unwrap_or_default(),
            title_c
        );
        assert!(ss.next().await.is_none());

        let cs = channel
            .call_client_streaming::<_, Task<Global>, Task<Global>>(
                ECHO_CS_TASK_PATH,
                Request::new(stream::iter(vec![Ok(task_with_title(&title_c))])),
                Global,
            )
            .await
            .expect("server exact cs")
            .into_body();
        assert_eq!(cs.title().unwrap_or_default(), title_c);

        let mut bidi = channel
            .call_bidi::<_, Task<Global>, Task<Global>>(
                ECHO_BIDI_TASK_PATH,
                Request::new(stream::iter(vec![Ok(task_with_title(&title_c))])),
                Global,
            )
            .await
            .expect("server exact bidi headers")
            .into_body();
        assert_eq!(
            bidi.next()
                .await
                .unwrap()
                .expect("server exact bidi")
                .title()
                .unwrap_or_default(),
            title_c
        );
        assert!(bidi.next().await.is_none());

        let (mut tx, resp) = channel
            .open_bidi::<Task<Global>>(ECHO_BIDI_TASK_PATH, Metadata::new(), Global)
            .await
            .expect("server exact open_bidi");
        tx.send(&task_with_title(&title_c))
            .await
            .expect("server exact open_bidi send");
        tx.close().await.expect("server exact open_bidi close");
        let mut inbound = resp.response().await.expect("headers").into_body();
        assert_eq!(
            inbound
                .next()
                .await
                .unwrap()
                .expect("server exact open_bidi item")
                .title()
                .unwrap_or_default(),
            title_c
        );
        assert!(inbound.next().await.is_none());
        drop(inbound);
        drop(channel);
    };
    ::tokio::join!(server_task, client_task);

    // 2. Live h2 server limit - 1 rejects all 4 RPC shapes and open_bidi with ResourceExhausted.
    let (listener, addr) = bind_loopback().await;
    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        h2::serve_connection(&buffered_tight, tcp)
            .await
            .expect("serve");
    };
    let title_c = title.clone();
    let client_task = async move {
        let channel = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");

        let err = channel
            .call_unary::<Task<Global>, Task<Global>>(
                ECHO_TASK_PATH,
                Request::new(task_with_title(&title_c)),
                Global,
            )
            .await
            .expect_err("server tight unary");
        assert_eq!(err.code(), Code::ResourceExhausted);

        let mut ss = channel
            .call_server_streaming::<Task<Global>, Task<Global>>(
                STREAM_TASK_PATH,
                Request::new(task_with_title(&title_c)),
                Global,
            )
            .await
            .expect("server tight ss headers")
            .into_body();
        let err = ss.next().await.unwrap().expect_err("server tight ss");
        assert_eq!(err.code(), Code::ResourceExhausted);
        drop(ss);

        let err = channel
            .call_client_streaming::<_, Task<Global>, Task<Global>>(
                ECHO_CS_TASK_PATH,
                Request::new(stream::iter(vec![Ok(task_with_title(&title_c))])),
                Global,
            )
            .await
            .expect_err("server tight cs");
        assert_eq!(err.code(), Code::ResourceExhausted);

        let mut bidi = channel
            .call_bidi::<_, Task<Global>, Task<Global>>(
                ECHO_BIDI_TASK_PATH,
                Request::new(stream::iter(vec![Ok(task_with_title(&title_c))])),
                Global,
            )
            .await
            .expect("server tight bidi headers")
            .into_body();
        let err = bidi.next().await.unwrap().expect_err("server tight bidi");
        assert_eq!(err.code(), Code::ResourceExhausted);
        drop(bidi);

        let (mut tx, resp) = channel
            .open_bidi::<Task<Global>>(ECHO_BIDI_TASK_PATH, Metadata::new(), Global)
            .await
            .expect("server tight open_bidi");
        tx.send(&task_with_title(&title_c))
            .await
            .expect("send within client limit");
        tx.close().await.expect("close");
        let mut inbound = resp.response().await.expect("headers").into_body();
        let err = inbound
            .next()
            .await
            .unwrap()
            .expect_err("server tight open_bidi");
        assert_eq!(err.code(), Code::ResourceExhausted);
        drop(inbound);
        drop(channel);
    };
    ::tokio::join!(server_task, client_task);

    // 3. Live h2 client exact limit succeeds across all 4 RPC shapes and BidiSender::send.
    let (listener, addr) = bind_loopback().await;
    let unlimited_server = Server::builder()
        .request_allocator(Global)
        .add_service(ReliabilityService::plain())
        .build();
    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        let _ = timeout(
            Duration::from_secs(5),
            h2::serve_connection(&unlimited_server, tcp),
        )
        .await
        .expect("unlimited_server exact timed out");
    };
    let title_c = title.clone();
    let client_task = async move {
        let channel = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect")
            .max_encoding_message_size(exact_len);

        let reply = channel
            .call_unary::<Task<Global>, Task<Global>>(
                ECHO_TASK_PATH,
                Request::new(task_with_title(&title_c)),
                Global,
            )
            .await
            .expect("client exact unary")
            .into_body();
        assert_eq!(reply.title().unwrap_or_default(), title_c);

        let mut ss = channel
            .call_server_streaming::<Task<Global>, Task<Global>>(
                STREAM_TASK_PATH,
                Request::new(task_with_title(&title_c)),
                Global,
            )
            .await
            .expect("client exact ss headers")
            .into_body();
        assert_eq!(
            ss.next()
                .await
                .unwrap()
                .expect("client exact ss")
                .title()
                .unwrap_or_default(),
            title_c
        );
        assert!(ss.next().await.is_none());

        let cs = channel
            .call_client_streaming::<_, Task<Global>, Task<Global>>(
                ECHO_CS_TASK_PATH,
                Request::new(stream::iter(vec![Ok(task_with_title(&title_c))])),
                Global,
            )
            .await
            .expect("client exact cs")
            .into_body();
        assert_eq!(cs.title().unwrap_or_default(), title_c);

        let mut bidi = channel
            .call_bidi::<_, Task<Global>, Task<Global>>(
                ECHO_BIDI_TASK_PATH,
                Request::new(stream::iter(vec![Ok(task_with_title(&title_c))])),
                Global,
            )
            .await
            .expect("client exact bidi headers")
            .into_body();
        assert_eq!(
            bidi.next()
                .await
                .unwrap()
                .expect("client exact bidi")
                .title()
                .unwrap_or_default(),
            title_c
        );
        assert!(bidi.next().await.is_none());

        let (mut tx, resp) = channel
            .open_bidi::<Task<Global>>(ECHO_BIDI_TASK_PATH, Metadata::new(), Global)
            .await
            .expect("client exact open_bidi");
        tx.send(&task_with_title(&title_c))
            .await
            .expect("client exact BidiSender::send");
        tx.close().await.expect("client exact BidiSender::close");
        let mut inbound = resp.response().await.expect("headers").into_body();
        assert_eq!(
            inbound
                .next()
                .await
                .unwrap()
                .expect("client exact open_bidi item")
                .title()
                .unwrap_or_default(),
            title_c
        );
        assert!(inbound.next().await.is_none());
        drop(inbound);
        drop(channel);
    };
    ::tokio::join!(server_task, client_task);

    // 4. Live h2 client limit - 1 rejects all 4 RPC shapes and BidiSender::send.
    // Use `with_bidi_pause` so `call_bidi` observes the server's initial headers
    // immediately and deterministically receives `ResourceExhausted` from `err_tx`.
    let (listener, addr) = bind_loopback().await;
    let (_entered_tx, _entered_rx) = oneshot::channel::<()>();
    let (release_tx, release_rx) = oneshot::channel::<()>();
    let pause_server = Server::builder()
        .request_allocator(Global)
        .add_service(ReliabilityService::with_bidi_pause(_entered_tx, release_rx))
        .build();
    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        let _ = timeout(
            Duration::from_secs(5),
            h2::serve_connection(&pause_server, tcp),
        )
        .await
        .expect("pause_server timed out");
    };
    let client_task = async move {
        let channel = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect")
            .max_encoding_message_size(exact_len - 1);

        let err = channel
            .call_unary::<Task<Global>, Task<Global>>(
                ECHO_TASK_PATH,
                Request::new(task_with_title(&title)),
                Global,
            )
            .await
            .expect_err("client tight unary");
        assert_eq!(err.code(), Code::ResourceExhausted);

        let err = channel
            .call_server_streaming::<Task<Global>, Task<Global>>(
                STREAM_TASK_PATH,
                Request::new(task_with_title(&title)),
                Global,
            )
            .await
            .expect_err("client tight ss");
        assert_eq!(err.code(), Code::ResourceExhausted);

        let err = channel
            .call_client_streaming::<_, Task<Global>, Task<Global>>(
                ECHO_CS_TASK_PATH,
                Request::new(stream::iter(vec![Ok(task_with_title(&title))])),
                Global,
            )
            .await
            .expect_err("client tight cs");
        assert_eq!(err.code(), Code::ResourceExhausted);

        let (bidi_tx, bidi_rx) = mpsc::unbounded();
        let mut bidi = channel
            .call_bidi::<_, Task<Global>, Task<Global>>(
                BIDI_TASK_PATH,
                Request::new(bidi_rx),
                Global,
            )
            .await
            .expect("client tight bidi headers")
            .into_body();
        bidi_tx
            .unbounded_send(Ok(task_with_title(&title)))
            .expect("queue oversized");
        let err = timeout(Duration::from_secs(2), bidi.next())
            .await
            .expect("client tight bidi timeout")
            .expect("client tight bidi item")
            .expect_err("client tight bidi");
        assert_eq!(err.code(), Code::ResourceExhausted);
        drop(bidi);
        drop(bidi_tx);
        let _ = release_tx.send(());

        let err = timeout(
            Duration::from_secs(2),
            channel.call_bidi::<_, Task<Global>, Task<Global>>(
                ECHO_BIDI_TASK_PATH,
                Request::new(stream::iter(vec![Ok(task_with_title(&title))])),
                Global,
            ),
        )
        .await
        .expect("client tight pre-header bidi timeout")
        .expect_err("client tight pre-header bidi");
        assert_eq!(err.code(), Code::ResourceExhausted);

        let (mut tx, resp) = channel
            .open_bidi::<Task<Global>>(ECHO_BIDI_TASK_PATH, Metadata::new(), Global)
            .await
            .expect("client tight open_bidi");
        let err = tx
            .send(&task_with_title(&title))
            .await
            .expect_err("client tight BidiSender::send");
        assert_eq!(err.code(), Code::ResourceExhausted);
        tx.send(&task_with_title("ok"))
            .await
            .expect("smaller message succeeds on BidiSender");
        tx.close().await.expect("close");
        let mut inbound = resp.response().await.expect("headers").into_body();
        assert_eq!(
            inbound
                .next()
                .await
                .unwrap()
                .expect("ok echo")
                .title()
                .unwrap_or_default(),
            "ok"
        );
        assert!(inbound.next().await.is_none());
        drop(inbound);
        drop(channel);
    };
    ::tokio::join!(server_task, client_task);
}

#[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn malicious_huge_frame_header_fails_immediately_without_buffering() {
    // Frame header declaring 100 MiB followed by only 10 bytes, no END_STREAM.
    let mut malicious = Vec::with_capacity(15);
    malicious.push(0_u8);
    malicious.extend_from_slice(&(100_u32 * 1024 * 1024).to_be_bytes());
    malicious.extend_from_slice(&[1_u8; 10]);
    let malicious = Bytes::from(malicious);

    // 1. Server side rejects oversized header immediately
    let (listener, addr) = bind_loopback().await;
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(ReliabilityService::plain())
        .build();
    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        let _ = h2::serve_connection(&server, tcp).await;
    };
    let malicious_req = malicious.clone();
    let client_task = async move {
        let tcp = TcpStream::connect(addr).await.expect("connect");
        let (mut send_req, conn) = h2_client::handshake(tcp).await.expect("handshake");
        ::tokio::spawn(async move {
            let _ = conn.await;
        });
        poll_fn(|cx| send_req.poll_ready(cx)).await.expect("ready");
        let req = HttpRequest::builder()
            .method(Method::POST)
            .uri(ECHO_TASK_PATH)
            .header(header::CONTENT_TYPE, "application/grpc")
            .header("te", "trailers")
            .body(())
            .expect("request");
        let (resp_fut, mut send_stream) = send_req.send_request(req, false).expect("open");
        // Keep stream half-open (`end_of_stream = false`).
        send_stream.send_data(malicious_req, false).expect("send");

        let resp = timeout(Duration::from_secs(2), resp_fut)
            .await
            .expect("server did not fail immediately on 100 MiB header")
            .expect("headers");
        assert_eq!(
            resp.headers()
                .get("grpc-status")
                .and_then(|v| v.to_str().ok()),
            Some("8"),
            "expected ResourceExhausted (8)"
        );
        drop(send_stream);
        drop(send_req);
    };
    ::tokio::join!(server_task, client_task);

    // 2. Client side rejects oversized header immediately on unary and server-streaming
    let (listener, addr) = bind_loopback().await;
    let malicious_resp = malicious;
    let raw_server = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        let mut conn = h2_server::handshake(tcp).await.expect("handshake");
        let mut held_sends = Vec::new();
        for _ in 0..2 {
            let (_req, mut respond) = conn.accept().await.unwrap().unwrap();
            let resp = HttpResponse::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/grpc")
                .body(())
                .unwrap();
            let mut send = respond.send_response(resp, false).unwrap();
            // Send 100 MiB header + 10 bytes and hold `send` open without END_STREAM.
            send.send_data(malicious_resp.clone(), false).unwrap();
            held_sends.push(send);
        }
        while let Some(res) = conn.accept().await {
            if res.is_err() {
                break;
            }
        }
        drop(held_sends);
    };
    let rpc_client = async move {
        let channel = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");

        let err = timeout(
            Duration::from_secs(2),
            channel.call_unary::<Task<Global>, Task<Global>>(
                ECHO_TASK_PATH,
                Request::new(task_with_title("hi")),
                Global,
            ),
        )
        .await
        .expect("client unary hung on 100 MiB header")
        .expect_err("expected ResourceExhausted");
        assert_eq!(err.code(), Code::ResourceExhausted);

        let mut ss = channel
            .call_server_streaming::<Task<Global>, Task<Global>>(
                STREAM_TASK_PATH,
                Request::new(task_with_title("hi")),
                Global,
            )
            .await
            .expect("ss headers")
            .into_body();
        let err = timeout(Duration::from_secs(2), ss.next())
            .await
            .expect("client streaming hung on 100 MiB header")
            .expect("item")
            .expect_err("expected ResourceExhausted");
        assert_eq!(err.code(), Code::ResourceExhausted);

        drop(ss);
        drop(channel);
    };
    ::tokio::join!(raw_server, rpc_client);
}

#[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn conn_mux_abandoned_streams_release_connection_window_and_exit_cleanly() {
    let (listener, addr) = bind_loopback().await;
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(ReliabilityService::plain())
        .build();

    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        h2::serve_connection(&server, tcp)
            .await
            .expect("serve_connection should exit cleanly after abandoned streams");
    };

    let client_task = async move {
        let tcp = TcpStream::connect(addr).await.expect("connect");
        let (mut send_req, conn) = h2_client::handshake(tcp).await.expect("handshake");
        ::tokio::spawn(async move {
            let _ = conn.await;
        });

        // 10 requests * 32 KiB = 320 KiB >> 65,535-byte default connection window,
        // each without END_STREAM on an unimplemented path so the server drops
        // `ByteChunkStream` immediately.
        let half_open_payload = frame_task(&"a".repeat(32 * 1024));
        let mut kept_send_streams = Vec::new();
        for _ in 0..10 {
            poll_fn(|cx| send_req.poll_ready(cx)).await.expect("ready");
            let req = HttpRequest::builder()
                .method(Method::POST)
                .uri(MISSING_PATH)
                .header(header::CONTENT_TYPE, "application/grpc")
                .header("te", "trailers")
                .body(())
                .expect("request");
            let (resp_fut, mut send_stream) = send_req.send_request(req, false).expect("open");
            send_stream
                .send_data(half_open_payload.clone(), false)
                .expect("send chunk");
            kept_send_streams.push(send_stream);

            let resp = timeout(Duration::from_secs(2), resp_fut)
                .await
                .expect("unimplemented timeout")
                .expect("headers");
            assert!(resp.body().is_end_stream());
            assert_eq!(
                resp.headers()
                    .get("grpc-status")
                    .and_then(|v| v.to_str().ok()),
                Some("12")
            );
        }

        // Now send a valid 32 KiB unary RPC on the same connection: it only
        // succeeds if abandoned streams released connection-level window capacity.
        poll_fn(|cx| send_req.poll_ready(cx)).await.expect("ready");
        let req = HttpRequest::builder()
            .method(Method::POST)
            .uri(ECHO_TASK_PATH)
            .header(header::CONTENT_TYPE, "application/grpc")
            .header("te", "trailers")
            .body(())
            .expect("request");
        let valid_body = frame_task(&"b".repeat(32 * 1024));
        let (resp_fut, mut send_stream) = send_req.send_request(req, false).expect("open");
        send_stream.send_data(valid_body, true).expect("send valid");

        let resp = timeout(Duration::from_secs(2), resp_fut)
            .await
            .expect("valid unary timed out (connection window leaked?)")
            .expect("headers");
        let mut recv_body = resp.into_body();
        let mut received = Vec::new();
        while let Some(chunk) = recv_body.data().await {
            let chunk = chunk.expect("chunk");
            let len = chunk.len();
            received.extend_from_slice(&chunk);
            recv_body.flow_control().release_capacity(len).unwrap();
        }
        let trailers = recv_body.trailers().await.unwrap().unwrap();
        assert_eq!(trailers.get("grpc-status").unwrap(), "0");
        assert!(received.len() > 32 * 1024);

        drop(kept_send_streams);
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

#[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_unary_and_client_streaming_validate_may_have_required() {
    use ::http::{HeaderMap, HeaderValue};

    let mut missing_owner = Task::new();
    missing_owner.title_mut().set("missing owner");
    let mut missing_payload = Vec::new();
    Message::encode(&missing_owner, &mut missing_payload);
    let mut missing_framed = Vec::new();
    encode_frame(&missing_payload, &mut missing_framed);
    let missing_framed = Bytes::from(missing_framed);
    let valid_framed = frame_task("ok");

    let (listener, addr) = bind_loopback().await;
    let raw_server = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        let mut conn = h2_server::handshake(tcp).await.expect("handshake");
        let responses = [
            missing_framed.clone(),
            valid_framed.clone(),
            missing_framed,
            valid_framed,
        ];
        for body in responses {
            let (req, mut respond) = conn.accept().await.unwrap().unwrap();
            ::tokio::spawn(async move {
                let mut req_body = req.into_body();
                while let Some(chunk) = req_body.data().await {
                    let chunk = chunk.expect("req chunk");
                    req_body.flow_control().release_capacity(chunk.len()).ok();
                }
                let resp = HttpResponse::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "application/grpc")
                    .body(())
                    .unwrap();
                let mut send = respond.send_response(resp, false).unwrap();
                send.send_data(body, false).unwrap();
                let mut trailers = HeaderMap::new();
                trailers.insert("grpc-status", HeaderValue::from_static("0"));
                send.send_trailers(trailers).unwrap();
            });
        }
        while let Some(res) = conn.accept().await {
            if res.is_err() {
                break;
            }
        }
    };

    let client_task = async move {
        let channel = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");

        let err = channel
            .call_unary::<Task<Global>, Task<Global>>(
                ECHO_TASK_PATH,
                Request::new(task_with_title("req")),
                Global,
            )
            .await
            .expect_err("unary missing required owner_id");
        assert_eq!(err.code(), Code::Internal);
        assert!(err.message().contains("required field"), "{err}");

        let ok = channel
            .call_unary::<Task<Global>, Task<Global>>(
                ECHO_TASK_PATH,
                Request::new(task_with_title("req")),
                Global,
            )
            .await
            .expect("unary valid task")
            .into_body();
        assert_eq!(ok.owner_id().unwrap_or_default(), "owner");
        assert_eq!(ok.title().unwrap_or_default(), "ok");

        let err = channel
            .call_client_streaming::<_, Task<Global>, Task<Global>>(
                ECHO_CS_TASK_PATH,
                Request::new(stream::iter(vec![Ok(task_with_title("req"))])),
                Global,
            )
            .await
            .expect_err("client-streaming missing required owner_id");
        assert_eq!(err.code(), Code::Internal);
        assert!(err.message().contains("required field"), "{err}");

        let ok = channel
            .call_client_streaming::<_, Task<Global>, Task<Global>>(
                ECHO_CS_TASK_PATH,
                Request::new(stream::iter(vec![Ok(task_with_title("req"))])),
                Global,
            )
            .await
            .expect("client-streaming valid task")
            .into_body();
        assert_eq!(ok.owner_id().unwrap_or_default(), "owner");
        assert_eq!(ok.title().unwrap_or_default(), "ok");
    };

    let ((), ()) = ::tokio::join!(
        async {
            timeout(Duration::from_secs(5), raw_server)
                .await
                .expect("raw_server timed out");
        },
        async {
            timeout(Duration::from_secs(5), client_task)
                .await
                .expect("client_task timed out");
        },
    );
}

#[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_unary_outcome_handles_split_frame_headers() {
    use ::http::{HeaderMap, HeaderValue};

    let valid_framed = frame_task("split-ok");
    let valid_framed_1_4 = valid_framed.clone();
    let valid_framed_4_1 = valid_framed.clone();
    let (listener, addr) = bind_loopback().await;
    let raw_server = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        let mut conn = h2_server::handshake(tcp).await.expect("handshake");
        let mut held_sends = Vec::new();

        // 1. Valid Task frame with 5-byte header split 2 + 3 + payload.
        {
            let (_req, mut respond) = conn.accept().await.unwrap().unwrap();
            let resp = HttpResponse::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/grpc")
                .body(())
                .unwrap();
            let mut send = respond.send_response(resp, false).unwrap();
            send.send_data(valid_framed.slice(..2), false).unwrap();
            sleep(Duration::from_millis(20)).await;
            send.send_data(valid_framed.slice(2..5), false).unwrap();
            sleep(Duration::from_millis(20)).await;
            send.send_data(valid_framed.slice(5..), false).unwrap();
            let mut trailers = HeaderMap::new();
            trailers.insert("grpc-status", HeaderValue::from_static("0"));
            send.send_trailers(trailers).unwrap();
        }

        // 2. Zero-length Point frame with 5-byte header split 2 + 3.
        {
            let (_req, mut respond) = conn.accept().await.unwrap().unwrap();
            let resp = HttpResponse::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/grpc")
                .body(())
                .unwrap();
            let mut send = respond.send_response(resp, false).unwrap();
            send.send_data(Bytes::from_static(&[0_u8, 0]), false)
                .unwrap();
            sleep(Duration::from_millis(20)).await;
            send.send_data(Bytes::from_static(&[0_u8, 0, 0]), false)
                .unwrap();
            let mut trailers = HeaderMap::new();
            trailers.insert("grpc-status", HeaderValue::from_static("0"));
            send.send_trailers(trailers).unwrap();
        }

        // 3. Oversized 100 MiB frame header split 2 + 3, stream kept open (no END_STREAM).
        {
            let (_req, mut respond) = conn.accept().await.unwrap().unwrap();
            let resp = HttpResponse::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/grpc")
                .body(())
                .unwrap();
            let mut send = respond.send_response(resp, false).unwrap();
            let mut header_bytes = Vec::with_capacity(15);
            header_bytes.push(0_u8);
            header_bytes.extend_from_slice(&(100_u32 * 1024 * 1024).to_be_bytes());
            header_bytes.extend_from_slice(&[0xaa; 10]);
            let header_bytes = Bytes::from(header_bytes);
            send.send_data(header_bytes.slice(..2), false).unwrap();
            sleep(Duration::from_millis(20)).await;
            send.send_data(header_bytes.slice(2..), false).unwrap();
            held_sends.push(send);
        }

        // 4. Valid Task frame split 4 + 1 (completion chunk includes payload).
        {
            let (_req, mut respond) = conn.accept().await.unwrap().unwrap();
            let resp = HttpResponse::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/grpc")
                .body(())
                .unwrap();
            let mut send = respond.send_response(resp, false).unwrap();
            send.send_data(valid_framed_4_1.slice(..4), false).unwrap();
            sleep(Duration::from_millis(20)).await;
            send.send_data(valid_framed_4_1.slice(4..), false).unwrap();
            let mut trailers = HeaderMap::new();
            trailers.insert("grpc-status", HeaderValue::from_static("0"));
            send.send_trailers(trailers).unwrap();
        }

        // 5. Split 1 + (rest of frame 1 + frame 2 in one chunk): unary rejects trailing frame.
        {
            let (_req, mut respond) = conn.accept().await.unwrap().unwrap();
            let resp = HttpResponse::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/grpc")
                .body(())
                .unwrap();
            let mut send = respond.send_response(resp, false).unwrap();
            let mut two_frames = Vec::with_capacity(valid_framed_1_4.len() * 2);
            two_frames.extend_from_slice(&valid_framed_1_4);
            two_frames.extend_from_slice(&valid_framed_1_4);
            let two_frames = Bytes::from(two_frames);
            send.send_data(two_frames.slice(..1), false).unwrap();
            sleep(Duration::from_millis(20)).await;
            send.send_data(two_frames.slice(1..), false).unwrap();
            let mut trailers = HeaderMap::new();
            trailers.insert("grpc-status", HeaderValue::from_static("0"));
            send.send_trailers(trailers).unwrap();
        }

        // 6. Partial 1-byte compressed header `[1]`, stream kept open (no END_STREAM).
        {
            let (_req, mut respond) = conn.accept().await.unwrap().unwrap();
            let resp = HttpResponse::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/grpc")
                .body(())
                .unwrap();
            let mut send = respond.send_response(resp, false).unwrap();
            send.send_data(Bytes::from_static(&[1_u8]), false).unwrap();
            held_sends.push(send);
        }

        while let Some(res) = conn.accept().await {
            if res.is_err() {
                break;
            }
        }
        drop(held_sends);
    };

    let client_task = async move {
        let channel = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");

        let task = timeout(
            Duration::from_secs(2),
            channel.call_unary::<Task<Global>, Task<Global>>(
                ECHO_TASK_PATH,
                Request::new(task_with_title("req")),
                Global,
            ),
        )
        .await
        .expect("split valid unary timeout")
        .expect("split valid unary")
        .into_body();
        assert_eq!(task.owner_id().unwrap_or_default(), "owner");
        assert_eq!(task.title().unwrap_or_default(), "split-ok");

        let pt = timeout(
            Duration::from_secs(2),
            channel.call_unary::<Point<Global>, Point<Global>>(
                ECHO_TASK_PATH,
                Request::new(point(1, 2)),
                Global,
            ),
        )
        .await
        .expect("split zero-length unary timeout")
        .expect("split zero-length unary")
        .into_body();
        assert_eq!((pt.x(), pt.y()), (0, 0));

        let err = timeout(
            Duration::from_secs(2),
            channel.call_unary::<Task<Global>, Task<Global>>(
                ECHO_TASK_PATH,
                Request::new(task_with_title("req")),
                Global,
            ),
        )
        .await
        .expect("split oversized unary hung")
        .expect_err("expected ResourceExhausted");
        assert_eq!(err.code(), Code::ResourceExhausted);

        let task = timeout(
            Duration::from_secs(2),
            channel.call_unary::<Task<Global>, Task<Global>>(
                ECHO_TASK_PATH,
                Request::new(task_with_title("req")),
                Global,
            ),
        )
        .await
        .expect("split 4+1 unary timeout")
        .expect("split 4+1 unary")
        .into_body();
        assert_eq!(task.owner_id().unwrap_or_default(), "owner");
        assert_eq!(task.title().unwrap_or_default(), "split-ok");

        let err = timeout(
            Duration::from_secs(2),
            channel.call_unary::<Task<Global>, Task<Global>>(
                ECHO_TASK_PATH,
                Request::new(task_with_title("req")),
                Global,
            ),
        )
        .await
        .expect("split 1+multi-frame unary timeout")
        .expect_err("expected trailing bytes error");
        assert_eq!(err.code(), Code::Internal);
        assert!(err.message().contains("trailing bytes"), "{err}");

        let err = timeout(
            Duration::from_secs(2),
            channel.call_unary::<Task<Global>, Task<Global>>(
                ECHO_TASK_PATH,
                Request::new(task_with_title("req")),
                Global,
            ),
        )
        .await
        .expect("partial compressed unary hung")
        .expect_err("expected compressed frame error");
        assert_eq!(err.code(), Code::Internal);
        assert!(err.message().contains("compressed"), "{err}");
    };

    ::tokio::join!(raw_server, client_task);
}

#[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn single_frame_rejects_trailing_bytes_without_end_stream() {
    use ::futures::stream;
    use ::http::{HeaderMap, HeaderValue};

    let valid_framed = frame_task("first-only");
    let server_framed = valid_framed.clone();
    let (listener, addr) = bind_loopback().await;
    let raw_server = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        let mut conn = h2_server::handshake(tcp).await.expect("handshake");
        let mut held_sends = Vec::new();

        for _ in 0..2 {
            let (_req, mut respond) = conn.accept().await.unwrap().unwrap();
            let resp = HttpResponse::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/grpc")
                .body(())
                .unwrap();
            let mut send = respond.send_response(resp, false).unwrap();
            send.send_data(server_framed.clone(), false).unwrap();
            sleep(Duration::from_millis(20)).await;
            // Send a second frame header + partial bytes and leave the stream open.
            let mut trailing = Vec::with_capacity(16);
            trailing.push(0_u8);
            trailing.extend_from_slice(&1024_u32.to_be_bytes());
            trailing.extend_from_slice(&[0xcc; 11]);
            send.send_data(Bytes::from(trailing), false).unwrap();
            held_sends.push(send);
        }

        // 3. Same-chunk frame 1 + trailing bytes (no END_STREAM).
        {
            let (_req, mut respond) = conn.accept().await.unwrap().unwrap();
            let resp = HttpResponse::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/grpc")
                .body(())
                .unwrap();
            let mut send = respond.send_response(resp, false).unwrap();
            let mut combined = Vec::with_capacity(server_framed.len() + 6);
            combined.extend_from_slice(&server_framed);
            combined.extend_from_slice(&[0_u8, 0, 0, 0, 10, 0xdd]);
            send.send_data(Bytes::from(combined), false).unwrap();
            held_sends.push(send);
        }

        // 4. Split zero-length frame (2 + 3) + trailing bytes in completion chunk.
        {
            let (_req, mut respond) = conn.accept().await.unwrap().unwrap();
            let resp = HttpResponse::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/grpc")
                .body(())
                .unwrap();
            let mut send = respond.send_response(resp, false).unwrap();
            send.send_data(Bytes::from_static(&[0_u8, 0]), false)
                .unwrap();
            sleep(Duration::from_millis(20)).await;
            send.send_data(Bytes::from_static(&[0_u8, 0, 0, 0]), false)
                .unwrap();
            held_sends.push(send);
        }

        // 5. Valid single frame followed by an empty DATA chunk and OK trailer.
        {
            let (_req, mut respond) = conn.accept().await.unwrap().unwrap();
            let resp = HttpResponse::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/grpc")
                .body(())
                .unwrap();
            let mut send = respond.send_response(resp, false).unwrap();
            send.send_data(server_framed.clone(), false).unwrap();
            send.send_data(Bytes::new(), false).unwrap();
            let mut trailers = HeaderMap::new();
            trailers.insert("grpc-status", HeaderValue::from_static("0"));
            send.send_trailers(trailers).unwrap();
        }

        // 6. Confirm `unary_raw` stays multi-frame capable.
        {
            let (_req, mut respond) = conn.accept().await.unwrap().unwrap();
            let resp = HttpResponse::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/grpc")
                .body(())
                .unwrap();
            let mut send = respond.send_response(resp, false).unwrap();
            send.send_data(server_framed.clone(), false).unwrap();
            send.send_data(server_framed.clone(), false).unwrap();
            let mut trailers = HeaderMap::new();
            trailers.insert("grpc-status", HeaderValue::from_static("0"));
            send.send_trailers(trailers).unwrap();
        }

        while let Some(res) = conn.accept().await {
            if res.is_err() {
                break;
            }
        }
        drop(held_sends);
    };

    let client_task = async move {
        let channel = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");

        let unary_err = timeout(
            Duration::from_secs(2),
            channel.call_unary::<Task<Global>, Task<Global>>(
                ECHO_TASK_PATH,
                Request::new(task_with_title("req")),
                Global,
            ),
        )
        .await
        .expect("call_unary hung on trailing bytes")
        .expect_err("call_unary should reject trailing bytes");
        assert_eq!(unary_err.code(), Code::Internal);
        assert!(
            unary_err.message().contains("trailing bytes"),
            "{unary_err}"
        );

        let cs_err = timeout(
            Duration::from_secs(2),
            channel.call_client_streaming::<_, Task<Global>, Task<Global>>(
                ECHO_TASK_PATH,
                Request::new(stream::iter(vec![Ok(task_with_title("req"))])),
                Global,
            ),
        )
        .await
        .expect("call_client_streaming hung on trailing bytes")
        .expect_err("call_client_streaming should reject trailing bytes");
        assert_eq!(cs_err.code(), Code::Internal);
        assert!(cs_err.message().contains("trailing bytes"), "{cs_err}");

        let same_chunk_err = timeout(
            Duration::from_secs(2),
            channel.call_unary::<Task<Global>, Task<Global>>(
                ECHO_TASK_PATH,
                Request::new(task_with_title("req")),
                Global,
            ),
        )
        .await
        .expect("same-chunk trailing bytes hung")
        .expect_err("same-chunk trailing bytes should fail");
        assert_eq!(same_chunk_err.code(), Code::Internal);
        assert!(
            same_chunk_err.message().contains("trailing bytes"),
            "{same_chunk_err}"
        );

        let zero_split_err = timeout(
            Duration::from_secs(2),
            channel.call_unary::<Point<Global>, Point<Global>>(
                ECHO_TASK_PATH,
                Request::new(point(1, 2)),
                Global,
            ),
        )
        .await
        .expect("split zero-length trailing bytes hung")
        .expect_err("split zero-length trailing bytes should fail");
        assert_eq!(zero_split_err.code(), Code::Internal);
        assert!(
            zero_split_err.message().contains("trailing bytes"),
            "{zero_split_err}"
        );

        let empty_chunk_ok = timeout(
            Duration::from_secs(2),
            channel.call_unary::<Task<Global>, Task<Global>>(
                ECHO_TASK_PATH,
                Request::new(task_with_title("req")),
                Global,
            ),
        )
        .await
        .expect("empty chunk unary timeout")
        .expect("empty chunk before trailers should succeed")
        .into_body();
        assert_eq!(empty_chunk_ok.title().unwrap_or_default(), "first-only");

        let raw = timeout(
            Duration::from_secs(2),
            channel.unary_raw(ECHO_TASK_PATH, Metadata::new(), valid_framed.clone()),
        )
        .await
        .expect("unary_raw timeout")
        .expect("unary_raw ok");
        assert_eq!(raw.grpc_status_code(), Code::Ok);
        assert_eq!(raw.body.len(), valid_framed.len() * 2);
    };

    ::tokio::join!(raw_server, client_task);
}

#[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn call_bidi_client_speaks_first_preserves_client_errors() {
    for (label, trailers_status) in [
        ("reset_before_headers", None),
        ("unavailable_trailers_only", Some("14")),
        ("cancelled_trailers_only", Some("1")),
    ] {
        for (case_label, use_oversized, expected_code) in [
            ("oversized", true, Code::ResourceExhausted),
            ("stream_err", false, Code::InvalidArgument),
        ] {
            let (listener, addr) = bind_loopback().await;
            let raw_server = async move {
                let (tcp, _) = listener.accept().await.expect("accept");
                let mut conn = h2_server::handshake(tcp).await.expect("handshake");
                let mut handler = None;
                while let Some(next) = conn.accept().await {
                    // The client fails locally (oversized / stream error) and drops the channel,
                    // which can close the socket before the server accepts the stream.
                    let Ok((req, mut respond)) = next else {
                        break;
                    };
                    handler = Some(::tokio::spawn(async move {
                        let mut body = req.into_body();
                        // Client-speaks-first: wait for the client stream to end/reset
                        // before sending any response headers.
                        while let Some(res) = body.data().await {
                            if res.is_err() {
                                break;
                            }
                        }
                        if let Some(code) = trailers_status {
                            let resp = HttpResponse::builder()
                                .status(StatusCode::OK)
                                .header(header::CONTENT_TYPE, "application/grpc")
                                .header("grpc-status", code)
                                .header("grpc-message", "peer closed")
                                .body(())
                                .expect("build trailers-only");
                            let _ = respond.send_response(resp, true);
                        } else {
                            drop(respond);
                        }
                    }));
                }
                if let Some(task) = handler {
                    let _ = task.await;
                }
            };

            let client_task = async move {
                let channel = Channel::connect(format!("http://{addr}"))
                    .await
                    .expect("connect")
                    .max_encoding_message_size(if use_oversized { 4 } else { 1024 });
                let req_stream = if use_oversized {
                    stream::iter(vec![Ok(task_with_title("oversized-payload"))])
                } else {
                    stream::iter(vec![Err(Status::invalid_argument("bad client msg"))])
                };
                let err = timeout(
                    Duration::from_secs(2),
                    channel.call_bidi::<_, Task<Global>, Task<Global>>(
                        ECHO_BIDI_TASK_PATH,
                        Request::new(req_stream),
                        Global,
                    ),
                )
                .await
                .expect("call_bidi timed out")
                .expect_err("expected client error");
                assert_eq!(err.code(), expected_code, "{label}/{case_label}: {err}");
                drop(channel);
            };

            ::tokio::join!(raw_server, client_task);
        }
    }

    // Also verify against a real `puroro-rpc` server on client-speaks-first `ECHO_BIDI_TASK_PATH`
    // and ensure a subsequent valid call succeeds over the same `Channel`.
    let (listener, addr) = bind_loopback().await;
    let server = Server::new(ReliabilityService::plain());
    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        let _ = timeout(Duration::from_secs(5), h2::serve_connection(&server, tcp))
            .await
            .expect("server timed out");
    };
    let client_task = async move {
        let channel = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");

        let tight = channel.clone().max_encoding_message_size(4);
        let err = timeout(
            Duration::from_secs(2),
            tight.call_bidi::<_, Task<Global>, Task<Global>>(
                ECHO_BIDI_TASK_PATH,
                Request::new(stream::iter(vec![Ok(task_with_title("oversized-payload"))])),
                Global,
            ),
        )
        .await
        .expect("real server oversized timed out")
        .expect_err("expected ResourceExhausted");
        assert_eq!(err.code(), Code::ResourceExhausted);

        let err = timeout(
            Duration::from_secs(2),
            channel.call_bidi::<_, Task<Global>, Task<Global>>(
                ECHO_BIDI_TASK_PATH,
                Request::new(stream::iter(vec![Err(Status::invalid_argument(
                    "bad client msg",
                ))])),
                Global,
            ),
        )
        .await
        .expect("real server stream_err timed out")
        .expect_err("expected InvalidArgument");
        assert_eq!(err.code(), Code::InvalidArgument);

        let mut ok_stream = timeout(
            Duration::from_secs(2),
            channel.call_bidi::<_, Task<Global>, Task<Global>>(
                ECHO_BIDI_TASK_PATH,
                Request::new(stream::iter(vec![Ok(task_with_title("after-reset"))])),
                Global,
            ),
        )
        .await
        .expect("follow-up call_bidi timed out")
        .expect("follow-up call_bidi ok")
        .into_body();
        let echoed = timeout(Duration::from_secs(2), ok_stream.next())
            .await
            .expect("echo item timed out")
            .expect("echo item present")
            .expect("echo item ok");
        assert_eq!(echoed.title().unwrap_or_default(), "after-reset");
        assert!(ok_stream.next().await.is_none());
        drop(ok_stream);
        drop(tight);
        drop(channel);
    };
    ::tokio::join!(server_task, client_task);
}

#[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelling_call_server_streaming_and_call_bidi_aborts_send_task() {
    // 1. Cancelling `call_server_streaming` while awaiting response headers aborts `send_task`.
    let (listener, addr) = bind_loopback().await;
    let (headers_rx_tx, headers_rx_rx) = oneshot::channel::<()>();
    let (server_saw_abort_tx, server_saw_abort_rx) = oneshot::channel::<()>();
    let server_ss = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        let mut conn = h2_server::handshake(tcp).await.expect("handshake");
        let mut headers_rx_tx = Some(headers_rx_tx);
        let mut server_saw_abort_tx = Some(server_saw_abort_tx);
        let mut reader = None;
        let mut accepted = false;
        while let Some(next) = conn.accept().await {
            let (req, _respond) = match next {
                Ok(pair) => {
                    accepted = true;
                    pair
                }
                Err(err) if !accepted => panic!("initial stream accept failed: {err}"),
                Err(_) => break,
            };
            if let Some(tx) = headers_rx_tx.take() {
                let _ = tx.send(());
            }
            let abort_tx = server_saw_abort_tx.take();
            reader = Some(::tokio::spawn(async move {
                let mut body = req.into_body();
                while let Some(res) = body.data().await {
                    if res.is_err() {
                        if let Some(tx) = abort_tx {
                            let _ = tx.send(());
                        }
                        break;
                    }
                }
            }));
        }
        if let Some(task) = reader {
            let _ = task.await;
        }
    };
    let client_ss = async move {
        let channel = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");
        let big = task_with_title(&"a".repeat(128 * 1024));
        let mut call_fut = Box::pin(channel.call_server_streaming::<Task<Global>, Task<Global>>(
            STREAM_TASK_PATH,
            Request::new(big),
            Global,
        ));
        // Poll once to open the stream and spawn `send_task`.
        let _ = poll_fn(|cx| {
            let _ = call_fut.as_mut().poll(cx);
            Poll::Ready(())
        })
        .await;
        // Wait until the server has accepted headers, then cancel while `response_fut` is pending.
        let mut headers_rx_rx = headers_rx_rx;
        ::tokio::select! {
            res = &mut call_fut => panic!("call_server_streaming completed unexpectedly: {res:?}"),
            res = &mut headers_rx_rx => res.expect("server should accept headers"),
        }
        drop(call_fut);
        timeout(Duration::from_secs(2), server_saw_abort_rx)
            .await
            .expect("timed out waiting for server to see RST_STREAM")
            .expect("server should observe aborted send_task");
        drop(channel);
    };
    ::tokio::join!(server_ss, client_ss);

    // 2. Cancelling `call_bidi` while awaiting response headers aborts `send_task` (dropping request stream).
    struct DropSignalStream(Option<oneshot::Sender<()>>);
    impl Stream for DropSignalStream {
        type Item = Result<Task<Global>, Status>;
        fn poll_next(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            Poll::Pending
        }
    }
    impl Drop for DropSignalStream {
        fn drop(&mut self) {
            if let Some(tx) = self.0.take() {
                let _ = tx.send(());
            }
        }
    }

    let (listener, addr) = bind_loopback().await;
    let (headers_rx_tx, headers_rx_rx) = oneshot::channel::<()>();
    let (release_server_tx, release_server_rx) = oneshot::channel::<()>();
    let server_bidi = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        let mut conn = h2_server::handshake(tcp).await.expect("handshake");
        let mut headers_rx_tx = Some(headers_rx_tx);
        let mut release_server_rx = Some(release_server_rx);
        let mut accepted = false;
        while let Some(next) = conn.accept().await {
            let (_req, _respond) = match next {
                Ok(pair) => {
                    accepted = true;
                    pair
                }
                Err(err) if !accepted => panic!("initial stream accept failed: {err}"),
                Err(_) => break,
            };
            if let Some(tx) = headers_rx_tx.take() {
                let _ = tx.send(());
            }
            if let Some(rx) = release_server_rx.take() {
                let _ = rx.await;
            }
        }
    };
    let client_bidi = async move {
        let channel = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");
        let (dropped_tx, dropped_rx) = oneshot::channel::<()>();
        let mut call_fut = Box::pin(channel.call_bidi::<_, Task<Global>, Task<Global>>(
            ECHO_BIDI_TASK_PATH,
            Request::new(DropSignalStream(Some(dropped_tx))),
            Global,
        ));
        let _ = poll_fn(|cx| {
            let _ = call_fut.as_mut().poll(cx);
            Poll::Ready(())
        })
        .await;
        let mut headers_rx_rx = headers_rx_rx;
        ::tokio::select! {
            res = &mut call_fut => panic!("call_bidi completed unexpectedly: {res:?}"),
            res = &mut headers_rx_rx => res.expect("server should accept headers"),
        }
        drop(call_fut);
        timeout(Duration::from_secs(2), dropped_rx)
            .await
            .expect("timed out waiting for bidi request stream drop")
            .expect("bidi send_task should be aborted on cancel");
        let _ = release_server_tx.send(());
        drop(channel);
    };
    ::tokio::join!(server_bidi, client_bidi);
}

#[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unary_trailers_only_preserves_custom_metadata_and_omits_content_type() {
    let (listener, addr) = bind_loopback().await;
    let raw_server = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        let mut conn = h2_server::handshake(tcp).await.expect("handshake");
        let (req, mut respond) = conn
            .accept()
            .await
            .expect("accept stream")
            .expect("stream ok");
        let mut body = req.into_body();
        while let Some(chunk) = body.data().await {
            let chunk = chunk.expect("req chunk");
            let _ = body.flow_control().release_capacity(chunk.len());
        }
        let resp = HttpResponse::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/grpc")
            .header("grpc-status", "7")
            .header("grpc-message", "denied")
            .header("x-error-detail", "quota-hit")
            .body(())
            .expect("build trailers-only");
        respond.send_response(resp, true).expect("send response");
        while conn.accept().await.is_some() {}
    };

    let client_task = async move {
        let channel = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");
        let outcome = timeout(
            Duration::from_secs(2),
            channel.unary_raw(ECHO_TASK_PATH, Metadata::new(), Bytes::new()),
        )
        .await
        .expect("unary_raw timeout")
        .expect("unary_raw ok");
        assert_eq!(outcome.grpc_status().code(), Code::PermissionDenied);
        assert_eq!(outcome.grpc_status().message(), "denied");
        assert_eq!(
            outcome.trailers.get_str("x-error-detail"),
            Some("quota-hit")
        );
        assert!(!outcome.trailers.contains_key("content-type"));
        drop(channel);
    };

    ::tokio::join!(raw_server, client_task);
}
