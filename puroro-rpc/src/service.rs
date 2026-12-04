//! Multi-method service routing for [`crate::Server`].

use crate::metadata::Metadata;
use crate::request::Request;
use crate::response::{Response, StreamingResponse};
use crate::status::Status;
use crate::streaming::call_server_streaming;
use crate::unary::{UnaryOutcome, call_unary};
use ::allocator_api2::alloc::Allocator;
use ::puroro::Message;

/// gRPC service that routes calls by `:path`.
///
/// Generated `{service}_rpc::{Service}Server` wrappers implement this. Prefer
/// that over implementing the trait by hand. Unary and buffered server-streaming
/// methods both return a [`UnaryOutcome`] (multi-frame body for streaming).
pub trait RoutedService<AReq>
where
    AReq: Allocator + Clone,
{
    /// Dispatches one RPC for `path` over a complete uncompressed request frame.
    ///
    /// Server-streaming handlers encode every response message into the outcome
    /// body before returning (sync buffered model).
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

/// Runs one server-streaming handler after decode (for generated routers).
///
/// Same request shape as [`invoke_unary`]; the response body is consecutive
/// gRPC frames for each message in [`StreamingResponse`].
pub fn invoke_server_streaming<AReq, Req, Resp, H>(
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
    H: FnOnce(Request<Req>) -> Result<StreamingResponse<Resp>, Status>,
{
    call_server_streaming(request_alloc, metadata, framed_request, handler)
}
