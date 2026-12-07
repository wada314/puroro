//! Type-state server builder and sync unary dispatch over the transport surface.

use crate::metadata::Metadata;
use crate::service::RoutedService;
use crate::transport::UnaryIncoming;
use crate::unary::UnaryOutcome;
use ::allocator_api2::alloc::Allocator;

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
}

impl Builder<(), ()> {
    pub(crate) fn new() -> Self {
        Self {
            request_alloc: (),
            service: (),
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
        }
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
        }
    }
}

/// Sync gRPC server value: shared request allocator + one routed service.
///
/// Core entry is [`serve`](Self::serve) / [`handle`](Self::handle)
/// over an abstract inbound HTTP stream ([`UnaryIncoming`]). TCP listen/dial
/// belongs in feature `h2`, not on this type.
#[derive(Debug, Clone)]
pub struct Server<AReq, S> {
    request_alloc: AReq,
    service: S,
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
    /// Dispatch one inbound RPC over [`UnaryIncoming`]: route by path, then
    /// write the [`UnaryOutcome`] (including trailers).
    ///
    /// Covers unary and buffered server-streaming for mock transports. Live
    /// HTTP/2 uses [`RoutedService::drive`] via feature `h2` instead.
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

    /// Handles one RPC for `path` over a complete uncompressed gRPC request frame.
    ///
    /// Prefer [`serve`](Self::serve) when the caller owns an
    /// [`UnaryIncoming`] that can write the response. This method remains for
    /// buffered / mock tests that only need the [`UnaryOutcome`] value.
    pub fn handle(&self, path: &str, metadata: Metadata, framed_request: &[u8]) -> UnaryOutcome {
        self.service
            .call(path, self.request_alloc.clone(), metadata, framed_request)
    }
}
