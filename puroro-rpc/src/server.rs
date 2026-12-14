//! Multi-service server builder, router, and buffered test helpers over [`DynService`].

use crate::byte_chunks::{ByteChunkStream, byte_chunk_channel};
use crate::frame::DEFAULT_MAX_DECODING_MESSAGE_SIZE;
use crate::grpc_write::{self, ResponseWriteFuture, ResponseWriter};
use crate::metadata::Metadata;
use crate::outcome_write::OutcomeWriter;
use crate::service::{DynService, Service, invoke_unimplemented};
use crate::status::Status;
use crate::transport::BufferedIncoming;
use crate::unary::CallOutcome;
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
/// Call [`request_allocator`](ServerBuilder::request_allocator) to use a custom
/// allocator such as `&Bump`, and call [`local`](ServerBuilder::local) when
/// registering `!Send` or `!Sync` services.
///
/// Calling [`add_service`](ServerBuilder::add_service),
/// [`add_optional_service`](ServerBuilder::add_optional_service), or
/// [`into_router`](ServerBuilder::into_router) transitions into a [`ServerRouter`], whose
/// static type does not change as more services are added (so `if` branches and
/// `for` loops work directly).
pub struct ServerBuilder<AReq = Global, S: ?Sized = dyn DynService<Global> + Send + Sync> {
    request_alloc: AReq,
    max_decoding_message_size: usize,
    _service: PhantomData<fn() -> Box<S>>,
}

impl<AReq, S: ?Sized> fmt::Debug for ServerBuilder<AReq, S>
where
    AReq: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerBuilder")
            .field("request_alloc", &self.request_alloc)
            .field("max_decoding_message_size", &self.max_decoding_message_size)
            .finish()
    }
}

impl<AReq, S: ?Sized> Clone for ServerBuilder<AReq, S>
where
    AReq: Clone,
{
    fn clone(&self) -> Self {
        Self {
            request_alloc: self.request_alloc.clone(),
            max_decoding_message_size: self.max_decoding_message_size,
            _service: PhantomData,
        }
    }
}

impl<'a> ServerBuilder<Global, dyn DynService<Global> + Send + Sync + 'a> {
    pub(crate) fn new() -> Self {
        Self {
            request_alloc: Global,
            max_decoding_message_size: DEFAULT_MAX_DECODING_MESSAGE_SIZE,
            _service: PhantomData,
        }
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

impl<AReq, S: ?Sized> ServerBuilder<AReq, S> {
    /// Sets the maximum inbound gRPC message payload size accepted by the
    /// server (defaults to [`DEFAULT_MAX_DECODING_MESSAGE_SIZE`]).
    pub fn max_decoding_message_size(mut self, limit: usize) -> Self {
        self.max_decoding_message_size = limit;
        self
    }

    /// Transitions into an empty [`ServerRouter`] without registering a service yet.
    ///
    /// Useful when registering a dynamic number of services in a loop.
    pub fn into_router(self) -> ServerRouter<AReq, S> {
        ServerRouter {
            request_alloc: self.request_alloc,
            services: Vec::new(),
            max_decoding_message_size: self.max_decoding_message_size,
        }
    }
}

/// Multi-service server builder storing boxed [`DynService`] entries.
///
/// Returned by [`ServerBuilder::add_service`], [`ServerBuilder::add_optional_service`], or
/// [`ServerBuilder::into_router`]. Adding services keeps the same `ServerRouter<AReq, S>`
/// type, so conditional registration and loops work directly.
pub struct ServerRouter<AReq = Global, S: ?Sized = dyn DynService<Global> + Send + Sync> {
    request_alloc: AReq,
    services: Vec<Box<S>>,
    max_decoding_message_size: usize,
}

impl<AReq, S: ?Sized> fmt::Debug for ServerRouter<AReq, S>
where
    AReq: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerRouter")
            .field("request_alloc", &self.request_alloc)
            .field("service_count", &self.services.len())
            .field("max_decoding_message_size", &self.max_decoding_message_size)
            .finish()
    }
}

impl<AReq, S: ?Sized> ServerRouter<AReq, S> {
    /// Sets the maximum inbound gRPC message payload size accepted by the
    /// server (defaults to [`DEFAULT_MAX_DECODING_MESSAGE_SIZE`]).
    pub fn max_decoding_message_size(mut self, limit: usize) -> Self {
        self.max_decoding_message_size = limit;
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

impl<AReq, S: ?Sized> ServerRouter<AReq, S>
where
    AReq: Allocator + Clone,
    S: DynService<AReq>,
{
    /// Finishes the router into a [`Server`].
    pub fn build(self) -> Server<AReq, S> {
        Server {
            request_alloc: self.request_alloc,
            services: self.services,
            max_decoding_message_size: self.max_decoding_message_size,
        }
    }
}

/// gRPC server value: shared request allocator + registered services (`Vec<Box<S>>`).
///
/// The unsized parameter `S` defaults to `dyn DynService<AReq> + Send + Sync`,
/// making `Server<Global>` automatically `Send + Sync + 'static`. Servers built
/// with [`ServerBuilder::local`] use `S = dyn DynService<AReq> + 'a` to host `!Send`
/// services and bump allocators without `Arc` or `Rc` overhead.
///
/// Live HTTP/2 dispatches through `h2::serve` or `h2::serve_connection`.
/// [`serve`](Self::serve) / [`handle`](Self::handle) are buffered helpers for
/// in-memory tests: they feed a complete request body into that same
/// open-stream dispatch path.
pub struct Server<AReq = Global, S: ?Sized = dyn DynService<Global> + Send + Sync> {
    request_alloc: AReq,
    services: Vec<Box<S>>,
    max_decoding_message_size: usize,
}

impl<AReq, S: ?Sized> fmt::Debug for Server<AReq, S>
where
    AReq: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Server")
            .field("request_alloc", &self.request_alloc)
            .field("service_count", &self.services.len())
            .field("max_decoding_message_size", &self.max_decoding_message_size)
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

impl<AReq, S: ?Sized> Server<AReq, S> {
    /// Returns the number of registered services.
    pub fn service_count(&self) -> usize {
        self.services.len()
    }

    /// Returns the maximum inbound gRPC message payload size for this server.
    pub fn max_decoding_message_size(&self) -> usize {
        self.max_decoding_message_size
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

impl<AReq, S: ?Sized> Server<AReq, S>
where
    AReq: Allocator + Clone,
    S: DynService<AReq>,
{
    /// Dispatch one open RPC to the first registered service whose
    /// [`DynService::handles_path`] returns `true`, or reply `Unimplemented`.
    pub(crate) async fn dispatch<'a>(
        &'a self,
        path: &'a str,
        metadata: Metadata,
        chunks: ByteChunkStream,
        writer: Box<dyn ResponseWriter + 'a>,
    ) -> Result<(), Status>
    where
        AReq: 'a,
    {
        for service in &self.services {
            if service.handles_path(path) {
                return service
                    .call(path, self.request_alloc.clone(), metadata, chunks, writer)
                    .await;
            }
        }
        invoke_unimplemented(path, writer).await
    }

    /// Dispatch one inbound RPC over [`BufferedIncoming`] for mock transports.
    ///
    /// Feeds the complete body into the open-stream dispatcher, then writes the
    /// accumulated [`CallOutcome`]. Live HTTP/2 does not use this path.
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
    /// Runs the open-stream dispatcher to completion via
    /// [`futures_executor::block_on`]. Prefer live `h2` for incremental I/O.
    pub fn handle(&self, path: &str, metadata: Metadata, framed_request: &[u8]) -> CallOutcome {
        let (tx, chunks) = byte_chunk_channel();
        let chunks = chunks.with_max_decoding_message_size(self.max_decoding_message_size);
        if !framed_request.is_empty() {
            let _ = tx.send_chunk(Bytes::copy_from_slice(framed_request));
        }
        tx.close();

        let shared = Rc::new(RefCell::new(OutcomeWriter::new()));
        let writer: Box<dyn ResponseWriter> = Box::new(SharedOutcomeWriter {
            inner: Rc::clone(&shared),
        });
        let fut = self.dispatch(path, metadata, chunks, writer);
        let _ = ::futures_executor::block_on(fut);
        match Rc::try_unwrap(shared) {
            Ok(cell) => cell.into_inner().into_outcome(),
            Err(shared) => shared.borrow().clone_outcome(),
        }
    }
}

#[derive(Clone)]
struct SharedOutcomeWriter {
    inner: Rc<RefCell<OutcomeWriter>>,
}

impl ResponseWriter for SharedOutcomeWriter {
    fn send_headers(&mut self, metadata: &Metadata) -> Result<(), Status> {
        self.inner.borrow_mut().send_headers(metadata)
    }

    fn send_message_payload<'a>(
        &'a mut self,
        protobuf_payload: &'a [u8],
    ) -> ResponseWriteFuture<'a> {
        grpc_write::ready(self.inner.borrow_mut().push_message(protobuf_payload))
    }

    fn send_framed_bytes<'a>(&'a mut self, framed: &'a [u8]) -> ResponseWriteFuture<'a> {
        grpc_write::ready(self.inner.borrow_mut().push_framed(framed))
    }

    fn send_status(&mut self, status: &Status) -> Result<(), Status> {
        self.inner.borrow_mut().send_status(status)
    }
}
