use super::*;

#[path = "endpoint_tests/helpers.rs"]
mod helpers;
use helpers::*;

#[path = "endpoint_tests/endpoint_basics.rs"]
mod endpoint_basics;

#[path = "endpoint_tests/budgets_limits.rs"]
mod budgets_limits;

#[path = "endpoint_tests/frames_qpack.rs"]
mod frames_qpack;

#[path = "endpoint_tests/datagrams.rs"]
mod datagrams;

#[path = "endpoint_tests/stream_limits.rs"]
mod stream_limits;

#[path = "endpoint_tests/stream_io.rs"]
mod stream_io;

#[path = "endpoint_tests/connect_server.rs"]
mod connect_server;

#[path = "endpoint_tests/connect_client.rs"]
mod connect_client;

#[path = "endpoint_tests/session_close.rs"]
mod session_close;

#[path = "endpoint_tests/tls_zero_rtt.rs"]
mod tls_zero_rtt;

/// Connections closed by the engine itself (CONNECT deadline, protocol error)
/// and by the peer or the idle timer must leave nothing behind, and report
/// `ConnectionClosed` exactly once.
#[path = "endpoint_tests/reclaim.rs"]
mod reclaim;

#[path = "endpoint_tests/session_lifecycle.rs"]
mod session_lifecycle;

/// The encoder is sized from the peer's SETTINGS, never from the local policy.
#[path = "endpoint_tests/qpack_peer_settings.rs"]
mod qpack_peer_settings;

#[path = "endpoint_tests/close_event_detail.rs"]
mod close_event_detail;

/// Stopping a stream's receive half drops its read-side entry, so the stream
/// is released exactly once and is never read (or reported) afterwards.
#[path = "endpoint_tests/stream_release.rs"]
mod stream_release;

#[path = "endpoint_tests/endpoint_submodule_coverage.rs"]
mod endpoint_submodule_coverage;

#[path = "endpoint_tests/session_budgets.rs"]
mod session_budgets;

#[path = "endpoint_tests/quic_transport.rs"]
mod quic_transport;

#[path = "endpoint_tests/session_cap_refusal.rs"]
mod session_cap_refusal;

#[path = "endpoint_tests/session_end_streams.rs"]
mod session_end_streams;

/// Application stream ops on a half the stream does not have are no-ops, never
/// a quinn-proto assertion that kills the wasm module.
#[path = "endpoint_tests/stream_missing_half.rs"]
mod stream_missing_half;

/// A finished send half is over only once the peer acknowledges its FIN.
#[path = "endpoint_tests/stream_finished.rs"]
mod stream_finished;

/// Endpoint shutdown puts every connection's CONNECTION_CLOSE on the wire.
#[path = "endpoint_tests/shutdown_close.rs"]
mod shutdown_close;

/// Session and connection closes are queued past the event item cap.
#[path = "endpoint_tests/close_past_event_cap.rs"]
mod close_past_event_cap;

/// A datagram send QUIC cannot carry on the connection reports a closed
/// session, as native does, instead of a full queue.
#[path = "endpoint_tests/datagram_unsupported.rs"]
mod datagram_unsupported;
