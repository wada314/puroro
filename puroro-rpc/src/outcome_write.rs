//! [`ResponseWriter`] that builds a [`CallOutcome`] for buffered mock tests.

use crate::frame::encode_payload_frame;
use crate::grpc_write::{self, ResponseWriteFuture, ResponseWriter};
use crate::metadata::Metadata;
use crate::status::{Code, Status};
use crate::unary::{CallOutcome, status_trailers};
use ::bytes::{Bytes, BytesMut};
use ::core::mem;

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
        let framed = encode_payload_frame(protobuf_payload)?;
        self.push_framed(framed)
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
