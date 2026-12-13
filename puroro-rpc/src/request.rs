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

    /// Consumes this request and returns its metadata and body.
    pub fn into_parts(self) -> (Metadata, T) {
        (self.metadata, self.body)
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

    /// Alias for [`body_mut`](Self::body_mut).
    pub fn get_mut(&mut self) -> &mut T {
        self.body_mut()
    }

    /// Alias for [`into_body`](Self::into_body).
    pub fn into_inner(self) -> T {
        self.into_body()
    }

    /// Transforms the request body while preserving its metadata.
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Request<U> {
        Request {
            metadata: self.metadata,
            body: f(self.body),
        }
    }
}

impl<T> From<T> for Request<T> {
    fn from(body: T) -> Self {
        Self::new(body)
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

#[cfg(test)]
mod tests {
    use super::Request;
    use crate::metadata::Metadata;
    use ::bumpalo::Bump;
    use ::puroro_sample_generated::Point;

    #[test]
    fn from_and_into_parts_round_trip() {
        let mut metadata = Metadata::new();
        metadata.insert_str("x-trace-id", "abc-123").unwrap();

        let req = Request::from_parts(metadata, 42_i32);
        assert_eq!(req.metadata().get("x-trace-id").unwrap(), "abc-123");
        assert_eq!(*req.body(), 42);
        assert_eq!(*req.get_ref(), 42);

        let (md, body) = req.into_parts();
        assert_eq!(md.get("x-trace-id").unwrap(), "abc-123");
        assert_eq!(body, 42);
    }

    #[test]
    fn symmetric_accessors_and_into_body() {
        let mut req = Request::new(10_i32);
        *req.body_mut() += 5;
        assert_eq!(*req.get_ref(), 15);
        *req.get_mut() *= 2;
        assert_eq!(*req.body(), 30);
        assert_eq!(req.into_body(), 30);

        let req = Request::from(7_i32);
        assert!(req.metadata().as_header_map().is_empty());
        assert_eq!(req.into_inner(), 7);
    }

    #[test]
    fn map_preserves_metadata_and_transforms_body() {
        let mut req = Request::from(21_i32);
        req.metadata_mut().insert_str("x-req", "keep").unwrap();

        let mapped: Request<i64> = req.map(|v| i64::from(v) * 2);
        let (md, body) = mapped.into_parts();
        assert_eq!(md.get("x-req").unwrap(), "keep");
        assert_eq!(body, 42_i64);
    }

    #[test]
    fn works_with_bump_allocated_message() {
        let bump = Bump::new();
        let mut point = Point::new_in(&bump);
        *point.x_mut() = 3;
        *point.y_mut() = 4;

        let mut req: Request<Point<&Bump>> = point.into();
        req.metadata_mut().insert_str("x-alloc", "bump").unwrap();
        assert_eq!(req.body().x(), 3);
        assert_eq!(req.get_ref().y(), 4);

        *req.body_mut().x_mut() = 30;
        *req.get_mut().y_mut() = 40;

        let alloc = req.alloc();
        let mapped = req.map(|p| {
            let mut doubled = Point::new_in(alloc);
            *doubled.x_mut() = p.x() * 2;
            *doubled.y_mut() = p.y() * 2;
            doubled
        });

        let (md, out) = mapped.into_parts();
        assert_eq!(md.get("x-alloc").unwrap(), "bump");
        assert_eq!(out.x(), 60);
        assert_eq!(out.y(), 80);
    }
}
