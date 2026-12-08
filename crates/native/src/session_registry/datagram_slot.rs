//! Datagram byte-budget reservations and queued datagram slots.

use super::*;

/// Owns a datagram byte-budget reservation from the instant it is acquired.
///
/// Keeping this guard separate from the queued payload closes the teardown
/// window between reservation and channel-slot construction: every early exit
/// releases credit and wakes the correct session/server waiters.
#[must_use = "dropping the guard releases the datagram byte-budget reservation"]
pub struct DatagramReservation {
    session_metrics: Arc<SessionMetrics>,
    server_metrics: Arc<ServerMetrics>,
    datagram_capacity_notify: Arc<Notify>,
    reserved: u64,
}

impl DatagramReservation {
    pub fn new(
        session_metrics: Arc<SessionMetrics>,
        server_metrics: Arc<ServerMetrics>,
        datagram_capacity_notify: Arc<Notify>,
        reserved: u64,
    ) -> Self {
        Self {
            session_metrics,
            server_metrics,
            datagram_capacity_notify,
            reserved,
        }
    }

    pub fn into_slot(self, data: Vec<u8>) -> DatagramSlot {
        DatagramSlot {
            data: DatagramPayload::Owned(data),
            _reservation: self,
        }
    }

    /// Keep the transport-owned datagram buffer until a consumer actually
    /// reads it. The old ingress path copied every payload into a second
    /// `Vec<u8>` before enqueueing, which amplified allocator churn under a
    /// high-rate drain-all workload.
    ///
    /// Small payloads are copied out instead: a `wtransport::datagram::Datagram`
    /// holds the whole received QUIC datagram as `Bytes` and exposes the payload
    /// as a subslice of it, so queueing a 1-byte payload can pin a full-MTU
    /// allocation that the byte reservation never accounts for.
    pub fn into_transport_slot(self, data: wtransport::datagram::Datagram) -> DatagramSlot {
        if retains_transport_buffer(data.len()) {
            DatagramSlot {
                data: DatagramPayload::Transport(data),
                _reservation: self,
            }
        } else {
            DatagramSlot {
                data: DatagramPayload::Owned(data.to_vec()),
                _reservation: self,
            }
        }
    }
}

/// Assumed size of the QUIC datagram buffer a transport-owned payload pins.
///
/// `wtransport::datagram::Datagram` keeps the full received datagram and does
/// not expose its length (`payload()` only yields the subslice, and `Bytes`
/// hides the underlying allocation), so the retained size is not observable.
/// A standard 1500-byte Ethernet MTU is the practical worst case for a single
/// received QUIC datagram.
pub(super) const TRANSPORT_DATAGRAM_BACKING_ESTIMATE: usize = 1500;

/// Payload length at or above which the zero-copy path is kept.
///
/// At half the assumed backing size the unaccounted transport overhead is at
/// most 2x the reserved byte budget, which keeps `maxQueuedBytes*` meaningful
/// while leaving the high-throughput echo path (near-MTU datagrams) zero-copy.
pub(crate) const TRANSPORT_ZERO_COPY_MIN_PAYLOAD: usize = TRANSPORT_DATAGRAM_BACKING_ESTIMATE / 2;

/// Whether a queued payload of this size may keep the transport buffer alive.
pub(super) fn retains_transport_buffer(payload_len: usize) -> bool {
    payload_len >= TRANSPORT_ZERO_COPY_MIN_PAYLOAD
}

impl Drop for DatagramReservation {
    fn drop(&mut self) {
        if self.reserved > 0 {
            self.server_metrics.release_datagram_capacity(
                &self.session_metrics.queued_bytes,
                &self.datagram_capacity_notify,
                self.reserved,
            );
        }
    }
}

/// A queued datagram whose reservation is released on dequeue or teardown.
pub struct DatagramSlot {
    data: DatagramPayload,
    _reservation: DatagramReservation,
}

enum DatagramPayload {
    Owned(Vec<u8>),
    Transport(wtransport::datagram::Datagram),
}

impl DatagramSlot {
    pub fn new(
        data: Vec<u8>,
        session_metrics: Arc<SessionMetrics>,
        server_metrics: Arc<ServerMetrics>,
        datagram_capacity_notify: Arc<Notify>,
        reserved: u64,
    ) -> Self {
        DatagramReservation::new(
            session_metrics,
            server_metrics,
            datagram_capacity_notify,
            reserved,
        )
        .into_slot(data)
    }

    /// Move the payload out. The reservation is still released when the slot is
    /// dropped at the end of the caller's scope. A transport-retained payload
    /// leaves as the refcounted slice it arrived as; the napi arraybuffer copy
    /// downstream is the only copy it ever pays.
    pub fn take(mut self) -> bytes::Bytes {
        match std::mem::replace(&mut self.data, DatagramPayload::Owned(Vec::new())) {
            DatagramPayload::Owned(data) => bytes::Bytes::from(data),
            DatagramPayload::Transport(data) => data.payload(),
        }
    }

    /// Consume the slot without materializing a payload for a black-hole
    /// consumer. Dropping the slot still releases the reserved byte budget.
    pub fn discard(self) {}
}
