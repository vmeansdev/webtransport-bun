# AGENTS.md

Map and non-negotiable invariants for working in `webtransport-bun`. Detailed specifications, defaults, and operational workflows live in `docs/`.

## Project scope
- **Goal:** Production-ready WebTransport for **Bun 1.5.x** (primary) plus **Node** and **Deno** on **macOS, Linux, and Windows**, backed by a Rust `wtransport` core (`crates/core/`) with a `napi-rs` addon (`crates/native/`), a C library (`crates/ffi/`) and Swift and Python packages (`crates/uniffi/`, `bindings/`), and a sans-IO `quinn-proto` WASM engine (`crates/wasm/`).
- **Capabilities:** In-process server & client, datagrams with Promise backpressure, uni/bidi Node streams (`Readable`/`Writable`/`Duplex`), and W3C client-facade parity.
- **Non-goals:** Transparent reverse proxying; implementing QUIC from scratch.

## System of record (`docs/`)
- Role-based entry point: [docs/START_HERE.md](docs/START_HERE.md)
- API contract, limits, and `E_*` error codes: [docs/SPEC.md](docs/SPEC.md)
- Threading, budgets, shutdown, and rate-limit design: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
- W3C facade & `/portable` parity matrix: [docs/PARITY_MATRIX.md](docs/PARITY_MATRIX.md)
- Runtime defaults, flow-control windows, and runbooks: [docs/OPERATIONS.md](docs/OPERATIONS.md)
- Verification gates and pass criteria: [docs/TESTPLAN.md](docs/TESTPLAN.md)
- CI, coverage floors, and release pipeline: [docs/CI.md](docs/CI.md)
- Branches (`development` default, `main` releases), channels, and tags: [docs/BRANCHING.md](docs/BRANCHING.md)
- Agent workflow (tooling, worktrees, plans/reviews, coverage, WASM/IWA): [docs/AGENT_WORKFLOW.md](docs/AGENT_WORKFLOW.md)
- Security defaults & vulnerability reporting: [SECURITY.md](SECURITY.md)
- Local setup, hooks, formatting, and PR rules: [CONTRIBUTING.md](CONTRIBUTING.md)

## Non-negotiable invariants
1. **Stream & datagram surfaces:** Expose streams as Node `Readable`/`Writable`/`Duplex` with standard backpressure; expose datagram sends as bounded Promises.
2. **Tokio runtime isolation:** The addon's one `Engine` owns two dedicated multi-thread Tokio runtimes—`server_runtime()` (`wt-server`, default 2 workers, never `available_parallelism()`) and `client_runtime()` (`wt-client`, 1 worker). Per-datagram N-API paths (`read_datagram`, `read_datagram_batch`, `send_datagram`, `discard_datagram`) must run directly on the N-API runtime without `server_runtime().spawn`.
3. **Bounded memory & pull delivery:** Reserve global/per-session/per-stream byte budgets before enqueueing; never push per-packet TSFN callbacks into JS.
4. **Deterministic shutdown:** Server/session/runtime close must leave zero leaked tasks, sockets, or unsettled Promises.
5. **Abuse resistance & stable error codes:** Keep per-IP rate limits and session/stream/queue caps enabled by default (see [docs/OPERATIONS.md](docs/OPERATIONS.md)). Preserve stable `E_*` codes (`E_TLS`, `E_HANDSHAKE_TIMEOUT`, `E_SESSION_CLOSED`, `E_SESSION_IDLE_TIMEOUT`, `E_SERVER_CLOSING`, `E_STREAM_RESET`, `E_STOP_SENDING`, `E_QUEUE_FULL`, `E_BACKPRESSURE_TIMEOUT`, `E_LIMIT_EXCEEDED`, `E_RATE_LIMITED`, `E_INTERNAL`).
6. **Explicit W3C parity:** No silent no-op options; document every divergence in [docs/PARITY_MATRIX.md](docs/PARITY_MATRIX.md).
7. **Honest coverage & Rust unit tests:** Keep floored Rust logic modules free of N-API `Env` wrappers (`*_napi.rs` / `server_spawn.rs` stay separate) and cover native Rust with Rust unit tests alongside TS tests.
8. **Deterministic tests:** Never write unbounded waits (`await iter.next()`, open-ended `for await`) in tests; enforce via `scripts/check-bounded-waits.ts`.

## Mechanical gates & commit discipline
- **Branches:** All work branches off and lands on `development` via PR (`main` takes release merges and hotfixes only; see [docs/BRANCHING.md](docs/BRANCHING.md)).
- **Commits:** One scoped logical change per commit; message format **Verb + What + Why** (e.g., `Add error codes for stable programmatic handling`).
- **Rust builds:** Build and test locally with Forge (`rforge`) in its own `CARGO_TARGET_DIR`; releases, coverage, sanitizers and reported benchmarks use plain Cargo ([docs/AGENT_WORKFLOW.md](docs/AGENT_WORKFLOW.md)).
- **Tooling:** Prefer `bun` / `bunx --bun` over `npx`; never commit `.scratch/`, `docs/superpowers/`, `.release-evidence/`, `.bench-evidence/`, or local plan markdown (`scripts/check-tracked-hygiene.sh`).
- **Checks to keep green:** `bun run typecheck`, `bun test packages/` (includes `scripts/check-doc-truth.ts`, `scripts/check-bounded-waits.ts`, `scripts/check-actions-pinned.ts`, `scripts/check-structure.ts`), `cargo test --workspace`, `bun run check:rust` (fmt, clippy `-D warnings` for the workspace and WASM, `scripts/check-rust-lints.ts`, the fast repo gates), `bash scripts/check-tracked-hygiene.sh`.
- **Rust lints:** Fix the code first. If a lint must stay, use a narrow `#[expect(lint, reason = "...")]`; `scripts/check-rust-lints.ts` requires the reason and strict clippy fails an expectation that no longer fires. Never `#[allow]` and never weaken a `[lints]` table or `docs/rust-lints/policy.json` (see [docs/AGENT_WORKFLOW.md](docs/AGENT_WORKFLOW.md#rust-lint-exceptions)).
