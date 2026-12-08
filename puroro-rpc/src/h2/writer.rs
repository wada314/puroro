//! [`GrpcWrite`] adapter over `h2` [`SendResponse`] / [`SendStream`].

use crate::frame::encode_frame;
use crate::grpc_write::GrpcWrite;
use crate::metadata::Metadata;
use crate::status::{Code, Status};
use crate::unary::status_trailers;
use ::bytes::Bytes;
use ::h2::SendStream;
use ::h2::server::SendResponse;
use ::http::{Response, header};
use ::std::vec::Vec;

const GRPC_CONTENT_TYPE: &str = "application/grpc";

/// Queues gRPC response headers / DATA / trailers on one HTTP/2 stream.
pub(super) struct H2GrpcWriter {
    respond: Option<SendResponse<Bytes>>,
    send: Option<SendStream<Bytes>>,
    headers_sent: bool,
}

impl H2GrpcWriter {
    pub(super) fn new(respond: SendResponse<Bytes>) -> Self {
        Self {
            respond: Some(respond),
            send: None,
            headers_sent: false,
        }
    }

    fn ensure_send(&mut self, metadata: &Metadata) -> Result<&mut SendStream<Bytes>, Status> {
        if self.send.is_none() {
            let mut respond = self
                .respond
                .take()
                .ok_or_else(|| Status::new(Code::Internal, "response already finished"))?;
            let response = build_response(metadata)?;
            let send = respond.send_response(response, false).map_err(h2_status)?;
            self.send = Some(send);
            self.headers_sent = true;
        }
        self.send
            .as_mut()
            .ok_or_else(|| Status::new(Code::Internal, "response stream missing"))
    }
}

impl GrpcWrite for H2GrpcWriter {
    fn send_headers(&mut self, metadata: &Metadata) -> Result<(), Status> {
        if self.headers_sent {
            return Err(Status::new(Code::Internal, "response headers already sent"));
        }
        self.ensure_send(metadata)?;
        Ok(())
    }

    fn send_message_payload(&mut self, protobuf_payload: &[u8]) -> Result<(), Status> {
        let mut framed = Vec::new();
        encode_frame(protobuf_payload, &mut framed);
        self.send_framed_bytes(&framed)
    }

    fn send_framed_bytes(&mut self, framed: &[u8]) -> Result<(), Status> {
        if !self.headers_sent {
            self.send_headers(&Metadata::new())?;
        }
        if framed.is_empty() {
            return Ok(());
        }
        let send = self
            .send
            .as_mut()
            .ok_or_else(|| Status::new(Code::Internal, "response stream missing"))?;
        send.send_data(Bytes::copy_from_slice(framed), false)
            .map_err(h2_status)
    }

    fn send_status(&mut self, status: &Status) -> Result<(), Status> {
        let trailers = status_trailers(status);
        if !self.headers_sent {
            // Trailers-only error response: headers then immediate trailers.
            self.send_headers(&Metadata::new())?;
        }
        let send = self
            .send
            .as_mut()
            .ok_or_else(|| Status::new(Code::Internal, "response stream missing"))?;
        send.send_trailers(trailers.into_header_map())
            .map_err(h2_status)
    }
}

fn build_response(metadata: &Metadata) -> Result<Response<()>, Status> {
    let mut builder = Response::builder()
        .status(200)
        .header(header::CONTENT_TYPE, GRPC_CONTENT_TYPE);
    for (name, value) in metadata.as_header_map().iter() {
        if name == header::CONTENT_TYPE {
            continue;
        }
        builder = builder.header(name, value);
    }
    builder
        .body(())
        .map_err(|e| Status::new(Code::Internal, e.to_string()))
}

fn h2_status(err: ::h2::Error) -> Status {
    Status::new(Code::Unavailable, err.to_string())
}
