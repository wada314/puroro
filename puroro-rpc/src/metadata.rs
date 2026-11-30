//! HTTP/2 header / trailer map for the gRPC-facing surface.

use ::core::fmt;
use ::http::{HeaderMap, HeaderName, HeaderValue};
use ::std::error::Error;

/// Headers or trailers. Thin wrapper; the concrete map is [`HeaderMap`].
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidMetadata;

impl fmt::Display for InvalidMetadata {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid gRPC metadata name or value")
    }
}

impl Error for InvalidMetadata {}
