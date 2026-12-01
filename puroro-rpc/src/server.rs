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
/// Core entry is [`serve_unary`](Self::serve_unary) / [`handle_unary`](Self::handle_unary)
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
    S: RoutedService<AReq>,
{
    /// Dispatch one inbound unary HTTP stream: decode with `AReq`, run the
    /// routed handler, write the [`UnaryOutcome`] (including trailers).
    pub fn serve_unary<I>(&self, incoming: I) -> Result<(), I::Error>
    where
        I: UnaryIncoming,
    {
        let outcome = self.handle_unary(
            incoming.path(),
            incoming.metadata().clone(),
            incoming.body(),
        );
        incoming.respond(outcome)
    }

    /// Handles one unary RPC for `path` over a complete uncompressed gRPC frame.
    ///
    /// Prefer [`serve_unary`](Self::serve_unary) when the caller owns an
    /// [`UnaryIncoming`] that can write the response. This method remains for
    /// buffered / mock tests that only need the [`UnaryOutcome`] value.
    pub fn handle_unary(
        &self,
        path: &str,
        metadata: Metadata,
        framed_request: &[u8],
    ) -> UnaryOutcome {
        self.service
            .call_unary(path, self.request_alloc.clone(), metadata, framed_request)
    }
}
