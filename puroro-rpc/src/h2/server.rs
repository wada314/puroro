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
use ::std::net::SocketAddr;
use ::tokio::io::{AsyncRead, AsyncWrite};
use ::tokio::net::{TcpListener, TcpStream};

const GRPC_CONTENT_TYPE: &str = "application/grpc";

/// Bind `addr` and serve unary RPCs when `AReq` is `Send + Sync` (e.g. `Global`).
///
/// Custom Send allocators use this path too. For `!Send` arenas (`&Bump`), use
/// [`serve_with_bump`] — that is the allocator matrix path this crate is for.
pub async fn serve<AReq, S>(server: Server<AReq, S>, addr: SocketAddr) -> Result<(), H2Error>
where
    AReq: Allocator + Clone + Send + Sync + 'static,
    S: RoutedService<AReq> + Clone + Send + Sync + 'static,
{
    let listener = TcpListener::bind(addr).await?;
    loop {
        let (tcp, _) = listener.accept().await?;
        let server = server.clone();
        ::tokio::spawn(async move {
            if let Err(e) = serve_connection_spawned(tcp, server).await {
                ::std::eprintln!("puroro-rpc h2 connection error: {e}");
            }
        });
    }
}

/// Serve unary RPCs with a per-connection [`::bumpalo::Bump`] as `AReq`.
///
/// This is the primary HTTP/2 entry for the bumpalo matrix (decode on `&Bump`,
/// response may still use `Global` or the same bump). Accept is sequential on
/// the calling task so `&Bump` need not be `Send`.
pub async fn serve_with_bump<S>(addr: SocketAddr, service: S) -> Result<(), H2Error>
where
    S: for<'a> RoutedService<&'a ::bumpalo::Bump> + Clone + 'static,
{
    let listener = TcpListener::bind(addr).await?;
    loop {
        let (tcp, _) = listener.accept().await?;
        let service = service.clone();
        let mut bump = ::bumpalo::Bump::new();
        let server = Server::builder()
            .request_allocator(&bump)
            .add_service(service)
            .build();
        serve_connection(tcp, &server).await?;
        bump.reset();
    }
}

/// Run HTTP/2 unary streams for one TCP connection without spawning tasks.
///
/// Safe for `!Send` allocators (`&Bump`): the connection is polled in the same
/// task as stream body reads (via `select!` on [`Connection::accept`]).
pub(crate) async fn serve_connection<AReq, S>(
    tcp: TcpStream,
    server: &Server<AReq, S>,
) -> Result<(), H2Error>
where
    AReq: Allocator + Clone,
    S: RoutedService<AReq>,
{
    let mut conn = h2_server::handshake(tcp).await?;
    loop {
        match conn.accept().await {
            Some(Ok((request, respond))) => {
                handle_unary_stream(&mut conn, request, respond, server).await?;
            }
            Some(Err(e)) => return Err(e.into()),
            None => return Ok(()),
        }
    }
}

/// Like [`serve_connection`], but spawns each unary on a Tokio task (needs `Send`).
async fn serve_connection_spawned<AReq, S>(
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

async fn handle_unary_stream<T, AReq, S>(
    conn: &mut Connection<T, Bytes>,
    request: Request<RecvStream>,
    mut respond: SendResponse<Bytes>,
    server: &Server<AReq, S>,
) -> Result<(), H2Error>
where
    T: AsyncRead + AsyncWrite + Unpin,
    AReq: Allocator + Clone,
    S: RoutedService<AReq>,
{
    let path = request.uri().path().to_owned();
    let metadata = Metadata::from(request.headers().clone());
    let mut body = request.into_body();
    let framed = read_body_driven(conn, &mut body).await?;

    let outcome = server.handle_unary(&path, metadata, &framed);
    let response = build_response(&outcome)?;
    let mut send = respond.send_response(response, false)?;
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

/// Read a stream body while polling `conn.accept()` so the HTTP/2 connection
/// keeps making progress (window updates, DATA frames).
async fn read_body_driven<T>(
    conn: &mut Connection<T, Bytes>,
    body: &mut RecvStream,
) -> Result<Bytes, H2Error>
where
    T: AsyncRead + AsyncWrite + Unpin,
{
    let mut buf = BytesMut::new();
    loop {
        ::tokio::select! {
            biased;
            chunk = body.data() => {
                match chunk {
                    Some(Ok(chunk)) => {
                        let len = chunk.len();
                        buf.extend_from_slice(&chunk);
                        body.flow_control()
                            .release_capacity(len)
                            .map_err(H2Error::from)?;
                    }
                    Some(Err(e)) => return Err(e.into()),
                    None => return Ok(buf.freeze()),
                }
            }
            accepted = conn.accept() => {
                match accepted {
                    // Another stream during an in-flight unary: reject for v1.
                    Some(Ok((_req, mut respond))) => {
                        let response = Response::builder()
                            .status(200)
                            .header(header::CONTENT_TYPE, GRPC_CONTENT_TYPE)
                            .body(())
                            .map_err(H2Error::from)?;
                        let mut send = respond.send_response(response, false)?;
                        let mut trailers = ::http::HeaderMap::new();
                        trailers.insert(
                            ::http::HeaderName::from_static("grpc-status"),
                            ::http::HeaderValue::from_static("8"), // resource exhausted
                        );
                        send.send_trailers(trailers)?;
                    }
                    Some(Err(e)) => return Err(e.into()),
                    None => return Ok(buf.freeze()),
                }
            }
        }
    }
}
