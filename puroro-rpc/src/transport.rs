//! First-class unary transport surface (HTTP/gRPC boundary, no TCP).
//!
//! Callers (or a convenience adapter such as feature `h2`) obtain one inbound
//! HTTP/2 stream's path, headers, and complete request body, then hand it to
//! [`Server::serve_unary`](crate::Server::serve_unary). Concrete dial/listen
//! (`SocketAddr`, `TcpStream`, `h2` crate) stays out of this module.

use crate::metadata::Metadata;
use crate::unary::UnaryOutcome;

/// One inbound unary call ready for gRPC dispatch.
///
/// This is the HTTP/2-stream-shaped input to the core server: `:path`, request
/// headers (as [`Metadata`]), and the complete request body bytes (gRPC
/// length-prefixed frame). [`respond`](UnaryIncoming::respond) writes the HTTP
/// response headers, body, and **trailers** (`grpc-status` lives in trailers).
pub trait UnaryIncoming {
    /// Transport-level failure while writing the response.
    type Error;

    /// HTTP `:path` (gRPC method path).
    fn path(&self) -> &str;

    /// Request headers for this call.
    fn metadata(&self) -> &Metadata;

    /// Complete uncompressed gRPC request body (length-prefixed frame).
    fn body(&self) -> &[u8];

    /// Send response headers, body, and trailers for this call.
    fn respond(self, outcome: UnaryOutcome) -> Result<(), Self::Error>;
}
