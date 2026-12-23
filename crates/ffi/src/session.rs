//! `wt_session`: connecting, closing and what a session says about itself.

use crate::buffer::{Held, wt_buf};
use crate::config::{ClientSetup, wt_client_config};
use crate::engine::{EngineObject, wt_engine};
use crate::fault::{Fault, WT_E_UNSUPPORTED_ARGUMENT, explained, wt_error};
use crate::handles::{self, Object};
use crate::queue::{Gift, Outcome, submit, wt_cq, wt_op};
use crate::raw::{self, Out, export, fixed};
use std::sync::Arc;
use webtransport_core::LogEvent;
use webtransport_core::client_log::open_client_log_channel;
use webtransport_core::error::WtError;
use webtransport_core::session_handle::Session;
use webtransport_core::session_registry::{ClosedWith, ZeroRtt};

/// A session of a client or of a server.
pub type wt_session = u64;

pub(crate) struct SessionObject(pub(crate) Session);

impl SessionObject {
    pub(crate) fn outcome(result: Result<Session, WtError>) -> Outcome {
        result
            .map(|session| Gift::Object(Arc::new(Self(session)) as Object))
            .into()
    }
}

pub(crate) fn get(session: wt_session) -> Result<Arc<SessionObject>, Fault> {
    handles::get(session)
}

/// No 0-RTT was used.
pub const WT_ZERO_RTT_OFF: u32 = 0;
/// The handshake is not confirmed: what arrives may be a replay.
pub const WT_ZERO_RTT_EARLY: u32 = 1;
/// 0-RTT was used and the handshake is confirmed.
pub const WT_ZERO_RTT_CONFIRMED: u32 = 2;
/// The client offered it and the server did not take it. The session came
/// about by an ordinary handshake.
pub const WT_ZERO_RTT_REFUSED: u32 = 3;

/// What `wt_session_info` tells.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct wt_session_details {
    /// The id log events name the session by, with a closing zero.
    pub id: [u8; 64],
    /// The peer's IP address, with a closing zero.
    pub peer_ip: [u8; 64],
    pub peer_port: u32,
    /// A `WT_ZERO_RTT_` value.
    pub zero_rtt: u32,
    /// The largest datagram that can be sent now; 0 once it is closed.
    pub max_datagram_size: u32,
    /// 1 once the session is closed.
    pub closed: u32,
}

fn details(session: &Session) -> wt_session_details {
    let (ip, port) = session.peer();
    wt_session_details {
        id: fixed(session.id()),
        peer_ip: fixed(ip),
        peer_port: port,
        zero_rtt: match session.zero_rtt() {
            ZeroRtt::Off => WT_ZERO_RTT_OFF,
            ZeroRtt::Early => WT_ZERO_RTT_EARLY,
            ZeroRtt::Confirmed => WT_ZERO_RTT_CONFIRMED,
            ZeroRtt::Refused => WT_ZERO_RTT_REFUSED,
        },
        max_datagram_size: session.max_datagram_size().try_into().unwrap_or(u32::MAX),
        closed: session.is_closed().into(),
    }
}

fn closed(with: ClosedWith) -> Outcome {
    let reason = with.reason.unwrap_or_default();
    Gift::Closed {
        code: with.code,
        reason: Box::new(wt_buf::new(Held::Texts(vec![reason]))),
    }
    .into()
}

export! {
    /// Connects to an `https` URL and gives a session. A null `config` means
    /// the defaults. Cancelling it, or releasing the engine, drops the
    /// attempt.
    fn wt_client_connect(engine: wt_engine, queue: wt_cq, url: *const u8, url_len: usize, config: *const wt_client_config, user_data: u64, op: Out<'_, wt_op>, error: Out<'_, wt_error>) {
        explained(error, || {
            let engine = handles::get::<EngineObject>(engine)?;
            // SAFETY: the header's contract for `url`.
            let url = unsafe { raw::text(url, url_len) }?.to_owned();
            // SAFETY: the header's contract for `config`.
            let setup = unsafe { ClientSetup::read(config) }?;
            submit(queue, user_data, op, |_| {
                let state = engine.core.state();
                let deliver = setup.log.then(|| {
                    let line = engine.log.sender.clone();
                    move |events: Vec<LogEvent>| {
                        for event in events {
                            // A full line drops the event, as the header says.
                            let _ = line.try_send(event);
                        }
                    }
                });
                let runtime = tokio::runtime::Handle::current();
                let log = open_client_log_channel(&runtime, deliver, setup.debug);
                let connecting = Session::connect(state, url, setup.config, log);
                Ok(async move { SessionObject::outcome(connecting.await) })
            })
        })
    }

    /// Fills in `out`, a `wt_session_details` of `out_size` bytes.
    fn wt_session_info(session: wt_session, out: *mut wt_session_details, out_size: usize) {
        let session = get(session)?;
        // SAFETY: the header's contract for `out`.
        unsafe { raw::write_sized(out, out_size, details(&session.0)) }
    }

    /// Closes the session with a code and a reason of up to 1024 bytes of
    /// UTF-8 for the peer. Only the first close counts. Everything pending on
    /// the session completes.
    fn wt_session_close(session: wt_session, code: u32, reason: *const u8, reason_len: usize) {
        let session = get(session)?;
        // SAFETY: the header's contract for `reason`.
        let reason = unsafe { raw::text(reason, reason_len) }?;
        if reason.len() > 1024 {
            return Err(Fault::invalid("a close reason has at most 1024 bytes"));
        }
        session.0.close(code, reason);
        Ok(())
    }

    /// Waits for the session to end and tells what it closed with.
    fn wt_session_closed(session: wt_session, queue: wt_cq, user_data: u64, op: Out<'_, wt_op>) {
        let session = get(session)?;
        submit(queue, user_data, op, |_| {
            let over = session.0.closed();
            Ok(async move { closed(over.await) })
        })
    }

    /// Tells the peer that the session will end soon. It stays usable.
    fn wt_session_drain(session: wt_session) {
        get(session)?.0.drain();
        Ok(())
    }

    /// Tells a client to open no more sessions on this connection. Only a
    /// server can say it.
    fn wt_session_go_away(session: wt_session) {
        if get(session)?.0.go_away() {
            return Ok(());
        }
        Err(Fault::new(WT_E_UNSUPPORTED_ARGUMENT, "only a server sends GOAWAY"))
    }

    /// Waits for the peer to ask for a drain, or for the session to end.
    fn wt_session_draining(session: wt_session, queue: wt_cq, user_data: u64, op: Out<'_, wt_op>) {
        let session = get(session)?;
        submit(queue, user_data, op, |_| {
            let asked = session.0.draining();
            Ok(async move {
                asked.await;
                Gift::None.into()
            })
        })
    }

    /// Releases the session, which closes it with code 0 if it is still open.
    /// 0 is fine.
    fn wt_session_release(session: wt_session) {
        handles::release::<SessionObject>(session)
    }
}
