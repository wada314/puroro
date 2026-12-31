//! Integration tests for custom transports calling [`Server::dispatch`] directly.
//!
//! Runs under default features (no `h2`).

use ::allocator_api2::alloc::{Allocator, Global};
use ::bumpalo::Bump;
use ::bytes::Bytes;
use ::core::cell::Cell;
use ::core::future::Future;
use ::puroro::{Message, StringMut as _};
use ::puroro_rpc::codegen::{Service, invoke_unary, invoke_unimplemented};
use ::puroro_rpc::transport::{
    ByteChunkStream, ResponseWriteFuture, ResponseWriter, byte_chunk_channel, decode_frame,
    encode_frame,
};
use ::puroro_rpc::{
    Code, DEFAULT_MAX_DECODING_MESSAGE_SIZE, LocalArenaPool, Metadata, Request, Response, Server,
    Status,
};
use ::puroro_sample_generated::{Point, Task};
use ::std::boxed::Box;
use ::std::cell::RefCell;
use ::std::rc::Rc;
use ::std::vec::Vec;
use ::tokio::runtime::Builder;

const TASK_ECHO_PATH: &str = "/sample.CustomTask/Echo";
const POINT_ECHO_PATH: &str = "/sample.CustomPoint/Echo";
const UNKNOWN_PATH: &str = "/sample.Unknown/Missing";

fn block_on<F: Future>(fut: F) -> F::Output {
    Builder::new_current_thread()
        .build()
        .expect("rt")
        .block_on(fut)
}

#[derive(Debug, Default)]
struct RecordedResponse {
    headers: Option<Metadata>,
    frames: Vec<Bytes>,
    status: Option<Status>,
}

#[derive(Clone)]
struct RecordingWriter {
    inner: Rc<RefCell<RecordedResponse>>,
}

impl RecordingWriter {
    fn new() -> (Self, Rc<RefCell<RecordedResponse>>) {
        let inner = Rc::new(RefCell::new(RecordedResponse::default()));
        (
            Self {
                inner: Rc::clone(&inner),
            },
            inner,
        )
    }
}

impl ResponseWriter for RecordingWriter {
    fn send_headers(&mut self, metadata: &Metadata) -> Result<(), Status> {
        let mut state = self.inner.borrow_mut();
        assert!(state.headers.is_none(), "headers sent twice");
        state.headers = Some(metadata.clone());
        Ok(())
    }

    fn send_framed_bytes(&mut self, framed: Bytes) -> ResponseWriteFuture<'_> {
        self.inner.borrow_mut().frames.push(framed);
        Box::pin(async { Ok(()) })
    }

    fn send_status(&mut self, status: &Status) -> Result<(), Status> {
        let mut state = self.inner.borrow_mut();
        assert!(state.status.is_none(), "status sent twice");
        state.status = Some(status.clone());
        Ok(())
    }
}

struct TaskEchoService;

impl<AReq> Service<AReq> for TaskEchoService
where
    AReq: Allocator + Clone,
{
    fn handles_path(&self, path: &str) -> bool {
        path == TASK_ECHO_PATH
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
        if path != TASK_ECHO_PATH {
            return invoke_unimplemented(path, writer).await;
        }
        invoke_unary::<_, Task<_>, Task<_>, _, _>(
            request_alloc,
            metadata,
            chunks,
            writer,
            |request: Request<Task<AReq>>| async move {
                let req = request.into_body();
                let mut reply = Task::new();
                reply.owner_id_mut().set(req.owner_id().unwrap_or_default());
                reply.title_mut().set(req.title().unwrap_or_default());
                Ok(Response::new(reply))
            },
        )
        .await
    }
}

struct PointEchoService;

impl<AReq> Service<AReq> for PointEchoService
where
    AReq: Allocator + Clone,
{
    fn handles_path(&self, path: &str) -> bool {
        path == POINT_ECHO_PATH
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
        if path != POINT_ECHO_PATH {
            return invoke_unimplemented(path, writer).await;
        }
        invoke_unary::<_, Point<_>, Point<_>, _, _>(
            request_alloc,
            metadata,
            chunks,
            writer,
            |request: Request<Point<AReq>>| async move {
                let req = request.into_body();
                let mut reply = Point::new();
                *reply.x_mut() = req.x() + 1;
                *reply.y_mut() = req.y() + 2;
                Ok(Response::new(reply))
            },
        )
        .await
    }
}

fn frame_message<M: Message>(msg: &M) -> Bytes {
    let payload = Message::encode_to_vec(msg);
    let mut framed = Vec::new();
    encode_frame(&payload, &mut framed);
    Bytes::from(framed)
}

fn make_task(owner: &str, title: &str) -> Task<Global> {
    let mut task = Task::new();
    task.owner_id_mut().set(owner);
    task.title_mut().set(title);
    task
}

fn make_point(x: i32, y: i32) -> Point<Global> {
    let mut point = Point::new();
    *point.x_mut() = x;
    *point.y_mut() = y;
    point
}

fn send_framed(framed: Bytes, limit_override: Option<usize>) -> ByteChunkStream {
    let (tx, chunks) = byte_chunk_channel();
    tx.send_chunk(framed).expect("send chunk");
    tx.close();
    match limit_override {
        Some(limit) => chunks.with_max_decoding_message_size(limit),
        None => chunks,
    }
}

fn take_recorded(shared: Rc<RefCell<RecordedResponse>>) -> RecordedResponse {
    Rc::try_unwrap(shared).expect("single owner").into_inner()
}

#[test]
fn dispatch_routes_multiple_services_and_reuses_local_arena_pool() {
    let init_count = Rc::new(Cell::new(0usize));
    let reset_count = Rc::new(Cell::new(0usize));
    let last_pre_reset_bytes = Rc::new(Cell::new(0usize));

    let init_c = Rc::clone(&init_count);
    let reset_c = Rc::clone(&reset_count);
    let bytes_c = Rc::clone(&last_pre_reset_bytes);

    let pool = LocalArenaPool::new(
        move || {
            init_c.set(init_c.get() + 1);
            Bump::new()
        },
        move |bump: &mut Bump| {
            reset_c.set(reset_c.get() + 1);
            bytes_c.set(bump.allocated_bytes());
            bump.reset();
        },
    );

    let server = Server::builder()
        .local()
        .request_allocator_provider(&pool)
        .add_service(TaskEchoService)
        .add_service(PointEchoService)
        .build();

    assert_eq!(server.service_count(), 2);
    assert_eq!(pool.idle_len(), 0);

    // Call service 1 with a title large enough to spill past SSO and allocate in Bump.
    let long_title = "x".repeat(128);
    let (writer, recorded) = RecordingWriter::new();
    let res = block_on(server.dispatch(
        TASK_ECHO_PATH,
        Metadata::new(),
        send_framed(frame_message(&make_task("alice", &long_title)), None),
        Box::new(writer),
    ));
    assert!(res.is_ok(), "unexpected dispatch error: {res:?}");
    let out = take_recorded(recorded);
    assert_eq!(out.status.expect("status").code(), Code::Ok);
    assert_eq!(out.frames.len(), 1);
    let task =
        Task::<Global>::decode(decode_frame(&out.frames[0]).expect("frame")).expect("decode task");
    assert_eq!(task.owner_id().unwrap_or_default(), "alice");
    assert_eq!(task.title().unwrap_or_default(), long_title);

    let first_chunk_bytes = last_pre_reset_bytes.get();
    assert_eq!(init_count.get(), 1);
    assert_eq!(reset_count.get(), 1);
    assert!(
        first_chunk_bytes > 0,
        "expected Bump allocation during Task decode"
    );
    assert_eq!(pool.idle_len(), 1);

    // Repeating heap-allocating calls reuses the same chunk without growing because
    // `bump.reset()` runs when each per-RPC lease drops.
    let repeated_frame = frame_message(&make_task("alice", &long_title));
    for i in 2..=10 {
        let (writer, recorded) = RecordingWriter::new();
        let res = block_on(server.dispatch(
            TASK_ECHO_PATH,
            Metadata::new(),
            send_framed(repeated_frame.clone(), None),
            Box::new(writer),
        ));
        assert!(res.is_ok(), "call {i} error: {res:?}");
        assert_eq!(
            take_recorded(recorded).status.expect("status").code(),
            Code::Ok
        );
        assert_eq!(init_count.get(), 1, "expected pooled arena reuse");
        assert_eq!(reset_count.get(), i);
        assert_eq!(
            last_pre_reset_bytes.get(),
            first_chunk_bytes,
            "expected bump.reset() to keep chunk bytes bounded on call {i}"
        );
        assert_eq!(pool.idle_len(), 1);
    }

    // Call service 2: reuses the reset arena from the pool.
    let (writer, recorded) = RecordingWriter::new();
    let res = block_on(server.dispatch(
        POINT_ECHO_PATH,
        Metadata::new(),
        send_framed(frame_message(&make_point(10, 20)), None),
        Box::new(writer),
    ));
    assert!(res.is_ok(), "unexpected dispatch error: {res:?}");
    let out = take_recorded(recorded);
    assert_eq!(out.status.expect("status").code(), Code::Ok);
    assert_eq!(out.frames.len(), 1);
    let point =
        Point::<Global>::decode(decode_frame(&out.frames[0]).expect("frame")).expect("decode pt");
    assert_eq!((point.x(), point.y()), (11, 22));

    assert_eq!(init_count.get(), 1, "expected pooled arena reuse");
    assert_eq!(reset_count.get(), 11);
    assert_eq!(pool.idle_len(), 1);

    // Unknown path replies Unimplemented without acquiring a lease.
    let (writer, recorded) = RecordingWriter::new();
    let res = block_on(server.dispatch(
        UNKNOWN_PATH,
        Metadata::new(),
        send_framed(Bytes::new(), None),
        Box::new(writer),
    ));
    assert!(res.is_ok(), "unexpected dispatch error: {res:?}");
    let out = take_recorded(recorded);
    assert_eq!(out.status.expect("status").code(), Code::Unimplemented);
    assert!(out.frames.is_empty());
    assert_eq!(init_count.get(), 1);
    assert_eq!(reset_count.get(), 11);
    assert_eq!(pool.idle_len(), 1);
}

#[test]
fn dispatch_applies_server_limit_and_respects_stream_overrides() {
    let (_tx, unset_stream) = byte_chunk_channel();
    assert_eq!(
        unset_stream.max_decoding_message_size(),
        DEFAULT_MAX_DECODING_MESSAGE_SIZE
    );

    let small_task = make_task("u", "ok");
    let small_frame = frame_message(&small_task);
    let small_payload_len = Message::encode_to_vec(&small_task).len();

    let large_task = make_task("u", &"y".repeat(96));
    let large_frame = frame_message(&large_task);
    let large_payload_len = Message::encode_to_vec(&large_task).len();

    let limit_mid = 48;
    assert!(small_payload_len <= limit_mid);
    assert!(large_payload_len > limit_mid);
    assert!(large_payload_len <= 256);

    // Server default (48) applied automatically when stream has no override.
    let tight_server = Server::builder()
        .max_decoding_message_size(limit_mid)
        .add_service(TaskEchoService)
        .build();

    let (writer, recorded) = RecordingWriter::new();
    let res = block_on(tight_server.dispatch(
        TASK_ECHO_PATH,
        Metadata::new(),
        send_framed(small_frame.clone(), None),
        Box::new(writer),
    ));
    assert!(res.is_ok());
    assert_eq!(
        take_recorded(recorded).status.expect("status").code(),
        Code::Ok
    );

    let (writer, recorded) = RecordingWriter::new();
    let res = block_on(tight_server.dispatch(
        TASK_ECHO_PATH,
        Metadata::new(),
        send_framed(large_frame.clone(), None),
        Box::new(writer),
    ));
    assert_eq!(
        res.expect_err("server limit").code(),
        Code::ResourceExhausted
    );
    let out = take_recorded(recorded);
    assert_eq!(out.status.expect("status").code(), Code::ResourceExhausted);
    assert!(out.frames.is_empty());

    // Looser per-stream override (256) takes precedence over server default (48).
    let (writer, recorded) = RecordingWriter::new();
    let res = block_on(tight_server.dispatch(
        TASK_ECHO_PATH,
        Metadata::new(),
        send_framed(large_frame.clone(), Some(256)),
        Box::new(writer),
    ));
    assert!(res.is_ok());
    let out = take_recorded(recorded);
    assert_eq!(out.status.expect("status").code(), Code::Ok);
    assert_eq!(out.frames.len(), 1);
    let echoed =
        Task::<Global>::decode(decode_frame(&out.frames[0]).expect("frame")).expect("decode task");
    assert_eq!(echoed.title().unwrap_or_default().len(), 96);

    // Tighter per-stream override (48) takes precedence over server default (256).
    let loose_server = Server::builder()
        .max_decoding_message_size(256)
        .add_service(TaskEchoService)
        .build();

    let (writer, recorded) = RecordingWriter::new();
    let res = block_on(loose_server.dispatch(
        TASK_ECHO_PATH,
        Metadata::new(),
        send_framed(large_frame.clone(), None),
        Box::new(writer),
    ));
    assert!(res.is_ok());
    assert_eq!(
        take_recorded(recorded).status.expect("status").code(),
        Code::Ok
    );

    let (writer, recorded) = RecordingWriter::new();
    let res = block_on(loose_server.dispatch(
        TASK_ECHO_PATH,
        Metadata::new(),
        send_framed(large_frame, Some(limit_mid)),
        Box::new(writer),
    ));
    assert_eq!(
        res.expect_err("stream override limit").code(),
        Code::ResourceExhausted
    );
    let out = take_recorded(recorded);
    assert_eq!(out.status.expect("status").code(), Code::ResourceExhausted);
    assert!(out.frames.is_empty());
}
