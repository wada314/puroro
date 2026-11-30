//! Inbound RPC request wrapper.

use crate::metadata::Metadata;
use ::puroro::Message;

/// A decoded request message plus inbound gRPC call metadata (request headers).
///
/// The request allocator is the one stored on [`M`](Message) ([`Message::allocator`]).
#[derive(Debug)]
pub struct Request<M>
where
    M: Message,
    M::Alloc: Clone,
{
    metadata: Metadata,
    message: M,
}

impl<M> Request<M>
where
    M: Message,
    M::Alloc: Clone,
{
    /// Builds a request from an already-decoded message.
    pub fn from_parts(metadata: Metadata, message: M) -> Self {
        Self { metadata, message }
    }

    /// Client-side helper with empty metadata.
    pub fn new(message: M) -> Self {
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

    /// Clones the allocator stored on the request message.
    pub fn alloc(&self) -> M::Alloc {
        self.message.allocator().clone()
    }

    pub fn get_ref(&self) -> &M {
        &self.message
    }

    pub fn get_mut(&mut self) -> &mut M {
        &mut self.message
    }

    pub fn into_inner(self) -> M {
        self.message
    }
}
