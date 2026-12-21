//! Bounded cache of pinned client configs, one per pin set.

use std::collections::HashMap;
use std::hash::Hash;

/// Distinct pin sets whose client config is kept, as native caps shared TLS
/// identities (`MAX_SHARED_TLS_IDENTITIES`). Pinned certificates rotate at
/// least every 14 days, so an app that keeps rotating them would otherwise
/// grow the cache forever. Evicting a pin set only costs 0-RTT: a ticket
/// hydrated after the eviction no longer matches the rebuilt config (rustls
/// `compatible_config`), so its next connect is a full handshake.
pub(super) const MAX_PINNED_CLIENT_CONFIGS: usize = 64;

/// Fixed-capacity map that drops the least recently used entry when a new key
/// would exceed the cap; a hit refreshes its entry. The eviction scan is
/// linear: the cap is small and eviction is rare.
pub(super) struct LruMap<K, V> {
    cap: usize,
    tick: u64,
    entries: HashMap<K, (u64, V)>,
}

impl<K: Eq + Hash + Clone, V> LruMap<K, V> {
    pub(super) fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            tick: 0,
            entries: HashMap::new(),
        }
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    fn next_tick(&mut self) -> u64 {
        self.tick += 1;
        self.tick
    }

    pub(super) fn get(&mut self, key: &K) -> Option<&V> {
        let tick = self.next_tick();
        self.entries.get_mut(key).map(|(used, value)| {
            *used = tick;
            &*value
        })
    }

    /// The entry for `key`, inserting `value` only if there is none, so the
    /// first config built for a pin set stays the shared one.
    pub(super) fn get_or_insert(&mut self, key: K, value: V) -> &V {
        let tick = self.next_tick();
        if !self.entries.contains_key(&key) && self.entries.len() >= self.cap {
            let victim = self
                .entries
                .iter()
                .min_by_key(|(_, (used, _))| *used)
                .map(|(k, _)| k.clone());
            if let Some(victim) = victim {
                self.entries.remove(&victim);
            }
        }
        let (used, value) = self.entries.entry(key).or_insert((tick, value));
        *used = tick;
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pins(i: u8) -> Vec<[u8; 32]> {
        vec![[i; 32]]
    }

    #[test]
    fn the_cache_keeps_only_the_most_recent_pin_sets() {
        let mut cache = LruMap::new(MAX_PINNED_CLIENT_CONFIGS);
        for i in 0..=64u8 {
            cache.get_or_insert(pins(i), u32::from(i));
        }
        assert_eq!(
            cache.len(),
            MAX_PINNED_CLIENT_CONFIGS,
            "65 pin sets must leave the cap"
        );
        assert_eq!(cache.get(&pins(64)), Some(&64), "the newest must survive");
        assert_eq!(cache.get(&pins(0)), None, "the oldest must be evicted");
    }

    #[test]
    fn a_hit_refreshes_its_pin_set_and_keeps_the_first_config() {
        let mut cache = LruMap::new(MAX_PINNED_CLIENT_CONFIGS);
        for i in 0..64u8 {
            cache.get_or_insert(pins(i), u32::from(i));
        }
        assert_eq!(cache.get(&pins(0)), Some(&0));
        assert_eq!(
            cache.get_or_insert(pins(1), 100),
            &1,
            "a racing build must not replace the shared config"
        );
        cache.get_or_insert(pins(64), 64);
        assert_eq!(
            cache.get(&pins(0)),
            Some(&0),
            "a recently used pin set must survive eviction"
        );
        assert_eq!(cache.get(&pins(1)), Some(&1));
        assert_eq!(cache.get(&pins(2)), None, "the least recently used goes");
    }
}
