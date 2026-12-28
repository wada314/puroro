//! In-task HTTP/2 multiplexing: accept, feed request bodies, poll open handlers.
//!
//! One long-lived bidi (or slow handler) does not freeze accept or sibling
//! streams: request DATA is pushed into [`crate::transport::ByteChunkStream`] channels
//! while handler futures are polled on the same task.

use super::error::Error;
use super::flow::into_flow_controlled_bytes;
use super::writer::H2GrpcWriter;
use crate::byte_chunks::{ByteChunkSender, byte_chunk_channel};
use crate::grpc_write::ResponseWriter;
use crate::metadata::Metadata;
use crate::server::Server;
use crate::service::DispatchService;
use crate::status::{Code, Status};
use ::bytes::Bytes;
use ::core::future::{Future, Pending};
use ::core::pin::{Pin, pin};
use ::core::task::Poll;
use ::futures_util::future::{Either, select};
use ::futures_util::stream::{FuturesUnordered, StreamExt as _};
use ::h2::server::{self as h2_server, Connection, SendResponse};
use ::h2::{Error as H2CrateError, RecvStream};
use ::http::{HeaderMap, Method, Request, Response, StatusCode, header};
use ::std::boxed::Box;
use ::std::future::poll_fn;
use ::std::vec::Vec;
use ::tokio::io::{AsyncRead, AsyncWrite};

const GRPC_CONTENT_TYPE: &str = "application/grpc";

struct OpenBody {
    body: RecvStream,
    tx: ByteChunkSender,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ConnPhase {
    /// Accepting new inbound streams via `conn.poll_accept(cx)`.
    Accepting,
    /// Stopped accepting new streams; driving `conn.poll_closed(cx)` so
    /// in-flight streams continue receiving DATA / WINDOW_UPDATEs and
    /// flushing outbound headers/DATA/trailers until the connection closes.
    Draining,
    /// `conn.poll_closed(cx)` has completed; do not poll `conn` again.
    Closed,
}

/// Handshake and serve one HTTP/2 transport stream with concurrent open-stream calls.
pub(super) async fn serve_io<P, S, T>(server: &Server<P, S>, io: T) -> Result<(), Error>
where
    S: DispatchService<P> + ?Sized,
    T: AsyncRead + AsyncWrite + Unpin,
{
    let conn = h2_server::handshake(io).await?;
    run_loop_with_shutdown(
        server,
        conn,
        Vec::new(),
        FuturesUnordered::new(),
        ConnPhase::Accepting,
        None::<Pin<&mut Pending<()>>>,
    )
    .await
}

/// Handshake and serve one HTTP/2 transport stream, initiating graceful GOAWAY
/// shutdown when `shutdown` resolves.
///
/// If `shutdown` resolves before the HTTP/2 handshake completes, returns
/// `Ok(())` immediately without waiting for peer preface bytes.
pub(super) async fn serve_io_with_shutdown<P, S, T, F>(
    server: &Server<P, S>,
    io: T,
    shutdown: F,
) -> Result<(), Error>
where
    S: DispatchService<P> + ?Sized,
    T: AsyncRead + AsyncWrite + Unpin,
    F: Future<Output = ()>,
{
    let mut shutdown = pin!(shutdown);
    let conn = {
        let handshake = pin!(h2_server::handshake(io));
        match select(shutdown.as_mut(), handshake).await {
            Either::Left(((), _)) => return Ok(()),
            Either::Right((res, _)) => res?,
        }
    };
    run_loop_with_shutdown(
        server,
        conn,
        Vec::new(),
        FuturesUnordered::new(),
        ConnPhase::Accepting,
        Some(shutdown),
    )
    .await
}

#[cfg(test)]
async fn run_loop<'a, P, S, T>(
    server: &'a Server<P, S>,
    conn: Connection<T, Bytes>,
    open_bodies: Vec<OpenBody>,
    handlers: FuturesUnordered<Pin<Box<dyn Future<Output = ()> + 'a>>>,
    phase: ConnPhase,
) -> Result<(), Error>
where
    P: 'a,
    S: DispatchService<P> + ?Sized + 'a,
    T: AsyncRead + AsyncWrite + Unpin,
{
    run_loop_with_shutdown(
        server,
        conn,
        open_bodies,
        handlers,
        phase,
        None::<Pin<&mut Pending<()>>>,
    )
    .await
}

async fn run_loop_with_shutdown<'a, P, S, T, F>(
    server: &'a Server<P, S>,
    mut conn: Connection<T, Bytes>,
    mut open_bodies: Vec<OpenBody>,
    mut handlers: FuturesUnordered<Pin<Box<dyn Future<Output = ()> + 'a>>>,
    mut phase: ConnPhase,
    mut shutdown: Option<Pin<&mut F>>,
) -> Result<(), Error>
where
    P: 'a,
    S: DispatchService<P> + ?Sized + 'a,
    T: AsyncRead + AsyncWrite + Unpin,
    F: Future<Output = ()>,
{
    loop {
        // Stay alive while `Draining` even if no bodies or handlers remain so
        // `conn.poll_closed` finishes flushing queued outbound frames.
        if phase == ConnPhase::Closed && open_bodies.is_empty() && handlers.is_empty() {
            return Ok(());
        }

        match next_event(
            &mut conn,
            &mut open_bodies,
            &mut handlers,
            phase,
            shutdown.as_mut().map(Pin::as_mut),
        )
        .await
        {
            ConnEvent::Shutdown => {
                shutdown = None;
                // Stay in `ConnPhase::Accepting` after starting `graceful_shutdown()`:
                // `h2`'s RFC 7540 two-phase GOAWAY + PING can still accept in-flight
                // streams during the 1-RTT window, and `poll_closed` queues them for
                // `poll_accept`. Switching to `Draining` early would leave them
                // unaccepted and stall shutdown.
                if phase == ConnPhase::Accepting {
                    conn.graceful_shutdown();
                }
            }
            ConnEvent::Accepted(accepted) => {
                let (request, respond) = *accepted;
                start_open_call(server, request, respond, &mut open_bodies, &mut handlers);
            }
            ConnEvent::BodyChunk { index, chunk } => {
                let stream = &mut open_bodies[index];
                if stream.tx.send_chunk(chunk).is_err() {
                    open_bodies.swap_remove(index);
                }
            }
            ConnEvent::BodyEnd { index } => {
                let stream = open_bodies.swap_remove(index);
                stream.tx.close();
            }
            ConnEvent::BodyError { index, error } => {
                let stream = open_bodies.swap_remove(index);
                stream
                    .tx
                    .send_error(Status::new(Code::Unavailable, error.to_string()));
                stream.tx.close();
            }
            ConnEvent::ReceiverDropped { index } => {
                open_bodies.swap_remove(index);
            }
            ConnEvent::AcceptClosed => {
                phase = ConnPhase::Draining;
            }
            ConnEvent::ConnClosed(Ok(())) => {
                phase = ConnPhase::Closed;
            }
            ConnEvent::ConnClosed(Err(err)) => {
                fail_open_bodies(&mut open_bodies);
                return Err(err.into());
            }
            ConnEvent::IncompleteBodies => {
                fail_open_bodies(&mut open_bodies);
                return Err(Error::message(
                    "HTTP/2 connection closed with incomplete request streams",
                ));
            }
            ConnEvent::Closed => return Ok(()),
        }
    }
}

fn fail_open_bodies(open_bodies: &mut Vec<OpenBody>) {
    for stream in open_bodies.drain(..) {
        stream
            .tx
            .send_error(Status::new(Code::Unavailable, "HTTP/2 connection closed"));
        stream.tx.close();
    }
}

fn is_http_token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

/// Accept a single `content-type` header matching `application/grpc` or
/// `application/grpc+<tchar+>` (RFC 9110 token). Parameters after `;` are
/// ignored, matching standard gRPC over HTTP/2 server behavior.
fn is_grpc_content_type(headers: &HeaderMap) -> bool {
    let mut values = headers.get_all(header::CONTENT_TYPE).iter();
    let (Some(value), None) = (values.next(), values.next()) else {
        return false;
    };
    let Ok(raw) = value.to_str() else {
        return false;
    };
    let media_type = raw.split(';').next().unwrap_or("").trim();
    let Some(prefix) = media_type.get(..GRPC_CONTENT_TYPE.len()) else {
        return false;
    };
    if !prefix.eq_ignore_ascii_case(GRPC_CONTENT_TYPE) {
        return false;
    }
    let suffix = &media_type[GRPC_CONTENT_TYPE.len()..];
    if suffix.is_empty() {
        return true;
    }
    let Some(subtype) = suffix.strip_prefix('+') else {
        return false;
    };
    !subtype.is_empty() && subtype.bytes().all(is_http_token_byte)
}

fn send_http_error(mut respond: SendResponse<Bytes>, status: StatusCode, allow_post: bool) {
    let mut builder = Response::builder().status(status);
    if allow_post {
        builder = builder.header(header::ALLOW, "POST");
    }
    if let Ok(response) = builder.body(()) {
        let _ = respond.send_response(response, true);
    }
}

fn start_open_call<'a, P, S>(
    server: &'a Server<P, S>,
    request: Request<RecvStream>,
    respond: SendResponse<Bytes>,
    open_bodies: &mut Vec<OpenBody>,
    handlers: &mut FuturesUnordered<Pin<Box<dyn Future<Output = ()> + 'a>>>,
) where
    P: 'a,
    S: DispatchService<P> + ?Sized + 'a,
{
    let (mut parts, body) = request.into_parts();
    if parts.method != Method::POST {
        send_http_error(respond, StatusCode::METHOD_NOT_ALLOWED, true);
        drop(body);
        return;
    }
    if !is_grpc_content_type(&parts.headers) {
        send_http_error(respond, StatusCode::UNSUPPORTED_MEDIA_TYPE, false);
        drop(body);
        return;
    }

    let path = parts.uri.path().to_owned();
    parts.headers.remove(header::CONTENT_TYPE);
    parts.headers.remove(header::TE);
    let metadata = Metadata::from(parts.headers);
    let (tx, chunks) = byte_chunk_channel();
    let chunks = chunks.with_max_decoding_message_size(server.max_decoding_message_size());
    open_bodies.push(OpenBody { body, tx });

    let writer: Box<dyn ResponseWriter + 'a> = Box::new(H2GrpcWriter::new(respond));
    handlers.push(Box::pin(async move {
        let path_ref = path.as_str();
        let _ = server.dispatch(path_ref, metadata, chunks, writer).await;
    }));
}

enum ConnEvent {
    Shutdown,
    Accepted(Box<(Request<RecvStream>, SendResponse<Bytes>)>),
    BodyChunk {
        index: usize,
        chunk: Bytes,
    },
    BodyEnd {
        index: usize,
    },
    BodyError {
        index: usize,
        error: H2CrateError,
    },
    ReceiverDropped {
        index: usize,
    },
    AcceptClosed,
    ConnClosed(Result<(), H2CrateError>),
    /// Defensive fallback if `poll_closed` resolves `Ok(())` while an
    /// `OpenBody` still yields `Pending` (on real `h2` EOF, `poll_data` yields
    /// `Some(Err(BrokenPipe))` -> `BodyError` first).
    IncompleteBodies,
    Closed,
}

async fn next_event<'a, T, F>(
    conn: &mut Connection<T, Bytes>,
    open_bodies: &mut [OpenBody],
    handlers: &mut FuturesUnordered<Pin<Box<dyn Future<Output = ()> + 'a>>>,
    phase: ConnPhase,
    mut shutdown: Option<Pin<&mut F>>,
) -> ConnEvent
where
    T: AsyncRead + AsyncWrite + Unpin,
    F: Future<Output = ()>,
{
    poll_fn(|cx| {
        if phase == ConnPhase::Accepting
            && let Some(sig) = shutdown.as_mut()
            && sig.as_mut().poll(cx).is_ready()
        {
            return Poll::Ready(ConnEvent::Shutdown);
        }

        // Reap abandoned request streams and feed active ones. Each DATA chunk
        // carries a flow-control drop guard so capacity is released when the
        // consumer finishes with it or drops `ByteChunkStream`.
        for (index, stream) in open_bodies.iter_mut().enumerate() {
            if stream.tx.poll_receiver_dropped(cx).is_ready() {
                return Poll::Ready(ConnEvent::ReceiverDropped { index });
            }
            if let Poll::Ready(ready) = stream.body.poll_data(cx) {
                return match ready {
                    Some(Ok(chunk)) => Poll::Ready(ConnEvent::BodyChunk {
                        index,
                        chunk: into_flow_controlled_bytes(chunk, stream.body.flow_control()),
                    }),
                    Some(Err(e)) => Poll::Ready(ConnEvent::BodyError { index, error: e }),
                    None => Poll::Ready(ConnEvent::BodyEnd { index }),
                };
            }
        }

        // Drain all ready handlers before polling the connection so outbound
        // headers/DATA/trailers and released WINDOW_UPDATEs flush in the same tick.
        while let Poll::Ready(Some(())) = handlers.poll_next_unpin(cx) {}

        // Reap request bodies whose handlers just dropped `ByteChunkStream`
        // before flushing the connection so `RecvStream` cleanup queues
        // alongside the response trailers rather than on a later tick.
        for (index, stream) in open_bodies.iter().enumerate() {
            if stream.tx.poll_receiver_dropped(cx).is_ready() {
                return Poll::Ready(ConnEvent::ReceiverDropped { index });
            }
        }

        match phase {
            ConnPhase::Accepting => match conn.poll_accept(cx) {
                Poll::Ready(Some(Ok((request, respond)))) => {
                    return Poll::Ready(ConnEvent::Accepted(Box::new((request, respond))));
                }
                Poll::Ready(Some(Err(e))) => {
                    return Poll::Ready(ConnEvent::ConnClosed(Err(e)));
                }
                Poll::Ready(None) => return Poll::Ready(ConnEvent::AcceptClosed),
                Poll::Pending => {}
            },
            ConnPhase::Draining => {
                if let Poll::Ready(res) = conn.poll_closed(cx) {
                    return Poll::Ready(ConnEvent::ConnClosed(res));
                }
            }
            ConnPhase::Closed => {
                if !open_bodies.is_empty() {
                    return Poll::Ready(ConnEvent::IncompleteBodies);
                }
                if handlers.is_empty() {
                    return Poll::Ready(ConnEvent::Closed);
                }
            }
        }

        Poll::Pending
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::byte_chunks::ByteChunkStream;
    use crate::service::Service;
    use ::allocator_api2::alloc::Global;
    use ::core::time::Duration;
    use ::h2::client as h2_client;
    use ::http::HeaderValue;
    use ::std::sync::Mutex;
    use ::std::vec;
    use ::tokio::io::duplex;
    use ::tokio::sync::oneshot;
    use ::tokio::time::timeout;

    struct LargeGatedService {
        entered: Mutex<Option<oneshot::Sender<()>>>,
        release: Mutex<Option<oneshot::Receiver<()>>>,
        payload: Vec<u8>,
    }

    impl Service<Global> for LargeGatedService {
        fn handles_path(&self, _path: &str) -> bool {
            true
        }

        async fn call<'a>(
            &'a self,
            _path: &'a str,
            _request_alloc: Global,
            _metadata: Metadata,
            mut chunks: ByteChunkStream,
            mut writer: Box<dyn ResponseWriter + 'a>,
        ) -> Result<(), Status>
        where
            Global: 'a,
        {
            while chunks.next().await.is_some() {}
            let entered = self
                .entered
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .take();
            if let Some(tx) = entered {
                let _ = tx.send(());
            }
            let release = self
                .release
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .take();
            if let Some(rx) = release {
                let _ = rx.await;
            }
            writer.send_headers(&Metadata::new())?;
            writer.send_message_payload(&self.payload).await?;
            writer.send_status(&Status::ok())
        }
    }

    #[test]
    fn is_grpc_content_type_cases() {
        let valid = [
            "application/grpc",
            "application/grpc+proto",
            "application/grpc+PROTO",
            "application/grpc+json",
            "application/grpc; charset=utf-8",
            "application/grpc ; charset=utf-8",
            "application/grpc+proto;charset=utf-8",
            "application/grpc+proto; charset=utf-8",
            "APPLICATION/GRPC",
            " application/grpc ",
            "application/grpc\t",
        ];
        for raw in valid {
            let mut headers = HeaderMap::new();
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_str(raw).unwrap());
            assert!(is_grpc_content_type(&headers), "expected valid: {raw:?}");
        }

        let invalid = [
            "",
            "text/plain",
            "application/grpc-web",
            "application/grpcfoo",
            "application/grpc foo",
            "application/grpc+",
            "application/grpc+;",
        ];
        for raw in invalid {
            let mut headers = HeaderMap::new();
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_str(raw).unwrap());
            assert!(!is_grpc_content_type(&headers), "expected invalid: {raw:?}");
        }

        // Non-UTF-8 content-type
        let mut non_utf8 = HeaderMap::new();
        non_utf8.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_bytes(b"application/grpc\xff").unwrap(),
        );
        assert!(!is_grpc_content_type(&non_utf8));

        // Missing content-type
        assert!(!is_grpc_content_type(&HeaderMap::new()));

        // Duplicate content-type headers
        let mut dup = HeaderMap::new();
        dup.append(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/grpc"),
        );
        dup.append(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/grpc"),
        );
        assert!(!is_grpc_content_type(&dup));
    }

    /// Directly enters `ConnPhase::Draining` because `h2` 0.4.21 couples
    /// `poll_accept` to `poll_closed` (returning `None` only once closed).
    /// Dropping `send_req` leaves `conn_task` alive while `body` holds the
    /// open stream reference, so the server must drive `conn.poll_closed` to
    /// process `WINDOW_UPDATE`s and flush the 128 KiB response + trailers.
    #[tokio::test(flavor = "current_thread")]
    async fn draining_phase_drives_poll_closed_for_window_update_and_flush() {
        const PAYLOAD_LEN: usize = 128 * 1024;
        let payload = vec![0xab; PAYLOAD_LEN];
        let (entered_tx, entered_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        let server = Server::builder()
            .request_allocator(Global)
            .add_service(LargeGatedService {
                entered: Mutex::new(Some(entered_tx)),
                release: Mutex::new(Some(release_rx)),
                payload: payload.clone(),
            })
            .build();

        let (client_io, server_io) = duplex(64 * 1024);

        let server_task = async move {
            let mut conn = h2_server::handshake(server_io).await.expect("handshake");
            let (request, respond) = conn.accept().await.expect("some").expect("accepted");
            let mut open_bodies = Vec::new();
            let mut handlers = FuturesUnordered::new();
            start_open_call(&server, request, respond, &mut open_bodies, &mut handlers);
            run_loop(&server, conn, open_bodies, handlers, ConnPhase::Draining).await
        };

        let client_task = async move {
            let (mut send_req, conn) = h2_client::handshake(client_io).await.expect("handshake");
            let conn_task = ::tokio::spawn(async move {
                let _ = conn.await;
            });
            poll_fn(|cx| send_req.poll_ready(cx)).await.expect("ready");
            let req = Request::builder()
                .method(Method::POST)
                .uri("/test.Svc/Large")
                .header(header::CONTENT_TYPE, "application/grpc")
                .header("te", "trailers")
                .body(())
                .expect("req");
            let (resp_fut, send_stream) = send_req.send_request(req, true).expect("send");
            timeout(Duration::from_secs(5), entered_rx)
                .await
                .expect("entered timeout")
                .expect("entered");
            drop(send_stream);
            drop(send_req);
            let _ = release_tx.send(());

            let resp = timeout(Duration::from_secs(5), resp_fut)
                .await
                .expect("response timeout")
                .expect("response");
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
            let trailers = body.trailers().await.expect("trailers").expect("some");
            assert_eq!(trailers.get("grpc-status").unwrap(), "0");
            assert_eq!(received.len(), 5 + PAYLOAD_LEN);
            assert_eq!(&received[5..], payload.as_slice());
            drop(body);
            let _ = conn_task.await;
        };

        let (server_res, ()) = ::tokio::join!(
            async {
                timeout(Duration::from_secs(5), server_task)
                    .await
                    .expect("server drain timeout")
            },
            client_task
        );
        server_res.expect("draining run_loop should exit cleanly");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn closed_phase_fails_remaining_incomplete_open_bodies() {
        let server = Server::builder()
            .request_allocator(Global)
            .add_service(LargeGatedService {
                entered: Mutex::new(None),
                release: Mutex::new(None),
                payload: Vec::new(),
            })
            .build();
        let (client_io, server_io) = duplex(16 * 1024);

        let server_task = async move {
            let mut conn = h2_server::handshake(server_io).await.expect("handshake");
            let (request, _respond) = conn.accept().await.expect("some").expect("accepted");
            let (tx, chunks) = byte_chunk_channel();
            let open_bodies = vec![OpenBody {
                body: request.into_body(),
                tx,
            }];
            let res = run_loop(
                &server,
                conn,
                open_bodies,
                FuturesUnordered::new(),
                ConnPhase::Closed,
            )
            .await;
            (res, chunks)
        };

        let client_task = async move {
            let (mut send_req, conn) = h2_client::handshake(client_io).await.expect("handshake");
            let _conn_task = ::tokio::spawn(async move {
                let _ = conn.await;
            });
            poll_fn(|cx| send_req.poll_ready(cx)).await.expect("ready");
            let req = Request::builder()
                .method(Method::POST)
                .uri("/test.Svc/Incomplete")
                .header(header::CONTENT_TYPE, "application/grpc")
                .body(())
                .expect("req");
            let (_resp_fut, send_stream) = send_req.send_request(req, false).expect("send");
            (send_req, send_stream)
        };

        let ((server_res, mut chunks), _client_keepalive) =
            timeout(Duration::from_secs(5), async {
                ::tokio::join!(server_task, client_task)
            })
            .await
            .expect("timeout");

        assert!(
            server_res.is_err(),
            "expected error for incomplete open bodies"
        );
        let status = chunks
            .next()
            .await
            .expect("error item")
            .expect_err("expected Unavailable");
        assert_eq!(status.code(), Code::Unavailable);
        assert!(chunks.next().await.is_none(), "stream should be closed");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn draining_phase_error_fails_active_open_bodies() {
        use ::tokio::io::AsyncWriteExt as _;

        let server = Server::builder()
            .request_allocator(Global)
            .add_service(LargeGatedService {
                entered: Mutex::new(None),
                release: Mutex::new(None),
                payload: Vec::new(),
            })
            .build();
        let (mut client_io, server_io) = duplex(16 * 1024);
        let (accepted_tx, accepted_rx) = oneshot::channel();

        let server_task = async move {
            let mut conn = h2_server::handshake(server_io).await.expect("handshake");
            let (request, _respond) = conn.accept().await.expect("some").expect("accepted");
            let _ = accepted_tx.send(());
            let (tx, chunks) = byte_chunk_channel();
            let open_bodies = vec![OpenBody {
                body: request.into_body(),
                tx,
            }];
            let res = run_loop(
                &server,
                conn,
                open_bodies,
                FuturesUnordered::new(),
                ConnPhase::Draining,
            )
            .await;
            (res, chunks)
        };

        let client_task = async move {
            // Write HTTP/2 client preface + SETTINGS + HEADERS for stream 1 (no
            // END_STREAM), wait until `conn.accept()` returns so `run_loop` is
            // entered, then inject a malformed frame to trigger a protocol
            // error in `conn.poll_closed`.
            const CLIENT_PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";
            // Empty SETTINGS frame (type=0x04, flags=0, stream=0, len=0)
            const SETTINGS_FRAME: [u8; 9] = [0, 0, 0, 0x04, 0, 0, 0, 0, 0];
            // Minimal valid HPACK HEADERS frame for stream 1 (END_HEADERS, no END_STREAM):
            // :method=POST (0x83), :scheme=http (0x86), :path=/ (0x84),
            // content-type=application/grpc (literal header field with incremental indexing, idx 31).
            const HEADERS_PAYLOAD: &[u8] = &[
                0x83, 0x86, 0x84, 0x5f, 0x10, b'a', b'p', b'p', b'l', b'i', b'c', b'a', b't', b'i',
                b'o', b'n', b'/', b'g', b'r', b'p', b'c',
            ];
            client_io.write_all(CLIENT_PREFACE).await.expect("preface");
            client_io
                .write_all(&SETTINGS_FRAME)
                .await
                .expect("settings");
            let len = HEADERS_PAYLOAD.len() as u32;
            let header = [
                (len >> 16) as u8,
                (len >> 8) as u8,
                len as u8,
                0x01, // HEADERS
                0x04, // END_HEADERS (no END_STREAM)
                0,
                0,
                0,
                1, // stream 1
            ];
            client_io.write_all(&header).await.expect("headers hdr");
            client_io
                .write_all(HEADERS_PAYLOAD)
                .await
                .expect("headers payload");
            client_io.flush().await.expect("flush headers");

            timeout(Duration::from_secs(5), accepted_rx)
                .await
                .expect("accepted timeout")
                .expect("accepted");

            // Frame with invalid length (WINDOW_UPDATE must have length 4, send 0)
            const BAD_WINDOW_UPDATE: [u8; 9] = [0, 0, 0, 0x08, 0, 0, 0, 0, 0];
            client_io
                .write_all(&BAD_WINDOW_UPDATE)
                .await
                .expect("bad frame");
            client_io.flush().await.expect("flush bad frame");
            client_io
        };

        let ((server_res, mut chunks), _client_io) = timeout(Duration::from_secs(5), async {
            ::tokio::join!(server_task, client_task)
        })
        .await
        .expect("timeout");

        assert!(
            server_res.is_err(),
            "expected error from poll_closed during drain"
        );
        let status = chunks
            .next()
            .await
            .expect("error item")
            .expect_err("expected Unavailable");
        assert_eq!(status.code(), Code::Unavailable);
        assert!(chunks.next().await.is_none(), "stream should be closed");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn serve_io_with_shutdown_drains_inflight_large_response_while_client_stays_open() {
        const PAYLOAD_LEN: usize = 128 * 1024;
        let payload = vec![0xcd; PAYLOAD_LEN];
        let (entered_tx, entered_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let server = Server::builder()
            .request_allocator(Global)
            .add_service(LargeGatedService {
                entered: Mutex::new(Some(entered_tx)),
                release: Mutex::new(Some(release_rx)),
                payload: payload.clone(),
            })
            .build();

        let (client_io, server_io) = duplex(64 * 1024);

        let server_task = async move {
            serve_io_with_shutdown(&server, server_io, async move {
                let _ = shutdown_rx.await;
            })
            .await
        };

        let client_task = async move {
            let (mut send_req, conn) = h2_client::handshake(client_io).await.expect("handshake");
            let conn_task = ::tokio::spawn(async move {
                let _ = conn.await;
            });
            poll_fn(|cx| send_req.poll_ready(cx)).await.expect("ready");
            let req = Request::builder()
                .method(Method::POST)
                .uri("/test.Svc/Large")
                .header(header::CONTENT_TYPE, "application/grpc")
                .header("te", "trailers")
                .body(())
                .expect("req");
            let (resp_fut, send_stream) = send_req.send_request(req, true).expect("send");
            timeout(Duration::from_secs(5), entered_rx)
                .await
                .expect("entered timeout")
                .expect("entered");
            drop(send_stream);

            // Trigger graceful shutdown while the handler is still gated and
            // while `send_req` remains open on the client side.
            shutdown_tx.send(()).expect("shutdown");
            let _ = release_tx.send(());

            let resp = timeout(Duration::from_secs(5), resp_fut)
                .await
                .expect("response timeout")
                .expect("response");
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
            let trailers = body.trailers().await.expect("trailers").expect("some");
            assert_eq!(trailers.get("grpc-status").unwrap(), "0");
            assert_eq!(received.len(), 5 + PAYLOAD_LEN);
            assert_eq!(&received[5..], payload.as_slice());
            drop(body);

            // Keep `send_req` alive until after `server_task` exits cleanly.
            (send_req, conn_task)
        };

        let (server_res, (_keep_send_req, conn_task)) = ::tokio::join!(
            async {
                timeout(Duration::from_secs(5), server_task)
                    .await
                    .expect("server graceful shutdown timeout")
            },
            client_task,
        );
        server_res.expect("serve_io_with_shutdown should exit cleanly while client stays open");
        let _ = timeout(Duration::from_secs(5), conn_task).await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn serve_io_with_shutdown_cancels_pending_handshake_cleanly() {
        let server = Server::builder()
            .request_allocator(Global)
            .add_service(LargeGatedService {
                entered: Mutex::new(None),
                release: Mutex::new(None),
                payload: Vec::new(),
            })
            .build();
        let (_client_io, server_io) = duplex(1024);
        let (shutdown_tx, shutdown_rx) = oneshot::channel();

        let server_task = async move {
            serve_io_with_shutdown(&server, server_io, async move {
                let _ = shutdown_rx.await;
            })
            .await
        };

        let trigger = async move {
            shutdown_tx.send(()).expect("shutdown");
        };

        let (server_res, ()) = ::tokio::join!(
            async {
                timeout(Duration::from_secs(5), server_task)
                    .await
                    .expect("pending handshake shutdown timeout")
            },
            trigger,
        );
        server_res.expect("pending handshake should exit Ok(()) on shutdown");
    }
}
