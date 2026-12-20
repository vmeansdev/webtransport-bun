//! WtEndpoint server certificate constructors.

use super::*;

impl WtEndpoint {
    pub fn new_with_generated_cert(
        peer_addr: SocketAddr,
        common_name: &str,
        validity_days: u32,
        not_before_unix: i64,
    ) -> Result<(Self, String), String> {
        Self::new_with_generated_cert_with_options(
            peer_addr,
            common_name,
            validity_days,
            not_before_unix,
            EndpointOptions::default(),
        )
    }

    pub fn new_with_generated_cert_with_limits(
        peer_addr: SocketAddr,
        common_name: &str,
        validity_days: u32,
        not_before_unix: i64,
        limits: WasmLimits,
    ) -> Result<(Self, String), String> {
        Self::new_with_generated_cert_with_options(
            peer_addr,
            common_name,
            validity_days,
            not_before_unix,
            EndpointOptions::with_limits(limits),
        )
    }

    pub fn new_with_generated_cert_with_options(
        peer_addr: SocketAddr,
        common_name: &str,
        validity_days: u32,
        not_before_unix: i64,
        options: EndpointOptions,
    ) -> Result<(Self, String), String> {
        let generated = crate::cert::generate(common_name, validity_days, not_before_unix)?;
        let hash = crate::cert::sha256_base64(&generated.cert_der);
        let (cfg, resolver) = crate::server_tls::server_config_with_live_resolver(
            generated.cert_der,
            generated.key_der,
        )?;
        let mut ep = Self::build(Role::Server(cfg), peer_addr, options)?;
        ep.tls_resolver = Some(resolver);
        Ok((ep, hash))
    }

    /// Server endpoint with caller-supplied PEM cert/key (atomic; no generate-then-rotate).
    pub fn new_with_pem_cert_with_options(
        peer_addr: SocketAddr,
        cert_pem: &str,
        key_pem: &str,
        options: EndpointOptions,
    ) -> Result<(Self, String), String> {
        let key = crate::server_tls::certified_key_from_pem(cert_pem, key_pem)?;
        let hash = crate::server_tls::LiveServerCertResolver::new(
            Some(Arc::clone(&key)),
            crate::server_tls::UnknownSniPolicy::Reject,
        )
        .default_cert_hash_base64()
        .ok_or("E_TLS: default cert hash missing after PEM parse")?;
        let (cfg, resolver) = crate::server_tls::server_config_with_live_resolver_key(key)?;
        let mut ep = Self::build(Role::Server(cfg), peer_addr, options)?;
        ep.tls_resolver = Some(resolver);
        Ok((ep, hash))
    }
}
