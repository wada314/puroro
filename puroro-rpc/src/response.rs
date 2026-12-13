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

    /// Consumes this response and returns its metadata and body.
    pub fn into_parts(self) -> (Metadata, T) {
        (self.metadata, self.body)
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

    /// Transforms the response body while preserving its metadata.
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Response<U> {
        Response {
            metadata: self.metadata,
            body: f(self.body),
        }
    }
}

impl<T> From<T> for Response<T> {
    fn from(body: T) -> Self {
        Self::new(body)
    }
}

#[cfg(test)]
mod tests {
    use super::Response;
    use crate::metadata::Metadata;
    use ::bumpalo::Bump;
    use ::puroro_sample_generated::Point;

    #[test]
    fn from_and_into_parts_round_trip() {
        let mut metadata = Metadata::new();
        metadata.insert_str("x-resp-id", "xyz-789").unwrap();

        let resp = Response::from_parts(metadata, 99_i32);
        assert_eq!(resp.metadata().get("x-resp-id").unwrap(), "xyz-789");
        assert_eq!(*resp.body(), 99);
        assert_eq!(*resp.get_ref(), 99);

        let (md, body) = resp.into_parts();
        assert_eq!(md.get("x-resp-id").unwrap(), "xyz-789");
        assert_eq!(body, 99);
    }

    #[test]
    fn symmetric_accessors_and_into_inner() {
        let mut resp = Response::new(10_i32);
        *resp.body_mut() += 5;
        assert_eq!(*resp.get_ref(), 15);
        *resp.get_mut() *= 2;
        assert_eq!(*resp.body(), 30);
        assert_eq!(resp.into_body(), 30);

        let resp = Response::from(7_i32);
        assert!(resp.metadata().as_header_map().is_empty());
        assert_eq!(resp.into_inner(), 7);
    }

    #[test]
    fn map_preserves_metadata_and_transforms_body() {
        let mut resp = Response::from(21_i32);
        resp.metadata_mut().insert_str("x-resp", "keep").unwrap();

        let mapped: Response<i64> = resp.map(|v| i64::from(v) * 2);
        let (md, body) = mapped.into_parts();
        assert_eq!(md.get("x-resp").unwrap(), "keep");
        assert_eq!(body, 42_i64);
    }

    #[test]
    fn works_with_bump_allocated_message() {
        let bump = Bump::new();
        let mut point = Point::new_in(&bump);
        *point.x_mut() = 5;
        *point.y_mut() = 6;

        let mut resp: Response<Point<&Bump>> = point.into();
        resp.metadata_mut().insert_str("x-alloc", "bump").unwrap();
        assert_eq!(resp.body().x(), 5);
        assert_eq!(resp.get_ref().y(), 6);

        *resp.body_mut().x_mut() = 50;
        *resp.get_mut().y_mut() = 60;

        let mapped = resp.map(|p| {
            let mut doubled = Point::new_in(&bump);
            *doubled.x_mut() = p.x() * 2;
            *doubled.y_mut() = p.y() * 2;
            doubled
        });

        let (md, out) = mapped.into_parts();
        assert_eq!(md.get("x-alloc").unwrap(), "bump");
        assert_eq!(out.x(), 100);
        assert_eq!(out.y(), 120);
    }
}
