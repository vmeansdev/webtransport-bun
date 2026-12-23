//! ServerHandle lifecycle, TLS rotation, metrics snapshot, and datagram reflector helpers.

use super::*;
use crate::datagram_reflector::RuleError;
use crate::error::WtError;
use crate::napi_error::throw;
use crate::promise_napi::SpawnSettled;
use crate::server::{ensure_server_open, map_tls_rotation_error};
use crate::server_tls::TlsRefusal;

/// What a TLS rotation's promise rejects with when its task ends without
/// settling it.
const ROTATION_UNSETTLED: &str = "E_INTERNAL: server TLS rotation ended unsettled";

fn with_core_state<T>(
    core: &ServerCore,
    f: impl FnOnce(&mut ServerRuntimeState) -> WtResult<T> + std::panic::UnwindSafe,
) -> WtResult<T> {
    panic_guard::catch_panic(|| {
        let mut state = core
            .server
            .state
            .lock()
            .map_err(|_| WtError::exact("E_INTERNAL: server state lock poisoned"))?;
        f(&mut state)
    })
}

impl ServerHandle {
    pub(super) fn with_state<T>(
        &self,
        f: impl FnOnce(&mut ServerRuntimeState) -> WtResult<T> + std::panic::UnwindSafe,
    ) -> WtResult<T> {
        with_core_state(&self.core, f)
    }

    /// A TLS rotation, run on the N-API runtime as an `async fn` method ran
    /// it. Its task owns the core, not the handle, and its promise settles
    /// through promise_napi, so a worker torn down with a rotation in flight
    /// leaves both intact.
    pub(super) fn rotate(
        &self,
        env: &Env,
        f: impl FnOnce(&mut ServerRuntimeState) -> WtResult<()>
        + std::panic::UnwindSafe
        + Send
        + 'static,
    ) -> Result<JsObject> {
        env.spawn_settled(ROTATION_UNSETTLED, self.rotation(f))
    }

    /// A rotation whose argument is read once the server is known to be open,
    /// so a closed server is reported before a malformed request.
    pub(super) fn rotate_parsed<T: 'static>(
        &self,
        env: &Env,
        given: String,
        parse: fn(&str) -> std::result::Result<T, TlsRefusal>,
        apply: fn(&mut ServerRuntimeState, T) -> WtResult<()>,
    ) -> Result<JsObject> {
        self.rotate(env, move |state| {
            ensure_server_open(state)?;
            apply(state, parse(&given).map_err(map_tls_rotation_error)?)
        })
    }

    /// The rotation's task: owns the core, so it can outlive the handle.
    pub(super) fn rotation<F>(&self, f: F) -> impl Future<Output = WtResult<()>> + Send + use<F>
    where
        F: FnOnce(&mut ServerRuntimeState) -> WtResult<()>
            + std::panic::UnwindSafe
            + Send
            + 'static,
    {
        let core = Arc::clone(&self.core);
        async move { with_core_state(&core, f) }
    }

    /// The core's shared close, begun on the JS thread before `close()`
    /// returns. The server stays noted until the drain ends, so the
    /// environment's teardown still takes its event callbacks back.
    pub(super) fn closing(&self) -> impl Future<Output = WtResult<()>> + Send + use<> {
        let closed = self.core.server.close();
        let id = self.core.server.id;
        async move {
            let outcome = closed.await;
            teardown::forget(id);
            outcome
        }
    }

    /// A failure rejects the promise; only an environment that cannot make a
    /// promise at all makes close() throw, and the close it asked for still
    /// runs.
    pub(super) fn close_impl(&self, env: &Env) -> Result<JsObject> {
        env.spawn_settled("E_INTERNAL: server close ended unsettled", self.closing())
    }

    pub(super) fn metrics_snapshot_impl(
        &self,
    ) -> NapiReturn<crate::metrics_napi::ServerMetricsSnapshot> {
        panic_guard::catch_panic(|| {
            let state = self
                .core
                .server
                .state
                .lock()
                .map_err(|_| WtError::exact("E_INTERNAL: server state lock poisoned"))?;
            Ok(self
                .core
                .server
                .metrics
                .snapshot_for_owner(
                    crate::host::engine(),
                    self.core.server.id,
                    state.tls_resolver.metrics_snapshot(),
                )
                .into())
        })
        .into_napi()
    }
}

impl ServerHandle {
    pub(super) fn set_datagram_reflector_impl(
        &self,
        env: Env,
        rule: Option<crate::datagram_reflector_napi::DatagramReflectorRuleInput>,
    ) -> Result<()> {
        let compiled = match rule {
            None => None,
            Some(input) => match crate::datagram_reflector_napi::compile_input(input) {
                Ok(rule) => Some(std::sync::Arc::new(rule)),
                Err(refusal) => {
                    match refusal {
                        RuleError::Shape(message) => env.throw_type_error(&message, None)?,
                        RuleError::Range(message) => env.throw_range_error(&message, None)?,
                    }
                    return Err(napi::Error::new(
                        napi::Status::PendingException,
                        String::new(),
                    ));
                }
            },
        };
        crate::datagram_reflector::set_rule(self.core.server.id, compiled).map_err(|error| {
            throw(
                env,
                wt_from_reason(format!(
                    "E_INTERNAL: cannot start datagram reflector: {error}"
                )),
            )
        })
    }
}

/// The control's errors are codeless text, so they take the code here, once.
pub(super) fn send_path_diagnostics_control(phase: Option<&str>) -> WtResult<String> {
    crate::send_path_diagnostics::control(phase)
        .map_err(|message| crate::error::from_code(crate::error::WtCode::EInternal, message))
}
