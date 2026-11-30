//! Type-state server builder and sync unary dispatch over buffered frames.

use crate::metadata::Metadata;
use crate::request::Request;
use crate::response::Response;
use crate::status::{Code, Status};
use crate::unary::{UnaryOutcome, call_unary};
use ::allocator_api2::alloc::Allocator;
use ::puroro::Message;

/// Builds a [`Server`] with a request allocator, then a service.
///
/// Start as [`Builder<()>`] via [`Server::builder`]; `()` is only a type-state
/// marker (it is not an [`Allocator`]), so [`add_service`](Self::add_service)
/// is unavailable until [`request_allocator`](Builder::request_allocator).
#[derive(Debug, Clone)]
pub struct Builder<AReq> {
    request_alloc: AReq,
}

impl Builder<()> {
    pub fn new() -> Self {
        Self { request_alloc: () }
    }

    /// Sets the allocator cloned for each request decode (`AReq`).
    pub fn request_allocator<AReq>(self, request_alloc: AReq) -> Builder<AReq>
    where
        AReq: Allocator + Clone,
    {
        Builder { request_alloc }
    }
}

impl Default for Builder<()> {
    fn default() -> Self {
        Self::new()
    }
}

impl<AReq> Builder<AReq>
where
    AReq: Allocator + Clone,
{
    /// Attaches a unary service implementation.
    pub fn add_service<S>(self, service: S) -> Server<AReq, S> {
        Server {
            request_alloc: self.request_alloc,
            service,
        }
    }
}

/// Sync gRPC server value: shared request allocator + one service.
///
/// Concrete HTTP/2 listen is a later `h2` feature. This type dispatches a
/// complete unary body (mock / buffered transport) through [`UnaryService`].
#[derive(Debug, Clone)]
pub struct Server<AReq, S> {
    request_alloc: AReq,
    service: S,
}

impl Server<(), ()> {
    pub fn builder() -> Builder<()> {
        Builder::new()
    }
}

impl<AReq, S> Server<AReq, S>
where
    AReq: Allocator + Clone,
{
    /// Shared request allocator configured on the builder.
    pub fn request_alloc(&self) -> AReq {
        self.request_alloc.clone()
    }

    /// Borrow the registered service.
    pub fn service(&self) -> &S {
        &self.service
    }
}

impl<AReq, S> Server<AReq, S>
where
    AReq: Allocator + Clone,
    S: UnaryService<AReq>,
    <S::Response as Message>::Alloc: Clone,
{
    /// Handles one unary RPC for `path` over a complete uncompressed gRPC frame.
    pub fn handle_unary(
        &self,
        path: &str,
        metadata: Metadata,
        framed_request: &[u8],
    ) -> UnaryOutcome {
        if path != S::PATH {
            let status = Status::new(Code::Unimplemented, format!("unknown method {path}"));
            return UnaryOutcome::from_status(status);
        }
        call_unary::<AReq, S::Request, S::Response, _>(
            self.request_alloc.clone(),
            metadata,
            framed_request,
            |request| self.service.call(request),
        )
    }
}

/// One unary RPC method routed by [`PATH`](Self::PATH).
///
/// Hand-written stand-in for generated `{service}_rpc` traits until codegen
/// lands. Request and response allocator types stay independent.
pub trait UnaryService<AReq>
where
    AReq: Allocator + Clone,
{
    /// Full gRPC path, e.g. `/package.Service/Method`.
    const PATH: &'static str;

    type Request: Message<Alloc = AReq>;
    type Response: Message;

    fn call(&self, request: Request<Self::Request>) -> Result<Response<Self::Response>, Status>;
}
