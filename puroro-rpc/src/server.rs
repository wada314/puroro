//! Multi-service server builder, router, and buffered test helpers over [`DispatchService`].

use crate::alloc_pool::{RequestAllocFamily, RequestAllocProvider};
use crate::block_on::block_on;
use crate::byte_chunks::{ByteChunkStream, byte_chunk_channel};
use crate::frame::{DEFAULT_MAX_DECODING_MESSAGE_SIZE, DEFAULT_MAX_ENCODING_MESSAGE_SIZE};
use crate::grpc_write::{self, ResponseWriteFuture, ResponseWriter};
use crate::metadata::Metadata;
use crate::service::{
    DispatchService, DynScopedService, DynService, Service, invoke_unimplemented,
};
use crate::status::Status;
use crate::transport::{BufferedIncoming, CallOutcome, OutcomeWriter};
use ::allocator_api2::alloc::{Allocator, Global};
use ::bytes::Bytes;
use ::core::fmt;
use ::core::marker::PhantomData;
use ::std::boxed::Box;
use ::std::cell::RefCell;
use ::std::rc::Rc;
use ::std::vec::Vec;

/// Builds a [`Server`] before any services have been registered.
///
/// Defaults to the [`Global`] request allocator and `Send + Sync` service
/// storage (`S = dyn DynService<Global> + Send + Sync`), so callers using
/// `Global` and `Send + Sync` services can go straight from
/// [`Server::builder`] → [`add_service`](ServerBuilder::add_service) →
/// [`build`](ServerRouter::build) (or use [`Server::new`] directly).
///
/// Call [`request_allocator`](ServerBuilder::request_allocator) to clone a
/// single allocator value (such as `Global` or `&Bump`) for every request, or
/// [`request_allocator_provider`](ServerBuilder::request_allocator_provider) to
/// acquire a per-RPC scoped/pooled allocator lease (such as
/// [`LocalArenaPool`](crate::LocalArenaPool) or [`ArenaPool`](crate::ArenaPool)).
/// Call [`local`](ServerBuilder::local) when registering `!Send` or `!Sync`
/// services.
///
/// Calling [`add_service`](ServerBuilder::add_service),
/// [`add_optional_service`](ServerBuilder::add_optional_service), or
/// [`into_router`](ServerBuilder::into_router) transitions into a [`ServerRouter`], whose
/// static type does not change as more services are added (so `if` branches and
/// `for` loops work directly).
pub struct ServerBuilder<P = Global, S: ?Sized = dyn DynService<Global> + Send + Sync> {
    request_alloc: P,
    max_decoding_message_size: usize,
    max_encoding_message_size: usize,
    _service: PhantomData<fn() -> Box<S>>,
}

impl<P, S: ?Sized> fmt::Debug for ServerBuilder<P, S>
where
    P: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerBuilder")
            .field("request_alloc", &self.request_alloc)
            .field("max_decoding_message_size", &self.max_decoding_message_size)
            .field("max_encoding_message_size", &self.max_encoding_message_size)
            .finish()
    }
}

impl<P, S: ?Sized> Clone for ServerBuilder<P, S>
where
    P: Clone,
{
    fn clone(&self) -> Self {
        Self {
            request_alloc: self.request_alloc.clone(),
            max_decoding_message_size: self.max_decoding_message_size,
            max_encoding_message_size: self.max_encoding_message_size,
            _service: PhantomData,
        }
    }
}

impl<'a> ServerBuilder<Global, dyn DynService<Global> + Send + Sync + 'a> {
    /// Creates a new [`ServerBuilder`] using [`Global`] and `Send + Sync` service storage.
    pub fn new() -> Self {
        Self {
            request_alloc: Global,
            max_decoding_message_size: DEFAULT_MAX_DECODING_MESSAGE_SIZE,
            max_encoding_message_size: DEFAULT_MAX_ENCODING_MESSAGE_SIZE,
            _service: PhantomData,
        }
    }
}

impl<'a> Default for ServerBuilder<Global, dyn DynService<Global> + Send + Sync + 'a> {
    fn default() -> Self {
        Self::new()
    }
}

impl<'a, AReq> ServerBuilder<AReq, dyn DynService<AReq> + Send + Sync + 'a>
where
    AReq: Allocator + Clone + 'a,
{
    /// Switches this builder to `!Send` / `!Sync` service storage
    /// (`dyn DynService<AReq> + 'b`), allowing services that hold `!Send` state
    /// such as `&Bump` or `Cell`.
    pub fn local<'b>(self) -> ServerBuilder<AReq, dyn DynService<AReq> + 'b>
    where
        AReq: 'b,
    {
        ServerBuilder {
            request_alloc: self.request_alloc,
            max_decoding_message_size: self.max_decoding_message_size,
            max_encoding_message_size: self.max_encoding_message_size,
            _service: PhantomData,
        }
    }

    /// Sets the allocator cloned for each request decode (`AReq`), preserving
    /// `Send + Sync` service storage.
    pub fn request_allocator<'b, A>(
        self,
        request_alloc: A,
    ) -> ServerBuilder<A, dyn DynService<A> + Send + Sync + 'b>
    where
        A: Allocator + Clone + 'b,
    {
        ServerBuilder {
            request_alloc,
            max_decoding_message_size: self.max_decoding_message_size,
            max_encoding_message_size: self.max_encoding_message_size,
            _service: PhantomData,
        }
    }

    /// Sets a per-RPC request allocator provider (`P`), preserving `Send + Sync`
    /// service storage.
    pub fn request_allocator_provider<'b, P>(
        self,
        provider: P,
    ) -> ServerBuilder<P, dyn DynScopedService<P::Family> + Send + Sync + 'b>
    where
        P: RequestAllocProvider,
    {
        ServerBuilder {
            request_alloc: provider,
            max_decoding_message_size: self.max_decoding_message_size,
            max_encoding_message_size: self.max_encoding_message_size,
            _service: PhantomData,
        }
    }

    /// Attaches the first `Send + Sync` routed service and returns a [`ServerRouter`].
    pub fn add_service<T>(
        self,
        service: T,
    ) -> ServerRouter<AReq, dyn DynService<AReq> + Send + Sync + 'a>
    where
        T: Service<AReq> + Send + Sync + 'a,
    {
        self.into_router().add_service(service)
    }

    /// Attaches an optional first `Send + Sync` routed service.
    ///
    /// When `None`, no service entry is added.
    pub fn add_optional_service<T>(
        self,
        service: Option<T>,
    ) -> ServerRouter<AReq, dyn DynService<AReq> + Send + Sync + 'a>
    where
        T: Service<AReq> + Send + Sync + 'a,
    {
        self.into_router().add_optional_service(service)
    }
}

impl<'a, AReq> ServerBuilder<AReq, dyn DynService<AReq> + 'a>
where
    AReq: Allocator + Clone + 'a,
{
    /// Sets the allocator cloned for each request decode (`AReq`), preserving
    /// `!Send` (`local`) service storage.
    pub fn request_allocator<'b, A>(
        self,
        request_alloc: A,
    ) -> ServerBuilder<A, dyn DynService<A> + 'b>
    where
        A: Allocator + Clone + 'b,
    {
        ServerBuilder {
            request_alloc,
            max_decoding_message_size: self.max_decoding_message_size,
            max_encoding_message_size: self.max_encoding_message_size,
            _service: PhantomData,
        }
    }

    /// Sets a per-RPC request allocator provider (`P`), preserving `!Send`
    /// (`local`) service storage.
    pub fn request_allocator_provider<'b, P>(
        self,
        provider: P,
    ) -> ServerBuilder<P, dyn DynScopedService<P::Family> + 'b>
    where
        P: RequestAllocProvider,
    {
        ServerBuilder {
            request_alloc: provider,
            max_decoding_message_size: self.max_decoding_message_size,
            max_encoding_message_size: self.max_encoding_message_size,
            _service: PhantomData,
        }
    }

    /// Attaches the first local (`!Send` / `!Sync` allowed) routed service and
    /// returns a [`ServerRouter`].
    pub fn add_service<T>(self, service: T) -> ServerRouter<AReq, dyn DynService<AReq> + 'a>
    where
        T: Service<AReq> + 'a,
    {
        self.into_router().add_service(service)
    }

    /// Attaches an optional first local (`!Send` / `!Sync` allowed) routed
    /// service.
    ///
    /// When `None`, no service entry is added.
    pub fn add_optional_service<T>(
        self,
        service: Option<T>,
    ) -> ServerRouter<AReq, dyn DynService<AReq> + 'a>
    where
        T: Service<AReq> + 'a,
    {
        self.into_router().add_optional_service(service)
    }
}

impl<'a, P> ServerBuilder<P, dyn DynScopedService<P::Family> + Send + Sync + 'a>
where
    P: RequestAllocProvider,
{
    /// Switches this builder to `!Send` / `!Sync` service storage
    /// (`dyn DynScopedService<P::Family> + 'b`), allowing services that hold
    /// `!Send` state such as `&Bump` or `Cell`.
    pub fn local<'b>(self) -> ServerBuilder<P, dyn DynScopedService<P::Family> + 'b> {
        ServerBuilder {
            request_alloc: self.request_alloc,
            max_decoding_message_size: self.max_decoding_message_size,
            max_encoding_message_size: self.max_encoding_message_size,
            _service: PhantomData,
        }
    }

    /// Switches back to cloning a single allocator value (`A`) for each request
    /// decode, preserving `Send + Sync` service storage.
    pub fn request_allocator<'b, A>(
        self,
        request_alloc: A,
    ) -> ServerBuilder<A, dyn DynService<A> + Send + Sync + 'b>
    where
        A: Allocator + Clone + 'b,
    {
        ServerBuilder {
            request_alloc,
            max_decoding_message_size: self.max_decoding_message_size,
            max_encoding_message_size: self.max_encoding_message_size,
            _service: PhantomData,
        }
    }

    /// Replaces the per-RPC request allocator provider, preserving `Send + Sync`
    /// service storage.
    pub fn request_allocator_provider<'b, P2>(
        self,
        provider: P2,
    ) -> ServerBuilder<P2, dyn DynScopedService<P2::Family> + Send + Sync + 'b>
    where
        P2: RequestAllocProvider,
    {
        ServerBuilder {
            request_alloc: provider,
            max_decoding_message_size: self.max_decoding_message_size,
            max_encoding_message_size: self.max_encoding_message_size,
            _service: PhantomData,
        }
    }

    /// Attaches the first `Send + Sync` routed service and returns a [`ServerRouter`].
    pub fn add_service<T>(
        self,
        service: T,
    ) -> ServerRouter<P, dyn DynScopedService<P::Family> + Send + Sync + 'a>
    where
        for<'rpc> T: Service<<P::Family as RequestAllocFamily>::Alloc<'rpc>>,
        T: Send + Sync + 'a,
    {
        self.into_router().add_service(service)
    }

    /// Attaches an optional first `Send + Sync` routed service.
    ///
    /// When `None`, no service entry is added.
    pub fn add_optional_service<T>(
        self,
        service: Option<T>,
    ) -> ServerRouter<P, dyn DynScopedService<P::Family> + Send + Sync + 'a>
    where
        for<'rpc> T: Service<<P::Family as RequestAllocFamily>::Alloc<'rpc>>,
        T: Send + Sync + 'a,
    {
        self.into_router().add_optional_service(service)
    }
}

impl<'a, P> ServerBuilder<P, dyn DynScopedService<P::Family> + 'a>
where
    P: RequestAllocProvider,
{
    /// Switches back to cloning a single allocator value (`A`) for each request
    /// decode, preserving `!Send` (`local`) service storage.
    pub fn request_allocator<'b, A>(
        self,
        request_alloc: A,
    ) -> ServerBuilder<A, dyn DynService<A> + 'b>
    where
        A: Allocator + Clone + 'b,
    {
        ServerBuilder {
            request_alloc,
            max_decoding_message_size: self.max_decoding_message_size,
            max_encoding_message_size: self.max_encoding_message_size,
            _service: PhantomData,
        }
    }

    /// Replaces the per-RPC request allocator provider, preserving `!Send`
    /// (`local`) service storage.
    pub fn request_allocator_provider<'b, P2>(
        self,
        provider: P2,
    ) -> ServerBuilder<P2, dyn DynScopedService<P2::Family> + 'b>
    where
        P2: RequestAllocProvider,
    {
        ServerBuilder {
            request_alloc: provider,
            max_decoding_message_size: self.max_decoding_message_size,
            max_encoding_message_size: self.max_encoding_message_size,
            _service: PhantomData,
        }
    }

    /// Attaches the first local (`!Send` / `!Sync` allowed) routed service and
    /// returns a [`ServerRouter`].
    pub fn add_service<T>(self, service: T) -> ServerRouter<P, dyn DynScopedService<P::Family> + 'a>
    where
        for<'rpc> T: Service<<P::Family as RequestAllocFamily>::Alloc<'rpc>>,
        T: 'a,
    {
        self.into_router().add_service(service)
    }

    /// Attaches an optional first local (`!Send` / `!Sync` allowed) routed
    /// service.
    ///
    /// When `None`, no service entry is added.
    pub fn add_optional_service<T>(
        self,
        service: Option<T>,
    ) -> ServerRouter<P, dyn DynScopedService<P::Family> + 'a>
    where
        for<'rpc> T: Service<<P::Family as RequestAllocFamily>::Alloc<'rpc>>,
        T: 'a,
    {
        self.into_router().add_optional_service(service)
    }
}

impl<P, S: ?Sized> ServerBuilder<P, S> {
    /// Sets the maximum inbound gRPC message payload size accepted by the
    /// server (defaults to [`DEFAULT_MAX_DECODING_MESSAGE_SIZE`]).
    pub fn max_decoding_message_size(mut self, limit: usize) -> Self {
        self.max_decoding_message_size = limit;
        self
    }

    /// Sets the maximum outbound gRPC message payload size encoded by the
    /// server (defaults to [`DEFAULT_MAX_ENCODING_MESSAGE_SIZE`]).
    pub fn max_encoding_message_size(mut self, limit: usize) -> Self {
        self.max_encoding_message_size = limit;
        self
    }

    /// Transitions into an empty [`ServerRouter`] without registering a service yet.
    ///
    /// Useful when registering a dynamic number of services in a loop.
    pub fn into_router(self) -> ServerRouter<P, S> {
        ServerRouter {
            request_alloc: self.request_alloc,
            services: Vec::new(),
            max_decoding_message_size: self.max_decoding_message_size,
            max_encoding_message_size: self.max_encoding_message_size,
        }
    }
}

/// Multi-service server builder storing boxed [`DynService`] or
/// [`DynScopedService`] entries.
///
/// Returned by [`ServerBuilder::add_service`], [`ServerBuilder::add_optional_service`], or
/// [`ServerBuilder::into_router`]. Adding services keeps the same `ServerRouter<P, S>`
/// type, so conditional registration and loops work directly.
pub struct ServerRouter<P = Global, S: ?Sized = dyn DynService<Global> + Send + Sync> {
    request_alloc: P,
    services: Vec<Box<S>>,
    max_decoding_message_size: usize,
    max_encoding_message_size: usize,
}

impl<P, S: ?Sized> fmt::Debug for ServerRouter<P, S>
where
    P: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerRouter")
            .field("request_alloc", &self.request_alloc)
            .field("service_count", &self.services.len())
            .field("max_decoding_message_size", &self.max_decoding_message_size)
            .field("max_encoding_message_size", &self.max_encoding_message_size)
            .finish()
    }
}

impl<P, S: ?Sized> ServerRouter<P, S> {
    /// Returns the number of registered services.
    pub fn service_count(&self) -> usize {
        self.services.len()
    }

    /// Sets the maximum inbound gRPC message payload size accepted by the
    /// server (defaults to [`DEFAULT_MAX_DECODING_MESSAGE_SIZE`]).
    pub fn max_decoding_message_size(mut self, limit: usize) -> Self {
        self.max_decoding_message_size = limit;
        self
    }

    /// Sets the maximum outbound gRPC message payload size encoded by the
    /// server (defaults to [`DEFAULT_MAX_ENCODING_MESSAGE_SIZE`]).
    pub fn max_encoding_message_size(mut self, limit: usize) -> Self {
        self.max_encoding_message_size = limit;
        self
    }
}

impl<'a, AReq> ServerRouter<AReq, dyn DynService<AReq> + Send + Sync + 'a>
where
    AReq: Allocator + Clone + 'a,
{
    /// Registers an additional `Send + Sync` routed service in registration
    /// order.
    ///
    /// If two services match the same `:path`, the earlier registration wins.
    pub fn add_service<T>(mut self, service: T) -> Self
    where
        T: Service<AReq> + Send + Sync + 'a,
    {
        self.services.push(Box::new(service));
        self
    }

    /// Registers an optional `Send + Sync` routed service if `Some`.
    pub fn add_optional_service<T>(mut self, service: Option<T>) -> Self
    where
        T: Service<AReq> + Send + Sync + 'a,
    {
        if let Some(service) = service {
            self.services.push(Box::new(service));
        }
        self
    }
}

impl<'a, AReq> ServerRouter<AReq, dyn DynService<AReq> + 'a>
where
    AReq: Allocator + Clone + 'a,
{
    /// Registers an additional local (`!Send` / `!Sync` allowed) routed service
    /// in registration order.
    ///
    /// If two services match the same `:path`, the earlier registration wins.
    pub fn add_service<T>(mut self, service: T) -> Self
    where
        T: Service<AReq> + 'a,
    {
        self.services.push(Box::new(service));
        self
    }

    /// Registers an optional local (`!Send` / `!Sync` allowed) routed service
    /// if `Some`.
    pub fn add_optional_service<T>(mut self, service: Option<T>) -> Self
    where
        T: Service<AReq> + 'a,
    {
        if let Some(service) = service {
            self.services.push(Box::new(service));
        }
        self
    }
}

impl<'a, P> ServerRouter<P, dyn DynScopedService<P::Family> + Send + Sync + 'a>
where
    P: RequestAllocProvider,
{
    /// Registers an additional `Send + Sync` routed service in registration
    /// order.
    ///
    /// If two services match the same `:path`, the earlier registration wins.
    pub fn add_service<T>(mut self, service: T) -> Self
    where
        for<'rpc> T: Service<<P::Family as RequestAllocFamily>::Alloc<'rpc>>,
        T: Send + Sync + 'a,
    {
        self.services.push(Box::new(service));
        self
    }

    /// Registers an optional `Send + Sync` routed service if `Some`.
    pub fn add_optional_service<T>(mut self, service: Option<T>) -> Self
    where
        for<'rpc> T: Service<<P::Family as RequestAllocFamily>::Alloc<'rpc>>,
        T: Send + Sync + 'a,
    {
        if let Some(service) = service {
            self.services.push(Box::new(service));
        }
        self
    }
}

impl<'a, P> ServerRouter<P, dyn DynScopedService<P::Family> + 'a>
where
    P: RequestAllocProvider,
{
    /// Registers an additional local (`!Send` / `!Sync` allowed) routed service
    /// in registration order.
    ///
    /// If two services match the same `:path`, the earlier registration wins.
    pub fn add_service<T>(mut self, service: T) -> Self
    where
        for<'rpc> T: Service<<P::Family as RequestAllocFamily>::Alloc<'rpc>>,
        T: 'a,
    {
        self.services.push(Box::new(service));
        self
    }

    /// Registers an optional local (`!Send` / `!Sync` allowed) routed service
    /// if `Some`.
    pub fn add_optional_service<T>(mut self, service: Option<T>) -> Self
    where
        for<'rpc> T: Service<<P::Family as RequestAllocFamily>::Alloc<'rpc>>,
        T: 'a,
    {
        if let Some(service) = service {
            self.services.push(Box::new(service));
        }
        self
    }
}

impl<P, S: ?Sized> ServerRouter<P, S>
where
    S: DispatchService<P>,
{
    /// Finishes the router into a [`Server`].
    pub fn build(self) -> Server<P, S> {
        Server {
            request_alloc: self.request_alloc,
            services: self.services,
            max_decoding_message_size: self.max_decoding_message_size,
            max_encoding_message_size: self.max_encoding_message_size,
        }
    }
}

/// gRPC server value: request allocator (or [`RequestAllocProvider`]) +
/// registered services (`Vec<Box<S>>`).
///
/// The unsized parameter `S` defaults to `dyn DynService<Global> + Send + Sync`,
/// making `Server<Global>` automatically `Send + Sync + 'static`. Servers built
/// with [`ServerBuilder::request_allocator_provider`] use
/// `dyn DynScopedService<P::Family> + Send + Sync` (or
/// `dyn DynScopedService<P::Family> + 'a` after [`ServerBuilder::local`]).
/// Servers built with [`ServerBuilder::local`] host `!Send` services and bump
/// allocators without `Arc` or `Rc` overhead.
///
/// Live HTTP/2 dispatches through `h2::serve*`, `h2::serve_listener*`,
/// `h2::serve_connection*`, or `h2::serve_io*` (all driving
/// [`dispatch`](Self::dispatch)). [`serve`](Self::serve) /
/// [`handle`](Self::handle) are buffered helpers for in-memory tests: they feed
/// a complete request body into that same open-stream dispatch path.
pub struct Server<P = Global, S: ?Sized = dyn DynService<Global> + Send + Sync> {
    request_alloc: P,
    services: Vec<Box<S>>,
    max_decoding_message_size: usize,
    max_encoding_message_size: usize,
}

impl<P, S: ?Sized> fmt::Debug for Server<P, S>
where
    P: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Server")
            .field("request_alloc", &self.request_alloc)
            .field("service_count", &self.services.len())
            .field("max_decoding_message_size", &self.max_decoding_message_size)
            .field("max_encoding_message_size", &self.max_encoding_message_size)
            .finish()
    }
}

impl Server<Global> {
    /// Starts a [`ServerBuilder`] using [`Global`] and `Send + Sync` service storage.
    pub fn builder<'a>() -> ServerBuilder<Global, dyn DynService<Global> + Send + Sync + 'a> {
        ServerBuilder::new()
    }

    /// Creates a [`Server`] with one `Send + Sync + 'static` service using the
    /// [`Global`] request allocator and default settings.
    pub fn new<T>(service: T) -> Self
    where
        T: Service<Global> + Send + Sync + 'static,
    {
        Server::builder().add_service(service).build()
    }
}

impl<P, S: ?Sized> Server<P, S> {
    /// Returns the number of registered services.
    pub fn service_count(&self) -> usize {
        self.services.len()
    }

    /// Returns the maximum inbound gRPC message payload size for this server.
    pub fn max_decoding_message_size(&self) -> usize {
        self.max_decoding_message_size
    }

    /// Returns the maximum outbound gRPC message payload size for this server.
    pub fn max_encoding_message_size(&self) -> usize {
        self.max_encoding_message_size
    }
}

impl<AReq, S: ?Sized> Server<AReq, S>
where
    AReq: Allocator + Clone,
{
    /// Clone of the request allocator configured on the builder.
    pub fn request_allocator(&self) -> AReq {
        self.request_alloc.clone()
    }
}

impl<P, S: ?Sized> Server<P, S>
where
    P: RequestAllocProvider,
{
    /// Borrow of the per-RPC request allocator provider configured on the builder.
    pub fn request_allocator_provider(&self) -> &P {
        &self.request_alloc
    }
}

impl<P, S: ?Sized> Server<P, S>
where
    S: DispatchService<P>,
{
    /// Dispatches one open RPC to the first registered service whose
    /// [`DispatchService::handles_path`] returns `true`, or replies
    /// `Unimplemented`.
    ///
    /// Custom transports pass an inbound [`ByteChunkStream`] and a
    /// [`ResponseWriter`] implementation directly to drive the same dispatch
    /// path used by `h2` and [`handle`](Self::handle).
    ///
    /// Unless `chunks` already has an explicit override set via
    /// [`ByteChunkStream::with_max_decoding_message_size`], this applies
    /// [`self.max_decoding_message_size()`](Self::max_decoding_message_size).
    /// Outbound messages are also capped by
    /// [`self.max_encoding_message_size()`](Self::max_encoding_message_size)
    /// (tightened against the writer's own limit when both are set).
    pub async fn dispatch<'a>(
        &'a self,
        path: &'a str,
        metadata: Metadata,
        mut chunks: ByteChunkStream,
        writer: Box<dyn ResponseWriter + 'a>,
    ) -> Result<(), Status> {
        chunks.apply_default_max_decoding_message_size(self.max_decoding_message_size);
        for service in &self.services {
            if service.handles_path(path) {
                let writer = if self.max_encoding_message_size == DEFAULT_MAX_ENCODING_MESSAGE_SIZE
                {
                    writer
                } else {
                    Box::new(LimitedResponseWriter {
                        inner: writer,
                        max_encoding_message_size: self.max_encoding_message_size,
                    })
                };
                return service
                    .dispatch(&self.request_alloc, path, metadata, chunks, writer)
                    .await;
            }
        }
        invoke_unimplemented(path, writer).await
    }

    /// Dispatch one inbound RPC over [`BufferedIncoming`] for mock transports.
    ///
    /// Blocks the current OS thread via [`handle`](Self::handle) (no async
    /// reactor), feeds the complete body into the open-stream dispatcher, then
    /// writes the accumulated [`CallOutcome`]. Live HTTP/2 does not use this
    /// path.
    pub fn serve<I>(&self, incoming: I) -> Result<(), I::Error>
    where
        I: BufferedIncoming,
    {
        let outcome = self.handle(
            incoming.path(),
            incoming.metadata().clone(),
            incoming.body(),
        );
        incoming.respond(outcome)
    }

    /// Buffered test helper: complete request frame in, [`CallOutcome`] out.
    ///
    /// Runs [`dispatch`](Self::dispatch) to completion by blocking the current
    /// OS thread with an internal thread-park executor (no async reactor).
    /// Prefer live `h2` (`h2::serve*`, `h2::serve_listener*`,
    /// `h2::serve_connection*`, `h2::serve_io*`) for incremental I/O.
    pub fn handle(&self, path: &str, metadata: Metadata, framed_request: &[u8]) -> CallOutcome {
        let (tx, chunks) = byte_chunk_channel();
        if !framed_request.is_empty() {
            let _ = tx.send_chunk(Bytes::copy_from_slice(framed_request));
        }
        tx.close();

        let shared = Rc::new(RefCell::new(OutcomeWriter::new()));
        let writer: Box<dyn ResponseWriter> = Box::new(SharedOutcomeWriter {
            inner: Rc::clone(&shared),
        });
        let fut = self.dispatch(path, metadata, chunks, writer);
        let _ = block_on(fut);
        match Rc::try_unwrap(shared) {
            Ok(cell) => cell.into_inner().into_outcome(),
            Err(shared) => shared.borrow().clone_outcome(),
        }
    }
}

struct LimitedResponseWriter<'a> {
    inner: Box<dyn ResponseWriter + 'a>,
    max_encoding_message_size: usize,
}

impl ResponseWriter for LimitedResponseWriter<'_> {
    fn max_encoding_message_size(&self) -> usize {
        self.inner
            .max_encoding_message_size()
            .min(self.max_encoding_message_size)
    }

    fn send_headers(&mut self, metadata: &Metadata) -> Result<(), Status> {
        self.inner.send_headers(metadata)
    }

    fn send_framed_bytes(&mut self, framed: Bytes) -> ResponseWriteFuture<'_> {
        self.inner.send_framed_bytes(framed)
    }

    fn send_status(&mut self, status: &Status) -> Result<(), Status> {
        self.inner.send_status(status)
    }
}

#[derive(Clone)]
struct SharedOutcomeWriter {
    inner: Rc<RefCell<OutcomeWriter>>,
}

impl ResponseWriter for SharedOutcomeWriter {
    fn max_encoding_message_size(&self) -> usize {
        self.inner.borrow().max_encoding_message_size()
    }

    fn send_headers(&mut self, metadata: &Metadata) -> Result<(), Status> {
        self.inner.borrow_mut().send_headers(metadata)
    }

    fn send_message_payload<'a>(
        &'a mut self,
        protobuf_payload: &'a [u8],
    ) -> ResponseWriteFuture<'a> {
        grpc_write::ready(self.inner.borrow_mut().push_message(protobuf_payload))
    }

    fn send_framed_bytes(&mut self, framed: Bytes) -> ResponseWriteFuture<'_> {
        grpc_write::ready(self.inner.borrow_mut().push_framed(framed))
    }

    fn send_status(&mut self, status: &Status) -> Result<(), Status> {
        self.inner.borrow_mut().send_status(status)
    }
}

#[cfg(test)]
mod tests {
    use super::{LimitedResponseWriter, Server};
    use crate::alloc_pool::ArenaPool;
    use crate::block_on::block_on;
    use crate::frame::DEFAULT_MAX_ENCODING_MESSAGE_SIZE;
    use crate::grpc_write::{self, ResponseWriteFuture, ResponseWriter};
    use crate::metadata::Metadata;
    use crate::status::{Code, Status};
    use ::allocator_api2::alloc::Global;
    use ::bumpalo::Bump;
    use ::bytes::Bytes;
    use ::std::boxed::Box;
    use ::std::cell::Cell;
    use ::std::rc::Rc;
    use ::std::sync::Arc;

    #[test]
    fn builder_and_router_propagate_max_encoding_message_size() {
        let pool_a = Arc::new(ArenaPool::new(Bump::new, Bump::reset));
        let pool_b = Arc::new(ArenaPool::new(Bump::new, Bump::reset));

        let b1 = Server::builder().max_encoding_message_size(123);
        assert!(format!("{b1:?}").contains("max_encoding_message_size: 123"));
        let b2 = b1.clone();
        assert_eq!(b2.into_router().build().max_encoding_message_size(), 123);

        let server = b1
            .request_allocator(Global)
            .request_allocator_provider(Arc::clone(&pool_a))
            .request_allocator_provider(Arc::clone(&pool_b))
            .request_allocator(Global)
            .local()
            .request_allocator(Global)
            .request_allocator_provider(Arc::clone(&pool_a))
            .request_allocator_provider(Arc::clone(&pool_b))
            .request_allocator(Global)
            .into_router()
            .build();
        assert_eq!(server.max_encoding_message_size(), 123);
        assert!(format!("{server:?}").contains("max_encoding_message_size: 123"));

        let scoped_local = Server::builder()
            .max_encoding_message_size(456)
            .request_allocator_provider(Arc::clone(&pool_a))
            .local()
            .into_router();
        assert!(format!("{scoped_local:?}").contains("max_encoding_message_size: 456"));
        assert_eq!(
            scoped_local
                .max_encoding_message_size(789)
                .build()
                .max_encoding_message_size(),
            789
        );

        assert_eq!(
            Server::builder()
                .into_router()
                .build()
                .max_encoding_message_size(),
            DEFAULT_MAX_ENCODING_MESSAGE_SIZE
        );

        let router = super::ServerBuilder::new().into_router();
        assert_eq!(router.service_count(), 0);
        let default_router = super::ServerBuilder::default().into_router();
        assert_eq!(default_router.service_count(), 0);
        assert_eq!(
            default_router.build().max_encoding_message_size(),
            DEFAULT_MAX_ENCODING_MESSAGE_SIZE
        );
    }

    struct InnerWriter {
        limit: usize,
        framed_calls: Rc<Cell<usize>>,
    }

    impl ResponseWriter for InnerWriter {
        fn max_encoding_message_size(&self) -> usize {
            self.limit
        }

        fn send_headers(&mut self, _metadata: &Metadata) -> Result<(), Status> {
            Ok(())
        }

        fn send_framed_bytes(&mut self, _framed: Bytes) -> ResponseWriteFuture<'_> {
            self.framed_calls.set(self.framed_calls.get() + 1);
            grpc_write::ready(Ok(()))
        }

        fn send_status(&mut self, _status: &Status) -> Result<(), Status> {
            Ok(())
        }
    }

    #[test]
    fn limited_response_writer_takes_min_and_skips_inner_on_error() {
        let calls = Rc::new(Cell::new(0));
        let mut writer = LimitedResponseWriter {
            inner: Box::new(InnerWriter {
                limit: 10,
                framed_calls: Rc::clone(&calls),
            }),
            max_encoding_message_size: 4,
        };
        assert_eq!(writer.max_encoding_message_size(), 4);

        let err = block_on(writer.send_message_payload(b"12345"))
            .expect_err("5 bytes exceeds effective limit 4");
        assert_eq!(err.code(), Code::ResourceExhausted);
        assert_eq!(calls.get(), 0);

        block_on(writer.send_message_payload(b"1234")).expect("4 bytes fits effective limit 4");
        assert_eq!(calls.get(), 1);

        let calls_tighter_inner = Rc::new(Cell::new(0));
        let writer_tighter_inner = LimitedResponseWriter {
            inner: Box::new(InnerWriter {
                limit: 3,
                framed_calls: Rc::clone(&calls_tighter_inner),
            }),
            max_encoding_message_size: 10,
        };
        assert_eq!(writer_tighter_inner.max_encoding_message_size(), 3);
    }
}
