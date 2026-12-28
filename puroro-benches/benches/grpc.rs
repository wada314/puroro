//! gRPC codec / framing and live HTTP/2 loopback benchmarks.
//!
//! Compares four allocator / codec paths on heap-allocating [`Task`] payloads
//! (long strings and bytes exceeding the 24-byte SSO inline cap, repeated
//! strings, and nested [`Address`] messages):
//! - `puroro::tonic::PuroroCodec` (`Global`, driven purely through public
//!   `tonic` 0.14 `EncodeBody::new_client` and `Streaming::new_request` APIs,
//!   since `EncodeBuf::new` / `DecodeBuf::new` are `pub(crate)` in `tonic`).
//! - `puroro_rpc::Server::handle` with `Global`, `LocalArenaPool<Bump>`, and
//!   `ArenaPool<Bump>` (pre-warmed with one call before timing).
//!
//! In `codec_framing`, both `PuroroCodec` and `Server::handle` perform one
//! decode, one encode, and one drop/reset per iteration (`UNARY_ECHO_PATH`
//! moves the decoded request directly into the response). `Server::handle`
//! additionally copies the pre-framed request slice into a `Bytes` chunk
//! channel and writes the encoded response frame into `OutcomeWriter`, while
//! `PuroroCodec` runs with `tonic`'s default 8 KiB `BufferSettings`.
//!
//! In the live HTTP/2 groups (`h2_unary`, `h2_server_stream`, `h2_bidi`), all
//! paths run over `tokio::io::duplex` on a single-threaded Tokio runtime with
//! `LocalSet` so scheduling overhead stays identical across `Global`,
//! `LocalArenaPool<Bump>`, and `ArenaPool<Bump>`. Handlers clone the decoded
//! request into the RPC allocator (`CloneIn::clone_in`) to mirror handlers
//! that allocate response messages, and the client variants cover both
//! `Global` and `&Bump` (calling `Bump::reset()` between calls).
//!
//! Run:
//! ```text
//! cargo bench -p puroro-benches --bench grpc
//! cargo bench -p puroro-benches --bench grpc -- --test
//! ```

use ::allocator_api2::alloc::{Allocator, Global};
use ::bumpalo::Bump;
use ::core::future::{Future, ready};
use ::core::pin::pin;
use ::core::task::{Context, Poll, Waker};
use ::criterion::{Criterion, Throughput, black_box, criterion_group};
use ::futures::stream;
use ::puroro::tonic::PuroroCodec;
use ::puroro::{BytesMut, Message, RepeatedStringMut, StringMut};
use ::puroro_rpc::codegen::{
    DispatchService, Service, invoke_bidi, invoke_server_streaming, invoke_unary,
    invoke_unimplemented,
};
use ::puroro_rpc::h2::{self, Channel};
use ::puroro_rpc::transport::{ByteChunkStream, ResponseWriter, decode_frame, encode_frame};
use ::puroro_rpc::{ArenaPool, Code, LocalArenaPool, Metadata, Request, Response, Server, Status};
use ::puroro_sample_generated::{Address, Task};
use ::std::boxed::Box;
use ::std::vec::Vec;
use ::tokio::io::duplex;
use ::tokio::runtime::{Builder as RuntimeBuilder, Runtime};
use ::tokio::task::LocalSet;
use ::tonic::codec::{Codec as _, EncodeBody, Streaming as TonicStreaming};
use ::unmanaged::CloneIn;

const UNARY_ECHO_PATH: &str = "/bench.TaskService/UnaryEcho";
const UNARY_CLONE_PATH: &str = "/bench.TaskService/UnaryClone";
const SERVER_STREAM_PATH: &str = "/bench.TaskService/ServerStream";
const BIDI_PATH: &str = "/bench.TaskService/Bidi";

const DUPLEX_BUFFER_BYTES: usize = 64 * 1024;
const STREAM_COUNT: usize = 8;
const BIDI_COUNT: usize = 8;

const TITLE: &str = "Allocate and benchmark gRPC protobuf payloads exceeding inline SSO capacity";
const OWNER_ID: &str = "owner-service-account-0123456789-abcdef";
const LABELS: [&str; 4] = [
    "grpc-label-alpha-0123456789-abcdef",
    "grpc-label-beta-0123456789-abcdef",
    "grpc-label-gamma-0123456789-abcdef",
    "grpc-label-delta-0123456789-abcdef",
];
const PAYLOAD_BYTES: &[u8] = &[0x5a_u8; 256];
const ASSIGNEE_STREET: &str = "1600 Amphitheatre Parkway, Building 43, Floor 2";
const ASSIGNEE_CITY: &str = "Mountain View, Santa Clara County, California";
const WATCHER_STREETS: [&str; 2] = [
    "111 Eighth Avenue, Suite 1400, New York Campus",
    "601 West 26th Street, Floor 9, Chelsea District",
];
const WATCHER_CITIES: [&str; 2] = [
    "New York City, New York County, New York State",
    "Seattle, King County, Washington State, USA",
];

fn populate_address<A: Allocator + Clone>(
    addr: &mut Address<A>,
    street: &str,
    city: &str,
    postal_code: u32,
    latitude: f64,
) {
    addr.street_mut().set(street);
    addr.city_mut().set(city);
    *addr.postal_code_mut() = postal_code;
    *addr.latitude_mut() = latitude;
}

fn make_task<A: Allocator + Clone>(alloc: A) -> Task<A> {
    let mut task = Task::new_in(alloc.clone());
    task.title_mut().set(TITLE);
    task.owner_id_mut().set(OWNER_ID);
    task.payload_mut().set(PAYLOAD_BYTES);
    *task.score_mut() = 42;
    *task.done_mut() = true;
    task.tag_ids_mut().extend_from_slice(&[
        101, 202, 303, 404, 505, 606, 707, 808, 909, 1010, 1111, 1212, 1313, 1414, 1515, 1616,
    ]);
    for label in LABELS {
        task.labels_mut().push().push_str(label);
    }
    populate_address(
        task.assignee_mut(),
        ASSIGNEE_STREET,
        ASSIGNEE_CITY,
        94043,
        37.422_0,
    );
    for (idx, (street, city)) in WATCHER_STREETS
        .iter()
        .zip(WATCHER_CITIES.iter())
        .enumerate()
    {
        let mut watcher = Address::new_in(alloc.clone());
        populate_address(
            &mut watcher,
            street,
            city,
            10011 + idx as u32,
            40.741_0 + idx as f64,
        );
        task.watchers_mut().push(watcher);
    }
    task
}

fn framed_task_bytes() -> Vec<u8> {
    let task = make_task(Global);
    let payload = Message::encode_to_vec(&task);
    let mut framed = Vec::with_capacity(5 + payload.len());
    encode_frame(&payload, &mut framed);
    framed
}

fn poll_ready<F: Future>(fut: F) -> F::Output {
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    let mut fut = pin!(fut);
    match fut.as_mut().poll(&mut cx) {
        Poll::Ready(out) => out,
        Poll::Pending => panic!("unexpected Poll::Pending in synchronous codec benchmark"),
    }
}

fn roundtrip_puroro_codec(
    codec: &mut PuroroCodec<Task<Global>, Task<Global>>,
    item: Task<Global>,
) -> Task<Global> {
    let body = EncodeBody::new_client(codec.encoder(), stream::once(ready(Ok(item))), None, None);
    let mut streaming = TonicStreaming::new_request(codec.decoder(), body, None, None);
    poll_ready(streaming.message())
        .expect("tonic decode ok")
        .expect("tonic message present")
}

fn assert_task_matches<A: Allocator + Clone>(task: &Task<A>) {
    assert_eq!(task.title().get(), TITLE);
    assert_eq!(task.owner_id().get(), OWNER_ID);
    assert_eq!(task.payload().get(), PAYLOAD_BYTES);
    assert_eq!(task.labels().len(), LABELS.len());
    let assignee = task.assignee().expect("assignee present");
    assert_eq!(assignee.street().get(), ASSIGNEE_STREET);
    assert_eq!(assignee.city().get(), ASSIGNEE_CITY);
    assert_eq!(task.watchers().len(), WATCHER_STREETS.len());
}

struct TaskBenchService;

impl<AReq> Service<AReq> for TaskBenchService
where
    AReq: Allocator + Clone,
{
    fn handles_path(&self, path: &str) -> bool {
        matches!(
            path,
            UNARY_ECHO_PATH | UNARY_CLONE_PATH | SERVER_STREAM_PATH | BIDI_PATH
        )
    }

    async fn call<'c>(
        &'c self,
        path: &'c str,
        request_alloc: AReq,
        metadata: Metadata,
        chunks: ByteChunkStream,
        writer: Box<dyn ResponseWriter + 'c>,
    ) -> Result<(), Status>
    where
        AReq: 'c,
    {
        match path {
            UNARY_ECHO_PATH => {
                invoke_unary::<_, Task<_>, Task<_>, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| async move { Ok(Response::new(request.into_body())) },
                )
                .await
            }
            UNARY_CLONE_PATH => {
                invoke_unary::<_, Task<_>, Task<_>, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| async move {
                        let alloc = request.alloc();
                        let reply = request.into_body().clone_in(alloc);
                        Ok(Response::new(reply))
                    },
                )
                .await
            }
            SERVER_STREAM_PATH => {
                invoke_server_streaming::<_, Task<_>, Task<_>, _, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| async move {
                        let alloc = request.alloc();
                        let req = request.into_body();
                        let stream =
                            stream::unfold((req, alloc, 0_usize), |(req, alloc, idx)| async move {
                                if idx >= STREAM_COUNT {
                                    return None;
                                }
                                let reply = req.clone_in(alloc.clone());
                                Some((Ok(reply), (req, alloc, idx + 1)))
                            });
                        Ok(Response::new(stream))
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
                        let inbound = request.into_body();
                        let stream = stream::unfold(inbound, move |mut inbound| {
                            let alloc = alloc.clone();
                            async move {
                                match inbound.message().await {
                                    Ok(Some(req)) => {
                                        let reply = req.clone_in(alloc);
                                        Some((Ok(reply), inbound))
                                    }
                                    Ok(None) => None,
                                    Err(status) => Some((Err(status), inbound)),
                                }
                            }
                        });
                        Ok(Response::new(stream))
                    },
                )
                .await
            }
            _ => invoke_unimplemented(path, writer).await,
        }
    }
}

fn new_runtime() -> Runtime {
    RuntimeBuilder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime")
}

fn new_local_arena_pool() -> LocalArenaPool<Bump> {
    LocalArenaPool::new(Bump::new, Bump::reset)
}

fn new_arena_pool() -> ArenaPool<Bump> {
    ArenaPool::new(Bump::new, Bump::reset)
}

fn assert_codec_and_server_roundtrips() {
    let mut codec = PuroroCodec::<Task<Global>, Task<Global>>::new();
    let decoded = roundtrip_puroro_codec(&mut codec, make_task(Global));
    assert_task_matches(&decoded);

    let framed = framed_task_bytes();
    let global_server = Server::new(TaskBenchService);
    let outcome = global_server.handle(UNARY_ECHO_PATH, Metadata::new(), &framed);
    assert_eq!(outcome.grpc_status().code(), Code::Ok);
    let payload = decode_frame(&outcome.body).expect("global frame decode");
    let decoded = Task::<Global>::decode(payload).expect("global task decode");
    assert_task_matches(&decoded);

    let local_server = Server::builder()
        .local()
        .request_allocator_provider(new_local_arena_pool())
        .add_service(TaskBenchService)
        .build();
    let outcome = local_server.handle(UNARY_ECHO_PATH, Metadata::new(), &framed);
    assert_eq!(outcome.grpc_status().code(), Code::Ok);
    let payload = decode_frame(&outcome.body).expect("local pool frame decode");
    let bump = Bump::new();
    let mut buf = payload;
    let mut decoded = Task::new_in(&bump);
    decoded.merge_from(&mut buf).expect("bump task decode");
    assert_task_matches(&decoded);

    let sync_server = Server::builder()
        .request_allocator_provider(new_arena_pool())
        .add_service(TaskBenchService)
        .build();
    let outcome = sync_server.handle(UNARY_ECHO_PATH, Metadata::new(), &framed);
    assert_eq!(outcome.grpc_status().code(), Code::Ok);
    let payload = decode_frame(&outcome.body).expect("arena pool frame decode");
    assert_eq!(payload, decode_frame(&framed).expect("orig frame"));
}

fn bench_codec_framing(c: &mut Criterion) {
    let framed = framed_task_bytes();
    let mut group = c.benchmark_group("grpc_codec_framing");
    group.throughput(Throughput::Bytes(framed.len() as u64));

    group.bench_function("puroro_codec_global", |b| {
        let mut codec = PuroroCodec::<Task<Global>, Task<Global>>::new();
        let mut item = Some(make_task(Global));
        b.iter(|| {
            let input = item.take().expect("task present");
            let decoded = roundtrip_puroro_codec(&mut codec, black_box(input));
            item = Some(black_box(decoded));
        });
    });

    group.bench_function("server_handle_global", |b| {
        let server = Server::new(TaskBenchService);
        let warm = server.handle(UNARY_ECHO_PATH, Metadata::new(), &framed);
        assert_eq!(warm.grpc_status().code(), Code::Ok);
        b.iter(|| {
            let outcome = server.handle(UNARY_ECHO_PATH, Metadata::new(), black_box(&framed));
            black_box(outcome)
        });
    });

    group.bench_function("server_handle_local_arena_pool", |b| {
        let server = Server::builder()
            .local()
            .request_allocator_provider(new_local_arena_pool())
            .add_service(TaskBenchService)
            .build();
        let warm = server.handle(UNARY_ECHO_PATH, Metadata::new(), &framed);
        assert_eq!(warm.grpc_status().code(), Code::Ok);
        b.iter(|| {
            let outcome = server.handle(UNARY_ECHO_PATH, Metadata::new(), black_box(&framed));
            black_box(outcome)
        });
    });

    group.bench_function("server_handle_arena_pool", |b| {
        let server = Server::builder()
            .request_allocator_provider(new_arena_pool())
            .add_service(TaskBenchService)
            .build();
        let warm = server.handle(UNARY_ECHO_PATH, Metadata::new(), &framed);
        assert_eq!(warm.grpc_status().code(), Code::Ok);
        b.iter(|| {
            let outcome = server.handle(UNARY_ECHO_PATH, Metadata::new(), black_box(&framed));
            black_box(outcome)
        });
    });

    group.finish();
}

async fn run_unary_global(channel: &Channel, req: &Task<Global>) {
    let resp = channel
        .call_unary::<Task<Global>, Task<Global>>(
            UNARY_CLONE_PATH,
            Request::new(req.clone()),
            Global,
        )
        .await
        .expect("unary global ok");
    black_box(resp.into_body());
}

async fn run_unary_local_client_global(channel: &Channel, req: &Task<Global>) {
    run_unary_global(channel, req).await;
}

async fn run_unary_bump(channel: &Channel, bump: &mut Bump) {
    {
        let req = make_task(&*bump);
        let resp = channel
            .call_unary::<Task<&Bump>, Task<&Bump>>(UNARY_CLONE_PATH, Request::new(req), &*bump)
            .await
            .expect("unary bump ok");
        black_box(resp.into_body());
    }
    bump.reset();
}

async fn run_server_stream_global(channel: &Channel, req: &Task<Global>) {
    let mut stream = channel
        .call_server_streaming::<Task<Global>, Task<Global>>(
            SERVER_STREAM_PATH,
            Request::new(req.clone()),
            Global,
        )
        .await
        .expect("server stream global ok")
        .into_body();
    let mut count = 0_usize;
    while let Some(item) = stream.message().await.expect("stream item ok") {
        black_box(item);
        count += 1;
    }
    assert_eq!(count, STREAM_COUNT);
}

async fn run_server_stream_bump(channel: &Channel, bump: &mut Bump) {
    {
        let req = make_task(&*bump);
        let mut stream = channel
            .call_server_streaming::<Task<&Bump>, Task<&Bump>>(
                SERVER_STREAM_PATH,
                Request::new(req),
                &*bump,
            )
            .await
            .expect("server stream bump ok")
            .into_body();
        let mut count = 0_usize;
        while let Some(item) = stream.message().await.expect("stream item ok") {
            black_box(item);
            count += 1;
        }
        assert_eq!(count, STREAM_COUNT);
    }
    bump.reset();
}

async fn run_bidi_global(channel: &Channel, req: &Task<Global>) {
    let (mut sender, resp_fut) = channel
        .open_bidi::<Task<Global>>(BIDI_PATH, Metadata::new(), Global)
        .await
        .expect("open bidi global ok");
    sender.send(req).await.expect("bidi send 0 ok");
    let mut stream = resp_fut
        .response()
        .await
        .expect("bidi response headers ok")
        .into_body();
    black_box(
        stream
            .message()
            .await
            .expect("bidi reply 0 ok")
            .expect("bidi reply 0 some"),
    );
    for _ in 1..BIDI_COUNT {
        sender.send(req).await.expect("bidi send ok");
        black_box(
            stream
                .message()
                .await
                .expect("bidi reply ok")
                .expect("bidi reply some"),
        );
    }
    sender.close().await.expect("bidi close ok");
    assert!(stream.message().await.expect("bidi end ok").is_none());
}

async fn run_bidi_bump(channel: &Channel, bump: &mut Bump) {
    {
        let (mut sender, resp_fut) = channel
            .open_bidi::<Task<&Bump>>(BIDI_PATH, Metadata::new(), &*bump)
            .await
            .expect("open bidi bump ok");
        {
            let req = make_task(&*bump);
            sender.send(&req).await.expect("bidi send 0 ok");
        }
        let mut stream = resp_fut
            .response()
            .await
            .expect("bidi response headers ok")
            .into_body();
        black_box(
            stream
                .message()
                .await
                .expect("bidi reply 0 ok")
                .expect("bidi reply 0 some"),
        );
        for _ in 1..BIDI_COUNT {
            {
                let req = make_task(&*bump);
                sender.send(&req).await.expect("bidi send ok");
            }
            black_box(
                stream
                    .message()
                    .await
                    .expect("bidi reply ok")
                    .expect("bidi reply some"),
            );
        }
        sender.close().await.expect("bidi close ok");
        assert!(stream.message().await.expect("bidi end ok").is_none());
    }
    bump.reset();
}

fn with_h2_duplex<P, S, F>(server: Server<P, S>, f: F)
where
    P: 'static,
    S: DispatchService<P> + ?Sized + 'static,
    F: FnOnce(&Runtime, &LocalSet, &Channel),
{
    let rt = new_runtime();
    let local = LocalSet::new();
    let (client_io, server_io) = duplex(DUPLEX_BUFFER_BYTES);
    let server_task = local.spawn_local(async move {
        let _ = h2::serve_io(&server, server_io).await;
    });
    let channel = local
        .block_on(&rt, Channel::from_io(client_io))
        .expect("h2 handshake ok");

    f(&rt, &local, &channel);

    drop(channel);
    let _ = local.block_on(&rt, server_task);
}

fn bench_h2_unary(c: &mut Criterion) {
    let framed = framed_task_bytes();
    let req = make_task(Global);
    let mut group = c.benchmark_group("grpc_h2_unary");
    group.throughput(Throughput::Bytes(framed.len() as u64));

    group.bench_function("global", |b| {
        let server = Server::new(TaskBenchService);
        with_h2_duplex(server, |rt, local, channel| {
            local.block_on(rt, run_unary_global(channel, &req));
            b.iter(|| local.block_on(rt, run_unary_global(channel, black_box(&req))));
        });
    });

    group.bench_function("local_arena_pool_client_global", |b| {
        let server = Server::builder()
            .local()
            .request_allocator_provider(new_local_arena_pool())
            .add_service(TaskBenchService)
            .build();
        with_h2_duplex(server, |rt, local, channel| {
            local.block_on(rt, run_unary_local_client_global(channel, &req));
            b.iter(|| local.block_on(rt, run_unary_local_client_global(channel, black_box(&req))));
        });
    });

    group.bench_function("arena_pool_client_global", |b| {
        let server = Server::builder()
            .request_allocator_provider(new_arena_pool())
            .add_service(TaskBenchService)
            .build();
        with_h2_duplex(server, |rt, local, channel| {
            local.block_on(rt, run_unary_global(channel, &req));
            b.iter(|| local.block_on(rt, run_unary_global(channel, black_box(&req))));
        });
    });

    group.bench_function("local_arena_pool_client_bump", |b| {
        let server = Server::builder()
            .local()
            .request_allocator_provider(new_local_arena_pool())
            .add_service(TaskBenchService)
            .build();
        let mut bump = Bump::new();
        with_h2_duplex(server, |rt, local, channel| {
            local.block_on(rt, run_unary_bump(channel, &mut bump));
            b.iter(|| local.block_on(rt, run_unary_bump(channel, &mut bump)));
        });
    });

    group.bench_function("arena_pool_client_bump", |b| {
        let server = Server::builder()
            .request_allocator_provider(new_arena_pool())
            .add_service(TaskBenchService)
            .build();
        let mut bump = Bump::new();
        with_h2_duplex(server, |rt, local, channel| {
            local.block_on(rt, run_unary_bump(channel, &mut bump));
            b.iter(|| local.block_on(rt, run_unary_bump(channel, &mut bump)));
        });
    });

    group.finish();
}

fn bench_h2_server_stream(c: &mut Criterion) {
    let framed = framed_task_bytes();
    let req = make_task(Global);
    let mut group = c.benchmark_group("grpc_h2_server_stream");
    group.throughput(Throughput::Bytes((framed.len() * STREAM_COUNT) as u64));

    group.bench_function("global", |b| {
        let server = Server::new(TaskBenchService);
        with_h2_duplex(server, |rt, local, channel| {
            local.block_on(rt, run_server_stream_global(channel, &req));
            b.iter(|| local.block_on(rt, run_server_stream_global(channel, black_box(&req))));
        });
    });

    group.bench_function("local_arena_pool_client_bump", |b| {
        let server = Server::builder()
            .local()
            .request_allocator_provider(new_local_arena_pool())
            .add_service(TaskBenchService)
            .build();
        let mut bump = Bump::new();
        with_h2_duplex(server, |rt, local, channel| {
            local.block_on(rt, run_server_stream_bump(channel, &mut bump));
            b.iter(|| local.block_on(rt, run_server_stream_bump(channel, &mut bump)));
        });
    });

    group.bench_function("arena_pool_client_bump", |b| {
        let server = Server::builder()
            .request_allocator_provider(new_arena_pool())
            .add_service(TaskBenchService)
            .build();
        let mut bump = Bump::new();
        with_h2_duplex(server, |rt, local, channel| {
            local.block_on(rt, run_server_stream_bump(channel, &mut bump));
            b.iter(|| local.block_on(rt, run_server_stream_bump(channel, &mut bump)));
        });
    });

    group.finish();
}

fn bench_h2_bidi(c: &mut Criterion) {
    let framed = framed_task_bytes();
    let req = make_task(Global);
    let mut group = c.benchmark_group("grpc_h2_bidi");
    group.throughput(Throughput::Bytes((framed.len() * BIDI_COUNT) as u64));

    group.bench_function("global", |b| {
        let server = Server::new(TaskBenchService);
        with_h2_duplex(server, |rt, local, channel| {
            local.block_on(rt, run_bidi_global(channel, &req));
            b.iter(|| local.block_on(rt, run_bidi_global(channel, black_box(&req))));
        });
    });

    group.bench_function("local_arena_pool_client_bump", |b| {
        let server = Server::builder()
            .local()
            .request_allocator_provider(new_local_arena_pool())
            .add_service(TaskBenchService)
            .build();
        let mut bump = Bump::new();
        with_h2_duplex(server, |rt, local, channel| {
            local.block_on(rt, run_bidi_bump(channel, &mut bump));
            b.iter(|| local.block_on(rt, run_bidi_bump(channel, &mut bump)));
        });
    });

    group.bench_function("arena_pool_client_bump", |b| {
        let server = Server::builder()
            .request_allocator_provider(new_arena_pool())
            .add_service(TaskBenchService)
            .build();
        let mut bump = Bump::new();
        with_h2_duplex(server, |rt, local, channel| {
            local.block_on(rt, run_bidi_bump(channel, &mut bump));
            b.iter(|| local.block_on(rt, run_bidi_bump(channel, &mut bump)));
        });
    });

    group.finish();
}

criterion_group!(
    benches,
    bench_codec_framing,
    bench_h2_unary,
    bench_h2_server_stream,
    bench_h2_bidi
);

fn main() {
    assert_codec_and_server_roundtrips();
    benches();
}
