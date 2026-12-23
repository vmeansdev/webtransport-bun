//! A client's waiting datagram sends, from the call to their outcome.

use super::{ClientDatagramSendState, ClientLinePlace, ClientSendLine, ClientSession};
use crate::datagram_batch::{BatchOutcome, PreparedBatch, batch_charge, prepare_batch};
use crate::error::{WtError, WtResult};
use crate::session::SendRefusal;
use tokio::time::{Duration, Instant};

/// One datagram: settled at the call, or waiting in the session's send line
/// since then.
pub enum ClientDatagramSend {
    Settled(std::result::Result<(), SendRefusal>),
    Parked(Box<ParkedClientSend>),
}

pub struct ParkedClientSend {
    state: ClientDatagramSendState,
    place: ClientLinePlace,
    bytes: Vec<u8>,
    deadline: Instant,
}

/// A batch in the send line, already copied out of the caller's memory.
pub struct ClientDatagramBatch {
    state: ClientDatagramSendState,
    place: ClientLinePlace,
    prepared: PreparedBatch,
    deadline: Instant,
}

fn deadline_in(state: &ClientDatagramSendState, elapsed_ms: u64) -> Instant {
    Instant::now() + Duration::from_millis(state.backpressure_timeout_ms.saturating_sub(elapsed_ms))
}

impl ClientSession {
    /// Sends now if it can. Otherwise the datagram takes its place in line
    /// here, so waiting sends keep the order they were made in; its bytes are
    /// charged before they are copied, and refused over the session's budget.
    pub fn begin_datagram_send(&self, bytes: &[u8]) -> ClientDatagramSend {
        let Some(state) = self.datagram_send_state() else {
            return ClientDatagramSend::Settled(Err(SendRefusal::SessionClosed));
        };
        match state.try_send_one(bytes) {
            Err(SendRefusal::WouldBlock) => {}
            settled => return ClientDatagramSend::Settled(settled),
        }
        let budget = state.datagram_budget_bytes;
        let Some(place) =
            ClientSendLine::join_charged(&state.line, bytes.len() as u64, budget, false)
        else {
            return ClientDatagramSend::Settled(Err(SendRefusal::QueueFull));
        };
        ClientDatagramSend::Parked(Box::new(ParkedClientSend {
            deadline: deadline_in(&state, 0),
            bytes: bytes.to_vec(),
            state,
            place,
        }))
    }

    /// Puts a batch in line, charged with what it will copy before it copies.
    /// `elapsed_ms` of its patience is already spent.
    pub fn begin_datagram_batch<T: AsRef<[u8]>>(
        &self,
        items: &[T],
        elapsed_ms: u64,
    ) -> std::result::Result<ClientDatagramBatch, SendRefusal> {
        let state = self
            .datagram_send_state()
            .ok_or(SendRefusal::SessionClosed)?;
        let charge = batch_charge(items.iter().map(|item| item.as_ref().len()));
        let place =
            ClientSendLine::join_charged(&state.line, charge, state.datagram_budget_bytes, true)
                .ok_or(SendRefusal::QueueFull)?;
        Ok(ClientDatagramBatch {
            deadline: deadline_in(&state, elapsed_ms),
            prepared: prepare_batch(items),
            state,
            place,
        })
    }
}

impl ClientDatagramSend {
    pub async fn finish(self) -> WtResult<()> {
        match self {
            Self::Settled(Ok(())) => Ok(()),
            Self::Settled(Err(refusal)) => Err(WtError::exact(refusal.code())),
            Self::Parked(parked) => {
                let ParkedClientSend {
                    state,
                    place,
                    bytes,
                    deadline,
                } = *parked;
                state.send_one(bytes, deadline, Some(&place)).await
            }
        }
    }
}

impl ClientDatagramBatch {
    pub async fn finish(self) -> BatchOutcome {
        let Self {
            state,
            place,
            prepared,
            deadline,
        } = self;
        let (state, place) = (&state, Some(&place));
        crate::datagram_batch::send_prepared(prepared, |bytes| async move {
            state
                .send_one(bytes, deadline, place)
                .await
                .map_err(|err| err.to_string())
        })
        .await
    }
}
