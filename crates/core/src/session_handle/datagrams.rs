//! Datagrams of a [`Session`], received with their reservation.

use super::{Begun, Session, Side};
use crate::client::ClientMetrics;
use crate::datagram_batch::{BatchOutcome, batch_charge, prepare_batch};
use crate::error::WtResult;
use crate::session::{self, SendRefusal};
use crate::session_registry::DatagramSlot;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// A datagram the application holds. Its bytes count against the session's
/// receive budget until it is dropped, so a reader that hoards them loses
/// later ones instead of growing memory.
pub struct ReceivedDatagram(Held);

enum Held {
    Client {
        bytes: bytes::Bytes,
        metrics: Arc<ClientMetrics>,
    },
    Server(DatagramSlot),
}

impl AsRef<[u8]> for ReceivedDatagram {
    fn as_ref(&self) -> &[u8] {
        match &self.0 {
            Held::Client { bytes, .. } => bytes,
            Held::Server(slot) => slot.as_bytes(),
        }
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        if let Self::Client { bytes, metrics } = self {
            metrics
                .queued_bytes
                .fetch_sub(bytes.len() as u64, Ordering::Relaxed);
        }
    }
}

impl Session {
    /// Sends without waiting. `WouldBlock` is the one refusal worth a retry,
    /// through [`Self::send_datagram`].
    pub fn try_send_datagram(&self, bytes: &[u8]) -> Result<(), SendRefusal> {
        match &self.side {
            Side::Client(session) => session
                .datagram_send_state()
                .ok_or(SendRefusal::SessionClosed)?
                .try_send_one(bytes),
            Side::Server(own) => {
                session::try_send_datagram_for_session(&own.engine.sessions, &own.id, bytes)
            }
        }
    }

    /// Sends now or takes a place in the session's send line at the call, so
    /// waiting sends keep the order they were made in. Copies what must wait.
    pub fn send_datagram(
        &self,
        bytes: &[u8],
    ) -> impl Future<Output = WtResult<()>> + Send + 'static + use<> {
        let begun = match &self.side {
            Side::Client(session) => Begun::Client(session.begin_datagram_send(bytes)),
            Side::Server(own) => {
                let send = session::begin_datagram_send(&own.engine.sessions, &own.id, bytes);
                let kept = match &send {
                    session::DatagramSend::Settled(_) => Vec::new(),
                    session::DatagramSend::Parked(_) => bytes.to_vec(),
                };
                Begun::Server((send, kept))
            }
        };
        async move {
            match begun {
                Begun::Client(send) => send.finish().await,
                Begun::Server((send, bytes)) => send.finish(&bytes).await,
            }
        }
    }

    /// Sends `items` in order until one fails, with one place in line and one
    /// deadline for all of them.
    pub fn send_datagrams<T: AsRef<[u8]>>(
        &self,
        items: &[T],
    ) -> impl Future<Output = BatchOutcome> + Send + 'static + use<T> {
        let begun = match &self.side {
            Side::Client(session) => session.begin_datagram_batch(items, 0).map(Begun::Client),
            Side::Server(own) => {
                let charge = batch_charge(items.iter().map(|item| item.as_ref().len()));
                session::begin_datagram_batch(&own.engine.sessions, &own.id, charge)
                    .map(|place| Begun::Server((own.key(), place, prepare_batch(items))))
            }
        };
        async move {
            match begun {
                Ok(Begun::Client(batch)) => batch.finish().await,
                Ok(Begun::Server(((engine, id), place, prepared))) => {
                    let sessions = &engine.sessions;
                    session::send_datagram_batch_for_session(sessions, &id, prepared, 0, place)
                        .await
                }
                Err(refusal) => BatchOutcome::new(0, Some(refusal.code().to_string())),
            }
        }
    }

    /// Waits for one datagram, then takes what else is queued, up to `max`.
    /// `None` once the session is over. Safe to drop at any point.
    pub fn read_datagrams(
        &self,
        max: u32,
    ) -> impl Future<Output = Option<Vec<ReceivedDatagram>>> + Send + 'static + use<> {
        let begun = match &self.side {
            Side::Client(session) => Begun::Client(session.datagram_read_state()),
            Side::Server(own) => Begun::Server(own.key()),
        };
        async move {
            match begun {
                Begun::Client(state) => {
                    let hold = |bytes| {
                        let metrics = Arc::clone(state.metrics());
                        ReceivedDatagram(Held::Client { bytes, metrics })
                    };
                    state.read_batch_as(max, hold).await
                }
                Begun::Server((engine, id)) => {
                    let hold = |slot| ReceivedDatagram(Held::Server(slot));
                    session::read_datagrams_held(&engine.sessions, &id, max, hold).await
                }
            }
        }
    }
}
