//! Keep large endpoint buffers out of glibc's per-thread arenas. A freed
//! 1472 * 64 * 32 byte receive batch can otherwise stay resident across
//! endpoint lifetimes. Do not change malloc settings in the embedding process.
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
        unsafe {
            libc::munmap(p, size);
        }
        return ptr::null_mut();
    }
    p.cast()
}

unsafe fn resize<A: GlobalAlloc>(allocator: &A, p: *mut u8, old: Layout, size: usize) -> *mut u8 {
    let Ok(new) = Layout::from_size_align(size, old.align()) else {
        return ptr::null_mut();
    };
    // SAFETY: GlobalAlloc::realloc guarantees the old allocation is live.
    // Keep ownership with the caller on failure. Both ranges are disjoint.
    unsafe {
        let q = allocator.alloc(new);
        if !q.is_null() {
            ptr::copy_nonoverlapping(p, q, old.size().min(size));
            allocator.dealloc(p, old);
        }
        q
    }
}

// SAFETY: the original layout uniquely selects the deallocator. Never fall
// back to System on mmap failure. Neither path uses Rust heap bookkeeping.
unsafe impl GlobalAlloc for NativeAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if mapped(layout) {
            unsafe { map(layout.size()) }
        } else {
            unsafe { System.alloc(layout) }
        }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // Anonymous mappings are zero-filled by the kernel.
        if mapped(layout) {
            unsafe { map(layout.size()) }
        } else {
            unsafe { System.alloc_zeroed(layout) }
        }
    }

    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        if mapped(layout) {
            unsafe {
                libc::munmap(p.cast(), layout.size());
            }
        } else {
            unsafe {
                System.dealloc(p, layout);
            }
        }
    }

    unsafe fn realloc(&self, p: *mut u8, old: Layout, size: usize) -> *mut u8 {
        if !mapped(old) && (size != BATCH || old.align() != 1) {
            return unsafe { System.realloc(p, old, size) };
        }
        unsafe { resize(self, p, old, size) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn layout(size: usize, align: usize) -> Layout {
        Layout::from_size_align(size, align).unwrap()
    }
    #[test]
    fn allocation_routes_preserve_alignment_and_zero_the_whole_extent() {
        for size in [BATCH - 1, BATCH, BATCH + 1] {
            for align in [1, 4096, 8192] {
                let l = layout(size, align);
                assert_eq!(mapped(l), size == BATCH && align == 1);
                unsafe {
                    let p = NativeAllocator.alloc_zeroed(l);
                    assert!(!p.is_null());
                    assert!(p.addr().is_multiple_of(align));
                    assert!(std::slice::from_raw_parts(p, size).iter().all(|&b| b == 0));
                    NativeAllocator.dealloc(p, l);
                }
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
                unsafe {
                    let p = NativeAllocator.alloc(layout(a, align));
                    assert!(!p.is_null());
                    std::slice::from_raw_parts_mut(p, a).fill(0xad);
                    let q = NativeAllocator.realloc(p, layout(a, align), b);
                    assert!(!q.is_null());
                    assert!(q.addr().is_multiple_of(align));
                    assert!(std::slice::from_raw_parts(q, a.min(b))
                        .iter()
                        .all(|&v| v == 0xad));
                    NativeAllocator.dealloc(q, layout(b, align));
                }
            }
        }
    }

    #[test]
    fn failed_replacement_preserves_the_original_allocation() {
        struct Fail;
        unsafe impl GlobalAlloc for Fail {
            unsafe fn alloc(&self, _: Layout) -> *mut u8 {
                ptr::null_mut()
            }
            unsafe fn dealloc(&self, _: *mut u8, _: Layout) {
                std::process::abort()
            }
        }
        let l = layout(BATCH, 1);
        unsafe {
            let p = NativeAllocator.alloc(l);
            assert!(!p.is_null());
            std::slice::from_raw_parts_mut(p, BATCH).fill(7);
            assert!(resize(&Fail, p, l, BATCH + 1).is_null());
            assert!(std::slice::from_raw_parts(p, BATCH).iter().all(|&v| v == 7));
            NativeAllocator.dealloc(p, l);
        }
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
        unsafe {
            let p = NativeAllocator.alloc(l);
            assert!(!p.is_null());
            let mut residency = 0;
            let last = p.add(BATCH - 65536).cast();
            assert_eq!(libc::mincore(last, 1, &mut residency), 0);
            NativeAllocator.dealloc(p, l);
            assert_eq!(libc::mincore(last, 1, &mut residency), -1);
            assert_eq!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::ENOMEM)
            );
        }
    }
}
