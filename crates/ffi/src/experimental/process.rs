//! Tuning and diagnostics of the whole process.

use crate::buffer::{Held, wt_buf};
use crate::fault::{Fault, explained, wt_error};
use crate::raw::{self, Out, export, required};
use parking_lot::Mutex;
use std::collections::{BTreeMap, VecDeque};
use webtransport_core::process::{KNOBS, ProcessConfig, configure};
use webtransport_core::send_path_diagnostics;

static VALUES: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());
static REPORTS: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());

/// Reports kept for a reader; the oldest are dropped past that.
const REPORTS_KEPT: usize = 256;

/// Gives the core its knobs and somewhere to report to. Before anything asks
/// for either.
pub(crate) fn install() {
    // The first stays, and every one is this one.
    let _ = configure(ProcessConfig {
        knob: Box::new(|name| VALUES.lock().get(name).cloned()),
        report: Box::new(|line| {
            let line = line.to_string();
            let mut reports = REPORTS.lock();
            if reports.len() == REPORTS_KEPT {
                reports.pop_front();
            }
            reports.push_back(line);
        }),
    });
}

export! {
    /// Sets a tuning knob, by the name `docs/OPERATIONS.md` gives it. The
    /// library does not read the environment. Set knobs before the first
    /// engine is made: most are read once.
    fn wt_experimental_set_knob(name: *const u8, name_len: usize, value: *const u8, value_len: usize, error: Out<'_, wt_error>) {
        explained(error, || {
            // SAFETY: the header's contract for `name`.
            let name = unsafe { raw::text(name, name_len) }?;
            // SAFETY: the header's contract for `value`.
            let value = unsafe { raw::text(value, value_len) }?;
            if !KNOBS.contains(&name) {
                return Err(Fault::invalid(format!("no knob is named {name}")));
            }
            install();
            VALUES.lock().insert(name.to_owned(), value.to_owned());
            Ok(())
        })
    }

    /// Takes what the library wants to tell whoever runs the process, one
    /// text each: a knob it cannot use, a bug it caught. Null if there is
    /// nothing. The oldest of more than 256 are lost.
    fn wt_experimental_read_reports(out: Out<'_, Option<Box<wt_buf>>>) {
        let out = required(out)?;
        let taken: Vec<_> = std::mem::take(&mut *REPORTS.lock()).into();
        let some = !taken.is_empty();
        out.write(some.then(|| Box::new(wt_buf::new(Held::Texts(taken)))));
        Ok(())
    }

    /// The send path's timings as JSON, which may change in any version. They
    /// are off without `WEBTRANSPORT_NATIVE_SEND_PATH_DIAGNOSTICS`. A `phase`
    /// that is not empty begins that phase of the measurement.
    fn wt_experimental_send_path_diagnostics(phase: *const u8, phase_len: usize, out: Out<'_, Option<Box<wt_buf>>>, error: Out<'_, wt_error>) {
        explained(error, || {
            let out = required(out)?;
            out.write(None);
            install();
            // SAFETY: the header's contract for `phase`.
            let phase = unsafe { raw::text(phase, phase_len) }?;
            let phase = (!phase.is_empty()).then_some(phase);
            let json = send_path_diagnostics::control(phase).map_err(Fault::invalid)?;
            out.write(Some(Box::new(wt_buf::new(Held::Texts(vec![json])))));
            Ok(())
        })
    }
}
