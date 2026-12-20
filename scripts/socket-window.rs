// Observe an original failure, then ask who still holds that exact address.
// Post-failure binds are observations only. They never rescue a failed test.
thread_local! {
    static STUDY_PORT: std::cell::Cell<u16> = const { std::cell::Cell::new(0) };
}

#[test]
fn study_launch_window() {
    use std::io::BufRead;
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc::{RecvTimeoutError, channel};
    use std::time::Duration;
    let mut matched = 0;
    for _ in 0..5 {
        let (stop, recv) = channel();
        let phase = AtomicUsize::new(0);
        let phase = &phase;
        std::thread::scope(|scope| {
            let launcher = scope.spawn(move || {
                for generation in 1..=500 {
                    let mut cmd = Command::new(std::env::var_os("STUDY_PYTHON").unwrap());
                    cmd.args([
                        "-c",
                        "import sys; print('ready',flush=True); sys.stdin.buffer.read(1)",
                    ])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped());
                    phase.store(4 * generation + 1, Ordering::SeqCst);
                    let mut child = cmd.spawn().unwrap();
                    phase.store(4 * generation + 2, Ordering::SeqCst);
                    let mut line = String::new();
                    std::io::BufReader::new(child.stdout.take().unwrap())
                        .read_line(&mut line)
                        .unwrap();
                    assert_eq!(line.trim(), "ready");
                    phase.store(4 * generation + 3, Ordering::SeqCst);
                    let held = match recv.recv_timeout(Duration::from_millis(3)) {
                        Ok(()) => return Some((generation, child)),
                        Err(RecvTimeoutError::Disconnected) => false,
                        Err(RecvTimeoutError::Timeout) => true,
                    };
                    phase.store(4 * generation, Ordering::SeqCst);
                    drop(child.stdin.take());
                    assert!(child.wait().unwrap().success());
                    if !held {
                        break;
                    }
                }
                None
            });
            for _ in 0..8000 {
                let before = phase.load(Ordering::SeqCst);
                let result = std::panic::catch_unwind(
                    a_batched_socket_reads_released_only_once_every_descriptor_is_closed,
                );
                if let Err(payload) = result {
                    let seen = phase.load(Ordering::SeqCst);
                    stop.send(()).unwrap();
                    let (generation, mut child) = launcher.join().unwrap().unwrap();
                    let addr = ([127, 0, 0, 1], STUDY_PORT.with(|v| v.get()));
                    assert_ne!(addr.1, 0);
                    let addr = std::net::SocketAddr::from(addr);
                    let live = std::net::UdpSocket::bind(addr)
                        .err()
                        .map(|e| e.raw_os_error().unwrap());
                    assert!(child.try_wait().unwrap().is_none());
                    drop(child.stdin.take());
                    assert!(child.wait().unwrap().success());
                    let exited = std::net::UdpSocket::bind(addr)
                        .err()
                        .map(|e| e.raw_os_error().unwrap());
                    eprintln!(
                        "WINDOW addr={addr} before={before} seen={seen} generation={generation} live={live:?} exited={exited:?}"
                    );
                    let why = payload.downcast_ref::<String>().unwrap();
                    assert!(
                        why.contains("no descriptor of the batched socket is left")
                            && why.contains("AddrInUse")
                    );
                    if seen / 4 == generation && before <= 4 * generation + 1 {
                        assert_eq!(live, cfg!(windows).then_some(10048));
                        assert_eq!(exited, None);
                        matched += 1;
                    }
                    return;
                }
            }
            drop(stop);
            launcher.join().unwrap();
        });
    }
    assert!(
        matched > 0,
        "no rebind failure associated with a live child"
    );
}
