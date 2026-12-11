//! WtEndpoint connection stats, peer info, TLS snapshot, tickets, and governor telemetry.

use super::*;

impl WtEndpoint {
    /// The live connection `conn_id` names. A registered id always has its
    /// connection: `register` and the insert into `conns` happen together, and
    /// `cleanup_connection` removes both.
    fn live_conn(&self, conn_id: u32) -> Option<(ConnectionHandle, &Connection)> {
        let handle = *self.id_to_handle.get(&conn_id)?;
        self.conns.get(&handle).map(|conn| (handle, conn))
    }

    /// Quinn connection counters for W3C `getStats()` (JSON), with the
    /// inbound datagrams the endpoint dropped for `session_id`. quinn-proto
    /// counts no lost or expired datagrams, so those members are absent.
    pub fn connection_stats_json(&self, conn_id: u32, session_id: u64) -> String {
        let Some((handle, conn)) = self.live_conn(conn_id) else {
            return serde_json::json!({ "error": "E_SESSION_CLOSED: unknown connection" })
                .to_string();
        };
        let stats = conn.stats();
        let dropped_incoming = self
            .sessions
            .get(&handle)
            .and_then(|s| s.datagrams_dropped.get(&session_id))
            .copied()
            .unwrap_or(0);
        serde_json::json!({
            "bytesSent": stats.udp_tx.bytes,
            "bytesReceived": stats.udp_rx.bytes,
            "packetsSent": stats.udp_tx.datagrams,
            "packetsReceived": stats.udp_rx.datagrams,
            "smoothedRttMs": stats.path.rtt.as_secs_f64() * 1000.0,
            "datagrams": { "droppedIncoming": dropped_incoming }
        })
        .to_string()
    }

    /// Remote address of a live connection for the session `peer` accessor (JSON).
    pub fn connection_peer_json(&self, conn_id: u32) -> String {
        let Some((_, conn)) = self.live_conn(conn_id) else {
            return serde_json::json!({ "error": "E_SESSION_CLOSED: unknown connection" })
                .to_string();
        };
        let addr = conn.remote_address();
        serde_json::json!({
            "ip": addr.ip().to_string(),
            "port": addr.port(),
        })
        .to_string()
    }

    pub fn tls_snapshot_json(&self) -> String {
        match &self.tls_resolver {
            Some(r) => r.snapshot_json(),
            None => serde_json::json!({
                "unknownSniPolicy": "reject",
                "defaultCertPresent": self.is_server,
                "sniServerNames": [],
                "sniCertSelections": 0,
                "defaultCertSelections": 0,
                "unknownSniRejectedCount": 0,
            })
            .to_string(),
        }
    }

    pub fn dump_client_ticket(&self, server_name: &str) -> Option<Vec<u8>> {
        let host = tls_server_name_from_authority(server_name)?;
        self.ticket_store
            .as_ref()
            .and_then(|store| store.export_client_tickets(&host))
    }

    /// Hydrate client TLS tickets from an opaque vault blob before connect.
    pub fn import_client_ticket(&self, server_name: &str, blob: &[u8]) -> bool {
        let Some(host) = tls_server_name_from_authority(server_name) else {
            return false;
        };
        self.ticket_store
            .as_ref()
            .is_some_and(|store| store.import_client_tickets(&host, blob))
    }

    /// Client: whether the connection currently has 0-RTT keys (ticket present).
    /// Does not imply the peer accepted early data.
    pub fn conn_has_0rtt(&self, conn_id: u32) -> bool {
        self.live_conn(conn_id).is_some_and(|(_, c)| c.has_0rtt())
    }

    /// Client: whether the peer accepted 0-RTT data for this connection.
    pub fn conn_accepted_0rtt(&self, conn_id: u32) -> bool {
        self.live_conn(conn_id)
            .is_some_and(|(_, c)| c.accepted_0rtt())
    }

    /// Whether the handshake has completed. A connection this endpoint no
    /// longer holds reads true: it either completed or never carried a session.
    pub fn conn_handshake_confirmed(&self, conn_id: u32) -> bool {
        self.live_conn(conn_id)
            .is_none_or(|(_, c)| !c.is_handshaking())
    }

    pub fn governor_snapshot_json(&mut self) -> String {
        self.count_all_datagram_evictions();
        let snapshot = self.governor.snapshot(0, None);
        let rate_limit_snapshot: RateLimitSnapshot = self.rate_limiter.snapshot();
        let wt_sessions_active: u64 = self
            .sessions
            .values()
            .map(|s| s.active_wt_count() as u64)
            .sum();
        serde_json::json!({
            "sessionsActive": snapshot.sessions_active,
            "handshakesInFlight": snapshot.handshakes_in_flight,
            "streamsActiveGlobal": snapshot.streams_active_global,
            "queuedBytesGlobal": snapshot.queued_bytes_global,
            "hostTokensActive": snapshot.host_tokens_active,
            "rateLimitBucketCount": rate_limit_snapshot.bucket_count,
            "rateLimitPrefixBucketCount": rate_limit_snapshot.prefix_bucket_count,
            "rateLimitedHandshakeCount": rate_limit_snapshot.rate_limited_handshake_count,
            "rateLimitedStreamOpenCount": rate_limit_snapshot.rate_limited_stream_open_count,
            "rateLimitedDatagramIngressCount": rate_limit_snapshot.rate_limited_datagram_ingress_count,
            "rateLimitedByPrefixCount": rate_limit_snapshot.rate_limited_by_prefix_count,
            "limitExceededCount": snapshot.limit_exceeded_count,
            "datagramsDroppedCount": snapshot.datagrams_dropped_count,
            "datagramsDroppedTooLargeCount": snapshot.datagrams_dropped_too_large_count,
            "datagramsDroppedTransportBufferCount": snapshot.datagrams_dropped_transport_buffer_count,
            "handshakeTimeoutMs": self.handshake_timeout_ms,
            "idleTimeoutMs": self.idle_timeout_ms,
            "wtSessionsActive": wt_sessions_active,
            "sessionClosedCount": self.session_closed_count,
        })
        .to_string()
    }
}
