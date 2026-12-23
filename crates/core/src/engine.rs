//! What one user of the library owns: the runtimes its servers and clients
//! run on, and the state they share.

mod runtimes;
mod shards;
mod shutdown;

use crate::async_ops::AsyncOps;
use crate::client::ClosingConnections;
use crate::client_pool::ClientPoolManager;
use crate::client_stream::DEFERRED_READ_BRIDGE_CAPACITY;
use crate::error::{WtCode, WtError, WtResult};
use crate::rate_limit::RateLimiter;
use crate::server_bridges::ServerBridges;
use crate::session_registry::SessionRegistry;
use crate::spawn_tracked::TrackedTasks;
use crate::zero_rtt::ZeroRttState;
use runtimes::RuntimeSlot;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::runtime::Handle;
use tokio::sync::Semaphore;

pub use runtimes::server_worker_threads;
#[cfg(test)]
pub(crate) use runtimes::{DEFAULT_SERVER_WORKER_THREADS, parse_server_worker_threads};
pub(crate) use shards::release_empty_shards;
pub use shutdown::Engine;
pub(crate) use shutdown::OpenHandles;

/// An id no other server of this process has: the reflector and the pacer,
/// which every engine shares, key their state by it.
pub fn next_server_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// What an engine is made with.
#[derive(Debug, Clone, Copy, Default)]
pub struct EngineConfig {
    /// Threads its servers share, 1 to 1024. `None` is the process's default.
    pub server_threads: Option<usize>,
}

impl EngineConfig {
    fn validate(self) -> WtResult<Self> {
        match self.server_threads {
            Some(n) if !runtimes::is_server_worker_count(n) => Err(WtError::new(
                WtCode::EInvalidArgument,
                format!("an engine has 1 to 1024 server threads, not {n}"),
            )),
            _ => Ok(self),
        }
    }
}

type BlockingWait = Box<dyn FnOnce() + Send>;

/// A reference to an engine, held by everything that runs on it.
pub type EngineRef = Arc<EngineState>;

pub struct EngineState {
    pub sessions: SessionRegistry,
    pub(crate) tasks: TrackedTasks,
    pub(crate) bridges: ServerBridges,
    pub async_ops: AsyncOps,
    pub(crate) limiter: RateLimiter,
    pub client_pool: Arc<ClientPoolManager>,
    pub(crate) closing: ClosingConnections,
    pub zero_rtt: ZeroRttState,
    /// One permit per accepted stream whose first read started a bridge.
    pub(crate) deferred_reads: Arc<Semaphore>,
    /// What a shutdown closes.
    pub(crate) open: OpenHandles,
    server: RuntimeSlot,
    client: RuntimeSlot,
}

// Its maps' locks do not poison and each entry is inserted or removed whole, so
// a panic elsewhere leaves nothing half-changed for the next caller to see.
impl std::panic::UnwindSafe for EngineState {}
impl std::panic::RefUnwindSafe for EngineState {}

impl Drop for EngineState {
    /// Runs without an [`Engine`] only in tests that share one state.
    fn drop(&mut self) {
        self.abandon_runtimes();
    }
}

impl EngineState {
    pub fn new(config: EngineConfig) -> EngineRef {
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
            open: OpenHandles::default(),
            server: RuntimeSlot::server(config.server_threads),
            client: RuntimeSlot::client(),
        })
    }

    /// Starts the runtime servers run on, for a caller that can refuse.
    pub fn start_server_runtime(&self) -> WtResult<()> {
        self.ensure_running()?;
        self.server.start().map(drop)
    }

    /// Starts the runtime clients run on, for a caller that can refuse.
    pub fn start_client_runtime(&self) -> WtResult<()> {
        self.ensure_running()?;
        self.client.start().map(drop)
    }

    fn ensure_running(&self) -> WtResult<()> {
        if self.open.is_stopped() {
            return Err(WtError::exact("E_SESSION_CLOSED: the engine is shut down"));
        }
        Ok(())
    }

    /// Stops both runtimes and waits for their threads, at most `limit` each.
    async fn stop_runtimes(self: &Arc<Self>, limit: Duration) {
        let on_own_thread = |wait| {
            let thread = std::thread::Builder::new().name("wt-shutdown".into());
            thread.spawn(wait).map(drop)
        };
        self.stop_runtimes_on(limit, on_own_thread).await;
    }

    /// The wait blocks, so `spawn` gives it a thread of its own. Without one
    /// the runtimes are told to stop and looked at until they have.
    async fn stop_runtimes_on(
        self: &Arc<Self>,
        limit: Duration,
        spawn: impl FnOnce(BlockingWait) -> std::io::Result<()>,
    ) {
        let (stopped, done) = tokio::sync::oneshot::channel::<()>();
        // The thread takes the runtimes itself: a refused spawn drops this
        // closure here, and dropping a runtime on an async thread panics.
        let engine = Arc::clone(self);
        let wait = move || {
            for runtime in [engine.client.take(), engine.server.take()]
                .into_iter()
                .flatten()
            {
                runtime.shutdown_timeout(limit);
            }
            drop(engine);
            drop(stopped);
        };
        if spawn(Box::new(wait)).is_ok() {
            let _ = done.await;
            return;
        }
        self.abandon_runtimes();
        let ended = async {
            for runtime in [&self.client, &self.server] {
                while !runtime.has_ended() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }
        };
        let _ = tokio::time::timeout(limit, ended).await;
    }

    /// Tells both runtimes to stop and waits for nothing, so any thread may
    /// call it, their own included.
    fn abandon_runtimes(&self) {
        for runtime in [self.client.take(), self.server.take()]
            .into_iter()
            .flatten()
        {
            runtime.shutdown_background();
        }
    }

    pub fn server_runtime(&self) -> &Handle {
        self.server.handle()
    }

    pub fn client_runtime(&self) -> &Handle {
        self.client.handle()
    }

    /// Give the shards that emptied maps still hold back to the allocator.
    pub fn release_empty_shards(&self) {
        self.sessions.release_empty_shards();
        self.tasks.release_empty_shards();
        self.bridges.release_empty_shards();
    }
}

/// The engine tests share.
#[cfg(any(test, feature = "test-seams"))]
pub(crate) fn for_tests() -> &'static EngineRef {
    static ENGINE: std::sync::LazyLock<Engine> = std::sync::LazyLock::new(Engine::new);
    ENGINE.state()
}
