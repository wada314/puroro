//! Abstract response writer for open-stream gRPC calls.
//!
//! Concrete adapters (feature `h2`) write HTTP/2 DATA / trailers. Core invoke
//! helpers use this trait so they do not depend on the `h2` crate.

use crate::metadata::Metadata;
use crate::status::Status;
use ::core::future::Future;
use ::core::pin::Pin;
use ::std::boxed::Box;

/// Future returned by [`GrpcWrite`] methods that may wait for transport capacity.
pub type GrpcWriteFuture<'a> = Pin<Box<dyn Future<Output = Result<(), Status>> + 'a>>;

/// Write response headers, framed messages, and status trailers.
///
/// Headers and trailers return immediately. A message write may wait until the
/// transport has flow-control capacity. That wait is not an error; a reset
/// while waiting is.
pub trait GrpcWrite {
    /// Send initial response headers (HTTP 200 + `content-type` + metadata).
    ///
    /// Must be called at most once, before any payload or trailers.
    fn send_headers(&mut self, metadata: &Metadata) -> Result<(), Status>;

    /// Encode `protobuf_payload` as one uncompressed gRPC data frame and send it.
    fn send_message_payload<'a>(&'a mut self, protobuf_payload: &'a [u8]) -> GrpcWriteFuture<'a>;

    /// Send already length-prefixed gRPC frame bytes (e.g. a buffered
    /// [`crate::UnaryOutcome`] body).
    fn send_framed_bytes<'a>(&'a mut self, framed: &'a [u8]) -> GrpcWriteFuture<'a>;

    /// Send `grpc-status` / `grpc-message` trailers and end the stream.
    fn send_status(&mut self, status: &Status) -> Result<(), Status>;
}

pub(crate) fn ready(result: Result<(), Status>) -> GrpcWriteFuture<'static> {
    Box::pin(async move { result })
}

impl GrpcWrite for Box<dyn GrpcWrite + '_> {
    fn send_headers(&mut self, metadata: &Metadata) -> Result<(), Status> {
        (**self).send_headers(metadata)
    }

    fn send_message_payload<'a>(&'a mut self, protobuf_payload: &'a [u8]) -> GrpcWriteFuture<'a> {
        (**self).send_message_payload(protobuf_payload)
    }

    fn send_framed_bytes<'a>(&'a mut self, framed: &'a [u8]) -> GrpcWriteFuture<'a> {
        (**self).send_framed_bytes(framed)
    }

    fn send_status(&mut self, status: &Status) -> Result<(), Status> {
        (**self).send_status(status)
    }
}
