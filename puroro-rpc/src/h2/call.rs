//! Typed unary / server-streaming calls over [`super::Channel`].

use super::Channel;
use super::error::H2Error;
use crate::frame::{decode_frame, decode_frames, encode_frame};
use crate::request::Request;
use crate::response::Response;
use crate::status::{Code, Status};
use crate::streaming::MessageStream;
use ::bytes::Bytes;
use ::puroro::Message;
use ::std::vec::Vec;

impl Channel {
    /// Encode `request`, send one unary RPC, decode the response with
    /// `response_alloc`.
    ///
    /// Transport failures become [`Code::Unavailable`]. Non-OK `grpc-status`
    /// trailers become [`Status`]. Decode failures become [`Code::Internal`].
    pub async fn call_unary<Req, Resp>(
        &self,
        path: &str,
        request: Request<Req>,
        response_alloc: Resp::Alloc,
    ) -> Result<Response<Resp>, Status>
    where
        Req: Message,
        Req::Alloc: Clone,
        Resp: Message,
        Resp::Alloc: Clone,
    {
        let outcome = self
            .exchange(path, request)
            .await
            .map_err(transport_status)?;
        ensure_ok(&outcome)?;
        let payload = decode_frame(&outcome.body)
            .map_err(|e| Status::new(Code::Internal, format!("decode response frame: {e}")))?;
        let mut message = Resp::new_in(response_alloc);
        message
            .merge_from(&mut &payload[..])
            .map_err(|e| Status::new(Code::Internal, e.to_string()))?;
        Ok(Response::from_parts(outcome.headers, message))
    }

    /// Encode `request`, send one RPC, decode every response frame into a
    /// [`MessageStream`] (drained body; not incremental).
    pub async fn call_server_streaming<Req, Resp>(
        &self,
        path: &str,
        request: Request<Req>,
        response_alloc: Resp::Alloc,
    ) -> Result<Response<MessageStream<Resp>>, Status>
    where
        Req: Message,
        Req::Alloc: Clone,
        Resp: Message,
        Resp::Alloc: Clone,
    {
        let outcome = self
            .exchange(path, request)
            .await
            .map_err(transport_status)?;
        ensure_ok(&outcome)?;
        let frames = decode_frames(&outcome.body)
            .map_err(|e| Status::new(Code::Internal, format!("decode response frames: {e}")))?;
        let mut messages = Vec::with_capacity(frames.len());
        for payload in frames {
            let mut message = Resp::new_in(response_alloc.clone());
            message
                .merge_from(&mut &payload[..])
                .map_err(|e| Status::new(Code::Internal, e.to_string()))?;
            messages.push(message);
        }
        Ok(Response::from_parts(
            outcome.headers,
            MessageStream::from_vec(messages),
        ))
    }

    async fn exchange<Req>(
        &self,
        path: &str,
        request: Request<Req>,
    ) -> Result<crate::UnaryOutcome, H2Error>
    where
        Req: Message,
        Req::Alloc: Clone,
    {
        let metadata = request.metadata().clone();
        let message = request.into_inner();
        let mut payload = Vec::new();
        Message::encode(&message, &mut payload);
        let mut framed = Vec::new();
        encode_frame(&payload, &mut framed);
        self.unary(path, metadata, Bytes::from(framed)).await
    }
}

fn transport_status(err: H2Error) -> Status {
    Status::new(Code::Unavailable, err.to_string())
}

fn ensure_ok(outcome: &crate::UnaryOutcome) -> Result<(), Status> {
    let status = outcome.grpc_status();
    if status.code() == Code::Ok {
        Ok(())
    } else {
        Err(status)
    }
}
