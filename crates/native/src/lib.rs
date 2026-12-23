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

pub mod client;
pub mod client_stream;
pub mod datagram_batch_napi;
pub mod datagram_mirror_napi;
pub mod datagram_reflector_napi;
mod env_teardown;
mod event_sink_napi;
mod host;
mod metrics_napi;
mod napi_diagnostics;
mod napi_error;
pub mod native_memory;
pub(crate) mod options_json;
pub mod payload_buffer;
pub mod prometheus_napi;
mod promise_napi;
pub mod read_group;
pub mod server_napi;
pub mod session_napi;
mod tsfn_slot;
mod tsfn_status;
pub mod zero_rtt_napi;

// The core's modules, by the names they have there.
use webtransport_core::{
    ack_cadence, async_ops, client_log, close_info, datagram_batch, datagram_driver,
    datagram_mirror, datagram_reflector, egress_pacer, engine, error, event_batcher, limits,
    metrics, panic_guard, process, quic_lb, quic_runtime, rate_limit, reuseport_steering,
    runtime_events, send_path_diagnostics, server, server_config, server_spawn, server_tls,
    session, session_registry, stream_sink, transport_memory, udp_send_batch, zero_rtt,
};

#[cfg(test)]
use webtransport_core::{server_metrics, test_support};

pub use napi_diagnostics::*;
