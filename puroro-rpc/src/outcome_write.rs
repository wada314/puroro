//! [`ResponseWriter`] that builds a [`CallOutcome`] for buffered mock tests.

use crate::frame::encode_frame;
use crate::grpc_write::{self, ResponseWriteFuture, ResponseWriter};
use crate::metadata::Metadata;
use crate::status::{Code, Status};
use crate::unary::{CallOutcome, status_trailers};
use ::std::vec::Vec;

/// Accumulates headers / framed body / trailers into a [`CallOutcome`].
#[derive(Debug, Default)]
pub(crate) struct OutcomeWriter {
    headers: Metadata,
    body: Vec<u8>,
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
            body: ::bytes::Bytes::from(self.body),
            trailers: self.trailers,
        }
    }

    pub(crate) fn clone_outcome(&self) -> CallOutcome {
        CallOutcome {
            headers: self.headers.clone(),
            body: ::bytes::Bytes::copy_from_slice(&self.body),
            trailers: self.trailers.clone(),
        }
    }

    pub(crate) fn push_message(&mut self, protobuf_payload: &[u8]) -> Result<(), Status> {
        if !self.headers_sent {
            self.send_headers(&Metadata::new())?;
        }
        encode_frame(protobuf_payload, &mut self.body);
        Ok(())
    }

    pub(crate) fn push_framed(&mut self, framed: &[u8]) -> Result<(), Status> {
        if !self.headers_sent {
            self.send_headers(&Metadata::new())?;
        }
        self.body.extend_from_slice(framed);
        Ok(())
    }
}

impl ResponseWriter for OutcomeWriter {
    fn send_headers(&mut self, metadata: &Metadata) -> Result<(), Status> {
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

    fn send_framed_bytes<'a>(&'a mut self, framed: &'a [u8]) -> ResponseWriteFuture<'a> {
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
