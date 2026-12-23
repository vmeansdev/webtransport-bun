//! Free N-API diagnostic, smoke-test, and memory-release exports.

use crate::host::{client_runtime, server_runtime};
use crate::napi_error::IntoNapi;
use crate::{
    client_stream, metrics_napi, native_memory, panic_guard, payload_buffer, transport_memory,
};
use napi::{Env, JsObject};
use napi_derive::napi;

/// Returns a greeting string. Use this to verify the native addon loads.
#[napi]
pub fn smoke_test() -> String {
    panic_guard::catch_panic(|| {
        let _ = server_runtime();
        Ok("webtransport-native is alive!".to_string())
    })
    .unwrap_or_else(|_| "webtransport-native (panic recovered)".to_string())
}

/// Client pool metrics snapshot (hits, misses, evictions), for observability.
/// Wrapped in `catch_panic` like every other `#[napi]` export: a panic (e.g. a
/// poisoned pool mutex) must not unwind across the FFI boundary (UB).
#[napi]
pub fn client_pool_metrics_snapshot() -> napi::Result<metrics_napi::ClientPoolMetricsSnapshot> {
    crate::napi_error::catch_panic(|| {
        let s = crate::host::engine().client_pool.metrics();
        Ok(metrics_napi::ClientPoolMetricsSnapshot {
            hits: s.hits as u32,
            misses: s.misses as u32,
            evict_idle: s.evict_idle as u32,
            evict_broken: s.evict_broken as u32,
        })
    })
}

/// Returns the server runtime's worker-thread count, read from the live runtime
/// rather than restated as a literal, so callers observe what was actually
/// built. Expected to be 2; see `build_server_runtime`.
#[napi]
pub fn runtime_worker_count() -> u32 {
    panic_guard::catch_panic(|| Ok(server_runtime().metrics().num_workers() as u32)).unwrap_or(0)
}

/// Read process-wide native stream-handle ownership without retaining a
/// ServerHandle. The release harness uses this after dropping JS server
/// closures so finalizer timing cannot make the post-close sample stale.
#[napi]
pub fn native_stream_handles_snapshot() -> metrics_napi::NativeStreamHandlesSnapshot {
    let (bidi, uni_send, uni_recv) = client_stream::live_native_stream_handles();
    metrics_napi::NativeStreamHandlesSnapshot {
        bidi_handles_live: bidi as u32,
        uni_send_handles_live: uni_send as u32,
        uni_recv_handles_live: uni_recv as u32,
    }
}

/// Event batcher tasks still running, server and client alike: each server
/// holds two, and each connect with a log callback one until its session
/// ends. Diagnostic only.
#[napi]
pub fn native_event_batchers_live() -> u32 {
    crate::event_batcher::live_event_batchers() as u32
}

/// Open servers a JavaScript environment's teardown would still close: each
/// one from its create until it is closed or finalized. Diagnostic only.
#[napi]
pub fn native_unclosed_servers() -> u32 {
    crate::server_napi::unclosed_servers() as u32
}

/// A promise made and settled as `ServerHandle::close` settles its own, so a
/// test can reach every outcome: `"resolve"` and `"reject"` settle from a
/// runtime thread, `"unsettled"` drops the settler there unsettled (as a
/// panicking drain drops it), and `"reject-now"` rejects before this returns
/// (as close's failed first step does). `"value"` and `"value-panics"` run
/// as a session operation does, through `spawn_settled` on the N-API
/// runtime: the first resolves to a string made on the JS thread, the second
/// unwinds and drops its settler unsettled. Diagnostic only.
#[napi(ts_return_type = "Promise<string | undefined>")]
pub fn native_promise_probe(env: Env, mode: String) -> napi::Result<JsObject> {
    use crate::promise_napi::SpawnSettled;
    const UNSETTLED: &str = "E_INTERNAL: promise probe ended unsettled";
    match mode.as_str() {
        "value" => {
            return env.spawn_settled(UNSETTLED, async { Ok("probe value".to_string()) });
        }
        "value-panics" => return env.spawn_settled(UNSETTLED, async { unwind() }),
        _ => {}
    }
    if !matches!(
        mode.as_str(),
        "resolve" | "reject" | "unsettled" | "reject-now"
    ) {
        return Err(napi::Error::new(
            napi::Status::InvalidArg,
            format!("TypeError: unknown promise probe mode {mode:?}"),
        ));
    }
    let (promise, settle) = crate::promise_napi::promise::<()>(&env, UNSETTLED)?;
    let rejected = || {
        Err(crate::error::WtError::exact(
            "E_INTERNAL: promise probe rejected",
        ))
    };
    match mode.as_str() {
        "resolve" => drop(server_runtime().spawn(async move { settle.settle(Ok(())) })),
        "reject" => drop(server_runtime().spawn(async move { settle.settle(rejected()) })),
        "unsettled" => drop(server_runtime().spawn(async move { drop(settle) })),
        _ => settle.settle(rejected()),
    }
    Ok(promise)
}

/// Ends the probe's task as a panic does, without the panic hook's report.
fn unwind() -> crate::error::WtResult<String> {
    std::panic::resume_unwind(Box::new(()))
}

/// Which delivery path payloads actually took this process: `"arraybuffer"`
/// (default) or `"buffer-copy"` (the `WEBTRANSPORT_PAYLOAD_DELIVERY` escape
/// hatch). Read-only — it reports the already-resolved decision and neither
/// rereads nor mutates the environment, so it can never disagree with the
/// conversion that payloads are getting.
#[napi]
pub fn native_payload_delivery_mode() -> &'static str {
    payload_buffer::payload_delivery_mode().as_str()
}

/// What flow-control config a `createServer`/`connect` limits JSON resolves
/// to. Pure function of the argument — it configures nothing and reads no
/// process state — so a caller can confirm that an explicit `receiveWindow`
/// (or the governor-derived default) is the value the transport would get.
#[napi]
pub fn native_transport_windows(
    limits_json: String,
) -> napi::Result<metrics_napi::TransportWindowsSnapshot> {
    let limits = crate::options_json::limits_from_json(&limits_json).into_napi()?;
    let policy = transport_memory::TransportMemoryPolicy::from_limits(&limits);
    Ok(metrics_napi::TransportWindowsSnapshot {
        stream_receive_window: policy.stream_receive_window.get() as f64,
        receive_window: policy.receive_window.get() as f64,
        send_window: policy.send_window.get() as f64,
        datagram_channel_capacity: policy.datagram_channel_capacity as f64,
    })
}

/// The inclusive payload size at or below which delivery stays engine-owned.
/// Larger payloads take the accounted external handover. Diagnostic only.
#[napi]
pub fn native_payload_engine_owned_max_bytes() -> f64 {
    payload_buffer::ENGINE_OWNED_MAX_BYTES as f64
}

/// Internal test seam: materialize a batch of payloads through napi-rs's real
/// per-element array conversion, so the branch a batch delivery takes is the
/// branch under test. It copies its input and hands back `PayloadBuffer`s; it
/// reimplements neither materialization nor accounting, and no production
/// session path calls it.
#[napi]
pub fn materialize_payload_batch_for_tests(
    payloads: Vec<napi::bindgen_prelude::Buffer>,
) -> Vec<payload_buffer::PayloadBuffer> {
    payloads
        .into_iter()
        .map(|buffer| {
            payload_buffer::PayloadBuffer::from(bytes::Bytes::from(buffer.as_ref().to_vec()))
        })
        .collect()
}

/// Controls whether panic diagnostics include full panic payloads.
/// Default is false (redacted/minimal). Enable only for local debugging.
#[napi]
pub fn set_panic_log_verbose(enabled: bool) {
    panic_guard::set_panic_log_verbose(enabled);
}

/// Leak-forensics: how many futures are currently parked inside each
/// instrumented await (see client_stream::await_probe). Diagnostic only.
#[napi]
pub fn native_await_probe_snapshot() -> std::collections::HashMap<String, i64> {
    client_stream::await_probe::snapshot()
        .into_iter()
        .map(|(name, value)| (name.to_string(), value))
        .collect()
}

/// Force-return freed native allocator memory to the OS.
///
/// Collect on the calling thread, then request collection on distinct workers
/// of each dedicated runtime. Coverage is best-effort.
/// Each wait is bounded to 500 ms. The result reports the calling thread's
/// collection. Runtime sampling and operators can request this after load.
#[napi]
pub fn release_native_memory() -> bool {
    panic_guard::catch_panic(|| {
        let relief = native_memory::release_requested_memory(crate::host::engine());
        if relief.applied() {
            for rt in [server_runtime(), client_runtime()] {
                let completed = native_memory::collect_workers(rt);
                if completed < native_memory::collection_target(rt) {
                    crate::process::report!(
                        "webtransport-native: allocator relief reached {completed}/{} workers",
                        native_memory::collection_target(rt)
                    );
                }
            }
        }
        Ok(relief.applied())
    })
    .unwrap_or(false)
}

#[cfg(test)]
#[test]
fn the_worker_count_is_read_from_the_running_server_runtime() {
    let workers = server_runtime().metrics().num_workers();
    assert_eq!(runtime_worker_count() as usize, workers);
}
