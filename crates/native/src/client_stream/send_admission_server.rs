//! The order in which the sessions of one server take global send bytes once
//! one of them has had to wait for them.

use super::send_admission::{
    another_ready, first_ready, LineInner, LinePlace, Place, StreamRoom, StreamSendLine, Turn,
};
use super::send_budget::Tier;
use crate::session_registry::SessionMetrics;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

/// A server's sessions whose first ready write was refused by the global send
/// half, one entry per session, in the order they joined. While it holds
/// anyone, only the front session's first ready write may take global bytes;
/// every release and every removal wakes that front, so nothing polls.
///
/// A session holds an entry only while it can use global bytes: its line has
/// a ready place and its own send half has room for that place's step. So a
/// session whose peer reads nothing, its half full, never holds the front.
///
/// Lock order: a session's line, then this line. Nothing here holds two
/// sessions' lines at once.
#[derive(Default)]
pub(crate) struct ServerSendLine {
    len: AtomicUsize,
    next_ticket: AtomicU64,
    entries: Mutex<VecDeque<Entry>>,
}

struct Entry {
    ticket: u64,
    session: Weak<SessionMetrics>,
}

/// What wake-front found at the front.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Offer {
    /// The front session can use global bytes; its first ready place was woken.
    Woken,
    /// The front session could not; its entry was removed.
    Removed,
    /// The entry had already gone.
    Stale,
}

impl ServerSendLine {
    /// Nobody waits. SeqCst, paired with the SeqCst send counters: a release
    /// that reads 0 here happened before a joiner's next attempt reads them.
    pub(super) fn is_empty(&self) -> bool {
        self.len.load(Ordering::SeqCst) == 0
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.len.load(Ordering::SeqCst)
    }

    /// Poison-tolerant: every change under the lock is one push, remove or read.
    fn entries(&self) -> MutexGuard<'_, VecDeque<Entry>> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn push(&self, session: &Arc<SessionMetrics>) -> u64 {
        let mut entries = self.entries();
        let ticket = self.next_ticket.fetch_add(1, Ordering::Relaxed);
        entries.push_back(Entry {
            ticket,
            session: Arc::downgrade(session),
        });
        self.len.fetch_add(1, Ordering::SeqCst);
        ticket
    }

    pub(super) fn remove(&self, ticket: u64) {
        let mut entries = self.entries();
        if let Some(at) = entries.iter().position(|e| e.ticket == ticket) {
            entries.remove(at);
            self.len.fetch_sub(1, Ordering::SeqCst);
        }
    }

    /// Whether `mine` may take global bytes now (the line is empty or `mine`
    /// is its front), and whether another session's entry is in it.
    fn turn_of(&self, mine: Option<u64>) -> (bool, bool) {
        let entries = self.entries();
        let front = entries.front().is_none_or(|e| Some(e.ticket) == mine);
        let others = entries.len() > usize::from(mine.is_some());
        (front, others)
    }

    /// Offer global bytes to the front session: wake its first ready place if
    /// it can use them, else remove its entry and try the next. Holds no
    /// session line when called, and at most one while it runs.
    pub(super) fn wake_front(&self) {
        while !self.is_empty() {
            let front = self
                .entries()
                .front()
                .map(|e| (e.ticket, e.session.clone()));
            let Some((ticket, session)) = front else {
                return;
            };
            let Some(session) = session.upgrade() else {
                self.remove(ticket);
                continue;
            };
            if session.stream_send_line.offer_front(ticket, &session, self) == Offer::Woken {
                return;
            }
        }
    }
}

/// The session a write belongs to and its server's line: the tier above the
/// session's own line.
#[derive(Clone, Copy)]
pub(super) struct GlobalTier<'a> {
    pub(super) session: &'a Arc<SessionMetrics>,
    pub(super) server: &'a ServerSendLine,
}

impl GlobalTier<'_> {
    /// The first ready place's attempt, under its session's lock: the session
    /// steps aside if it cannot take a step, waits behind the server line's
    /// front, or attempts. A global refusal puts the session in the server
    /// line, then tries once more if that made it the front, so a release
    /// between the attempt and the join is not lost.
    pub(super) fn attempt<R>(
        &self,
        mut inner: MutexGuard<'_, LineInner>,
        at: usize,
        mut shared_room: impl FnMut() -> u64,
        mut reserve: impl FnMut(u64) -> Result<R, Tier>,
    ) -> Turn<R> {
        if !self.eligible_at(&inner.places[at]) {
            self.step_aside(inner);
            return Turn::Refused(Tier::Session);
        }
        let (front, others) = self.server.turn_of(inner.server_entry);
        if !front {
            if inner.server_entry.is_none() {
                inner.server_entry = Some(self.server.push(self.session));
            }
            drop(inner);
            self.server.wake_front();
            return Turn::NotYours;
        }
        let contended = others || another_ready(&inner.places, at);
        let result = reserve(inner.places[at].ask(shared_room(), contended));
        let result = if matches!(result, Err(Tier::Global)) && inner.server_entry.is_none() {
            let ticket = self.server.push(self.session);
            inner.server_entry = Some(ticket);
            if !self.server.turn_of(Some(ticket)).0 {
                drop(inner);
                self.server.wake_front();
                return Turn::Refused(Tier::Global);
            }
            reserve(inner.places[at].ask(shared_room(), contended))
        } else {
            result
        };
        match result {
            Ok(granted) => {
                self.step_aside(inner);
                Turn::Granted(granted)
            }
            Err(Tier::Global) => Turn::Refused(Tier::Global),
            Err(tier) => {
                self.step_aside(inner);
                Turn::Refused(tier)
            }
        }
    }

    /// Its own half has room for the step of `first`, its first ready place.
    fn eligible_at(&self, first: &Place) -> bool {
        eligible(first, &self.session.queued_bytes_send)
    }

    /// Leave the server line if in it, then, with the session's lock let go,
    /// wake the new front.
    pub(super) fn step_aside(&self, mut inner: MutexGuard<'_, LineInner>) {
        let Some(ticket) = inner.server_entry.take() else {
            return;
        };
        self.server.remove(ticket);
        drop(inner);
        self.server.wake_front();
    }

    /// After a place left: keep the entry only while the session can still
    /// use global bytes.
    pub(super) fn recheck(&self, inner: MutexGuard<'_, LineInner>) {
        if inner.server_entry.is_none() {
            return;
        }
        let keep = first_ready(&inner.places).is_some_and(|first| self.eligible_at(first));
        if !keep {
            self.step_aside(inner);
        }
    }
}

fn eligible(first: &Place, session_queued: &AtomicU64) -> bool {
    first
        .session_half
        .saturating_sub(session_queued.load(Ordering::SeqCst))
        >= first.floor()
}

impl StreamSendLine {
    /// [`Self::join`] for a write whose global bytes are ordered across the
    /// sessions of its server by `tier`.
    pub(super) fn join_tiered<'a>(
        &'a self,
        stream: StreamRoom,
        remaining: u64,
        session_half: u64,
        tier: GlobalTier<'a>,
    ) -> LinePlace<'a> {
        self.join_place(stream, remaining, session_half, Some(tier))
    }

    /// Wake-front's look at this session, under its lock: wake the first ready
    /// place if the session can use global bytes, else give up the entry.
    fn offer_front(&self, ticket: u64, session: &SessionMetrics, server: &ServerSendLine) -> Offer {
        let mut inner = self.inner();
        if inner.server_entry != Some(ticket) {
            return Offer::Stale;
        }
        if let Some(first) = first_ready(&inner.places) {
            if eligible(first, &session.queued_bytes_send) {
                first.turn.notify_one();
                return Offer::Woken;
            }
        }
        inner.server_entry = None;
        server.remove(ticket);
        Offer::Removed
    }
}

#[test]
fn offer_front_wakes_only_the_current_ticket() {
    let server = ServerSendLine::default();
    let session = Arc::new(SessionMetrics::default());
    let line = &session.stream_send_line;
    let wait = || {
        let room = StreamRoom {
            queued: Arc::default(),
            cap: 65536,
            max_reservation: 65536,
        };
        let tier = GlobalTier {
            session: &session,
            server: &server,
        };
        let place = line.join_tiered(room, 65536, 65536, tier);
        let turn = place.try_turn(|| 0, |_| Err::<(), _>(Tier::Global));
        assert!(matches!(turn, Turn::Refused(Tier::Global)));
        let ticket = line
            .inner()
            .server_entry
            .expect("global refusal must queue");
        (place, ticket)
    };

    // A front snapshot can become obsolete while wake_front takes the session lock.
    let (old_place, obsolete) = wait();
    drop(old_place);
    let (place, current) = wait();
    let woken = || super::poll_once(place.turn().notified()).is_some();
    assert_ne!(current, obsolete);
    assert!(!woken());
    assert_eq!(
        line.offer_front(current, &session, &server),
        Offer::Woken,
        "current ticket must wake the eligible front"
    );
    assert!(woken());
    {
        // A broadcast only wakes registered waiters and leaves no permit.
        let mut waiting = std::pin::pin!(place.turn().notified());
        assert!(super::poll_once(waiting.as_mut()).is_none());
        assert_eq!(line.offer_front(obsolete, &session, &server), Offer::Stale);
        assert!(
            super::poll_once(waiting.as_mut()).is_none(),
            "obsolete offer woke a registered replacement"
        );
    }
    assert!(!woken(), "obsolete offer must not notify a replacement");
    assert_eq!(line.inner().server_entry, Some(current));
    assert_eq!(server.len(), 1);
    assert_eq!(server.entries().front().map(|e| e.ticket), Some(current));
    drop(place);
    assert!(server.is_empty());
    assert!(server.entries().is_empty());
}
