//! [`ResponseWriter`] adapter over `h2` [`SendResponse`] / [`SendStream`].

use super::GRPC_CONTENT_TYPE;
use super::flow::send_data_when_capacity;
use crate::frame::encode_payload_frame_with_limit;
use crate::grpc_write::{self, ResponseWriteFuture, ResponseWriter};
use crate::metadata::Metadata;
use crate::status::{Code, Status, status_trailers};
use ::bytes::Bytes;
use ::h2::SendStream;
use ::h2::server::SendResponse;
use ::http::{Response, header};
use ::std::boxed::Box;

/// Queues gRPC response headers / DATA / trailers on one HTTP/2 stream.
pub(super) struct H2GrpcWriter {
    respond: Option<SendResponse<Bytes>>,
    send: Option<SendStream<Bytes>>,
    headers_sent: bool,
    finished: bool,
}

impl H2GrpcWriter {
    pub(super) fn new(respond: SendResponse<Bytes>) -> Self {
        Self {
            respond: Some(respond),
            send: None,
            headers_sent: false,
            finished: false,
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

    async fn write_framed(&mut self, framed: Bytes) -> Result<(), Status> {
        if self.finished {
            return Err(Status::new(Code::Internal, "response already finished"));
        }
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
        send_data_when_capacity(send, framed, false)
            .await
            .map_err(h2_status)
    }
}

impl ResponseWriter for H2GrpcWriter {
    fn send_headers(&mut self, metadata: &Metadata) -> Result<(), Status> {
        if self.finished {
            return Err(Status::new(Code::Internal, "response already finished"));
        }
        if self.headers_sent {
            return Err(Status::new(Code::Internal, "response headers already sent"));
        }
        self.ensure_send(metadata)?;
        Ok(())
    }

    fn send_message_payload<'a>(
        &'a mut self,
        protobuf_payload: &'a [u8],
    ) -> ResponseWriteFuture<'a> {
        if self.finished {
            return grpc_write::ready(Err(Status::new(
                Code::Internal,
                "response already finished",
            )));
        }
        match encode_payload_frame_with_limit(protobuf_payload, self.max_encoding_message_size()) {
            Ok(framed) => self.send_framed_bytes(framed),
            Err(status) => grpc_write::ready(Err(status)),
        }
    }

    fn send_framed_bytes(&mut self, framed: Bytes) -> ResponseWriteFuture<'_> {
        Box::pin(async move { self.write_framed(framed).await })
    }

    fn send_status(&mut self, status: &Status) -> Result<(), Status> {
        if self.finished {
            return Err(Status::new(Code::Internal, "response already finished"));
        }
        let trailers = status_trailers(status);
        if !self.headers_sent {
            let mut respond = self
                .respond
                .take()
                .ok_or_else(|| Status::new(Code::Internal, "response already finished"))?;
            let response = build_response(&trailers)?;
            respond.send_response(response, true).map_err(h2_status)?;
            self.headers_sent = true;
            self.finished = true;
            return Ok(());
        }
        let send = self
            .send
            .as_mut()
            .ok_or_else(|| Status::new(Code::Internal, "response stream missing"))?;
        send.send_trailers(trailers.into_header_map())
            .map_err(h2_status)?;
        self.finished = true;
        Ok(())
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
