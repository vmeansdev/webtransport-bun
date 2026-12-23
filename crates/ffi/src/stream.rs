//! `wt_stream`.

use crate::buffer::{Held, wt_buf};
use crate::fault::{Fault, WT_E_BUSY};
use crate::handles::{self, Object};
use crate::queue::{Gift, Outcome, submit, wt_cq, wt_op};
use crate::raw::{self, Out, export};
use crate::session::{get as session_of, wt_session};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use webtransport_core::error::WtResult;
use webtransport_core::session_handle::Stream;

/// A stream in one or both directions.
pub type wt_stream = u64;

struct StreamObject {
    core: Arc<Stream>,
    /// One write or finish, and one read, at a time.
    sending: Arc<AtomicBool>,
    reading: Arc<AtomicBool>,
}

fn gift(stream: Stream) -> Gift {
    Gift::Object(Arc::new(StreamObject {
        core: Arc::new(stream),
        sending: Arc::default(),
        reading: Arc::default(),
    }) as Object)
}

fn accepted(result: WtResult<Option<Stream>>) -> Outcome {
    result.map(|stream| stream.map_or(Gift::End, gift)).into()
}

fn get(stream: wt_stream) -> Result<Arc<StreamObject>, Fault> {
    handles::get(stream)
}

pub(crate) fn core_of(stream: wt_stream) -> Result<Arc<Stream>, Fault> {
    Ok(Arc::clone(&get(stream)?.core))
}

/// Holds one direction of a stream until its operation is over.
struct Turn(Arc<AtomicBool>);

impl Turn {
    fn take(busy: &Arc<AtomicBool>) -> Result<Self, Fault> {
        if busy.swap(true, Ordering::Acquire) {
            return Err(Fault::bare(WT_E_BUSY));
        }
        Ok(Self(Arc::clone(busy)))
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

export! {
    /// Opens a stream in both directions and waits up to `timeout_ms` for a
    /// free slot or the peer's credit, then fails with
    /// `WT_E_BACKPRESSURE_TIMEOUT`.
    fn wt_session_open_bidi(session: wt_session, queue: wt_cq, timeout_ms: u32, user_data: u64, op: Out<'_, wt_op>) {
        let session = session_of(session)?;
        submit(queue, user_data, op, |_| {
            let opening = session.0.open_bidi(timeout_ms);
            Ok(async move { opening.await.map(gift).into() })
        })
    }

    /// Opens a stream that only sends, like `wt_session_open_bidi`.
    fn wt_session_open_uni(session: wt_session, queue: wt_cq, timeout_ms: u32, user_data: u64, op: Out<'_, wt_op>) {
        let session = session_of(session)?;
        submit(queue, user_data, op, |_| {
            let opening = session.0.open_uni(timeout_ms);
            Ok(async move { opening.await.map(gift).into() })
        })
    }

    /// Waits for the peer to open a stream in both directions.
    /// `WT_RESULT_END` once the session is over.
    fn wt_session_accept_bidi(session: wt_session, queue: wt_cq, user_data: u64, op: Out<'_, wt_op>) {
        let session = session_of(session)?;
        submit(queue, user_data, op, |_| {
            let accepting = session.0.accept_bidi();
            Ok(async move { accepted(accepting.await) })
        })
    }

    /// Waits for the peer to open a stream that only it sends on.
    fn wt_session_accept_uni(session: wt_session, queue: wt_cq, user_data: u64, op: Out<'_, wt_op>) {
        let session = session_of(session)?;
        submit(queue, user_data, op, |_| {
            let accepting = session.0.accept_uni();
            Ok(async move { accepted(accepting.await) })
        })
    }

    /// Whether the stream can be written to.
    fn wt_stream_can_write(stream: wt_stream) -> bool {
        get(stream).is_ok_and(|stream| stream.core.can_send())
    }

    /// Whether the stream can be read from.
    fn wt_stream_can_read(stream: wt_stream) -> bool {
        get(stream).is_ok_and(|stream| stream.core.can_receive())
    }

    /// Writes bytes, copied before this returns, and completes once they are
    /// queued. One write at a time: `WT_E_BUSY` while another is pending. A
    /// write that is cancelled halfway resets the stream.
    fn wt_stream_write(stream: wt_stream, queue: wt_cq, data: *const u8, len: usize, user_data: u64, op: Out<'_, wt_op>) {
        let stream = get(stream)?;
        // SAFETY: the header's contract for `data`.
        let data = unsafe { raw::bytes(data, len) }?;
        submit(queue, user_data, op, |_| {
            let turn = Turn::take(&stream.sending)?;
            let writing = stream.core.write(data.to_vec())?;
            Ok(async move {
                let _turn = turn;
                writing.await.map(|()| Gift::None).into()
            })
        })
    }

    /// Ends the sending side after what was written. It completes once the
    /// peer has all of it; the end is sent even if this is cancelled.
    fn wt_stream_finish(stream: wt_stream, queue: wt_cq, user_data: u64, op: Out<'_, wt_op>) {
        let stream = get(stream)?;
        submit(queue, user_data, op, |_| {
            let turn = Turn::take(&stream.sending)?;
            let finishing = stream.core.finish()?;
            Ok(async move {
                let _turn = turn;
                finishing.await.map(|()| Gift::None).into()
            })
        })
    }

    /// Drops what is not sent yet and tells the peer `code`. It then sees an
    /// error where it would have seen the end.
    fn wt_stream_reset(stream: wt_stream, code: u32) {
        Ok(get(stream)?.core.reset(code)?)
    }

    /// Waits for data and takes what is there, up to `max_bytes`, which
    /// may come as several items: `wt_buf_copy` joins them. It gives a buffer, or `WT_RESULT_END` after the peer's end. One read at a
    /// time: `WT_E_BUSY` while another is pending. Cancelling it loses
    /// nothing.
    fn wt_stream_read(stream: wt_stream, queue: wt_cq, max_bytes: u32, user_data: u64, op: Out<'_, wt_op>) {
        let stream = get(stream)?;
        if max_bytes == 0 {
            return Err(Fault::invalid("max_bytes is 0"));
        }
        submit(queue, user_data, op, |_| {
            let turn = Turn::take(&stream.reading)?;
            let reading = stream.core.read(max_bytes)?;
            Ok(async move {
                let _turn = turn;
                let buffer = |chunks| Gift::Buffer(Box::new(wt_buf::new(Held::Chunks(chunks))));
                reading.await.map(|some| some.map_or(Gift::End, buffer)).into()
            })
        })
    }

    /// Receives no more and asks the peer, with `code`, to stop sending.
    fn wt_stream_stop_sending(stream: wt_stream, code: u32) {
        Ok(get(stream)?.core.stop_sending(code)?)
    }

    /// Releases the stream. It stops receiving, and resets what it was sending
    /// unless `wt_stream_finish` was called. 0 is fine.
    fn wt_stream_release(stream: wt_stream) {
        handles::release::<StreamObject>(stream)
    }
}
