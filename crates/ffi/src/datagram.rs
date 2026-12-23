//! Datagrams of a session.

use crate::buffer::{Held, wt_buf};
use crate::config::wt_str;
use crate::fault::{Fault, WT_E_SESSION_CLOSED, WT_E_WOULD_BLOCK};
use crate::queue::{Gift, Outcome, submit, wt_cq, wt_op};
use crate::raw::{self, Out, export, required};
use crate::session::{get, wt_session};
use std::future::Future;
use std::task::{Context, Poll, Waker};
use webtransport_core::error::WtError;
use webtransport_core::session::SendRefusal;
use webtransport_core::session_handle::ReceivedDatagram;

/// The most datagrams one call sends or takes.
pub const WT_DATAGRAM_BATCH_MAX: u32 = 256;

/// Bytes the caller lends for one call.
pub type wt_bytes = wt_str;

fn batch(count: usize) -> Result<(), Fault> {
    if (1..=WT_DATAGRAM_BATCH_MAX as usize).contains(&count) {
        return Ok(());
    }
    Err(Fault::invalid("a batch has 1 to 256 datagrams"))
}

/// # Safety
/// `items` has `count` entries whose pointers are what the header says.
unsafe fn lent<'a>(items: *const wt_bytes, count: usize) -> Result<Vec<&'a [u8]>, Fault> {
    batch(count)?;
    // SAFETY: the same contract.
    let items: &[wt_bytes] = unsafe { raw::array(items, count) }?;
    items
        .iter()
        // SAFETY: the same contract.
        .map(|item| unsafe { raw::bytes(item.data, item.len) })
        .collect()
}

fn refused(refusal: SendRefusal) -> Fault {
    match refusal {
        SendRefusal::WouldBlock => Fault::bare(WT_E_WOULD_BLOCK),
        final_one => WtError::from_wire(final_one.code().to_owned()).into(),
    }
}

fn received(all: Vec<ReceivedDatagram>) -> Box<wt_buf> {
    Box::new(wt_buf::new(Held::Datagrams(all)))
}

export! {
    /// Sends datagrams in order without waiting, until one is refused. `sent`
    /// is how many went out. `WT_E_WOULD_BLOCK` means that the next one has to
    /// wait: pass the rest to `wt_session_send_datagrams`.
    fn wt_session_try_send_datagrams(session: wt_session, items: *const wt_bytes, count: usize, sent: Out<'_, usize>) {
        let sent = required(sent)?;
        sent.write(0);
        let session = get(session)?;
        // SAFETY: the header's contract for `items`.
        for (at, item) in unsafe { lent(items, count) }?.into_iter().enumerate() {
            session.0.try_send_datagram(item).map_err(refused)?;
            sent.write(at + 1);
        }
        Ok(())
    }

    /// Sends datagrams in order and waits for room, in one place in line and
    /// within one deadline for all, the backpressure timeout. The bytes are
    /// copied before this returns. `count` of the completion is how many went
    /// out, also when it fails.
    fn wt_session_send_datagrams(session: wt_session, queue: wt_cq, items: *const wt_bytes, count: usize, user_data: u64, op: Out<'_, wt_op>) {
        let session = get(session)?;
        // SAFETY: the header's contract for `items`.
        let items = unsafe { lent(items, count) }?;
        submit(queue, user_data, op, |_| {
            let sending = session.0.send_datagrams(&items);
            Ok(async move {
                let done = sending.await;
                let fault = done.code.map(|code| Box::new(WtError::from_wire(code).into()));
                Outcome { gift: Gift::None, count: done.sent.into(), fault }
            })
        })
    }

    /// Waits for a datagram and takes it with what else is there, up to `max`
    /// of them and 256. It gives a buffer with one item for each, or
    /// `WT_RESULT_END` once the session is over.
    fn wt_session_read_datagrams(session: wt_session, queue: wt_cq, max: u32, user_data: u64, op: Out<'_, wt_op>) {
        let session = get(session)?;
        batch(max as usize)?;
        submit(queue, user_data, op, |_| {
            let reading = session.0.read_datagrams(max);
            Ok(async move {
                let some = reading.await;
                some.map_or(Gift::End, |all| Gift::Buffer(received(all))).into()
            })
        })
    }

    /// Takes the datagrams that are there, up to `max` of them and 256.
    /// `WT_E_WOULD_BLOCK` if there are none.
    fn wt_session_try_read_datagrams(session: wt_session, max: u32, out: Out<'_, Option<Box<wt_buf>>>) {
        let out = required(out)?;
        out.write(None);
        let session = get(session)?;
        batch(max as usize)?;
        // A read that is dropped before it is done has taken nothing.
        let reading = std::pin::pin!(session.0.read_datagrams(max));
        match reading.poll(&mut Context::from_waker(Waker::noop())) {
            // The end is told to readers a moment after a close.
            Poll::Pending if session.0.is_closed() => Err(Fault::bare(WT_E_SESSION_CLOSED)),
            Poll::Pending => Err(Fault::bare(WT_E_WOULD_BLOCK)),
            Poll::Ready(None) => Err(Fault::bare(WT_E_SESSION_CLOSED)),
            Poll::Ready(Some(all)) => {
                out.write(Some(received(all)));
                Ok(())
            }
        }
    }
}
