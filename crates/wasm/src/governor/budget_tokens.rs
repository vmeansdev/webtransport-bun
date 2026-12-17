//! Governor host-token transfer, release, snapshot, and Reservation Drop.

use super::*;

impl Governor {
    pub fn transfer_to_host(&self, mut reservation: Reservation) -> Result<u32, String> {
        let Some(kind) = reservation.kind.take() else {
            return Err("E_INTERNAL: reservation already consumed".to_string());
        };
        let Some(inner_rc) = reservation.inner.take() else {
            return Err("E_INTERNAL: reservation missing governor".to_string());
        };
        match kind {
            ReservationKind::QueuedBytes { .. } => {
                let mut inner = inner_rc.borrow_mut();
                let token = match Self::allocate_host_token(&mut inner) {
                    Ok(token) => token,
                    Err(error) => {
                        GovernorInner::release_kind(&mut inner, &kind);
                        return Err(error);
                    }
                };
                inner.host_tokens.insert(token, HostToken { kind });
                Ok(token)
            }
            other @ (ReservationKind::Handshake
            | ReservationKind::Session { .. }
            | ReservationKind::Stream { .. }) => {
                drop(Reservation {
                    inner: Some(inner_rc),
                    kind: Some(other),
                });
                Err("E_INTERNAL: only queued-byte reservations can transfer to host".to_string())
            }
        }
    }

    pub fn release_host_token(&self, token: u32) -> bool {
        self.release_host_token_with_context(token).is_some()
    }

    /// Release a host token and return the queue it freed so the endpoint can
    /// resume any reliable streams parked behind that capacity.
    pub(crate) fn release_host_token_with_context(&self, token: u32) -> Option<(u32, Option<u32>)> {
        let host = self.inner.borrow_mut().host_tokens.remove(&token)?;
        let context = match &host.kind {
            ReservationKind::QueuedBytes { conn, stream, .. } => Some((*conn, *stream)),
            ReservationKind::Handshake
            | ReservationKind::Session { .. }
            | ReservationKind::Stream { .. } => None,
        };
        GovernorInner::release_kind(&mut self.inner.borrow_mut(), &host.kind);
        context
    }

    /// Release every payload reservation currently owned by the JS host.
    /// Endpoint teardown uses this as a last-resort safety net after the host
    /// has released its individual leases. Returning the count makes repeated
    /// close/churn behavior directly verifiable.
    pub fn release_all_host_tokens(&self) -> usize {
        let mut inner = self.inner.borrow_mut();
        let hosts = std::mem::take(&mut inner.host_tokens);
        let count = hosts.len();
        for host in hosts.values() {
            GovernorInner::release_kind(&mut inner, &host.kind);
        }
        count
    }

    pub(super) fn allocate_host_token(inner: &mut GovernorInner) -> Result<u32, String> {
        let ceiling = inner.host_token_ceiling.max(1);
        let start = inner.next_host_token.clamp(1, ceiling);
        let mut candidate = start;
        loop {
            if !inner.host_tokens.contains_key(&candidate) {
                inner.next_host_token = if candidate >= ceiling {
                    1
                } else {
                    candidate + 1
                };
                return Ok(candidate);
            }
            candidate = if candidate >= ceiling {
                1
            } else {
                candidate + 1
            };
            if candidate == start {
                return Err("E_LIMIT_EXCEEDED: host reservation token space exhausted".to_string());
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn set_host_token_ceiling_for_test(&self, ceiling: u32) {
        let mut inner = self.inner.borrow_mut();
        inner.host_token_ceiling = ceiling.max(1);
        inner.next_host_token = inner.next_host_token.clamp(1, inner.host_token_ceiling);
    }

    pub fn snapshot(&self, conn: u32, stream: Option<u32>) -> GovernorSnapshot {
        let inner = self.inner.borrow();
        GovernorSnapshot {
            sessions_active: inner.sessions_active,
            handshakes_in_flight: inner.handshakes_in_flight,
            streams_active_global: inner.streams_active_global,
            queued_bytes_global: inner.queued_bytes_global,
            queued_bytes_for_stream: stream
                .and_then(|stream_id| {
                    inner
                        .queued_bytes_per_stream
                        .get(&(conn, stream_id))
                        .copied()
                })
                .unwrap_or(0),
            host_tokens_active: inner.host_tokens.len(),
            limit_exceeded_count: inner.limit_exceeded_count,
            datagrams_dropped_count: inner.datagrams_dropped_count,
            datagrams_dropped_too_large_count: inner.datagrams_dropped_too_large_count,
            datagrams_dropped_transport_buffer_count: inner
                .datagrams_dropped_transport_buffer_count,
        }
    }

    /// Count one server handshake that ran out of `handshakeTimeoutMs` before
    /// its CONNECT was answered: an admission refused at a cap, as on native.
    pub fn count_handshake_timed_out(&self) {
        self.inner.borrow_mut().count_limit_exceeded();
    }

    /// Count one inbound datagram dropped for a reason without a share of its
    /// own: no queue budget, over the ingress rate, or no live session.
    pub fn count_datagram_dropped(&self) {
        let mut inner = self.inner.borrow_mut();
        inner.datagrams_dropped_count = inner.datagrams_dropped_count.saturating_add(1);
    }

    /// Count one inbound datagram dropped for being larger than
    /// `maxDatagramSize`; it is one of the dropped datagrams too.
    pub fn count_datagram_dropped_too_large(&self) {
        let mut inner = self.inner.borrow_mut();
        inner.datagrams_dropped_count = inner.datagrams_dropped_count.saturating_add(1);
        inner.datagrams_dropped_too_large_count =
            inner.datagrams_dropped_too_large_count.saturating_add(1);
    }

    /// Count `evicted` received datagrams quinn discarded from a full receive
    /// buffer; they are dropped datagrams too.
    pub fn count_datagrams_dropped_transport_buffer(&self, evicted: u64) {
        let mut inner = self.inner.borrow_mut();
        inner.datagrams_dropped_count = inner.datagrams_dropped_count.saturating_add(evicted);
        inner.datagrams_dropped_transport_buffer_count = inner
            .datagrams_dropped_transport_buffer_count
            .saturating_add(evicted);
    }
}

impl GovernorInner {
    pub(super) fn count_limit_exceeded(&mut self) {
        self.limit_exceeded_count = self.limit_exceeded_count.saturating_add(1);
    }

    pub(super) fn release_kind(&mut self, kind: &ReservationKind) {
        match kind {
            ReservationKind::Handshake => {
                self.handshakes_in_flight = self.handshakes_in_flight.saturating_sub(1);
            }
            ReservationKind::Session { conn } => {
                let _ = conn;
                self.sessions_active = self.sessions_active.saturating_sub(1);
            }
            ReservationKind::Stream {
                conn,
                session_id,
                kind,
            } => {
                self.streams_active_global = self.streams_active_global.saturating_sub(1);
                let map = match kind {
                    StreamKind::Bidi => &mut self.streams_bidi_per_session,
                    StreamKind::Uni => &mut self.streams_uni_per_session,
                };
                Self::decrement_map(map, (*conn, *session_id));
            }
            ReservationKind::QueuedBytes {
                conn,
                session_id,
                stream,
                bytes,
            } => {
                self.queued_bytes_global = self.queued_bytes_global.saturating_sub(*bytes);
                Self::decrement_bytes_map(
                    &mut self.queued_bytes_per_session,
                    (*conn, *session_id),
                    *bytes,
                );
                if let Some(stream_id) = stream {
                    Self::decrement_bytes_map(
                        &mut self.queued_bytes_per_stream,
                        (*conn, *stream_id),
                        *bytes,
                    );
                }
            }
        }
    }

    pub(super) fn decrement_map(map: &mut HashMap<(u32, u64), usize>, key: (u32, u64)) {
        if let Some(value) = map.get_mut(&key) {
            if *value <= 1 {
                map.remove(&key);
            } else {
                *value -= 1;
            }
        }
    }

    pub(super) fn decrement_bytes_map<K: Eq + std::hash::Hash + Copy>(
        map: &mut HashMap<K, usize>,
        key: K,
        bytes: usize,
    ) {
        if let Some(value) = map.get_mut(&key) {
            if *value <= bytes {
                map.remove(&key);
            } else {
                *value -= bytes;
            }
        }
    }
}

impl Reservation {
    pub(super) fn new(inner: Rc<RefCell<GovernorInner>>, kind: ReservationKind) -> Self {
        Self {
            inner: Some(inner),
            kind: Some(kind),
        }
    }

    #[cfg(test)]
    pub(super) fn clear_kind_for_test(&mut self) {
        self.kind = None;
    }

    #[cfg(test)]
    pub(super) fn clear_inner_for_test(&mut self) {
        self.inner = None;
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let Some(inner) = self.inner.take() else {
            return;
        };
        let Some(kind) = self.kind.take() else {
            return;
        };
        GovernorInner::release_kind(&mut inner.borrow_mut(), &kind);
    }
}
