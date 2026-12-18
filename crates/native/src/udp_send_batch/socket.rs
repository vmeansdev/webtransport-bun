//! BatchedUdpSocket AsyncUdpSocket implementation.

use super::*;

pub(crate) struct BatchedUdpSocket {
    pub(super) inner: Arc<dyn AsyncUdpSocket>,
    pub(super) direct_socket: std::net::UdpSocket,
    /// Taken only by Drop, so the flusher sees its queue close at once.
    pub(super) tx: Option<SyncSender<QueuedTransmit>>,
    pub(super) backpressure: Arc<Backpressure>,
    pub(super) budget: Arc<OutputBudget>,
    pub(super) flusher: Option<std::thread::JoinHandle<()>>,
    /// Last field, so it drops after every descriptor this socket holds; the
    /// flusher thread holds a clone that drops after its own socket handle.
    pub(super) release: Arc<()>,
}

impl std::fmt::Debug for BatchedUdpSocket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BatchedUdpSocket").finish()
    }
}

#[cfg(test)]
static PANIC_ON_START: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl BatchedUdpSocket {
    pub(crate) fn spawn(
        inner: Arc<dyn AsyncUdpSocket>,
        flusher_socket: std::net::UdpSocket,
        batch: usize,
        wait: Duration,
    ) -> io::Result<Self> {
        if !(MIN_BATCH..=MAX_BATCH).contains(&batch) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid UDP batch size",
            ));
        }
        if configured_eagain_mode() != SendEagainMode::Wait {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "UDP batch output requires EAGAIN wait mode",
            ));
        }
        let direct_socket = flusher_socket.try_clone()?;
        let (tx, rx) = sync_channel::<QueuedTransmit>(batch);
        let backpressure = Arc::new(Backpressure {
            diagnostics: crate::send_path_diagnostics::register("udp-socket"),
            ..Backpressure::default()
        });
        let flusher_backpressure = Arc::clone(&backpressure);
        let release = Arc::new(());
        let flusher_release = Arc::clone(&release);
        let flusher = std::thread::Builder::new()
            .name("wt-udp-send-batch".to_string())
            .spawn(move || {
                // Declared first, so it drops after `flusher_socket`, which
                // the loop consumes.
                let _release = flusher_release;
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    #[cfg(test)]
                    if PANIC_ON_START.swap(false, Ordering::SeqCst) {
                        panic!("flusher failure probe");
                    }
                    flusher_loop(rx, flusher_socket, batch, wait, &flusher_backpressure)
                }));
                if outcome.is_err() {
                    flusher_backpressure.fail(io::Error::other("UDP flusher panicked"));
                }
            })?;
        Ok(Self {
            inner,
            direct_socket,
            tx: Some(tx),
            backpressure,
            budget: OutputBudget::new(batch),
            flusher: Some(flusher),
            release,
        })
    }
}

impl Drop for BatchedUdpSocket {
    fn drop(&mut self) {
        // A poller may outlive its socket on rebind. Publish cancellation before
        // releasing accepted output, wake that poller, and join the owned thread.
        self.backpressure.fail(io::Error::new(
            io::ErrorKind::ConnectionAborted,
            "UDP batch socket closed",
        ));
        // A flusher waiting for its next transmit wakes on the closed queue
        // rather than at its next control poll, up to 100 ms later.
        drop(self.tx.take());
        if let Some(flusher) = self.flusher.take() {
            // Waking a cancelled task can release its last socket reference on
            // this very flusher. It is already cancelled and will return from
            // the control-checked loop; joining ourselves would panic/deadlock.
            if flusher.thread().id() != std::thread::current().id() {
                let _ = flusher.join();
            }
        }
    }
}

impl AsyncUdpSocket for BatchedUdpSocket {
    fn create_io_poller(self: Arc<Self>) -> std::pin::Pin<Box<dyn UdpPoller>> {
        Box::pin(RingPoller::new(Arc::clone(&self.backpressure)))
    }

    fn try_send(&self, transmit: &Transmit) -> io::Result<()> {
        self.backpressure.check()?;
        if transmit.contents.len() > MAX_TRANSMIT_BYTES
            || transmit
                .segment_size
                .is_some_and(|segment| segment == 0 || segment > u16::MAX as usize)
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let peer = transmit.destination;
        let seen = self.backpressure.generation();
        let result = dispatch_priority_or_ring(
            crate::datagram_reflector::take_ring_bypass(peer),
            || try_send_priority(&self.direct_socket, transmit),
            || {
                let credit = match self.budget.reserve(transmit.contents.len()) {
                    Ok(credit) => credit,
                    Err(_) => return RingEnqueue::Full,
                };
                let mut queued =
                    QueuedTransmit::new(transmit, self.backpressure.diagnostics.as_ref());
                queued._capacity = Some(credit);
                let Some(tx) = &self.tx else {
                    return RingEnqueue::Disconnected;
                };
                match tx.try_send(queued) {
                    Ok(()) => RingEnqueue::Accepted,
                    Err(TrySendError::Full(queued)) => {
                        queued.rejected();
                        RingEnqueue::Full
                    }
                    Err(TrySendError::Disconnected(queued)) => {
                        queued.rejected();
                        RingEnqueue::Disconnected
                    }
                }
            },
            || crate::datagram_reflector::restore_ring_bypass(peer),
            || {
                let _ = crate::datagram_reflector::take_ring_bypass(peer);
            },
            || {
                BLOCKED.fetch_add(1, Ordering::Relaxed);
                self.backpressure.block(seen);
            },
        );
        if let Err(error) = &result {
            if error.kind() != io::ErrorKind::WouldBlock {
                self.backpressure.fail(StoredError::capture(error).to_io());
            }
        }
        // A flusher failure racing an enqueue is sticky: even if the ring took
        // the allocation, this call must not hide the terminal disposition.
        self.backpressure.check()?;
        result
    }

    fn poll_recv(
        &self,
        cx: &mut std::task::Context,
        bufs: &mut [io::IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> std::task::Poll<io::Result<usize>> {
        if let Err(error) = self.backpressure.check() {
            return Poll::Ready(Err(error));
        }
        let waker = cx.waker().clone();
        let previous = self
            .backpressure
            .recv_waker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .replace(waker);
        drop(previous);
        let result = self.inner.poll_recv(cx, bufs, meta);
        // The endpoint can be waiting only for input after accepting output.
        // Register/recheck closes the asynchronous send-failure wakeup race.
        if let Err(error) = self.backpressure.check() {
            let removed = self
                .backpressure
                .recv_waker
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            drop(removed);
            return Poll::Ready(Err(error));
        }
        if result.is_ready() {
            let removed = self
                .backpressure
                .recv_waker
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            drop(removed);
        }
        result
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.inner.local_addr()
    }

    fn max_transmit_segments(&self) -> usize {
        self.inner.max_transmit_segments()
    }

    fn max_receive_segments(&self) -> usize {
        self.inner.max_receive_segments()
    }

    fn may_fragment(&self) -> bool {
        self.inner.may_fragment()
    }
}

#[tokio::test]
async fn flusher_panic_closes_the_socket_instead_of_leaving_a_stalled_driver() {
    if std::env::var_os("WT_TEST_DIAGNOSTIC_CHILD").is_none() {
        crate::lib_tests::diagnostic_child(false);
        return;
    }
    let sender = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    sender.set_nonblocking(true).unwrap();
    let worker = sender.try_clone().unwrap();
    let inner =
        wtransport::quinn::Runtime::wrap_udp_socket(&wtransport::quinn::TokioRuntime, sender)
            .unwrap();
    PANIC_ON_START.store(true, Ordering::SeqCst);
    let mut socket = BatchedUdpSocket::spawn(inner, worker, 16, Duration::ZERO).unwrap();
    socket.flusher.take().unwrap().join().unwrap();
    let error = socket.backpressure.check().unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Other);
    assert!(
        error.to_string().contains("UDP batch output terminated"),
        "{error}"
    );
}
