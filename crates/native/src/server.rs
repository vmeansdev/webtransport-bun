//! Server TLS rotation, handshake deadline and close-drain helpers (NAPI-free).
//! Bind/retry live in `server_spawn.rs` (outside coverage floors).
//! NAPI bindings live in `server_napi.rs`. Coverage floors target this module.

use napi::Result;
use serde::Deserialize;
use std::future::IntoFuture;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;

use crate::server_metrics::ServerMetrics;
use crate::server_tls::TlsRefusal;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ServerTlsSniEntry {
    server_name: String,
    cert_pem: String,
    key_pem: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ServerTlsConfigInput {
    cert_pem: String,
    key_pem: String,
    #[serde(default)]
    ca_pem: String,
    #[serde(default)]
    sni: Vec<ServerTlsSniEntry>,
    #[serde(default)]
    unknown_sni_policy: Option<String>,
}

/// The partial update `server.updateTls()` takes; every field is optional.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ServerTlsPatchInput {
    cert_pem: Option<String>,
    key_pem: Option<String>,
    ca_pem: Option<String>,
    sni: Option<Vec<ServerTlsSniEntry>>,
    sni_upsert: Option<Vec<ServerTlsSniEntry>>,
    sni_remove: Option<Vec<String>>,
    unknown_sni_policy: Option<String>,
}

impl From<ServerTlsSniEntry> for crate::server_tls::SniCertConfig {
    fn from(entry: ServerTlsSniEntry) -> Self {
        Self {
            server_name: entry.server_name,
            cert_pem: entry.cert_pem,
            key_pem: entry.key_pem,
        }
    }
}

pub(crate) fn parse_unknown_sni_policy(
    value: Option<&str>,
) -> std::result::Result<crate::server_tls::UnknownSniPolicy, TlsRefusal> {
    match value.unwrap_or("reject") {
        "reject" => Ok(crate::server_tls::UnknownSniPolicy::Reject),
        "default" => Ok(crate::server_tls::UnknownSniPolicy::Default),
        other => Err(TlsRefusal::invalid_argument(format!(
            "unknownSniPolicy must be \"reject\" or \"default\", got \"{}\"",
            other
        ))),
    }
}

pub(crate) fn parse_tls_resolver_config(
    tls_config_json: &str,
) -> std::result::Result<crate::server_tls::ResolverConfig, TlsRefusal> {
    let input: ServerTlsConfigInput = serde_json::from_str(tls_config_json)
        .map_err(|e| TlsRefusal::invalid_argument(format!("invalid server tls JSON: {}", e)))?;
    if !input.ca_pem.trim().is_empty() {
        return Err(TlsRefusal::unsupported_argument(
            "server tls.caPem is not supported yet",
        ));
    }
    if (input.cert_pem.trim().is_empty() || input.key_pem.trim().is_empty())
        && (!input.sni.is_empty() || input.unknown_sni_policy.is_some())
    {
        return Err(TlsRefusal::invalid_argument(
            "server tls.sni and unknownSniPolicy require non-empty default certPem/keyPem",
        ));
    }
    if input.cert_pem.trim().is_empty() != input.key_pem.trim().is_empty() {
        return Err(TlsRefusal::invalid_argument(
            "tls.certPem and tls.keyPem must both be set or both omitted",
        ));
    }
    Ok(crate::server_tls::ResolverConfig {
        default_cert_pem: input.cert_pem,
        default_key_pem: input.key_pem,
        sni_certs: input
            .sni
            .into_iter()
            .map(|entry| crate::server_tls::SniCertConfig {
                server_name: entry.server_name,
                cert_pem: entry.cert_pem,
                key_pem: entry.key_pem,
            })
            .collect(),
        unknown_sni_policy: parse_unknown_sni_policy(input.unknown_sni_policy.as_deref())?,
    })
}

pub(crate) fn parse_sni_entries_json(
    sni_json: &str,
) -> std::result::Result<Vec<crate::server_tls::SniCertConfig>, TlsRefusal> {
    let entries: Vec<ServerTlsSniEntry> = serde_json::from_str(sni_json)
        .map_err(|e| TlsRefusal::invalid_argument(format!("invalid server SNI JSON: {}", e)))?;
    Ok(entries
        .into_iter()
        .map(|entry| crate::server_tls::SniCertConfig {
            server_name: entry.server_name,
            cert_pem: entry.cert_pem,
            key_pem: entry.key_pem,
        })
        .collect())
}

pub(crate) struct ServerRuntimeState {
    pub(crate) shutdown_tx: Option<watch::Sender<()>>,
    pub(crate) tls_resolver: Arc<crate::server_tls::LiveServerCertResolver>,
    pub(crate) explicit_default_cert: bool,
    pub(crate) closed: bool,
}

pub(crate) fn ensure_explicit_default_cert(state: &ServerRuntimeState) -> Result<()> {
    if state.explicit_default_cert {
        return Ok(());
    }
    Err(napi::Error::from_reason(
        "E_INVALID_ARGUMENT: tls rotation failed: SNI management requires a non-empty default certPem/keyPem",
    ))
}

pub(crate) fn ensure_server_open(state: &ServerRuntimeState) -> Result<()> {
    if state.closed {
        return Err(napi::Error::from_reason(
            "E_SESSION_CLOSED: server is closed",
        ));
    }
    Ok(())
}

pub(crate) fn map_internal_error(detail: impl std::fmt::Display) -> napi::Error {
    napi::Error::from_reason(format!("E_INTERNAL: {}", detail))
}

/// A TLS rotation refused with the code its cause maps to. Bad certificate or
/// key material is `E_TLS`, as it is for `createServer`; a malformed request
/// (bad JSON, name or policy) is `E_INVALID_ARGUMENT`.
pub(crate) fn map_tls_rotation_error(refusal: TlsRefusal) -> napi::Error {
    napi::Error::from_reason(format!(
        "{}: tls rotation failed: {}",
        refusal.code, refusal.detail
    ))
}

pub(crate) fn map_tls_material_rotation_error(detail: impl std::fmt::Display) -> napi::Error {
    map_tls_rotation_error(TlsRefusal::material(detail.to_string()))
}

pub(crate) fn map_certificate_rotation_error(detail: impl std::fmt::Display) -> napi::Error {
    napi::Error::from_reason(format!("E_TLS: certificate rotation failed: {}", detail))
}

fn normalize_name_for_rotation(server_name: &str) -> Result<String> {
    crate::server_tls::normalize_server_name(server_name)
        .map_err(|detail| map_tls_rotation_error(TlsRefusal::invalid_argument(detail)))
}

/// Normalizes each SNI entry's name and parses its material. A bad name or a
/// duplicate is a malformed request (`E_INVALID_ARGUMENT`); bad certificate or
/// key material is `E_TLS`, as it is for `createServer`.
fn build_sni_certs(
    sni_certs: &[crate::server_tls::SniCertConfig],
) -> Result<std::collections::HashMap<String, Arc<rustls::sign::CertifiedKey>>> {
    if sni_certs.len() > crate::server_tls::MAX_SNI_ENTRIES {
        return Err(map_tls_rotation_error(crate::server_tls::sni_cap_refusal()));
    }
    let mut certs_by_name = std::collections::HashMap::new();
    let mut original_names_by_normalized = std::collections::HashMap::new();
    for sni_cert in sni_certs {
        let server_name = normalize_name_for_rotation(&sni_cert.server_name)?;
        if let Some(existing_original) = original_names_by_normalized.get(&server_name) {
            return Err(map_tls_rotation_error(TlsRefusal::invalid_argument(
                format!(
                    "duplicate serverName entry after normalization: \"{}\" conflicts with \"{}\" as \"{}\"",
                    sni_cert.server_name, existing_original, server_name
                ),
            )));
        }
        let certified_key =
            crate::server_tls::parse_certified_key(&sni_cert.cert_pem, &sni_cert.key_pem)
                .map_err(map_tls_material_rotation_error)?;
        original_names_by_normalized.insert(server_name.clone(), sni_cert.server_name.clone());
        certs_by_name.insert(server_name, certified_key);
    }
    Ok(certs_by_name)
}

pub(crate) fn rotate_default_cert(
    state: &mut ServerRuntimeState,
    cert_pem: &str,
    key_pem: &str,
) -> Result<()> {
    ensure_server_open(state)?;
    if cert_pem.trim().is_empty() != key_pem.trim().is_empty() {
        return Err(napi::Error::from_reason(
            "E_INVALID_ARGUMENT: certificate rotation failed: certPem and keyPem must both be set",
        ));
    }
    let certified_key = crate::server_tls::parse_certified_key(cert_pem, key_pem)
        .map_err(map_certificate_rotation_error)?;
    state
        .tls_resolver
        .replace_default(certified_key)
        .map_err(map_internal_error)?;
    state.explicit_default_cert = true;
    Ok(())
}

/// Applies a partial TLS update, the same patch the WASM server takes: an
/// omitted field keeps its current value, `sni` replaces the whole map (`[]`
/// clears it), then `sniRemove` and `sniUpsert` edit the result. Everything is
/// validated before the resolver is touched, and the resolver applies the
/// patch under one write lock, so a refusal changes nothing.
pub(crate) fn rotate_tls_config(
    state: &mut ServerRuntimeState,
    tls_patch_json: &str,
) -> Result<()> {
    ensure_server_open(state)?;
    let input: ServerTlsPatchInput = serde_json::from_str(tls_patch_json).map_err(|e| {
        map_tls_rotation_error(TlsRefusal::invalid_argument(format!(
            "invalid server tls JSON: {}",
            e
        )))
    })?;
    if input
        .ca_pem
        .as_deref()
        .is_some_and(|ca| !ca.trim().is_empty())
    {
        return Err(map_tls_rotation_error(TlsRefusal::unsupported_argument(
            "server tls.caPem is not supported yet",
        )));
    }
    let default_cert = match (input.cert_pem.as_deref(), input.key_pem.as_deref()) {
        (Some(cert), Some(key)) if cert.trim().is_empty() == key.trim().is_empty() => Some(
            crate::server_tls::parse_certified_key(cert, key)
                .map_err(map_tls_material_rotation_error)?,
        ),
        (None, None) => None,
        _ => {
            return Err(map_tls_rotation_error(TlsRefusal::invalid_argument(
                "tls.certPem and tls.keyPem must both be set or both omitted",
            )))
        }
    };
    let touches_sni = input.sni.is_some()
        || input.sni_upsert.is_some()
        || input.sni_remove.is_some()
        || input.unknown_sni_policy.is_some();
    if touches_sni && default_cert.is_none() {
        ensure_explicit_default_cert(state)?;
    }
    let unknown_sni_policy = input
        .unknown_sni_policy
        .as_deref()
        .map(|policy| parse_unknown_sni_policy(Some(policy)))
        .transpose()
        .map_err(map_tls_rotation_error)?;
    let replace_sni = input
        .sni
        .map(|entries| build_sni_certs(&entries.into_iter().map(Into::into).collect::<Vec<_>>()))
        .transpose()?;
    let upsert_sni = build_sni_certs(
        &input
            .sni_upsert
            .unwrap_or_default()
            .into_iter()
            .map(Into::into)
            .collect::<Vec<_>>(),
    )?;
    let remove_sni = input
        .sni_remove
        .unwrap_or_default()
        .iter()
        .map(|name| normalize_name_for_rotation(name))
        .collect::<Result<Vec<_>>>()?;
    let rotates_default = default_cert.is_some();
    state
        .tls_resolver
        .apply_patch(crate::server_tls::ResolverPatch {
            default_cert,
            unknown_sni_policy,
            replace_sni,
            remove_sni,
            upsert_sni,
        })
        .map_err(map_tls_rotation_error)?;
    if rotates_default {
        state.explicit_default_cert = true;
    }
    Ok(())
}

pub(crate) fn replace_sni_certs_state(state: &ServerRuntimeState, sni_json: &str) -> Result<()> {
    ensure_server_open(state)?;
    ensure_explicit_default_cert(state)?;
    let sni_certs = parse_sni_entries_json(sni_json).map_err(map_tls_rotation_error)?;
    let certs_by_name = build_sni_certs(&sni_certs)?;
    state
        .tls_resolver
        .replace_sni_certs(certs_by_name)
        .map_err(map_internal_error)?;
    Ok(())
}

pub(crate) fn upsert_sni_cert_state(
    state: &ServerRuntimeState,
    server_name: &str,
    cert_pem: &str,
    key_pem: &str,
) -> Result<()> {
    ensure_server_open(state)?;
    ensure_explicit_default_cert(state)?;
    normalize_name_for_rotation(server_name)?;
    let certified_key = crate::server_tls::parse_certified_key(cert_pem, key_pem)
        .map_err(map_tls_material_rotation_error)?;
    state
        .tls_resolver
        .upsert_sni_cert(server_name, certified_key)
        .map_err(map_tls_rotation_error)?;
    Ok(())
}

pub(crate) fn remove_sni_cert_state(state: &ServerRuntimeState, server_name: &str) -> Result<()> {
    ensure_server_open(state)?;
    ensure_explicit_default_cert(state)?;
    let normalized = normalize_name_for_rotation(server_name)?;
    let removed = state
        .tls_resolver
        .remove_sni_cert(&normalized)
        .map_err(map_internal_error)?;
    if !removed {
        return Err(map_tls_rotation_error(TlsRefusal::invalid_argument(
            format!("unknown serverName entry: {}", normalized),
        )));
    }
    Ok(())
}

pub(crate) fn set_unknown_sni_policy_state(state: &ServerRuntimeState, policy: &str) -> Result<()> {
    ensure_server_open(state)?;
    ensure_explicit_default_cert(state)?;
    let policy = parse_unknown_sni_policy(Some(policy)).map_err(map_tls_rotation_error)?;
    state
        .tls_resolver
        .set_unknown_sni_policy(policy)
        .map_err(map_internal_error)?;
    Ok(())
}

pub(crate) fn tls_snapshot_from_state(
    state: &ServerRuntimeState,
) -> Result<crate::metrics::ServerTlsSnapshot> {
    let snapshot = state
        .tls_resolver
        .tls_snapshot()
        .map_err(map_internal_error)?;
    Ok(crate::metrics::ServerTlsSnapshot {
        sni_server_names: snapshot.sni_server_names,
        unknown_sni_policy: match snapshot.unknown_sni_policy {
            crate::server_tls::UnknownSniPolicy::Reject => "reject".to_string(),
            crate::server_tls::UnknownSniPolicy::Default => "default".to_string(),
        },
    })
}

/// The single `handshakeTimeoutMs` budget of one incoming connection.
///
/// Started when the endpoint hands the accept loop a new connection attempt
/// (its first Initial packet), so one deadline covers the QUIC and TLS
/// handshake, reading the CONNECT request and answering it. Each step that
/// runs under [`HandshakeDeadline::bound`] gets only what the earlier steps
/// left, and a peer that stalls anywhere gives its `maxHandshakesInFlight`
/// slot back when the budget runs out rather than at the idle timeout.
pub(crate) struct HandshakeDeadline {
    started: tokio::time::Instant,
    deadline: tokio::time::Instant,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct HandshakeTimedOut;

impl HandshakeDeadline {
    pub(crate) fn start(timeout_ms: u64) -> Self {
        let started = tokio::time::Instant::now();
        // tokio's own timeout() saturates the same way: a budget too large for
        // the clock means "effectively never", not a panic in the accept loop.
        let deadline = started
            .checked_add(Duration::from_millis(timeout_ms))
            .unwrap_or_else(|| started + Duration::from_secs(365 * 24 * 60 * 60));
        Self { started, deadline }
    }

    /// Runs one handshake step under the shared deadline. On expiry the step is
    /// dropped, which for an incoming session drops the connection with it.
    pub(crate) async fn bound<F: IntoFuture>(
        &self,
        step: F,
    ) -> std::result::Result<F::Output, HandshakeTimedOut> {
        tokio::time::timeout_at(self.deadline, step)
            .await
            .map_err(|_| HandshakeTimedOut)
    }

    /// Time since the connection attempt arrived: the handshake latency once
    /// the CONNECT request has been accepted.
    pub(crate) fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }
}

#[derive(Clone, Copy)]
pub(crate) struct CloseDrainTiming {
    pub(crate) grace_period: Duration,
    pub(crate) abort_period: Duration,
    pub(crate) poll_interval: Duration,
}

impl CloseDrainTiming {
    pub(crate) const fn production() -> Self {
        Self {
            grace_period: Duration::from_secs(5),
            abort_period: Duration::from_secs(5),
            poll_interval: Duration::from_millis(50),
        }
    }
}

/// Whether nothing this server owns can still run.
///
/// `pending_async_ops` is the N-API half of the answer and the reason this
/// predicate exists in this shape: tracked tokio tasks are abortable, but an
/// unsettled `Env::spawn_future` promise is not — it keeps the host event loop
/// referenced until it resolves. A close that ignored them could report a
/// clean shutdown and still leave the process alive with no sockets open.
pub(crate) fn server_runtime_is_idle(
    session_tasks: u64,
    stream_tasks: u64,
    sessions_active: u64,
    tracked_tasks: usize,
    pending_async_ops: u64,
) -> bool {
    session_tasks == 0
        && stream_tasks == 0
        && sessions_active == 0
        && tracked_tasks == 0
        && pending_async_ops == 0
}

pub(crate) async fn wait_for_server_drain(
    metrics: &ServerMetrics,
    server_id: u64,
    timing: CloseDrainTiming,
) -> Option<String> {
    let mut aborted_tasks = 0usize;
    let mut abort_attempted = false;
    let mut phase_deadline = tokio::time::Instant::now() + timing.grace_period;
    loop {
        let session_tasks = metrics.session_tasks_active.load(Ordering::Relaxed);
        let stream_tasks = metrics.stream_tasks_active.load(Ordering::Relaxed);
        let accept_tasks = metrics.accept_tasks_active.load(Ordering::Relaxed);
        let sessions_active = metrics.sessions_active.load(Ordering::SeqCst);
        let tracked_tasks = crate::spawn_tracked::server_task_count(server_id);
        let pending_async_ops = crate::async_ops::owner_pending(server_id);
        if server_runtime_is_idle(
            session_tasks,
            stream_tasks,
            sessions_active,
            tracked_tasks,
            pending_async_ops,
        ) {
            crate::async_ops::forget_owner(server_id);
            return None;
        }

        let now = tokio::time::Instant::now();
        if now >= phase_deadline {
            if !abort_attempted {
                aborted_tasks = crate::spawn_tracked::abort_server_tasks(server_id);
                crate::session_registry::close_all_for_owner(
                    server_id,
                    crate::SERVER_CLOSING_CLOSE_CODE,
                    crate::SERVER_CLOSING_CLOSE_REASON.as_bytes(),
                );
                abort_attempted = true;
                phase_deadline = now + timing.abort_period;
            } else {
                // Name what is still in flight. An `asyncOps` remainder here is
                // the retained-reference signature: the process will stay alive
                // until those promises settle, and this string is the only
                // evidence of which lane held them.
                return Some(format!(
                    "E_BACKPRESSURE_TIMEOUT: server close abort timed out sessionsActive={} sessionTasksActive={} streamTasksActive={} acceptTasksActive={} trackedTasksActive={} abortedTasks={} asyncOpsPending={} asyncOps=[{}]",
                    sessions_active,
                    session_tasks,
                    stream_tasks,
                    accept_tasks,
                    tracked_tasks,
                    aborted_tasks,
                    pending_async_ops,
                    crate::async_ops::owner_breakdown(server_id),
                ));
            }
        }
        tokio::time::sleep(timing.poll_interval).await;
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ensure_explicit_default_cert, map_certificate_rotation_error, map_internal_error,
        map_tls_material_rotation_error, map_tls_rotation_error, parse_sni_entries_json,
        parse_tls_resolver_config, parse_unknown_sni_policy, remove_sni_cert_state,
        replace_sni_certs_state, rotate_default_cert, rotate_tls_config, server_runtime_is_idle,
        set_unknown_sni_policy_state, tls_snapshot_from_state, upsert_sni_cert_state,
        wait_for_server_drain, CloseDrainTiming, HandshakeDeadline, HandshakeTimedOut,
        ServerRuntimeState,
    };
    use crate::server_metrics::ServerMetrics;
    use crate::server_tls::{build_default_dev_resolver, TlsRefusal, UnknownSniPolicy};
    use std::sync::atomic::Ordering;
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::watch;

    fn self_signed_pem() -> (String, String) {
        let identity = wtransport::Identity::self_signed(["localhost"]).expect("identity");
        let cert_pem = identity
            .certificate_chain()
            .as_slice()
            .iter()
            .map(wtransport::tls::Certificate::to_pem)
            .collect::<Vec<_>>()
            .join("");
        let key_pem = identity.private_key().to_secret_pem();
        (cert_pem, key_pem)
    }

    fn open_state(explicit_default_cert: bool) -> ServerRuntimeState {
        ServerRuntimeState {
            shutdown_tx: None,
            tls_resolver: build_default_dev_resolver().expect("dev resolver"),
            explicit_default_cert,
            closed: false,
        }
    }

    #[test]
    fn server_runtime_is_idle_requires_all_gauges_clear() {
        assert!(server_runtime_is_idle(0, 0, 0, 0, 0));
        assert!(!server_runtime_is_idle(1, 0, 0, 0, 0));
        assert!(!server_runtime_is_idle(0, 1, 0, 0, 0));
        assert!(!server_runtime_is_idle(0, 0, 1, 0, 0));
        assert!(!server_runtime_is_idle(0, 0, 0, 1, 0));
        // An unsettled N-API promise is the one gauge no abort can clear, so
        // it has to keep the server out of idle on its own.
        assert!(!server_runtime_is_idle(0, 0, 0, 0, 1));
        assert!(!server_runtime_is_idle(1, 1, 1, 1, 1));
    }

    #[test]
    fn tls_error_mappers_preserve_stable_prefixes() {
        assert!(map_internal_error("lock poisoned")
            .reason
            .starts_with("E_INTERNAL:"));
        assert_eq!(
            map_tls_rotation_error(TlsRefusal::invalid_argument("bad json")).reason,
            "E_INVALID_ARGUMENT: tls rotation failed: bad json"
        );
        assert_eq!(
            map_tls_rotation_error(TlsRefusal::unsupported_argument("no caPem")).reason,
            "E_UNSUPPORTED_ARGUMENT: tls rotation failed: no caPem"
        );
        assert_eq!(
            map_tls_material_rotation_error("bad pem").reason,
            "E_TLS: tls rotation failed: bad pem"
        );
        assert_eq!(
            map_certificate_rotation_error("bad pem").reason,
            "E_TLS: certificate rotation failed: bad pem"
        );
    }

    #[test]
    fn parse_unknown_sni_policy_defaults_and_rejects_unknown() {
        assert!(matches!(
            parse_unknown_sni_policy(None).unwrap(),
            UnknownSniPolicy::Reject
        ));
        assert!(matches!(
            parse_unknown_sni_policy(Some("reject")).unwrap(),
            UnknownSniPolicy::Reject
        ));
        assert!(matches!(
            parse_unknown_sni_policy(Some("default")).unwrap(),
            UnknownSniPolicy::Default
        ));
        let err = parse_unknown_sni_policy(Some("allow")).unwrap_err();
        assert_eq!(err.code, "E_INVALID_ARGUMENT");
        assert!(err.detail.contains("unknownSniPolicy"));
        assert!(err.detail.contains("allow"));
    }

    #[test]
    fn parse_tls_resolver_config_accepts_default_only_and_rejects_bad_shapes() {
        let ok = parse_tls_resolver_config(
            r#"{"certPem":"CERT","keyPem":"KEY","sni":[],"unknownSniPolicy":"reject"}"#,
        )
        .unwrap();
        assert_eq!(ok.default_cert_pem, "CERT");
        assert_eq!(ok.default_key_pem, "KEY");
        assert!(ok.sni_certs.is_empty());
        assert!(matches!(ok.unknown_sni_policy, UnknownSniPolicy::Reject));

        let with_sni = parse_tls_resolver_config(
            r#"{"certPem":"CERT","keyPem":"KEY","sni":[{"serverName":"a.example","certPem":"C2","keyPem":"K2"}],"unknownSniPolicy":"default"}"#,
        )
        .unwrap();
        assert_eq!(with_sni.sni_certs.len(), 1);
        assert_eq!(with_sni.sni_certs[0].server_name, "a.example");
        assert!(matches!(
            with_sni.unknown_sni_policy,
            UnknownSniPolicy::Default
        ));

        let ca_err =
            parse_tls_resolver_config(r#"{"certPem":"CERT","keyPem":"KEY","caPem":"CA","sni":[]}"#)
                .unwrap_err();
        assert_eq!(ca_err.code, "E_UNSUPPORTED_ARGUMENT");
        assert!(ca_err.detail.contains("caPem is not supported"));

        let sni_without_default = parse_tls_resolver_config(
            r#"{"certPem":"","keyPem":"","sni":[{"serverName":"a.example","certPem":"C2","keyPem":"K2"}]}"#,
        )
        .unwrap_err();
        assert_eq!(sni_without_default.code, "E_INVALID_ARGUMENT");
        assert!(sni_without_default
            .detail
            .contains("require non-empty default certPem/keyPem"));

        let bad_json = parse_tls_resolver_config("{not-json").unwrap_err();
        assert_eq!(bad_json.code, "E_INVALID_ARGUMENT");
        assert!(bad_json.detail.contains("invalid server tls JSON"));

        let empty_with_policy = parse_tls_resolver_config(
            r#"{"certPem":"","keyPem":"","sni":[],"unknownSniPolicy":"reject"}"#,
        )
        .unwrap_err();
        assert_eq!(empty_with_policy.code, "E_INVALID_ARGUMENT");
        assert!(empty_with_policy
            .detail
            .contains("require non-empty default certPem/keyPem"));

        let empty_key_with_sni = parse_tls_resolver_config(
            r#"{"certPem":"CERT","keyPem":"","sni":[{"serverName":"a.example","certPem":"C2","keyPem":"K2"}]}"#,
        )
        .unwrap_err();
        assert_eq!(empty_key_with_sni.code, "E_INVALID_ARGUMENT");
        assert!(empty_key_with_sni
            .detail
            .contains("require non-empty default certPem/keyPem"));
    }

    #[test]
    fn parse_sni_entries_json_round_trips_entries() {
        let entries = parse_sni_entries_json(
            r#"[{"serverName":"one.example","certPem":"C1","keyPem":"K1"},{"serverName":"two.example","certPem":"C2","keyPem":"K2"}]"#,
        )
        .unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].server_name, "one.example");
        assert_eq!(entries[1].key_pem, "K2");

        let err = parse_sni_entries_json("null").unwrap_err();
        assert_eq!(err.code, "E_INVALID_ARGUMENT");
        assert!(err.detail.contains("invalid server SNI JSON"));
    }

    #[test]
    fn ensure_explicit_default_cert_requires_non_empty_default() {
        let (shutdown_tx, _shutdown_rx) = watch::channel(());
        // Gate only checks the explicit_default_cert flag; resolver is unused.
        let resolver = build_default_dev_resolver().expect("dev resolver");
        let missing = ServerRuntimeState {
            shutdown_tx: Some(shutdown_tx),
            tls_resolver: Arc::clone(&resolver),
            explicit_default_cert: false,
            closed: false,
        };
        let err = ensure_explicit_default_cert(&missing).unwrap_err();
        assert!(err
            .reason
            .starts_with("E_INVALID_ARGUMENT: tls rotation failed: SNI management requires"));

        let present = ServerRuntimeState {
            shutdown_tx: None,
            tls_resolver: resolver,
            explicit_default_cert: true,
            closed: false,
        };
        assert!(ensure_explicit_default_cert(&present).is_ok());
    }

    #[test]
    fn tls_rotation_helpers_manage_sni_and_reject_closed_server() {
        let (cert_pem, key_pem) = self_signed_pem();
        let mut state = open_state(false);

        rotate_default_cert(&mut state, &cert_pem, &key_pem).expect("rotate default");
        assert!(state.explicit_default_cert);

        let tls_json = format!(
            r#"{{"certPem":{},"keyPem":{},"sni":[],"unknownSniPolicy":"default"}}"#,
            serde_json::to_string(&cert_pem).unwrap(),
            serde_json::to_string(&key_pem).unwrap()
        );
        rotate_tls_config(&mut state, &tls_json).expect("rotate tls");

        let sni_json = format!(
            r#"[{{"serverName":"a.example","certPem":{},"keyPem":{}}},{{"serverName":"b.example","certPem":{},"keyPem":{}}}]"#,
            serde_json::to_string(&cert_pem).unwrap(),
            serde_json::to_string(&key_pem).unwrap(),
            serde_json::to_string(&cert_pem).unwrap(),
            serde_json::to_string(&key_pem).unwrap()
        );
        replace_sni_certs_state(&state, &sni_json).expect("replace sni");
        upsert_sni_cert_state(&state, "c.example", &cert_pem, &key_pem).expect("upsert");
        set_unknown_sni_policy_state(&state, "reject").expect("policy");
        let snap = tls_snapshot_from_state(&state).expect("snapshot");
        assert!(snap.sni_server_names.contains(&"a.example".to_string()));
        assert!(snap.sni_server_names.contains(&"c.example".to_string()));
        assert_eq!(snap.unknown_sni_policy, "reject");
        remove_sni_cert_state(&state, "a.example").expect("remove");
        let err = remove_sni_cert_state(&state, "missing.example").unwrap_err();
        assert!(err
            .reason
            .starts_with("E_INVALID_ARGUMENT: tls rotation failed: unknown serverName"));

        state.closed = true;
        let closed = rotate_default_cert(&mut state, &cert_pem, &key_pem).unwrap_err();
        assert!(closed.reason.contains("E_SESSION_CLOSED"));
    }

    #[test]
    fn replace_sni_without_explicit_default_is_rejected() {
        let (cert_pem, key_pem) = self_signed_pem();
        let state = open_state(false);
        let sni_json = format!(
            r#"[{{"serverName":"a.example","certPem":{},"keyPem":{}}}]"#,
            serde_json::to_string(&cert_pem).unwrap(),
            serde_json::to_string(&key_pem).unwrap()
        );
        let err = replace_sni_certs_state(&state, &sni_json).unwrap_err();
        assert!(err.reason.contains("SNI management requires"));
    }

    #[test]
    fn tls_helper_error_paths_surface_stable_codes() {
        let (cert_pem, key_pem) = self_signed_pem();
        let mut state = open_state(true);

        let bad_cert = rotate_default_cert(&mut state, "not-a-cert", "not-a-key").unwrap_err();
        assert!(bad_cert
            .reason
            .starts_with("E_TLS: certificate rotation failed:"));

        let bad_tls = rotate_tls_config(&mut state, "{not-json").unwrap_err();
        assert!(bad_tls
            .reason
            .starts_with("E_INVALID_ARGUMENT: tls rotation failed:"));

        let bad_sni_json = replace_sni_certs_state(&state, "null").unwrap_err();
        assert!(bad_sni_json
            .reason
            .starts_with("E_INVALID_ARGUMENT: tls rotation failed:"));

        let bad_wildcard = format!(
            r#"[{{"serverName":"*","certPem":{},"keyPem":{}}}]"#,
            serde_json::to_string(&cert_pem).unwrap(),
            serde_json::to_string(&key_pem).unwrap()
        );
        let wildcard_err = replace_sni_certs_state(&state, &bad_wildcard).unwrap_err();
        assert!(wildcard_err
            .reason
            .starts_with("E_INVALID_ARGUMENT: tls rotation failed:"));

        let dup = format!(
            r#"[{{"serverName":"A.example","certPem":{},"keyPem":{}}},{{"serverName":"a.example","certPem":{},"keyPem":{}}}]"#,
            serde_json::to_string(&cert_pem).unwrap(),
            serde_json::to_string(&key_pem).unwrap(),
            serde_json::to_string(&cert_pem).unwrap(),
            serde_json::to_string(&key_pem).unwrap()
        );
        let dup_err = replace_sni_certs_state(&state, &dup).unwrap_err();
        assert!(dup_err
            .reason
            .starts_with("E_INVALID_ARGUMENT: tls rotation failed: duplicate serverName"));

        let bad_upsert =
            upsert_sni_cert_state(&state, "z.example", "not-a-cert", "not-a-key").unwrap_err();
        assert!(bad_upsert.reason.starts_with("E_TLS: tls rotation failed:"));

        let bad_policy = set_unknown_sni_policy_state(&state, "allow").unwrap_err();
        assert!(bad_policy
            .reason
            .starts_with("E_INVALID_ARGUMENT: tls rotation failed:"));
    }

    #[test]
    fn replace_sni_rejects_invalid_pem_for_valid_names() {
        let state = open_state(true);
        let err = replace_sni_certs_state(
            &state,
            r#"[{"serverName":"ok.example","certPem":"nope","keyPem":"nope"}]"#,
        )
        .unwrap_err();
        assert!(err.reason.starts_with("E_TLS: tls rotation failed:"));
    }

    #[test]
    fn rotate_tls_config_rejects_invalid_pem_after_json_parse() {
        let mut state = open_state(false);
        let err = rotate_tls_config(
            &mut state,
            r#"{"certPem":"nope","keyPem":"nope","sni":[],"unknownSniPolicy":"reject"}"#,
        )
        .unwrap_err();
        assert!(err.reason.starts_with("E_TLS: tls rotation failed:"));
    }

    const EC_CERT_PEM: &str = include_str!("../tests/fixtures/tls/ec-cert.pem");
    const EC_OTHER_SEC1_KEY_PEM: &str = include_str!("../tests/fixtures/tls/ec-other-sec1.pem");

    #[test]
    fn rotation_reports_e_tls_for_every_invalid_material_shape() {
        let (cert_pem, key_pem) = self_signed_pem();
        let mut state = open_state(true);
        let shapes: [(&str, &str); 4] = [
            ("not-a-cert", "not-a-key"),
            ("", ""),
            (EC_CERT_PEM, EC_OTHER_SEC1_KEY_PEM),
            (
                &cert_pem,
                "-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n",
            ),
        ];
        for (cert, key) in shapes {
            let direct = rotate_default_cert(&mut state, cert, key).unwrap_err();
            assert!(
                direct
                    .reason
                    .starts_with("E_TLS: certificate rotation failed:"),
                "default: {}",
                direct.reason
            );
            let upsert = upsert_sni_cert_state(&state, "a.example", cert, key).unwrap_err();
            assert!(
                upsert.reason.starts_with("E_TLS: tls rotation failed:"),
                "upsert: {}",
                upsert.reason
            );
            let entry = format!(
                r#"[{{"serverName":"a.example","certPem":{},"keyPem":{}}}]"#,
                serde_json::to_string(cert).unwrap(),
                serde_json::to_string(key).unwrap()
            );
            let replace = replace_sni_certs_state(&state, &entry).unwrap_err();
            assert!(
                replace.reason.starts_with("E_TLS: tls rotation failed:"),
                "replace: {}",
                replace.reason
            );
            let all = format!(
                r#"{{"certPem":{},"keyPem":{},"sni":[]}}"#,
                serde_json::to_string(cert).unwrap(),
                serde_json::to_string(key).unwrap()
            );
            let tls = rotate_tls_config(&mut state, &all).unwrap_err();
            assert!(
                tls.reason.starts_with("E_TLS: tls rotation failed:"),
                "tls default: {}",
                tls.reason
            );
            let sni_entry = format!(
                r#"{{"certPem":{},"keyPem":{},"sni":[{{"serverName":"a.example","certPem":{},"keyPem":{}}}]}}"#,
                serde_json::to_string(&cert_pem).unwrap(),
                serde_json::to_string(&key_pem).unwrap(),
                serde_json::to_string(cert).unwrap(),
                serde_json::to_string(key).unwrap()
            );
            let tls_sni = rotate_tls_config(&mut state, &sni_entry).unwrap_err();
            assert!(
                tls_sni.reason.starts_with("E_TLS: tls rotation failed:"),
                "tls sni entry: {}",
                tls_sni.reason
            );
        }
    }

    #[test]
    fn rotation_material_errors_match_create_server_classification() {
        // createServer builds its resolver with the same parser and reports
        // any failure as E_TLS; rotation must agree for the same input.
        let create = crate::server_tls::build_live_resolver_from_pem("nope", "nope");
        assert!(create.is_err());
        let mut state = open_state(true);
        let rotate = rotate_default_cert(&mut state, "nope", "nope").unwrap_err();
        assert!(rotate.reason.starts_with("E_TLS:"));
    }

    #[test]
    fn rotation_reports_malformed_requests_as_invalid_argument() {
        let (cert_pem, key_pem) = self_signed_pem();
        let state = open_state(true);
        let unknown = remove_sni_cert_state(&state, "missing.example").unwrap_err();
        assert!(unknown
            .reason
            .starts_with("E_INVALID_ARGUMENT: tls rotation failed: unknown serverName"));
        let rules: serde_json::Value =
            serde_json::from_str(include_str!("../../conformance/sni-server-names.json"))
                .expect("sni rules fixture");
        for row in rules["unknownRemovals"].as_array().expect("rows") {
            let err = remove_sni_cert_state(&state, row["remove"].as_str().unwrap()).unwrap_err();
            assert_eq!(
                err.reason,
                format!(
                    "E_INVALID_ARGUMENT: tls rotation failed: {}",
                    row["detail"].as_str().unwrap()
                )
            );
        }
        let bad_name = remove_sni_cert_state(&state, "*").unwrap_err();
        assert!(bad_name.reason.starts_with("E_INVALID_ARGUMENT:"));
        let bad_upsert_name = upsert_sni_cert_state(&state, "*", &cert_pem, &key_pem).unwrap_err();
        assert!(bad_upsert_name.reason.starts_with("E_INVALID_ARGUMENT:"));
        let no_default = open_state(false);
        for err in [
            replace_sni_certs_state(&no_default, "[]").unwrap_err(),
            upsert_sni_cert_state(&no_default, "a.example", &cert_pem, &key_pem).unwrap_err(),
            remove_sni_cert_state(&no_default, "a.example").unwrap_err(),
            set_unknown_sni_policy_state(&no_default, "reject").unwrap_err(),
        ] {
            assert!(err
                .reason
                .starts_with("E_INVALID_ARGUMENT: tls rotation failed:"));
        }
        let mut closed = open_state(true);
        closed.closed = true;
        let err = rotate_default_cert(&mut closed, "nope", "nope").unwrap_err();
        assert!(err.reason.starts_with("E_SESSION_CLOSED"));
        let mut conf = open_state(true);
        let err = rotate_tls_config(&mut conf, r#"{"certPem":"x","keyPem":"y","caPem":"CA"}"#)
            .unwrap_err();
        assert!(err
            .reason
            .starts_with("E_UNSUPPORTED_ARGUMENT: tls rotation failed:"));
    }

    #[test]
    fn create_server_config_refusals_use_the_same_codes_as_rotation() {
        use crate::server_tls::{
            build_live_resolver_from_config, ResolverConfig, SniCertConfig, UnknownSniPolicy,
        };
        let (cert_pem, key_pem) = self_signed_pem();
        let config = |cert: &str, key: &str, name: &str| ResolverConfig {
            default_cert_pem: cert.to_string(),
            default_key_pem: key.to_string(),
            sni_certs: vec![SniCertConfig {
                server_name: name.to_string(),
                cert_pem: cert_pem.clone(),
                key_pem: key_pem.clone(),
            }],
            unknown_sni_policy: UnknownSniPolicy::Reject,
        };
        let material = build_live_resolver_from_config(&config("nope", "nope", "a.example"))
            .err()
            .expect("material refusal");
        assert_eq!(material.code, "E_TLS");
        let bad_name = build_live_resolver_from_config(&config(&cert_pem, &key_pem, "*"))
            .err()
            .expect("name refusal");
        assert_eq!(bad_name.code, "E_INVALID_ARGUMENT");
        assert!(parse_tls_resolver_config(
            r#"{"certPem":"","keyPem":"","unknownSniPolicy":"default"}"#
        )
        .unwrap_err()
        .to_string()
        .starts_with("E_INVALID_ARGUMENT:"));
    }

    #[test]
    fn sni_map_over_the_entry_cap_is_refused_as_limit_exceeded() {
        use crate::server_tls::{
            build_live_resolver_from_config, ResolverConfig, SniCertConfig, UnknownSniPolicy,
            MAX_SNI_ENTRIES,
        };
        let (cert_pem, key_pem) = self_signed_pem();
        let entry = |i: usize| {
            serde_json::json!({
                "serverName": format!("host{i}.example"),
                "certPem": cert_pem,
                "keyPem": key_pem,
            })
        };
        let over: Vec<_> = (0..MAX_SNI_ENTRIES + 1).map(entry).collect();
        let over_json = serde_json::to_string(&over).unwrap();
        let limit = "E_LIMIT_EXCEEDED: tls rotation failed:";

        let mut state = open_state(true);
        assert!(replace_sni_certs_state(&state, &over_json)
            .unwrap_err()
            .reason
            .starts_with(limit));
        let tls_json = serde_json::json!({
            "certPem": cert_pem, "keyPem": key_pem, "sni": over,
        })
        .to_string();
        assert!(rotate_tls_config(&mut state, &tls_json)
            .unwrap_err()
            .reason
            .starts_with(limit));
        assert!(tls_snapshot_from_state(&state)
            .unwrap()
            .sni_server_names
            .is_empty());

        let config = ResolverConfig {
            default_cert_pem: cert_pem.clone(),
            default_key_pem: key_pem.clone(),
            sni_certs: (0..MAX_SNI_ENTRIES + 1)
                .map(|i| SniCertConfig {
                    server_name: format!("host{i}.example"),
                    cert_pem: cert_pem.clone(),
                    key_pem: key_pem.clone(),
                })
                .collect(),
            unknown_sni_policy: UnknownSniPolicy::Reject,
        };
        let refused = build_live_resolver_from_config(&config)
            .err()
            .expect("createServer cap refusal");
        assert_eq!(refused.code, "E_LIMIT_EXCEEDED");

        // Exactly at the cap is accepted; a new name then overflows it, while
        // replacing an existing name or swapping via remove stays allowed.
        let full: Vec<_> = (0..MAX_SNI_ENTRIES).map(entry).collect();
        replace_sni_certs_state(&state, &serde_json::to_string(&full).unwrap())
            .expect("fill to the cap");
        let overflow =
            upsert_sni_cert_state(&state, "overflow.example", &cert_pem, &key_pem).unwrap_err();
        assert!(overflow.reason.starts_with(limit));
        assert_eq!(
            tls_snapshot_from_state(&state)
                .unwrap()
                .sni_server_names
                .len(),
            MAX_SNI_ENTRIES
        );
        upsert_sni_cert_state(&state, "HOST0.example", &cert_pem, &key_pem)
            .expect("replacing an existing name stays at the cap");
        remove_sni_cert_state(&state, "host1.example").expect("remove");
        upsert_sni_cert_state(&state, "overflow.example", &cert_pem, &key_pem)
            .expect("room after a removal");
    }

    #[test]
    fn a_half_specified_cert_key_pair_is_a_malformed_request() {
        let (cert_pem, key_pem) = self_signed_pem();
        let cert = serde_json::to_string(&cert_pem).unwrap();
        let key = serde_json::to_string(&key_pem).unwrap();
        // Cases are labelled so a failure never prints the PEM material.
        for (case, json) in [
            ("key empty", format!(r#"{{"certPem":{cert},"keyPem":""}}"#)),
            ("cert empty", format!(r#"{{"certPem":"","keyPem":{key}}}"#)),
            (
                "cert blank",
                format!(r#"{{"certPem":"  ","keyPem":{key}}}"#),
            ),
        ] {
            let err = parse_tls_resolver_config(&json).unwrap_err();
            assert_eq!(err.code, "E_INVALID_ARGUMENT", "{case}");
            assert!(
                err.detail.contains("both be set or both omitted"),
                "{}",
                err.detail
            );
            let mut state = open_state(true);
            assert!(rotate_tls_config(&mut state, &json)
                .unwrap_err()
                .reason
                .starts_with("E_INVALID_ARGUMENT:"));
        }
        // Both empty still parses: createServer then generates a dev cert.
        assert!(parse_tls_resolver_config(r#"{"certPem":"","keyPem":""}"#).is_ok());

        let mut state = open_state(true);
        for (cert, key) in [(cert_pem.as_str(), ""), ("", key_pem.as_str())] {
            let err = rotate_default_cert(&mut state, cert, key).unwrap_err();
            assert!(
                err.reason.starts_with("E_INVALID_ARGUMENT:"),
                "{}",
                err.reason
            );
        }
    }

    #[test]
    fn sni_helpers_reject_closed_server() {
        let (cert_pem, key_pem) = self_signed_pem();
        let mut state = open_state(true);
        state.closed = true;
        assert!(replace_sni_certs_state(&state, "[]")
            .unwrap_err()
            .reason
            .contains("E_SESSION_CLOSED"));
        assert!(
            upsert_sni_cert_state(&state, "a.example", &cert_pem, &key_pem)
                .unwrap_err()
                .reason
                .contains("E_SESSION_CLOSED")
        );
        assert!(remove_sni_cert_state(&state, "a.example")
            .unwrap_err()
            .reason
            .contains("E_SESSION_CLOSED"));
        assert!(set_unknown_sni_policy_state(&state, "reject")
            .unwrap_err()
            .reason
            .contains("E_SESSION_CLOSED"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn wait_for_server_drain_aborts_tracked_tasks() {
        use crate::spawn_tracked::{spawn_tracked, TaskKind};
        let server_id = u64::MAX - 24;
        let metrics = Arc::new(ServerMetrics::default());
        spawn_tracked(
            Arc::clone(&metrics),
            server_id,
            TaskKind::Session,
            crate::panic_guard::PanicScope::Server(server_id),
            async {
                tokio::time::sleep(Duration::from_secs(30)).await;
            },
        );
        // Give the tracked task a moment to register.
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(crate::spawn_tracked::server_task_count(server_id) >= 1);
        // Keep a stale sessions gauge so abort alone cannot clear idle.
        metrics.sessions_active.store(1, Ordering::SeqCst);
        let result = wait_for_server_drain(
            &metrics,
            server_id,
            CloseDrainTiming {
                grace_period: Duration::ZERO,
                abort_period: Duration::ZERO,
                poll_interval: Duration::from_millis(1),
            },
        )
        .await
        .expect("stale gauge after abort must time out");
        assert!(result.contains("abortedTasks="));
        assert!(result.contains("sessionsActive=1"));
    }

    #[test]
    fn close_drain_timing_production_values_are_stable() {
        let timing = CloseDrainTiming::production();
        assert_eq!(timing.grace_period, Duration::from_secs(5));
        assert_eq!(timing.abort_period, Duration::from_secs(5));
        assert_eq!(timing.poll_interval, Duration::from_millis(50));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn wait_for_server_drain_returns_immediately_when_already_idle() {
        let server_id = u64::MAX - 2;
        let metrics = ServerMetrics::default();
        let result = wait_for_server_drain(
            &metrics,
            server_id,
            CloseDrainTiming {
                grace_period: Duration::from_secs(5),
                abort_period: Duration::from_secs(5),
                poll_interval: Duration::from_millis(50),
            },
        )
        .await;
        assert!(result.is_none());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn wait_for_server_drain_clears_when_gauges_drop_during_grace() {
        let server_id = u64::MAX - 3;
        let metrics = Arc::new(ServerMetrics::default());
        metrics.sessions_active.store(1, Ordering::SeqCst);
        let metrics_c = Arc::clone(&metrics);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(15)).await;
            metrics_c.sessions_active.store(0, Ordering::SeqCst);
        });
        let result = wait_for_server_drain(
            &metrics,
            server_id,
            CloseDrainTiming {
                grace_period: Duration::from_millis(200),
                abort_period: Duration::from_millis(200),
                poll_interval: Duration::from_millis(5),
            },
        )
        .await;
        assert!(result.is_none());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn stale_gauges_without_tracked_tasks_time_out_after_abort_phase() {
        let server_id = u64::MAX - 1;
        let metrics = ServerMetrics::default();
        metrics.session_tasks_active.store(1, Ordering::Relaxed);
        metrics.stream_tasks_active.store(2, Ordering::Relaxed);
        metrics.sessions_active.store(3, Ordering::Relaxed);
        assert_eq!(crate::spawn_tracked::server_task_count(server_id), 0);

        let result = tokio::time::timeout(
            Duration::from_millis(100),
            wait_for_server_drain(
                &metrics,
                server_id,
                CloseDrainTiming {
                    grace_period: Duration::ZERO,
                    abort_period: Duration::ZERO,
                    poll_interval: Duration::from_millis(1),
                },
            ),
        )
        .await
        .expect("close drain must have a bounded abort phase")
        .expect("stale gauges must return a stable timeout diagnostic");

        assert!(result.starts_with("E_BACKPRESSURE_TIMEOUT:"));
        assert!(result.contains("sessionsActive=3"));
        assert!(result.contains("sessionTasksActive=1"));
        assert!(result.contains("streamTasksActive=2"));
        assert!(result.contains("trackedTasksActive=0"));
        assert!(result.contains("abortedTasks=0"));
    }

    struct SlotGuard(Arc<ServerMetrics>);

    impl Drop for SlotGuard {
        fn drop(&mut self) {
            self.0.release_handshake();
        }
    }

    // A step that never finishes, holding a handshake slot the way the
    // incoming-session task does. Expiry must drop it, slot included.
    #[tokio::test(start_paused = true)]
    async fn handshake_deadline_drops_a_stalled_step_and_its_slot() {
        let metrics = Arc::new(ServerMetrics::default());
        assert!(metrics.try_acquire_handshake(1));
        let guard = SlotGuard(Arc::clone(&metrics));
        let deadline = HandshakeDeadline::start(500);

        let result = deadline
            .bound(async move {
                let _guard = guard;
                std::future::pending::<()>().await
            })
            .await;

        assert_eq!(result, Err(HandshakeTimedOut));
        assert_eq!(deadline.elapsed(), Duration::from_millis(500));
        assert_eq!(metrics.handshakes_in_flight.load(Ordering::Acquire), 0);
        assert!(metrics.try_acquire_handshake(1));
    }

    // Steps share one budget: a step after a slow one gets only the remainder,
    // so the whole handshake ends at the deadline, not at twice it.
    #[tokio::test(start_paused = true)]
    async fn handshake_deadline_is_shared_across_steps() {
        let deadline = HandshakeDeadline::start(1_000);

        let first = deadline
            .bound(tokio::time::sleep(Duration::from_millis(700)))
            .await;
        assert_eq!(first, Ok(()));
        let second = deadline
            .bound(tokio::time::sleep(Duration::from_millis(700)))
            .await;

        assert_eq!(second, Err(HandshakeTimedOut));
        assert_eq!(deadline.elapsed(), Duration::from_millis(1_000));
    }

    // Latency is read from the connection's arrival, so it includes the time
    // before the last step started, not just the last step.
    #[tokio::test(start_paused = true)]
    async fn handshake_elapsed_spans_every_step() {
        let deadline = HandshakeDeadline::start(10_000);
        tokio::time::sleep(Duration::from_millis(40)).await;
        let value = deadline.bound(async { 7 }).await;
        assert_eq!(value, Ok(7));
        tokio::time::sleep(Duration::from_millis(2)).await;
        assert_eq!(deadline.elapsed(), Duration::from_millis(42));
    }

    #[tokio::test(start_paused = true)]
    async fn handshake_deadline_saturates_an_unrepresentable_budget() {
        let deadline = HandshakeDeadline::start(u64::MAX);
        let result = deadline
            .bound(tokio::time::sleep(Duration::from_secs(3_600)))
            .await;
        assert_eq!(result, Ok(()));
    }

    fn entry_json(name: &str, cert: &str, key: &str) -> serde_json::Value {
        serde_json::json!({ "serverName": name, "certPem": cert, "keyPem": key })
    }

    fn sni_names(state: &ServerRuntimeState) -> Vec<String> {
        tls_snapshot_from_state(state).unwrap().sni_server_names
    }

    fn patch(state: &mut ServerRuntimeState, value: serde_json::Value) -> napi::Result<()> {
        rotate_tls_config(state, &value.to_string())
    }

    /// A server holding `a.example` and `b.example` with policy `default`.
    fn seeded_state() -> (ServerRuntimeState, String, String) {
        let (cert, key) = self_signed_pem();
        let mut state = open_state(false);
        patch(
            &mut state,
            serde_json::json!({
                "certPem": cert, "keyPem": key, "unknownSniPolicy": "default",
                "sni": [entry_json("a.example", &cert, &key), entry_json("b.example", &cert, &key)],
            }),
        )
        .expect("seed");
        (state, cert, key)
    }

    #[test]
    fn tls_patch_default_pair_alone_keeps_sni_map_and_policy() {
        let (mut state, _, _) = seeded_state();
        let before = state.tls_resolver.default_cert_for_test();
        let (cert2, key2) = self_signed_pem();
        patch(
            &mut state,
            serde_json::json!({ "certPem": cert2, "keyPem": key2 }),
        )
        .expect("pair-only patch");
        assert_eq!(sni_names(&state), ["a.example", "b.example"]);
        assert_eq!(
            tls_snapshot_from_state(&state).unwrap().unknown_sni_policy,
            "default"
        );
        assert!(!Arc::ptr_eq(
            &before,
            &state.tls_resolver.default_cert_for_test()
        ));
    }

    #[test]
    fn tls_patch_policy_alone_keeps_default_cert_and_sni_map() {
        let (mut state, _, _) = seeded_state();
        let before = state.tls_resolver.default_cert_for_test();
        patch(
            &mut state,
            serde_json::json!({ "unknownSniPolicy": "reject" }),
        )
        .expect("policy");
        assert_eq!(
            tls_snapshot_from_state(&state).unwrap().unknown_sni_policy,
            "reject"
        );
        assert_eq!(sni_names(&state), ["a.example", "b.example"]);
        assert!(Arc::ptr_eq(
            &before,
            &state.tls_resolver.default_cert_for_test()
        ));
    }

    #[test]
    fn tls_patch_sni_replaces_the_map_and_empty_sni_clears_it() {
        let (mut state, cert, key) = seeded_state();
        patch(
            &mut state,
            serde_json::json!({ "sni": [entry_json("c.example", &cert, &key)] }),
        )
        .expect("replace");
        assert_eq!(sni_names(&state), ["c.example"]);
        assert_eq!(
            tls_snapshot_from_state(&state).unwrap().unknown_sni_policy,
            "default"
        );
        patch(&mut state, serde_json::json!({ "sni": [] })).expect("clear");
        assert!(sni_names(&state).is_empty());
    }

    #[test]
    fn tls_patch_empty_object_changes_nothing() {
        let (mut state, _, _) = seeded_state();
        let before = state.tls_resolver.default_cert_for_test();
        patch(&mut state, serde_json::json!({})).expect("empty patch");
        assert_eq!(sni_names(&state), ["a.example", "b.example"]);
        assert!(Arc::ptr_eq(
            &before,
            &state.tls_resolver.default_cert_for_test()
        ));
    }

    #[test]
    fn tls_patch_applies_removals_and_upserts_together() {
        let (mut state, cert, key) = seeded_state();
        patch(
            &mut state,
            serde_json::json!({
                "sniRemove": ["A.example"],
                "sniUpsert": [entry_json("c.example", &cert, &key)],
            }),
        )
        .expect("remove + upsert");
        assert_eq!(sni_names(&state), ["b.example", "c.example"]);
        // Removal is checked against the map after a whole-map replacement.
        patch(
            &mut state,
            serde_json::json!({
                "sni": [entry_json("x.example", &cert, &key)],
                "sniRemove": ["x.example"],
                "sniUpsert": [entry_json("y.example", &cert, &key)],
            }),
        )
        .expect("replace, remove, upsert");
        assert_eq!(sni_names(&state), ["y.example"]);
    }

    #[test]
    fn tls_patch_unknown_removal_is_refused_and_applies_nothing() {
        let (mut state, cert, key) = seeded_state();
        let (cert2, key2) = self_signed_pem();
        let before = state.tls_resolver.default_cert_for_test();
        let err = patch(
            &mut state,
            serde_json::json!({
                "certPem": cert2, "keyPem": key2,
                "unknownSniPolicy": "reject",
                "sniUpsert": [entry_json("c.example", &cert, &key)],
                "sniRemove": ["a.example", "missing.example"],
            }),
        )
        .unwrap_err();
        assert!(
            err.reason.starts_with(
                "E_INVALID_ARGUMENT: tls rotation failed: unknown serverName entry: missing.example"
            ),
            "{}",
            err.reason
        );
        assert_eq!(sni_names(&state), ["a.example", "b.example"]);
        assert_eq!(
            tls_snapshot_from_state(&state).unwrap().unknown_sni_policy,
            "default"
        );
        assert!(Arc::ptr_eq(
            &before,
            &state.tls_resolver.default_cert_for_test()
        ));
        // A name only present in the pre-replacement map is unknown.
        let err = patch(
            &mut state,
            serde_json::json!({ "sni": [], "sniRemove": ["a.example"] }),
        )
        .unwrap_err();
        assert!(err.reason.contains("unknown serverName entry"));
        assert_eq!(sni_names(&state), ["a.example", "b.example"]);
    }

    #[test]
    fn tls_patch_cap_applies_to_the_resulting_map() {
        use crate::server_tls::MAX_SNI_ENTRIES;
        let (cert, key) = self_signed_pem();
        let mut state = open_state(true);
        let full: Vec<_> = (0..MAX_SNI_ENTRIES)
            .map(|i| entry_json(&format!("host{i}.example"), &cert, &key))
            .collect();
        patch(&mut state, serde_json::json!({ "sni": full })).expect("fill to the cap");
        let limit = "E_LIMIT_EXCEEDED: tls rotation failed:";
        let err = patch(
            &mut state,
            serde_json::json!({ "sniUpsert": [entry_json("over.example", &cert, &key)] }),
        )
        .unwrap_err();
        assert!(err.reason.starts_with(limit), "{}", err.reason);
        assert_eq!(sni_names(&state).len(), MAX_SNI_ENTRIES);
        // Replacing an existing name, or removing one while adding one, fits.
        patch(
            &mut state,
            serde_json::json!({ "sniUpsert": [entry_json("HOST0.example", &cert, &key)] }),
        )
        .expect("replace existing at the cap");
        patch(
            &mut state,
            serde_json::json!({
                "sniRemove": ["host1.example"],
                "sniUpsert": [entry_json("over.example", &cert, &key)],
            }),
        )
        .expect("swap at the cap");
        // A replacement map over the cap is refused too.
        let over: Vec<_> = (0..MAX_SNI_ENTRIES + 1)
            .map(|i| entry_json(&format!("n{i}.example"), &cert, &key))
            .collect();
        let err = patch(&mut state, serde_json::json!({ "sni": over })).unwrap_err();
        assert!(err.reason.starts_with(limit), "{}", err.reason);
        assert_eq!(sni_names(&state).len(), MAX_SNI_ENTRIES);
    }

    #[test]
    fn tls_patch_refuses_a_half_pair_and_bad_material_without_changes() {
        let (mut state, cert, key) = seeded_state();
        let before = state.tls_resolver.default_cert_for_test();
        for value in [
            serde_json::json!({ "certPem": cert }),
            serde_json::json!({ "keyPem": key }),
            serde_json::json!({ "certPem": cert, "keyPem": "" }),
            serde_json::json!({ "certPem": "", "keyPem": key }),
        ] {
            let err = patch(&mut state, value.clone()).unwrap_err();
            assert!(
                err.reason
                    .starts_with("E_INVALID_ARGUMENT: tls rotation failed:"),
                "{value}: {}",
                err.reason
            );
        }
        let (cert2, key2) = self_signed_pem();
        for value in [
            serde_json::json!({ "certPem": "", "keyPem": "" }),
            serde_json::json!({ "certPem": "nope", "keyPem": "nope" }),
            serde_json::json!({
                "certPem": cert2, "keyPem": key2, "unknownSniPolicy": "reject",
                "sni": [entry_json("z.example", "nope", "nope")],
            }),
            serde_json::json!({
                "certPem": cert2, "keyPem": key2,
                "sniUpsert": [entry_json("z.example", "nope", "nope")],
            }),
        ] {
            let err = patch(&mut state, value.clone()).unwrap_err();
            assert!(
                err.reason.starts_with("E_TLS: tls rotation failed:"),
                "{value}: {}",
                err.reason
            );
        }
        assert_eq!(sni_names(&state), ["a.example", "b.example"]);
        assert_eq!(
            tls_snapshot_from_state(&state).unwrap().unknown_sni_policy,
            "default"
        );
        assert!(Arc::ptr_eq(
            &before,
            &state.tls_resolver.default_cert_for_test()
        ));
    }

    #[test]
    fn tls_patch_without_explicit_default_needs_the_pair_to_touch_sni() {
        let (cert, key) = self_signed_pem();
        for value in [
            serde_json::json!({ "sni": [] }),
            serde_json::json!({ "unknownSniPolicy": "default" }),
            serde_json::json!({ "sniUpsert": [entry_json("a.example", &cert, &key)] }),
            serde_json::json!({ "sniRemove": [] }),
        ] {
            let mut state = open_state(false);
            let err = patch(&mut state, value.clone()).unwrap_err();
            assert!(
                err.reason.starts_with(
                    "E_INVALID_ARGUMENT: tls rotation failed: SNI management requires"
                ),
                "{value}: {}",
                err.reason
            );
            assert!(!state.explicit_default_cert);
        }
        let mut state = open_state(false);
        patch(
            &mut state,
            serde_json::json!({
                "certPem": cert, "keyPem": key,
                "sniUpsert": [entry_json("a.example", &cert, &key)],
            }),
        )
        .expect("pair makes the default explicit");
        assert!(state.explicit_default_cert);
        assert_eq!(sni_names(&state), ["a.example"]);
        // The pair alone is allowed without an explicit default, and makes it so.
        let mut state = open_state(false);
        patch(
            &mut state,
            serde_json::json!({ "certPem": cert, "keyPem": key }),
        )
        .expect("pair");
        assert!(state.explicit_default_cert);
    }

    #[test]
    fn tls_patch_rejects_malformed_fields_and_closed_server() {
        let (mut state, _, _) = seeded_state();
        for value in [
            serde_json::json!({ "sni": "nope" }),
            serde_json::json!({ "sniRemove": "a.example" }),
            serde_json::json!({ "sniRemove": [1] }),
            serde_json::json!({ "sniRemove": ["*"] }),
            serde_json::json!({ "unknownSniPolicy": "allow" }),
        ] {
            let err = patch(&mut state, value.clone()).unwrap_err();
            assert!(
                err.reason
                    .starts_with("E_INVALID_ARGUMENT: tls rotation failed:"),
                "{value}: {}",
                err.reason
            );
        }
        assert_eq!(sni_names(&state), ["a.example", "b.example"]);
        state.closed = true;
        assert!(patch(&mut state, serde_json::json!({}))
            .unwrap_err()
            .reason
            .contains("E_SESSION_CLOSED"));
    }
}
