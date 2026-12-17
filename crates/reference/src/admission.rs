//! Optional admission fixture for the reference overload campaign.
use std::sync::{Arc, Mutex};
use wtransport::Connection;

#[derive(Default)]
pub struct Admission {
    cap: usize,
    active: usize,
    peak: usize,
    admitted: usize,
    refused: usize,
    released: usize,
}
pub struct Permit(Arc<Mutex<Admission>>);
impl Admission {
    pub fn new(cap: usize) -> Self {
        Self {
            cap,
            ..Self::default()
        }
    }
    pub fn acquire(state: &Arc<Mutex<Self>>) -> Option<Permit> {
        let mut a = state.lock().unwrap();
        if a.active >= a.cap {
            a.refused += 1;
            return None;
        }
        a.active += 1;
        a.admitted += 1;
        a.peak = a.peak.max(a.active);
        Some(Permit(Arc::clone(state)))
    }
    pub fn json(&self) -> String {
        format!(
            concat!(
                "{{\"cap\":{},\"sessionsActive\":{},\"sessionHighWater\":{},",
                "\"sessionReservations\":{},\"sessionCapRefusals\":{},",
                "\"limitExceededCount\":{},\"released\":{}}}"
            ),
            self.cap,
            self.active,
            self.peak,
            self.admitted,
            self.refused,
            self.refused,
            self.released
        )
    }
}
impl Drop for Permit {
    fn drop(&mut self) {
        let mut a = self.0.lock().unwrap();
        a.active -= 1;
        a.released += 1;
    }
}

pub async fn exercise(conn: Connection, _permit: Permit) {
    // Serve all three operation classes until connection ownership ends.
    let bidi = async {
        while let Ok((mut send, mut recv)) = conn.accept_bi().await {
            let mut data = Vec::new();
            let mut buf = [0; 256];
            while let Ok(Some(n)) = recv.read(&mut buf).await {
                data.extend_from_slice(&buf[..n]);
                if data.len() > 1024 {
                    return;
                }
            }
            if data.starts_with(b"probe:bidi-reset:") {
                let _ = send.reset(42);
            } else if send.write_all(&data).await.is_ok() {
                let _ = send.finish().await;
            }
        }
    };
    let uni = async {
        while let Ok(mut recv) = conn.accept_uni().await {
            let mut buf = [0; 256];
            let mut data = Vec::new();
            while let Ok(Some(n)) = recv.read(&mut buf).await {
                data.extend_from_slice(&buf[..n]);
                if data.len() > 1024 {
                    return;
                }
                if data.starts_with(b"probe:uni-stop:") {
                    recv.stop(42);
                    break;
                }
            }
            if data.starts_with(b"probe:uni-echo:") {
                if let Ok(opening) = conn.open_uni().await {
                    if let Ok(mut send) = opening.await {
                        let _ = send.write_all(&data).await;
                        let _ = send.finish().await;
                    }
                }
            }
        }
    };
    let datagrams = async {
        while let Ok(d) = conn.receive_datagram().await {
            let _ = conn.send_datagram(d.as_ref());
        }
    };
    tokio::select! { _=conn.closed()=>{}, _=async {tokio::join!(bidi,uni,datagrams);conn.closed().await;}=>{} }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn permit_ceiling_is_enforced_before_release() {
        let state = Arc::new(Mutex::new(Admission::new(1)));
        let permit = Admission::acquire(&state).unwrap();
        assert!(
            Admission::acquire(&state).is_none(),
            "admission exceeded the configured ceiling"
        );
        drop(permit);
        drop(Admission::acquire(&state).unwrap());
        let a = state.lock().unwrap();
        assert_eq!(
            (a.peak, a.refused, a.admitted, a.released, a.active),
            (1, 1, 2, 2, 0)
        );
    }
}
