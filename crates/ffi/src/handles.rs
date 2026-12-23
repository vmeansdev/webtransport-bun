//! The process-wide table behind every handle. A handle is a number: the
//! entry's place and the generation it was filled in, so one that was released
//! is told apart from whatever took its place.

use crate::fault::{Fault, WT_E_INVALID_HANDLE};
use parking_lot::RwLock;
use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

pub(crate) type Object = Arc<dyn Any + Send + Sync>;

const SHARDS: usize = 64;

struct Entry {
    generation: u32,
    object: Option<Object>,
}

struct Shard {
    entries: Vec<Entry>,
    free: Vec<u32>,
}

static TABLE: [RwLock<Shard>; SHARDS] = [const {
    RwLock::new(Shard {
        entries: Vec::new(),
        free: Vec::new(),
    })
}; SHARDS];

fn split(handle: u64) -> (&'static RwLock<Shard>, usize, u32) {
    let place = (handle & u64::from(u32::MAX)) as usize;
    let generation = (handle >> 32) as u32;
    (&TABLE[place % SHARDS], place / SHARDS, generation)
}

/// Gives `object` a handle, which is never 0.
pub(crate) fn insert(object: Object) -> u64 {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let shard = NEXT.fetch_add(1, Ordering::Relaxed) % SHARDS;
    let mut entries = TABLE[shard].write();
    let index = entries.free.pop().unwrap_or_else(|| {
        entries.entries.push(Entry {
            generation: 1,
            object: None,
        });
        entries.entries.len() as u32 - 1
    });
    let entry = &mut entries.entries[index as usize];
    entry.object = Some(object);
    (u64::from(entry.generation) << 32) | (u64::from(index) * SHARDS as u64 + shard as u64)
}

fn stale() -> Fault {
    Fault::bare(WT_E_INVALID_HANDLE)
}

/// The object behind a handle, kept alive for the caller even if another
/// thread releases the handle meanwhile.
pub(crate) fn get<T: Any + Send + Sync>(handle: u64) -> Result<Arc<T>, Fault> {
    let (shard, index, generation) = split(handle);
    let shard = shard.read();
    let entry = shard.entries.get(index).ok_or_else(stale)?;
    let object = match &entry.object {
        Some(object) if entry.generation == generation => Arc::clone(object),
        _ => return Err(stale()),
    };
    drop(shard);
    object.downcast().map_err(|_| stale())
}

/// Takes a handle of kind `T` out of the table. Releasing 0 is a no-op for
/// callers, so they check for it first.
pub(crate) fn take<T: Any + Send + Sync>(handle: u64) -> Result<Arc<T>, Fault> {
    let (shard, index, generation) = split(handle);
    let mut shard = shard.write();
    let entry = shard.entries.get_mut(index).ok_or_else(stale)?;
    let right = entry
        .object
        .as_ref()
        .is_some_and(|object| (**object).is::<T>());
    if !right || entry.generation != generation {
        return Err(stale());
    }
    let object = entry.object.take().ok_or_else(stale)?;
    // A place whose generations ran out is not used again.
    if let Some(next) = entry.generation.checked_add(1) {
        entry.generation = next;
        shard.free.push(index as u32);
    }
    drop(shard);
    object.downcast().map_err(|_| stale())
}

/// Releases a handle of kind `T`. The object goes once no call uses it.
pub(crate) fn release<T: Any + Send + Sync>(handle: u64) -> Result<(), Fault> {
    if handle == 0 {
        return Ok(());
    }
    take::<T>(handle).map(drop)
}

#[cfg(test)]
#[path = "handles_tests.rs"]
mod tests;
