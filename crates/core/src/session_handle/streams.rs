//! Streams of a [`Session`], of any direction.

use super::reading::Reading;
use super::{Begun, Session, Side};
use crate::client_stream::{
    BidiStream, BidiStreamCore, CoalescedChunks, UniRecvCore, UniRecvStream, UniSendCore,
    UniSendStream,
};
use crate::error::{WtCode, WtError, WtResult};
use crate::session;
use crate::session_registry::OpenAttempt;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Owns one stream. Dropped, it stops receiving and, unless
/// [`finish`](Self::finish) was asked for, resets what it was sending: a FIN
/// is only ever sent on request. The futures its methods return do not keep
/// it open.
pub struct Stream {
    pub(super) ends: Ends,
    /// FIN or RESET was asked for.
    ended: AtomicBool,
    pub(super) reading: Reading,
}

pub(super) enum Ends {
    Both(BidiStream),
    Send(UniSendStream),
    Receive(UniRecvStream),
}

/// The state a write or finish runs on, which outlives the owner.
enum Sending {
    Both(Arc<BidiStreamCore>),
    Uni(Arc<UniSendCore>),
}

enum Receiving {
    Both(Arc<BidiStreamCore>),
    Uni(Arc<UniRecvCore>),
}

impl From<BidiStream> for Stream {
    fn from(stream: BidiStream) -> Self {
        Self::of(Ends::Both(stream))
    }
}

impl From<UniSendStream> for Stream {
    fn from(stream: UniSendStream) -> Self {
        Self::of(Ends::Send(stream))
    }
}

impl From<UniRecvStream> for Stream {
    fn from(stream: UniRecvStream) -> Self {
        Self::of(Ends::Receive(stream))
    }
}

pub(super) fn wrong_direction(what: &str) -> WtError {
    WtError::new(
        WtCode::EInvalidArgument,
        format!("this stream cannot {what}"),
    )
}

impl Stream {
    fn of(ends: Ends) -> Self {
        Self {
            ends,
            ended: AtomicBool::new(false),
            reading: Reading::default(),
        }
    }

    pub fn can_send(&self) -> bool {
        !matches!(self.ends, Ends::Receive(_))
    }

    pub fn can_receive(&self) -> bool {
        !matches!(self.ends, Ends::Send(_))
    }

    fn sending(&self) -> WtResult<Sending> {
        match &self.ends {
            Ends::Both(stream) => Ok(Sending::Both(stream.core())),
            Ends::Send(stream) => Ok(Sending::Uni(stream.core())),
            Ends::Receive(_) => Err(wrong_direction("send")),
        }
    }

    /// Resolves once the bytes are queued within the send budget. Dropped
    /// with a part of them queued, it resets the stream: what the peer has is
    /// then not mistaken for the whole.
    pub fn write(
        &self,
        bytes: Vec<u8>,
    ) -> WtResult<impl Future<Output = WtResult<()>> + Send + 'static + use<>> {
        let sending = self.sending()?;
        Ok(async move {
            match sending {
                Sending::Both(core) => core.write_bytes(bytes).await,
                Sending::Uni(core) => core.write_bytes(bytes).await,
            }
        })
    }

    /// Sends FIN after what is queued. The future waits for the peer to
    /// acknowledge all of it; the FIN goes out even if it is dropped.
    pub fn finish(&self) -> WtResult<impl Future<Output = WtResult<()>> + Send + 'static + use<>> {
        let sending = self.sending()?;
        self.ended.store(true, Ordering::Release);
        Ok(async move {
            match sending {
                Sending::Both(core) => core.finish_wait_inner().await,
                Sending::Uni(core) => core.finish_wait_inner().await,
            }
        })
    }

    /// RESET_STREAM: drops what is queued and tells the peer `code`.
    pub fn reset(&self, code: u32) -> WtResult<()> {
        match &self.ends {
            Ends::Both(stream) => stream.reset(code)?,
            Ends::Send(stream) => stream.reset(code),
            Ends::Receive(_) => return Err(wrong_direction("send")),
        }
        self.ended.store(true, Ordering::Release);
        Ok(())
    }

    /// Waits for data and takes up to `max_bytes` of what is there, or
    /// `None` after the peer's FIN. The chunks keep their share of the receive
    /// budget until they are dropped. Dropping the future loses nothing: the
    /// next read goes on where it was.
    pub fn read(
        &self,
        max_bytes: u32,
    ) -> WtResult<impl Future<Output = WtResult<Option<CoalescedChunks>>> + Send + 'static + use<>>
    {
        let receiving = match &self.ends {
            Ends::Both(stream) => Receiving::Both(stream.core()),
            Ends::Receive(stream) => Receiving::Uni(stream.core()),
            Ends::Send(_) => return Err(wrong_direction("receive")),
        };
        Ok(self
            .reading
            .clone()
            .resume(max_bytes as usize, move || match receiving {
                Receiving::Both(core) => {
                    Box::pin(async move { core.read_batch_owned(max_bytes).await })
                }
                Receiving::Uni(core) => {
                    Box::pin(async move { core.read_batch_owned(max_bytes).await })
                }
            }))
    }

    /// STOP_SENDING: receives no more and tells the peer `code`.
    pub fn stop_sending(&self, code: u32) -> WtResult<()> {
        match &self.ends {
            Ends::Both(stream) => stream.stop_sending(code)?,
            Ends::Receive(stream) => stream.stop_sending(code)?,
            Ends::Send(_) => return Err(wrong_direction("receive")),
        }
        self.reading.stopped();
        Ok(())
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // Neither can fail once it is over, and there is nobody to tell.
        if self.can_send() && !self.ended.load(Ordering::Acquire) {
            let _ = self.reset(0);
        }
        if self.can_receive() {
            let _ = self.stop_sending(0);
        }
    }
}

impl Session {
    /// Opens a stream, waiting up to `timeout_ms` for a stream slot or the
    /// peer's credit.
    pub fn open_bidi(
        &self,
        timeout_ms: u32,
    ) -> impl Future<Output = WtResult<Stream>> + Send + 'static + use<> {
        let first = OpenAttempt::First;
        let begun = match &self.side {
            Side::Client(own) => Begun::Client(own.open_bidi_stream_within(timeout_ms, first)),
            Side::Server(own) => Begun::Server(own.key()),
        };
        async move {
            match begun {
                Begun::Client(opened) => opened.await.map(Stream::from),
                Begun::Server((engine, id)) => {
                    session::open_bidi_stream_within(&engine.sessions, id, timeout_ms, first)
                        .await
                        .map(Stream::from)
                }
            }
        }
    }

    /// [`Self::open_bidi`] for a stream that only sends.
    pub fn open_uni(
        &self,
        timeout_ms: u32,
    ) -> impl Future<Output = WtResult<Stream>> + Send + 'static + use<> {
        let first = OpenAttempt::First;
        let begun = match &self.side {
            Side::Client(own) => Begun::Client(own.open_uni_stream_within(timeout_ms, first)),
            Side::Server(own) => Begun::Server(own.key()),
        };
        async move {
            match begun {
                Begun::Client(opened) => opened.await.map(Stream::from),
                Begun::Server((engine, id)) => {
                    session::open_uni_stream_within(&engine.sessions, id, timeout_ms, first)
                        .await
                        .map(Stream::from)
                }
            }
        }
    }

    /// Waits for the peer to open a stream; `None` once the session is over.
    pub fn accept_bidi(
        &self,
    ) -> impl Future<Output = WtResult<Option<Stream>>> + Send + 'static + use<> {
        let begun = match &self.side {
            Side::Client(own) => Begun::Client(own.accept_bidi_stream()),
            Side::Server(own) => Begun::Server(own.key()),
        };
        async move {
            let accepted = match begun {
                Begun::Client(accepted) => accepted.await,
                Begun::Server((engine, id)) => {
                    session::accept_bidi_stream_for_session(&engine.sessions, &id).await
                }
            };
            none_once_closed(accepted.map(|stream| stream.map(Stream::from)))
        }
    }

    /// [`Self::accept_bidi`] for a stream that only receives.
    pub fn accept_uni(
        &self,
    ) -> impl Future<Output = WtResult<Option<Stream>>> + Send + 'static + use<> {
        let begun = match &self.side {
            Side::Client(own) => Begun::Client(own.accept_uni_stream()),
            Side::Server(own) => Begun::Server(own.key()),
        };
        async move {
            let accepted = match begun {
                Begun::Client(accepted) => accepted.await,
                Begun::Server((engine, id)) => {
                    session::accept_uni_stream_for_session(&engine.sessions, &id).await
                }
            };
            none_once_closed(accepted.map(|stream| stream.map(Stream::from)))
        }
    }
}

/// A client refuses an accept made after the close, where a server ends it.
fn none_once_closed(accepted: WtResult<Option<Stream>>) -> WtResult<Option<Stream>> {
    match accepted {
        Err(error) if error.code == WtCode::ESessionClosed => Ok(None),
        accepted => accepted,
    }
}
