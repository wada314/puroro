//! Feature `h2` adapter: TCP / `h2` crate → open-stream [`Server`] dispatch.

use super::conn_mux::serve_connection;
use super::error::H2Error;
use crate::server::Server;
use crate::service::DynService;
use ::allocator_api2::alloc::Allocator;
use ::std::net::SocketAddr;
use ::std::sync::Arc;
use ::std::thread;
use ::tokio::net::{TcpListener, TcpStream};
use ::tokio::runtime;

/// Bind `addr` and serve over HTTP/2, one OS thread + current-thread runtime per
/// TCP connection.
///
/// Each connection multiplexes its HTTP/2 streams in-task so a long-lived bidi
/// does not block accept or sibling streams on that connection. A dedicated
/// thread is used because open-stream handler futures are not required to be
/// `Send` (bump / current-thread friendly). Requires `Send` + `Sync` types so
/// the `Server` can be shared across worker threads via `Arc`.
///
/// For `!Send` allocators or local services, accept TCP yourself on a
/// current-thread runtime and call [`serve_h2_connection`].
pub async fn serve_h2<AReq, S>(server: Server<AReq, S>, addr: SocketAddr) -> Result<(), H2Error>
where
    AReq: Allocator + Clone + Send + Sync + 'static,
    S: DynService<AReq> + Send + Sync + ?Sized + 'static,
{
    let listener = TcpListener::bind(addr).await?;
    let server = Arc::new(server);
    loop {
        let (tcp, _) = listener.accept().await?;
        let server = Arc::clone(&server);
        thread::spawn(move || {
            let rt = match runtime::Builder::new_current_thread().enable_all().build() {
                Ok(rt) => rt,
                Err(e) => {
                    ::std::eprintln!("puroro-rpc h2 runtime error: {e}");
                    return;
                }
            };
            rt.block_on(async move {
                if let Err(e) = serve_h2_connection(&server, tcp).await {
                    ::std::eprintln!("puroro-rpc h2 connection error: {e}");
                }
            });
        });
    }
}

/// Drive one TCP connection's HTTP/2 streams into [`Server`].
///
/// `AReq` and `S` need not be `Send`: keep the allocator and local services on
/// this task. Concurrent streams are multiplexed in-process — request DATA is
/// fed while handler futures run, so one open bidi does not freeze the accept
/// loop.
pub async fn serve_h2_connection<AReq, S>(
    server: &Server<AReq, S>,
    tcp: TcpStream,
) -> Result<(), H2Error>
where
    AReq: Allocator + Clone,
    S: DynService<AReq> + ?Sized,
{
    serve_connection(server, tcp).await
}
