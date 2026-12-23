//! One datagram to many sessions of a server.

use crate::fault::{
    Fault, WT_E_INVALID_HANDLE, WT_E_LIMIT_EXCEEDED, WT_E_QUEUE_FULL, WT_E_SESSION_CLOSED,
    WT_E_WOULD_BLOCK, WT_OK, wt_status,
};
use crate::raw::{self, Out, export, required};
use crate::server::{get as server_of, wt_server};
use crate::session::{SessionObject, get as session_of, wt_session};
use std::sync::Arc;
use webtransport_core::datagram_mirror::{DATAGRAM_MIRROR_MAX, MirrorFailure, MirrorOutcome};

/// The most sessions one mirror call sends to.
pub const WT_DATAGRAM_MIRROR_MAX: u32 = 10_000;

const _: () = assert!(WT_DATAGRAM_MIRROR_MAX == DATAGRAM_MIRROR_MAX);

pub(crate) fn status(failure: MirrorFailure) -> wt_status {
    match failure {
        MirrorFailure::SessionClosed => WT_E_SESSION_CLOSED,
        MirrorFailure::QueueFull => WT_E_QUEUE_FULL,
        MirrorFailure::WouldBlock => WT_E_WOULD_BLOCK,
        MirrorFailure::TooManyTargets => WT_E_LIMIT_EXCEEDED,
    }
}

/// The sessions of a mirror call, and where to tell what became of each.
pub(crate) struct Targets {
    /// With the place each has among those the caller named.
    found: Vec<(usize, Arc<SessionObject>)>,
    statuses: *mut wt_status,
}

impl Targets {
    /// # Safety
    /// `targets` holds `count` handles and `statuses`, if not null, has room
    /// for as many entries for as long as this lives.
    pub(crate) unsafe fn read(
        targets: *const wt_session,
        count: usize,
        statuses: *mut wt_status,
    ) -> Result<Self, Fault> {
        if count > DATAGRAM_MIRROR_MAX as usize {
            return Err(Fault::invalid("more targets than WT_DATAGRAM_MIRROR_MAX"));
        }
        if !statuses.is_aligned() {
            return Err(Fault::invalid("statuses is misaligned"));
        }
        // SAFETY: the same contract.
        let targets = unsafe { raw::array(targets, count) }?;
        let mut all = Self {
            found: Vec::with_capacity(count),
            statuses,
        };
        for (place, target) in targets.iter().enumerate() {
            match session_of(*target) {
                Ok(session) => {
                    all.set(place, WT_OK);
                    all.found.push((place, session));
                }
                Err(_) => all.set(place, WT_E_INVALID_HANDLE),
            }
        }
        Ok(all)
    }

    fn set(&self, place: usize, status: wt_status) {
        if !self.statuses.is_null() {
            // SAFETY: `read`'s contract; places are below its `count`.
            let to = unsafe { self.statuses.add(place) };
            // SAFETY: the same.
            unsafe { to.write(status) };
        }
    }

    pub(crate) fn ids(&self) -> Vec<String> {
        let id = |(_, session): &(_, Arc<SessionObject>)| session.0.id().to_owned();
        self.found.iter().map(id).collect()
    }

    pub(crate) fn tell(&self, outcome: &MirrorOutcome) {
        for (at, failure) in outcome.failures() {
            self.set(self.found[at].0, status(failure));
        }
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
        // SAFETY: the header's contract for both.
        let targets = unsafe { Targets::read(targets, target_count, statuses) }?;
        // SAFETY: the header's contract for `data`.
        let data = unsafe { raw::bytes(data, len) }?;
        let ids: Vec<&str> = targets.found.iter().map(|(_, session)| session.0.id()).collect();
        let outcome = server.core.mirror_datagram(&ids, data);
        targets.tell(&outcome);
        sent.write(outcome.sent);
        Ok(())
    }
}
