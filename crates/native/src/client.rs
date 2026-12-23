//! WebTransport client. Connects to a server and exposes session API.

mod close_flush;
mod config;
mod connect;
mod connect_0rtt;
mod connect_error;
mod connect_napi;
mod datagram_line;
mod datagram_read;
mod datagrams;
#[cfg(any(test, feature = "test-seams"))]
mod detached;
mod env_teardown;
mod metrics;
mod options;
mod qpack;
mod registry;
mod resolver;
mod session;
mod session_handle;
mod session_ops;
mod session_streams;
mod session_task;
mod session_transport;
mod terminal;
mod tls;
mod tls_pinning;

#[cfg(test)]
mod client_tests;
#[cfg(test)]
#[path = "client/connect_0rtt_tests.rs"]
mod connect_0rtt_tests;
#[cfg(test)]
#[path = "client/connect_error_tests.rs"]
mod connect_error_tests;
#[cfg(test)]
#[path = "client/open_reply_tests.rs"]
mod open_reply_tests;
#[cfg(test)]
mod terminal_tests;

pub(crate) use close_flush::{ClientEndpoint, ClosingConnections, flush_closes};
pub use config::DEFAULT_CLIENT_IDLE_TIMEOUT_MS;
pub(crate) use config::{
    CongestionControlMode, apply_congestion_controller, build_client_tls_parts,
    effective_keep_alive_ms,
};
pub use connect::{ConnectedSession, RunConnectResult};
pub(crate) use connect_error::map_connecting_error;
pub use connect_napi::{connect, flush_client_closes, take_client_session};
pub(crate) use datagram_read::ClientDatagramReadState;
#[cfg(any(test, feature = "test-seams"))]
pub(crate) use datagrams::retain_knob_resolved;
pub(crate) use datagrams::{CLIENT_DATAGRAM_RECV_CAPACITY, client_datagram_retain_enabled};
pub use metrics::{ClientMetrics, ClientSessionClosed};
pub(crate) use options::{ClientConfig, ClientTimeouts};
pub(crate) use qpack::{MAX_QPACK_TABLE_CAPACITY, QPACK_DYNAMIC_PRESET_CAPACITY};
pub use session::ClientSession;
pub use session_handle::ClientSessionHandle;
pub(crate) use tls_pinning::ClientTrust;

#[cfg(test)]
pub(crate) use config::congestion_controller_label;
#[cfg(any(test, feature = "test-seams"))]
pub(crate) use config::insecure_loopback_client_config;

use close_flush::note_closing_connection;
use config::{
    build_quic_transport_config, build_wtransport_client_config, check_pooling_compatibility,
    effective_max_datagram_size,
};
use connect_0rtt::run_connect_0rtt;
use datagram_line::{ClientLinePlace, ClientSendLine};
use datagram_read::{
    ForwarderDoneGuard, run_client_datagram_forwarder, settle_client_receive_accounting_after_close,
};
use datagrams::{
    ClientDatagramSendState, FORWARDER_EXIT_WAIT, clamp_client_batch_max, client_recv_payload,
    drain_and_refund_queued_datagrams, lock_drain_and_refund, mark_client_closed_and_notify,
    run_client_datagram_sender, try_reserve_client_queued_bytes,
};
use metrics::{AcceptBiReq, AcceptUniReq, OpenBiReq, OpenUniReq};
use registry::{
    CLIENT_HANDLE_REGISTRY, ConnectResult, connect_outcome, deliver_session_closed,
    handle_connect_callback_status, insert_registry_entry, remove_client_registry_entry,
    report_client_registry_recovery,
};
use resolver::{
    DEFAULT_HANDSHAKE_TIMEOUT_MS, accept_admitted, client_bind_config, connect_url_and_resolver,
};
use session_transport::{SessionTransport, until_ended};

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
