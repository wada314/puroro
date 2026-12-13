//! Inbound RPC request wrapper.

use crate::metadata::Metadata;
use crate::streaming::Streaming;
use ::puroro::Message;

mod sealed {
    pub trait Sealed {}
}

/// Request body that carries a cloneable message allocator (`AReq`).
///
/// Implemented for any decoded [`Message`] (with `Alloc: Clone`) and for
/// [`Streaming`]`<M>`, so [`Request::alloc`] works uniformly across unary,
/// server-streaming, client-streaming, and bidi handlers.
pub trait RequestAlloc: sealed::Sealed {
    type Alloc;

    /// Clones the allocator associated with this request body.
    fn request_alloc(&self) -> Self::Alloc;
}

impl<M> sealed::Sealed for M
where
    M: Message,
    M::Alloc: Clone,
{
}

impl<M> RequestAlloc for M
where
    M: Message,
    M::Alloc: Clone,
{
    type Alloc = M::Alloc;

    fn request_alloc(&self) -> Self::Alloc {
        self.allocator().clone()
    }
}

impl<M> sealed::Sealed for Streaming<M>
where
    M: Message,
    M::Alloc: Clone,
{
}

impl<M> RequestAlloc for Streaming<M>
where
    M: Message,
    M::Alloc: Clone,
{
    type Alloc = M::Alloc;

    fn request_alloc(&self) -> Self::Alloc {
        self.alloc()
    }
}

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

impl<T> Request<T>
where
    T: RequestAlloc,
{
    /// Clones the allocator stored on the request message or request stream.
    pub fn alloc(&self) -> T::Alloc {
        self.message.request_alloc()
    }
}
