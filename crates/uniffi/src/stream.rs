//! A stream in one or both directions.

use crate::engine::OpsRuntime;
use crate::error::{Result, WebTransportError};
use crate::operation::{Gift, Operation};
use crate::returned::Returned;
use crate::session::Session;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::runtime::Handle;
use webtransport_core::client_stream::StreamChunk;
use webtransport_core::error::WtResult;
use webtransport_core::session_handle::Stream as Core;

/// Stops receiving when nothing refers to it any more, and resets what it was
/// sending unless it was finished.
#[derive(uniffi::Object)]
pub struct Stream {
    core: Core,
    ops: Arc<OpsRuntime>,
    /// One write or finish, and one read, at a time.
    sending: Arc<AtomicBool>,
    reading: Arc<AtomicBool>,
    returned: Arc<Returned<Vec<u8>>>,
}

/// Holds one direction of a stream until its operation is over.
struct Turn(Arc<AtomicBool>);

impl Turn {
    fn take(busy: &Arc<AtomicBool>) -> Result<Self> {
        if busy.swap(true, Ordering::Acquire) {
            return Err(WebTransportError::Busy);
        }
        Ok(Self(Arc::clone(busy)))
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl Stream {
    fn new(core: Core, ops: Arc<OpsRuntime>) -> Arc<Self> {
        Arc::new(Self {
            core,
            ops,
            sending: Arc::default(),
            reading: Arc::default(),
            returned: Arc::default(),
        })
    }

    fn runtime(&self) -> &Handle {
        self.ops.handle()
    }
}

#[uniffi::export]
impl Stream {
    pub fn can_send(&self) -> bool {
        self.core.can_send()
    }

    pub fn can_receive(&self) -> bool {
        self.core.can_receive()
    }

    /// Writes bytes; done once they are queued. A write that is cancelled
    /// halfway resets the stream.
    pub fn write(&self, data: Vec<u8>) -> Result<Arc<Operation>> {
        let turn = Turn::take(&self.sending)?;
        let writing = self.core.write(data)?;
        Ok(Operation::new(self.runtime(), async move {
            let _turn = turn;
            Ok(writing.await.map(|()| Gift::Nothing)?)
        }))
    }

    /// Ends the sending side; done once the peer has all of it. The end is
    /// sent even if this is cancelled.
    pub fn finish(&self) -> Result<Arc<Operation>> {
        let turn = Turn::take(&self.sending)?;
        let finishing = self.core.finish()?;
        Ok(Operation::new(self.runtime(), async move {
            let _turn = turn;
            Ok(finishing.await.map(|()| Gift::Nothing)?)
        }))
    }

    /// Drops what is not sent yet and tells the peer `code`.
    pub fn reset(&self, code: u32) -> Result<()> {
        let _entered = self.runtime().enter();
        Ok(self.core.reset(code)?)
    }

    /// Waits for data and takes what is there, up to `max` bytes. The end
    /// after the peer's.
    pub fn read(&self, max: u32) -> Result<Arc<Operation>> {
        if max == 0 {
            return Err(WebTransportError::invalid("max is 0"));
        }
        let turn = Turn::take(&self.reading)?;
        let reading = self.core.read(max)?;
        let (returned, back) = (Arc::clone(&self.returned), Arc::clone(&self.returned));
        // Kept until the result is taken: what is given back goes in front of
        // what the next read gets.
        let turn = Arc::new(turn);
        let until_taken = Arc::clone(&turn);
        let work = async move {
            let _turn = turn;
            if let Some(mut bytes) = returned.take() {
                if bytes.len() > max as usize {
                    returned.give(bytes.split_off(max as usize));
                }
                return Ok(Gift::Bytes(Some(bytes)));
            }
            let some = reading.await?;
            Ok(Gift::Bytes(some.map(|chunks| {
                let chunks = chunks.chunks().iter().map(StreamChunk::as_bytes);
                chunks.collect::<Vec<_>>().concat()
            })))
        };
        Ok(Operation::returning(self.runtime(), work, move |gift| {
            if let Gift::Bytes(Some(bytes)) = gift {
                back.give(bytes);
            }
            drop(until_taken);
        }))
    }

    /// Receives no more and asks the peer, with `code`, to stop sending.
    pub fn stop_sending(&self, code: u32) -> Result<()> {
        let _entered = self.runtime().enter();
        Ok(self.core.stop_sending(code)?)
    }
}

fn opened<F>(session: &Session, opening: F) -> Arc<Operation>
where
    F: Future<Output = WtResult<Core>> + Send + 'static,
{
    let ops = Arc::clone(session.ops());
    Operation::new(session.runtime(), async move {
        let stream = opening.await?;
        Ok(Gift::Stream(Some(Stream::new(stream, ops))))
    })
}

fn accepted<F>(
    session: &Session,
    returned: &Arc<Returned<Arc<Stream>>>,
    accepting: F,
) -> Arc<Operation>
where
    F: Future<Output = WtResult<Option<Core>>> + Send + 'static,
{
    let ops = Arc::clone(session.ops());
    let (returned, back) = (Arc::clone(returned), Arc::clone(returned));
    let work = async move {
        let mut failed = None;
        let next = async {
            match accepting.await {
                Ok(stream) => stream.map(|stream| Stream::new(stream, ops)),
                Err(error) => {
                    failed = Some(error);
                    None
                }
            }
        };
        let stream = returned.or(next).await;
        match failed {
            Some(error) => Err(error.into()),
            None => Ok(Gift::Stream(stream)),
        }
    };
    Operation::returning(session.runtime(), work, move |gift| {
        if let Gift::Stream(Some(stream)) = gift {
            back.give(stream);
        }
    })
}

#[uniffi::export]
impl Session {
    /// Opens a stream in both directions, waiting up to `timeout_ms` for a
    /// free slot or the peer's credit.
    pub fn open_bidi(&self, timeout_ms: u32) -> Arc<Operation> {
        opened(self, self.core.open_bidi(timeout_ms))
    }

    /// Opens a stream that only sends.
    pub fn open_uni(&self, timeout_ms: u32) -> Arc<Operation> {
        opened(self, self.core.open_uni(timeout_ms))
    }

    /// Waits for the peer to open a stream in both directions. The end once
    /// the session is over.
    pub fn accept_bidi(&self) -> Arc<Operation> {
        accepted(self, &self.bidi, self.core.accept_bidi())
    }

    /// Waits for the peer to open a stream that only it sends on.
    pub fn accept_uni(&self) -> Arc<Operation> {
        accepted(self, &self.uni, self.core.accept_uni())
    }
}
