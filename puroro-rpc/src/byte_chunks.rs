//! In-process byte chunk channel for open-stream gRPC bodies.
//!
//! The HTTP/2 connection driver pushes DATA chunks into the sender; a
//! [`ByteChunkStream`] (wrapped by [`crate::Streaming`]) yields them to the
//! handler. Chunks are `Bytes` only — message allocators enter at decode time.

use crate::status::{Code, Status};
use ::bytes::Bytes;
use ::core::pin::Pin;
use ::core::task::{Context, Poll};
use ::futures_channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use ::futures_core::Stream;

/// Sender half owned by the connection driver.
#[derive(Debug, Clone)]
pub struct ByteChunkSender {
    tx: UnboundedSender<Result<Bytes, Status>>,
}

impl ByteChunkSender {
    pub fn send_chunk(&self, chunk: Bytes) -> Result<(), Status> {
        self.tx
            .unbounded_send(Ok(chunk))
            .map_err(|_| Status::new(Code::Unavailable, "request stream closed"))
    }

    pub fn send_error(&self, status: Status) {
        let _ = self.tx.unbounded_send(Err(status));
    }

    pub fn close(self) {
        drop(self.tx);
    }
}

/// Receiver half polled by [`crate::Streaming`] / open-call drivers.
#[derive(Debug)]
pub struct ByteChunkStream {
    rx: UnboundedReceiver<Result<Bytes, Status>>,
}

impl Stream for ByteChunkStream {
    type Item = Result<Bytes, Status>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.rx).poll_next(cx)
    }
}

/// Creates a connected ([`ByteChunkSender`], [`ByteChunkStream`]) pair.
pub fn byte_chunk_channel() -> (ByteChunkSender, ByteChunkStream) {
    let (tx, rx) = unbounded();
    (ByteChunkSender { tx }, ByteChunkStream { rx })
}
