//! Per-server datagram reflector: match a datagram by byte ranges and answer
//! it in native with a rewritten copy of its first bytes. Protocol-agnostic;
//! the caller expresses its stamp layout as a rule.
//!
//! Matching and reply building still happen on the connection's read task, but
//! the send itself is handed to a single process-wide sender thread through a
//! bounded queue. That keeps a slow `send_datagram` from lengthening the read
//! task, which at 30k sessions let quinn's per-connection receive buffer
//! overflow and silently drop the oldest inbound datagrams.

use napi_derive::napi;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

pub const MAX_REPLY_LENGTH: u32 = 1200;
pub const MAX_MATCHES: usize = 8;
pub const MAX_OPS: usize = 16;
const PRIORITY_CAPACITY: usize = 50_000;
const PRIORITY_TTL: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReflectRingBypassMode {
    Off,
    On,
}

impl ReflectRingBypassMode {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::On => "on",
        }
    }
}

pub(crate) fn parse_ring_bypass_mode(raw: Option<&str>) -> Result<ReflectRingBypassMode, String> {
    match raw.map(str::trim) {
        None | Some("") | Some("0") => Ok(ReflectRingBypassMode::Off),
        Some("1") => Ok(ReflectRingBypassMode::On),
        Some(text) => Err(format!(
            "WEBTRANSPORT_NATIVE_REFLECT_RING_BYPASS must be 0 or 1, got '{text}'"
        )),
    }
}

pub(crate) fn configured_ring_bypass_mode() -> ReflectRingBypassMode {
    static RESOLVED: OnceLock<ReflectRingBypassMode> = OnceLock::new();
    *RESOLVED.get_or_init(|| {
        match parse_ring_bypass_mode(
            std::env::var("WEBTRANSPORT_NATIVE_REFLECT_RING_BYPASS")
                .ok()
                .as_deref(),
        ) {
            Ok(value) => value,
            Err(message) => {
                crate::warn_invalid_knob(&message, "0");
                ReflectRingBypassMode::Off
            }
        }
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PriorityMark {
    Inserted,
    Refreshed,
    Refused,
}

struct PriorityRegistry {
    peers: HashMap<SocketAddr, Instant>,
    /// At or before every live mark, so a full registry can skip the scan
    /// while no mark can have expired. Removals leave it lower than needed.
    oldest_mark: Option<Instant>,
    capacity: usize,
    ttl: Duration,
    expired: u64,
    #[cfg(test)]
    prunes: u64,
}

impl PriorityRegistry {
    fn new(capacity: usize, ttl: Duration) -> Self {
        Self {
            peers: HashMap::with_capacity(capacity.min(1024)),
            oldest_mark: None,
            capacity,
            ttl,
            expired: 0,
            #[cfg(test)]
            prunes: 0,
        }
    }

    fn prune_expired(&mut self, now: Instant) {
        #[cfg(test)]
        {
            self.prunes += 1;
        }
        let before = self.peers.len();
        let mut oldest = None::<Instant>;
        self.peers.retain(|_, marked_at| {
            let keep = now.duration_since(*marked_at) <= self.ttl;
            if keep {
                oldest = Some(oldest.map_or(*marked_at, |t| t.min(*marked_at)));
            }
            keep
        });
        self.oldest_mark = oldest;
        self.expired += (before - self.peers.len()) as u64;
    }

    fn can_have_expired(&self, now: Instant) -> bool {
        self.oldest_mark
            .is_some_and(|oldest| now.duration_since(oldest) > self.ttl)
    }

    /// Callers read the clock before taking the lock, so `now` can be
    /// earlier than a mark already stored.
    fn note_mark(&mut self, now: Instant) {
        self.oldest_mark = Some(self.oldest_mark.map_or(now, |t| t.min(now)));
    }

    fn mark_at(&mut self, peer: SocketAddr, now: Instant) -> PriorityMark {
        if let Some(marked_at) = self.peers.get_mut(&peer) {
            *marked_at = now;
            self.note_mark(now);
            return PriorityMark::Refreshed;
        }
        if self.peers.len() >= self.capacity && self.can_have_expired(now) {
            self.prune_expired(now);
        }
        if self.peers.len() >= self.capacity {
            return PriorityMark::Refused;
        }
        self.peers.insert(peer, now);
        self.note_mark(now);
        PriorityMark::Inserted
    }

    fn take_at(&mut self, peer: SocketAddr, now: Instant) -> bool {
        match self.peers.remove(&peer) {
            Some(marked_at) if now.duration_since(marked_at) <= self.ttl => true,
            Some(_) => {
                self.expired += 1;
                false
            }
            None => false,
        }
    }

    fn restore_at(&mut self, peer: SocketAddr, now: Instant) -> PriorityMark {
        self.mark_at(peer, now)
    }

    fn cancel(&mut self, peer: SocketAddr) {
        self.peers.remove(&peer);
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct RingBypassStats {
    pub marked: u64,
    pub refreshed: u64,
    pub refused: u64,
    pub expired: u64,
    pub bypassed: u64,
    pub direct_blocked: u64,
    pub direct_errors: u64,
    pub gso_fallback: u64,
}

static PRIORITY_MARKED: AtomicU64 = AtomicU64::new(0);
static PRIORITY_REFRESHED: AtomicU64 = AtomicU64::new(0);
static PRIORITY_REFUSED: AtomicU64 = AtomicU64::new(0);
static PRIORITY_BYPASSED: AtomicU64 = AtomicU64::new(0);
static PRIORITY_DIRECT_BLOCKED: AtomicU64 = AtomicU64::new(0);
static PRIORITY_DIRECT_ERRORS: AtomicU64 = AtomicU64::new(0);
static PRIORITY_GSO_FALLBACK: AtomicU64 = AtomicU64::new(0);

static REGISTRY: OnceLock<Mutex<PriorityRegistry>> = OnceLock::new();

fn priority_registry() -> &'static Mutex<PriorityRegistry> {
    REGISTRY.get_or_init(|| Mutex::new(PriorityRegistry::new(PRIORITY_CAPACITY, PRIORITY_TTL)))
}

pub(crate) fn mark_ring_bypass(peer: SocketAddr) {
    if configured_ring_bypass_mode() == ReflectRingBypassMode::Off {
        return;
    }
    let outcome = priority_registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .mark_at(peer, Instant::now());
    match outcome {
        PriorityMark::Inserted => PRIORITY_MARKED.fetch_add(1, Ordering::Relaxed),
        PriorityMark::Refreshed => PRIORITY_REFRESHED.fetch_add(1, Ordering::Relaxed),
        PriorityMark::Refused => PRIORITY_REFUSED.fetch_add(1, Ordering::Relaxed),
    };
}

pub(crate) fn take_ring_bypass(peer: SocketAddr) -> bool {
    configured_ring_bypass_mode() == ReflectRingBypassMode::On
        && priority_registry()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take_at(peer, Instant::now())
}

pub(crate) fn restore_ring_bypass(peer: SocketAddr) {
    let _ = priority_registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .restore_at(peer, Instant::now());
}

pub(crate) fn cancel_ring_bypass(peer: SocketAddr) {
    if configured_ring_bypass_mode() == ReflectRingBypassMode::Off {
        return;
    }
    priority_registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .cancel(peer);
}

pub(crate) fn record_ring_bypassed() {
    PRIORITY_BYPASSED.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn record_ring_direct_blocked() {
    PRIORITY_DIRECT_BLOCKED.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn record_ring_direct_error() {
    PRIORITY_DIRECT_ERRORS.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn record_ring_gso_fallback() {
    PRIORITY_GSO_FALLBACK.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn ring_bypass_stats() -> RingBypassStats {
    let expired = REGISTRY.get().map_or(0, |registry| {
        registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .expired
    });
    RingBypassStats {
        marked: PRIORITY_MARKED.load(Ordering::Relaxed),
        refreshed: PRIORITY_REFRESHED.load(Ordering::Relaxed),
        refused: PRIORITY_REFUSED.load(Ordering::Relaxed),
        expired,
        bypassed: PRIORITY_BYPASSED.load(Ordering::Relaxed),
        direct_blocked: PRIORITY_DIRECT_BLOCKED.load(Ordering::Relaxed),
        direct_errors: PRIORITY_DIRECT_ERRORS.load(Ordering::Relaxed),
        gso_fallback: PRIORITY_GSO_FALLBACK.load(Ordering::Relaxed),
    }
}

/// One equality check: the datagram bytes at `offset` must equal `bytes`.
mod queue;
mod rules;

#[cfg(test)]
use queue::ReflectQueue;
pub(crate) use queue::send_call_interval;
pub use queue::{
    ReflectJob, ReflectQueueError, any_installed, clear_owner, enqueue, rule_for, set_rule,
};
pub use rules::{
    CompiledRule, DatagramReflectorRuleInput, ReflectorMatchInput, ReflectorOpInput, RuleError,
    compile, monotonic_ns, reason_for,
};

#[cfg(test)]
#[path = "datagram_reflector_tests.rs"]
mod tests;
