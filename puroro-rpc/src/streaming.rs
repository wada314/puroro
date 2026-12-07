//! Server-streaming invoke: async handler returns [`Response`]`<Stream>`.
//!
//! The public service method is async and returns initial metadata separately
//! from the message [`crate::Stream`]. Today's transport still drains that
//! stream into consecutive gRPC frames (then trailers) before
//! [`UnaryIncoming::respond`](crate::UnaryIncoming::respond). Incremental
//! flush is deferred; the user-facing `Stream` shape is what we keep stable.

use crate::frame::{decode_frame, encode_frame};
use crate::metadata::Metadata;
use crate::request::Request;
use crate::response::Response;
use crate::status::{Code, Status};
use crate::unary::{UnaryOutcome, status_trailers};
use ::allocator_api2::alloc::Allocator;
use ::bytes::Bytes;
use ::core::future::Future;
use ::core::pin::Pin;
use ::core::pin::pin;
use ::core::task::{Context, Poll};
use ::futures_core::Stream;
use ::futures_util::StreamExt as _;
use ::puroro::Message;
use ::std::vec::{self, Vec};

/// Owned message stream built from a drained multi-frame response body.
///
/// Used by generated `{service}_client` server-streaming methods after
/// [`crate::h2::Channel`] reads the full body.
///
/// The item type is `Result<M, Status>` to mirror server-handler streams.
/// Successful client calls only ever yield `Ok(M)`: transport / `grpc-status`
/// / decode failures fail the whole RPC before this stream is built.
/// Mid-stream `Err` is reserved and unused today.
#[derive(Debug)]
pub struct MessageStream<M> {
    inner: vec::IntoIter<M>,
}

impl<M> MessageStream<M> {
    pub fn from_vec(messages: Vec<M>) -> Self {
        Self {
            inner: messages.into_iter(),
        }
    }
}

impl<M> Stream for MessageStream<M> {
    type Item = Result<M, Status>;

    fn poll_next(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        // SAFETY: `MessageStream` does not pin-project `inner`; we only move
        // values out of the `IntoIter`.
        let this = unsafe { self.get_unchecked_mut() };
        Poll::Ready(this.inner.next().map(Ok))
    }
}

/// Decodes one request frame, runs an async streaming handler, drains the
/// response [`Stream`] into a multi-frame [`UnaryOutcome`].
pub(crate) async fn call_server_streaming<AReq, Req, Resp, S, Fut, H>(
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
    S: Stream<Item = Result<Resp, Status>>,
    Fut: Future<Output = Result<Response<S>, Status>>,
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
        Ok(response) => drain_response_stream(response).await,
        Err(status) => UnaryOutcome::from_status(status),
    }
}

async fn drain_response_stream<Resp, S>(response: Response<S>) -> UnaryOutcome
where
    Resp: Message,
    Resp::Alloc: Clone,
    S: Stream<Item = Result<Resp, Status>>,
{
    let headers = response.metadata().clone();
    let mut stream = pin!(response.into_body());
    let mut body = Vec::new();
    while let Some(item) = stream.next().await {
        match item {
            Ok(message) => {
                let mut payload = Vec::new();
                Message::encode(&message, &mut payload);
                encode_frame(&payload, &mut body);
            }
            Err(status) => {
                return UnaryOutcome {
                    headers,
                    body: Bytes::from(body),
                    trailers: status_trailers(&status),
                };
            }
        }
    }
    UnaryOutcome {
        headers,
        body: Bytes::from(body),
        trailers: status_trailers(&Status::ok()),
    }
}
