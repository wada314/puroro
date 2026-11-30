//! gRPC status codes and status values (trailer-oriented).

use ::core::fmt;
use ::num_enum::TryFromPrimitive;
use ::std::error::Error;
use ::std::string::String;

/// Canonical gRPC status code (numeric wire value of `grpc-status`).
///
/// Numbers and names match [`google.rpc.Code`] and the gRPC status-codes guide:
/// - <https://github.com/googleapis/googleapis/blob/master/google/rpc/code.proto>
/// - <https://grpc.io/docs/guides/status-codes/>
///
/// [`google.rpc.Code`]: https://github.com/googleapis/googleapis/blob/master/google/rpc/code.proto
#[derive(Debug, Clone, Copy, PartialEq, Eq, TryFromPrimitive)]
#[repr(i32)]
pub enum Code {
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
}

/// A gRPC status carried primarily in HTTP trailers (`grpc-status` /
/// `grpc-message`).
///
/// The human-readable [`message`](Self::message) is a normal `String` (global
/// allocator). It is short trailer text destined for `HeaderValue`, not a
/// protobuf payload, so it is intentionally outside the `AReq` / `AResp`
/// message-allocator story.
#[derive(Debug, Clone, PartialEq, Eq)]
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

    pub fn code(&self) -> Code {
        self.code
    }

    /// Text of the `grpc-message` trailer (may be empty).
    pub fn message(&self) -> &str {
        &self.message
    }

    /// Status with [`Code::Internal`] (not a crate-private helper).
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(Code::Internal, message)
    }

    /// Status with [`Code::InvalidArgument`].
    pub fn invalid_argument(message: impl Into<String>) -> Self {
        Self::new(Code::InvalidArgument, message)
    }
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "grpc status {:?}: {}", self.code, self.message)
    }
}

impl Error for Status {}
