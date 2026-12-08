use super::*;
use crate::g6_protocol::{class_for_tick, observe_tick};
use crate::latency_probe::{monotonic_ns, write_stamp_v3, CLASS_RAID};
use tokio::sync::watch;

type Phase = watch::Receiver<(u8, tokio::time::Instant)>;
type Received = Result<wtransport::datagram::Datagram, wtransport::error::ConnectionError>;

impl Session<'_> {
    pub(super) fn close_send_window(&mut self) {
        let (options, shared) = (self.options, self.shared);
        sync_send_window(
            shared,
            shared.shard(self.slot),
            self.track_schedule,
            &mut self.active_send_window,
            None,
            options,
            self.phase_offset,
            self.severed,
            tokio::time::Instant::now(),
        );
    }

    pub(super) async fn quiet_step(&mut self, phase: &mut Phase) -> Step {
        let shared = self.shared;
        // No live send window to poll: receive-only roles, the drain and idle
        // phases, and a window that already offered its registered capacity
        // all wait here for the next phase flip while keeping receives hot.
        tokio::select! {
            changed = phase.changed() => {
                if changed.is_err() { return Step::Break; }
            }
            received = self.conn.receive_datagram() => {
                match received {
                    Ok(d) => record_arrival(
                        d.as_ref(), monotonic_ns(), self.severed, phase.borrow().0, shared,
                        shared.shard(self.slot),
                    ),
                    Err(_) => {
                        record_session_loss(
                            phase.borrow().0, self.severed, shared, shared.shard(self.slot),
                        );
                        shared.shard_live(self.slot, -1);
                        return Step::Return;
                    }
                }
            }
        }
        Step::Continue
    }

    pub(super) fn on_tick(&mut self, scheduled: tokio::time::Instant, phase: &Phase) -> Step {
        let (options, shared) = (self.options, self.shared);
        let (phase_now, flip_now) = *phase.borrow();
        let desired_window = send_window_kind(phase_now);
        let active_kind = self.active_send_window.as_ref().map(|window| window.kind);
        if desired_window != active_kind {
            sync_send_window(
                shared,
                shared.shard(self.slot),
                self.track_schedule,
                &mut self.active_send_window,
                desired_window,
                options,
                self.phase_offset,
                self.severed,
                flip_now,
            );
            return Step::Continue;
        }
        // The registered window has offered everything it is due:
        // close it and go quiet until the phase moves on.
        let spent = {
            let window = self
                .active_send_window
                .as_ref()
                .expect("send window active");
            window.capacity.is_some_and(|cap| window.processed >= cap)
        };
        if spent {
            self.spent_window = active_kind;
            sync_send_window(
                shared,
                shared.shard(self.slot),
                self.track_schedule,
                &mut self.active_send_window,
                None,
                options,
                self.phase_offset,
                self.severed,
                flip_now,
            );
            return Step::Continue;
        }
        self.send_tick(scheduled);
        Step::Next
    }

    fn send_tick(&mut self, scheduled: tokio::time::Instant) {
        let (options, shared) = (self.options, self.shared);
        self.sequence = self.sequence.wrapping_add(1);
        // The stamp goes in immediately before the send, so the instant
        // it carries is the actual send instant and nothing this
        // generator does afterwards is charged to the server.
        let observed = tokio::time::Instant::now();
        let actual_ns = monotonic_ns();
        let mut observation = observe_tick(scheduled, observed, actual_ns, options.send_interval);
        let active_kind = {
            let window = self
                .active_send_window
                .as_mut()
                .expect("send window active after resync");
            // The skip count stays inside the window's registered
            // capacity: ticks past the registered end belong to no
            // window and must not inflate this one's ledger.
            if let Some(cap) = window.capacity {
                let remaining = cap.saturating_sub(window.processed);
                observation.skipped_ticks =
                    observation.skipped_ticks.min(remaining.saturating_sub(1));
            }
            window.processed = window
                .processed
                .saturating_add(1)
                .saturating_add(observation.skipped_ticks);
            window.kind
        };
        shared.lifetime.record_tick(observation);
        let shard = shared.shard(self.slot);
        match active_kind {
            SendWindowKind::Steady => {
                shared.steady.record_tick(observation);
                if let Some(shard) = shard {
                    shard.steady.record_tick(observation);
                }
            }
            SendWindowKind::Storm if !self.severed => {
                shared.storm_survivors.record_tick(observation);
                if let Some(shard) = shard {
                    shard.storm_survivors.record_tick(observation);
                }
            }
            SendWindowKind::Storm | SendWindowKind::Post => {}
        }
        let class = if options.role == Role::Publisher {
            CLASS_RAID
        } else {
            class_for_tick(self.sequence, options.action_every)
        };
        write_stamp_v3(
            &mut self.payload,
            observation.intended_ns,
            actual_ns,
            self.sequence,
            class,
        );
        let sent_ok = self.conn.send_datagram(&self.payload).is_ok();
        shared.lifetime.record_send(sent_ok);
        match active_kind {
            SendWindowKind::Steady => {
                shared.steady.record_send(sent_ok);
                if let Some(shard) = shard {
                    shard.steady.record_send(sent_ok);
                }
            }
            SendWindowKind::Storm if !self.severed => {
                shared.storm_survivors.record_send(sent_ok);
                if let Some(shard) = shard {
                    shard.storm_survivors.record_send(sent_ok);
                }
            }
            SendWindowKind::Storm | SendWindowKind::Post => {}
        };
    }

    pub(super) fn on_receive(&mut self, received: Received, phase: &Phase, current: u8) -> Step {
        let shared = self.shared;
        match received {
            Ok(d) => record_arrival(
                d.as_ref(),
                monotonic_ns(),
                self.severed,
                phase.borrow().0,
                shared,
                shared.shard(self.slot),
            ),
            Err(_) => {
                // A session lost mid-drive still offered whatever its
                // schedule had made due; not accounting for it would
                // quietly forgive the shortfall. A severed session in
                // the storm phase is expected to see this and is not
                // counted as lost.
                self.close_send_window();
                record_session_loss(current, self.severed, shared, shared.shard(self.slot));
                shared.shard_live(self.slot, -1);
                return Step::Return;
            }
        }
        Step::Next
    }
}
