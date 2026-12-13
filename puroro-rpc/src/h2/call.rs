//! Typed unary / server-streaming / client-streaming / bidi calls over [`super::Channel`].

use super::Channel;
use super::client::{classify_streaming_response, pipe_recv_to_chunks, read_unary_outcome};
use super::error::H2Error;
use super::flow::send_data_when_capacity;
use crate::byte_chunks::byte_chunk_channel;
use crate::frame::{decode_frame, decode_frames, encode_frame};
use crate::request::Request;
use crate::response::Response;
use crate::status::{Code, Status};
use crate::streaming::{MessageStream, Streaming};
use ::bytes::Bytes;
use ::core::pin::pin;
use ::futures_core::Stream;
use ::futures_util::{FutureExt as _, StreamExt as _};
use ::puroro::Message;
use ::std::vec::Vec;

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
        let metadata = request.metadata().clone();
        let message = request.into_inner();
        let mut payload = Vec::new();
        Message::encode(&message, &mut payload);
        let mut framed = Vec::new();
        encode_frame(&payload, &mut framed);

        let (mut send_stream, response_fut) = self
            .open_stream_early(path, metadata)
            .await
            .map_err(transport_status)?;

        // Send the request body on a spawned task so an early server response
        // (e.g. Unimplemented before reading a large request) is still observed
        // instead of failing or stalling on flow control.
        let send_task = ::tokio::spawn(async move {
            let _ = send_data_when_capacity(&mut send_stream, Bytes::from(framed), true).await;
        });

        let http_response = match response_fut.await {
            Ok(resp) => resp,
            Err(e) => {
                send_task.abort();
                return Err(transport_status(e.into()));
            }
        };
        let (headers, maybe_body) = match classify_streaming_response(http_response) {
            Ok(ok) => ok,
            Err(status) => {
                send_task.abort();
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
                    send_task.abort();
                });
                Streaming::new(chunks, response_alloc)
            }
            None => {
                send_task.abort();
                let (tx, chunks) = byte_chunk_channel();
                tx.close();
                Streaming::new(chunks.with_max_decoding_message_size(limit), response_alloc)
            }
        };
        Ok(Response::from_parts(headers, streaming))
    }

    /// Buffered server-streaming helper for tests that want [`MessageStream`].
    pub async fn call_server_streaming_buffered<Req, Resp>(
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

    /// Client-streaming: send each request message, half-close, then decode one
    /// response message with `response_alloc`.
    ///
    /// The request half is sent on a spawned task so an early server status can
    /// still be observed. `Req` / `ReqStream` must be `Send` because of that
    /// task. The response message is decoded on the calling task (`AResp` is
    /// not required to be `Send`).
    pub async fn call_client_streaming<ReqStream, Req, Resp>(
        &self,
        path: &str,
        request: Request<ReqStream>,
        response_alloc: Resp::Alloc,
    ) -> Result<Response<Resp>, Status>
    where
        ReqStream: Stream<Item = Result<Req, Status>> + Send + 'static,
        Req: Message + Send + 'static,
        Req::Alloc: Clone,
        Resp: Message,
        Resp::Alloc: Clone,
    {
        let metadata = request.metadata().clone();
        let requests = request.into_inner();

        let (mut send_stream, response_fut) = self
            .open_stream_early(path, metadata)
            .await
            .map_err(transport_status)?;

        let mut send_task = ::tokio::spawn(async move {
            let mut requests = pin!(requests);
            while let Some(item) = requests.next().await {
                let msg = item?;
                let mut payload = Vec::new();
                Message::encode(&msg, &mut payload);
                let mut framed = Vec::new();
                encode_frame(&payload, &mut framed);
                send_data_when_capacity(&mut send_stream, Bytes::from(framed), false)
                    .await
                    .map_err(|e| Status::new(Code::Unavailable, e.to_string()))?;
            }
            send_data_when_capacity(&mut send_stream, Bytes::new(), true)
                .await
                .map_err(|e| Status::new(Code::Unavailable, e.to_string()))?;
            Ok::<(), Status>(())
        });

        let max_decoding_message_size = self.decoding_limit();
        let outcome_result = async {
            let http_response = response_fut.await.map_err(|e| transport_status(e.into()))?;
            read_unary_outcome(http_response, max_decoding_message_size)
                .await
                .map_err(transport_status)
        }
        .await;

        let outcome = match outcome_result {
            Ok(outcome) => {
                let peer = outcome.grpc_status();
                if peer.code() != Code::Ok {
                    send_task.abort();
                    return Err(peer);
                }
                outcome
            }
            Err(err) => {
                if let Some(Ok(Err(send_status))) = (&mut send_task).now_or_never() {
                    return Err(send_status);
                }
                send_task.abort();
                return Err(err);
            }
        };

        let send_result = match send_task.await {
            Ok(result) => result,
            Err(join) => Err(Status::new(Code::Internal, join.to_string())),
        };
        send_result?;

        let payload = decode_frame(&outcome.body)
            .map_err(|e| Status::new(Code::Internal, format!("decode response frame: {e}")))?;
        let mut message = Resp::new_in(response_alloc);
        message
            .merge_from(&mut &payload[..])
            .map_err(|e| Status::new(Code::Internal, e.to_string()))?;
        Ok(Response::from_parts(outcome.headers, message))
    }

    /// Bidirectional streaming: send each request message as it arrives, receive
    /// response messages as each frame arrives. Request half-close happens when
    /// `requests` ends.
    ///
    /// The request half is sent on a spawned task (`Req` / `ReqStream: Send + 'static`).
    /// Response messages are decoded on the calling task, so `Resp` and
    /// `Resp::Alloc` are not required to be `Send` or `'static` (`&Bump` works).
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
        let metadata = request.metadata().clone();
        let requests = request.into_inner();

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
        let (chunk_tx, chunk_rx) = byte_chunk_channel();
        let chunk_rx = chunk_rx.with_max_decoding_message_size(self.decoding_limit());
        let err_tx = chunk_tx.clone();
        let pipe_tx = chunk_tx;

        let send_task = ::tokio::spawn(async move {
            let mut requests = pin!(requests);
            let send_result: Result<(), Status> = async {
                while let Some(item) = requests.next().await {
                    let msg = item?;
                    let mut payload = Vec::new();
                    Message::encode(&msg, &mut payload);
                    let mut framed = Vec::new();
                    encode_frame(&payload, &mut framed);
                    send_data_when_capacity(&mut send_stream, Bytes::from(framed), false)
                        .await
                        .map_err(|e| Status::new(Code::Unavailable, e.to_string()))?;
                }
                send_data_when_capacity(&mut send_stream, Bytes::new(), true)
                    .await
                    .map_err(|e| Status::new(Code::Unavailable, e.to_string()))?;
                Ok(())
            }
            .await;
            if let Err(status) = send_result {
                err_tx.send_error(status);
            }
            // Drop `send_stream` only after the Status is queued.
        });

        let http_response = match response_fut.await {
            Ok(resp) => resp,
            Err(e) => {
                send_task.abort();
                return Err(transport_status(e.into()));
            }
        };
        let (headers, maybe_body) = match classify_streaming_response(http_response) {
            Ok(ok) => ok,
            Err(status) => {
                send_task.abort();
                return Err(status);
            }
        };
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
