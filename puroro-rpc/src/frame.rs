//! gRPC length-prefixed data-frame framing (uncompressed).
//!
//! Provides both raw byte-slice framing ([`encode_frame`], [`try_encode_frame`],
//! [`decode_frame`], [`decode_frames`]) and single-buffer [`Message`] framing
//! using [`Message::encode_in`].

use crate::status::{Code, Status};
use ::bytes::{BufMut, Bytes, BytesMut};
use ::puroro::Message;
use ::std::vec::Vec;
use ::thiserror::Error;

/// Compressed-flag + big-endian length prefix.
pub(crate) const HEADER_LEN: usize = 5;

/// Initial buffer capacity for single-buffer message framing (header + small payload).
const INITIAL_FRAME_CAPACITY: usize = 64;

/// Default maximum inbound gRPC message payload size (4 MiB).
pub const DEFAULT_MAX_DECODING_MESSAGE_SIZE: usize = 4 * 1024 * 1024;

/// Default maximum outbound gRPC message payload size (unlimited up to framing limit `u32::MAX`).
pub const DEFAULT_MAX_ENCODING_MESSAGE_SIZE: usize = usize::MAX;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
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

pub(crate) fn check_encoding_payload_len(
    payload_len: usize,
    max_encoding_message_size: usize,
) -> Result<(), Status> {
    if payload_len > max_encoding_message_size {
        return Err(Status::new(
            Code::ResourceExhausted,
            format!(
                "gRPC outbound message length {payload_len} exceeds maximum {max_encoding_message_size}"
            ),
        ));
    }
    Ok(())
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
/// rejecting payloads whose length exceeds `max_encoding_message_size`,
/// `u32::MAX`, or overflows `usize` with the frame header before allocating.
pub(crate) fn encode_payload_frame_with_limit(
    payload: &[u8],
    max_encoding_message_size: usize,
) -> Result<Bytes, Status> {
    check_encoding_payload_len(payload.len(), max_encoding_message_size)?;
    let (len, total) = frame_buffer_len(payload.len())?;
    let mut buf = BytesMut::with_capacity(total);
    buf.put_u8(0);
    buf.put_u32(len);
    buf.put_slice(payload);
    Ok(buf.freeze())
}

/// Frames an already-encoded protobuf payload into a single owned [`Bytes`],
/// rejecting payloads whose length exceeds `u32::MAX` or overflows `usize`
/// with the frame header before allocating.
#[cfg(test)]
pub(crate) fn encode_payload_frame(payload: &[u8]) -> Result<Bytes, Status> {
    encode_payload_frame_with_limit(payload, DEFAULT_MAX_ENCODING_MESSAGE_SIZE)
}

/// Encodes `msg` directly into a single gRPC-framed [`Bytes`] buffer, enforcing
/// `max_encoding_message_size` and the `u32::MAX` framing limit.
///
/// Reserves the 5-byte frame header upfront, encodes via [`Message::encode_in`]
/// using `msg.allocator()`, checks `max_encoding_message_size` and
/// `u32::try_from` on the payload length, and patches the big-endian length
/// prefix in place before freezing.
///
/// Uses a single allocation with no copy for payloads fitting in
/// `INITIAL_FRAME_CAPACITY` (59 bytes). Larger messages grow the `BytesMut` in
/// place without a double traversal because [`Message`] does not expose
/// `encoded_len`, so both size guards run after encoding.
pub(crate) fn encode_message_frame_with_limit<M>(
    msg: &M,
    max_encoding_message_size: usize,
) -> Result<Bytes, Status>
where
    M: Message,
    M::Alloc: Clone,
{
    let mut buf = BytesMut::with_capacity(INITIAL_FRAME_CAPACITY);
    buf.put_slice(&[0_u8; HEADER_LEN]);
    Message::encode_in(msg, msg.allocator().clone(), &mut buf);
    let payload_len = buf.len() - HEADER_LEN;
    check_encoding_payload_len(payload_len, max_encoding_message_size)?;
    let len = check_frame_payload_len(payload_len)?;
    buf[1..HEADER_LEN].copy_from_slice(&len.to_be_bytes());
    Ok(buf.freeze())
}

/// Encodes `msg` directly into a single gRPC-framed [`Bytes`] buffer using
/// [`DEFAULT_MAX_ENCODING_MESSAGE_SIZE`].
#[cfg(test)]
pub(crate) fn encode_message_frame<M>(msg: &M) -> Result<Bytes, Status>
where
    M: Message,
    M::Alloc: Clone,
{
    encode_message_frame_with_limit(msg, DEFAULT_MAX_ENCODING_MESSAGE_SIZE)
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

/// Parsed 5-byte uncompressed gRPC frame header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FrameHeader {
    pub(crate) payload_len: usize,
}

/// Parses a complete 5-byte gRPC frame header, checking length before the
/// compression flag so short buffers always report [`FrameError::TruncatedHeader`].
pub(crate) fn parse_frame_header(src: &[u8]) -> Result<FrameHeader, FrameError> {
    if src.len() < HEADER_LEN {
        return Err(FrameError::TruncatedHeader);
    }
    if src[0] != 0 {
        return Err(FrameError::CompressedNotSupported);
    }
    let payload_len = u32::from_be_bytes([src[1], src[2], src[3], src[4]]) as usize;
    Ok(FrameHeader { payload_len })
}

/// Validates a partial or complete 5-byte frame header against compression and
/// `max_decoding_message_size`, returning `Ok(Some(HEADER_LEN + payload_len))`
/// once all 5 bytes are available.
pub(crate) fn inspect_frame_header(
    buf: &[u8],
    max_decoding_message_size: usize,
) -> Result<Option<usize>, Status> {
    if buf.is_empty() {
        return Ok(None);
    }
    if buf[0] != 0 {
        return Err(Status::from(FrameError::CompressedNotSupported));
    }
    if buf.len() < HEADER_LEN {
        return Ok(None);
    }
    let header = parse_frame_header(buf).map_err(Status::from)?;
    if header.payload_len > max_decoding_message_size {
        return Err(Status::new(
            Code::ResourceExhausted,
            format!(
                "gRPC message length {} exceeds maximum {max_decoding_message_size}",
                header.payload_len
            ),
        ));
    }
    let total = HEADER_LEN
        .checked_add(header.payload_len)
        .ok_or_else(|| Status::new(Code::ResourceExhausted, "gRPC frame size overflow"))?;
    Ok(Some(total))
}

/// Decodes one protobuf message payload with `alloc` and enforces required-field
/// validation when `M::MAY_HAVE_REQUIRED` is true.
pub(crate) fn decode_message_payload<M>(payload: &[u8], alloc: M::Alloc) -> Result<M, Status>
where
    M: Message,
    M::Alloc: Clone,
{
    let mut msg = M::new_in(alloc);
    msg.merge_from(&mut &payload[..])
        .map_err(|e| Status::new(Code::Internal, e.to_string()))?;
    if M::MAY_HAVE_REQUIRED {
        msg.validate()
            .map_err(|e| Status::new(Code::Internal, e.to_string()))?;
    }
    Ok(msg)
}

fn decode_next_frame<'a>(src: &mut &'a [u8]) -> Result<&'a [u8], FrameError> {
    let header = parse_frame_header(src)?;
    let rest = &src[HEADER_LEN..];
    if rest.len() < header.payload_len {
        return Err(FrameError::TruncatedPayload {
            expected: header.payload_len,
            got: rest.len(),
        });
    }
    let (payload, remaining) = rest.split_at(header.payload_len);
    *src = remaining;
    Ok(payload)
}

#[cfg(test)]
mod tests {
    use super::{
        DEFAULT_MAX_ENCODING_MESSAGE_SIZE, FrameError, FrameHeader, HEADER_LEN,
        check_frame_payload_len, decode_frame, decode_message_payload, encode_frame,
        encode_message_frame, encode_message_frame_with_limit, encode_payload_frame,
        encode_payload_frame_with_limit, frame_buffer_len, inspect_frame_header,
        parse_frame_header, try_encode_frame,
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
    fn encode_with_limit_enforces_exact_over_and_zero_limits() {
        assert_eq!(DEFAULT_MAX_ENCODING_MESSAGE_SIZE, usize::MAX);

        // encode_payload_frame_with_limit: limit 0 allows empty and rejects 1 byte.
        let empty = encode_payload_frame_with_limit(b"", 0).expect("empty fits limit 0");
        assert_eq!(&empty[..], &[0_u8, 0, 0, 0, 0]);
        let err = encode_payload_frame_with_limit(b"a", 0).expect_err("1 byte exceeds limit 0");
        assert_eq!(err.code(), Code::ResourceExhausted);
        assert!(err.message().contains('1'), "{err}");
        assert!(err.message().contains('0'), "{err}");

        // encode_payload_frame_with_limit: exact limit succeeds, limit + 1 fails.
        let payload = b"hello";
        let framed = encode_payload_frame_with_limit(payload, payload.len()).expect("exact limit");
        assert_eq!(decode_frame(&framed).expect("decode frame"), payload);
        let err = encode_payload_frame_with_limit(b"hello!", payload.len())
            .expect_err("payload len + 1 should fail");
        assert_eq!(err.code(), Code::ResourceExhausted);
        assert!(err.message().contains('6'), "{err}");
        assert!(err.message().contains('5'), "{err}");

        // encode_message_frame_with_limit: limit 0 allows empty message and rejects non-empty.
        let empty_point = Point::new();
        let framed_empty =
            encode_message_frame_with_limit(&empty_point, 0).expect("empty message fits limit 0");
        assert_eq!(&framed_empty[..], &[0_u8, 0, 0, 0, 0]);

        let mut pt = Point::new();
        *pt.x_mut() = 1;
        let pt_bytes = Message::encode_to_vec(&pt);
        assert!(!pt_bytes.is_empty());
        let err = encode_message_frame_with_limit(&pt, 0).expect_err("non-empty exceeds limit 0");
        assert_eq!(err.code(), Code::ResourceExhausted);
        assert!(err.message().contains(&pt_bytes.len().to_string()), "{err}");
        assert!(err.message().contains('0'), "{err}");

        // encode_message_frame_with_limit: exact limit succeeds, limit - 1 fails.
        let framed_pt = encode_message_frame_with_limit(&pt, pt_bytes.len()).expect("exact limit");
        assert_eq!(
            decode_frame(&framed_pt).expect("decode frame"),
            pt_bytes.as_slice()
        );
        let err = encode_message_frame_with_limit(&pt, pt_bytes.len() - 1)
            .expect_err("message len exceeds limit - 1");
        assert_eq!(err.code(), Code::ResourceExhausted);
        assert!(err.message().contains(&pt_bytes.len().to_string()), "{err}");
        assert!(
            err.message().contains(&(pt_bytes.len() - 1).to_string()),
            "{err}"
        );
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

    #[test]
    fn parse_and_inspect_frame_header_cases() {
        // Short buffers report TruncatedHeader even if the first byte is non-zero.
        assert_eq!(
            parse_frame_header(&[1_u8, 0, 0, 0]),
            Err(FrameError::TruncatedHeader)
        );
        assert_eq!(
            parse_frame_header(&[1_u8, 0, 0, 0, 0]),
            Err(FrameError::CompressedNotSupported)
        );
        assert_eq!(
            parse_frame_header(&[0_u8, 0, 0, 0, 42]),
            Ok(FrameHeader { payload_len: 42 })
        );

        // inspect_frame_header handles empty, partial, compressed 1-byte, zero, exact, and over limit.
        assert_eq!(inspect_frame_header(&[], 64).expect("empty"), None);
        assert_eq!(
            inspect_frame_header(&[0_u8, 0, 0], 64).expect("partial"),
            None
        );
        assert_eq!(
            inspect_frame_header(&[1_u8], 64)
                .expect_err("compressed 1-byte")
                .code(),
            Code::Internal
        );
        assert_eq!(
            inspect_frame_header(&[0_u8, 0, 0, 0, 0], 0).expect("zero payload"),
            Some(HEADER_LEN)
        );
        assert_eq!(
            inspect_frame_header(&[0_u8, 0, 0, 0, 64], 64).expect("exact limit"),
            Some(HEADER_LEN + 64)
        );
        let err = inspect_frame_header(&[0_u8, 0, 0, 0, 65], 64).expect_err("over limit");
        assert_eq!(err.code(), Code::ResourceExhausted);
        assert!(err.message().contains("65"));
        assert!(err.message().contains("64"));
    }

    #[test]
    fn decode_message_payload_validates_required_and_wire_errors() {
        let bump = Bump::new();
        let mut valid = Task::new_in(&bump);
        valid.owner_id_mut().set("alice");
        valid.title_mut().set("ship");
        let valid_bytes = Message::encode_to_vec(&valid);
        let decoded: Task<&Bump> = decode_message_payload(&valid_bytes, &bump).expect("valid task");
        assert_eq!(decoded.owner_id().unwrap_or_default(), "alice");
        assert_eq!(decoded.title().unwrap_or_default(), "ship");

        let mut missing = Task::new_in(&bump);
        missing.title_mut().set("no owner");
        let missing_bytes = Message::encode_to_vec(&missing);
        let err = decode_message_payload::<Task<&Bump>>(&missing_bytes, &bump)
            .expect_err("missing required field");
        assert_eq!(err.code(), Code::Internal);
        assert!(err.message().contains("required field"));

        let err = decode_message_payload::<Point<&Bump>>(&[0xff_u8, 0xff], &bump)
            .expect_err("malformed bytes");
        assert_eq!(err.code(), Code::Internal);
    }
}
