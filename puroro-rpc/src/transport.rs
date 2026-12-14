//! First-class inbound transport surface (HTTP/gRPC boundary, no TCP).
//!
//! Callers (or a convenience adapter such as feature `h2`) obtain one inbound
//! HTTP/2 stream's path, headers, and complete request body, then hand it to
//! [`Server::serve`](crate::Server::serve). Concrete dial/listen
//! (`SocketAddr`, `TcpStream`, `h2` crate) stays out of this module.
//!
//! Live HTTP/2 open-stream dispatch (feature `h2`) uses
//! [`crate::Service::call`] instead of this trait. This surface remains
//! for [`crate::Server::serve`] buffered mock tests.

use crate::metadata::Metadata;
use crate::unary::CallOutcome;

/// One inbound call ready for gRPC dispatch (unary or buffered server-streaming).
///
/// This is the HTTP/2-stream-shaped input to the core server: `:path`, request
/// headers (as [`Metadata`]), and the complete request body bytes (gRPC
/// length-prefixed frame). [`respond`](BufferedIncoming::respond) writes the HTTP
/// response headers, body, and **trailers** (`grpc-status` lives in trailers).
pub trait BufferedIncoming {
    /// Transport-level failure while writing the response.
    type Error;

    /// HTTP `:path` (gRPC method path).
    fn path(&self) -> &str;

    /// Request headers for this call.
    fn metadata(&self) -> &Metadata;

    /// Complete uncompressed gRPC request body (length-prefixed frame).
    fn body(&self) -> &[u8];

    /// Send response headers, body, and trailers for this call.
    fn respond(self, outcome: CallOutcome) -> Result<(), Self::Error>;
}
