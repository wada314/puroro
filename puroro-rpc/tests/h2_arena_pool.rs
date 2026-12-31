#![cfg(feature = "h2")]
//! Live HTTP/2 integration tests verifying per-RPC arena checkout, reuse,
//! cancellation cleanup, concurrent isolation, and multi-threaded `h2::serve`.

use ::allocator_api2::alloc::{Allocator, Global};
use ::bumpalo::Bump;
use ::bytes::Bytes;
use ::core::cell::{Cell, RefCell};
use ::core::time::Duration;
use ::futures::{StreamExt as _, stream};
use ::puroro::{Message, StringMut};
use ::puroro_rpc::codegen::{Service, invoke_bidi, invoke_unary, invoke_unimplemented};
use ::puroro_rpc::h2::{self, Channel};
use ::puroro_rpc::transport::{ByteChunkStream, ResponseWriter, decode_frame, encode_frame};
use ::puroro_rpc::{ArenaPool, Code, LocalArenaPool, Metadata, Response, Server, Status};
use ::puroro_sample_generated::Task;
use ::std::boxed::Box;
use ::std::collections::HashSet;
use ::std::net::SocketAddr;
use ::std::rc::Rc;
use ::std::string::String;
use ::std::sync::atomic::{AtomicUsize, Ordering};
use ::std::sync::{Arc, Mutex};
use ::std::vec::Vec;
use ::tokio::net::{TcpListener, TcpStream};
use ::tokio::sync::{Barrier, Notify, oneshot};
use ::tokio::task::{self, LocalSet};
use ::tokio::time::{self, timeout};

const ECHO_PATH: &str = "/sample.H2Pool/Echo";
const BARRIER_ECHO_PATH: &str = "/sample.H2Pool/BarrierEcho";
const GATED_ECHO_PATH: &str = "/sample.H2Pool/GatedEcho";
const BIDI_PATH: &str = "/sample.H2Pool/Bidi";

const PAYLOAD_LEN: usize = 4 * 1024;
const MAX_EXPECTED_ALLOC_BYTES: usize = 64 * 1024;

type Gate = (oneshot::Sender<()>, oneshot::Receiver<()>);

fn make_task<A: Allocator + Clone>(alloc: A, owner: &str, title: &str) -> Task<A> {
    let mut task = Task::new_in(alloc);
    task.owner_id_mut().set(owner);
    task.title_mut().set(title);
    task
}

fn frame_task(owner: &str, title: &str) -> Bytes {
    let task = make_task(Global, owner, title);
    let payload = Message::encode_to_vec(&task);
    let mut framed = Vec::new();
    encode_frame(&payload, &mut framed);
    Bytes::from(framed)
}

async fn bind_loopback() -> (TcpListener, SocketAddr) {
    let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    (listener, addr)
}

struct H2LocalService {
    max_seen_bytes: Rc<Cell<usize>>,
    seen_ptrs: Rc<RefCell<HashSet<usize>>>,
    barrier: Option<Arc<Barrier>>,
    gates: Rc<RefCell<Vec<Gate>>>,
    bidi_entered: Rc<RefCell<Option<oneshot::Sender<()>>>>,
}

impl H2LocalService {
    fn new(max_seen_bytes: Rc<Cell<usize>>) -> Self {
        Self {
            max_seen_bytes,
            seen_ptrs: Rc::new(RefCell::new(HashSet::new())),
            barrier: None,
            gates: Rc::new(RefCell::new(Vec::new())),
            bidi_entered: Rc::new(RefCell::new(None)),
        }
    }

    fn record(&self, bump: &Bump) {
        let bytes = bump.allocated_bytes();
        if bytes > self.max_seen_bytes.get() {
            self.max_seen_bytes.set(bytes);
        }
        self.seen_ptrs
            .borrow_mut()
            .insert(bump as *const Bump as usize);
    }
}

impl<'a> Service<&'a Bump> for H2LocalService {
    fn handles_path(&self, path: &str) -> bool {
        matches!(
            path,
            ECHO_PATH | BARRIER_ECHO_PATH | GATED_ECHO_PATH | BIDI_PATH
        )
    }

    async fn call<'c>(
        &'c self,
        path: &'c str,
        request_alloc: &'a Bump,
        metadata: Metadata,
        chunks: ByteChunkStream,
        writer: Box<dyn ResponseWriter + 'c>,
    ) -> Result<(), Status>
    where
        &'a Bump: 'c,
    {
        match path {
            ECHO_PATH => {
                invoke_unary::<_, Task<_>, Task<_>, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| async move {
                        let alloc = request.alloc();
                        let req = request.into_body();
                        let reply = make_task(
                            alloc,
                            req.owner_id().unwrap_or_default(),
                            req.title().unwrap_or_default(),
                        );
                        self.record(alloc);
                        Ok(Response::new(reply))
                    },
                )
                .await
            }
            BARRIER_ECHO_PATH => {
                let barrier = self.barrier.clone();
                invoke_unary::<_, Task<_>, Task<_>, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| async move {
                        let alloc = request.alloc();
                        let req = request.into_body();
                        self.record(alloc);
                        if let Some(barrier) = barrier {
                            barrier.wait().await;
                        }
                        let reply = make_task(
                            alloc,
                            req.owner_id().unwrap_or_default(),
                            req.title().unwrap_or_default(),
                        );
                        self.record(alloc);
                        Ok(Response::new(reply))
                    },
                )
                .await
            }
            GATED_ECHO_PATH => {
                let gate = self.gates.borrow_mut().pop();
                invoke_unary::<_, Task<_>, Task<Global>, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| async move {
                        let alloc = request.alloc();
                        let req = request.into_body();
                        self.record(alloc);
                        if let Some((entered_tx, release_rx)) = gate {
                            let _ = entered_tx.send(());
                            let _ = release_rx.await;
                        }
                        Ok(Response::new(make_task(
                            Global,
                            req.owner_id().unwrap_or_default(),
                            req.title().unwrap_or_default(),
                        )))
                    },
                )
                .await
            }
            BIDI_PATH => {
                let entered_tx = self.bidi_entered.borrow_mut().take();
                invoke_bidi::<_, Task<_>, Task<_>, _, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| async move {
                        let alloc = request.alloc();
                        let inbound = request.into_body();
                        let max_seen_bytes = Rc::clone(&self.max_seen_bytes);
                        let seen_ptrs = Rc::clone(&self.seen_ptrs);
                        let stream = stream::unfold(
                            (inbound, entered_tx),
                            move |(mut inbound, mut entered_tx)| {
                                let max_seen_bytes = Rc::clone(&max_seen_bytes);
                                let seen_ptrs = Rc::clone(&seen_ptrs);
                                async move {
                                    match inbound.message().await {
                                        Ok(Some(req)) => {
                                            let bytes = alloc.allocated_bytes();
                                            if bytes > max_seen_bytes.get() {
                                                max_seen_bytes.set(bytes);
                                            }
                                            seen_ptrs
                                                .borrow_mut()
                                                .insert(alloc as *const Bump as usize);
                                            if let Some(tx) = entered_tx.take() {
                                                let _ = tx.send(());
                                            }
                                            let reply = make_task(
                                                alloc,
                                                req.owner_id().unwrap_or_default(),
                                                req.title().unwrap_or_default(),
                                            );
                                            Some((Ok(reply), (inbound, entered_tx)))
                                        }
                                        Ok(None) => None,
                                        Err(status) => Some((Err(status), (inbound, entered_tx))),
                                    }
                                }
                            },
                        );
                        Ok(Response::new(stream))
                    },
                )
                .await
            }
            _ => invoke_unimplemented(path, writer).await,
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn h2_sequential_keepalive_reuses_single_local_arena() {
    let (listener, addr) = bind_loopback().await;
    let inits = Rc::new(Cell::new(0_usize));
    let resets = Rc::new(Cell::new(0_usize));
    let max_seen_bytes = Rc::new(Cell::new(0_usize));

    let inits_c = Rc::clone(&inits);
    let resets_c = Rc::clone(&resets);
    let max_seen_c = Rc::clone(&max_seen_bytes);
    let pool = Rc::new(LocalArenaPool::new(
        move || {
            inits_c.set(inits_c.get() + 1);
            Bump::new()
        },
        move |b: &mut Bump| {
            resets_c.set(resets_c.get() + 1);
            b.reset();
        },
    ));
    let pool_server = Rc::clone(&pool);

    let local = LocalSet::new();
    local
        .run_until(async move {
            let server_task = task::spawn_local(async move {
                let (tcp, _) = listener.accept().await.expect("accept");
                let _ = tcp.set_nodelay(true);
                let server = Server::builder()
                    .local()
                    .request_allocator_provider(pool_server)
                    .add_service(H2LocalService::new(max_seen_c))
                    .build();
                h2::serve_connection(&server, tcp)
                    .await
                    .expect("serve_connection");
            });

            let client = Channel::connect(format!("http://{addr}"))
                .await
                .expect("connect");
            let title = "k".repeat(PAYLOAD_LEN);
            let req_frame = frame_task("keepalive", &title);

            for _ in 0..300 {
                let outcome = client
                    .unary_raw(ECHO_PATH, Metadata::new(), req_frame.clone())
                    .await
                    .expect("unary");
                assert_eq!(outcome.grpc_status_code(), Code::Ok);
                let reply = Task::<Global>::decode(decode_frame(&outcome.body).expect("frame"))
                    .expect("decode");
                assert_eq!(reply.owner_id().unwrap_or_default(), "keepalive");
                assert_eq!(reply.title().unwrap_or_default().len(), PAYLOAD_LEN);
            }
            drop(client);
            timeout(Duration::from_secs(5), server_task)
                .await
                .expect("server timeout")
                .expect("server join");
        })
        .await;

    assert_eq!(inits.get(), 1);
    assert_eq!(resets.get(), 300);
    assert_eq!(pool.idle_len(), 1);
    let peak = max_seen_bytes.get();
    assert!(peak >= PAYLOAD_LEN);
    assert!(peak < MAX_EXPECTED_ALLOC_BYTES, "arena grew to {peak}");
}

#[tokio::test(flavor = "current_thread")]
async fn h2_concurrent_streams_isolate_arenas_then_reuse() {
    const CONCURRENCY: usize = 8;
    let (listener, addr) = bind_loopback().await;
    let inits = Rc::new(Cell::new(0_usize));
    let resets = Rc::new(Cell::new(0_usize));
    let max_seen_bytes = Rc::new(Cell::new(0_usize));
    let seen_ptrs = Rc::new(RefCell::new(HashSet::new()));
    let reset_notify = Rc::new(Notify::new());

    let inits_c = Rc::clone(&inits);
    let resets_c = Rc::clone(&resets);
    let reset_notify_c = Rc::clone(&reset_notify);
    let pool = Rc::new(LocalArenaPool::new(
        move || {
            inits_c.set(inits_c.get() + 1);
            Bump::new()
        },
        move |b: &mut Bump| {
            resets_c.set(resets_c.get() + 1);
            b.reset();
            reset_notify_c.notify_waiters();
        },
    ));
    let pool_server = Rc::clone(&pool);
    let pool_check = Rc::clone(&pool);
    let max_seen_c = Rc::clone(&max_seen_bytes);
    let seen_ptrs_c = Rc::clone(&seen_ptrs);

    let inits_check = Rc::clone(&inits);
    let resets_check = Rc::clone(&resets);
    let seen_ptrs_check = Rc::clone(&seen_ptrs);

    let (gate_entered_tx, gate_entered_rx) = oneshot::channel();
    let (gate_release_tx, gate_release_rx) = oneshot::channel();

    let local = LocalSet::new();
    local
        .run_until(async move {
            let server_task = task::spawn_local(async move {
                let (tcp, _) = listener.accept().await.expect("accept");
                let _ = tcp.set_nodelay(true);
                let mut svc = H2LocalService::new(max_seen_c);
                svc.seen_ptrs = seen_ptrs_c;
                svc.barrier = Some(Arc::new(Barrier::new(CONCURRENCY)));
                svc.gates
                    .borrow_mut()
                    .push((gate_entered_tx, gate_release_rx));
                let server = Server::builder()
                    .local()
                    .request_allocator_provider(pool_server)
                    .add_service(svc)
                    .build();
                h2::serve_connection(&server, tcp)
                    .await
                    .expect("serve_connection");
            });

            let client = Channel::connect(format!("http://{addr}"))
                .await
                .expect("connect");
            let title = "m".repeat(PAYLOAD_LEN);
            let req_frame = frame_task("mux", &title);

            // Phase 1: 8 concurrent barrier-gated RPCs must receive 8 distinct arenas.
            let mut futs = Vec::new();
            for _ in 0..CONCURRENCY {
                let ch = client.clone();
                let body = req_frame.clone();
                futs.push(task::spawn_local(async move {
                    let outcome = ch
                        .unary_raw(BARRIER_ECHO_PATH, Metadata::new(), body)
                        .await
                        .expect("barrier unary");
                    assert_eq!(outcome.grpc_status_code(), Code::Ok);
                }));
            }
            for fut in futs {
                timeout(Duration::from_secs(5), fut)
                    .await
                    .expect("barrier rpc timeout")
                    .expect("barrier rpc join");
            }
            assert_eq!(inits_check.get(), CONCURRENCY);
            assert_eq!(seen_ptrs_check.borrow().len(), CONCURRENCY);
            assert_eq!(resets_check.get(), CONCURRENCY);
            assert_eq!(pool_check.idle_len(), CONCURRENCY);

            // Phase 2: hold 1 gated RPC while issuing 1 more sequential RPC to
            // confirm immediate return of an idle arena before all streams finish.
            let ch_gated = client.clone();
            let body_gated = req_frame.clone();
            let gated_fut = task::spawn_local(async move {
                ch_gated
                    .unary_raw(GATED_ECHO_PATH, Metadata::new(), body_gated)
                    .await
                    .expect("gated unary")
            });
            timeout(Duration::from_secs(5), gate_entered_rx)
                .await
                .expect("gate entered timeout")
                .expect("gate entered");
            assert_eq!(pool_check.idle_len(), CONCURRENCY - 1);

            let out = client
                .unary_raw(ECHO_PATH, Metadata::new(), req_frame.clone())
                .await
                .expect("sibling unary");
            assert_eq!(out.grpc_status_code(), Code::Ok);
            assert_eq!(pool_check.idle_len(), CONCURRENCY - 1);

            gate_release_tx.send(()).expect("release gate");
            let gated_out = timeout(Duration::from_secs(5), gated_fut)
                .await
                .expect("gated finish timeout")
                .expect("gated join");
            assert_eq!(gated_out.grpc_status_code(), Code::Ok);
            while pool_check.idle_len() < CONCURRENCY {
                timeout(Duration::from_secs(5), reset_notify.notified())
                    .await
                    .expect("wait for arena return");
            }
            assert_eq!(pool_check.idle_len(), CONCURRENCY);

            // Phase 3: 200 sequential RPCs reuse the pooled arenas without new inits.
            for _ in 0..200 {
                let outcome = client
                    .unary_raw(ECHO_PATH, Metadata::new(), req_frame.clone())
                    .await
                    .expect("reuse unary");
                assert_eq!(outcome.grpc_status_code(), Code::Ok);
            }
            drop(client);
            timeout(Duration::from_secs(5), server_task)
                .await
                .expect("server timeout")
                .expect("server join");
        })
        .await;

    assert_eq!(inits.get(), CONCURRENCY);
    assert_eq!(resets.get(), CONCURRENCY + 2 + 200);
    assert_eq!(pool.idle_len(), CONCURRENCY);
    assert!(max_seen_bytes.get() < MAX_EXPECTED_ALLOC_BYTES);
}

#[tokio::test(flavor = "current_thread")]
async fn h2_cancelled_serve_connection_drops_inflight_rpc_and_resets_arena() {
    let (listener, addr) = bind_loopback().await;
    let inits = Rc::new(Cell::new(0_usize));
    let resets = Rc::new(Cell::new(0_usize));
    let max_seen_bytes = Rc::new(Cell::new(0_usize));

    let inits_c = Rc::clone(&inits);
    let resets_c = Rc::clone(&resets);
    let max_seen_c = Rc::clone(&max_seen_bytes);
    let pool = Rc::new(LocalArenaPool::new(
        move || {
            inits_c.set(inits_c.get() + 1);
            Bump::new()
        },
        move |b: &mut Bump| {
            resets_c.set(resets_c.get() + 1);
            b.reset();
        },
    ));
    let pool_server = Rc::clone(&pool);
    let inits_check = Rc::clone(&inits);
    let resets_check = Rc::clone(&resets);
    let pool_check = Rc::clone(&pool);

    let (entered_tx, entered_rx) = oneshot::channel();
    let (_release_tx, release_rx) = oneshot::channel();

    let local = LocalSet::new();
    local
        .run_until(async move {
            let server_task = task::spawn_local(async move {
                let (tcp, _) = listener.accept().await.expect("accept");
                let _ = tcp.set_nodelay(true);
                let svc = H2LocalService::new(max_seen_c);
                svc.gates.borrow_mut().push((entered_tx, release_rx));
                let server = Server::builder()
                    .local()
                    .request_allocator_provider(pool_server)
                    .add_service(svc)
                    .build();
                let _ = h2::serve_connection(&server, tcp).await;
            });

            let client = Channel::connect(format!("http://{addr}"))
                .await
                .expect("connect");
            let req_frame = frame_task("cancel", &"x".repeat(PAYLOAD_LEN));
            let call_task = task::spawn_local(async move {
                let _ = client
                    .unary_raw(GATED_ECHO_PATH, Metadata::new(), req_frame)
                    .await;
            });

            timeout(Duration::from_secs(5), entered_rx)
                .await
                .expect("entered timeout")
                .expect("entered");
            assert_eq!(inits_check.get(), 1);
            assert_eq!(resets_check.get(), 0);
            assert_eq!(pool_check.idle_len(), 0);

            // Abort `serve_connection` while the handler future is suspended on
            // `release_rx`; dropping the dispatch future must drop the request
            // and run `LocalArenaLease::drop` to reset and return the arena.
            server_task.abort();
            let _ = server_task.await;
            call_task.abort();
            let _ = call_task.await;
        })
        .await;

    assert_eq!(inits.get(), 1);
    assert_eq!(resets.get(), 1);
    assert_eq!(pool.idle_len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn h2_client_disconnect_mid_bidi_resets_arena() {
    let (listener, addr) = bind_loopback().await;
    let inits = Rc::new(Cell::new(0_usize));
    let resets = Rc::new(Cell::new(0_usize));
    let max_seen_bytes = Rc::new(Cell::new(0_usize));

    let inits_c = Rc::clone(&inits);
    let resets_c = Rc::clone(&resets);
    let max_seen_c = Rc::clone(&max_seen_bytes);
    let pool = Rc::new(LocalArenaPool::new(
        move || {
            inits_c.set(inits_c.get() + 1);
            Bump::new()
        },
        move |b: &mut Bump| {
            resets_c.set(resets_c.get() + 1);
            b.reset();
        },
    ));
    let pool_server = Rc::clone(&pool);
    let inits_check = Rc::clone(&inits);
    let resets_check = Rc::clone(&resets);
    let pool_check = Rc::clone(&pool);
    let (bidi_entered_tx, bidi_entered_rx) = oneshot::channel();

    let local = LocalSet::new();
    local
        .run_until(async move {
            let server_task = task::spawn_local(async move {
                let (tcp, _) = listener.accept().await.expect("accept");
                let _ = tcp.set_nodelay(true);
                let svc = H2LocalService::new(max_seen_c);
                *svc.bidi_entered.borrow_mut() = Some(bidi_entered_tx);
                let server = Server::builder()
                    .local()
                    .request_allocator_provider(pool_server)
                    .add_service(svc)
                    .build();
                h2::serve_connection(&server, tcp)
                    .await
                    .expect("serve_connection");
            });

            let client = Channel::connect(format!("http://{addr}"))
                .await
                .expect("connect");
            let (mut bidi_tx, bidi_resp) = client
                .open_bidi::<Task<Global>>(BIDI_PATH, Metadata::new(), Global)
                .await
                .expect("open_bidi");

            bidi_tx
                .send(&make_task(Global, "disconnect", &"d".repeat(PAYLOAD_LEN)))
                .await
                .expect("send msg-1");
            timeout(Duration::from_secs(5), bidi_entered_rx)
                .await
                .expect("bidi entered timeout")
                .expect("bidi entered");
            let mut bidi_inbound = timeout(Duration::from_secs(5), bidi_resp)
                .await
                .expect("bidi headers timeout")
                .expect("bidi headers")
                .into_body();
            let first = timeout(Duration::from_secs(5), bidi_inbound.next())
                .await
                .expect("first bidi reply timeout")
                .expect("some")
                .expect("ok");
            assert_eq!(first.title().unwrap_or_default().len(), PAYLOAD_LEN);
            assert_eq!(inits_check.get(), 1);
            assert_eq!(resets_check.get(), 0);
            assert_eq!(pool_check.idle_len(), 0);

            // Drop handles without calling `close()` to simulate an abrupt
            // client disconnect mid-stream.
            drop(bidi_tx);
            drop(bidi_inbound);
            drop(client);

            timeout(Duration::from_secs(5), server_task)
                .await
                .expect("server exit timeout")
                .expect("server join");
        })
        .await;

    assert_eq!(inits.get(), 1);
    assert_eq!(resets.get(), 1);
    assert_eq!(pool.idle_len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn h2_bidi_holds_arena_while_sibling_unary_reuses_another() {
    let (listener, addr) = bind_loopback().await;
    let inits = Rc::new(Cell::new(0_usize));
    let resets = Rc::new(Cell::new(0_usize));
    let max_seen_bytes = Rc::new(Cell::new(0_usize));

    let inits_c = Rc::clone(&inits);
    let resets_c = Rc::clone(&resets);
    let max_seen_c = Rc::clone(&max_seen_bytes);
    let pool = Rc::new(LocalArenaPool::new(
        move || {
            inits_c.set(inits_c.get() + 1);
            Bump::new()
        },
        move |b: &mut Bump| {
            resets_c.set(resets_c.get() + 1);
            b.reset();
        },
    ));
    let pool_server = Rc::clone(&pool);
    let inits_check = Rc::clone(&inits);
    let resets_check = Rc::clone(&resets);
    let pool_check = Rc::clone(&pool);
    let (bidi_entered_tx, bidi_entered_rx) = oneshot::channel();

    let local = LocalSet::new();
    local
        .run_until(async move {
            let server_task = task::spawn_local(async move {
                let (tcp, _) = listener.accept().await.expect("accept");
                let _ = tcp.set_nodelay(true);
                let svc = H2LocalService::new(max_seen_c);
                *svc.bidi_entered.borrow_mut() = Some(bidi_entered_tx);
                let server = Server::builder()
                    .local()
                    .request_allocator_provider(pool_server)
                    .add_service(svc)
                    .build();
                h2::serve_connection(&server, tcp)
                    .await
                    .expect("serve_connection");
            });

            let client = Channel::connect(format!("http://{addr}"))
                .await
                .expect("connect");
            let (mut bidi_tx, bidi_resp) = client
                .open_bidi::<Task<Global>>(BIDI_PATH, Metadata::new(), Global)
                .await
                .expect("open_bidi");

            bidi_tx
                .send(&make_task(Global, "bidi", "msg-1"))
                .await
                .expect("send msg-1");
            timeout(Duration::from_secs(5), bidi_entered_rx)
                .await
                .expect("bidi entered timeout")
                .expect("bidi entered");
            let mut bidi_inbound = timeout(Duration::from_secs(5), bidi_resp)
                .await
                .expect("bidi headers timeout")
                .expect("bidi headers")
                .into_body();
            let first = timeout(Duration::from_secs(5), bidi_inbound.next())
                .await
                .expect("first bidi reply timeout")
                .expect("some")
                .expect("ok");
            assert_eq!(first.title().unwrap_or_default(), "msg-1");
            assert_eq!(inits_check.get(), 1);
            assert_eq!(pool_check.idle_len(), 0);

            // While bidi holds arena 1, 50 sibling unary RPCs reuse arena 2.
            let sibling_frame = frame_task("sibling", &"s".repeat(PAYLOAD_LEN));
            for _ in 0..50 {
                let out = client
                    .unary_raw(ECHO_PATH, Metadata::new(), sibling_frame.clone())
                    .await
                    .expect("sibling unary");
                assert_eq!(out.grpc_status_code(), Code::Ok);
            }
            assert_eq!(inits_check.get(), 2);
            assert_eq!(resets_check.get(), 50);
            assert_eq!(pool_check.idle_len(), 1);

            bidi_tx
                .send(&make_task(Global, "bidi", "msg-2"))
                .await
                .expect("send msg-2");
            let second = timeout(Duration::from_secs(5), bidi_inbound.next())
                .await
                .expect("second bidi reply timeout")
                .expect("some")
                .expect("ok");
            assert_eq!(second.title().unwrap_or_default(), "msg-2");

            bidi_tx.close().await.expect("close bidi");
            assert!(bidi_inbound.next().await.is_none());
            drop(bidi_inbound);
            drop(client);

            timeout(Duration::from_secs(5), server_task)
                .await
                .expect("server exit timeout")
                .expect("server join");
        })
        .await;

    assert_eq!(inits.get(), 2);
    assert_eq!(resets.get(), 51);
    assert_eq!(pool.idle_len(), 2);
}

struct H2SyncService {
    max_seen_bytes: Arc<AtomicUsize>,
}

impl<'a> Service<&'a Bump> for H2SyncService {
    fn handles_path(&self, path: &str) -> bool {
        path == ECHO_PATH
    }

    async fn call<'c>(
        &'c self,
        path: &'c str,
        request_alloc: &'a Bump,
        metadata: Metadata,
        chunks: ByteChunkStream,
        writer: Box<dyn ResponseWriter + 'c>,
    ) -> Result<(), Status>
    where
        &'a Bump: 'c,
    {
        if path != ECHO_PATH {
            return invoke_unimplemented(path, writer).await;
        }
        invoke_unary::<_, Task<_>, Task<_>, _, _>(
            request_alloc,
            metadata,
            chunks,
            writer,
            |request| async move {
                let alloc = request.alloc();
                let req = request.into_body();
                let reply = make_task(
                    alloc,
                    req.owner_id().unwrap_or_default(),
                    req.title().unwrap_or_default(),
                );
                self.max_seen_bytes
                    .fetch_max(alloc.allocated_bytes(), Ordering::Release);
                Ok(Response::new(reply))
            },
        )
        .await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h2_serve_multi_threaded_with_arena_pool() {
    let addr = {
        let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .expect("bind");
        listener.local_addr().expect("local_addr")
    };

    let inits = Arc::new(AtomicUsize::new(0));
    let resets = Arc::new(AtomicUsize::new(0));
    let max_seen_bytes = Arc::new(AtomicUsize::new(0));
    let seen_errors = Arc::new(Mutex::new(Vec::<String>::new()));

    let inits_c = Arc::clone(&inits);
    let resets_c = Arc::clone(&resets);
    let pool = Arc::new(
        ArenaPool::new(
            move || {
                inits_c.fetch_add(1, Ordering::Release);
                Bump::new()
            },
            move |b: &mut Bump| {
                resets_c.fetch_add(1, Ordering::Release);
                b.reset();
            },
        )
        .with_max_retained(16),
    );

    let server = Server::builder()
        .request_allocator_provider(Arc::clone(&pool))
        .add_service(H2SyncService {
            max_seen_bytes: Arc::clone(&max_seen_bytes),
        })
        .build();

    let serve_task = ::tokio::spawn(async move {
        let _ = h2::serve(server, addr).await;
    });

    // Wait briefly until the listener accepts TCP connections.
    let mut ready = false;
    for _ in 0..50 {
        if TcpStream::connect(addr).await.is_ok() {
            ready = true;
            break;
        }
        time::sleep(Duration::from_millis(10)).await;
    }
    assert!(ready, "h2::serve did not start accepting on {addr}");

    const CLIENTS: usize = 4;
    const RPCS_PER_CLIENT: usize = 40;
    let title = "w".repeat(PAYLOAD_LEN);
    let req_frame = frame_task("worker", &title);

    let mut handles = Vec::new();
    for client_id in 0..CLIENTS {
        let body = req_frame.clone();
        let errors = Arc::clone(&seen_errors);
        handles.push(::tokio::spawn(async move {
            let client = Channel::connect(format!("http://{addr}"))
                .await
                .expect("connect");
            for rpc_id in 0..RPCS_PER_CLIENT {
                let outcome = client
                    .unary_raw(ECHO_PATH, Metadata::new(), body.clone())
                    .await
                    .expect("unary");
                if outcome.grpc_status_code() != Code::Ok {
                    errors
                        .lock()
                        .unwrap()
                        .push(format!("client {client_id} rpc {rpc_id}: {outcome:?}"));
                    continue;
                }
                let reply = Task::<Global>::decode(decode_frame(&outcome.body).expect("frame"))
                    .expect("decode");
                assert_eq!(reply.owner_id().unwrap_or_default(), "worker");
                assert_eq!(reply.title().unwrap_or_default().len(), PAYLOAD_LEN);
            }
            drop(client);
        }));
    }

    for handle in handles {
        timeout(Duration::from_secs(10), handle)
            .await
            .expect("client timeout")
            .expect("client join");
    }

    assert!(seen_errors.lock().unwrap().is_empty());
    let total_rpcs = CLIENTS * RPCS_PER_CLIENT;
    assert_eq!(resets.load(Ordering::Acquire), total_rpcs);
    // Each client issues requests sequentially and leases drop before response
    // trailers flush, so at most `CLIENTS` arenas are needed concurrently.
    let init_count = inits.load(Ordering::Acquire);
    assert!(
        init_count <= CLIENTS,
        "expected at most {CLIENTS} arenas for {total_rpcs} RPCs, initialized {init_count}"
    );
    assert!(pool.idle_len() <= 16);
    assert!(max_seen_bytes.load(Ordering::Acquire) >= PAYLOAD_LEN);
    assert!(max_seen_bytes.load(Ordering::Acquire) < MAX_EXPECTED_ALLOC_BYTES);

    serve_task.abort();
    let _ = serve_task.await;
}
