//! In-process byte chunk channel for open-stream gRPC bodies.
//!
//! The HTTP/2 connection driver pushes DATA chunks into the sender; a
//! [`ByteChunkStream`] (wrapped by [`crate::Streaming`]) yields them to the
//! handler. Chunks are `Bytes` only — message allocators enter at decode time.

use crate::frame::DEFAULT_MAX_DECODING_MESSAGE_SIZE;
use crate::status::{Code, Status};
use ::bytes::Bytes;
use ::core::mem;
use ::core::pin::Pin;
use ::core::task::{Context, Poll, Waker};
use ::futures_core::Stream;
use ::std::collections::VecDeque;
use ::std::sync::{Arc, Mutex, MutexGuard};

#[derive(Debug)]
struct Inner {
    queue: VecDeque<Result<Bytes, Status>>,
    sender_count: usize,
    closed: bool,
    receiver_dropped: bool,
    consumer_waker: Option<Waker>,
    close_waker: Option<Waker>,
}

/// Sender half owned by the connection driver.
///
/// Clones share one underlying producer. [`Self::close`] ends the stream for
/// every clone. Dropping a clone without [`Self::close`] leaves the stream
/// open while another clone is alive.
#[derive(Debug)]
pub struct ByteChunkSender {
    shared: Arc<Mutex<Inner>>,
}

impl Clone for ByteChunkSender {
    fn clone(&self) -> Self {
        {
            let mut guard = self.lock();
            guard.sender_count += 1;
        }
        Self {
            shared: Arc::clone(&self.shared),
        }
    }
}

impl Drop for ByteChunkSender {
    fn drop(&mut self) {
        let waker = {
            let mut guard = self.lock();
            guard.sender_count -= 1;
            if guard.sender_count == 0 && !guard.closed {
                guard.closed = true;
                guard.consumer_waker.take()
            } else {
                None
            }
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

impl ByteChunkSender {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn send_chunk(&self, chunk: Bytes) -> Result<(), Status> {
        let waker = {
            let mut guard = self.lock();
            if guard.closed || guard.receiver_dropped {
                drop(guard);
                drop(chunk);
                return Err(Status::new(Code::Unavailable, "request stream closed"));
            }
            guard.queue.push_back(Ok(chunk));
            guard.consumer_waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
        Ok(())
    }

    pub fn send_error(&self, status: Status) {
        let waker = {
            let mut guard = self.lock();
            if guard.closed || guard.receiver_dropped {
                return;
            }
            guard.queue.push_back(Err(status));
            guard.consumer_waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    /// End the stream for every clone.
    ///
    /// Items already queued are still delivered. After close, later
    /// [`Self::send_error`] calls on a surviving clone do nothing, while later
    /// [`Self::send_chunk`] calls drop the chunk and return
    /// `Err(Status)` with [`Code::Unavailable`].
    pub fn close(self) {
        let waker = {
            let mut guard = self.lock();
            if guard.closed {
                None
            } else {
                guard.closed = true;
                guard.consumer_waker.take()
            }
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    /// Poll until the paired [`ByteChunkStream`] has been dropped.
    ///
    /// Connection drivers use this to stop reading from a peer stream once the
    /// consumer has abandoned the request or response body.
    ///
    /// Only one task should poll this method at a time across clones of the
    /// same sender; polling from a different task replaces the stored waker.
    pub fn poll_receiver_dropped(&self, cx: &mut Context<'_>) -> Poll<()> {
        let mut guard = self.lock();
        if guard.receiver_dropped {
            Poll::Ready(())
        } else {
            match &mut guard.close_waker {
                Some(existing) if existing.will_wake(cx.waker()) => {}
                slot => *slot = Some(cx.waker().clone()),
            }
            Poll::Pending
        }
    }
}

/// Receiver half polled by [`crate::Streaming`] / open-call drivers.
#[derive(Debug)]
pub struct ByteChunkStream {
    shared: Arc<Mutex<Inner>>,
    max_decoding_message_size: Option<usize>,
}

impl ByteChunkStream {
    /// Sets the maximum inbound gRPC message payload size accepted when reading
    /// or decoding from this chunk stream.
    ///
    /// An explicit override takes precedence over the server default applied by
    /// [`crate::Server::dispatch`].
    pub fn with_max_decoding_message_size(mut self, limit: usize) -> Self {
        self.max_decoding_message_size = Some(limit);
        self
    }

    /// Returns the maximum inbound gRPC message payload size for this stream.
    ///
    /// Defaults to [`DEFAULT_MAX_DECODING_MESSAGE_SIZE`] when neither an
    /// explicit override nor a server default has been applied.
    pub fn max_decoding_message_size(&self) -> usize {
        self.max_decoding_message_size
            .unwrap_or(DEFAULT_MAX_DECODING_MESSAGE_SIZE)
    }

    pub(crate) fn apply_default_max_decoding_message_size(&mut self, limit: usize) {
        self.max_decoding_message_size.get_or_insert(limit);
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl Stream for ByteChunkStream {
    type Item = Result<Bytes, Status>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let mut guard = self.lock();
        if let Some(item) = guard.queue.pop_front() {
            return Poll::Ready(Some(item));
        }
        if guard.closed {
            return Poll::Ready(None);
        }
        match &mut guard.consumer_waker {
            Some(existing) if existing.will_wake(cx.waker()) => {}
            slot => *slot = Some(cx.waker().clone()),
        }
        Poll::Pending
    }
}

impl Drop for ByteChunkStream {
    fn drop(&mut self) {
        let (dropped_queue, waker) = {
            let mut guard = self.lock();
            guard.receiver_dropped = true;
            guard.consumer_waker = None;
            (mem::take(&mut guard.queue), guard.close_waker.take())
        };
        drop(dropped_queue);
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

/// Creates a connected ([`ByteChunkSender`], [`ByteChunkStream`]) pair.
pub fn byte_chunk_channel() -> (ByteChunkSender, ByteChunkStream) {
    let shared = Arc::new(Mutex::new(Inner {
        queue: VecDeque::new(),
        sender_count: 1,
        closed: false,
        receiver_dropped: false,
        consumer_waker: None,
        close_waker: None,
    }));
    let sender = ByteChunkSender {
        shared: Arc::clone(&shared),
    };
    let stream = ByteChunkStream {
        shared,
        max_decoding_message_size: None,
    };
    (sender, stream)
}

#[cfg(test)]
mod tests {
    use super::byte_chunk_channel;
    use crate::status::{Code, Status};
    use ::bytes::Bytes;
    use ::core::future::poll_fn;
    use ::core::pin::pin;
    use ::core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use ::core::task::{Context, Poll};
    use ::futures_util::FutureExt as _;
    use ::futures_util::StreamExt as _;
    use ::futures_util::task::{ArcWake, waker_ref};
    use ::std::sync::Arc;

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
    fn dropping_all_senders_without_close_ends_the_stream() {
        let (tx, mut rx) = byte_chunk_channel();
        let clone = tx.clone();
        tx.send_chunk(Bytes::from_static(b"a")).expect("chunk");
        drop(tx);
        assert!(rx.next().now_or_never().is_some());
        assert!(rx.next().now_or_never().is_none());
        drop(clone);
        assert!(rx.next().now_or_never().expect("ended").is_none());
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

    #[test]
    fn dropping_receiver_rejects_subsequent_sends() {
        let (tx, rx) = byte_chunk_channel();
        drop(rx);
        let err = tx.send_chunk(Bytes::from_static(b"a")).expect_err("closed");
        assert_eq!(err.code(), Code::Unavailable);
    }

    #[test]
    fn dropping_receiver_wakes_poll_receiver_dropped() {
        struct FlagWaker(AtomicBool);
        impl ArcWake for FlagWaker {
            fn wake_by_ref(arc_self: &Arc<Self>) {
                arc_self.0.store(true, Ordering::SeqCst);
            }
        }

        let (tx, rx) = byte_chunk_channel();
        let flag = Arc::new(FlagWaker(AtomicBool::new(false)));
        let waker = waker_ref(&flag);
        let mut cx = Context::from_waker(&waker);
        let mut fut = pin!(poll_fn(|cx| tx.poll_receiver_dropped(cx)));
        assert_eq!(fut.as_mut().poll(&mut cx), Poll::Pending);
        assert!(!flag.0.load(Ordering::SeqCst));

        drop(rx);
        assert!(flag.0.load(Ordering::SeqCst));
        assert_eq!(fut.as_mut().poll(&mut cx), Poll::Ready(()));
    }

    #[test]
    fn chunk_owner_drop_runs_on_consume_receiver_drop_and_rejected_send() {
        struct TrackedChunk {
            data: &'static [u8],
            released: Arc<AtomicUsize>,
        }
        impl AsRef<[u8]> for TrackedChunk {
            fn as_ref(&self) -> &[u8] {
                self.data
            }
        }
        impl Drop for TrackedChunk {
            fn drop(&mut self) {
                self.released.fetch_add(self.data.len(), Ordering::SeqCst);
            }
        }

        let released = Arc::new(AtomicUsize::new(0));
        let make = |data: &'static [u8]| {
            Bytes::from_owner(TrackedChunk {
                data,
                released: Arc::clone(&released),
            })
        };

        let (tx, mut rx) = byte_chunk_channel();
        tx.send_chunk(make(b"abc")).expect("first");
        tx.send_chunk(make(b"defgh")).expect("second");
        assert_eq!(released.load(Ordering::SeqCst), 0);

        let first = rx
            .next()
            .now_or_never()
            .expect("ready")
            .expect("item")
            .expect("bytes");
        assert_eq!(&first[..], b"abc");
        assert_eq!(released.load(Ordering::SeqCst), 0);
        drop(first);
        assert_eq!(released.load(Ordering::SeqCst), 3);

        // Dropping the receiver releases queued chunks immediately.
        drop(rx);
        assert_eq!(released.load(Ordering::SeqCst), 8);

        // Sending after receiver drop drops the rejected chunk immediately.
        assert!(tx.send_chunk(make(b"ij")).is_err());
        assert_eq!(released.load(Ordering::SeqCst), 10);

        // Sending after close() via a surviving clone drops the rejected chunk immediately.
        let (tx2, _rx2) = byte_chunk_channel();
        let kept = tx2.clone();
        tx2.close();
        assert!(kept.send_chunk(make(b"klmn")).is_err());
        assert_eq!(released.load(Ordering::SeqCst), 14);
    }

    #[test]
    fn chunk_owner_drop_runs_without_holding_channel_lock() {
        struct ReentrantChunk {
            data: &'static [u8],
            tx: super::ByteChunkSender,
        }
        impl AsRef<[u8]> for ReentrantChunk {
            fn as_ref(&self) -> &[u8] {
                self.data
            }
        }
        impl Drop for ReentrantChunk {
            fn drop(&mut self) {
                // Calling back into the sender would deadlock if the channel
                // held its internal mutex while dropping queued/rejected chunks.
                self.tx
                    .send_error(Status::new(Code::Cancelled, "reentrant"));
            }
        }

        let (tx, rx) = byte_chunk_channel();
        tx.send_chunk(Bytes::from_owner(ReentrantChunk {
            data: b"queued",
            tx: tx.clone(),
        }))
        .expect("queued");
        drop(rx);

        assert!(
            tx.send_chunk(Bytes::from_owner(ReentrantChunk {
                data: b"rejected",
                tx: tx.clone(),
            }))
            .is_err()
        );
    }
}
