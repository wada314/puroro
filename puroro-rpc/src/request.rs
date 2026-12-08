//! Inbound RPC request wrapper.

use crate::metadata::Metadata;
use ::puroro::Message;

/// An inbound RPC request: call metadata plus a body.
///
/// For unary / server-streaming the body is one decoded [`Message`]. For
/// client-streaming and bidi it is a [`crate::Streaming`] of request messages.
#[derive(Debug)]
pub struct Request<T> {
    metadata: Metadata,
    message: T,
}

impl<T> Request<T> {
    /// Builds a request from an already-prepared body.
    pub fn from_parts(metadata: Metadata, message: T) -> Self {
        Self { metadata, message }
    }

    /// Client-side helper with empty metadata.
    pub fn new(message: T) -> Self {
        Self {
            metadata: Metadata::new(),
            message,
        }
    }

    pub fn metadata(&self) -> &Metadata {
        &self.metadata
    }

    pub fn metadata_mut(&mut self) -> &mut Metadata {
        &mut self.metadata
    }

    pub fn get_ref(&self) -> &T {
        &self.message
    }

    pub fn get_mut(&mut self) -> &mut T {
        &mut self.message
    }

    pub fn into_inner(self) -> T {
        self.message
    }
}

impl<M> Request<M>
where
    M: Message,
    M::Alloc: Clone,
{
    /// Clones the allocator stored on the request message.
    pub fn alloc(&self) -> M::Alloc {
        self.message.allocator().clone()
    }
}
