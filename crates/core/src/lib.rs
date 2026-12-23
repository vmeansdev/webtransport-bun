//! WebTransport over HTTP/3: servers, clients, sessions, streams and
//! datagrams, with every limit, budget and shutdown rule. It knows nothing
//! about the language that calls it: `crates/native` is its N-API adapter.
//!
//! Its host installs a [`process::ProcessConfig`] first, then makes an
//! [`engine::Engine`], which owns the runtimes and everything opened on them.
//! Public items are for the adapters in this workspace, not a published API.
//!
//! See `docs/RFC_GENERIC_CORE.md` for the boundary and `docs/ARCHITECTURE.md`
//! for the rules it keeps.

#[cfg(all(feature = "test-seams", wt_ship_production))]
compile_error!("feature \"test-seams\" is for tests; a shipped build must leave it out");

pub mod ack_cadence;
pub mod async_ops;
pub mod client;
pub mod client_log;
pub(crate) mod client_pool;
pub mod client_stream;
pub mod close_info;
pub mod datagram_batch;
pub mod datagram_driver;
pub mod datagram_mirror;
pub mod datagram_reflector;
pub mod egress_pacer;
pub(crate) mod endpoint_cut;
pub mod engine;
pub mod error;
pub mod event_batcher;
pub(crate) mod histogram;
pub mod limits;
pub mod metrics;
pub mod panic_guard;
pub mod process;
pub mod prometheus;
mod queued_reply;
pub mod quic_lb;
pub mod quic_runtime;
pub mod rate_limit;
pub mod read_group;
pub(crate) mod read_ownership;
pub mod reuseport_steering;
pub mod runtime_events;
pub mod send_path_diagnostics;
pub mod server;
pub(crate) mod server_accept;
pub(crate) mod server_bridges;
pub mod server_config;
pub mod server_metrics;
pub mod server_spawn;
pub mod server_tls;
pub mod session;
pub mod session_handle;
pub mod session_registry;
pub(crate) mod socket_witness;
pub(crate) mod spawn_tracked;
pub(crate) mod stream_fault;
pub(crate) mod stream_open_wait;
pub mod stream_sink;
pub mod transport_memory;
pub mod udp_send_batch;
pub mod zero_rtt;

#[cfg(test)]
mod lib_tests;
#[cfg(any(test, feature = "test-seams"))]
pub mod test_support;

pub(crate) use close_info::{IDLE_TIMEOUT_CLOSE_CODE, resolve_close_info};
pub use close_info::{
    LogEvent, SERVER_CLOSING_CLOSE_CODE, SERVER_CLOSING_CLOSE_REASON, SessionAccepted, SessionEvent,
};
pub(crate) use event_batcher::EventSink;
pub use runtime_events::LogLevel;
pub(crate) use runtime_events::{LogText, emit_log, report_channel_closed, report_channel_failure};
pub(crate) use server_accept::spawn_wtransport_server;
pub use server_accept::{Refusal, RequestInfo, SessionRequest};

#[cfg(test)]
use runtime_events::{
    CHANNEL_DELIVERY_FAILURE_COUNT, parse_server_udp_send_buffer_bytes, parse_stderr_warnings,
    send_startup_result,
};
#[cfg(test)]
use server_accept::{DISCARD_DRAIN_CONCURRENCY, SessionCounters, run_bounded_discard};
