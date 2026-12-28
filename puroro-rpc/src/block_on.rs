//! Minimal safe single-future executor for sync entry points and unit tests.

use ::core::future::Future;
use ::core::pin::pin;
use ::core::task::{Context, Poll, Waker};
use ::std::sync::Arc;
use ::std::task::Wake;
use ::std::thread::{self, Thread};

struct ThreadWaker(Thread);

impl Wake for ThreadWaker {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.0.unpark();
    }
}

/// Polls `fut` to completion on the current thread, parking until woken.
///
/// Must not be nested with itself or other [`thread::park`] callers on the
/// same thread because park tokens are per-thread.
pub(crate) fn block_on<F: Future>(fut: F) -> F::Output {
    let waker = Waker::from(Arc::new(ThreadWaker(thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut fut = pin!(fut);
    loop {
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(output) => return output,
            Poll::Pending => thread::park(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::block_on;
    use ::core::future::poll_fn;
    use ::core::sync::atomic::{AtomicBool, Ordering};
    use ::core::task::{Poll, Waker};
    use ::std::sync::mpsc::sync_channel;
    use ::std::sync::{Arc, Mutex};
    use ::std::thread;

    #[test]
    fn ready_future_returns_immediately() {
        assert_eq!(block_on(async { 42 }), 42);
    }

    #[test]
    fn cross_thread_wakeup_completes_future() {
        let ready = Arc::new(AtomicBool::new(false));
        let slot: Arc<Mutex<Option<Waker>>> = Arc::new(Mutex::new(None));
        let (pending_tx, pending_rx) = sync_channel(1);

        let ready_bg = Arc::clone(&ready);
        let slot_bg = Arc::clone(&slot);
        let handle = thread::spawn(move || {
            pending_rx.recv().expect("future polled once");
            ready_bg.store(true, Ordering::Release);
            let waker = slot_bg
                .lock()
                .expect("waker lock")
                .take()
                .expect("waker stored");
            waker.wake();
        });

        let value = block_on(poll_fn(|cx| {
            if ready.load(Ordering::Acquire) {
                Poll::Ready(7)
            } else {
                *slot.lock().expect("waker lock") = Some(cx.waker().clone());
                let _ = pending_tx.try_send(());
                Poll::Pending
            }
        }));
        handle.join().expect("worker join");
        assert_eq!(value, 7);
    }
}
