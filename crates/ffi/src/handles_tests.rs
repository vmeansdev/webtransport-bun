use super::*;
use std::sync::atomic::AtomicBool;

struct Noted(Arc<AtomicBool>);

impl Drop for Noted {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[test]
fn a_released_handle_stays_invalid_when_its_place_is_reused() {
    let first = insert(Arc::new(1u8));
    assert_ne!(first, 0);
    assert_eq!(*get::<u8>(first).unwrap(), 1);
    release::<u8>(first).unwrap();
    assert_eq!(get::<u8>(first).unwrap_err().status, WT_E_INVALID_HANDLE);
    assert_eq!(
        release::<u8>(first).unwrap_err().status,
        WT_E_INVALID_HANDLE
    );
    let later: Vec<_> = (0..4 * SHARDS).map(|_| insert(Arc::new(2u8))).collect();
    let place = |handle: u64| handle as u32;
    assert!(later.iter().any(|h| place(*h) == place(first)), "reused");
    assert!(get::<u8>(first).is_err());
    for handle in later {
        release::<u8>(handle).unwrap();
    }
}

#[test]
fn a_handle_of_another_kind_is_refused_and_kept() {
    let handle = insert(Arc::new(7u16));
    assert_eq!(get::<u32>(handle).unwrap_err().status, WT_E_INVALID_HANDLE);
    assert_eq!(
        release::<u32>(handle).unwrap_err().status,
        WT_E_INVALID_HANDLE
    );
    assert_eq!(*get::<u16>(handle).unwrap(), 7);
    release::<u16>(handle).unwrap();
}

#[test]
fn an_object_in_use_outlives_its_release() {
    let gone = Arc::new(AtomicBool::new(false));
    let handle = insert(Arc::new(Noted(Arc::clone(&gone))));
    let used = get::<Noted>(handle).unwrap();
    release::<Noted>(handle).unwrap();
    assert!(!gone.load(Ordering::SeqCst));
    drop(used);
    assert!(gone.load(Ordering::SeqCst));
}

#[test]
fn numbers_that_were_never_handles_are_refused() {
    assert!(release::<u8>(0).is_ok(), "releasing nothing is fine");
    for made_up in [1, u64::from(u32::MAX), u64::MAX, 1 << 32] {
        assert!(get::<Noted>(made_up).is_err());
    }
}
