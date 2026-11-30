//! gRPC length-prefixed message framing (uncompressed).

use crate::status::{Code, Status};
use ::bytes::{Buf, BufMut};
use ::core::fmt;
use ::std::error::Error;

/// Compressed-flag + big-endian length prefix.
pub const HEADER_LEN: usize = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameError {
    TruncatedHeader,
    TruncatedPayload { expected: usize, got: usize },
    CompressedNotSupported,
    TrailingBytes { remaining: usize },
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TruncatedHeader => write!(f, "truncated gRPC frame header"),
            Self::TruncatedPayload { expected, got } => {
                write!(f, "truncated gRPC payload: expected {expected}, got {got}")
            }
            Self::CompressedNotSupported => {
                write!(f, "compressed gRPC frames are not supported yet")
            }
            Self::TrailingBytes { remaining } => {
                write!(f, "trailing bytes after gRPC frame ({remaining})")
            }
        }
    }
}

impl Error for FrameError {}

impl From<FrameError> for Status {
    fn from(value: FrameError) -> Self {
        Status::new(Code::Internal, value.to_string())
    }
}

/// Appends one uncompressed gRPC data frame for `payload`.
pub fn encode_message(payload: &[u8], dst: &mut impl BufMut) {
    dst.put_u8(0); // compressed flag
    dst.put_u32(payload.len() as u32);
    dst.put_slice(payload);
}

/// Decodes exactly one uncompressed gRPC data frame from `src`.
///
/// Returns the payload slice inside `src`.
pub fn decode_message(src: &[u8]) -> Result<&[u8], FrameError> {
    if src.len() < HEADER_LEN {
        return Err(FrameError::TruncatedHeader);
    }
    let mut cursor = src;
    let compressed = cursor.get_u8();
    if compressed != 0 {
        return Err(FrameError::CompressedNotSupported);
    }
    let len = cursor.get_u32() as usize;
    if cursor.remaining() < len {
        return Err(FrameError::TruncatedPayload {
            expected: len,
            got: cursor.remaining(),
        });
    }
    if cursor.remaining() > len {
        return Err(FrameError::TrailingBytes {
            remaining: cursor.remaining() - len,
        });
    }
    Ok(&cursor[..len])
}
