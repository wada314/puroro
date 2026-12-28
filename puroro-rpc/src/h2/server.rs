//! Feature `h2` adapter: TCP / `h2` crate → open-stream [`Server`] dispatch.

use super::conn_mux;
use super::error::Error;
use crate::server::Server;
use crate::service::DispatchService;
use ::core::future::{Future, pending};
use ::core::pin::pin;
use ::core::task::Poll;
use ::futures_channel::mpsc::{self, UnboundedSender};
use ::futures_channel::oneshot;
use ::futures_util::future::{Either, FutureExt as _, select};
use ::std::future::poll_fn;
use ::std::net::{SocketAddr, TcpStream as StdTcpStream};
use ::std::num::NonZeroUsize;
use ::std::sync::Arc;
use ::std::thread;
use ::std::vec::Vec;
use ::tokio::io::{AsyncRead, AsyncWrite};
use ::tokio::net::{TcpListener, TcpStream};
use ::tokio::runtime;
use ::tokio::task::{self, LocalSet};

struct WorkerPool {
    senders: Vec<UnboundedSender<StdTcpStream>>,
    graceful_tx: Option<oneshot::Sender<()>>,
    abort_tx: Option<oneshot::Sender<()>>,
    done_rxs: Vec<oneshot::Receiver<()>>,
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
        let (graceful_tx, graceful_rx) = oneshot::channel::<()>();
        let graceful_rx = graceful_rx.shared();
        let (abort_tx, abort_rx) = oneshot::channel::<()>();
        let abort_rx = abort_rx.shared();
        let mut senders = Vec::with_capacity(worker_count);
        let mut done_rxs = Vec::with_capacity(worker_count);
        for index in 0..worker_count {
            let rt = runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            let (tx, mut rx) = mpsc::unbounded::<StdTcpStream>();
            let (done_tx, done_rx) = oneshot::channel::<()>();
            let worker_server = Arc::clone(&server);
            let worker_graceful = graceful_rx.clone();
            let worker_abort = abort_rx.clone();
            thread::Builder::new()
                .name(format!("puroro-rpc-h2-{index}"))
                .spawn(move || {
                    rt.block_on(async move {
                        let local = LocalSet::new();
                        let mut abort_rx = worker_abort;
                        let should_drain = {
                            let accept_fut = local.run_until(async {
                                while let Ok(std_tcp) = rx.recv().await {
                                    let Ok(tcp) = TcpStream::from_std(std_tcp) else {
                                        continue;
                                    };
                                    let server = Arc::clone(&worker_server);
                                    let conn_shutdown = worker_graceful.clone();
                                    task::spawn_local(async move {
                                        let _ = conn_mux::serve_io_with_shutdown(
                                            &server,
                                            tcp,
                                            async move {
                                                let _ = conn_shutdown.await;
                                            },
                                        )
                                        .await;
                                    });
                                }
                            });
                            let accept_fut = pin!(accept_fut);
                            matches!(select(&mut abort_rx, accept_fut).await, Either::Right(_))
                        };
                        if should_drain && worker_graceful.await.is_ok() {
                            let drain_fut = pin!(local);
                            let _ = select(&mut abort_rx, drain_fut).await;
                        }
                    });
                    // Drop the runtime before notifying completion so all local
                    // tasks, handlers, arena leases, and server clones are gone
                    // when `shutdown()` returns.
                    drop(rt);
                    let _ = done_tx.send(());
                })?;
            senders.push(tx);
            done_rxs.push(done_rx);
        }
        Ok(Self {
            senders,
            graceful_tx: Some(graceful_tx),
            abort_tx: Some(abort_tx),
            done_rxs,
            next: 0,
        })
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

    async fn shutdown(mut self) {
        // Send the graceful signal before closing `senders` so workers always
        // observe `Ok(())` on `worker_graceful` once their queue closes.
        if let Some(tx) = self.graceful_tx.take() {
            let _ = tx.send(());
        }
        self.senders.clear();
        for rx in self.done_rxs.drain(..) {
            let _ = rx.await;
        }
        drop(self.abort_tx.take());
    }
}

impl Drop for WorkerPool {
    fn drop(&mut self) {
        // Signal immediate abort first so workers cancel in-flight tasks and
        // exit even if dropped during accept or mid-drain.
        drop(self.abort_tx.take());
        drop(self.graceful_tx.take());
        self.senders.clear();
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
/// connections, cancels workers, and detaches the worker threads so in-flight
/// connections on each [`LocalSet`] are cancelled without blocking the caller.
/// For graceful shutdown, use [`serve_with_shutdown`] or
/// [`serve_listener_with_shutdown`].
///
/// For `!Send` / `!Sync` allocators or providers (such as `&Bump` or
/// [`crate::LocalArenaPool`]) or local services, accept TCP yourself on a
/// current-thread runtime and call [`serve_connection`] (or [`serve_io`] for
/// non-TCP streams).
pub async fn serve<P, S>(server: Server<P, S>, addr: SocketAddr) -> Result<(), Error>
where
    P: Send + Sync + 'static,
    S: DispatchService<P> + Send + Sync + ?Sized + 'static,
{
    let listener = TcpListener::bind(addr).await?;
    serve_listener(server, listener).await
}

/// Serve HTTP/2 over a pre-bound [`TcpListener`] using a bounded pool of
/// `available_parallelism()` worker threads.
///
/// Accepts connections indefinitely until the returned future is dropped or
/// aborted (or the accept loop fails). See [`serve`] for threading and
/// allocator bounds, and [`serve_listener_with_shutdown`] for graceful
/// shutdown.
pub async fn serve_listener<P, S>(server: Server<P, S>, listener: TcpListener) -> Result<(), Error>
where
    P: Send + Sync + 'static,
    S: DispatchService<P> + Send + Sync + ?Sized + 'static,
{
    serve_listener_with_shutdown(server, listener, pending()).await
}

/// Bind `addr` and serve over HTTP/2 until `signal` resolves, then stop
/// accepting new connections and wait for active connections to drain cleanly.
///
/// See [`serve_listener_with_shutdown`] for shutdown semantics and [`serve`]
/// for threading and allocator bounds.
pub async fn serve_with_shutdown<P, S, F>(
    server: Server<P, S>,
    addr: SocketAddr,
    signal: F,
) -> Result<(), Error>
where
    P: Send + Sync + 'static,
    S: DispatchService<P> + Send + Sync + ?Sized + 'static,
    F: Future<Output = ()>,
{
    let listener = TcpListener::bind(addr).await?;
    serve_listener_with_shutdown(server, listener, signal).await
}

/// Serve HTTP/2 over a pre-bound [`TcpListener`] until `signal` resolves, then
/// close the listener, initiate graceful HTTP/2 `GOAWAY` shutdown on all
/// connections, and asynchronously wait for workers to drain and drop all
/// local tasks before returning `Ok(())`.
///
/// Dropping or aborting the returned future during accept or mid-drain signals
/// workers to abort immediately and returns without blocking the caller.
pub async fn serve_listener_with_shutdown<P, S, F>(
    server: Server<P, S>,
    listener: TcpListener,
    signal: F,
) -> Result<(), Error>
where
    P: Send + Sync + 'static,
    S: DispatchService<P> + Send + Sync + ?Sized + 'static,
    F: Future<Output = ()>,
{
    let mut signal = pin!(signal);
    if poll_fn(|cx| Poll::Ready(signal.as_mut().poll(cx).is_ready())).await {
        drop(listener);
        return Ok(());
    }

    let mut pool = WorkerPool::new(Arc::new(server))?;
    loop {
        let accepted = {
            let accept = pin!(listener.accept());
            match select(signal.as_mut(), accept).await {
                Either::Left(((), _)) => break,
                Either::Right((res, _)) => res?,
            }
        };
        let (tcp, _) = accepted;
        let Ok(std_tcp) = tcp.into_std() else {
            continue;
        };
        if std_tcp.set_nonblocking(true).is_err() {
            continue;
        }
        pool.dispatch(std_tcp)?;
    }

    drop(listener);
    pool.shutdown().await;
    Ok(())
}

/// Drive one HTTP/2 transport stream (`AsyncRead + AsyncWrite + Unpin`) into
/// [`Server`].
///
/// `P` and `S` need not be `Send` or `Sync`: keep `&Bump`,
/// [`crate::LocalArenaPool`], and local services on this task. Works with
/// `TcpStream`, TLS streams, Unix domain sockets, or in-memory streams such as
/// `tokio::io::duplex`. Concurrent streams are multiplexed in-process — request
/// DATA is fed while handler futures run, so one open bidi does not freeze the
/// accept loop.
pub async fn serve_io<P, S, T>(server: &Server<P, S>, io: T) -> Result<(), Error>
where
    S: DispatchService<P> + ?Sized,
    T: AsyncRead + AsyncWrite + Unpin,
{
    conn_mux::serve_io(server, io).await
}

/// Drive one TCP connection's HTTP/2 streams into [`Server`].
///
/// Thin wrapper around [`serve_io`]. `P` and `S` need not be `Send` or `Sync`:
/// keep `&Bump`, [`crate::LocalArenaPool`], and local services on this task.
pub async fn serve_connection<P, S>(server: &Server<P, S>, tcp: TcpStream) -> Result<(), Error>
where
    S: DispatchService<P> + ?Sized,
{
    serve_io(server, tcp).await
}
