//! Per-session and global WebTransport stream admission.

use super::*;

impl Governor {
    /// Admit one stream of WebTransport session `session_id` on `conn`,
    /// whichever side opened it, against the session's cap for its type and
    /// `maxStreamsGlobal`.
    pub fn reserve_stream(
        &self,
        conn: u32,
        session_id: u64,
        kind: StreamKind,
    ) -> Result<Reservation, Cow<'static, str>> {
        self.reserve_stream_counting(conn, session_id, kind, true)
    }

    /// [`reserve_stream`](Self::reserve_stream) for a local open that already
    /// counted its refusal and is trying again while it waits for a slot: a
    /// refusal here is not counted a second time.
    pub fn retry_reserve_stream(
        &self,
        conn: u32,
        session_id: u64,
        kind: StreamKind,
    ) -> Result<Reservation, Cow<'static, str>> {
        self.reserve_stream_counting(conn, session_id, kind, false)
    }

    fn reserve_stream_counting(
        &self,
        conn: u32,
        session_id: u64,
        kind: StreamKind,
        count_refusal: bool,
    ) -> Result<Reservation, Cow<'static, str>> {
        let mut inner = self.inner.borrow_mut();
        if inner.streams_active_global >= inner.limits.max_streams_global {
            if count_refusal {
                inner.count_limit_exceeded();
            }
            return Err("E_LIMIT_EXCEEDED: maxStreamsGlobal reached".into());
        }
        let per_session_limit = match kind {
            StreamKind::Bidi => inner.limits.max_streams_per_session_bidi,
            StreamKind::Uni => inner.limits.max_streams_per_session_uni,
        };
        let map = match kind {
            StreamKind::Bidi => &mut inner.streams_bidi_per_session,
            StreamKind::Uni => &mut inner.streams_uni_per_session,
        };
        let per_session = map.get(&(conn, session_id)).copied().unwrap_or(0);
        if per_session >= per_session_limit {
            let name = match kind {
                StreamKind::Bidi => "maxStreamsPerSessionBidi",
                StreamKind::Uni => "maxStreamsPerSessionUni",
            };
            if count_refusal {
                inner.count_limit_exceeded();
            }
            return Err(format!("E_LIMIT_EXCEEDED: {name} reached").into());
        }
        map.insert((conn, session_id), per_session + 1);
        inner.streams_active_global += 1;
        Ok(Reservation::new(
            self.inner.clone(),
            ReservationKind::Stream {
                conn,
                session_id,
                kind,
            },
        ))
    }
}
