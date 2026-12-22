//! What one user of the library owns: the runtimes its servers and clients
//! run on, and the state they share.

mod runtimes;

use crate::async_ops::AsyncOps;
use crate::client::ClosingConnections;
use crate::client_pool::ClientPoolManager;
use crate::client_stream::DEFERRED_READ_BRIDGE_CAPACITY;
use crate::error::WtResult;
use crate::rate_limit::RateLimiter;
use crate::server_bridges::ServerBridges;
use crate::session_registry::SessionRegistry;
use crate::spawn_tracked::TrackedTasks;
use crate::zero_rtt::ZeroRttState;
use runtimes::RuntimeSlot;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::runtime::Handle;
use tokio::sync::Semaphore;

pub(crate) use runtimes::server_worker_threads;
#[cfg(test)]
pub(crate) use runtimes::{DEFAULT_SERVER_WORKER_THREADS, parse_server_worker_threads};

/// An id no other server of this process has: the reflector and the pacer,
/// which every engine shares, key their state by it.
pub fn next_server_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// A reference to an engine, held by everything that runs on it.
pub type EngineRef = Arc<EngineState>;

pub struct EngineState {
    pub(crate) sessions: SessionRegistry,
    pub(crate) tasks: TrackedTasks,
    pub(crate) bridges: ServerBridges,
    pub(crate) async_ops: AsyncOps,
    pub(crate) limiter: RateLimiter,
    pub(crate) client_pool: Arc<ClientPoolManager>,
    pub(crate) closing: ClosingConnections,
    pub(crate) zero_rtt: ZeroRttState,
    /// One permit per accepted stream whose first read started a bridge.
    pub(crate) deferred_reads: Arc<Semaphore>,
    server: RuntimeSlot,
    client: RuntimeSlot,
}

impl EngineState {
    pub fn new() -> EngineRef {
        Arc::new(Self {
            sessions: SessionRegistry::default(),
            tasks: TrackedTasks::default(),
            bridges: ServerBridges::default(),
            async_ops: AsyncOps::default(),
            limiter: RateLimiter::default(),
            client_pool: Arc::new(ClientPoolManager::new()),
            closing: ClosingConnections::default(),
            zero_rtt: ZeroRttState::default(),
            deferred_reads: Arc::new(Semaphore::new(DEFERRED_READ_BRIDGE_CAPACITY)),
            server: RuntimeSlot::server(),
            client: RuntimeSlot::client(),
        })
    }

    /// Starts the runtime servers run on, for a caller that can refuse.
    pub(crate) fn start_server_runtime(&self) -> WtResult<()> {
        self.server.start().map(drop)
    }

    /// Starts the runtime clients run on, for a caller that can refuse.
    pub(crate) fn start_client_runtime(&self) -> WtResult<()> {
        self.client.start().map(drop)
    }

    pub fn server_runtime(&self) -> &Handle {
        self.server.handle()
    }

    pub fn client_runtime(&self) -> &Handle {
        self.client.handle()
    }

    /// Give the shards that emptied maps still hold back to the allocator.
    pub(crate) fn release_empty_shards(&self) {
        self.sessions.release_empty_shards();
        self.tasks.release_empty_shards();
        self.bridges.release_empty_shards();
    }
}

/// The engine the core's own tests share.
#[cfg(test)]
pub(crate) fn for_tests() -> &'static EngineRef {
    crate::host::engine()
}
