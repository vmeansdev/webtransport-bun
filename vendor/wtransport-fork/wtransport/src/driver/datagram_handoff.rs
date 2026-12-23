//! Single-slot handoff. A waiting reader can take an already-buffered QUIC
//! datagram without waking and parking the pump for each packet of a burst.
//! The pump remains the only task that can wait for transport readiness.
use super::{Datagram, DriverError};
use bytes::Bytes;
use std::future::Future;
use std::sync::Weak;
use std::task::{Context, Poll, Waker};
use tokio::sync::{mpsc, Mutex, MutexGuard};

#[derive(Debug, Default)]
pub(super) struct Handoff(Mutex<State>);

#[derive(Debug, Default)]
pub(super) struct State {
    // Only a live pump which has already published can enable direct reads.
    pub(super) owner: Weak<()>,
    error: Option<DriverError>,
}

impl Handoff {
    pub(super) async fn acquire(&self) -> Result<MutexGuard<'_, State>, DriverError> {
        let mut state = self.0.lock().await;
        // Only a successful publication enables the next direct read.
        // On cancellation or decoding failure the guard can drop before the
        // pump has returned its error to the driver.
        state.owner = Weak::new();
        if let Some(error) = state.error.take() {
            return Err(error);
        }
        Ok(state)
    }

    pub(super) fn try_read<E>(
        &self,
        rx: &mpsc::Receiver<Datagram>,
        read: impl Future<Output = Result<Bytes, E>>,
    ) -> Option<Datagram> {
        let mut state = self.0.try_lock().ok()?;
        if state.owner.strong_count() == 0
            || state.error.is_some()
            || !rx.is_empty()
            || rx.is_closed()
        {
            return None;
        }
        // Quinn checks its queue before waiting. Cancel a pending read
        // immediately, leaving readiness and error handling to the pump.
        let mut read = std::pin::pin!(read);
        let Poll::Ready(Ok(bytes)) = read.as_mut().poll(&mut Context::from_waker(Waker::noop()))
        else {
            return None;
        };
        match Datagram::read(bytes) {
            Ok(packet) => Some(packet),
            Err(code) => {
                // The channel is empty and the pump is either runnable or
                // waiting for this lock. It must observe the error before
                // reading again, then take its usual join/rebuild path.
                state.error = Some(DriverError::Proto(code));
                state.owner = Weak::new();
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        future::{poll_fn, ready},
        sync::Arc,
        time::Duration,
    };
    use tokio::time::timeout;

    fn packet(id: u8) -> impl Future<Output = Result<Bytes, ()>> {
        ready(Ok(Bytes::from(vec![0, id])))
    }

    #[tokio::test]
    async fn interrupted_pump_cannot_be_bypassed_before_join() {
        let gate = Handoff::default();
        let owner = Arc::new(());
        let (_tx, rx) = mpsc::channel(1);
        gate.acquire().await.unwrap().owner = Arc::downgrade(&owner);
        assert!(gate.try_read(&rx, packet(0)).is_some());
        // Pump obtained the gate but returned before publication.
        drop(gate.acquire().await.unwrap());
        assert!(gate.try_read(&rx, packet(1)).is_none());
        gate.acquire().await.unwrap().owner = Arc::downgrade(&owner);
        assert!(gate.try_read(&rx, packet(2)).is_some());
    }

    #[tokio::test]
    async fn only_an_empty_open_slot_with_a_live_pump_can_bypass_the_hop() {
        let gate = Handoff::default();
        let (tx, mut rx) = mpsc::channel(1);
        let owner = Arc::new(());
        // Before the first publication, including the inline driver.
        assert!(gate.try_read(&rx, packet(0)).is_none());
        let mut locked = gate.acquire().await.unwrap();
        locked.owner = Arc::downgrade(&owner);
        assert!(gate.try_read(&rx, packet(1)).is_none());
        tx.try_send(Datagram::read(Bytes::from_static(&[0, 2])).unwrap())
            .unwrap();
        drop(locked);
        assert!(gate.try_read(&rx, packet(3)).is_none());
        assert_eq!(rx.try_recv().unwrap().payload()[..], [2]);
        // Reservation without read ownership must not reorder packets.
        let slot = tx.try_reserve().unwrap();
        assert_eq!(gate.try_read(&rx, packet(4)).unwrap().payload()[..], [4]);
        let _read = gate.acquire().await.unwrap();
        slot.send(Datagram::read(Bytes::from_static(&[0, 5])).unwrap());
        drop(_read);
        assert_eq!(rx.try_recv().unwrap().payload()[..], [5]);
        // The last acquire cleared the owner. Restore it and prove that only
        // closing the empty channel prevents the next bypass.
        gate.acquire().await.unwrap().owner = Arc::downgrade(&owner);
        assert_eq!(gate.try_read(&rx, packet(6)).unwrap().payload()[..], [6]);
        rx.close();
        assert!(
            gate.try_read(&rx, packet(6)).is_none(),
            "closed channel must block bypass"
        );
        let (_tx, other) = mpsc::channel(1);
        assert_eq!(gate.try_read(&other, packet(7)).unwrap().payload()[..], [7]);
        drop(owner);
        assert!(
            gate.try_read(&other, packet(7)).is_none(),
            "expired pump must block bypass"
        );
    }

    #[tokio::test]
    async fn pending_poll_and_cancelled_receive_leave_the_pump_free_to_publish() {
        let gate = Handoff::default();
        let owner = Arc::new(());
        gate.acquire().await.unwrap().owner = Arc::downgrade(&owner);
        let (tx, mut rx) = mpsc::channel(1);
        let mut polls = 0;
        let pending_read = poll_fn(|_| {
            polls += 1;
            Poll::<Result<Bytes, ()>>::Pending
        });
        assert!(gate.try_read(&rx, pending_read).is_none());
        assert_eq!(polls, 1, "one direct readiness check");
        {
            let mut receive = Box::pin(rx.recv());
            assert!(receive
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending());
            assert!(timeout(Duration::from_millis(5), receive).await.is_err());
        }
        let _read = timeout(Duration::from_secs(1), gate.acquire())
            .await
            .unwrap()
            .unwrap();
        tx.try_send(Datagram::read(Bytes::from_static(&[0, 9])).unwrap())
            .unwrap();
        assert_eq!(rx.try_recv().unwrap().payload()[..], [9]);
    }

    #[tokio::test]
    async fn malformed_packet_stops_reads_and_delivers_one_error_to_reserved_pump() {
        let gate = Handoff::default();
        let owner = Arc::new(());
        gate.acquire().await.unwrap().owner = Arc::downgrade(&owner);
        let (tx, rx) = mpsc::channel(1);
        let slot = tx.try_reserve().unwrap();
        assert!(gate
            .try_read(&rx, ready(Ok::<_, ()>(Bytes::new())))
            .is_none());
        assert!(gate.try_read(&rx, packet(1)).is_none());
        // A pending error must block even if an owner is still live.
        gate.0.try_lock().unwrap().owner = Arc::downgrade(&owner);
        assert!(
            gate.try_read(&rx, packet(1)).is_none(),
            "pending error must block bypass"
        );
        assert!(
            matches!(
                timeout(Duration::from_secs(1), gate.acquire())
                    .await
                    .unwrap(),
                Err(DriverError::Proto(
                    wtransport_proto::error::ErrorCode::Datagram
                ))
            ),
            "malformed datagram error code"
        );
        drop(slot);
        assert!(gate.try_read(&rx, packet(2)).is_none());
        let replacement = Arc::new(());
        gate.acquire().await.unwrap().owner = Arc::downgrade(&replacement);
        assert_eq!(gate.try_read(&rx, packet(3)).unwrap().payload()[..], [3]);
    }
}
