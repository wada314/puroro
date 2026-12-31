//! Custom-transport, framing, and buffered mock plumbing.
//!
//! End-user application code normally uses the crate-root types (or `h2` when
//! feature `h2` is enabled). Reach into this module when implementing a custom
//! transport around [`crate::Server::dispatch`] / [`crate::codegen::Service::call`],
//! manipulating raw gRPC length-prefixed frames, or driving
//! [`crate::Server::serve`] / [`crate::Server::handle`] in buffered mock tests.
//!
//! Concrete dial/listen (`SocketAddr`, `TcpStream`, `h2` crate) stays out of
//! this module.

pub use crate::byte_chunks::{ByteChunkSender, ByteChunkStream, byte_chunk_channel};
pub use crate::frame::{FrameError, decode_frame, decode_frames, encode_frame, try_encode_frame};
pub use crate::grpc_write::{ResponseWriteFuture, ResponseWriter};

use crate::frame::{
    DEFAULT_MAX_ENCODING_MESSAGE_SIZE, check_encoding_payload_len, encode_payload_frame_with_limit,
    frame_buffer_len,
};
use crate::grpc_write;
use crate::metadata::Metadata;
use crate::status::{Code, Status, status_from_header_map, status_trailers};
use ::bytes::{Bytes, BytesMut};
use ::core::mem;

/// One inbound call ready for gRPC dispatch (unary or buffered server-streaming).
///
/// This is the HTTP/2-stream-shaped input to the core server: `:path`, request
/// headers (as [`Metadata`]), and the complete request body bytes (gRPC
/// length-prefixed frame). [`respond`](BufferedIncoming::respond) writes the HTTP
/// response headers, body, and **trailers** (`grpc-status` lives in trailers).
pub trait BufferedIncoming {
    /// Transport-level failure while writing the response.
    type Error;

    /// HTTP `:path` (gRPC method path).
    fn path(&self) -> &str;

    /// Request headers for this call.
    fn metadata(&self) -> &Metadata;

    /// Complete uncompressed gRPC request body (length-prefixed frame).
    fn body(&self) -> &[u8];

    /// Send response headers, body, and trailers for this call.
    fn respond(self, outcome: CallOutcome) -> Result<(), Self::Error>;
}

/// Wire result of a call: initial response headers, framed body, and trailers
/// (including `grpc-status` / `grpc-message`).
///
/// For server-streaming the body holds consecutive gRPC frames drained from
/// the handler [`crate::Stream`] ([`decode_frames`]); unary still has exactly
/// one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallOutcome {
    /// Initial response headers (gRPC call metadata before the data frame).
    pub headers: Metadata,
    pub body: Bytes,
    /// Trailing headers for this call (`grpc-status`, optional `grpc-message`, …).
    pub trailers: Metadata,
}

impl CallOutcome {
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

#[derive(Debug, Default)]
enum BodyBuf {
    #[default]
    Empty,
    Single(Bytes),
    Multi(BytesMut),
}

impl BodyBuf {
    fn push(&mut self, framed: Bytes) {
        if framed.is_empty() {
            return;
        }
        match mem::take(self) {
            Self::Empty => *self = Self::Single(framed),
            Self::Single(first) => {
                let mut combined = BytesMut::with_capacity(first.len() + framed.len());
                combined.extend_from_slice(&first);
                combined.extend_from_slice(&framed);
                *self = Self::Multi(combined);
            }
            Self::Multi(mut buf) => {
                buf.extend_from_slice(&framed);
                *self = Self::Multi(buf);
            }
        }
    }

    fn push_raw_message(&mut self, protobuf_payload: &[u8]) -> Result<(), Status> {
        match self {
            Self::Empty => {
                let framed = encode_payload_frame_with_limit(
                    protobuf_payload,
                    DEFAULT_MAX_ENCODING_MESSAGE_SIZE,
                )?;
                *self = Self::Single(framed);
                Ok(())
            }
            Self::Single(_) => {
                let (_len, frame_total) = frame_buffer_len(protobuf_payload.len())?;
                let first = match mem::take(self) {
                    Self::Single(first) => first,
                    _ => unreachable!(),
                };
                let Some(total) = first.len().checked_add(frame_total) else {
                    *self = Self::Single(first);
                    return Err(Status::new(
                        Code::ResourceExhausted,
                        "gRPC response buffer size overflow",
                    ));
                };
                let mut combined = BytesMut::with_capacity(total);
                combined.extend_from_slice(&first);
                if let Err(err) = try_encode_frame(protobuf_payload, &mut combined) {
                    *self = Self::Single(first);
                    return Err(err);
                }
                *self = Self::Multi(combined);
                Ok(())
            }
            Self::Multi(buf) => try_encode_frame(protobuf_payload, buf),
        }
    }

    fn into_bytes(self) -> Bytes {
        match self {
            Self::Empty => Bytes::new(),
            Self::Single(bytes) => bytes,
            Self::Multi(buf) => buf.freeze(),
        }
    }

    fn clone_bytes(&self) -> Bytes {
        match self {
            Self::Empty => Bytes::new(),
            Self::Single(bytes) => bytes.clone(),
            Self::Multi(buf) => Bytes::copy_from_slice(buf),
        }
    }
}

/// Accumulates headers / framed body / trailers into a [`CallOutcome`].
#[derive(Debug, Default)]
pub(crate) struct OutcomeWriter {
    headers: Metadata,
    body: BodyBuf,
    trailers: Metadata,
    headers_sent: bool,
    finished: bool,
}

impl OutcomeWriter {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn into_outcome(self) -> CallOutcome {
        CallOutcome {
            headers: self.headers,
            body: self.body.into_bytes(),
            trailers: self.trailers,
        }
    }

    pub(crate) fn clone_outcome(&self) -> CallOutcome {
        CallOutcome {
            headers: self.headers.clone(),
            body: self.body.clone_bytes(),
            trailers: self.trailers.clone(),
        }
    }

    pub(crate) fn push_message(&mut self, protobuf_payload: &[u8]) -> Result<(), Status> {
        if self.finished {
            return Err(Status::new(Code::Internal, "response already finished"));
        }
        if !self.headers_sent {
            let framed = encode_payload_frame_with_limit(
                protobuf_payload,
                self.max_encoding_message_size(),
            )?;
            self.send_headers(&Metadata::new())?;
            self.body.push(framed);
            return Ok(());
        }
        check_encoding_payload_len(protobuf_payload.len(), self.max_encoding_message_size())?;
        self.body.push_raw_message(protobuf_payload)
    }

    pub(crate) fn push_framed(&mut self, framed: Bytes) -> Result<(), Status> {
        if self.finished {
            return Err(Status::new(Code::Internal, "response already finished"));
        }
        if !self.headers_sent {
            self.send_headers(&Metadata::new())?;
        }
        self.body.push(framed);
        Ok(())
    }
}

impl ResponseWriter for OutcomeWriter {
    fn send_headers(&mut self, metadata: &Metadata) -> Result<(), Status> {
        if self.finished {
            return Err(Status::new(Code::Internal, "response already finished"));
        }
        if self.headers_sent {
            return Err(Status::new(Code::Internal, "response headers already sent"));
        }
        self.headers = metadata.clone();
        self.headers_sent = true;
        Ok(())
    }

    fn send_message_payload<'a>(
        &'a mut self,
        protobuf_payload: &'a [u8],
    ) -> ResponseWriteFuture<'a> {
        grpc_write::ready(self.push_message(protobuf_payload))
    }

    fn send_framed_bytes(&mut self, framed: Bytes) -> ResponseWriteFuture<'_> {
        grpc_write::ready(self.push_framed(framed))
    }

    fn send_status(&mut self, status: &Status) -> Result<(), Status> {
        if self.finished {
            return Err(Status::new(Code::Internal, "response already finished"));
        }
        if !self.headers_sent {
            self.send_headers(&Metadata::new())?;
        }
        self.trailers = status_trailers(status);
        self.finished = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::OutcomeWriter;
    use crate::block_on::block_on;
    use crate::frame::{decode_frame, decode_frames, encode_payload_frame};
    use crate::grpc_write::ResponseWriter;
    use crate::metadata::Metadata;
    use crate::status::{Code, Status};
    use ::bytes::Bytes;

    #[test]
    fn body_buf_empty_single_multi_and_clone() {
        // Empty
        let empty = OutcomeWriter::new();
        assert!(empty.clone_outcome().body.is_empty());
        assert!(empty.into_outcome().body.is_empty());

        // Single (zero-copy pointer identity) + empty push is ignored
        let mut single = OutcomeWriter::new();
        let framed1 = encode_payload_frame(b"one").expect("frame 1");
        let ptr1 = framed1.as_ptr();
        single.push_framed(Bytes::new()).expect("ignore empty");
        single.push_framed(framed1).expect("push single");
        let cloned = single.clone_outcome();
        assert_eq!(cloned.body.as_ptr(), ptr1);
        let outcome = single.into_outcome();
        assert_eq!(outcome.body.as_ptr(), ptr1);
        assert_eq!(decode_frame(&outcome.body).expect("decode"), b"one");

        // Multi (2 and 3 frames via push_message and push_framed)
        let mut multi = OutcomeWriter::new();
        multi.push_message(b"a").expect("msg a");
        multi.push_message(b"bb").expect("msg bb");
        multi
            .push_framed(encode_payload_frame(b"ccc").expect("frame ccc"))
            .expect("framed ccc");
        let cloned = multi.clone_outcome();
        let outcome = multi.into_outcome();
        assert_eq!(
            decode_frames(&cloned.body).expect("cloned frames"),
            [&b"a"[..], &b"bb"[..], &b"ccc"[..]]
        );
        assert_eq!(
            decode_frames(&outcome.body).expect("frames"),
            [&b"a"[..], &b"bb"[..], &b"ccc"[..]]
        );
    }

    #[test]
    fn rejects_writes_after_finished() {
        let mut writer = OutcomeWriter::new();
        writer.send_status(&Status::ok()).expect("finish");

        assert_eq!(
            writer
                .send_headers(&Metadata::new())
                .expect_err("headers after finish")
                .code(),
            Code::Internal
        );
        assert_eq!(
            block_on(writer.send_message_payload(b"late"))
                .expect_err("message after finish")
                .code(),
            Code::Internal
        );
        assert_eq!(
            block_on(writer.send_framed_bytes(encode_payload_frame(b"late").expect("frame")))
                .expect_err("framed after finish")
                .code(),
            Code::Internal
        );
        assert_eq!(
            writer
                .send_status(&Status::new(Code::Internal, "again"))
                .expect_err("status after finish")
                .code(),
            Code::Internal
        );
    }
}
