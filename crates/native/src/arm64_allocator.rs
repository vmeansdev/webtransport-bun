//! Keep large endpoint buffers out of glibc's per-thread arenas. A freed
//! 1472 * 64 * 32 byte receive batch can otherwise stay resident across
//! endpoint lifetimes. Do not change malloc settings in the embedding process.
#![expect(
    unsafe_code,
    reason = "the process global allocator: mmap/munmap for the receive batch and the GlobalAlloc impl; each block is one documented operation"
)]
use std::alloc::{GlobalAlloc, Layout, System};
use std::ptr;

pub(super) struct NativeAllocator;

// Only the Quinn UDP receive-batch layout. Fully touched payload buffers
// benefit from glibc reuse. Changing Quinn's geometry safely falls back to
// System and requires repeating the cycle residency measurement.
const BATCH: usize = 1472 * 64 * 32;

fn mapped(layout: Layout) -> bool {
    // All supported Linux arm64 and x64 base pages are at least 4096 bytes.
    layout.size() == BATCH && layout.align() == 1
}

/// # Safety
/// `size` must not be zero.
unsafe fn map(size: usize) -> *mut u8 {
    // SAFETY: private anonymous pages have no external owner or file offset.
    let p = unsafe {
        libc::mmap(
            ptr::null_mut(),
            size,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    if p == libc::MAP_FAILED {
        return ptr::null_mut();
    }
    if p.is_null() {
        // A mapping at address zero cannot be returned by GlobalAlloc.
        // SAFETY: exactly the mapping created above, which nobody else has seen.
        unsafe {
            libc::munmap(p, size);
        }
        return ptr::null_mut();
    }
    p.cast()
}

/// Move an allocation between the two routes.
///
/// # Safety
/// As for [`GlobalAlloc::realloc`]: `p` is live in `allocator` with layout
/// `old`, and `size` is not zero.
unsafe fn resize<A: GlobalAlloc>(allocator: &A, p: *mut u8, old: Layout, size: usize) -> *mut u8 {
    let Ok(new) = Layout::from_size_align(size, old.align()) else {
        return ptr::null_mut();
    };
    // SAFETY: `new` has the caller's non-zero `size` and a valid alignment.
    let q = unsafe { allocator.alloc(new) };
    if q.is_null() {
        // Keep ownership with the caller on failure.
        return q;
    }
    // SAFETY: GlobalAlloc::realloc guarantees the old allocation is live for
    // `old.size()` bytes and `q` was just allocated for `size`, so both ranges
    // hold the copied prefix and are disjoint.
    unsafe { ptr::copy_nonoverlapping(p, q, old.size().min(size)) };
    // SAFETY: `p` is live in `allocator` with layout `old`, and nothing reads
    // it after the copy.
    unsafe { allocator.dealloc(p, old) };
    q
}

// SAFETY: the original layout uniquely selects the deallocator. Never fall
// back to System on mmap failure. Neither path uses Rust heap bookkeeping.
unsafe impl GlobalAlloc for NativeAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if mapped(layout) {
            // SAFETY: a mapped layout is BATCH bytes, not zero.
            unsafe { map(layout.size()) }
        } else {
            // SAFETY: the caller's contract is System's.
            unsafe { System.alloc(layout) }
        }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // Anonymous mappings are zero-filled by the kernel.
        if mapped(layout) {
            // SAFETY: a mapped layout is BATCH bytes, not zero.
            unsafe { map(layout.size()) }
        } else {
            // SAFETY: the caller's contract is System's.
            unsafe { System.alloc_zeroed(layout) }
        }
    }

    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        if mapped(layout) {
            // SAFETY: the same layout chose `map`, so `p` is one whole mapping.
            unsafe {
                libc::munmap(p.cast(), layout.size());
            }
        } else {
            // SAFETY: the same layout chose System for this allocation.
            unsafe {
                System.dealloc(p, layout);
            }
        }
    }

    unsafe fn realloc(&self, p: *mut u8, old: Layout, size: usize) -> *mut u8 {
        if !mapped(old) && (size != BATCH || old.align() != 1) {
            // SAFETY: System owns `p`, and the new layout routes to System too.
            return unsafe { System.realloc(p, old, size) };
        }
        // SAFETY: the caller's contract is the one `resize` asks for.
        unsafe { resize(self, p, old, size) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn layout(size: usize, align: usize) -> Layout {
        Layout::from_size_align(size, align).unwrap()
    }
    fn pattern(i: usize, seed: usize) -> u8 {
        ((i.wrapping_mul(73) ^ (i >> 8) ^ seed) & 255) as u8
    }
    /// # Safety
    /// `p` is valid for `len` byte writes.
    unsafe fn fill(p: *mut u8, len: usize, seed: usize) {
        let src: Vec<u8> = (0..len).map(|i| pattern(i, seed)).collect();
        // SAFETY: the caller's contract; `src` is a separate local buffer.
        unsafe { ptr::copy_nonoverlapping(src.as_ptr(), p, len) };
    }
    fn holds(bytes: &[u8], seed: usize) -> bool {
        bytes
            .iter()
            .enumerate()
            .all(|(i, &b)| b == pattern(i, seed))
    }
    /// # Safety
    /// `p` points at `len` initialised bytes that stay live while the slice is used.
    unsafe fn bytes<'a>(p: *const u8, len: usize) -> &'a [u8] {
        // SAFETY: the caller's contract.
        unsafe { std::slice::from_raw_parts(p, len) }
    }
    // Keep the actual mmap boundary, but compare the whole extent using
    // slice equality instead of interpreting millions of iterator steps.
    #[cfg(miri)]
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

    #[cfg(miri)]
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

    #[test]
    fn allocation_routes_preserve_alignment_and_zero_the_whole_extent() {
        // Independent contract dimensions, not the allocator's BATCH constant.
        const EXPECTED_BATCH: usize = 1472 * 64 * 32;
        for size in [EXPECTED_BATCH - 1, EXPECTED_BATCH, EXPECTED_BATCH + 1] {
            for align in [1, 4096, 8192] {
                let l = layout(size, align);
                assert_eq!(
                    mapped(l),
                    size == EXPECTED_BATCH && align == 1,
                    "only exact receive layout maps"
                );
                // SAFETY: `l` has a non-zero size.
                let p = unsafe { NativeAllocator.alloc_zeroed(l) };
                assert!(!p.is_null());
                assert!(p.addr().is_multiple_of(align));
                // SAFETY: `p` holds `size` zeroed bytes until the dealloc below.
                assert!(unsafe { bytes(p, size) }.iter().all(|&b| b == 0));
                // SAFETY: `p` was allocated with `l` and is not used again.
                unsafe { NativeAllocator.dealloc(p, l) };
            }
        }
    }

    #[test]
    fn realloc_keeps_the_common_prefix_across_routes() {
        for align in [1, 16, 8192] {
            for (a, b) in [
                (16, 32),
                (32, BATCH),
                (BATCH, BATCH + 3),
                (BATCH + 3, BATCH),
                (BATCH, 31),
                (BATCH, BATCH),
            ] {
                // SAFETY: `a` is not zero.
                let p = unsafe { NativeAllocator.alloc(layout(a, align)) };
                assert!(!p.is_null());
                // SAFETY: `p` is a fresh allocation of `a` bytes, ours until realloc.
                unsafe { fill(p, a, 0xad) };
                // SAFETY: `p` is live with layout (a, align), and `b` is not zero.
                let q = unsafe { NativeAllocator.realloc(p, layout(a, align), b) };
                assert!(!q.is_null());
                assert!(q.addr().is_multiple_of(align));
                assert!(
                    // SAFETY: realloc kept the first min(a, b) bytes initialised at `q`.
                    holds(unsafe { bytes(q, a.min(b)) }, 0xad),
                    "resize preserves indexed common prefix"
                );
                // SAFETY: `q` is live with layout (b, align) and not used again.
                unsafe { NativeAllocator.dealloc(q, layout(b, align)) };
            }
        }
    }

    #[test]
    fn failed_replacement_preserves_the_original_allocation() {
        // The fixture records deallocation without freeing the live allocation.
        // The owning NativeAllocator releases it once after the assertions.
        struct Fail {
            allocs: std::cell::Cell<usize>,
            frees: std::cell::Cell<usize>,
        }
        // SAFETY: `alloc` always reports failure and `dealloc` frees nothing.
        unsafe impl GlobalAlloc for Fail {
            unsafe fn alloc(&self, _: Layout) -> *mut u8 {
                self.allocs.set(self.allocs.get() + 1);
                ptr::null_mut()
            }
            unsafe fn dealloc(&self, _: *mut u8, _: Layout) {
                self.frees.set(self.frees.get() + 1);
            }
        }
        let fail = Fail {
            allocs: 0.into(),
            frees: 0.into(),
        };
        let l = layout(BATCH, 1);
        // SAFETY: BATCH is not zero.
        let p = unsafe { NativeAllocator.alloc(l) };
        assert!(!p.is_null());
        // SAFETY: `p` is a fresh allocation of BATCH bytes, ours until the dealloc.
        unsafe { fill(p, BATCH, 7) };
        assert!(
            // SAFETY: `p` is live in NativeAllocator with layout `l`.
            unsafe { resize(&fail, p, l, BATCH + 1) }.is_null(),
            "failed resize returns null"
        );
        assert_eq!(fail.allocs.get(), 1, "one replacement attempt");
        assert_eq!(fail.frees.get(), 0, "failure retains original ownership");
        assert!(
            // SAFETY: the failed resize left all BATCH bytes in place.
            holds(unsafe { bytes(p, BATCH) }, 7),
            "failed resize preserves indexed source"
        );
        // SAFETY: `p` was allocated with `l` and is not used again.
        unsafe { NativeAllocator.dealloc(p, l) };
    }

    #[test]
    fn mapped_region_is_unmapped_on_free() {
        const CHILD: &str = "WT_TEST_ARM64_MAPPING";
        if std::env::var_os(CHILD).is_none() {
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command.arg("--test-threads=1").env(CHILD, "1");
            crate::lib_tests::run_exact_child(
                command,
                std::thread::current().name().unwrap(),
                std::time::Duration::from_secs(10),
            )
            .unwrap_or_else(|e| panic!("mapping release: {e}"));
            return;
        }
        let l = layout(BATCH, 1);
        // SAFETY: BATCH is not zero.
        let p = unsafe { NativeAllocator.alloc(l) };
        assert!(!p.is_null());
        // Sample page starts using the running kernel's actual page size.
        // SAFETY: sysconf only reads a system constant.
        let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        assert!(page_size > 0, "valid kernel page size");
        let page_size = page_size as usize;
        assert!(page_size <= BATCH / 2, "distinct sample pages");
        // Addresses only, never dereferenced, so they stay meaningful after the unmap.
        let pages = [0, BATCH / 2, BATCH - 1].map(|at| p.wrapping_add(at / page_size * page_size));
        let mincore = |page: *mut u8| {
            let mut residency = 0;
            // SAFETY: mincore only reports on the page at `page` and writes one byte.
            let result = unsafe { libc::mincore(page.cast(), 1, &mut residency) };
            (result, std::io::Error::last_os_error().raw_os_error())
        };
        for page in pages {
            assert_eq!(mincore(page).0, 0, "sample page mapped before free");
        }
        // SAFETY: `p` was allocated with `l` and is not dereferenced again.
        unsafe { NativeAllocator.dealloc(p, l) };
        for page in pages {
            let (result, errno) = mincore(page);
            assert_eq!(result, -1, "sample page unmapped after free");
            assert_eq!(errno, Some(libc::ENOMEM), "unmapped sample reports ENOMEM");
        }
    }
}
