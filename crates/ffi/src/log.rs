//! What the library reports: one bounded line of events per engine, read like
//! everything else instead of called back.

use crate::buffer::{Held, wt_buf};
use crate::engine::{EngineObject, wt_engine};
use crate::handles;
use crate::queue::{Gift, Outcome, submit, wt_cq, wt_op};
use crate::raw::{Out, export};
use std::sync::Arc;
use tokio::sync::{Mutex, mpsc};
use webtransport_core::LogEvent;

pub const WT_LOG_ERROR: u64 = 0;
pub const WT_LOG_WARN: u64 = 1;
pub const WT_LOG_INFO: u64 = 2;
pub const WT_LOG_DEBUG: u64 = 3;

/// Events kept for a reader; later ones are dropped while it is full.
const CAPACITY: usize = 1024;

pub(crate) struct LogLine {
    pub(crate) sender: mpsc::Sender<LogEvent>,
    receiver: Arc<Mutex<mpsc::Receiver<LogEvent>>>,
}

impl LogLine {
    pub(crate) fn new() -> Self {
        let (sender, receiver) = mpsc::channel(CAPACITY);
        Self {
            sender,
            receiver: Arc::new(Mutex::new(receiver)),
        }
    }
}

fn outcome(event: LogEvent) -> Outcome {
    let level = match event.level.as_str() {
        "error" => WT_LOG_ERROR,
        "warn" => WT_LOG_WARN,
        "info" => WT_LOG_INFO,
        _ => WT_LOG_DEBUG,
    };
    let peer = match (event.peer_ip, event.peer_port) {
        (Some(ip), Some(port)) if ip.contains(':') => format!("[{ip}]:{port}"),
        (Some(ip), Some(port)) => format!("{ip}:{port}"),
        (ip, _) => ip.unwrap_or_default(),
    };
    let texts = vec![event.msg, event.session_id.unwrap_or_default(), peer];
    Outcome {
        count: level,
        ..Gift::Buffer(Box::new(wt_buf::new(Held::Texts(texts)))).into()
    }
}

export! {
    /// Waits for one event of a server or client that was started with `log`.
    /// It gives a buffer of three items, the message, the session id and the
    /// peer's address, the last two empty if unknown, and in `count` a
    /// `WT_LOG_` level. Events nobody reads are dropped past the first 1024.
    fn wt_engine_read_log(engine: wt_engine, queue: wt_cq, user_data: u64, op: Out<'_, wt_op>) {
        let engine = handles::get::<EngineObject>(engine)?;
        let receiver = Arc::clone(&engine.log.receiver);
        submit(queue, user_data, op, |_| Ok(async move {
            let event = receiver.lock().await.recv().await;
            event.map_or_else(|| Gift::End.into(), outcome)
        }))
    }
}
