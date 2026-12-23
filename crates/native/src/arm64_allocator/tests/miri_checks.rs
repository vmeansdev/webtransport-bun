use super::*;

// Keep the actual mmap boundary, but compare the whole extent using
// slice equality instead of interpreting millions of iterator steps.
#[test]
fn miri_zeroed_receive_layout() {
    let size = 1472 * 64 * 32;
    let l = layout(size, 1);
    assert!(mapped(l));
    // SAFETY: nonzero layout.
    let p = unsafe { NativeAllocator.alloc_zeroed(l) };
    assert!(!p.is_null());
    assert!(p.addr().is_multiple_of(4096));
    // SAFETY: allocation is live and initialized for the entire layout.
    assert!(unsafe { bytes(p, size) } == vec![0_u8; size].as_slice());
    // SAFETY: same live allocation and layout.
    unsafe { NativeAllocator.dealloc(p, l) };
}

#[test]
fn miri_resize_across_both_routes() {
    let small = layout(31, 1);
    let large = layout(1472 * 64 * 32, 1);
    assert!(!mapped(small) && mapped(large));
    // SAFETY: nonzero layout.
    let p = unsafe { NativeAllocator.alloc(small) };
    assert!(!p.is_null());
    // SAFETY: fresh allocation with small.size() writable bytes.
    unsafe { fill(p, small.size(), 0xad) };
    // SAFETY: live small allocation, valid nonzero destination size.
    let q = unsafe { NativeAllocator.realloc(p, small, large.size()) };
    assert!(!q.is_null());
    // SAFETY: the initialized prefix survived growth.
    assert!(holds(unsafe { bytes(q, small.size()) }, 0xad));
    // SAFETY: live large allocation, valid nonzero destination size.
    let r = unsafe { NativeAllocator.realloc(q, large, small.size()) };
    assert!(!r.is_null());
    // SAFETY: the initialized prefix survived shrinkage.
    assert!(holds(unsafe { bytes(r, small.size()) }, 0xad));
    // SAFETY: same live allocation and layout.
    unsafe { NativeAllocator.dealloc(r, small) };
}
