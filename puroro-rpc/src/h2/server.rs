//! Feature `h2` adapter: TCP / `h2` crate → [`UnaryIncoming`] → gRPC.

use super::conn_mux::{CompletedHttpUnary, Http2UnaryConn, read_stream_body};
use super::error::H2Error;
use crate::metadata::Metadata;
use crate::server::Server;
use crate::service::RoutedService;
use crate::transport::UnaryIncoming;
use crate::unary::UnaryOutcome;
use ::allocator_api2::alloc::Allocator;
use ::bytes::Bytes;
use ::h2::RecvStream;
use ::h2::server::{self as h2_server, SendResponse};
use ::http::{Request, Response, header};
use ::std::net::SocketAddr;
use ::tokio::net::{TcpListener, TcpStream};

const GRPC_CONTENT_TYPE: &str = "application/grpc";

/// Bind `addr` and serve over HTTP/2, spawning one Tokio task per TCP connection.
///
/// Adapter only: each completed HTTP/2 unary stream is handed to
/// [`Server::serve_unary`](crate::Server::serve_unary). For `!Send` request
/// allocators, accept TCP yourself and call [`serve_h2_connection`].
pub async fn serve_h2<AReq, S>(server: Server<AReq, S>, addr: SocketAddr) -> Result<(), H2Error>
where
    AReq: Allocator + Clone + Send + Sync + 'static,
    S: RoutedService<AReq> + Clone + Send + Sync + 'static,
{
    let listener = TcpListener::bind(addr).await?;
    loop {
        let (tcp, _) = listener.accept().await?;
        let server = server.clone();
        ::tokio::spawn(async move {
            if let Err(e) = serve_h2_connection_spawned(tcp, server).await {
                ::std::eprintln!("puroro-rpc h2 connection error: {e}");
            }
        });
    }
}

/// Drive one TCP connection's HTTP/2 streams into [`Server::serve_unary`].
///
/// `AReq` need not be `Send`: keep the allocator on this task. Concurrent
/// HTTP/2 streams are multiplexed in [`Http2UnaryConn`]; each completed HTTP
/// body becomes a [`UnaryIncoming`] and is dispatched with `AReq`.
///
/// Handlers run sequentially on this task: while `serve_unary` is in a sync
/// handler, the connection is not polled, so sibling-stream flow-control does
/// not advance. That stall is accepted for phase 4; overlapping handler
/// dispatch is future work (see `.cursor/plans/puroro-rpc.md`).
pub async fn serve_h2_connection<AReq, S>(
    server: &Server<AReq, S>,
    tcp: TcpStream,
) -> Result<(), H2Error>
where
    AReq: Allocator + Clone,
    S: RoutedService<AReq>,
{
    let mut conn = Http2UnaryConn::handshake(tcp).await?;
    while let Some(completed) = conn.next_completed().await? {
        server.serve_unary(H2UnaryIncoming::from(completed))?;
    }
    Ok(())
}

/// Like [`serve_h2_connection`], but spawns one Tokio task per HTTP/2 stream.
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

/// [`UnaryIncoming`] adapter over one completed HTTP/2 unary stream from `h2`.
struct H2UnaryIncoming {
    path: String,
    metadata: Metadata,
    body: Bytes,
    respond: SendResponse<Bytes>,
}

impl From<CompletedHttpUnary> for H2UnaryIncoming {
    fn from(completed: CompletedHttpUnary) -> Self {
        Self {
            path: completed.path,
            metadata: Metadata::from(completed.headers),
            body: completed.body,
            respond: completed.respond,
        }
    }
}

impl UnaryIncoming for H2UnaryIncoming {
    type Error = H2Error;

    fn path(&self) -> &str {
        &self.path
    }

    fn metadata(&self) -> &Metadata {
        &self.metadata
    }

    fn body(&self) -> &[u8] {
        &self.body
    }

    fn respond(self, outcome: UnaryOutcome) -> Result<(), Self::Error> {
        write_unary_outcome(self.respond, outcome)
    }
}

async fn handle_unary_stream_detached<AReq, S>(
    request: Request<RecvStream>,
    respond: SendResponse<Bytes>,
    server: &Server<AReq, S>,
) -> Result<(), H2Error>
where
    AReq: Allocator + Clone,
    S: RoutedService<AReq>,
{
    let path = request.uri().path().to_owned();
    let metadata = Metadata::from(request.headers().clone());
    let mut body = request.into_body();
    let framed = read_stream_body(&mut body).await?;
    server.serve_unary(H2UnaryIncoming {
        path,
        metadata,
        body: framed,
        respond,
    })
}

fn write_unary_outcome(
    mut respond: SendResponse<Bytes>,
    outcome: UnaryOutcome,
) -> Result<(), H2Error> {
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
