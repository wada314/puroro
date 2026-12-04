//! Synchronous server-streaming invoke (buffered response messages).

use crate::frame::{decode_frame, encode_frame};
use crate::metadata::Metadata;
use crate::request::Request;
use crate::response::StreamingResponse;
use crate::status::{Code, Status};
use crate::unary::{UnaryOutcome, status_trailers};
use ::allocator_api2::alloc::Allocator;
use ::bytes::Bytes;
use ::puroro::Message;
use ::std::vec::Vec;

/// Runs one server-streaming RPC against a sync handler.
///
/// The request is a single gRPC frame (same as unary). The handler returns a
/// buffered [`StreamingResponse`]; each message becomes one frame in the
/// response body. Used by [`crate::invoke_server_streaming`].
pub(crate) fn call_server_streaming<AReq, Req, Resp, H>(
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
    H: FnOnce(Request<Req>) -> Result<StreamingResponse<Resp>, Status>,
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
    match handler(request) {
        Ok(response) => {
            let headers = response.metadata().clone();
            let messages = response.into_messages();
            let mut body = Vec::new();
            for message in &messages {
                let mut payload = Vec::new();
                Message::encode(message, &mut payload);
                encode_frame(&payload, &mut body);
            }
            UnaryOutcome {
                headers,
                body: Bytes::from(body),
                trailers: status_trailers(&Status::ok()),
            }
        }
        Err(status) => UnaryOutcome::from_status(status),
    }
}
