//! Inbound RPC request wrapper.

use crate::metadata::Metadata;
use ::puroro::Message;

/// A decoded request message plus inbound gRPC call metadata (request headers)
/// and the allocator used to build the message.
#[derive(Debug)]
pub struct Request<M>
where
    M: Message,
    M::Alloc: Clone,
{
    metadata: Metadata,
    message: M,
    alloc: M::Alloc,
}

impl<M> Request<M>
where
    M: Message,
    M::Alloc: Clone,
{
    /// Builds a request from an already-decoded message and the allocator that
    /// produced it.
    pub fn from_parts(metadata: Metadata, message: M, alloc: M::Alloc) -> Self {
        Self {
            metadata,
            message,
            alloc,
        }
    }

    /// Client-side helper when `M::Alloc: Default` (typically [`Global`](::allocator_api2::alloc::Global)).
    pub fn new(message: M) -> Self
    where
        M::Alloc: Default,
    {
        Self {
            metadata: Metadata::new(),
            message,
            alloc: M::Alloc::default(),
        }
    }

    pub fn metadata(&self) -> &Metadata {
        &self.metadata
    }

    pub fn metadata_mut(&mut self) -> &mut Metadata {
        &mut self.metadata
    }

    /// Allocator used to decode the message (cloned).
    pub fn alloc(&self) -> M::Alloc {
        self.alloc.clone()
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
