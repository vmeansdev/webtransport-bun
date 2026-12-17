//! WtEndpoint client and generic constructors.

use super::*;

impl WtEndpoint {
    pub fn new(side: Side, addr: SocketAddr, peer_addr: SocketAddr) -> Result<Self, String> {
        Self::with_options(side, addr, peer_addr, EndpointOptions::default())
    }

    pub fn new_with_limits(
        side: Side,
        addr: SocketAddr,
        peer_addr: SocketAddr,
        limits: WasmLimits,
    ) -> Result<Self, String> {
        Self::with_options(side, addr, peer_addr, EndpointOptions::with_limits(limits))
    }

    /// A server with a generated certificate, or a `dev-insecure` accept-any
    /// client.
    pub fn with_options(
        side: Side,
        _addr: SocketAddr,
        peer_addr: SocketAddr,
        options: EndpointOptions,
    ) -> Result<Self, String> {
        match side {
            Side::Server => {
                let (cfg, _cert_der, resolver) = spike::server_crypto_with_resolver()?;
                let mut ep = Self::build(Role::Server(cfg), peer_addr, options)?;
                ep.tls_resolver = Some(resolver);
                Ok(ep)
            }
            Side::Client => Self::build(Role::Client(None), peer_addr, options),
        }
    }

    /// Production client: pins the server certificate by SHA-256 of its DER
    /// (the browser's `serverCertificateHashes` trust model). The handshake
    /// fails unless the server presents a cert matching one of `hashes`.
    pub fn new_client_pinned(peer_addr: SocketAddr, hashes: Vec<[u8; 32]>) -> Result<Self, String> {
        Self::new_client_pinned_with_options(peer_addr, hashes, EndpointOptions::default())
    }

    pub fn new_client_pinned_with_limits(
        peer_addr: SocketAddr,
        hashes: Vec<[u8; 32]>,
        limits: WasmLimits,
    ) -> Result<Self, String> {
        Self::new_client_pinned_with_options(
            peer_addr,
            hashes,
            EndpointOptions::with_limits(limits),
        )
    }

    pub fn new_client_pinned_with_options(
        peer_addr: SocketAddr,
        hashes: Vec<[u8; 32]>,
        options: EndpointOptions,
    ) -> Result<Self, String> {
        Self::new_client_with_trust(
            peer_addr,
            crate::verify::ClientTrust::Pinned(hashes),
            options,
        )
    }

    /// Client endpoint under an explicit trust model: hash pinning (the
    /// default) or verification against caller-supplied CA roots.
    pub fn new_client_with_trust(
        peer_addr: SocketAddr,
        trust: crate::verify::ClientTrust,
        options: EndpointOptions,
    ) -> Result<Self, String> {
        let crypto = crate::verify::client_crypto(trust)?;
        Self::build(Role::Client(Some(crypto)), peer_addr, options)
    }
}
