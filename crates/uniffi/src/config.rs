//! What clients and servers are started with. A field that is left out has
//! the core's default.

mod limits;
mod server;

pub use limits::{Limits, RateLimits};
pub use server::{EarlyData, QuicLb, ServerConfig, SniCert, Steering, TlsChange, UnknownSni};

use crate::error::{Result, WebTransportError};
use webtransport_core::client;

/// What a client takes a server's certificate for good by.
#[derive(Debug, Clone, uniffi::Enum)]
pub enum Trust {
    /// The authorities the system trusts.
    Platform,
    /// These authorities, in PEM, and those the system trusts.
    Authorities { pem: String },
    /// A certificate with one of these SHA-256 hashes, as browsers require
    /// them: ECDSA and valid for up to 14 days.
    Pinned { hashes: Vec<Vec<u8>> },
    /// Anything. For tests.
    Insecure,
}

impl Trust {
    pub(crate) fn into_core(self) -> Result<client::ClientTrust> {
        Ok(match self {
            Self::Platform => client::ClientTrust::Platform,
            Self::Insecure => client::ClientTrust::Insecure,
            Self::Authorities { pem } => client::ClientTrust::CaRoots(pem),
            Self::Pinned { hashes } => {
                let hash = |hash: Vec<u8>| <[u8; 32]>::try_from(hash).ok();
                let hashes = hashes.into_iter().map(hash).collect::<Option<Vec<_>>>();
                let some = hashes.filter(|hashes| !hashes.is_empty());
                client::ClientTrust::Pinned(some.ok_or_else(|| {
                    WebTransportError::invalid("pinned needs hashes, each of 32 bytes")
                })?)
            }
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum CongestionControl {
    Throughput,
    LowLatency,
}

pub(crate) fn congestion(from: Option<CongestionControl>) -> client::CongestionControlMode {
    from.map_or(client::CongestionControlMode::Default, Into::into)
}

impl From<CongestionControl> for client::CongestionControlMode {
    fn from(from: CongestionControl) -> Self {
        match from {
            CongestionControl::Throughput => Self::Throughput,
            CongestionControl::LowLatency => Self::LowLatency,
        }
    }
}

/// How a client connects.
#[derive(Debug, Clone, uniffi::Record)]
pub struct ClientConfig {
    /// The system's authorities if it is left out.
    #[uniffi(default = None)]
    pub trust: Option<Trust>,
    /// The name to ask for and to check the certificate against, if it is not
    /// the one in the URL.
    #[uniffi(default = None)]
    pub server_name: Option<String>,
    #[uniffi(default = None)]
    pub limits: Option<Limits>,
    #[uniffi(default = None)]
    pub congestion_control: Option<CongestionControl>,
    /// May share a connection with another session of the engine that has the
    /// same settings.
    #[uniffi(default = false)]
    pub allow_pooling: bool,
    /// Fails the connect if the peer has no datagrams.
    #[uniffi(default = false)]
    pub require_unreliable: bool,
    /// Sends what it can before the handshake is done, if a ticket allows it.
    /// Such data can be replayed by an attacker.
    #[uniffi(default = false)]
    pub enable_0rtt: bool,
    #[uniffi(default = 0)]
    pub qpack_max_table_capacity: u64,
    /// Reports events to the engine's log.
    #[uniffi(default = false)]
    pub log: bool,
    /// Adds addresses and error details to them.
    #[uniffi(default = false)]
    pub debug: bool,
}

impl ClientConfig {
    pub(crate) fn into_core(self) -> Result<client::ClientConfig> {
        let limits = self.limits.unwrap_or_default();
        let timeouts = client::ClientTimeouts::new(
            limits.handshake_timeout_ms,
            limits.idle_timeout_ms,
            limits.keep_alive_interval_ms,
        );
        let config = client::ClientConfig {
            limits: limits.into_core()?,
            timeouts,
            trust: self.trust.unwrap_or(Trust::Platform).into_core()?,
            server_name: self.server_name,
            allow_pooling: self.allow_pooling,
            require_unreliable: self.require_unreliable,
            enable_0rtt: self.enable_0rtt,
            qpack_max_table_capacity: self
                .qpack_max_table_capacity
                .min(client::MAX_QPACK_TABLE_CAPACITY),
            congestion_control: congestion(self.congestion_control),
        };
        config.validate()?;
        Ok(config)
    }
}
