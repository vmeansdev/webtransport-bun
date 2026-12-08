//! WtEndpoint server certificate constructors.

use super::*;

impl WtEndpoint {
    pub fn new_with_generated_cert(
        peer_addr: SocketAddr,
        common_name: &str,
        validity_days: u32,
        not_before_unix: i64,
    ) -> Result<(Self, String), String> {
        Self::new_with_generated_cert_with_limits(
            peer_addr,
            common_name,
            validity_days,
            not_before_unix,
            WasmLimits::default(),
        )
    }

    pub fn new_with_generated_cert_with_limits(
        peer_addr: SocketAddr,
        common_name: &str,
        validity_days: u32,
        not_before_unix: i64,
        limits: WasmLimits,
    ) -> Result<(Self, String), String> {
        Self::new_with_generated_cert_with_limits_and_rate_limits(
            peer_addr,
            common_name,
            validity_days,
            not_before_unix,
            limits,
            WasmRateLimits::default(),
        )
    }

    pub fn new_with_generated_cert_with_limits_and_rate_limits(
        peer_addr: SocketAddr,
        common_name: &str,
        validity_days: u32,
        not_before_unix: i64,
        limits: WasmLimits,
        rate_limits: WasmRateLimits,
    ) -> Result<(Self, String), String> {
        Self::new_with_generated_cert_with_limits_rate_limits_and_0rtt(
            peer_addr,
            common_name,
            validity_days,
            not_before_unix,
            limits,
            rate_limits,
            false,
        )
    }

    /// Generated-cert server with opt-in 0-RTT / early data.
    pub fn new_with_generated_cert_with_limits_rate_limits_and_0rtt(
        peer_addr: SocketAddr,
        common_name: &str,
        validity_days: u32,
        not_before_unix: i64,
        limits: WasmLimits,
        rate_limits: WasmRateLimits,
        enable_0rtt: bool,
    ) -> Result<(Self, String), String> {
        Self::new_with_generated_cert_with_limits_rate_limits_0rtt_and_ticket_share(
            peer_addr,
            common_name,
            validity_days,
            not_before_unix,
            limits,
            rate_limits,
            enable_0rtt,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_with_generated_cert_with_limits_rate_limits_0rtt_and_ticket_share(
        peer_addr: SocketAddr,
        common_name: &str,
        validity_days: u32,
        not_before_unix: i64,
        limits: WasmLimits,
        rate_limits: WasmRateLimits,
        enable_0rtt: bool,
        share_process_0rtt_ticket_store: bool,
    ) -> Result<(Self, String), String> {
        Self::new_with_generated_cert_with_limits_rate_limits_0rtt_ticket_share_and_cc(
            peer_addr,
            common_name,
            validity_days,
            not_before_unix,
            limits,
            rate_limits,
            enable_0rtt,
            share_process_0rtt_ticket_store,
            CongestionControlMode::Default,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_with_generated_cert_with_limits_rate_limits_0rtt_ticket_share_and_cc(
        peer_addr: SocketAddr,
        common_name: &str,
        validity_days: u32,
        not_before_unix: i64,
        limits: WasmLimits,
        rate_limits: WasmRateLimits,
        enable_0rtt: bool,
        share_process_0rtt_ticket_store: bool,
        congestion_control: CongestionControlMode,
    ) -> Result<(Self, String), String> {
        let gen = crate::cert::generate(common_name, validity_days, not_before_unix)?;
        let hash = crate::cert::sha256_base64(&gen.cert_der);
        let (cfg, resolver) =
            crate::server_tls::server_config_with_live_resolver(gen.cert_der, gen.key_der)?;
        let mut ep = Self::build(
            true,
            peer_addr,
            Some(cfg),
            None,
            limits,
            rate_limits,
            enable_0rtt,
            share_process_0rtt_ticket_store,
            congestion_control,
        )?;
        ep.tls_resolver = Some(resolver);
        Ok((ep, hash))
    }

    /// Server endpoint with caller-supplied PEM cert/key (atomic; no generate-then-rotate).
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_pem_cert_with_limits_rate_limits_0rtt_ticket_share_and_cc(
        peer_addr: SocketAddr,
        cert_pem: &str,
        key_pem: &str,
        limits: WasmLimits,
        rate_limits: WasmRateLimits,
        enable_0rtt: bool,
        share_process_0rtt_ticket_store: bool,
        congestion_control: CongestionControlMode,
    ) -> Result<(Self, String), String> {
        let key = crate::server_tls::certified_key_from_pem(cert_pem, key_pem)?;
        let hash = crate::server_tls::LiveServerCertResolver::new(
            Some(Arc::clone(&key)),
            crate::server_tls::UnknownSniPolicy::Reject,
        )
        .default_cert_hash_base64()
        .ok_or("E_TLS: default cert hash missing after PEM parse")?;
        let (cfg, resolver) = crate::server_tls::server_config_with_live_resolver_key(key)?;
        let mut ep = Self::build(
            true,
            peer_addr,
            Some(cfg),
            None,
            limits,
            rate_limits,
            enable_0rtt,
            share_process_0rtt_ticket_store,
            congestion_control,
        )?;
        ep.tls_resolver = Some(resolver);
        Ok((ep, hash))
    }
}
