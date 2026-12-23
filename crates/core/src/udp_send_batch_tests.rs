use std::sync::atomic::AtomicBool;

struct WakeCounter(std::sync::atomic::AtomicUsize);
impl std::task::Wake for WakeCounter {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn repoll_replaces_the_waker_and_ready_removes_registration() {
    let backpressure = Arc::new(Backpressure::default());
    backpressure.block(backpressure.generation());
    let mut poller = Box::pin(RingPoller::new(Arc::clone(&backpressure)));
    let old = Arc::new(WakeCounter(0.into()));
    let replacement = Arc::new(WakeCounter(0.into()));
    let old_waker = Waker::from(Arc::clone(&old));
    let new_waker = Waker::from(Arc::clone(&replacement));
    assert!(
        poller
            .as_mut()
            .poll_writable(&mut Context::from_waker(&old_waker))
            .is_pending()
    );
    assert!(
        poller
            .as_mut()
            .poll_writable(&mut Context::from_waker(&new_waker))
            .is_pending()
    );
    backpressure.drained();
    assert_eq!(old.0.load(Ordering::SeqCst), 0);
    assert_eq!(replacement.0.load(Ordering::SeqCst), 1);
    assert!(matches!(
        poller
            .as_mut()
            .poll_writable(&mut Context::from_waker(&new_waker)),
        Poll::Ready(Ok(()))
    ));
    assert!(backpressure.wakers.lock().unwrap().is_empty());
}

#[test]
fn independent_waiters_cancel_and_rebind_without_retained_storage() {
    let old_socket = Arc::new(Backpressure::default());
    let new_socket = Arc::new(Backpressure::default());
    old_socket.block(old_socket.generation());
    new_socket.block(new_socket.generation());
    let mut cx = Context::from_waker(Waker::noop());
    let mut pollers: Vec<_> = (0..512)
        .map(|_| Box::pin(RingPoller::new(Arc::clone(&old_socket))))
        .collect();
    for poller in &mut pollers {
        assert!(poller.as_mut().poll_writable(&mut cx).is_pending());
    }
    assert_eq!(old_socket.wakers.lock().unwrap().len(), 512);
    pollers.truncate(256);
    assert_eq!(old_socket.wakers.lock().unwrap().len(), 256);
    // Quinn handles Rebind by replacing its socket and io_poller.
    for poller in &mut pollers {
        *poller = Box::pin(RingPoller::new(Arc::clone(&new_socket)));
        assert!(poller.as_mut().poll_writable(&mut cx).is_pending());
    }
    assert!(old_socket.wakers.lock().unwrap().is_empty());
    assert_eq!(new_socket.wakers.lock().unwrap().len(), 256);
    drop(pollers);
    assert!(new_socket.wakers.lock().unwrap().is_empty());
}

#[test]
fn drain_refill_and_stale_full_mark_leave_current_waiters_armed() {
    let backpressure = Arc::new(Backpressure::default());
    let stale = backpressure.generation();
    backpressure.block(stale);
    let counter = Arc::new(WakeCounter(0.into()));
    let waker = Waker::from(Arc::clone(&counter));
    let mut cx = Context::from_waker(&waker);
    let mut poller = Box::pin(RingPoller::new(Arc::clone(&backpressure)));
    assert!(poller.as_mut().poll_writable(&mut cx).is_pending());
    backpressure.drained();
    backpressure.block(backpressure.generation());
    // A wake for the earlier drain does not mean the refilled ring is ready.
    assert!(poller.as_mut().poll_writable(&mut cx).is_pending());
    backpressure.block(stale);
    assert_eq!(backpressure.wakers.lock().unwrap().len(), 1);
    backpressure.drained();
    assert_eq!(counter.0.load(Ordering::SeqCst), 2);
    backpressure.block(stale);
    assert!(matches!(
        poller.as_mut().poll_writable(&mut cx),
        Poll::Ready(Ok(()))
    ));
    assert!(backpressure.wakers.lock().unwrap().is_empty());
}

#[test]
#[expect(
    unsafe_code,
    reason = "the test needs a raw Waker whose clone hook drains the ring"
)]
fn drain_between_full_check_and_registration_is_rechecked_with_and_without_refill() {
    struct DrainOnClone {
        backpressure: Arc<Backpressure>,
        refill: bool,
        fired: AtomicBool,
    }
    unsafe fn clone_hook(data: *const ()) -> std::task::RawWaker {
        // SAFETY: `data` came from `Arc::into_raw` of an `Arc<DrainOnClone>`
        // that the waker still owns; ManuallyDrop leaves its count alone.
        let state =
            std::mem::ManuallyDrop::new(unsafe { Arc::<DrainOnClone>::from_raw(data.cast()) });
        if !state.fired.swap(true, Ordering::SeqCst) {
            state.backpressure.drained();
            if state.refill {
                state.backpressure.block(state.backpressure.generation());
            }
        }
        std::task::RawWaker::new(Arc::into_raw(Arc::clone(&state)).cast(), &VTABLE)
    }
    unsafe fn wake(data: *const ()) {
        // SAFETY: waking by value consumes the waker's own reference.
        drop(unsafe { Arc::<DrainOnClone>::from_raw(data.cast()) });
    }
    unsafe fn wake_by_ref(_data: *const ()) {}
    unsafe fn drop_hook(data: *const ()) {
        // SAFETY: dropping the waker gives back the reference it owns.
        drop(unsafe { Arc::<DrainOnClone>::from_raw(data.cast()) });
    }
    const VTABLE: std::task::RawWakerVTable =
        std::task::RawWakerVTable::new(clone_hook, wake, wake_by_ref, drop_hook);

    for refill in [false, true] {
        let (done_tx, done_rx) = sync_channel(1);
        let worker = std::thread::spawn(move || {
            let backpressure = Arc::new(Backpressure::default());
            backpressure.block(backpressure.generation());
            let state = Arc::new(DrainOnClone {
                backpressure: Arc::clone(&backpressure),
                refill,
                fired: false.into(),
            });
            // SAFETY: the waker owns the one `Arc<DrainOnClone>` reference
            // passed in, and every VTABLE entry treats `data` as exactly that.
            let waker = unsafe {
                Waker::from_raw(std::task::RawWaker::new(
                    Arc::into_raw(state).cast(),
                    &VTABLE,
                ))
            };
            let mut poller = Box::pin(RingPoller::new(Arc::clone(&backpressure)));
            let result = poller
                .as_mut()
                .poll_writable(&mut Context::from_waker(&waker));
            if refill {
                assert!(result.is_pending());
            } else {
                assert!(matches!(result, Poll::Ready(Ok(()))));
            }
            assert_eq!(
                backpressure.wakers.lock().unwrap().len(),
                usize::from(refill)
            );
            backpressure.drained();
            assert!(matches!(
                poller
                    .as_mut()
                    .poll_writable(&mut Context::from_waker(&waker)),
                Poll::Ready(Ok(()))
            ));
            drop(poller);
            assert!(backpressure.wakers.lock().unwrap().is_empty());
            done_tx.send(()).unwrap();
        });
        done_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("registration race deadlocked");
        worker.join().unwrap();
    }
}

#[test]
fn drain_wakes_outside_the_registry_lock() {
    struct LockCheckingWake(std::sync::Weak<Backpressure>, AtomicU64);
    impl std::task::Wake for LockCheckingWake {
        fn wake(self: Arc<Self>) {
            assert!(self.0.upgrade().unwrap().wakers.try_lock().is_ok());
            self.1.fetch_add(1, Ordering::SeqCst);
        }
    }
    let backpressure = Arc::new(Backpressure::default());
    backpressure.block(backpressure.generation());
    let probe = Arc::new(LockCheckingWake(
        Arc::downgrade(&backpressure),
        AtomicU64::new(0),
    ));
    let waker = Waker::from(Arc::clone(&probe));
    let mut poller = Box::pin(RingPoller::new(Arc::clone(&backpressure)));
    assert!(
        poller
            .as_mut()
            .poll_writable(&mut Context::from_waker(&waker))
            .is_pending()
    );
    backpressure.drained();
    assert_eq!(probe.1.load(Ordering::SeqCst), 1);
}

#[test]
fn partial_batch_eagain_resume_never_resends_the_accepted_prefix() {
    let mut accepted = Vec::new();
    let mut calls = 0;
    let mut waits = 0;
    let outcome = drive_send_batch(
        5,
        SendEagainMode::Wait,
        |offset, remaining| {
            calls += 1;
            match calls {
                1 => {
                    accepted.extend(offset..offset + 2);
                    Ok(2)
                }
                2 | 3 => {
                    assert_eq!((offset, remaining), (2, 3));
                    Err(io::ErrorKind::WouldBlock.into())
                }
                4 => {
                    accepted.extend(offset..offset + remaining);
                    Ok(remaining)
                }
                _ => panic!("unbounded send retry"),
            }
        },
        || {
            waits += 1;
            Ok(())
        },
    );
    assert_eq!(outcome, SendBatchOutcome::Complete { sent: 5 });
    assert_eq!(accepted, vec![0, 1, 2, 3, 4]);
    assert_eq!(waits, 2);
}

#[test]
fn batch_wait_failure_and_zero_progress_are_terminal() {
    let outcome = drive_send_batch(
        3,
        SendEagainMode::Wait,
        |_, _| Err(io::ErrorKind::WouldBlock.into()),
        || Err(io::ErrorKind::ConnectionAborted.into()),
    );
    assert!(
        matches!(outcome, SendBatchOutcome::Error { sent: 0, remaining: 3, error }
        if error.kind == io::ErrorKind::ConnectionAborted)
    );
    let outcome = drive_send_batch(
        3,
        SendEagainMode::Wait,
        |_, _| Ok(0),
        || panic!("zero progress is terminal"),
    );
    assert!(matches!(outcome, SendBatchOutcome::Error { error, .. }
        if error.kind == io::ErrorKind::WriteZero));
}

fn segmented_output() -> OwnedTransmit {
    OwnedTransmit {
        destination: "127.0.0.1:1234".parse().unwrap(),
        ecn: Some(EcnCodepoint::Ect0),
        contents: vec![0, 1, 2, 3, 4],
        segment_size: Some(2),
        src_ip: Some("127.0.0.1".parse().unwrap()),
    }
}

#[test]
fn gso_fallback_retains_each_segment_and_metadata_until_accepted() {
    let owned = segmented_output();
    let mut accepted = Vec::new();
    let mut calls = 0;
    let mut waits = 0;
    drive_fallback(
        &owned,
        |segment| {
            calls += 1;
            assert_eq!(segment.destination, owned.destination);
            assert_eq!(segment.ecn, owned.ecn);
            assert_eq!(segment.src_ip, owned.src_ip);
            assert_eq!(segment.segment_size, None);
            if calls == 2 || calls == 3 {
                assert_eq!(segment.contents, &[2, 3]);
                return Err(io::ErrorKind::WouldBlock.into());
            }
            accepted.push(segment.contents.to_vec());
            Ok(())
        },
        || {
            waits += 1;
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(accepted, vec![vec![0, 1], vec![2, 3], vec![4]]);
    assert_eq!(waits, 2);
}

#[test]
fn fallback_hard_error_and_cancelled_wait_stop_without_accepting_suffix() {
    let owned = segmented_output();
    let mut calls = 0;
    let error = drive_fallback(
        &owned,
        |_| {
            calls += 1;
            if calls == 1 {
                Ok(())
            } else {
                Err(io::ErrorKind::PermissionDenied.into())
            }
        },
        || panic!("hard error cannot wait"),
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(calls, 2);
    let error = drive_fallback(
        &owned,
        |_| Err(io::ErrorKind::WouldBlock.into()),
        || Err(io::ErrorKind::ConnectionAborted.into()),
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::ConnectionAborted);
}

#[test]
fn count_and_byte_credits_cover_pending_storage_and_release_on_drop() {
    let count_budget = OutputBudget::new(2);
    let credits: Vec<_> = (0..4).map(|_| count_budget.reserve(1).unwrap()).collect();
    assert!(
        matches!(count_budget.reserve(1), Err(error) if error.kind() == io::ErrorKind::WouldBlock)
    );
    assert_eq!(*count_budget.usage.lock().unwrap(), (4, 4));
    drop(credits);
    assert_eq!(*count_budget.usage.lock().unwrap(), (0, 0));
    let byte_budget = Arc::new(OutputBudget {
        max_count: 4,
        max_bytes: 5,
        usage: Mutex::new((0, 0)),
    });
    let first = byte_budget.reserve(3).unwrap();
    assert!(
        matches!(byte_budget.reserve(3), Err(error) if error.kind() == io::ErrorKind::WouldBlock)
    );
    let second = byte_budget.reserve(2).unwrap();
    assert_eq!(*byte_budget.usage.lock().unwrap(), (2, 5));
    drop((first, second));
    assert_eq!(*byte_budget.usage.lock().unwrap(), (0, 0));
}

fn local_socket() -> (tokio::runtime::Runtime, Arc<BatchedUdpSocket>) {
    use super::*;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let guard = runtime.enter();
    let raw = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    raw.set_nonblocking(true).unwrap();
    let inner = wtransport::quinn::Runtime::wrap_udp_socket(
        &wtransport::quinn::TokioRuntime,
        raw.try_clone().unwrap(),
    )
    .unwrap();
    let socket = Arc::new(BatchedUdpSocket::spawn(inner, raw, 2, Duration::ZERO).unwrap());
    drop(guard);
    (runtime, socket)
}

#[test]
fn invalid_batch_setup_returns_an_io_error() {
    let (_runtime, socket) = local_socket();
    let raw = socket.direct_socket.try_clone().unwrap();
    let error =
        BatchedUdpSocket::spawn(Arc::clone(&socket.inner), raw, 0, Duration::ZERO).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
}

#[test]
fn a_poisoned_control_lock_still_publishes_the_first_error() {
    let control = Backpressure::default();
    let _ = std::panic::catch_unwind(|| {
        let _held = control.control_lock.lock().unwrap();
        panic!("poison control");
    });
    assert!(control.wait_control(Duration::ZERO).is_ok());
    control.fail(io::ErrorKind::BrokenPipe.into());
    control.fail(io::ErrorKind::ConnectionReset.into());
    assert_eq!(
        control.check().unwrap_err().kind(),
        io::ErrorKind::BrokenPipe
    );
    assert_eq!(
        control
            .wait_control(Duration::from_secs(1))
            .unwrap_err()
            .kind(),
        io::ErrorKind::BrokenPipe
    );
}

#[test]
fn poisoned_credit_accounting_preserves_the_original_limit() {
    let budget = OutputBudget::new(2);
    let held = budget.reserve(9).unwrap();
    let _ = std::panic::catch_unwind(|| {
        let _guard = budget.usage.lock().unwrap();
        panic!("poison intact credits");
    });
    let other: Vec<_> = (1..budget.max_count)
        .map(|_| budget.reserve(1).unwrap())
        .collect();
    assert!(matches!(budget.reserve(1), Err(e) if e.kind() == io::ErrorKind::WouldBlock));
    drop((held, other));
    assert_eq!(
        *budget
            .usage
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        (0, 0)
    );
}

fn controlled_socket<F>(flush: F) -> (tokio::runtime::Runtime, Arc<BatchedUdpSocket>)
where
    F: Fn(&Backpressure, &[QueuedTransmit]) -> io::Result<()> + Send + 'static,
{
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let guard = runtime.enter();
    let raw = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    raw.set_nonblocking(true).unwrap();
    let inner = wtransport::quinn::Runtime::wrap_udp_socket(
        &wtransport::quinn::TokioRuntime,
        raw.try_clone().unwrap(),
    )
    .unwrap();
    let (tx, rx) = sync_channel(2);
    let backpressure = Arc::new(Backpressure {
        diagnostics: Some(Component::test_armed("udp-socket")),
        ..Backpressure::default()
    });
    let worker = Arc::clone(&backpressure);
    let flusher = std::thread::spawn(move || {
        run_flusher(rx, 2, Duration::ZERO, &worker, |pending| {
            flush(&worker, pending)
        });
    });
    let socket = Arc::new(BatchedUdpSocket {
        inner,
        direct_socket: raw,
        tx: Some(tx),
        backpressure,
        budget: OutputBudget::new(2),
        flusher: Some(flusher),
        release: Arc::default(),
    });
    drop(guard);
    (runtime, socket)
}

#[test]
fn quinn_poll_before_send_blocks_full_ring_before_any_peer_hint_is_inspected() {
    let (entered_tx, entered_rx) = sync_channel(1);
    let (_runtime, socket) = controlled_socket(move |control, pending| {
        entered_tx.send(pending.len()).unwrap();
        control.wait_control(Duration::from_secs(2))
    });
    let transmit = segmented_output();
    socket.try_send(&transmit.as_transmit()).unwrap();
    assert_eq!(entered_rx.recv_timeout(Duration::from_secs(1)).unwrap(), 1);
    socket.try_send(&transmit.as_transmit()).unwrap();
    socket.try_send(&transmit.as_transmit()).unwrap();
    assert_eq!(
        socket.try_send(&transmit.as_transmit()).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    let mut hinted_peer = Arc::clone(&socket).create_io_poller();
    let mut unrelated_peer = Arc::clone(&socket).create_io_poller();
    let mut cx = Context::from_waker(Waker::noop());
    let mut hint_inspections = 0;
    for _ in 0..1000 {
        for poller in [&mut hinted_peer, &mut unrelated_peer] {
            // Quinn 0.11.11 connection.rs:1031 polls before socket.try_send.
            if poller.as_mut().poll_writable(&mut cx).is_ready() {
                hint_inspections += 1;
                let _ = socket.try_send(&transmit.as_transmit());
            }
        }
    }
    assert_eq!(
        hint_inspections, 0,
        "no peer may release socket-wide ring pressure"
    );
    assert_eq!(socket.backpressure.wakers.lock().unwrap().len(), 2);
}

#[test]
fn shutdown_while_fallback_waits_joins_and_releases_only_after_terminal_error() {
    let (entered_tx, entered_rx) = sync_channel(1);
    let (_runtime, socket) = controlled_socket(move |control, pending| {
        let entered = std::cell::Cell::new(false);
        drive_fallback(
            &pending[0],
            |_| Err(io::ErrorKind::WouldBlock.into()),
            || {
                if !entered.replace(true) {
                    entered_tx.send(()).unwrap();
                }
                control.wait_control(Duration::from_secs(2))
            },
        )
    });
    let transmit = segmented_output();
    socket.try_send(&transmit.as_transmit()).unwrap();
    entered_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    socket.try_send(&transmit.as_transmit()).unwrap();
    let control = Arc::clone(&socket.backpressure);
    let budget = Arc::clone(&socket.budget);
    assert_eq!(*budget.usage.lock().unwrap(), (2, 10));
    let mut poller = Arc::clone(&socket).create_io_poller();
    control.block(control.generation());
    let counter = Arc::new(WakeCounter(0.into()));
    let waker = Waker::from(Arc::clone(&counter));
    let mut cx = Context::from_waker(&waker);
    assert!(poller.as_mut().poll_writable(&mut cx).is_pending());
    let (closed_tx, closed_rx) = sync_channel(1);
    let closer = std::thread::spawn(move || {
        drop(socket);
        closed_tx.send(()).unwrap();
    });
    closed_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("owned flusher did not join within the shutdown bound");
    closer.join().unwrap();
    assert_eq!(
        control.check().unwrap_err().kind(),
        io::ErrorKind::ConnectionAborted
    );
    assert_eq!(*budget.usage.lock().unwrap(), (0, 0));
    assert_eq!(counter.0.load(Ordering::SeqCst), 1);
    assert!(
        matches!(poller.as_mut().poll_writable(&mut cx), Poll::Ready(Err(error))
        if error.kind() == io::ErrorKind::ConnectionAborted)
    );
    let snap = control.diagnostics.as_ref().unwrap().test_snapshot();
    for index in 1..=3 {
        assert_eq!(snap["gauges"][index]["gauge"]["current"], 0);
    }
}

#[test]
fn dropping_last_socket_from_a_flusher_wakeup_cannot_join_its_own_thread() {
    struct DropSocketOnWake {
        socket: Mutex<Option<Arc<BatchedUdpSocket>>>,
        done: SyncSender<()>,
    }
    impl std::task::Wake for DropSocketOnWake {
        fn wake(self: Arc<Self>) {
            let socket = self.socket.lock().unwrap().take();
            drop(socket);
            self.done.send(()).unwrap();
        }
    }
    let (release_tx, release_rx) = sync_channel(1);
    let (_runtime, socket) = controlled_socket(move |_, _| {
        release_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        Ok(())
    });
    let control = Arc::clone(&socket.backpressure);
    let (done_tx, done_rx) = sync_channel(1);
    let waker = Waker::from(Arc::new(DropSocketOnWake {
        socket: Mutex::new(Some(Arc::clone(&socket))),
        done: done_tx,
    }));
    socket.try_send(&segmented_output().as_transmit()).unwrap();
    control.block(control.generation());
    let mut poller = Arc::clone(&socket).create_io_poller();
    assert!(
        poller
            .as_mut()
            .poll_writable(&mut Context::from_waker(&waker))
            .is_pending()
    );
    drop(waker);
    drop(socket);
    release_tx.send(()).unwrap();
    done_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("wakeup could not finish socket close");
    assert_eq!(
        control.check().unwrap_err().kind(),
        io::ErrorKind::ConnectionAborted
    );
}

#[test]
#[expect(
    unsafe_code,
    reason = "the test needs a raw Waker that observes where it is dropped"
)]
fn receive_waker_removal_drops_outside_lock_on_ready_and_terminal_race() {
    struct Probe {
        control: Arc<Backpressure>,
        drops: AtomicU64,
        locked_drops: AtomicU64,
    }
    unsafe fn clone_probe(data: *const ()) -> std::task::RawWaker {
        // SAFETY: `data` is a live `Arc<Probe>` pointer owned by the waker
        // being cloned; the clone takes its own count.
        unsafe { Arc::increment_strong_count(data.cast::<Probe>()) };
        std::task::RawWaker::new(data, &VTABLE)
    }
    unsafe fn drop_probe(data: *const ()) {
        // SAFETY: dropping the waker gives back the reference it owns.
        let probe = unsafe { Arc::from_raw(data.cast::<Probe>()) };
        probe.drops.fetch_add(1, Ordering::SeqCst);
        if probe.control.recv_waker.try_lock().is_err() {
            probe.locked_drops.fetch_add(1, Ordering::SeqCst);
        }
    }
    unsafe fn wake_probe(data: *const ()) {
        // SAFETY: waking by value hands over the same owned reference.
        unsafe { drop_probe(data) };
    }
    unsafe fn wake_by_ref_probe(_: *const ()) {}
    const VTABLE: std::task::RawWakerVTable =
        std::task::RawWakerVTable::new(clone_probe, wake_probe, wake_by_ref_probe, drop_probe);
    #[derive(Debug)]
    struct ReceiveFixture {
        control: std::sync::Weak<Backpressure>,
        terminal: bool,
    }
    impl AsyncUdpSocket for ReceiveFixture {
        fn create_io_poller(self: Arc<Self>) -> std::pin::Pin<Box<dyn UdpPoller>> {
            Box::pin(RingPoller::new(self.control.upgrade().unwrap()))
        }
        fn try_send(&self, _: &Transmit<'_>) -> io::Result<()> {
            unreachable!()
        }
        fn poll_recv(
            &self,
            _: &mut Context<'_>,
            _: &mut [io::IoSliceMut<'_>],
            _: &mut [RecvMeta],
        ) -> Poll<io::Result<usize>> {
            if self.terminal {
                // Deterministic publication window before fail() can wake
                // the receive waiter: poll_recv's recheck owns removal.
                let control = self.control.upgrade().unwrap();
                control
                    .terminal
                    .set(StoredError::capture(&io::ErrorKind::BrokenPipe.into()))
                    .unwrap();
                Poll::Pending
            } else {
                Poll::Ready(Ok(0))
            }
        }
        fn local_addr(&self) -> io::Result<SocketAddr> {
            Ok("127.0.0.1:0".parse().unwrap())
        }
    }
    for terminal in [false, true] {
        let (_runtime, mut socket) = local_socket();
        let control = Arc::clone(&socket.backpressure);
        Arc::get_mut(&mut socket).unwrap().inner = Arc::new(ReceiveFixture {
            control: Arc::downgrade(&control),
            terminal,
        });
        let probe = Arc::new(Probe {
            control,
            drops: AtomicU64::new(0),
            locked_drops: AtomicU64::new(0),
        });
        // SAFETY: the waker owns the cloned `Arc<Probe>` reference passed in,
        // and every VTABLE entry treats `data` as exactly that.
        let waker = unsafe {
            Waker::from_raw(std::task::RawWaker::new(
                Arc::into_raw(Arc::clone(&probe)).cast(),
                &VTABLE,
            ))
        };
        let mut bytes = [0; 8];
        let mut bufs = [io::IoSliceMut::new(&mut bytes)];
        let mut meta = [RecvMeta::default()];
        let result = socket.poll_recv(&mut Context::from_waker(&waker), &mut bufs, &mut meta);
        if terminal {
            assert!(matches!(result, Poll::Ready(Err(e)) if e.kind() == io::ErrorKind::BrokenPipe));
        } else {
            assert!(matches!(result, Poll::Ready(Ok(0))));
        }
        assert!(
            probe.drops.load(Ordering::SeqCst) > 0,
            "drop probe never ran"
        );
        assert_eq!(
            probe.locked_drops.load(Ordering::SeqCst),
            0,
            "receive removal executed a drop callback under its lock (terminal={terminal})"
        );
        assert!(probe.control.recv_waker.lock().unwrap().is_none());
    }
}

#[test]
fn terminal_error_wakes_receive_waiter_and_surfaces_on_all_io_paths() {
    let (_runtime, socket) = local_socket();
    let recv_count = Arc::new(WakeCounter(0.into()));
    let recv_waker = Waker::from(Arc::clone(&recv_count));
    let mut cx = Context::from_waker(&recv_waker);
    let mut bytes = [0; 128];
    let mut bufs = [io::IoSliceMut::new(&mut bytes)];
    let mut meta = [RecvMeta::default()];
    assert!(socket.poll_recv(&mut cx, &mut bufs, &mut meta).is_pending());
    socket
        .backpressure
        .fail(io::ErrorKind::PermissionDenied.into());
    assert_eq!(recv_count.0.load(Ordering::SeqCst), 1);
    socket
        .backpressure
        .fail(io::ErrorKind::ConnectionAborted.into());
    assert_eq!(
        socket
            .try_send(&segmented_output().as_transmit())
            .unwrap_err()
            .kind(),
        io::ErrorKind::PermissionDenied
    );
    let mut poller = Arc::clone(&socket).create_io_poller();
    assert!(
        matches!(poller.as_mut().poll_writable(&mut cx), Poll::Ready(Err(error))
        if error.kind() == io::ErrorKind::PermissionDenied)
    );
    assert!(
        matches!(socket.poll_recv(&mut cx, &mut bufs, &mut meta), Poll::Ready(Err(error))
        if error.kind() == io::ErrorKind::PermissionDenied)
    );
}

fn run_batch_child(child_key: &str, expected: &str, batch: &str, mode: &str) {
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .env(child_key, expected)
        .env("WEBTRANSPORT_NATIVE_UDP_SEND_BATCH", batch)
        .env("WEBTRANSPORT_NATIVE_UDP_SEND_EAGAIN_MODE", mode);
    crate::test_support::run_exact_child(
        command,
        std::thread::current().name().unwrap(),
        std::time::Duration::from_secs(10),
    )
    .unwrap_or_else(|e| panic!("batch={batch}, mode={mode}: {e}"));
}

#[test]
fn batch_zero_runtime_returns_the_stock_quinn_socket_and_poller() {
    const CHILD: &str = "WT_TEST_STOCK_SOCKET_CHILD";
    if std::env::var_os(CHILD).is_none() {
        run_batch_child(CHILD, "1", "0", "wait");
        return;
    }
    assert_eq!(configured_batch(), None);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let guard = runtime.enter();
    let raw = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let socket = wtransport::quinn::Runtime::wrap_udp_socket(
        &BatchedRuntime::new(
            wtransport::quinn::TokioRuntime,
            Arc::default(),
            Arc::default(),
        ),
        raw,
    )
    .unwrap();
    assert!(!format!("{socket:?}").contains("BatchedUdpSocket"));
    let poller = socket.create_io_poller();
    assert!(!format!("{poller:?}").contains("RingPoller"));
    drop(guard);
}

#[test]
fn accepted_hard_failure_is_sticky_on_the_socket() {
    use super::*;
    let (entered_tx, entered_rx) = sync_channel(1);
    let (release_tx, release_rx) = sync_channel(1);
    let (_runtime, socket) = controlled_socket(move |_, pending| {
        assert_eq!(pending.len(), 1);
        entered_tx.send(()).unwrap();
        // Initial ownership transfer must complete before the injected
        // failure; try_send legitimately reports a concurrent failure.
        release_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        Err(io::ErrorKind::PermissionDenied.into())
    });
    let transmit = Transmit {
        destination: "[::1]:1234".parse().unwrap(),
        ecn: None,
        contents: &[1],
        segment_size: None,
        src_ip: None,
    };
    assert!(socket.try_send(&transmit).is_ok());
    entered_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    assert_eq!(*socket.budget.usage.lock().unwrap(), (1, 1));
    release_tx.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while socket.backpressure.terminal.get().is_none() {
        assert!(
            Instant::now() < deadline,
            "flusher did not publish the injected failure"
        );
        std::thread::yield_now();
    }
    assert_eq!(
        socket.try_send(&transmit).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    while socket.budget.usage.lock().unwrap().0 != 0 {
        assert!(
            Instant::now() < deadline,
            "failed output ownership was not released"
        );
        std::thread::yield_now();
    }
    assert_eq!(*socket.budget.usage.lock().unwrap(), (0, 0));
}

#[test]
fn oversized_transmit_is_rejected_before_ownership_transfer() {
    use super::*;
    let (_runtime, socket) = local_socket();
    // Quinn 0.11.11 limits a transmit to ten u16-sized UDP segments.
    let contents = vec![0; 10 * u16::MAX as usize + 1];
    let error = socket
        .try_send(&Transmit {
            destination: "127.0.0.1:1234".parse().unwrap(),
            ecn: None,
            contents: &contents,
            segment_size: Some(1200),
            src_ip: None,
        })
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
}

#[test]
fn repeated_pending_polls_keep_one_owned_registration_and_drop_cancels_it() {
    use super::*;
    let backpressure = Arc::new(Backpressure::default());
    backpressure.block(backpressure.generation());
    let mut poller = Box::pin(RingPoller::new(Arc::clone(&backpressure)));
    let mut cx = Context::from_waker(Waker::noop());
    for _ in 0..100_000 {
        assert!(poller.as_mut().poll_writable(&mut cx).is_pending());
    }
    assert_eq!(backpressure.wakers.lock().unwrap().len(), 1);
    drop(poller);
    assert!(backpressure.wakers.lock().unwrap().is_empty());
}

#[test]
fn disconnected_enqueue_is_a_terminal_error_not_success() {
    use super::*;
    let result = dispatch_priority_or_ring(
        false,
        || panic!("no hint"),
        || RingEnqueue::Disconnected,
        || {},
        || {},
        || {},
    );
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::BrokenPipe);
}

#[test]
fn queued_output_diagnostics_keep_residence_separate_from_socket_wait_and_storage() {
    use super::*;
    let diagnostics = Component::test_armed("udp-socket");
    let transmit = Transmit {
        destination: "127.0.0.1:1234".parse().unwrap(),
        ecn: None,
        contents: &[1, 2, 3],
        segment_size: None,
        src_ip: None,
    };
    let mut queued = QueuedTransmit::new(&transmit, Some(&diagnostics));
    QueuedTransmit::new(&transmit, Some(&diagnostics)).rejected();
    assert_eq!(
        diagnostics.test_snapshot()["gauges"][1]["gauge"]["current"],
        1
    );
    assert_eq!(
        diagnostics.test_snapshot()["gauges"][2]["gauge"]["current"],
        3
    );
    std::thread::sleep(Duration::from_millis(8));
    diagnostics.test_advance(2);
    queued.dequeued();
    // The kernel wait starts only after dequeue; storage remains owned.
    diagnostics
        .start(IntervalKind::FlusherEagain)
        .unwrap()
        .finish();
    let snap = diagnostics.test_snapshot();
    let queue_hist = &snap["phases"][0]["intervals"][4]["histogram"];
    assert_eq!(queue_hist["count"], 1);
    assert_eq!(queue_hist["crossedPhase"], 1);
    assert_eq!(queue_hist["rejected"], 1);
    assert!(
        queue_hist["buckets"].as_array().unwrap()[..13]
            .iter()
            .all(|n| n == 0)
    );
    assert_eq!(snap["phases"][1]["intervals"][3]["histogram"]["count"], 1);
    assert_eq!(snap["gauges"][1]["gauge"]["current"], 1);
    assert_eq!(snap["gauges"][2]["gauge"]["phaseHighWater"][1], 6);
    drop(queued);
    let snap = diagnostics.test_snapshot();
    assert_eq!(snap["gauges"][1]["gauge"]["current"], 0);
    assert_eq!(snap["gauges"][2]["gauge"]["current"], 0);
    assert_eq!(snap["errors"], 0);
}

#[test]
fn ring_episode_and_waiter_gauges_follow_actual_block_drain_lifecycle() {
    use super::*;
    let diagnostics = Component::test_armed("udp-socket");
    let backpressure = Backpressure {
        diagnostics: Some(Arc::clone(&diagnostics)),
        ..Backpressure::default()
    };
    let mut cx = Context::from_waker(Waker::noop());
    let generation = backpressure.generation();
    backpressure.block(generation);
    backpressure.block(generation); // not a second independent full interval
    assert!(backpressure.poll_writable(0, &mut cx).is_pending());
    diagnostics.test_advance(2);
    backpressure.drained();
    let snap = diagnostics.test_snapshot();
    assert_eq!(snap["phases"][0]["intervals"][2]["histogram"]["count"], 1);
    assert_eq!(
        snap["phases"][0]["intervals"][2]["histogram"]["crossedPhase"],
        1
    );
    assert_eq!(
        snap["phases"][0]["intervals"][2]["histogram"]["rejected"],
        1
    );
    assert_eq!(snap["gauges"][3]["gauge"]["phaseHighWater"][1], 1);
    assert_eq!(snap["gauges"][3]["gauge"]["phaseHighWater"][2], 1);
    assert_eq!(snap["gauges"][3]["gauge"]["current"], 0);
    assert_eq!(snap["errors"], 0);
}
use super::*;

#[test]
fn parses_off_and_the_bounded_range() {
    assert_eq!(parse_batch(None), Ok(None));
    assert_eq!(parse_batch(Some("")), Ok(None));
    assert_eq!(parse_batch(Some("0")), Ok(None));
    assert_eq!(parse_batch(Some("2")), Ok(Some(2)));
    assert_eq!(parse_batch(Some(" 64 ")), Ok(Some(64)));
    assert_eq!(parse_batch(Some("1024")), Ok(Some(1024)));
    assert!(parse_batch(Some("1")).is_err());
    assert!(parse_batch(Some("1025")).is_err());
    assert!(parse_batch(Some("many")).is_err());
}

#[test]
fn parses_the_gather_wait() {
    assert_eq!(parse_wait(None), Ok(Duration::ZERO));
    assert_eq!(parse_wait(Some("")), Ok(Duration::ZERO));
    assert_eq!(parse_wait(Some("250")), Ok(Duration::from_micros(250)));
    assert_eq!(parse_wait(Some("0")), Ok(Duration::ZERO));
    assert_eq!(parse_wait(Some(" 5000 ")), Ok(Duration::from_micros(5000)));
    assert!(parse_wait(Some("5001")).is_err());
    assert!(parse_wait(Some("-1")).is_err());
}

#[test]
fn parses_the_eagain_mode() {
    assert_eq!(parse_eagain_mode(None), Ok(SendEagainMode::Wait));
    assert_eq!(parse_eagain_mode(Some("")), Ok(SendEagainMode::Wait));
    assert_eq!(parse_eagain_mode(Some("wait")), Ok(SendEagainMode::Wait));
    assert_eq!(parse_eagain_mode(Some(" drop ")), Ok(SendEagainMode::Drop));
    assert!(parse_eagain_mode(Some("retry")).is_err());
    assert!(parse_eagain_mode(Some("DROP")).is_err());
}

#[test]
fn batched_startup_rejects_legacy_drop_mode() {
    for batch in [MIN_BATCH, 64, MAX_BATCH] {
        assert_eq!(
            validate_batch_eagain_mode(Some(batch), SendEagainMode::Drop),
            Err("WEBTRANSPORT_NATIVE_UDP_SEND_EAGAIN_MODE must be wait when WEBTRANSPORT_NATIVE_UDP_SEND_BATCH is enabled, got 'drop'".to_string())
        );
    }
}

#[test]
fn startup_preserves_wait_defaults_and_unbatched_legacy_modes() {
    for raw_mode in [None, Some(""), Some("wait"), Some(" wait ")] {
        let mode = parse_eagain_mode(raw_mode).expect("wait mode");
        for batch in [None, Some(MIN_BATCH), Some(64), Some(MAX_BATCH)] {
            assert_eq!(validate_batch_eagain_mode(batch, mode), Ok(()));
        }
    }
    assert_eq!(
        validate_batch_eagain_mode(None, SendEagainMode::Drop),
        Ok(())
    );
}

#[test]
fn priority_send_classifies_success_would_block_gso_and_hard_error() {
    assert!(matches!(
        classify_priority_send(None, 48, || Ok(48)),
        PrioritySend::Sent
    ));
    assert!(matches!(
        classify_priority_send(None, 48, || Err(io::ErrorKind::WouldBlock.into())),
        PrioritySend::WouldBlock
    ));
    let mut called = false;
    assert!(matches!(
        classify_priority_send(Some(24), 48, || {
            called = true;
            Ok(48)
        }),
        PrioritySend::GsoFallback
    ));
    assert!(!called, "GSO must fall back without attempting direct send");
    assert!(matches!(
        classify_priority_send(None, 48, || Err(io::ErrorKind::PermissionDenied.into())),
        PrioritySend::Error(error) if error.kind() == io::ErrorKind::PermissionDenied
    ));
    assert!(matches!(
        classify_priority_send(None, 48, || Ok(12)),
        PrioritySend::Error(error) if error.kind() == io::ErrorKind::WriteZero
    ));
}

#[test]
fn direct_would_block_restores_for_ring_full_but_clears_after_ring_accepts() {
    use std::cell::Cell;

    let restored = Cell::new(0);
    let cleared = Cell::new(0);
    let blocked = Cell::new(0);
    let accepted = dispatch_priority_or_ring(
        true,
        || PrioritySend::WouldBlock,
        || RingEnqueue::Accepted,
        || restored.set(restored.get() + 1),
        || cleared.set(cleared.get() + 1),
        || blocked.set(blocked.get() + 1),
    );
    assert!(accepted.is_ok());
    assert_eq!((restored.get(), cleared.get(), blocked.get()), (1, 1, 0));

    restored.set(0);
    cleared.set(0);
    let full = dispatch_priority_or_ring(
        true,
        || PrioritySend::WouldBlock,
        || RingEnqueue::Full,
        || restored.set(restored.get() + 1),
        || cleared.set(cleared.get() + 1),
        || blocked.set(blocked.get() + 1),
    );
    assert_eq!(full.unwrap_err().kind(), io::ErrorKind::WouldBlock);
    assert_eq!((restored.get(), cleared.get(), blocked.get()), (1, 0, 1));
}

#[test]
fn direct_success_and_error_never_enter_the_ring() {
    let queued = std::cell::Cell::new(0);
    assert!(
        dispatch_priority_or_ring(
            true,
            || PrioritySend::Sent,
            || {
                queued.set(queued.get() + 1);
                RingEnqueue::Accepted
            },
            || {},
            || {},
            || {},
        )
        .is_ok()
    );
    assert_eq!(queued.get(), 0);
    let error = dispatch_priority_or_ring(
        true,
        || PrioritySend::Error(io::ErrorKind::PermissionDenied.into()),
        || {
            queued.set(queued.get() + 1);
            RingEnqueue::Accepted
        },
        || {},
        || {},
        || {},
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(queued.get(), 0);
}

#[test]
fn drop_mode_counts_the_whole_unsent_batch_on_eagain() {
    let mut waits = 0;
    let outcome = drive_send_batch(
        4,
        SendEagainMode::Drop,
        |_, _| Err(io::Error::from(io::ErrorKind::WouldBlock)),
        || {
            waits += 1;
            Ok(())
        },
    );
    assert_eq!(
        outcome,
        SendBatchOutcome::CongestionDropped {
            sent: 0,
            dropped: 4
        }
    );
    assert_eq!(waits, 0);
}

#[test]
fn drop_mode_counts_only_the_unsent_suffix_after_a_partial_send() {
    let mut calls = 0;
    let outcome = drive_send_batch(
        5,
        SendEagainMode::Drop,
        |offset, remaining| {
            calls += 1;
            if calls == 1 {
                assert_eq!((offset, remaining), (0, 5));
                Ok(2)
            } else {
                assert_eq!((offset, remaining), (2, 3));
                Err(io::Error::from(io::ErrorKind::WouldBlock))
            }
        },
        || panic!("drop mode must not wait"),
    );
    assert_eq!(
        outcome,
        SendBatchOutcome::CongestionDropped {
            sent: 2,
            dropped: 3
        }
    );
}

#[test]
fn wait_mode_retries_eagain_and_eintr_until_complete() {
    let mut calls = 0;
    let mut waits = 0;
    let outcome = drive_send_batch(
        3,
        SendEagainMode::Wait,
        |offset, remaining| {
            calls += 1;
            match calls {
                1 => Err(io::Error::from(io::ErrorKind::Interrupted)),
                2 => Err(io::Error::from(io::ErrorKind::WouldBlock)),
                3 => {
                    assert_eq!((offset, remaining), (0, 3));
                    Ok(1)
                }
                4 => {
                    assert_eq!((offset, remaining), (1, 2));
                    Ok(2)
                }
                _ => panic!("unexpected send call"),
            }
        },
        || {
            waits += 1;
            Ok(())
        },
    );
    assert_eq!(outcome, SendBatchOutcome::Complete { sent: 3 });
    assert_eq!(waits, 1);
}

/// A full ring parks the driver on the poller instead of dropping or
/// spinning: Pending while full, woken and Ready once the flusher drains.
#[test]
fn full_ring_parks_the_driver_until_drained() {
    use std::sync::atomic::AtomicUsize;
    use std::task::{Wake, Waker};

    struct Counter(AtomicUsize);
    impl Wake for Counter {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    let counter = Arc::new(Counter(AtomicUsize::new(0)));
    let waker = Waker::from(Arc::clone(&counter));
    let mut cx = Context::from_waker(&waker);
    let backpressure = Backpressure::default();

    assert!(matches!(
        backpressure.poll_writable(0, &mut cx),
        Poll::Ready(Ok(()))
    ));
    let seen = backpressure.generation();
    backpressure.block(seen);
    assert!(backpressure.poll_writable(0, &mut cx).is_pending());
    assert_eq!(counter.0.load(Ordering::SeqCst), 0);
    backpressure.drained();
    assert_eq!(counter.0.load(Ordering::SeqCst), 1, "parked driver woken");
    assert!(matches!(
        backpressure.poll_writable(0, &mut cx),
        Poll::Ready(Ok(()))
    ));
}

/// A producer that saw a full ring, then lost the race to a drain, must
/// not mark the now-empty ring full: no driver would ever be woken again.
#[test]
fn a_block_that_lost_the_race_to_a_drain_is_ignored() {
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    let backpressure = Backpressure::default();
    let seen = backpressure.generation();
    backpressure.drained();
    backpressure.block(seen);
    assert!(
        matches!(backpressure.poll_writable(0, &mut cx), Poll::Ready(Ok(()))),
        "stale block on an empty ring must not park drivers"
    );
    let seen = backpressure.generation();
    backpressure.block(seen);
    assert!(backpressure.poll_writable(0, &mut cx).is_pending());
}

fn wait_for_test_output(socket: &BatchedUdpSocket, deadline: Instant) -> io::Result<()> {
    loop {
        socket.backpressure.check()?;
        let drained = match socket.budget.usage.try_lock() {
            Ok(usage) => *usage == (0, 0),
            Err(std::sync::TryLockError::WouldBlock) => false,
            Err(std::sync::TryLockError::Poisoned(_)) => {
                return Err(io::Error::other("output credit mutex poisoned"));
            }
        };
        // Successful flush metrics precede credit release. The mutex is the
        // completion barrier; receiving UDP or observing global stats is not.
        if drained {
            return socket.backpressure.check();
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        std::thread::sleep(remaining.min(Duration::from_millis(1)));
    }
}

#[test]
fn output_completion_waits_for_its_socket_after_delivery() {
    let receiver = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    receiver
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let destination = receiver.local_addr().unwrap();
    let wire = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let published = Arc::new(AtomicU64::new(0));
    let callback_published = Arc::clone(&published);
    let (release_tx, release_rx) = sync_channel(1);
    let (_runtime, socket) = controlled_socket(move |_, pending| {
        wire.send_to(&pending[0].transmit.contents, destination)?;
        release_rx
            .recv_timeout(Duration::from_secs(2))
            .map_err(io::Error::other)?;
        callback_published.store(1, Ordering::Relaxed);
        Ok(())
    });
    socket
        .try_send(&Transmit {
            destination,
            ecn: None,
            contents: b"delivered-before-publication",
            segment_size: None,
            src_ip: None,
        })
        .unwrap();
    let mut payload = [0u8; 64];
    let received = receiver.recv(&mut payload).unwrap();
    assert_eq!(&payload[..received], b"delivered-before-publication");
    assert_eq!(published.load(Ordering::Relaxed), 0);

    // Another socket's completed send and global metrics cannot settle this one.
    let (other_done_tx, other_done_rx) = sync_channel(1);
    let (_other_runtime, other) = controlled_socket(move |_, _| {
        MESSAGES.fetch_add(1, Ordering::Relaxed);
        other_done_tx.send(()).map_err(io::Error::other)?;
        Ok(())
    });
    other.try_send(&segmented_output().as_transmit()).unwrap();
    other_done_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    wait_for_test_output(&other, Instant::now() + Duration::from_secs(1)).unwrap();
    assert_eq!(
        wait_for_test_output(&socket, Instant::now() + Duration::from_millis(20))
            .unwrap_err()
            .kind(),
        io::ErrorKind::TimedOut,
    );
    assert_eq!(published.load(Ordering::Relaxed), 0);
    release_tx.send(()).unwrap();
    wait_for_test_output(&socket, Instant::now() + Duration::from_secs(1)).unwrap();
    assert_eq!(*socket.budget.usage.lock().unwrap(), (0, 0));
    assert_eq!(published.load(Ordering::Relaxed), 1);
}

#[test]
fn output_completion_reports_failed_flush_and_releases_credits() {
    let (entered_tx, entered_rx) = sync_channel(1);
    let (release_tx, release_rx) = sync_channel(1);
    let (_runtime, socket) = controlled_socket(move |control, _| {
        entered_tx.send(()).map_err(io::Error::other)?;
        // Failure must follow initial acceptance: try_send correctly reports
        // a sticky failure if the callback publishes it before send returns.
        release_rx
            .recv_timeout(Duration::from_secs(2))
            .map_err(io::Error::other)?;
        control.fail(io::ErrorKind::ConnectionReset.into());
        Err(io::ErrorKind::ConnectionReset.into())
    });
    socket.try_send(&segmented_output().as_transmit()).unwrap();
    entered_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    assert!(socket.backpressure.check().is_ok());
    assert!(socket.budget.usage.lock().unwrap().0 > 0);
    release_tx.send(()).unwrap();
    assert_eq!(
        wait_for_test_output(&socket, Instant::now() + Duration::from_secs(1))
            .unwrap_err()
            .kind(),
        io::ErrorKind::ConnectionReset,
    );
    // Join the failed flusher so this negative also checks zero-credit state.
    let budget = Arc::clone(&socket.budget);
    let control = Arc::clone(&socket.backpressure);
    drop(socket);
    assert_eq!(*budget.usage.lock().unwrap(), (0, 0));
    assert_eq!(
        control.check().unwrap_err().kind(),
        io::ErrorKind::ConnectionReset
    );
}

#[test]
fn output_completion_rejects_terminal_error_even_with_zero_credits() {
    let (_runtime, socket) = controlled_socket(|_, _| panic!("no output was queued"));
    socket
        .backpressure
        .fail(io::ErrorKind::ConnectionReset.into());
    assert_eq!(*socket.budget.usage.lock().unwrap(), (0, 0));
    assert_eq!(
        wait_for_test_output(&socket, Instant::now() + Duration::from_secs(1))
            .unwrap_err()
            .kind(),
        io::ErrorKind::ConnectionReset,
    );
}

/// Everything the ring accepts reaches the wire, in order per source,
/// batched or not: bind a receiver, push N datagrams through a wrapped
/// sender (retrying on the WouldBlock a full ring hands back, as quinn
/// does), and read them all back.
#[test]
fn batched_sends_arrive_in_order() {
    // Socket statistics are process-wide. Other tests also inject increments.
    const CHILD: &str = "WT_TEST_ORDERED_BATCH_CHILD";
    if std::env::var_os(CHILD).is_none() {
        run_batch_child(CHILD, "1", "16", "wait");
        return;
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = runtime.enter();
    let receiver = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind receiver");
    receiver
        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .expect("read timeout");
    let destination = receiver.local_addr().expect("receiver addr");
    let sender = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind sender");
    sender.set_nonblocking(true).expect("nonblocking");
    let flusher_socket = sender.try_clone().expect("clone");
    let inner =
        wtransport::quinn::Runtime::wrap_udp_socket(&wtransport::quinn::TokioRuntime, sender)
            .expect("wrap");
    let before = stats();
    let socket =
        BatchedUdpSocket::spawn(inner, flusher_socket, 16, Duration::from_micros(250)).unwrap();
    let count = 200usize;
    let mut retries = 0;
    let send_deadline = Instant::now() + Duration::from_secs(5);
    for i in 0..count {
        let payload = format!("datagram-{i:04}");
        loop {
            let result = socket.try_send(&Transmit {
                destination,
                ecn: None,
                contents: payload.as_bytes(),
                segment_size: None,
                src_ip: None,
            });
            match result {
                Ok(()) => break,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    retries += 1;
                    assert!(Instant::now() < send_deadline, "batch send deadline");
                    std::thread::sleep(Duration::from_micros(50));
                }
                Err(e) => panic!("only WouldBlock may surface: {e}"),
            }
        }
    }
    let mut buf = [0u8; 64];
    for i in 0..count {
        let n = receiver.recv(&mut buf).expect("datagram arrives");
        assert_eq!(&buf[..n], format!("datagram-{i:04}").as_bytes());
    }
    wait_for_test_output(&socket, Instant::now() + Duration::from_secs(5))
        .expect("this socket's accepted output completed");
    let after = stats();
    assert!(socket.backpressure.check().is_ok());
    // Scheduling determines whether the ring fills. Every reported block
    // must correspond to one observed WouldBlock, including the zero case.
    assert_eq!(after.blocked - before.blocked, retries);
    assert_eq!(after.errors, before.errors);
    assert_eq!(after.dropped, before.dropped);
    assert_eq!(after.congestion_dropped, before.congestion_dropped);
    if cfg!(target_os = "linux") {
        assert_eq!(after.messages - before.messages, count as u64);
        assert_eq!(after.fallback, before.fallback);
        assert!(
            (1..=16).contains(&after.max_batch),
            "loopback scheduling may flush a single packet but cannot exceed the batch cap"
        );
    } else {
        assert_eq!(after.fallback - before.fallback, count as u64);
    }
}

#[test]
fn configured_batch_refuses_drop_before_startup() {
    // Each combination needs a fresh process because the knobs are cached.
    const CHILD: &str = "WT_TEST_BATCH_MODE_CHILD";
    if let Ok(mode) = std::env::var(CHILD) {
        let result = validate_configured_output_mode();
        if mode == "reject" {
            assert!(result.unwrap_err().contains("must be wait"));
        } else {
            assert_eq!(result, Ok(()));
        }
        return;
    }
    for (batch, mode, expected) in [
        ("2", "drop", "reject"),
        ("0", "drop", "accept"),
        ("2", "wait", "accept"),
    ] {
        run_batch_child(CHILD, expected, batch, mode);
    }
}

#[test]
fn ring_diagnostics_distinguish_full_episodes_from_repeated_marks_and_waiter_removal() {
    let diag = Component::test_armed("udp-socket");
    let counts = || {
        let snap = diag.test_snapshot();
        let full = &snap["phases"][0]["intervals"][2];
        let waiters = &snap["gauges"][3];
        assert_eq!(full["name"], "ringFull");
        assert_eq!(waiters["name"], "waiterRegistrations");
        (
            full["histogram"]["count"].as_u64().unwrap(),
            full["histogram"]["rejected"].as_u64().unwrap(),
            waiters["gauge"]["current"].as_u64().unwrap(),
            snap["errors"].as_u64().unwrap(),
        )
    };
    let bp = Backpressure {
        diagnostics: Some(Arc::clone(&diag)),
        ..Default::default()
    };
    let generation = bp.generation();
    bp.block(generation);
    assert!(bp.blocked_interval.lock().unwrap().is_some());
    assert_eq!(counts(), (0, 0, 0, 0));
    bp.block(generation);
    let mut cx = Context::from_waker(Waker::noop());
    assert!(bp.poll_writable(7, &mut cx).is_pending());
    assert!(bp.poll_writable(7, &mut cx).is_pending());
    assert_eq!(counts(), (0, 1, 1, 0));
    bp.unregister(7);
    assert_eq!(counts(), (0, 1, 0, 0));
    bp.unregister(7);
    assert_eq!(counts(), (0, 1, 0, 0));
    bp.drained();
    assert_eq!(counts(), (1, 1, 0, 0));
    bp.block(generation);
    assert!(!bp.is_full());
    assert_eq!(counts(), (1, 2, 0, 0));
}

#[test]
fn disconnected_ring_clears_only_a_restored_priority_mark() {
    for priority in [false, true] {
        let events = std::cell::RefCell::new(Vec::new());
        let error = dispatch_priority_or_ring(
            priority,
            || {
                events.borrow_mut().push("direct");
                PrioritySend::WouldBlock
            },
            || {
                events.borrow_mut().push("enqueue");
                RingEnqueue::Disconnected
            },
            || events.borrow_mut().push("restore"),
            || events.borrow_mut().push("clear"),
            || panic!("disconnected ring cannot wait for capacity"),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
        if priority {
            assert_eq!(
                events.into_inner(),
                ["direct", "restore", "enqueue", "clear"]
            );
        } else {
            assert_eq!(events.into_inner(), ["enqueue"]);
        }
    }
}

#[test]
fn flusher_honors_sticky_failure_before_dequeue_and_nonzero_batch_wait() {
    let packet = Transmit {
        destination: "127.0.0.1:1234".parse().unwrap(),
        ecn: None,
        contents: &[1],
        segment_size: None,
        src_ip: None,
    };
    for already_failed in [true, false] {
        let backpressure = Backpressure::default();
        let (tx, rx) = sync_channel(2);
        tx.send(QueuedTransmit::new(&packet, None)).unwrap();
        // Keep the sender connected only for the timed receive. Disconnect
        // before testing sticky failure so a broken guard cannot spin.
        let mut sender = Some(tx);
        if already_failed {
            backpressure.fail(io::ErrorKind::BrokenPipe.into());
            sender.take();
        }
        let wait = Duration::from_millis(40);
        let start = Instant::now();
        let mut batches = Vec::new();
        run_flusher(rx, 2, wait, &backpressure, |batch| {
            batches.push((batch.len(), start.elapsed()));
            sender.take();
            Ok(())
        });
        if already_failed {
            assert!(batches.is_empty(), "terminal output must never flush");
        } else {
            assert_eq!(batches.len(), 1);
            assert_eq!(batches[0].0, 1);
            assert!(
                batches[0].1 >= wait,
                "partial batch flushed before its wait elapsed"
            );
        }
    }
}

#[test]
fn prefilled_flusher_emits_full_batches_then_the_ordered_tail() {
    // All five items are ready before the flusher runs. Loopback delivery
    // alone cannot force a producer and worker to overlap.
    let (tx, rx) = sync_channel(5);
    for id in 0u8..5 {
        let packet = Transmit {
            destination: "127.0.0.1:1234".parse().unwrap(),
            ecn: None,
            contents: &[id],
            segment_size: None,
            src_ip: None,
        };
        tx.try_send(QueuedTransmit::new(&packet, None)).unwrap();
    }
    drop(tx);
    let mut groups = Vec::new();
    run_flusher(rx, 2, Duration::ZERO, &Backpressure::default(), |batch| {
        groups.push(
            batch
                .iter()
                .map(|item| item.transmit.contents.to_vec())
                .collect::<Vec<_>>(),
        );
        Ok(())
    });
    assert_eq!(
        groups,
        vec![
            vec![vec![0], vec![1]],
            vec![vec![2], vec![3]],
            vec![vec![4]]
        ]
    );
}

fn emsgsize() -> io::Error {
    io::Error::from_raw_os_error(EMSGSIZE_RAW_OS_ERROR)
}

/// An MTU probe larger than the path is a lost packet, as quinn-udp treats it,
/// not the end of the socket: the messages around it still go out.
#[test]
fn an_oversized_message_in_a_batch_is_skipped_and_the_rest_sent() {
    let before = stats().oversized;
    let mut calls = Vec::new();
    let outcome = drive_send_batch(
        3,
        SendEagainMode::Wait,
        |offset, remaining| {
            calls.push((offset, remaining));
            match offset {
                1 => Err(emsgsize()),
                _ => Ok(1),
            }
        },
        || panic!("nothing blocks"),
    );
    assert_eq!(outcome, SendBatchOutcome::Complete { sent: 3 });
    assert_eq!(calls, [(0, 3), (1, 2), (2, 1)]);
    assert!(
        stats().oversized > before,
        "counted apart from sent messages"
    );

    // Any other refusal still ends the socket.
    let outcome = drive_send_batch(
        3,
        SendEagainMode::Wait,
        |offset, _| match offset {
            1 => Err(io::ErrorKind::PermissionDenied.into()),
            _ => Ok(1),
        },
        || panic!("nothing blocks"),
    );
    assert!(
        matches!(outcome, SendBatchOutcome::Error { sent: 1, remaining: 2, error }
        if error.kind == io::ErrorKind::PermissionDenied)
    );
}

#[test]
fn an_oversized_segment_in_the_fallback_is_skipped_and_the_rest_sent() {
    let owned = segmented_output();
    let mut sent = Vec::new();
    drive_fallback(
        &owned,
        |segment| {
            if segment.contents == [2, 3] {
                return Err(emsgsize());
            }
            sent.push(segment.contents.to_vec());
            Ok(())
        },
        || panic!("nothing blocks"),
    )
    .unwrap();
    assert_eq!(sent, vec![vec![0, 1], vec![4]]);
}

#[test]
fn an_oversized_priority_send_is_a_skip_not_a_send_or_a_failure() {
    assert!(matches!(
        classify_priority_send(None, 9, || Err(emsgsize())),
        PrioritySend::Oversized
    ));
    let mut enqueued = false;
    let result = dispatch_priority_or_ring(
        true,
        || PrioritySend::Oversized,
        || {
            enqueued = true;
            RingEnqueue::Accepted
        },
        || {},
        || {},
        || {},
    );
    assert!(result.is_ok());
    assert!(
        !enqueued,
        "a skipped datagram is not sent again through the ring"
    );
    assert!(matches!(
        classify_priority_send(None, 9, || Err(io::ErrorKind::PermissionDenied.into())),
        PrioritySend::Error(_)
    ));
}

// Keep the injected errors independent of the classifier under test.
// Windows reports Winsock codes rather than POSIX errno values.
#[cfg(unix)]
use libc::{EBADF as TEST_EBADF, EINVAL as TEST_EINVAL, EPERM as TEST_EPERM};
#[cfg(windows)]
const TEST_EBADF: i32 = 10009; // WSAEBADF
#[cfg(windows)]
const TEST_EPERM: i32 = 10013; // WSAEACCES
#[cfg(windows)]
const TEST_EINVAL: i32 = 10022; // WSAEINVAL

/// Refusals every send path drops as a lost packet. EINVAL is one too, but a
/// batch sends it to the fallback first; see its own test below.
fn transient_errors() -> [io::Error; 5] {
    [
        io::Error::from_raw_os_error(ENOBUFS_RAW_OS_ERROR),
        io::Error::from_raw_os_error(TEST_EPERM),
        io::ErrorKind::ConnectionRefused.into(),
        io::ErrorKind::HostUnreachable.into(),
        io::ErrorKind::NetworkUnreachable.into(),
    ]
}

/// A refusal that says nothing about the socket: EBADF does.
fn fatal_error() -> io::Error {
    io::Error::from_raw_os_error(TEST_EBADF)
}

/// ENOBUFS, EPERM or an ICMP-reported unreachable peer is a lost packet, as
/// quinn-udp treats it, not the end of the endpoint. EBADF still ends it.
#[test]
fn a_transient_error_in_a_batch_drops_one_message_and_sends_the_rest() {
    for transient in transient_errors() {
        let before = stats().transient_dropped;
        let mut transient = Some(transient);
        let mut sent = Vec::new();
        let outcome = drive_send_batch(
            3,
            SendEagainMode::Wait,
            |offset, _| match offset {
                1 => Err(transient.take().expect("one refusal")),
                _ => {
                    sent.push(offset);
                    Ok(1)
                }
            },
            || panic!("nothing blocks"),
        );
        assert_eq!(outcome, SendBatchOutcome::Complete { sent: 3 });
        assert_eq!(sent, [0, 2], "the messages around the refusal are sent");
        assert!(stats().transient_dropped > before, "transient drop counted");
    }
    let outcome = drive_send_batch(
        3,
        SendEagainMode::Wait,
        |offset, _| match offset {
            1 => Err(fatal_error()),
            _ => Ok(1),
        },
        || panic!("nothing blocks"),
    );
    assert!(
        matches!(outcome, SendBatchOutcome::Error { sent: 1, remaining: 2, error }
        if error.to_io().raw_os_error() == Some(TEST_EBADF)),
        "EBADF must still latch: {outcome:?}"
    );
}

/// EINVAL on a batch is how the kernel refuses GSO, so the batch goes to the
/// one-at-a-time fallback instead of losing the datagram.
#[test]
fn einval_in_a_batch_goes_to_the_fallback_not_a_drop() {
    let outcome = drive_send_batch(
        3,
        SendEagainMode::Wait,
        |offset, _| match offset {
            1 => Err(io::Error::from_raw_os_error(TEST_EINVAL)),
            _ => Ok(1),
        },
        || panic!("nothing blocks"),
    );
    assert_eq!(outcome, SendBatchOutcome::Fallback { sent: 1, offset: 1 });
}

/// EPERM (a packet filter) and EINVAL (arguments refused for one datagram)
/// skip that segment and keep the socket; a fatal errno still ends it.
#[test]
fn eperm_and_einval_in_the_fallback_drop_one_segment_and_keep_the_socket() {
    let owned = segmented_output();
    for errno in [TEST_EPERM, TEST_EINVAL] {
        let before = stats().transient_dropped;
        let mut sent = Vec::new();
        drive_fallback(
            &owned,
            |segment| {
                if segment.contents == [2, 3] {
                    return Err(io::Error::from_raw_os_error(errno));
                }
                sent.push(segment.contents.to_vec());
                Ok(())
            },
            || panic!("nothing blocks"),
        )
        .unwrap_or_else(|error| panic!("errno {errno} ended the socket: {error}"));
        assert_eq!(sent, vec![vec![0, 1], vec![4]]);
        assert!(stats().transient_dropped > before, "errno {errno} counted");
        assert!(matches!(
            classify_priority_send(None, 9, || Err(io::Error::from_raw_os_error(errno))),
            PrioritySend::TransientDropped
        ));
    }
    let error =
        drive_fallback(&owned, |_| Err(fatal_error()), || panic!("nothing blocks")).unwrap_err();
    assert_eq!(error.raw_os_error(), Some(TEST_EBADF));
    assert!(matches!(
        classify_priority_send(None, 9, || Err(fatal_error())),
        PrioritySend::Error(error) if error.raw_os_error() == Some(TEST_EBADF)
    ));
}

#[test]
fn a_transient_error_in_the_fallback_drops_one_segment_and_sends_the_rest() {
    let owned = segmented_output();
    for transient in transient_errors() {
        let mut transient = Some(transient);
        let mut sent = Vec::new();
        drive_fallback(
            &owned,
            |segment| {
                if segment.contents == [2, 3] {
                    return Err(transient.take().expect("one refusal"));
                }
                sent.push(segment.contents.to_vec());
                Ok(())
            },
            || panic!("nothing blocks"),
        )
        .expect("a transient refusal is not a socket failure");
        assert_eq!(sent, vec![vec![0, 1], vec![4]]);
    }
    let error =
        drive_fallback(&owned, |_| Err(fatal_error()), || panic!("nothing blocks")).unwrap_err();
    assert_eq!(error.raw_os_error(), Some(TEST_EBADF));
}

#[test]
fn a_transient_priority_send_is_a_drop_not_a_send_or_a_failure() {
    for transient in transient_errors() {
        assert!(matches!(
            classify_priority_send(None, 9, || Err(transient)),
            PrioritySend::TransientDropped
        ));
    }
    let mut enqueued = false;
    let result = dispatch_priority_or_ring(
        true,
        || PrioritySend::TransientDropped,
        || {
            enqueued = true;
            RingEnqueue::Accepted
        },
        || {},
        || {},
        || {},
    );
    assert!(
        result.is_ok(),
        "a transient drop must not fail the endpoint"
    );
    assert!(
        !enqueued,
        "a dropped datagram is not sent again through the ring"
    );
    assert!(matches!(
        classify_priority_send(None, 9, || Err(fatal_error())),
        PrioritySend::Error(_)
    ));
}

/// The real kernel refusal: a datagram over the UDP size limit between two
/// that fit.
#[test]
fn a_flush_delivers_both_datagrams_around_an_oversized_one() {
    let receiver = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    receiver
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let sender = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    sender.set_nonblocking(true).unwrap();
    let state = wtransport::quinn::udp::UdpSocketState::new((&sender).into()).unwrap();
    let queued = |contents: &[u8]| {
        let transmit = Transmit {
            destination: receiver.local_addr().unwrap(),
            ecn: None,
            contents,
            segment_size: None,
            src_ip: None,
        };
        QueuedTransmit::new(&transmit, None)
    };
    let pending = [queued(&[1]), queued(&vec![0; 70_000]), queued(&[2])];
    flush(&sender, &state, &pending, &Backpressure::default()).expect("the socket stays usable");
    let mut buf = [0; 8];
    for expected in [1, 2] {
        let len = receiver.recv(&mut buf).unwrap();
        assert_eq!(&buf[..len], &[expected]);
    }
}

#[test]
fn dropping_an_idle_socket_does_not_wait_out_the_flusher_poll() {
    let (runtime, socket) = local_socket();
    let socket = Arc::into_inner(socket).expect("sole owner");
    // Let the flusher reach its wait for the next transmit.
    std::thread::sleep(Duration::from_millis(50));
    let started = std::time::Instant::now();
    drop(socket);
    let took = started.elapsed();
    assert!(took < Duration::from_millis(30), "drop took {took:?}");
    drop(runtime);
}

// Keep the two immediate-rebind checks out of the ephemeral port pool
// used by concurrent tests. Only initial allocation searches for a port.
fn rebind_fixture(first: u16) -> std::net::UdpSocket {
    let addresses: Vec<_> = (first..first + 64)
        .map(|port| std::net::SocketAddr::from(([127, 0, 0, 1], port)))
        .collect();
    std::net::UdpSocket::bind(addresses.as_slice()).unwrap()
}

#[test]
fn the_runtime_wrapper_records_its_socket_and_sees_it_closed() {
    // Concurrent process creation in the parent can retain a duplicate
    // socket during the close/rebind interval. Keep the one-shot check in
    // its own process with no sibling tests spawning children.
    const CHILD: &str = "WT_TEST_RUNTIME_REBIND";
    match std::env::var(CHILD).as_deref() {
        Err(std::env::VarError::NotPresent) => {
            // The batch release token can mask a missing record_socket.
            // Exercise the runtime with and without that second witness.
            run_batch_child(CHILD, "plain", "0", "wait");
            run_batch_child(CHILD, "batched", "16", "wait");
            return;
        }
        Ok("plain") => assert_eq!(configured_batch(), None),
        Ok("batched") => assert_eq!(configured_batch(), Some(16)),
        other => panic!("unexpected runtime rebind fixture: {other:?}"),
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let guard = runtime.enter();
    let witness = Arc::<crate::socket_witness::SocketWitness>::default();
    let raw = rebind_fixture(21000);
    let addr = raw.local_addr().unwrap();
    let socket = wtransport::quinn::Runtime::wrap_udp_socket(
        &BatchedRuntime::new(
            wtransport::quinn::TokioRuntime,
            Arc::clone(&witness),
            Arc::default(),
        ),
        raw,
    )
    .unwrap();
    assert!(
        !witness.released(),
        "runtime socket reported released while live"
    );
    drop(socket);
    assert!(witness.released());
    std::net::UdpSocket::bind(addr).expect("the port is free once released");
    drop(guard);
}

#[test]
fn a_batched_socket_reads_released_only_once_every_descriptor_is_closed() {
    // Concurrent process creation in the parent can retain a duplicate
    // socket during the close/rebind interval. Keep the one-shot check in
    // its own process with no sibling tests spawning children.
    const CHILD: &str = "WT_TEST_BATCH_REBIND";
    if std::env::var_os(CHILD).is_none() {
        run_batch_child(CHILD, "1", "16", "wait");
        return;
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let guard = runtime.enter();
    let witness = crate::socket_witness::SocketWitness::default();
    let raw = rebind_fixture(21100);
    raw.set_nonblocking(true).unwrap();
    let addr = raw.local_addr().unwrap();
    let inner = wtransport::quinn::Runtime::wrap_udp_socket(
        &wtransport::quinn::TokioRuntime,
        raw.try_clone().unwrap(),
    )
    .unwrap();
    witness.record_socket(&inner);
    let socket = super::wrap(inner, raw, &witness).unwrap();
    assert!(!witness.released());
    drop(socket);
    assert!(witness.released());
    std::net::UdpSocket::bind(addr).expect("no descriptor of the batched socket is left");
    drop(guard);
}
