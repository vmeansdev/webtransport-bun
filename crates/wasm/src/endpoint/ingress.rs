//! UDP datagram ingress, connection admission, and capacity-waiter queueing.

use super::*;

impl WtEndpoint {
    pub fn release_host_token(&mut self, token: u32) -> bool {
        let Some((_conn, _stream)) = self.governor.release_host_token_with_context(token) else {
            return false;
        };
        self.resume_waiting_after_capacity_change();
        self.reap_locally_closed(self.last_now);
        true
    }

    pub(super) fn enqueue_capacity_waiter(&mut self, h: ConnectionHandle) {
        if let Some(&conn) = self.handle_to_id.get(&h) {
            self.capacity_waiters.enqueue(conn);
        }
    }

    pub(super) fn resume_waiting_after_capacity_change(&mut self) {
        if self.capacity_waiters.len() == 0 {
            return;
        }
        let now = Instant::now();
        // Only the waiters queued on entry: one the drain parks again goes to
        // the back and waits for the next capacity change, not this one.
        let rounds = self
            .capacity_waiters
            .len()
            .min(MAX_WAITERS_WOKEN_PER_CAPACITY_CHANGE);
        for _ in 0..rounds {
            let Some(conn) = self.capacity_waiters.pop_front() else {
                break;
            };
            let Some(&handle) = self.id_to_handle.get(&conn) else {
                continue;
            };
            #[cfg(test)]
            {
                self.capacity_waiter_visits += 1;
            }
            self.drain_datagrams(handle, now);
            self.read_streams(handle, now);
            if self.events.len() >= MAX_PENDING_EVENTS {
                break;
            }
        }
    }

    pub(super) fn has_event_slot_capacity(&self, slots: usize) -> bool {
        self.events.len().saturating_add(slots) <= MAX_PENDING_EVENTS
    }

    pub(super) fn required_event_slots_for_read(&self, h: ConnectionHandle, id: StreamId) -> usize {
        if self
            .sessions
            .get(&h)
            .and_then(|s| s.self_bidi.get(&id))
            .is_some()
        {
            return 1;
        }
        let Some(session) = self.sessions.get(&h) else {
            return 0;
        };
        let Some(stream) = session.in_streams.get(&id) else {
            return 0;
        };
        required_slots_for_in_stream(stream.kind, stream.is_bidi, stream.handle.is_some())
    }

    pub fn recv(&mut self, now: Instant, source: SocketAddr, data: &[u8]) {
        self.note_now(now);
        self.recv_datagram(now, source, data);
        self.reap_locally_closed(now);
    }

    pub(super) fn recv_datagram(&mut self, now: Instant, source: SocketAddr, data: &[u8]) {
        self.stateless_resp.clear();
        let buf = BytesMut::from(data);
        // Drive only the connection this packet belongs to — quinn names it —
        // rather than every connection on a multi-client endpoint.
        let mut affected: Option<ConnectionHandle> = None;
        if let Some(ev) = self
            .inner
            .handle(now, source, None, None, buf, &mut self.stateless_resp)
        {
            match ev {
                DatagramEvent::NewConnection(incoming) => {
                    let mut accept_buf = Vec::new();
                    let (id, handshake) = match self.admit_handshake() {
                        Ok(admission) => admission,
                        Err(err) => {
                            self.set_last_error(err);
                            let transmit = self.inner.refuse(incoming, &mut accept_buf);
                            self.endpoint_tx.push((accept_buf, transmit.destination));
                            return;
                        }
                    };
                    // The session slot is taken at the CONNECT, as native
                    // counts it (parse_server_connect).
                    match self.inner.accept(incoming, now, &mut accept_buf, None) {
                        Ok((handle, conn)) => {
                            self.register(handle, id);
                            self.conns.insert(handle, conn);
                            let enc_cap = usize::try_from(self.qpack_settings.max_table_capacity)
                                .unwrap_or(0);
                            let mut wt_session = Session {
                                qpack_decoder: h3::QpackDecoder::new(&self.qpack_settings),
                                qpack_encoder: h3::QpackEncoder::awaiting_peer(enc_cap),
                                ..Session::default()
                            };
                            // Bound QUIC-accept → first WT CONNECT: keep-alives
                            // defeat idle timeout, so without this deadline a
                            // CONNECT-less peer can pin handshake/session
                            // reservations until maxHandshakesInFlight exhausts.
                            wt_session.connect_deadline = Some(
                                now + std::time::Duration::from_millis(self.handshake_timeout_ms),
                            );
                            self.sessions.insert(handle, wt_session);
                            if self.is_server {
                                if let Err(err) =
                                    self.rate_limiter.attach_connection(id, source, now)
                                {
                                    let detail = err.to_string();
                                    self.set_last_error(detail.clone());
                                    self.close_conn_with_detail(
                                        id,
                                        0,
                                        b"rate limited",
                                        detail,
                                        now,
                                    );
                                    return;
                                }
                            }
                            self.handshake_reservations.insert(handle, handshake);
                            affected = Some(handle);
                        }
                        Err(err) => {
                            // Deliver the rejection (CONNECTION_CLOSE / retry) so
                            // the client fails fast instead of timing out.
                            push_transmit_if_ready(
                                &mut self.endpoint_tx,
                                accept_buf,
                                err.response.map(|t| t.destination),
                            );
                        }
                    }
                }
                DatagramEvent::ConnectionEvent(handle, ce) => {
                    if let Some(conn) = self.conns.get_mut(&handle) {
                        conn.handle_event(ce);
                        affected = Some(handle);
                    } else if let Some(conn) = self.closing.get_mut(&handle) {
                        conn.handle_event(ce);
                        self.service_closing(handle, now);
                    }
                }
                DatagramEvent::Response(t) => {
                    push_transmit_if_ready(
                        &mut self.endpoint_tx,
                        self.stateless_resp.clone(),
                        Some(t.destination),
                    );
                }
            }
        }
        // Everything quinn did not attribute to a connection (stateless
        // reset, version negotiation, refused Initial, unknown CID, dropped
        // packet) is fully handled above: any response is already queued in
        // `endpoint_tx`, and no other connection's state changed. Driving the
        // rest would make each junk datagram cost O(live connections).
        if let Some(h) = affected {
            self.drive(h, now);
        }
    }

    /// The local connect path's mirrored budgets.
    pub(super) fn admit_new_connection(
        &mut self,
    ) -> Result<(u32, Reservation, Reservation), String> {
        let (id, handshake) = self.admit_handshake()?;
        let session = self.governor.reserve_session(0)?;
        Ok((id, handshake, session))
    }

    /// `maxHandshakesInFlight`: a refusal here is a QUIC CONNECTION_REFUSED,
    /// before any TLS work, as on native. The handshake rate is checked at the
    /// CONNECT instead (see `parse_server_connect`).
    pub(super) fn admit_handshake(&mut self) -> Result<(u32, Reservation), String> {
        if self.next_id == u32::MAX {
            return Err("E_LIMIT_EXCEEDED: connection id space exhausted".into());
        }
        Ok((self.next_id, self.governor.reserve_handshake()?))
    }
}
