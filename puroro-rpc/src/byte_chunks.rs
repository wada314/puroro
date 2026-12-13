//! In-process byte chunk channel for open-stream gRPC bodies.
//!
//! The HTTP/2 connection driver pushes DATA chunks into the sender; a
//! [`ByteChunkStream`] (wrapped by [`crate::Streaming`]) yields them to the
//! handler. Chunks are `Bytes` only — message allocators enter at decode time.

use crate::frame::DEFAULT_MAX_DECODING_MESSAGE_SIZE;
use crate::status::{Code, Status};
use ::bytes::Bytes;
#[cfg(feature = "h2")]
use ::core::mem;
use ::core::pin::Pin;
use ::core::task::{Context, Poll, Waker};
use ::futures_core::Stream;
#[cfg(feature = "h2")]
use ::h2::FlowControl;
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
    #[cfg(feature = "h2")]
    flow_control: Option<FlowControl>,
    #[cfg(feature = "h2")]
    unreleased_bytes: usize,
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
                #[cfg(feature = "h2")]
                if !chunk.is_empty()
                    && let Some(fc) = guard.flow_control.as_mut()
                {
                    let _ = fc.release_capacity(chunk.len());
                }
                return Err(Status::new(Code::Unavailable, "request stream closed"));
            }
            #[cfg(feature = "h2")]
            {
                guard.unreleased_bytes = guard.unreleased_bytes.saturating_add(chunk.len());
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
    /// Items already queued are still delivered. Later [`Self::send_chunk`] /
    /// [`Self::send_error`] calls on a surviving clone do nothing.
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

    #[cfg(feature = "h2")]
    pub(crate) fn poll_receiver_dropped(&self, cx: &mut Context<'_>) -> Poll<()> {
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

    #[cfg(feature = "h2")]
    pub(crate) fn attach_flow_control(&self, mut flow_control: FlowControl) {
        let mut guard = self.lock();
        if guard.receiver_dropped {
            let rem = mem::take(&mut guard.unreleased_bytes);
            if rem > 0 {
                let _ = flow_control.release_capacity(rem);
            }
        } else {
            guard.flow_control = Some(flow_control);
        }
    }
}

/// Receiver half polled by [`crate::Streaming`] / open-call drivers.
#[derive(Debug)]
pub struct ByteChunkStream {
    shared: Arc<Mutex<Inner>>,
    max_decoding_message_size: usize,
}

impl ByteChunkStream {
    /// Sets the maximum inbound gRPC message payload size accepted when reading
    /// or decoding from this chunk stream.
    pub fn with_max_decoding_message_size(mut self, limit: usize) -> Self {
        self.max_decoding_message_size = limit;
        self
    }

    /// Returns the maximum inbound gRPC message payload size for this stream.
    pub fn max_decoding_message_size(&self) -> usize {
        self.max_decoding_message_size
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
            #[cfg(feature = "h2")]
            if let Ok(chunk) = &item
                && !chunk.is_empty()
            {
                guard.unreleased_bytes = guard.unreleased_bytes.saturating_sub(chunk.len());
                if let Some(fc) = guard.flow_control.as_mut() {
                    let _ = fc.release_capacity(chunk.len());
                }
            }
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
        let waker = {
            let mut guard = self.lock();
            guard.receiver_dropped = true;
            guard.queue.clear();
            guard.consumer_waker = None;
            #[cfg(feature = "h2")]
            {
                let rem = mem::take(&mut guard.unreleased_bytes);
                if rem > 0
                    && let Some(fc) = guard.flow_control.as_mut()
                {
                    let _ = fc.release_capacity(rem);
                }
            }
            guard.close_waker.take()
        };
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
        #[cfg(feature = "h2")]
        flow_control: None,
        #[cfg(feature = "h2")]
        unreleased_bytes: 0,
    }));
    let sender = ByteChunkSender {
        shared: Arc::clone(&shared),
    };
    let stream = ByteChunkStream {
        shared,
        max_decoding_message_size: DEFAULT_MAX_DECODING_MESSAGE_SIZE,
    };
    (sender, stream)
}

#[cfg(feature = "h2")]
pub(crate) fn byte_chunk_channel_with_flow_control(
    flow_control: FlowControl,
    max_decoding_message_size: usize,
) -> (ByteChunkSender, ByteChunkStream) {
    let (sender, stream) = byte_chunk_channel();
    sender.attach_flow_control(flow_control);
    (
        sender,
        stream.with_max_decoding_message_size(max_decoding_message_size),
    )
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

    #[cfg(feature = "h2")]
    #[test]
    fn dropping_receiver_wakes_poll_receiver_dropped() {
        use ::core::future::poll_fn;
        use ::core::pin::pin;
        use ::core::sync::atomic::{AtomicBool, Ordering};
        use ::core::task::{Context, Poll};
        use ::futures_util::task::{ArcWake, waker_ref};
        use ::std::sync::Arc;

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
}
