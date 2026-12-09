//! Send HTTP/2 DATA only after the stream window can hold it.
//!
//! [`SendStream::send_data`](h2::SendStream::send_data) returns immediately. It
//! does not wait for a `WINDOW_UPDATE`. Bytes that do not fit are not flushed
//! by the connection driver; the caller has to reserve capacity and send only
//! what [`SendStream::capacity`](h2::SendStream::capacity) allows.

use ::bytes::Bytes;
use ::h2::SendStream;
use ::std::future::poll_fn;

pub(super) async fn send_data_when_capacity(
    send: &mut SendStream<Bytes>,
    mut data: Bytes,
    end_of_stream: bool,
) -> Result<(), ::h2::Error> {
    if data.is_empty() {
        // Half-close is an empty DATA frame. It does not consume window.
        // `reserve_capacity(0)` drops any claim still held from the previous
        // frame. A reset still fails `send_data`. A non-empty buffer sends
        // `end_of_stream` on its last chunk, so this runs only on entry.
        send.reserve_capacity(0);
        return send.send_data(Bytes::new(), end_of_stream);
    }

    while !data.is_empty() {
        if send.capacity() == 0 {
            // `reserve_capacity` takes the total wanted, and the cast inside
            // h2 is a window-sized integer. Ask for the rest of this buffer,
            // capped so the request does not truncate.
            let want = data.len().min(i32::MAX as usize);
            send.reserve_capacity(want);
            match poll_fn(|cx| send.poll_capacity(cx)).await {
                Some(Ok(_)) => {}
                Some(Err(err)) => return Err(err),
                // Send side is gone (peer reset, or we already closed it).
                None => return Err(::h2::Reason::STREAM_CLOSED.into()),
            }
            if send.capacity() == 0 {
                continue;
            }
        }

        let n = data.len().min(send.capacity());
        debug_assert!(n > 0);
        let chunk = data.split_to(n);
        let eos = end_of_stream && data.is_empty();
        // `send_data` still returns immediately. `chunk` fits in `capacity()`.
        send.send_data(chunk, eos)?;
    }
    Ok(())
}
