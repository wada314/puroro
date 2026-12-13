//! In-task HTTP/2 multiplexing: accept, feed request bodies, poll open handlers.
//!
//! One long-lived bidi (or slow handler) does not freeze accept or sibling
//! streams: request DATA is pushed into [`crate::ByteChunkStream`] channels
//! while handler futures are polled on the same task.

use super::error::H2Error;
use super::flow::into_flow_controlled_bytes;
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
use ::h2::server::{self as h2_server, Connection, SendResponse};
use ::h2::{Error as H2CrateError, RecvStream};
use ::http::Request;
use ::std::boxed::Box;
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
                accepting = false;
                if !open_bodies.is_empty() {
                    for stream in open_bodies.drain(..) {
                        stream
                            .tx
                            .send_error(Status::new(Code::Unavailable, "HTTP/2 connection closed"));
                        stream.tx.close();
                    }
                    return Err(H2Error::message(
                        "HTTP/2 connection closed with incomplete request streams",
                    ));
                }
            }
            ConnEvent::Closed => return Ok(()),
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
    let chunks = chunks.with_max_decoding_message_size(server.max_decoding_message_size());
    open_bodies.push(OpenBody { body, tx });

    let request_alloc = server.request_allocator();
    let service = server.service();
    let writer: Box<dyn GrpcWrite + 'a> = Box::new(H2GrpcWriter::new(respond));
    handlers.push(Box::pin(async move {
        let path_ref = path.as_str();
        let _ = service
            .call(path_ref, request_alloc, metadata, chunks, writer)
            .await;
    }));
}

enum ConnEvent {
    Accepted(Box<(Request<RecvStream>, SendResponse<Bytes>)>),
    BodyChunk { index: usize, chunk: Bytes },
    BodyEnd { index: usize },
    BodyError { index: usize, error: H2CrateError },
    ReceiverDropped { index: usize },
    AcceptClosed,
    Closed,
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
        // Reap abandoned request streams and feed active ones. Each DATA chunk
        // carries a flow-control drop guard so capacity is released when the
        // consumer finishes with it or drops `ByteChunkStream`.
        for (index, stream) in open_bodies.iter_mut().enumerate() {
            if stream.tx.poll_receiver_dropped(cx).is_ready() {
                return Poll::Ready(Ok(ConnEvent::ReceiverDropped { index }));
            }
            if let Poll::Ready(ready) = stream.body.poll_data(cx) {
                return match ready {
                    Some(Ok(chunk)) => Poll::Ready(Ok(ConnEvent::BodyChunk {
                        index,
                        chunk: into_flow_controlled_bytes(chunk, stream.body.flow_control()),
                    })),
                    Some(Err(e)) => Poll::Ready(Ok(ConnEvent::BodyError { index, error: e })),
                    None => Poll::Ready(Ok(ConnEvent::BodyEnd { index })),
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
                return Poll::Ready(Ok(ConnEvent::ReceiverDropped { index }));
            }
        }

        if !accepting && open_bodies.is_empty() && handlers.is_empty() {
            return Poll::Ready(Ok(ConnEvent::Closed));
        }

        if accepting {
            match conn.poll_accept(cx) {
                Poll::Ready(Some(Ok((request, respond)))) => {
                    return Poll::Ready(Ok(ConnEvent::Accepted(Box::new((request, respond)))));
                }
                Poll::Ready(Some(Err(e))) => return Poll::Ready(Err(e.into())),
                Poll::Ready(None) => return Poll::Ready(Ok(ConnEvent::AcceptClosed)),
                Poll::Pending => {}
            }
        }

        Poll::Pending
    })
    .await
}
