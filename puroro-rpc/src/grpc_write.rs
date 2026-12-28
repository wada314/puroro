//! Abstract response writer for open-stream gRPC calls.
//!
//! Concrete adapters (feature `h2`) write HTTP/2 DATA / trailers. Core invoke
//! helpers use this trait so they do not depend on the `h2` crate.

use crate::frame::{DEFAULT_MAX_ENCODING_MESSAGE_SIZE, encode_payload_frame_with_limit};
use crate::metadata::Metadata;
use crate::status::Status;
use ::bytes::Bytes;
use ::core::future::Future;
use ::core::pin::Pin;
use ::std::boxed::Box;

/// Future returned by [`ResponseWriter`] methods that may wait for transport capacity.
pub type ResponseWriteFuture<'a> = Pin<Box<dyn Future<Output = Result<(), Status>> + 'a>>;

/// Write response headers, framed messages, and status trailers.
///
/// Headers and trailers return immediately. A message write may wait until the
/// transport has flow-control capacity. That wait is not an error; a reset
/// while waiting is.
pub trait ResponseWriter {
    /// Returns the maximum outbound gRPC message payload size (in bytes)
    /// allowed by this writer (defaults to [`DEFAULT_MAX_ENCODING_MESSAGE_SIZE`]).
    fn max_encoding_message_size(&self) -> usize {
        DEFAULT_MAX_ENCODING_MESSAGE_SIZE
    }

    /// Send initial response headers (HTTP 200 + `content-type` + metadata).
    ///
    /// Must be called at most once, before any payload or trailers.
    fn send_headers(&mut self, metadata: &Metadata) -> Result<(), Status>;

    /// Encode `protobuf_payload` as one uncompressed gRPC data frame and send it.
    fn send_message_payload<'a>(
        &'a mut self,
        protobuf_payload: &'a [u8],
    ) -> ResponseWriteFuture<'a> {
        match encode_payload_frame_with_limit(protobuf_payload, self.max_encoding_message_size()) {
            Ok(framed) => self.send_framed_bytes(framed),
            Err(status) => ready(Err(status)),
        }
    }

    /// Send already length-prefixed gRPC frame bytes (e.g. from
    /// [`crate::transport::encode_frame`], [`crate::transport::try_encode_frame`],
    /// or a buffered [`crate::transport::CallOutcome`] body).
    fn send_framed_bytes(&mut self, framed: Bytes) -> ResponseWriteFuture<'_>;

    /// Send `grpc-status` / `grpc-message` trailers and end the stream.
    fn send_status(&mut self, status: &Status) -> Result<(), Status>;
}

pub(crate) fn ready(result: Result<(), Status>) -> ResponseWriteFuture<'static> {
    Box::pin(async move { result })
}

impl ResponseWriter for Box<dyn ResponseWriter + '_> {
    fn max_encoding_message_size(&self) -> usize {
        (**self).max_encoding_message_size()
    }

    fn send_headers(&mut self, metadata: &Metadata) -> Result<(), Status> {
        (**self).send_headers(metadata)
    }

    fn send_message_payload<'a>(
        &'a mut self,
        protobuf_payload: &'a [u8],
    ) -> ResponseWriteFuture<'a> {
        (**self).send_message_payload(protobuf_payload)
    }

    fn send_framed_bytes(&mut self, framed: Bytes) -> ResponseWriteFuture<'_> {
        (**self).send_framed_bytes(framed)
    }

    fn send_status(&mut self, status: &Status) -> Result<(), Status> {
        (**self).send_status(status)
    }
}
