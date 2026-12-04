//! Outbound RPC response wrapper.

use crate::metadata::Metadata;

/// Initial response headers plus a response body value.
///
/// For unary RPCs the body is one message. For server-streaming it is a
/// [`crate::Stream`] of `Result<message, Status>` (metadata stays outside the
/// stream). Trailers (`grpc-status` / `grpc-message`) are produced by the
/// invoke layer after the body finishes.
#[derive(Debug)]
pub struct Response<M> {
    metadata: Metadata,
    message: M,
}

impl<M> Response<M> {
    pub fn new(message: M) -> Self {
        Self {
            metadata: Metadata::new(),
            message,
        }
    }

    pub fn from_parts(metadata: Metadata, message: M) -> Self {
        Self { metadata, message }
    }

    pub fn metadata(&self) -> &Metadata {
        &self.metadata
    }

    pub fn metadata_mut(&mut self) -> &mut Metadata {
        &mut self.metadata
    }

    pub fn get_ref(&self) -> &M {
        &self.message
    }

    pub fn into_inner(self) -> M {
        self.message
    }
}
