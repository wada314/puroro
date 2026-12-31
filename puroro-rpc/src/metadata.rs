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
#[derive(Debug, Clone, Default, PartialEq, Eq)]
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
    ///
    /// Note that `http`'s `HeaderValue::try_from(&str)` accepts obs-text bytes
    /// (`0x80..=0xFF`, including multi-byte UTF-8), which [`Self::get_str`]
    /// subsequently returns `None` for.
    pub fn insert_str(&mut self, name: &str, value: &str) -> Result<(), InvalidMetadata> {
        let name = HeaderName::try_from(name).map_err(|_| InvalidMetadata)?;
        let value = HeaderValue::try_from(value).map_err(|_| InvalidMetadata)?;
        self.inner.insert(name, value);
        Ok(())
    }

    /// Appends a header value for `name` without replacing existing values
    /// under the same key.
    pub fn append(&mut self, name: HeaderName, value: HeaderValue) {
        self.inner.append(name, value);
    }

    /// Appends a header from string name/value without replacing existing
    /// values under the same key; returns an error if either is not a valid
    /// HTTP header token / value.
    ///
    /// Note that `http`'s `HeaderValue::try_from(&str)` accepts obs-text bytes
    /// (`0x80..=0xFF`, including multi-byte UTF-8), which [`Self::get_str`]
    /// subsequently returns `None` for.
    pub fn append_str(&mut self, name: &str, value: &str) -> Result<(), InvalidMetadata> {
        let name = HeaderName::try_from(name).map_err(|_| InvalidMetadata)?;
        let value = HeaderValue::try_from(value).map_err(|_| InvalidMetadata)?;
        self.inner.append(name, value);
        Ok(())
    }

    pub fn get(&self, name: &str) -> Option<&HeaderValue> {
        self.inner.get(name)
    }

    /// Returns the first value associated with `name` as a `&str` (same lookup
    /// as [`Self::get`]), or `None` when absent, when `name` is invalid, or
    /// when the [`HeaderValue`] contains bytes outside printable ASCII, space
    /// (`0x20`), and HTAB (`0x09`) (matching [`HeaderValue::to_str`]). In
    /// particular, valid multi-byte UTF-8 (`0x80..=0xFF`) returns `None` even
    /// though [`Self::insert_str`] and [`Self::append_str`] accept it.
    pub fn get_str(&self, name: &str) -> Option<&str> {
        self.inner.get(name).and_then(|v| v.to_str().ok())
    }

    /// Removes all values associated with `name` (or does nothing when `name`
    /// is invalid) and returns the first removed value, if any (matching
    /// [`HeaderMap::remove`]).
    pub fn remove(&mut self, name: &str) -> Option<HeaderValue> {
        self.inner.remove(name)
    }

    /// Returns `true` if the map contains at least one value for `name`, or
    /// `false` when absent or `name` is invalid.
    pub fn contains_key(&self, name: &str) -> bool {
        self.inner.contains_key(name)
    }

    /// Returns the total number of header values stored in the map; a key with
    /// multiple appended values contributes once per value (matching
    /// [`HeaderMap::len`]).
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    /// Returns `true` if the map contains no header values.
    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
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

impl From<Metadata> for HeaderMap {
    fn from(metadata: Metadata) -> Self {
        metadata.inner
    }
}

/// Name or value was not a valid HTTP header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("invalid gRPC metadata name or value")]
pub struct InvalidMetadata;

#[cfg(test)]
mod tests {
    use super::{InvalidMetadata, Metadata};
    use ::http::{HeaderMap, HeaderName, HeaderValue};
    use ::std::vec::Vec;

    #[test]
    fn empty_metadata_defaults_and_lookups() {
        for mut md in [Metadata::new(), Metadata::default()] {
            assert!(md.is_empty());
            assert_eq!(md.len(), 0);
            assert!(!md.contains_key("x-trace"));
            assert_eq!(md.get("x-trace"), None);
            assert_eq!(md.get_str("x-trace"), None);
            assert_eq!(md.remove("x-trace"), None);
        }
    }

    #[test]
    fn get_str_valid_case_insensitive_missing_and_invalid_name() {
        let mut md = Metadata::new();
        md.insert_str("x-trace-id", "abc-123").unwrap();
        md.insert_str("x-whitespace", "a\tb c").unwrap();

        assert_eq!(md.get_str("x-trace-id"), Some("abc-123"));
        assert_eq!(md.get_str("X-Trace-Id"), Some("abc-123"));
        assert_eq!(md.get_str("x-whitespace"), Some("a\tb c"));
        assert_eq!(md.get_str("x-missing"), None);
        assert_eq!(md.get_str(""), None);
        assert_eq!(md.get_str("bad name"), None);
    }

    #[test]
    fn get_str_returns_none_for_non_ascii_and_non_utf8_values() {
        let mut md = Metadata::new();
        let non_ascii_utf8 = HeaderValue::from_bytes(b"caf\xc3\xa9").unwrap();
        let non_utf8 = HeaderValue::from_bytes(b"\x80\xff").unwrap();

        md.insert(HeaderName::from_static("x-utf8"), non_ascii_utf8.clone());
        md.insert(HeaderName::from_static("x-bin"), non_utf8.clone());
        // `http::HeaderValue::try_from(&str)` accepts obs-text, while `get_str` rejects it.
        md.insert_str("x-obs-insert", "café").unwrap();
        md.append_str("x-obs-append", "café").unwrap();

        assert_eq!(md.get("x-utf8"), Some(&non_ascii_utf8));
        assert_eq!(md.get_str("x-utf8"), None);
        assert_eq!(md.get("x-bin"), Some(&non_utf8));
        assert_eq!(md.get_str("x-bin"), None);
        assert_eq!(md.get("x-obs-insert"), Some(&non_ascii_utf8));
        assert_eq!(md.get_str("x-obs-insert"), None);
        assert_eq!(md.get("x-obs-append"), Some(&non_ascii_utf8));
        assert_eq!(md.get_str("x-obs-append"), None);

        // First value determines `get_str` result in both directions.
        md.append(HeaderName::from_static("x-mixed"), non_ascii_utf8.clone());
        md.append_str("x-mixed", "ascii").unwrap();
        md.append_str("x-mixed-ascii-first", "ascii").unwrap();
        md.append(
            HeaderName::from_static("x-mixed-ascii-first"),
            non_ascii_utf8,
        );
        assert_eq!(md.len(), 8);
        assert_eq!(md.get_str("x-mixed"), None);
        assert_eq!(md.get_str("x-mixed-ascii-first"), Some("ascii"));
    }

    #[test]
    fn append_and_append_str_preserve_multi_values_and_insert_replaces() {
        let mut md = Metadata::new();
        fn all_bytes<'a>(md: &'a Metadata, key: &str) -> Vec<&'a [u8]> {
            md.as_header_map()
                .get_all(key)
                .iter()
                .map(HeaderValue::as_bytes)
                .collect()
        }

        md.append(
            HeaderName::from_static("x-multi"),
            HeaderValue::from_static("one"),
        );
        md.append_str("X-Multi", "two").unwrap();
        md.append_str("x-multi", "three").unwrap();

        assert!(!md.is_empty());
        assert_eq!(md.len(), 3);
        assert_eq!(md.get_str("x-multi"), Some("one"));
        assert_eq!(
            all_bytes(&md, "x-multi"),
            [b"one".as_slice(), b"two".as_slice(), b"three".as_slice()]
        );

        md.insert_str("x-multi", "replaced").unwrap();
        assert_eq!(md.len(), 1);
        assert_eq!(md.get_str("x-multi"), Some("replaced"));
        assert_eq!(all_bytes(&md, "x-multi"), [b"replaced".as_slice()]);

        md.append_str("x-multi", "second").unwrap();
        assert_eq!(md.len(), 2);
        md.insert(
            HeaderName::from_static("x-multi"),
            HeaderValue::from_static("final"),
        );
        assert_eq!(md.len(), 1);
        assert_eq!(md.get_str("x-multi"), Some("final"));
    }

    #[test]
    fn remove_single_missing_invalid_and_multi_value() {
        let mut md = Metadata::new();
        md.insert_str("x-single", "only").unwrap();
        md.append_str("x-multi", "first").unwrap();
        md.append_str("X-Multi", "second").unwrap();
        assert_eq!(md.len(), 3);

        assert_eq!(md.remove("x-missing"), None);
        assert_eq!(md.remove(""), None);
        assert_eq!(md.remove("bad name"), None);
        assert_eq!(md.len(), 3);

        let removed_single = md.remove("x-single");
        assert_eq!(removed_single, Some(HeaderValue::from_static("only")));
        assert!(!md.contains_key("x-single"));
        assert_eq!(md.len(), 2);
        assert!(!md.is_empty());

        let removed_multi = md.remove("X-MULTI");
        assert_eq!(removed_multi, Some(HeaderValue::from_static("first")));
        assert!(!md.contains_key("x-multi"));
        assert_eq!(md.as_header_map().get_all("x-multi").iter().count(), 0);
        assert_eq!(md.len(), 0);
        assert!(md.is_empty());
    }

    #[test]
    fn contains_key_len_and_is_empty_transitions() {
        let mut md = Metadata::new();
        assert!(md.is_empty());
        assert_eq!(md.len(), 0);

        md.insert_str("x-a", "1").unwrap();
        assert!(md.contains_key("x-a"));
        assert!(md.contains_key("X-A"));
        assert!(!md.contains_key("x-b"));
        assert!(!md.contains_key(""));
        assert!(!md.contains_key("bad name"));
        assert_eq!(md.len(), 1);
        assert!(!md.is_empty());

        md.append_str("x-a", "2").unwrap();
        md.insert_str("x-b", "3").unwrap();
        assert_eq!(md.len(), 3);
        assert!(md.contains_key("x-b"));

        md.remove("x-a");
        assert!(!md.contains_key("x-a"));
        assert!(md.contains_key("x-b"));
        assert_eq!(md.len(), 1);
        assert!(!md.is_empty());

        md.remove("x-b");
        assert!(!md.contains_key("x-b"));
        assert_eq!(md.len(), 0);
        assert!(md.is_empty());
    }

    #[test]
    fn invalid_metadata_is_rejected_without_mutating() {
        let mut md = Metadata::new();
        md.insert_str("x-keep", "value").unwrap();

        let invalid_names = ["", "bad name", "x-foo:bar", "x-foo\r\n"];
        // `http::HeaderValue::try_from(&str)` allows obs-text (0x80..=0xFF) and rejects control chars.
        let invalid_values = ["val\r\n", "val\n", "val\0", "val\x7f"];

        for name in invalid_names {
            assert_eq!(md.insert_str(name, "ok"), Err(InvalidMetadata), "{name:?}");
            assert_eq!(md.append_str(name, "ok"), Err(InvalidMetadata), "{name:?}");
        }

        for value in invalid_values {
            assert_eq!(
                md.insert_str("x-keep", value),
                Err(InvalidMetadata),
                "{value:?}"
            );
            assert_eq!(
                md.append_str("x-keep", value),
                Err(InvalidMetadata),
                "{value:?}"
            );
            assert_eq!(
                md.insert_str("x-new", value),
                Err(InvalidMetadata),
                "{value:?}"
            );
            assert_eq!(
                md.append_str("x-new", value),
                Err(InvalidMetadata),
                "{value:?}"
            );
        }

        assert!(!md.contains_key("x-new"));
        assert_eq!(md.len(), 1);
        assert_eq!(md.get_str("x-keep"), Some("value"));
    }

    #[test]
    fn partial_eq_and_into_header_map_round_trip() {
        let mut a = Metadata::new();
        a.insert_str("x-key", "val").unwrap();
        let b = a.clone();
        assert_eq!(a, b);
        assert_ne!(a, Metadata::new());

        let map: HeaderMap = a.clone().into();
        assert_eq!(map.get("x-key").and_then(|v| v.to_str().ok()), Some("val"));
        assert_eq!(Metadata::from(map), a);
    }
}
