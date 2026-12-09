use super::*;
use crate::g6_sharding::{placement_slot, OpeningRecord, OPENING};
use crate::latency_probe::{monotonic_ns, write_stamp_v3, CLASS_RAID_JOIN};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::watch;

impl Session<'_> {
    pub(super) fn announce_receive_only(&mut self) {
        let (options, shared) = (self.options, self.shared);
        // The server has no path or authority to key a role off, so a receive-only
        // session says what it is exactly once. This applies both to raid audience
        // sessions and to the matched-throughput companion's passive realm tail.
        // The marker is sent before measurement and excluded from every rate.
        //
        // Explicit membership (the sharded hotspot): only raid-subscriber
        // sessions join, and each carries a member token (its index + 1) in the
        // sequence field so the server can echo exactly which sessions it holds.
        let now = monotonic_ns();
        let token = if options.raid_membership_explicit && options.role == Role::RaidSubscriber {
            self.index as u64 + 1
        } else {
            0
        };
        write_stamp_v3(&mut self.payload, now, now, token, CLASS_RAID_JOIN);
        if self.conn.send_datagram(&self.payload).is_ok() {
            shared.raid_joins_sent.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(super) async fn anchored_storm_step(
        &mut self,
        phase: &mut watch::Receiver<(u8, tokio::time::Instant)>,
        current: u8,
    ) -> Step {
        let (options, shared) = (self.options, self.shared);
        // Anchored storm (sharded arms): close at the barrier-coordinated sever
        // flip, then reconnect exactly when the driver opens the storm window
        // (sever + reconnect delay) — one watch notification wakes the whole
        // cohort, and each reconnect's first-Initial issue instant is recorded
        // against that anchor for V-R.
        // A session that first observes the storm flip (the watch keeps
        // only the latest phase) still severs, then reconnects at once; its
        // late Initial is what V-R exists to see.
        if matches!(current, PHASE_SEVER | PHASE_STORM) && self.severed && !self.severed_yet {
            self.severed_yet = true;
            self.reconnect_pending = true;
            self.conn.close(SEVER_CLOSE_CODE.into(), b"g6 storm sever");
            shared.severed_closed.fetch_add(1, Ordering::Relaxed);
            shared.shard_live(self.slot, -1);
            if current == PHASE_SEVER {
                return Step::Continue;
            }
        }
        if self.reconnect_pending && current == PHASE_STORM {
            self.reconnect_pending = false;
            let permit = self.storm_permits.clone().acquire_owned().await.ok();
            let record = Arc::new(OpeningRecord::default());
            let started = Instant::now();
            let call_ns = monotonic_ns();
            let reconnected = OPENING
                .scope(Arc::clone(&record), self.endpoint.connect(&options.url))
                .await;
            let elapsed_ms = started.elapsed().as_millis() as u64;
            drop(permit);
            let opening = record.take();
            let issued_ns = opening.as_ref().map_or(call_ns, |o| o.issued_ns);
            let anchor = shared.storm_reconnect_anchor_ns.load(Ordering::Relaxed);
            shared
                .reconnect_initial_late
                .record_signed(issued_ns as i64 - anchor as i64);
            shared.reconnect_initials.fetch_add(1, Ordering::Relaxed);
            match reconnected {
                Ok(fresh) => {
                    self.slot = opening.as_ref().and_then(|o| {
                        options
                            .shard_count
                            .and_then(|count| placement_slot(&o.dcid, count))
                    });
                    shared.shard_live(self.slot, 1);
                    shared.sessions.reconnect_ok.fetch_add(1, Ordering::Relaxed);
                    if let Ok(mut l) = shared.reconnect_latencies.lock() {
                        l.push(elapsed_ms);
                    }
                    if let Ok(mut live) = shared.registry.lock() {
                        live.push(fresh.quic_connection().clone());
                    }
                    self.conn = fresh;
                }
                Err(e) => {
                    record_reconnect_failure(
                        shared,
                        shared.shard(self.slot),
                        self.track_schedule,
                        &mut self.active_send_window,
                        options,
                        self.phase_offset,
                        self.severed,
                        e.to_string(),
                    );
                    return Step::Return;
                }
            }
            return Step::Continue;
        }
        if self.reconnect_pending {
            // Closed and waiting for the storm flip: never touch the
            // closed connection, whose receive would read as a loss.
            if phase.changed().await.is_err() {
                return Step::Break;
            }
            return Step::Continue;
        }
        Step::Next
    }

    pub(super) async fn storm_step(&mut self, current: u8) -> Step {
        let (options, shared) = (self.options, self.shared);
        // The storm, from this session's side: sever, wait the retry delay,
        // reconnect. The reconnect goes through a permit pool only if one was
        // configured; the registered configuration has none, so there is no
        // semaphore for Little's law to be measuring.
        if current == PHASE_STORM && self.severed && !self.severed_yet {
            self.severed_yet = true;
            self.conn.close(SEVER_CLOSE_CODE.into(), b"g6 storm sever");
            tokio::time::sleep(options.storm_reconnect_delay).await;
            let permit = self.storm_permits.clone().acquire_owned().await.ok();
            let started = Instant::now();
            let reconnected = self.endpoint.connect(&options.url).await;
            let elapsed_ms = started.elapsed().as_millis() as u64;
            drop(permit);
            match reconnected {
                Ok(fresh) => {
                    shared.sessions.reconnect_ok.fetch_add(1, Ordering::Relaxed);
                    if let Ok(mut l) = shared.reconnect_latencies.lock() {
                        l.push(elapsed_ms);
                    }
                    if let Ok(mut live) = shared.registry.lock() {
                        live.push(fresh.quic_connection().clone());
                    }
                    self.conn = fresh;
                }
                Err(e) => {
                    record_reconnect_failure(
                        shared,
                        shared.shard(self.slot),
                        self.track_schedule,
                        &mut self.active_send_window,
                        options,
                        self.phase_offset,
                        self.severed,
                        e.to_string(),
                    );
                    return Step::Return;
                }
            }
            return Step::Continue;
        }
        Step::Next
    }
}
