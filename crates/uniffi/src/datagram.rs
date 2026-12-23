//! Datagrams of a session.

use crate::error::{Result, WebTransportError};
use crate::operation::{Gift, Operation};
use crate::session::Session;
use std::sync::Arc;
use webtransport_core::session::SendRefusal;
use webtransport_core::session_handle::ReceivedDatagram;

/// The most datagrams one read takes.
const MOST: u32 = 256;

pub(crate) struct Datagrams(Vec<ReceivedDatagram>);

impl Datagrams {
    pub(crate) fn into_vecs(self) -> Vec<Vec<u8>> {
        self.0.iter().map(|one| one.as_ref().to_vec()).collect()
    }
}

#[uniffi::export]
impl Session {
    /// Sends a datagram, or throws `WouldBlock` if it has to wait.
    pub fn try_send_datagram(&self, data: &[u8]) -> Result<()> {
        self.core
            .try_send_datagram(data)
            .map_err(|refusal| match refusal {
                SendRefusal::WouldBlock => WebTransportError::WouldBlock,
                other => WebTransportError::wire(other.code()),
            })
    }

    /// Sends a datagram, waiting for room until the backpressure timeout.
    pub fn send_datagram(&self, data: &[u8]) -> Arc<Operation> {
        let sending = {
            let _entered = self.runtime().enter();
            self.core.send_datagram(data)
        };
        Operation::new(self.runtime(), async move {
            Ok(sending.await.map(|()| Gift::Nothing)?)
        })
    }

    /// Waits for a datagram and takes it with what else is there, up to `max`
    /// and 256. The end once the session is over.
    pub fn read_datagrams(&self, max: u32) -> Result<Arc<Operation>> {
        if max == 0 {
            return Err(WebTransportError::invalid("max is 0"));
        }
        let reading = self.core.read_datagrams(max.min(MOST));
        let returned = Arc::clone(&self.datagrams);
        let back = Arc::clone(&returned);
        Ok(Operation::returning(
            self.runtime(),
            async move {
                let some = returned.or(async { reading.await.map(Datagrams) }).await;
                Ok(Gift::Datagrams(some))
            },
            move |gift| {
                if let Gift::Datagrams(Some(some)) = gift {
                    back.give(some);
                }
            },
        ))
    }
}
