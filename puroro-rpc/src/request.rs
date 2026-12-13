//! Inbound RPC request wrapper.

use crate::metadata::Metadata;
use crate::streaming::Streaming;
use ::puroro::Message;

mod sealed {
    pub trait Sealed {}
}

/// Shared properties of an inbound [`Request`] body.
///
/// Sealed and implemented for any decoded [`Message`] (with `Alloc: Clone`) and
/// for [`Streaming`]`<M>`, so [`Request::alloc`] (and any future body-level
/// helpers) works uniformly across unary, server-streaming, client-streaming,
/// and bidi handlers.
pub trait RequestBody: sealed::Sealed {
    type Alloc;

    /// Clones the allocator associated with this request body.
    fn alloc(&self) -> Self::Alloc;
}

impl<M> sealed::Sealed for M
where
    M: Message,
    M::Alloc: Clone,
{
}

impl<M> RequestBody for M
where
    M: Message,
    M::Alloc: Clone,
{
    type Alloc = M::Alloc;

    fn alloc(&self) -> Self::Alloc {
        self.allocator().clone()
    }
}

impl<M> sealed::Sealed for Streaming<M>
where
    M: Message,
    M::Alloc: Clone,
{
}

impl<M> RequestBody for Streaming<M>
where
    M: Message,
    M::Alloc: Clone,
{
    type Alloc = M::Alloc;

    fn alloc(&self) -> Self::Alloc {
        Streaming::alloc(self)
    }
}

/// An inbound RPC request: call metadata plus a body.
///
/// For unary / server-streaming the body is one decoded [`Message`]. For
/// client-streaming and bidi it is a [`crate::Streaming`] of request messages.
#[derive(Debug)]
pub struct Request<T> {
    metadata: Metadata,
    body: T,
}

impl<T> Request<T> {
    /// Builds a request from an already-prepared body.
    pub fn from_parts(metadata: Metadata, body: T) -> Self {
        Self { metadata, body }
    }

    /// Client-side helper with empty metadata.
    pub fn new(body: T) -> Self {
        Self {
            metadata: Metadata::new(),
            body,
        }
    }

    pub fn metadata(&self) -> &Metadata {
        &self.metadata
    }

    pub fn metadata_mut(&mut self) -> &mut Metadata {
        &mut self.metadata
    }

    pub fn get_ref(&self) -> &T {
        &self.body
    }

    pub fn get_mut(&mut self) -> &mut T {
        &mut self.body
    }

    pub fn into_inner(self) -> T {
        self.body
    }
}

impl<T> Request<T>
where
    T: RequestBody,
{
    /// Clones the allocator stored on the request message or request stream.
    pub fn alloc(&self) -> T::Alloc {
        self.body.alloc()
    }
}
