//! gRPC call metadata: custom key/value pairs carried on an RPC.
//!
//! In gRPC over HTTP/2 these are HTTP headers on the request, initial response
//! headers, or trailing headers (`grpc-status` / `grpc-message` live here too
//! when used as trailers). This type is the map wrapper for that payload; it is
//! not message-field metadata or protobuf options.

use ::http::{HeaderMap, HeaderName, HeaderValue};
use ::thiserror::Error;

/// Custom metadata for one gRPC call (request headers, response headers, or
/// trailers). Thin wrapper; the concrete map is [`HeaderMap`].
#[derive(Debug, Clone, Default)]
pub struct Metadata {
    inner: HeaderMap,
}

impl Metadata {
    pub fn new() -> Self {
        Self {
            inner: HeaderMap::new(),
        }
    }

    pub fn insert(&mut self, name: HeaderName, value: HeaderValue) {
        self.inner.insert(name, value);
    }

    /// Inserts a header from string name/value; returns an error if either is
    /// not a valid HTTP header token / value.
    pub fn insert_str(&mut self, name: &str, value: &str) -> Result<(), InvalidMetadata> {
        let name = HeaderName::try_from(name).map_err(|_| InvalidMetadata)?;
        let value = HeaderValue::try_from(value).map_err(|_| InvalidMetadata)?;
        self.inner.insert(name, value);
        Ok(())
    }

    pub fn get(&self, name: &str) -> Option<&HeaderValue> {
        self.inner.get(name)
    }

    pub fn as_header_map(&self) -> &HeaderMap {
        &self.inner
    }

    pub fn as_mut_header_map(&mut self) -> &mut HeaderMap {
        &mut self.inner
    }

    pub fn into_header_map(self) -> HeaderMap {
        self.inner
    }
}

impl From<HeaderMap> for Metadata {
    fn from(inner: HeaderMap) -> Self {
        Self { inner }
    }
}

/// Name or value was not a valid HTTP header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("invalid gRPC metadata name or value")]
pub struct InvalidMetadata;
