//! Multi-method service routing for [`crate::Server`].

use crate::byte_chunks::ByteChunkStream;
use crate::grpc_write::GrpcWrite;
use crate::metadata::Metadata;
use crate::request::Request;
use crate::response::Response;
use crate::status::{Code, Status};
use crate::streaming::{
    Streaming, collect_chunks, drive_bidi, drive_buffered_outcome, drive_server_streaming,
};
use crate::unary::call_unary;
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
/// The sole dispatch entry is [`call`](Self::call): an open-stream future that
/// reads request bytes incrementally and writes through [`GrpcWrite`]. Live
/// HTTP/2 uses it directly. In-memory tests go through
/// [`Server::handle`](crate::Server::handle) / [`Server::serve`](crate::Server::serve),
/// which feed a complete body into the same method.
pub trait RoutedService<AReq>
where
    AReq: Allocator + Clone,
{
    /// Dispatch one open RPC: incremental request bytes + response writer.
    fn call<'a>(
        &'a self,
        path: &'a str,
        request_alloc: AReq,
        metadata: Metadata,
        chunks: ByteChunkStream,
        writer: Box<dyn GrpcWrite + 'a>,
    ) -> Pin<Box<dyn Future<Output = Result<(), Status>> + 'a>>
    where
        AReq: 'a;
}

/// Open-stream unary entry for generated / hand-written routers.
///
/// Collects the request body, runs the sync handler, then writes the outcome.
pub fn invoke_unary<'a, AReq, Req, Resp, H>(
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
    H: FnOnce(Request<Req>) -> Result<Response<Resp>, Status> + 'a,
{
    Box::pin(async move {
        let body = collect_chunks(chunks).await?;
        let outcome = call_unary(request_alloc, metadata, &body, handler);
        drive_buffered_outcome(outcome, writer).await
    })
}

/// Open-stream server-streaming entry for generated / hand-written routers.
pub fn invoke_server_streaming<'a, AReq, Req, Resp, S, Fut, H>(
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

/// Open-stream bidi entry for generated / hand-written routers.
pub fn invoke_bidi<'a, AReq, Req, Resp, S, Fut, H>(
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

/// Write an `Unimplemented` status for an unknown `:path`.
pub fn invoke_unimplemented<'a>(
    path: &'a str,
    mut writer: Box<dyn GrpcWrite + 'a>,
) -> Pin<Box<dyn Future<Output = Result<(), Status>> + 'a>> {
    Box::pin(async move {
        let status = Status::new(Code::Unimplemented, format!("unknown method {path}"));
        writer.send_status(&status)?;
        Ok(())
    })
}
