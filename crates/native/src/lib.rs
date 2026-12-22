//! WebTransport native addon for Bun (napi-rs).
//!
//! This is the Rust side of the webtransport-bun project.
//! It owns a dedicated Tokio runtime thread and communicates
//! with JS via bounded channels + ThreadsafeFunction.

// Use glibc plus separately mapped UDP receive batches on Linux arm64 and x64
// and mimalloc on other targets.
#[cfg(not(any(
    miri,
    all(
        target_os = "linux",
        any(target_arch = "aarch64", target_arch = "x86_64"),
        target_env = "gnu"
    )
)))]
use mimalloc::MiMalloc as NativeAllocator;
#[cfg(all(
    target_os = "linux",
    target_env = "gnu",
    any(target_arch = "aarch64", target_arch = "x86_64")
))]
mod arm64_allocator;
#[cfg(all(
    not(miri),
    target_os = "linux",
    any(target_arch = "aarch64", target_arch = "x86_64"),
    target_env = "gnu"
))]
use arm64_allocator::NativeAllocator;
// Miri cannot call into C allocators.
#[cfg(miri)]
use std::alloc::System as NativeAllocator;

#[cfg(not(test))]
#[global_allocator]
static GLOBAL_ALLOCATOR: NativeAllocator = NativeAllocator;

#[cfg(test)]
#[global_allocator]
static GLOBAL_ALLOCATOR: alloc_counter::CountingAllocator = alloc_counter::CountingAllocator;

#[cfg(test)]
pub(crate) mod alloc_counter {
    use std::alloc::{GlobalAlloc, Layout};
    use std::cell::Cell;

    thread_local! {
        static ARMED: Cell<bool> = const { Cell::new(false) };
        static COUNT: Cell<u64> = const { Cell::new(0) };
    }

    pub(crate) struct CountingAllocator;

    #[expect(
        unsafe_code,
        reason = "a counting GlobalAlloc must be an unsafe impl; each method forwards to NativeAllocator in one documented block"
    )]
    // SAFETY: every method forwards its arguments unchanged to NativeAllocator.
    // The counters are const thread-locals, which never allocate.
    unsafe impl GlobalAlloc for CountingAllocator {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            if ARMED.with(Cell::get) {
                COUNT.with(|c| c.set(c.get() + 1));
            }
            // SAFETY: the caller's contract, forwarded.
            unsafe { super::NativeAllocator.alloc(layout) }
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            // SAFETY: the caller's contract, forwarded.
            unsafe { super::NativeAllocator.dealloc(ptr, layout) }
        }

        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            if ARMED.with(Cell::get) {
                COUNT.with(|c| c.set(c.get() + 1));
            }
            // SAFETY: the caller's contract, forwarded.
            unsafe { super::NativeAllocator.alloc_zeroed(layout) }
        }

        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            if ARMED.with(Cell::get) {
                COUNT.with(|c| c.set(c.get() + 1));
            }
            // SAFETY: the caller's contract, forwarded.
            unsafe { super::NativeAllocator.realloc(ptr, layout, new_size) }
        }
    }

    /// Run `f` with this thread's allocations counted. Only same-thread
    /// allocations are observed — drive measured work on the current thread.
    pub(crate) fn measure<R>(f: impl FnOnce() -> R) -> (R, u64) {
        COUNT.with(|c| c.set(0));
        ARMED.with(|a| a.set(true));
        let result = f();
        ARMED.with(|a| a.set(false));
        (result, COUNT.with(Cell::get))
    }
}

use once_cell::sync::Lazy;
use tokio::runtime::Runtime;

pub mod ack_cadence;
pub mod async_ops;
pub mod client;
pub(crate) mod client_log;
pub mod client_pool;
pub mod client_stream;
mod close_info;
mod datagram_batch;
pub mod datagram_batch_napi;
mod datagram_driver;
pub mod datagram_mirror;
pub mod datagram_reflector;
pub mod egress_pacer;
mod endpoint_cut;
mod env_teardown;
pub mod error;
mod event_batcher;
pub mod histogram;
pub mod limits;
pub mod metrics;
mod metrics_napi;
mod napi_diagnostics;
mod napi_error;
pub mod native_memory;
pub(crate) mod options_json;
pub mod panic_guard;
pub mod payload_buffer;
mod promise_napi;
pub mod quic_lb;
pub mod quic_runtime;
pub mod rate_limit;
pub mod read_group;
pub(crate) mod read_ownership;
pub mod reuseport_steering;
mod runtime_events;
mod send_path_diagnostics;
pub mod server;
mod server_accept;
mod server_bridges;
mod server_config;
pub mod server_metrics;
pub mod server_napi;
pub mod server_spawn;
pub mod server_tls;
pub mod session;
pub mod session_napi;
pub mod session_registry;
pub mod socket_witness;
pub mod spawn_tracked;
pub(crate) mod stream_fault;
pub mod stream_sink;
pub mod transport_memory;
mod tsfn_slot;
pub mod udp_send_batch;
pub mod zero_rtt;
pub mod zero_rtt_napi;

#[cfg(test)]
mod lib_tests;

pub(crate) use close_info::{IDLE_TIMEOUT_CLOSE_CODE, resolve_close_info};
pub use close_info::{
    LogEvent, SERVER_CLOSING_CLOSE_CODE, SERVER_CLOSING_CLOSE_REASON, SessionAccepted, SessionEvent,
};
pub(crate) use event_batcher::{
    EventSink, TsfnSink, live_event_batchers, log_callback_bridge, spawn_event_batcher, tsfn_sink,
};
pub use napi_diagnostics::*;
pub(crate) use runtime_events::{
    LogLevel, LogText, emit_log, report_channel_closed, report_channel_failure, report_tsfn_status,
    server_udp_send_buffer_bytes,
};
pub(crate) use server_accept::spawn_wtransport_server;

#[cfg(test)]
use runtime_events::{
    CHANNEL_DELIVERY_FAILURE_COUNT, TSFN_DELIVERY_FAILURE_COUNT,
    parse_server_udp_send_buffer_bytes, parse_stderr_warnings, send_startup_result,
    tsfn_status_message,
};
#[cfg(test)]
use server_accept::{DISCARD_DRAIN_CONCURRENCY, SessionCounters, run_bounded_discard};

// ---------------------------------------------------------------------------
// Global Tokio runtime singleton
// ---------------------------------------------------------------------------

/// Default server worker count. Every measured alternative was worse (macOS:
/// 89k/s at two, 82k/s at four, 48k/s at ten), so two remains the default and
/// nothing derives it from `available_parallelism()`.
pub(crate) const DEFAULT_SERVER_WORKER_THREADS: usize = 2;

/// Report an invalid value of an unsupported internal tuning knob.
pub(crate) fn warn_invalid_knob(message: &str, default: &str) {
    crate::runtime_events::report_stderr!(
        "webtransport-native: warning: {message}; ignoring it and using the default ({default})"
    );
}

/// Parse `WEBTRANSPORT_NATIVE_SERVER_WORKERS`. Unset is the measured default;
/// a plain decimal integer in 1..=8 is honoured; everything else is an error
/// the caller reports once and replaces with the default.
fn parse_server_worker_threads(raw: Option<&str>) -> Result<usize, ()> {
    let Some(raw) = raw else {
        return Ok(DEFAULT_SERVER_WORKER_THREADS);
    };
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(());
    }
    match raw.parse::<usize>() {
        Ok(n) if (1..=8).contains(&n) => Ok(n),
        _ => Err(()),
    }
}

/// Effective server worker count, resolved once per process.
pub(crate) fn server_worker_threads() -> usize {
    static RESOLVED: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *RESOLVED.get_or_init(|| {
        let raw = std::env::var("WEBTRANSPORT_NATIVE_SERVER_WORKERS").ok();
        match parse_server_worker_threads(raw.as_deref()) {
            Ok(n) => n,
            Err(()) => {
                warn_invalid_knob(
                    &format!(
                        "WEBTRANSPORT_NATIVE_SERVER_WORKERS must be an integer 1..=8, got '{}'",
                        raw.unwrap_or_default()
                    ),
                    "2",
                );
                DEFAULT_SERVER_WORKER_THREADS
            }
        }
    })
}

/// Server runtime: drives the WebTransport server and all server-side stream bridges.
/// `scripts/check-doc-truth.ts` pins the default and the resolver.
pub(crate) static RUNTIME: Lazy<Runtime> = Lazy::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(server_worker_threads())
        .enable_all()
        .thread_name("wt-server")
        .build()
        .unwrap_or_else(|e| {
            crate::runtime_events::report_stderr!(
                "webtransport-native: FATAL E_INTERNAL: failed to create server Tokio runtime: {}",
                e
            );
            std::process::abort();
        })
});

/// Client runtime: drives client connections and client-side stream bridges.
/// Isolated from server to avoid same-process deadlock when client+server share a process.
pub(crate) static CLIENT_RUNTIME: Lazy<Runtime> = Lazy::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .thread_name("wt-client")
        .build()
        .unwrap_or_else(|e| {
            crate::runtime_events::report_stderr!(
                "webtransport-native: FATAL E_INTERNAL: failed to create client Tokio runtime: {}",
                e
            );
            std::process::abort();
        })
});
