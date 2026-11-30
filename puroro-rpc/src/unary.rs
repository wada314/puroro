//! Synchronous unary invoke over a complete gRPC request body.

use crate::frame::{self, decode_frame, encode_frame};
use crate::metadata::Metadata;
use crate::request::Request;
use crate::response::Response;
use crate::status::{Code, Status};
use ::allocator_api2::alloc::Allocator;
use ::bytes::Bytes;
use ::http::{HeaderName, HeaderValue};
use ::puroro::Message;
use ::std::vec::Vec;

/// Result of a unary call: initial response headers, framed body, and trailers
/// (including `grpc-status` / `grpc-message`).
#[derive(Debug, Clone)]
pub(crate) struct UnaryOutcome {
    /// Initial response headers (gRPC call metadata before the data frame).
    #[allow(dead_code)] // filled for the future Server path; tests assert body/trailers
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
}

fn status_trailers(status: &Status) -> Metadata {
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

/// Runs one unary RPC against a sync handler (test-only until `Server` lands).
///
/// `framed_request` is a single uncompressed gRPC data frame. `request_alloc`
/// is cloned into the decoded [`Request`]. The response message may use a
/// different allocator type (`Resp::Alloc`).
pub(crate) fn call_unary<AReq, Req, Resp, H>(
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
    H: FnOnce(Request<Req>) -> Result<Response<Resp>, Status>,
{
    let payload = match decode_frame(framed_request) {
        Ok(p) => p,
        Err(e) => {
            let status = Status::from(e);
            return UnaryOutcome {
                headers: Metadata::new(),
                body: Bytes::new(),
                trailers: status_trailers(&status),
            };
        }
    };

    let mut msg = Req::new_in(request_alloc.clone());
    if let Err(e) = msg.merge_from(&mut &payload[..]) {
        let status = Status::new(Code::Internal, e.to_string());
        return UnaryOutcome {
            headers: Metadata::new(),
            body: Bytes::new(),
            trailers: status_trailers(&status),
        };
    }

    let request = Request::from_parts(metadata, msg, request_alloc);
    match handler(request) {
        Ok(response) => {
            let headers = response.metadata().clone();
            let message = response.into_inner();
            let mut payload = Vec::new();
            Message::encode(&message, &mut payload);
            let mut body = Vec::with_capacity(frame::HEADER_LEN + payload.len());
            encode_frame(&payload, &mut body);
            UnaryOutcome {
                headers,
                body: Bytes::from(body),
                trailers: status_trailers(&Status::ok()),
            }
        }
        Err(status) => UnaryOutcome {
            headers: Metadata::new(),
            body: Bytes::new(),
            trailers: status_trailers(&status),
        },
    }
}
