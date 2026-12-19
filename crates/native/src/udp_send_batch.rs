//! Cross-connection UDP send batching for the server endpoint.
//!
//! quinn sends every transmit from the connection driver that produced it:
//! one `sendmsg` per connection per transmit, because GSO only batches
//! segments bound for one destination. At 40k sessions on c-48 that was
//! ~200k `sendmsg` calls per second per box for snapshots alone, issued from
//! the shared worker pool, while the two other levers tried on that rig
//! (pacing, r102; thinner ACKs, r103) both made the ack tail worse. This
//! module attacks the syscall count instead: connection drivers hand their
//! transmits to a per-socket ring, and one flusher thread per socket drains
//! the ring with `sendmmsg`, up to `configured_batch` datagrams per call.
//!
//! Contract with quinn (`AsyncUdpSocket::try_send`): the driver treats any
//! error other than `WouldBlock` as fatal for the connection, and `WouldBlock`
//! as "poll writable and retry". The ring holds one batch; when it is full
//! this wrapper returns `WouldBlock` and the driver parks on the socket's
//! poller until the flusher has drained. That is deliberate backpressure: a
//! parked driver builds its next transmit from everything that queued
//! meanwhile, so packets leave fuller. The first cut of this module returned
//! `Ok` unconditionally and dropped on a full ring; at 2875 sessions on the
//! home rig that sent 12% more packets for the same frames and cost 4.6%
//! more CPU, because a driver whose sends never block packs nothing.
//! The single flusher preserves ring order. The experimental peer hint can
//! bypass queued output; it has no connection or ACK identity and must never
//! change the ring-full readiness predicate.
//! Accepted output remains owned until kernel acceptance or a sticky terminal
//! error. The historical `WEBTRANSPORT_NATIVE_UDP_SEND_EAGAIN_MODE=drop`
//! setting is rejected by this path; unset, empty, or `wait` retains the
//! scheduling above. Shutdown publishes cancellation before releasing output.
//!
//! `WEBTRANSPORT_NATIVE_UDP_SEND_BATCH` selects the batch size (2..=1024);
//! unset or 0 leaves the socket untouched, byte-for-byte today's behaviour.
//! `WEBTRANSPORT_NATIVE_UDP_SEND_BATCH_WAIT_US` (0..=5000, default 0) is how
//! long the flusher waits for a batch to fill before sending what it has. The
//! backpressure is what buys the packing, not the wait: at 2875 sessions the
//! 250 us wait and no wait both cut ack p99 from 26.6 to 8.5 ms, and no wait
//! did it with less CPU and a cleaner ingest, so the default is 0.
//! Linux only for the batched path; elsewhere the flusher sends one at a time
//! through quinn-udp's fallible send primitive and counts each fallback.

use std::collections::BTreeMap;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use crate::send_path_diagnostics::{Component, GaugeKind, Interval, IntervalKind, Reservation};
use wtransport::quinn::udp::{EcnCodepoint, RecvMeta, Transmit};
use wtransport::quinn::{AsyncUdpSocket, UdpPoller};

const MIN_BATCH: usize = 2;
const MAX_BATCH: usize = 1024;
const DEFAULT_WAIT_US: u64 = 0;
const MAX_WAIT_US: u64 = 5000;
// Quinn 0.11.11 caps one connection-driver transmit at ten UDP segments;
// its protocol MTU is u16. Bound bytes before copying, including GSO buffers.
const MAX_TRANSMIT_BYTES: usize = 10 * u16::MAX as usize;
const CONTROL_POLL: Duration = Duration::from_millis(100);
// Linux EIO. libc exposes the value on every supported target, but this
// helper is also compiled by non-Linux unit tests where libc is not imported.
#[cfg(any(target_os = "linux", test))]
const EIO_RAW_OS_ERROR: i32 = 5;
/// A datagram larger than the path or the socket allows. quinn's MTU probes
/// meet it, and quinn-udp counts it as a lost packet, not a failed socket.
#[cfg(unix)]
const EMSGSIZE_RAW_OS_ERROR: i32 = libc::EMSGSIZE;
#[cfg(windows)]
const EMSGSIZE_RAW_OS_ERROR: i32 = 10040; // WSAEMSGSIZE

fn is_oversized(error: &io::Error) -> bool {
    error.raw_os_error() == Some(EMSGSIZE_RAW_OS_ERROR)
}

/// Kernel buffers exhausted for the moment.
#[cfg(unix)]
const ENOBUFS_RAW_OS_ERROR: i32 = libc::ENOBUFS;
#[cfg(windows)]
const ENOBUFS_RAW_OS_ERROR: i32 = 10055; // WSAENOBUFS

/// A packet filter refused this datagram (an iptables or nftables REJECT, a
/// BPF cgroup hook): Linux reports EPERM, Windows WSAEACCES.
#[cfg(unix)]
const EPERM_RAW_OS_ERROR: i32 = libc::EPERM;
#[cfg(windows)]
const EPERM_RAW_OS_ERROR: i32 = 10013; // WSAEACCES

/// The kernel would not take this datagram's arguments (a source address or
/// control message the route rejects). A GSO batch refused this way goes to
/// the one-at-a-time fallback first; EINVAL there drops only that segment.
#[cfg(unix)]
const EINVAL_RAW_OS_ERROR: i32 = libc::EINVAL;
#[cfg(windows)]
const EINVAL_RAW_OS_ERROR: i32 = 10022; // WSAEINVAL

/// A refusal that says nothing about the socket: buffer pressure, a peer or
/// route an ICMP error reported unreachable, a packet filter, or arguments
/// the kernel would not take for this one datagram. quinn-udp logs these and
/// treats the packet as lost; retransmission and timeouts recover it. Every
/// other error still ends the endpoint.
fn is_transient(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(ENOBUFS_RAW_OS_ERROR | EPERM_RAW_OS_ERROR | EINVAL_RAW_OS_ERROR)
    ) || matches!(
        error.kind(),
        io::ErrorKind::ConnectionRefused
            | io::ErrorKind::HostUnreachable
            | io::ErrorKind::NetworkUnreachable
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SendEagainMode {
    Wait,
    Drop,
}

impl SendEagainMode {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Wait => "wait",
            Self::Drop => "drop",
        }
    }
}

pub(crate) fn parse_eagain_mode(raw: Option<&str>) -> Result<SendEagainMode, String> {
    match raw.map(str::trim) {
        None | Some("") | Some("wait") => Ok(SendEagainMode::Wait),
        Some("drop") => Ok(SendEagainMode::Drop),
        Some(text) => Err(format!(
            "WEBTRANSPORT_NATIVE_UDP_SEND_EAGAIN_MODE must be wait or drop, got '{text}'"
        )),
    }
}

fn validate_batch_eagain_mode(batch: Option<usize>, mode: SendEagainMode) -> Result<(), String> {
    if batch.is_some() && mode != SendEagainMode::Wait {
        return Err("WEBTRANSPORT_NATIVE_UDP_SEND_EAGAIN_MODE must be wait when WEBTRANSPORT_NATIVE_UDP_SEND_BATCH is enabled, got 'drop'".to_string());
    }
    Ok(())
}

pub(crate) fn configured_eagain_mode() -> SendEagainMode {
    static RESOLVED: OnceLock<SendEagainMode> = OnceLock::new();
    *RESOLVED.get_or_init(|| {
        match parse_eagain_mode(
            std::env::var("WEBTRANSPORT_NATIVE_UDP_SEND_EAGAIN_MODE")
                .ok()
                .as_deref(),
        ) {
            Ok(value) => value,
            Err(message) => {
                crate::warn_invalid_knob(&message, "wait");
                SendEagainMode::Wait
            }
        }
    })
}

/// Parse `WEBTRANSPORT_NATIVE_UDP_SEND_BATCH`: unset, empty or `0` means off;
/// `2..=1024` is a batch size; anything else is an error the caller reports
/// once and replaces with the default (off), like the other campaign knobs.
pub(crate) fn parse_batch(raw: Option<&str>) -> Result<Option<usize>, String> {
    match raw.map(str::trim) {
        None | Some("") | Some("0") => Ok(None),
        Some(text) => match text.parse::<usize>() {
            Ok(n) if (MIN_BATCH..=MAX_BATCH).contains(&n) => Ok(Some(n)),
            _ => Err(format!(
                "WEBTRANSPORT_NATIVE_UDP_SEND_BATCH must be 0 or {MIN_BATCH}..={MAX_BATCH}, got '{text}'"
            )),
        },
    }
}

/// Parse `WEBTRANSPORT_NATIVE_UDP_SEND_BATCH_WAIT_US`: unset or empty is the
/// default; `0..=5000` microseconds otherwise.
pub(crate) fn parse_wait(raw: Option<&str>) -> Result<Duration, String> {
    match raw.map(str::trim) {
        None | Some("") => Ok(Duration::from_micros(DEFAULT_WAIT_US)),
        Some(text) => match text.parse::<u64>() {
            Ok(n) if n <= MAX_WAIT_US => Ok(Duration::from_micros(n)),
            _ => Err(format!(
                "WEBTRANSPORT_NATIVE_UDP_SEND_BATCH_WAIT_US must be 0..={MAX_WAIT_US}, got '{text}'"
            )),
        },
    }
}

fn configured_wait() -> Duration {
    static RESOLVED: OnceLock<Duration> = OnceLock::new();
    *RESOLVED.get_or_init(|| {
        match parse_wait(
            std::env::var("WEBTRANSPORT_NATIVE_UDP_SEND_BATCH_WAIT_US")
                .ok()
                .as_deref(),
        ) {
            Ok(value) => value,
            Err(message) => {
                crate::warn_invalid_knob(&message, &format!("{DEFAULT_WAIT_US}"));
                Duration::from_micros(DEFAULT_WAIT_US)
            }
        }
    })
}

/// The batch size this process resolved, once, so the socket wrapper and the
/// `serverUdpSendBatch` getter can never disagree.
pub(crate) fn configured_batch() -> Option<usize> {
    static RESOLVED: OnceLock<Option<usize>> = OnceLock::new();
    *RESOLVED.get_or_init(|| {
        match parse_batch(
            std::env::var("WEBTRANSPORT_NATIVE_UDP_SEND_BATCH")
                .ok()
                .as_deref(),
        ) {
            Ok(value) => value,
            Err(message) => {
                crate::warn_invalid_knob(&message, "0");
                None
            }
        }
    })
}

/// Refuse an unsupported combination before starting the endpoint. Malformed
/// individual environment knobs warn once and fall back to their defaults;
/// this known combination uses the server's recoverable startup-error path.
pub(crate) fn validate_configured_output_mode() -> Result<(), String> {
    let batch = configured_batch();
    if batch.is_some() {
        validate_batch_eagain_mode(batch, configured_eagain_mode())
    } else {
        // Batch 0 leaves the stock socket untouched and preserves legacy mode
        // parsing for archived campaign receipts/getters.
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Stats {
    pub calls: u64,
    pub messages: u64,
    pub fallback: u64,
    pub blocked: u64,
    pub dropped: u64,
    pub congestion_dropped: u64,
    pub errors: u64,
    pub max_batch: u64,
    /// Datagrams the kernel refused as too large, skipped rather than sent.
    pub oversized: u64,
    /// Datagrams refused by a transient error (`is_transient`), skipped.
    pub transient_dropped: u64,
}

static CALLS: AtomicU64 = AtomicU64::new(0);
static MESSAGES: AtomicU64 = AtomicU64::new(0);
static FALLBACK: AtomicU64 = AtomicU64::new(0);
static BLOCKED: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);
static CONGESTION_DROPPED: AtomicU64 = AtomicU64::new(0);
static ERRORS: AtomicU64 = AtomicU64::new(0);
static MAX_BATCH_SEEN: AtomicU64 = AtomicU64::new(0);
static OVERSIZED: AtomicU64 = AtomicU64::new(0);
static TRANSIENT_DROPPED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn stats() -> Stats {
    Stats {
        calls: CALLS.load(Ordering::Relaxed),
        messages: MESSAGES.load(Ordering::Relaxed),
        fallback: FALLBACK.load(Ordering::Relaxed),
        blocked: BLOCKED.load(Ordering::Relaxed),
        dropped: DROPPED.load(Ordering::Relaxed),
        congestion_dropped: CONGESTION_DROPPED.load(Ordering::Relaxed),
        errors: ERRORS.load(Ordering::Relaxed),
        max_batch: MAX_BATCH_SEEN.load(Ordering::Relaxed),
        oversized: OVERSIZED.load(Ordering::Relaxed),
        transient_dropped: TRANSIENT_DROPPED.load(Ordering::Relaxed),
    }
}

mod backpressure;
mod driver;
mod flusher;
#[cfg(target_os = "linux")]
mod linux;
mod priority;
mod socket;
mod transmit;

use backpressure::{Backpressure, RingPoller};
use driver::StoredError;
#[cfg(any(target_os = "linux", test))]
use driver::{SendBatchOutcome, drive_send_batch};
#[cfg(all(test, not(target_os = "linux")))]
use flusher::flush;
use flusher::flusher_loop;
#[cfg(target_os = "linux")]
use flusher::send_one_fallback;
#[cfg(test)]
use flusher::{drive_fallback, run_flusher};
#[cfg(target_os = "linux")]
use linux::{flush, try_send_priority, wait_writable};
#[cfg(not(target_os = "linux"))]
use priority::try_send_priority;
#[cfg(any(target_os = "linux", test))]
use priority::{PrioritySend, classify_priority_send};
use priority::{RingEnqueue, dispatch_priority_or_ring};
pub(crate) use socket::BatchedUdpSocket;
pub(crate) use transmit::{BatchedRuntime, OwnedTransmit, wrap};
use transmit::{OutputBudget, QueuedTransmit};

#[cfg(test)]
#[path = "udp_send_batch_tests.rs"]
mod tests;
