//! OS thread scheduling priority helpers for the egress pacer worker.

use super::*;

/// Scheduling priority the pacer thread should ask the kernel for.
///
/// Both knobs default to unset, which is today's behaviour: no syscall is made
/// and the thread runs at whatever the runtime gave it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct PriorityRequest {
    /// `WEBTRANSPORT_PACER_NICE`, clamped to the portable `-20..=19`.
    pub(super) nice: Option<i32>,
    /// `WEBTRANSPORT_PACER_SCHED=rr:<prio>`, clamped to `1..=99`.
    pub(super) rr_priority: Option<i32>,
    /// A knob was set to something neither form could be read from. Disclosed
    /// rather than defaulted, so a typo in a sweep cell is visible in the
    /// artifact instead of quietly producing a nice-level run.
    pub(super) malformed: bool,
}

/// Read both priority knobs. Pure, so the parse rules are testable without the
/// process-wide memoization `priority_request` adds.
pub(crate) fn parse_priority(nice: Option<&str>, sched: Option<&str>) -> PriorityRequest {
    let mut request = PriorityRequest::default();
    if let Some(raw) = nice {
        match raw.trim().parse::<i32>() {
            Ok(value) => request.nice = Some(value.clamp(-20, 19)),
            Err(_) => request.malformed = true,
        }
    }
    if let Some(raw) = sched {
        match raw.trim().to_ascii_lowercase().strip_prefix("rr:") {
            Some(prio) => match prio.trim().parse::<i32>() {
                Ok(value) => request.rr_priority = Some(value.clamp(1, 99)),
                Err(_) => request.malformed = true,
            },
            None => request.malformed = true,
        }
    }
    request
}

// Exception (A5, 4.9 sibling): filled once, on the pacer worker when it
// first starts, so that one read can race a JavaScript setenv. The pacer
// is experimental and off by default. Expiry: when the addon snapshots its
// environment knobs on the JavaScript thread at module load.
pub(super) fn priority_request() -> &'static PriorityRequest {
    static REQUEST: OnceLock<PriorityRequest> = OnceLock::new();
    REQUEST.get_or_init(|| {
        let nice = std::env::var("WEBTRANSPORT_PACER_NICE").ok();
        let sched = std::env::var("WEBTRANSPORT_PACER_SCHED").ok();
        let request = parse_priority(nice.as_deref(), sched.as_deref());
        if request.malformed {
            crate::warn_invalid_knob(
                &format!(
                    "WEBTRANSPORT_PACER_NICE must be an integer and WEBTRANSPORT_PACER_SCHED must be rr:<prio>, got '{}' / '{}'",
                    nice.unwrap_or_default(),
                    sched.unwrap_or_default()
                ),
                "the unparsable one unset",
            );
        }
        request
    })
}

/// What the kernel says the pacer thread actually got, read back after the
/// calls rather than inferred from them.
///
/// Every field here is an answer to `sched_getscheduler`/`getpriority`, so a
/// `setpriority` that failed for want of `CAP_SYS_NICE` shows the level the
/// thread is really running at and an errno beside it. A failed call is
/// disclosed as the fallback it produced; it is never reported as the level
/// that was asked for.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct PriorityAchieved {
    policy: &'static str,
    rt_priority: i32,
    nice: Option<i32>,
    nice_errno: Option<i32>,
    sched_errno: Option<i32>,
    /// Value of `threadStarts` when this was recorded, so a reader can tell
    /// which pacer thread the disclosure belongs to.
    at_thread_start: u64,
}

pub(super) fn priority_achieved() -> &'static Mutex<Option<PriorityAchieved>> {
    static ACHIEVED: OnceLock<Mutex<Option<PriorityAchieved>>> = OnceLock::new();
    ACHIEVED.get_or_init(|| Mutex::new(None))
}

pub(super) fn priority_json() -> serde_json::Value {
    let request = priority_request();
    let achieved = priority_achieved()
        .lock()
        .ok()
        .and_then(|slot| *slot)
        .map(|a| {
            json!({
                "policy": a.policy,
                "rtPriority": a.rt_priority,
                "nice": a.nice,
                "niceErrno": a.nice_errno,
                "schedErrno": a.sched_errno,
                "atThreadStart": a.at_thread_start,
            })
        });
    json!({
        "requestedNice": request.nice,
        "requestedSchedRrPriority": request.rr_priority,
        "knobMalformed": request.malformed,
        // `null` until a pacer thread has run: nothing has been asked of the
        // kernel yet, so there is nothing to disclose.
        "achieved": achieved,
    })
}

/// Ask for the requested priority on the calling thread, then read back what it
/// got. Called at every pacer-thread spawn, because a respawned thread starts at
/// the runtime's default again.
/// The calling thread's errno, read the way `io::Error::last_os_error` does.
#[cfg(target_os = "linux")]
pub(super) fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// Zero the calling thread's errno, so a call that may legally return `-1`
/// can be told apart from one that failed.
#[expect(
    unsafe_code,
    reason = "errno is only writable through the libc thread-local slot"
)]
#[cfg(target_os = "linux")]
pub(super) fn clear_errno() {
    // SAFETY: `__errno_location` only returns the address of this thread's
    // errno slot.
    let slot = unsafe { libc::__errno_location() };
    // SAFETY: that slot is valid, aligned and owned by the calling thread.
    unsafe { *slot = 0 };
}

#[expect(
    unsafe_code,
    reason = "sched_getparam has no safe binding; the wrapper keeps the call site safe"
)]
#[cfg(all(target_os = "linux", not(test)))]
fn sched_getparam(pid: libc::pid_t, param: &mut libc::sched_param) -> i32 {
    // SAFETY: `param` is valid writable storage for the kernel's answer.
    unsafe { libc::sched_getparam(pid, param) }
}

/// Ask for the requested priority on the calling thread, then read back what it
/// got. Called at every pacer-thread spawn, because a respawned thread starts at
/// the runtime's default again.
///
/// Every call below targets the calling thread (`0`) and reads or writes only
/// its scheduling attributes; `sched_param` is a plain POD the kernel fills in.
#[expect(
    unsafe_code,
    reason = "the scheduler and nice syscalls have no safe binding; one documented call per block"
)]
#[cfg(target_os = "linux")]
pub(super) fn apply_priority(request: &PriorityRequest) -> PriorityAchieved {
    let mut achieved = PriorityAchieved {
        policy: "unknown",
        at_thread_start: THREAD_STARTS.load(Ordering::Relaxed),
        ..Default::default()
    };
    if let Some(prio) = request.rr_priority {
        let param = libc::sched_param {
            sched_priority: prio,
        };
        // SAFETY: `param` lives across the call, which only reads it.
        if unsafe { libc::sched_setscheduler(0, libc::SCHED_RR, &param) } != 0 {
            achieved.sched_errno = Some(errno());
        }
    }
    if let Some(nice) = request.nice {
        // `PRIO_PROCESS` with `who == 0` is the *calling thread* on Linux:
        // nice is a per-thread attribute there, which is the whole reason
        // this knob is Linux-only.
        clear_errno();
        // SAFETY: plain integer arguments; the call touches no caller memory.
        if unsafe { libc::setpriority(libc::PRIO_PROCESS as _, 0, nice) } != 0 && errno() != 0 {
            achieved.nice_errno = Some(errno());
        }
    }
    // SAFETY: plain integer argument; the call touches no caller memory.
    achieved.policy = match unsafe { libc::sched_getscheduler(0) } {
        libc::SCHED_OTHER => "other",
        libc::SCHED_RR => "rr",
        libc::SCHED_FIFO => "fifo",
        libc::SCHED_BATCH => "batch",
        libc::SCHED_IDLE => "idle",
        _ => "unknown",
    };
    let mut param = libc::sched_param { sched_priority: 0 };
    #[cfg(test)]
    use super::tests::sched_getparam;
    if sched_getparam(0, &mut param) == 0 {
        achieved.rt_priority = param.sched_priority;
    }
    // `-1` is a legal nice level, so errno is the only way to tell a real
    // answer from a failure.
    clear_errno();
    // SAFETY: plain integer arguments; the call touches no caller memory.
    let nice = unsafe { libc::getpriority(libc::PRIO_PROCESS as _, 0) };
    achieved.nice = if nice == -1 && errno() != 0 {
        None
    } else {
        Some(nice)
    };
    achieved
}

/// Off Linux the knobs are read and disclosed but never applied.
///
/// `setpriority(PRIO_PROCESS, 0, …)` is process-wide on macOS rather than
/// thread-scoped, so honouring `WEBTRANSPORT_PACER_NICE` there would renice the
/// entire runtime under a name that says "pacer thread" — a measurement lie
/// costlier than the missing lever. `SCHED_RR` has no portable equivalent.
#[cfg(not(target_os = "linux"))]
pub(super) fn apply_priority(_request: &PriorityRequest) -> PriorityAchieved {
    PriorityAchieved {
        policy: "unsupported",
        at_thread_start: THREAD_STARTS.load(Ordering::Relaxed),
        ..Default::default()
    }
}
