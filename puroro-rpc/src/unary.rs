//! Synchronous unary invoke over a complete gRPC request body.

use crate::frame::{self, decode_frame, encode_frame};
use crate::metadata::Metadata;
use crate::request::Request;
use crate::response::Response;
use crate::status::{Code, Status};
use ::allocator_api2::alloc::Allocator;
use ::bytes::Bytes;
use ::core::future::Future;
use ::http::{HeaderName, HeaderValue};
use ::puroro::Message;
use ::std::vec::Vec;

/// Wire result of a call: initial response headers, framed body, and trailers
/// (including `grpc-status` / `grpc-message`).
///
/// For server-streaming the body holds consecutive gRPC frames drained from
/// the handler [`crate::Stream`] ([`crate::decode_frames`]); unary still has
/// exactly one.
#[derive(Debug, Clone)]
pub struct UnaryOutcome {
    /// Initial response headers (gRPC call metadata before the data frame).
    pub headers: Metadata,
    pub body: Bytes,
    /// Trailing headers for this call (`grpc-status`, optional `grpc-message`, …).
    pub trailers: Metadata,
}

impl UnaryOutcome {
    pub fn grpc_status_code(&self) -> Code {
        self.trailers
            .get("grpc-status")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<i32>().ok())
            .map(Code::from_i32)
            .unwrap_or(Code::Unknown)
    }

    /// Builds a [`Status`] from trailers (`grpc-status` / `grpc-message`).
    pub fn grpc_status(&self) -> Status {
        let message = self
            .trailers
            .get("grpc-message")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        Status::new(self.grpc_status_code(), message)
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

pub(crate) fn status_trailers(status: &Status) -> Metadata {
    let mut trailers = Metadata::new();
    let code = HeaderValue::from_str(&status.code().to_i32().to_string())
        .unwrap_or_else(|_| HeaderValue::from_static("2"));
    trailers.insert(HeaderName::from_static("grpc-status"), code);
    if !status.message().is_empty()
        && let Ok(msg) = HeaderValue::try_from(status.message())
    {
        trailers.insert(HeaderName::from_static("grpc-message"), msg);
    }
    trailers
}

/// Runs one unary RPC against an async handler.
///
/// Used by [`invoke_unary`](crate::invoke_unary); not a public entry point.
/// The handler future is not `Send`-bounded. Awaiting it is what lets the
/// connection task poll sibling streams.
pub(crate) async fn call_unary<AReq, Req, Resp, Fut, H>(
    request_alloc: AReq,
    metadata: Metadata,
    framed_request: &[u8],
    handler: H,
) -> UnaryOutcome
where
    AReq: Allocator + Clone,
    Req: Message<Alloc = AReq>,
    Resp: Message,
    Resp::Alloc: Clone,
    Fut: Future<Output = Result<Response<Resp>, Status>>,
    H: FnOnce(Request<Req>) -> Fut,
{
    let payload = match decode_frame(framed_request) {
        Ok(p) => p,
        Err(e) => {
            return UnaryOutcome::from_status(Status::from(e));
        }
    };

    let mut msg = Req::new_in(request_alloc);
    if let Err(e) = msg.merge_from(&mut &payload[..]) {
        return UnaryOutcome::from_status(Status::new(Code::Internal, e.to_string()));
    }

    let request = Request::from_parts(metadata, msg);
    match handler(request).await {
        Ok(response) => {
            let headers = response.metadata().clone();
            let body = response.into_body();
            let mut payload = Vec::new();
            Message::encode(&body, &mut payload);
            let mut body = Vec::with_capacity(frame::HEADER_LEN + payload.len());
            encode_frame(&payload, &mut body);
            UnaryOutcome {
                headers,
                body: Bytes::from(body),
                trailers: status_trailers(&Status::ok()),
            }
        }
        Err(status) => UnaryOutcome::from_status(status),
    }
}
