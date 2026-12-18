//! ServerMetrics atomic admission, drop, and budget accounting methods.

use super::*;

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
            .try_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                (current < max).then_some(current + 1)
            })
            .is_ok()
    }

    pub fn release_handshake(&self) {
        self.handshakes_in_flight
            .try_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                Some(current.saturating_sub(1))
            })
            .ok();
    }

    /// Try to reserve n bytes against global budget using compare-and-swap.
    pub fn try_reserve_queued_bytes(&self, n: u64, max: u64) -> bool {
        self.queued_bytes_global
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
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

    /// Try to reserve n bytes against both the global and the session budget.
    ///
    /// A session that is already full is refused before the global budget is
    /// touched. One that fills up in between gives the global charge back,
    /// which wakes the sends that met a full global budget meanwhile: they
    /// would otherwise wait for a release that may never come.
    pub fn try_reserve_queued_bytes_with_session(
        &self,
        session_queued: &std::sync::atomic::AtomicU64,
        n: u64,
        global_max: u64,
        session_max: u64,
    ) -> ReserveQueuedBytes {
        let fits = |queued: &AtomicU64, max: u64| {
            let next = queued.load(Ordering::Relaxed).checked_add(n);
            next.is_some_and(|next| next <= max)
        };
        if !fits(session_queued, session_max) {
            return if fits(&self.queued_bytes_global, global_max) {
                ReserveQueuedBytes::Session
            } else {
                ReserveQueuedBytes::Global
            };
        }
        if !self.try_reserve_queued_bytes(n, global_max) {
            return ReserveQueuedBytes::Global;
        }
        super::after_global_charge();
        let ok = session_queued
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                current
                    .checked_add(n)
                    .and_then(|next| (next <= session_max).then_some(next))
            })
            .is_ok();
        if !ok {
            self.release_queued_bytes(n);
            self.datagram_capacity_notify.notify_waiters();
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
                .try_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                    (current < cap).then_some(current + 1)
                })
                .is_ok()
        };
        if !take(&self.streams_active, global_cap) {
            return false;
        }
        if !take(session_counter, session_cap) {
            self.streams_active.fetch_sub(1, Ordering::AcqRel);
            // Another session may have observed this provisional reservation.
            self.stream_capacity_notify.notify_waiters();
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
            crate::LogText::Verbatim,
            crate::LogLevel::Warn,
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

    /// Add a session's receive-buffer evictions that are not counted yet.
    /// `evicted` is quinn's running `datagrams_dropped` for the session's
    /// connection and `counted` how much of it this server already added.
    /// A snapshot and the session's end may fold the same session at once:
    /// the high-water mark gives each eviction to exactly one of them.
    pub fn fold_transport_buffer_drops(&self, counted: &AtomicU64, evicted: u64) {
        let added = evicted.saturating_sub(counted.fetch_max(evicted, Ordering::Relaxed));
        if added == 0 {
            return;
        }
        self.datagrams_dropped.fetch_add(added, Ordering::Relaxed);
        self.datagrams_dropped_transport_buffer
            .fetch_add(added, Ordering::Relaxed);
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
}
