//! Multi-method service routing for [`crate::Server`].

use crate::byte_chunks::ByteChunkStream;
use crate::grpc_write::ResponseWriter;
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
use ::core::pin::Pin;
use ::futures_core::Stream;
use ::puroro::Message;
use ::std::boxed::Box;

/// gRPC service that routes calls by `:path`.
///
/// Generated `rpc::{service}_server::{Service}Server` wrappers implement this.
/// Prefer that over implementing the trait by hand.
///
/// The sole dispatch entry is [`call`](Self::call): an open-stream future that
/// reads request bytes incrementally and writes through [`ResponseWriter`]. Live
/// HTTP/2 uses it directly. In-memory tests go through
/// [`Server::handle`](crate::Server::handle) / [`Server::serve`](crate::Server::serve),
/// which feed a complete body into the same method.
///
/// [`Server`](crate::Server) queries [`handles_path`](Self::handles_path)
/// across registered services in registration order before calling
/// [`call`](Self::call), so request streams and response writers are only moved
/// into the matching service.
pub trait Service<AReq>
where
    AReq: Allocator + Clone,
{
    /// Returns `true` if this service handles the gRPC `:path`.
    ///
    /// # Contract
    ///
    /// - Must be a lightweight, side-effect-free check matching the paths
    ///   handled by [`call`](Self::call).
    /// - Once a service returns `true`, [`Server`](crate::Server) commits
    ///   dispatch to that service and will not fall through to later services
    ///   even if [`call`](Self::call) returns `Unimplemented`.
    /// - If this returns `false`, [`Server`](crate::Server) will skip this
    ///   service for `path`.
    /// - Calling [`call`](Self::call) directly with an unknown `path` should
    ///   still reply with [`invoke_unimplemented`].
    fn handles_path(&self, path: &str) -> bool;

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
        writer: Box<dyn ResponseWriter + 'a>,
    ) -> Result<(), Status>
    where
        AReq: 'a;
}

/// Object-safe dynamic dispatch bridge for [`Service`].
///
/// Implemented automatically for every `T: Service<AReq>`. Used as the
/// unsized service parameter on [`Server<AReq, S>`](crate::Server):
/// `dyn DynService<AReq> + Send + Sync` by default, or `dyn DynService<AReq> + 'a`
/// for `!Send` / bump-allocated servers via [`ServerBuilder::local`](crate::ServerBuilder::local).
pub trait DynService<AReq>
where
    AReq: Allocator + Clone,
{
    /// Returns `true` if this service handles the gRPC `:path`.
    fn handles_path(&self, path: &str) -> bool;

    /// Dispatch one open RPC as a boxed, non-`Send` future.
    fn call<'a>(
        &'a self,
        path: &'a str,
        request_alloc: AReq,
        metadata: Metadata,
        chunks: ByteChunkStream,
        writer: Box<dyn ResponseWriter + 'a>,
    ) -> Pin<Box<dyn Future<Output = Result<(), Status>> + 'a>>
    where
        AReq: 'a;
}

impl<AReq, T> DynService<AReq> for T
where
    AReq: Allocator + Clone,
    T: Service<AReq>,
{
    fn handles_path(&self, path: &str) -> bool {
        Service::handles_path(self, path)
    }

    fn call<'a>(
        &'a self,
        path: &'a str,
        request_alloc: AReq,
        metadata: Metadata,
        chunks: ByteChunkStream,
        writer: Box<dyn ResponseWriter + 'a>,
    ) -> Pin<Box<dyn Future<Output = Result<(), Status>> + 'a>>
    where
        AReq: 'a,
    {
        Box::pin(Service::call(
            self,
            path,
            request_alloc,
            metadata,
            chunks,
            writer,
        ))
    }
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
    mut writer: Box<dyn ResponseWriter + 'a>,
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
    writer: Box<dyn ResponseWriter + 'a>,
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
    writer: Box<dyn ResponseWriter + 'a>,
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
    writer: Box<dyn ResponseWriter + 'a>,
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
    mut writer: Box<dyn ResponseWriter + '_>,
) -> Result<(), Status> {
    let status = Status::new(Code::Unimplemented, format!("unknown method {path}"));
    writer.send_status(&status)?;
    Ok(())
}
