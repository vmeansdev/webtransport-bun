//! One call that waits.
//!
//! An async function of UniFFI loses its result when the caller is cancelled
//! after it was ready: received bytes would be gone and a session would stay
//! open for ever. So its result waits here until it is taken, and goes back
//! to where it came from if the operation is cancelled instead.

use crate::datagram::Datagrams;
use crate::engine::LogRecord;
use crate::error::{Result, WebTransportError};
use crate::server::{Request, Server};
use crate::session::{Closed, Session};
use crate::stream::Stream;
use parking_lot::Mutex;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};
use tokio::runtime::Handle;

/// What an operation gives. `None` inside is the end: nothing more comes.
pub(crate) enum Gift {
    Nothing,
    Server(Arc<Server>),
    Session(Arc<Session>),
    Stream(Option<Arc<Stream>>),
    Bytes(Option<Vec<u8>>),
    Datagrams(Option<Datagrams>),
    Request(Option<Arc<Request>>),
    Closed(Closed),
    Log(Option<LogRecord>),
}

type Work = Pin<Box<dyn Future<Output = Result<Gift>> + Send>>;
type GiveBack = Box<dyn FnOnce(Gift) + Send>;

enum State {
    Running(Work, Waker),
    Done(Result<Gift>),
    Over,
}

struct Inner {
    state: State,
    give_back: Option<GiveBack>,
}

/// A call that was made and what it gives. It goes on while someone waits.
#[derive(uniffi::Object)]
pub struct Operation {
    inner: Mutex<Inner>,
    runtime: Handle,
}

impl Operation {
    /// Polls `work` once, so that what it does at first is done, in order,
    /// when this returns.
    pub(crate) fn new<W>(runtime: &Handle, work: W) -> Arc<Self>
    where
        W: Future<Output = Result<Gift>> + Send + 'static,
    {
        Self::begin(runtime, work, None)
    }

    /// One whose result `give_back` gets if nobody takes it.
    pub(crate) fn returning<W, G>(runtime: &Handle, work: W, give_back: G) -> Arc<Self>
    where
        W: Future<Output = Result<Gift>> + Send + 'static,
        G: FnOnce(Gift) + Send + 'static,
    {
        Self::begin(runtime, work, Some(Box::new(give_back)))
    }

    fn begin<W>(runtime: &Handle, work: W, give_back: Option<GiveBack>) -> Arc<Self>
    where
        W: Future<Output = Result<Gift>> + Send + 'static,
    {
        let own = Self {
            inner: Mutex::new(Inner {
                state: State::Running(Box::pin(work), Waker::noop().clone()),
                give_back,
            }),
            runtime: runtime.clone(),
        };
        let _ = own.poll(&mut Context::from_waker(Waker::noop()));
        Arc::new(own)
    }

    fn poll(&self, cx: &mut Context<'_>) -> Poll<()> {
        let _entered = self.runtime.enter();
        let mut inner = self.inner.lock();
        let State::Running(work, waker) = &mut inner.state else {
            return Poll::Ready(());
        };
        waker.clone_from(cx.waker());
        let Poll::Ready(result) = work.as_mut().poll(cx) else {
            return Poll::Pending;
        };
        let over = std::mem::replace(&mut inner.state, State::Done(result));
        drop(inner);
        drop(over);
        Poll::Ready(())
    }

    /// The result, once.
    fn take(&self) -> Result<Gift> {
        let mut inner = self.inner.lock();
        match std::mem::replace(&mut inner.state, State::Over) {
            State::Done(result) => {
                let give_back = inner.give_back.take();
                drop(inner);
                drop(give_back);
                result
            }
            State::Over => Err(WebTransportError::Cancelled),
            running @ State::Running(..) => {
                inner.state = running;
                Err(WebTransportError::WouldBlock)
            }
        }
    }
}

fn other<T>() -> Result<T> {
    Err(WebTransportError::invalid(
        "the operation gives something else",
    ))
}

macro_rules! takes {
    ($($(#[$doc:meta])* fn $name:ident() -> $type:ty { $kind:pat => $value:expr })*) => {
        #[uniffi::export]
        impl Operation {
            $($(#[$doc])* pub fn $name(&self) -> Result<$type> {
                match self.take()? {
                    $kind => Ok($value),
                    _ => other(),
                }
            })*
        }
    };
}

takes! {
    /// For one that gives nothing: whether it worked.
    fn finish() -> () { Gift::Nothing => () }
    fn take_server() -> Arc<Server> { Gift::Server(server) => server }
    fn take_session() -> Arc<Session> { Gift::Session(session) => session }
    fn take_stream() -> Option<Arc<Stream>> { Gift::Stream(stream) => stream }
    fn take_bytes() -> Option<Vec<u8>> { Gift::Bytes(bytes) => bytes }
    fn take_datagrams() -> Option<Vec<Vec<u8>>> {
        Gift::Datagrams(all) => all.map(Datagrams::into_vecs)
    }
    fn take_request() -> Option<Arc<Request>> { Gift::Request(request) => request }
    fn take_closed() -> Closed { Gift::Closed(closed) => closed }
    fn take_log() -> Option<LogRecord> { Gift::Log(record) => record }
}

#[uniffi::export]
impl Operation {
    /// Whether there is a result to take. Often so at once.
    pub fn is_done(&self) -> bool {
        !matches!(self.inner.lock().state, State::Running(..))
    }

    /// Waits until it is done or cancelled. For one waiter; it may be dropped
    /// and begun again.
    pub async fn wait(&self) {
        std::future::poll_fn(|cx| self.poll(cx)).await;
    }

    /// Ends the operation. Nothing that was received is lost: the next one of
    /// its kind gives it. After it was done it changes nothing but that.
    pub fn cancel(&self) {
        let _entered = self.runtime.enter();
        let mut inner = self.inner.lock();
        let state = std::mem::replace(&mut inner.state, State::Over);
        let give_back = inner.give_back.take();
        drop(inner);
        match (state, give_back) {
            (State::Done(Ok(gift)), Some(give_back)) => give_back(gift),
            (State::Running(work, waker), _) => {
                drop(work);
                waker.wake();
            }
            _ => {}
        }
    }
}

impl Drop for Operation {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[cfg(test)]
#[path = "operation_tests.rs"]
mod tests;
