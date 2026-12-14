//! Best-effort native allocator collection for explicit `releaseNativeMemory()` calls.
//!
//! Each call requests collection on the calling thread and dispatches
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
    #[cfg(all(target_os = "linux", target_arch = "aarch64", target_env = "gnu"))]
    unsafe {
        // glibc scans its arenas. The return value only says whether any
        // memory was released; this API reports whether collection ran.
        libc::malloc_trim(0);
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64", target_env = "gnu")))]
    {
        unsafe extern "C" {
            fn mi_collect(force: bool);
        }
        unsafe { mi_collect(true) };
    }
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
    fn relief_respects_the_drain_and_disable_controls() {
        const CHILD: &str = "WT_TEST_MEMORY_RELIEF_CHILD";
        const DISABLE: &str = "WEBTRANSPORT_DISABLE_ALLOCATOR_RELIEF";
        if let Ok(mode) = std::env::var(CHILD) {
            for drained in [false, true, true] {
                let report = release_drained_residency(drained);
                let refusal = match (mode.as_str(), drained) {
                    ("disabled", _) => Some("disabled"),
                    ("enabled", false) => Some("not-drained"),
                    ("enabled", true) => None,
                    _ => panic!("unexpected child mode {mode}"),
                };
                assert_eq!(report.refused_reason, refusal);
                assert_eq!(report.applied, refusal.is_none());
                assert_eq!(report.reported_bytes_released, None);
                let platform = match std::env::consts::OS {
                    os @ ("macos" | "linux" | "windows") => os,
                    _ => "other",
                };
                assert_eq!(report.platform, platform);
            }
            return;
        }

        // Other tests may be releasing memory concurrently. Never change
        // their process-wide environment to select this test's policy.
        for mode in ["enabled", "disabled"] {
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command
                .args(["--exact", std::thread::current().name().unwrap()])
                .env(CHILD, mode)
                .env_remove(DISABLE);
            if mode == "disabled" {
                command.env(DISABLE, "1");
            }
            let mut child = command.spawn().unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            loop {
                if let Some(status) = child.try_wait().unwrap() {
                    assert!(status.success(), "allocator relief {mode}");
                    break;
                }
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("allocator relief {mode} child timed out");
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
    }
}
