//! Runs one test of this binary alone in a child process, for the tests whose
//! subject is process-wide or is what the process prints.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "a failing test is the report"
)]

use std::sync::atomic::Ordering;
use std::time::Duration;

// Use private regular files for both streams. A child can fill a pipe before
// it exits, and an inherited writer can keep a pipe reader blocked after exit.
// Read a bounded snapshot instead, without a reader thread or an EOF wait.
struct ChildCapture {
    file: std::fs::File,
    _cleanup: CaptureCleanup,
}

struct CaptureCleanup(std::path::PathBuf);

impl Drop for CaptureCleanup {
    fn drop(&mut self) {
        // ChildCapture drops its file first, including on Windows.
        if let Err(error) = std::fs::remove_file(&self.0)
            && !std::thread::panicking()
        {
            panic!("could not remove child capture: {error}");
        }
    }
}

impl ChildCapture {
    fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "wt-test-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let mut options = std::fs::OpenOptions::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .expect("create isolated test capture");
        Self {
            file,
            _cleanup: CaptureCleanup(path),
        }
    }

    fn text(&mut self) -> String {
        use std::io::{Read, Seek};
        let len = self.file.metadata().unwrap().len();
        assert!(
            len <= 4 * 1024 * 1024,
            "isolated test output too large: {len} bytes"
        );
        self.file.rewind().unwrap();
        let mut data = String::new();
        (&self.file).take(len).read_to_string(&mut data).unwrap();
        data
    }
}

pub(crate) fn one_test_passed(stdout: &str, name: &str) -> bool {
    let identity = format!("test {name} ... ok");
    let mut runs = stdout.lines().filter(|line| line.starts_with("running "));
    let mut tests = stdout
        .lines()
        .filter(|line| line.starts_with("test ") && line.contains(" ... "));
    let mut results = stdout
        .lines()
        .filter(|line| line.starts_with("test result:"));
    runs.next() == Some("running 1 test")
        && runs.next().is_none()
        && tests.next() == Some(identity.as_str())
        && tests.next().is_none()
        && results
            .next()
            .is_some_and(|line| line.starts_with("test result: ok. 1 passed; 0 failed; 0 ignored;"))
        && results.next().is_none()
}

pub(crate) fn run_exact_child(
    command: std::process::Command,
    name: &str,
    limit: Duration,
) -> Result<String, String> {
    run_exact_child_with_report(command, name, limit, |_| {})
}

pub(crate) fn run_exact_child_with_report(
    mut command: std::process::Command,
    name: &str,
    limit: Duration,
    report: impl FnOnce(&str),
) -> Result<String, String> {
    let mut out = ChildCapture::new();
    let mut err = ChildCapture::new();
    let mut child = command
        .args([
            "--exact",
            name,
            "--nocapture",
            "--format",
            "pretty",
            "--color",
            "never",
        ])
        .stdout(out.file.try_clone().unwrap())
        .stderr(err.file.try_clone().unwrap())
        .spawn()
        .unwrap_or_else(|e| panic!("spawn {name}: {e}"));
    // Command holds the redirected handles until it is dropped.
    drop(command);
    let deadline = std::time::Instant::now() + limit;
    let status = loop {
        let problem = match child.try_wait() {
            Ok(Some(status)) if std::time::Instant::now() >= deadline => {
                return Err(format!(
                    "{name}: timed out after {limit:?}, reaped {status}"
                ));
            }
            Ok(Some(status)) => break status,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            Ok(None) => format!("timed out after {limit:?}"),
            Err(e) => format!("wait failed: {e}"),
        };
        let killed = child.kill();
        let cleanup = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < cleanup {
            if let Ok(Some(status)) = child.try_wait() {
                return Err(format!("{name}: {problem}, reaped {status}"));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        return Err(format!(
            "{name}: {problem}, cleanup deadline exceeded, kill={killed:?}"
        ));
    };
    let stdout = out.text();
    report(&stdout);
    let stderr = err.text();
    if !status.success() {
        return Err(format!("{name}: child failed ({status}): {stderr}"));
    }
    if !one_test_passed(&stdout, name) {
        return Err(format!(
            "{name}: missing unique successful child result ({status})"
        ));
    }
    Ok(stderr)
}

// These process-wide switches are cached on first use. Isolate both settings
// without changing the environment of any concurrent test.
pub(crate) fn diagnostic_child(enabled: bool) -> String {
    let flag = if enabled { "1" } else { "0" };
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .env("WT_TEST_DIAGNOSTIC_CHILD", flag)
        .env("WEBTRANSPORT_NATIVE_SEND_PATH_DIAGNOSTICS", flag)
        .env("WEBTRANSPORT_NATIVE_STDERR_WARNINGS", flag)
        .env("WEBTRANSPORT_VERBOSE_PANICS", flag)
        .env("WEBTRANSPORT_LOG_EXPECTED_CHANNEL_CLOSES", flag)
        .env(
            "WEBTRANSPORT_PACER_NICE",
            if enabled { "typo" } else { "0" },
        )
        .env_remove("WEBTRANSPORT_PACER_SCHED");
    run_exact_child(
        command,
        std::thread::current().name().unwrap(),
        Duration::from_secs(15),
    )
    .unwrap_or_else(|reason| panic!("{reason}"))
}
