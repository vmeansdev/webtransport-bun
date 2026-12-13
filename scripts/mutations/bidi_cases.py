"""Finite state observations for idle send, reset and pacer retirement."""

TARGETS = {
    82: ("crates/native/src/client_stream/bidi_lifecycle.rs", None,
         "matches!(opened, napi::bindgen_prelude::Either::A(_))"),
    91: ("crates/native/src/client_stream/bidi_write.rs", None,
         "self.ensure_write_tx().is_ok()"),
    231: ("crates/native/src/egress_pacer/worker.rs", None,
          "timeout && queue.jobs.is_empty()"),
}

RUST = {
    82: ("client_stream::client_stream_tests::only_a_successful_sink_handoff_arms_the_idle_send_watch",
         ["refused sink leaves the reader in charge"]),
    91: ("client_stream::client_stream_tests::reset_signals_a_parked_bidi_bridge_without_queue_space",
         ["reset must signal the parked bridge immediately"]),
    231: ("egress_pacer::worker::lifecycle_tests::idle_retirement_requires_an_expired_wait_and_an_empty_queue",
          ["empty worker retires on timeout"]),
}
