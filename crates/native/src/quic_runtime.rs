//! Placement of quinn's endpoint driver.
//!
//! quinn spawns exactly one future while a server endpoint is being built:
//! the `EndpointDriver`, the only task that reads the shard's UDP socket.
//! Every later spawn through the same `quinn::Runtime` is a connection
//! driver. On a saturated shard (thousands of runnable connection and forward
//! tasks on a handful of workers) the reader gets one `RECV_TIME_BOUND` slice
//! per scheduler round and inbound datagrams age in the kernel queue.
//!
//! `SplitRuntime` routes that first spawn onto a dedicated single-thread
//! runtime owned by the server, and everything after it onto the shared
//! the server runtime, so the reader never waits behind connection work. The
//! `shared` mode is byte-for-byte today's behaviour (`TokioRuntime` on the
//! shared runtime) and stays the default; the knob exists for campaign A/B
//! measurement, exactly like `WEBTRANSPORT_NATIVE_SERVER_WORKERS`.

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use wtransport::quinn::{AsyncTimer, AsyncUdpSocket, Runtime, TokioRuntime};

/// Where the endpoint driver runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RecvRuntimeMode {
    /// quinn's `TokioRuntime` on the shared server runtime (the default).
    Shared,
    /// The endpoint driver on its own thread; connection drivers stay shared.
    Dedicated,
}

impl RecvRuntimeMode {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Shared => "shared",
            Self::Dedicated => "dedicated",
        }
    }
}

/// Parse `WEBTRANSPORT_NATIVE_SERVER_RECV_RUNTIME`. Unset means the shared
/// runtime; only the two literal modes are honoured; anything else is an
/// error the caller reports once and replaces with the default.
pub(crate) fn parse_recv_runtime_mode(raw: Option<&str>) -> Result<RecvRuntimeMode, ()> {
    match raw {
        None | Some("shared") => Ok(RecvRuntimeMode::Shared),
        Some("dedicated") => Ok(RecvRuntimeMode::Dedicated),
        Some(_) => Err(()),
    }
}

/// Effective endpoint-driver placement, resolved once per process so the
/// runtime and the `serverRecvRuntime` getter can never disagree.
pub(crate) fn server_recv_runtime_mode() -> RecvRuntimeMode {
    static RESOLVED: std::sync::OnceLock<RecvRuntimeMode> = std::sync::OnceLock::new();
    *RESOLVED.get_or_init(|| {
        let raw = crate::process::knob("WEBTRANSPORT_NATIVE_SERVER_RECV_RUNTIME");
        match parse_recv_runtime_mode(raw.as_deref()) {
            Ok(mode) => mode,
            Err(()) => {
                crate::process::warn_invalid_knob(
                    &format!(
                        "WEBTRANSPORT_NATIVE_SERVER_RECV_RUNTIME must be 'shared' or 'dedicated', got '{}'",
                        raw.unwrap_or_default()
                    ),
                    "shared",
                );
                RecvRuntimeMode::Shared
            }
        }
    })
}

/// A quinn runtime whose first spawn (the endpoint driver) lands on a
/// dedicated current-thread runtime and whose later spawns (connection
/// drivers) land on the shared server runtime.
pub(crate) struct SplitRuntime {
    /// Runs everything but the endpoint driver.
    driver: tokio::runtime::Handle,
    reader: tokio::runtime::Handle,
    shutdown: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    spawns: AtomicUsize,
    inner: TokioRuntime,
    socket: Arc<crate::socket_witness::SocketWitness>,
    cut: Arc<crate::endpoint_cut::EndpointCut>,
}

impl std::fmt::Debug for SplitRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SplitRuntime")
            .field("spawns", &self.spawns.load(Ordering::Relaxed))
            .finish()
    }
}

impl SplitRuntime {
    /// Start the reader thread and build its runtime there. The runtime is
    /// created, driven and destroyed on that thread only: a failed spawn
    /// leaves nothing to drop on the caller, which may be in async context
    /// where dropping a runtime panics. The caller blocks until the build
    /// reports back, once per server start.
    pub(crate) fn new(
        driver: tokio::runtime::Handle,
        server_id: u64,
        socket: Arc<crate::socket_witness::SocketWitness>,
        cut: Arc<crate::endpoint_cut::EndpointCut>,
    ) -> io::Result<Arc<Self>> {
        let name = format!("wt-quic-recv-{server_id}");
        let (handle_tx, handle_rx) = std::sync::mpsc::sync_channel(1);
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        let thread_name = name.clone();
        spawn_reader_thread(name, move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .thread_name(thread_name)
                .build()
            {
                Ok(runtime) => runtime,
                Err(e) => {
                    let _ = handle_tx.send(Err(e));
                    return;
                }
            };
            let _ = handle_tx.send(Ok(runtime.handle().clone()));
            let _ = runtime.block_on(shutdown_rx);
            runtime.shutdown_background();
        })?;
        let reader = handle_rx.recv().map_err(|_| {
            io::Error::other("the QUIC receive thread exited before building its runtime")
        })??;
        Ok(Arc::new(Self {
            driver,
            reader,
            shutdown: std::sync::Mutex::new(Some(shutdown_tx)),
            spawns: AtomicUsize::new(0),
            inner: TokioRuntime,
            socket,
            cut,
        }))
    }

    /// Number of futures spawned through this runtime so far. quinn spawns
    /// exactly one (the endpoint driver) while the endpoint is constructed;
    /// the construction site asserts that.
    pub(crate) fn spawn_count(&self) -> usize {
        self.spawns.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
thread_local! {
    /// Test seam: fail the next reader-thread spawn made from this thread,
    /// as an exhausted process would.
    static FAIL_SPAWN_FOR_TESTS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn spawn_reader_thread(name: String, body: impl FnOnce() + Send + 'static) -> io::Result<()> {
    #[cfg(test)]
    if FAIL_SPAWN_FOR_TESTS.with(|fail| fail.replace(false)) {
        drop(body);
        return Err(io::Error::other("injected reader spawn failure"));
    }
    std::thread::Builder::new()
        .name(name)
        .spawn(body)
        .map(|_| ())
}

impl Drop for SplitRuntime {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.shutdown.lock()
            && let Some(tx) = guard.take()
        {
            let _ = tx.send(());
        }
    }
}

impl Runtime for SplitRuntime {
    fn new_timer(&self, i: Instant) -> Pin<Box<dyn AsyncTimer>> {
        self.inner.new_timer(i)
    }

    fn spawn(&self, future: Pin<Box<dyn Future<Output = ()> + Send>>) {
        let index = self.spawns.fetch_add(1, Ordering::SeqCst);
        if index == 0 {
            self.reader.spawn(self.cut.bound(future));
        } else {
            self.driver.spawn(future);
        }
    }

    fn wrap_udp_socket(&self, sock: std::net::UdpSocket) -> io::Result<Arc<dyn AsyncUdpSocket>> {
        // Register the socket with the reader runtime's I/O driver: that is
        // the runtime that polls it.
        let _guard = self.reader.enter();
        // A second handle to the same socket for the batch flusher; the
        // inner wrapper keeps the original for receive and readiness.
        let flusher_socket = match crate::udp_send_batch::configured_batch() {
            Some(_) => Some(sock.try_clone()?),
            None => None,
        };
        let inner = self.inner.wrap_udp_socket(sock)?;
        self.socket.record_socket(&inner);
        match flusher_socket {
            Some(raw) => crate::udp_send_batch::wrap(inner, raw, &self.socket),
            None => Ok(inner),
        }
    }

    fn now(&self) -> Instant {
        self.inner.now()
    }
}

#[cfg(test)]
#[path = "quic_runtime_tests.rs"]
mod tests;
