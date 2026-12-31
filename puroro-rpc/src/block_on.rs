//! Minimal safe single-future executor for sync entry points and unit tests.

use ::core::future::Future;
use ::core::pin::pin;
use ::core::sync::atomic::{AtomicBool, Ordering};
use ::core::task::{Context, Poll, Waker};
use ::std::sync::Arc;
use ::std::task::Wake;
use ::std::thread::{self, Thread};

struct ThreadWaker {
    thread: Thread,
    notified: AtomicBool,
}

impl Wake for ThreadWaker {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.notified.store(true, Ordering::Release);
        self.thread.unpark();
    }
}

/// Polls `fut` to completion on the current thread, parking until woken.
///
/// Tracks a per-call `notified` flag so nested calls or unrelated
/// [`thread::unpark`] wakeups do not cause missed notifications. Note that
/// this blocks the current OS thread without driving an async I/O or timer
/// reactor.
pub(crate) fn block_on<F: Future>(fut: F) -> F::Output {
    let waker_state = Arc::new(ThreadWaker {
        thread: thread::current(),
        notified: AtomicBool::new(false),
    });
    let waker = Waker::from(Arc::clone(&waker_state));
    let mut cx = Context::from_waker(&waker);
    let mut fut = pin!(fut);
    loop {
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(output) => return output,
            Poll::Pending => {
                while !waker_state.notified.swap(false, Ordering::Acquire) {
                    thread::park();
                }
            }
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

    #[test]
    fn nested_block_on_does_not_lose_outer_wakeup() {
        let outer_ready = Arc::new(AtomicBool::new(false));
        let outer_slot: Arc<Mutex<Option<Waker>>> = Arc::new(Mutex::new(None));
        let (outer_pending_tx, outer_pending_rx) = sync_channel(1);
        let inner_started = Arc::new(AtomicBool::new(false));

        let outer_ready_bg = Arc::clone(&outer_ready);
        let outer_slot_bg = Arc::clone(&outer_slot);
        let outer_handle = thread::spawn(move || {
            outer_pending_rx.recv().expect("outer polled once");
            outer_ready_bg.store(true, Ordering::Release);
            let waker = outer_slot_bg
                .lock()
                .expect("outer waker lock")
                .take()
                .expect("outer waker stored");
            waker.wake();
        });

        let result = block_on(poll_fn(|cx| {
            if outer_ready.load(Ordering::Acquire) {
                return Poll::Ready(99);
            }
            if !inner_started.swap(true, Ordering::AcqRel) {
                *outer_slot.lock().expect("outer waker lock") = Some(cx.waker().clone());
                let _ = outer_pending_tx.try_send(());

                let inner_ready = Arc::new(AtomicBool::new(false));
                let inner_slot: Arc<Mutex<Option<Waker>>> = Arc::new(Mutex::new(None));
                let (inner_pending_tx, inner_pending_rx) = sync_channel(1);
                let inner_ready_bg = Arc::clone(&inner_ready);
                let inner_slot_bg = Arc::clone(&inner_slot);
                let inner_handle = thread::spawn(move || {
                    inner_pending_rx.recv().expect("inner polled once");
                    inner_ready_bg.store(true, Ordering::Release);
                    let waker = inner_slot_bg
                        .lock()
                        .expect("inner waker lock")
                        .take()
                        .expect("inner waker stored");
                    waker.wake();
                });
                let inner_val = block_on(poll_fn(|inner_cx| {
                    if inner_ready.load(Ordering::Acquire) {
                        Poll::Ready(1)
                    } else {
                        *inner_slot.lock().expect("inner waker lock") =
                            Some(inner_cx.waker().clone());
                        let _ = inner_pending_tx.try_send(());
                        Poll::Pending
                    }
                }));
                inner_handle.join().expect("inner join");
                assert_eq!(inner_val, 1);
            }
            Poll::Pending
        }));
        outer_handle.join().expect("outer join");
        assert_eq!(result, 99);
    }
}
