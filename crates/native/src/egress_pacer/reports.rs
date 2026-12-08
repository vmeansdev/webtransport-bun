//! Egress pacer admission math and deferred failure report ring.

use super::*;

/// Pure so the admission rule is testable without a thread: the tail past the
/// bound becomes `E_WOULD_BLOCK`, which is the code a caller already handles for
/// a target with no byte budget.
/// How many of `candidates` (already within the target-count bound) also fit
/// the byte cap: the job's payload is charged once, then each target its id
/// length plus [`TARGET_OVERHEAD_BYTES`], in order. Returns the count and the
/// bytes the admitted job would charge.
pub(crate) fn admit_by_bytes(
    pending_bytes: u64,
    payload_len: usize,
    candidates: &[String],
    max_bytes: u64,
) -> (usize, u64) {
    let mut charged = payload_len as u64;
    if pending_bytes.saturating_add(charged) > max_bytes {
        return (0, 0);
    }
    let mut admitted = 0;
    for target in candidates {
        let next = charged + target.len() as u64 + TARGET_OVERHEAD_BYTES;
        if pending_bytes.saturating_add(next) > max_bytes {
            break;
        }
        charged = next;
        admitted += 1;
    }
    if admitted == 0 {
        (0, 0)
    } else {
        (admitted, charged)
    }
}

pub(crate) fn admit_count(pending: u64, wanted: usize, max_pending: u64) -> usize {
    let room = max_pending.saturating_sub(pending);
    (wanted as u64).min(room) as usize
}

/// The same rule as [`admit_count`], answered **per index**.
///
/// The mirror envelope is a *set, not a prefix* — design M4,
/// `tools/bench/mirror-send/mirror-send-design.md:203-214`: subscriber 4 being
/// refused says nothing about subscriber 5, so every target carries its own
/// decision and a refusal is reported at its own index. The earlier
/// `targets[..admitted]` slice reintroduced exactly the prefix shape M4
/// rejected: which targets travelled was decided by position, and the job held a
/// range rather than a set.
///
/// The bound itself stays one number — there is one queue and one count of room
/// in it — but the *decision* is per index, and [`submit`] gathers the job from
/// the admitted indices and reports each refusal at its own. That is the whole
/// difference from the `targets[..admitted]` slice, and it is the difference
/// between a set and a prefix: a per-target rule added here (a duplicate
/// suppressor, a per-session bound) changes only this map, and the envelope
/// stays a set without anything downstream moving.
pub(crate) fn admit_per_index(pending: u64, wanted: usize, max_pending: u64) -> Vec<bool> {
    let room = admit_count(pending, wanted, max_pending);
    (0..wanted).map(|index| index < room).collect()
}

/// Fixed capacity of the deferred-report ring.
///
/// Bounded by construction rather than by caller discipline: a caller that never
/// polls `readMirrorReports` costs this constant, not a growth path. The ring is
/// process-wide because the pacer is — one schedule per process — and each entry
/// is scoped to the server that submitted the job, so a drain only ever sees its
/// own targets.
pub(super) const MIRROR_REPORTS_CAP: usize = 4_096;

/// One deferred per-target failure, waiting to be drained.
pub(super) struct Report {
    owner_server_id: u64,
    target: Arc<str>,
    /// `crate::datagram_mirror::MirrorFailure` as its wire `u8`, so the paced
    /// path and the synchronous path decode through the same table.
    code: u8,
}

pub(super) fn reports() -> &'static Mutex<VecDeque<Report>> {
    static REPORTS: OnceLock<Mutex<VecDeque<Report>>> = OnceLock::new();
    REPORTS.get_or_init(|| Mutex::new(VecDeque::with_capacity(MIRROR_REPORTS_CAP)))
}

pub(super) static REPORTS_DROPPED: AtomicU64 = AtomicU64::new(0);

/// Record one deferred failure: count it, and keep its identity if the ring has
/// room.
///
/// `DEFERRED_FAILURES` and the ring move together on every path through here,
/// including the ones that lose the entry, which is what makes
/// `drained + mirrorReportsDropped == deferredFailures` a falsifier for the
/// reporting path rather than a hope.
pub(super) fn record_report(owner_server_id: u64, target: &str, code: &'static str) {
    DEFERRED_FAILURES.fetch_add(1, Ordering::Relaxed);
    let failure = crate::datagram_mirror::MirrorFailure::from_code(code);
    let Ok(mut ring) = reports().lock() else {
        // A poisoned ring loses the entry; saying so keeps the identity above
        // true instead of quietly breaking it.
        REPORTS_DROPPED.fetch_add(1, Ordering::Relaxed);
        return;
    };
    while ring.len() >= MIRROR_REPORTS_CAP {
        ring.pop_front();
        REPORTS_DROPPED.fetch_add(1, Ordering::Relaxed);
    }
    ring.push_back(Report {
        owner_server_id,
        target: Arc::from(target),
        code: failure as u8,
    });
}

/// Take up to `max` of this server's pending reports, oldest first.
///
/// Entries belonging to another server in the process are stepped over and left
/// where they are, so two servers sharing one pacer never drain each other's
/// subscriber ids and neither can starve the other by not polling.
pub(crate) fn drain_reports(owner_server_id: u64, max: usize) -> Vec<(String, u8)> {
    let mut drained = Vec::new();
    if max == 0 {
        return drained;
    }
    let Ok(mut ring) = reports().lock() else {
        return drained;
    };
    let mut index = 0;
    while index < ring.len() && drained.len() < max {
        if ring[index].owner_server_id == owner_server_id {
            let report = ring.remove(index).expect("index is in range");
            drained.push((report.target.to_string(), report.code));
        } else {
            index += 1;
        }
    }
    drained
}

/// Reports lost to ring overflow since process start. Process-wide, like the
/// ring itself.
pub(crate) fn reports_dropped() -> u64 {
    REPORTS_DROPPED.load(Ordering::Relaxed)
}
