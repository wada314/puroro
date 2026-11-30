//! Multi-method service routing for [`crate::Server`].

use crate::metadata::Metadata;
use crate::request::Request;
use crate::response::Response;
use crate::status::Status;
use crate::unary::{UnaryOutcome, call_unary};
use ::allocator_api2::alloc::Allocator;
use ::puroro::Message;

/// gRPC service that routes unary calls by `:path`.
///
/// Generated `{service}_rpc::{Service}Server` wrappers implement this. Prefer
/// that over implementing the trait by hand.
pub trait RoutedService<AReq>
where
    AReq: Allocator + Clone,
{
    /// Dispatches one unary RPC for `path` over a complete uncompressed frame.
    fn call_unary(
        &self,
        path: &str,
        request_alloc: AReq,
        metadata: Metadata,
        framed_request: &[u8],
    ) -> UnaryOutcome;
}

/// Runs one unary handler after decode (for generated routers).
///
/// Application code should use [`Server::handle_unary`](crate::Server::handle_unary)
/// rather than calling this directly.
pub fn invoke_unary<AReq, Req, Resp, H>(
    request_alloc: AReq,
    metadata: Metadata,
    framed_request: &[u8],
    handler: H,
) -> UnaryOutcome
where
    AReq: Allocator + Clone,
    Req: Message<Alloc = AReq>,
    Resp: Message,
    Resp::Alloc: Clone,
    H: FnOnce(Request<Req>) -> Result<Response<Resp>, Status>,
{
    call_unary(request_alloc, metadata, framed_request, handler)
}
