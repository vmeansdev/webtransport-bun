//! WebTransport client. Connects to a server and exposes session API.

mod close_flush;
mod close_signal;
mod config;
mod connect;
mod connect_0rtt;
mod connect_error;
mod datagram_begin;
mod datagram_line;
mod datagram_read;
mod datagrams;
mod deadline;
#[cfg(any(test, feature = "test-seams"))]
pub mod detached;
mod metrics;
mod options;
mod qpack;
mod resolver;
mod session;
mod session_open_wait;
mod session_streams;
mod session_task;
mod session_transport;
mod terminal;
mod tls;
#[cfg(all(target_vendor = "apple", not(target_os = "macos")))]
mod tls_apple;
mod tls_pinning;

#[cfg(test)]
mod client_tests;
#[cfg(test)]
#[path = "client/connect_0rtt_tests.rs"]
mod connect_0rtt_tests;
#[cfg(test)]
mod connect_cancel_tests;
#[cfg(test)]
#[path = "client/connect_error_tests.rs"]
mod connect_error_tests;
#[cfg(test)]
#[path = "client/open_reply_tests.rs"]
mod open_reply_tests;
#[cfg(test)]
mod stream_end_tests;
#[cfg(test)]
mod terminal_tests;

pub use close_flush::flush_closes;
pub(crate) use close_flush::{ClientEndpoint, ClosingConnections};
pub use close_signal::{CloseRequest, CloseSignal};
pub use config::CongestionControlMode;
pub use config::DEFAULT_CLIENT_IDLE_TIMEOUT_MS;
pub(crate) use config::{
    apply_congestion_controller, build_client_tls_parts, effective_keep_alive_ms,
};
pub use connect::{ConnectedSession, RunConnectResult};
pub(crate) use connect_error::map_connecting_error;
pub use datagram_read::ClientDatagramReadState;
pub(crate) use datagrams::CLIENT_DATAGRAM_RECV_CAPACITY;
pub use datagrams::client_datagram_retain_enabled;
#[cfg(any(test, feature = "test-seams"))]
pub use datagrams::retain_knob_resolved;
pub(crate) use deadline::ConnectDeadline;
pub use metrics::{ClientMetrics, ClientSessionClosed};
pub use options::ClientConfig;
pub use options::ClientTimeouts;
pub use qpack::MAX_QPACK_TABLE_CAPACITY;
pub use qpack::QPACK_DYNAMIC_PRESET_CAPACITY;
pub use session::ClientSession;
pub use tls_pinning::ClientTrust;

#[cfg(test)]
pub(crate) use config::congestion_controller_label;
#[cfg(any(test, feature = "test-seams"))]
pub use config::insecure_loopback_client_config;

use close_flush::note_closing_connection;
use config::{
    build_quic_transport_config, build_wtransport_client_config, check_pooling_compatibility,
    effective_max_datagram_size,
};
use connect_0rtt::run_connect_0rtt;
pub use datagram_begin::{ClientDatagramBatch, ClientDatagramSend};
pub use datagram_line::ClientLinePlace;
pub use datagram_line::ClientSendLine;
use datagram_read::{
    ForwarderDoneGuard, run_client_datagram_forwarder, settle_client_receive_accounting_after_close,
};
pub use datagrams::ClientDatagramSendState;
use datagrams::{
    FORWARDER_EXIT_WAIT, clamp_client_batch_max, client_recv_payload,
    drain_and_refund_queued_datagrams, lock_drain_and_refund, mark_client_closed_and_notify,
    run_client_datagram_sender, try_reserve_client_queued_bytes,
};
use metrics::{AcceptBiReq, AcceptUniReq, OpenBiReq, OpenUniReq};
use resolver::{
    DEFAULT_HANDSHAKE_TIMEOUT_MS, accept_admitted, client_bind_config, connect_url_and_resolver,
};
pub use session_transport::SessionTransport;
use session_transport::until_ended;

#[cfg(test)]
use crate::datagram_batch::DATAGRAM_BATCH_MAX;
#[cfg(test)]
use close_flush::{CLOSE_IN_FLIGHT_LIMIT, wait_until_drained};
#[cfg(test)]
use connect::run_connect;
#[cfg(test)]
use resolver::StaticSocketResolver;
#[cfg(test)]
use tls::{build_client_tls_config, build_root_cert_store, platform_root_certs};
