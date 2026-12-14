use super::*;
use crate::alloc_counter::measure;

/// The refactor's claim, asserted: moving a payload from either arm into
/// (and back out of) `PayloadBuffer` performs zero heap allocations. The
/// only copy a payload pays is the napi arraybuffer at the JS boundary.
#[test]
fn payload_buffer_conversions_do_not_allocate() {
    let owned_src = vec![7u8; 1150];
    let shared_src = bytes::Bytes::from(vec![9u8; 1150]);

    let ((), owned_allocs) = measure(|| {
        let pb = PayloadBuffer::from(owned_src);
        assert_eq!(pb.as_ref().len(), 1150);
        let b = pb.into_bytes();
        assert_eq!(b.len(), 1150);
        drop(b);
    });
    assert_eq!(owned_allocs, 0, "Owned round-trip must be moves only");

    // First share of a Vec-backed `Bytes` promotes it to its Arc-shared
    // form — one control-block allocation, surfaced by this very harness.
    // Promote outside the measured window; steady state is what the hot
    // path sees, and it must be allocation-free.
    let shared_src = shared_src.slice(..);
    let ((), shared_allocs) = measure(|| {
        let pb = PayloadBuffer::from(shared_src.slice(..));
        assert_eq!(pb.as_ref().len(), 1150);
        let b = pb.into_bytes();
        assert_eq!(b.len(), 1150);
        drop(b);
    });
    assert_eq!(
        shared_allocs, 0,
        "Shared round-trip must be refcount bumps only"
    );
}

/// Measure the Bytes slicing primitive in isolation. This does not cover
/// allocation by DatagramSlot::take or the transport's payload accessor.
#[test]
fn shared_bytes_slicing_has_no_steady_state_allocation() {
    let backing = bytes::Bytes::from(vec![3u8; 1500]);
    let ((), first) = measure(|| {
        drop(backing.slice(350..));
    });
    // One-time promotion of the Vec-backed buffer to Arc-shared form;
    // amortized once per received parent datagram, not per payload.
    assert!(first <= 1, "first slice may only pay the Arc promotion");
    let ((), steady) = measure(|| {
        let payload = backing.slice(350..);
        assert_eq!(payload.len(), 1150);
        drop(payload);
    });
    assert_eq!(
        steady, 0,
        "steady-state Bytes::slice must be a refcount bump"
    );
}

#[test]
fn finalization_only_dispatches_a_present_ownership_hint() {
    let mut observed = Vec::new();
    accounting::with_finalize_hint(ptr::null_mut(), |p| observed.push(p));
    assert!(observed.is_empty(), "null hint must not release ownership");
    let mut token = 7u8;
    let hint = std::ptr::from_mut(&mut token).cast::<c_void>();
    accounting::with_finalize_hint(hint, |p| observed.push(p));
    assert_eq!(observed, [hint]);
}

#[test]
fn only_external_buffer_refusal_selects_the_copy_path() {
    use accounting::{external_disposition, ExternalDisposition};
    assert_eq!(
        external_disposition(sys::Status::napi_no_external_buffers_allowed),
        ExternalDisposition::Copy,
        "external buffer refusal must select the copy fallback"
    );
    assert_eq!(
        external_disposition(sys::Status::napi_generic_failure),
        ExternalDisposition::Reject
    );
}

#[test]
fn only_success_transfers_the_external_buffer_to_the_finalizer() {
    use accounting::{external_disposition, ExternalDisposition};
    assert_eq!(
        external_disposition(sys::Status::napi_ok),
        ExternalDisposition::Transfer,
        "only successful creation transfers ownership"
    );
    assert_eq!(
        external_disposition(sys::Status::napi_invalid_arg),
        ExternalDisposition::Reject
    );
}
