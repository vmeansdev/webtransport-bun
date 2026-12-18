//! Tools parse the stdout of load-client, smoke-client, mmo-client and
//! g6-server line by line (tools/load/client-transcript.ts is exact about
//! the load-client transcript). These run the real binaries and fail if a
//! diagnostic reaches stdout instead of stderr.

#![expect(
    clippy::expect_used,
    clippy::panic,
    reason = "this file is test code throughout; clippy exempts only #[test] fns and #[cfg(test)] modules, not the helpers of an integration test"
)]

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const RUN_LIMIT: Duration = Duration::from_secs(60);

struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn drain(mut pipe: impl Read + Send + 'static) -> JoinHandle<String> {
    thread::spawn(move || {
        let mut text = String::new();
        pipe.read_to_string(&mut text).expect("utf-8 output");
        text
    })
}

fn spawn(command: &mut Command) -> Child {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn binary")
}

/// Waits at most `RUN_LIMIT`, then kills the child and fails with its output.
fn finish(mut child: Child) -> Run {
    let stdout = drain(child.stdout.take().expect("piped stdout"));
    let stderr = drain(child.stderr.take().expect("piped stderr"));
    let deadline = Instant::now() + RUN_LIMIT;
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll child") {
            break Some(status);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        thread::sleep(Duration::from_millis(20));
    };
    let run = Run {
        code: status.and_then(|status| status.code()),
        stdout: stdout.join().expect("stdout reader"),
        stderr: stderr.join().expect("stderr reader"),
    };
    assert!(
        status.is_some(),
        "binary still running after {RUN_LIMIT:?}\nstdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr
    );
    run
}

#[test]
fn load_client_argument_errors_reach_stderr_only() {
    let run = finish(spawn(Command::new(env!("CARGO_BIN_EXE_load-client")).args(
        [
            "--sessions",
            "many",
            "--latency-stamp",
            "--payload-bytes",
            "1",
        ],
    )));
    assert_eq!(run.code, Some(1), "stderr:\n{}", run.stderr);
    assert_eq!(run.stdout, "", "diagnostics on stdout");
    assert!(
        run.stderr
            .contains("load-client: invalid value for --sessions ('many')"),
        "{}",
        run.stderr
    );
    assert!(
        run.stderr.contains("--latency-stamp needs"),
        "{}",
        run.stderr
    );
}

#[test]
fn mmo_client_refuses_a_bad_qos_class_before_any_output() {
    let run = finish(spawn(
        Command::new(env!("CARGO_BIN_EXE_mmo-client")).env("MMO_CLIENT_QOS", "background"),
    ));
    assert_eq!(run.code, Some(2), "stderr:\n{}", run.stderr);
    assert_eq!(run.stdout, "", "output before the QoS refusal");
    assert!(
        run.stderr.contains(
            "mmo-client: MMO_CLIENT_QOS must be user-interactive or user-initiated, got 'background'"
        ),
        "{}",
        run.stderr
    );
}

#[test]
fn g6_server_option_errors_reach_stderr_only() {
    let run = finish(spawn(
        Command::new(env!("CARGO_BIN_EXE_g6-server")).args(["--port", "high"]),
    ));
    assert_eq!(run.code, Some(1), "stderr:\n{}", run.stderr);
    assert_eq!(run.stdout, "", "diagnostics on stdout");
    assert!(run.stderr.contains("--port"), "{}", run.stderr);
}

/// A ready directory no earlier run can have written into: the name is unique
/// to this run and `create_dir` refuses one that already exists, so a stale
/// `ports` file is never read as this server's. Removed on drop, including
/// when start-up panics.
struct ReadyDir(PathBuf);

impl ReadyDir {
    fn create() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "wt-stdout-contract-{}-{nanos}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&dir).expect("fresh ready dir");
        Self(dir)
    }
}

impl Drop for ReadyDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A reference server on ephemeral ports, killed and cleaned up on drop.
struct Server {
    child: Child,
    dir: ReadyDir,
    quic_port: u16,
}

impl Server {
    fn start() -> Self {
        let dir = ReadyDir::create();
        let child = Command::new(env!("CARGO_BIN_EXE_reference-server"))
            .env("WT_REFERENCE_READY_DIR", &dir.0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn reference-server");
        let mut server = Self {
            child,
            dir,
            quic_port: 0,
        };
        server.quic_port = server.wait_for_ports();
        server
    }

    fn wait_for_ports(&mut self) -> u16 {
        let file = self.dir.0.join("ports");
        let deadline = Instant::now() + Duration::from_secs(10);
        while !file.exists() {
            let exited = self.child.try_wait().expect("poll reference-server");
            assert!(exited.is_none(), "reference-server exited: {exited:?}");
            assert!(
                Instant::now() < deadline,
                "reference-server did not publish its ports"
            );
            thread::sleep(Duration::from_millis(20));
        }
        quic_port(&file)
    }

    fn url(&self) -> String {
        format!("https://127.0.0.1:{}", self.quic_port)
    }
}

fn quic_port(file: &Path) -> u16 {
    let ports = std::fs::read_to_string(file).expect("ports file");
    let quic = ports.split(' ').next().unwrap_or_default();
    quic.parse()
        .unwrap_or_else(|_| panic!("ports file {ports:?}"))
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        // `dir` is removed when the fields drop, after the server has exited.
    }
}

/// Every record the load-client transcript may contain (client-transcript.ts
/// and distributed-scale.ts); `latency-json` only with --latency-stamp.
const LOAD_RECORDS: &[&str] = &[
    "load-client: arrival=",
    "load-client: mode=",
    "load-client: summary {",
    "load-client: sessions ok=",
    "load-client: skipped ticks=",
    "load-client: clock expired=",
    "load-client: datagrams sent=",
    "load-client: datagrams received=",
    "load-client: streams opened=",
    "load-client: load streams opened=",
];

#[test]
fn clients_of_a_live_reference_server_write_only_records() {
    let server = Server::start();

    let smoke = finish(spawn(
        Command::new(env!("CARGO_BIN_EXE_smoke-client")).arg(server.url()),
    ));
    assert_eq!(smoke.code, Some(0), "stderr:\n{}", smoke.stderr);
    assert_eq!(smoke.stdout, "smoke-client: PASS\n");

    let load = finish(spawn(
        Command::new(env!("CARGO_BIN_EXE_load-client"))
            .env_remove("LOAD_SOAK_ACCOUNTING")
            .args([
                "--url",
                &server.url(),
                "--sessions",
                "2",
                "--duration",
                "1",
                "--datagrams-per-sec",
                "20",
                "--streams-per-sec",
                "2",
            ]),
    ));
    let lines: Vec<&str> = load.stdout.lines().collect();
    let (verdict, records) = lines.split_last().expect("a transcript");
    let expected = if load.code == Some(0) {
        "load-client: PASS"
    } else {
        "load-client: FAIL (errors present or no successful sessions)"
    };
    assert_eq!(*verdict, expected, "stderr:\n{}", load.stderr);
    assert_eq!(records.len(), LOAD_RECORDS.len(), "{}", load.stdout);
    for (line, prefix) in records.iter().zip(LOAD_RECORDS) {
        assert!(
            line.starts_with(prefix),
            "stdout line {line:?} is not the {prefix:?} record\nstdout:\n{}",
            load.stdout
        );
    }
}
