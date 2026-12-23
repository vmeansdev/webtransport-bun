/// The host's log pipe can close under the addon, and `eprintln!` panics then.
#[cfg(unix)]
#[test]
fn a_report_survives_a_broken_stderr() {
    const CHILD: &str = "WT_TEST_BROKEN_STDERR_CHILD";
    if std::env::var_os(CHILD).is_some() {
        super::report(format_args!("nobody reads this"));
        return;
    }
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["host::tests::a_report_survives_a_broken_stderr"])
        .args(["--exact", "--nocapture"])
        .env(CHILD, "1")
        .stderr(writer)
        .output()
        .unwrap();
    let output = String::from_utf8_lossy(&child.stdout);
    assert!(
        child.status.success() && output.contains("test result: ok. 1 passed"),
        "a report fails once stderr is broken:\n{output}"
    );
}
