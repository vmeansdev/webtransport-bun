"""Run each decision only on a host that exercises its platform branch."""

CORE = "crates/core/src/"
NATIVE = "crates/native/src/"
OPTIONS = NATIVE + "options_json/server.rs"
STEERING = "options_json::server::tests::steering_requires_both_reuse_port_and_quic_lb_during_native_parsing"

LINUX = frozenset({389, 390, 535})
WINDOWS = frozenset({252, 393})

TARGETS = {
    252: (NATIVE + "native_memory.rs", None, 'crate::process::knob("WEBTRANSPORT_DISABLE_ALLOCATOR_RELIEF").as_deref() == Some("1")'),
    389: (OPTIONS, "if reuse_port {", "reuse_port"),
    390: (CORE + "server_config.rs", "if self.quic_lb.is_none() {", "self.quic_lb.is_none()"),
    393: (CORE + "server_spawn.rs", "#[cfg(not(unix))]\n    if sharing == SocketSharing::ReusePort {",
          "sharing == SocketSharing::ReusePort"),
    535: (CORE + "udp_send_batch/linux.rs", None, "pfd.revents & libc::POLLOUT != 0"),
}

RUST = {
    252: ("native_memory::tests::relief_respects_the_disable_control",
          ["left: Disabled", "right: Applied", "allocator relief enabled"]),
    389: (STEERING, ["steering without a socket group"]),
    390: (STEERING, ["complete steering configuration", "requires quicLb"]),
    393: ("server_spawn::tests::unsupported_reuse_port_refuses_only_opted_in_binds",
          ["unsupported reusePort"]),
    # The scripted retry checks its finite poll budget before every poll.
    # An unfiltered readiness suite can hang in a different, unscripted test.
    535: ("udp_send_batch::linux::tests::retry_after_two_blocked_sends_and_interrupted_poll_records_one_interval",
          ["writable readiness ignored"]),
}
