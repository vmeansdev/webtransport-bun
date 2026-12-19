//! QUIC-LB option parsing and Quinn ConnectionIdGenerator implementation.

use super::*;

/// Reads the `quicLb` server option out of the JSON options blob.
///
/// Absent (or `null`) means quinn's default CIDs. Present means every field is
/// checked here: nothing is defaulted except `configRotation`, because a
/// balancer that guesses a length decodes a different layout than the server
/// writes. Errors are returned without the `E_INVALID_ARGUMENT:` prefix; the
/// N-API boundary adds it.
pub fn parse_quic_lb_options(opts: &serde_json::Value) -> Result<Option<QuicLbConfig>, String> {
    let Some(raw) = opts.get("quicLb") else {
        return Ok(None);
    };
    if raw.is_null() {
        return Ok(None);
    }
    let table = raw
        .as_object()
        .ok_or_else(|| "quicLb must be an object".to_string())?;

    let server_id_raw = table
        .get("serverId")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "quicLb.serverId must be an array of octets".to_string())?;
    let mut server_id = Vec::with_capacity(server_id_raw.len());
    for (i, octet) in server_id_raw.iter().enumerate() {
        let value = octet
            .as_u64()
            .filter(|v| *v <= u64::from(u8::MAX))
            .ok_or_else(|| format!("quicLb.serverId[{i}] must be an integer in 0-255"))?;
        server_id.push(value as u8);
    }

    let nonce_len = table
        .get("nonceLen")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| {
            "quicLb.nonceLen is required: a balancer decodes the nonce by \
             configured length, never from the wire"
                .to_string()
        })?;
    let nonce_len = usize::try_from(nonce_len)
        .map_err(|_| format!("quicLb.nonceLen is out of range: {nonce_len}"))?;

    let config_rotation = match table.get("configRotation") {
        None | Some(serde_json::Value::Null) => 0u8,
        Some(value) => value
            .as_u64()
            .and_then(|v| u8::try_from(v).ok())
            .ok_or_else(|| "quicLb.configRotation must be an integer in 0-6".to_string())?,
    };

    QuicLbConfig::new(server_id, nonce_len, config_rotation)
        .map(Some)
        .map_err(|e| e.to_string())
}

/// Issues QUIC-LB connection IDs for one endpoint.
///
/// Installed as a factory on the endpoint config, so quinn may build several of
/// these; they are stateless apart from the shared configuration and the
/// system CSPRNG, so instances are interchangeable.
#[derive(Debug)]
pub struct QuicLbCidGenerator {
    config: QuicLbConfig,
    rng: &'static dyn rustls::crypto::SecureRandom,
}

impl QuicLbCidGenerator {
    pub fn new(config: QuicLbConfig) -> Self {
        // The same CSPRNG the TLS stack already uses in this process
        // (`server_tls.rs`, `client.rs`), so QUIC-LB adds no new entropy
        // source and no new dependency.
        Self {
            config,
            rng: rustls::crypto::ring::default_provider().secure_random,
        }
    }

    /// The factory quinn's `EndpointConfig::cid_generator` wants
    /// (quinn-proto 0.11.16 `config/mod.rs:77-83`). The validated config is
    /// captured by the closure, so every generator quinn builds writes the
    /// same server ID.
    pub fn factory(
        config: QuicLbConfig,
    ) -> impl Fn() -> Box<dyn ConnectionIdGenerator> + Send + Sync + 'static {
        move || Box::new(Self::new(config.clone())) as Box<dyn ConnectionIdGenerator>
    }
}

impl ConnectionIdGenerator for QuicLbCidGenerator {
    #[expect(
        clippy::expect_used,
        reason = "quinn's generate_cid cannot fail, and a CID from a failed CSPRNG breaks QUIC-LB 5.4; quinn's own generators panic here too"
    )]
    fn generate_cid(&mut self) -> ConnectionId {
        let mut cid = vec![0u8; self.config.cid_len()];
        let server_id_end = 1 + self.config.server_id.len();
        cid[1..server_id_end].copy_from_slice(&self.config.server_id);
        // Random first octet, then overwrite the top three bits with the
        // config rotation: the five low bits are random per §3.3 for a server
        // not using length self-description.
        self.rng
            .fill(&mut cid[..1])
            .and_then(|()| self.rng.fill(&mut cid[server_id_end..]))
            // A failed system CSPRNG cannot be papered over: a predictable
            // nonce breaks §5.4 and, worse, lets `new_cid` spin. quinn's own
            // generators panic here for the same reason.
            .expect("system CSPRNG must produce QUIC-LB connection ID bytes");
        cid[0] = (self.config.config_rotation << 5) | (cid[0] & 0b0001_1111);
        ConnectionId::new(&cid)
    }

    /// quinn consults this before spending work on a packet whose destination
    /// CID it does not recognize (quinn-proto 0.11.16 `endpoint.rs:249-253`).
    /// Leaving the trait's default `Ok(())` in place would silently drop that
    /// junk-packet filter, so a QUIC-LB endpoint checks the two things its
    /// layout makes cheap to check: the config rotation it issues under, and
    /// its own server ID. False positives are allowed by the trait; the nonce
    /// is not checkable and is not checked.
    fn validate(&self, cid: &ConnectionId) -> Result<(), InvalidCid> {
        let bytes: &[u8] = cid;
        if bytes.len() != self.config.cid_len() {
            return Err(InvalidCid);
        }
        if decode_config_rotation(bytes) != Some(self.config.config_rotation) {
            return Err(InvalidCid);
        }
        match decode_server_id(bytes, self.config.server_id.len()) {
            Some(id) if id == self.config.server_id => Ok(()),
            _ => Err(InvalidCid),
        }
    }

    fn cid_len(&self) -> usize {
        self.config.cid_len()
    }

    /// No time-based rotation, matching quinn's own default. §3.1 rotation is
    /// a configuration change, driven by the configuration agent and delivered
    /// with NEW_CONNECTION_ID frames on demand; a wall-clock lifetime here
    /// would retire CIDs for a reason QUIC-LB does not have.
    fn cid_lifetime(&self) -> Option<std::time::Duration> {
        None
    }
}
