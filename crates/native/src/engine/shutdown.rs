//! Stopping an engine: every server and client session closed, then both
//! runtimes gone.

use super::{EngineRef, EngineState};
use crate::error::{WtCode, WtError, WtResult};
use crate::server::{CloseDrainTiming, Server};
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;
use tokio::sync::{Notify, watch};

/// Code and reason, as a client session's task takes them.
type ClientClose = watch::Sender<(u32, String)>;

/// How long the runtimes are given to stop once nothing is left to close.
const RUNTIME_STOP: Duration = Duration::from_secs(1);

/// The servers and client sessions an engine still has to close. All held
/// weakly: their owners decide how long they live.
#[derive(Default)]
pub(crate) struct OpenHandles {
    inner: Mutex<Open>,
    client_ended: Notify,
}

#[derive(Default)]
struct Open {
    stopped: bool,
    servers: HashMap<u64, Weak<Server>>,
    clients: HashMap<String, Weak<ClientClose>>,
}

impl OpenHandles {
    fn lock(&self) -> MutexGuard<'_, Open> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn is_stopped(&self) -> bool {
        self.lock().stopped
    }

    pub(crate) fn note_server(&self, server: &Arc<Server>) {
        self.lock()
            .servers
            .insert(server.id, Arc::downgrade(server));
    }

    pub(crate) fn forget_server(&self, id: u64) {
        self.lock().servers.remove(&id);
    }

    /// Notes a client session until its task drops the result. A session
    /// established while the engine stops is closed at once.
    pub(crate) fn note_client(
        engine: &EngineRef,
        id: &str,
        close: &Arc<ClientClose>,
    ) -> OpenClient {
        let mut open = engine.open.lock();
        open.clients.insert(id.to_string(), Arc::downgrade(close));
        if open.stopped {
            close.send_replace(stopping());
        }
        drop(open);
        OpenClient {
            engine: Arc::clone(engine),
            id: id.to_string(),
        }
    }

    /// Resolves once no noted client session is left.
    async fn clients_ended(&self) {
        loop {
            // Armed before the look, so an end in between still wakes it.
            let ended = self.client_ended.notified();
            tokio::pin!(ended);
            ended.as_mut().enable();
            if self.lock().clients.is_empty() {
                return;
            }
            ended.await;
        }
    }
}

/// A client session's place among its engine's open handles.
pub(crate) struct OpenClient {
    engine: EngineRef,
    id: String,
}

impl Drop for OpenClient {
    fn drop(&mut self) {
        let open = &self.engine.open;
        open.lock().clients.remove(&self.id);
        open.client_ended.notify_waiters();
    }
}

fn stopping() -> (u32, String) {
    (0, String::new())
}

/// The owner of an engine. Dropping it stops both runtimes where they stand;
/// [`Self::shutdown`] closes what they run first.
pub struct Engine(EngineRef);

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

impl Engine {
    pub fn new() -> Self {
        Self(EngineState::new())
    }

    /// What servers and clients of this engine are started with.
    pub fn state(&self) -> &EngineRef {
        &self.0
    }

    /// Closes every server and client session, waits for them within `grace`,
    /// then stops both runtimes. No task, socket or waiter is left when it
    /// returns, in time or not; an error says what `grace` cut short. Starting
    /// a server or a client is refused from the first call on.
    ///
    /// Runs on the caller's runtime. A second call waits like the first.
    pub async fn shutdown(&self, grace: Duration) -> WtResult<()> {
        let engine = &self.0;
        let (servers, clients) = {
            let mut open = engine.open.lock();
            open.stopped = true;
            let servers: Vec<_> = open.servers.values().filter_map(Weak::upgrade).collect();
            let clients: Vec<_> = open.clients.values().filter_map(Weak::upgrade).collect();
            (servers, clients)
        };
        for close in &clients {
            close.send_replace(stopping());
        }
        drop(clients);
        let mut drains = tokio::task::JoinSet::new();
        for server in servers {
            server.closing.store(true, Ordering::Release);
            let log = server.begin_close();
            drains.spawn(async move { server.drain(log, CloseDrainTiming::production()).await });
        }
        let closed = tokio::time::timeout(grace, async {
            let mut fault = None;
            while let Some(drain) = drains.join_next().await {
                fault = fault.or_else(|| drain.unwrap_or_else(|e| Some(e.to_string())));
            }
            engine.open.clients_ended().await;
            fault
        })
        .await;
        drains.shutdown().await;
        self.0.stop_runtimes(RUNTIME_STOP).await;
        match closed {
            Ok(None) => Ok(()),
            Ok(Some(fault)) => Err(WtError::exact(fault)),
            Err(_) => Err(WtError::new(
                WtCode::EBackpressureTimeout,
                format!("engine shutdown cut short after {} ms", grace.as_millis()),
            )),
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.0.open.lock().stopped = true;
        // Their tasks hold the state that owns the runtimes, so nothing but
        // this would ever stop them.
        self.0.abandon_runtimes();
    }
}

#[cfg(test)]
#[path = "shutdown_tests.rs"]
mod tests;
