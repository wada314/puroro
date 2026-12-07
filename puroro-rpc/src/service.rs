//! Multi-method service routing for [`crate::Server`].

use crate::byte_chunks::ByteChunkStream;
use crate::grpc_write::GrpcWrite;
use crate::metadata::Metadata;
use crate::request::Request;
use crate::response::Response;
use crate::status::Status;
use crate::streaming::{
    Streaming, call_server_streaming, collect_chunks, drive_bidi, drive_buffered_outcome,
    drive_server_streaming,
};
use crate::unary::{UnaryOutcome, call_unary};
use ::allocator_api2::alloc::Allocator;
use ::core::future::Future;
use ::core::pin::Pin;
use ::futures_core::Stream;
use ::puroro::Message;
use ::std::boxed::Box;

/// gRPC service that routes calls by `:path`.
///
/// Generated `{service}_rpc::{Service}Server` wrappers implement this. Prefer
/// that over implementing the trait by hand.
///
/// - [`call`](Self::call): sync buffered entry for mocks / in-memory tests
///   (unary + drained server-streaming).
/// - [`drive`](Self::drive): open-stream entry for live HTTP/2 (incremental
///   frames). The default implementation collects the body and delegates to
///   [`call`](Self::call); generated servers override it for streaming methods.
pub trait RoutedService<AReq>
where
    AReq: Allocator + Clone,
{
    /// Dispatches one RPC for `path` over a complete uncompressed request frame.
    fn call(
        &self,
        path: &str,
        request_alloc: AReq,
        metadata: Metadata,
        framed_request: &[u8],
    ) -> UnaryOutcome;

    /// Drive one open HTTP/2 call with incremental request bytes and response
    /// writes. Default: buffer the body, then [`call`](Self::call).
    fn drive<'a>(
        &'a self,
        path: &'a str,
        request_alloc: AReq,
        metadata: Metadata,
        chunks: ByteChunkStream,
        writer: Box<dyn GrpcWrite + 'a>,
    ) -> Pin<Box<dyn Future<Output = Result<(), Status>> + 'a>>
    where
        AReq: 'a,
        Self: Sized,
    {
        invoke_buffered_open(self, path, request_alloc, metadata, chunks, writer)
    }
}

/// Runs one unary handler after decode (for generated routers).
///
/// Application code should use [`Server::handle`](crate::Server::handle)
/// rather than calling this directly.
pub fn invoke_unary<AReq, Req, Resp, H>(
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
    H: FnOnce(Request<Req>) -> Result<Response<Resp>, Status>,
{
    call_unary(request_alloc, metadata, framed_request, handler)
}

/// Runs one server-streaming handler after decode (for generated routers).
///
/// Uses [`futures_executor::block_on`] so sync [`RoutedService::call`] can drive
/// the async method and drain the stream into consecutive gRPC frames. Live
/// HTTP/2 incremental flush goes through [`invoke_server_streaming_open`].
pub fn invoke_server_streaming<AReq, Req, Resp, S, Fut, H>(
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
    ::futures_executor::block_on(call_server_streaming(
        request_alloc,
        metadata,
        framed_request,
        handler,
    ))
}

/// Open-stream server-streaming entry for generated [`RoutedService::drive`] routers.
pub fn invoke_server_streaming_open<'a, AReq, Req, Resp, S, Fut, H>(
    request_alloc: AReq,
    metadata: Metadata,
    chunks: ByteChunkStream,
    writer: Box<dyn GrpcWrite + 'a>,
    handler: H,
) -> Pin<Box<dyn Future<Output = Result<(), Status>> + 'a>>
where
    AReq: Allocator + Clone + 'a,
    Req: Message<Alloc = AReq> + 'a,
    Resp: Message + 'a,
    Resp::Alloc: Clone,
    S: Stream<Item = Result<Resp, Status>> + 'a,
    Fut: Future<Output = Result<Response<S>, Status>> + 'a,
    H: FnOnce(Request<Req>) -> Fut + 'a,
{
    Box::pin(drive_server_streaming(
        request_alloc,
        metadata,
        chunks,
        writer,
        handler,
    ))
}

/// Open-stream bidi entry for generated [`RoutedService::drive`] routers.
pub fn invoke_bidi_open<'a, AReq, Req, Resp, S, Fut, H>(
    request_alloc: AReq,
    metadata: Metadata,
    chunks: ByteChunkStream,
    writer: Box<dyn GrpcWrite + 'a>,
    handler: H,
) -> Pin<Box<dyn Future<Output = Result<(), Status>> + 'a>>
where
    AReq: Allocator + Clone + 'a,
    Req: Message<Alloc = AReq> + 'a,
    Resp: Message + 'a,
    Resp::Alloc: Clone,
    S: Stream<Item = Result<Resp, Status>> + 'a,
    Fut: Future<Output = Result<Response<S>, Status>> + 'a,
    H: FnOnce(Request<Streaming<Req>>) -> Fut + 'a,
{
    Box::pin(drive_bidi(request_alloc, metadata, chunks, writer, handler))
}

/// Open-stream wrapper around buffered [`RoutedService::call`].
pub fn invoke_buffered_open<'a, AReq, S>(
    service: &'a S,
    path: &'a str,
    request_alloc: AReq,
    metadata: Metadata,
    chunks: ByteChunkStream,
    writer: Box<dyn GrpcWrite + 'a>,
) -> Pin<Box<dyn Future<Output = Result<(), Status>> + 'a>>
where
    AReq: Allocator + Clone + 'a,
    S: RoutedService<AReq> + 'a,
{
    Box::pin(async move {
        let body = collect_chunks(chunks).await?;
        let outcome = service.call(path, request_alloc, metadata, &body);
        drive_buffered_outcome(outcome, writer).await
    })
}
