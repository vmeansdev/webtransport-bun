//! The order in which a session's stream writes take send bytes once one has
//! had to wait for them.
#![cfg_attr(not(test), allow(dead_code))]

use super::send_budget::{Tier, SEND_STEP_BYTES};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::Notify;

/// A session's stream writes that could not reserve send bytes at once, in
/// the order they joined. While anyone waits, only the first place whose own
/// stream has room for its next step may reserve; a place whose stream is
/// full is skipped and keeps its ticket. Every join, every leave and every
/// release wakes that first ready place, so nothing here polls.
///
/// Holds at most one place per write that is waiting, so the write gate's one
/// write per stream bounds it by the session's streams.
#[derive(Default)]
pub(crate) struct StreamSendLine {
    len: AtomicUsize,
    next_ticket: AtomicU64,
    places: Mutex<VecDeque<Place>>,
}

/// What a place needs to know about its own stream to tell whether it is
/// ready, without holding the stream's budget.
#[derive(Clone)]
pub(super) struct StreamRoom {
    pub(super) queued: Arc<AtomicU64>,
    pub(super) cap: u64,
    pub(super) max_reservation: u64,
}

impl StreamRoom {
    fn room(&self) -> u64 {
        self.cap.saturating_sub(self.queued.load(Ordering::SeqCst))
    }
}

struct Place {
    ticket: u64,
    turn: Arc<Notify>,
    stream: StreamRoom,
    remaining: u64,
}

impl Place {
    fn floor(&self) -> u64 {
        floor(self.remaining, self.stream.max_reservation)
    }

    /// Its own stream has room for its next step. Whether the session or the
    /// global tier has room does not matter here: those are shared, so a
    /// place refused by them stays first until they free up.
    fn ready(&self) -> bool {
        self.stream.room() >= self.floor()
    }
}

/// The smallest piece a waiting write takes: one step, or what is left of the
/// write if that is less.
pub(super) fn floor(remaining: u64, max_reservation: u64) -> u64 {
    remaining.min(SEND_STEP_BYTES as u64).min(max_reservation)
}

/// The piece the first ready place asks for. With another ready place
/// waiting it takes one step, so the two alternate; alone it takes the room
/// there is, at least a step and at most what is left of the write.
pub(super) fn ask(
    remaining: u64,
    max_reservation: u64,
    stream_room: u64,
    shared_room: u64,
    contended: bool,
) -> u64 {
    let floor = floor(remaining, max_reservation);
    if contended {
        return floor;
    }
    remaining
        .min(max_reservation)
        .min(floor.max(stream_room.min(shared_room)))
}

/// What a place's attempt came to.
pub(super) enum Turn<R> {
    /// Another place is first ready (it was woken), or nobody is.
    NotYours,
    Granted(R),
    Refused(Tier),
}

impl StreamSendLine {
    /// Nobody waits. One load, which a write checks before reserving and a
    /// release checks before taking the lock: SeqCst, paired with the SeqCst
    /// counters, so a release that reads 0 here happened before the joiner's
    /// first attempt reads the counters.
    pub(super) fn is_empty(&self) -> bool {
        self.len.load(Ordering::SeqCst) == 0
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.len.load(Ordering::SeqCst)
    }

    /// Joins the back of the line and wakes the first ready place, unless that
    /// is the joiner, which attempts next anyway.
    pub(super) fn join(&self, stream: StreamRoom, remaining: u64) -> LinePlace<'_> {
        let turn = Arc::new(Notify::new());
        let mut places = self.places();
        let ticket = self.next_ticket.fetch_add(1, Ordering::Relaxed);
        places.push_back(Place {
            ticket,
            turn: Arc::clone(&turn),
            stream,
            remaining,
        });
        self.len.fetch_add(1, Ordering::SeqCst);
        if let Some(first) = first_ready(&places) {
            if first.ticket != ticket {
                first.turn.notify_one();
            }
        }
        LinePlace {
            line: self,
            ticket,
            turn,
        }
    }

    /// Bytes came free: offer them to the first ready place. Takes the lock
    /// only when someone waits.
    pub(super) fn wake(&self) {
        if self.is_empty() {
            return;
        }
        wake_first_ready(&self.places());
    }

    /// Poison-tolerant: a panic under the lock leaves a consistent line, since
    /// every change under it is a single push, remove or read.
    fn places(&self) -> MutexGuard<'_, VecDeque<Place>> {
        self.places.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[cfg(test)]
    pub(super) fn poison_for_tests(&self) {
        std::thread::scope(|s| {
            let _ = s
                .spawn(|| {
                    let _held = self.places.lock();
                    panic!("poison the line");
                })
                .join();
        });
        assert!(self.places.is_poisoned());
    }
}

fn first_ready(places: &VecDeque<Place>) -> Option<&Place> {
    places.iter().find(|place| place.ready())
}

/// `notify_one` stores a permit when the place is not waiting yet, so a wake
/// that lands between its attempt and its wait is not lost.
fn wake_first_ready(places: &VecDeque<Place>) {
    if let Some(first) = first_ready(places) {
        first.turn.notify_one();
    }
}

/// A write's place in its session's [`StreamSendLine`]. Dropping it leaves the
/// line and wakes the first ready place, wherever this one stood.
pub(super) struct LinePlace<'a> {
    line: &'a StreamSendLine,
    ticket: u64,
    turn: Arc<Notify>,
}

impl LinePlace<'_> {
    /// Woken when this place may be the first ready one.
    pub(super) fn turn(&self) -> &Notify {
        &self.turn
    }

    /// Reserve with `reserve(ask)` if this is the first ready place; if
    /// another one is, wake it instead. The attempt runs under the line's lock,
    /// so two places never reserve at once. `reserve` must not release send
    /// bytes: a release takes this lock.
    pub(super) fn try_turn<R>(
        &self,
        shared_room: impl FnOnce() -> u64,
        reserve: impl FnOnce(u64) -> Result<R, Tier>,
    ) -> Turn<R> {
        let places = self.line.places();
        let Some(at) = places.iter().position(Place::ready) else {
            return Turn::NotYours;
        };
        let first = &places[at];
        if first.ticket != self.ticket {
            first.turn.notify_one();
            return Turn::NotYours;
        }
        let contended = places
            .iter()
            .enumerate()
            .any(|(i, place)| i != at && place.ready());
        let ask = ask(
            first.remaining,
            first.stream.max_reservation,
            first.stream.room(),
            shared_room(),
            contended,
        );
        match reserve(ask) {
            Ok(granted) => Turn::Granted(granted),
            Err(tier) => Turn::Refused(tier),
        }
    }
}

impl Drop for LinePlace<'_> {
    fn drop(&mut self) {
        let mut places = self.line.places();
        let Some(at) = places.iter().position(|place| place.ticket == self.ticket) else {
            return;
        };
        places.remove(at);
        self.line.len.fetch_sub(1, Ordering::SeqCst);
        wake_first_ready(&places);
    }
}
