//! Sink stream source abstraction, task config, and stop handle.

use super::*;

/// What the sink reads from. The enum (rather than a trait) keeps the task a
/// plain async fn: the QUIC arm is a thin adapter over quinn's `read_chunk`,
/// and the test arm drives the identical task logic without a transport.
pub enum SinkSource {
    Quic(wtransport::RecvStream),
    #[cfg(test)]
    Test(tokio::sync::mpsc::Receiver<std::result::Result<bytes::Bytes, SinkWireError>>),
}

/// A wire-terminal event: which terminal record it becomes and what rides
/// along (RESET carries the peer's app error code in `aux`; ERROR carries the
/// code string as payload).
#[derive(Debug, Clone)]
pub struct SinkWireError {
    pub kind: RecordType,
    pub code: &'static str,
    pub aux: u32,
}

impl SinkSource {
    pub(super) async fn read(
        &mut self,
        max: usize,
    ) -> std::result::Result<Option<bytes::Bytes>, SinkWireError> {
        match self {
            Self::Quic(recv) => match recv.quic_stream_mut().read_chunk(max, true).await {
                Ok(Some(chunk)) => Ok(Some(chunk.bytes)),
                Ok(None) => Ok(None),
                Err(wtransport::quinn::ReadError::Reset(code)) => Err(SinkWireError {
                    kind: RecordType::Reset,
                    code: "E_STREAM_RESET",
                    aux: crate::stream_fault::peer_app_code(code.into_inner()),
                }),
                Err(_) => Err(SinkWireError {
                    kind: RecordType::Error,
                    code: "E_SESSION_CLOSED",
                    aux: 0,
                }),
            },
            #[cfg(test)]
            Self::Test(rx) => match rx.recv().await {
                Some(Ok(bytes)) => Ok(Some(bytes)),
                Some(Err(err)) => Err(err),
                None => Ok(None),
            },
        }
    }

    /// Consumes the source: wtransport's `stop` takes the stream by value.
    pub(super) fn stop(self, code: u32) {
        match self {
            Self::Quic(recv) => recv.stop(code),
            #[cfg(test)]
            Self::Test(_) => {}
        }
    }
}

pub struct SinkTaskConfig {
    pub clock: SinkClock,
    /// Constructed (and therefore validated) at open time.
    pub framing: Option<Deframer>,
    /// Block-mode stall deadline: ring full AND no consumer heartbeat for
    /// this long ends the sink (the abandoned-reader lesson — a dead worker
    /// must not wedge the sender forever).
    pub backpressure_timeout: std::time::Duration,
    /// Drop-newest liveness deadline; None (product default) never kills a
    /// merely idle consumer.
    pub idle_timeout: Option<std::time::Duration>,
    /// `streamByteOffset` base: bytes earlier direct reads already consumed.
    pub base_offset: u64,
}

/// Shared stop signal: flag + notify, so a stop that fires before the task
/// parks is never lost.
pub struct SinkStop {
    pub flag: std::sync::atomic::AtomicBool,
    pub notify: tokio::sync::Notify,
}

impl SinkStop {
    pub fn new() -> Self {
        Self {
            flag: std::sync::atomic::AtomicBool::new(false),
            notify: tokio::sync::Notify::new(),
        }
    }
    pub fn fire(&self) {
        self.flag.store(true, std::sync::atomic::Ordering::Release);
        self.notify.notify_waiters();
    }
    pub fn fired(&self) -> bool {
        self.flag.load(std::sync::atomic::Ordering::Acquire)
    }
}

impl Default for SinkStop {
    fn default() -> Self {
        Self::new()
    }
}
