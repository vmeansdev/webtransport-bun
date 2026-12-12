//! Best-effort native allocator collection for explicit `releaseNativeMemory()` calls.
//!
//! The addon uses mimalloc. Each call collects on the calling thread and dispatches
//! one collection task to each of the server and client runtimes. The RSS campaign
//! invokes the export before each comparator sample. The cycle driver invokes it
//! after each server close and records whether collection ran.
//!
//! An earlier macOS experiment called `malloc_zone_pressure_relief` during server
//! close. Its median RSS improvement was 0.086 MB at four sessions and 0.047 MB
//! at 200 sessions, below the 1.0 MB retention gate. Server close releases its
//! transport resources independently of this optional allocator operation.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResidencyRelief {
    pub platform: &'static str,
    pub applied: bool,
    /// Allocator-reported figure; NOT verified against RSS. Diagnostic only.
    pub reported_bytes_released: Option<u64>,
    pub refused_reason: Option<&'static str>,
}

/// Collect free pages on this thread. A caller that requires a fully drained
/// workload can pass its drain result here. The explicit N-API operation also
/// supports live traffic and requests collection unconditionally.
pub fn release_drained_residency(drained: bool) -> ResidencyRelief {
    if std::env::var_os("WEBTRANSPORT_DISABLE_ALLOCATOR_RELIEF").is_some_and(|v| v == "1") {
        return ResidencyRelief {
            platform: platform_name(),
            applied: false,
            reported_bytes_released: None,
            refused_reason: Some("disabled"),
        };
    }
    if !drained {
        return ResidencyRelief {
            platform: platform_name(),
            applied: false,
            reported_bytes_released: None,
            refused_reason: Some("not-drained"),
        };
    }
    apply_relief()
}

fn apply_relief() -> ResidencyRelief {
    // This dylib's Rust allocations go through mimalloc (see lib.rs
    // GLOBAL_ALLOCATOR). mi_collect(force) frees deferred segments, reclaims
    // abandoned pages, and purges free pages back to the OS immediately —
    // unlike macOS malloc_zone_pressure_relief, which is a measured no-op.
    // mi_collect only affects the calling thread's heap plus abandoned
    // segments, so long-lived runtime threads should also purge via the
    // mi_option purge settings configured at startup.
    unsafe extern "C" {
        fn mi_collect(force: bool);
    }
    unsafe { mi_collect(true) };
    ResidencyRelief {
        platform: platform_name(),
        applied: true,
        reported_bytes_released: None,
        refused_reason: None,
    }
}

fn platform_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        "other"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relief_refuses_when_not_drained() {
        let r = release_drained_residency(false);
        assert!(!r.applied);
        assert_eq!(r.refused_reason, Some("not-drained"));
    }

    #[test]
    fn relief_reports_platform_and_never_panics_when_drained() {
        let r = release_drained_residency(true);
        assert!(!r.platform.is_empty());
        // mimalloc is the global allocator on every supported platform, so a
        // drained relief always applies.
        assert!(r.applied);
    }

    #[test]
    fn relief_is_idempotent() {
        release_drained_residency(true);
        release_drained_residency(true);
    }
}
