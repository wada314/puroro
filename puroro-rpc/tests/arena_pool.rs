//! Buffered integration tests for [`RequestAllocProvider`], [`LocalArenaPool`],
//! and [`ArenaPool`].

use ::allocator_api2::alloc::{Allocator, Global};
use ::bumpalo::Bump;
use ::core::cell::Cell;
use ::core::marker::PhantomData;
use ::core::ptr;
use ::futures::stream;
use ::puroro::{Message, StringMut};
use ::puroro_rpc::codegen::{
    Service, invoke_bidi, invoke_client_streaming, invoke_server_streaming, invoke_unary,
    invoke_unimplemented,
};
use ::puroro_rpc::transport::{
    ByteChunkStream, ResponseWriter, decode_frame, decode_frames, encode_frame,
};
use ::puroro_rpc::{ArenaPool, Code, LocalArenaPool, Metadata, Request, Response, Server, Status};
use ::puroro_sample_generated::Task;
use ::std::boxed::Box;
use ::std::sync::Arc;
use ::std::sync::atomic::{AtomicUsize, Ordering};
use ::std::vec::Vec;

const ECHO_GLOBAL_PATH: &str = "/sample.TaskPool/EchoGlobal";
const ECHO_BUMP_PATH: &str = "/sample.TaskPool/EchoBump";
const SS_PATH: &str = "/sample.TaskPool/ServerStream";
const CS_PATH: &str = "/sample.TaskPool/ClientStream";
const BIDI_PATH: &str = "/sample.TaskPool/Bidi";
const FAIL_PATH: &str = "/sample.TaskPool/Fail";
const SECOND_PATH: &str = "/sample.Second/Echo";

const PAYLOAD_LEN: usize = 4 * 1024;
const MAX_EXPECTED_ALLOC_BYTES: usize = 64 * 1024;

fn make_task<A: Allocator + Clone>(alloc: A, owner: &str, title: &str) -> Task<A> {
    let mut task = Task::new_in(alloc);
    task.owner_id_mut().set(owner);
    task.title_mut().set(title);
    task
}

fn frame_task(owner: &str, title: &str) -> Vec<u8> {
    let task = make_task(Global, owner, title);
    let payload = Message::encode_to_vec(&task);
    let mut framed = Vec::new();
    encode_frame(&payload, &mut framed);
    framed
}

/// Stand-in for a generated `{Service}Server<T, AResp>` wrapper whose handler
/// trait is generic over `AReq` and `AResp`.
trait MockTaskHandler<AReq, AResp = Global>
where
    AReq: Allocator + Clone,
    AResp: Allocator + Clone,
{
    #[allow(async_fn_in_trait)]
    async fn echo(&self, request: Request<Task<AReq>>) -> Result<Response<Task<AResp>>, Status>;
}

#[derive(Clone)]
struct MockGeneratedServer<T, AResp = Global> {
    inner: T,
    _resp: PhantomData<fn() -> AResp>,
}

impl<T> MockGeneratedServer<T, Global> {
    fn new(inner: T) -> Self {
        Self {
            inner,
            _resp: PhantomData,
        }
    }
}

impl<AReq, AResp, T> Service<AReq> for MockGeneratedServer<T, AResp>
where
    AReq: Allocator + Clone,
    AResp: Allocator + Clone,
    T: MockTaskHandler<AReq, AResp>,
{
    fn handles_path(&self, path: &str) -> bool {
        path == SECOND_PATH
    }

    async fn call<'a>(
        &'a self,
        path: &'a str,
        request_alloc: AReq,
        metadata: Metadata,
        chunks: ByteChunkStream,
        writer: Box<dyn ResponseWriter + 'a>,
    ) -> Result<(), Status>
    where
        AReq: 'a,
    {
        if path != SECOND_PATH {
            return invoke_unimplemented(path, writer).await;
        }
        invoke_unary::<_, Task<AReq>, Task<AResp>, _, _>(
            request_alloc,
            metadata,
            chunks,
            writer,
            |request| self.inner.echo(request),
        )
        .await
    }
}

struct GenericHandler;

impl<AReq: Allocator + Clone> MockTaskHandler<AReq, Global> for GenericHandler {
    async fn echo(&self, request: Request<Task<AReq>>) -> Result<Response<Task<Global>>, Status> {
        let body = request.into_body();
        Ok(Response::new(make_task(
            Global,
            body.owner_id().unwrap_or_default(),
            body.title().unwrap_or_default(),
        )))
    }
}

struct BumpOnlyHandler;

impl<'a> MockTaskHandler<&'a Bump, Global> for BumpOnlyHandler {
    async fn echo(
        &self,
        request: Request<Task<&'a Bump>>,
    ) -> Result<Response<Task<Global>>, Status> {
        let body = request.into_body();
        Ok(Response::new(make_task(
            Global,
            body.owner_id().unwrap_or_default(),
            body.title().unwrap_or_default(),
        )))
    }
}

struct PoolTestService {
    max_seen_bytes: Arc<AtomicUsize>,
}

impl PoolTestService {
    fn new(max_seen_bytes: Arc<AtomicUsize>) -> Self {
        Self { max_seen_bytes }
    }

    fn record_bytes(&self, bump: &Bump) {
        self.max_seen_bytes
            .fetch_max(bump.allocated_bytes(), Ordering::Relaxed);
    }
}

impl<'a> Service<&'a Bump> for PoolTestService {
    fn handles_path(&self, path: &str) -> bool {
        matches!(
            path,
            ECHO_GLOBAL_PATH | ECHO_BUMP_PATH | SS_PATH | CS_PATH | BIDI_PATH | FAIL_PATH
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
            ECHO_GLOBAL_PATH => {
                invoke_unary::<_, Task<_>, Task<Global>, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| async move {
                        let alloc = request.alloc();
                        self.record_bytes(alloc);
                        let req = request.into_body();
                        Ok(Response::new(make_task(
                            Global,
                            req.owner_id().unwrap_or_default(),
                            req.title().unwrap_or_default(),
                        )))
                    },
                )
                .await
            }
            ECHO_BUMP_PATH => {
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
                        self.record_bytes(alloc);
                        Ok(Response::new(reply))
                    },
                )
                .await
            }
            SS_PATH => {
                invoke_server_streaming::<_, Task<_>, Task<_>, _, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| async move {
                        let alloc = request.alloc();
                        let req = request.into_body();
                        let owner = req.owner_id().unwrap_or_default().to_owned();
                        let title = req.title().unwrap_or_default().to_owned();
                        self.record_bytes(alloc);
                        let items = (0..2)
                            .map(move |i| Ok(make_task(alloc, &owner, &format!("{title}:{i}"))));
                        Ok(Response::new(stream::iter(items)))
                    },
                )
                .await
            }
            CS_PATH => {
                invoke_client_streaming::<_, Task<_>, Task<Global>, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| async move {
                        let alloc = request.alloc();
                        let mut inbound = request.into_body();
                        let mut count = 0_usize;
                        let mut total_len = 0_usize;
                        while let Some(item) = inbound.message().await? {
                            count += 1;
                            total_len += item.title().unwrap_or_default().len();
                            self.record_bytes(alloc);
                        }
                        Ok(Response::new(make_task(
                            Global,
                            "cs",
                            &format!("{count}:{total_len}"),
                        )))
                    },
                )
                .await
            }
            BIDI_PATH => {
                invoke_bidi::<_, Task<_>, Task<_>, _, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| async move {
                        let alloc = request.alloc();
                        let mut inbound = request.into_body();
                        let mut echoed = Vec::new();
                        while let Some(item) = inbound.message().await? {
                            echoed.push(Ok(make_task(
                                alloc,
                                item.owner_id().unwrap_or_default(),
                                item.title().unwrap_or_default(),
                            )));
                            self.record_bytes(alloc);
                        }
                        Ok(Response::new(stream::iter(echoed)))
                    },
                )
                .await
            }
            FAIL_PATH => {
                invoke_unary::<_, Task<_>, Task<Global>, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| async move {
                        self.record_bytes(request.alloc());
                        Err(Status::invalid_argument("rejected"))
                    },
                )
                .await
            }
            _ => invoke_unimplemented(path, writer).await,
        }
    }
}

#[test]
fn local_arena_pool_reuses_and_bounds_memory_across_500_rpcs() {
    let inits = Cell::new(0_usize);
    let resets = Cell::new(0_usize);
    let max_seen_bytes = Arc::new(AtomicUsize::new(0));
    let pool = LocalArenaPool::new(
        || {
            inits.set(inits.get() + 1);
            Bump::new()
        },
        |b: &mut Bump| {
            resets.set(resets.get() + 1);
            b.reset();
        },
    );

    let server = Server::builder()
        .request_allocator_provider(&pool)
        .local()
        .add_service(PoolTestService::new(Arc::clone(&max_seen_bytes)))
        .build();

    let title = "a".repeat(PAYLOAD_LEN);
    let framed = frame_task("alice", &title);

    for i in 0..500 {
        let path = if i % 2 == 0 {
            ECHO_GLOBAL_PATH
        } else {
            ECHO_BUMP_PATH
        };
        let out = server.handle(path, Metadata::new(), &framed);
        assert_eq!(out.grpc_status_code(), Code::Ok);
        let reply = Task::<Global>::decode(decode_frame(&out.body).expect("frame")).expect("task");
        assert_eq!(reply.owner_id().unwrap_or_default(), "alice");
        assert_eq!(reply.title().unwrap_or_default().len(), PAYLOAD_LEN);
    }

    assert_eq!(inits.get(), 1);
    assert_eq!(resets.get(), 500);
    assert_eq!(pool.idle_len(), 1);
    let peak = max_seen_bytes.load(Ordering::Relaxed);
    assert!(
        peak >= PAYLOAD_LEN,
        "expected real bump allocation, got {peak}"
    );
    assert!(
        peak < MAX_EXPECTED_ALLOC_BYTES,
        "arena grew unexpectedly: {peak} bytes"
    );
}

#[test]
fn arena_pool_reuses_and_bounds_memory_across_500_rpcs() {
    let inits = Arc::new(AtomicUsize::new(0));
    let resets = Arc::new(AtomicUsize::new(0));
    let max_seen_bytes = Arc::new(AtomicUsize::new(0));
    let inits_c = Arc::clone(&inits);
    let resets_c = Arc::clone(&resets);
    let pool = Arc::new(ArenaPool::new(
        move || {
            inits_c.fetch_add(1, Ordering::Relaxed);
            Bump::new()
        },
        move |b: &mut Bump| {
            resets_c.fetch_add(1, Ordering::Relaxed);
            b.reset();
        },
    ));

    let server = Server::builder()
        .request_allocator_provider(Arc::clone(&pool))
        .add_service(PoolTestService::new(Arc::clone(&max_seen_bytes)))
        .build();

    let title = "b".repeat(PAYLOAD_LEN);
    let framed = frame_task("bob", &title);

    for i in 0..500 {
        let path = if i % 2 == 0 {
            ECHO_GLOBAL_PATH
        } else {
            ECHO_BUMP_PATH
        };
        let out = server.handle(path, Metadata::new(), &framed);
        assert_eq!(out.grpc_status_code(), Code::Ok);
        let reply = Task::<Global>::decode(decode_frame(&out.body).expect("frame")).expect("task");
        assert_eq!(reply.owner_id().unwrap_or_default(), "bob");
        assert_eq!(reply.title().unwrap_or_default().len(), PAYLOAD_LEN);
    }

    assert_eq!(inits.load(Ordering::Relaxed), 1);
    assert_eq!(resets.load(Ordering::Relaxed), 500);
    assert_eq!(pool.idle_len(), 1);
    let peak = max_seen_bytes.load(Ordering::Relaxed);
    assert!(peak >= PAYLOAD_LEN);
    assert!(peak < MAX_EXPECTED_ALLOC_BYTES);
}

#[test]
fn unimplemented_skips_acquire_and_handler_error_resets_arena() {
    let inits = Cell::new(0_usize);
    let resets = Cell::new(0_usize);
    let max_seen_bytes = Arc::new(AtomicUsize::new(0));
    let pool = LocalArenaPool::new(
        || {
            inits.set(inits.get() + 1);
            Bump::new()
        },
        |b: &mut Bump| {
            resets.set(resets.get() + 1);
            b.reset();
        },
    );

    let server = Server::builder()
        .local()
        .request_allocator_provider(&pool)
        .add_service(PoolTestService::new(max_seen_bytes))
        .build();

    let framed = frame_task("alice", &"c".repeat(PAYLOAD_LEN));

    // Unknown path must not acquire or initialize an arena.
    let unimpl = server.handle("/sample.Unknown/Nope", Metadata::new(), &framed);
    assert_eq!(unimpl.grpc_status_code(), Code::Unimplemented);
    assert_eq!(inits.get(), 0);
    assert_eq!(resets.get(), 0);
    assert_eq!(pool.idle_len(), 0);

    // Handler returning Err(Status) must still reset and return the arena.
    let err = server.handle(FAIL_PATH, Metadata::new(), &framed);
    assert_eq!(err.grpc_status_code(), Code::InvalidArgument);
    assert_eq!(inits.get(), 1);
    assert_eq!(resets.get(), 1);
    assert_eq!(pool.idle_len(), 1);
}

#[test]
fn router_optional_service_streaming_and_generated_wrapper_shapes() {
    let inits = Cell::new(0_usize);
    let resets = Cell::new(0_usize);
    let pool = LocalArenaPool::new(
        || {
            inits.set(inits.get() + 1);
            Bump::new()
        },
        |b: &mut Bump| {
            resets.set(resets.get() + 1);
            b.reset();
        },
    );

    let server = Server::builder()
        .request_allocator_provider(&pool)
        .local()
        .into_router()
        .add_optional_service::<MockGeneratedServer<GenericHandler>>(None)
        .add_service(PoolTestService::new(Arc::new(AtomicUsize::new(0))))
        .add_optional_service(Some(MockGeneratedServer::new(GenericHandler)))
        .build();
    assert_eq!(server.service_count(), 2);
    assert!(ptr::eq(*server.request_allocator_provider(), &pool));

    let title = "d".repeat(2048);
    let framed = frame_task("carol", &title);

    // Server streaming
    let ss_out = server.handle(SS_PATH, Metadata::new(), &framed);
    assert_eq!(ss_out.grpc_status_code(), Code::Ok);
    let frames = decode_frames(&ss_out.body).expect("ss frames");
    assert_eq!(frames.len(), 2);
    assert_eq!(
        Task::<Global>::decode(frames[1])
            .unwrap()
            .title()
            .unwrap_or_default(),
        format!("{title}:1")
    );

    // Client streaming (two concatenated frames)
    let mut cs_body = framed.clone();
    cs_body.extend_from_slice(&framed);
    let cs_out = server.handle(CS_PATH, Metadata::new(), &cs_body);
    assert_eq!(cs_out.grpc_status_code(), Code::Ok);
    let cs_reply = Task::<Global>::decode(decode_frame(&cs_out.body).unwrap()).unwrap();
    assert_eq!(
        cs_reply.title().unwrap_or_default(),
        format!("2:{}", 2 * title.len())
    );

    // Bidi
    let bidi_out = server.handle(BIDI_PATH, Metadata::new(), &cs_body);
    assert_eq!(bidi_out.grpc_status_code(), Code::Ok);
    let bidi_frames = decode_frames(&bidi_out.body).expect("bidi frames");
    assert_eq!(bidi_frames.len(), 2);

    // Mock generated wrapper with generic `AReq` handler
    let gen_out = server.handle(SECOND_PATH, Metadata::new(), &framed);
    assert_eq!(gen_out.grpc_status_code(), Code::Ok);
    let gen_reply = Task::<Global>::decode(decode_frame(&gen_out.body).unwrap()).unwrap();
    assert_eq!(gen_reply.title().unwrap_or_default(), title);

    assert_eq!(inits.get(), 1);
    assert_eq!(resets.get(), 4);
    assert_eq!(pool.idle_len(), 1);

    // Also verify `impl<'a> ... <&'a Bump, Global>` satisfies `DynScopedService`
    let bump_only_server = Server::builder()
        .request_allocator_provider(&pool)
        .add_service(MockGeneratedServer::new(BumpOnlyHandler))
        .build();
    let bump_out = bump_only_server.handle(SECOND_PATH, Metadata::new(), &framed);
    assert_eq!(bump_out.grpc_status_code(), Code::Ok);
    assert_eq!(inits.get(), 1);
    assert_eq!(resets.get(), 5);
    assert_eq!(pool.idle_len(), 1);

    // Verify `request_allocator_provider` works with `into_router` and `add_service`
    // in either `local()` order with a non-'static capturing closure.
    let local_marker = 7_usize;
    let pool_with_capture = LocalArenaPool::new(|| Bump::with_capacity(local_marker), Bump::reset);
    let alt_server = Server::builder()
        .local()
        .request_allocator_provider(&pool_with_capture)
        .add_service(MockGeneratedServer::new(BumpOnlyHandler))
        .build();
    let alt_out = alt_server.handle(SECOND_PATH, Metadata::new(), &framed);
    assert_eq!(alt_out.grpc_status_code(), Code::Ok);
    assert_eq!(pool_with_capture.idle_len(), 1);

    // Verify switching back from provider to direct `request_allocator` works.
    let direct_server = Server::builder()
        .request_allocator_provider(&pool)
        .request_allocator(Global)
        .add_service(MockGeneratedServer::new(GenericHandler))
        .build();
    let direct_out = direct_server.handle(SECOND_PATH, Metadata::new(), &framed);
    assert_eq!(direct_out.grpc_status_code(), Code::Ok);
}

#[test]
fn custom_request_alloc_family_works_end_to_end() {
    use ::allocator_api2::alloc::{AllocError, Layout};
    use ::core::ptr::NonNull;
    use ::puroro_rpc::{RequestAllocFamily, RequestAllocProvider};

    #[derive(Clone, Copy)]
    struct TaggedBump<'rpc> {
        bump: &'rpc Bump,
        tag: usize,
    }

    unsafe impl Allocator for TaggedBump<'_> {
        fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
            self.bump.allocate(layout)
        }

        unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
            unsafe { self.bump.deallocate(ptr, layout) }
        }
    }

    struct TaggedBumpFamily;

    impl RequestAllocFamily for TaggedBumpFamily {
        type Alloc<'rpc> = TaggedBump<'rpc>;
    }

    struct TaggedProvider {
        next_tag: Cell<usize>,
        released: Cell<usize>,
    }

    struct TaggedLease<'a> {
        provider: &'a TaggedProvider,
        bump: Bump,
        tag: usize,
    }

    impl Drop for TaggedLease<'_> {
        fn drop(&mut self) {
            self.provider.released.set(self.provider.released.get() + 1);
        }
    }

    impl RequestAllocProvider for TaggedProvider {
        type Family = TaggedBumpFamily;
        type Lease<'a>
            = TaggedLease<'a>
        where
            Self: 'a;

        fn acquire(&self) -> Self::Lease<'_> {
            let tag = self.next_tag.get();
            self.next_tag.set(tag + 1);
            TaggedLease {
                provider: self,
                bump: Bump::new(),
                tag,
            }
        }

        fn allocator<'a, 'rpc>(
            lease: &'rpc Self::Lease<'a>,
        ) -> <Self::Family as RequestAllocFamily>::Alloc<'rpc>
        where
            Self: 'a,
            'a: 'rpc,
        {
            TaggedBump {
                bump: &lease.bump,
                tag: lease.tag,
            }
        }
    }

    struct TaggedService;

    impl<'a> Service<TaggedBump<'a>> for TaggedService {
        fn handles_path(&self, path: &str) -> bool {
            path == ECHO_GLOBAL_PATH
        }

        async fn call<'c>(
            &'c self,
            path: &'c str,
            request_alloc: TaggedBump<'a>,
            metadata: Metadata,
            chunks: ByteChunkStream,
            writer: Box<dyn ResponseWriter + 'c>,
        ) -> Result<(), Status>
        where
            TaggedBump<'a>: 'c,
        {
            if path != ECHO_GLOBAL_PATH {
                return invoke_unimplemented(path, writer).await;
            }
            invoke_unary::<_, Task<_>, Task<Global>, _, _>(
                request_alloc,
                metadata,
                chunks,
                writer,
                |request| async move {
                    let alloc = request.alloc();
                    let body = request.into_body();
                    Ok(Response::new(make_task(
                        Global,
                        body.owner_id().unwrap_or_default(),
                        &format!("tag={}:{}", alloc.tag, body.title().unwrap_or_default()),
                    )))
                },
            )
            .await
        }
    }

    let provider = TaggedProvider {
        next_tag: Cell::new(100),
        released: Cell::new(0),
    };
    let server = Server::builder()
        .local()
        .request_allocator_provider(&provider)
        .add_service(TaggedService)
        .build();

    let framed = frame_task("owner", "hello");
    for expected_tag in [100, 101, 102] {
        let out = server.handle(ECHO_GLOBAL_PATH, Metadata::new(), &framed);
        assert_eq!(out.grpc_status_code(), Code::Ok);
        let reply = Task::<Global>::decode(decode_frame(&out.body).unwrap()).unwrap();
        assert_eq!(
            reply.title().unwrap_or_default(),
            format!("tag={expected_tag}:hello")
        );
    }
    assert_eq!(provider.released.get(), 3);
}
