//! First-class gRPC-facing transport boundary (no concrete HTTP/2 crate).
//!
//! Concrete stacks (feature `h2`) buffer a stream into bytes, then call
//! [`UnaryDispatch`]. Wire domain may be async; message dispatch stays sync.

use crate::metadata::Metadata;
use crate::server::Server;
use crate::service::RoutedService;
use crate::unary::UnaryOutcome;
use ::allocator_api2::alloc::Allocator;

/// Sync unary dispatch: path + headers + complete framed body → [`UnaryOutcome`].
///
/// This is the gRPC layer’s server-side boundary. HTTP/2 adapters are responsible
/// for reading the request body (including end-stream) and writing response
/// headers, body, and **trailers**.
pub trait UnaryDispatch<AReq>
where
    AReq: Allocator + Clone,
{
    fn dispatch_unary(&self, path: &str, metadata: Metadata, framed_request: &[u8])
    -> UnaryOutcome;
}

impl<AReq, S> UnaryDispatch<AReq> for Server<AReq, S>
where
    AReq: Allocator + Clone,
    S: RoutedService<AReq>,
{
    fn dispatch_unary(
        &self,
        path: &str,
        metadata: Metadata,
        framed_request: &[u8],
    ) -> UnaryOutcome {
        self.handle_unary(path, metadata, framed_request)
    }
}
