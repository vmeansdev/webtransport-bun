//! N-API buffer transfer and ToNapiValue for PayloadBuffer.

use super::*;

impl ToNapiValue for PayloadBuffer {
    unsafe fn to_napi_value(env: sys::napi_env, val: Self) -> Result<sys::napi_value> {
        let len = val.as_ref().len();
        match plan_delivery(len, payload_delivery_mode()) {
            PayloadDeliveryPlan::Empty => unsafe { empty_payload_value(env) },
            PayloadDeliveryPlan::EngineOwnedArrayBuffer => unsafe {
                engine_owned_arraybuffer(env, len, |dst| dst.copy_from_slice(val.as_ref()))
            },
            PayloadDeliveryPlan::EngineOwnedBufferCopy => {
                // Escape-hatch path: an engine-allocated copy whose bytes land
                // in JSC aux memory. Collectable, but its allocation never
                // drives the collector — long floods rely on a full GC
                // something else causes.
                let mut ret = ptr::null_mut();
                napi::check_status!(
                    unsafe {
                        sys::napi_create_buffer_copy(
                            env,
                            len,
                            val.as_ref().as_ptr().cast::<c_void>(),
                            ptr::null_mut(),
                            &mut ret,
                        )
                    },
                    "Failed to create payload buffer copy"
                )?;
                Ok(ret)
            }
            // The external handover's finalizer owns a `Vec`; a `Shared`
            // payload above the engine-owned bound falls back to one copy.
            // Unreachable in practice: datagrams sit under the MTU and the
            // in-scope stream chunks under 4 KiB, both far below the bound.
            PayloadDeliveryPlan::ExternalAccounted => unsafe {
                external_payload_to_napi_value(env, val.into_vec(), len)
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// The test end of the same `ExternalMemoryAdjuster` seam production uses,
    /// so the guard under test is the shipped guard.
    #[derive(Default)]
    struct RecordingAdjuster {
        deltas: RefCell<Vec<i64>>,
    }

    impl RecordingAdjuster {
        fn deltas(&self) -> Vec<i64> {
            self.deltas.borrow().clone()
        }
    }

    impl ExternalMemoryAdjuster for RecordingAdjuster {
        fn adjust(&self, delta: i64) {
            self.deltas.borrow_mut().push(delta);
        }
    }

    #[test]
    pub(super) fn empty_payloads_plan_the_engine_owned_empty_buffer_in_either_mode() {
        for mode in [
            PayloadDeliveryMode::ArrayBuffer,
            PayloadDeliveryMode::BufferCopy,
        ] {
            assert_eq!(plan_delivery(0, mode), PayloadDeliveryPlan::Empty);
        }
    }

    #[test]
    pub(super) fn ordinary_payloads_plan_engine_owned_delivery_for_the_resolved_mode() {
        assert_eq!(
            plan_delivery(1, PayloadDeliveryMode::ArrayBuffer),
            PayloadDeliveryPlan::EngineOwnedArrayBuffer
        );
        assert_eq!(
            plan_delivery(1, PayloadDeliveryMode::BufferCopy),
            PayloadDeliveryPlan::EngineOwnedBufferCopy
        );
        // The engine-owned band is inclusive of its bound.
        assert_eq!(
            plan_delivery(ENGINE_OWNED_MAX_BYTES, PayloadDeliveryMode::ArrayBuffer),
            PayloadDeliveryPlan::EngineOwnedArrayBuffer
        );
        assert_eq!(
            plan_delivery(ENGINE_OWNED_MAX_BYTES, PayloadDeliveryMode::BufferCopy),
            PayloadDeliveryPlan::EngineOwnedBufferCopy
        );
    }

    #[test]
    pub(super) fn payloads_past_the_engine_owned_bound_plan_the_accounted_handover() {
        for mode in [
            PayloadDeliveryMode::ArrayBuffer,
            PayloadDeliveryMode::BufferCopy,
        ] {
            assert_eq!(
                plan_delivery(ENGINE_OWNED_MAX_BYTES + 1, mode),
                PayloadDeliveryPlan::ExternalAccounted
            );
        }
    }

    /// Every engine-owned outcome leaves accounting to the engine: an explicit
    /// adjustment there would double-count against the engine's own report.
    #[test]
    pub(super) fn only_the_external_plan_charges_external_memory() {
        assert!(!PayloadDeliveryPlan::Empty.charges_external_memory());
        assert!(!PayloadDeliveryPlan::EngineOwnedArrayBuffer.charges_external_memory());
        assert!(!PayloadDeliveryPlan::EngineOwnedBufferCopy.charges_external_memory());
        assert!(PayloadDeliveryPlan::ExternalAccounted.charges_external_memory());
    }

    /// Classifier-level only: no size in the engine-owned band, in either
    /// mode, is routed to the accounted plan. That the engine-owned arms then
    /// make no adjustment is structural rather than asserted here — the guard
    /// is constructed in exactly one place, `external_payload_to_napi_value`,
    /// which only the `ExternalAccounted` arm calls, and running
    /// `to_napi_value` itself needs a real `napi_env`. The guard's own
    /// behaviour is covered by the three tests below.
    #[test]
    pub(super) fn no_engine_owned_size_is_classified_as_externally_accounted() {
        for mode in [
            PayloadDeliveryMode::ArrayBuffer,
            PayloadDeliveryMode::BufferCopy,
        ] {
            for len in [0usize, 1, 1150, ENGINE_OWNED_MAX_BYTES] {
                let plan = plan_delivery(len, mode);
                assert!(!plan.charges_external_memory(), "{plan:?} for {len} bytes");
            }
        }
    }

    /// Successful handover: exactly one charge stays outstanding, because the
    /// finalizer — not the guard — owns its decrement.
    #[test]
    pub(super) fn a_successful_external_handover_leaves_exactly_one_outstanding_charge() {
        let adjuster = RecordingAdjuster::default();
        let len = ENGINE_OWNED_MAX_BYTES + 4096;
        let guard = ExternalAccountingGuard::charge(&adjuster, len);
        guard.disarm();
        assert_eq!(adjuster.deltas(), vec![len as i64]);
    }

    /// Failed handover: the same single charge, balanced by the guard's own
    /// refund, so a construction failure strands nothing.
    #[test]
    pub(super) fn a_failed_external_handover_balances_its_single_charge() {
        let adjuster = RecordingAdjuster::default();
        let len = ENGINE_OWNED_MAX_BYTES + 4096;
        {
            let _guard = ExternalAccountingGuard::charge(&adjuster, len);
            // Construction fails, or an early `?` unwinds the scope.
        }
        let deltas = adjuster.deltas();
        assert_eq!(deltas, vec![len as i64, -(len as i64)]);
        assert_eq!(deltas.iter().sum::<i64>(), 0);
    }

    /// The guard cannot be disarmed twice or refunded after disarming: `disarm`
    /// consumes it, which is what makes "charge once" a type-level property.
    #[test]
    pub(super) fn a_disarmed_guard_issues_no_further_adjustment() {
        let adjuster = RecordingAdjuster::default();
        ExternalAccountingGuard::charge(&adjuster, 4096).disarm();
        assert_eq!(adjuster.deltas().len(), 1);
    }

    /// The exported diagnostic and the conversion classifier must not be able
    /// to disagree: both read the one resolved mode.
    #[test]
    pub(super) fn the_exported_mode_is_the_mode_the_classifier_uses() {
        let mode = payload_delivery_mode();
        assert_eq!(payload_delivery_mode(), mode, "the decision is a OnceLock");
        assert_eq!(crate::native_payload_delivery_mode(), mode.as_str());
        assert!(matches!(mode.as_str(), "arraybuffer" | "buffer-copy"));

        let expected = match mode {
            PayloadDeliveryMode::ArrayBuffer => PayloadDeliveryPlan::EngineOwnedArrayBuffer,
            PayloadDeliveryMode::BufferCopy => PayloadDeliveryPlan::EngineOwnedBufferCopy,
        };
        assert_eq!(plan_delivery(1150, payload_delivery_mode()), expected);
    }

    #[test]
    pub(super) fn the_exported_engine_owned_bound_is_the_bound_the_classifier_uses() {
        let bound = crate::native_payload_engine_owned_max_bytes() as usize;
        assert_eq!(bound, ENGINE_OWNED_MAX_BYTES);
        assert!(!plan_delivery(bound, payload_delivery_mode()).charges_external_memory());
        assert!(plan_delivery(bound + 1, payload_delivery_mode()).charges_external_memory());
    }
}
