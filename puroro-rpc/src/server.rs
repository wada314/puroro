//! Type-state server builder and buffered test helpers over [`RoutedService::call`].

use crate::byte_chunks::byte_chunk_channel;
use crate::frame::DEFAULT_MAX_DECODING_MESSAGE_SIZE;
use crate::grpc_write::{self, GrpcWrite, GrpcWriteFuture};
use crate::metadata::Metadata;
use crate::outcome_write::OutcomeWriter;
use crate::service::RoutedService;
use crate::status::Status;
use crate::transport::UnaryIncoming;
use crate::unary::UnaryOutcome;
use ::allocator_api2::alloc::Allocator;
use ::bytes::Bytes;
use ::std::cell::RefCell;
use ::std::rc::Rc;

/// Builds a [`Server`].
///
/// Chain: [`Server::builder`] → [`request_allocator`](Builder::request_allocator)
/// → [`add_service`](Builder::add_service) → [`build`](Builder::build).
/// `AReq = ()` and `S = ()` are type-state markers only (neither is an
/// [`Allocator`] / service) until those steps run.
#[derive(Debug, Clone)]
pub struct Builder<AReq, S = ()> {
    request_alloc: AReq,
    service: S,
    max_decoding_message_size: usize,
}

impl Builder<(), ()> {
    pub(crate) fn new() -> Self {
        Self {
            request_alloc: (),
            service: (),
            max_decoding_message_size: DEFAULT_MAX_DECODING_MESSAGE_SIZE,
        }
    }

    /// Sets the allocator cloned for each request decode (`AReq`).
    pub fn request_allocator<AReq>(self, request_alloc: AReq) -> Builder<AReq, ()>
    where
        AReq: Allocator + Clone,
    {
        Builder {
            request_alloc,
            service: (),
            max_decoding_message_size: self.max_decoding_message_size,
        }
    }
}

impl<AReq> Builder<AReq, ()>
where
    AReq: Allocator + Clone,
{
    /// Attaches a routed service implementation (does not finish the builder).
    pub fn add_service<S>(self, service: S) -> Builder<AReq, S> {
        Builder {
            request_alloc: self.request_alloc,
            service,
            max_decoding_message_size: self.max_decoding_message_size,
        }
    }
}

impl<AReq, S> Builder<AReq, S> {
    /// Sets the maximum inbound gRPC message payload size accepted by the
    /// server (defaults to [`DEFAULT_MAX_DECODING_MESSAGE_SIZE`]).
    pub fn max_decoding_message_size(mut self, limit: usize) -> Self {
        self.max_decoding_message_size = limit;
        self
    }
}

impl<AReq, S> Builder<AReq, S>
where
    AReq: Allocator + Clone,
    S: RoutedService<AReq>,
{
    /// Finishes the builder into a [`Server`].
    pub fn build(self) -> Server<AReq, S> {
        Server {
            request_alloc: self.request_alloc,
            service: self.service,
            max_decoding_message_size: self.max_decoding_message_size,
        }
    }
}

/// gRPC server value: shared request allocator + one routed service.
///
/// Live HTTP/2 uses [`RoutedService::call`] directly. [`serve`](Self::serve) /
/// [`handle`](Self::handle) are buffered helpers for in-memory tests: they feed
/// a complete request body into that same open-stream entry.
#[derive(Debug, Clone)]
pub struct Server<AReq, S> {
    request_alloc: AReq,
    service: S,
    max_decoding_message_size: usize,
}

impl Server<(), ()> {
    pub fn builder() -> Builder<(), ()> {
        Builder::new()
    }
}

impl<AReq, S> Server<AReq, S> {
    /// Borrow the registered service.
    pub fn service(&self) -> &S {
        &self.service
    }

    /// Returns the maximum inbound gRPC message payload size for this server.
    pub fn max_decoding_message_size(&self) -> usize {
        self.max_decoding_message_size
    }
}

impl<AReq, S> Server<AReq, S>
where
    AReq: Allocator + Clone,
{
    /// Clone of the request allocator configured on the builder.
    pub fn request_allocator(&self) -> AReq {
        self.request_alloc.clone()
    }
}

impl<AReq, S> Server<AReq, S>
where
    AReq: Allocator + Clone,
    S: RoutedService<AReq>,
{
    /// Dispatch one inbound RPC over [`UnaryIncoming`] for mock transports.
    ///
    /// Feeds the complete body into [`RoutedService::call`], then writes the
    /// accumulated [`UnaryOutcome`]. Live HTTP/2 does not use this path.
    pub fn serve<I>(&self, incoming: I) -> Result<(), I::Error>
    where
        I: UnaryIncoming,
    {
        let outcome = self.handle(
            incoming.path(),
            incoming.metadata().clone(),
            incoming.body(),
        );
        incoming.respond(outcome)
    }

    /// Buffered test helper: complete request frame in, [`UnaryOutcome`] out.
    ///
    /// Runs [`RoutedService::call`] to completion via
    /// [`futures_executor::block_on`]. Prefer live `h2` for incremental I/O.
    pub fn handle(&self, path: &str, metadata: Metadata, framed_request: &[u8]) -> UnaryOutcome {
        let (tx, chunks) = byte_chunk_channel();
        let chunks = chunks.with_max_decoding_message_size(self.max_decoding_message_size);
        if !framed_request.is_empty() {
            let _ = tx.send_chunk(Bytes::copy_from_slice(framed_request));
        }
        tx.close();

        let shared = Rc::new(RefCell::new(OutcomeWriter::new()));
        let writer: Box<dyn GrpcWrite> = Box::new(SharedOutcomeWriter {
            inner: Rc::clone(&shared),
        });
        let fut = self
            .service
            .call(path, self.request_alloc.clone(), metadata, chunks, writer);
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

impl GrpcWrite for SharedOutcomeWriter {
    fn send_headers(&mut self, metadata: &Metadata) -> Result<(), Status> {
        self.inner.borrow_mut().send_headers(metadata)
    }

    fn send_message_payload<'a>(&'a mut self, protobuf_payload: &'a [u8]) -> GrpcWriteFuture<'a> {
        grpc_write::ready(self.inner.borrow_mut().push_message(protobuf_payload))
    }

    fn send_framed_bytes<'a>(&'a mut self, framed: &'a [u8]) -> GrpcWriteFuture<'a> {
        grpc_write::ready(self.inner.borrow_mut().push_framed(framed))
    }

    fn send_status(&mut self, status: &Status) -> Result<(), Status> {
        self.inner.borrow_mut().send_status(status)
    }
}
