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
//! [`crate::Service::call`].

use crate::byte_chunks::ByteChunkStream;
use crate::frame::{FrameError, HEADER_LEN};
use crate::grpc_write::ResponseWriter;
use crate::metadata::Metadata;
use crate::request::Request;
use crate::response::Response;
use crate::status::{Code, Status};
use crate::unary::CallOutcome;
use ::allocator_api2::alloc::Allocator;
use ::bytes::{Bytes, BytesMut};
use ::core::future::{Future, poll_fn};
use ::core::pin::Pin;
use ::core::pin::pin;
use ::core::task::{Context, Poll};
use ::futures_core::Stream;
use ::futures_util::StreamExt as _;
use ::puroro::Message;
use ::std::vec::{self, Vec};

/// Owned message stream built from a drained multi-frame response body.
///
/// Kept for mock / buffered tests. Live `h2` clients prefer [`Streaming`].
#[derive(Debug)]
pub struct BufferedStream<M> {
    inner: vec::IntoIter<M>,
}

impl<M> BufferedStream<M> {
    pub fn from_vec(messages: Vec<M>) -> Self {
        Self {
            inner: messages.into_iter(),
        }
    }
}

impl<M> Stream for BufferedStream<M> {
    type Item = Result<M, Status>;

    fn poll_next(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        // SAFETY: `BufferedStream` does not pin-project `inner`; we only move
        // values out of the `IntoIter`.
        let this = unsafe { self.get_unchecked_mut() };
        Poll::Ready(this.inner.next().map(Ok))
    }
}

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
    buf: BytesMut,
    alloc: M::Alloc,
    max_decoding_message_size: usize,
    done: bool,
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

    fn poll_next_inner(&mut self, cx: &mut Context<'_>) -> Poll<Option<Result<M, Status>>> {
        if self.done {
            return Poll::Ready(None);
        }
        loop {
            match self.decode_one() {
                Ok(Some(msg)) => return Poll::Ready(Some(Ok(msg))),
                Ok(None) => {}
                Err(status) => {
                    self.done = true;
                    return Poll::Ready(Some(Err(status)));
                }
            }

            match Pin::new(&mut self.chunks).poll_next(cx) {
                Poll::Ready(Some(Ok(chunk))) => {
                    self.buf.extend_from_slice(&chunk);
                }
                Poll::Ready(Some(Err(status))) => {
                    self.done = true;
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

    fn decode_one(&mut self) -> Result<Option<M>, Status> {
        if self.buf.len() < HEADER_LEN {
            return Ok(None);
        }
        let compressed = self.buf[0];
        if compressed != 0 {
            return Err(Status::from(FrameError::CompressedNotSupported));
        }
        let len = u32::from_be_bytes(self.buf[1..5].try_into().expect("4 bytes")) as usize;
        if len > self.max_decoding_message_size {
            return Err(Status::new(
                Code::ResourceExhausted,
                format!(
                    "gRPC message length {len} exceeds maximum {}",
                    self.max_decoding_message_size
                ),
            ));
        }
        let Some(total) = HEADER_LEN.checked_add(len) else {
            return Err(Status::new(
                Code::ResourceExhausted,
                format!(
                    "gRPC message length {len} exceeds maximum {}",
                    self.max_decoding_message_size
                ),
            ));
        };
        if self.buf.len() < total {
            return Ok(None);
        }
        let frame = self.buf.split_to(total);
        let payload = &frame[HEADER_LEN..];
        let mut msg = M::new_in(self.alloc.clone());
        msg.merge_from(&mut &payload[..])
            .map_err(|e| Status::new(Code::Internal, e.to_string()))?;
        Ok(Some(msg))
    }
}

impl<M> Stream for Streaming<M>
where
    M: Message,
    M::Alloc: Clone,
{
    type Item = Result<M, Status>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = unsafe { self.get_unchecked_mut() };
        this.poll_next_inner(cx)
    }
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
    let mut streaming = pin!(Streaming::<Req>::new(chunks, request_alloc));
    let request_msg = match streaming.next().await {
        Some(Ok(msg)) => msg,
        Some(Err(status)) => {
            let _ = writer.send_status(&status);
            return Err(status);
        }
        None => {
            let status = Status::new(Code::Internal, "missing request message");
            let _ = writer.send_status(&status);
            return Err(status);
        }
    };
    // Reject extra request frames on a server-streaming call.
    if let Some(extra) = streaming.next().await {
        let status = match extra {
            Ok(_) => Status::new(
                Code::Unimplemented,
                "server-streaming call received more than one request message",
            ),
            Err(status) => status,
        };
        let _ = writer.send_status(&status);
        return Err(status);
    }

    let request = Request::from_parts(metadata, request_msg);
    let response = match handler(request).await {
        Ok(response) => response,
        Err(status) => {
            let _ = writer.send_status(&status);
            return Err(status);
        }
    };

    writer.send_headers(response.metadata())?;
    let mut stream = pin!(response.into_body());
    while let Some(item) = stream.next().await {
        match item {
            Ok(message) => {
                let mut payload = Vec::new();
                Message::encode(&message, &mut payload);
                writer.send_message_payload(&payload).await?;
            }
            Err(status) => {
                writer.send_status(&status)?;
                return Ok(());
            }
        }
    }
    writer.send_status(&Status::ok())?;
    Ok(())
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

    writer.send_headers(response.metadata())?;
    let message = response.into_body();
    let mut payload = Vec::new();
    Message::encode(&message, &mut payload);
    writer.send_message_payload(&payload).await?;
    writer.send_status(&Status::ok())?;
    Ok(())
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

    writer.send_headers(response.metadata())?;
    let mut stream = pin!(response.into_body());
    while let Some(item) = stream.next().await {
        match item {
            Ok(message) => {
                let mut payload = Vec::new();
                Message::encode(&message, &mut payload);
                writer.send_message_payload(&payload).await?;
            }
            Err(status) => {
                writer.send_status(&status)?;
                return Ok(());
            }
        }
    }
    writer.send_status(&Status::ok())?;
    Ok(())
}

/// Read every chunk into one unary frame buffer while enforcing
/// [`ByteChunkStream::max_decoding_message_size`] before buffering oversized payloads.
pub(crate) async fn collect_chunks(mut chunks: ByteChunkStream) -> Result<Bytes, Status> {
    let limit = chunks.max_decoding_message_size();
    let mut buf = BytesMut::new();
    let mut expected_total: Option<usize> = None;

    while let Some(chunk) = chunks.next().await {
        let chunk = chunk?;
        if chunk.is_empty() {
            continue;
        }
        if let Some(total) = expected_total {
            let remaining_in_frame = total - buf.len();
            if chunk.len() > remaining_in_frame {
                return Err(Status::from(FrameError::TrailingBytes {
                    remaining: chunk.len() - remaining_in_frame,
                }));
            }
            buf.extend_from_slice(&chunk);
            continue;
        }

        // Copy only up to the 5-byte frame header first so an oversized length
        // prefix is rejected before buffering payload bytes.
        let needed = HEADER_LEN - buf.len();
        let head_take = chunk.len().min(needed);
        buf.extend_from_slice(&chunk[..head_take]);
        if buf[0] != 0 {
            return Err(Status::from(FrameError::CompressedNotSupported));
        }
        if buf.len() < HEADER_LEN {
            continue;
        }

        let len = u32::from_be_bytes(buf[1..5].try_into().expect("4 bytes")) as usize;
        if len > limit {
            return Err(Status::new(
                Code::ResourceExhausted,
                format!("gRPC message length {len} exceeds maximum {limit}"),
            ));
        }
        let total = HEADER_LEN
            .checked_add(len)
            .ok_or_else(|| Status::new(Code::ResourceExhausted, "gRPC frame size overflow"))?;
        expected_total = Some(total);

        let rest = &chunk[head_take..];
        let remaining_in_frame = total - buf.len();
        if rest.len() > remaining_in_frame {
            return Err(Status::from(FrameError::TrailingBytes {
                remaining: rest.len() - remaining_in_frame,
            }));
        }
        buf.extend_from_slice(rest);
    }

    Ok(buf.freeze())
}

/// Drive a buffered unary (or drained server-streaming) via [`ResponseWriter`].
pub(crate) async fn drive_buffered_outcome<W>(
    outcome: CallOutcome,
    mut writer: W,
) -> Result<(), Status>
where
    W: ResponseWriter,
{
    if !outcome.body.is_empty() || !outcome.headers.as_header_map().is_empty() {
        writer.send_headers(&outcome.headers)?;
    }
    if !outcome.body.is_empty() {
        writer.send_framed_bytes(&outcome.body).await?;
    }
    let status = outcome.grpc_status();
    writer.send_status(&status)?;
    Ok(())
}
