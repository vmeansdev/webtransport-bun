//! One datagram to many sessions of a server.

use crate::fault::{
    Fault, WT_E_INVALID_HANDLE, WT_E_LIMIT_EXCEEDED, WT_E_QUEUE_FULL, WT_E_SESSION_CLOSED,
    WT_E_WOULD_BLOCK, WT_OK, wt_status,
};
use crate::raw::{self, Out, export, required};
use crate::server::{get as server_of, wt_server};
use crate::session::{get as session_of, wt_session};
use webtransport_core::datagram_mirror::{DATAGRAM_MIRROR_MAX, MirrorFailure};

/// The most sessions one mirror call sends to.
pub const WT_DATAGRAM_MIRROR_MAX: u32 = 10_000;

const _: () = assert!(WT_DATAGRAM_MIRROR_MAX == DATAGRAM_MIRROR_MAX);

fn status(failure: MirrorFailure) -> wt_status {
    match failure {
        MirrorFailure::SessionClosed => WT_E_SESSION_CLOSED,
        MirrorFailure::QueueFull => WT_E_QUEUE_FULL,
        MirrorFailure::WouldBlock => WT_E_WOULD_BLOCK,
        MirrorFailure::TooManyTargets => WT_E_LIMIT_EXCEEDED,
    }
}

export! {
    /// Sends one datagram to many sessions of the server and waits for none of
    /// them. `sent` is how many took it. `statuses`, if not null, has room for
    /// `target_count` entries and gets the outcome of each. A session that is
    /// closed or belongs to another server is `WT_E_SESSION_CLOSED`, one that
    /// is behind is `WT_E_WOULD_BLOCK`. The call takes time in proportion to
    /// its targets.
    fn wt_server_mirror_datagram(server: wt_server, targets: *const wt_session, target_count: usize, data: *const u8, len: usize, statuses: *mut wt_status, sent: Out<'_, usize>) {
        let sent = required(sent)?;
        sent.write(0);
        let server = server_of(server)?;
        if target_count > DATAGRAM_MIRROR_MAX as usize {
            return Err(Fault::invalid("more targets than WT_DATAGRAM_MIRROR_MAX"));
        }
        // SAFETY: the header's contract for `targets`.
        let targets = unsafe { raw::array(targets, target_count) }?;
        // SAFETY: the header's contract for `data`.
        let data = unsafe { raw::bytes(data, len) }?;
        let tell = |index: usize, status: wt_status| {
            if !statuses.is_null() {
                // SAFETY: the header's contract for `statuses`; every index is
                // below `target_count`.
                let place = unsafe { statuses.add(index) };
                // SAFETY: the same.
                unsafe { place.write(status) };
            }
        };
        let mut places = Vec::with_capacity(targets.len());
        let mut found = Vec::with_capacity(targets.len());
        for (index, target) in targets.iter().enumerate() {
            tell(index, WT_OK);
            match session_of(*target) {
                Ok(session) => {
                    places.push(index);
                    found.push(session);
                }
                Err(_) => tell(index, WT_E_INVALID_HANDLE),
            }
        }
        let ids: Vec<&str> = found.iter().map(|session| session.0.id()).collect();
        let outcome = server.core.mirror_datagram(&ids, data);
        for (at, failure) in outcome.failures() {
            tell(places[at], status(failure));
        }
        sent.write(outcome.sent);
        Ok(())
    }
}
