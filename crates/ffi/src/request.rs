//! `wt_request`: a client's CONNECT, shown before it is accepted.

use crate::config::wt_str;
use crate::fault::Fault;
use crate::handles;
use crate::queue::{submit, wt_cq, wt_op};
use crate::raw::{self, Out, export, fixed, required};
use crate::session::SessionObject;
use parking_lot::Mutex;
use std::sync::Arc;
use webtransport_core::engine::EngineRef;
use webtransport_core::session_handle::Session;
use webtransport_core::{Refusal, RequestInfo, SessionRequest};

/// A request that is not decided yet. It holds a handshake slot.
pub type wt_request = u64;

/// HTTP 403.
pub const WT_REJECT_FORBIDDEN: u32 = 403;
/// HTTP 404.
pub const WT_REJECT_NOT_FOUND: u32 = 404;
/// HTTP 429.
pub const WT_REJECT_TOO_MANY_REQUESTS: u32 = 429;

/// What a client asked for. The strings live until the request is released.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct wt_request_details {
    pub path: wt_str,
    pub authority: wt_str,
    /// The page's origin; null data if the client sent none.
    pub origin: wt_str,
    pub header_count: usize,
    /// The client's IP address, with a closing zero.
    pub peer_ip: [u8; 64],
    pub peer_port: u32,
    /// 1 if the request came as 0-RTT data that may be a replay.
    pub early_data: u32,
}

pub(crate) struct RequestObject {
    engine: EngineRef,
    info: RequestInfo,
    /// Dropped undecided, the core refuses it with 403.
    request: Mutex<Option<SessionRequest>>,
}

fn lend(text: &str) -> wt_str {
    wt_str {
        data: text.as_ptr(),
        len: text.len(),
    }
}

impl RequestObject {
    pub(crate) fn new(engine: EngineRef, request: SessionRequest) -> Self {
        Self {
            engine,
            info: request.info().clone(),
            request: Mutex::new(Some(request)),
        }
    }

    fn take(&self) -> Result<SessionRequest, Fault> {
        let decided = || Fault::invalid("the request is already decided");
        self.request.lock().take().ok_or_else(decided)
    }

    fn details(&self) -> wt_request_details {
        let info = &self.info;
        wt_request_details {
            path: lend(&info.path),
            authority: lend(&info.authority),
            origin: info.origin.as_deref().map_or(wt_str::EMPTY, lend),
            header_count: info.headers.len(),
            peer_ip: fixed(&info.peer.ip().to_string()),
            peer_port: info.peer.port().into(),
            early_data: info.early_data.into(),
        }
    }
}

fn get(request: wt_request) -> Result<Arc<RequestObject>, Fault> {
    handles::get(request)
}

export! {
    /// Fills in `out`, a `wt_request_details` of `out_size` bytes.
    fn wt_request_info(request: wt_request, out: *mut wt_request_details, out_size: usize) {
        let request = get(request)?;
        // SAFETY: the header's contract for `out`.
        unsafe { raw::write_sized(out, out_size, request.details()) }
    }

    /// One header field, by index, in order of name. The strings live until
    /// the request is released.
    fn wt_request_header(request: wt_request, index: usize, name: Out<'_, wt_str>, value: Out<'_, wt_str>) {
        let (name_out, value_out) = (required(name)?, required(value)?);
        let request = get(request)?;
        let past = || Fault::invalid("there is no such header");
        let (name, value) = request.info.headers.get(index).ok_or_else(past)?;
        name_out.write(lend(name));
        value_out.write(lend(value));
        Ok(())
    }

    /// Accepts the request and gives a session. It is decided once this
    /// returns; a session nobody collects is closed. The request still has to
    /// be released.
    fn wt_request_accept(request: wt_request, queue: wt_cq, user_data: u64, op: Out<'_, wt_op>) {
        let request = get(request)?;
        submit(queue, user_data, op, |_| {
            let accepting = Session::accept(&request.engine, request.take()?);
            Ok(async move { SessionObject::outcome(accepting.await) })
        })
    }

    /// Refuses the request with a `WT_REJECT_` status. The request still has
    /// to be released.
    fn wt_request_reject(request: wt_request, http_status: u32) {
        let refusal = match http_status {
            WT_REJECT_FORBIDDEN => Refusal::Forbidden,
            WT_REJECT_NOT_FOUND => Refusal::NotFound,
            WT_REJECT_TOO_MANY_REQUESTS => Refusal::TooManyRequests,
            _ => return Err(Fault::invalid("http_status is not a WT_REJECT_ value")),
        };
        get(request)?.take()?.reject(refusal);
        Ok(())
    }

    /// Releases the request. One that is not decided is refused with 403. 0 is
    /// fine.
    fn wt_request_release(request: wt_request) {
        if request == 0 {
            return Ok(());
        }
        let own = handles::take::<RequestObject>(request)?;
        // Now, even if another call still reads its strings.
        drop(own.request.lock().take());
        Ok(())
    }
}
