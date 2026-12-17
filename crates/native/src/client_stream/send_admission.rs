//! The order in which a session's stream writes take send bytes once one has
//! had to wait for them.

use super::send_admission_server::GlobalTier;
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
    inner: Mutex<LineInner>,
}

#[derive(Default)]
pub(super) struct LineInner {
    pub(super) places: VecDeque<Place>,
    /// This session's ticket in its server's line, held only while the
    /// session can use global bytes; see [`GlobalTier`].
    pub(super) server_entry: Option<u64>,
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

pub(super) struct Place {
    ticket: u64,
    pub(super) turn: Arc<Notify>,
    stream: StreamRoom,
    remaining: u64,
    /// The session's send half, for whether the session can take a step.
    pub(super) session_half: u64,
}

impl Place {
    pub(super) fn floor(&self) -> u64 {
        floor(self.remaining, self.stream.max_reservation)
    }

    /// Its own stream has room for its next step. Whether the session or the
    /// global tier has room does not matter here: those are shared, so a
    /// place refused by them stays first until they free up.
    pub(super) fn ready(&self) -> bool {
        self.stream.room() >= self.floor()
    }

    /// The piece this place asks for as the first ready one.
    pub(super) fn ask(&self, shared_room: u64, contended: bool) -> u64 {
        ask(
            self.remaining,
            self.stream.max_reservation,
            self.stream.room(),
            shared_room,
            contended,
        )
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

    #[cfg(test)]
    pub(super) fn issued_tickets(&self) -> u64 {
        self.next_ticket.load(Ordering::Relaxed)
    }

    /// Joins the back of the line and wakes the first ready place, unless that
    /// is the joiner, which attempts next anyway. Only the session tier is
    /// ordered: the line on its own, as its tests use it.
    #[cfg(test)]
    pub(super) fn join(&self, stream: StreamRoom, remaining: u64) -> LinePlace<'_> {
        self.join_place(stream, remaining, u64::MAX, None)
    }

    pub(super) fn join_place<'a>(
        &'a self,
        stream: StreamRoom,
        remaining: u64,
        session_half: u64,
        tier: Option<GlobalTier<'a>>,
    ) -> LinePlace<'a> {
        let turn = Arc::new(Notify::new());
        let mut inner = self.inner();
        let ticket = self.next_ticket.fetch_add(1, Ordering::Relaxed);
        inner.places.push_back(Place {
            ticket,
            turn: Arc::clone(&turn),
            stream,
            remaining,
            session_half,
        });
        self.len.fetch_add(1, Ordering::SeqCst);
        if let Some(first) = first_ready(&inner.places) {
            if first.ticket != ticket {
                first.turn.notify_one();
            }
        }
        LinePlace {
            line: self,
            ticket,
            turn,
            tier,
        }
    }

    /// Bytes came free: offer them to the first ready place. Takes the lock
    /// only when someone waits.
    pub(super) fn wake(&self) {
        if self.is_empty() {
            return;
        }
        wake_first_ready(&self.inner().places);
    }

    /// Poison-tolerant: a panic under the lock leaves a consistent line, since
    /// every change under it is a single push, remove or read.
    pub(super) fn inner(&self) -> MutexGuard<'_, LineInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[cfg(test)]
    pub(super) fn poison_for_tests(&self) {
        std::thread::scope(|s| {
            let _ = s
                .spawn(|| {
                    let _held = self.inner.lock();
                    panic!("poison the line");
                })
                .join();
        });
        assert!(self.inner.is_poisoned());
    }
}

pub(super) fn first_ready(places: &VecDeque<Place>) -> Option<&Place> {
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
    tier: Option<GlobalTier<'a>>,
}

impl LinePlace<'_> {
    /// Woken when this place may be the first ready one.
    pub(super) fn turn(&self) -> &Notify {
        &self.turn
    }

    /// Reserve with `reserve(ask)` if this is the first ready place; if
    /// another one is, wake it instead. The attempt runs under the line's lock,
    /// so two places never reserve at once; with a global tier, it also takes
    /// its session's turn in the server's line. `reserve` must not release
    /// send bytes: a release takes this lock.
    pub(super) fn try_turn<R>(
        &self,
        mut shared_room: impl FnMut() -> u64,
        mut reserve: impl FnMut(u64) -> Result<R, Tier>,
    ) -> Turn<R> {
        let inner = self.line.inner();
        let Some(at) = inner.places.iter().position(Place::ready) else {
            if let Some(tier) = &self.tier {
                tier.step_aside(inner);
            }
            return Turn::NotYours;
        };
        let first = &inner.places[at];
        if first.ticket != self.ticket {
            first.turn.notify_one();
            return Turn::NotYours;
        }
        if let Some(tier) = &self.tier {
            return tier.attempt(inner, at, shared_room, reserve);
        }
        let ask = first.ask(shared_room(), another_ready(&inner.places, at));
        match reserve(ask) {
            Ok(granted) => Turn::Granted(granted),
            Err(tier) => Turn::Refused(tier),
        }
    }
}

/// Another place than the one at `at` is ready.
pub(super) fn another_ready(places: &VecDeque<Place>, at: usize) -> bool {
    places
        .iter()
        .enumerate()
        .any(|(i, place)| i != at && place.ready())
}

impl Drop for LinePlace<'_> {
    fn drop(&mut self) {
        let mut inner = self.line.inner();
        let Some(at) = inner
            .places
            .iter()
            .position(|place| place.ticket == self.ticket)
        else {
            return;
        };
        inner.places.remove(at);
        self.line.len.fetch_sub(1, Ordering::SeqCst);
        wake_first_ready(&inner.places);
        if let Some(tier) = &self.tier {
            tier.recheck(inner);
        }
    }
}
