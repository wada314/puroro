//! Multi-method service routing for [`crate::Server`].

use crate::byte_chunks::ByteChunkStream;
use crate::grpc_write::GrpcWrite;
use crate::metadata::Metadata;
use crate::request::Request;
use crate::response::Response;
use crate::status::{Code, Status};
use crate::streaming::{
    Streaming, collect_chunks, drive_bidi, drive_buffered_outcome, drive_client_streaming,
    drive_server_streaming,
};
use crate::unary::call_unary;
use ::allocator_api2::alloc::Allocator;
use ::core::future::Future;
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
    ///
    /// `async_fn_in_trait` is allowed on purpose: we must not bake `Send` into
    /// the returned future (`&Bump` request allocators stay on one worker).
    #[allow(async_fn_in_trait)]
    async fn call<'a>(
        &'a self,
        path: &'a str,
        request_alloc: AReq,
        metadata: Metadata,
        chunks: ByteChunkStream,
        writer: Box<dyn GrpcWrite + 'a>,
    ) -> Result<(), Status>
    where
        AReq: 'a;
}

/// Open-stream unary entry for generated / hand-written routers.
///
/// Collects the request body, awaits the handler, then writes the outcome.
/// The handler future is not `Send`-bounded (`&Bump` stays on this worker).
/// An `.await` inside the handler returns `Pending` to the connection task,
/// so sibling streams on that connection keep being polled. A blocking call
/// that never `.await`s still occupies the task until it returns.
pub async fn invoke_unary<'a, AReq, Req, Resp, Fut, H>(
    request_alloc: AReq,
    metadata: Metadata,
    chunks: ByteChunkStream,
    mut writer: Box<dyn GrpcWrite + 'a>,
    handler: H,
) -> Result<(), Status>
where
    AReq: Allocator + Clone + 'a,
    Req: Message<Alloc = AReq> + 'a,
    Resp: Message + 'a,
    Resp::Alloc: Clone,
    Fut: Future<Output = Result<Response<Resp>, Status>> + 'a,
    H: FnOnce(Request<Req>) -> Fut + 'a,
{
    let body = match collect_chunks(chunks).await {
        Ok(body) => body,
        Err(status) => {
            let _ = writer.send_status(&status);
            return Err(status);
        }
    };
    let outcome = call_unary(request_alloc, metadata, &body, handler).await;
    drive_buffered_outcome(outcome, writer).await
}

/// Open-stream server-streaming entry for generated / hand-written routers.
pub async fn invoke_server_streaming<'a, AReq, Req, Resp, S, Fut, H>(
    request_alloc: AReq,
    metadata: Metadata,
    chunks: ByteChunkStream,
    writer: Box<dyn GrpcWrite + 'a>,
    handler: H,
) -> Result<(), Status>
where
    AReq: Allocator + Clone + 'a,
    Req: Message<Alloc = AReq> + 'a,
    Resp: Message + 'a,
    Resp::Alloc: Clone,
    S: Stream<Item = Result<Resp, Status>> + 'a,
    Fut: Future<Output = Result<Response<S>, Status>> + 'a,
    H: FnOnce(Request<Req>) -> Fut + 'a,
{
    drive_server_streaming(request_alloc, metadata, chunks, writer, handler).await
}

/// Open-stream client-streaming entry for generated / hand-written routers.
///
/// `handler` receives a request [`Streaming`] and returns one response message.
/// No `Send` bound — `&Bump` request allocators stay on the calling worker.
pub async fn invoke_client_streaming<'a, AReq, Req, Resp, Fut, H>(
    request_alloc: AReq,
    metadata: Metadata,
    chunks: ByteChunkStream,
    writer: Box<dyn GrpcWrite + 'a>,
    handler: H,
) -> Result<(), Status>
where
    AReq: Allocator + Clone + 'a,
    Req: Message<Alloc = AReq> + 'a,
    Resp: Message + 'a,
    Resp::Alloc: Clone,
    Fut: Future<Output = Result<Response<Resp>, Status>> + 'a,
    H: FnOnce(Request<Streaming<Req>>) -> Fut + 'a,
{
    drive_client_streaming(request_alloc, metadata, chunks, writer, handler).await
}

/// Open-stream bidi entry for generated / hand-written routers.
pub async fn invoke_bidi<'a, AReq, Req, Resp, S, Fut, H>(
    request_alloc: AReq,
    metadata: Metadata,
    chunks: ByteChunkStream,
    writer: Box<dyn GrpcWrite + 'a>,
    handler: H,
) -> Result<(), Status>
where
    AReq: Allocator + Clone + 'a,
    Req: Message<Alloc = AReq> + 'a,
    Resp: Message + 'a,
    Resp::Alloc: Clone,
    S: Stream<Item = Result<Resp, Status>> + 'a,
    Fut: Future<Output = Result<Response<S>, Status>> + 'a,
    H: FnOnce(Request<Streaming<Req>>) -> Fut + 'a,
{
    drive_bidi(request_alloc, metadata, chunks, writer, handler).await
}

/// Write an `Unimplemented` status for an unknown `:path`.
pub async fn invoke_unimplemented(
    path: &str,
    mut writer: Box<dyn GrpcWrite + '_>,
) -> Result<(), Status> {
    let status = Status::new(Code::Unimplemented, format!("unknown method {path}"));
    writer.send_status(&status)?;
    Ok(())
}
