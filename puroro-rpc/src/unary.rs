//! Synchronous unary invoke over a complete gRPC request body.

use crate::frame::{self, decode_frame, encode_frame};
use crate::metadata::Metadata;
use crate::request::Request;
use crate::response::Response;
use crate::status::{Code, Status};
use ::allocator_api2::alloc::Allocator;
use ::bytes::Bytes;
use ::core::future::Future;
use ::http::{HeaderMap, HeaderName, HeaderValue};
use ::puroro::Message;
use ::std::string::String;
use ::std::vec::Vec;

/// Wire result of a call: initial response headers, framed body, and trailers
/// (including `grpc-status` / `grpc-message`).
///
/// For server-streaming the body holds consecutive gRPC frames drained from
/// the handler [`crate::Stream`] ([`crate::decode_frames`]); unary still has
/// exactly one.
#[derive(Debug, Clone)]
pub struct UnaryOutcome {
    /// Initial response headers (gRPC call metadata before the data frame).
    pub headers: Metadata,
    pub body: Bytes,
    /// Trailing headers for this call (`grpc-status`, optional `grpc-message`, …).
    pub trailers: Metadata,
}

impl UnaryOutcome {
    pub fn grpc_status_code(&self) -> Code {
        self.grpc_status().code()
    }

    /// Builds a [`Status`] from trailers (`grpc-status` / `grpc-message`).
    pub fn grpc_status(&self) -> Status {
        status_from_header_map(self.trailers.as_header_map())
            .unwrap_or_else(|| Status::new(Code::Unknown, ""))
    }

    /// Outcome with empty body and status trailers (unknown path, handler `Err`, …).
    pub fn from_status(status: Status) -> Self {
        Self {
            headers: Metadata::new(),
            body: Bytes::new(),
            trailers: status_trailers(&status),
        }
    }
}

fn is_unencoded_grpc_message_byte(b: u8) -> bool {
    (0x20..=0x7E).contains(&b) && b != b'%'
}

fn percent_encode_grpc_message(msg: &str) -> HeaderValue {
    if msg.bytes().all(is_unencoded_grpc_message_byte) {
        return HeaderValue::from_str(msg)
            .expect("unencoded grpc-message is valid ASCII HeaderValue");
    }
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = Vec::with_capacity(msg.len());
    for b in msg.bytes() {
        if is_unencoded_grpc_message_byte(b) {
            out.push(b);
        } else {
            out.push(b'%');
            out.push(HEX[(b >> 4) as usize]);
            out.push(HEX[(b & 0x0F) as usize]);
        }
    }
    HeaderValue::from_bytes(&out).expect("percent-encoded grpc-message is valid HeaderValue")
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'A'..=b'F' => Some(b - b'A' + 10),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    }
}

fn percent_decode_grpc_message(raw: &[u8]) -> String {
    if !raw.contains(&b'%') {
        return String::from_utf8_lossy(raw).into_owned();
    }
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%'
            && i + 2 < raw.len()
            && let (Some(hi), Some(lo)) = (hex_val(raw[i + 1]), hex_val(raw[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(raw[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(crate) fn status_from_header_map(headers: &HeaderMap) -> Option<Status> {
    let raw_status = headers.get("grpc-status")?;
    let code = raw_status
        .to_str()
        .ok()
        .and_then(|s| s.parse::<i32>().ok())
        .map(Code::from_i32)
        .unwrap_or(Code::Unknown);
    let message = headers
        .get("grpc-message")
        .map(|v| percent_decode_grpc_message(v.as_bytes()))
        .unwrap_or_default();
    Some(Status::new(code, message))
}

pub(crate) fn status_trailers(status: &Status) -> Metadata {
    let mut trailers = Metadata::new();
    let code = HeaderValue::from_str(&status.code().to_i32().to_string())
        .unwrap_or_else(|_| HeaderValue::from_static("2"));
    trailers.insert(HeaderName::from_static("grpc-status"), code);
    if !status.message().is_empty() {
        trailers.insert(
            HeaderName::from_static("grpc-message"),
            percent_encode_grpc_message(status.message()),
        );
    }
    trailers
}

/// Runs one unary RPC against an async handler.
///
/// Used by [`invoke_unary`](crate::invoke_unary); not a public entry point.
/// The handler future is not `Send`-bounded. Awaiting it is what lets the
/// connection task poll sibling streams.
pub(crate) async fn call_unary<AReq, Req, Resp, Fut, H>(
    request_alloc: AReq,
    metadata: Metadata,
    framed_request: &[u8],
    handler: H,
) -> UnaryOutcome
where
    AReq: Allocator + Clone,
    Req: Message<Alloc = AReq>,
    Resp: Message,
    Resp::Alloc: Clone,
    Fut: Future<Output = Result<Response<Resp>, Status>>,
    H: FnOnce(Request<Req>) -> Fut,
{
    let payload = match decode_frame(framed_request) {
        Ok(p) => p,
        Err(e) => {
            return UnaryOutcome::from_status(Status::from(e));
        }
    };

    let mut msg = Req::new_in(request_alloc);
    if let Err(e) = msg.merge_from(&mut &payload[..]) {
        return UnaryOutcome::from_status(Status::new(Code::Internal, e.to_string()));
    }

    let request = Request::from_parts(metadata, msg);
    match handler(request).await {
        Ok(response) => {
            let headers = response.metadata().clone();
            let body = response.into_body();
            let mut payload = Vec::new();
            Message::encode(&body, &mut payload);
            let mut body = Vec::with_capacity(frame::HEADER_LEN + payload.len());
            encode_frame(&payload, &mut body);
            UnaryOutcome {
                headers,
                body: Bytes::from(body),
                trailers: status_trailers(&Status::ok()),
            }
        }
        Err(status) => UnaryOutcome::from_status(status),
    }
}

#[cfg(test)]
mod tests {
    use super::{percent_decode_grpc_message, status_from_header_map, status_trailers};
    use crate::status::{Code, Status};
    use ::http::{HeaderMap, HeaderValue};

    #[test]
    fn plain_ascii_message_is_not_percent_encoded() {
        let status = Status::new(Code::InvalidArgument, "bad point");
        let trailers = status_trailers(&status);
        let raw = trailers.get("grpc-message").expect("grpc-message");
        assert_eq!(raw.as_bytes(), b"bad point");
        let decoded = status_from_header_map(trailers.as_header_map()).expect("status");
        assert_eq!(decoded, status);
    }

    #[test]
    fn percent_utf8_and_control_bytes_round_trip() {
        let msg = "100% エラー\n詳細\r\t終わり";
        let status = Status::new(Code::Internal, msg);
        let trailers = status_trailers(&status);
        let raw = trailers
            .get("grpc-message")
            .expect("grpc-message")
            .to_str()
            .expect("ascii header");
        assert!(raw.starts_with("100%25 "));
        assert!(raw.contains("%0A"));
        assert!(raw.contains("%0D"));
        assert!(raw.contains("%09"));
        let decoded = status_from_header_map(trailers.as_header_map()).expect("status");
        assert_eq!(decoded, status);
    }

    #[test]
    fn percent_decode_handles_lowercase_malformed_and_invalid_utf8() {
        assert_eq!(
            percent_decode_grpc_message(b"hello%20world%2f%3a"),
            "hello world/:"
        );
        assert_eq!(
            percent_decode_grpc_message(b"100% done %ZZ %a"),
            "100% done %ZZ %a"
        );
        assert_eq!(
            percent_decode_grpc_message(b"bad%FFbyte"),
            "bad\u{FFFD}byte"
        );

        let mut headers = HeaderMap::new();
        headers.insert("grpc-status", HeaderValue::from_static("3"));
        headers.insert("grpc-message", HeaderValue::from_static("line1%0aline2"));
        let parsed = status_from_header_map(&headers).expect("parsed");
        assert_eq!(parsed, Status::new(Code::InvalidArgument, "line1\nline2"));
    }
}
