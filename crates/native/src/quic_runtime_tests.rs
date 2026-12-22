use super::*;

#[test]
fn parses_only_the_two_modes() {
    assert_eq!(parse_recv_runtime_mode(None), Ok(RecvRuntimeMode::Shared));
    assert_eq!(
        parse_recv_runtime_mode(Some("shared")),
        Ok(RecvRuntimeMode::Shared)
    );
    assert_eq!(
        parse_recv_runtime_mode(Some("dedicated")),
        Ok(RecvRuntimeMode::Dedicated)
    );
    assert_eq!(parse_recv_runtime_mode(Some("")), Err(()));
    assert_eq!(parse_recv_runtime_mode(Some("Dedicated")), Err(()));
    assert_eq!(parse_recv_runtime_mode(Some("both")), Err(()));
}

#[test]
fn first_spawn_runs_on_the_reader_thread_and_later_spawns_on_the_shared_runtime() {
    let split = SplitRuntime::new(
        crate::engine::for_tests().server_runtime().clone(),
        7,
        Arc::default(),
        Arc::default(),
    )
    .expect("reader runtime");
    let (tx1, rx1) = std::sync::mpsc::channel::<String>();
    let (tx2, rx2) = std::sync::mpsc::channel::<String>();
    let name = || std::thread::current().name().unwrap_or("").to_string();
    split.spawn(Box::pin(async move {
        let _ = tx1.send(name());
    }));
    split.spawn(Box::pin(async move {
        let _ = tx2.send(name());
    }));
    let first = rx1
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("first spawn ran");
    let second = rx2
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("second spawn ran");
    assert_eq!(first, "wt-quic-recv-7");
    assert!(
        second.starts_with("wt-server"),
        "second spawn ran on {second}"
    );
    assert_eq!(split.spawn_count(), 2);
}

/// The server start path calls `new` on a runtime worker, where dropping
/// a runtime panics; a failed spawn must leave nothing to drop there.
#[test]
fn a_failed_reader_spawn_in_async_context_returns_its_error() {
    let outer = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("outer runtime");
    let result = outer.block_on(async {
        FAIL_SPAWN_FOR_TESTS.with(|fail| fail.set(true));
        SplitRuntime::new(
            crate::engine::for_tests().server_runtime().clone(),
            11,
            Arc::default(),
            Arc::default(),
        )
    });
    let error = result.expect_err("a failed spawn is an error");
    assert_eq!(error.to_string(), "injected reader spawn failure");
}

#[test]
fn reader_runtimes_start_and_stop_from_async_context() {
    let outer = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("outer runtime");
    outer.block_on(async {
        for id in 20..28 {
            let split = SplitRuntime::new(
                crate::engine::for_tests().server_runtime().clone(),
                id,
                Arc::default(),
                Arc::default(),
            )
            .expect("reader runtime");
            let (tx, rx) = tokio::sync::oneshot::channel::<String>();
            split.spawn(Box::pin(async move {
                let name = std::thread::current().name().unwrap_or("").to_string();
                let _ = tx.send(name);
            }));
            let ran_on = tokio::time::timeout(std::time::Duration::from_secs(5), rx)
                .await
                .expect("first spawn ran within 5s")
                .expect("first spawn reported");
            assert_eq!(ran_on, format!("wt-quic-recv-{id}"));
            drop(split);
        }
    });
}

#[test]
fn dropping_the_runtime_stops_the_reader_thread() {
    let split = SplitRuntime::new(
        crate::engine::for_tests().server_runtime().clone(),
        9,
        Arc::default(),
        Arc::default(),
    )
    .expect("reader runtime");
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let (exit_tx, exit_rx) = std::sync::mpsc::channel();
    split.reader.spawn(async move {
        // Thread-local destructors run only on thread exit.
        struct Exit(std::sync::mpsc::Sender<()>);
        impl Drop for Exit {
            fn drop(&mut self) {
                let _ = self.0.send(());
            }
        }
        thread_local! {static EXIT: std::cell::OnceCell<Exit> = const {std::cell::OnceCell::new()};}
        EXIT.with(|cell| assert!(cell.set(Exit(exit_tx)).is_ok()));
        ready_tx.send(()).unwrap();
    });
    let timeout = std::time::Duration::from_secs(5);
    ready_rx.recv_timeout(timeout).expect("reader started");
    assert!(exit_rx.try_recv().is_err());
    drop(split);
    exit_rx.recv_timeout(timeout).expect("reader thread exited");
}
