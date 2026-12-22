//! Giving back the memory of a registry that has emptied.

pub(crate) fn release_empty_shards<K: Eq + std::hash::Hash, V>(map: &dashmap::DashMap<K, V>) {
    for shard in map.shards() {
        // Check and replace under the same guard. Skip busy shards even if
        // the calling thread itself owns a read guard.
        if let Some(mut table) = shard.try_write()
            && table.is_empty()
            && table.capacity() != 0
        {
            *table = Default::default();
        }
    }
}

#[cfg(test)]
#[path = "shards_tests.rs"]
mod tests;
