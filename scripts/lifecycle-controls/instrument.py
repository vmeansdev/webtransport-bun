"""Instrument a disposable source archive only. Without --apply, check anchors."""
import sys
from pathlib import Path

crates = [Path("crates/native/src"), Path("crates/core/src")]
files = {}


def edit(name, old, new, method=""):
    path = next((p for c in crates if (p := c / (name + ".rs")).exists()), None)
    if path is None:
        raise ValueError(f"{name}: no such module")
    code = files.get(path, path.read_text())
    start = code.index(f"pub fn {method}(") if method else 0
    end = code.index("\n    }", start) if method else len(code)
    body = code[start:end]
    if body.count(old) != 1:
        raise ValueError(f"{name} {method}: expected one {old}")
    files[path] = code[:start] + body.replace(old, new) + code[end:]


# Give each method a distinct diagnostic tag. The injected switch runs only
# in the archive and routes exactly one method through the historical API.
for kind in ("bidi", "uni_recv"):
    methods = ["feed_read_group", "sink_wait_exit"]
    if kind == "uni_recv":
        methods.append("read_batch")
    for method in methods:
        edit(f"client_stream/{kind}_napi", "env.spawn_settled(STREAM_UNSETTLED,",
             f'env.spawn_settled("control/{kind}/{method}",', method)
for kind in ("bidi", "uni"):
    edit("client/session_handle", "env.spawn_settled(UNSETTLED,",
         f'env.spawn_settled("control/open/{kind}",', f"create_{kind}_stream")
edit("server_napi/ops", '"E_INTERNAL: server TLS rotation ended unsettled"', '"control/tls"')
edit("promise_napi", "let (promise, settle) = promise(self, unsettled)?;", """
        if unsettled.starts_with("control/") {
            if std::env::var("WT_CONTROL").as_deref() == Ok(unsettled) {
                eprintln!("BYPASS {unsettled}");
                return self.spawn_future(async move {
                    crate::napi_error::IntoNapi::into_napi(fut.await)
                });
            }
            eprintln!("PROTECTED {unsettled}");
        }
        let (promise, settle) = promise(self, unsettled)?;""")
# Force the real reader through its bridge. Park it after the first chunk
# so the peer's close cannot release it before the production abort phase.
edit("client_stream/read_single",
     "if let Some(result) = read_deferred_direct_kept(handle, Some(handle.read_hold())).await? {",
     """if std::env::var_os("WT_PARK").is_none()
        && let Some(result) = read_deferred_direct_kept(handle, Some(handle.read_hold())).await? {""")
edit("client_stream/bridges_read", "sent = bridge.read_tx.send(chunk) => {",
     """sent = bridge.read_tx.send(chunk) => {
                                    if std::env::var_os("WT_PARK").is_some() {
                                        tokio::time::sleep(std::time::Duration::from_secs(20)).await;
                                    }""")
edit("server/drain", "if accept_tasks == 0",
     'if (abort_attempted || std::env::var_os("WT_PARK").is_none()) && accept_tasks == 0')
edit("server/drain", "engine.bridges.abort_owner(server_id);",
     'eprintln!("ABORTED_BRIDGES {}", engine.bridges.abort_owner(server_id));')

if sys.argv[1:] == ["--apply"]:
    if Path(".git").exists():
        raise SystemExit("use a disposable git archive")
    child = Path("packages/webtransport/test/helpers/promise-teardown-child.ts")
    code = child.read_text()
    if code.count("await worker.terminate();") != 1:
        raise ValueError("worker termination anchor")
    child.write_text(code.replace("await worker.terminate();",
        '(await import("node:fs")).writeFileSync(process.env.WT_READY_FILE!, JSON.stringify({pending,depth}), {flag:"wx"});\nawait worker.terminate();'))
    for path, code in files.items():
        path.write_text(code)
print(f"Verified instrumentation anchors in {len(files)} files")
