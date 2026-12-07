//! In-task HTTP/2 multiplexing: accept, feed request bodies, poll open handlers.
//!
//! One long-lived bidi (or slow handler) does not freeze accept or sibling
//! streams: request DATA is pushed into [`crate::ByteChunkStream`] channels
//! while handler futures are polled on the same task.

use super::error::H2Error;
use super::writer::H2GrpcWriter;
use crate::byte_chunks::{ByteChunkSender, byte_chunk_channel};
use crate::grpc_write::GrpcWrite;
use crate::metadata::Metadata;
use crate::server::Server;
use crate::service::RoutedService;
use crate::status::{Code, Status};
use ::allocator_api2::alloc::Allocator;
use ::bytes::Bytes;
use ::core::future::Future;
use ::core::pin::Pin;
use ::core::task::Poll;
use ::futures_util::stream::{FuturesUnordered, StreamExt as _};
use ::h2::server::{self as h2_server, SendResponse};
use ::h2::{RecvStream, server::Connection};
use ::http::Request;
use ::std::future::poll_fn;
use ::std::vec::Vec;
use ::tokio::io::{AsyncRead, AsyncWrite};
use ::tokio::net::TcpStream;

struct OpenBody {
    body: RecvStream,
    tx: ByteChunkSender,
}

/// Handshake and serve one TCP connection with concurrent open-stream calls.
pub(super) async fn serve_connection<AReq, S>(
    server: &Server<AReq, S>,
    tcp: TcpStream,
) -> Result<(), H2Error>
where
    AReq: Allocator + Clone,
    S: RoutedService<AReq>,
{
    let conn = h2_server::handshake(tcp).await?;
    run(server, conn).await
}

async fn run<'a, AReq, S, T>(
    server: &'a Server<AReq, S>,
    mut conn: Connection<T, Bytes>,
) -> Result<(), H2Error>
where
    AReq: Allocator + Clone + 'a,
    S: RoutedService<AReq> + 'a,
    T: AsyncRead + AsyncWrite + Unpin,
{
    let mut open_bodies: Vec<OpenBody> = Vec::new();
    let mut handlers: FuturesUnordered<Pin<Box<dyn Future<Output = ()> + 'a>>> =
        FuturesUnordered::new();
    let mut accepting = true;

    loop {
        if !accepting && open_bodies.is_empty() && handlers.is_empty() {
            return Ok(());
        }

        match next_event(&mut conn, &mut open_bodies, &mut handlers, accepting).await? {
            ConnEvent::Accepted(accepted) => {
                let (request, respond) = *accepted;
                start_open_call(server, request, respond, &mut open_bodies, &mut handlers);
            }
            ConnEvent::BodyChunk { index, chunk } => {
                let len = chunk.len();
                let stream = &mut open_bodies[index];
                stream
                    .body
                    .flow_control()
                    .release_capacity(len)
                    .map_err(H2Error::from)?;
                if let Err(status) = stream.tx.send_chunk(chunk) {
                    stream.tx.send_error(status);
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
            ConnEvent::HandlerDone => {}
            ConnEvent::AcceptClosed => {
                accepting = false;
                for stream in open_bodies.drain(..) {
                    stream
                        .tx
                        .send_error(Status::new(Code::Unavailable, "HTTP/2 connection closed"));
                    stream.tx.close();
                }
            }
        }
    }
}

fn start_open_call<'a, AReq, S>(
    server: &'a Server<AReq, S>,
    request: Request<RecvStream>,
    respond: SendResponse<Bytes>,
    open_bodies: &mut Vec<OpenBody>,
    handlers: &mut FuturesUnordered<Pin<Box<dyn Future<Output = ()> + 'a>>>,
) where
    AReq: Allocator + Clone + 'a,
    S: RoutedService<AReq> + 'a,
{
    let path = request.uri().path().to_owned();
    let metadata = Metadata::from(request.headers().clone());
    let body = request.into_body();
    let (tx, chunks) = byte_chunk_channel();
    open_bodies.push(OpenBody { body, tx });

    let request_alloc = server.request_allocator();
    let service = server.service();
    let writer: Box<dyn GrpcWrite + 'a> = Box::new(H2GrpcWriter::new(respond));
    handlers.push(Box::pin(async move {
        let path_ref = path.as_str();
        let _ = service
            .drive(path_ref, request_alloc, metadata, chunks, writer)
            .await;
    }));
}

enum ConnEvent {
    Accepted(Box<(Request<RecvStream>, SendResponse<Bytes>)>),
    BodyChunk { index: usize, chunk: Bytes },
    BodyEnd { index: usize },
    BodyError { index: usize, error: ::h2::Error },
    HandlerDone,
    AcceptClosed,
}

async fn next_event<'a, T>(
    conn: &mut Connection<T, Bytes>,
    open_bodies: &mut [OpenBody],
    handlers: &mut FuturesUnordered<Pin<Box<dyn Future<Output = ()> + 'a>>>,
    accepting: bool,
) -> Result<ConnEvent, H2Error>
where
    T: AsyncRead + AsyncWrite + Unpin,
{
    poll_fn(|cx| {
        // Prefer feeding request bodies so Streaming handlers can progress.
        for (index, stream) in open_bodies.iter_mut().enumerate() {
            if let Poll::Ready(ready) = stream.body.poll_data(cx) {
                return match ready {
                    Some(Ok(chunk)) => Poll::Ready(Ok(ConnEvent::BodyChunk { index, chunk })),
                    Some(Err(e)) => Poll::Ready(Ok(ConnEvent::BodyError { index, error: e })),
                    None => Poll::Ready(Ok(ConnEvent::BodyEnd { index })),
                };
            }
        }

        if let Poll::Ready(Some(())) = handlers.poll_next_unpin(cx) {
            return Poll::Ready(Ok(ConnEvent::HandlerDone));
        }

        if accepting {
            match conn.poll_accept(cx) {
                Poll::Ready(Some(Ok((request, respond)))) => {
                    return Poll::Ready(Ok(ConnEvent::Accepted(Box::new((request, respond)))));
                }
                Poll::Ready(Some(Err(e))) => return Poll::Ready(Err(e.into())),
                Poll::Ready(None) => {
                    if open_bodies.is_empty() && handlers.is_empty() {
                        return Poll::Ready(Ok(ConnEvent::AcceptClosed));
                    }
                    // Connection closed while calls remain: fail incomplete bodies.
                    if !open_bodies.is_empty() {
                        return Poll::Ready(Err(H2Error::message(
                            "HTTP/2 connection closed with incomplete request streams",
                        )));
                    }
                    // Handlers still running (e.g. producing responses) — keep polling.
                    return Poll::Pending;
                }
                Poll::Pending => {}
            }
        } else if open_bodies.is_empty() && handlers.is_empty() {
            return Poll::Ready(Ok(ConnEvent::AcceptClosed));
        }

        Poll::Pending
    })
    .await
}
