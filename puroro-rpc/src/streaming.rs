//! Streaming invoke helpers and decoded message streams.
//!
//! Server-streaming and bidi handlers are **async** and return
//! [`Response`]`<Stream>`. Open-stream transport feeds request bytes through
//! [`ByteChunkStream`] into [`Streaming`]; response messages are flushed one
//! gRPC frame at a time via [`GrpcWrite`].
//!
//! The legacy buffered path ([`call_server_streaming`]) still drains into a
//! [`UnaryOutcome`] for mock [`RoutedService::call`] tests.

use crate::byte_chunks::ByteChunkStream;
use crate::frame::{HEADER_LEN, decode_frame, encode_frame};
use crate::grpc_write::GrpcWrite;
use crate::metadata::Metadata;
use crate::request::Request;
use crate::response::Response;
use crate::status::{Code, Status};
use crate::unary::{UnaryOutcome, status_trailers};
use ::allocator_api2::alloc::Allocator;
use ::bytes::{Bytes, BytesMut};
use ::core::future::Future;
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
pub struct MessageStream<M> {
    inner: vec::IntoIter<M>,
}

impl<M> MessageStream<M> {
    pub fn from_vec(messages: Vec<M>) -> Self {
        Self {
            inner: messages.into_iter(),
        }
    }
}

impl<M> Stream for MessageStream<M> {
    type Item = Result<M, Status>;

    fn poll_next(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        // SAFETY: `MessageStream` does not pin-project `inner`; we only move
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
    done: bool,
}

impl<M> Streaming<M>
where
    M: Message,
    M::Alloc: Clone,
{
    /// Build a decoding stream over open-stream body chunks.
    pub fn new(chunks: ByteChunkStream, alloc: M::Alloc) -> Self {
        Self {
            chunks,
            buf: BytesMut::new(),
            alloc,
            done: false,
        }
    }

    fn decode_one(&mut self) -> Result<Option<M>, Status> {
        if self.buf.len() < HEADER_LEN {
            return Ok(None);
        }
        let compressed = self.buf[0];
        if compressed != 0 {
            return Err(Status::new(
                Code::Internal,
                "compressed gRPC frames are not supported yet",
            ));
        }
        let len = u32::from_be_bytes(self.buf[1..5].try_into().expect("4 bytes")) as usize;
        let total = HEADER_LEN + len;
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
        if this.done {
            return Poll::Ready(None);
        }
        loop {
            match this.decode_one() {
                Ok(Some(msg)) => return Poll::Ready(Some(Ok(msg))),
                Ok(None) => {}
                Err(status) => {
                    this.done = true;
                    return Poll::Ready(Some(Err(status)));
                }
            }

            match Pin::new(&mut this.chunks).poll_next(cx) {
                Poll::Ready(Some(Ok(chunk))) => {
                    this.buf.extend_from_slice(&chunk);
                }
                Poll::Ready(Some(Err(status))) => {
                    this.done = true;
                    return Poll::Ready(Some(Err(status)));
                }
                Poll::Ready(None) => {
                    this.done = true;
                    if this.buf.is_empty() {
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
}

/// Decodes one request frame, runs an async streaming handler, drains the
/// response [`Stream`] into a multi-frame [`UnaryOutcome`].
pub(crate) async fn call_server_streaming<AReq, Req, Resp, S, Fut, H>(
    request_alloc: AReq,
    metadata: Metadata,
    framed_request: &[u8],
    handler: H,
) -> UnaryOutcome
where
    AReq: Allocator + Clone,
    Req: Message<Alloc = AReq>,
    Resp: Message,
    Resp::Alloc: Clone,
    S: Stream<Item = Result<Resp, Status>>,
    Fut: Future<Output = Result<Response<S>, Status>>,
    H: FnOnce(Request<Req>) -> Fut,
{
    let payload = match decode_frame(framed_request) {
        Ok(p) => p,
        Err(e) => {
            return UnaryOutcome::from_status(Status::from(e));
        }
    };

    let mut msg = Req::new_in(request_alloc);
    if let Err(e) = msg.merge_from(&mut &payload[..]) {
        return UnaryOutcome::from_status(Status::new(Code::Internal, e.to_string()));
    }

    let request = Request::from_parts(metadata, msg);
    match handler(request).await {
        Ok(response) => drain_response_stream(response).await,
        Err(status) => UnaryOutcome::from_status(status),
    }
}

async fn drain_response_stream<Resp, S>(response: Response<S>) -> UnaryOutcome
where
    Resp: Message,
    Resp::Alloc: Clone,
    S: Stream<Item = Result<Resp, Status>>,
{
    let headers = response.metadata().clone();
    let mut stream = pin!(response.into_body());
    let mut body = Vec::new();
    while let Some(item) = stream.next().await {
        match item {
            Ok(message) => {
                let mut payload = Vec::new();
                Message::encode(&message, &mut payload);
                encode_frame(&payload, &mut body);
            }
            Err(status) => {
                return UnaryOutcome {
                    headers,
                    body: Bytes::from(body),
                    trailers: status_trailers(&status),
                };
            }
        }
    }
    UnaryOutcome {
        headers,
        body: Bytes::from(body),
        trailers: status_trailers(&Status::ok()),
    }
}

/// Open-stream server-streaming: one request message, then flush each response
/// frame as it is produced.
pub async fn drive_server_streaming<AReq, Req, Resp, S, Fut, H, W>(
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
    W: GrpcWrite,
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
                writer.send_message_payload(&payload)?;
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

/// Open-stream bidi: request [`Streaming`] + response message stream, flushed
/// incrementally. Either half may finish independently.
pub async fn drive_bidi<AReq, Req, Resp, S, Fut, H, W>(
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
    W: GrpcWrite,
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
                writer.send_message_payload(&payload)?;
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

/// Read every chunk into one buffer (buffered unary / mock path helper).
pub async fn collect_chunks(mut chunks: ByteChunkStream) -> Result<Bytes, Status> {
    let mut buf = BytesMut::new();
    while let Some(chunk) = chunks.next().await {
        buf.extend_from_slice(&chunk?);
    }
    Ok(buf.freeze())
}

/// Drive a buffered unary (or drained server-streaming) via [`GrpcWrite`].
pub async fn drive_buffered_outcome<W>(outcome: UnaryOutcome, mut writer: W) -> Result<(), Status>
where
    W: GrpcWrite,
{
    writer.send_headers(&outcome.headers)?;
    if !outcome.body.is_empty() {
        writer.send_framed_bytes(&outcome.body)?;
    }
    let status = outcome.grpc_status();
    writer.send_status(&status)?;
    Ok(())
}
