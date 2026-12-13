//! gRPC length-prefixed data-frame framing (uncompressed).
//!
//! These helpers wrap or unwrap an already-serialized protobuf wire body.
//! They do not call [`Message`](::puroro::Message) encode/decode.

use crate::status::{Code, Status};
use ::bytes::{Buf, BufMut};
use ::std::vec::Vec;
use ::thiserror::Error;

/// Compressed-flag + big-endian length prefix.
pub(crate) const HEADER_LEN: usize = 5;

/// Default maximum inbound gRPC message payload size (4 MiB).
pub const DEFAULT_MAX_DECODING_MESSAGE_SIZE: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum FrameError {
    #[error("truncated gRPC frame header")]
    TruncatedHeader,
    #[error("truncated gRPC payload: expected {expected}, got {got}")]
    TruncatedPayload { expected: usize, got: usize },
    #[error("compressed gRPC frames are not supported yet")]
    CompressedNotSupported,
    #[error("trailing bytes after gRPC frame ({remaining})")]
    TrailingBytes { remaining: usize },
}

impl From<FrameError> for Status {
    fn from(value: FrameError) -> Self {
        Status::new(Code::Internal, value.to_string())
    }
}

/// Appends one uncompressed gRPC data frame around `payload`.
pub fn encode_frame(payload: &[u8], dst: &mut impl BufMut) {
    dst.put_u8(0); // compressed flag
    dst.put_u32(payload.len() as u32);
    dst.put_slice(payload);
}

/// Unwraps exactly one uncompressed gRPC data frame from `src`.
///
/// Returns the payload slice inside `src` (still protobuf wire bytes).
/// Rejects trailing bytes; use [`decode_frames`] for a multi-message body.
pub fn decode_frame(src: &[u8]) -> Result<&[u8], FrameError> {
    let mut remaining = src;
    let payload = decode_next_frame(&mut remaining)?;
    if !remaining.is_empty() {
        return Err(FrameError::TrailingBytes {
            remaining: remaining.len(),
        });
    }
    Ok(payload)
}

/// Unwraps zero or more consecutive uncompressed gRPC data frames.
///
/// Used for server-streaming response bodies (and any multi-message DATA).
pub fn decode_frames(src: &[u8]) -> Result<Vec<&[u8]>, FrameError> {
    let mut remaining = src;
    let mut out = Vec::new();
    while !remaining.is_empty() {
        out.push(decode_next_frame(&mut remaining)?);
    }
    Ok(out)
}

fn decode_next_frame<'a>(src: &mut &'a [u8]) -> Result<&'a [u8], FrameError> {
    if src.len() < HEADER_LEN {
        return Err(FrameError::TruncatedHeader);
    }
    let mut cursor = *src;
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
    let payload = &cursor[..len];
    cursor.advance(len);
    *src = cursor;
    Ok(payload)
}
