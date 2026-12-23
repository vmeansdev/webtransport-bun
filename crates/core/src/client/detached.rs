//! A client session with nothing behind it, for tests of what holds one.

use super::{ClientMetrics, ClientSession};
use crate::engine::EngineRef;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::{Mutex, mpsc, watch};

/// What the task of a [`ClientSession::detached`] session would hold.
pub struct DetachedPeer {
    pub closes: watch::Receiver<(u32, String)>,
    closed: Arc<AtomicBool>,
}

impl DetachedPeer {
    /// Whether the session was closed from its handle.
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Marks the session ended, as its task does.
    pub fn end(&self) {
        self.closed.store(true, Ordering::Release);
    }
}

impl ClientSession {
    /// A session whose peer never answers.
    pub fn detached(engine: &EngineRef, id: &str) -> (Self, DetachedPeer) {
        let (close_tx, closes) = watch::channel((0, String::new()));
        let closed = Arc::new(AtomicBool::new(false));
        let session = Self {
            engine: Arc::clone(engine),
            id: id.to_string(),
            peer_ip: "127.0.0.1".to_string(),
            peer_port: 4433,
            dgram_send_tx: mpsc::channel(1).0,
            dgram_recv_rx: Arc::new(Mutex::new(mpsc::channel(1).1)),
            datagram_budget_bytes: 1024,
            backpressure_timeout_ms: 50,
            max_datagram_size: 1200,
            stream_open_bi_tx: mpsc::channel(1).0,
            stream_open_uni_tx: mpsc::channel(1).0,
            stream_accept_bi_tx: mpsc::channel(1).0,
            stream_accept_uni_tx: mpsc::channel(1).0,
            close_tx: Arc::new(close_tx),
            client_metrics: Arc::new(ClientMetrics::default()),
            closed: Arc::clone(&closed),
            datagram_lifecycle_notify: Arc::default(),
            transport: Arc::default(),
            send_line: Arc::default(),
            zero_rtt: None,
        };
        (session, DetachedPeer { closes, closed })
    }
}
