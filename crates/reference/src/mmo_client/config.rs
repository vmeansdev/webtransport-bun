use std::time::Duration;

pub(super) const DEFAULT_URL: &str = "https://127.0.0.1:4433";

pub(super) const G6_CLOSEOUT_SPEC_ID: &str = "g6-mmo-closeout/1";

pub(super) const G6_CLOSEOUT_SPEC_PATH: &str =
    "docs/research/preregistrations/gate-g6-mmo-closeout.md";

pub(super) const DEFAULT_DRAIN_MS: u64 = 1000;

pub(super) const KEEP_ALIVE: Duration = Duration::from_secs(15);

pub(super) const MAX_IDLE: Duration = Duration::from_secs(60);

pub(super) const MAX_RECORDED_ERRORS: usize = 5;

pub(super) const JOIN_TIMEOUT: Duration = Duration::from_secs(20);
/// Bound on joining session tasks after they were aborted at JOIN_TIMEOUT.
pub(super) const ABORTED_JOIN_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) const DEFAULT_PHASE_BARRIER_TIMEOUT_MS: u64 = 60_000;

/// Grace for every session task to observe a phase change before counters are
/// snapshotted at that boundary. Carried from `scale_client`, same reason: a
/// session whose `select!` picked its ticker over the phase change would send a
/// datagram the server counts and this snapshot does not.
pub(super) const PHASE_SETTLE: Duration = Duration::from_millis(250);

pub(super) const PASSIVE_CLASSIFICATION_SETTLE: Duration = Duration::from_millis(250);

/// Self-guard ceiling for this process's own RSS. A generator that takes the
/// host down leaves no evidence behind; aborting costs one arm. Overridable
/// by the `MMO_CLIENT_RSS_LIMIT_MB` env var so scale-ladder dispatches can
/// raise the ceiling without rebuilding.
pub(super) fn client_rss_limit_mb() -> f64 {
    std::env::var("MMO_CLIENT_RSS_LIMIT_MB")
        .ok()
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|&v| v > 0.0)
        .unwrap_or(12_288.0)
}

pub(super) const RSS_GUARD_INTERVAL: Duration = Duration::from_secs(2);

pub(super) const EXIT_RSS_GUARD: i32 = 91;

/// Application close code the severed cohort uses. Models a client-side
/// disconnect; the silent black-hole storm is registered as NOT covered
/// (gate-g6-mmo.md §1.8) because at a 60 s idle timeout the server's reaper
/// would dominate the window.
pub(super) const SEVER_CLOSE_CODE: u32 = 0;

// Exception (T3/T4, proposal-p4 4.56): phases stay `u8` constants, matched
// with a catch-all in `send_window_kind`. They travel in the phase `watch`
// channel and into recorded output, and spec 3.17 keeps load generation as it
// is: a mistake here shifts send windows of sealed comparisons. Expires with
// the next instrument revision, which should use `enum Phase` with `repr(u8)`.
pub(super) const PHASE_CONNECT: u8 = 0;

pub(super) const PHASE_STEADY: u8 = 1;

pub(super) const PHASE_DRAIN: u8 = 2;

pub(super) const PHASE_STORM: u8 = 3;

pub(super) const PHASE_POST: u8 = 4;

pub(super) const PHASE_IDLE: u8 = 5;

pub(super) const PHASE_STOP: u8 = 6;

/// Anchored storm only (`--storm-timeline anchored`, the sharded arms): the
/// cohort is closed at this flip, survivors are receive-only, and the storm
/// window — reconnects and the survivor send window — opens one reconnect
/// delay later, so client and server windows share one anchor
/// (sever + 1,000 ms).
pub(super) const PHASE_SEVER: u8 = 7;
