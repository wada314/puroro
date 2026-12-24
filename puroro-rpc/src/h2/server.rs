//! Feature `h2` adapter: TCP / `h2` crate → open-stream [`Server`] dispatch.

use super::conn_mux;
use super::error::Error;
use crate::server::Server;
use crate::service::DispatchService;
use ::futures_channel::mpsc::{self, UnboundedSender};
use ::std::net::{SocketAddr, TcpStream as StdTcpStream};
use ::std::num::NonZeroUsize;
use ::std::sync::Arc;
use ::std::thread;
use ::std::vec::Vec;
use ::tokio::net::{TcpListener, TcpStream};
use ::tokio::runtime;
use ::tokio::task::{self, LocalSet};

struct WorkerPool {
    senders: Vec<UnboundedSender<StdTcpStream>>,
    next: usize,
}

impl WorkerPool {
    fn new<P, S>(server: Arc<Server<P, S>>) -> Result<Self, Error>
    where
        P: Send + Sync + 'static,
        S: DispatchService<P> + Send + Sync + ?Sized + 'static,
    {
        let worker_count = thread::available_parallelism()
            .map(NonZeroUsize::get)
            .unwrap_or(1);
        let mut senders = Vec::with_capacity(worker_count);
        for index in 0..worker_count {
            let rt = runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            let (tx, mut rx) = mpsc::unbounded::<StdTcpStream>();
            let worker_server = Arc::clone(&server);
            thread::Builder::new()
                .name(format!("puroro-rpc-h2-{index}"))
                .spawn(move || {
                    rt.block_on(async move {
                        let local = LocalSet::new();
                        local
                            .run_until(async move {
                                while let Ok(std_tcp) = rx.recv().await {
                                    let Ok(tcp) = TcpStream::from_std(std_tcp) else {
                                        continue;
                                    };
                                    let server = Arc::clone(&worker_server);
                                    task::spawn_local(async move {
                                        let _ = serve_connection(&server, tcp).await;
                                    });
                                }
                            })
                            .await;
                    });
                })?;
            senders.push(tx);
        }
        Ok(Self { senders, next: 0 })
    }

    fn dispatch(&mut self, mut stream: StdTcpStream) -> Result<(), Error> {
        while !self.senders.is_empty() {
            let idx = self.next % self.senders.len();
            match self.senders[idx].unbounded_send(stream) {
                Ok(()) => {
                    self.next = (idx + 1) % self.senders.len();
                    return Ok(());
                }
                Err(err) => {
                    stream = err.into_inner();
                    self.senders.swap_remove(idx);
                    if !self.senders.is_empty() {
                        self.next = idx % self.senders.len();
                    }
                }
            }
        }
        Err(Error::message("all h2 worker threads have exited"))
    }
}

/// Bind `addr` and serve over HTTP/2 using a bounded pool of
/// `available_parallelism()` worker threads.
///
/// Each worker thread owns one current-thread Tokio runtime and [`LocalSet`],
/// multiplexing assigned connections via [`task::spawn_local`]. Within each
/// connection, HTTP/2 streams are multiplexed in-task so a long-lived bidi does
/// not block accept or sibling streams on that connection. Accepted sockets are
/// detached via `TcpStream::into_std` (nonblocking) before crossing threads and
/// re-registered inside the target worker runtime. Requires `Send` + `Sync`
/// types so the `Server` can be shared across worker threads via `Arc` —
/// [`crate::ArenaPool`] (with `Send` arenas and `Send + Sync` callbacks) works
/// directly here.
///
/// Dropping or aborting the future returned by `serve` stops accepting new
/// connections, closes the worker queues, and detaches the worker threads so
/// in-flight connections on each [`LocalSet`] are cancelled without blocking
/// the caller.
///
/// For `!Send` / `!Sync` allocators or providers (such as `&Bump` or
/// [`crate::LocalArenaPool`]) or local services, accept TCP yourself on a
/// current-thread runtime and call [`serve_connection`].
pub async fn serve<P, S>(server: Server<P, S>, addr: SocketAddr) -> Result<(), Error>
where
    P: Send + Sync + 'static,
    S: DispatchService<P> + Send + Sync + ?Sized + 'static,
{
    let listener = TcpListener::bind(addr).await?;
    let mut pool = WorkerPool::new(Arc::new(server))?;
    loop {
        let (tcp, _) = listener.accept().await?;
        let Ok(std_tcp) = tcp.into_std() else {
            continue;
        };
        if std_tcp.set_nonblocking(true).is_err() {
            continue;
        }
        pool.dispatch(std_tcp)?;
    }
}

/// Drive one TCP connection's HTTP/2 streams into [`Server`].
///
/// `P` and `S` need not be `Send` or `Sync`: keep `&Bump`,
/// [`crate::LocalArenaPool`], and local services on this task. Concurrent
/// streams are multiplexed in-process — request DATA is fed while handler
/// futures run, so one open bidi does not freeze the accept loop.
pub async fn serve_connection<P, S>(server: &Server<P, S>, tcp: TcpStream) -> Result<(), Error>
where
    S: DispatchService<P> + ?Sized,
{
    conn_mux::serve_connection(server, tcp).await
}
