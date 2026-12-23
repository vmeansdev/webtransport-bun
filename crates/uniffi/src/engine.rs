//! What owns the threads and everything opened on them.

use crate::config::{ClientConfig, ServerConfig, Trust};
use crate::error::{Result, WebTransportError};
use crate::operation::{Gift, Operation};
use crate::returned::Returned;
use crate::server::Server;
use crate::session::Session;
use std::sync::Arc;
use std::time::Duration;
use tokio::runtime::{Handle, Runtime};
use tokio::sync::{Mutex, mpsc};
use webtransport_core::client_log::open_client_log_channel;
use webtransport_core::engine::{Engine as Core, EngineConfig};
use webtransport_core::session_handle::Session as CoreSession;
use webtransport_core::{LogEvent, LogLevel, zero_rtt};

/// Log records kept for a reader; later ones are dropped while it is full.
const LOG: usize = 1024;

/// The one thread operations have their timers on. They are polled by whoever
/// waits for them.
pub(crate) struct OpsRuntime(Option<Runtime>);

impl OpsRuntime {
    fn start() -> Result<Self> {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .max_blocking_threads(4)
            .thread_name("wt-ops")
            .enable_time()
            .build()
            .map(|runtime| Self(Some(runtime)))
            .map_err(|e| WebTransportError::Internal {
                reason: format!("no thread for operations: {e}"),
            })
    }

    #[expect(clippy::expect_used, reason = "only drop takes the runtime")]
    pub(crate) fn handle(&self) -> &Handle {
        self.0.as_ref().expect("a runtime until dropped").handle()
    }
}

impl Drop for OpsRuntime {
    /// The last owner may be on this very thread, where waiting for the
    /// runtime would never end.
    fn drop(&mut self) {
        if let Some(runtime) = self.0.take() {
            runtime.shutdown_background();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum LogSeverity {
    Error,
    Warn,
    Info,
    Debug,
}

/// Something a server or client with `log` set reports.
#[derive(Debug, Clone, uniffi::Record)]
pub struct LogRecord {
    pub severity: LogSeverity,
    pub message: String,
    pub session_id: Option<String>,
    pub peer_ip: Option<String>,
    pub peer_port: Option<u32>,
}

impl From<LogEvent> for LogRecord {
    fn from(event: LogEvent) -> Self {
        Self {
            severity: match event.level {
                LogLevel::Error => LogSeverity::Error,
                LogLevel::Warn => LogSeverity::Warn,
                LogLevel::Info => LogSeverity::Info,
                LogLevel::Debug => LogSeverity::Debug,
            },
            message: event.msg,
            session_id: event.session_id,
            peer_ip: event.peer_ip,
            peer_port: event.peer_port,
        }
    }
}

/// Connections shared by clients with `allow_pooling`.
#[derive(Debug, Clone, uniffi::Record)]
pub struct PoolStats {
    /// Sessions that joined a connection.
    pub hits: u64,
    /// Sessions that had to make one.
    pub misses: u64,
    /// Connections dropped because nobody used them.
    pub evicted_idle: u64,
    /// Connections dropped because they had failed.
    pub evicted_broken: u64,
}

/// A process seldom needs more than one. Without a shutdown, peers find out
/// about its end by timeout.
#[derive(uniffi::Object)]
pub struct Engine {
    core: Arc<Core>,
    ops: Arc<OpsRuntime>,
    log: mpsc::Sender<LogEvent>,
    logged: Arc<Mutex<mpsc::Receiver<LogEvent>>>,
    returned: Arc<Returned<LogRecord>>,
}

#[uniffi::export]
impl Engine {
    /// `server_threads` is how many threads all servers of the engine share, 1
    /// to 1024. Left out, it is the default of 2.
    #[uniffi::constructor(default(server_threads = None))]
    pub fn new(server_threads: Option<u32>) -> Result<Arc<Self>> {
        let config = EngineConfig {
            server_threads: server_threads.map(|n| n as usize),
        };
        let (log, logged) = mpsc::channel(LOG);
        Ok(Arc::new(Self {
            core: Arc::new(Core::with_config(config)?),
            ops: Arc::new(OpsRuntime::start()?),
            log,
            logged: Arc::new(Mutex::new(logged)),
            returned: Arc::default(),
        }))
    }

    /// Connects to an `https` URL. Gives a session.
    pub fn connect(&self, url: String, config: ClientConfig) -> Result<Arc<Operation>> {
        let (log, debug) = (config.log, config.debug);
        let config = config.into_core()?;
        let runtime = self.ops.handle();
        let deliver = log.then(|| {
            let line = self.log.clone();
            move |events: Vec<LogEvent>| {
                for event in events {
                    // A full line drops the event.
                    let _ = line.try_send(event);
                }
            }
        });
        let log = open_client_log_channel(runtime, deliver, debug);
        let connecting = CoreSession::connect(self.core.state(), url, config, log);
        let ops = Arc::clone(&self.ops);
        Ok(Operation::new(runtime, async move {
            Ok(Gift::Session(Session::new(connecting.await?, ops)))
        }))
    }

    /// Binds a socket and starts to listen. Gives a server.
    pub fn listen(&self, config: ServerConfig) -> Result<Arc<Operation>> {
        let log = config.log.then(|| self.log.clone());
        let config = config.into_core()?;
        let (state, ops) = (Arc::clone(self.core.state()), Arc::clone(&self.ops));
        // Binding blocks its thread.
        let starting = self
            .ops
            .handle()
            .spawn_blocking(move || Server::start(state, ops, config, log));
        Ok(Operation::new(self.ops.handle(), async move {
            let started = starting.await;
            let server = started.map_err(|lost| WebTransportError::Internal {
                reason: lost.to_string(),
            })??;
            Ok(Gift::Server(server))
        }))
    }

    /// Waits for one log record.
    pub fn read_log(&self) -> Arc<Operation> {
        let logged = Arc::clone(&self.logged);
        let (returned, back) = (Arc::clone(&self.returned), Arc::clone(&self.returned));
        let work = async move {
            let next = async { logged.lock().await.recv().await.map(LogRecord::from) };
            Ok(Gift::Log(returned.or(next).await))
        };
        Operation::returning(self.ops.handle(), work, move |gift| {
            if let Gift::Log(Some(record)) = gift {
                back.give(record);
            }
        })
    }

    /// Closes every server and session, waits for them for up to `grace_ms`
    /// and stops the threads. Goes on even if this is cancelled.
    pub fn shutdown(&self, grace_ms: u32) -> Arc<Operation> {
        let grace = Duration::from_millis(grace_ms.into());
        let core = Arc::clone(&self.core);
        let task = (self.ops.handle()).spawn(async move { core.shutdown(grace).await });
        Operation::new(self.ops.handle(), async move {
            let done = task.await.map_err(|lost| WebTransportError::Internal {
                reason: lost.to_string(),
            })?;
            Ok(done.map(|()| Gift::Nothing)?)
        })
    }

    pub fn pool_stats(&self) -> PoolStats {
        let from = self.core.state().client_pool.metrics();
        PoolStats {
            hits: from.hits,
            misses: from.misses,
            evicted_idle: from.evict_idle,
            evicted_broken: from.evict_broken,
        }
    }

    /// Takes the session tickets that connects with this `trust` collected,
    /// for one server or for all, as a token for `import_tickets`. They stay
    /// in this process: the token means nothing to another one.
    pub fn export_tickets(
        &self,
        trust: Trust,
        server_name: Option<String>,
    ) -> Result<Option<String>> {
        let state = &self.core.state().zero_rtt;
        zero_rtt::export_vault(state, &trust.into_core()?, server_name)
            .map_err(WebTransportError::wire)
    }

    /// Gives tickets back for connects with this `trust` to use. False if the
    /// token was used before or is unknown.
    pub fn import_tickets(&self, trust: Trust, token: String) -> Result<bool> {
        let state = &self.core.state().zero_rtt;
        zero_rtt::import_vault(state, &trust.into_core()?, &token).map_err(WebTransportError::wire)
    }
}

#[cfg(test)]
#[path = "engine_tests.rs"]
mod tests;
