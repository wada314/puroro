//! gRPC status codes and status values (trailer-oriented).

use ::num_enum::TryFromPrimitive;
use ::std::string::String;
use ::thiserror::Error;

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

#[cfg(test)]
mod tests {
    use super::{Code, Status};
    use ::std::string::String;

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
        type StatusCtor = fn(&'static str) -> Status;
        let cases: [(Code, StatusCtor, &'static str); 16] = [
            (Code::Cancelled, Status::cancelled, "cancelled"),
            (Code::Unknown, Status::unknown, "unknown"),
            (
                Code::InvalidArgument,
                Status::invalid_argument,
                "invalid argument",
            ),
            (
                Code::DeadlineExceeded,
                Status::deadline_exceeded,
                "deadline exceeded",
            ),
            (Code::NotFound, Status::not_found, "not found"),
            (
                Code::AlreadyExists,
                Status::already_exists,
                "already exists",
            ),
            (
                Code::PermissionDenied,
                Status::permission_denied,
                "permission denied",
            ),
            (
                Code::ResourceExhausted,
                Status::resource_exhausted,
                "resource exhausted",
            ),
            (
                Code::FailedPrecondition,
                Status::failed_precondition,
                "failed precondition",
            ),
            (Code::Aborted, Status::aborted, "aborted"),
            (Code::OutOfRange, Status::out_of_range, "out of range"),
            (Code::Unimplemented, Status::unimplemented, "unimplemented"),
            (Code::Internal, Status::internal, "internal"),
            (Code::Unavailable, Status::unavailable, "unavailable"),
            (Code::DataLoss, Status::data_loss, "data loss"),
            (
                Code::Unauthenticated,
                Status::unauthenticated,
                "unauthenticated",
            ),
        ];

        let mut seen = [false; 17];
        for (expected_code, ctor, msg) in cases {
            let idx = expected_code.to_i32() as usize;
            assert!(!seen[idx], "duplicate code entry: {expected_code:?}");
            seen[idx] = true;

            let status = ctor(msg);
            assert_eq!(status.code(), expected_code);
            assert_eq!(status.message(), msg);
            assert!(!status.is_ok());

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
        for raw in 0..=16_i32 {
            let code = Code::try_from(raw).expect("canonical gRPC code");
            let msg = || String::from("owned message");
            let status = match code {
                Code::Ok => {
                    let ok = Status::ok();
                    assert_eq!(ok.code(), Code::Ok);
                    assert_eq!(ok.message(), "");
                    assert!(ok.is_ok());
                    continue;
                }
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
}
