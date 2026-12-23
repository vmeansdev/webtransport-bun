//! `wt_buf`: received bytes the application holds until it releases them.

use crate::fault::Fault;
use crate::raw::{Out, export};
use webtransport_core::client_stream::{CoalescedChunks, StreamChunk};
use webtransport_core::session_handle::ReceivedDatagram;

/// Received data, in one or more items. Its bytes count against the session's
/// receive budget until it is released, so holding many buffers makes the
/// session drop datagrams or slow the peer down.
pub struct wt_buf(Held);

pub(crate) enum Held {
    Datagrams(Vec<ReceivedDatagram>),
    Chunks(CoalescedChunks),
    Texts(Vec<String>),
}

impl wt_buf {
    pub(crate) fn new(held: Held) -> Self {
        Self(held)
    }

    fn len(&self) -> usize {
        match &self.0 {
            Held::Datagrams(all) => all.len(),
            Held::Chunks(chunks) => chunks.chunks().len(),
            Held::Texts(texts) => texts.len(),
        }
    }

    fn size(&self) -> usize {
        let items = (0..self.len()).filter_map(|i| self.item(i));
        items.map(<[u8]>::len).sum()
    }

    fn item(&self, index: usize) -> Option<&[u8]> {
        match &self.0 {
            Held::Datagrams(all) => all.get(index).map(AsRef::as_ref),
            Held::Chunks(chunks) => chunks.chunks().get(index).map(StreamChunk::as_bytes),
            Held::Texts(texts) => texts.get(index).map(String::as_bytes),
        }
    }
}

export! {
    /// The number of items: datagrams, texts, or pieces of a stream in order.
    fn wt_buf_count(buf: Option<&wt_buf>) -> usize {
        buf.map_or(0, wt_buf::len)
    }

    /// The bytes of one item, valid until the buffer is released. Null with
    /// length 0 past the last item.
    fn wt_buf_item(buf: Option<&wt_buf>, index: usize, len: Out<'_, usize>) -> *const u8 {
        let item = buf.and_then(|buf| buf.item(index));
        if let Some(len) = len {
            len.write(item.map_or(0, <[u8]>::len));
        }
        item.map_or(std::ptr::null(), <[u8]>::as_ptr)
    }

    /// The bytes of all items together.
    fn wt_buf_size(buf: Option<&wt_buf>) -> usize {
        buf.map_or(0, wt_buf::size)
    }

    /// Copies all items one after another into `to`, which has room for
    /// `capacity` bytes. Refused, with nothing copied, if that is too little.
    fn wt_buf_copy(buf: Option<&wt_buf>, to: *mut u8, capacity: usize) {
        let buf = buf.ok_or_else(|| Fault::invalid("the buffer is null"))?;
        if to.is_null() || capacity < buf.size() {
            return Err(Fault::invalid("the buffer does not fit"));
        }
        let mut at = 0;
        for item in (0..buf.len()).filter_map(|i| buf.item(i)) {
            // SAFETY: `at` stays below the size checked above.
            let to = unsafe { to.add(at) };
            // SAFETY: `to` has room for every item, as checked above, and is
            // the caller's own memory, which no received byte lies in.
            unsafe { std::ptr::copy_nonoverlapping(item.as_ptr(), to, item.len()) };
            at += item.len();
        }
        Ok(())
    }

    /// Releases a buffer. Null is fine.
    fn wt_buf_release(buf: Option<Box<wt_buf>>) -> () {
        drop(buf);
    }
}
