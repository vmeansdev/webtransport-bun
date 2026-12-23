# Agent Workflow and Operational Conventions

Durable engineering conventions for automated and human contributors working in this repository. Keep [AGENTS.md](../AGENTS.md) concise; place detailed operational guidance here or in the topic docs listed there.

## Runtime and toolchain selection

- Prefer `bun` and `bunx --bun` over `npx` for project scripts, TypeScript checks, and tests (use `bun --bun` / `bunx --bun` where a Node shebang would otherwise pick Node).
- Use Node only for an explicitly requested Node-compatibility check, and use the bundled Node installation—never a mise-managed Node installation.
- Rust uses the version pinned in `rust-toolchain.toml` and `.github/release-toolchain.json`. If an exported `RUSTUP_TOOLCHAIN` overrides it, pass `cargo +<version>`.

## Building Rust with Forge

[Forge](https://github.com/0xtlt/forge) wraps Cargo and compiles with its own backend instead of LLVM. Use it for local builds and tests:

```bash
export CARGO_TARGET_DIR="$PWD/target/forge"
rforge test --locked --workspace
CARGO="$(command -v rforge)" bun run build:native
```

- **Always set a target directory of its own.** Cargo and Forge write the same file names, so sharing one can put Forge output into a Cargo build. The machine-local `.cargo/config.toml` may point every worktree at one shared directory.
- Install a pinned release under the name `rforge`, because other tools are also called `forge`: download `install.sh` at the tag you want, read it, then run `FORGE_BIN_NAME=rforge sh install.sh --version v0.2.3`. Put `~/.forge/bin` on `PATH`. `rforge doctor` checks the setup. It must support the version in `rust-toolchain.toml`; v0.2.3 supports 1.100.1.
- **Use plain Cargo (LLVM) for** released binaries, release evidence, coverage, sanitizers, fuzzing, Miri, mutation runs and any performance number you report. Forge has no sanitizers, and its Windows support is experimental.
- Forge pays off for the addon: after a one-line edit a release rebuild took 6 s against 15 s with Cargo, and a clean build 15 s against 34 s (Apple Silicon, 10 cores, 2026-12-22). For Rust unit tests after a small edit the two are about equal, so either is fine.
- [relax](https://github.com/makepad/relax), a Rust JIT, was tried the same day at `a1de1bdd` and not adopted. It refuses a `cdylib`-only crate, an edit plus the related tests took 8.6 s against 4 to 5 s, and about 40 of 1,087 `native` tests failed that pass with Cargo and Forge, mostly because its test runner rejects `--color`. It is worth another look once `crates/core` is a plain library.
- CI builds with Cargo, so run `bun run check:rust` and `cargo test --workspace` before you push. If a test fails only under Forge, repeat it with Cargo before you look for a bug in our code.

## Mutation addon builds

On macOS, the mutation runner passes `-C strip=none` to the final disposable addon crate. Rust's automatic debuginfo stripping can leave the Mach-O LINKEDIT string pool misaligned on macOS 27. The runner retains normal signing and loader validation. Other platforms, Rust test binaries, dependencies and production builds keep their usual build policies.

## Worktrees and tracked hygiene

- For isolated parallel work, create worktrees with `git wt-add` when installed on the machine (same arguments as `git worktree add`; copy-on-write clones `target`, `node_modules`, and machine-local `.cargo` so the worktree starts warm).
- Never commit local planning/issue scratch or evidence bundles: `.scratch/`, `docs/superpowers/`, `.release-evidence/`, `.bench-evidence/`, and non-fixture `*.jsonl` files are forbidden by `scripts/check-tracked-hygiene.sh` (enforced in pre-commit and CI).
- Keep project documentation under `docs/` rather than adding new markdown files to the repository root.
- Local feature issues and specs, when used, live untracked under `.scratch/<feature>/` (`spec.md` and `issues/<NN>-<slug>.md` with a `Status:` header and `## Comments` history).

## Planning, reviews, and autonomous execution

- Major architectural or multi-file refactors use an explicit plan under `docs/superpowers/plans/` (untracked/local-only, not `/tmp`) reviewed sequentially by an Architect pass and a Critic pass before execution:
  - Set `Status: APPROVED` before the final approving review round and bind verdicts to the exact plan path and SHA; any edit after a verdict invalidates it and requires re-approval.
  - Focused re-approval rounds address open findings without reopening already-closed design decisions.
  - Once approved, execute the plan as specified without mutating the plan file itself.
  - Subagents inherit the lead agent's model unless explicitly overridden and execute their assigned scope without launching nested planning/review workflows.
- After scoped native or coverage refactors, run an auto-review pass and report findings before continuing related work.
- When instructed to continue through all phases or subphases, run to completion without pausing for per-step confirmation.

## Testing, coverage floors, and local proofs

- Native Rust code must carry its own Rust unit-test coverage (`cargo test --workspace`), separate from TypeScript tests.
- Keep floored Rust logic modules (`crates/core/src/{limits,server,session,spawn_tracked}.rs`, `crates/wasm/src/{governor,h3,endpoint,cert,verify}.rs`, and any extracted logic submodules) free of N-API `Env` wrappers. Place N-API bindings in `*_napi.rs` and spawn glue in `server_spawn.rs` so `scripts/check-llvm-cov-floors.py` (90% line / 90% function / 80% branch for Rust; 90% line / 90% function for floored Bun files) stays honest.
- Tests must never use unbounded waits on async iterators or streams (`scripts/check-bounded-waits.ts`).
- For real test listeners, bind port zero on the socket that will serve traffic. Pass its reported port to clients and child processes. Probing and releasing a port leaves a race between workers. Use `nextRelayPort` only for in-memory relays. The native `reusePort` tests require Python 3 on Linux and macOS to hold a temporary SO_REUSEPORT socket until the first server joins the group.
- For the whole TypeScript suite locally use `bun run test:parallel` (`scripts/test-parallel.ts`: one test file per process in a worker pool, a first failure fails the gate and triggers an isolated diagnostic rerun); it takes about two minutes where `bun test packages/` in one process takes about fifteen. The CI test job runs the same pool, and so does the coverage job with `--coverage-dir` and `--together packages/webtransport/test/wasm`: line hits merge exactly, but Bun's LCOV has no per-function records, so the tests that carry the floored function coverage share one process.
- Before a timing-sensitive local run (loop reproducers, soak, fairness or latency numbers) run `bash scripts/check-load.sh`; it fails when the 1-minute load exceeds twice the core count, and a number taken above that measures the machine. Give any CPU-stress helper its own time limit so it ends even if its cleanup never runs.
- When verifying browser/IWA or interop gates locally, prefer an installed local Chrome/Chromium when available, and build and run the local proof rather than stopping at missing build artifacts.

## Rust lint exceptions

The shared `[workspace.lints]` table and the standalone crates' tables deny the guide's lints; `scripts/check-rust-lints.ts` pins them to `docs/rust-lints/policy.json`. When clippy or rustc rejects code, in this order:

1. Fix the code.
2. If the lint must stay (an FFI `unsafe` module, an infallible trait method), add the narrowest `#[expect(lint, reason = "...")]`. The attribute is the record: `scripts/check-rust-lints.ts` rejects one without a non-empty reason, and clippy `-D warnings` fails an unfulfilled expectation, so it cannot go stale. The compliance owner tracks these sites in the release evidence; contributors only write the attribute.
3. Never use `#[allow]` or `#[warn]`, never lower or drop a table entry, and never `#[ignore]` a test without a reviewed `ignoredTests` entry. A real policy change edits the manifest and runs `bun scripts/check-rust-lints.ts --update` in the same reviewed diff.

Run `bun run check:rust` before reporting Rust work done: it runs fmt, strict clippy for the workspace and the WASM crate (default, all features, wasm32), the lint policy gate and the fast repository gates.

## Source layout

`packages/webtransport/src` is grouped by engine, then by domain:

- Entry points stay at the top: `index.ts` (native root), `wasm.ts`, `portable.ts`, `sink-reader.ts`, and the test-only `internal.ts`.
- `shared/` (and `shared/options/`): errors, types, options and helpers both engines use.
- `native/<domain>/`: the native engine (`client`, `server`, `session`, `streams`, `recv`, `datagrams`, `facade`, `options`, `types`), with the addon loader at `native/`.
- `wasm/<domain>/`: the WASM engine (`endpoint`, `manager`, `session`, `client`, `server`, `facade`, `transport`), with its API at `wasm/api.ts`.
- `sink/` (stream sink, including `wasm-sink.ts`) and `portable/` (the `/portable` backend selector).

`scripts/check-structure.ts` enforces engine isolation by path, relative to `src`: `native/**` plus `index.ts` and `portable/portable-native.ts` are native; `wasm/**` plus `wasm.ts` and `sink/wasm-sink.ts` are WASM (lists in `scripts/checks/structure/config.ts`). Neither engine imports the other, type imports included, except `portable/portable-native.ts`, which bridges native to WASM; `shared/**` imports neither engine; only `internal.ts` and `portable/portable-native.ts` (`ALLOWED_INDEX_VALUE_IMPORTERS`) take a runtime value import from `index.ts`. A file's name never decides its engine, so put a new engine module under its engine's directory.

`packages/webtransport/test` mirrors this: `native/<domain>/`, `wasm/<domain>/` (exactly the set CI's `wasm` job runs and the OS matrix skips), `cross-engine/`, `parity/` (what `scripts/parity-evidence.ts` runs), `sink/`, `unit/`, `scenarios/`, `repo-gates/` (tests of the repository's own scripts and policies), and the shared `helpers/`. Test files keep their base names; put a new test in the directory of the code it covers.

## Engine boundaries and runtime invariants

- **Two engines:** Native (`crates/core/`, `wtransport` + Tokio) is the primary backend. `crates/native/` puts it into Bun, Node and Deno with `napi-rs`, `crates/ffi/` into C, `crates/uniffi/` into Swift and Python (`bindings/`). Behaviour goes into the core and is tested there; an adapter only converts, and uses only the core's public API; WASM (`crates/wasm/`, sans-IO `quinn-proto` + H3/WT with JS-owned UDP I/O) is a separate engine.
- **WASM / IWA surface:** Browser WASM networking for 1.0 targets Chromium Isolated Web Apps (IWA) over Direct Sockets (`createServer` / `createIwaServer` from `@webtransport-bun/webtransport/wasm`, async—distinct from the root sync native `createServer`). IWA proof bundles (`origin.txt`, `.wbn`/`.swbn`) are generated locally and stay untracked (typically under `.release-evidence/iwa/`).
- **Error and budget invariants:**
  - Invalid client `caPem` must map to `E_TLS` (never `E_INTERNAL`).
  - Recv-full datagrams drop (`E_QUEUE_FULL`); send-full datagrams wait and fail with `E_BACKPRESSURE_TIMEOUT`. Do not raise the default 2 MiB per-session or 512 MiB global queue budgets to hide drops.
  - Published package entrypoints target compiled JS and `.d.ts` under `dist/` with native binaries under `prebuilds/`.
