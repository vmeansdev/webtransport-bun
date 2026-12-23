//! Event batches as calls of a JavaScript callback.

use crate::close_info::{LogEvent, SessionEvent};
use crate::event_batcher::{Backlog, BacklogTaker, EventSink};
use crate::tsfn_slot::{Abandon, TsfnSlot};
use crate::tsfn_status::report_tsfn_status;
use napi::threadsafe_function::{
    ErrorStrategy, ThreadSafeCallContext, ThreadsafeFunction, ThreadsafeFunctionCallMode,
};
use std::future::Future;
use std::sync::Arc;

/// The callback and its backlog, shared with the cleanup hook of the
/// environment the callback belongs to.
pub(crate) struct SinkCallback<T: 'static> {
    tsfn: TsfnSlot<ThreadsafeFunction<Vec<T>, ErrorStrategy::Fatal>>,
    backlog: Arc<Backlog>,
}

impl<T: 'static> Abandon for SinkCallback<T> {
    /// Nothing is taken once the environment is gone, so a batcher waiting
    /// for room stops waiting too.
    fn abandon(&self) {
        self.tsfn.take_back();
        self.backlog.close();
    }
}

/// A JS callback that receives each batch as one array argument.
pub(crate) struct TsfnSink<T: 'static> {
    callback: Arc<SinkCallback<T>>,
}

impl<T: 'static> TsfnSink<T> {
    /// What the callback's environment takes back at its teardown.
    pub(crate) fn abandon_handle(&self) -> Arc<dyn Abandon> {
        Arc::clone(&self.callback) as Arc<dyn Abandon>
    }
}

impl<T: 'static> Drop for TsfnSink<T> {
    /// Released with the batcher, even while the cleanup hook still holds
    /// the slot: an unreleased callback keeps the host's event loop alive.
    fn drop(&mut self) {
        self.callback.tsfn.release();
    }
}

impl<T: Send + 'static> EventSink<T> for TsfnSink<T> {
    fn deliver(&mut self, batch: Vec<T>) {
        let mut status = napi::Status::Closing;
        self.callback.backlog.hand_over(|| {
            if let Some(answer) = self
                .callback
                .tsfn
                .with(|tsfn| tsfn.call(batch, ThreadsafeFunctionCallMode::NonBlocking))
            {
                status = answer;
            }
            status == napi::Status::Ok
        });
        report_tsfn_status("event batch", status);
    }

    fn room(&self, limit: usize) -> impl Future<Output = ()> + Send + '_ {
        self.callback.backlog.room(limit)
    }
}

/// Wrap `callback` so each batch arrives as an array of what `convert` makes
/// of its events.
fn tsfn_sink<T: 'static>(
    callback: &napi::JsFunction,
    what: &str,
    mut convert: impl FnMut(&napi::Env, &T) -> napi::Result<napi::JsObject> + Send + 'static,
) -> napi::Result<TsfnSink<T>> {
    let backlog = Backlog::new();
    let taker = BacklogTaker::new(Arc::clone(&backlog));
    let tsfn = callback
        .create_threadsafe_function(0, move |ctx: ThreadSafeCallContext<Vec<T>>| {
            taker.taken();
            let mut arr = ctx.env.create_array_with_length(ctx.value.len())?;
            for (i, event) in ctx.value.iter().enumerate() {
                arr.set_element(i as u32, convert(&ctx.env, event)?)?;
            }
            Ok(vec![arr])
        })
        .map_err(|e| {
            napi::Error::from_reason(format!(
                "E_INTERNAL: failed to create {what} callback bridge: {e}"
            ))
        })?;
    Ok(TsfnSink {
        callback: Arc::new(SinkCallback {
            tsfn: TsfnSlot::new(tsfn),
            backlog,
        }),
    })
}

/// The JS side of a log callback, server or client: each batch arrives as an
/// array of `{ level, msg, sessionId?, peerIp?, peerPort? }`.
pub(crate) fn log_callback_bridge(log_fn: &napi::JsFunction) -> napi::Result<TsfnSink<LogEvent>> {
    tsfn_sink(log_fn, "log", |env, le: &LogEvent| {
        let mut evt = env.create_object()?;
        evt.set("level", le.level.as_str())?;
        evt.set("msg", le.msg.as_str())?;
        if let Some(ref sid) = le.session_id {
            evt.set("sessionId", sid.as_str())?;
        }
        if let Some(ref ip) = le.peer_ip {
            evt.set("peerIp", ip.as_str())?;
        }
        if let Some(p) = le.peer_port {
            evt.set("peerPort", p)?;
        }
        Ok(evt)
    })
}

/// The JS side of `onSession`.
pub(crate) fn session_callback_bridge(
    on_session: &napi::JsFunction,
) -> napi::Result<TsfnSink<SessionEvent>> {
    tsfn_sink(on_session, "onSession", |env, event: &SessionEvent| {
        let mut evt = env.create_object()?;
        match event {
            SessionEvent::Accepted(v) => {
                evt.set("name", "session")?;
                evt.set("id", v.id.as_str())?;
                evt.set("peerIp", v.peer_ip.as_str())?;
                evt.set("peerPort", v.peer_port)?;
            }
            SessionEvent::Closed { id, code, reason } => {
                evt.set("name", "session_closed")?;
                evt.set("id", id.as_str())?;
                if let Some(c) = code {
                    evt.set("code", *c)?;
                }
                if let Some(r) = reason {
                    evt.set("reason", r.as_str())?;
                }
            }
        }
        Ok(evt)
    })
}
