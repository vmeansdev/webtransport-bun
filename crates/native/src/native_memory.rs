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

/// Whether a relief request ran the allocator collection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Relief {
    Applied,
    /// `WEBTRANSPORT_DISABLE_ALLOCATOR_RELIEF=1` refused the request.
    Disabled,
}

impl Relief {
    pub fn applied(self) -> bool {
        self == Relief::Applied
    }
}

/// Collect free pages on the calling thread.
pub fn release_on_this_thread() -> Relief {
    release_with(|| {})
}

// Only the explicit caller visits the registries. Runtime workers collect
// their own allocator caches without repeating this pass.
pub(crate) fn release_requested_memory() -> Relief {
    release_with(|| {
        crate::session_registry::release_empty_shards();
        crate::spawn_tracked::release_empty_shards();
        crate::server_bridges::release_empty_shards();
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
        if let Some(mut table) = shard.try_write()
            && table.is_empty()
            && table.capacity() != 0
        {
            *table = Default::default();
        }
    }
}

fn release_with(before_collect: impl FnOnce()) -> Relief {
    // Exception (A5, 4.9 sibling): runtime workers read this when they
    // collect their own caches, so it can race a JavaScript setenv. Collection
    // runs only on an explicit releaseNativeMemory() request, and memoizing it
    // would change when the knob takes effect. Expiry: when the addon snapshots
    // its environment knobs on the JavaScript thread at module load.
    if std::env::var_os("WEBTRANSPORT_DISABLE_ALLOCATOR_RELIEF").is_some_and(|v| v == "1") {
        return Relief::Disabled;
    }
    before_collect();
    apply_relief();
    Relief::Applied
}

#[expect(
    unsafe_code,
    reason = "malloc_trim and mi_collect are C allocator calls with no safe binding; one documented block each"
)]
fn apply_relief() {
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
}

pub(crate) fn collection_target(rt: &tokio::runtime::Handle) -> usize {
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
pub(crate) fn collect_workers(rt: &tokio::runtime::Handle) -> usize {
    use std::collections::HashSet;
    use std::sync::{Arc, Mutex, mpsc};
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
                    let applied = release_on_this_thread().applied();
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
        assert_eq!(collection_target(rt.handle()), 1);
        assert_eq!(collect_workers(rt.handle()), 1);
    }

    #[test]
    fn concurrent_and_repeated_relief_counts_each_worker_once() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .build()
            .unwrap();
        std::thread::scope(|scope| {
            let other = scope.spawn(|| collect_workers(rt.handle()));
            let first = collect_workers(rt.handle());
            let second = other.join().unwrap();
            // The scheduler need not use both workers in a bounded wave.
            for count in [first, second, collect_workers(rt.handle())] {
                assert!(
                    (1..=collection_target(rt.handle())).contains(&count),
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
        assert_eq!(collect_workers(rt.handle()), 0);
        assert!(start.elapsed() < std::time::Duration::from_secs(3));
    }

    #[test]
    fn relief_respects_the_disable_control() {
        const CHILD: &str = "WT_TEST_MEMORY_RELIEF_CHILD";
        const DISABLE: &str = "WEBTRANSPORT_DISABLE_ALLOCATOR_RELIEF";
        if let Ok(mode) = std::env::var(CHILD) {
            let expected = match mode.as_str() {
                "enabled" => Relief::Applied,
                "disabled" => Relief::Disabled,
                _ => panic!("unexpected child mode {mode}"),
            };
            for _ in 0..2 {
                let mut ran = false;
                let relief = release_with(|| ran = true);
                assert_eq!(relief, expected, "allocator relief in {mode} mode");
                assert_eq!(
                    ran,
                    relief.applied(),
                    "collection hook must run only when applied"
                );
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
