//! What a server is started with.

use crate::client::CongestionControlMode;
use crate::egress_pacer::PacerConfig;
use crate::error::{WtCode, WtError, WtResult};
use crate::limits::Limits;
use crate::quic_lb::QuicLbConfig;
use crate::rate_limit::RateLimits;
use crate::server_spawn::{EarlyData, PortSharing, REUSE_PORT_UNSUPPORTED, reuse_port_supported};
use crate::server_tls::ResolverConfig;

#[derive(Debug)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    pub tls: ResolverConfig,
    pub limits: Limits,
    pub rate_limits: RateLimits,
    pub congestion_control: CongestionControlMode,
    pub early_data: EarlyData,
    /// QPACK dynamic-table capacity to advertise (0 = static-only, the default).
    pub qpack_max_table_capacity: u64,
    pub sharing: PortSharing,
    /// QUIC-LB connection IDs: this instance's server ID in the clear so an L4
    /// balancer routes by CID rather than by 4-tuple. `None` leaves quinn's
    /// default CIDs (docs/OPERATIONS.md).
    pub quic_lb: Option<QuicLbConfig>,
    /// The experimental egress pacer. It is process-wide, so the first
    /// configuration wins and starting a server with a conflicting one fails.
    pub egress_pacer: Option<PacerConfig>,
    pub debug: bool,
}

impl ServerConfig {
    /// A server with every option at its default.
    pub fn new(host: String, port: u16, tls: ResolverConfig) -> Self {
        Self {
            host,
            port,
            tls,
            limits: Limits::default(),
            rate_limits: RateLimits::default(),
            congestion_control: CongestionControlMode::Default,
            early_data: EarlyData::default(),
            qpack_max_table_capacity: 0,
            sharing: PortSharing::default(),
            quic_lb: None,
            egress_pacer: None,
            debug: false,
        }
    }

    pub fn validate(&self) -> WtResult<()> {
        self.validate_sharing()?;
        self.limits.validate()?;
        self.rate_limits.validate()?;
        self.tls.validate()?;
        Ok(())
    }

    /// Steering without `quic_lb` is 100% hash-fallback while looking
    /// configured, so it is refused rather than half-honored.
    fn validate_sharing(&self) -> WtResult<()> {
        let PortSharing::ReusePort { steering } = &self.sharing else {
            return Ok(());
        };
        let refuse = |code, detail: &str| Err(WtError::new(code, detail.to_string()));
        if !reuse_port_supported() {
            return refuse(WtCode::EUnsupportedArgument, REUSE_PORT_UNSUPPORTED);
        }
        if let Some(steering) = steering {
            steering.validate()?;
            if self.quic_lb.is_none() {
                return refuse(
                    WtCode::EInvalidArgument,
                    "reusePortSteering requires quicLb — \
                     without QUIC-LB CIDs every packet falls back to the \
                     kernel hash and the steering program steers nothing",
                );
            }
        }
        if self.port == 0 {
            return refuse(
                WtCode::EInvalidArgument,
                "reusePort requires an explicit port; \
                 port 0 asks the OS for a fresh ephemeral port per instance, \
                 so nothing shares a port",
            );
        }
        Ok(())
    }
}
