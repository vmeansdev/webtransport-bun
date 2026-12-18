//! WtEndpoint core builder, outbound QUIC connect, and connection registration.

use super::*;

/// Everything an endpoint takes beyond its role, peer and trust.
#[derive(Clone, Default)]
pub struct EndpointOptions {
    pub limits: WasmLimits,
    pub rate_limits: WasmRateLimits,
    /// Opt-in 0-RTT / early data.
    pub enable_0rtt: bool,
    /// Share one 0-RTT ticket store across the process (loopback only).
    pub share_process_0rtt_ticket_store: bool,
    pub congestion_control: CongestionControlMode,
}

impl EndpointOptions {
    pub fn with_limits(limits: WasmLimits) -> Self {
        Self {
            limits,
            ..Self::default()
        }
    }
}

/// Which side the endpoint plays, with the TLS configuration that side needs.
pub(super) enum Role {
    Server(rustls::ServerConfig),
    /// `None` is the accept-any client of `dev-insecure` builds.
    Client(Option<rustls::ClientConfig>),
}

impl WtEndpoint {
    pub(super) fn build(
        role: Role,
        peer_addr: SocketAddr,
        options: EndpointOptions,
    ) -> Result<Self, String> {
        let EndpointOptions {
            limits,
            rate_limits,
            enable_0rtt,
            share_process_0rtt_ticket_store,
            congestion_control,
        } = options;
        let is_server = matches!(role, Role::Server(_));
        limits.validate()?;
        rate_limits.validate()?;
        let governor = Governor::new(limits.clone())?;
        let rate_limiter = PeerRateLimiter::new(rate_limits, &limits)?;
        let handshake_timeout_ms = limits.handshake_timeout_ms;
        let idle_timeout_ms = limits.idle_timeout_ms;
        let ep_cfg = Arc::new(EndpointConfig::default());
        let idle_timeout =
            match IdleTimeout::try_from(std::time::Duration::from_millis(idle_timeout_ms)) {
                Ok(timeout) => timeout,
                Err(_) => return Err("E_INTERNAL: idleTimeoutMs exceeds QUIC varint range".into()),
            };
        let transport_settings = TransportSettings {
            idle_timeout,
            keep_alive_ms: (!is_server)
                .then(|| KEEP_ALIVE_INTERVAL_MS.min((idle_timeout_ms / 3).max(1))),
            congestion_control,
            streams_bidi: limits.max_streams_per_session_bidi,
            streams_uni: limits.max_streams_per_session_uni,
            stream_window: quic_stream_window(&limits),
            session_window: (limits.max_queued_bytes_per_session as u64)
                .max(quic_stream_window(&limits))
                .min(QUIC_VARINT_MAX),
        };
        let transport = transport_settings.build(WT_MAX_SESSIONS_DEFAULT);
        let ticket_store = if enable_0rtt {
            Some(ticket_store_for_0rtt(share_process_0rtt_ticket_store))
        } else {
            None
        };
        let (inner, quic_config) = match role {
            Role::Server(mut cfg) => {
                let store = ticket_store
                    .clone()
                    .unwrap_or_else(|| Arc::new(InMemoryTicketStore::new(1)));
                configure_server_early_data(&mut cfg, enable_0rtt, store);
                let qsc = match quinn_proto::crypto::rustls::QuicServerConfig::try_from(cfg) {
                    Ok(qsc) => qsc,
                    Err(error) => {
                        return Err(format!("E_INTERNAL: invalid QUIC server config: {error}"))
                    }
                };
                let mut server_config = ServerConfig::with_crypto(Arc::new(qsc));
                server_config.transport = transport;
                (
                    Endpoint::new(ep_cfg, Some(Arc::new(server_config.clone())), true, None),
                    QuicConfig::Server(server_config),
                )
            }
            Role::Client(client_crypto) => {
                let crypto = Self::client_quic_crypto(
                    client_crypto,
                    enable_0rtt,
                    share_process_0rtt_ticket_store,
                    ticket_store.clone(),
                )?;
                let mut client_config = ClientConfig::new(crypto);
                client_config.transport_config(transport);
                (
                    Endpoint::new(ep_cfg, None, true, None),
                    QuicConfig::Client(client_config),
                )
            }
        };
        Ok(Self {
            inner,
            is_server,
            peer_addr,
            conns: HashMap::new(),
            closing: HashMap::new(),
            closing_seq: HashMap::new(),
            next_closing_seq: 0,
            sessions: HashMap::new(),
            handle_to_id: HashMap::new(),
            id_to_handle: HashMap::new(),
            next_id: 1,
            stream_index: HashMap::new(),
            rev_index: HashMap::new(),
            stream_sessions: HashMap::new(),
            locally_closed: HashSet::new(),
            last_now: Instant::now(),
            #[cfg(test)]
            drive_counts: HashMap::new(),
            #[cfg(test)]
            capacity_waiter_visits: 0,
            paused: HashSet::new(),
            half_done: HashMap::new(),
            next_stream: 1,
            events: VecDeque::new(),
            event_reservations: VecDeque::new(),
            quic_config,
            transport_settings,
            endpoint_tx: Vec::new(),
            stateless_resp: Vec::new(),
            transmit_scratch: Vec::new(),
            governor,
            rate_limiter,
            handshake_reservations: HashMap::new(),
            session_reservations: HashMap::new(),
            stream_reservations: HashMap::new(),
            capacity_waiters: CapacityWaitQueue::default(),
            handshake_timeout_ms,
            idle_timeout_ms,
            wt_max_sessions: WT_MAX_SESSIONS_DEFAULT,
            #[cfg(test)]
            test_extra_settings: Vec::new(),
            enable_0rtt,
            ticket_store,
            nst_flush_remaining: HashMap::new(),
            session_closed_count: 0,
            qpack_settings: h3::QpackLocalSettings::disabled(),
            last_error: None,
            tls_resolver: None,
        })
    }

    /// The client's QUIC crypto: the process-shared accept-any config for
    /// `shareProcess0RttTicketStore`, else its own.
    fn client_quic_crypto(
        client_crypto: Option<rustls::ClientConfig>,
        enable_0rtt: bool,
        share_process_0rtt_ticket_store: bool,
        ticket_store: Option<Arc<InMemoryTicketStore>>,
    ) -> Result<Arc<quinn_proto::crypto::rustls::QuicClientConfig>, String> {
        if enable_0rtt && share_process_0rtt_ticket_store && client_crypto.is_none() {
            return shared_0rtt_accept_any_client_crypto();
        }
        // Clone pinned/accept-any crypto so verifier Arcs stay shared across
        // endpoints (required for rustls compatible_config after hydrate).
        let mut crypto = match client_crypto {
            Some(crypto) => crypto,
            None => match spike::client_crypto() {
                Ok(crypto) => crypto,
                Err(error) => return Err(format!("E_INTERNAL: client crypto config: {error}")),
            },
        };
        let store = ticket_store.unwrap_or_else(|| Arc::new(InMemoryTicketStore::new(1)));
        configure_client_early_data(&mut crypto, enable_0rtt, store);
        match quinn_proto::crypto::rustls::QuicClientConfig::try_from(crypto) {
            Ok(qcc) => Ok(Arc::new(qcc)),
            Err(error) => Err(format!("E_INTERNAL: invalid QUIC client config: {error}")),
        }
    }

    /// Client: start a QUIC connection to the peer. Returns the connection id,
    /// or -1 if this is a server endpoint or quinn rejects the connect params
    /// (never panics — a wasm panic would poison the whole registry).
    pub fn connect(&mut self, authority: &str) -> i64 {
        let QuicConfig::Client(cfg) = &self.quic_config else {
            self.set_last_error("E_INTERNAL: client config unavailable");
            return -1;
        };
        let cfg = cfg.clone();
        let now = Instant::now();
        let (id, handshake, session_reservation) = match self.admit_new_connection() {
            Ok(pair) => pair,
            Err(err) => {
                self.set_last_error(err);
                return -1;
            }
        };
        let Some(server_name) = tls_server_name_from_authority(authority) else {
            self.set_last_error("E_INVALID_ARGUMENT: empty authority host");
            return -1;
        };
        let (handle, conn) = match self.inner.connect(now, cfg, self.peer_addr, &server_name) {
            Ok(pair) => pair,
            Err(_) => {
                self.set_last_error("E_INTERNAL: quic connect rejected");
                return -1;
            }
        };
        self.register(handle, id);
        self.conns.insert(handle, conn);
        let enc_cap = usize::try_from(self.qpack_settings.max_table_capacity).unwrap_or(0);
        let mut session = Session {
            qpack_decoder: h3::QpackDecoder::new(&self.qpack_settings),
            qpack_encoder: h3::QpackEncoder::awaiting_peer(enc_cap),
            ..Session::default()
        };
        authority.clone_into(&mut session.authority);
        session.connect_deadline =
            Some(now + std::time::Duration::from_millis(self.handshake_timeout_ms));
        self.sessions.insert(handle, session);
        self.handshake_reservations.insert(handle, handshake);
        self.session_reservations
            .insert(handle, session_reservation);
        i64::from(id)
    }

    /// Admission checks ID space before quinn allocates a connection. Commit
    /// that ID only after connect/accept succeeds.
    pub(super) fn register(&mut self, handle: ConnectionHandle, id: u32) {
        self.next_id = id + 1;
        self.handle_to_id.insert(handle, id);
        self.id_to_handle.insert(id, handle);
    }
}
