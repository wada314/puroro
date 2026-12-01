//! In-task HTTP/2 stream multiplexing for one connection.
//!
//! This module is wire / HTTP only: it accepts concurrent HTTP/2 streams on a
//! single `AsyncRead + AsyncWrite`, assembles each stream's DATA chunks into one
//! body, and yields completed HTTP unaries. No protobuf decode and no request
//! allocator live here — callers apply `AReq` when dispatching gRPC.

use super::error::H2Error;
use ::bytes::{Bytes, BytesMut};
use ::h2::server::{self as h2_server, SendResponse};
use ::h2::{RecvStream, server::Connection};
use ::http::{HeaderMap, Request};
use ::std::future::poll_fn;
use ::std::task::Poll;
use ::tokio::io::{AsyncRead, AsyncWrite};
use ::tokio::net::TcpStream;

/// One HTTP/2 stream whose request body is fully buffered and ready to dispatch.
pub(super) struct CompletedHttpUnary {
    pub path: String,
    pub headers: HeaderMap,
    pub body: Bytes,
    pub respond: SendResponse<Bytes>,
}

/// Drives one HTTP/2 connection without spawning tasks.
pub(super) struct Http2UnaryConn<T> {
    conn: Connection<T, Bytes>,
    inflight: Vec<InFlight>,
    accepting: bool,
}

impl Http2UnaryConn<TcpStream> {
    pub(super) async fn handshake(tcp: TcpStream) -> Result<Self, H2Error> {
        let conn = h2_server::handshake(tcp).await?;
        Ok(Self {
            conn,
            inflight: Vec::new(),
            accepting: true,
        })
    }
}

impl<T> Http2UnaryConn<T>
where
    T: AsyncRead + AsyncWrite + Unpin,
{
    /// Next fully-buffered HTTP unary, or `None` when the connection is done.
    pub(super) async fn next_completed(&mut self) -> Result<Option<CompletedHttpUnary>, H2Error> {
        loop {
            if !self.accepting && self.inflight.is_empty() {
                return Ok(None);
            }

            match self.next_event().await? {
                ConnEvent::Accepted(accepted) => {
                    let (request, respond) = *accepted;
                    self.inflight.push(InFlight::from_request(request, respond));
                }
                ConnEvent::BodyChunk { index, chunk } => {
                    let stream = &mut self.inflight[index];
                    let len = chunk.len();
                    stream.buf.extend_from_slice(&chunk);
                    stream
                        .body
                        .flow_control()
                        .release_capacity(len)
                        .map_err(H2Error::from)?;
                }
                ConnEvent::BodyEnd { index } => {
                    let stream = self.inflight.swap_remove(index);
                    return Ok(Some(stream.into_completed()));
                }
                ConnEvent::AcceptClosed => {
                    self.accepting = false;
                }
            }
        }
    }

    async fn next_event(&mut self) -> Result<ConnEvent, H2Error> {
        poll_fn(|cx| {
            // Prefer draining existing HTTP/2 stream bodies so flow-control moves.
            for (index, stream) in self.inflight.iter_mut().enumerate() {
                if let Poll::Ready(ready) = stream.body.poll_data(cx) {
                    return match ready {
                        Some(Ok(chunk)) => Poll::Ready(Ok(ConnEvent::BodyChunk { index, chunk })),
                        Some(Err(e)) => Poll::Ready(Err(e.into())),
                        None => Poll::Ready(Ok(ConnEvent::BodyEnd { index })),
                    };
                }
            }

            // Keep polling accept so the HTTP/2 connection drives reads/writes.
            // `Ready(None)` means h2's connection is fully closed (`poll_closed`
            // ready). Bodies still `Pending` after that will not be woken — fail
            // instead of parking forever.
            match self.conn.poll_accept(cx) {
                Poll::Ready(Some(Ok((request, respond)))) => {
                    Poll::Ready(Ok(ConnEvent::Accepted(Box::new((request, respond)))))
                }
                Poll::Ready(Some(Err(e))) => Poll::Ready(Err(e.into())),
                Poll::Ready(None) => {
                    if self.inflight.is_empty() {
                        Poll::Ready(Ok(ConnEvent::AcceptClosed))
                    } else {
                        Poll::Ready(Err(H2Error::message(
                            "HTTP/2 connection closed with incomplete request streams",
                        )))
                    }
                }
                Poll::Pending => Poll::Pending,
            }
        })
        .await
    }
}

/// Read all HTTP/2 DATA chunks from one stream body (spawned / single-stream path).
pub(super) async fn read_stream_body(body: &mut RecvStream) -> Result<Bytes, H2Error> {
    let mut buf = BytesMut::new();
    while let Some(chunk) = body.data().await {
        let chunk = chunk?;
        let len = chunk.len();
        buf.extend_from_slice(&chunk);
        body.flow_control()
            .release_capacity(len)
            .map_err(H2Error::from)?;
    }
    Ok(buf.freeze())
}

struct InFlight {
    path: String,
    headers: HeaderMap,
    body: RecvStream,
    respond: SendResponse<Bytes>,
    buf: BytesMut,
}

impl InFlight {
    fn from_request(request: Request<RecvStream>, respond: SendResponse<Bytes>) -> Self {
        let path = request.uri().path().to_owned();
        let headers = request.headers().clone();
        let body = request.into_body();
        Self {
            path,
            headers,
            body,
            respond,
            buf: BytesMut::new(),
        }
    }

    fn into_completed(self) -> CompletedHttpUnary {
        CompletedHttpUnary {
            path: self.path,
            headers: self.headers,
            body: self.buf.freeze(),
            respond: self.respond,
        }
    }
}

enum ConnEvent {
    Accepted(Box<(Request<RecvStream>, SendResponse<Bytes>)>),
    BodyChunk { index: usize, chunk: Bytes },
    BodyEnd { index: usize },
    AcceptClosed,
}
