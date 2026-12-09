# GA 1.0.0 audit fixes — plan 0

**Status:** APPROVED (revision 3; architect and critic reviews, then a focused re-approval of this exact text by both)
**Date:** 2026-12-04
**Base:** `development` @ `ed2f015f`
**Branch:** `fix/ga-1.0.0-audit` (holds this plan; each phase ships as its own PR into `development`)
**Source:** the 2026-12-04 release-readiness audit of `ed2f015f` (local, untracked: `.scratch/release-1.0-audit/audit-2026-12-04.md`). Finding IDs below are that audit's.

## 1. Goal and scope

Close every P0, P1 and P2 finding of the audit so that an `rc.6` can be frozen and the 20 `gaRequired` claims collected against it.

- **In scope:** 4 P0, 22 P1, 35 P2 (inventory in §9).
- **Out of scope:** P3 findings and follow-ups (§10), tagging `rc.6`, soak runs, evidence promotion.
- **Maintainer decisions already taken:** scope is all of P0–P2; the dynamic-QPACK findings are fixed, not deferred; delivery is one PR per phase.

## 2. Rules for every phase

1. **One PR per phase, at most 5 files per phase**, tests and docs included. A phase that turns out to need a sixth file is split before work continues.
2. **One scoped commit per fix** (`Verb + What + Why`).
3. **Regression test first.** Each code fix lands with a test that fails on `ed2f015f` and passes after. Workflow, ops and doc phases (R2, R3a, R5a, R5b) are verified by the check named in the phase instead. New real-engine WASM tests are named `wasm-*.test.ts` so the `test:wasm` glob runs them.
4. **Rust fixes get Rust unit tests** in a module the coverage floors allow. Logic that must be unit-tested moves out of NAPI binding code into a floored module.
5. **Every new test wait is bounded** (AGENTS.md rule 8).
6. **Stable `E_*` codes are preserved.** A fix that changes which code a path reports updates `docs/SPEC.md` in the same PR. **CHANGELOG entries are not written per phase:** each PR body carries a "Changelog:" line, and phase R5b, which runs last, writes them all into `CHANGELOG.md`.
7. **Any W3C behaviour change updates `docs/PARITY_MATRIX.md` in the same PR.**
8. **Behaviour-changing phases start with a grep for existing tests that assert the old behaviour** and list those files before coding; they count toward the 5-file limit.
9. **Phase exit gate** (run locally before opening the PR; output quoted in the PR body):
   - `cargo test -p native` and/or `cargo test --manifest-path crates/wasm/Cargo.toml`
   - `cargo fmt --all --check`; `cargo clippy --workspace -- -D clippy::all`, plus `crates/wasm` clippy once R1a lands
   - `bun run typecheck`, `bunx --bun biome lint packages/webtransport/src/`
   - `bun run test` for native/TS phases; `bun run test:wasm` for WASM phases (needs `wasm-bindgen-cli 0.2.121` on `PATH`)
   - `bun scripts/check-doc-truth.ts` and `bun run test:scripts`, always (doc-truth also reads workflow hashes, `lib.rs`, `session_napi.rs` and several docs)
   - the CI coverage job green when a floored file is touched (`endpoint.rs`, `h3.rs`, `governor.rs`, `session.rs`, `server.rs`, `limits.rs`, `backend.ts`, `backend-wasm.ts`, `wasm-webtransport.ts`)
10. **Review of a phase must execute the changed path**, not only read the diff.
11. **Phases that share a source or workflow file run in the order given in §8.** Doc files (`SPEC.md`, `PARITY_MATRIX.md`, `OPERATIONS.md`, `SECURITY.md`, `COMPATIBILITY.md`, `CI.md`) are exempt: phases add to separate sections and the later PR rebases.
12. **Any phase that edits `test.yml`, `release.yml` or `coverage.yml` re-pins that workflow's `workflowSha256` in `docs/release-claims.json` in the same PR.** `check-doc-truth.ts` fails on a mismatch, and evidence from an un-pinned workflow is rejected at the candidate. A phase that adds a CI job also notes its check name for R4a.
13. **R1c rewrites many test files.** When a phase and an R1c PR touch the same test file, whichever lands second rebases.

## 3. Shared mechanisms

These are defined once and used by several phases. A phase must not introduce a second variant.

- **M1 — WASM locally-closed reaper (introduced in A2).** The endpoint keeps a set of locally closed connection handles. `close_conn_protocol_error` and `fail_session_before_establish` call `Connection::close()`, emit `ConnectionClosed` only if the handle was newly inserted into the set, and release budget as today; they do not touch `conns`/`sessions`, because their 16 call sites keep using them. One `reap_locally_closed(now)` flushes transmits and calls `cleanup_connection`; it runs at the tail of every public endpoint method that can mutate state (`recv`, `handle_timeout`, `poll_transmits`, `connect`, `open_stream`, `open_wt_session`, `close_wt_session`, `drain_wt_session`, `send_datagram`, the `stream_*` methods, `poll_event*`). Set membership is the idempotency. Every later engine-initiated close (W3, W4) goes through M1.
- **M2 — datagram receive-overflow policy (both engines; written into SPEC by A3, referenced by W4 and G2).**
  1. Byte budget full → stop pulling from QUIC (both engines already do this).
  2. Anything pulled that cannot be queued is dropped and counted under the existing queue-session drop reason.
  3. Never close the connection for overflow, and never await an enqueue without selecting on close.
- **M3 — `toUint8Array(chunk)` (introduced in N2a, reused by N2b).** Views by `buffer/byteOffset/byteLength`, `ArrayBuffer` wrapped, anything else `TypeError`.
- **M4 — stream-limit ceiling (introduced in N4a).** `maxStreamsPerSessionBidi/Uni` ≤ 65,536, one contract for both engines. No cross-check against `maxStreamsGlobal` is added: that option is server-only, `maxStreamsGlobal: 0` is a valid tested value, and the ceiling alone removes the hang.

## 4. Track A — blockers

### A1. QPACK encoder-stream length arithmetic (P0-A)
- **Files:** `crates/wasm/src/h3.rs`, `.github/workflows/test.yml`, `docs/release-claims.json` (rule 12).
- **Fix:** replace `n1 + nlen_us` (h3.rs:741-744) and the value-length arithmetic at :749 with `checked_add` → `QpackError::Invalid`; reject a declared name or value length larger than the stream buffer cap before waiting for more bytes.
- **32-bit coverage:** new CI step on ubuntu-24.04 — `rustup target add i686-unknown-linux-gnu`, `apt-get install gcc-multilib`, then `cargo test --manifest-path crates/wasm/Cargo.toml --target i686-unknown-linux-gnu` in the debug profile (overflow checks on). This runs the whole existing crate suite unchanged on a 32-bit `usize`; no new dependency or test annotations.
- **Tests:** vectors for the literal-name branch (the audit's 6-byte instruction), the value-length branch, and the Insert With Name Reference branch each return `Err(Invalid)`; an in-range incomplete instruction still returns `Ok(0)`.
- **Done when:** the tests pass on host and i686. The three vectors already fail on a 64-bit host at `ed2f015f` (they return `Ok(0)`), so the fix is test-covered even without the lane; the lane exists to catch the next 32-bit-only defect.
- **Risk:** the i686 build has not been tried (the plan was written on macOS); `ring` must build with multilib. The crate has no feature gating, so a parser-only subset is not available. If i686 does not build, the fallback is a `wasm32-wasip1` + wasmtime lane, and if that does not build either, the lane is dropped to a follow-up and the fix ships on the host tests.

### A2. Reclaim locally-closed WASM connections (P0-B; P2 endpoint drain; P2 `stream_sessions` cleanup)
- **Files:** `crates/wasm/src/endpoint.rs`, `crates/wasm/src/endpoint_tests.rs`.
- **Fixes (separate commits):**
  1. Introduce M1.
  2. In `cleanup_connection`, when `self.conns.remove(&h)` returns `Some(conn)`: drain `conn.poll_endpoint_events()` into `self.inner.handle_event(h, ev)`; if none was a drained event, call `self.inner.handle_event(h, EndpointEvent::drained())`. Exactly once per handle — the `Some(conn)` guard ensures it (a duplicate could hit a reused slab slot).
  3. `cleanup_connection` removes the connection's `stream_sessions` entries.
  4. Separate, interop-gated commit: pump `poll_endpoint_events` in `drive`. This starts connection-ID issuance on live connections, a wire-behaviour change; it must pass `test:wasm:interop` and the IWA run, and is dropped from this phase to a follow-up if either regresses.
- **Tests:** after a handshake-deadline close, a protocol-error close, a peer-initiated close and an idle timeout: `conns`, `sessions`, the handle maps and `Endpoint::open_connections()` are 0 and exactly one `ConnectionClosed` was emitted; `stream_sessions` is empty; the audit's 4,000-Initial scenario retains nothing after the deadline.
- **Note:** the close frame is sent once and not retransmitted after the drop; the peer's idle timeout covers loss. Skipping quinn's draining period is accepted.

### A3. Native datagram forwarder must not outlive its connection (P0-C)
- **Files:** `crates/native/src/lib.rs`, `crates/native/src/session.rs` (pure helper + unit tests), `packages/webtransport/test/native/datagrams/datagram-unread-session-release.test.ts` (new), `docs/SPEC.md` (M2).
- **Fix:** take a channel permit with `dgram_tx.try_reserve()` before `try_reserve_queued_bytes_with_session` (lib.rs:1917), so a failed permit never leaves bytes reserved. On a full channel the datagram is dropped and counted under `DatagramDropReason::QueueSession` (no new reason, so the metrics surface does not widen). The decision is a pure function in `session.rs` returning `Queued | Dropped | Closed`. The byte-budget park stays as the first line of backpressure.
- **Tests:** Rust unit tests for the three outcomes. Bun test: server that never reads datagrams, client sends 2,300 small datagrams and closes; `sessionsActive` returns to 0, `session.closed` settles, `datagramsDropped` > 0, all within bounded waits.
- **Not changed:** the client forwarder's select-on-notify, which is correct for the client.

### A4. Release pipeline and package README (P0-D)
- **Files:** `.github/workflows/publish.yml` (only if the diagnosis needs it), `packages/webtransport/README.md`, `scripts/check-doc-truth.ts`, `packages/webtransport/test/repo-gates/internal-doc-truth.test.ts` (existing; its fixture at :307-309 and expectations at :813-823 assert the phrases being removed), `docs/CI.md`.
- **Fixes:**
  1. Make the package README state-neutral: remove "not GA / install `@canary` / no rc on npm" and link to the status page. Stop requiring those phrases for the package README in `check-doc-truth.ts` and update the existing test to match.
  2. Diagnose the rc.5 `ENEEDAUTH`. `publish.yml` already installs npm 11.18.0 and requests `id-token: write`, so the likely cause is an unconfigured npm trusted publisher, which is maintainer-side. This phase may therefore end with no `publish.yml` change and a written diagnosis.
- **Maintainer-only steps:** configure the npm trusted publisher for `publish.yml` + environment `npm-publish`; add protection rules to that environment.
- **Done when:** doc-truth and `internal-doc-truth.test.ts` pass with the neutral README, and `docs/CI.md` lists what the `rc.6` publish run must show. The publish path is only proven by that run, outside this plan.

## 5. Track N — native engine and core TypeScript

### N1a. Session-end disposal errors the readable (P1 N1)
- **Files:** `packages/webtransport/src/index.ts`, `native-readable.ts`, `read-group.ts`, one new test file, `docs/SPEC.md`; plus any existing test found by rule 8 (candidate: `native-readable.test.ts`) — if that makes six, the SPEC edit moves to N1b.
- **Fix:** disposal after session close/reset errors the controller with `E_SESSION_CLOSED` (or `E_STREAM_RESET`); a clean close happens only after a real native EOF; bytes already received stay readable before the error.
- **Tests:** the audit's four server-side variants read `data → E_SESSION_CLOSED`.

### N1b. Unaccepted client stream reads EOF on peer close (P2)
- **Files:** `crates/native/src/client_stream.rs` and/or `packages/webtransport/src/index.ts`, one test file.
- **Fix:** diagnosis first (the native origin is not traced). The stream must error like the accepted case.
- **Test:** the audit's variant rejects with `E_SESSION_CLOSED`.

### N2a. BufferSource normaliser, native (P1 N2)
- **Files:** `packages/webtransport/src/shared/buffer-source.ts` (new, M3), `index.ts`, one new test file.
- **Fix:** use M3 at the five native sites: index.ts:5254, 4754, 2281, 3191 and the datagram writable at 4517.
- **Tests:** `Uint16Array`, `Float32Array`, `DataView`, `ArrayBuffer` round-trip byte-exact on stream writable, server writable, datagram writable and `sendDatagram`; a string rejects with `TypeError`.

### N2b. BufferSource normaliser, WASM facade (P1 N2)
- **Files:** `packages/webtransport/src/wasm/facade/wasm-webtransport.ts`, `wasm-server-session.ts` (if it has a write path), one new real-engine test file.
- **Fix:** apply M3 at wasm-webtransport.ts:296-299 and :791-793, which pass chunks unnormalised to wasm-bindgen `&[u8]` parameters. This is from reading, not yet executed; the test establishes it first.
- **After:** N2a (imports M3), G2 (same file), R1b.

### N3a. A failed write terminates the stream, TypeScript (P1 N3)
- **Files:** `packages/webtransport/src/native/streams/streams.ts`, `index.ts`, one new test file, `docs/SPEC.md`.
- **Fix:** on write or finish failure the send half is reset natively, queued writes fail, and the Duplex is destroyed; the web adapter resets when `write`/`close` rejects, and `abort()` on an errored writer still sends a reset.
- **Tests:** after `E_STOP_SENDING` and after `E_BACKPRESSURE_TIMEOUT`, the next write callback fires with an error, `'close'` is emitted, the peer observes a reset within a bounded wait, `streamsActive` returns to 0.

### N3b. Write deadline and out-of-band reset, Rust (P2)
- **Files:** `crates/native/src/client_stream.rs` (the deadline and abort logic as plain functions with unit tests in this module, outside the NAPI-typed methods), one TS test file if needed.
- **Fix:** the backpressure deadline covers the command enqueue (client_stream.rs:2063, 2338); reset is signalled out of band (flag + `Notify` selected against `write_all`/`finish`) so it cannot queue behind stalled data.
- **Tests:** Rust unit tests — a write behind a full command queue fails at the deadline; `reset()` frees the reservation while a write is stalled.

### N4a. Stream-limit ceiling and timeout bounds (P1 N4, N5)
- **Files:** `packages/webtransport/src/index.ts`, `crates/native/src/limits.rs`, `crates/native/src/lib.rs`, `crates/native/src/client.rs`, one new test file.
- **Cause (known):** quinn-proto pre-allocates one map entry per permitted remote stream at connection creation (`connection/streams/state.rs:191-195`), and lib.rs:906-911 / client.rs:899-904 pass `limit + 16` straight in. Cost is O(limit) per connection; 1e9 is the hang.
- **Fix:** M4 in `validateLimitsShape` and `limits.rs`, plus a clamp at the two quinn call sites; every `*TimeoutMs` ≤ 2^31−1. Out of range → `E_INVALID_ARGUMENT`.
- **Tests:** each bound rejects just above and accepts at the limit; Rust unit tests for `limits.rs`. `options-validation.test.ts` is unaffected because M4 has no cross-check.

### N4a-doc. Document the ceiling and apply it to WASM (after N4a)
- **Files:** `docs/SPEC.md`, `docs/OPERATIONS.md` (per-connection cost of stream limits), `packages/webtransport/src/wasm/api.ts` (`normalizeWasmEndpointOptions` applies M4), one test file.

### N4b. `close()` argument validation (P2)
- **Files:** `packages/webtransport/src/index.ts`, one new test file.
- **Fix:** validate before flipping `#closed` at index.ts:2261, 3174, 4384: code is an integer in 0..2^32−1, reason ≤ 1024 UTF-8 bytes, else `E_INVALID_ARGUMENT`; set the flag only after the native call succeeds.
- **Tests:** `close({code:"7"})` throws, a following valid `close()` works and `closed` settles; out-of-range codes and an over-long reason throw.

### N5a. Bounded rate-limit maps (P1 N6)
- **Files:** `crates/native/src/rate_limit.rs`, `crates/native/src/lib.rs` (only if call sites change), `SECURITY.md`, `docs/SPEC.md`.
- **Fix:** key IPv6 peers by /64 always (the existing `ip_prefix`, rate_limit.rs:138-150), IPv4 per address. Cap each map at 65,536 entries as a backstop to the existing idle sweep; at the cap, new keys share one per-server overflow bucket (constant time, still limiting, existing peers unaffected).
- **Tests:** Rust unit tests — two addresses in one /64 share a bucket; more distinct keys than the cap leaves the map at the cap and the overflow bucket still limits.

### N5b. Atomic server stream admission (P2)
- **Files:** `crates/native/src/server_metrics.rs`, `crates/native/src/lib.rs`.
- **Fix:** add `ServerMetrics::try_admit_stream_with_session(session_counter, global_cap, session_cap)` with rollback, beside `try_reserve_queued_bytes_with_session`; use it at lib.rs:1407/1412, 1519/1524, 1615/1622, 1687/1694, reserving before `open_bi()/open_uni()` and releasing on failure.
- **Tests:** Rust unit test — N concurrent admissions against caps admit exactly the cap, globally and per session.

### N6a. Error wrapping on stream accept/open (P2)
- **Files:** `crates/native/src/client.rs`, `crates/native/src/error.rs` (the "codeless" prefix, :78), `crates/native/src/lib.rs`, one new test file, `docs/SPEC.md`.
- **Fix:** carry the upstream message through the channel without re-stringifying a `napi::Error`; map a connection timeout to `E_SESSION_IDLE_TIMEOUT`. **Contract:** a local or peer application close ends the accept iterator as done; an idle timeout or transport error rejects with the mapped code. This agrees with N1a, where data streams error with `E_SESSION_CLOSED` at session end.
- **Tests:** idle-timeout accept iteration rejects with `E_SESSION_IDLE_TIMEOUT` (not `E_INTERNAL`); a peer close ends the iteration cleanly; Rust unit tests for the mapping.

### N6b. Certificate-rotation error code (P2)
- **Files:** `crates/native/src/server.rs` (construction sites :108-131, :179, :222 and its unit tests at :458-679), `packages/webtransport/test/native/tls/tls.test.ts` (asserts `E_INTERNAL` at :474, :867, :909, :912), `docs/SPEC.md` (:336 documents `E_INTERNAL`).
- **Fix:** a rotation refused because the certificate or key material is invalid reports `E_TLS`, exactly where `createServer` would report `E_TLS` for the same input. Refusals that are not about TLS material — an unknown name on `removeSniCert`, SNI configured without a default certificate — keep `E_INTERNAL`.
- **Tests:** the existing Rust unit tests and `tls.test.ts` assertions are updated to the new code for bad material and left as they are for the other refusals.

### N7. Stream sink (P2 framing length wrap; P2 buffer reference release)
- **Files:** `crates/native/src/stream_sink.rs`, `client_stream.rs`, `packages/webtransport/src/sink/sink.ts`, one new test file.
- **Fixes:**
  1. `frame_len` does its arithmetic in `u64` with `checked_add`, compares against `max_frame_bytes` as `u64`, then casts; overflow or a total below the header size → `E_SINK_FRAME_FAULT`.
  2. At `open_read_sink_common`, create a threadsafe function (pattern at client.rs:1804) and unref it so it does not hold the event loop. Its JS-thread callback takes `buffer_ref` under the mutex and unrefs it. The sink task calls it once, non-blocking, from a drop guard on every exit path. `sinkReleaseBuffer` stays as the idempotent fast path.
- **Tests:** Rust unit test for the wrapping length. A process-global live-reference counter (incremented at `create_reference`, decremented at `unref`, exposed through the existing test seam) returns to baseline after a stream ends without `close()`. The counter is compiled only under the existing test-seam cfg, so it does not add to the shipped seams the audit lists as P3.

### N8. 0-RTT caches and pool key (P2 ×2)
- **Files:** `crates/native/src/zero_rtt.rs`, `client_pool.rs`, `client.rs`, `docs/SPEC.md`.
- **Fixes:** cap `SHARED_TLS` and `VAULTS` with least-recently-used eviction; trim `early_takes` with ticket eviction; sort and dedup pins in `TlsIdentityKey::new`. `PoolKey` includes idle timeout, keep-alive, QUIC windows, stream caps and QPACK capacity.
- **Tests:** Rust unit tests — maps stay at the cap; `[a,b]`, `[b,a]`, `[a,b,a]` share one key; two connects differing in idle timeout do not share an endpoint.
- **Not changed:** vault tokens stay sequential; they are presentable only by code in the same process. Recorded in SPEC.

### N9. W3C facade conformance (P2 `sendOrder`; P2 undocumented divergences)
- **Files:** `packages/webtransport/src/shared/send-scheduler.ts`, `index.ts`, `docs/PARITY_MATRIX.md`, one new test file. No existing test asserts dispatch order.
- **Fixes:** delete the duplicate scheduler in `index.ts` and import `send-scheduler.ts` (shared with the WASM facade); sort higher `sendOrder` first. Reject URLs with a fragment; throw from the constructor for an invalid URL; reject `ready` when `close()` is called while connecting. In `PARITY_MATRIX.md`, for both facades: datagram `incoming/outgoingMaxAge` and `HighWaterMark`, `writable.sendOrder`, per-stream `getStats`, and the placeholder `getStats()` fields are recorded as divergences; the "backed by real quinn transport stats" line is corrected. Also the `server_id` JSDoc label fix from R2.
- **Decision:** the missing datagram attributes are documented, not implemented, and stay absent rather than present-and-ignored (AGENTS.md rule 6).
- **Tests:** dispatch order for `[1,5,3]` is `[5,3,1]`; fragment URL throws; close-while-connecting rejects `ready`; the datagram attributes are absent on both facades.
- **Check during the phase:** whether the URL and close-while-connecting divergences also exist in `wasm-webtransport.ts`; if so, a follow-up phase N9b after N2b.

## 6. Track W — WASM engine, and Track G — WASM JS glue

### W1. Capsule parsing cost and drain events (P1 W1, W8)
- **Files:** `crates/wasm/src/capsule.rs`, `endpoint.rs`, `endpoint_tests.rs`.
- **Fixes:** parse capsules with a cursor and drain the buffer once per call; cap capsules handled per DATA frame and reset the CONNECT stream beyond it; emit `SessionDraining` at most once per session; reject `WT_DRAIN_SESSION` with a non-empty payload.
- **Tests:** a 1 MiB frame of empty capsules is processed with a bounded operation count (assert the count, not wall time); 1 MiB of drain capsules yields one `SessionDraining`; another connection's close event is still delivered.

### W2. Pump cost and protocol writes (P1 W2, W3)
- **Files:** `endpoint.rs`, `endpoint_tests.rs`.
- **Fixes:** (1) remove the `None => self.drive_all(now)` fallback in `recv` (endpoint.rs:1780-1783) for datagrams quinn does not attribute to a connection. (2) Protocol bytes (stream-type header, close capsule, HEADERS, QPACK inserts) are never silently truncated: a per-stream pending-prefix buffer is flushed before payload; `open_stream` fails when the header cannot be queued.
- **Tests:** a junk datagram leaves per-connection drive counts unchanged; with the send window exhausted, a newly opened stream's data is delivered intact once the window opens, or the open fails — never accepted and lost.

### W3. Session lifecycle (P1 W6, G5; P2 credit leak, admission-cap leak, secondary CONNECT)
- **Files:** `endpoint.rs`, `endpoint_tests.rs`.
- **Fixes (one commit each):**
  1. Operations on a closed or unestablished session fail; a second `close_wt_session` is a no-op; no datagrams are delivered for a closed session.
  2. When the peer ends a session, finish/reset the local send half and stop the receive half of its CONNECT stream so the bidi credit returns.
  3. An ended session no longer counts as an unlatched CONNECT.
  4. On a secondary CONNECT `200`, bytes and FIN that arrived with it are forwarded.
  5. **The engine owns closing session-less connections, in both roles, with the same rule.** When a connection's live-session and pending-CONNECT count reaches zero, re-arm the existing `connect_deadline` to `now + handshakeTimeoutMs`; a new session or CONNECT before expiry disarms it; expiry closes through M1. There is no earlier client-side close, so a connection can be reused for a new session inside the grace period and the close capsule is always delivered first. The rule covers pooled and non-pooled clients, because each connect makes its own QUIC connection. JS never closes the connection for this; an explicit `manager.close()` still closes at once.
- **Commit order:** 1 → 2 → 3 → 4 → 5, so each earlier test is written against a connection that persists.
- **Tests:** 200 sequential session open/close cycles succeed on one connection, each reopening inside the grace period; a session after server-initiated closes is admitted at the default cap; a co-arriving close reports its code and reason; after the last session closes and the grace period passes (driven by the test clock, not wall time), client and server both report 0 connections, and the peer had received the close capsule.
- **Accepted cost:** a server slot stays occupied for up to `handshakeTimeoutMs` (default 10 s) after its last session closes, instead of indefinitely.
- **Check during the phase:** a non-pooled manager releases its UDP socket once the engine reports its only connection closed, so a script that calls `session.close()` can exit.

### W4. Datagram receive overflow; rate-limit table (P1 W7, G2 engine half; P2 bucket table)
- **Files:** `endpoint.rs`, `governor.rs`, `endpoint_tests.rs`, `packages/webtransport/src/wasm/api.ts` (map the counter), `SECURITY.md`.
- **Fixes:** (1) M2: when a popped datagram fails `try_push_event` (endpoint.rs:3659-3667), drop it, bump a governor counter and continue; keep the zero-budget park at :3623. Surface the counter in the governor snapshot and map it to `datagramsDropped`. The existing test that accepts a connection close here is changed to require the drop. The "rate limiter unavailable" close stays but goes through M1. (2) At the bucket cap, evict the least-recently-used zero-owner bucket instead of refusing new peers; stop scanning the whole table on every check.
- **Tests:** budget 1500 B, two 1000 B datagrams → one delivered, one dropped, connection alive, counter 1; 4,000 distinct sources followed by a new peer → admitted.
- **Recorded limitation (`SECURITY.md`):** without QUIC Retry, a spoofed-source Initial flood can still occupy `maxHandshakesInFlight` for `handshakeTimeoutMs`; memory is bounded once A2 lands. A pressure-gated Retry is the follow-up design (§10).

### W5a. Dynamic QPACK negotiation and size limits (P1 W4, W5)
- **Files:** `crates/wasm/src/h3.rs`, `endpoint.rs`, `endpoint_tests.rs`.
- **Fixes:** the encoder starts at capacity 0 and is enabled only after the peer's SETTINGS, at `min(local, peer)`; it references un-acknowledged entries only if the peer allows blocked streams. A decoded field-section byte budget and field-count cap are enforced and advertised in SETTINGS.
- **Tests:** a dynamic client against a static-only server, and the reverse, complete a session; an oversized decoded section is rejected with the right H3 error and bounded allocation.

### W5b. QPACK decoding correctness (P2 Required Insert Count; P2 encoder-stream re-parse)
- **Files:** `crates/wasm/src/h3.rs`, `endpoint_tests.rs` (or the `h3` test module).
- **Fixes:** RFC 9204 §4.5.1.1 Required Insert Count decoding as specified. Incomplete is distinguished from invalid on the QPACK streams: invalid UTF-8/Huffman/overlong integers are errors, and an instruction is decoded only once fully buffered.
- **Tests:** the audit's vectors (130 inserts, RIC 131 → blocked, not invalid; `encoded > full_range` → invalid); invalid value bytes return an error instead of `Ok(0)`.

### W6. Close events carry their reason (P2, engine half)
- **Files:** `crates/wasm/src/endpoint.rs`, `event.rs`, `endpoint_tests.rs`, `tools/fuzz/fuzz_targets/event_encode.rs` (constructs `ConnectionClosed`).
- **Fix:** `ConnectionClosed` gains a `detail` field: the local engine's explanation of why it closed the connection (empty for a peer or clean close). `SessionClosed` keeps `reason` as the peer's close reason and gains the same `detail` field. Both are appended to the encoding, which the current TS decoder tolerates. JS then no longer needs the endpoint-global error slot in close handlers.
- **Test:** after a blocked write on connection A, connection B's clean close event has an empty `detail`.

### G1. WASM read sink handles any chunk size (P1 G1)
- **Files:** `packages/webtransport/src/sink/wasm-sink.ts`, one new real-engine test file.
- **Fixes:** split unframed chunks at the ring's payload cap; reject `framing.maxFrameBytes` above the cap at open with `E_SINK_BAD_OPTIONS`; any throw inside `drain()` becomes a terminal error record.
- **Tests:** 64 KiB ring, 200 KiB written, with a 20 ms/record consumer and with a 300 ms delayed open → all bytes delivered and a terminal `eof`.

### G2. Datagram facade (P1 G2 JS half; P2 `bytes` reads)
- **Files:** `packages/webtransport/src/wasm/facade/wasm-webtransport.ts`, `wasm-server-session.ts`, one new test file, `docs/PARITY_MATRIX.md`.
- **Fixes:** the facade subscribes to datagrams on first pull, not at construction; its queue has a fixed bound with drop-oldest and releases the reservation on drop — documented as the fixed internal equivalent of W3C `incomingHighWaterMark`; `cancel()` releases everything that arrives later. The `bytes` readable captures its controller in `start`, applies a close that happened before the first pull, and answers a pending BYOB request on close.
- **Tests:** a streams-only server stays connected after 2 MiB of unread datagrams, its streams keep working and `datagramsDropped` is greater than 0 (this covers W4's counter mapping in `backend.ts`); `bytes` reads after close resolve `done`.

### G3. Client pool (P1 G3; P2 `connectWasmUnified` leak)
- **Files:** `packages/webtransport/src/wasm/client/wasm-endpoint-pool.ts`, `backend.ts`, one new test file, `docs/SPEC.md`.
- **Fixes:** every endpoint-shaping option is part of the pool key (peer address, limits, rate limits, `wtMaxSessions`, QPACK, ticket store); `enable0Rtt` with `allowPooling` is rejected as SPEC line 67 requires; a closed manager leaves the pool; managers are reference-counted and eviction skips ones with live sessions; the pooled manager owns its transport and an unused caller socket is closed; `connectWasmUnified` validates facade options before connecting and closes the manager if wrapping fails.
- **Not here:** closing the connection after the last session — that is W3 item 5.
- **Tests:** a connect for server #2 reaches server #2; two connects differing in limits do not share a manager; `enable0Rtt` + `allowPooling` rejects with `E_UNSUPPORTED_ARGUMENT`; connect after `manager.close()` succeeds on a fresh manager; eviction at the pool limit leaves a manager with a live session usable; an unused caller socket is closed on a pool hit; an invalid facade option leaves no session on the server.

### G4a. Per-connection stream map (P2)
- **Files:** `packages/webtransport/src/wasm/api.ts`, one new test file.
- **Fix:** key stream→session entries by connection and session; clear them in `close()`.
- **Test:** two clients, A closes → B's `streamsActive` unchanged.

### G4b. Close reason from the event (P2, JS half)
- **Files:** `packages/webtransport/src/wasm/endpoint/endpoint.ts`, `backend.ts`, one new test file.
- **Fix:** the two close-event handlers (backend.ts:1302, 1337) use the `detail` carried by the event (W6) instead of `takeLastError()`. The four call-failure paths (:1686, :1698, :1742, :1791) keep `takeLastError()`, which is correct there because it is read immediately after the failing call; every other `wt_*` call that can set the slot takes and discards it so nothing stale survives.
- **Test:** real engine — after a 2 MiB write on A, B's clean close has an empty reason.

### G5. Cert rotator and IndexedDB ticket host (P2 ×2)
- **Files:** `packages/webtransport/src/wasm/server/wasm-cert.ts`, `ticket-store-hosts.ts`, two new test files.
- **Fixes:** rotation delay is computed from `min(14, validityDays)` and clamped below 2^31 ms; a throwing rotation is caught, reported through an error callback and rescheduled. The IndexedDB host wires `onabort`/`onblocked`, does not cache a rejected open, and a ticket-store failure during connect degrades to a full handshake; `finally` blocks no longer throw.
- **Tests:** `validityDays` 20 and 30 schedule one rotation before expiry; a throwing `onRotate` is followed by another attempt; an aborted transaction rejects instead of hanging.

## 7. Track R — release, CI and docs

### R1a. `crates/wasm` passes clippy (P2)
- **Files:** `crates/wasm/src/endpoint.rs` (14 errors), `crates/wasm/src/capsule.rs` (1).
- **Fix:** mechanical, except the two "identical `if` blocks", which are checked for being real logic errors before being simplified (a real one gets its own commit and test).
- **Runs first, alone**, because A2 and W1 edit the same files.

### R1b. CI runs the WASM gates (P1 R1, P2)
- **Files:** `.github/workflows/test.yml`, root `package.json`, `docs/release-claims.json` (rule 12), `docs/CI.md` (:80-82) and `docs/COMPATIBILITY.md` (:41), which both state that eight WASM files are outside `test:wasm`.
- **Fixes:** add `crates/wasm` clippy, fmt and test steps; add a `check-bounded-waits` step that is non-blocking until R1c finishes; replace the explicit 14-file list in `test:wasm` with the glob `packages/webtransport/test/wasm-*.test.ts` plus `webtransport-like.test.ts`, keeping the count guard (22 files exist today), so new WASM tests actually run.
- **Watch for:** the glob adds `wasm-native-interop.test.ts`, which needs the native addon (CI builds it first; a local `test:wasm` needs `build:native`); `internal-actions-policy.test.ts:466` pins the WASM step's command string and moves to R1c's first PR if it has to change.

### R1c. Bounded waits (P1 R1)
- **Files:** up to 5 files per PR, largest first (`native-readable.test.ts` 46, `wasm-facade-streams.test.ts` 8, `stream-peer-error-codes.test.ts` 8, …); about 19 test files plus one example file carry violations. One PR also fixes `scripts/test_ci_local.sh` step order (`bun install` before `build:native`). The last PR holds at most 3 test files plus `test.yml` (step made blocking) and `docs/release-claims.json`.
- **Done when:** `bun scripts/check-bounded-waits.ts` exits 0 and the check is required.

### R2. Alerts match the documented thresholds and labels (P1 R3, R4)
- **Files:** `ops/prometheus-alerts.yml`, `ops/README.md`, `docs/OPERATIONS.md`, `docs/METRICS.md`, `packages/webtransport/test/repo-gates/internal-doc-truth.test.ts` (extend the existing "operational alert examples" test at :1010 to compare alert names and thresholds between the file and the doc).
- **Fix:** one alert table — same names, thresholds and severities in the file and the doc; queue alert at 40% with the corrected explanation (each direction caps at 50%, so one exhausted direction reads 50%); every example uses the `server_id` label. The matching JSDoc fix is done in N9.

### R3a. Linux glibc floor (P1 R2)
- **Files:** `.github/workflows/build-prebuilds.yml`, `.github/workflows/test.yml`, `docs/release-claims.json` (rule 12), `docs/COMPATIBILITY.md`.
- **Verified by:** the new CI floor check and the container smoke.
- **Fix:** measure the current requirement first. Build the Linux prebuild against a stated floor (napi cross or zig; proposed 2.28) and enforce it in CI: the maximum `GLIBC_` version from `objdump -T` must not exceed the documented floor. Add a consumer smoke in a Debian 12 container.

### R3b. Unsupported platforms fail clearly (P1 R2)
- **Files:** `packages/webtransport/package.json`, `docs/COMPATIBILITY.md`; the loader change is in R4c. **After R4c**, because the doc describes its error.
- **Fix:** add `libc: ["glibc"]` after verifying Bun honours it; if Bun does not, the field is still added for npm and the R4c loader error is the guard under Bun. `os` and `cpu` are independent lists, so linux-arm64 and win32-arm64 cannot be excluded at install while darwin-arm64 stays; those get an explicit unsupported-platform error from the loader (R4c). linux-arm64 and musl are documented as not shipped in 1.0.

### R3c. Release gates run the shipped binaries (P2 ×2)
- **Files:** `.github/workflows/release.yml`, `.github/workflows/test.yml`, `docs/release-claims.json` (rule 12).
- **Limit:** this makes the release run's gates test that run's own prebuilds. Soak evidence stays bound to the commit, not to the binary; promoting rc binaries into the GA tarball is deferred (§10).
- **Fix:** interop and parity in `release.yml` run against the downloaded release prebuilds via `WEBTRANSPORT_NATIVE_ADDON_PATH`; add a consumer lane that loads the darwin-x64 prebuild.

### R4a. Required checks and the promotion-lock schedule (P2 ×2)
- **Files:** `.github/rulesets/integration-branches.json`, `.github/workflows/release-evidence-verify.yml`.
- **Fixes:** the consumer lanes, and every job added by A1, R1b and R3c, become required contexts; the scheduled promotion-lock check reads `main`.
- **After:** R3c. **Maintainer-only step:** applying the ruleset change to the live ruleset.
- **Verified by:** `gh api` read of the live ruleset after the maintainer applies it, and one scheduled run on `main`.

### R4b. Tarball checks cover every export (P2)
- **Files:** `scripts/test-package-artifact.ts`, `tools/package-smoke/node.mjs`, `packages/webtransport/test/repo-gates/internal-package-artifact.test.ts`.
- **Fix:** the tarball check and the smoke cover the `portable` and `sink-reader` subpaths.

### R4c. Addon loader (P2) — last in the Core TS chain
- **Files:** `packages/webtransport/src/index.ts`, `packages/webtransport/src/native/native-loader.ts` (new: the candidate-path and platform logic extracted from the top-level code at index.ts:1558-1570 so it can be tested), one new test file, `docs/COMPATIBILITY.md`.
- **Fix:** try the packaged prebuild first; use the repository path only inside the workspace; throw a stable unsupported-platform error where no prebuild exists.
- **Tests:** path order for a packaged layout and a workspace layout; the error for linux-arm64 and win32-arm64.

### R5a. Rollback (P2)
- **Files:** `scripts/rollback-drill.sh`, `.github/workflows/rollback.yml`, `docs/RELEASE_CHECKLIST.md`.
- **Fix:** absolute cleanup path; inputs passed through `env:`; the drill checks the target exists on npm and covers `dist-tag` and `deprecate`; the checklist states that the first API-compatible rollback target is the last `1.0.0-rc.N` on npm.

### R5b. Docs and changelog — runs last (P2)
- **Files:** `SECURITY.md`, `packages/webtransport/PUBLISH_CHECKLIST.md`, `CHANGELOG.md`, `docs/PARITY_MATRIX.md`, `docs/RELEASE_1.0_STATUS.md`.
- **Fix:** link GitHub private vulnerability reporting; rewrite or delete the obsolete checklist; fix the stale lines; write the CHANGELOG entries collected from every phase's PR body, with the behaviour changes of §11 called out.

## 8. Ordering

Chains are serial; different chains may run in parallel. No phase is required to be both before and after another.

| Chain | Order | Shared file or dependency |
|---|---|---|
| WASM engine | R1a → A2 → W1 → W2 → W3 → W4 → W5a → W5b → W6 | `endpoint.rs`, `capsule.rs` |
| QPACK | A1 → W5a | `h3.rs` (A1 may run alongside R1a and A2) |
| CI workflow | A1 → R1b → R3a → R3c → R1c (final PR) | `test.yml`, `release-claims.json` |
| Required checks | R3c → R4a | job names |
| Core TS | N1a → N1b → N2a → N3a → N4a → N4b → N9 → R4c → R3b | `index.ts`; R3b documents R4c's error |
| Native session | A3 → N4a → N5a → N5b → N6a | `lib.rs` |
| Native client | N4a → N6a → N8 | `client.rs` |
| Native streams | N1b → N3b → N7 | `client_stream.rs` |
| Native server | N6b (any time) | `server.rs` |
| WASM manager | W4 → N4a-doc → G3 → G4a → G4b (N4a-doc also after N4a; G4b also after W6) | `backend.ts`; M4 |
| WASM facade | W4 → G2 → N2b (N2b also after N2a) | `wasm-webtransport.ts`; M3 |
| Doc-truth test | A4 → R2 | `internal-doc-truth.test.ts` |
| WASM TS tests | G1, G2, G3, G4a, G4b, G5, N2b, W4 all after R1b | `test:wasm` glob |
| Independent | G1, G5, R4b, R5a, R1c (non-final PRs) | — |
| Last | R5b, then a full gate run on `development` and hand-over to the rc.6 freeze | |

## 9. Inventory — every in-scope finding and its phase

| Finding | Phase |
|---|---|
| P0-A QPACK length overflow | A1 |
| P0-B WASM connections not reclaimed | A2 |
| P0-C native datagram forwarder leak | A3 |
| P0-D publish pipeline and README | A4 |
| N1 truncated stream reads as EOF | N1a |
| N2 BufferSource corruption | N2a, N2b |
| N3 failed write leaves stream open | N3a |
| N4 huge stream limits hang runtime | N4a, N4a-doc |
| N5 timeout overflow | N4a |
| N6 unbounded rate-limit maps | N5a |
| W1 quadratic capsule parsing | W1 |
| W2 junk packet drives all connections | W2 |
| W3 stream header dropped under backpressure | W2 |
| W4 encoder ignores peer SETTINGS | W5a |
| W5 field-section size unbounded | W5a |
| W6 dead primary session still usable | W3 |
| W7 datagram overflow closes connection | W4 |
| W8 drain-capsule event flood | W1 |
| G1 sink oversize chunk | G1 |
| G2 unread datagrams disconnect client | W4, G2 |
| G3 client pool | G3 |
| G5 session-less connections never reaped | W3 |
| R1 bounded-waits unenforced | R1b, R1c |
| R2 Linux prebuild portability | R3a, R3b, R4c |
| R3 alert thresholds | R2 |
| R4 metric label drift | R2, N9 |
| P2 native: `close()` validation | N4b |
| P2 native: write pends / reset cannot abort | N3b |
| P2 native: sink framing wrap | N7 |
| P2 native: double-wrapped errors | N6a |
| P2 native: unaccepted stream reads EOF | N1b |
| P2 native: `sendOrder` direction | N9 |
| P2 native: undocumented W3C divergences | N9 |
| P2 native: sink buffer reference | N7 |
| P2 native: `SHARED_TLS`/`VAULTS` unbounded | N8 |
| P2 native: `PoolKey` | N8 |
| P2 native: cert-rotation error code | N6b |
| P2 native: server stream admission | N5b |
| P2 WASM: bidi credit leak per session | W3 |
| P2 WASM: admission cap leak | W3 |
| P2 WASM: endpoint drain events | A2 |
| P2 WASM: rate-limit table fill | W4 |
| P2 WASM: Required Insert Count | W5b |
| P2 WASM: encoder-stream re-parse | W5b |
| P2 WASM: stream-map metrics | G4a |
| P2 WASM: close reason from global slot | W6, G4b |
| P2 WASM: cert rotator | G5 |
| P2 WASM: `bytes` datagram reads | G2 |
| P2 WASM: IndexedDB ticket host | G5 |
| P2 WASM: `connectWasmUnified` leak | G3 |
| P2 WASM: secondary CONNECT | W3 |
| P2 WASM: `stream_sessions` cleanup | A2 |
| P2 release: darwin-x64 never loaded | R3c |
| P2 release: GA binaries rebuilt | R3c |
| P2 release: consumer lanes not required | R4a |
| P2 release: promotion-lock ref | R4a |
| P2 release: `crates/wasm` outside gates | R1a, R1b |
| P2 release: loader path order | R4c |
| P2 release: export subpaths untested | R4b |
| P2 release: rollback | R5a |
| P2 release: stale docs | R5b |

## 10. Deferred (not in this plan)

All P3 findings of the audit; pressure-gated QUIC Retry (only when handshake reservations exceed half the cap); implementing the missing W3C datagram attributes; linux-arm64 and musl prebuilds; exit-code-only evidence records; promoting the soaked rc binaries into the GA tarball; a `docs/TESTPLAN.md` refresh for the new regression tests (done with the rc.6 freeze).

## 11. Risks

- **Behaviour changes users can observe:** N1a (EOF → error at session end), N3a (stream destroyed on write failure), N4a (stream limits above 65,536 now rejected), N4b (`close()` argument errors), N5a (IPv6 limits per /64), N6a (accept iterator rejects on idle timeout), N6b (`E_TLS` instead of `E_INTERNAL` for bad rotation material), N9 (`sendOrder` direction on both facades, URL validation), W3 (connections close one handshake-timeout after their last session), W4 and A3 (datagrams dropped instead of disconnect/park), G3 (pooling rejects 0-RTT, stricter key). All are collected into the CHANGELOG by R5b.
- **`endpoint.rs` is one 4,400-line file touched by nine phases.** The WASM engine chain is the critical path.
- **A4 and R4a depend on maintainer-only actions** (npm trusted publisher, environment rules, live ruleset). The publish path stays unproven until an rc run.
- **Phases that start with a diagnosis** (N1b, A4, R3a) have unknown size until that step is done. A1's i686 lane is untried.
- **Rule 8's grep is still owed** for N1a, N3a and N6a: existing tests asserting EOF at session end, stream state after a failed write, or `E_INTERNAL` on accept were not triaged (16 test files mention `E_INTERNAL`), so those phases may need splitting when they start.
- **Every workflow-editing phase re-pins `release-claims.json`** (rule 12); forgetting it fails doc-truth and would void that workflow's evidence at the candidate.
- **A2 commit 4 changes wire behaviour** (connection-ID issuance) and is gated on interop and IWA runs.
- **Design claims not yet executed:** the WASM-facade BufferSource bug (N2b) and the per-connection cost figures behind M4 are from reading; their phases establish them by test first.
- **Evidence gaps carried from the audit:** WASM engine findings were reproduced as host unit tests, not through the built artifact; nothing ran on Linux, Windows or Chromium.

## 12. Review record

| Round | Reviewer | Verdict | Plan SHA-256 |
|---|---|---|---|
| 1 | Architect | APPROVE WITH CHANGES — 18 required changes, all applied in revision 2 | (revision 1, superseded) |
| 2 | Critic | APPROVE WITH CHANGES — 7 blocking findings, all applied in revision 3 | (revision 2, superseded) |
| 3 | Architect, then Critic | Focused re-approval of revision 3 | recorded in the commit that adds this file |
