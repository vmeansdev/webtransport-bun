//! Owned UDP transmit buffers, byte budgets, and BatchedRuntime wrapper.

use super::*;
use std::sync::atomic::AtomicBool;

/// A transmit copied out of quinn's send buffer so it can outlive the
/// driver's poll.
#[derive(Debug, Clone)]
pub(crate) struct OwnedTransmit {
    pub destination: SocketAddr,
    pub ecn: Option<EcnCodepoint>,
    pub contents: Vec<u8>,
    pub segment_size: Option<usize>,
    pub src_ip: Option<IpAddr>,
}

impl OwnedTransmit {
    pub(super) fn from_transmit(transmit: &Transmit<'_>) -> Self {
        Self {
            destination: transmit.destination,
            ecn: transmit.ecn,
            contents: transmit.contents.to_vec(),
            segment_size: transmit.segment_size,
            src_ip: transmit.src_ip,
        }
    }

    pub(super) fn as_transmit(&self) -> Transmit<'_> {
        Transmit {
            destination: self.destination,
            ecn: self.ecn,
            contents: &self.contents,
            segment_size: self.segment_size,
            src_ip: self.src_ip,
        }
    }
}

/// Diagnostic ownership travels with the existing bounded channel allocation.
/// Reservations include the enqueue attempt and the flusher's retained storage;
/// they are not an estimate of bytes currently queued in the kernel.
pub(super) struct QueuedTransmit {
    pub(super) transmit: OwnedTransmit,
    queue_wait: Option<Interval>,
    _packets: Option<Reservation>,
    _bytes: Option<Reservation>,
    pub(super) _capacity: Option<OutputCredit>,
}

impl QueuedTransmit {
    pub(super) fn new(transmit: &Transmit<'_>, diagnostics: Option<&Arc<Component>>) -> Self {
        let transmit = OwnedTransmit::from_transmit(transmit);
        Self {
            queue_wait: diagnostics.and_then(|diag| diag.start(IntervalKind::UdpQueueWait)),
            _packets: diagnostics.and_then(|diag| diag.reserve(GaugeKind::UdpPendingPackets, 1)),
            _bytes: diagnostics
                .filter(|_| !transmit.contents.is_empty())
                .and_then(|diag| {
                    diag.reserve(GaugeKind::UdpPendingBytes, transmit.contents.len() as i64)
                }),
            transmit,
            _capacity: None,
        }
    }
    pub(super) fn dequeued(&mut self) {
        if let Some(wait) = self.queue_wait.take() {
            wait.finish();
        }
    }
    pub(super) fn rejected(mut self) {
        if let Some(wait) = self.queue_wait.take() {
            wait.reject();
        }
    }
}

/// The channel and flusher can each retain one batch. Credits cover both,
/// including producers between reservation and enqueue; no payload is copied
/// until both a count and byte credit have been acquired.
pub(super) struct OutputBudget {
    pub(super) max_count: usize,
    pub(super) max_bytes: usize,
    // Updated as one bounded pair, without callbacks while locked. A poison
    // flag cannot leave a partial credit to recover or release.
    pub(super) usage: Mutex<(usize, usize)>,
}

impl OutputBudget {
    pub(super) fn new(batch: usize) -> Arc<Self> {
        Arc::new(Self {
            max_count: 2 * batch,
            max_bytes: 2 * batch * MAX_TRANSMIT_BYTES,
            usage: Mutex::new((0, 0)),
        })
    }

    pub(super) fn reserve(self: &Arc<Self>, bytes: usize) -> io::Result<OutputCredit> {
        if bytes > MAX_TRANSMIT_BYTES {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut usage = self
            .usage
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if usage.0 >= self.max_count || bytes > self.max_bytes - usage.1 {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        *usage = (usage.0 + 1, usage.1 + bytes);
        Ok(OutputCredit {
            budget: Arc::clone(self),
            bytes,
        })
    }
}

pub(super) struct OutputCredit {
    pub(super) budget: Arc<OutputBudget>,
    pub(super) bytes: usize,
}

impl Drop for OutputCredit {
    fn drop(&mut self) {
        let mut usage = self
            .budget
            .usage
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *usage = (usage.0 - 1, usage.1 - self.bytes);
    }
}
impl std::ops::Deref for QueuedTransmit {
    type Target = OwnedTransmit;
    fn deref(&self) -> &Self::Target {
        &self.transmit
    }
}

/// Wrap `inner` so its transmits go through a flusher thread owning
/// `flusher_socket`, a second handle to the same UDP socket.
pub(crate) fn wrap(
    inner: Arc<dyn AsyncUdpSocket>,
    flusher_socket: std::net::UdpSocket,
    witness: &crate::socket_witness::SocketWitness,
) -> io::Result<Arc<dyn AsyncUdpSocket>> {
    let batch = configured_batch().unwrap_or(MIN_BATCH);
    let socket = BatchedUdpSocket::spawn(inner, flusher_socket, batch, configured_wait())?;
    witness.record_token(&socket.release);
    Ok(Arc::new(socket))
}

/// A quinn runtime that batches the sockets it wraps; everything else is
/// the inner runtime's. The shared-mode server path hands quinn the plain
/// Tokio runtime, so this is how the knob reaches that path (the dedicated
/// path wraps inside `SplitRuntime::wrap_udp_socket`).
pub(crate) struct BatchedRuntime<R> {
    inner: R,
    socket: Arc<crate::socket_witness::SocketWitness>,
    cut: Arc<crate::endpoint_cut::EndpointCut>,
    /// quinn spawns the endpoint driver first, then only connection drivers.
    driver_spawned: AtomicBool,
}

impl<R> BatchedRuntime<R> {
    pub(crate) fn new(
        inner: R,
        socket: Arc<crate::socket_witness::SocketWitness>,
        cut: Arc<crate::endpoint_cut::EndpointCut>,
    ) -> Self {
        Self {
            inner,
            socket,
            cut,
            driver_spawned: AtomicBool::new(false),
        }
    }
}

impl<R: std::fmt::Debug> std::fmt::Debug for BatchedRuntime<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BatchedRuntime")
            .field("inner", &self.inner)
            .finish()
    }
}

impl<R: wtransport::quinn::Runtime> wtransport::quinn::Runtime for BatchedRuntime<R> {
    fn new_timer(
        &self,
        instant: std::time::Instant,
    ) -> std::pin::Pin<Box<dyn wtransport::quinn::AsyncTimer>> {
        self.inner.new_timer(instant)
    }

    fn spawn(&self, future: std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>) {
        if self.driver_spawned.swap(true, Ordering::Relaxed) {
            self.inner.spawn(future);
        } else {
            self.inner.spawn(self.cut.bound(future));
        }
    }

    fn wrap_udp_socket(&self, sock: std::net::UdpSocket) -> io::Result<Arc<dyn AsyncUdpSocket>> {
        let flusher_socket = match configured_batch() {
            Some(_) => Some(sock.try_clone()?),
            None => None,
        };
        let inner = self.inner.wrap_udp_socket(sock)?;
        self.socket.record_socket(&inner);
        match flusher_socket {
            Some(raw) => wrap(inner, raw, &self.socket),
            None => Ok(inner),
        }
    }

    fn now(&self) -> std::time::Instant {
        self.inner.now()
    }
}
