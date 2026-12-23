use super::*;
use std::sync::Arc;
use tokio::sync::{Semaphore, watch};

pub(super) enum Step {
    Next,
    Continue,
    Break,
    Return,
}

macro_rules! flow {
    ($step:expr) => {
        match $step {
            Step::Next => {}
            Step::Continue => continue,
            Step::Break => break,
            Step::Return => return,
        }
    };
}

pub(super) struct Session<'a> {
    pub(super) index: usize,
    pub(super) conn: wtransport::Connection,
    pub(super) endpoint: Arc<ClientEndpoint>,
    pub(super) storm_permits: Arc<Semaphore>,
    pub(super) options: &'a Options,
    pub(super) phase_offset: f64,
    pub(super) shared: &'a Shared,
    pub(super) slot: Option<u32>,
    // Exception (T1, proposal-p4 4.56): `severed` is static cohort membership
    // and `reconnect_pending`/`severed_yet` a three-step progression, kept as
    // bools because this is load-generator schedule state frozen by spec 3.17.
    // Expires with the next instrument revision (`enum Storm { Survivor,
    // Severed(SeverStep) }`).
    pub(super) reconnect_pending: bool,
    pub(super) track_schedule: bool,
    pub(super) severed: bool,
    pub(super) severed_yet: bool,
    pub(super) payload: Vec<u8>,
    pub(super) sequence: u64,
    pub(super) active_send_window: Option<ActiveSendWindow>,
    pub(super) spent_window: Option<SendWindowKind>,
}

#[expect(
    clippy::too_many_arguments,
    reason = "the session task owns its connection, endpoint and permits and borrows the run state; grouping them would only rename the spawn site"
)]
pub(super) async fn hold_session(
    index: usize,
    conn: wtransport::Connection,
    endpoint: Arc<ClientEndpoint>,
    storm_permits: Arc<Semaphore>,
    phase: &mut watch::Receiver<(u8, tokio::time::Instant)>,
    options: &Options,
    phase_offset: f64,
    shared: &Shared,
    opening_slot: Option<u32>,
) {
    let active_workload_sessions = options.driving_sessions;
    let passive_realm =
        options.role == Role::Realm && !session_drives_workload(index, active_workload_sessions);
    let receive_only = options.role == Role::RaidSubscriber || passive_realm;
    let track_schedule = !receive_only;
    let mut st = Session {
        index,
        conn,
        endpoint,
        storm_permits,
        options,
        phase_offset,
        shared,
        // The shard this session's current connection was placed on, from its own
        // opening DCID; it changes only when a severed session reconnects.
        slot: opening_slot,
        reconnect_pending: false,
        track_schedule,
        severed: false,
        severed_yet: false,
        payload: vec![b'x'; options.payload_bytes],
        sequence: 0,
        active_send_window: None,
        // A send window whose registered capacity has been fully offered stays
        // closed until the phase moves on; this remembers which kind is spent so
        // the loop does not reopen it against the same phase.
        spent_window: None,
    };

    if receive_only {
        st.announce_receive_only();
    }

    while phase.borrow().0 == PHASE_CONNECT {
        if phase.changed().await.is_err() {
            return;
        }
    }
    st.severed = track_schedule && is_severed(index, options.storm_cohort);

    loop {
        let (current, current_flip) = *phase.borrow();
        if st.spent_window.is_some() && send_window_kind(current) != st.spent_window {
            st.spent_window = None;
        }
        let desired = match send_window_kind(current) {
            kind if kind == st.spent_window => None,
            kind => kind,
        };
        sync_send_window(
            shared,
            shared.shard(st.slot),
            track_schedule,
            &mut st.active_send_window,
            desired,
            options,
            phase_offset,
            st.severed,
            current_flip,
        );

        if current == PHASE_STOP {
            break;
        }

        if options.storm_anchored {
            flow!(st.anchored_storm_step(phase, current).await);
        }
        flow!(st.storm_step(current).await);

        let ticker = match st.active_send_window.as_mut() {
            Some(window) if !receive_only => &mut window.ticker,
            _ => {
                flow!(st.quiet_step(phase).await);
                continue;
            }
        };

        let step = tokio::select! {
            changed = phase.changed() => {
                if changed.is_err() {
                    st.close_send_window();
                    Step::Break
                } else {
                    Step::Next
                }
            }
            scheduled = ticker.tick() => {
                st.on_tick(scheduled, phase)
            }
            received = st.conn.receive_datagram() => {
                st.on_receive(received, phase, current)
            }
        };
        flow!(step);
    }

    st.conn.close(0u32.into(), b"g6 run complete");
}
