//! gRPC length-prefixed data-frame framing (uncompressed).
//!
//! Provides both raw byte-slice framing ([`encode_frame`], [`try_encode_frame`],
//! [`decode_frame`], [`decode_frames`]) and single-buffer [`Message`] framing
//! using [`Message::encode_in`].

use crate::status::{Code, Status};
use ::bytes::{Buf, BufMut, Bytes, BytesMut};
use ::puroro::Message;
use ::std::vec::Vec;
use ::thiserror::Error;

/// Compressed-flag + big-endian length prefix.
pub(crate) const HEADER_LEN: usize = 5;

/// Initial buffer capacity for single-buffer message framing (header + small payload).
const INITIAL_FRAME_CAPACITY: usize = 64;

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

fn check_frame_payload_len(payload_len: usize) -> Result<u32, Status> {
    u32::try_from(payload_len).map_err(|_| {
        Status::new(
            Code::ResourceExhausted,
            format!(
                "gRPC frame payload length {payload_len} exceeds maximum {}",
                u32::MAX
            ),
        )
    })
}

pub(crate) fn frame_buffer_len(payload_len: usize) -> Result<(u32, usize), Status> {
    let len = check_frame_payload_len(payload_len)?;
    let total = HEADER_LEN.checked_add(payload_len).ok_or_else(|| {
        Status::new(
            Code::ResourceExhausted,
            format!("gRPC frame size overflow for payload length {payload_len}"),
        )
    })?;
    Ok((len, total))
}

/// Appends one uncompressed gRPC data frame around `payload`, returning
/// [`Code::ResourceExhausted`] if `payload.len()` exceeds `u32::MAX`.
pub fn try_encode_frame(payload: &[u8], dst: &mut impl BufMut) -> Result<(), Status> {
    let len = check_frame_payload_len(payload.len())?;
    dst.put_u8(0); // compressed flag
    dst.put_u32(len);
    dst.put_slice(payload);
    Ok(())
}

/// Appends one uncompressed gRPC data frame around `payload`.
///
/// # Panics
///
/// Panics if `payload.len()` exceeds `u32::MAX`. Use [`try_encode_frame`] for
/// fallible framing of untrusted or unbounded slices.
pub fn encode_frame(payload: &[u8], dst: &mut impl BufMut) {
    let len = u32::try_from(payload.len()).expect("gRPC frame payload length exceeds u32::MAX");
    dst.put_u8(0); // compressed flag
    dst.put_u32(len);
    dst.put_slice(payload);
}

/// Frames an already-encoded protobuf payload into a single owned [`Bytes`],
/// rejecting payloads whose length exceeds `u32::MAX` or overflows `usize`
/// with the frame header before allocating.
pub(crate) fn encode_payload_frame(payload: &[u8]) -> Result<Bytes, Status> {
    let (len, total) = frame_buffer_len(payload.len())?;
    let mut buf = BytesMut::with_capacity(total);
    buf.put_u8(0);
    buf.put_u32(len);
    buf.put_slice(payload);
    Ok(buf.freeze())
}

/// Encodes `msg` directly into a single gRPC-framed [`Bytes`] buffer.
///
/// Reserves the 5-byte frame header upfront, encodes via [`Message::encode_in`]
/// using `msg.allocator()`, checks `u32::try_from` on the payload length, and
/// patches the big-endian length prefix in place before freezing.
///
/// Uses a single allocation with no copy for payloads fitting in
/// `INITIAL_FRAME_CAPACITY` (59 bytes). Larger messages grow the `BytesMut` in
/// place without a double traversal because [`Message`] does not expose
/// `encoded_len`, and the `u32::MAX` guard runs after encoding.
pub(crate) fn encode_message_frame<M>(msg: &M) -> Result<Bytes, Status>
where
    M: Message,
    M::Alloc: Clone,
{
    let mut buf = BytesMut::with_capacity(INITIAL_FRAME_CAPACITY);
    buf.put_slice(&[0_u8; HEADER_LEN]);
    Message::encode_in(msg, msg.allocator().clone(), &mut buf);
    let payload_len = buf.len() - HEADER_LEN;
    let len = check_frame_payload_len(payload_len)?;
    buf[1..HEADER_LEN].copy_from_slice(&len.to_be_bytes());
    Ok(buf.freeze())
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

#[cfg(test)]
mod tests {
    use super::{
        check_frame_payload_len, decode_frame, encode_frame, encode_message_frame,
        encode_payload_frame, frame_buffer_len, try_encode_frame,
    };
    use crate::status::Code;
    use ::bumpalo::Bump;
    use ::puroro::{Message, StringMut};
    use ::puroro_sample_generated::{Point, Task};
    use ::std::vec::Vec;

    #[test]
    fn encode_message_frame_matches_encode_to_vec_and_round_trips() {
        let cases = [Point::new(), {
            let mut p = Point::new();
            *p.x_mut() = 1234;
            *p.y_mut() = -5678;
            p
        }];
        for point in cases {
            let payload = Message::encode_to_vec(&point);
            let mut expected = Vec::new();
            encode_frame(&payload, &mut expected);

            let framed = encode_message_frame(&point).expect("frame point");
            assert_eq!(&framed[..], expected.as_slice());
            assert_eq!(decode_frame(&framed).expect("decode frame"), &payload[..]);
        }

        let bump = Bump::new();
        let mut large = Task::new_in(&bump);
        large.owner_id_mut().set("owner");
        let title = "x".repeat(256);
        large.title_mut().set(&title);

        let payload = Message::encode_to_vec(&large);
        let mut expected = Vec::new();
        encode_frame(&payload, &mut expected);

        let framed = encode_message_frame(&large).expect("frame large task");
        assert_eq!(&framed[..], expected.as_slice());
        assert_eq!(decode_frame(&framed).expect("decode frame"), &payload[..]);
    }

    #[test]
    fn encode_message_frame_uses_message_allocator_for_nested_len_cache() {
        let bump = Bump::new();
        let mut task = Task::new_in(&bump);
        task.owner_id_mut().set("owner");
        task.assignee_mut().city_mut().set("Tokyo");

        let before = bump.allocated_bytes();
        let framed = encode_message_frame(&task).expect("frame nested task");
        let after = bump.allocated_bytes();
        assert!(
            after > before,
            "expected encode_in length cache to allocate in bump ({before} -> {after})"
        );

        let payload = decode_frame(&framed).expect("decode frame");
        assert_eq!(payload, Message::encode_to_vec(&task).as_slice());
    }

    #[test]
    fn try_encode_frame_encode_payload_frame_and_length_guard() {
        let mut buf = Vec::new();
        try_encode_frame(b"hello", &mut buf).expect("small payload");
        let mut expected = Vec::new();
        encode_frame(b"hello", &mut expected);
        assert_eq!(buf, expected);

        let framed = encode_payload_frame(b"hello").expect("payload frame");
        assert_eq!(&framed[..], expected.as_slice());
        assert_eq!(decode_frame(&framed).expect("decode payload"), b"hello");

        let empty = encode_payload_frame(b"").expect("empty payload frame");
        assert_eq!(&empty[..], &[0_u8, 0, 0, 0, 0]);

        assert_eq!(
            check_frame_payload_len(u32::MAX as usize).expect("u32::MAX allowed"),
            u32::MAX
        );

        #[cfg(target_pointer_width = "64")]
        {
            let err = check_frame_payload_len(u32::MAX as usize + 1).expect_err("overflow");
            assert_eq!(err.code(), Code::ResourceExhausted);
            assert_eq!(
                frame_buffer_len(u32::MAX as usize).expect("u32::MAX fits on 64-bit"),
                (u32::MAX, super::HEADER_LEN + u32::MAX as usize)
            );
            let err = frame_buffer_len(u32::MAX as usize + 1).expect_err("overflow");
            assert_eq!(err.code(), Code::ResourceExhausted);
        }

        #[cfg(target_pointer_width = "32")]
        {
            let err = frame_buffer_len(u32::MAX as usize).expect_err("header + u32::MAX overflow");
            assert_eq!(err.code(), Code::ResourceExhausted);
        }
    }
}
