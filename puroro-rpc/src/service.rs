//! Multi-method service routing for [`crate::Server`].

use crate::metadata::Metadata;
use crate::request::Request;
use crate::response::Response;
use crate::status::Status;
use crate::streaming::call_server_streaming;
use crate::unary::{UnaryOutcome, call_unary};
use ::allocator_api2::alloc::Allocator;
use ::core::future::Future;
use ::futures_core::Stream;
use ::puroro::Message;

/// gRPC service that routes calls by `:path`.
///
/// Generated `{service}_rpc::{Service}Server` wrappers implement this. Prefer
/// that over implementing the trait by hand. Unary and server-streaming methods
/// both return a [`UnaryOutcome`] from this sync entry (streaming handlers are
/// async; the router `block_on`s them and drains the response [`crate::Stream`]
/// into consecutive frames for today's transport).
pub trait RoutedService<AReq>
where
    AReq: Allocator + Clone,
{
    /// Dispatches one RPC for `path` over a complete uncompressed request frame.
    fn call(
        &self,
        path: &str,
        request_alloc: AReq,
        metadata: Metadata,
        framed_request: &[u8],
    ) -> UnaryOutcome;
}

/// Runs one unary handler after decode (for generated routers).
///
/// Application code should use [`Server::handle`](crate::Server::handle)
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
/// `handler` returns a [`Future`] that resolves to
/// [`Response`]`<S>` where `S: `[`Stream`](crate::Stream)`<Item = Result<Resp, Status>>`.
/// Initial metadata lives on [`Response`]; messages live on the stream.
/// No `Send` bound — `&Bump` streams stay on the calling worker.
///
/// ## Executor / transport limits (today)
///
/// Uses [`futures_executor::block_on`] so sync [`RoutedService::call`] can drive
/// the async method and drain the stream into consecutive gRPC frames. That
/// means:
///
/// - Ready / iterator-backed streams (`futures::stream::iter`, …) work.
/// - A stream that `.await`s Tokio I/O (timers, sockets, …) will **not** make
///   progress under this executor — “async `Stream`” here is not
///   “Tokio-reactor-backed streaming” yet.
/// - While draining, the calling task does not poll the HTTP/2 connection, so
///   sibling streams can stall (same caveat as phase-4 sync handlers).
pub fn invoke_server_streaming<AReq, Req, Resp, S, Fut, H>(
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
    S: Stream<Item = Result<Resp, Status>>,
    Fut: Future<Output = Result<Response<S>, Status>>,
    H: FnOnce(Request<Req>) -> Fut,
{
    ::futures_executor::block_on(call_server_streaming(
        request_alloc,
        metadata,
        framed_request,
        handler,
    ))
}
