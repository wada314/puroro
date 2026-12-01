//! HTTP/2 server accept loop and per-connection unary dispatch.

use super::error::H2Error;
use crate::metadata::Metadata;
use crate::server::Server;
use crate::service::RoutedService;
use crate::unary::UnaryOutcome;
use ::allocator_api2::alloc::Allocator;
use ::bytes::{Bytes, BytesMut};
use ::h2::server::{self as h2_server, SendResponse};
use ::h2::{RecvStream, server::Connection};
use ::http::{Request, Response, header};
use ::std::future::poll_fn;
use ::std::net::SocketAddr;
use ::std::task::Poll;
use ::tokio::io::{AsyncRead, AsyncWrite};
use ::tokio::net::{TcpListener, TcpStream};

const GRPC_CONTENT_TYPE: &str = "application/grpc";

impl<AReq, S> Server<AReq, S>
where
    AReq: Allocator + Clone + Send + Sync + 'static,
    S: RoutedService<AReq> + Clone + Send + Sync + 'static,
{
    /// Bind `addr` and serve over HTTP/2, spawning one task per TCP connection.
    ///
    /// For `!Send` request allocators, accept on the owning task and call
    /// [`serve_h2_connection`](Self::serve_h2_connection) instead.
    pub async fn serve_h2(self, addr: SocketAddr) -> Result<(), H2Error> {
        let listener = TcpListener::bind(addr).await?;
        loop {
            let (tcp, _) = listener.accept().await?;
            let server = self.clone();
            ::tokio::spawn(async move {
                if let Err(e) = serve_h2_connection_spawned(tcp, server).await {
                    ::std::eprintln!("puroro-rpc h2 connection error: {e}");
                }
            });
        }
    }
}

impl<AReq, S> Server<AReq, S>
where
    AReq: Allocator + Clone,
    S: RoutedService<AReq>,
{
    /// Run HTTP/2 unary streams for one TCP connection without spawning tasks.
    ///
    /// `AReq` need not be `Send`: keep the allocator on this task, build the
    /// server with it, then call this. Concurrent streams on the connection are
    /// accepted and their bodies are read concurrently; completed unaries are
    /// dispatched one at a time on this task (sync handlers).
    pub async fn serve_h2_connection(&self, tcp: TcpStream) -> Result<(), H2Error> {
        let mut conn = h2_server::handshake(tcp).await?;
        let mut inflight: Vec<InFlight> = Vec::new();
        let mut accepting = true;

        loop {
            if !accepting && inflight.is_empty() {
                return Ok(());
            }

            match next_connection_event(&mut conn, &mut inflight, accepting).await? {
                ConnectionEvent::Accepted(accepted) => {
                    let (request, respond) = *accepted;
                    inflight.push(InFlight::from_request(request, respond));
                }
                ConnectionEvent::BodyChunk { index, chunk } => {
                    let stream = &mut inflight[index];
                    let len = chunk.len();
                    stream.buf.extend_from_slice(&chunk);
                    stream
                        .body
                        .flow_control()
                        .release_capacity(len)
                        .map_err(H2Error::from)?;
                }
                ConnectionEvent::BodyEnd { index } => {
                    let stream = inflight.swap_remove(index);
                    complete_unary(stream, self)?;
                }
                ConnectionEvent::AcceptClosed => {
                    accepting = false;
                }
            }
        }
    }
}

/// Like [`Server::serve_h2_connection`], but spawns each unary (needs `Send`).
async fn serve_h2_connection_spawned<AReq, S>(
    tcp: TcpStream,
    server: Server<AReq, S>,
) -> Result<(), H2Error>
where
    AReq: Allocator + Clone + Send + Sync + 'static,
    S: RoutedService<AReq> + Clone + Send + Sync + 'static,
{
    let mut conn = h2_server::handshake(tcp).await?;
    while let Some(result) = conn.accept().await {
        let (request, respond) = result?;
        let server = server.clone();
        ::tokio::spawn(async move {
            if let Err(e) = handle_unary_stream_detached(request, respond, &server).await {
                ::std::eprintln!("puroro-rpc h2 stream error: {e}");
            }
        });
    }
    Ok(())
}

struct InFlight {
    path: String,
    metadata: Metadata,
    body: RecvStream,
    respond: SendResponse<Bytes>,
    buf: BytesMut,
}

impl InFlight {
    fn from_request(request: Request<RecvStream>, respond: SendResponse<Bytes>) -> Self {
        let path = request.uri().path().to_owned();
        let metadata = Metadata::from(request.headers().clone());
        let body = request.into_body();
        Self {
            path,
            metadata,
            body,
            respond,
            buf: BytesMut::new(),
        }
    }
}

enum ConnectionEvent {
    Accepted(Box<(Request<RecvStream>, SendResponse<Bytes>)>),
    BodyChunk { index: usize, chunk: Bytes },
    BodyEnd { index: usize },
    AcceptClosed,
}

async fn next_connection_event<T>(
    conn: &mut Connection<T, Bytes>,
    inflight: &mut [InFlight],
    accepting: bool,
) -> Result<ConnectionEvent, H2Error>
where
    T: AsyncRead + AsyncWrite + Unpin,
{
    poll_fn(|cx| {
        // Prefer draining existing stream bodies so flow-control windows move.
        for (index, stream) in inflight.iter_mut().enumerate() {
            if let Poll::Ready(ready) = stream.body.poll_data(cx) {
                return match ready {
                    Some(Ok(chunk)) => Poll::Ready(Ok(ConnectionEvent::BodyChunk { index, chunk })),
                    Some(Err(e)) => Poll::Ready(Err(e.into())),
                    None => Poll::Ready(Ok(ConnectionEvent::BodyEnd { index })),
                };
            }
        }

        // Always poll accept so the connection drives flow-control and writes.
        match conn.poll_accept(cx) {
            Poll::Ready(Some(Ok((request, respond)))) => {
                Poll::Ready(Ok(ConnectionEvent::Accepted(Box::new((request, respond)))))
            }
            Poll::Ready(Some(Err(e))) => Poll::Ready(Err(e.into())),
            Poll::Ready(None) => {
                if accepting {
                    Poll::Ready(Ok(ConnectionEvent::AcceptClosed))
                } else {
                    // Already closed; body polls above registered wakers if needed.
                    Poll::Pending
                }
            }
            Poll::Pending => Poll::Pending,
        }
    })
    .await
}

fn complete_unary<AReq, S>(mut stream: InFlight, server: &Server<AReq, S>) -> Result<(), H2Error>
where
    AReq: Allocator + Clone,
    S: RoutedService<AReq>,
{
    let framed = stream.buf.freeze();
    let outcome = server.handle_unary(&stream.path, stream.metadata, &framed);
    let response = build_response(&outcome)?;
    let mut send = stream.respond.send_response(response, false)?;
    if !outcome.body.is_empty() {
        send.send_data(outcome.body, false)?;
    }
    send.send_trailers(outcome.trailers.into_header_map())?;
    Ok(())
}

async fn handle_unary_stream_detached<AReq, S>(
    request: Request<RecvStream>,
    mut respond: SendResponse<Bytes>,
    server: &Server<AReq, S>,
) -> Result<(), H2Error>
where
    AReq: Allocator + Clone,
    S: RoutedService<AReq>,
{
    let path = request.uri().path().to_owned();
    let metadata = Metadata::from(request.headers().clone());
    let mut body = request.into_body();
    let framed = read_body(&mut body).await?;

    let outcome = server.handle_unary(&path, metadata, &framed);
    let response = build_response(&outcome)?;
    let mut send = respond.send_response(response, false)?;
    if !outcome.body.is_empty() {
        send.send_data(outcome.body, false)?;
    }
    send.send_trailers(outcome.trailers.into_header_map())?;
    Ok(())
}

fn build_response(outcome: &UnaryOutcome) -> Result<Response<()>, H2Error> {
    let mut builder = Response::builder()
        .status(200)
        .header(header::CONTENT_TYPE, GRPC_CONTENT_TYPE);
    for (name, value) in outcome.headers.as_header_map().iter() {
        if name == header::CONTENT_TYPE {
            continue;
        }
        builder = builder.header(name, value);
    }
    builder.body(()).map_err(H2Error::from)
}

async fn read_body(body: &mut RecvStream) -> Result<Bytes, H2Error> {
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
