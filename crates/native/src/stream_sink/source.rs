//! Sink stream source abstraction, task config, and stop handle.

use super::*;

/// What the sink reads from. The enum (rather than a trait) keeps the task a
/// plain async fn: the QUIC arm is a thin adapter over quinn's `read_chunk`,
/// and the test arm drives the identical task logic without a transport.
pub enum SinkSource {
    Quic(wtransport::RecvStream),
    #[cfg(test)]
    Test(
        tokio::sync::mpsc::Receiver<std::result::Result<bytes::Bytes, SinkWireError>>,
        Option<tokio::sync::oneshot::Sender<u32>>,
    ),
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

impl SinkWireError {
    /// A peer reset with an application code becomes a RESET record carrying
    /// it; anything else, the peer's `WT_SESSION_GONE` reset included, means
    /// the session ended under the stream.
    fn from_quic_read(err: &wtransport::quinn::ReadError) -> Self {
        match crate::stream_fault::StreamFault::from_quic_read(err) {
            crate::stream_fault::StreamFault::PeerReset(app) => Self {
                kind: RecordType::Reset,
                code: "E_STREAM_RESET",
                aux: app,
            },
            fault @ (crate::stream_fault::StreamFault::Code(_)
            | crate::stream_fault::StreamFault::PeerStopped(_)) => Self {
                kind: RecordType::Error,
                code: fault.code(),
                aux: 0,
            },
        }
    }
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
                Err(err) => Err(SinkWireError::from_quic_read(&err)),
            },
            #[cfg(test)]
            Self::Test(rx, _) => match rx.recv().await {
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
            Self::Test(_, observer) => {
                if let Some(tx) = observer {
                    let _ = tx.send(code);
                }
            }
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

#[cfg(test)]
mod tests {
    use super::*;
    use wtransport::quinn::{ReadError, VarInt};

    #[test]
    fn peer_reset_keeps_its_application_code() {
        let mapped = wtransport::proto::application_error::remap(42).into_inner();
        let err = SinkWireError::from_quic_read(&ReadError::Reset(
            VarInt::from_u64(mapped).expect("mapped code is a varint"),
        ));
        assert_eq!(err.kind, RecordType::Reset);
        assert_eq!((err.code, err.aux), ("E_STREAM_RESET", 42));
    }

    #[test]
    fn session_gone_reset_reads_as_the_session_closing() {
        let gone = VarInt::from_u32(crate::stream_fault::WT_SESSION_GONE);
        let err = SinkWireError::from_quic_read(&ReadError::Reset(gone));
        assert_eq!(err.kind, RecordType::Error);
        assert_eq!((err.code, err.aux), ("E_SESSION_CLOSED", 0));
    }

    #[test]
    fn a_closed_stream_reads_as_the_session_closing() {
        let err = SinkWireError::from_quic_read(&ReadError::ClosedStream);
        assert_eq!(err.kind, RecordType::Error);
        assert_eq!((err.code, err.aux), ("E_SESSION_CLOSED", 0));
    }
}
