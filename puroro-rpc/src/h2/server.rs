//! HTTP/2 server accept loop and per-connection unary dispatch.

use super::conn_mux::{CompletedHttpUnary, Http2UnaryConn, read_stream_body};
use super::error::H2Error;
use crate::metadata::Metadata;
use crate::server::Server;
use crate::service::RoutedService;
use crate::unary::UnaryOutcome;
use ::allocator_api2::alloc::Allocator;
use ::bytes::Bytes;
use ::h2::RecvStream;
use ::h2::server::{self as h2_server, SendResponse};
use ::http::{Request, Response, header};
use ::std::net::SocketAddr;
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
    /// server with it, then call this. Concurrent HTTP/2 streams are multiplexed
    /// in [`Http2UnaryConn`](super::conn_mux::Http2UnaryConn); each completed
    /// HTTP body is dispatched here with `AReq` (sync handlers, one at a time).
    pub async fn serve_h2_connection(&self, tcp: TcpStream) -> Result<(), H2Error> {
        let mut conn = Http2UnaryConn::handshake(tcp).await?;
        while let Some(completed) = conn.next_completed().await? {
            dispatch_completed(completed, self)?;
        }
        Ok(())
    }
}

/// Like [`Server::serve_h2_connection`], but spawns each HTTP/2 stream (needs `Send`).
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

fn dispatch_completed<AReq, S>(
    completed: CompletedHttpUnary,
    server: &Server<AReq, S>,
) -> Result<(), H2Error>
where
    AReq: Allocator + Clone,
    S: RoutedService<AReq>,
{
    let metadata = Metadata::from(completed.headers);
    let outcome = server.handle_unary(&completed.path, metadata, &completed.body);
    write_unary_outcome(completed.respond, outcome)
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
    let outcome = server.handle_unary(&path, metadata, &framed);
    write_unary_outcome(respond, outcome)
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
