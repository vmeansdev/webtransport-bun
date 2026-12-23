//! FinState against the three-flag gate it replaced, pair by pair.

use super::super::state::SendAbort;
use super::FinState;

/// The gate's FIN flags before they became one enum, kept verbatim as the
/// reference the enum must agree with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Flags {
    writer_active: bool,
    fin_wanted: bool,
    fin_queued: bool,
}

impl Flags {
    fn claim_if_idle(&mut self, aborted: bool) -> bool {
        let queue = self.fin_wanted && !self.writer_active && !self.fin_queued && !aborted;
        self.fin_queued |= queue;
        queue
    }

    fn finish(&mut self, aborted: bool) -> bool {
        self.fin_wanted = true;
        self.claim_if_idle(aborted)
    }

    fn begin_write(&mut self) -> bool {
        if self.fin_wanted {
            return false;
        }
        self.writer_active = true;
        true
    }

    fn end_write(&mut self, aborted: bool) -> bool {
        self.writer_active = false;
        self.claim_if_idle(aborted)
    }

    fn hold_for_finish(&mut self) {
        self.fin_wanted = true;
        self.fin_queued = true;
    }
}

fn flags(state: FinState) -> Flags {
    let (writer_active, fin_wanted, fin_queued) = match state {
        FinState::Idle => (false, false, false),
        FinState::Writing => (true, false, false),
        FinState::WritingFinWanted => (true, true, false),
        FinState::FinWanted => (false, true, false),
        FinState::FinQueued => (false, true, true),
    };
    Flags {
        writer_active,
        fin_wanted,
        fin_queued,
    }
}

const STATES: [FinState; 5] = [
    FinState::Idle,
    FinState::Writing,
    FinState::WritingFinWanted,
    FinState::FinWanted,
    FinState::FinQueued,
];

#[derive(Clone, Copy, Debug)]
enum Event {
    Finish,
    BeginWrite,
    EndWrite,
    HoldForFinish,
}

fn apply_enum(state: &mut FinState, event: Event, abort: &SendAbort) -> bool {
    match event {
        Event::Finish => state.finish(abort),
        Event::BeginWrite => state.begin_write(),
        Event::EndWrite => state.end_write(abort),
        Event::HoldForFinish => {
            *state = FinState::FinQueued;
            false
        }
    }
}

fn apply_flags(state: &mut Flags, event: Event, aborted: bool) -> bool {
    match event {
        Event::Finish => state.finish(aborted),
        Event::BeginWrite => state.begin_write(),
        Event::EndWrite => state.end_write(aborted),
        Event::HoldForFinish => {
            state.hold_for_finish();
            false
        }
    }
}

#[test]
fn every_state_and_event_moves_as_the_three_flags_did() {
    let events = [
        Event::Finish,
        Event::BeginWrite,
        Event::EndWrite,
        Event::HoldForFinish,
    ];
    for aborted in [false, true] {
        let abort = SendAbort::new();
        if aborted {
            abort.fire(3);
        }
        for state in STATES {
            for event in events {
                let (mut new, mut old) = (state, flags(state));
                let new_answer = apply_enum(&mut new, event, &abort);
                let old_answer = apply_flags(&mut old, event, aborted);
                let case = format!("{state:?} on {event:?}, aborted {aborted}");
                assert_eq!(new_answer, old_answer, "answer differs: {case}");
                // finishWait holds the gate, so no write is active when it
                // claims the FIN; the flags' writer-and-queued mix it would
                // build from a writing state cannot occur.
                if matches!(event, Event::HoldForFinish) && old.writer_active {
                    assert_eq!(new, FinState::FinQueued, "{case}");
                    continue;
                }
                assert_eq!(flags(new), old, "state differs: {case}");
            }
        }
    }
}

#[test]
fn a_finish_on_a_queued_or_blocked_fin_keeps_it() {
    let abort = SendAbort::new();
    let mut queued = FinState::FinQueued;
    assert!(!queued.finish(&abort), "a FIN is queued once");
    assert_eq!(queued, FinState::FinQueued);
    abort.fire(1);
    let mut blocked = FinState::FinWanted;
    assert!(!blocked.finish(&abort), "a reset blocks the claim");
    assert_eq!(blocked, FinState::FinWanted);
}
