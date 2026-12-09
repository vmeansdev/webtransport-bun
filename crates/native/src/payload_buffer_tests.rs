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

/// `DatagramSlot::take`'s Transport arm returns `Datagram::payload()`,
/// which is `Bytes::slice` of the retained buffer. `Datagram` itself is
/// not constructible outside wtransport, so the arm's allocation-freedom
/// is asserted via the identical operation: slicing a `Bytes` allocates
/// nothing. (Before the refactor this arm paid a full `to_vec` per
/// dequeued datagram.)
#[test]
fn bytes_slicing_the_transport_arm_operation_does_not_allocate() {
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
