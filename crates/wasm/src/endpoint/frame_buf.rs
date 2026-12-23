//! Receive buffer that H3 frame parsers consume from the front.

use std::ops::Deref;

/// Bytes received on a stream and not yet parsed. Reads see only the unread
/// bytes. `consume` moves a cursor and compacts only once the consumed prefix
/// is at least as long as what remains, so parsing a buffer of tiny frames
/// costs O(bytes), not O(frames x bytes) as a front drain per frame did, and
/// consumed bytes are gone on every exit path without an explicit drain.
#[derive(Default, Clone)]
pub(super) struct FrameBuf {
    data: Vec<u8>,
    start: usize,
}

impl FrameBuf {
    pub(super) fn extend_from_slice(&mut self, bytes: &[u8]) {
        self.data.extend_from_slice(bytes);
    }

    /// Drop the first `n` unread bytes.
    pub(super) fn consume(&mut self, n: usize) {
        debug_assert!(n <= self.len(), "consumed past the unread bytes");
        self.start += n.min(self.len());
        if self.start == self.data.len() {
            self.clear();
        } else if self.start >= self.data.len() - self.start {
            self.data.drain(..self.start);
            self.start = 0;
        }
    }

    /// The unread bytes, leaving the buffer empty.
    pub(super) fn take_unread(&mut self) -> Vec<u8> {
        let mut data = std::mem::take(&mut self.data);
        data.drain(..std::mem::take(&mut self.start));
        data
    }

    pub(super) fn clear(&mut self) {
        self.data.clear();
        self.start = 0;
    }
}

impl Deref for FrameBuf {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.data[self.start..]
    }
}

impl From<Vec<u8>> for FrameBuf {
    fn from(data: Vec<u8>) -> Self {
        Self { data, start: 0 }
    }
}

impl std::fmt::Debug for FrameBuf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

impl<T: AsRef<[u8]> + ?Sized> PartialEq<T> for FrameBuf {
    fn eq(&self, other: &T) -> bool {
        **self == *other.as_ref()
    }
}

#[cfg(test)]
impl FrameBuf {
    /// Bytes held, consumed prefix included.
    pub(super) fn held(&self) -> usize {
        self.data.len()
    }
}

#[cfg(test)]
#[path = "frame_buf_tests.rs"]
mod tests;
