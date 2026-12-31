//! gRPC status codes and status values (trailer-oriented).

use crate::metadata::Metadata;
use ::http::{HeaderMap, HeaderName, HeaderValue};
use ::num_enum::TryFromPrimitive;
use ::std::string::String;
use ::std::vec::Vec;
use ::thiserror::Error;

/// Canonical gRPC status code (numeric wire value of `grpc-status`).
///
/// Numbers and names match [`google.rpc.Code`] and the gRPC status-codes guide:
/// - <https://github.com/googleapis/googleapis/blob/master/google/rpc/code.proto>
/// - <https://grpc.io/docs/guides/status-codes/>
///
/// [`google.rpc.Code`]: https://github.com/googleapis/googleapis/blob/master/google/rpc/code.proto
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, TryFromPrimitive)]
#[repr(i32)]
pub enum Code {
    #[default]
    Ok = 0,
    Cancelled = 1,
    Unknown = 2,
    InvalidArgument = 3,
    DeadlineExceeded = 4,
    NotFound = 5,
    AlreadyExists = 6,
    PermissionDenied = 7,
    ResourceExhausted = 8,
    FailedPrecondition = 9,
    Aborted = 10,
    OutOfRange = 11,
    Unimplemented = 12,
    Internal = 13,
    Unavailable = 14,
    DataLoss = 15,
    Unauthenticated = 16,
}

impl Code {
    /// Parses a numeric code; values outside [`google.rpc.Code`] become
    /// [`Code::Unknown`].
    ///
    /// [`google.rpc.Code`]: https://github.com/googleapis/googleapis/blob/master/google/rpc/code.proto
    pub fn from_i32(value: i32) -> Self {
        Self::try_from(value).unwrap_or(Self::Unknown)
    }

    pub fn to_i32(self) -> i32 {
        self as i32
    }

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "0",
            Self::Cancelled => "1",
            Self::Unknown => "2",
            Self::InvalidArgument => "3",
            Self::DeadlineExceeded => "4",
            Self::NotFound => "5",
            Self::AlreadyExists => "6",
            Self::PermissionDenied => "7",
            Self::ResourceExhausted => "8",
            Self::FailedPrecondition => "9",
            Self::Aborted => "10",
            Self::OutOfRange => "11",
            Self::Unimplemented => "12",
            Self::Internal => "13",
            Self::Unavailable => "14",
            Self::DataLoss => "15",
            Self::Unauthenticated => "16",
        }
    }
}

impl From<Code> for i32 {
    fn from(code: Code) -> Self {
        code.to_i32()
    }
}

/// A gRPC status carried primarily in HTTP trailers (`grpc-status` /
/// `grpc-message`).
///
/// The human-readable [`message`](Self::message) is a normal `String` (global
/// allocator). It is short trailer text destined for `HeaderValue`, not a
/// protobuf payload, so it is intentionally outside the `AReq` / `AResp`
/// message-allocator story.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("grpc status {code:?}: {message}")]
pub struct Status {
    code: Code,
    message: String,
}

impl Status {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn ok() -> Self {
        Self::new(Code::Ok, "")
    }

    /// Creates a status with [`Code::Cancelled`].
    pub fn cancelled(message: impl Into<String>) -> Self {
        Self::new(Code::Cancelled, message)
    }

    /// Creates a status with [`Code::Unknown`].
    pub fn unknown(message: impl Into<String>) -> Self {
        Self::new(Code::Unknown, message)
    }

    /// Creates a status with [`Code::InvalidArgument`].
    pub fn invalid_argument(message: impl Into<String>) -> Self {
        Self::new(Code::InvalidArgument, message)
    }

    /// Creates a status with [`Code::DeadlineExceeded`].
    pub fn deadline_exceeded(message: impl Into<String>) -> Self {
        Self::new(Code::DeadlineExceeded, message)
    }

    /// Creates a status with [`Code::NotFound`].
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(Code::NotFound, message)
    }

    /// Creates a status with [`Code::AlreadyExists`].
    pub fn already_exists(message: impl Into<String>) -> Self {
        Self::new(Code::AlreadyExists, message)
    }

    /// Creates a status with [`Code::PermissionDenied`].
    pub fn permission_denied(message: impl Into<String>) -> Self {
        Self::new(Code::PermissionDenied, message)
    }

    /// Creates a status with [`Code::ResourceExhausted`].
    pub fn resource_exhausted(message: impl Into<String>) -> Self {
        Self::new(Code::ResourceExhausted, message)
    }

    /// Creates a status with [`Code::FailedPrecondition`].
    pub fn failed_precondition(message: impl Into<String>) -> Self {
        Self::new(Code::FailedPrecondition, message)
    }

    /// Creates a status with [`Code::Aborted`].
    pub fn aborted(message: impl Into<String>) -> Self {
        Self::new(Code::Aborted, message)
    }

    /// Creates a status with [`Code::OutOfRange`].
    pub fn out_of_range(message: impl Into<String>) -> Self {
        Self::new(Code::OutOfRange, message)
    }

    /// Creates a status with [`Code::Unimplemented`].
    pub fn unimplemented(message: impl Into<String>) -> Self {
        Self::new(Code::Unimplemented, message)
    }

    /// Creates a status with [`Code::Internal`].
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(Code::Internal, message)
    }

    /// Creates a status with [`Code::Unavailable`].
    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new(Code::Unavailable, message)
    }

    /// Creates a status with [`Code::DataLoss`].
    pub fn data_loss(message: impl Into<String>) -> Self {
        Self::new(Code::DataLoss, message)
    }

    /// Creates a status with [`Code::Unauthenticated`].
    pub fn unauthenticated(message: impl Into<String>) -> Self {
        Self::new(Code::Unauthenticated, message)
    }

    pub fn code(&self) -> Code {
        self.code
    }

    /// Returns `true` if the status code is [`Code::Ok`].
    pub fn is_ok(&self) -> bool {
        self.code == Code::Ok
    }

    /// Text of the `grpc-message` trailer (may be empty).
    pub fn message(&self) -> &str {
        &self.message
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
    let code = HeaderValue::from_static(status.code().as_str());
    trailers.insert(HeaderName::from_static("grpc-status"), code);
    if !status.message().is_empty() {
        trailers.insert(
            HeaderName::from_static("grpc-message"),
            percent_encode_grpc_message(status.message()),
        );
    }
    trailers
}

#[cfg(test)]
mod tests {
    use super::{
        Code, Status, percent_decode_grpc_message, status_from_header_map, status_trailers,
    };
    use ::http::{HeaderMap, HeaderValue};
    use ::std::collections::HashSet;
    use ::std::string::String;

    // Canonical `google.rpc.Code` spans contiguous discriminants `0..=16`.
    const MAX_CANONICAL_CODE: i32 = 16;
    const CANONICAL_CODE_COUNT: usize = (MAX_CANONICAL_CODE + 1) as usize;

    #[test]
    fn ok_and_is_ok() {
        let ok = Status::ok();
        assert_eq!(ok.code(), Code::Ok);
        assert_eq!(ok.message(), "");
        assert!(ok.is_ok());

        let explicit_ok = Status::new(Code::Ok, "explicit ok");
        assert_eq!(explicit_ok.code(), Code::Ok);
        assert_eq!(explicit_ok.message(), "explicit ok");
        assert!(explicit_ok.is_ok());

        let non_ok = Status::new(Code::Internal, "");
        assert_eq!(non_ok.code(), Code::Internal);
        assert_eq!(non_ok.message(), "");
        assert!(!non_ok.is_ok());
    }

    #[test]
    fn convenience_constructors_str_and_empty_messages() {
        type StatusCtor = fn(&str) -> Status;
        // Wrap constructors in closures so they coerce to `for<'a> fn(&'a str) -> Status`.
        let cases: [(Code, StatusCtor, &str); CANONICAL_CODE_COUNT - 1] = [
            (Code::Cancelled, |m| Status::cancelled(m), "cancelled"),
            (Code::Unknown, |m| Status::unknown(m), "unknown"),
            (
                Code::InvalidArgument,
                |m| Status::invalid_argument(m),
                "invalid argument",
            ),
            (
                Code::DeadlineExceeded,
                |m| Status::deadline_exceeded(m),
                "deadline exceeded",
            ),
            (Code::NotFound, |m| Status::not_found(m), "not found"),
            (
                Code::AlreadyExists,
                |m| Status::already_exists(m),
                "already exists",
            ),
            (
                Code::PermissionDenied,
                |m| Status::permission_denied(m),
                "permission denied",
            ),
            (
                Code::ResourceExhausted,
                |m| Status::resource_exhausted(m),
                "resource exhausted",
            ),
            (
                Code::FailedPrecondition,
                |m| Status::failed_precondition(m),
                "failed precondition",
            ),
            (Code::Aborted, |m| Status::aborted(m), "aborted"),
            (
                Code::OutOfRange,
                |m| Status::out_of_range(m),
                "out of range",
            ),
            (
                Code::Unimplemented,
                |m| Status::unimplemented(m),
                "unimplemented",
            ),
            (Code::Internal, |m| Status::internal(m), "internal"),
            (Code::Unavailable, |m| Status::unavailable(m), "unavailable"),
            (Code::DataLoss, |m| Status::data_loss(m), "data loss"),
            (
                Code::Unauthenticated,
                |m| Status::unauthenticated(m),
                "unauthenticated",
            ),
        ];

        let mut seen = [false; CANONICAL_CODE_COUNT];
        for (expected_code, ctor, msg) in cases {
            let idx = usize::try_from(expected_code.to_i32()).expect("non-negative code");
            assert!(!seen[idx], "duplicate code entry: {expected_code:?}");
            seen[idx] = true;

            let status = ctor(msg);
            assert_eq!(status.code(), expected_code);
            assert_eq!(status.message(), msg);
            assert!(!status.is_ok());

            let owned = String::from(msg);
            let borrowed = ctor(owned.as_str());
            assert_eq!(borrowed.code(), expected_code);
            assert_eq!(borrowed.message(), msg);
            assert!(!borrowed.is_ok());

            let empty = ctor("");
            assert_eq!(empty.code(), expected_code);
            assert_eq!(empty.message(), "");
            assert!(!empty.is_ok());
        }

        assert!(!seen[0]);
        assert!(seen[1..].iter().all(|&present| present));
    }

    #[test]
    fn convenience_constructors_accept_owned_string_exhaustively() {
        assert!(
            Code::try_from(MAX_CANONICAL_CODE + 1).is_err(),
            "update MAX_CANONICAL_CODE for new Code variants"
        );

        for raw in 0..=MAX_CANONICAL_CODE {
            let code = Code::try_from(raw).expect("canonical gRPC code");
            let msg = || String::from("owned message");
            let status = match code {
                // `Status::ok()` assertions live in `ok_and_is_ok`.
                Code::Ok => continue,
                Code::Cancelled => Status::cancelled(msg()),
                Code::Unknown => Status::unknown(msg()),
                Code::InvalidArgument => Status::invalid_argument(msg()),
                Code::DeadlineExceeded => Status::deadline_exceeded(msg()),
                Code::NotFound => Status::not_found(msg()),
                Code::AlreadyExists => Status::already_exists(msg()),
                Code::PermissionDenied => Status::permission_denied(msg()),
                Code::ResourceExhausted => Status::resource_exhausted(msg()),
                Code::FailedPrecondition => Status::failed_precondition(msg()),
                Code::Aborted => Status::aborted(msg()),
                Code::OutOfRange => Status::out_of_range(msg()),
                Code::Unimplemented => Status::unimplemented(msg()),
                Code::Internal => Status::internal(msg()),
                Code::Unavailable => Status::unavailable(msg()),
                Code::DataLoss => Status::data_loss(msg()),
                Code::Unauthenticated => Status::unauthenticated(msg()),
            };

            assert_eq!(status.code(), code);
            assert_eq!(status.message(), "owned message");
            assert!(!status.is_ok());
        }
    }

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

    #[test]
    fn status_trailers_round_trips_all_canonical_codes() {
        for raw in 0..=MAX_CANONICAL_CODE {
            let code = Code::try_from(raw).expect("canonical gRPC code");
            let status = Status::new(code, "msg");
            let trailers = status_trailers(&status);
            assert_eq!(
                trailers.get("grpc-status").and_then(|v| v.to_str().ok()),
                Some(code.as_str())
            );
            let decoded = status_from_header_map(trailers.as_header_map()).expect("decoded");
            assert_eq!(decoded, status);
        }
    }

    #[test]
    fn code_default_hash_and_from_i32() {
        assert_eq!(Code::default(), Code::Ok);
        assert_eq!(i32::from(Code::Ok), 0);
        assert_eq!(i32::from(Code::InvalidArgument), 3);

        let mut set = HashSet::new();
        set.insert(Code::Ok);
        set.insert(Code::Internal);
        assert!(set.contains(&Code::Ok));
        assert!(set.contains(&Code::Internal));
        assert!(!set.contains(&Code::NotFound));
    }
}
