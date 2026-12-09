//! WtEndpoint client and generic constructors.

use super::*;

impl WtEndpoint {
    pub fn new(is_server: bool, _addr: SocketAddr, peer_addr: SocketAddr) -> Result<Self, String> {
        Self::new_with_limits_and_rate_limits(
            is_server,
            _addr,
            peer_addr,
            WasmLimits::default(),
            WasmRateLimits::default(),
        )
    }

    pub fn new_with_limits(
        is_server: bool,
        _addr: SocketAddr,
        peer_addr: SocketAddr,
        limits: WasmLimits,
    ) -> Result<Self, String> {
        Self::new_with_limits_and_rate_limits(
            is_server,
            _addr,
            peer_addr,
            limits,
            WasmRateLimits::default(),
        )
    }

    pub fn new_with_limits_and_rate_limits(
        is_server: bool,
        _addr: SocketAddr,
        peer_addr: SocketAddr,
        limits: WasmLimits,
        rate_limits: WasmRateLimits,
    ) -> Result<Self, String> {
        Self::new_with_limits_rate_limits_and_0rtt(
            is_server,
            _addr,
            peer_addr,
            limits,
            rate_limits,
            false,
        )
    }

    /// Same as [`Self::new_with_limits_and_rate_limits`] with opt-in 0-RTT.
    pub fn new_with_limits_rate_limits_and_0rtt(
        is_server: bool,
        _addr: SocketAddr,
        peer_addr: SocketAddr,
        limits: WasmLimits,
        rate_limits: WasmRateLimits,
        enable_0rtt: bool,
    ) -> Result<Self, String> {
        Self::new_with_limits_rate_limits_0rtt_and_ticket_share(
            is_server,
            _addr,
            peer_addr,
            limits,
            rate_limits,
            enable_0rtt,
            false,
        )
    }

    /// Opt-in 0-RTT with optional process-shared ticket store (loopback only).
    pub fn new_with_limits_rate_limits_0rtt_and_ticket_share(
        is_server: bool,
        _addr: SocketAddr,
        peer_addr: SocketAddr,
        limits: WasmLimits,
        rate_limits: WasmRateLimits,
        enable_0rtt: bool,
        share_process_0rtt_ticket_store: bool,
    ) -> Result<Self, String> {
        Self::new_with_limits_rate_limits_0rtt_ticket_share_and_cc(
            is_server,
            _addr,
            peer_addr,
            limits,
            rate_limits,
            enable_0rtt,
            share_process_0rtt_ticket_store,
            CongestionControlMode::Default,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_with_limits_rate_limits_0rtt_ticket_share_and_cc(
        is_server: bool,
        _addr: SocketAddr,
        peer_addr: SocketAddr,
        limits: WasmLimits,
        rate_limits: WasmRateLimits,
        enable_0rtt: bool,
        share_process_0rtt_ticket_store: bool,
        congestion_control: CongestionControlMode,
    ) -> Result<Self, String> {
        if is_server {
            let (cfg, _cert_der, resolver) = spike::server_crypto_with_resolver()?;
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
            Ok(ep)
        } else {
            Self::build(
                false,
                peer_addr,
                None,
                None,
                limits,
                rate_limits,
                enable_0rtt,
                share_process_0rtt_ticket_store,
                congestion_control,
            )
        }
    }

    /// Production client: pins the server certificate by SHA-256 of its DER
    /// (the browser's `serverCertificateHashes` trust model). The handshake
    /// fails unless the server presents a cert matching one of `hashes`.
    pub fn new_client_pinned(peer_addr: SocketAddr, hashes: Vec<[u8; 32]>) -> Result<Self, String> {
        Self::new_client_pinned_with_limits_and_rate_limits(
            peer_addr,
            hashes,
            WasmLimits::default(),
            WasmRateLimits::default(),
        )
    }

    pub fn new_client_pinned_with_limits(
        peer_addr: SocketAddr,
        hashes: Vec<[u8; 32]>,
        limits: WasmLimits,
    ) -> Result<Self, String> {
        Self::new_client_pinned_with_limits_and_rate_limits(
            peer_addr,
            hashes,
            limits,
            WasmRateLimits::default(),
        )
    }

    pub fn new_client_pinned_with_limits_and_rate_limits(
        peer_addr: SocketAddr,
        hashes: Vec<[u8; 32]>,
        limits: WasmLimits,
        rate_limits: WasmRateLimits,
    ) -> Result<Self, String> {
        Self::new_client_pinned_with_limits_rate_limits_and_0rtt(
            peer_addr,
            hashes,
            limits,
            rate_limits,
            false,
        )
    }

    /// Pinned client with opt-in 0-RTT / early data.
    pub fn new_client_pinned_with_limits_rate_limits_and_0rtt(
        peer_addr: SocketAddr,
        hashes: Vec<[u8; 32]>,
        limits: WasmLimits,
        rate_limits: WasmRateLimits,
        enable_0rtt: bool,
    ) -> Result<Self, String> {
        Self::new_client_pinned_with_limits_rate_limits_0rtt_and_ticket_share(
            peer_addr,
            hashes,
            limits,
            rate_limits,
            enable_0rtt,
            false,
        )
    }

    pub fn new_client_pinned_with_limits_rate_limits_0rtt_and_ticket_share(
        peer_addr: SocketAddr,
        hashes: Vec<[u8; 32]>,
        limits: WasmLimits,
        rate_limits: WasmRateLimits,
        enable_0rtt: bool,
        share_process_0rtt_ticket_store: bool,
    ) -> Result<Self, String> {
        Self::new_client_pinned_with_limits_rate_limits_0rtt_ticket_share_and_cc(
            peer_addr,
            hashes,
            limits,
            rate_limits,
            enable_0rtt,
            share_process_0rtt_ticket_store,
            CongestionControlMode::Default,
        )
    }

    pub fn new_client_pinned_with_limits_rate_limits_0rtt_ticket_share_and_cc(
        peer_addr: SocketAddr,
        hashes: Vec<[u8; 32]>,
        limits: WasmLimits,
        rate_limits: WasmRateLimits,
        enable_0rtt: bool,
        share_process_0rtt_ticket_store: bool,
        congestion_control: CongestionControlMode,
    ) -> Result<Self, String> {
        Self::new_client_with_trust(
            peer_addr,
            crate::verify::ClientTrust::Pinned(hashes),
            limits,
            rate_limits,
            enable_0rtt,
            share_process_0rtt_ticket_store,
            congestion_control,
        )
    }

    /// Client endpoint under an explicit trust model: hash pinning (the
    /// default) or verification against caller-supplied CA roots.
    pub fn new_client_with_trust(
        peer_addr: SocketAddr,
        trust: crate::verify::ClientTrust,
        limits: WasmLimits,
        rate_limits: WasmRateLimits,
        enable_0rtt: bool,
        share_process_0rtt_ticket_store: bool,
        congestion_control: CongestionControlMode,
    ) -> Result<Self, String> {
        let crypto = crate::verify::client_crypto(trust)?;
        Self::build(
            false,
            peer_addr,
            None,
            Some(crypto),
            limits,
            rate_limits,
            enable_0rtt,
            share_process_0rtt_ticket_store,
            congestion_control,
        )
    }
}
