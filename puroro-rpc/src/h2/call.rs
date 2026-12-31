//! Typed unary / server-streaming / client-streaming / bidi calls over [`super::Channel`].

use super::Channel;
use super::client::{classify_streaming_response, pipe_recv_to_chunks, read_unary_outcome};
use super::error::Error;
use super::flow::send_data_when_capacity;
use crate::byte_chunks::byte_chunk_channel;
use crate::frame::{decode_frame, decode_message_payload, encode_message_frame_with_limit};
use crate::metadata::Metadata;
use crate::request::Request;
use crate::response::Response;
use crate::status::{Code, Status};
use crate::streaming::Streaming;
use crate::transport::CallOutcome;
use ::bytes::Bytes;
use ::core::fmt;
use ::core::future::Future;
use ::core::marker::PhantomData;
use ::core::pin::{Pin, pin};
use ::core::sync::atomic::{AtomicBool, Ordering};
use ::core::task::{Context, Poll};
use ::futures_channel::{mpsc, oneshot};
use ::futures_core::Stream;
use ::futures_util::StreamExt as _;
use ::futures_util::future::{Either, select};
use ::h2::client as h2_client;
use ::h2::{Error as H2CrateError, Reason, RecvStream};
use ::http::Response as HttpResponse;
use ::puroro::Message;
use ::std::future::poll_fn;
use ::std::sync::Arc;
use ::tokio::task::JoinHandle;

/// Bounded buffer passed to `mpsc::channel` for [`Channel::open_bidi`].
///
/// With one sender, `futures_channel::mpsc::channel(1)` holds up to 2 encoded
/// frames (1 guaranteed sender slot + 1 shared slot). Combined with 1 frame
/// currently awaited inside `send_task`, up to 3 encoded frames can sit past
/// `send_data_when_capacity`, preserving HTTP/2 backpressure while allowing
/// light pipelining ahead of the send task.
const BIDI_SEND_QUEUE_CAPACITY: usize = 1;

/// Outbound request handle returned by [`Channel::open_bidi`].
///
/// Carries no `Req` type parameter or allocator lifetime, so callers can
/// allocate a request message in a local arena (for example `&Bump`), call
/// [`Self::send`], drop the message, and reset the arena before the next send.
#[derive(Debug)]
pub struct BidiSender {
    tx: mpsc::Sender<Bytes>,
    done_rx: Option<oneshot::Receiver<Result<(), Status>>>,
    closed_status: Option<Status>,
    aborted: Arc<AtomicBool>,
    encoding_limit: usize,
}

impl BidiSender {
    /// Encodes `message` on the calling task and queues the framed bytes for
    /// the background HTTP/2 send task.
    ///
    /// Waits for bounded queue capacity before encoding so backpressure from
    /// HTTP/2 flow control stalls the caller before allocating outbound bytes.
    /// Returning `Ok(())` confirms enqueueing into the bounded channel, not
    /// flushing to the wire; transport errors from a queued frame surface on a
    /// subsequent [`Self::send`] or on [`Self::close`].
    pub async fn send<Req>(&mut self, message: &Req) -> Result<(), Status>
    where
        Req: Message,
        Req::Alloc: Clone,
    {
        if self.aborted.load(Ordering::Acquire) {
            return Err(self.closed_error().await);
        }
        if poll_fn(|cx| self.tx.poll_ready(cx)).await.is_err() {
            return Err(self.closed_error().await);
        }
        if self.aborted.load(Ordering::Acquire) {
            return Err(self.closed_error().await);
        }
        let framed = encode_message_frame_with_limit(message, self.encoding_limit)?;
        if self.tx.start_send(framed).is_err() {
            return Err(self.closed_error().await);
        }
        if self.aborted.load(Ordering::Acquire) {
            return Err(self.closed_error().await);
        }
        Ok(())
    }

    /// Half-closes the outbound request stream and waits for the background
    /// send task to flush all queued frames and send `END_STREAM`.
    pub async fn close(self) -> Result<(), Status> {
        let Self {
            tx,
            done_rx,
            closed_status,
            aborted: _,
            encoding_limit: _,
        } = self;
        drop(tx);
        if let Some(status) = closed_status {
            return Err(status);
        }
        match done_rx {
            Some(done_rx) => match done_rx.await {
                Ok(result) => result,
                Err(_) => Err(bidi_stream_closed_status()),
            },
            None => Err(bidi_stream_closed_status()),
        }
    }

    async fn closed_error(&mut self) -> Status {
        if let Some(status) = &self.closed_status {
            return status.clone();
        }
        let status = match self.done_rx.as_mut() {
            Some(done_rx) => {
                // Poll by mutable reference so cancelling `send()` does not
                // drop `done_rx` before the transport status is observed.
                let resolved = match Pin::new(done_rx).await {
                    Ok(Err(status)) => status,
                    Ok(Ok(())) | Err(_) => bidi_stream_closed_status(),
                };
                self.done_rx = None;
                resolved
            }
            None => bidi_stream_closed_status(),
        };
        self.closed_status = Some(status.clone());
        status
    }
}

/// Marker trait binding outbound request message types to a bidirectional
/// streaming RPC tag used by [`TypedBidiSender`].
///
/// Parameterizing [`TypedBidiSender`] by a marker `Tag` rather than a GAT
/// projection (such as `&<Tag as Family>::Message<A>`) lets Rust infer the
/// message allocator `A` directly from `&message` without turbofish (for
/// example `&Bump` across arena resets).
pub trait BidiRequest<Tag>: Message
where
    Self::Alloc: Clone,
{
}

/// Type-safe outbound request handle wrapping [`BidiSender`] for a generated
/// bidirectional streaming RPC.
///
/// `Tag` is a zero-sized marker generated per RPC method, paired with
/// [`BidiRequest<Tag>`] impls for that RPC's request message type across all
/// cloneable allocators `A`. Because `PhantomData<fn() -> Tag>` does not own
/// or borrow a `Tag` and carries no message type parameter or allocator
/// lifetime, `TypedBidiSender<Tag>` is `Send`, `Sync`, and `Unpin` regardless
/// of `Tag` and stays `'static` for `'static` marker tags (such as the structs
/// emitted by codegen). Callers can therefore allocate a request message in a
/// local arena (for example `&Bump`), call [`Self::send`] without turbofish,
/// drop the message, and reset the arena before the next send.
pub struct TypedBidiSender<Tag> {
    inner: BidiSender,
    _tag: PhantomData<fn() -> Tag>,
}

impl<Tag> fmt::Debug for TypedBidiSender<Tag> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TypedBidiSender")
            .field("inner", &self.inner)
            .finish()
    }
}

impl<Tag> TypedBidiSender<Tag> {
    /// Wraps an untyped [`BidiSender`] with the RPC marker `Tag`.
    pub fn new(inner: BidiSender) -> Self {
        Self {
            inner,
            _tag: PhantomData,
        }
    }

    /// Encodes `message` on the calling task and queues the framed bytes for
    /// the background HTTP/2 send task.
    ///
    /// Delegates to [`BidiSender::send`] while restricting `Req` to types
    /// implementing [`BidiRequest<Tag>`].
    pub async fn send<Req>(&mut self, message: &Req) -> Result<(), Status>
    where
        Req: BidiRequest<Tag>,
        Req::Alloc: Clone,
    {
        self.inner.send(message).await
    }

    /// Half-closes the outbound request stream and waits for the background
    /// send task to flush all queued frames and send `END_STREAM`.
    pub async fn close(self) -> Result<(), Status> {
        self.inner.close().await
    }

    /// Unwraps this handle into the underlying untyped [`BidiSender`].
    pub fn into_inner(self) -> BidiSender {
        self.inner
    }

    /// Borrows the underlying untyped [`BidiSender`].
    pub fn get_ref(&self) -> &BidiSender {
        &self.inner
    }
}

/// Pending response headers handle returned by [`Channel::open_bidi`].
///
/// Resolves once response headers arrive (or immediately on a Trailers-Only
/// response). Dropping this handle before it completes, or receiving a header
/// / Trailers-Only **error**, aborts the paired [`BidiSender`]'s background
/// send task. A Trailers-Only **OK** response disarms `Drop` and leaves the
/// send task running until [`BidiSender`] closes or drops (matching
/// [`Channel::call_bidi`]).
#[must_use = "futures do nothing unless awaited or polled"]
pub struct BidiResponse<Resp: Message> {
    response_fut: h2_client::ResponseFuture,
    decoding_limit: usize,
    response_alloc: Option<Resp::Alloc>,
    send_task: Option<JoinHandle<()>>,
    aborted: Arc<AtomicBool>,
    _resp: PhantomData<fn() -> Resp>,
}

impl<Resp: Message> fmt::Debug for BidiResponse<Resp> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BidiResponse")
            .field("decoding_limit", &self.decoding_limit)
            .field("completed", &self.response_alloc.is_none())
            .finish()
    }
}

impl<Resp: Message> BidiResponse<Resp> {
    fn abort_send_task(&mut self) {
        if let Some(task) = self.send_task.take() {
            self.aborted.store(true, Ordering::Release);
            task.abort();
        }
    }
}

impl<Resp: Message> Drop for BidiResponse<Resp> {
    fn drop(&mut self) {
        self.abort_send_task();
    }
}

impl<Resp> BidiResponse<Resp>
where
    Resp: Message,
    Resp::Alloc: Clone,
{
    /// Awaits response headers without requiring `Resp::Alloc: Unpin`.
    pub async fn response(mut self) -> Result<Response<Streaming<Resp>>, Status> {
        let http_response = match (&mut self.response_fut).await {
            Ok(resp) => resp,
            Err(e) => {
                self.abort_send_task();
                return Err(transport_status(e.into()));
            }
        };
        self.finish_response(http_response)
    }

    fn finish_response(
        &mut self,
        http_response: HttpResponse<RecvStream>,
    ) -> Result<Response<Streaming<Resp>>, Status> {
        let (headers, maybe_body) = match classify_streaming_response(http_response) {
            Ok(ok) => ok,
            Err(status) => {
                self.abort_send_task();
                return Err(status);
            }
        };
        let response_alloc = self
            .response_alloc
            .take()
            .expect("BidiResponse polled after completion");
        // Disarm `Drop`: the send task now runs until `BidiSender::close()` or
        // sender drop closes the bounded frame channel.
        let _ = self.send_task.take();

        let (chunk_tx, chunk_rx) = byte_chunk_channel();
        let chunk_rx = chunk_rx.with_max_decoding_message_size(self.decoding_limit);
        match maybe_body {
            Some(mut recv_body) => {
                ::tokio::spawn(async move {
                    let _ = pipe_recv_to_chunks(&mut recv_body, chunk_tx).await;
                });
            }
            None => {
                chunk_tx.close();
            }
        }
        Ok(Response::from_parts(
            headers,
            Streaming::new(chunk_rx, response_alloc),
        ))
    }
}

impl<Resp> Future for BidiResponse<Resp>
where
    Resp: Message,
    Resp::Alloc: Clone + Unpin,
{
    type Output = Result<Response<Streaming<Resp>>, Status>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let http_response = match Pin::new(&mut this.response_fut).poll(cx) {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(Ok(resp)) => resp,
            Poll::Ready(Err(e)) => {
                this.abort_send_task();
                return Poll::Ready(Err(transport_status(e.into())));
            }
        };
        Poll::Ready(this.finish_response(http_response))
    }
}

struct AbortOnDrop(Option<JoinHandle<()>>);

impl AbortOnDrop {
    fn new(handle: JoinHandle<()>) -> Self {
        Self(Some(handle))
    }

    fn disarm(&mut self) {
        self.0 = None;
    }

    fn abort_now(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.abort_now();
    }
}

impl Channel {
    /// Encode `request`, send one unary RPC, decode the response with
    /// `response_alloc`.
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
        let (metadata, message) = request.into_parts();
        let framed = encode_message_frame_with_limit(&message, self.encoding_limit())?;
        let outcome = self
            .unary_raw_with_mode(path, metadata, framed, true)
            .await
            .map_err(transport_status)?;
        decode_unary_response(outcome, response_alloc)
    }

    /// Encode `request`, send one RPC, decode response frames as they arrive.
    ///
    /// Response messages are decoded on the calling task, so `Resp` and
    /// `Resp::Alloc` are not required to be `Send` or `'static` (`&Bump` works).
    pub async fn call_server_streaming<Req, Resp>(
        &self,
        path: &str,
        request: Request<Req>,
        response_alloc: Resp::Alloc,
    ) -> Result<Response<Streaming<Resp>>, Status>
    where
        Req: Message,
        Req::Alloc: Clone,
        Resp: Message,
        Resp::Alloc: Clone,
    {
        let (metadata, message) = request.into_parts();
        let framed = encode_message_frame_with_limit(&message, self.encoding_limit())?;

        let (mut send_stream, response_fut) = self
            .open_stream_early(path, metadata)
            .await
            .map_err(transport_status)?;

        // Send the request body on a spawned task so an early server response
        // (e.g. Unimplemented before reading a large request) is still observed
        // instead of failing or stalling on flow control.
        let mut send_task = AbortOnDrop::new(::tokio::spawn(async move {
            let _ = send_data_when_capacity(&mut send_stream, framed, true).await;
        }));

        let http_response = match response_fut.await {
            Ok(resp) => resp,
            Err(e) => {
                send_task.abort_now();
                return Err(transport_status(e.into()));
            }
        };
        let (headers, maybe_body) = match classify_streaming_response(http_response) {
            Ok(ok) => ok,
            Err(status) => {
                send_task.abort_now();
                return Err(status);
            }
        };

        let limit = self.decoding_limit();
        let streaming = match maybe_body {
            Some(mut recv_body) => {
                let (tx, chunks) = byte_chunk_channel();
                let chunks = chunks.with_max_decoding_message_size(limit);
                ::tokio::spawn(async move {
                    let _ = pipe_recv_to_chunks(&mut recv_body, tx).await;
                    send_task.abort_now();
                });
                Streaming::new(chunks, response_alloc)
            }
            None => {
                send_task.abort_now();
                let (tx, chunks) = byte_chunk_channel();
                tx.close();
                Streaming::new(chunks.with_max_decoding_message_size(limit), response_alloc)
            }
        };
        Ok(Response::from_parts(headers, streaming))
    }

    /// Client-streaming: send each request message, half-close, then decode one
    /// response message with `response_alloc`.
    ///
    /// Both request sending and response reading are multiplexed on the calling
    /// task without `tokio::spawn`, so neither `ReqStream`/`Req` nor
    /// `Resp`/`Resp::Alloc` are required to be `Send` or `'static` (`&Bump`
    /// works on both sides). An early server status still completes without
    /// waiting for the request stream, and a request-stream `Err(Status)` is
    /// returned deterministically without racing a spawned task. Because
    /// `select` is biased toward the request stream, if a request-stream
    /// `Err(Status)` and a server response are both ready on the same poll,
    /// the request-stream error wins.
    pub async fn call_client_streaming<ReqStream, Req, Resp>(
        &self,
        path: &str,
        request: Request<ReqStream>,
        response_alloc: Resp::Alloc,
    ) -> Result<Response<Resp>, Status>
    where
        ReqStream: Stream<Item = Result<Req, Status>>,
        Req: Message,
        Req::Alloc: Clone,
        Resp: Message,
        Resp::Alloc: Clone,
    {
        enum SendError {
            RequestStream(Status),
            Encode(Status),
            Transport(H2CrateError),
        }

        let (metadata, requests) = request.into_parts();
        let encoding_limit = self.encoding_limit();

        let (mut send_stream, response_fut) = self
            .open_stream_early(path, metadata)
            .await
            .map_err(transport_status)?;

        let send_fut = async {
            let mut requests = pin!(requests);
            while let Some(item) = requests.next().await {
                // Drop `msg` before awaiting flow control so borrowed arenas
                // and local resources are not held across the suspension point.
                let framed = {
                    let msg = item.map_err(SendError::RequestStream)?;
                    encode_message_frame_with_limit(&msg, encoding_limit)
                        .map_err(SendError::Encode)?
                };
                send_data_when_capacity(&mut send_stream, framed, false)
                    .await
                    .map_err(SendError::Transport)?;
            }
            send_data_when_capacity(&mut send_stream, Bytes::new(), true)
                .await
                .map_err(SendError::Transport)?;
            Ok::<(), SendError>(())
        };

        let max_decoding_message_size = self.decoding_limit();
        let recv_fut = async move {
            let http_response = response_fut.await.map_err(|e| transport_status(e.into()))?;
            read_unary_outcome(http_response, max_decoding_message_size, true)
                .await
                .map_err(transport_status)
        };

        let outcome = {
            let mut send_fut = pin!(send_fut);
            let mut recv_fut = pin!(recv_fut);
            match select(send_fut.as_mut(), recv_fut.as_mut()).await {
                Either::Left((Ok(()), recv_fut)) => recv_fut.await?,
                Either::Left((
                    Err(SendError::RequestStream(status) | SendError::Encode(status)),
                    _recv_fut,
                )) => {
                    return Err(status);
                }
                Either::Left((Err(SendError::Transport(send_err)), recv_fut)) => {
                    // Server may have sent an early error response + RST_STREAM
                    // before reading the entire request; prefer that outcome.
                    match recv_fut.await {
                        Ok(outcome) => outcome,
                        Err(_) => return Err(transport_status(send_err.into())),
                    }
                }
                Either::Right((outcome_result, _send_fut)) => outcome_result?,
            }
        };

        decode_unary_response(outcome, response_alloc)
    }

    /// Opens a bidirectional streaming RPC whose outbound request messages do
    /// not need to be `Send` or `'static`.
    ///
    /// Returns immediately after sending request headers: call
    /// [`BidiSender::send`] to encode messages on the calling task and queue
    /// framed `Bytes` to the background HTTP/2 send task, and await
    /// [`BidiResponse`] (or [`BidiResponse::response`]) for response headers.
    /// Not awaiting `response_fut` here allows client-speaks-first handlers to
    /// receive request frames before sending response headers.
    ///
    /// Transport failures on the outbound side are delivered directly through
    /// [`BidiSender::send`] and [`BidiSender::close`], without holding a
    /// `ByteChunkSender` clone that could race ahead of server trailers.
    pub async fn open_bidi<Resp>(
        &self,
        path: &str,
        metadata: Metadata,
        response_alloc: Resp::Alloc,
    ) -> Result<(BidiSender, BidiResponse<Resp>), Status>
    where
        Resp: Message,
        Resp::Alloc: Clone,
    {
        let (mut send_stream, response_fut) = self
            .open_stream_early(path, metadata)
            .await
            .map_err(transport_status)?;

        let (tx, mut rx) = mpsc::channel::<Bytes>(BIDI_SEND_QUEUE_CAPACITY);
        let (done_tx, done_rx) = oneshot::channel::<Result<(), Status>>();
        let aborted = Arc::new(AtomicBool::new(false));
        let encoding_limit = self.encoding_limit();

        let send_task = ::tokio::spawn(async move {
            let send_result: Result<(), Status> = async {
                while let Some(framed) = rx.next().await {
                    send_data_when_capacity(&mut send_stream, framed, false)
                        .await
                        .map_err(|e| transport_status(e.into()))?;
                }
                send_data_when_capacity(&mut send_stream, Bytes::new(), true)
                    .await
                    .map_err(|e| transport_status(e.into()))?;
                Ok(())
            }
            .await;
            // Deliver status before dropping `rx` so any caller woken by
            // channel disconnection observes the exact transport error.
            let _ = done_tx.send(send_result);
            drop(rx);
            drop(send_stream);
        });

        Ok((
            BidiSender {
                tx,
                done_rx: Some(done_rx),
                closed_status: None,
                aborted: Arc::clone(&aborted),
                encoding_limit,
            },
            BidiResponse {
                response_fut,
                decoding_limit: self.decoding_limit(),
                response_alloc: Some(response_alloc),
                send_task: Some(send_task),
                aborted,
                _resp: PhantomData,
            },
        ))
    }

    /// Bidirectional streaming: send each request message as it arrives, receive
    /// response messages as each frame arrives. Request half-close happens when
    /// `requests` ends.
    ///
    /// The request half is sent on a spawned task (`Req` / `ReqStream: Send + 'static`).
    /// For `!Send` or non-`'static` outbound request messages (such as `&Bump`),
    /// use [`Self::open_bidi`]. Response messages are decoded on the calling
    /// task, so `Resp` and `Resp::Alloc` are not required to be `Send` or
    /// `'static` (`&Bump` works).
    ///
    /// If `requests` yields `Err(Status)` or a message exceeds
    /// `max_encoding_message_size` before response headers arrive, `call_bidi`
    /// resets the stream and returns that `Err(Status)` directly (once response
    /// headers have arrived, request-side errors surface on the returned
    /// [`Streaming`] unless the server already completed with Trailers-Only
    /// OK).
    pub async fn call_bidi<ReqStream, Req, Resp>(
        &self,
        path: &str,
        request: Request<ReqStream>,
        response_alloc: Resp::Alloc,
    ) -> Result<Response<Streaming<Resp>>, Status>
    where
        ReqStream: Stream<Item = Result<Req, Status>> + Send + 'static,
        Req: Message + Send + 'static,
        Req::Alloc: Clone,
        Resp: Message,
        Resp::Alloc: Clone,
    {
        enum BidiSendError {
            Client(Status),
            Transport(Status),
        }

        let (metadata, requests) = request.into_parts();
        let encoding_limit = self.encoding_limit();

        let (mut send_stream, response_fut) = self
            .open_stream_early(path, metadata)
            .await
            .map_err(transport_status)?;

        // Shared chunk channel: response DATA is piped in after headers. The
        // send task keeps a clone so a request-side failure is queued before
        // `SendStream` is dropped (RST must not race ahead of that Status).
        // On grpc-status 0, `pipe_recv_to_chunks` calls `ByteChunkSender::close`,
        // which ends this receiver even while `err_tx` is still held. A later
        // `send_error` on that clone is then a no-op, and `Streaming` yields
        // `None` without waiting for the request stream to end.
        // Client-originated errors are also forwarded on `client_err_tx` and
        // followed by an explicit `RST_STREAM(CANCEL)` so client-speaks-first
        // servers do not stall `call_bidi` waiting for request frames.
        let (chunk_tx, chunk_rx) = byte_chunk_channel();
        let chunk_rx = chunk_rx.with_max_decoding_message_size(self.decoding_limit());
        let err_tx = chunk_tx.clone();
        let pipe_tx = chunk_tx;
        let (client_err_tx, mut client_err_rx) = oneshot::channel::<Status>();

        let mut send_task = AbortOnDrop::new(::tokio::spawn(async move {
            let mut requests = pin!(requests);
            let send_result: Result<(), BidiSendError> = async {
                while let Some(item) = requests.next().await {
                    let msg = item.map_err(BidiSendError::Client)?;
                    let framed = encode_message_frame_with_limit(&msg, encoding_limit)
                        .map_err(BidiSendError::Client)?;
                    send_data_when_capacity(&mut send_stream, framed, false)
                        .await
                        .map_err(|e| {
                            BidiSendError::Transport(Status::new(Code::Unavailable, e.to_string()))
                        })?;
                }
                send_data_when_capacity(&mut send_stream, Bytes::new(), true)
                    .await
                    .map_err(|e| {
                        BidiSendError::Transport(Status::new(Code::Unavailable, e.to_string()))
                    })?;
                Ok(())
            }
            .await;
            match send_result {
                Ok(()) => {}
                Err(BidiSendError::Client(status)) => {
                    let _ = client_err_tx.send(status.clone());
                    err_tx.send_error(status);
                    send_stream.send_reset(Reason::CANCEL);
                }
                Err(BidiSendError::Transport(status)) => {
                    err_tx.send_error(status);
                }
            }
            // Drop `send_stream` only after the Status is queued.
        }));

        let http_response = {
            let mut response_fut = pin!(response_fut);
            match select(response_fut.as_mut(), &mut client_err_rx).await {
                Either::Left((Ok(resp), _)) => resp,
                Either::Left((Err(e), _)) => {
                    send_task.abort_now();
                    if let Ok(Some(client_status)) = client_err_rx.try_recv() {
                        return Err(client_status);
                    }
                    return Err(transport_status(e.into()));
                }
                Either::Right((Ok(client_status), _)) => {
                    send_task.abort_now();
                    return Err(client_status);
                }
                Either::Right((Err(_), response_fut)) => match response_fut.await {
                    Ok(resp) => resp,
                    Err(e) => {
                        send_task.abort_now();
                        return Err(transport_status(e.into()));
                    }
                },
            }
        };
        let (headers, maybe_body) = match classify_streaming_response(http_response) {
            Ok(ok) => ok,
            Err(status) => {
                if matches!(status.code(), Code::Unavailable | Code::Cancelled)
                    && let Ok(Some(client_status)) = client_err_rx.try_recv()
                {
                    send_task.abort_now();
                    return Err(client_status);
                }
                send_task.abort_now();
                return Err(status);
            }
        };
        // Disarm `AbortOnDrop`: bidi callers may keep sending after the server
        // half-closes or sends Trailers-Only OK.
        send_task.disarm();
        match maybe_body {
            Some(mut recv_body) => {
                ::tokio::spawn(async move {
                    let _ = pipe_recv_to_chunks(&mut recv_body, pipe_tx).await;
                });
            }
            None => {
                pipe_tx.close();
            }
        }
        let streaming = Streaming::new(chunk_rx, response_alloc);

        Ok(Response::from_parts(headers, streaming))
    }
}

fn decode_unary_response<Resp>(
    outcome: CallOutcome,
    response_alloc: Resp::Alloc,
) -> Result<Response<Resp>, Status>
where
    Resp: Message,
    Resp::Alloc: Clone,
{
    ensure_ok(&outcome)?;
    let payload = decode_frame(&outcome.body)
        .map_err(|e| Status::new(Code::Internal, format!("decode response frame: {e}")))?;
    let message = decode_message_payload(payload, response_alloc)?;
    Ok(Response::from_parts(outcome.headers, message))
}

fn bidi_stream_closed_status() -> Status {
    Status::new(Code::Unavailable, "bidi request stream closed")
}

fn transport_status(err: Error) -> Status {
    Status::new(Code::Unavailable, err.to_string())
}

fn ensure_ok(outcome: &CallOutcome) -> Result<(), Status> {
    let status = outcome.grpc_status();
    if status.code() == Code::Ok {
        Ok(())
    } else {
        Err(status)
    }
}

#[cfg(test)]
mod tests {
    use super::{BidiSender, TypedBidiSender};
    use ::core::sync::atomic::AtomicBool;
    use ::futures_channel::mpsc;
    use ::std::sync::Arc;

    #[test]
    fn typed_bidi_sender_debug_without_tag_debug_bound() {
        struct NonDebugTag;

        let (tx, _rx) = mpsc::channel(1);
        let sender = TypedBidiSender::<NonDebugTag>::new(BidiSender {
            tx,
            done_rx: None,
            closed_status: None,
            aborted: Arc::new(AtomicBool::new(false)),
            encoding_limit: usize::MAX,
        });
        assert!(format!("{sender:?}").contains("TypedBidiSender"));
    }
}
