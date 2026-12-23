//! What crosses the boundary as a pointer, turned into Rust once, here.

use crate::fault::{Fault, WT_E_INVALID_ARGUMENT};
use std::mem::MaybeUninit;

/// Where a call writes a result. C passes a pointer to its own memory, which
/// need not hold a value yet; null is `None`.
pub type Out<'a, T> = Option<&'a mut MaybeUninit<T>>;

/// Refuses a null result pointer. Ask before the call has any effect.
pub(crate) fn required<'a, T>(out: Out<'a, T>) -> Result<&'a mut MaybeUninit<T>, Fault> {
    out.ok_or_else(|| Fault::new(WT_E_INVALID_ARGUMENT, "a result pointer is null"))
}

/// The bytes a caller lends for one call.
///
/// # Safety
/// `data` holds `len` readable bytes that nobody writes during `'a`, or `len`
/// is 0 and `data` is anything.
pub(crate) unsafe fn bytes<'a>(data: *const u8, len: usize) -> Result<&'a [u8], Fault> {
    // SAFETY: the same contract.
    unsafe { array(data, len) }
}

/// [`bytes`] for any element type.
///
/// # Safety
/// `data` holds `len` readable values that nobody writes during `'a`, or `len`
/// is 0 and `data` is anything.
pub(crate) unsafe fn array<'a, T>(data: *const T, len: usize) -> Result<&'a [T], Fault> {
    if len == 0 {
        return Ok(&[]);
    }
    let fits = len
        .checked_mul(size_of::<T>())
        .is_some_and(|size| isize::try_from(size).is_ok());
    if data.is_null() || !data.is_aligned() || !fits {
        return Err(Fault::new(
            WT_E_INVALID_ARGUMENT,
            "a pointer is null, misaligned or has an impossible length",
        ));
    }
    // SAFETY: not null, aligned and small enough, and the caller vouches for
    // the memory behind it.
    Ok(unsafe { std::slice::from_raw_parts(data, len) })
}

/// A UTF-8 string a caller lends for one call.
///
/// # Safety
/// As [`bytes`].
pub(crate) unsafe fn text<'a>(data: *const u8, len: usize) -> Result<&'a str, Fault> {
    // SAFETY: the same contract.
    let bytes = unsafe { bytes(data, len) }?;
    std::str::from_utf8(bytes)
        .map_err(|_| Fault::new(WT_E_INVALID_ARGUMENT, "a string is not UTF-8"))
}

/// A config struct a caller filled in, possibly built against an older header
/// with fewer fields: the missing ones keep `defaults`.
///
/// # Safety
/// `given` points to a struct whose first field is a `u32` with its size, all
/// of it readable. Every byte pattern of the fields after it is a `T`.
pub(crate) unsafe fn config<T: Copy>(given: *const T, mut defaults: T) -> Result<T, Fault> {
    if given.is_null() || !given.is_aligned() {
        return Err(Fault::new(WT_E_INVALID_ARGUMENT, "a config is null"));
    }
    // SAFETY: the caller vouches for the leading size.
    let size = unsafe { given.cast::<u32>().read() } as usize;
    if size < size_of::<u32>() || size > size_of::<T>() {
        return Err(Fault::new(
            WT_E_INVALID_ARGUMENT,
            "struct_size is not one this version knows; fill the struct with its _init function",
        ));
    }
    let to = std::ptr::from_mut(&mut defaults).cast::<u8>();
    // SAFETY: `size` bytes are readable at `given`, as the caller vouches, and
    // no more than `defaults` has. The two cannot overlap.
    unsafe { std::ptr::copy_nonoverlapping(given.cast::<u8>(), to, size) };
    Ok(defaults)
}

/// Fills a result struct of `size` bytes, which an older caller has fewer
/// fields of. What a newer one has more of is zero.
///
/// # Safety
/// `out` is null or has `size` writable bytes.
pub(crate) unsafe fn write_sized<T>(out: *mut T, size: usize, value: T) -> Result<(), Fault> {
    if out.is_null() || !out.is_aligned() || size == 0 {
        return Err(Fault::invalid("a result struct is null or has no size"));
    }
    let known = size.min(size_of::<T>());
    let (from, to) = (std::ptr::from_ref(&value).cast::<u8>(), out.cast::<u8>());
    // SAFETY: `known` bytes exist at both ends, and `value` is ours alone.
    unsafe { std::ptr::copy_nonoverlapping(from, to, known) };
    // SAFETY: within the caller's `size` bytes.
    let rest = unsafe { to.add(known) };
    // SAFETY: as above.
    unsafe { rest.write_bytes(0, size - known) };
    Ok(())
}

/// Copies `text` into a zero-terminated array, cut at a character if long.
pub(crate) fn fixed<const N: usize>(text: &str) -> [u8; N] {
    let mut to = [0; N];
    let cut = text.floor_char_boundary(N - 1);
    to[..cut].copy_from_slice(&text.as_bytes()[..cut]);
    to
}

/// 0 or 1 from C; anything else is refused.
pub(crate) fn flag(value: u8, name: &str) -> Result<bool, Fault> {
    match value {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(Fault::invalid(format!("{name} must be 0 or 1"))),
    }
}

/// Declares exported functions. One without a return type gives `wt_status`
/// and its body a `Result<(), Fault>`; no panic leaves either kind. The header
/// generator reads these declarations, so they hold what C sees.
macro_rules! export {
    ($($(#[doc = $doc:literal])* fn $name:ident($($arg:ident: $type:ty),* $(,)?) $(-> $ret:ty)? $body:block)*) => {
        $($crate::raw::export!(@one [$(#[doc = $doc])*] $name [$($arg: $type),*] [$($ret)?] $body);)*
    };
    (@one [$(#[$doc:meta])*] $name:ident [$($arg:ident: $type:ty),*] [] $body:block) => {
        $(#[$doc])*
        ///
        /// # Safety
        /// Every pointer is what the header says it is.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $name($($arg: $type),*) -> $crate::fault::wt_status {
            $crate::fault::guard(|| $body)
        }
    };
    (@one [$(#[$doc:meta])*] $name:ident [$($arg:ident: $type:ty),*] [$ret:ty] $body:block) => {
        $(#[$doc])*
        ///
        /// # Safety
        /// Every pointer is what the header says it is.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $name($($arg: $type),*) -> $ret {
            $crate::fault::guard_value(|| $body)
        }
    };
}
pub(crate) use export;
