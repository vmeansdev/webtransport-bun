# 1.0.0 Release-Readiness Audit — Round 4 (`ace1dc6a` / `development`, 2026-12-12)

This report preserves the findings at `ace1dc6a`. The independent audit at
`d307739d` recovered the expected hidden-directory artifacts and verified
typed-view BYOB delivery on Bun, Node and Deno. It found a different P0 in
the release attachment scanner. The follow-up records the fixes and current
release holds. [Independent comparison](GA-1.0.0-independent-audit-2026-12-12.md#comparison-with-round-four) · [Remediation audit](GA-1.0.0-remediation-audit-2026-12-12.md)

Four parallel adversarial audits were executed against `development` at `ace1dc6a` (after PRs #35–#39):
1. **Native Engine & Vendored Forks** (`crates/native/`, `vendor/quinn-proto-fork/`, `vendor/wtransport-fork/`)
2. **WASM Engine & TypeScript Surface** (`crates/wasm/`, `packages/webtransport/src/`)
3. **CI/CD, Release Pipeline & Supply Chain** (`.github/workflows/`, `docs/release-*.json`, `scripts/`, `SECURITY.md`)
4. **Docs, Changelog & Test Suite Integrity** (`docs/`, `CHANGELOG.md`, `README.md`, `packages/webtransport/test/`)

**Verdict: Not yet ready to tag `v1.0.0-rc.N` / `v1.0.0`.** One **P0 release blocker** will fail `release.yml`, `fuzz.yml`, and `iwa.yml` artifact uploads on any tag build, and **8 P1s** (3 runtime/security bugs + 3 release/CI defects + 2 release-doc contradictions) should be resolved before cutting the RC.

---

## Summary by Severity

| Severity | Count | Highlights |
|---|---:|---|
| **P0** | 1 | Missing `include-hidden-files: true` on 6 `.release-evidence/` upload-artifact steps (`release.yml`, `fuzz.yml`, `iwa.yml`) |
| **P1** | 8 | Native infinite busy-loop on `maxQueuedBytesPerStream: 0`; WASM `closeManagerResources` hangs `finish()` in callbacks; unbounded WASM `pending_section_ric`; `release.yml` missing wasm32 toolchain & CodeQL drift; `vendor/**` CodeQL ignore vs `SECURITY.md`; Bun `1.3.14` vs `1.4.5` floor gap; contradictory `CHANGELOG.md`; stale `RELEASE_1.0_STATUS.md` |
| **P2** | 14 | `send_ctrl_lossless` runtime-isolation violation; `.expect()` panics in `udp_send_batch`/`datagram_reflector`; BYOB datagram corruption (`DataView`/`Uint32Array`); facade code-less `DOMException`/plain `Error`; `createUnifiedClient` validation; `openAdditionalWasmSession` timeout leak; duplicate `push`+`pull_request` CI runs; stale `cargo-test-` restore-keys; `release.yml` unfrozen `bun install`; `iwa.yml` `candidate_commit` mismatch; Linux-only `wtransport-fork` tests; fork/CI doc drift; vacuous `backpressure.test.ts` + silent `parity-pooling.test.ts` pass-through |
| **P3** | 12 | Minor edge cases, polish, and doc/comment updates |

---

## P0 — Release Blockers (Must Fix Before RC)

### P0-1. Missing `include-hidden-files: true` on 6 `actions/upload-artifact@v4.6.2` steps uploading `.release-evidence/`
- **Files:**
  - `.github/workflows/release.yml:265-272` (`fuzz` job)
  - `.github/workflows/release.yml:640-645` (`bench-regress` job)
  - `.github/workflows/release.yml:683-688` (`distributed-scale` job)
  - `.github/workflows/release.yml:1002-1007` (`release` job — `npm-publish-input`)
  - `.github/workflows/fuzz.yml:56-63`
  - `.github/workflows/iwa.yml:157-170`
- **Root cause:** `actions/upload-artifact@v4.6.2` defaults `include-hidden-files` to `false`, silently excluding dot-directories like `.release-evidence/`. This was previously fixed in `soak-long.yml` (`154a1a8d`) and `bench-bandwidth.yml`, but missed in these 6 steps.
- **Impact:** Any `v1.0.0-rc.N` / `v1.0.0` tag build fails in `bench-regress`, `distributed-scale`, and `release` (`npm-publish-input`), while `fuzz.yml` and `iwa.yml` silently drop their `.release-evidence/` proofs (breaking the `fuzz-gates` and `iwa-direct-sockets` GA claims).
- **Fix:** Add `include-hidden-files: true` to all 6 steps and re-pin affected workflow SHA-256s in `docs/release-claims.json`.

---

## P1 — High Severity

### P1-1. Native infinite 100%-CPU busy-loop on stream write when `maxQueuedBytesPerStream: 0`
- **Files:** `crates/native/src/limits.rs:66`, `crates/native/src/client_stream/budget.rs:184-193`, `crates/native/src/client_stream/write_admit.rs:76-108, 156-168`
- **Root cause:** `limits.rs` allows `maxQueuedBytesPerStream: 0`, and `StreamBudget::max_reservation()` returns `0` (unlike `half()`, which floors session/global to `1`). For any non-empty write, `reserve_piece` reserves `0` bytes, enqueues an empty `SendChunk`, advances `offset += 0`, refreshes `next_deadline`, and loops forever in `while offset < len`.
- **Fix:** Raise `maxQueuedBytesPerStream` floor to `1` in `limits.rs` (and guard `max_reservation() == 0` with `E_LIMIT_EXCEEDED` in `admit_pieces`).

### P1-2. WASM `closeManagerResources` skips `_closeFromConnection()`, leaving `finish()`/`writer.close()` unsettled when closed inside an event callback
- **Files:** `packages/webtransport/src/wasm/manager/manager-tls.ts:249-265`, `packages/webtransport/src/wasm/endpoint/endpoint-pump.ts:115-131, 169-196`, `packages/webtransport/src/wasm/session/stream.ts:239-250`
- **Root cause:** When `close()` runs inside a callback (`EndpointPump.pumping === true`), `beginClose()` defers `ConnectionClosed` dispatch, then `closeManagerResources` calls only `stream._dropRetained()` instead of `stream._closeFromConnection()` before clearing `params.streams` and calling `endpoint.finishClose()`. Pending `stream.finish()` / `writer.close()` promises hang forever (violating Invariant #4).
- **Fix:** Call `stream._closeFromConnection()` in `closeManagerResources` (which already calls `_dropRetained()`).

### P1-3. Unbounded `Session.pending_section_ric` growth & ignored QPACK Stream Cancellation in WASM
- **Files:** `crates/wasm/src/endpoint/qpack.rs:18-23`, `crates/wasm/src/h3/qpack_streams.rs:158-163`, `crates/wasm/src/endpoint/protocol_io.rs:232-236`, `crates/wasm/src/endpoint/connect_server.rs:71-76, 98-104, 131-138`
- **Root cause:** With dynamic QPACK enabled, `pending_section_ric` records `(stream_id, ric)` for every encoded header block (including 404/429 responses) and only removes entries on Section Acknowledgement. QPACK Stream Cancellation (`01 stream_id`) discards `_sid`, and `pending_section_ric` has no cap or cleanup on stream reset/close, allowing a malicious peer to grow linear memory without bound.
- **Fix:** Remove `stream_id` from `pending_section_ric` on QPACK Stream Cancellation and on stream reset/close, and bound its size.

### P1-4. `release.yml` `release` job omits wasm32 C toolchain setup
- **Files:** `.github/workflows/release.yml:888-945` vs `.github/workflows/channels.yml:166-170`
- **Root cause:** `release` runs `bun scripts/test-package-artifact.ts build` (which compiles `ring` for `wasm32-unknown-unknown`) without installing `clang lld llvm` or exporting `CC_wasm32_unknown_unknown` / `AR_wasm32_unknown_unknown`.
- **Fix:** Add the same `clang lld llvm` install and `CC_wasm32_unknown_unknown` / `AR_wasm32_unknown_unknown` env setup used by the other 8 wasm-building jobs.

### P1-5. `release.yml` `codeql` job drifted from `codeql.yml`, and global `vendor/**` ignore violates `SECURITY.md`
- **Files:** `.github/workflows/release.yml:54-76`, `.github/workflows/codeql.yml:48-58`, `.github/codeql/codeql-config.yml:3-5`, `SECURITY.md:114, 133-138`
- **Root cause:** `release.yml` still uses legacy `autobuild` without `build-mode: none`, `config-file`, or `category`. Meanwhile `.github/codeql/codeql-config.yml` excludes `vendor/**` globally without justification/scope, conflicting with `SECURITY.md:133-138` since `vendor/wtransport-fork` and `vendor/quinn-proto-fork` are maintained forks not scanned by `cargo audit`.
- **Fix:** Align `release.yml` to `build-mode: none` + `category`, and either remove `vendor/**` from `codeql-config.yml` (relying on CodeQL v4 overlay caching for PR speed) or explicitly document & scope it in `SECURITY.md`.

### P1-6. Stated Bun floor (`>= 1.3.14`) has zero CI coverage (CI tests `1.4.5` exclusively)
- **Files:** `packages/webtransport/package.json:52`, `package.json:59`, `tools/interop/package.json:18`, `.github/release-toolchain.json:3`, `examples/echo-playground/Dockerfile:4`, `examples/compose-collab/Dockerfile:4`, `README.md:122, 131`, `AGENTS.md:6`, `docs/COMPATIBILITY.md:10`, `docs/OPERATIONS.md:457`, `docs/TESTPLAN.md:30`
- **Fix:** Bump the stated minimum Bun floor to `>= 1.4.5` (and `@types/bun` / Dockerfiles / docs) as deferred from PR #36, or restore a `1.3.14` CI matrix leg.

### P1-7. `CHANGELOG.md` has contradictory adjacent WASM send-fairness bullets and omits PR #38's `quinn-proto` fixes
- **Files:** `CHANGELOG.md:1305-1336`, `CHANGELOG.md:943-945`
- **Fix:** Reconcile the two adjacent WASM fairness bullets, add PR #38's `quinn-proto` duplicate `RESET_STREAM` fix + 1,200 B share floor + tail-starvation fix, and update the stale "one added counter" description.

### P1-8. `docs/RELEASE_1.0_STATUS.md` still claims the 2026-12 audit fix series exists only as unpushed local branches
- **Files:** `docs/RELEASE_1.0_STATUS.md:182-198`
- **Fix:** Update the section to reflect that PRs #35–#39 are merged on `development` and CI jobs (`wasm-i686`, `linux-glibc-floor-build`, `linux-old-distro-smoke`, etc.) have run and passed.

---

## P2 — Medium Severity

### Native & Vendored Forks
- **P2-1 (`AGENTS.md` Invariant #2):** `send_ctrl_lossless` (`crates/native/src/client_stream.rs:118-131`) hardcodes `RUNTIME.spawn` instead of using the handle's `BridgeRuntime`, spilling client-stream `Finish` fallbacks onto `wt-server`.
- **P2-2 (Production `.expect()` panics):** `udp_send_batch` (`crates/native/src/udp_send_batch/socket.rs:28-55`, `backpressure.rs:31`) and `datagram_reflector` (`crates/native/src/datagram_reflector/queue.rs:84`) use `.expect()` on `try_clone()`, `thread::Builder::spawn()`, and mutex locks instead of returning `E_INTERNAL` / recovering poison.

### WASM & TS Surface
- **P2-3 (BYOB datagram corruption):** `packages/webtransport/src/native/facade/w3c-datagrams.ts:135-140` and `packages/webtransport/src/wasm/facade/wt-datagrams.ts:94-99` cast `byobRequest.view as Uint8Array` instead of wrapping `new Uint8Array(view.buffer, view.byteOffset, view.byteLength)`, crashing on `DataView` and corrupting multi-byte `TypedArray` views (`Uint32Array`).
- **P2-4 (Facade & public-surface error contract):** Code-less `DOMException` in `packages/webtransport/src/wasm/facade/wasm-webtransport.ts:170-176` and `packages/webtransport/src/native/facade/webtransport-facade-helpers.ts:134-174`; plain `Error` in `packages/webtransport/src/wasm/server/wasm-server-session.ts:67-79` and `packages/webtransport/src/wasm/server/wasm-cert.ts:42-88`; missing `createW3CMappedError` for `certHashBase64`+`caPem` in `packages/webtransport/src/wasm/client/connect-options.ts:264-267`.
- **P2-5 (`createUnifiedClient` validation):** `packages/webtransport/src/wasm/client/unified.ts:158-179` throws raw `TypeError` on non-object `args` or non-function `create`, and accepts arbitrary unknown `kind` strings.
- **P2-6 (`openAdditionalWasmSession` timeout leak):** `packages/webtransport/src/wasm/manager/manager-ops.ts:168-191` deletes the JS map entry on timeout without calling `endpoint.closeSession(...)`, allowing a late 200 to leave a zombie `WasmSession` or `failedPendingOpens` entry.

### CI, Security & Release
- **P2-7 (Duplicate `push` + `pull_request` CI runs):** `.github/workflows/test.yml:3-12` and `.github/workflows/coverage.yml:2-11` lack `push.branches: ["main", "development"]`, doubling runner load and causing cache-write races on every PR push.
- **P2-8 (Stale `cargo-test-` restore-keys + unused `codeql.yml` `target/` cache):** 8 jobs in `test.yml`/`coverage.yml` still reference `cargo-test-` instead of `cargo-test-v2-`; `codeql.yml` caches `target/` despite `build-mode: none` not running `cargo build`.
- **P2-9 (`release.yml` unfrozen `bun install`):** `.github/workflows/release.yml:203` runs `bun install` without `--frozen-lockfile`.
- **P2-10 (`iwa.yml` `candidate_commit` mismatch):** `.github/workflows/iwa.yml:39-42, 159` invites dispatching for an older `candidate_commit` while uploading `iwa-proof-${{ github.sha }}`, which `scripts/release-evidence/cli/run-producer.ts:61-64` rejects (`run.headSha !== commit`).
- **P2-11 (`wtransport-fork` tests Linux-only):** `.github/workflows/test.yml:481-485` skips `wtransport-fork` OS-specific socket/TLS driver tests on macOS and Windows.

### Docs & Test Integrity
- **P2-12 (Fork docs drift):** `SUPPORT.md:14-16`, `docs/COMPATIBILITY.md:89-91`, `docs/FORK_MAINTENANCE.md:180-280`, and `vendor/quinn-proto-fork/VENDORED.md:75-78` understate the 5-patch `quinn-proto-fork` delta or contradict the "cannot drop while credit-sharing is needed" policy.
- **P2-13 (`docs/CI.md` & `docs/TESTPLAN.md` drift):** Stale "six-way matrix" (`docs/CI.md:32`), outdated Linux-only step list (`docs/CI.md:35`), stale `SOAK_DURATION=120` PR description (`docs/CI.md:92`, `docs/TESTPLAN.md:21`), stale `v1.0.0-rc.1..rc.5` claim (`docs/CI.md:285`), and stale `Bun 1.3.14` coverage proof reference (`docs/TESTPLAN.md:30`).
- **P2-14 (Weak/vacuous tests):** `packages/webtransport/test/native/session/backpressure.test.ts:437-475` wraps its only assertion inside `if (m.backpressureTimeoutCount > 0)` (passes vacuously with 0 assertions); `packages/webtransport/test/parity/parity-pooling.test.ts:36-40` reports 3 unexecuted WASM pooling tests as passed in `parity-evidence.json`.

---

## P3 — Low Severity (12 items)

- **Native:** `GlobalTier::attempt` second-chance retry skipping `step_aside` on `Err(Tier::Session)` (`crates/native/src/client_stream/send_admission_server.rs:156-166`); `enqueue_piece` not selecting on `state.ended.notified()` when the 256-slot channel is full (`crates/native/src/client_stream/write_admit.rs:114-133`); `share_connection_credit` counting stopped streams in `credit_holders` for one `max_data` round (`vendor/quinn-proto-fork/src/connection/streams/state.rs:928-942`).
- **WASM:** Secondary client CONNECT timeout not clearing `qpack_blocked_streams`/`pending_out` (`crates/wasm/src/endpoint/events.rs:193-196`); `WtEndpoint::open_stream` checking `u32::MAX` instead of `i32::MAX` before `handle as i32` (`crates/wasm/src/endpoint/stream_io.rs:61-65`); `recv_datagram`/`connect` not calling `retire_quinn_connection` if `register(handle)` fails (`crates/wasm/src/endpoint/ingress.rs:103-112`, `crates/wasm/src/endpoint/build.rs:181-195`); `wt-datagrams.ts` `onArrival` not setting `terminated = true` after `datagramsController.error()` (`packages/webtransport/src/wasm/facade/wt-datagrams.ts:160-166`).
- **CI/Security:** `check-actions-pinned.ts` not scanning shorter `${{ inputs.* }}` interpolation (`scripts/checks/actions-pinned/scan-workflow.ts:112-121`); `.github/workflows/iwa.yml:81` installing `wbn@0.0.9 wbn-sign@0.3.1` without a lockfile.
- **Docs/Tests:** `docs/ARCHITECTURE.md:200-209` & `docs/OPERATIONS.md:668-682` missing the 1,200 B floor & `connection_blocked_dry` note; stale path in `packages/webtransport/test/cross-engine/engine-parity-session.test.ts:778` & dead `todo` plumbing in `packages/webtransport/test/cross-engine/stream-send-fairness.test.ts:11-12`; Bun floor vs CI-tested version note in runtime tables.

---

## Recommended Remediation Plan (3 Focused PRs)

1. **PR A — Release & CI Blockers (`fix/ga-audit-4-release-ci`):**
   - P0-1 (`include-hidden-files: true` on all 6 `.release-evidence/` upload steps)
   - P1-4 (`release.yml` wasm32 C toolchain), P1-5 (align `release.yml` CodeQL & resolve `vendor/**` policy), P1-6 (bump stated Bun floor to `>= 1.4.5` across `package.json`, Dockerfiles, docs)
   - P2-7 (stop duplicate `push`+`pull_request` runs in `test.yml`/`coverage.yml`), P2-8 (`cargo-test-v2-` restore-keys + drop unused `codeql.yml` `target/` cache), P2-9 (`--frozen-lockfile` in `release.yml`), P2-10 (`iwa.yml` `candidate_commit`), P2-11 (re-enable `wtransport-fork` tests on macOS/Windows), P3 (`inputs.*` scan).
2. **PR B — Native, WASM & TS Engine Fixes (`fix/ga-audit-4-engines`):**
   - P1-1 (`maxQueuedBytesPerStream >= 1` + `admit_pieces` guard), P1-2 (`closeManagerResources` calling `_closeFromConnection()`), P1-3 (WASM QPACK `pending_section_ric` cancellation/reset cleanup & cap)
   - P2-1 (`send_ctrl_lossless` runtime isolation), P2-2 (replace `.expect()` in `udp_send_batch`/`datagram_reflector`), P2-3 (BYOB `Uint8Array` view wrapping on both engines), P2-4 (facade/cert `WebTransportError` + `E_*` parity), P2-5 (`createUnifiedClient` validation), P2-6 (`openAdditionalWasmSession` `closeSession` on timeout)
   - All 7 Native/WASM P3s + regression tests for every fix.
3. **PR C — Docs, Changelog & Test Integrity (`docs/ga-audit-4-sync`):**
   - P1-7 (`CHANGELOG.md` reconciliation + PR #38 notes), P1-8 (`docs/RELEASE_1.0_STATUS.md`)
   - P2-12 (fork docs), P2-13 (`docs/CI.md`, `docs/TESTPLAN.md`), P2-14 (`backpressure.test.ts` + `parity-pooling.test.ts`)
   - Remaining P3 doc/test cleanups.
