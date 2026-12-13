//! HTTP/2 stream flow-control helpers (outbound capacity waits and inbound
//! receive-window release guards).

use ::bytes::Bytes;
use ::h2::{FlowControl, SendStream};
use ::std::future::poll_fn;

struct FlowControlledChunk {
    bytes: Bytes,
    flow_control: FlowControl,
}

impl AsRef<[u8]> for FlowControlledChunk {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

impl Drop for FlowControlledChunk {
    fn drop(&mut self) {
        if !self.bytes.is_empty() {
            let _ = self.flow_control.release_capacity(self.bytes.len());
        }
    }
}

/// Wrap an inbound HTTP/2 DATA chunk so its receive-window capacity is released
/// back to `flow_control` when the returned [`Bytes`] (and any clones or
/// slices) are dropped.
///
/// Empty chunks consume no flow-control capacity and are returned unchanged.
pub(super) fn into_flow_controlled_bytes(bytes: Bytes, flow_control: &FlowControl) -> Bytes {
    if bytes.is_empty() {
        return bytes;
    }
    Bytes::from_owner(FlowControlledChunk {
        bytes,
        flow_control: flow_control.clone(),
    })
}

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
/// on the last chunk. An empty buffer with `end_of_stream = true` is the
/// client half-close: one empty DATA frame, sent without polling, because an
/// empty frame does not consume window. An empty buffer with
/// `end_of_stream = false` is a no-op. That empty send is not repeated after a
/// non-empty buffer. [`h2::SendStream::send_data`] returns an error once
/// `end_of_stream` was already set.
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
        if !end_of_stream {
            return Ok(());
        }
        // Release capacity still claimed for a previous frame. Polling while
        // `capacity()` is 0 would block this half-close until `WINDOW_UPDATE`.
        send.reserve_capacity(0);
        return send.send_data(Bytes::new(), true);
    }

    while !data.is_empty() {
        let available = match send.capacity() {
            0 => wait_for_assigned_capacity(send, data.len()).await?,
            available => available,
        };

        let n = data.len().min(available);
        debug_assert!(n > 0);
        let chunk = data.split_to(n);
        // `split_to` has already removed `chunk`, so this is the tail.
        let eos = end_of_stream && data.is_empty();
        send.send_data(chunk, eos)?;
    }
    Ok(())
}

/// Wait until [`h2::SendStream::capacity`] is non-zero and return that value.
///
/// [`h2::SendStream::reserve_capacity`] stores `want` as the total number of
/// bytes this stream should take from the local connection's current send
/// window. It does not send a frame. [`h2::SendStream::poll_capacity`]
/// completes when that local assignment is made. If the window is already
/// used up, the connection task makes the assignment only after it applies a
/// `WINDOW_UPDATE` the remote sent once it had read DATA.
///
/// `Ok(n)` is `capacity()` after the poll, and `n` is non-zero. The `usize`
/// inside `poll_capacity`'s `Ok` is not returned: the following `send_data`
/// is sized from `capacity()`. [`h2::SendStream::poll_capacity`] yielding
/// `None` (the send side is already gone) is [`h2::Reason::STREAM_CLOSED`].
/// A `Some(Err)` is returned unchanged.
async fn wait_for_assigned_capacity(
    send: &mut SendStream<Bytes>,
    want: usize,
) -> Result<usize, ::h2::Error> {
    // h2 casts this to a window-sized integer.
    let want = want.min(i32::MAX as usize);
    loop {
        send.reserve_capacity(want);
        match poll_fn(|cx| send.poll_capacity(cx)).await {
            Some(Ok(_)) => {
                let available = send.capacity();
                // Zero means the assignment did not stick. Reserve the same total again.
                if available == 0 {
                    continue;
                }
                return Ok(available);
            }
            Some(Err(err)) => return Err(err),
            // Peer reset, or this side already closed the stream.
            None => return Err(::h2::Reason::STREAM_CLOSED.into()),
        }
    }
}
