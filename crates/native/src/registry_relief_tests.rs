use super::release_empty_shards;
use dashmap::DashMap;
use once_cell::sync::Lazy;
use std::{
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};

type Registry = Lazy<DashMap<u64, u64>>;
fn registry() -> Registry {
    Lazy::new(|| DashMap::with_capacity_and_shard_amount(2048, 4))
}

#[test]
fn empty_shards_are_released_without_waiting_or_initializing() {
    let (done, finished) = mpsc::sync_channel(1);
    let worker = thread::spawn(move || {
        let map = registry();
        release_empty_shards(&map);
        assert!(Lazy::get(&map).is_none());
        let shards = map.shards();
        assert!(shards.iter().all(|s| s.read().capacity() > 0));
        let held = shards[0].read();
        release_empty_shards(&map);
        assert!(held.capacity() > 0);
        assert!(shards[1..].iter().all(|s| s.read().capacity() == 0));
        drop(held);
        release_empty_shards(&map);
        assert_eq!(map.capacity(), 0);
        for id in 1..=3 {
            map.insert(id, 17);
            let capacity = map.capacity();
            release_empty_shards(&map);
            assert_eq!(map.capacity(), capacity);
            assert_eq!(map.remove(&id), Some((id, 17)));
            release_empty_shards(&map);
            assert_eq!(map.capacity(), 0);
        }
        done.send(()).unwrap();
    });
    finished.recv_timeout(Duration::from_secs(5)).unwrap();
    worker.join().unwrap();
}

#[test]
fn concurrent_relief_preserves_live_entries() {
    let map = Arc::new(registry());
    map.insert(0, 91);
    let (done, finished) = mpsc::channel();
    let workers: Vec<_> = (0..4)
        .map(|id| {
            let map = Arc::clone(&map);
            let done = done.clone();
            thread::spawn(move || {
                for value in 0..2048 {
                    if id == 0 {
                        release_empty_shards(&map);
                    } else {
                        assert_eq!(map.insert(id, value), None);
                        assert_eq!(map.get(&id).map(|v| *v), Some(value));
                        assert_eq!(map.remove(&id), Some((id, value)));
                    }
                    assert_eq!(map.get(&0).map(|v| *v), Some(91));
                }
                done.send(()).unwrap();
            })
        })
        .collect();
    drop(done);
    for _ in &workers {
        finished.recv_timeout(Duration::from_secs(5)).unwrap();
    }
    for worker in workers {
        worker.join().unwrap();
    }
    assert_eq!(map.len(), 1);
    assert_eq!(map.remove(&0), Some((0, 91)));
    release_empty_shards(&map);
    assert_eq!(map.capacity(), 0);
}

#[test]
fn concurrent_relief_preserves_live_entries_safety() {
    let map = registry();
    map.insert(0, 91);
    let start = std::sync::Barrier::new(4);
    thread::scope(|scope| {
        for id in 0..4 {
            let map = &map;
            let start = &start;
            scope.spawn(move || {
                start.wait();
                for value in 0..8 {
                    if id == 0 {
                        release_empty_shards(map);
                    } else {
                        assert_eq!(map.insert(id, value), None);
                        assert_eq!(map.get(&id).map(|v| *v), Some(value));
                        assert_eq!(map.remove(&id), Some((id, value)));
                    }
                    assert_eq!(map.get(&0).map(|v| *v), Some(91));
                }
            });
        }
    });
    assert_eq!(map.len(), 1);
    assert_eq!(map.remove(&0), Some((0, 91)));
    release_empty_shards(&map);
    assert_eq!(map.capacity(), 0);
}
