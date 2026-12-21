// Compact rendering of the join suffix appended to the incomplete-tasks
// error. All vocabulary (phase/milestone names), caps and record types are
// inherited from the parent join diagnostics module.
use super::*;

/// Bounded compact suffix appended to the primary error. The aggregate and
/// ranges cover ALL captured (overdue) tasks and are never truncated; only
/// the per-task detail lines are capped, with the remainder counted.
/// `outcome_of` maps a handle index to its post-abort outcome label.
pub(crate) fn suffix(
    tasks: &JoinTasks,
    cutoff_age_ns: u64,
    scan_ns: u64,
    waits: &[Wait],
    outcome_of: impl Fn(usize) -> &'static str,
) -> String {
    let unknown = waits
        .iter()
        .filter(|w| !w.no_record && w.phase == NO_PHASE)
        .count();
    let no_record = waits.iter().filter(|w| w.no_record).count();
    let mut s = format!(
        "joinDiag cutoffNs={} scanNs={} overdue={} unknown={unknown} noRecord={no_record}",
        cutoff_age_ns,
        scan_ns,
        waits.len()
    );
    // Last-phase counts across every captured (overdue) task, including ones
    // that completed after the abort.
    let mut counts = [0u32; PHASE_NAMES.len()];
    for w in waits {
        if let Some(slot) = counts.get_mut(w.phase as usize) {
            *slot += 1;
        }
    }
    s.push_str(" wait");
    for (phase, name) in PHASE_NAMES.iter().enumerate() {
        if counts[phase] > 0 {
            s.push_str(&format!(" {name}={}", counts[phase]));
        }
    }
    // Relative ranges for launch/ready/ramp/workload start/end vs the shared
    // origin, across all records.
    for (slot, name) in MILESTONE_NAMES.iter().enumerate() {
        let (mut min, mut max) = (u64::MAX, 0u64);
        for record in &tasks.records {
            let value = record.milestones[slot].load(Ordering::Relaxed);
            if value != u64::MAX {
                min = min.min(value);
                max = max.max(value);
            }
        }
        if min != u64::MAX {
            s.push_str(&format!(" range {name}={min}-{max}"));
        }
    }
    // Per-task detail (which tasks are still waiting and for how long),
    // capped; the aggregate above already covers everything.
    let mut shown = 0usize;
    // Reserve room for the trailing "+N more" marker (worst case: shown=0)
    // so the final suffix never exceeds MAX_SUFFIX_BYTES.
    let reserve = if waits.is_empty() {
        0
    } else {
        format!(" +{} more", waits.len()).len()
    };
    for w in waits.iter().take(MAX_DETAIL_LINES) {
        let phase = if w.no_record {
            "noRecord"
        } else if w.phase == NO_PHASE {
            "none"
        } else {
            PHASE_NAMES[w.phase as usize]
        };
        // A transition recorded after the cutoff is an unknown duration;
        // never wrap the subtraction into a bogus positive value.
        let waited = if w.no_record || w.phase == NO_PHASE {
            "unknown".to_string()
        } else {
            match cutoff_age_ns.checked_sub(w.entered_age_ns) {
                Some(delta) => delta.to_string(),
                None => "unknown".to_string(),
            }
        };
        let line = format!(
            " t{} {phase} waitedNs={waited} outcome={}",
            w.index,
            outcome_of(w.index)
        );
        if s.len() + line.len() + reserve > MAX_SUFFIX_BYTES {
            break;
        }
        s.push_str(&line);
        shown += 1;
    }
    if waits.len() > shown {
        s.push_str(&format!(" +{} more", waits.len() - shown));
    }
    s
}
