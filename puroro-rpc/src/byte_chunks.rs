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
use ::std::sync::{Arc, Mutex, MutexGuard};

/// One mpsc producer shared by every [`ByteChunkSender`] clone.
///
/// [`ByteChunkSender::close`] drops `tx`, so the receiver ends even if other
/// clones are still alive. Dropping a clone without `close` leaves `tx` in
/// place while any clone remains.
#[derive(Debug)]
struct SharedSender {
    tx: Mutex<Option<UnboundedSender<Result<Bytes, Status>>>>,
}

/// Sender half owned by the connection driver.
///
/// Clones share one underlying producer. [`Self::close`] ends the stream for
/// every clone. Dropping a clone without [`Self::close`] leaves the stream
/// open while another clone is alive.
#[derive(Debug, Clone)]
pub struct ByteChunkSender {
    shared: Arc<SharedSender>,
}

impl ByteChunkSender {
    fn lock(&self) -> MutexGuard<'_, Option<UnboundedSender<Result<Bytes, Status>>>> {
        self.shared
            .tx
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn send_chunk(&self, chunk: Bytes) -> Result<(), Status> {
        let guard = self.lock();
        let Some(tx) = guard.as_ref() else {
            return Err(Status::new(Code::Unavailable, "request stream closed"));
        };
        tx.unbounded_send(Ok(chunk))
            .map_err(|_| Status::new(Code::Unavailable, "request stream closed"))
    }

    pub fn send_error(&self, status: Status) {
        if let Some(tx) = self.lock().as_ref() {
            let _ = tx.unbounded_send(Err(status));
        }
    }

    /// End the stream for every clone.
    ///
    /// Items already queued are still delivered. Later [`Self::send_chunk`] /
    /// [`Self::send_error`] calls on a surviving clone do nothing.
    pub fn close(self) {
        self.lock().take();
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
    let sender = ByteChunkSender {
        shared: Arc::new(SharedSender {
            tx: Mutex::new(Some(tx)),
        }),
    };
    (sender, ByteChunkStream { rx })
}

#[cfg(test)]
mod tests {
    use super::byte_chunk_channel;
    use crate::status::{Code, Status};
    use ::bytes::Bytes;
    use ::futures_util::FutureExt as _;
    use ::futures_util::StreamExt as _;

    #[test]
    fn dropping_a_clone_leaves_the_stream_open() {
        let (tx, mut rx) = byte_chunk_channel();
        let kept = tx.clone();
        drop(tx);
        kept.send_chunk(Bytes::from_static(b"a"))
            .expect("still open");
        let item = rx.next().now_or_never().expect("queued").expect("item");
        assert_eq!(&item.expect("bytes")[..], b"a");
        // `kept` is still alive, so the receiver must wait rather than end.
        assert!(rx.next().now_or_never().is_none());
    }

    #[test]
    fn close_ends_stream_while_a_clone_is_still_alive() {
        let (tx, mut rx) = byte_chunk_channel();
        let kept = tx.clone();
        tx.send_chunk(Bytes::from_static(b"a")).expect("chunk");
        kept.send_error(Status::new(Code::Internal, "queued"));
        tx.close();
        kept.send_error(Status::new(Code::Unavailable, "after close"));
        assert!(kept.send_chunk(Bytes::from_static(b"b")).is_err());

        let first = rx
            .next()
            .now_or_never()
            .expect("queued chunk")
            .expect("item")
            .expect("bytes");
        assert_eq!(&first[..], b"a");
        let err = rx
            .next()
            .now_or_never()
            .expect("queued error")
            .expect("item")
            .expect_err("status");
        assert_eq!(err.code(), Code::Internal);
        assert_eq!(err.message(), "queued");
        assert!(rx.next().now_or_never().expect("closed").is_none());
    }
}
