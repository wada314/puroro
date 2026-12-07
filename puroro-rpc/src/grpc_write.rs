//! Abstract response writer for open-stream gRPC calls.
//!
//! Concrete adapters (feature `h2`) queue HTTP/2 DATA / trailers. Core invoke
//! helpers use this trait so they do not depend on the `h2` crate.

use crate::metadata::Metadata;
use crate::status::Status;
use ::std::boxed::Box;

/// Write response headers, framed messages, and status trailers.
///
/// All methods are synchronous: adapters queue bytes; the connection driver
/// flushes by polling the HTTP/2 connection.
pub trait GrpcWrite {
    /// Send initial response headers (HTTP 200 + `content-type` + metadata).
    ///
    /// Must be called at most once, before any payload or trailers.
    fn send_headers(&mut self, metadata: &Metadata) -> Result<(), Status>;

    /// Encode `protobuf_payload` as one uncompressed gRPC data frame and send it.
    fn send_message_payload(&mut self, protobuf_payload: &[u8]) -> Result<(), Status>;

    /// Send already length-prefixed gRPC frame bytes (e.g. a buffered
    /// [`crate::UnaryOutcome`] body).
    fn send_framed_bytes(&mut self, framed: &[u8]) -> Result<(), Status>;

    /// Send `grpc-status` / `grpc-message` trailers and end the stream.
    fn send_status(&mut self, status: &Status) -> Result<(), Status>;
}

impl GrpcWrite for Box<dyn GrpcWrite + '_> {
    fn send_headers(&mut self, metadata: &Metadata) -> Result<(), Status> {
        (**self).send_headers(metadata)
    }

    fn send_message_payload(&mut self, protobuf_payload: &[u8]) -> Result<(), Status> {
        (**self).send_message_payload(protobuf_payload)
    }

    fn send_framed_bytes(&mut self, framed: &[u8]) -> Result<(), Status> {
        (**self).send_framed_bytes(framed)
    }

    fn send_status(&mut self, status: &Status) -> Result<(), Status> {
        (**self).send_status(status)
    }
}
