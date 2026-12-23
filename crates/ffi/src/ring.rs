//! The bounded completion queue, without C types or a runtime. The slot a
//! submit reserves is the operation: it goes free, reserved, running, done and
//! free again, and each step is made once, under the slot's lock.

mod operation;

use crate::sync::{AtomicU8, Condvar, Mutex, RwLock, wait};
pub(crate) use operation::Reservation;
use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

/// The most completions one wait hands over.
pub(crate) const MOST_AT_ONCE: usize = 64;

type Task<T> = Pin<Box<dyn Future<Output = T> + Send>>;
/// Tells an event loop that the queue is no longer empty.
pub(crate) type Wake = Box<dyn Fn() + Send + Sync>;

/// Why an operation ended without its own result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ending {
    Cancelled = 1,
    QueueClosed = 2,
    EngineStopped = 3,
}

impl Ending {
    fn from_u8(value: u8) -> Option<Self> {
        [Self::Cancelled, Self::QueueClosed, Self::EngineStopped]
            .into_iter()
            .find(|ending| *ending as u8 == value)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    Full,
    Ended(Ending),
}

enum State<T> {
    /// Free or reserved.
    Idle,
    Running {
        task: Task<T>,
        /// The runtime task that polls it, once it has one.
        driver: Option<Waker>,
    },
    Done(T),
}

struct Slot<T> {
    generation: u32,
    user: u64,
    state: State<T>,
}

struct Ready {
    places: VecDeque<u32>,
    waiters: u32,
}

pub(crate) struct Ring<T> {
    slots: Box<[Mutex<Slot<T>>]>,
    free: Mutex<Vec<u32>>,
    ready: Mutex<Ready>,
    filled: Condvar,
    /// 0, or the `Ending` that refuses new operations.
    ended: AtomicU8,
    /// The value an operation ends with instead of its own.
    ending: fn(Ending) -> T,
    wake: RwLock<Option<Wake>>,
}

/// One operation that is over.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Finished<T> {
    pub(crate) op: u64,
    pub(crate) user: u64,
    pub(crate) value: T,
}

fn op_id(place: u32, generation: u32) -> u64 {
    (u64::from(generation) << 32) | u64::from(place)
}

impl<T: Send + 'static> Ring<T> {
    pub(crate) fn new(capacity: u32, ending: fn(Ending) -> T, wake: Option<Wake>) -> Arc<Self> {
        let idle = |_| {
            Mutex::new(Slot {
                generation: 1,
                user: 0,
                state: State::Idle,
            })
        };
        Arc::new(Self {
            slots: (0..capacity).map(idle).collect(),
            free: Mutex::new((0..capacity).rev().collect()),
            ready: Mutex::new(Ready {
                places: VecDeque::with_capacity(capacity as usize),
                waiters: 0,
            }),
            filled: Condvar::new(),
            ended: AtomicU8::new(0),
            ending,
            wake: RwLock::new(wake),
        })
    }

    fn ended(&self) -> Option<Ending> {
        Ending::from_u8(self.ended.load(Ordering::Acquire))
    }

    /// Takes the slot of a new operation, before it has any effect.
    pub(crate) fn reserve(self: &Arc<Self>) -> Result<Reservation<T>, Refused> {
        if let Some(ending) = self.ended() {
            return Err(Refused::Ended(ending));
        }
        let place = self.free.lock().pop().ok_or(Refused::Full)?;
        let generation = self.slots[place as usize].lock().generation;
        Ok(Reservation {
            ring: Arc::clone(self),
            place,
            op: op_id(place, generation),
            started: false,
        })
    }

    fn give_back(&self, places: &[u32]) {
        self.free.lock().extend_from_slice(places);
        // A waiter on an ended queue leaves when the last slot is free. It
        // looks and goes to sleep under this lock, so it cannot miss this.
        if self.ended().is_some() {
            drop(self.ready.lock());
            self.filled.notify_all();
        }
    }

    /// Lets waiters see a finished operation. Holds no lock while it calls out.
    fn post(&self, place: u32) {
        let mut ready = self.ready.lock();
        let was_empty = ready.places.is_empty();
        ready.places.push_back(place);
        let waiting = ready.waiters > 0;
        drop(ready);
        if waiting {
            self.filled.notify_one();
        }
        if was_empty && let Some(wake) = &*self.wake.read() {
            wake();
        }
    }

    /// The slot's lock is held across the poll, which is what decides a race
    /// with a cancel.
    fn poll(&self, op: u64, cx: &mut Context<'_>, driven: bool) -> Poll<()> {
        let place = op as u32;
        let mut slot = self.slots[place as usize].lock();
        if op_id(place, slot.generation) != op {
            return Poll::Ready(());
        }
        let State::Running { task, driver } = &mut slot.state else {
            return Poll::Ready(());
        };
        let Poll::Ready(value) = task.as_mut().poll(cx) else {
            if driven && !driver.as_ref().is_some_and(|w| w.will_wake(cx.waker())) {
                *driver = Some(cx.waker().clone());
            }
            return Poll::Pending;
        };
        let over = std::mem::replace(&mut slot.state, State::Done(value));
        drop(slot);
        drop(over);
        self.post(place);
        Poll::Ready(())
    }

    /// Ends a running operation; false when it is over already.
    pub(crate) fn cancel(&self, op: u64) -> bool {
        self.cancel_with(op, Ending::Cancelled)
    }

    fn cancel_with(&self, op: u64, ending: Ending) -> bool {
        let place = op as u32;
        let Some(slot) = self.slots.get(place as usize) else {
            return false;
        };
        let mut slot = slot.lock();
        let running = matches!(slot.state, State::Running { .. });
        if !running || op_id(place, slot.generation) != op {
            return false;
        }
        let done = State::Done((self.ending)(ending));
        let over = std::mem::replace(&mut slot.state, done);
        drop(slot);
        let driver = match over {
            State::Running { task, driver } => {
                drop(task);
                driver
            }
            State::Idle | State::Done(_) => None,
        };
        self.post(place);
        // The runtime's task only learns that it is over when it runs.
        if let Some(driver) = driver {
            driver.wake();
        }
        true
    }

    /// Refuses new operations and ends the running ones, but for `except`.
    /// The first ending is the one that stays.
    pub(crate) fn end(&self, ending: Ending, except: Option<u64>) {
        let (success, failure) = (Ordering::AcqRel, Ordering::Acquire);
        let _ = self
            .ended
            .compare_exchange(0, ending as u8, success, failure);
        for (place, slot) in self.slots.iter().enumerate() {
            let op = op_id(place as u32, slot.lock().generation);
            if Some(op) != except {
                self.cancel_with(op, ending);
            }
        }
        drop(self.ready.lock());
        self.filled.notify_all();
    }

    /// Stops the wake function and waits for a call of it that is under way.
    pub(crate) fn silence(&self) {
        *self.wake.write() = None;
    }

    /// Hands up to `max`, and [`MOST_AT_ONCE`], finished operations to `take`, waiting for the first
    /// one: not at all for 0 ms, without end for a negative number. `None`
    /// once the queue has ended and will never have another.
    pub(crate) fn wait(
        &self,
        max: usize,
        timeout_ms: i32,
        mut take: impl FnMut(Finished<T>),
    ) -> Option<usize> {
        let timeout = u64::try_from(timeout_ms).ok();
        let deadline = timeout.map(|ms| Instant::now() + Duration::from_millis(ms));
        let mut ready = self.ready.lock();
        let mut late = timeout_ms == 0;
        while ready.places.is_empty() {
            if self.ended().is_some() && self.free.lock().len() == self.slots.len() {
                return None;
            }
            if late {
                return Some(0);
            }
            ready.waiters += 1;
            (ready, late) = wait(&self.filled, ready, deadline);
            ready.waiters -= 1;
        }
        let mut places = [0; MOST_AT_ONCE];
        let count = max.min(MOST_AT_ONCE).min(ready.places.len());
        for (to, place) in places.iter_mut().zip(ready.places.drain(..count)) {
            *to = place;
        }
        drop(ready);
        for &place in &places[..count] {
            let mut slot = self.slots[place as usize].lock();
            let op = op_id(place, slot.generation);
            slot.generation = slot.generation.wrapping_add(1).max(1);
            let user = slot.user;
            let over = std::mem::replace(&mut slot.state, State::Idle);
            drop(slot);
            if let State::Done(value) = over {
                take(Finished { op, user, value });
            }
        }
        self.give_back(&places[..count]);
        Some(count)
    }
}

#[cfg(all(test, feature = "model"))]
#[path = "ring_model_tests.rs"]
mod model_tests;
#[cfg(all(test, not(feature = "model")))]
#[path = "ring_tests.rs"]
mod tests;
