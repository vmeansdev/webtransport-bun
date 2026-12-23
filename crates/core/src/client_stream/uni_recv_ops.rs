//! UniRecvStream sink lifecycle and stop_sending operations.

use super::*;
use crate::error::{WtResult, from_reason as wt_from_reason};
use crate::stream_sink::{ResolvedSinkOptions, SinkOpened, SinkOptions};
use std::sync::Arc;
use std::sync::atomic::Ordering;

impl UniRecvCore {
    /// Open a native read sink on this stream; see the bidi stream's twin.
    pub fn open_sink<F: FnOnce() + Send + 'static>(
        &self,
        options: &SinkOptions,
        lend: impl FnOnce(&ResolvedSinkOptions, &Arc<Producer>) -> Result<SinkLease<F>, String>,
    ) -> Result<SinkOpened, String> {
        open_sink(
            SinkOpenCtx {
                ownership: &self.read_ownership,
                deferred_recv: &self.deferred_recv,
                deferred_terminal: &self.deferred_terminal,
                direct_bytes_consumed: &self.direct_bytes_consumed,
                sink: &self.sink,
                runtime: self.bridge_runtime.clone(),
            },
            options,
            lend,
        )
    }

    pub fn sink_close_begin_inner(&self) -> bool {
        match sink_of(&self.sink) {
            Some(sink) => {
                sink.stop.fire();
                true
            }
            None => false,
        }
    }

    pub async fn sink_wait_exit_inner(&self, timeout_ms: f64) -> bool {
        match sink_of(&self.sink) {
            Some(sink) => wait_sink_exit(sink, timeout_ms).await,
            None => true,
        }
    }

    /// STOP_SENDING with `code`; nothing once the session is over.
    pub fn stop_sending(&self, code: u32) -> WtResult<()> {
        if self.session_over.is_over(None) {
            return Ok(());
        }
        // Before the abort: a direct read in flight stops its stream with it.
        self.read_stop_code.store(code, Ordering::Release);
        self.read_ownership.mark_consumed();
        fire_sink_stop(&self.sink);
        self.read_aborted.store(true, Ordering::Release);
        self.read_abort.notify_waiters();
        self.read_hold.release();
        if let Ok(mut guard) = self.stop_tx.lock()
            && let Some(tx) = guard.take()
            && tx.send(code).is_err()
        {
            return Err(wt_from_reason("E_SESSION_CLOSED"));
        }
        if let Ok(mut deferred) = self.deferred_recv.lock()
            && let Some((recv_stream, _guard)) = deferred.take()
        {
            recv_stream.stop(code);
        }
        Ok(())
    }
}
