//! Server session parking datagram send and batch send: the sends that may
//! wait for budget, in their session's send line.

use super::*;

/// Both halves of a parking send in one call, for tests that need no call order.
#[cfg(test)]
pub(crate) async fn send_datagram_for_session(id: &str, bytes: &[u8]) -> Result<()> {
    begin_datagram_send(id, bytes).finish(bytes).await
}

/// A server `sendDatagram` from the call to its outcome.
pub(crate) enum DatagramSend {
    /// Settled at the call: sent or refused.
    Settled(std::result::Result<(), SendRefusal>),
    /// Waiting for budget, in its session's send line since the call.
    Parked(Box<ParkedDatagramSend>),
}

pub(crate) struct ParkedDatagramSend {
    state: session_registry::DatagramSendState,
    place: session_registry::SendLinePlace,
    deadline: Instant,
}

/// The synchronous half of a parking send, run where the call is made. A send
/// that has budget and finds nobody waiting goes out at once; any other takes
/// its place in the session's send line here, and its payload counts against
/// the waiting-bytes cap here, so both follow the order of the calls rather
/// than the order their futures first run in.
pub(crate) fn begin_datagram_send(id: &str, bytes: &[u8]) -> DatagramSend {
    let Some(state) = session_registry::get_datagram_send_state(id) else {
        return DatagramSend::Settled(Err(SendRefusal::SessionClosed));
    };
    // Counted here rather than at the binding: this is the parking path, so
    // the counter reads as "datagrams that needed an N-API promise", which is
    // the exposure this server has to the host-loop reference class.
    state
        .metrics
        .datagram_sends_async
        .fetch_add(1, Ordering::Relaxed);
    let started = Instant::now();
    match try_send_datagram_on_state(&state, bytes) {
        Err(SendRefusal::WouldBlock) => {}
        settled => return DatagramSend::Settled(settled),
    }
    if !fits_path(&state.conn, bytes.len()) {
        return DatagramSend::Settled(Err(SendRefusal::QueueFull));
    }
    let mut place =
        session_registry::SendLinePlace::join(&state.session_metrics, &state.capacity_notify);
    if place
        .park_at_call(
            &state.metrics,
            bytes.len() as u64,
            state.limits.max_queued_bytes_per_session,
        )
        .is_err()
    {
        return DatagramSend::Settled(Err(SendRefusal::QueueFull));
    }
    let deadline = started + Duration::from_millis(state.limits.backpressure_timeout_ms);
    DatagramSend::Parked(Box::new(ParkedDatagramSend {
        state,
        place,
        deadline,
    }))
}

impl DatagramSend {
    pub(crate) async fn finish(self, bytes: &[u8]) -> Result<()> {
        match self {
            Self::Settled(Ok(())) => Ok(()),
            Self::Settled(Err(refusal)) => Err(napi::Error::from_reason(refusal.code())),
            Self::Parked(parked) => {
                let ParkedDatagramSend {
                    state,
                    place,
                    deadline,
                } = *parked;
                send_datagram_on_state(&state, bytes, deadline, Some(&place)).await
            }
        }
    }
}

/// Send up to `DATAGRAM_BATCH_MAX` datagrams across one N-API crossing.
///
/// The session's send state and the backpressure deadline are both resolved
/// once, at entry, and shared by every element: a caller who asked for one call
/// gets one call's worth of patience, where per-element deadlines would let a
/// 256-element batch park for 256 × `backpressure_timeout_ms`.
///
/// `elapsed_ms` extends that guarantee past the 256-element crossing cap. An
/// array longer than the cap becomes several of these calls, and each one would
/// otherwise start a fresh deadline — buying a 1024-element caller four
/// deadlines for the one call it made. The chunker reports how long the call has
/// already run and the deadline is what remains of the budget, so the patience
/// belongs to the call rather than to the crossing. A budget already spent still
/// sends everything that does not have to wait: `reserve_datagram_capacity`
/// tries the reservation before it ever looks at the deadline.
///
/// Reservation
/// stays strictly per element — reserving `sum(len)` against
/// `max_queued_bytes_per_session` would be the park-forever class fixed by
/// `5ad0245`, waiting on a release that can never come whenever a configured
/// budget is smaller than the batch. At N=1 this is the same state lookup, the
/// same deadline expression and the same reservation call as
/// `send_datagram_for_session`, so batch-of-1 is that function.
///
/// `place` is the batch's place in the session's send line, taken where the
/// call was made ([`begin_datagram_batch`]); its elements go out from the front
/// of the line, in order. Without one each element waits like an unordered
/// send.
pub(crate) async fn send_datagram_batch_for_session(
    id: &str,
    prepared: crate::datagram_batch::PreparedBatch,
    elapsed_ms: u64,
    place: Option<session_registry::SendLinePlace>,
) -> crate::datagram_batch::DatagramBatchResult {
    let Some(state) = session_registry::get_datagram_send_state(id) else {
        return crate::datagram_batch::DatagramBatchResult::new(
            0,
            Some("E_SESSION_CLOSED".to_string()),
        );
    };
    // Every element of a batched send rides one N-API promise, so each one is
    // exposed to the host-loop reference class the single-send path counts.
    state
        .metrics
        .datagram_sends_async
        .fetch_add(prepared.items.len() as u64, Ordering::Relaxed);
    let deadline = Instant::now()
        + Duration::from_millis(
            state
                .limits
                .backpressure_timeout_ms
                .saturating_sub(elapsed_ms),
        );
    let place = place.as_ref();
    crate::datagram_batch::send_prepared(prepared, |bytes| {
        let state = &state;
        async move {
            send_datagram_on_state(state, &bytes, deadline, place)
                .await
                .map_err(|err| err.reason)
        }
    })
    .await
}

/// A batch send's place in its session's send line, taken at the call and
/// charged with the `charge` bytes the batch will copy, before it copies them.
/// Each element gives its share back as it takes its queued-byte reservation.
/// `Ok(None)` when the session is gone (the batch then reports that itself);
/// `QueueFull` when the charge would take the session's waiting bytes past
/// `maxQueuedBytesPerSession` while any are charged.
pub(crate) fn begin_datagram_batch(
    id: &str,
    charge: u64,
) -> std::result::Result<Option<session_registry::SendLinePlace>, SendRefusal> {
    let Some(session_registry::DatagramSendState {
        session_metrics: sm,
        capacity_notify: notify,
        limits,
        ..
    }) = session_registry::get_datagram_send_state(id)
    else {
        return Ok(None);
    };
    session_registry::SendLinePlace::join_charged_batch(
        &sm,
        &notify,
        charge,
        limits.max_queued_bytes_per_session,
    )
    .map(Some)
    .map_err(|_| SendRefusal::QueueFull)
}

/// Whether the session's path can carry `len` at all. Asked only of a send
/// about to wait: the transport gives the same answer to one that goes out.
fn fits_path(conn: &wtransport::Connection, len: usize) -> bool {
    conn.max_datagram_size().is_none_or(|path| len <= path)
}

/// One datagram against an already-resolved session state and deadline.
async fn send_datagram_on_state(
    state: &session_registry::DatagramSendState,
    bytes: &[u8],
    deadline: Instant,
    place: Option<&session_registry::SendLinePlace>,
) -> Result<()> {
    let session_registry::DatagramSendState {
        conn,
        metrics,
        session_metrics: sm,
        limits,
        capacity_notify: datagram_capacity_notify,
        ..
    } = state;
    let sz = bytes.len();
    if sz > limits.max_datagram_size {
        return Err(napi::Error::from_reason("E_QUEUE_FULL"));
    }
    let sz_u64 = sz as u64;
    session_registry::reserve_datagram_capacity(state.capacity(), sz_u64, deadline, place, || {
        fits_path(conn, sz)
    })
    .await
    .map_err(|err| match err {
        session_registry::DatagramCapacityError::Closed => {
            napi::Error::from_reason("E_SESSION_CLOSED")
        }
        session_registry::DatagramCapacityError::Timeout => {
            napi::Error::from_reason("E_BACKPRESSURE_TIMEOUT")
        }
        session_registry::DatagramCapacityError::QueueFull => {
            napi::Error::from_reason("E_QUEUE_FULL")
        }
    })?;
    let start = std::time::Instant::now();
    let result = conn
        .send_datagram(bytes)
        .map_err(|error| napi::Error::from_reason(SendRefusal::from_transport(&error).code()));
    metrics.release_datagram_capacity(&sm.queued_bytes, datagram_capacity_notify, sz_u64);
    result?;
    metrics.datagram_enqueue_histogram.observe(start.elapsed());
    metrics.datagrams_out.fetch_add(1, Ordering::Relaxed);
    sm.datagrams_out.fetch_add(1, Ordering::Relaxed);
    Ok(())
}
