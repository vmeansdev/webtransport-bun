//! What a server is started with.

use super::{CongestionControl, Limits, RateLimits, congestion};
use crate::error::{Result, WebTransportError};
use webtransport_core::client::MAX_QPACK_TABLE_CAPACITY;
use webtransport_core::server_spawn::PortSharing;
use webtransport_core::server_tls::{ResolverConfig, SniCertConfig, TlsUpdate, UnknownSniPolicy};
use webtransport_core::{quic_lb, reuseport_steering, server_config, server_spawn};

/// What a server does with a name it has no certificate for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum UnknownSni {
    /// Refuses the handshake.
    Reject,
    /// Shows the default certificate.
    Default,
}

impl From<UnknownSni> for UnknownSniPolicy {
    fn from(from: UnknownSni) -> Self {
        match from {
            UnknownSni::Reject => Self::Reject,
            UnknownSni::Default => Self::Default,
        }
    }
}

/// When a server shows a request that came as 0-RTT data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum EarlyData {
    /// Once its handshake is confirmed.
    Confirmed,
    /// At once. An attacker can replay it.
    Immediate,
}

/// A certificate and key, in PEM, for one server name.
#[derive(Debug, Clone, uniffi::Record)]
pub struct SniCert {
    pub server_name: String,
    pub cert_pem: String,
    pub key_pem: String,
}

impl From<SniCert> for SniCertConfig {
    fn from(from: SniCert) -> Self {
        Self {
            server_name: from.server_name,
            cert_pem: from.cert_pem,
            key_pem: from.key_pem,
        }
    }
}

/// QUIC-LB connection ids, in plaintext, for a balancer that routes by them.
#[derive(Debug, Clone, uniffi::Record)]
pub struct QuicLb {
    pub server_id: Vec<u8>,
    pub nonce_len: u32,
    /// 0 to 6.
    #[uniffi(default = 0)]
    pub config_rotation: u8,
}

/// Routes packets among the sockets of a shared port by their QUIC-LB server
/// id, with BPF objects the operator pinned. Linux only.
#[derive(Debug, Clone, uniffi::Record)]
pub struct Steering {
    /// The slot of this server in the socket array.
    pub key: u32,
    pub sock_array_pin_path: String,
    /// Set by exactly one server of the group.
    #[uniffi(default = None)]
    pub attach_prog_pin_path: Option<String>,
}

/// What a server is started with. It needs a certificate, or `self_signed`.
#[derive(Debug, Clone, uniffi::Record)]
pub struct ServerConfig {
    /// The address to bind.
    pub host: String,
    /// 0 lets the system choose.
    #[uniffi(default = 0)]
    pub port: u16,
    #[uniffi(default = "")]
    pub cert_pem: String,
    #[uniffi(default = "")]
    pub key_pem: String,
    /// Makes a certificate up when none is given. For development: no client
    /// trusts it by itself.
    #[uniffi(default = false)]
    pub self_signed: bool,
    #[uniffi(default = [])]
    pub sni_certs: Vec<SniCert>,
    #[uniffi(default = None)]
    pub unknown_sni: Option<UnknownSni>,
    /// 0-RTT data is refused if this is left out.
    #[uniffi(default = None)]
    pub early_data: Option<EarlyData>,
    #[uniffi(default = None)]
    pub limits: Option<Limits>,
    #[uniffi(default = None)]
    pub rate_limits: Option<RateLimits>,
    #[uniffi(default = None)]
    pub congestion_control: Option<CongestionControl>,
    #[uniffi(default = 0)]
    pub qpack_max_table_capacity: u64,
    /// Shares the port with other servers that also set this. Refused on
    /// Windows; only Linux spreads connections over them.
    #[uniffi(default = false)]
    pub reuse_port: bool,
    #[uniffi(default = None)]
    pub quic_lb: Option<QuicLb>,
    /// Needs `reuse_port` and `quic_lb`.
    #[uniffi(default = None)]
    pub steering: Option<Steering>,
    /// Reports events to the engine's log.
    #[uniffi(default = false)]
    pub log: bool,
    /// Adds addresses and error details to them.
    #[uniffi(default = false)]
    pub debug: bool,
}

fn sharing(reuse_port: bool, steering: Option<Steering>) -> Result<PortSharing> {
    let steering = steering.map(|own| reuseport_steering::ReusePortSteering {
        sock_array_pin_path: own.sock_array_pin_path,
        key: own.key,
        attach_prog_pin_path: own.attach_prog_pin_path,
    });
    match (reuse_port, steering) {
        (true, steering) => Ok(PortSharing::ReusePort { steering }),
        (false, None) => Ok(PortSharing::Exclusive),
        (false, Some(_)) => Err(WebTransportError::invalid("steering needs reuse_port")),
    }
}

impl ServerConfig {
    pub(crate) fn into_core(self) -> Result<server_config::ServerConfig> {
        let tls = ResolverConfig {
            default_cert_pem: self.cert_pem,
            default_key_pem: self.key_pem,
            self_signed: self.self_signed,
            sni_certs: self.sni_certs.into_iter().map(Into::into).collect(),
            unknown_sni_policy: self.unknown_sni.map(Into::into),
        };
        let quic_lb = self.quic_lb.map(|own| {
            quic_lb::QuicLbConfig::new(own.server_id, own.nonce_len as usize, own.config_rotation)
                .map_err(|e| WebTransportError::invalid(e.to_string()))
        });
        let config = server_config::ServerConfig {
            limits: self.limits.unwrap_or_default().into_core()?,
            rate_limits: self.rate_limits.unwrap_or_default().into(),
            congestion_control: congestion(self.congestion_control),
            early_data: match self.early_data {
                None => server_spawn::EarlyData::Off,
                Some(EarlyData::Confirmed) => server_spawn::EarlyData::ZeroRtt,
                Some(EarlyData::Immediate) => server_spawn::EarlyData::ZeroRttEarlySession,
            },
            qpack_max_table_capacity: self.qpack_max_table_capacity.min(MAX_QPACK_TABLE_CAPACITY),
            sharing: sharing(self.reuse_port, self.steering)?,
            quic_lb: quic_lb.transpose()?,
            debug: self.debug,
            ..server_config::ServerConfig::new(self.host, self.port, tls)
        };
        config.validate()?;
        Ok(config)
    }
}

/// A change of a running server's certificates.
#[derive(Debug, Clone, uniffi::Record)]
pub struct TlsChange {
    /// The new default certificate and key; both or neither.
    #[uniffi(default = None)]
    pub cert_pem: Option<String>,
    #[uniffi(default = None)]
    pub key_pem: Option<String>,
    /// Certificates to add, or to put in place of those with the same name.
    #[uniffi(default = [])]
    pub sni_certs: Vec<SniCert>,
    /// Names to remove. Not together with `replace_sni`.
    #[uniffi(default = [])]
    pub remove_names: Vec<String>,
    /// Drops every SNI certificate that is not in `sni_certs`.
    #[uniffi(default = false)]
    pub replace_sni: bool,
    #[uniffi(default = None)]
    pub unknown_sni: Option<UnknownSni>,
}

impl TlsChange {
    pub(crate) fn into_core(self) -> Result<TlsUpdate> {
        if self.replace_sni && !self.remove_names.is_empty() {
            return Err(WebTransportError::invalid(
                "remove_names and replace_sni exclude each other",
            ));
        }
        let certs: Vec<_> = self.sni_certs.into_iter().map(Into::into).collect();
        let some = !certs.is_empty();
        let (sni, sni_upsert) = match self.replace_sni {
            true => (Some(certs), None),
            false => (None, some.then_some(certs)),
        };
        Ok(TlsUpdate {
            cert_pem: self.cert_pem,
            key_pem: self.key_pem,
            sni,
            sni_upsert,
            sni_remove: Some(self.remove_names).filter(|names| !names.is_empty()),
            unknown_sni_policy: self.unknown_sni.map(Into::into),
        })
    }
}
