"""Validate the executable parts of the mutation workflow."""
import shlex
import yaml


class StrictLoader(yaml.BaseLoader):
    def construct_mapping(self, node, deep=False):
        result = {}
        for key, value in node.value:
            key = self.construct_object(key, deep=deep)
            if key in result:
                raise ValueError(f"duplicate YAML key {key}")
            result[key] = self.construct_object(value, deep=deep)
        return result


def load_workflow(text):
    for token in yaml.scan(text):
        if isinstance(token, (yaml.tokens.AnchorToken, yaml.tokens.AliasToken, yaml.tokens.TagToken)):
            raise ValueError("unsupported YAML reference or tag")
    return yaml.load(text, Loader=StrictLoader)


def require(ok, message):
    if not ok:
        raise ValueError(message)


def verify(text, routes):
    workflow = load_workflow(text)
    jobs = workflow["jobs"]
    probes, reconcile = jobs["probes"], jobs["reconcile"]
    matrix = probes["strategy"]["matrix"]
    require(set(matrix) == {"include"}, "unsupported matrix")
    rows = [(r["os"], r["shard"]) for r in matrix["include"]]
    require(len(rows) == len(set(rows)) and set(rows) == set(routes), "matrix routes")
    require(probes.get("if") == "github.event_name == 'workflow_dispatch' || github.event.pull_request.head.repo.full_name == github.repository", "probe job condition")
    require(probes["strategy"].get("fail-fast") == "false", "probe fail-fast")
    require(probes["runs-on"] == "${{ matrix.os }}", "probe runner")
    steps = probes["steps"]
    def find(predicate, message):
        found = [(i, s) for i, s in enumerate(steps) if predicate(s)]
        require(len(found) == 1, message)
        return found[0]
    def action(prefix, message):
        return find(lambda s: s.get("uses", "").startswith(prefix + "@"), message)
    def checkout():
        i, step = action("actions/checkout", "checkout")
        require("if" not in step and step.get("with") == {
            "ref": "${{ github.event.pull_request.head.sha || github.sha }}", "persist-credentials": "false"
        }, "checkout revision")
        return i
    checkout_i = checkout()
    python_i, python = action("actions/setup-python", "Python setup")
    require("if" not in python and python.get("with", {}).get("python-version") == "3.12.10", "Python version")
    pip_i, pip = find(lambda s: "scripts/mutations/requirements.txt" in s.get("run", ""), "Python dependency")
    require("if" not in pip and pip["run"] == "python -m pip install -r scripts/mutations/requirements.txt"
            and checkout_i < python_i < pip_i, "Python dependency order")
    rust_i, rust = action("dtolnay/rust-toolchain", "Rust setup")
    require("if" not in rust and rust.get("with", {}).get("toolchain") == "1.100.1" and pip_i < rust_i, "Rust version")
    bun_i, bun = action("oven-sh/setup-bun", "Bun setup")
    install_i, install = find(lambda s: s.get("run") == "bun install --frozen-lockfile", "Bun dependencies")
    require(bun.get("if") == install.get("if") == "runner.os == 'Linux'" and
            bun.get("with", {}).get("bun-version") == "1.5.0" and rust_i < bun_i < install_i, "Bun setup order")
    setup_i, setup = find(lambda s: "scripts/install-wasm-ubuntu.sh" in s.get("run", ""), "WASM setup step")
    expression = setup.get("if", "")
    terms = [term.strip() for term in expression.split("||")]
    require(len(terms) == 3 and set(terms) == {
        "matrix.shard == 'wasm-fixtures'", "matrix.shard == 'engine-pairs'", "matrix.shard == 'engine-pairs-b'"
    }, "WASM setup condition")
    commands = [line.strip() for line in setup["run"].splitlines() if line.strip() and not line.lstrip().startswith("#")]
    require(commands == ["rustup target add wasm32-unknown-unknown", "bash scripts/install-wasm-ubuntu.sh",
                         "cargo install wasm-bindgen-cli --version 0.2.121 --locked"], "WASM setup commands")
    run_i, run = find(lambda s: "scripts/mutations/run.py" in s.get("run", ""), "probe command")
    require(install_i < setup_i < run_i and "if" not in run and run["run"] ==
            "python -B scripts/mutations/run.py --shard ${{ matrix.shard }} --output mutation-results", "probe routing")
    upload_i, upload = find(lambda s: s.get("uses", "").startswith("actions/upload-artifact@"), "upload")
    require(upload_i > run_i and upload.get("if") == "always()" and upload["with"]["name"] ==
            "probes-${{ runner.os }}-${{ matrix.shard }}-attempt-${{ github.run_attempt }}" and upload["with"]["path"] == "mutation-results/"
            and upload["with"]["if-no-files-found"] == "error", "upload contract")
    require(reconcile["needs"] == "probes" and "if" not in reconcile, "reconcile dependency")
    steps = reconcile["steps"]
    checkout_i = checkout()
    download_i, download = find(lambda s: s.get("uses", "").startswith("actions/download-artifact@"), "download")
    require(download["with"] == {"pattern": "probes-*", "path": "attempts"}, "download contract")
    stage_i, stage = find(lambda s: s.get("run") == "python3 -B scripts/mutations/select_attempts.py",
                          "stage latest attempts")
    require("if" not in stage, "stage latest attempts")
    command_i, command = find(lambda s: "scripts/mutations/aggregate.py" in s.get("run", ""), "reconcile command")
    require(checkout_i < download_i < stage_i < command_i and "if" not in download and "if" not in command,
            "reconcile step order")
    lines = [line.strip() for line in command["run"].splitlines() if line.strip() and not line.lstrip().startswith("#")]
    require(len(lines) == 1 and "#" not in lines[0], "unsupported reconciliation shell")
    prefix = 'python3 -B scripts/mutations/aggregate.py --revision "$(git rev-parse HEAD)" '
    require(lines[0].startswith(prefix), "reconcile revision")
    actual = shlex.split(lines[0][len(prefix):])
    expected = [f"evidence/probes-{'Windows' if os == 'windows-latest' else 'Linux'}-{shard}" for os, shard in routes]
    require(len(actual) == len(set(actual)) and set(actual) == set(expected), "reconcile artifact routes")
