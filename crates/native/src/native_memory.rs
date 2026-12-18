//! Best-effort native allocator collection for explicit `releaseNativeMemory()` calls.
//!
//! Each call requests collection on the calling thread and dispatches
//! bounded collection tasks to the server and client runtimes. The RSS campaign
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
    release_with(drained, || {})
}

// Only the explicit caller visits the registries. Runtime workers collect
// their own allocator caches without repeating this pass.
pub(crate) fn release_requested_memory() -> ResidencyRelief {
    release_with(true, || {
        crate::session_registry::release_empty_shards();
        crate::spawn_tracked::release_empty_shards();
    })
}

pub(crate) fn release_empty_shards<K: Eq + std::hash::Hash, V>(
    registry: &once_cell::sync::Lazy<dashmap::DashMap<K, V>>,
) {
    let Some(map) = once_cell::sync::Lazy::get(registry) else {
        return;
    };
    for shard in map.shards() {
        // Check and replace under the same guard. Skip busy shards even if
        // the calling thread itself owns a read guard.
        if let Some(mut table) = shard.try_write() {
            if table.is_empty() && table.capacity() != 0 {
                *table = Default::default();
            }
        }
    }
}

fn release_with(drained: bool, before_collect: impl FnOnce()) -> ResidencyRelief {
    // Exception (A5, 4.9 sibling): runtime workers read this when they
    // collect their own caches, so it can race a JavaScript setenv. Collection
    // runs only on an explicit releaseNativeMemory() request, and memoizing it
    // would change when the knob takes effect. Expiry: when the addon snapshots
    // its environment knobs on the JavaScript thread at module load.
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
    before_collect();
    apply_relief()
}

fn apply_relief() -> ResidencyRelief {
    #[cfg(all(
        target_os = "linux",
        any(target_arch = "aarch64", target_arch = "x86_64"),
        target_env = "gnu"
    ))]
    // SAFETY: malloc_trim has no preconditions and may run on any thread.
    unsafe {
        // glibc scans its arenas. The return value only says whether any
        // memory was released; this API reports whether collection ran.
        libc::malloc_trim(0);
    }
    #[cfg(not(all(
        target_os = "linux",
        any(target_arch = "aarch64", target_arch = "x86_64"),
        target_env = "gnu"
    )))]
    {
        // SAFETY: mimalloc's C header declares `void mi_collect(bool force)`.
        unsafe extern "C" {
            fn mi_collect(force: bool);
        }
        // SAFETY: mi_collect may run on any thread and touches only its heap.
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

pub(crate) fn collection_target(rt: &tokio::runtime::Runtime) -> usize {
    // malloc_trim scans all arenas. Preserve the existing single dispatch.
    if cfg!(all(
        target_os = "linux",
        any(target_arch = "aarch64", target_arch = "x86_64"),
        target_env = "gnu"
    )) {
        1
    } else {
        rt.metrics().num_workers()
    }
}

/// Mimalloc heaps belong to threads. An arbitrary spawn only collects one heap.
/// Try bounded waves without making any runtime worker wait for another one.
/// The caller counts only distinct workers which finished collecting.
pub(crate) fn collect_workers(rt: &tokio::runtime::Runtime) -> usize {
    use std::collections::HashSet;
    use std::sync::{mpsc, Arc, Mutex};
    use std::time::{Duration, Instant};

    let target = collection_target(rt);
    let deadline = Instant::now() + Duration::from_millis(500);
    let visited = Arc::new(Mutex::new(HashSet::with_capacity(target)));
    let mut completed = 0;
    for wave in 0..32 {
        if wave > 0 {
            // Let the scheduler park between waves instead of repeatedly
            // handing all requests to the same recently active worker.
            std::thread::sleep(
                Duration::from_micros(250).min(deadline.saturating_duration_since(Instant::now())),
            );
        }
        if Instant::now() >= deadline {
            break;
        }
        let (tx, rx) = mpsc::sync_channel(target);
        for _ in 0..target {
            let tx = tx.clone();
            let visited = visited.clone();
            rt.spawn(async move {
                let id = std::thread::current().id();
                // A set of ids: usable whatever a panicking holder left.
                let first = || visited.lock().unwrap_or_else(|e| e.into_inner()).insert(id);
                if Instant::now() < deadline && first() {
                    let applied = release_drained_residency(true).applied;
                    let _ = tx.try_send(applied);
                }
            });
        }
        drop(tx);
        while let Ok(applied) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            completed += usize::from(applied);
        }
        if completed == target || Instant::now() >= deadline {
            break;
        }
    }
    completed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(all(
        target_os = "linux",
        target_env = "gnu",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ))]
    // lib.rs selects System under Miri, which cannot run mmap.
    #[cfg(not(miri))]
    #[test]
    fn mapped_linux_addon_uses_one_process_wide_trim_per_runtime() {
        let _: crate::NativeAllocator = crate::arm64_allocator::NativeAllocator;
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .build()
            .unwrap();
        assert_eq!(collection_target(&rt), 1);
        assert_eq!(collect_workers(&rt), 1);
    }

    #[test]
    fn concurrent_and_repeated_relief_counts_each_worker_once() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .build()
            .unwrap();
        std::thread::scope(|scope| {
            let other = scope.spawn(|| collect_workers(&rt));
            let first = collect_workers(&rt);
            let second = other.join().unwrap();
            // The scheduler need not use both workers in a bounded wave.
            for count in [first, second, collect_workers(&rt)] {
                assert!(
                    (1..=collection_target(&rt)).contains(&count),
                    "distinct completed workers: {count}"
                );
            }
        });
    }

    #[test]
    fn stalled_runtime_does_not_report_collection_or_block_the_caller_indefinitely() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let start = std::time::Instant::now();
        assert_eq!(collect_workers(&rt), 0);
        assert!(start.elapsed() < std::time::Duration::from_secs(3));
    }

    #[test]
    fn relief_respects_the_drain_and_disable_controls() {
        const CHILD: &str = "WT_TEST_MEMORY_RELIEF_CHILD";
        const DISABLE: &str = "WEBTRANSPORT_DISABLE_ALLOCATOR_RELIEF";
        if let Ok(mode) = std::env::var(CHILD) {
            for drained in [false, true, true] {
                let mut ran = false;
                let report = release_with(drained, || ran = true);
                let refusal = match (mode.as_str(), drained) {
                    ("disabled", _) => Some("disabled"),
                    ("enabled", false) => Some("not-drained"),
                    ("enabled", true) => None,
                    _ => panic!("unexpected child mode {mode}"),
                };
                assert_eq!(report.refused_reason, refusal);
                assert_eq!(ran, refusal.is_none());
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
            command.env(CHILD, mode).env_remove(DISABLE);
            if mode == "disabled" {
                command.env(DISABLE, "1");
            }
            // Keep both child reports visible to the platform mutation runner.
            crate::lib_tests::run_exact_child_with_report(
                command,
                std::thread::current().name().unwrap(),
                std::time::Duration::from_secs(10),
                |report| print!("{report}"),
            )
            .unwrap_or_else(|e| panic!("allocator relief {mode}: {e}"));
        }
    }
}

#[cfg(test)]
#[path = "registry_relief_tests.rs"]
mod registry_relief_tests;
