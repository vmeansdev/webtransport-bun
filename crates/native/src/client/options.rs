//! What a connect needs besides its URL.

use super::config::ClientTransportOptions;
use super::{
    ClientTrust, CongestionControlMode, DEFAULT_CLIENT_IDLE_TIMEOUT_MS,
    DEFAULT_HANDSHAKE_TIMEOUT_MS, check_pooling_compatibility,
};
use crate::error::{WtError, WtResult};
use crate::limits::{Limits, check_range};

#[derive(Clone, Debug)]
pub(crate) struct ClientConfig {
    pub(crate) limits: Limits,
    pub(crate) timeouts: ClientTimeouts,
    pub(crate) trust: ClientTrust,
    pub(crate) server_name: Option<String>,
    pub(crate) allow_pooling: bool,
    pub(crate) require_unreliable: bool,
    pub(crate) enable_0rtt: bool,
    /// QPACK dynamic-table capacity to advertise (0 = static-only, the default).
    pub(crate) qpack_max_table_capacity: u64,
    pub(crate) congestion_control: CongestionControlMode,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            limits: Limits::default(),
            timeouts: ClientTimeouts::default(),
            trust: ClientTrust::Platform,
            server_name: None,
            allow_pooling: false,
            require_unreliable: false,
            enable_0rtt: false,
            qpack_max_table_capacity: 0,
            congestion_control: CongestionControlMode::Default,
        }
    }
}

impl ClientConfig {
    pub(crate) fn validate(&self) -> WtResult<()> {
        self.limits.validate()?;
        self.timeouts.validate()?;
        check_pooling_compatibility(
            self.allow_pooling,
            !self.trust.pinned_hashes().is_empty(),
            self.enable_0rtt,
        )
        .map_err(|text| WtError::from_wire(text.to_string()))
    }

    pub(super) fn transport(&self) -> ClientTransportOptions<'_> {
        ClientTransportOptions {
            insecure_skip_verify: self.trust.insecure_skip_verify(),
            ca_pem: self.trust.ca_pem(),
            pinned_hashes: self.trust.pinned_hashes(),
            congestion_control: self.congestion_control,
            idle_timeout_ms: self.timeouts.idle_ms,
            keep_alive_interval_ms: self.timeouts.keep_alive_ms,
            qpack_max_table_capacity: self.qpack_max_table_capacity,
            limits: &self.limits,
        }
    }
}

/// The three timeouts a connect uses, in place of the ones in [`Limits`],
/// whose defaults are the server's. A keep-alive of 0 is disabled.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ClientTimeouts {
    pub(crate) handshake_ms: u64,
    pub(crate) idle_ms: u64,
    pub(crate) keep_alive_ms: u64,
}

impl Default for ClientTimeouts {
    fn default() -> Self {
        Self::new(None, None, None)
    }
}

impl ClientTimeouts {
    pub(crate) fn new(
        handshake_ms: Option<u64>,
        idle_ms: Option<u64>,
        keep_alive_ms: Option<u64>,
    ) -> Self {
        let idle_ms = idle_ms.unwrap_or(DEFAULT_CLIENT_IDLE_TIMEOUT_MS);
        Self {
            handshake_ms: handshake_ms.unwrap_or(DEFAULT_HANDSHAKE_TIMEOUT_MS),
            idle_ms,
            // Idle/3 keeps a live-but-quiet connection up through two lost
            // pings while a dead path still times out.
            keep_alive_ms: keep_alive_ms.unwrap_or(idle_ms / 3),
        }
    }

    fn validate(&self) -> WtResult<()> {
        check_range("handshakeTimeoutMs", self.handshake_ms)?;
        check_range("idleTimeoutMs", self.idle_ms)?;
        check_range("keepAliveIntervalMs", self.keep_alive_ms)
    }
}
