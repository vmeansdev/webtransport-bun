//! WebTransport client. Connects to a server and exposes session API.

mod close_flush;
mod config;
mod connect;
mod connect_0rtt;
mod connect_napi;
mod datagram_line;
mod datagram_read;
mod datagrams;
mod env_teardown;
mod metrics;
mod options;
mod qpack;
mod registry;
mod resolver;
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
#[cfg(test)]
#[path = "client/trust_tests.rs"]
mod trust_tests;

pub(crate) use close_flush::ClientEndpoint;
pub use close_flush::flush_client_closes;
pub use config::DEFAULT_CLIENT_IDLE_TIMEOUT_MS;
pub(crate) use config::{
    CongestionControlMode, apply_congestion_controller, build_client_tls_parts,
    effective_keep_alive_ms, parse_congestion_control,
};
pub use connect::{ConnectedSession, RunConnectResult};
pub use connect_napi::{connect, take_client_session};
pub(crate) use datagram_read::ClientDatagramReadState;
pub(crate) use datagrams::CLIENT_DATAGRAM_RECV_CAPACITY;
pub use metrics::{ClientMetrics, ClientSessionClosed};
pub(crate) use qpack::parse_qpack_max_table_capacity;
pub(crate) use registry::map_connecting_error;
pub use session_handle::ClientSessionHandle;
pub(crate) use tls_pinning::{ClientTrust, parse_client_trust};

#[cfg(test)]
pub(crate) use config::{congestion_controller_label, insecure_loopback_client_config};

use close_flush::note_closing_connection;
use config::{
    build_quic_transport_config, build_wtransport_client_config, check_pooling_compatibility,
    effective_max_datagram_size,
};
use connect::run_connect;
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
use metrics::{AcceptBiReq, AcceptUniReq, ConnectResult, OpenBiReq, OpenUniReq};
use options::{ClientLimits, parse_client_limits, parse_client_options};
use registry::{
    CLIENT_HANDLE_REGISTRY, CLIENT_POOL, CLIENT_SESSION_ID_COUNTER, CLIENT_SESSION_ID_SEED,
    connect_outcome, deliver_session_closed, handle_connect_callback_status, insert_registry_entry,
    remove_client_registry_entry, report_client_registry_recovery,
};
use resolver::{
    DEFAULT_HANDSHAKE_TIMEOUT_MS, accept_admitted, client_bind_config, connect_url_and_resolver,
};
use session_transport::{SessionTransport, until_ended};

#[cfg(test)]
use crate::datagram_batch::DATAGRAM_BATCH_MAX;
#[cfg(test)]
use close_flush::{CLOSE_IN_FLIGHT_LIMIT, prune_closing_connections, wait_until_drained};
#[cfg(test)]
use registry::remove_registry_entry;
#[cfg(test)]
use resolver::StaticSocketResolver;
#[cfg(test)]
use tls::{build_client_tls_config, build_root_cert_store, platform_root_certs};
