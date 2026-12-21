//! Shared native QUIC memory policy.
//!
//! The application byte governors and QUIC transport windows are related, but
//! they are not interchangeable.  This module owns the bounded arithmetic and
//! exposes a snapshot that can be applied to both native endpoints without
//! reaching into Quinn's private configuration fields.

use crate::limits::Limits;
use wtransport::quinn::VarInt;

pub(crate) const DATAGRAM_CHANNEL_CAPACITY_CEILING: usize = 2048;
pub(crate) const H1B_DATAGRAM_SEND_BUFFER_BYTES: usize = 64 * 1024;
/// Per-connection cap on buffered inbound datagrams: at 30k sessions the 64 KiB
/// cap dropped the oldest datagrams under read-task contention.
pub(crate) const H1B_DATAGRAM_RECEIVE_BUFFER_BYTES: usize = 256 * 1024;

/// A QUIC flow-control window, clamped once to `1..=VarInt::MAX`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct QuicWindow(VarInt);

impl QuicWindow {
    pub(crate) fn clamped(value: u64) -> Self {
        // from_u64 refuses exactly the values above VarInt::MAX, so the
        // fallback is the upper clamp.
        Self(VarInt::from_u64(value.max(1)).unwrap_or(VarInt::MAX))
    }

    pub(crate) fn get(self) -> u64 {
        self.0.into_inner()
    }

    pub(crate) fn varint(self) -> VarInt {
        self.0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct TransportMemoryPolicy {
    /// Maximum peer bytes advertised for one incoming stream.
    pub(crate) stream_receive_window: QuicWindow,
    /// Maximum peer bytes advertised across all incoming streams.
    pub(crate) receive_window: QuicWindow,
    /// Maximum unacknowledged outgoing stream bytes.
    pub(crate) send_window: QuicWindow,
    /// H1b-owned transport datagram setting. `None` means keep Quinn's default.
    pub(crate) datagram_receive_buffer_size: Option<usize>,
    /// H1b-owned transport datagram setting. `None` means keep Quinn's default.
    pub(crate) datagram_send_buffer_size: Option<usize>,
    /// H2-owned native channel capacity, derived here but applied separately.
    pub(crate) datagram_channel_capacity: usize,
}

impl TransportMemoryPolicy {
    pub(crate) fn from_limits(limits: &Limits) -> Self {
        let max_datagram_size = (limits.max_datagram_size as u64).max(1);
        // An explicit window replaces the governor-derived one and nothing
        // else: the byte governors, and with them the datagram channel below,
        // keep whatever the caller configured. The payload floor still applies
        // so a window can never be smaller than one datagram.
        let stream_receive_window = QuicWindow::clamped(
            limits
                .stream_receive_window
                .unwrap_or(limits.max_queued_bytes_per_stream)
                .max(max_datagram_size),
        );
        // With only the stream window set, the connection windows still rise to
        // cover one stream — the invariant the derived path has always held.
        let session_window = limits
            .max_queued_bytes_per_session
            .max(stream_receive_window.get());
        let receive_window = QuicWindow::clamped(limits.receive_window.unwrap_or(session_window));
        let send_window = QuicWindow::clamped(limits.send_window.unwrap_or(session_window));
        let datagram_channel_capacity = ceil_div(
            limits.max_queued_bytes_per_session.max(1),
            max_datagram_size,
        )
        .clamp(1, DATAGRAM_CHANNEL_CAPACITY_CEILING as u64)
            as usize;

        Self {
            stream_receive_window,
            receive_window,
            send_window,
            datagram_receive_buffer_size: None,
            datagram_send_buffer_size: None,
            datagram_channel_capacity,
        }
    }

    pub(crate) fn with_datagram_buffers(
        self,
        limits: &Limits,
        receive_buffer_size: usize,
        send_buffer_size: usize,
    ) -> Self {
        let payload_floor = limits.max_datagram_size.max(1);
        Self {
            datagram_receive_buffer_size: Some(receive_buffer_size.max(payload_floor)),
            datagram_send_buffer_size: Some(send_buffer_size.max(payload_floor)),
            ..self
        }
    }

    pub(crate) fn with_h1b_datagram_buffers(self, limits: &Limits) -> Self {
        self.with_datagram_buffers(
            limits,
            H1B_DATAGRAM_RECEIVE_BUFFER_BYTES,
            H1B_DATAGRAM_SEND_BUFFER_BYTES,
        )
    }

    pub(crate) fn apply_datagram_buffers(
        &self,
        config: &mut wtransport::config::QuicTransportConfig,
    ) {
        if let Some(receive) = self.datagram_receive_buffer_size {
            config.datagram_receive_buffer_size(Some(receive));
        }
        if let Some(send) = self.datagram_send_buffer_size {
            config.datagram_send_buffer_size(send);
        }
    }

    pub(crate) fn apply_flow_control(&self, config: &mut wtransport::config::QuicTransportConfig) {
        config
            .stream_receive_window(self.stream_receive_window.varint())
            .receive_window(self.receive_window.varint())
            .send_window(self.send_window.get());
    }
}

fn ceil_div(numerator: u64, denominator: u64) -> u64 {
    debug_assert!(denominator > 0);
    let quotient = numerator / denominator;
    quotient + u64::from(!numerator.is_multiple_of(denominator))
}

#[cfg(test)]
#[path = "transport_memory_tests.rs"]
mod tests;
