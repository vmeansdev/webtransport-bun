//! The egress pacer: mirrored datagrams sent at an even rate.

use crate::buffer::{Held, wt_buf};
use crate::config::{ServerSetup, WT_DEFAULT, given, wt_server_config};
use crate::engine::wt_engine;
use crate::fault::{Fault, explained, init, wt_error, wt_status};
use crate::mirror::{Targets, status};
use crate::queue::{wt_cq, wt_op};
use crate::raw::{self, Out, export, fixed, required};
use crate::server::{get as server_of, listen, wt_server};
use crate::session::wt_session;
use webtransport_core::datagram_mirror::MirrorFailure;
use webtransport_core::egress_pacer;

/// The pacer of a server. There is one in the process: a second server asks
/// for the same or is refused.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct wt_experimental_pacer {
    pub struct_size: u32,
    pub reserved: u32,
    /// Datagrams a second, over all sessions.
    pub rate: u64,
    /// How many are sent at once, at most 64.
    pub clump: u64,
    /// How long a full schedule takes at `rate`.
    pub queue_ms: u64,
}

impl wt_experimental_pacer {
    const DEFAULT: Self = Self {
        struct_size: size_of::<Self>() as u32,
        reserved: 0,
        rate: 0,
        clump: WT_DEFAULT,
        queue_ms: WT_DEFAULT,
    };
}

/// A paced datagram that was not sent.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct wt_experimental_mirror_report {
    /// The id `wt_session_info` gives, with a closing zero.
    pub session_id: [u8; 64],
    pub status: wt_status,
    pub reserved: u32,
}

export! {
    /// Fills in the defaults. `rate` is still needed.
    fn wt_experimental_pacer_init(pacer: Out<'_, wt_experimental_pacer>) -> () {
        init(pacer, wt_experimental_pacer::DEFAULT);
    }

    /// `wt_server_listen` for a server with a pacer. Listen before any other
    /// call about the pacer: one that finds none leaves the process without.
    fn wt_experimental_server_listen_paced(engine: wt_engine, queue: wt_cq, config: *const wt_server_config, pacer: *const wt_experimental_pacer, user_data: u64, op: Out<'_, wt_op>, error: Out<'_, wt_error>) {
        explained(error, || {
            // SAFETY: the header's contract for `config`.
            let mut setup = unsafe { ServerSetup::read(config) }?;
            // SAFETY: the header's contract for `pacer`.
            let own = unsafe { raw::config(pacer, wt_experimental_pacer::DEFAULT) }?;
            let pacer = egress_pacer::option_config(
                Some(own.rate),
                given(own.clump),
                given(own.queue_ms),
            );
            setup.config.egress_pacer = Some(pacer.map_err(Fault::invalid)?);
            listen(engine, queue, setup, user_data, op)
        })
    }

    /// `wt_server_mirror_datagram` on the pacer's schedule. `admitted` and
    /// `statuses` say what the schedule took, `WT_E_WOULD_BLOCK` what it had
    /// no room for. What it cannot send later is reported by
    /// `wt_experimental_server_mirror_reports`.
    fn wt_experimental_server_mirror_datagram_paced(server: wt_server, targets: *const wt_session, target_count: usize, data: *const u8, len: usize, statuses: *mut wt_status, admitted: Out<'_, usize>) {
        let admitted = required(admitted)?;
        admitted.write(0);
        let server = server_of(server)?;
        // SAFETY: the header's contract for both.
        let targets = unsafe { Targets::read(targets, target_count, statuses) }?;
        // SAFETY: the header's contract for `data`.
        let data = unsafe { raw::bytes(data, len) }?;
        let outcome = server.core.mirror_datagram_paced(targets.ids(), data.to_vec());
        let outcome = outcome.ok_or_else(|| Fault::invalid("the server has no pacer"))?;
        targets.tell(&outcome);
        admitted.write(outcome.sent);
        Ok(())
    }

    /// Takes the oldest failures of paced datagrams. The oldest of more than
    /// 4096 are lost.
    fn wt_experimental_server_mirror_reports(server: wt_server, reports: *mut wt_experimental_mirror_report, report_capacity: usize, count: Out<'_, usize>) {
        let count = required(count)?;
        count.write(0);
        let server = server_of(server)?;
        if report_capacity > 0 && (reports.is_null() || !reports.is_aligned()) {
            return Err(Fault::invalid("reports is null"));
        }
        let taken = egress_pacer::drain_reports(server.core.id, report_capacity);
        count.write(taken.len());
        for (at, (session, code)) in taken.into_iter().enumerate() {
            let report = wt_experimental_mirror_report {
                session_id: fixed(&session),
                status: status(MirrorFailure::from_wire(code)),
                reserved: 0,
            };
            // SAFETY: no more than `report_capacity` were taken.
            let place = unsafe { reports.add(at) };
            // SAFETY: the header's contract for `reports`.
            unsafe { place.write(report) };
        }
        Ok(())
    }

    /// Begins a window for `wt_experimental_pacer_stats`. 0 without a pacer.
    fn wt_experimental_pacer_mark() -> u32 {
        egress_pacer::snapshot()
    }

    /// The pacer's counters as JSON, which may change in any version: since
    /// the process began and, if `mark` is not 0, since that mark.
    fn wt_experimental_pacer_stats(mark: u32, out: Out<'_, Option<Box<wt_buf>>>) {
        let out = required(out)?;
        let stats = egress_pacer::stats_json((mark != 0).then_some(mark));
        out.write(Some(Box::new(wt_buf::new(Held::Texts(vec![stats])))));
        Ok(())
    }
}
