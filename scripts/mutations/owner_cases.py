"""Ownership decisions exercised with local registries, inert tokens and recorded releases."""

ACCOUNTING = "crates/native/src/payload_buffer/accounting.rs"
TARGETS = {
    40: ("crates/native/src/env_teardown.rs", None, "lock(hooked).insert(key)"),
    161: ("crates/native/src/client_stream/sink_open.rs", None, "sink_of(slot).is_none_or(|sink| sink.exited.fired())"),
    260: (ACCOUNTING, None, "hint.is_null()"),
    261: (ACCOUNTING, None, "status == sys::Status::napi_no_external_buffers_allowed"),
    262: (ACCOUNTING, None, "status != sys::Status::napi_ok"),
}

RUST = {
    40: ("client::client_tests::environment_registration_installs_once_and_retries_failed_hooks",
         ["install once per distinct environment"]),
    161: ("client_stream::client_stream_tests::sink_pin_release_requires_producer_exit_even_after_stop",
          ["pin must outlive the producer"]),
    260: ("payload_buffer::alloc_falsifier::finalization_only_dispatches_a_present_ownership_hint",
          ["null hint must not release ownership"]),
    261: ("payload_buffer::alloc_falsifier::only_external_buffer_refusal_selects_the_copy_path",
          ["external buffer refusal must select the copy fallback"]),
    262: ("payload_buffer::alloc_falsifier::only_success_transfers_the_external_buffer_to_the_finalizer",
          ["only successful creation transfers ownership"]),
}
