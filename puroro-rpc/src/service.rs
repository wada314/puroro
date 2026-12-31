//! Multi-method service routing for [`crate::Server`].

use crate::alloc_pool::{RequestAllocFamily, RequestAllocProvider};
use crate::byte_chunks::ByteChunkStream;
use crate::grpc_write::ResponseWriter;
use crate::metadata::Metadata;
use crate::request::Request;
use crate::response::Response;
use crate::status::{Code, Status};
use crate::streaming::{
    Streaming, drive_bidi, drive_client_streaming, drive_server_streaming, drive_unary,
};
use ::allocator_api2::alloc::Allocator;
use ::core::fmt;
use ::core::future::Future;
use ::core::hash::{Hash, Hasher};
use ::core::marker::PhantomData;
use ::core::pin::Pin;
use ::futures_core::Stream;
use ::puroro::Message;
use ::std::boxed::Box;

mod response_alloc_sealed {
    pub trait Sealed {}
}

/// Marker selecting each RPC's request allocator (`AReq`) as the response
/// allocator (`AResp = AReq`) on generated `{Service}Server` wrappers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct SameAsRequest;

impl response_alloc_sealed::Sealed for SameAsRequest {}

/// Marker selecting a fixed response allocator `A` independent of each RPC's
/// request allocator (`AReq`) on generated `{Service}Server` wrappers.
pub struct FixedAlloc<A>(PhantomData<fn() -> A>);

impl<A> Clone for FixedAlloc<A> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<A> Copy for FixedAlloc<A> {}

impl<A> Default for FixedAlloc<A> {
    fn default() -> Self {
        Self(PhantomData)
    }
}

impl<A> PartialEq for FixedAlloc<A> {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl<A> Eq for FixedAlloc<A> {}

impl<A> Hash for FixedAlloc<A> {
    fn hash<H: Hasher>(&self, _state: &mut H) {}
}

impl<A> fmt::Debug for FixedAlloc<A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FixedAlloc").finish()
    }
}

impl<A> response_alloc_sealed::Sealed for FixedAlloc<A> {}

/// Resolves the response allocator type for a generated `{Service}Server`
/// wrapper given the current RPC's request allocator `AReq`.
///
/// Sealed so generated wrappers support both a fixed response allocator
/// ([`FixedAlloc`]) and per-RPC arena reuse ([`SameAsRequest`]) under
/// [`ArenaPool`](crate::ArenaPool) / [`LocalArenaPool`](crate::LocalArenaPool).
pub trait ResponseAlloc<AReq>: response_alloc_sealed::Sealed {
    type Alloc: Allocator + Clone;
}

impl<AReq> ResponseAlloc<AReq> for SameAsRequest
where
    AReq: Allocator + Clone,
{
    type Alloc = AReq;
}

impl<AReq, A> ResponseAlloc<AReq> for FixedAlloc<A>
where
    A: Allocator + Clone,
{
    type Alloc = A;
}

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

/// Object-safe dynamic dispatch bridge for [`Service`] with a per-RPC
/// [`RequestAllocFamily`].
///
/// Implemented automatically for every `T` satisfying
/// `for<'rpc> T: Service<F::Alloc<'rpc>>` (including generated `{Service}Server`
/// wrappers for handlers generic over `AReq`). Used as the unsized service
/// parameter on [`Server<P, S>`](crate::Server) when configured via
/// [`ServerBuilder::request_allocator_provider`](crate::ServerBuilder::request_allocator_provider).
///
/// [`handles_path`](Self::handles_path) invokes
/// `<T as Service<F::Alloc<'static>>>::handles_path` so routing never acquires
/// an allocator lease.
pub trait DynScopedService<F>
where
    F: RequestAllocFamily,
{
    /// Returns `true` if this service handles the gRPC `:path`.
    fn handles_path(&self, path: &str) -> bool;

    /// Dispatch one open RPC using a per-RPC allocator borrowed for `'a`.
    fn call<'a>(
        &'a self,
        path: &'a str,
        request_alloc: F::Alloc<'a>,
        metadata: Metadata,
        chunks: ByteChunkStream,
        writer: Box<dyn ResponseWriter + 'a>,
    ) -> Pin<Box<dyn Future<Output = Result<(), Status>> + 'a>>;
}

impl<F, T> DynScopedService<F> for T
where
    F: RequestAllocFamily,
    for<'rpc> T: Service<F::Alloc<'rpc>>,
{
    fn handles_path(&self, path: &str) -> bool {
        <T as Service<F::Alloc<'static>>>::handles_path(self, path)
    }

    fn call<'a>(
        &'a self,
        path: &'a str,
        request_alloc: F::Alloc<'a>,
        metadata: Metadata,
        chunks: ByteChunkStream,
        writer: Box<dyn ResponseWriter + 'a>,
    ) -> Pin<Box<dyn Future<Output = Result<(), Status>> + 'a>> {
        Box::pin(<T as Service<F::Alloc<'a>>>::call(
            self,
            path,
            request_alloc,
            metadata,
            chunks,
            writer,
        ))
    }
}

mod sealed {
    pub trait Sealed<P> {}
}

/// Sealed dispatch abstraction unifying direct `AReq: Allocator + Clone`
/// services ([`DynService`]) and per-RPC scoped/pooled providers
/// ([`DynScopedService`]) inside [`Server`](crate::Server).
pub trait DispatchService<P>: sealed::Sealed<P> {
    /// Returns `true` if this service handles the gRPC `:path`.
    fn handles_path(&self, path: &str) -> bool;

    /// Acquires an allocator (or clones a direct allocator), invokes the
    /// underlying service, and releases any lease strictly after the RPC future
    /// completes or is dropped.
    #[allow(async_fn_in_trait)]
    async fn dispatch<'a>(
        &'a self,
        provider: &'a P,
        path: &'a str,
        metadata: Metadata,
        chunks: ByteChunkStream,
        writer: Box<dyn ResponseWriter + 'a>,
    ) -> Result<(), Status>;
}

impl<'s, AReq> sealed::Sealed<AReq> for dyn DynService<AReq> + 's where AReq: Allocator + Clone {}

impl<'s, AReq> DispatchService<AReq> for dyn DynService<AReq> + 's
where
    AReq: Allocator + Clone,
{
    fn handles_path(&self, path: &str) -> bool {
        DynService::handles_path(self, path)
    }

    async fn dispatch<'a>(
        &'a self,
        provider: &'a AReq,
        path: &'a str,
        metadata: Metadata,
        chunks: ByteChunkStream,
        writer: Box<dyn ResponseWriter + 'a>,
    ) -> Result<(), Status> {
        DynService::call(self, path, provider.clone(), metadata, chunks, writer).await
    }
}

impl<'s, AReq> sealed::Sealed<AReq> for dyn DynService<AReq> + Send + Sync + 's where
    AReq: Allocator + Clone
{
}

impl<'s, AReq> DispatchService<AReq> for dyn DynService<AReq> + Send + Sync + 's
where
    AReq: Allocator + Clone,
{
    fn handles_path(&self, path: &str) -> bool {
        DynService::handles_path(self, path)
    }

    async fn dispatch<'a>(
        &'a self,
        provider: &'a AReq,
        path: &'a str,
        metadata: Metadata,
        chunks: ByteChunkStream,
        writer: Box<dyn ResponseWriter + 'a>,
    ) -> Result<(), Status> {
        DynService::call(self, path, provider.clone(), metadata, chunks, writer).await
    }
}

impl<'s, P> sealed::Sealed<P> for dyn DynScopedService<P::Family> + 's where P: RequestAllocProvider {}

impl<'s, P> DispatchService<P> for dyn DynScopedService<P::Family> + 's
where
    P: RequestAllocProvider,
{
    fn handles_path(&self, path: &str) -> bool {
        DynScopedService::handles_path(self, path)
    }

    async fn dispatch<'a>(
        &'a self,
        provider: &'a P,
        path: &'a str,
        metadata: Metadata,
        chunks: ByteChunkStream,
        writer: Box<dyn ResponseWriter + 'a>,
    ) -> Result<(), Status> {
        let lease = provider.acquire();
        let result = {
            let alloc = P::allocator(&lease);
            DynScopedService::call(self, path, alloc, metadata, chunks, writer).await
        };
        drop(lease);
        result
    }
}

impl<'s, P> sealed::Sealed<P> for dyn DynScopedService<P::Family> + Send + Sync + 's where
    P: RequestAllocProvider
{
}

impl<'s, P> DispatchService<P> for dyn DynScopedService<P::Family> + Send + Sync + 's
where
    P: RequestAllocProvider,
{
    fn handles_path(&self, path: &str) -> bool {
        DynScopedService::handles_path(self, path)
    }

    async fn dispatch<'a>(
        &'a self,
        provider: &'a P,
        path: &'a str,
        metadata: Metadata,
        chunks: ByteChunkStream,
        writer: Box<dyn ResponseWriter + 'a>,
    ) -> Result<(), Status> {
        let lease = provider.acquire();
        let result = {
            let alloc = P::allocator(&lease);
            DynScopedService::call(self, path, alloc, metadata, chunks, writer).await
        };
        drop(lease);
        result
    }
}

/// Open-stream unary entry for generated / hand-written routers.
///
/// Reads a single request message via [`Streaming`], awaits the handler, then
/// writes response headers, framed message, and status directly through
/// [`ResponseWriter`]. The handler future is not `Send`-bounded (`&Bump` stays
/// on this worker). An `.await` inside the handler returns `Pending` to the
/// connection task, so sibling streams on that connection keep being polled. A
/// blocking call that never `.await`s still occupies the task until it returns.
pub async fn invoke_unary<'a, AReq, Req, Resp, Fut, H>(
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
    H: FnOnce(Request<Req>) -> Fut + 'a,
{
    drive_unary(request_alloc, metadata, chunks, writer, handler).await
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
