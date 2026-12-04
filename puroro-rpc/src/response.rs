//! Outbound RPC response wrappers.

use crate::metadata::Metadata;
use ::std::vec::Vec;

/// A response message plus optional initial gRPC response headers.
/// Trailers (`grpc-status` / `grpc-message`) are produced by the unary layer.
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

/// Buffered server-streaming response: initial headers plus message sequence.
///
/// Sync handlers return all messages up front; the companion encodes them as
/// consecutive gRPC frames in one HTTP/2 DATA body, then trailers. Incremental
/// per-message flush over the transport is deferred.
#[derive(Debug)]
pub struct StreamingResponse<M> {
    metadata: Metadata,
    messages: Vec<M>,
}

impl<M> StreamingResponse<M> {
    pub fn new(messages: Vec<M>) -> Self {
        Self {
            metadata: Metadata::new(),
            messages,
        }
    }

    pub fn from_parts(metadata: Metadata, messages: Vec<M>) -> Self {
        Self { metadata, messages }
    }

    pub fn metadata(&self) -> &Metadata {
        &self.metadata
    }

    pub fn metadata_mut(&mut self) -> &mut Metadata {
        &mut self.metadata
    }

    pub fn messages(&self) -> &[M] {
        &self.messages
    }

    pub fn into_messages(self) -> Vec<M> {
        self.messages
    }
}
