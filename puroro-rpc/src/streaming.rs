//! Streaming invoke helpers and decoded message streams.
//!
//! Server-streaming and bidi handlers are **async** and return
//! [`Response`]`<Stream>`. Client-streaming handlers are **async** and return
//! one [`Response`] message after reading a request [`Streaming`]. Open-stream
//! transport feeds request bytes through [`ByteChunkStream`] into [`Streaming`];
//! response messages are flushed one gRPC frame at a time via [`ResponseWriter`].
//!
//! Buffered in-memory tests still reach these helpers through
//! [`crate::Server::handle`], which feeds a complete body into
//! [`crate::codegen::Service::call`].

use crate::byte_chunks::ByteChunkStream;
use crate::frame::{
    HEADER_LEN, decode_message_payload, encode_message_frame_with_limit, inspect_frame_header,
};
use crate::grpc_write::ResponseWriter;
use crate::metadata::Metadata;
use crate::request::Request;
use crate::response::Response;
use crate::status::{Code, Status};
use ::allocator_api2::alloc::Allocator;
use ::bytes::{Bytes, BytesMut};
use ::core::fmt;
use ::core::future::{Future, poll_fn};
use ::core::mem;
use ::core::pin::{Pin, pin};
use ::core::task::{Context, Poll};
use ::futures_core::Stream;
use ::futures_util::StreamExt as _;
use ::puroro::Message;

/// Decoded inbound (or outbound-response) gRPC message stream.
///
/// Yields one message per complete length-prefixed frame. Half-close of the
/// HTTP/2 body ends the stream with `None`. A mid-stream transport / decode
/// failure yields `Err(Status)` and ends the stream.
pub struct Streaming<M>
where
    M: Message,
    M::Alloc: Clone,
{
    chunks: ByteChunkStream,
    /// Unscanned tail of the most recently received chunk, kept so each frame's
    /// 5-byte header and size limit are checked before buffering its payload.
    pending: Bytes,
    buf: BytesMut,
    alloc: M::Alloc,
    max_decoding_message_size: usize,
    done: bool,
}

impl<M> fmt::Debug for Streaming<M>
where
    M: Message,
    M::Alloc: Clone,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Streaming")
            .field("pending_len", &self.pending.len())
            .field("buffered_len", &self.buf.len())
            .field("max_decoding_message_size", &self.max_decoding_message_size)
            .field("done", &self.done)
            .finish_non_exhaustive()
    }
}

// No field of `Streaming` is structurally pinned (it never exposes a pinned
// projection of `alloc` or `chunks` outside `Pin::new(&mut self.chunks)` where
// `ByteChunkStream: Unpin`), so `Streaming<M>` is unconditionally `Unpin`.
impl<M> Unpin for Streaming<M>
where
    M: Message,
    M::Alloc: Clone,
{
}

impl<M> Streaming<M>
where
    M: Message,
    M::Alloc: Clone,
{
    /// Build a decoding stream over open-stream body chunks.
    pub fn new(chunks: ByteChunkStream, alloc: M::Alloc) -> Self {
        let max_decoding_message_size = chunks.max_decoding_message_size();
        Self {
            chunks,
            pending: Bytes::new(),
            buf: BytesMut::new(),
            alloc,
            max_decoding_message_size,
            done: false,
        }
    }

    /// Sets the maximum decoded gRPC message payload size (in bytes) for this stream.
    pub fn max_decoding_message_size(mut self, limit: usize) -> Self {
        self.max_decoding_message_size = limit;
        self
    }

    /// Clones the allocator used to decode messages from this stream.
    pub fn alloc(&self) -> M::Alloc {
        self.alloc.clone()
    }

    /// Awaits the next decoded message from this stream.
    ///
    /// Returns `Ok(Some(msg))` for each frame, `Ok(None)` on clean end-of-stream,
    /// or `Err(status)` on a decode or transport failure (after which subsequent
    /// calls return `Ok(None)`). Unlike [`Stream::poll_next`], this does not
    /// require importing `futures::StreamExt` or pinning the stream.
    pub async fn message(&mut self) -> Result<Option<M>, Status> {
        poll_fn(|cx| self.poll_next_inner(cx)).await.transpose()
    }

    /// Checks that no further frame follows on this stream without allocating
    /// or decoding `M`. Still enforces compression and size limits on a
    /// subsequent frame, drains its payload without buffering it into
    /// `self.buf` (O(1) memory; transport-level read timeouts are responsible
    /// for peers that send a valid header and stall), and rejects truncated
    /// trailing bytes with [`Code::Internal`].
    async fn reject_extra_frame(&mut self, call_kind: &str) -> Result<(), Status> {
        match poll_fn(|cx| self.poll_next_header_inner(cx)).await {
            None => Ok(()),
            Some(Err(status)) => Err(status),
            Some(Ok(payload_len)) => {
                self.drain_extra_payload(payload_len).await?;
                Err(Status::new(
                    Code::Unimplemented,
                    format!("{call_kind} call received more than one request message"),
                ))
            }
        }
    }

    fn poll_next_header_inner(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<usize, Status>>> {
        if self.done {
            return Poll::Ready(None);
        }
        loop {
            if !self.buf.is_empty() {
                match self.inspect_header() {
                    Ok(Some(total)) => {
                        let _ = self.buf.split_to(HEADER_LEN);
                        return Poll::Ready(Some(Ok(total - HEADER_LEN)));
                    }
                    Ok(None) if !self.pending.is_empty() => {
                        let need = HEADER_LEN - self.buf.len();
                        self.take_pending_into_buf(need);
                        continue;
                    }
                    Ok(None) => {}
                    Err(status) => {
                        self.done = true;
                        self.pending = Bytes::new();
                        self.buf.clear();
                        return Poll::Ready(Some(Err(status)));
                    }
                }
            } else if !self.pending.is_empty() {
                self.take_pending_into_buf(HEADER_LEN);
                continue;
            }

            match Pin::new(&mut self.chunks).poll_next(cx) {
                Poll::Ready(Some(Ok(chunk))) => {
                    if !chunk.is_empty() {
                        self.pending = chunk;
                    }
                }
                Poll::Ready(Some(Err(status))) => {
                    self.done = true;
                    self.pending = Bytes::new();
                    self.buf.clear();
                    return Poll::Ready(Some(Err(status)));
                }
                Poll::Ready(None) => {
                    self.done = true;
                    if self.buf.is_empty() {
                        return Poll::Ready(None);
                    }
                    self.buf.clear();
                    return Poll::Ready(Some(Err(Status::new(
                        Code::Internal,
                        "truncated gRPC frame at end of stream",
                    ))));
                }
                Poll::Pending => return Poll::Pending,
            }
        }
    }

    async fn drain_extra_payload(&mut self, mut remaining: usize) -> Result<(), Status> {
        if !self.buf.is_empty() {
            let take = remaining.min(self.buf.len());
            let _ = self.buf.split_to(take);
            remaining -= take;
        }
        while remaining > 0 {
            if !self.pending.is_empty() {
                let take = remaining.min(self.pending.len());
                if take >= self.pending.len() {
                    // Drop the chunk owner immediately to release h2 flow-control capacity.
                    self.pending = Bytes::new();
                } else {
                    let _ = self.pending.split_to(take);
                }
                remaining -= take;
                continue;
            }
            match poll_fn(|cx| Pin::new(&mut self.chunks).poll_next(cx)).await {
                Some(Ok(chunk)) => {
                    if !chunk.is_empty() {
                        self.pending = chunk;
                    }
                }
                Some(Err(status)) => {
                    self.done = true;
                    self.pending = Bytes::new();
                    self.buf.clear();
                    return Err(status);
                }
                None => {
                    self.done = true;
                    self.pending = Bytes::new();
                    self.buf.clear();
                    return Err(Status::new(
                        Code::Internal,
                        "truncated gRPC frame at end of stream",
                    ));
                }
            }
        }
        self.done = true;
        self.pending = Bytes::new();
        self.buf.clear();
        Ok(())
    }

    fn take_pending_into_buf(&mut self, max: usize) {
        if max >= self.pending.len() {
            // Drop the chunk owner immediately (releasing h2 flow-control capacity)
            // rather than keeping a zero-length slice pinned to its backing allocation.
            let chunk = mem::take(&mut self.pending);
            self.buf.extend_from_slice(&chunk);
        } else {
            self.buf.extend_from_slice(&self.pending.split_to(max));
        }
    }

    fn poll_next_inner(&mut self, cx: &mut Context<'_>) -> Poll<Option<Result<M, Status>>> {
        match self.poll_next_frame_inner(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Ready(Some(Err(status))) => Poll::Ready(Some(Err(status))),
            Poll::Ready(Some(Ok(frame))) => match self.decode_frame_payload(&frame[HEADER_LEN..]) {
                Ok(msg) => Poll::Ready(Some(Ok(msg))),
                Err(status) => {
                    self.done = true;
                    self.pending = Bytes::new();
                    Poll::Ready(Some(Err(status)))
                }
            },
        }
    }

    fn poll_next_frame_inner(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<BytesMut, Status>>> {
        if self.done {
            return Poll::Ready(None);
        }
        loop {
            if !self.buf.is_empty() {
                match self.inspect_header() {
                    Ok(Some(total)) if self.buf.len() >= total => {
                        return Poll::Ready(Some(Ok(self.buf.split_to(total))));
                    }
                    Ok(Some(total)) if !self.pending.is_empty() => {
                        let need = total - self.buf.len();
                        self.take_pending_into_buf(need);
                        continue;
                    }
                    Ok(None) if !self.pending.is_empty() => {
                        let need = HEADER_LEN - self.buf.len();
                        self.take_pending_into_buf(need);
                        continue;
                    }
                    Ok(_) => {}
                    Err(status) => {
                        self.done = true;
                        self.pending = Bytes::new();
                        return Poll::Ready(Some(Err(status)));
                    }
                }
            } else if !self.pending.is_empty() {
                self.take_pending_into_buf(HEADER_LEN);
                continue;
            }

            match Pin::new(&mut self.chunks).poll_next(cx) {
                Poll::Ready(Some(Ok(chunk))) => {
                    if !chunk.is_empty() {
                        self.pending = chunk;
                    }
                }
                Poll::Ready(Some(Err(status))) => {
                    self.done = true;
                    self.pending = Bytes::new();
                    return Poll::Ready(Some(Err(status)));
                }
                Poll::Ready(None) => {
                    self.done = true;
                    if self.buf.is_empty() {
                        return Poll::Ready(None);
                    }
                    return Poll::Ready(Some(Err(Status::new(
                        Code::Internal,
                        "truncated gRPC frame at end of stream",
                    ))));
                }
                Poll::Pending => return Poll::Pending,
            }
        }
    }

    /// Validates the partially or fully buffered 5-byte frame header and
    /// returns `Ok(Some(HEADER_LEN + len))` once all 5 bytes are present.
    fn inspect_header(&self) -> Result<Option<usize>, Status> {
        inspect_frame_header(&self.buf, self.max_decoding_message_size)
    }

    fn decode_frame_payload(&self, payload: &[u8]) -> Result<M, Status> {
        decode_message_payload(payload, self.alloc.clone())
    }
}

impl<M> Stream for Streaming<M>
where
    M: Message,
    M::Alloc: Clone,
{
    type Item = Result<M, Status>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.get_mut().poll_next_inner(cx)
    }
}

/// Reads exactly one request message from `chunks`, rejecting empty streams
/// (`Code::Internal`) and extra frames (`Code::Unimplemented`).
async fn read_single_request<AReq, Req>(
    request_alloc: AReq,
    chunks: ByteChunkStream,
    call_kind: &str,
) -> Result<Req, Status>
where
    AReq: Allocator + Clone,
    Req: Message<Alloc = AReq>,
{
    let mut streaming = Streaming::<Req>::new(chunks, request_alloc);
    let request_msg = match streaming.message().await? {
        Some(msg) => msg,
        None => return Err(Status::new(Code::Internal, "missing request message")),
    };
    streaming.reject_extra_frame(call_kind).await?;
    Ok(request_msg)
}

async fn write_single_response<Resp, W>(
    response: Response<Resp>,
    writer: &mut W,
) -> Result<(), Status>
where
    Resp: Message,
    Resp::Alloc: Clone,
    W: ResponseWriter,
{
    let (response_metadata, message) = response.into_parts();
    let framed = match encode_message_frame_with_limit(&message, writer.max_encoding_message_size())
    {
        Ok(framed) => framed,
        Err(status) => {
            let _ = writer.send_status(&status);
            return Err(status);
        }
    };
    writer.send_headers(&response_metadata)?;
    writer.send_framed_bytes(framed).await?;
    writer.send_status(&Status::ok())?;
    Ok(())
}

async fn write_response_stream<Resp, S, W>(
    response: Response<S>,
    writer: &mut W,
) -> Result<(), Status>
where
    Resp: Message,
    Resp::Alloc: Clone,
    S: Stream<Item = Result<Resp, Status>>,
    W: ResponseWriter,
{
    let (response_metadata, body) = response.into_parts();
    writer.send_headers(&response_metadata)?;
    let mut stream = pin!(body);
    while let Some(item) = stream.next().await {
        match item {
            Ok(message) => {
                let framed = match encode_message_frame_with_limit(
                    &message,
                    writer.max_encoding_message_size(),
                ) {
                    Ok(framed) => framed,
                    Err(status) => {
                        let _ = writer.send_status(&status);
                        return Err(status);
                    }
                };
                writer.send_framed_bytes(framed).await?;
            }
            // Application-level stream errors terminate the RPC cleanly with
            // status trailers rather than surfacing as a transport/driver error.
            Err(status) => {
                writer.send_status(&status)?;
                return Ok(());
            }
        }
    }
    writer.send_status(&Status::ok())?;
    Ok(())
}

/// Open-stream unary: read exactly one request message through [`Streaming`],
/// run the handler, and write response headers, single framed body, and status
/// directly through [`ResponseWriter`].
pub(crate) async fn drive_unary<AReq, Req, Resp, Fut, H, W>(
    request_alloc: AReq,
    metadata: Metadata,
    chunks: ByteChunkStream,
    mut writer: W,
    handler: H,
) -> Result<(), Status>
where
    AReq: Allocator + Clone,
    Req: Message<Alloc = AReq>,
    Resp: Message,
    Resp::Alloc: Clone,
    Fut: Future<Output = Result<Response<Resp>, Status>>,
    H: FnOnce(Request<Req>) -> Fut,
    W: ResponseWriter,
{
    let request_msg = match read_single_request(request_alloc, chunks, "unary").await {
        Ok(msg) => msg,
        Err(status) => {
            let _ = writer.send_status(&status);
            return Err(status);
        }
    };

    let request = Request::from_parts(metadata, request_msg);
    let response = match handler(request).await {
        Ok(response) => response,
        Err(status) => {
            let _ = writer.send_status(&status);
            return Err(status);
        }
    };

    write_single_response(response, &mut writer).await
}

/// Open-stream server-streaming: one request message, then flush each response
/// frame as it is produced.
pub(crate) async fn drive_server_streaming<AReq, Req, Resp, S, Fut, H, W>(
    request_alloc: AReq,
    metadata: Metadata,
    chunks: ByteChunkStream,
    mut writer: W,
    handler: H,
) -> Result<(), Status>
where
    AReq: Allocator + Clone,
    Req: Message<Alloc = AReq>,
    Resp: Message,
    Resp::Alloc: Clone,
    S: Stream<Item = Result<Resp, Status>>,
    Fut: Future<Output = Result<Response<S>, Status>>,
    H: FnOnce(Request<Req>) -> Fut,
    W: ResponseWriter,
{
    let request_msg = match read_single_request(request_alloc, chunks, "server-streaming").await {
        Ok(msg) => msg,
        Err(status) => {
            let _ = writer.send_status(&status);
            return Err(status);
        }
    };

    let request = Request::from_parts(metadata, request_msg);
    let response = match handler(request).await {
        Ok(response) => response,
        Err(status) => {
            let _ = writer.send_status(&status);
            return Err(status);
        }
    };

    write_response_stream(response, &mut writer).await
}

/// Open-stream client-streaming: request [`Streaming`] in, one response message
/// out. The handler owns the request stream (including an empty stream). This
/// layer writes a single data frame after the handler returns.
pub(crate) async fn drive_client_streaming<AReq, Req, Resp, Fut, H, W>(
    request_alloc: AReq,
    metadata: Metadata,
    chunks: ByteChunkStream,
    mut writer: W,
    handler: H,
) -> Result<(), Status>
where
    AReq: Allocator + Clone,
    Req: Message<Alloc = AReq>,
    Resp: Message,
    Resp::Alloc: Clone,
    Fut: Future<Output = Result<Response<Resp>, Status>>,
    H: FnOnce(Request<Streaming<Req>>) -> Fut,
    W: ResponseWriter,
{
    let request_stream = Streaming::<Req>::new(chunks, request_alloc);
    let request = Request::from_parts(metadata, request_stream);
    let response = match handler(request).await {
        Ok(response) => response,
        Err(status) => {
            let _ = writer.send_status(&status);
            return Err(status);
        }
    };

    write_single_response(response, &mut writer).await
}

/// Open-stream bidi: request [`Streaming`] + response message stream, flushed
/// incrementally. Either half may finish independently.
pub(crate) async fn drive_bidi<AReq, Req, Resp, S, Fut, H, W>(
    request_alloc: AReq,
    metadata: Metadata,
    chunks: ByteChunkStream,
    mut writer: W,
    handler: H,
) -> Result<(), Status>
where
    AReq: Allocator + Clone,
    Req: Message<Alloc = AReq>,
    Resp: Message,
    Resp::Alloc: Clone,
    S: Stream<Item = Result<Resp, Status>>,
    Fut: Future<Output = Result<Response<S>, Status>>,
    H: FnOnce(Request<Streaming<Req>>) -> Fut,
    W: ResponseWriter,
{
    let request_stream = Streaming::<Req>::new(chunks, request_alloc);
    let request = Request::from_parts(metadata, request_stream);
    let response = match handler(request).await {
        Ok(response) => response,
        Err(status) => {
            let _ = writer.send_status(&status);
            return Err(status);
        }
    };

    write_response_stream(response, &mut writer).await
}

#[cfg(test)]
mod tests {
    use super::{
        Streaming, drive_bidi, drive_client_streaming, drive_server_streaming, drive_unary,
    };
    use crate::block_on::block_on;
    use crate::byte_chunks::{ByteChunkStream, byte_chunk_channel};
    use crate::frame::{HEADER_LEN, decode_frame, encode_frame};
    use crate::grpc_write::{self, ResponseWriteFuture, ResponseWriter};
    use crate::metadata::Metadata;
    use crate::response::Response;
    use crate::status::{Code, Status};
    use crate::transport::{CallOutcome, OutcomeWriter};
    use ::allocator_api2::alloc::Global;
    use ::bytes::Bytes;
    use ::core::cell::Cell;
    use ::futures_util::stream;
    use ::puroro::{Message, StringMut};
    use ::puroro_sample_generated::{Point, Task};
    use ::std::cell::RefCell;
    use ::std::rc::Rc;
    use ::std::vec;
    use ::std::vec::Vec;

    #[derive(Debug)]
    struct TestState {
        writer: OutcomeWriter,
        headers_called: bool,
    }

    struct TestWriter(Rc<RefCell<TestState>>);

    impl TestWriter {
        fn new() -> (Self, Rc<RefCell<TestState>>) {
            let inner = Rc::new(RefCell::new(TestState {
                writer: OutcomeWriter::new(),
                headers_called: false,
            }));
            (Self(Rc::clone(&inner)), inner)
        }
    }

    impl ResponseWriter for TestWriter {
        fn send_headers(&mut self, metadata: &Metadata) -> Result<(), Status> {
            let mut state = self.0.borrow_mut();
            state.headers_called = true;
            state.writer.send_headers(metadata)
        }

        fn send_framed_bytes(&mut self, framed: Bytes) -> ResponseWriteFuture<'_> {
            grpc_write::ready(self.0.borrow_mut().writer.push_framed(framed))
        }

        fn send_status(&mut self, status: &Status) -> Result<(), Status> {
            self.0.borrow_mut().writer.send_status(status)
        }
    }

    fn take_state(shared: Rc<RefCell<TestState>>) -> (CallOutcome, bool) {
        let state = Rc::try_unwrap(shared).expect("single owner").into_inner();
        (state.writer.into_outcome(), state.headers_called)
    }

    fn take_outcome(shared: Rc<RefCell<TestState>>) -> CallOutcome {
        take_state(shared).0
    }

    fn assert_unpin<T: Unpin>() {}

    #[test]
    fn streams_are_unpin_even_for_non_unpin_messages() {
        // Proves `Streaming<M>: Unpin` with no `Unpin` bound on `M` or `M::Alloc`.
        fn check_streaming<M: Message>()
        where
            M::Alloc: Clone,
        {
            assert_unpin::<Streaming<M>>();
        }
        check_streaming::<Task<Global>>();
    }

    fn chunks_from(bytes: &[u8]) -> ByteChunkStream {
        let (tx, chunks) = byte_chunk_channel();
        if !bytes.is_empty() {
            tx.send_chunk(Bytes::copy_from_slice(bytes)).expect("send");
        }
        tx.close();
        chunks
    }

    fn frame_msg<M: Message>(msg: &M) -> Vec<u8> {
        let payload = Message::encode_to_vec(msg);
        let mut framed = Vec::new();
        encode_frame(&payload, &mut framed);
        framed
    }

    #[test]
    fn streaming_decode_validates_may_have_required() {
        // `Task` has `MAY_HAVE_REQUIRED = true` (`owner_id` is required).
        let mut missing = Task::new();
        missing.title_mut().set("no owner");
        let mut stream = Streaming::<Task<Global>>::new(chunks_from(&frame_msg(&missing)), Global);
        let err = block_on(stream.message()).expect_err("missing owner_id should fail");
        assert_eq!(err.code(), Code::Internal);
        assert!(err.message().contains("required field"));
        assert!(block_on(stream.message()).expect("after error").is_none());

        let mut valid = Task::new();
        valid.owner_id_mut().set("alice");
        valid.title_mut().set("with owner");
        let mut stream = Streaming::<Task<Global>>::new(chunks_from(&frame_msg(&valid)), Global);
        let decoded = block_on(stream.message())
            .expect("status ok")
            .expect("one task");
        assert_eq!(decoded.owner_id().unwrap_or_default(), "alice");
        assert_eq!(decoded.title().unwrap_or_default(), "with owner");
        assert!(block_on(stream.message()).expect("eof").is_none());
    }

    #[test]
    fn streaming_checks_header_before_buffering_payload_and_handles_split_chunks() {
        // Oversized single chunk is rejected before copying payload into `buf`.
        let mut huge = Vec::with_capacity(64);
        huge.push(0_u8);
        huge.extend_from_slice(&1024_u32.to_be_bytes());
        huge.extend_from_slice(&[0xaa; 59]);
        let mut stream = Streaming::<Point<Global>>::new(chunks_from(&huge), Global)
            .max_decoding_message_size(64);
        let err = block_on(stream.message()).expect_err("oversized should fail");
        assert_eq!(err.code(), Code::ResourceExhausted);
        assert_eq!(stream.buf.len(), 5);
        assert!(stream.pending.is_empty());

        // Compressed single chunk is rejected before copying payload into `buf`.
        let mut compressed = vec![1_u8, 0, 0, 0, 20];
        compressed.extend_from_slice(&[0xbb; 20]);
        let mut stream = Streaming::<Point<Global>>::new(chunks_from(&compressed), Global);
        let err = block_on(stream.message()).expect_err("compressed should fail");
        assert_eq!(err.code(), Code::Internal);
        assert_eq!(stream.buf.len(), 5);
        assert!(stream.pending.is_empty());

        // Split 5-byte header + empty chunks + valid frame followed by compressed frame
        // in one chunk: frame 1 decodes, frame 2 fails without copying frame 2 payload.
        let mut p = Point::new();
        *p.x_mut() = 9;
        let frame1 = frame_msg(&p);
        let (tx, chunks) = byte_chunk_channel();
        tx.send_chunk(Bytes::new()).expect("empty chunk");
        tx.send_chunk(Bytes::copy_from_slice(&frame1[..2]))
            .expect("header part 1");
        let mut tail = frame1[2..].to_vec();
        tail.extend_from_slice(&[1_u8, 0, 0, 0, 10]);
        tail.extend_from_slice(&[0xcc; 10]);
        tx.send_chunk(Bytes::from(tail)).expect("tail + frame 2");
        tx.close();

        let mut stream = Streaming::<Point<Global>>::new(chunks, Global);
        let got = block_on(stream.message())
            .expect("status ok")
            .expect("frame 1");
        assert_eq!(got.x(), 9);
        let err = block_on(stream.message()).expect_err("frame 2 compressed");
        assert_eq!(err.code(), Code::Internal);
        assert_eq!(stream.buf.len(), 5);
        assert!(stream.pending.is_empty());
    }

    #[test]
    fn unary_rejects_early_without_half_close_and_skips_extra_frame_decode() {
        // Missing required field fails before the sender is closed, without calling
        // the handler or `send_headers`.
        let mut missing = Task::new();
        missing.title_mut().set("no owner");
        let (tx, chunks) = byte_chunk_channel();
        tx.send_chunk(Bytes::from(frame_msg(&missing)))
            .expect("send bad frame");
        let handler_called = Cell::new(false);
        let (writer, state) = TestWriter::new();
        let err = block_on(drive_unary::<_, Task<_>, Task<_>, _, _, _>(
            Global,
            Metadata::new(),
            chunks,
            writer,
            |req| {
                handler_called.set(true);
                async move { Ok(Response::new(req.into_body())) }
            },
        ))
        .expect_err("missing required should fail before half-close");
        drop(tx);
        assert_eq!(err.code(), Code::Internal);
        assert!(!handler_called.get());
        let (outcome, headers_called) = take_state(state);
        assert!(!headers_called);
        assert_eq!(outcome.grpc_status_code(), Code::Internal);

        // Second frame with invalid protobuf bytes is rejected as `Unimplemented`
        // without decoding it.
        let mut body = frame_msg(&Point::new());
        body.extend_from_slice(&[0_u8, 0, 0, 0, 2, 0xff, 0xff]);
        let handler_called = Cell::new(false);
        let (writer, state) = TestWriter::new();
        let err = block_on(drive_unary::<_, Point<_>, Point<_>, _, _, _>(
            Global,
            Metadata::new(),
            chunks_from(&body),
            writer,
            |req| {
                handler_called.set(true);
                async move { Ok(Response::new(req.into_body())) }
            },
        ))
        .expect_err("invalid 2nd frame should fail as Unimplemented");
        assert_eq!(err.code(), Code::Unimplemented);
        assert!(!handler_called.get());
        let (outcome, headers_called) = take_state(state);
        assert!(!headers_called);
        assert_eq!(outcome.grpc_status_code(), Code::Unimplemented);
    }

    #[test]
    fn unary_and_server_streaming_share_cardinality_and_validation_errors() {
        let one = frame_msg(&Point::new());
        let mut two = one.clone();
        two.extend_from_slice(&one);
        let mut truncated = one.clone();
        truncated.extend_from_slice(&[0_u8, 0, 0, 0, 5]);

        let cases = [
            ("empty", Vec::new(), Code::Internal),
            ("two frames", two, Code::Unimplemented),
            ("truncated trailing frame", truncated, Code::Internal),
        ];

        for (label, body, expected_code) in cases {
            let (unary_writer, unary_state) = TestWriter::new();
            let err = block_on(drive_unary::<_, Point<_>, Point<_>, _, _, _>(
                Global,
                Metadata::new(),
                chunks_from(&body),
                unary_writer,
                |req| async move { Ok(Response::new(req.into_body())) },
            ))
            .expect_err(label);
            assert_eq!(err.code(), expected_code, "unary {label}");
            let (outcome, headers_called) = take_state(unary_state);
            assert!(!headers_called, "unary headers_called {label}");
            assert_eq!(
                outcome.grpc_status_code(),
                expected_code,
                "unary writer {label}"
            );

            let (ss_writer, ss_state) = TestWriter::new();
            let err = block_on(drive_server_streaming::<_, Point<_>, Point<_>, _, _, _, _>(
                Global,
                Metadata::new(),
                chunks_from(&body),
                ss_writer,
                |req| async move { Ok(Response::new(stream::iter(vec![Ok(req.into_body())]))) },
            ))
            .expect_err(label);
            assert_eq!(err.code(), expected_code, "server-streaming {label}");
            let (outcome, headers_called) = take_state(ss_state);
            assert!(!headers_called, "server-streaming headers_called {label}");
            assert_eq!(
                outcome.grpc_status_code(),
                expected_code,
                "server-streaming writer {label}"
            );
        }

        let mut missing_task = Task::new();
        missing_task.title_mut().set("incomplete");
        let missing_body = frame_msg(&missing_task);

        let (unary_writer, unary_state) = TestWriter::new();
        let err = block_on(drive_unary::<_, Task<_>, Task<_>, _, _, _>(
            Global,
            Metadata::new(),
            chunks_from(&missing_body),
            unary_writer,
            |req| async move { Ok(Response::new(req.into_body())) },
        ))
        .expect_err("unary missing required");
        assert_eq!(err.code(), Code::Internal);
        assert_eq!(take_outcome(unary_state).grpc_status_code(), Code::Internal);

        let (ss_writer, ss_state) = TestWriter::new();
        let err = block_on(drive_server_streaming::<_, Task<_>, Task<_>, _, _, _, _>(
            Global,
            Metadata::new(),
            chunks_from(&missing_body),
            ss_writer,
            |req| async move { Ok(Response::new(stream::iter(vec![Ok(req.into_body())]))) },
        ))
        .expect_err("server-streaming missing required");
        assert_eq!(err.code(), Code::Internal);
        assert_eq!(take_outcome(ss_state).grpc_status_code(), Code::Internal);

        let (cs_writer, cs_state) = TestWriter::new();
        let err = block_on(drive_client_streaming::<_, Task<_>, Task<_>, _, _, _>(
            Global,
            Metadata::new(),
            chunks_from(&missing_body),
            cs_writer,
            |req| async move {
                let mut inbound = req.into_body();
                let task = inbound.message().await?.expect("one");
                Ok(Response::new(task))
            },
        ))
        .expect_err("client-streaming missing required");
        assert_eq!(err.code(), Code::Internal);
        assert_eq!(take_outcome(cs_state).grpc_status_code(), Code::Internal);

        let (bidi_writer, bidi_state) = TestWriter::new();
        let err = block_on(drive_bidi::<_, Task<_>, Task<_>, _, _, _, _>(
            Global,
            Metadata::new(),
            chunks_from(&missing_body),
            bidi_writer,
            |req| async move {
                let mut inbound = req.into_body();
                let task = inbound.message().await?.expect("one");
                Ok(Response::new(stream::iter(vec![Ok(task)])))
            },
        ))
        .expect_err("bidi missing required");
        assert_eq!(err.code(), Code::Internal);
        assert_eq!(take_outcome(bidi_state).grpc_status_code(), Code::Internal);
    }

    #[test]
    fn drive_unary_writes_metadata_frame_and_preserves_error_message() {
        // Empty valid message still emits a 5-byte gRPC frame.
        let (empty_writer, empty_state) = TestWriter::new();
        block_on(drive_unary::<_, Point<_>, Point<_>, _, _, _>(
            Global,
            Metadata::new(),
            chunks_from(&frame_msg(&Point::new())),
            empty_writer,
            |request| async move { Ok(Response::new(request.into_body())) },
        ))
        .expect("empty message ok");
        let outcome = take_outcome(empty_state);
        assert_eq!(outcome.grpc_status_code(), Code::Ok);
        assert_eq!(&outcome.body[..], &[0_u8, 0, 0, 0, 0]);

        let mut req = Point::new();
        *req.x_mut() = 7;
        *req.y_mut() = 8;

        let (writer, state) = TestWriter::new();
        block_on(drive_unary::<_, Point<_>, Point<_>, _, _, _>(
            Global,
            Metadata::new(),
            chunks_from(&frame_msg(&req)),
            writer,
            |request| async move {
                let mut reply = request.into_body();
                *reply.x_mut() += 1;
                let mut resp = Response::new(reply);
                resp.metadata_mut()
                    .insert_str("x-unary-header", "present")
                    .expect("metadata");
                Ok(resp)
            },
        ))
        .expect("unary ok");

        let outcome = take_outcome(state);
        assert_eq!(outcome.grpc_status_code(), Code::Ok);
        assert_eq!(
            outcome
                .headers
                .get("x-unary-header")
                .and_then(|v| v.to_str().ok()),
            Some("present")
        );
        let decoded = Point::<Global>::decode(decode_frame(&outcome.body).expect("frame"))
            .expect("decode point");
        assert_eq!((decoded.x(), decoded.y()), (8, 8));

        let err_msg = "100% 失敗\n詳細\t%ZZ";
        let (err_writer, err_state) = TestWriter::new();
        let err = block_on(drive_unary::<_, Point<_>, Point<Global>, _, _, _>(
            Global,
            Metadata::new(),
            chunks_from(&frame_msg(&req)),
            err_writer,
            |_request| async move { Err(Status::new(Code::InvalidArgument, err_msg)) },
        ))
        .expect_err("unary error");
        assert_eq!(err.code(), Code::InvalidArgument);
        assert_eq!(err.message(), err_msg);
        let outcome = take_outcome(err_state);
        assert_eq!(outcome.grpc_status().code(), Code::InvalidArgument);
        assert_eq!(outcome.grpc_status().message(), err_msg);
    }

    #[test]
    fn pending_chunk_owner_dropped_on_drain_and_error() {
        use ::core::sync::atomic::{AtomicBool, Ordering};
        use ::std::sync::Arc;

        struct DropTracked {
            data: Vec<u8>,
            dropped: Arc<AtomicBool>,
        }
        impl AsRef<[u8]> for DropTracked {
            fn as_ref(&self) -> &[u8] {
                &self.data
            }
        }
        impl Drop for DropTracked {
            fn drop(&mut self) {
                self.dropped.store(true, Ordering::SeqCst);
            }
        }

        let tracked = |data: Vec<u8>| {
            let dropped = Arc::new(AtomicBool::new(false));
            let bytes = Bytes::from_owner(DropTracked {
                data,
                dropped: Arc::clone(&dropped),
            });
            (bytes, dropped)
        };

        // 1. Drained chunk owner is released immediately while `Streaming` stays alive.
        let mut p = Point::new();
        *p.x_mut() = 3;
        let (chunk, dropped) = tracked(frame_msg(&p));
        let (tx, chunks) = byte_chunk_channel();
        tx.send_chunk(chunk).expect("send");
        let mut stream = Streaming::<Point<Global>>::new(chunks, Global);
        let msg = block_on(stream.message()).expect("ok").expect("one msg");
        assert_eq!(msg.x(), 3);
        assert!(
            dropped.load(Ordering::SeqCst),
            "drained chunk owner must be dropped immediately"
        );
        drop(tx);
        drop(stream);

        // 2. Compressed header error releases owner immediately while `Streaming` stays alive.
        let (bad_chunk, bad_dropped) = tracked(vec![1_u8, 0, 0, 0, 20, 0, 0]);
        let (tx, chunks) = byte_chunk_channel();
        tx.send_chunk(bad_chunk).expect("send");
        let mut stream = Streaming::<Point<Global>>::new(chunks, Global);
        assert_eq!(
            block_on(stream.message()).expect_err("compressed").code(),
            Code::Internal
        );
        assert!(
            bad_dropped.load(Ordering::SeqCst),
            "errored header chunk owner must be dropped immediately"
        );
        drop(tx);
        drop(stream);

        // 3. Invalid payload decode error (with trailing bytes still in `pending`) releases
        // owner immediately while `Streaming` stays alive.
        let mut invalid_with_tail = vec![0_u8, 0, 0, 0, 2, 0xff, 0xff];
        invalid_with_tail.extend_from_slice(&frame_msg(&Point::new()));
        let (inv_chunk, inv_dropped) = tracked(invalid_with_tail);
        let (tx, chunks) = byte_chunk_channel();
        tx.send_chunk(inv_chunk).expect("send");
        let mut stream = Streaming::<Point<Global>>::new(chunks, Global);
        assert_eq!(
            block_on(stream.message())
                .expect_err("invalid payload")
                .code(),
            Code::Internal
        );
        assert!(
            inv_dropped.load(Ordering::SeqCst),
            "invalid payload chunk owner must be dropped immediately"
        );
        drop(tx);
        drop(stream);
    }

    #[test]
    fn reject_extra_frame_drains_large_payload_without_buffering() {
        const EXTRA_PAYLOAD_LEN: usize = 64 * 1024;
        let frame1 = frame_msg(&Point::new());
        let (tx, chunks) = byte_chunk_channel();
        tx.send_chunk(Bytes::from(frame1)).expect("frame 1");

        let mut header2 = Vec::with_capacity(HEADER_LEN + 16);
        header2.push(0_u8);
        header2.extend_from_slice(&(EXTRA_PAYLOAD_LEN as u32).to_be_bytes());
        header2.extend_from_slice(&[0xaa; 16]);
        tx.send_chunk(Bytes::from(header2))
            .expect("frame 2 header + head");

        let mut remaining = EXTRA_PAYLOAD_LEN - 16;
        while remaining > 0 {
            let chunk_len = remaining.min(4096);
            tx.send_chunk(Bytes::from(vec![0xbb; chunk_len]))
                .expect("frame 2 chunk");
            remaining -= chunk_len;
        }
        tx.close();

        let mut stream = Streaming::<Point<Global>>::new(chunks, Global);
        let first = block_on(stream.message())
            .expect("status ok")
            .expect("first");
        assert_eq!(first.x(), 0);
        let buf_len_after_first = stream.buf.len();
        let buf_cap_after_first = stream.buf.capacity();

        let err = block_on(stream.reject_extra_frame("unary"))
            .expect_err("second frame should return Unimplemented");
        assert_eq!(err.code(), Code::Unimplemented);
        assert_eq!(buf_len_after_first, 0);
        assert!(
            stream.buf.len() <= HEADER_LEN,
            "buf retained extra payload: len={}",
            stream.buf.len()
        );
        assert_eq!(
            stream.buf.capacity(),
            buf_cap_after_first,
            "reject_extra_frame grew buf capacity to buffer extra payload"
        );
        assert!(stream.pending.is_empty());
        assert!(stream.done);
        assert!(block_on(stream.message()).expect("after error").is_none());
    }

    #[test]
    fn reject_extra_frame_edge_cases() {
        // 1. Split 2nd frame header followed by valid zero-length payload.
        let (tx, chunks) = byte_chunk_channel();
        tx.send_chunk(Bytes::from(frame_msg(&Point::new())))
            .expect("frame 1");
        tx.send_chunk(Bytes::from_static(&[0_u8, 0]))
            .expect("header 2 part 1");
        tx.send_chunk(Bytes::from_static(&[0_u8, 0, 0]))
            .expect("header 2 part 2");
        tx.close();
        let mut stream = Streaming::<Point<Global>>::new(chunks, Global);
        assert!(block_on(stream.message()).unwrap().is_some());
        let err = block_on(stream.reject_extra_frame("unary")).expect_err("zero-len 2nd frame");
        assert_eq!(err.code(), Code::Unimplemented);
        assert!(stream.done && stream.buf.is_empty() && stream.pending.is_empty());

        // 2. Compressed 2nd frame header clears buf and fails with Internal.
        let (tx, chunks) = byte_chunk_channel();
        tx.send_chunk(Bytes::from(frame_msg(&Point::new())))
            .expect("frame 1");
        tx.send_chunk(Bytes::from_static(&[1_u8, 0, 0, 0, 4, 0, 0, 0, 0]))
            .expect("compressed 2nd frame");
        tx.close();
        let mut stream = Streaming::<Point<Global>>::new(chunks, Global);
        assert!(block_on(stream.message()).unwrap().is_some());
        let err = block_on(stream.reject_extra_frame("unary")).expect_err("compressed 2nd frame");
        assert_eq!(err.code(), Code::Internal);
        assert!(stream.done && stream.buf.is_empty() && stream.pending.is_empty());

        // 3. Oversized 2nd frame header clears buf and fails with ResourceExhausted.
        let (tx, chunks) = byte_chunk_channel();
        tx.send_chunk(Bytes::from(frame_msg(&Point::new())))
            .expect("frame 1");
        let mut huge = vec![0_u8];
        huge.extend_from_slice(&128_u32.to_be_bytes());
        tx.send_chunk(Bytes::from(huge))
            .expect("oversized 2nd header");
        tx.close();
        let mut stream =
            Streaming::<Point<Global>>::new(chunks, Global).max_decoding_message_size(64);
        assert!(block_on(stream.message()).unwrap().is_some());
        let err = block_on(stream.reject_extra_frame("unary")).expect_err("oversized 2nd frame");
        assert_eq!(err.code(), Code::ResourceExhausted);
        assert!(stream.done && stream.buf.is_empty() && stream.pending.is_empty());

        // 4. Multi-chunk truncated 2nd frame returns Internal without buffering payload.
        let (tx, chunks) = byte_chunk_channel();
        tx.send_chunk(Bytes::from(frame_msg(&Point::new())))
            .expect("frame 1");
        let mut hdr = vec![0_u8];
        hdr.extend_from_slice(&100_u32.to_be_bytes());
        tx.send_chunk(Bytes::from(hdr)).expect("hdr");
        tx.send_chunk(Bytes::from(vec![0xaa; 20])).expect("partial");
        tx.close();
        let mut stream = Streaming::<Point<Global>>::new(chunks, Global);
        assert!(block_on(stream.message()).unwrap().is_some());
        let err = block_on(stream.reject_extra_frame("unary")).expect_err("truncated 2nd frame");
        assert_eq!(err.code(), Code::Internal);
        assert!(stream.done && stream.buf.is_empty() && stream.pending.is_empty());
    }

    #[test]
    fn streaming_and_response_streaming_implement_debug() {
        let stream = Streaming::<Point<Global>>::new(chunks_from(&[]), Global);
        assert!(format!("{stream:?}").contains("Streaming"));
        let response = Response::new(stream);
        assert!(format!("{response:?}").contains("Streaming"));
    }
}
