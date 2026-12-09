//! Wait for HTTP/2 stream-window capacity, then send DATA.

use ::bytes::Bytes;
use ::h2::SendStream;
use ::std::future::poll_fn;

/// Write `data` to `send`, waiting until each chunk fits the stream window.
///
/// [`h2::SendStream::send_data`] returns immediately. Given more bytes than
/// [`h2::SendStream::capacity`], it buffers the rest inside h2 instead of
/// waiting, and that buffer is not limited by the stream window. This reserves
/// capacity, polls until the window assigns some, and passes `send_data` only
/// a prefix of at most `capacity()` bytes. One call can therefore emit several
/// DATA frames. `Ok` means every byte of `data` has been passed to `send_data`.
///
/// `end_of_stream` is set on the last frame only. A non-empty buffer sets it
/// on the last chunk. An empty buffer is the client half-close: one empty
/// DATA frame, sent without polling, because an empty frame does not consume
/// window. That empty send is not repeated after a non-empty buffer.
/// [`h2::SendStream::send_data`] returns an error once `end_of_stream` was
/// already set.
///
/// [`h2::SendStream::poll_capacity`] yielding `None` (the send side is already
/// gone) is returned as [`h2::Reason::STREAM_CLOSED`]. A `Some(Err)` from
/// `poll_capacity`, or an error from `send_data`, is returned unchanged. The
/// wait itself is not an error.
pub(super) async fn send_data_when_capacity(
    send: &mut SendStream<Bytes>,
    mut data: Bytes,
    end_of_stream: bool,
) -> Result<(), ::h2::Error> {
    if data.is_empty() {
        // Release capacity still claimed for a previous frame. Polling while
        // `capacity()` is 0 would block this half-close until `WINDOW_UPDATE`.
        send.reserve_capacity(0);
        return send.send_data(Bytes::new(), end_of_stream);
    }

    while !data.is_empty() {
        if send.capacity() == 0 {
            // `reserve_capacity` replaces the total requested. h2 casts the
            // argument to a window-sized integer, so cap it before the cast.
            let want = data.len().min(i32::MAX as usize);
            send.reserve_capacity(want);
            match poll_fn(|cx| send.poll_capacity(cx)).await {
                Some(Ok(_)) => {
                    // The amount actually used below is `capacity()` after the poll.
                    // Zero means the assignment did not stick; reserve again.
                    if send.capacity() == 0 {
                        continue;
                    }
                }
                Some(Err(err)) => return Err(err),
                // Peer reset, or this side already closed the stream.
                None => return Err(::h2::Reason::STREAM_CLOSED.into()),
            }
        }

        let n = data.len().min(send.capacity());
        debug_assert!(n > 0);
        let chunk = data.split_to(n);
        // `split_to` has already removed `chunk`, so this is the tail.
        let eos = end_of_stream && data.is_empty();
        send.send_data(chunk, eos)?;
    }
    Ok(())
}
