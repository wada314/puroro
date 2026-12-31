//! Convenience TCP / `h2` adapter onto open-stream gRPC dispatch.
//!
//! Core server entry is [`crate::Server::dispatch`] (incremental request bytes +
//! [`crate::transport::ResponseWriter`] responses). This module turns `TcpStream` /
//! async I/O / `Uri` into that shape:
//!
//! - [`serve`] / [`serve_listener`] / [`serve_connection`] / [`serve_io`] (and `*_with_shutdown`): accept HTTP/2 streams and drive [`crate::Server`]
//! - [`Channel`]: dial or wrap an async stream + unary / server-streaming / client-streaming / bidi
//! - [`BidiSender`] / [`TypedBidiSender`] / [`BidiRequest`] / [`BidiResponse`]: `!Send`-request-friendly bidi handles
//!
//! Concurrent stream body feeding for the in-task (`!Send`) path lives in
//! `conn_mux`.

use ::http::{HeaderMap, header};

pub use self::client::TryIntoUri;
pub use ::http::Uri;

mod call;
mod client;
mod conn_mux;
mod error;
mod flow;
mod server;
mod writer;

pub use self::call::{BidiRequest, BidiResponse, BidiSender, TypedBidiSender};
pub use self::client::Channel;
pub use self::error::{Error, H2Error};
pub use self::server::{
    serve, serve_connection, serve_connection_with_shutdown, serve_io, serve_io_with_shutdown,
    serve_listener, serve_listener_with_shutdown, serve_with_shutdown,
};

const GRPC_CONTENT_TYPE: &str = "application/grpc";

fn is_http_token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

/// Accept a single `content-type` header matching `application/grpc` or
/// `application/grpc+<tchar+>` (RFC 9110 token). Parameters after `;` are
/// ignored, matching standard gRPC over HTTP/2 server and client behavior.
fn is_grpc_content_type(headers: &HeaderMap) -> bool {
    let mut values = headers.get_all(header::CONTENT_TYPE).iter();
    let (Some(value), None) = (values.next(), values.next()) else {
        return false;
    };
    let Ok(raw) = value.to_str() else {
        return false;
    };
    let media_type = raw.split(';').next().unwrap_or("").trim_ascii();
    let Some(prefix) = media_type.get(..GRPC_CONTENT_TYPE.len()) else {
        return false;
    };
    if !prefix.eq_ignore_ascii_case(GRPC_CONTENT_TYPE) {
        return false;
    }
    let suffix = &media_type[GRPC_CONTENT_TYPE.len()..];
    if suffix.is_empty() {
        return true;
    }
    let Some(subtype) = suffix.strip_prefix('+') else {
        return false;
    };
    !subtype.is_empty() && subtype.bytes().all(is_http_token_byte)
}

#[cfg(test)]
mod tests {
    use super::is_grpc_content_type;
    use ::http::{HeaderMap, HeaderValue, header};

    #[test]
    fn is_grpc_content_type_cases() {
        let valid = [
            "application/grpc",
            "application/grpc+proto",
            "application/grpc+PROTO",
            "application/grpc+json",
            "application/grpc; charset=utf-8",
            "application/grpc ; charset=utf-8",
            "application/grpc+proto;charset=utf-8",
            "application/grpc+proto; charset=utf-8",
            "APPLICATION/GRPC",
            " application/grpc ",
            "application/grpc\t",
        ];
        for raw in valid {
            let mut headers = HeaderMap::new();
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_str(raw).unwrap());
            assert!(is_grpc_content_type(&headers), "expected valid: {raw:?}");
        }

        let invalid = [
            "",
            "text/plain",
            "application/grpc-web",
            "application/grpcfoo",
            "application/grpc foo",
            "application/grpc+",
            "application/grpc+;",
            "application/grpc+proto extra",
        ];
        for raw in invalid {
            let mut headers = HeaderMap::new();
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_str(raw).unwrap());
            assert!(!is_grpc_content_type(&headers), "expected invalid: {raw:?}");
        }

        // Non-UTF-8 content-type
        let mut non_utf8 = HeaderMap::new();
        non_utf8.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_bytes(b"application/grpc\xff").unwrap(),
        );
        assert!(!is_grpc_content_type(&non_utf8));

        // Missing content-type
        assert!(!is_grpc_content_type(&HeaderMap::new()));

        // Duplicate content-type headers
        let mut dup = HeaderMap::new();
        dup.append(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/grpc"),
        );
        dup.append(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/grpc"),
        );
        assert!(!is_grpc_content_type(&dup));
    }
}
