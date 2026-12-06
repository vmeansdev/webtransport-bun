//! Atomic server metrics for Phase 4.3.1. Updated by wtransport accept/session logic.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::Notify;

use super::histogram::{self, LatencyHistogram};
use super::metrics::HistogramSnapshot;

/// Result of a global+session queued-bytes reservation.
///
/// Recv ingest maps `Global`/`Session` onto datagram drop reasons. The send
/// path treats both as “not reserved yet” and waits — it must not count as
/// `datagrams_dropped`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReserveQueuedBytes {
    Ok,
    Global,
    Session,
}

impl ReserveQueuedBytes {
    pub fn is_ok(self) -> bool {
        matches!(self, Self::Ok)
    }
}

/// Why one inbound datagram was dropped at ingest. Handshake/stream rate-limit
/// rejects use `rate_limited_count` only and must not appear here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatagramDropReason {
    RateLimited,
    TooLarge,
    QueueGlobal,
    QueueSession,
}

/// Why one reflected reply was refused by the transport.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReflectSendErrorReason {
    NotConnected,
    UnsupportedByPeer,
    TooLarge,
}

/// Logged once per server, on the first stream counted in `streams_abandoned`.
pub(crate) const ABANDONED_STREAM_WARNING: &str = "a stream was released by garbage collection: \
the application never read it to the end, stopped it or destroyed it, so it held a stream slot \
until then (counted in streamsAbandoned)";

#[derive(Default)]
pub struct ServerMetrics {
    pub sessions_active: AtomicU64,
    pub handshakes_in_flight: AtomicU64,
    pub streams_active: AtomicU64,
    pub session_tasks_active: AtomicU64,
    pub stream_tasks_active: AtomicU64,
    /// The endpoint accept loop, which lives as long as the server does. Kept
    /// separate so per-session drain checks are not permanently offset by it.
    /// Diagnostic-only by design: it is read into drain-timeout error strings
    /// but deliberately NOT exported on `MetricsSnapshot` — the idle gate is
    /// `spawn_tracked::server_task_count`, which already counts this task.
    pub accept_tasks_active: AtomicU64,
    pub datagrams_in: AtomicU64,
    pub datagrams_out: AtomicU64,
    pub datagrams_dropped: AtomicU64,
    pub datagrams_dropped_rate_limited: AtomicU64,
    pub datagrams_dropped_too_large: AtomicU64,
    pub datagrams_dropped_queue_global: AtomicU64,
    pub datagrams_dropped_queue_session: AtomicU64,
    pub datagrams_skipped_queue_full: AtomicU64,
    pub queued_bytes_global: AtomicU64,
    /// Stream bytes queued for sending, across sessions. Kept apart from
    /// `queued_bytes_global` so queued sends cannot starve receives; the
    /// snapshot reports the sum.
    pub queued_bytes_global_send: AtomicU64,
    pub backpressure_wait_count: AtomicU64,
    pub backpressure_timeout_count: AtomicU64,
    /// Datagram sends that could not be served synchronously and had to take
    /// the parking N-API path. Every one of those hands JavaScript a promise
    /// backed by a ThreadsafeFunction — a host event-loop reference — so this
    /// counter is how exposed a server is to that class, not a latency metric.
    pub datagram_sends_async: AtomicU64,
    /// Mirror (one-payload-to-many-sessions) calls this server has served.
    ///
    /// Deliberately not folded into `datagram_sends_async`: the mirror hands
    /// JavaScript no promise, and that counter's meaning is host-loop exposure.
    /// A new send path invisible to its own meter is the defect these two exist
    /// to avoid.
    pub datagram_mirror_calls: AtomicU64,
    /// Targets those calls *attempted*. Delivery is per-session `datagrams_out`,
    /// which the mirror increments exactly as every other send path does, so a
    /// mirrored datagram is indistinguishable from a looped one there.
    pub datagram_mirror_targets: AtomicU64,
    /// `sendDatagramMirrorPaced()` calls this server has served.
    ///
    /// Its own meter rather than a share of `datagram_mirror_calls`: the two
    /// paths report different things — one delivery, one admission — and a
    /// counter that summed them would name neither.
    pub datagram_mirror_paced_calls: AtomicU64,
    /// Targets those calls *offered to admission*, so
    /// `offered - pacer.admittedTargets` is the pacer's `refusedTargets`.
    /// Delivery stays per-session `datagrams_out`, as on every other send path.
    pub datagram_mirror_paced_targets: AtomicU64,
    /// Datagrams the per-server reflector matched, whatever the send did.
    pub datagram_reflect_hits: AtomicU64,
    /// Reflected replies quinn accepted. Delivery stays per-session `datagrams_out`.
    pub datagram_reflect_sent: AtomicU64,
    /// Reflected replies dropped because the sender-thread queue was full.
    pub datagram_reflect_queue_full: AtomicU64,
    /// Reflected replies quinn refused, total and by reason. Never retried:
    /// the receive task must not park on a send.
    pub datagram_reflect_send_errors: AtomicU64,
    pub datagram_reflect_send_not_connected: AtomicU64,
    pub datagram_reflect_send_unsupported: AtomicU64,
    pub datagram_reflect_send_too_large: AtomicU64,
    /// Receive-to-reflection duration for every match.
    pub datagram_reflect_hold: LatencyHistogram,
    /// Wakes datagram senders competing for this server instance's global byte budget.
    pub(crate) datagram_capacity_notify: Arc<Notify>,
    pub rate_limited_count: AtomicU64,
    pub limit_exceeded_count: AtomicU64,
    /// Streams whose slot came back only when the garbage collector finalised
    /// a stream the application never read to the end, stopped or destroyed.
    pub streams_abandoned: AtomicU64,
    /// Where the first abandoned-stream warning goes; set once at server start.
    // Weak, so this never keeps the log channel open past the server's close.
    abandoned_stream_log: std::sync::OnceLock<tokio::sync::mpsc::WeakSender<crate::LogEvent>>,
    /// Sessions the QUIC idle timeout ended — the peer stopped speaking and
    /// never came back.
    pub sessions_closed_by_idle: AtomicU64,
    /// Sessions this server ended itself on shutdown.
    pub sessions_closed_by_reap: AtomicU64,
    /// Sessions that ended with some other application close code — the peer
    /// closing, or a local close carrying a code. Kept so reaped-vs-lost is
    /// read against the rest of the classified closes, not against a total.
    pub sessions_closed_other: AtomicU64,
    pub handshake_histogram: LatencyHistogram,
    pub datagram_enqueue_histogram: LatencyHistogram,
    pub stream_open_histogram: LatencyHistogram,
}

impl ServerMetrics {
    /// Classify one session teardown by the close code the server observed.
    ///
    /// Reaped-vs-lost is the distinction the session-scale axis needs: a
    /// session this server ended on shutdown says nothing about delivery,
    /// while one the idle timeout ended says the peer stopped speaking.
    ///
    /// A teardown with no observed code is left unclassified rather than
    /// bucketed as "other": a locally closed connection carries no code on the
    /// error, and the reap path counts itself at the point it decides to reap.
    pub fn record_session_close(&self, code: Option<u32>) {
        let counter = match code {
            Some(crate::IDLE_TIMEOUT_CLOSE_CODE) => &self.sessions_closed_by_idle,
            Some(crate::SERVER_CLOSING_CLOSE_CODE) => &self.sessions_closed_by_reap,
            Some(_) => &self.sessions_closed_other,
            None => return,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    /// One session ended because this server is shutting down.
    pub fn record_session_reaped(&self) {
        self.sessions_closed_by_reap.fetch_add(1, Ordering::Relaxed);
    }

    pub fn try_acquire_handshake(&self, max: u64) -> bool {
        self.handshakes_in_flight
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                (current < max).then_some(current + 1)
            })
            .is_ok()
    }

    pub fn release_handshake(&self) {
        self.handshakes_in_flight
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                Some(current.saturating_sub(1))
            })
            .ok();
    }

    /// Try to reserve n bytes against global budget using compare-and-swap.
    pub fn try_reserve_queued_bytes(&self, n: u64, max: u64) -> bool {
        self.queued_bytes_global
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                current
                    .checked_add(n)
                    .and_then(|next| (next <= max).then_some(next))
            })
            .is_ok()
    }

    pub fn release_queued_bytes(&self, n: u64) {
        self.queued_bytes_global.fetch_sub(n, Ordering::Relaxed);
    }

    /// Whether the datagram receive loop should park until session capacity
    /// frees. A park is deferral, not denial: a budget that can NEVER hold a
    /// `min_next_bytes` datagram (session_max < min_next_bytes) must not park
    /// — no release could ever satisfy it and ingest would stall forever.
    /// Such sessions fall through to receive + actual-size reservation, where
    /// a genuinely oversized payload is rejected per datagram as before.
    pub fn session_queue_cannot_fit(
        session_queued: &std::sync::atomic::AtomicU64,
        session_max: u64,
        min_next_bytes: u64,
    ) -> bool {
        if min_next_bytes > session_max {
            return false;
        }
        session_queued
            .load(Ordering::Relaxed)
            .saturating_add(min_next_bytes)
            > session_max
    }

    /// Count one park of `receive_datagram` because session slack cannot fit
    /// `max_datagram_size`. Not a drop: nothing was pulled into the addon.
    pub fn record_datagram_skip_queue_full(&self) {
        self.datagrams_skipped_queue_full
            .fetch_add(1, Ordering::Relaxed);
    }

    /// Try to reserve n bytes against both global and per-session budget using CAS.
    pub fn try_reserve_queued_bytes_with_session(
        &self,
        session_queued: &std::sync::atomic::AtomicU64,
        n: u64,
        global_max: u64,
        session_max: u64,
    ) -> ReserveQueuedBytes {
        if !self.try_reserve_queued_bytes(n, global_max) {
            return ReserveQueuedBytes::Global;
        }
        let ok = session_queued
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                current
                    .checked_add(n)
                    .and_then(|next| (next <= session_max).then_some(next))
            })
            .is_ok();
        if !ok {
            self.release_queued_bytes(n);
            return ReserveQueuedBytes::Session;
        }
        ReserveQueuedBytes::Ok
    }

    /// Atomically reserve one active-stream slot against the global cap and
    /// the session's per-direction cap. Neither counter can exceed its cap
    /// under any interleaving; a refused session reservation rolls the global
    /// one back. A successful reservation is released by dropping the
    /// `StreamGuard::server` built for it.
    pub fn try_admit_stream_with_session(
        &self,
        session_counter: &AtomicU64,
        global_cap: u64,
        session_cap: u64,
    ) -> bool {
        let take = |counter: &AtomicU64, cap: u64| {
            counter
                .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                    (current < cap).then_some(current + 1)
                })
                .is_ok()
        };
        if !take(&self.streams_active, global_cap) {
            return false;
        }
        if !take(session_counter, session_cap) {
            self.streams_active.fetch_sub(1, Ordering::AcqRel);
            return false;
        }
        true
    }

    /// Route the abandoned-stream warning to the server's log callback.
    pub(crate) fn set_abandoned_stream_log(&self, tx: &tokio::sync::mpsc::Sender<crate::LogEvent>) {
        let _ = self.abandoned_stream_log.set(tx.downgrade());
    }

    /// Count a stream slot released by garbage collection, and warn on the
    /// first one: a leak in the application that the counter then tracks.
    pub fn record_stream_abandoned(&self) {
        if self.streams_abandoned.fetch_add(1, Ordering::Relaxed) != 0 {
            return;
        }
        // The text names no peer and no payload, so it is never redacted.
        crate::emit_log(
            &self
                .abandoned_stream_log
                .get()
                .and_then(tokio::sync::mpsc::WeakSender::upgrade),
            false,
            "warn",
            format_args!("{ABANDONED_STREAM_WARNING}"),
            None,
            None,
            None,
        );
    }

    /// Count one inbound datagram drop. Increments `datagrams_dropped` and the
    /// matching reason. Datagram rate-limit also bumps `rate_limited_count`.
    pub fn record_datagram_drop(&self, reason: DatagramDropReason) {
        self.datagrams_dropped.fetch_add(1, Ordering::Relaxed);
        match reason {
            DatagramDropReason::RateLimited => {
                self.datagrams_dropped_rate_limited
                    .fetch_add(1, Ordering::Relaxed);
                self.rate_limited_count.fetch_add(1, Ordering::Relaxed);
            }
            DatagramDropReason::TooLarge => {
                self.datagrams_dropped_too_large
                    .fetch_add(1, Ordering::Relaxed);
            }
            DatagramDropReason::QueueGlobal => {
                self.datagrams_dropped_queue_global
                    .fetch_add(1, Ordering::Relaxed);
            }
            DatagramDropReason::QueueSession => {
                self.datagrams_dropped_queue_session
                    .fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    pub fn record_reflect_send_error(&self, reason: ReflectSendErrorReason) {
        self.datagram_reflect_send_errors
            .fetch_add(1, Ordering::Relaxed);
        let counter = match reason {
            ReflectSendErrorReason::NotConnected => &self.datagram_reflect_send_not_connected,
            ReflectSendErrorReason::UnsupportedByPeer => &self.datagram_reflect_send_unsupported,
            ReflectSendErrorReason::TooLarge => &self.datagram_reflect_send_too_large,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    pub fn release_session_queued_bytes(
        session_queued: &std::sync::atomic::AtomicU64,
        metrics: &Self,
        n: u64,
    ) {
        session_queued.fetch_sub(n, Ordering::Relaxed);
        metrics.release_queued_bytes(n);
    }

    /// Release datagram queue credit and wake both the affected session and
    /// every session competing for this server instance's global budget.
    pub fn release_datagram_capacity(
        &self,
        session_queued: &std::sync::atomic::AtomicU64,
        session_notify: &Notify,
        n: u64,
    ) {
        Self::release_session_queued_bytes(session_queued, self, n);
        session_notify.notify_waiters();
        self.datagram_capacity_notify.notify_waiters();
    }

    pub(crate) fn snapshot(
        &self,
        tls_metrics: Option<crate::server_tls::ResolverMetricsSnapshot>,
    ) -> super::metrics::ServerMetricsSnapshot {
        use super::metrics::ServerMetricsSnapshot;
        let tls_metrics = tls_metrics.unwrap_or(crate::server_tls::ResolverMetricsSnapshot {
            sni_cert_selections: 0,
            default_cert_selections: 0,
            unknown_sni_rejected_count: 0,
        });
        let ring_bypass = crate::datagram_reflector::ring_bypass_stats();
        let snap = ServerMetricsSnapshot {
            now_ms: js_sys_timestamp(),
            sessions_active: self.sessions_active.load(Ordering::Relaxed) as u32,
            session_tasks_active: self.session_tasks_active.load(Ordering::Relaxed) as u32,
            stream_tasks_active: self.stream_tasks_active.load(Ordering::Relaxed) as u32,
            handshakes_in_flight: self.handshakes_in_flight.load(Ordering::Relaxed) as u32,
            streams_active: self.streams_active.load(Ordering::Relaxed) as u32,
            datagrams_in: self.datagrams_in.load(Ordering::Relaxed) as f64,
            datagrams_out: self.datagrams_out.load(Ordering::Relaxed) as f64,
            datagrams_dropped: self.datagrams_dropped.load(Ordering::Relaxed) as f64,
            datagrams_dropped_rate_limited: Some(
                self.datagrams_dropped_rate_limited.load(Ordering::Relaxed) as f64,
            ),
            datagrams_dropped_too_large: Some(
                self.datagrams_dropped_too_large.load(Ordering::Relaxed) as f64,
            ),
            datagrams_dropped_queue_global: Some(
                self.datagrams_dropped_queue_global.load(Ordering::Relaxed) as f64,
            ),
            datagrams_dropped_queue_session: Some(
                self.datagrams_dropped_queue_session.load(Ordering::Relaxed) as f64,
            ),
            datagrams_skipped_queue_full: Some(
                self.datagrams_skipped_queue_full.load(Ordering::Relaxed) as f64,
            ),
            queued_bytes_global: (self.queued_bytes_global.load(Ordering::Relaxed)
                + self.queued_bytes_global_send.load(Ordering::Relaxed))
                as f64,
            backpressure_wait_count: self.backpressure_wait_count.load(Ordering::Relaxed) as f64,
            backpressure_timeout_count: self.backpressure_timeout_count.load(Ordering::Relaxed)
                as f64,
            datagram_sends_async: Some(self.datagram_sends_async.load(Ordering::Relaxed) as f64),
            datagram_mirror_calls: Some(self.datagram_mirror_calls.load(Ordering::Relaxed) as f64),
            datagram_mirror_targets: Some(
                self.datagram_mirror_targets.load(Ordering::Relaxed) as f64
            ),
            datagram_mirror_paced_calls: Some(
                self.datagram_mirror_paced_calls.load(Ordering::Relaxed) as f64,
            ),
            datagram_mirror_paced_targets: Some(
                self.datagram_mirror_paced_targets.load(Ordering::Relaxed) as f64,
            ),
            mirror_reports_dropped: Some(crate::egress_pacer::reports_dropped() as f64),
            datagram_reflect_hits: Some(self.datagram_reflect_hits.load(Ordering::Relaxed) as f64),
            datagram_reflect_sent: Some(self.datagram_reflect_sent.load(Ordering::Relaxed) as f64),
            datagram_reflect_queue_full: Some(
                self.datagram_reflect_queue_full.load(Ordering::Relaxed) as f64,
            ),
            datagram_reflect_send_errors: Some(
                self.datagram_reflect_send_errors.load(Ordering::Relaxed) as f64,
            ),
            datagram_reflect_ring_bypass_marked: Some(ring_bypass.marked as f64),
            datagram_reflect_ring_bypass_refreshed: Some(ring_bypass.refreshed as f64),
            datagram_reflect_ring_bypass_refused: Some(ring_bypass.refused as f64),
            datagram_reflect_ring_bypass_expired: Some(ring_bypass.expired as f64),
            datagram_reflect_ring_bypassed: Some(ring_bypass.bypassed as f64),
            datagram_reflect_ring_direct_blocked: Some(ring_bypass.direct_blocked as f64),
            datagram_reflect_ring_direct_errors: Some(ring_bypass.direct_errors as f64),
            datagram_reflect_ring_gso_fallback: Some(ring_bypass.gso_fallback as f64),
            udp_send_batch_calls: Some(crate::udp_send_batch::stats().calls as f64),
            udp_send_batch_messages: Some(crate::udp_send_batch::stats().messages as f64),
            udp_send_batch_fallback: Some(crate::udp_send_batch::stats().fallback as f64),
            udp_send_batch_blocked: Some(crate::udp_send_batch::stats().blocked as f64),
            udp_send_batch_dropped: Some(crate::udp_send_batch::stats().dropped as f64),
            udp_send_batch_congestion_dropped: Some(
                crate::udp_send_batch::stats().congestion_dropped as f64,
            ),
            udp_send_batch_errors: Some(crate::udp_send_batch::stats().errors as f64),
            udp_send_batch_max_batch: Some(crate::udp_send_batch::stats().max_batch as f64),
            datagram_pumps_spawned: Some(wtransport::datagram_driver_stats().pumps_spawned as f64),
            datagram_pumps_live: Some(wtransport::datagram_driver_stats().pumps_live as f64),
            datagram_reflect_send_errors_by_reason: Some(
                super::metrics::ReflectSendErrorsSnapshot {
                    not_connected: self
                        .datagram_reflect_send_not_connected
                        .load(Ordering::Relaxed) as f64,
                    unsupported_by_peer: self
                        .datagram_reflect_send_unsupported
                        .load(Ordering::Relaxed) as f64,
                    too_large: self.datagram_reflect_send_too_large.load(Ordering::Relaxed) as f64,
                },
            ),
            datagram_reflect_hold: if self.datagram_reflect_hold.count() > 0 {
                Some(histogram_to_snapshot(&self.datagram_reflect_hold))
            } else {
                None
            },
            rate_limited_count: self.rate_limited_count.load(Ordering::Relaxed) as f64,
            limit_exceeded_count: self.limit_exceeded_count.load(Ordering::Relaxed) as f64,
            streams_abandoned: Some(self.streams_abandoned.load(Ordering::Relaxed) as f64),
            sessions_closed_by_idle: Some(
                self.sessions_closed_by_idle.load(Ordering::Relaxed) as f64
            ),
            sessions_closed_by_reap: Some(
                self.sessions_closed_by_reap.load(Ordering::Relaxed) as f64
            ),
            sessions_closed_other: Some(self.sessions_closed_other.load(Ordering::Relaxed) as f64),
            native_async_ops_pending: 0,
            sni_cert_selections: tls_metrics.sni_cert_selections as f64,
            default_cert_selections: tls_metrics.default_cert_selections as f64,
            unknown_sni_rejected_count: tls_metrics.unknown_sni_rejected_count as f64,
            native_session_registry_entries: 0,
            native_tracked_tasks: 0,
            native_rate_limit_entries: 0,
            native_bidi_handles_live: 0,
            native_uni_send_handles_live: 0,
            native_uni_recv_handles_live: 0,
            sinks_active: None,
            sink_dropped_records: None,
            handshake_latency: Some(histogram_to_snapshot(&self.handshake_histogram)),
            datagram_enqueue_latency: Some(histogram_to_snapshot(&self.datagram_enqueue_histogram)),
            stream_open_latency: Some(histogram_to_snapshot(&self.stream_open_histogram)),
            quic_sessions: None,
            quic_udp_datagrams_received: None,
            quic_udp_datagrams_sent: None,
            quic_datagram_frames_received: None,
            quic_datagram_frames_sent: None,
            quic_packets_sent: None,
            quic_packets_lost: None,
        };
        debug_assert_eq!(
            self.datagrams_dropped.load(Ordering::Relaxed),
            self.datagrams_dropped_rate_limited.load(Ordering::Relaxed)
                + self.datagrams_dropped_too_large.load(Ordering::Relaxed)
                + self.datagrams_dropped_queue_global.load(Ordering::Relaxed)
                + self.datagrams_dropped_queue_session.load(Ordering::Relaxed),
            "native datagram drop identity: total must equal the four ingest reasons",
        );
        snap
    }
}

fn histogram_to_snapshot(h: &LatencyHistogram) -> HistogramSnapshot {
    HistogramSnapshot {
        le: histogram::BUCKETS.to_vec(),
        cumulative_count: h
            .cumulative_counts()
            .iter()
            .map(|&c| c as f64)
            .collect::<Vec<_>>(),
        count: h.count() as f64,
        sum_secs: h.sum_secs(),
    }
}

fn js_sys_timestamp() -> f64 {
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64() * 1000.0)
            .unwrap_or(0.0)
    }
    #[cfg(target_arch = "wasm32")]
    {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::ServerMetrics;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;
    use std::thread;

    #[test]
    fn handshake_admission_allows_exact_limit_and_release_reopens_capacity() {
        let metrics = ServerMetrics::default();

        assert!(metrics.try_acquire_handshake(2));
        assert!(metrics.try_acquire_handshake(2));
        assert!(!metrics.try_acquire_handshake(2));
        assert_eq!(metrics.handshakes_in_flight.load(Ordering::Acquire), 2);

        metrics.release_handshake();
        assert!(metrics.try_acquire_handshake(2));
        metrics.release_handshake();
        metrics.release_handshake();
        assert_eq!(metrics.handshakes_in_flight.load(Ordering::Acquire), 0);
    }

    #[test]
    fn concurrent_handshake_admission_never_exceeds_cap() {
        let metrics = Arc::new(ServerMetrics::default());
        let mut threads = Vec::new();
        for _ in 0..32 {
            let metrics = Arc::clone(&metrics);
            threads.push(thread::spawn(move || metrics.try_acquire_handshake(4)));
        }
        let admitted = threads
            .into_iter()
            .filter_map(|thread| thread.join().ok())
            .filter(|admitted| *admitted)
            .count();

        assert_eq!(admitted, 4);
        assert_eq!(metrics.handshakes_in_flight.load(Ordering::Acquire), 4);
    }

    type Admit = fn(&ServerMetrics, &AtomicU64, u64, u64) -> bool;

    fn admit_via_helper(m: &ServerMetrics, session: &AtomicU64, g: u64, s: u64) -> bool {
        m.try_admit_stream_with_session(session, g, s)
    }

    /// Hammers `admit` from 16 threads over `sessions` sessions; returns
    /// (admitted, peak global value, peak session value).
    fn hammer(admit: Admit, sessions: usize, g: u64, s: u64) -> (usize, u64, u64) {
        let metrics = Arc::new(ServerMetrics::default());
        let counters: Arc<Vec<AtomicU64>> =
            Arc::new((0..sessions).map(|_| AtomicU64::new(0)).collect());
        let peak_g = Arc::new(AtomicU64::new(0));
        let peak_s = Arc::new(AtomicU64::new(0));
        let barrier = Arc::new(std::sync::Barrier::new(16));
        let handles: Vec<_> = (0..16)
            .map(|t| {
                let barrier = Arc::clone(&barrier);
                let (metrics, counters) = (Arc::clone(&metrics), Arc::clone(&counters));
                let (peak_g, peak_s) = (Arc::clone(&peak_g), Arc::clone(&peak_s));
                thread::spawn(move || {
                    let mut n = 0usize;
                    barrier.wait();
                    for _ in 0..1_000 {
                        let c = &counters[t % counters.len()];
                        if admit(&metrics, c, g, s) {
                            n += 1;
                        }
                        peak_g.fetch_max(
                            metrics.streams_active.load(Ordering::Relaxed),
                            Ordering::Relaxed,
                        );
                        peak_s.fetch_max(c.load(Ordering::Relaxed), Ordering::Relaxed);
                    }
                    n
                })
            })
            .collect();
        let admitted: usize = handles.into_iter().map(|h| h.join().unwrap()).sum();
        assert_eq!(
            metrics.streams_active.load(Ordering::Relaxed),
            admitted as u64
        );
        (
            admitted,
            peak_g.load(Ordering::Relaxed),
            peak_s.load(Ordering::Relaxed),
        )
    }

    #[test]
    fn stream_admission_global_cap_binds_exactly() {
        let (admitted, pg, ps) = hammer(admit_via_helper, 16, 40, 1_000);
        assert_eq!(admitted, 40);
        assert!(pg <= 40 && ps <= 1_000);
    }

    #[test]
    fn stream_admission_session_cap_binds_exactly() {
        // One session shared by all threads: the session cap binds first.
        let (admitted, pg, ps) = hammer(admit_via_helper, 1, 10_000, 25);
        assert_eq!(admitted, 25);
        assert!(pg <= 10_000 && ps <= 25);
    }

    #[test]
    fn stream_admission_two_sessions_share_global_cap() {
        let (admitted, pg, ps) = hammer(admit_via_helper, 2, 30, 20);
        // 2 sessions x 20 would be 40; the global cap of 30 binds.
        assert_eq!(admitted, 30);
        assert!(pg <= 30 && ps <= 20);
    }

    #[test]
    fn stream_admission_rolls_back_global_when_session_cap_binds() {
        let m = ServerMetrics::default();
        let session = AtomicU64::new(2);
        m.streams_active.store(5, Ordering::Relaxed);
        assert!(!m.try_admit_stream_with_session(&session, 100, 2));
        assert_eq!(m.streams_active.load(Ordering::Relaxed), 5);
        assert_eq!(session.load(Ordering::Relaxed), 2);
        assert!(!m.try_admit_stream_with_session(&session, 5, 100));
        assert_eq!(m.streams_active.load(Ordering::Relaxed), 5);
        assert_eq!(session.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn stream_admission_release_returns_capacity() {
        let m = ServerMetrics::default();
        let session = AtomicU64::new(0);
        assert!(m.try_admit_stream_with_session(&session, 1, 1));
        assert!(!m.try_admit_stream_with_session(&session, 1, 1));
        m.streams_active.fetch_sub(1, Ordering::Relaxed);
        session.fetch_sub(1, Ordering::Relaxed);
        assert!(m.try_admit_stream_with_session(&session, 1, 1));
    }

    #[test]
    fn only_the_first_abandoned_stream_is_logged_and_all_are_counted() {
        let metrics = ServerMetrics::default();
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        metrics.set_abandoned_stream_log(&tx);

        metrics.record_stream_abandoned();
        metrics.record_stream_abandoned();

        let event = rx.try_recv().expect("the first one is logged");
        assert_eq!(event.level, "warn");
        assert_eq!(event.msg, super::ABANDONED_STREAM_WARNING);
        assert!(rx.try_recv().is_err(), "logged once");
        assert_eq!(metrics.snapshot(None).streams_abandoned, Some(2.0));

        // The metrics outlive the server; they must not hold its log open.
        drop(tx);
        assert!(matches!(
            rx.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Disconnected)
        ));
        metrics.record_stream_abandoned();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn stream_admission_guard_released_when_create_future_is_cancelled() {
        use crate::client_stream::StreamGuard;
        use crate::session_registry::SessionMetrics;

        let metrics = Arc::new(ServerMetrics::default());
        let session = Arc::new(SessionMetrics::default());
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let task = {
            let (metrics, session) = (Arc::clone(&metrics), Arc::clone(&session));
            tokio::spawn(async move {
                assert!(metrics.try_admit_stream_with_session(&session.streams_bidi_active, 1, 1));
                let _guard =
                    StreamGuard::server(Arc::clone(&metrics), Arc::clone(&session), true, None);
                let _ = started_tx.send(());
                std::future::pending::<()>().await;
            })
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), started_rx)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(metrics.streams_active.load(Ordering::Relaxed), 1);
        assert_eq!(session.streams_bidi_active.load(Ordering::Relaxed), 1);
        assert!(!metrics.try_admit_stream_with_session(&session.streams_bidi_active, 1, 1));
        task.abort();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), task).await;
        assert_eq!(metrics.streams_active.load(Ordering::Relaxed), 0);
        assert_eq!(session.streams_bidi_active.load(Ordering::Relaxed), 0);
        assert!(metrics.try_admit_stream_with_session(&session.streams_bidi_active, 1, 1));
    }

    fn assert_drop_identity(metrics: &ServerMetrics) {
        let total = metrics.datagrams_dropped.load(Ordering::Relaxed);
        let sum = metrics
            .datagrams_dropped_rate_limited
            .load(Ordering::Relaxed)
            + metrics.datagrams_dropped_too_large.load(Ordering::Relaxed)
            + metrics
                .datagrams_dropped_queue_global
                .load(Ordering::Relaxed)
            + metrics
                .datagrams_dropped_queue_session
                .load(Ordering::Relaxed);
        assert_eq!(total, sum);
        let snap = metrics.snapshot(None);
        assert_eq!(snap.datagrams_dropped, total as f64);
        assert_eq!(
            snap.datagrams_dropped,
            snap.datagrams_dropped_rate_limited.unwrap()
                + snap.datagrams_dropped_too_large.unwrap()
                + snap.datagrams_dropped_queue_global.unwrap()
                + snap.datagrams_dropped_queue_session.unwrap()
        );
    }

    #[test]
    fn datagram_drop_reasons_cover_all_four_ingest_paths() {
        use super::{DatagramDropReason, ReserveQueuedBytes};

        let metrics = ServerMetrics::default();
        let session = std::sync::atomic::AtomicU64::new(0);

        assert_eq!(
            metrics.try_reserve_queued_bytes_with_session(&session, 10, 100, 100),
            ReserveQueuedBytes::Ok
        );
        assert_eq!(metrics.queued_bytes_global.load(Ordering::Relaxed), 10);
        ServerMetrics::release_session_queued_bytes(&session, &metrics, 10);

        metrics.record_datagram_drop(DatagramDropReason::RateLimited);
        metrics.record_datagram_drop(DatagramDropReason::TooLarge);
        assert_eq!(
            metrics.try_reserve_queued_bytes_with_session(&session, 10, 5, 100),
            ReserveQueuedBytes::Global
        );
        metrics.record_datagram_drop(DatagramDropReason::QueueGlobal);
        assert_eq!(
            metrics.try_reserve_queued_bytes_with_session(&session, 10, 100, 5),
            ReserveQueuedBytes::Session
        );
        metrics.record_datagram_drop(DatagramDropReason::QueueSession);

        assert_eq!(metrics.datagrams_dropped.load(Ordering::Relaxed), 4);
        assert_eq!(
            metrics
                .datagrams_dropped_rate_limited
                .load(Ordering::Relaxed),
            1
        );
        assert_eq!(
            metrics.datagrams_dropped_too_large.load(Ordering::Relaxed),
            1
        );
        assert_eq!(
            metrics
                .datagrams_dropped_queue_global
                .load(Ordering::Relaxed),
            1
        );
        assert_eq!(
            metrics
                .datagrams_dropped_queue_session
                .load(Ordering::Relaxed),
            1
        );
        assert_eq!(metrics.rate_limited_count.load(Ordering::Relaxed), 1);
        assert_eq!(metrics.queued_bytes_global.load(Ordering::Relaxed), 0);
        assert_eq!(session.load(Ordering::Relaxed), 0);
        assert_drop_identity(&metrics);
    }

    #[test]
    fn session_queue_cannot_fit_matches_legal_datagram_reserve() {
        let queued = std::sync::atomic::AtomicU64::new(0);
        assert!(!ServerMetrics::session_queue_cannot_fit(&queued, 100, 10));
        queued.store(90, Ordering::Relaxed);
        assert!(!ServerMetrics::session_queue_cannot_fit(&queued, 100, 10));
        queued.store(91, Ordering::Relaxed);
        assert!(ServerMetrics::session_queue_cannot_fit(&queued, 100, 10));
        queued.store(100, Ordering::Relaxed);
        assert!(ServerMetrics::session_queue_cannot_fit(&queued, 100, 1));

        // 1150 B into 2 MiB: 1823 packets leave 702 B slack, which cannot fit 1200.
        const PACKED: u64 = 1823 * 1150;
        const SESSION_MAX: u64 = 2 * 1024 * 1024;
        const MAX_DATAGRAM: u64 = 1200;
        assert_eq!(PACKED, 2_096_450);
        assert_eq!(SESSION_MAX, 2_097_152);
        queued.store(PACKED, Ordering::Relaxed);
        assert!(ServerMetrics::session_queue_cannot_fit(
            &queued,
            SESSION_MAX,
            MAX_DATAGRAM
        ));
        assert!(!ServerMetrics::session_queue_cannot_fit(
            &queued,
            SESSION_MAX,
            702
        ));
    }

    /// A session budget smaller than max_datagram_size can never satisfy the
    /// park condition — parking there stalls ingest forever (zero datagrams
    /// ever delivered, the backpressure-suite regression). Degenerate budgets
    /// must fall through to receive + actual-size reservation instead.
    #[test]
    fn a_budget_below_the_min_datagram_never_parks() {
        let queued = std::sync::atomic::AtomicU64::new(0);
        // Empty queue, budget 4 bytes, max datagram 1200: park would wait on a
        // release that can never come.
        assert!(!ServerMetrics::session_queue_cannot_fit(&queued, 4, 1200));
        // Even a partially filled degenerate budget must not park.
        queued.store(2, Ordering::Relaxed);
        assert!(!ServerMetrics::session_queue_cannot_fit(&queued, 4, 1200));
        // Boundary: a budget of exactly one max-size datagram parks normally.
        queued.store(1, Ordering::Relaxed);
        assert!(ServerMetrics::session_queue_cannot_fit(&queued, 1200, 1200));
        queued.store(0, Ordering::Relaxed);
        assert!(!ServerMetrics::session_queue_cannot_fit(
            &queued, 1200, 1200
        ));
    }

    #[test]
    fn skip_queue_full_does_not_count_as_datagram_drop() {
        let metrics = ServerMetrics::default();
        metrics.record_datagram_skip_queue_full();
        assert_eq!(
            metrics.datagrams_skipped_queue_full.load(Ordering::Relaxed),
            1
        );
        assert_eq!(metrics.datagrams_dropped.load(Ordering::Relaxed), 0);
        assert_eq!(
            metrics
                .datagrams_dropped_queue_session
                .load(Ordering::Relaxed),
            0
        );
        let snap = metrics.snapshot(None);
        assert_eq!(snap.datagrams_skipped_queue_full, Some(1.0));
        assert_drop_identity(&metrics);
    }

    #[test]
    fn handshake_rate_limit_does_not_count_as_datagram_drop() {
        let metrics = ServerMetrics::default();
        metrics.rate_limited_count.fetch_add(1, Ordering::Relaxed);
        assert_eq!(metrics.datagrams_dropped.load(Ordering::Relaxed), 0);
        assert_eq!(
            metrics
                .datagrams_dropped_rate_limited
                .load(Ordering::Relaxed),
            0
        );
        metrics.record_datagram_drop(super::DatagramDropReason::RateLimited);
        assert_eq!(metrics.datagrams_dropped.load(Ordering::Relaxed), 1);
        assert_eq!(metrics.rate_limited_count.load(Ordering::Relaxed), 2);
        assert_drop_identity(&metrics);
    }

    #[test]
    fn reflector_counters_export_zero_and_no_histogram_until_observed() {
        use super::ReflectSendErrorReason;

        let metrics = ServerMetrics::default();
        let snapshot = metrics.snapshot(None);
        assert_eq!(snapshot.datagram_reflect_hits, Some(0.0));
        assert_eq!(snapshot.datagram_reflect_sent, Some(0.0));
        assert_eq!(snapshot.datagram_reflect_send_errors, Some(0.0));
        assert_eq!(snapshot.datagram_reflect_queue_full, Some(0.0));
        let by_reason = snapshot
            .datagram_reflect_send_errors_by_reason
            .expect("by-reason block");
        assert_eq!(
            (
                by_reason.not_connected,
                by_reason.unsupported_by_peer,
                by_reason.too_large
            ),
            (0.0, 0.0, 0.0)
        );
        assert!(snapshot.datagram_reflect_hold.is_none());

        metrics
            .datagram_reflect_hits
            .fetch_add(3, Ordering::Relaxed);
        metrics
            .datagram_reflect_sent
            .fetch_add(2, Ordering::Relaxed);
        metrics.record_reflect_send_error(ReflectSendErrorReason::TooLarge);
        metrics
            .datagram_reflect_hold
            .observe(std::time::Duration::from_micros(40));
        let snapshot = metrics.snapshot(None);
        assert_eq!(snapshot.datagram_reflect_hits, Some(3.0));
        assert_eq!(snapshot.datagram_reflect_sent, Some(2.0));
        assert_eq!(snapshot.datagram_reflect_send_errors, Some(1.0));
        assert_eq!(
            snapshot
                .datagram_reflect_send_errors_by_reason
                .expect("by-reason")
                .too_large,
            1.0
        );
        let hold = snapshot
            .datagram_reflect_hold
            .expect("histogram after one observation");
        assert_eq!(hold.count, 1.0);
    }
}
