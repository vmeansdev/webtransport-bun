//! NAPI bindings for ServerHandle. Risk-module coverage floors target `server.rs` logic.
use crate::napi_error::{IntoNapi, NapiReturn};
use napi::bindgen_prelude::Uint8Array;
use napi::{Env, JsFunction, JsObject, Result};
use napi_derive::napi;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::error::{WtResult, from_reason as wt_from_reason};
use crate::panic_guard;
use crate::server::{
    CloseDrainTiming, ServerRuntimeState, parse_tls_resolver_config, remove_sni_cert_state,
    replace_sni_certs_state, rotate_default_cert, rotate_tls_config, set_unknown_sni_policy_state,
    tls_snapshot_from_state, upsert_sni_cert_state, wait_for_server_drain,
};
use crate::server_metrics::ServerMetrics;
use crate::server_spawn::spawn_server_instance;
use crate::{LogEvent, SessionEvent};

static SERVER_ID_COUNTER: AtomicU64 = AtomicU64::new(1);

#[napi]
pub struct ServerHandle {
    port: u32,
    core: Arc<ServerCore>,
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        teardown::forget(self.core.server_id);
    }
}

// The constructor has an impl of its own because napi emits each method twice
// and only one copy lints: an `expect` on the method itself stays unfulfilled
// on the other copy, while one on the impl is fulfilled by the copy that lints.
#[napi]
#[expect(
    clippy::too_many_arguments,
    reason = "mirrors the JS ServerHandle constructor, whose arguments napi passes positionally"
)]
impl ServerHandle {
    #[napi(constructor)]
    pub fn new(
        env: Env,
        port: u32,
        host: String,
        debug: bool,
        tls_config_json: String,
        limits_json: String,
        rate_limits_json: String,
        server_opts_json: String,
        on_session: JsFunction,
        log_fn: JsFunction,
    ) -> Result<Self> {
        Self::new_impl(
            env,
            port,
            host,
            debug,
            tls_config_json,
            limits_json,
            rate_limits_json,
            server_opts_json,
            on_session,
            log_fn,
        )
    }
}

#[napi]
impl ServerHandle {
    #[napi(getter)]
    pub fn port(&self) -> u32 {
        panic_guard::catch_panic(|| Ok(self.port)).unwrap_or(0)
    }

    #[napi]
    pub fn server_udp_send_buffer_bytes(&self) -> u32 {
        panic_guard::catch_panic(|| Ok(crate::server_udp_send_buffer_bytes().unwrap_or(0) as u32))
            .unwrap_or(0)
    }

    #[napi]
    pub fn tls_snapshot(&self) -> NapiReturn<crate::metrics_napi::ServerTlsSnapshot> {
        self.with_state(|s| tls_snapshot_from_state(s).map(Into::into))
            .into_napi()
    }

    #[napi(ts_return_type = "Promise<void>")]
    pub fn close(&self, env: Env) -> Result<JsObject> {
        self.close_impl(&env)
    }

    #[napi(js_name = "sendDatagramMirror")]
    pub fn send_datagram_mirror(
        &self,
        targets: Vec<String>,
        payload: Uint8Array,
    ) -> crate::datagram_mirror::DatagramMirrorResult {
        // One snapshot per call, shared by reference with every target: N
        // copies out of JavaScript become one, and a writer to a shared buffer
        // (a SharedArrayBuffer view from a Worker) cannot hand targets
        // different bytes. Keep the copy.
        let payload = payload.as_ref().to_vec();
        crate::session::send_datagram_mirror_for_owner(
            self.core.server_id,
            &targets,
            &payload,
            &self.core.metrics,
        )
        .into_napi()
    }

    #[napi(js_name = "setDatagramReflector")]
    pub fn set_datagram_reflector(
        &self,
        rule: Option<crate::datagram_reflector::DatagramReflectorRuleInput>,
    ) -> Result<()> {
        self.set_datagram_reflector_impl(rule)
    }

    #[napi(js_name = "sendDatagramMirrorPaced")]
    pub fn send_datagram_mirror_paced(
        &self,
        targets: Vec<String>,
        payload: Uint8Array,
    ) -> crate::datagram_mirror::DatagramMirrorAdmission {
        crate::session::send_datagram_mirror_paced_for_owner(
            self.core.server_id,
            targets,
            payload.to_vec(),
            &self.core.metrics,
        )
        .map(crate::datagram_mirror::MirrorOutcome::into_admission_napi)
        .unwrap_or_else(crate::datagram_mirror::DatagramMirrorAdmission::unpaced)
    }

    #[napi(js_name = "readMirrorReports")]
    pub fn read_mirror_reports(
        &self,
        max: Option<u32>,
    ) -> Vec<crate::datagram_mirror::MirrorReportEntry> {
        let max = max.unwrap_or(u32::MAX) as usize;
        crate::egress_pacer::drain_reports(self.core.server_id, max)
            .into_iter()
            .map(|(target, code)| crate::datagram_mirror::MirrorReportEntry { target, code })
            .collect()
    }

    #[napi(js_name = "__pacerStatsSnapshot")]
    pub fn pacer_stats_snapshot(&self) -> u32 {
        crate::egress_pacer::snapshot()
    }

    #[napi]
    pub fn server_worker_threads(&self) -> u32 {
        panic_guard::catch_panic(|| Ok(crate::server_worker_threads() as u32)).unwrap_or(0)
    }

    #[napi]
    pub fn server_recv_runtime(&self) -> String {
        panic_guard::catch_panic(|| {
            Ok(crate::quic_runtime::server_recv_runtime_mode()
                .as_str()
                .to_string())
        })
        .unwrap_or_default()
    }

    #[napi]
    pub fn server_ack_cadence(&self) -> String {
        panic_guard::catch_panic(|| {
            Ok(crate::ack_cadence::server_ack_cadence_mode()
                .as_str()
                .to_string())
        })
        .unwrap_or_default()
    }

    #[napi]
    pub fn server_datagram_driver(&self) -> String {
        crate::datagram_driver::effective_mode().to_string()
    }

    #[napi]
    pub fn server_udp_send_batch(&self) -> u32 {
        panic_guard::catch_panic(|| {
            Ok(crate::udp_send_batch::configured_batch().unwrap_or(0) as u32)
        })
        .unwrap_or_default()
    }

    #[napi]
    pub fn server_udp_send_eagain_mode(&self) -> String {
        panic_guard::catch_panic(|| {
            Ok(crate::udp_send_batch::configured_eagain_mode()
                .as_str()
                .to_string())
        })
        .unwrap_or_default()
    }

    #[napi]
    pub fn server_reflect_ring_bypass(&self) -> String {
        panic_guard::catch_panic(|| {
            Ok(crate::datagram_reflector::configured_ring_bypass_mode()
                .as_str()
                .to_string())
        })
        .unwrap_or_default()
    }

    #[napi(js_name = "__pacerStatsJson")]
    pub fn pacer_stats_json(&self, since: Option<u32>) -> String {
        crate::egress_pacer::stats_json(since)
    }

    #[napi(js_name = "__sendPathDiagnostics")]
    // Keep Result visible to the napi macro: an opaque type alias serializes
    // Err as a returned JS Error value instead of throwing at this boundary.
    pub fn send_path_diagnostics(&self, phase: Option<String>) -> napi::Result<String> {
        panic_guard::catch_panic(|| send_path_diagnostics_control(phase.as_deref())).into_napi()
    }

    #[napi]
    pub fn metrics_snapshot(&self) -> NapiReturn<crate::metrics_napi::ServerMetricsSnapshot> {
        self.metrics_snapshot_impl()
    }
}

#[napi]
impl ServerHandle {
    // Exception (A5): the four rotation calls below parse PEM (up to
    // MAX_SNI_ENTRIES SNI entries) inside `rotate`, on the N-API runtime
    // and under the server state lock. Spec 3.12 Rev2 kept rotation as it is;
    // it runs at operator rate, handshakes resolve through the resolver's own
    // lock, and MAX_SNI_ENTRIES bounds one parse. Expires on a measured stall
    // of per-datagram N-API work during rotation, or a rotation API that takes
    // more than MAX_SNI_ENTRIES.
    #[napi(ts_return_type = "Promise<void>")]
    pub fn update_cert(&self, env: Env, cert_pem: String, key_pem: String) -> Result<JsObject> {
        self.rotate(&env, move |s| rotate_default_cert(s, &cert_pem, &key_pem))
    }

    #[napi(ts_return_type = "Promise<void>")]
    pub fn update_tls(&self, env: Env, tls_config_json: String) -> Result<JsObject> {
        self.rotate(&env, move |s| rotate_tls_config(s, &tls_config_json))
    }

    #[napi(ts_return_type = "Promise<void>")]
    pub fn replace_sni_certs(&self, env: Env, sni_json: String) -> Result<JsObject> {
        self.rotate(&env, move |s| replace_sni_certs_state(s, &sni_json))
    }

    #[napi(ts_return_type = "Promise<void>")]
    pub fn upsert_sni_cert(
        &self,
        env: Env,
        server_name: String,
        cert_pem: String,
        key_pem: String,
    ) -> Result<JsObject> {
        self.rotate(&env, move |s| {
            upsert_sni_cert_state(s, &server_name, &cert_pem, &key_pem)
        })
    }

    #[napi(ts_return_type = "Promise<void>")]
    pub fn remove_sni_cert(&self, env: Env, server_name: String) -> Result<JsObject> {
        self.rotate(&env, move |s| remove_sni_cert_state(s, &server_name))
    }

    #[napi(ts_return_type = "Promise<void>")]
    pub fn set_unknown_sni_policy(&self, env: Env, policy: String) -> Result<JsObject> {
        self.rotate(&env, move |s| set_unknown_sni_policy_state(s, &policy))
    }
}

/// The control's errors are codeless text, so they take the code here, once.
fn send_path_diagnostics_control(phase: Option<&str>) -> WtResult<String> {
    crate::send_path_diagnostics::control(phase)
        .map_err(|message| crate::error::from_code(crate::error::WtCode::EInternal, message))
}

mod init;
mod ops;
mod teardown;

use teardown::ServerCore;
pub(crate) use teardown::unclosed_servers;

#[cfg(test)]
#[path = "server_napi_tests.rs"]
mod tests;
