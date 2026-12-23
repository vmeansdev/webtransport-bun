//! Asking a client session's task to close it.

use tokio::sync::watch;

type Asked = Option<(u32, String)>;

/// Asks for a close. The first request is the one that counts: its code and
/// reason are what the peer is told, so they are what this side reports.
pub struct CloseSignal(watch::Sender<Asked>);

/// The session task's end of it.
pub struct CloseRequest(watch::Receiver<Asked>);

impl CloseSignal {
    pub(super) fn channel() -> (Self, CloseRequest) {
        let (ask, asked) = watch::channel(None);
        (Self(ask), CloseRequest(asked))
    }

    /// Whether the session's task is gone, so that nobody will hear it.
    pub(super) fn is_unheard(&self) -> bool {
        self.0.is_closed()
    }

    /// Whether this was the first request.
    pub fn ask(&self, code: u32, reason: &str) -> bool {
        self.0.send_if_modified(|asked| {
            let first = asked.is_none();
            if first {
                *asked = Some((code, reason.to_owned()));
            }
            first
        })
    }
}

impl CloseRequest {
    /// Resolves once a close is asked for, or nobody is left to ask, which
    /// closes with code 0.
    pub(super) async fn asked(&mut self) -> (u32, String) {
        let asked = self.0.wait_for(Option::is_some).await;
        asked
            .ok()
            .and_then(|asked| asked.clone())
            .unwrap_or_default()
    }

    /// What was asked for, if anything was.
    pub fn now(&self) -> Asked {
        self.0.borrow().clone()
    }
}
