//! Outbound RPC response wrapper.

use crate::metadata::Metadata;

/// Initial response headers plus a response body.
///
/// For unary and client-streaming RPCs the body is one message. For
/// server-streaming and bidi it is a [`crate::Stream`] of
/// `Result<message, Status>` (metadata stays outside the stream). Trailers
/// (`grpc-status` / `grpc-message`) are produced by the invoke / open-stream
/// layer after the body finishes.
#[derive(Debug)]
pub struct Response<T> {
    metadata: Metadata,
    body: T,
}

impl<T> Response<T> {
    pub fn new(body: T) -> Self {
        Self {
            metadata: Metadata::new(),
            body,
        }
    }

    pub fn from_parts(metadata: Metadata, body: T) -> Self {
        Self { metadata, body }
    }

    pub fn metadata(&self) -> &Metadata {
        &self.metadata
    }

    pub fn metadata_mut(&mut self) -> &mut Metadata {
        &mut self.metadata
    }

    pub fn body(&self) -> &T {
        &self.body
    }

    pub fn body_mut(&mut self) -> &mut T {
        &mut self.body
    }

    pub fn into_body(self) -> T {
        self.body
    }

    /// Alias for [`body`](Self::body).
    pub fn get_ref(&self) -> &T {
        self.body()
    }

    /// Alias for [`into_body`](Self::into_body).
    pub fn into_inner(self) -> T {
        self.into_body()
    }
}
