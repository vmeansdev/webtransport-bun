"""Reproduce the 2026-12-20 socket failures in disposable source archives.

Run only on macOS or Windows with full history. The probes add observations
to the archived tests; neither the checkout nor the gate binaries are edited.
"""
import json
import os
import socket
from pathlib import Path
import subprocess
import sys
import tempfile

MAC_BIND = "df7605e03112ad53702a5efd703f5f4062ee9971"
MAC_CONNECT = "5115ff2b619c8e72998747b5430cc29ef7d2644d"
WINDOWS_BIND = "79d682bc65fe44c8e804d48a3db49064431df8c2"
UDP = "udp_send_batch::tests::"
STREAM = "client_stream::client_stream_tests::"
REBIND = "a_batched_socket_reads_released_only_once_every_descriptor_is_closed"
CONNECT = "an_unfinished_send_stream_dropped_is_counted_as_abandoned"

# No socket reuse options. Only accept an actual kernel assignment to
# the same port. Keep the competing socket open through the real rebind.
DRAW = r"""
fn observe_draw(addr: std::net::SocketAddr) -> Option<std::net::UdpSocket> {
    let mode = std::env::var("STUDY_MODE").unwrap();
    if mode == "sibling" || mode == "quiet" || mode == "window" { return None; }
    let dual = mode == "dual";
    let draws = if addr.port() < 49152 || !dual { 8192 } else { 262144 };
    for trial in 1..=draws {
        let socket = if dual {
            let socket = socket2::Socket::new(socket2::Domain::IPV6, socket2::Type::DGRAM, None).unwrap();
            socket.set_only_v6(false).unwrap();
            let wildcard: std::net::SocketAddr = "[::]:0".parse().unwrap();
            socket.bind(&wildcard.into()).unwrap();
            std::net::UdpSocket::from(socket)
        } else {
            std::net::UdpSocket::bind("127.0.0.1:0").unwrap()
        };
        let other = socket.local_addr().unwrap();
        if other.port() == addr.port() {
            eprintln!("DRAW overlap original={addr} other={other} trial={trial}");
            return Some(socket);
        }
    }
    eprintln!("DRAW distinct original={addr} mode={mode} draws={draws}");
    None
}
"""

# Observe genuine replies at a competing IPv4 socket without relaying,
# dropping, injecting or changing any packets in the transport.
TAP = r"""
fn study_sockets() -> &'static std::collections::HashMap<u16, std::net::UdpSocket> {
    static HOLDERS: std::sync::OnceLock<std::collections::HashMap<u16, std::net::UdpSocket>> = std::sync::OnceLock::new();
    HOLDERS.get_or_init(|| (0..512).map(|_| {
        let s = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        (s.local_addr().unwrap().port(), s)
    }).collect())
}

fn observe_client(local: std::net::SocketAddr, server: u16) {
    if let Some(socket) = study_sockets().get(&local.port()) {
        let held = socket.local_addr().unwrap();
        eprintln!("CLIENT overlap client={local} holder={held} server={server}");
        let socket = socket.try_clone().unwrap();
        std::thread::spawn(move || {
            socket.set_read_timeout(Some(std::time::Duration::from_secs(3))).unwrap();
            let mut buf = [0; 65535];
            if let Ok((bytes, from)) = socket.recv_from(&mut buf) {
                if from == std::net::SocketAddr::from(([127,0,0,1],server)) && bytes > 0 {
                    eprintln!("REPLY misdelivered from={from} to={held} bytes={bytes}");
                }
            }
        });
    }
}
#[test]
fn study_connect() {
    let holders = study_sockets().len();
    assert_eq!(holders, 512);
    for _ in 0..512 {
        an_unfinished_send_stream_dropped_is_counted_as_abandoned();
    }
    eprintln!("CLIENT completed=512 holders={holders}");
}
"""

STRESS = r"""
#[test]
fn study_concurrent_rebind() {
    use std::sync::atomic::{AtomicBool, Ordering};
    if std::env::var_os("WT_TEST_BATCH_REBIND").is_some() {
        a_batched_socket_reads_released_only_once_every_descriptor_is_closed();
        return;
    }
    let mode = std::env::var("STUDY_MODE").unwrap();
    let rounds: usize = std::env::var("STUDY_ROUNDS").unwrap().parse().unwrap();
    let running = AtomicBool::new(true);
    let count = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        if mode == "spawn" || mode == "sibling" {
            scope.spawn(|| {
                while running.load(Ordering::Acquire) {
                    if mode == "sibling" {
                        let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
                        cmd.env("WT_TEST_DIAGNOSTIC_CHILD", "0");
                        crate::lib_tests::run_exact_child(cmd,
                            "udp_send_batch::socket::flusher_panic_closes_the_socket_instead_of_leaving_a_stalled_driver",
                            std::time::Duration::from_secs(15)).unwrap();
                    } else {
                        let result = std::process::Command::new("cmd.exe").args(["/D","/C","exit 0"]).output().unwrap();
                        assert!(result.status.success());
                    }
                    count.fetch_add(1, Ordering::Relaxed);
                }
            });
        }
        let mut failures = 0;
        for i in 1..=rounds {
            let outcome = std::panic::catch_unwind(a_batched_socket_reads_released_only_once_every_descriptor_is_closed);
            if let Err(payload) = outcome {
                let reason = payload.downcast_ref::<String>().map(String::as_str).unwrap_or("");
                if !reason.contains("no descriptor of the batched socket is left") || !reason.contains("AddrInUse") {
                    running.store(false, Ordering::Release);
                    std::panic::resume_unwind(payload);
                }
                failures += 1;
                eprintln!("CONFLICT round={i} spawns={}", count.load(Ordering::Relaxed));
                if failures >= 5 { break; }
            }
        }
        running.store(false, Ordering::Release);
        eprintln!("STRESS mode={mode} limit={rounds} conflicts={failures} spawns={}", count.load(Ordering::Relaxed));
        assert_eq!(failures, 0, "observed immediate rebind conflicts");
    });
}
"""


def inject(path, anchor, after):
    text = path.read_text()
    assert text.count(anchor) == 1, anchor
    path.write_text(text.replace(anchor, anchor + after))


def build(root, revision, scenario):
    work = root / revision
    work.mkdir()
    print("SOURCE", revision, scenario, flush=True)
    archive = root / "source.tar"
    subprocess.run(["git", "archive", "-o", str(archive), revision], check=True)
    subprocess.run(["tar", "-xf", str(archive), "-C", str(work)], check=True)
    src = work / "crates/core/src"
    udp = src / "udp_send_batch_tests.rs"
    if scenario == "connect":
        client = src / "client_stream/client_stream_tests.rs"
        inject(client, '.expect("client endpoint");',
               '\n    observe_client(client_endpoint.local_addr().unwrap(), port);')
        with client.open("a") as out:
            out.write(TAP)
    else:
        text = udp.read_text()
        start = text.index("fn " + REBIND)
        anchor = "    let addr = raw.local_addr().unwrap();"
        assert text[start:].count(anchor) == 1
        extra = ""
        if scenario == "bind":
            extra += "\n    let _holder = observe_draw(addr);"
        if revision in (MAC_BIND, WINDOWS_BIND):
            extra += "\n    STUDY_PORT.with(|v| v.set(addr.port()));"
        udp.write_text(text[:start] + text[start:].replace(anchor, anchor + extra)
                       + (DRAW if scenario == "bind" else "") + STRESS)
        if revision in (MAC_BIND, WINDOWS_BIND):
            with udp.open("a") as out:
                out.write(Path(__file__).with_name("socket-window.rs").read_text())
    env = dict(os.environ, CARGO_TARGET_DIR=str(work / "target"), CARGO_PROFILE_TEST_DEBUG="0")
    result = subprocess.run(["cargo", "test", "--locked", "-p", "webtransport-core", "--lib",
                             "--no-run", "--message-format=json-render-diagnostics"],
                            cwd=work, env=env, text=True, stdout=subprocess.PIPE, check=True, timeout=360)
    binaries = [j["executable"] for j in map(json.loads, result.stdout.splitlines()) if j.get("executable")]
    assert len(binaries) == 1
    return binaries[0]


def run(binary, name, mode, rounds=1, expect=()):
    result = subprocess.run([binary, "--exact", name, "--nocapture"], cwd=Path(binary).parents[3],
                            env=dict(os.environ, STUDY_MODE=mode, STUDY_ROUNDS=str(rounds)),
                            text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=150)
    print(mode, result.returncode, result.stdout[-3000:], flush=True)
    if expect:
        assert result.returncode == 101 and all(s in result.stdout for s in expect)
    else:
        assert result.returncode == 0 and "1 passed; 0 failed" in result.stdout


def windows_share_control():
    """Separate creation of the Winsock duplicate from adoption by the parent."""
    for phase in ("before", "between", "after"):
        for inherit in (False, True):
            conflicts = 0
            for _ in range(5):
                with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as original:
                    original.bind(("127.0.0.1", 0))
                    addr = original.getsockname()
                    assert not original.get_inheritable()
                    if phase != "before":
                        info = original.share(os.getpid())
                    if phase == "after":
                        clone = socket.fromshare(info)
                        assert not clone.get_inheritable()
                    child = subprocess.Popen(
                        [sys.executable, "-c", "import sys;sys.stdin.buffer.read(1)"],
                        stdin=subprocess.PIPE, close_fds=not inherit)
                    if phase == "before":
                        info = original.share(os.getpid())
                    if phase != "after":
                        clone = socket.fromshare(info)
                    assert clone.getsockname() == addr
                    clone.close()
                try:
                    assert child.poll() is None
                    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as check:
                        try:
                            check.bind(addr)
                        except OSError as err:
                            if err.winerror != 10048:
                                raise
                            conflicts += 1
                finally:
                    child.communicate(b"x", timeout=10)
                assert child.returncode == 0
                with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as check:
                    check.bind(addr)
            assert conflicts == (5 if phase == "between" and inherit else 0)
            print(f"SHARE phase={phase} inherit={inherit} conflicts={conflicts}/5 after_exit=0/5", flush=True)


def main():
    scenario = sys.argv[1]
    os.environ["STUDY_PYTHON"] = sys.executable
    old = {"bind": MAC_BIND, "connect": MAC_CONNECT, "windows": WINDOWS_BIND}[scenario]
    assert sys.platform == ("win32" if scenario == "windows" else "darwin")
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        binary = build(root, old, scenario)
        if scenario == "windows":
            windows_share_control()
            run(binary, UDP + "study_concurrent_rebind", "quiet", 2000)
            run(binary, UDP + "study_concurrent_rebind", "sibling", 4000,
                ("CONFLICT round=", "observed immediate rebind conflicts"))
            run(binary, UDP + "study_concurrent_rebind", "spawn", 8000,
                ("CONFLICT round=", "observed immediate rebind conflicts"))
        elif scenario == "bind":
            run(binary, UDP + "study_concurrent_rebind", "quiet", 2000)
            run(binary, UDP + "study_concurrent_rebind", "sibling", 4000,
                ("CONFLICT round=", "observed immediate rebind conflicts"))
            run(binary, UDP + REBIND, "ipv4")
            run(binary, UDP + REBIND, "dual", expect=("DRAW overlap", "no descriptor of the batched socket is left", "AddrInUse"))
        else:
            run(binary, STREAM + "study_connect", "dual",
                expect=("CLIENT overlap", "REPLY misdelivered", "connect in time: Elapsed"))
        if scenario != "connect":
            run(binary, UDP + "study_launch_window", "window")
        fixed = build(root, subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip(), scenario)
        if scenario in ("windows", "bind"):
            run(fixed, UDP + "study_concurrent_rebind", "sibling", 200)
        if scenario == "windows":
            run(fixed, UDP + "study_concurrent_rebind", "spawn", 100)
        elif scenario == "bind":
            run(fixed, UDP + REBIND, "dual")
        else:
            run(fixed, STREAM + "study_connect", "ipv4")


if __name__ == "__main__":
    main()
