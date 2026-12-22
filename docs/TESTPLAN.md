# TESTPLAN.md

Canonical release truth: `docs/release-status.json`. The suites below are the evidence inputs for that manifest.

## Required suites and pass criteria

### W3C stream priority and statistics

Run `WEBTRANSPORT_REQUIRE_WASM=1 bun test packages/webtransport/test/cross-engine/facade-stream-stats.test.ts` with both engines built. Check dispatch order across peer and locally opened streams, stable FIFO ties, conversion errors, rejected writes and byte counts through FIN. Linux CI runs `node scripts/verify-stream-progress.mjs` with Node 24 for the byte-stream controls, including partial BYOB reads with a minimum size, lock release, error, cancellation and pipe failure. A pending read must not advance the count. If discard makes the count unknowable, the member must be absent.

### Dashboard rendering

Exercise the compose dashboard with peer-controlled strings in session and
event fields. Await rendering of the actual strings, verify that they create
no executable elements or handlers and confirm that no payload runs.
Access-control probes alone cannot establish rendering safety.

### Rust quality gates
- `cargo fmt --check`
- `cargo clippy --locked --workspace --all-targets -- -D warnings`
- `bun scripts/check-rust-lints.ts` (lint tables, `#[allow]`/`#[expect]`/`#[ignore]`, test-only features)
- `bun run check:rust` runs both plus fmt, WASM clippy and the fast repository gates
- `cargo test --workspace`

### Test requirements

Run `bun scripts/check-test-contracts.ts` to validate the [test register](TEST_CONTRACTS.md).
The tooling suite runs this check on Linux. For review, use `--json` to locate
static test and assertion sites. Check expectations against the listed source
and review generated inputs separately.

Child-process tests drain both output streams concurrently. The deadline covers
exit and output collection. A child still running at the deadline must be
terminated before fixture cleanup. A timed-out child cannot supply a passing result.

### Unit tests
- `bun test packages/` — must pass
- Packages: webtransport (server, client, lifecycle, session-accept, backpressure, hardening, robustness, abuse, acceptance)

### Load / harness
- `bun run test:load-addon` — addon server + Rust load-client, no panics, FD stable, task gauges + queuedBytesGlobal return to baseline; writes `tools/load/rss-trend.json` and `rss-trend.csv` (RSS samples at 2s intervals)
- `bun run test:overload-addon` — of 20 attempts require exactly five admissions, a high-water mark of five, 15 capacity refusals, complete drain and a successful service canary followed by another drain.
- `bun run test:load-scale-addon` — 200 sessions, 30s; no panics, FD stable
- `bun run test:load-profiles-addon` — P2.1: handshake flood, stream-open flood, datagram flood, mixed workload. P2.3-A: contention profile (rate-limited handshakes, compliant clients progress).
- `bun run test:soak-addon` — `SOAK_DURATION` env (45s main load on PRs, 120s on integration pushes and manual dispatches); task gauges + queuedBytes return to baseline; trend-based leak gate when duration >= 3600s; writes segment-scoped `tools/load/soak-artifacts-seg-*.json` + `.csv`. The final hosted segment also writes `.release-evidence/soak-aggregate-<duration>h.json` after validating the complete hash chain.
- `bun run test:soak-addon:1h` / `:24h` / `:72h` — P2.2 staged long soak; use `workflow_dispatch` soak-long.yml for 24h/72h

### Benchmarks
- `bun run bench:handshake` — p50/p95/p99 handshake latency and close-latency p99 as JSON. It has **no latency threshold** (the old `BENCH_P95_MAX_MS` gate was removed); it fails if any handshake fails. Latency regressions belong to `bench:regress` below
- `bun run bench:stream` — stream throughput (MB/s); emits JSON: `{"name":"stream-throughput","rounds":N,"bytes":N,"elapsed_s":N,"throughput_mbps":N}`
- `bun run bench:regress` — Task 14 regression gate: warmup + repeated runs for handshake p50/p95/p99, close-latency p99, stream throughput, and datagram throughput/loss plus event-loop delay, CPU user time, and peak RSS; writes `.release-evidence/bench/bench-regress-artifact.json`; uses Student-t 95% confidence intervals and fails on missing/non-finite/semantically invalid metrics, a baseline whose exact candidate SHA/machine/Bun/Rust identity differs from the current measurement, or a statistically significant regression.

### Task 14 evidence gates
- **Coverage**: `.github/workflows/coverage.yml` runs Rust coverage for native + wasm plus Bun lcov coverage for packages (`scripts/test-parallel.ts --coverage-dir`: one process per test file, the wasm suite in one process, the per-process reports merged by `scripts/lcov-merge.ts`), uploads raw artifacts, and enforces `native_floors`, `wasm_floors`, and `bun_floors` with `>=90%` line / `>=90%` function / `>=80%` branch coverage on the risk modules named in Task 14. Native floors target logic modules (`limits.rs`, `server.rs` TLS/drain, `session.rs` capacity/datagram/stream helpers, `spawn_tracked.rs`); bind/retry spawn in `server_spawn.rs` and NAPI wrappers in `*_napi.rs` are unit-tested but intentionally outside floors. The workflow preserves `coverage/native-coverage.json` and `coverage/wasm-coverage.json`, directs Bun at `coverage/bun`, and records the observed Bun 1.5.0 LCOV source in `coverage/bun/path-proof.txt` before normalizing the report to `coverage/bun/lcov.info`. Local runs should report missing `cargo-llvm-cov` / LLVM tooling as blockers rather than fabricating coverage numbers.
- **Fuzz / property release smoke**: `bun tools/fuzz/release-smoke.ts` verifies the checked-in fixed corpus under `tools/fuzz/corpora/**`, runs the stable always-on parser/property tests, runs the Bun-side `WASM event decoder property harness` from `packages/webtransport/test/wasm/limits/wasm-limits.test.ts`, and writes `.release-evidence/fuzz/release-smoke.json`. Missing `cargo-fuzz` / `llvm-symbolizer` is a release blocker unless you are intentionally recording a tooling-blocked artifact. Every external command in the smoke runner carries an outer watchdog and artifacts timeout state in `commandResults`.
- **Distributed scale proof**: `bun tools/load/distributed-scale.ts` runs a multi-process, multi-port campaign and writes `.release-evidence/load/distributed-scale-artifact.json`. For 10,000 sessions the default uses ten parallel release-build generators across two ports. A 16-second connection ramp precedes the full 60-second probe workload. Live-set measurements and overload checks start after the ramp. Each ramped generator must offer at least the configured minimum delivery fraction (default 95%) of its scheduled datagrams and streams, excluding connection probes. A successful handshake alone cannot satisfy this check. Run the [private UDP preflight](OPERATIONS.md#private-udp-preflight-for-distributed-tests) before a physical campaign. Generator count does not establish source diversity. `sourceIdentityCount` is derived only from server-observed `session.peer.ip` values; the artifact includes normalized peer identities and `/24` or `/64` prefixes. A loopback-only run cannot satisfy a multi-source requirement and fails with an external-environment marker instead of inferring diversity from child-process count. After the steady live set reaches the exact configured session cap, a separate excess-admission phase must produce nonzero limit/rate shedding and recover to its pre-overload session/task gauge baseline. A transient discard task can finish during recovery only if the active stream count falls correspondingly and all five persistent stream tasks per session remain. The artifact records up to 256 recent recovery samples. The gate then requires final active/task/queue gauges to reach zero and records `peakLiveSessions`, `sourceIdentityCount`, `sourcePrefixCount`, `liveSetHeldMs`, `admissionShedCount`, `overloadEvidence`, `p99HandshakeMs`, `p99DatagramEnqueueMs`, `p99StreamOpenMs`, `peakQueuedBytesGlobal`, `peakRssMb`, `closeDurationMs`, and `finalGauges`, plus `lateWorkload` (final frozen-copy delta, outstanding producers, and `unknown` labelling per the freeze contract). Missing p99 evidence or missing RSS caps is a hard failure.
  Register each workload drain at submission. Seal registration before grading, reject later admissions, and wait up to 5,000 ms for all pending drains together. A rejection remains a workload error even when the remaining drains finish. A timeout fails the campaign permanently. A completed drain must leave no queued registration work for the evidence boundary.
  Freeze the workload totals (probe tail, datagram and stream counters, per-port maps, and nested reader records) synchronously at that evidence boundary. Grading and the serialized artifact publish the same frozen copy, so a failure message and the artifact can never cite different counts for one quantity. At report time the campaign takes an independent final copy and records the union-keyed deltas plus the outstanding-producer count in `lateWorkload`; producers still outstanding are labelled `unknown`. Any post-freeze movement — late successes, late errors, new ports, or new nested reader records — is a campaign failure and can never improve credit, delivery ratios, or error accounting. Failure collection and every timeout stay live and unchanged.
  Mixed probe mode must also meet the delivery floor across the campaign and on each port. Reconcile raw received totals to the port counters, then subtract one setup echo per successful connection from both submissions and receipts on that port. Count native discard as transport intake only. Earlier probe verdicts without this check require re-evaluation from the raw counts.

  The recovery gate uses the charged-memory metric recorded in each artifact. On macOS it reads `phys_footprint` via `proc_pid_rusage`. On Linux it reads `Rss - LazyFree` from `smaps_rollup`, which includes clean, resident executable pages. Other platforms and failed samples use RSS. Each artifact identifies its source in `chargedMetric` and records both raw RSS ratios in `coldStartRecoveryRatioRss` and `serviceReadyRecoveryRatioRss`. On glibc Linux arm64 and x64 the addon uses the system allocator and requests relief with `malloc_trim(0)`. It maps the 3,014,656-byte, byte-aligned UDP batch layout separately so that endpoint teardown returns those pages directly. Run `cargo test -p native --lib arm64_allocator` there and repeat both cycle arms when changing Quinn receive geometry. Other targets route Rust allocations through mimalloc (the macOS system malloc never returns freed small-zone pages; `malloc_zone_pressure_relief` is a measured no-op — see `crates/native/src/native_memory.rs`; caveat: vmmap labels mimalloc arenas "IOAccelerator" via an OS-tag collision), and `releaseNativeMemory()` purges freed pages across the runtime threads as a best-effort, bounded, delivery-safe product API.

  Sampling is symmetric by contract: every comparator sample (cold-start, service-ready, pre-close, post-close) is taken after one identical purge+GC settle as the median of three readings by charged memory; the peak sample is the largest observed raw RSS (the workload loop sleeps one second between observations and can miss brief peaks) and is never purged, and the `maxRssMb` peak cap stays enforced on rss. Before the measured workload the same Bun process performs one bounded warmup pass with a fixed workload-independent shape — exactly 1 session, 1 stream/sec, 1 datagram/sec per server slot — so `serviceReady` excludes one-time initialization only and can never absorb load-proportional residual (an earlier revision warmed at the campaign session count; that was a loaded baseline and its passes are not comparable). The authoritative comparator is `chargedMb(postClose) <= chargedMb(serviceReady) * maxRecoveryRssRatio` (default `1.25`, unchanged). The cold-start diagnostic is an absolute residency delta — `chargedMb(postClose) - chargedMb(coldStart)` at most **6.1 MB on macOS** and **13.1 MB on Linux**, caps pre-registered from platform-floor accounting (macOS: page tables, pool-thread stacks, allocator metadata, JSC steady growth, one-time init; Linux additionally charges demand-paged executable and addon text, which its metric counts; derivations in `COLD_RESIDENCY_DELTA_CAP_MB_DARWIN` / `_LINUX` in `tools/load/distributed-scale.ts`; other platforms get the smaller cap) — because the previous ratio's ~20 MB denominator flipped its verdict on cold-sample noise; the ratio stays recorded as informational. A `review-required` diagnostic blocks promotion (`promotable: false`, non-zero exit; `LOAD_SCALE_ACK_REVIEW=1` acknowledges diagnostics-only runs and is refused for `.release-evidence/` paths) and is never hidden or converted into a pass; `tools/load/sign-cold-disposition.ts` records an auditable human disposition in a separate file that never mutates the artifact, never flips `promotable`, and reconciles to the distinct status "promotable-with-reviewed-cold-diagnostic". Evidence acceptance additionally requires `coldToServiceReadyDeltaMb` to agree within 1.0 MB (median) across 4-session and 200-session lanes (un-loaded-warmup proof), the 3-cycle in-process repeat (`tools/load/rss-cycle-repeat.ts`, cycle-3 ≤ cycle-1 × 1.05) plus one purge-disabled repeat arm (`WEBTRANSPORT_DISABLE_ALLOCATOR_RELIEF=1`) as the leak falsifier, three fresh strict smoke repetitions, the 20-session localization controls, and the release-shaped scale run plus matching `drain-all` control. On macOS, load testing verified the charged metric and allocator purge. Linux uses `smaps-lazyfree`. The historical Ubuntu x64 audit used a prebuild that bound `mi_collect` locally. Current glibc x64 builds use `malloc_trim`. Verify the loaded binary and record any process-level tuning separately. The [Linux x64 comparison](OPERATIONS.md#linux-x64-server-memory-after-drain) measured a lower recovery ratio with server thread caching disabled, but mixed-load cold residency still crossed the cap. [Historical Linux results](GA-1.0.0-remediation-audit-2026-12-12.md#linux-cold-start-memory) `bun tools/load/load-scale-addon.ts` is the loopback rehearsal wrapper over the same assertions and artifact shape and writes `.release-evidence/load/load-scale-artifact.json`.

Run `bun tools/load/verify-warmup.ts four.json two-hundred.json` with all repetitions as additional paths. Collect each lane in a fresh process with `LOAD_SCALE_RESIDENCY_AUDIT=1`, a clean checkout, the standard addon and load client, and matching runtime, host, transport and campaign settings. Set the live-session floor for each lane. The verifier compares the median cold-to-ready deltas at 4 and 200 sessions, rejects a spread above 1 MiB and cannot grant release promotion. The hostname digest and kernel identify the reported environment. They do not authenticate the machine or binary. Retain independent build and host manifests. Mixed footprint availability within a comparator median or across phases invalidates the run. Consistent RSS fallback remains separately labeled.

When per-close reports are present, `warmup.allocatorReliefApplied` requires a
nonzero warmed server count and exactly that many successful warmup reports.
Campaign close reports remain in `allocatorRelief` and cannot change the
warmup result. Older combined flags cannot establish warmup relief by themselves.

### Linux mixed-load memory calibration

The Linux 13.1 MiB cold-growth threshold originated with a 20-session,
1,000-datagram/s per session, 10-second drain-all exercise on arm64. It
remains in force, including for mixed workloads. The 1,024 MiB total raw
RSS ceiling and 1.25× charged service-ready recovery limit are independent
engineering constraints. Neither has a demonstrated historical calibration
for a fully driven 10,000-session mixed campaign. A passing recovery ratio
can coexist with a peak overrun.

Set `LOAD_SCALE_RESIDENCY_AUDIT=1` on the existing distributed-scale command
to retain the selected Linux rollup in KiB at each comparator and the server
runtime and allocator settings. Sampling and release decisions stay unchanged.
For a separate **diagnostic** assessment, run
`bun tools/load/scale-residency-report.ts fresh A.json B.json C.json`
on three predeclared fresh campaigns. Use `cycles` for three ordered campaigns
in one process. A malformed record, inconsistent workload or failed check
causes a nonzero exit. The report cannot approve release evidence.

The profile covers Linux x64, Bun 1.5.0, glibc 2.44 with the server cache
setting in [Operations](OPERATIONS.md), six native workers, dedicated receive,
two Tokio workers and batch 64. Use nine Linux generators and one Mac on a
second LAN IP, two server ports and the default 10k probe workload with
a 16-second ramp, then 60 seconds at 200 datagrams and two streams per
session per second. Verify the same builds, independent process environments,
observed addresses, real generator offers and per-port receipts. Exclude one
probe per session from load counts. Require all existing hard checks and
zero remaining transport owners. Smaller, stock and underdriven runs supply
diagnostics only.

Split charged KiB into clean backing (the smaller of shared plus private
clean pages and non-anonymous RSS) and the residual. This proxy cannot
establish reclaimability by itself. Check mappings independently. Count
positive growth from cold for each component without offsetting decreases.
For three qualifying trials, reject a spread above 2 MiB per component.
Round each maximum up to whole MiB and freeze both limits and their sum
before validation. Reconcile independent smaps within 150 ms and 512 KiB,
require unexplained positive growth at most 512 KiB and live JS heap growth
at most 1 MiB. Check the process high-water mark alongside sampled RSS.

Require three new fresh runs and three complete cycles in one process.
Keep the first cold and ready references, also check each cycle's own
recovery and require each subsequent charged post-close value at most
1.05× the first. Reject unexplained accumulation, incomplete observations
or any failed attempt. No numeric mixed-load limit is active. The first
training campaign on `e9e0ae1a` missed the generator floor and exceeded
1,024 MiB in independent RSS samples. Later trials cannot replace it.

### Grouped datagrams (diagnostic)

`LOAD_SCALE_DATAGRAM_GROUP=12` runs the distributed scale workload with each
session submitting 12 datagrams back to back every 60 ms, not one every 5 ms.
Sessions stay phase-staggered per client process. The scenario is not release
evidence and does not replace `scale-10k-multisource`. The summary carries
`scenario: "grouped-datagrams"` and `datagramGroup`, `promotable` is always
false, and a run with no failures prints `diagnostic scenario, not promotable`
and exits 3, also with `LOAD_SCALE_ACK_REVIEW=1`. The harness refuses to start
it with H7 evidence, with a residency audit or with an artifact path under
`.release-evidence/`. Thresholds are evaluated unchanged and reported.

First record the packet counters of the interface that carries the campaign,
on the server and on every client host. Start before the campaign and stop
with Ctrl-C after it exits:

```bash
NIC=eth1
while :; do
  echo "$(date +%s) $NIC $(cat /sys/class/net/$NIC/statistics/rx_packets) $(cat /sys/class/net/$NIC/statistics/tx_packets)"
  sleep 1
done > "packets-$(hostname)-$NIC.txt"
```

Each line holds the time in seconds, the interface, and its received and sent
packet totals. Then run the campaign with the client launches and target host
of the ungrouped physical campaign:

```bash
LOAD_SCALE_DATAGRAM_GROUP=12 \
LOAD_SCALE_ARTIFACT_OUT=grouped-datagrams-artifact.json \
LOAD_SCALE_CLIENT_TARGET_HOST="$SERVER_ADDRESS" \
LOAD_SCALE_CLIENT_LAUNCHES_JSON="$CLIENT_LAUNCHES" \
bun tools/load/distributed-scale.ts
```

Keep the counter files beside the artifact as its companion packing evidence.
The derived value is the datagrams received by the servers
(`summary.serverDatagramsReceived` in the artifact) divided by the packets sent
by the client hosts over the whole run (last minus first sent total, summed
over the client hosts). Label it "all traffic; a lower bound on packing; also
falls when datagrams are lost". Submitted counts from the transcripts are never
the numerator: they include datagrams that were queued or evicted and never
sent. Loopback values are not wire packing (offload merges packets).

Even perfect packing may miss delivery on a DigitalOcean c-32. It receives at
most about 166,667 packets/s, and 10,000 sessions at 200 datagrams/s need 12.0
datagrams per packet with nothing left for the roughly 31,900 packets/s of
stream traffic and ACKs. Reserving those takes 14.1 to 14.8 per packet. Such a
miss says nothing about the server.

Relative to its session's own start, the first datagram of a group is sent no
later than in the gate. Sessions start up to about 55 ms later, because they
spread over one 60 ms slot instead of 5 ms, and arrivals are burstier. Sender-
side waiting, up to about 55 ms for data produced evenly, is not measured.
Datagram p99 covers setup echoes only. The client's late count is in 60 ms
slots and `maxSubmitNs` covers 12 sends, so neither compares with the gate. The
gate's client is a rebuilt binary with the same command and the same send
schedule, not the same bytes.

### Interop
- `cd tools/interop && bun run playwright test` — Chromium WebTransport client connects to addon server: session establishment with cert hash pinning, datagram round-trip, bidi stream echo. P3.3: reconnect storms, mixed stream/datagram concurrency, close/reset semantics; `INTEROP_EVIDENCE=1` produces `interop-evidence.json` for per-release artifacts.

### Observability invariants (unit tests)
- `queuedBytesGlobal` drains to near-zero after all clients close
- `sessionTasksActive` and `streamTasksActive` drain to zero after all clients close
- `drain.test.ts` — stream+datagram stress burst drain, abandoned iterator drain, repeated open/close stress loop (no hang), server close while clients active
- `E_LIMIT_EXCEEDED` returned when server-created stream caps are exceeded
- `E_QUEUE_FULL` returned on oversized datagram
- `E_BACKPRESSURE_TIMEOUT` returned under saturation with short timeout
- `backpressureWaitCount` and `backpressureTimeoutCount` wired to server session send_datagram: the wait counter increments once for every send that waits, however often it is retried, the timeout counter when the wait gives up (see backpressure.test.ts)
- `streamWriteWaitCount` and `streamWriteTimeoutCount`: a stream write counts one wait however many pieces, gate waits or queue waits it takes, and one timeout only at its own deadline, never for a later write reporting the same error (`write_admit_tests.rs`, `a_write_*` cases); both engines report the same counts for server and client writers, root and `/portable` (`test/cross-engine/engine-parity-stream-write-counters.test.ts`)
- `fairness.test.ts` (P2.3 / P2.3-A) — compliant client recovers after rate limit; E_RATE_LIMITED + rateLimitedCount; per-IP burst enforced. **Non-starvation assertions**: compliant connects within refill window after abusive burst; high-contention (abusive hammer vs compliant retries) — compliant eventually succeeds. Per-prefix independence covered by `cargo test` rate_limit tests.
- P3.1: `acceptance.test.ts` — latency histograms (handshake, datagram enqueue, stream open) populated after activity; `metricsToPrometheus` emits histogram metrics.
- P3.2: `adversarial.test.ts` — connection churn, stream churn, mixed churn, edge payloads (empty/max-size datagram); no panic, metrics drain.

### Pass criteria
- All Rust quality gates pass
- All unit tests pass
- load-addon, overload-addon, load-scale-addon pass
- Short soak passes with its event-specific duration
- Handshake benchmark completes (no latency threshold; see Benchmarks)
- No panics in load-client stderr
- Interop passes (connect, datagram echo, bidi stream echo)
- Observability invariants asserted in automated tests

### CI evidence (CI-EVIDENCE-A)
- **Parity**: `bun scripts/parity-evidence.ts --backend native --backend wasm` runs every parity suite against both backends in the release pipeline and produces `parity-evidence.json` (per-backend, per-suite, per-test results parsed from the JUnit report, with the report's sha256) attached to release. `bun run test:parity` runs the suites locally on native; `WEBTRANSPORT_PARITY_BACKEND=wasm WEBTRANSPORT_REQUIRE_WASM=1 bun run test:parity` runs them on wasm (needs `bun run build:wasm` first; without `WEBTRANSPORT_REQUIRE_WASM=1` a missing wasm package skips instead of failing). The full suite (`bun run test`) runs the parity suites on native only, so `packages/webtransport/test/repo-gates/internal-parity-evidence.test.ts` also runs the release job's wasm leg through the same `runBackend` and verdict whenever the wasm package is built (and fails, rather than skips, under `WEBTRANSPORT_REQUIRE_WASM=1` when it is not).
- **Interop**: `INTEROP_EVIDENCE=1 bun run playwright test` in release pipeline; produces `interop-evidence.json` attached to release.
- **Release gate**: Release job fails if parity-evidence or interop-evidence is missing.
- **Auditability**: Evidence files are linkable from GitHub release Assets per release.
- **Readiness**: `docs/release-status.json` is the canonical release-status manifest for native and wasm candidate surfaces.

## H7 batch datagram delivery evidence

Evidence for native batched datagram delivery (`WEBTRANSPORT_DATAGRAM_BATCH`,
default 64; contract in `docs/SPEC.md` → "Incoming datagram delivery"). Every
artifact below is written under `.release-evidence/h7/` and is untracked; each
one records the candidate SHA, clean/dirty state, and the exact command, and
fails closed on an identity mismatch. Diagnostics
(`WEBTRANSPORT_DATAGRAM_BATCH_DIAGNOSTICS=1`) are a measurement aid: the floor,
bandwidth, scale, and hosted-soak lanes refuse a diagnostics-enabled run.

Every lane below can run from this repository except the two tools the notes
at their lanes call out (`tools/load/compare-h7-bandwidth.ts` and
`tools/load/bench-datagram-napi-growth.ts`, moved out with the other campaign
material). Which lanes have produced evidence for the current candidate is
recorded in `docs/release-status.json`, not here.

### Unit and lifecycle (no artifacts)

```bash
bun run build:native
bun test packages/webtransport/test/native/datagrams/datagram-batch-delivery.test.ts
bun test packages/webtransport/test/native/datagrams/datagram-batch-lifecycle.test.ts
bun test packages/webtransport/test/native/internals/internal-error-propagation.test.ts
bun test packages/webtransport/test/repo-gates/internal-actions-policy.test.ts packages/webtransport/test/repo-gates/internal-actions-policy-release.test.ts packages/webtransport/test/repo-gates/internal-actions-policy-workflows.test.ts
bun test tools/load/soak-addon.test.ts
bun test tools/bench/datagram-delivery-floor.test.ts
bun test tools/load/distributed-scale.test.ts
bun test tools/interop/tests/security-evidence.test.ts
bun run typecheck
```

`datagram-batch-delivery.test.ts` proves real server and client deliveries
across batch boundaries 1/2/64, partial EOF, value identity, default
`ArrayBuffer` backing, the external-buffer seam, and the
`WEBTRANSPORT_PAYLOAD_DELIVERY=buffer-copy` escape hatch in bounded child
processes. `datagram-batch-lifecycle.test.ts` covers the `2048 + max` and
`256 + max` byte-budget twins, mid-batch abandonment discarding exactly
`observedBatchSize - 1` items, and the eight server/client × local/remote-close
cases at batch 0 and 64 with parked reads terminating within 1 second and at
least one datagram still queued at close (the drop-not-drain deviation, proven
on both lanes). The `Vec<PayloadBuffer>` delivery-plan branches are locked by
`cargo test -p native`.

### Parity and Chromium interop

```bash
bun run build:native
bun run build:wasm
bun run build:wasm:dist
WEBTRANSPORT_REQUIRE_WASM=1 WEBTRANSPORT_REQUIRE_WASM_DIST=1 bun test packages/webtransport/test/cross-engine/public-surface-contract.test.ts packages/webtransport/test/parity/parity-datagrams.test.ts
H7_PLAYWRIGHT_REPORT=.release-evidence/h7/playwright-batch4.json
rm -f tools/interop/interop-evidence.json
(cd tools/interop && env -u WEBTRANSPORT_PAYLOAD_DELIVERY -u WEBTRANSPORT_DATAGRAM_BATCH_DIAGNOSTICS WEBTRANSPORT_DATAGRAM_BATCH=4 INTEROP_EVIDENCE=1 bunx playwright test tests/h7-datagram-batch.pw.ts)
cp tools/interop/interop-evidence.json "$H7_PLAYWRIGHT_REPORT"
bun tools/interop/verify-evidence.ts verify-h7-playwright-report "$H7_PLAYWRIGHT_REPORT"
```

The single non-skipped test `H7 batch=4 delivers a unique bounded Chromium
burst` requires at least 95 of 100 unique echoes within 10 seconds with no
duplicate or corrupt IDs. Generic Playwright discovery does not substitute for
it, and the reporter verifier — not the test file — is the authoritative
executed/skipped count. Run this H7 case **before** the generic interop suite,
since both write `tools/interop/interop-evidence.json`. A missing Chromium or
wasm build is `BLOCKED`, not a pass.

### JS-floor microbenchmark (stop/go gate)

```bash
env -u WEBTRANSPORT_DATAGRAM_BATCH_DIAGNOSTICS bun run bench:h7-floor
```

Writes `.release-evidence/h7/datagram-delivery-floor.json`. Measures the
rewritten generator over pre-filled batches at sizes 1/16/64/256 plus a direct
callback loop: 1-second warmup, seven 2-second samples per arm, randomized arm
order. Pass requires minimum measured generator rate ≥50,000 items/s **and**
median rate ≥2.0× the batch=1 generator; sizes 16/256 and the callback ratio are
recorded diagnostics, not alternate ways to pass. The harness refuses
diagnostics-enabled mode, a dirty tree, and an artifact HEAD mismatch. A failing
floor stops the bandwidth and growth lanes.

### Receive-isolated bandwidth A/B

Three interleaved same-SHA control/candidate pairs (control/candidate,
candidate/control, control/candidate) over the fixed ladder, then the
comparator, then one echo ladder reported as a send+receive composite only.

> The comparator (`tools/load/compare-h7-bandwidth.ts`) is not in this
> repository: it belongs to the H7 campaign tooling kept outside it. The
> `bench-bandwidth.ts` ladders below run from a checkout; the comparison step
> and its pass rule are recorded here as the gate's definition.

```bash
env -u WEBTRANSPORT_PAYLOAD_DELIVERY -u WEBTRANSPORT_DATAGRAM_BATCH_DIAGNOSTICS WEBTRANSPORT_DATAGRAM_BATCH=0 BENCH_ECHO=0 BENCH_RATES=27,54,109,141,163,217,272,326 BENCH_STEP_SECONDS=180 BENCH_OUT=.release-evidence/h7/bandwidth-control-1.json bun tools/load/bench-bandwidth.ts
env -u WEBTRANSPORT_PAYLOAD_DELIVERY -u WEBTRANSPORT_DATAGRAM_BATCH_DIAGNOSTICS WEBTRANSPORT_DATAGRAM_BATCH=64 BENCH_ECHO=0 BENCH_RATES=27,54,109,141,163,217,272,326 BENCH_STEP_SECONDS=180 BENCH_OUT=.release-evidence/h7/bandwidth-batch64-1.json bun tools/load/bench-bandwidth.ts
env -u WEBTRANSPORT_PAYLOAD_DELIVERY -u WEBTRANSPORT_DATAGRAM_BATCH_DIAGNOSTICS WEBTRANSPORT_DATAGRAM_BATCH=64 BENCH_ECHO=0 BENCH_RATES=27,54,109,141,163,217,272,326 BENCH_STEP_SECONDS=180 BENCH_OUT=.release-evidence/h7/bandwidth-batch64-2.json bun tools/load/bench-bandwidth.ts
env -u WEBTRANSPORT_PAYLOAD_DELIVERY -u WEBTRANSPORT_DATAGRAM_BATCH_DIAGNOSTICS WEBTRANSPORT_DATAGRAM_BATCH=0 BENCH_ECHO=0 BENCH_RATES=27,54,109,141,163,217,272,326 BENCH_STEP_SECONDS=180 BENCH_OUT=.release-evidence/h7/bandwidth-control-2.json bun tools/load/bench-bandwidth.ts
env -u WEBTRANSPORT_PAYLOAD_DELIVERY -u WEBTRANSPORT_DATAGRAM_BATCH_DIAGNOSTICS WEBTRANSPORT_DATAGRAM_BATCH=0 BENCH_ECHO=0 BENCH_RATES=27,54,109,141,163,217,272,326 BENCH_STEP_SECONDS=180 BENCH_OUT=.release-evidence/h7/bandwidth-control-3.json bun tools/load/bench-bandwidth.ts
env -u WEBTRANSPORT_PAYLOAD_DELIVERY -u WEBTRANSPORT_DATAGRAM_BATCH_DIAGNOSTICS WEBTRANSPORT_DATAGRAM_BATCH=64 BENCH_ECHO=0 BENCH_RATES=27,54,109,141,163,217,272,326 BENCH_STEP_SECONDS=180 BENCH_OUT=.release-evidence/h7/bandwidth-batch64-3.json bun tools/load/bench-bandwidth.ts
bun tools/load/compare-h7-bandwidth.ts --out .release-evidence/h7/bandwidth-comparison.json .release-evidence/h7/bandwidth-control-1.json .release-evidence/h7/bandwidth-batch64-1.json .release-evidence/h7/bandwidth-control-2.json .release-evidence/h7/bandwidth-batch64-2.json .release-evidence/h7/bandwidth-control-3.json .release-evidence/h7/bandwidth-batch64-3.json
env -u WEBTRANSPORT_PAYLOAD_DELIVERY -u WEBTRANSPORT_DATAGRAM_BATCH_DIAGNOSTICS WEBTRANSPORT_DATAGRAM_BATCH=64 BENCH_ECHO=1 BENCH_RATES=27,54,109,141,163,217,272,326 BENCH_STEP_SECONDS=180 BENCH_OUT=.release-evidence/h7/bandwidth-echo-batch64.json bun tools/load/bench-bandwidth.ts
```

A rung is sustainable at delivery ratio ≥0.95 for its complete 180-second step.
`bandwidth-comparison.json` must report `status: "pass"`, which requires the
median candidate maximum sustainable serverRx ≥25,000 datagrams/s **and** ≥2.0×
the median knob=0 control maximum. The comparator refuses duplicate or missing
arms, dirty inputs, SHA/machine/ladder/duration mismatch, wrong knob or echo
mode, non-default payload delivery, diagnostics-enabled runs, incomplete rungs,
and non-finite samples. Kernel or socket drops count against delivery and are
reported as the next bottleneck; the echo ladder cannot rescue a failed receive
gate.

### Mechanistic napi-growth and latency A/B

> `tools/load/bench-datagram-napi-growth.ts` is not in this repository (H7
> campaign tooling, kept outside it). The commands and pass rule below are the
> gate's definition, not something a checkout can run.

```bash
WEBTRANSPORT_PAYLOAD_DELIVERY=buffer-copy WEBTRANSPORT_DATAGRAM_BATCH=0 WEBTRANSPORT_DATAGRAM_BATCH_DIAGNOSTICS=1 H7_GROWTH_OUT=.release-evidence/h7/datagram-napi-growth-control.json bun tools/load/bench-datagram-napi-growth.ts run
WEBTRANSPORT_PAYLOAD_DELIVERY=buffer-copy WEBTRANSPORT_DATAGRAM_BATCH=64 WEBTRANSPORT_DATAGRAM_BATCH_DIAGNOSTICS=1 H7_GROWTH_OUT=.release-evidence/h7/datagram-napi-growth-batch64.json bun tools/load/bench-datagram-napi-growth.ts run
bun tools/load/bench-datagram-napi-growth.ts compare .release-evidence/h7/datagram-napi-growth-control.json .release-evidence/h7/datagram-napi-growth-batch64.json --out .release-evidence/h7/datagram-napi-growth-comparison.json
```

21 sessions, 20 measured minutes after warmup, 5-second samples, no explicit GC
during measurement. `buffer-copy` is used **only here**, to suppress the
ArrayBuffer-triggered full-GC sawtooth so live `Promise`/`Function` slopes are
measurable; it is a diagnostic and never product or release memory evidence.
Pass requires delivery ≥0.95 and ≥1,000,000 delivered datagrams per arm, batch64
mean observed batch size ≥8, batch calls per datagram ≤0.20× control, `Promise`
and `Function` slopes per datagram each ≤0.25× control, and first-datagram p95
no worse than control p95 plus the larger of 10% or 0.25 ms. A non-positive
control slope or a control regression with R² < 0.80 is `BLOCKED`, not a pass.

### Churn falsifier (protected-object leak)

```bash
env -u WEBTRANSPORT_PAYLOAD_DELIVERY WEBTRANSPORT_DATAGRAM_BATCH=64 WEBTRANSPORT_DATAGRAM_BATCH_DIAGNOSTICS=1 bun tools/load/datagram-batch-churn.ts
```

Writes `.release-evidence/h7/datagram-batch-churn.json`, which must report
`status: "pass"`. Churns, abandons, and closes 100 server/client session pairs
at concurrency 10 between two double-full-GC protected-object baselines; three
fresh child trials bounded to 60 seconds each must all pass. Pass requires
artifact HEAD equal to the candidate, a clean tree, the delivered count reached,
all native await gauges zero, a post-minus-baseline total protected count ≤ 0,
and no positive delta for `WtSession`, `ClientSessionHandle`, `Promise`, or
`Function`.

### Default-path scale arms

Both arms drain streams on every session. When switching from an echo
probe to native discard, consume the whole first receive batch, echo its
first datagram once, and record the other items in `probeBatchTail`. They
are part of the received total and cannot be counted again by discard. In `single-reader` one session per
server continuously reads datagrams in JavaScript. The other sessions use
native discard. Each selected reader must receive at least 95% of its scheduled
datagrams (rate × duration). The per-port `readerCounts` records report that
target, JS deliveries and completed native discards separately. The client
skips missed ticks, so the scheduled rate is distinct from the offered rate.
The load client must bound connection establishment and stream completion
by the shared absolute workload cutoff. Cancel stalled work at expiry.
Preserve an explicit peer refusal or close reason. A timeout is never a
capacity refusal and fails the run even with a permissive error budget.
Opening a stream alone is insufficient. Require completion through the
acknowledgement before connection closure or expiry, without renewing
the deadline for a later operation.

For uniform unpadded workloads without latency stamps, the independent clock
applies at 1,000 datagrams/s per session, or any positive rate when streams also run.
The explicit LOAD_SCHEDULE_DIAGNOSTICS timer probe remains timer-only.
Stream acknowledgements cannot pause that clock. Failed registration counts
an error and all omitted slots. Cancellation also charges the unsent tail
exactly once. One dedicated thread per load-client process
handles submissions. At 200/s and above the window starts at the next
assigned phase. Lower mixed rates retain the timer's readiness window and
first slot. Skip complete stale periods and charge each skipped slot once. The clock parks while
idle, yields during sub-millisecond waits and can spin for the final 150
microseconds. On macOS, for waits above 1 ms, park for half the time
remaining before that spin window and recheck the absolute deadline.
For a 2 ms gap this is (2,000 − 150) / 2 = 925 µs. A local timer control
measured a median 2.18 ms for a requested 1.45 ms wait, enough to miss a
500 Hz slot. This scheduling allowance is specific to the load generator.
Budget one CPU core for it. Submissions never precede their
absolute deadlines. After a stall the clock returns to phase gradually with
at least 80% of a period between one submission finishing and the next
starting on that session. At more than 250 periods of lag it skips stale
slots. Otherwise it drops only the excess over the number of spaced
submissions that still fit strictly before cutoff. It never sends a catch-up burst,
extends the window or credits a failed send. Client summaries report
`lateSends` (at least one period late), `maxScheduleLagNs`,
`maxSubmissionNs` (elapsed time across submission and accounting), and `skippedTicks`
including the unsent tail (`expiredTicks`). Compare successful sends and
receives separately to the scheduled count. A pass at 95% does not prove
zero shortfall. On Linux the load client requests up to 4 MiB of receive
buffer for shared QUIC feedback, subject to the kernel limit.
Latency-stamped, padded and tick workloads keep their existing timing path.
A timer wake after cutoff cannot add another datagram or stream. Preserve
the first datagram already due in a one-period run. Internal native load
probes assemble up to 128 bytes across transport chunks within five seconds.
Echo and reset requests wait for FIN. A uni stop request keeps its send half
open, so respond when the complete `probe:uni-stop:` prefix arrives.

Zero rates disable that workload even on the first timer tick. For idle
controls use both zero rates and `--skip-probes` to exclude setup traffic.
The single-reader arm requires 95% of the scheduled workload to be sent per
port and by the selected session. It also checks 95% delivery against actual
successful sends independently for the reader and the remaining sessions.
Each primary client uses a run, client, session and sequence token. Only
the session receiving a matching in-window echo reports a final send count.
Reader sequence numbers start at zero and must be smaller than the scheduled
count (rate × duration). Reject excess final reader sends even when other
sessions sent less than their quotas.
The server rejects duplicate sequences and ends drains five seconds after
the configured duration measured from session acceptance. The artifact
records these windows and achieved rates in `readerWindow` and `readerMetrics`. JS deliveries and native discards together
must reconcile with total receipts. In `drain-all` each session echoes its
first datagram before draining the rest. Both arms check aggregate and per-port
datagram and stream ratios against actual client sends and opens. Main clients
skip preliminary probes and overload clients generate no workload traffic.
The former single-reader workload left streams and other sessions unread.
It remains available as `unread-pressure` for diagnostics only. Its results
cannot qualify or be compared directly with these arms.

```bash
CANDIDATE_SHA="$(tr -d '\n' < .release-evidence/h7/candidate-sha.txt)"
env -u WEBTRANSPORT_PAYLOAD_DELIVERY -u WEBTRANSPORT_DATAGRAM_BATCH_DIAGNOSTICS WEBTRANSPORT_DATAGRAM_BATCH=64 LOAD_SCALE_H7_EVIDENCE=1 LOAD_SCALE_EXPECTED_SHA="$CANDIDATE_SHA" LOAD_SCALE_LABEL=h7-single-reader LOAD_SCALE_WORKLOAD_MODE=single-reader LOAD_SCALE_SESSIONS=200 LOAD_SCALE_DURATION=180 LOAD_SCALE_DATAGRAMS_PER_SEC=1000 LOAD_SCALE_STREAMS_PER_SEC=5 LOAD_SCALE_MIN_DELIVERY_RATIO=0.95 LOAD_SCALE_MIN_SUCCESS_RATE=1 LOAD_SCALE_MAX_RSS_MB=1024 LOAD_SCALE_MAX_RECOVERY_RSS_RATIO=1.25 LOAD_SCALE_ARTIFACT_OUT=.release-evidence/h7/load-scale-single-reader.json bun tools/load/load-scale-addon.ts
env -u WEBTRANSPORT_PAYLOAD_DELIVERY -u WEBTRANSPORT_DATAGRAM_BATCH_DIAGNOSTICS WEBTRANSPORT_DATAGRAM_BATCH=64 LOAD_SCALE_H7_EVIDENCE=1 LOAD_SCALE_EXPECTED_SHA="$CANDIDATE_SHA" LOAD_SCALE_LABEL=h7-drain-all-control LOAD_SCALE_WORKLOAD_MODE=drain-all LOAD_SCALE_SESSIONS=200 LOAD_SCALE_DURATION=180 LOAD_SCALE_DATAGRAMS_PER_SEC=1000 LOAD_SCALE_STREAMS_PER_SEC=5 LOAD_SCALE_MIN_DELIVERY_RATIO=0.95 LOAD_SCALE_MIN_SUCCESS_RATE=1 LOAD_SCALE_MAX_RSS_MB=1024 LOAD_SCALE_MAX_RECOVERY_RSS_RATIO=1.25 LOAD_SCALE_ARTIFACT_OUT=.release-evidence/h7/load-scale-drain-all.json bun tools/load/load-scale-addon.ts
```

Both artifacts must record the exact candidate SHA, `source.dirty: false`,
resolved batch 64, default payload delivery, diagnostics requested `null` /
resolved `false`, `promotable: true`, no failures or review-required entries,
delivery ≥0.95, 100% session success, raw peak RSS ≤1024 MB, charged recovery
ratio ≤1.25, and final live gauges at zero/baseline. An acknowledged
review-required result is forbidden for `.release-evidence/`.

### Hosted 2-hour soak closure

Dispatched from an immutable lightweight tag `h7-batch-delivery-<CANDIDATE_SHA>`
that resolves to the frozen candidate on the remote, never from a mutable
branch:

```bash
gh workflow run soak-long.yml --ref "$CANDIDATE_TAG" -f duration_hours=2 -f runner_type=self-hosted -f runner_mode=dedicated -f candidate_commit="$CANDIDATE_SHA" -f candidate_ref="$CANDIDATE_REF" -f segment_index=1 -f segment_count=1 -f campaign_seed="$CAMPAIGN_SEED" -f continuity_token="$CONTINUITY_TOKEN" -f committed_abort_mb=2200 -f heap_debug=0 -f datagram_batch=64 -f rss_ceiling_mb=1750
gh run watch "$RUN_ID" --exit-status
gh run download "$RUN_ID" --name "soak-aggregate-2h-$CANDIDATE_SHA" --dir "$HOSTED_DIR/aggregate"
gh run download "$RUN_ID" --name "soak-segment-2h-$CANDIDATE_SHA-seg01of01" --dir "$HOSTED_DIR/segment"
bun tools/load/soak-addon.ts verify-h7-hosted "$AGGREGATE_JSON" "$SEGMENT_JSON" --sha "$CANDIDATE_SHA" --batch 64 --rss-ceil-mb 1750 --duration-seconds 7200 --seed "$CAMPAIGN_SEED" --continuity-token "$CONTINUITY_TOKEN" --workflow-ref "$CANDIDATE_REF"
```

Artifacts land under `.release-evidence/h7/hosted-<run-id>/`. The run is
discovered by candidate SHA plus the `soak-long-<campaign_seed>` display title,
so a stale run for the same commit cannot be accepted, and it is downloaded by
immutable run ID. `verify-h7-hosted` is fail-closed and must print
`soak-addon: H7 hosted PASS`: it re-runs `aggregateSegments([segment])` against
the downloaded aggregate and requires hash-valid documents, exact SHA and clean
source, `workflowSource` SHA/ref equal to the candidate and the immutable tag,
exact seed and continuity-token digest, `runnerType: "self-hosted"`,
`runnerMode: "dedicated"`, `runnerProfile: "h7-fixed-large"`, rates of exactly
500 sessions / 500 datagrams per second / 5 streams per second in both
documents, one segment numbered 1/1, exact duration, requested/resolved batch
`"64"`/64, default ArrayBuffer payload delivery, diagnostics disabled,
`datagram-echo` present, sent > 0 with received/sent ≥0.95, charged-memory peak
≤1750 MB, the existing charged trend/recovery and final-baseline guards, and
`heapDebug: false`. The workload is fixed: an H7-tagged run fails rather than
downscales unless the runner has at least 5 CPUs and 8 GiB. This 2-hour lane is
H7 closure evidence and **does not replace the 24h/72h release soak**; if the
hosted environment cannot run, the result is `BLOCKED` — local tests, memory
diagnostics, and a shorter soak do not substitute for it.

### Soak error and memory limits

Live finalization and replay require the load client's exact effective-settings header for the main run and each scheduled load phase. Match endpoint, duration, session and traffic rates, mode, probe settings and error budgets. Check actual elapsed phase time separately. A changed header format requires a coordinated verifier update. Older or altered transcripts that fail these checks cannot qualify a release. Matching settings alone do not prove achieved traffic.

During aggregation, apply the stricter of the recorded and replay gap limits, capped at 300,000 ms. Reject overlaps beyond 5,000 ms or a stricter configured allowance. Invalid numeric overrides fail closed. Cross-segment threshold equality remains required.

Require the child to exit successfully, emit its PASS result, satisfy the count budgets and exercise every required operation class. Session errors may reach 10% and datagram errors 5%. The stream error limit is 5% except during deliberate overload. Only that phase permits up to 60%. This allowance covers intentional shedding when the offer exceeds the per-peer rate. The 150-session CI configuration offers 90 × 10 = 900 streams/s against 1,000/s with burst 2,000. It targets 90,000 datagrams/s against 10,000/s with burst 20,000. The aggregate datagram error fraction includes setup probes. Report probe failures separately because the high workload volume can mask a poor setup success rate. All limits are inclusive. Apply the same rules during evidence replay. The original budgets date to `87ee9783` and the deliberate shedding contract to `c5b1b66b`. An opened stream can still fail during writing or FIN. Alongside the historical ratios, require disjoint terminal counts for attempted, successful and failed operations. A stream that opens but fails during FIN counts once as a failure. A submitted echo probe that never returns counts once as a failed datagram operation. Bind these counters to the raw child transcript and reject missing, repeated or contradictory totals. Earlier transcripts lacking terminal counts support diagnosis only. A passing ratio alone cannot establish that the generator offered its scheduled load.

Soak runs and replay both limit the charged peak to the larger of 1,024 MiB and 3.5 MiB times configured sessions. Allow stricter settings. The relative drift allowance cannot exceed 30% and the absolute charged-memory allowance cannot exceed 32 MiB. Both must be exceeded for the charged drift check to fail. The separate distributed 10k workload retains its fixed 1,024 MiB raw peak gate.

### Soak observation windows

Keep the sampler running through the main load, all five scheduled phases, recovery and shutdown. A short main load can end several minutes before certificate rotation. Each phase needs an observation within its actual interval and a distinct recovery observation before the next phase. Missing windows fail. The periodic live series alone supplies the middle-third and final-fifth drift comparison. Boundary and shutdown samples count toward the peak ceiling and cannot replace periodic observations for hosted density or span. A partial timeline supports diagnosis only.

## Known load-sensitive flakes

These cases have failed intermittently under load. Preserve the failing
trace and compare with isolated runs before assigning a cause.

- **`runtime-portability` › `withDeadline` timeout/clear** — the spy previously
  counted unrelated timers. It now restores setTimeout synchronously and
  records clears only for timers created inside the probe.
- **`tools/load` › descendant-held pipes / timeout+drain metadata** — passes
  30/30 in isolation; full-suite-only.
- **`hardening-regressions` › "Closed events survive a churn burst (>512
  sessions)"** — opens >512 sessions and asserts closed-event delivery within a
  handshake-timeout window; misses the window under CPU contention. No GOAWAY or
  capsule path is involved. Observed intermittently 2026-07-30.

## Focused mutation suite

Install the mutation checker dependency with `python -m pip install -r scripts/mutations/requirements.txt` on every supported host.

Run `bun run test:mutations` from a clean checkout after installing repository
dependencies. The portable tests require Linux or macOS, Python 3.12+, Bun, OpenSSL and the
repository Rust toolchain. Pass space-separated IDs for a subset, for example
`bun run test:mutations 150 295 794`. The command runs classification controls,
archives HEAD into temporary storage, verifies source matches, and builds
instrumented Rust unit binaries and a native addon there. It never replaces
the installed addon. Allow up to 20 minutes per build and 45 seconds per
test process. Each run prints a new evidence directory under
`.release-evidence/`. Use `--output PATH` to choose a new directory.

The harness, Rust fixture and WASM fixture shards use exact substitutions in a temporary archive.
Their ledger records source hashes and exit codes for all three phases and the required
diagnostic. These probes include deliberately corrupted fixtures as well as product changes.
Rust harness tests allow 180 seconds including compilation. They read the
test result from stdout and keep stderr in a separate log, so product output
cannot split a result line. A diagnostic must follow a panic in either stream,
or libtest's note that a `should_panic` test returned. The fixture shard
requires the repository WASM build prerequisites. Timeouts fail the run.

The manifest in `scripts/mutations/targets.py` selects 2778 probes from the
release audit. The JSON Lines ledger records the commit, ID, test, source
file, three phase results and disposition. The adjacent logs and activation
traces include subprocess results. Rust test identity and outcome come from
stdout. Separate `.stderr.log` files retain assertion and worker diagnostics.
Runner controls interleave writes and reject a result supplied only on stderr. Each phase runs a selected test or filtered case set in a
fresh process. The original and restored phases use unchanged behavior or source.
The inverted phase flips a condition or selects a changed source snapshot. A kill
requires the intended assertion diagnostic, a recorded activation and both
passing controls. A crash, timeout, missing test, missing trace or different
failure fails the suite.

| IDs | Required observation |
| --- | --- |
| 1801–1810 | Reject missing suite registrations, false client success, excess admissions, missing traffic, incomplete joins, unbounded waits, premature browser success, impossible sums, setup credit and missing CI commands respectively. |
| 1811–1813 | Enforce the example overflow error type, exact one-byte equality and immediate cessation of reads. |
| 1814–1819, 1835–1839, 1850 | Check reclamation, latency rank, final child and server deadlines, individual stream opens, setup exclusion, independent delivery and offer floors and FIN. |
| 1820–1832, 1851–1858 | Verify deadline accounting, timer phases, G6 wire clocks, admission and outcome attribution, including zero dwell. |
| 1840–1845 | Observe real WASM abuse protections, peer isolation and diagnostic redaction. |
| 1878–1884 | Check error event types, missing pacer methods, the expiry boundary, immediate batch credit, parked zero-byte sends and agreement between H7 and main-load counters. |
| 1901–1905 | Require real positive WASM stream handles, independent receive pressure and stable resource accounting on repeated close. |
| 1906–1910 | Check exact SNI rejection attribution, fallback and wildcard label boundaries. |
| 1911–1916 | Distinguish shared admission contention from stream-local caps and verify deadline renewal at sub-step limits. |
| 1917–1924 | Detect miscounted admissions, incorrect session and echo outcomes and loss of WASM loader diagnostics. |
| 1925–1932 | Require attributable handshake and idle failures, timely readmission and direct write error codes. |
| 1933–1940 | Isolate histogram structure from sum feasibility and require termination when child exit events are absent. |
| 1972–1976 | Require exact echo bytes and retain reader ownership across the first lost packet. |
| 1977–1984 | Observe native TLS completion, resolver counters, removals and rejection reasons. |
| 1985–1991 | Reject incorrect historical capacity comparisons and unsuccessful dependency verification. |
| 1992–1998 | Reject duplicate, malformed and contradictory client observations in overload and canary runs. |
| 1999–2002 | Check absent stream halves, rejected FIN and write operations, and independent continued receipt. |
| 2101–2108 | Require FIN fulfillment, exactly one local stream slot, progress before backpressure, accurate idle peer fields, typed validation and rejection of failed TLS operations. |
| 2151–2159 | Check establishment before closure, both QPACK instruction byte limits and CONNECT polling with a live peer. |
| 2251–2258 | Enforce zero credit in both directions before parking while preserving positive one-byte budgets and exact refusal codes. |
| 2111–2118 | Require typed stream refusals, a genuinely parked waiter, unread datagram progress, orderly close and release of pending stream ownership. |
| 2051–2067 | Reject partial command matrices, stale or mismatched identities and browser artifacts, invalid counters, noncanonical packages and incomplete consumer execution. |
| 2201–2218 | Reject incomplete child transcripts, crashes, false overload refusals and invalid peer close codes. |
| 2121–2127 | Check typed session teardown and the absence of reset or stop signals after observable payload delivery. |
| 2071–2080 | Bind the native command pair and selected package digest to the actual release repository, tag, workflow run and attempt. |
| 2131–2134 | Verify distinct live stream owners and distinguish peer loss from a graceful session or server close. |
| 2301–2316 | Distinguish send acknowledgements from receive completion, compare exact bytes and error identity and require sustained relay progress and token release. |
| 2141–2143 | Require the exit hook, pending drain and native datagram error type at their actual lifecycle boundaries. |
| 2261–2269 | Detect reordered receive bytes, incorrect whole-chunk thresholds and absent or repeated backpressure warnings on blocked writes. |
| 2081–2086 | Compare registered browser cases against independent Playwright discovery in each release interop job. |
| 2091 | Read past the first 64 KiB before accepting the selected release tarball digest. |
| 2401–2408 | Require the last event slot, saturated conversions, signed success before casts, real TLS tickets and an independent QUIC payload bound. |
| 2092–2094 | Observe the selected Node version in a real recorder child and reject a zero-exit package consumer with stale runtime or missing smoke output. |
| 2095–2096 | Check attainable directional burst loss bounds before grading a combined packet count. |
| 2219–2226 | Preserve raw process failures and independent server traffic while marking unverified client statistics unknown. |
| 2227–2231 | Reject missing and incomplete client evidence in residency decisions. |
| 2087–2090 | Enforce selected runtimes in all four package smoke consumers. |
| 2271–2279 | Require exactly one successful named Rust child test and bounded teardown. |
| 2097–2100 | Reject fault reports with contradictory errors or impossible completion times. |
| 2232–2243 | Check installed browser identity, payload boundaries, exact workload sizes and clean stream completion. |
| 2068–2068 | Reject contradictory candidate records before skipping the daily evidence check. |
| 2317–2329 | Preserve session ownership, bytes, drops and exact errors across WASM wrappers. |
| 2391–2392 | Observe the withheld server reply independently on both stalled handshake paths. |
| 2331–2366 | Check actual stream ownership, payload, completion, teardown, and TLS rejection paths. |
| 2280–2280 | Reject duplicate child selection even when the result and test name remain unique. |
| 2290–2299 | Cross-check residency sources, ports, per-phase work, overload and memory arithmetic. |
| 2046–2049 | Include unfixed high and critical findings in the four required scanner checks. |
| 2050–2050 | Allow manual documentation deployment from main only. |
| 2069–2070 | Require the CodeQL transfer producer to emit the expected revision and CLI version. |
| 2270–2270 | Force an actual partial write and require the remapped peer STOP code at the waiting writer. |
| 2371–2389 | Use actual certificate expiry for rotation margins and validate replacement certificate identity and retry timing. |
| 2281–2281 | Distinguish live two-tier accounting transitions from settled leaks and prove the writes were enqueued. |
| 2039–2045 | Validate rollback targets, exact checksum coverage, registry and HTTP outcomes and the intended release channel. |
| 2441–2445 | Repeat each duplex read and blocked write mutation with the WASM peer selected independently. |
| 2431–2433 | Compare unmodified byte sequences for server echoes and require omission of absent socket bindings. |
| 2035–2038 | Reject ambiguous archives and failed registry lookups during rollback drills. |
| 2411–2430 | Enforce bounded complete bulk discard and warmup evidence without counting late traffic. |
| 2282–2283 | Verify queued writer order, exact STOP and timeout outcomes and completion of sibling writes. |
| 2551–2588 | Verify null argument shape, socket lifetime, payload, pressure, worker teardown and bounded joins. |
| 2601–2618 | Require WASM server rejections and exact SNI limits with atomic rotation. |
| 2621–2626 | Reject malformed rollup lines and missing or surplus mixed workload latency observations. |
| 2451–2485 | Verify CONNECT fields, QPACK wire boundaries, endpoint state and governor accounting. |
| 2631–2632 | Separate the raw session-ended signal from numerically identical application resets on both native receive paths. |
| 2633–2633 | Cancel in-progress queued drains at the original deadline and preserve earlier completions. |
| 2028–2034 | Check unique segment handoff, advertised duration, predecessor and both state commitments. |
| 2641–2643 | Accept only attainable binary64 latency sums, including totals above the safe integer range. |
| 2651–2675 | Test three thousand ordered sends, GOAWAY, stream fairness and reset prefix integrity. |
| 2512–2520 | Require ownership, real retained bytes and restored ticket correctness on WASM reconnect. |
| 2751–2758 | Require exact cycle payload and FIN, both observers and bounded successful settlement. |
| 2160–2171 | Bind aggregate soak proofs to their source, duration, digest, indexed segment chain and delivery policy. |
| 2761–2762 | Prevent truncated periods from creating an unassigned final datagram on the direct clock. |
| 2781–2792 | Validate declared duration, successful producer and exact wall-clock bounds for each segment. |
| 2172–2179 | Bind compiler details to the published digest and distinguish expected sidecars from dirty source. |
| 2701–2707 | Age stale BBR peaks and distinguish application-limited samples from missing intervals. |
| 2634–2636 | Preserve the first failure and cumulative errors across both discard paths without consuming an expired queue. |
| 2801–2810 | Require exact stream markers, post-reset FIN and charged queued work before closing. |
| 2521–2533 | Verify WASM endpoint option omission, QPACK negotiation and complete diagnostics. |
| 2708–2723 | Distinguish CID sequence and token payloads, congestion factors, ACK bounds and Bloom membership across rotation. |
| 2637–2639 | Measure exact lock and polling deadlines and direct closure priority under paused time. |
| 2811–2813 | Observe cross-session stream slot release, admission rollback and registration races. |
| 2180–2199 | Reconstruct phase outcomes, observed operations and trend from underlying segment samples before accepting a chain. |
| 2821–2843 | Check unaccepted stream slots, refused writes and abandoned send halves across endpoints. |
| 2200–2200 | Reject segment duration drift before projecting the full soak duration. |
| 2851–2870 | Bind installed-browser health to the launched server and verify bounded teardown, profile removal and Windows IPC. |
| 2871–2873 | Verify a single discard deadline across queue acquisition and receive, and exact byte charge release. |
| 2534–2542 | Verify WASM trust routing, SHA-256 pool identity and TLS echo token release. |
| 2724–2742 | Check assembled byte contents, offsets, overlap and actual ordered and unordered delivery. |
| 2881–2890 | Check exact admission, denial, delivery, callback and terminal behavior under hardening workloads. |
| 2743–2749 | Check actual datagram eviction and encoded QUIC close packet fields including mandatory padding. |
| 2874–2877 | Count one local refusal per waiting server open, preserving peer credit distinction and admission on every retry. |
| 2878–2879 | Observe both retry flags crossing the native boundary under contention. |
| 2911–2930 | Reject incomplete or malformed sink comparisons and invalid benchmark inputs. |
| 2931–2933 | Require positive proof of process disappearance and bound cleanup by monotonic time. |
| 3101–3129 | Fail incomplete benchmark traffic, unconfirmed shutdown and missing lifecycle evidence. |
| 3130–3131 | Wake blocked stream accepts on lifecycle closure even while waiting for a locked queue. |
| 3132–3151 | Verify each parked datagram payload and exactly one wait per blocked send under contention. |
| 3152–3161 | Exercise explicit receive-only and echo modes and reject unexpected reverse traffic. |
| 3162–3166 | Reject malformed bandwidth parameters and retain repeated steps exactly. |
| 3167–3171 | Check asymmetric stream caps, exact deadline and blocking errors with separate receive budgets. |
| 3001–3016 | Prevent repeated probes at confirmed MTU sizes for zero or small steps and retain normal search and cooldown. |
| 2901–2908 | Verify distinct WASM peers, exact datagrams, charges, refusal codes and ticket-store hooks. |
| 3172–3175 | Exclude input at or past the discard deadline and keep zero-timeout polling bounded. |
| 3176–3185 | Distinguish inbound from outbound traffic, live negotiation and clock semantics in WASM snapshots. |
| 3186–3195 | Verify TLS rotation rollback, wildcard depth, fallback policy, ticket isolation and raw diagnostic privacy. |
| 3196–3198 | Verify blocked reads and discards receive a real wake and balance ingress charges. |
| 3199–3201 | Require absent or null executable metadata for both signed IWA browsers and both schema versions. |
| 3301–3309 | Require the literal zero opt-out for read groups and isolate batch diagnostics and feeder limits. |
| 3310–3312 | Reject stale stream handles and wake capacity waiters when a writer observes session loss. |
| 3320–3327 | Check complete WASM echoes, cancellation credits and queue limits on both sides of the byte boundary. |
| 3330–3336 | Check actual N-API forwarding of batch sizes, elapsed time, discard deadlines and stream retry state. |
| 3340–3353 | Reject unbalanced, duplicate or contradictory Bun JUnit evidence and count actual cases. |
| 3360–3364 | Verify exact prebuild digests, reject missing, duplicate or lookalike filenames and detect runtime scheduler drift. |
| 3370–3374 | Verify batch preparation, submission order and independent numeric mirror codes and target limits. |
| 3380–3393 | Check all ten typed candidate identity fields with jq, release evidence collection and mandatory supply-chain uploads. |
| 3400–3402 | Exercise paced mirror admission with explicit configuration, exact delivery accounting and bidi completion through FIN. |
| 3403–3405 | Reconcile fractional service, backlog and completed waits, paced prefix and every deferred report. |
| 3410–3410 | Compare immutable echo bytes independently of object identity and inject failure on the second attempt. |
| 3420–3429 | Count WASM reservation releases, terminal signals, stream reset fields and the first rejected sink frame length. |
| 3430–3433 | Reject resealed memory policies above the soak limits, including a nonpositive peak allowance. |
| 3440–3444 | Check interrupted paced sends with pending owners, both resource charges, cleanup admission and restart. |
| 3450–3453 | Accept Bun Actions suite metadata while rejecting misplaced properties and conflicting case totals. |
| 3460–3468 | Distinguish reserved HTTP/2 types, complete extension boundaries, truncation and initial control SETTINGS. |
| 3480–3506 | Reconcile every soak operation with disjoint terminal counts, raw child output and phase-specific budgets. |
| 3510–3523 | Compile the public declarations to reject optional API leaks, window omissions and exposed send-group constructors. |
| 3530–3540 | Isolate record header validation, resource refusal, reservation ownership and recovery after sibling cleanup. |
| 3550–3553 | Require full and partial byte-source accounting including empty chunks, and fill received interval boundaries at the packet-history window edge. |
| 3560–3566 | Check Direct Sockets peer snapshots, all 256 queued payloads, recovery drop accounting and exact release failure and ownership. |
| 3570–3574 | Exercise full-handshake fallback and ordinary confirmation, actual resumed early requests, refusal and captured request classification using observed ticket readiness. |
| 3580–3585 | Verify port omission, independent incoming bytes and exact UDP submits, bidi receive progress after send failure, UTF-8 limits and sink idle exclusion. |
| 3590–3599 | Distinguish endpoint-local connection handles at eight sites and require prompt peer-observed application close under verified congestion. |
| 3600–3604 | Require a unique named passing subprocess with bounded cleanup for datagram driver, allocator relief, sink slots, UDP batch and glibc mapping tests. |
| 3610–3616 | Distinguish rejected dial promises, omitted diagnostics, precise callback routing and host tokens, and preserve the original UDP close cause. |
| 3620–3622 | Compare each active connection ID including interior entries before and after bounded rotations and verify the stopped stream identity. |
| 3630–3634 | Cover fragmented secondary CONNECT rejection and primary teardown with buffered DATA and stale reads, including exact close classifications. |
| 3640–3646 | Require valid published record extents, bounded sink writer ownership through cancellation and failure, and exact consecutive loss offsets. |
| 3650–3652 | Require stats rejection, deferred draining notification and native shared-buffer retention until the producer reports exit. |
| 3660–3663 | Fail active WASM reservation release consistently before FIN and attempt all pending and late cleanup without replacing a selected terminal. |
| 3670–3677 | Check client slot and byte refusals, accepted counts, raced close refunds, cooperative progress and path size saturation. |
| 3681–3688 | Decode peer ACK and DATAGRAM contents, verify payload reassembly and exact sender capacity and wake transitions. |
| 3690–3697 | Verify wrapped payloads, exact contiguous space and unread ring data across successful and refused writes. |
| 3700–3705 | Bind raw, framed and dropped wire offsets before terminal callbacks and exclude stalled writes. |
| 3706–3707 | Catch duplicate advancement on a successful retry and inclusion of queued bytes at termination. |
| 3710–3712 | Check accepted resumption, accepted relay capture and repeated rejection through bounded handshake confirmation. |
| 3720–3724 | Check Linux ancillary bounds, missing segmentation or source fields, IPv6 address and GSO payload values. |
| 3740–3758 | Isolate datagram handoff and session mailbox branches, decode exact GOAWAY bytes through FIN and require bounded drain exchanges. IDs 3756–3758 corrupt fixtures. |
| 3760–3763 | Require close to join the active drain, wake blocked producers and publish exit only after cleanup. |
| 3780–3785 | Reject malformed GOAWAY payloads and invalid server or increasing IDs before publishing drain state. |
| 90801–90816 | Bind each live and replayed soak workload to its effective invocation, phase schedule and elapsed time. |
| 90821–90830 | Reject invalid continuity limits and gaps above the recorded or stricter replay maximum. |
| 3790–3793 | Require the correct incident-specific local runbook for every shipped alert and reject duplicate targets. |
| 3800–3804 | Measure mixed datagram delivery globally and per port without granting credit for setup traffic. |
| 3810–3812 | Verify exporter labels in executable JSDoc and operations examples including nested snapshot calls. |
| 3820–3823 | Check both output channels for rejected asset or fragment contents, including encoded credentials. |
| 3830–3834 | Separate partial and stranded upload outcomes and require exact manual cleanup lists and safe parity scan evidence. |
| 3840–3845 | Preserve full wire lengths, spin, early data, coalesced packets and Initial tokens through compact receive events. |
| 3930–3942 | Verify evidence producer identity and digest handling with isolated CI fixtures. |
| 3890–3904 | Verify certificate setup values, child exit and output confidentiality. |
| 3870–3889 | Isolate parity argument rejection and verify individual proof invariants. |
| 3950–3969 | Track deferred iterator waits and indexed methods without misclassifying shadowed names. |
| 3970–3989 | Validate package and release proof failures independently of provenance checks. |
| 3990–4009 | Resolve extensionless module edges and recognize renamed Rust boundary imports. |
| 3910–3928 | Validate the full hosted soak workload tuple without accepting numeric prefixes. |
| 4010–4010 | Reject swapped hosted duration and segment count pairs. |
| 4020–4023 | Check actual discard handoff timing and preserve independent workload evidence snapshots. |
| 4030–4033 | Preserve the final ramped stream slot without extending the workload deadline. |
| 4040–4046 | Check borrowed byte identity, precise I/O errors and atomic datagram refusal. |
| 4050–4055 | Exercise exhausted pacer clocks and enforce close and sink boundaries. |
| 4060–4063 | Size explicit token estimates per expiry filter while preserving replay defaults. |
| 4070–4071 | Distinguish repeated and missing CONNECT polls with equal read totals. |
| 4080–4083 | Check stream open counters against peer delivery in both directions. |
| 4100–4139 | Check Quinn early data limits, key phases and exact peer events against independent controls. |
| 4140–4158 | Measure negotiated QPACK instructions, refusal completion, ACK bounds and token eviction. |
| 4180–4197 | Bound packet reconstruction and verify wakeups, replay counters and WASM cleanup. |
| 4090–4099 | Settle idle send writers at session end while preserving backpressure and earlier errors. |
| 4220–4231 | Verify rollback scope, release digests and independent WASM session accounting. |
| 4320–4346 | Reject conflicting Safari identity and verify browser completion and escalation. |
| 4260–4319 | Distinguish Quinn credit, timer, reservation and frame transitions with peer-visible controls. |
| 4400–4412 | Verify histogram publication and attribute every datagram to its native submission. |
| 4560–4602 | Bind Playwright discovery to actual executions and check independent case inventories. |
| 4360–4364 | Exercise real conversion failure and distinguish deadline rejection and accepted datagram bytes. |
| 4365–4366 | Preserve session errors on direct close without bypassing writable lock checks. |
| 4460–4509 | Require peer processing before checking the closing ACK and verify wake identities. |
| 4620–4676 | Verify PEM rejection before bind and distinguish overload and monitoring evidence. |
| 4800–4817 | Check accumulated datagram bytes and wait for each installed browser stream to finish. |
| 4850–4869 | Bound stalled soak pipe cancellation and require subprocess readiness and exit. |
| 4700–4731 | Reject deficient overload snapshots and verify campaign behavior and WASM workload deltas. |
| 4760–4777 | Verify send ticket ownership and isolate writer collection controls. |
| 4900–4905 | Count drains at submission to avoid a twenty-thousand-reaction burst before evidence. |
| 4906–4909 | Check every drain subscription and freeze late admission evidence. |
| 4910–4910 | Require the full browser bulk request even when delivery is complete. |
| 4911–4915 | Separate warmup allocator relief from campaign close reports. |
| 4916–4918 | Bound credit fixture writes and distinguish backpressure from terminal errors. |
| 4930–4942 | Test admission ownership at grant and observe invalid PEM before binding. |
| 4990–5004 | Verify diagnostic sources and reconnect ordering and retain writer source through cleanup. |
| 4960–4989 | Reject extra reader tokens and verify delayed drain failures in each workload mode. |
| 5020–5029 | Require each soak recovery gauge independently and isolate heap diagnostics. |
| 5030–5035 | Check every adaptive ACK request and verify segmented datagram payloads at the peer. |
| 5036–5036 | Isolate ECN marking on explicit client and server pings from MTU discovery. |
| 5040–5042 | Prove each workload branch independently holds the drain barrier. |
| 5050–5062 | Verify hosted soak shell failures, campaign bindings and capacity boundaries. |
| 5070–5071 | Release settled child pipe readers by cancelling their drain timers. |
| 5100–5102 | Exercise no-GSO probe expiry and reject delayed ACK timer restarts. |
| 5150–5155 | Detect late discard credits and verify native nanosecond exports. |
| 5080–5097 | Reject partial descriptor reports and malformed Bun versions in soak evidence. |
| 5160–5161 | Reject conflicting metric labels in documentation examples. |
| 5170–5171 | Distinguish rejected sessions and raw evidence leaks from parsed results. |
| 5180–5189 | Verify sequential close and reconnect parser behavior. |
| 5190–5193 | Verify exact integer histogram sums before floating point conversion. |
| 5200–5203 | Detect incorrect unidirectional stream refusals in both facade modes. |
| 5220–5233 | Reject invalid memory readings and mixed charges, preserve signed recovery and certificate cleanup. |
| 5240–5259 | Require the documented warmup cohorts and exact median boundary, valid identity counts and ramp diagnostics. |
| 5260–5279 | Check matched warmup campaigns against actual comparator readings and reject mismatched or incomplete observations. |
| 5280–5282 | Verify recovered soak medians and the complete failure list. |
| 5290–5299 | Validate warmup workload, endpoint identity and exact scheduled traffic. |
| 5350–5352 | Reject mixed memory metrics before sorting and choose the true median. |
| 5360–5363 | Require congestion-window recovery, acknowledged post-recovery writes and exact payloads in the Quinn tail-loss fixture. |
| 5370–5377 | Exercise executable soak workflow validation, environment forwarding and newest exact-name artifact selection. |
| 5400–5416 | Replay warmup workload, per-port delivery and latency histograms before accepting comparison evidence. |
| 5450–5458 | Require the live Darwin descriptor test and exact recorded command in CI release proofs. |
| 5450–5458 | Require the named live Darwin descriptor test, bounded complete output, blocking CI invocation and recorded release proof. |
| 5523–5544 | Check Windows tree invocation, native histogram numeric feasibility, Bun floor, compiler identity ownership and projection, workflow order and input bindings, and resolved knob evidence. |
| 5508–5522 | Check inclusive warmup latency limits, supported modes, inactive latency, and independently selected workload scenarios. |
| 5500–5500 | Verify selected server close before delivery and tolerate immediate ACK transmission. |
| 5501–5507 | ACK cadence helper preserves customized transport and requests relaxed fields |
| 5564 | Verify a retained client logger cannot deliver after its channel owner drops while the batcher is still alive. |
| 5557–5563 | Verify executable WASM setup conditions and commands, native identity consistency, and distinct valid and missing package exports. |
| 5545–5556 | Verify per-owner registration identity, exact operation counts and drops, absent lookups and busy-owner retention and removal. |
| 5565–5596 | Endpoint pool key normalization, admission, error classification, accounting and identity-preserving cleanup. |
| 5597–5607 | Timer diagnostic hook omission and duplication, terminal reason, elapsed time and cleanup witness. |
| 5608–5611 | Preserve the primary command outcome through capture and removal failures, bound stalled capture cleanup with its own deadline, keep lifecycle observers diagnostic-only, and reject substituted Linux npm CLI manifest layouts. |
| 5612–5616 | Join diagnostics wiring controls detected one at a time across a real blocked write await and abort: reap capture vectors and suffix emission, WRITE phase marking, cutoff subtraction, per-task waitedNs rendering and unknown attribution. |
| 5952–5957 | Load-client session close: a bare one-shot close, over-credited peer or local closes, a missed earlier close, and teardown that skips outcome accounting. |
| 5617–5621 | Bound stream sink ring indices read from shared words, refuse coalesced chunks that leave engine memory unwritten, and steer only through a reuseport socket array whose key and value fit (5620 and 5621 run on Linux only). |
| 5622–5625 | A panicking connection ends alone at every accept stage, closes its peer and reports the end to JavaScript; panic containment and teardown survive a broken stderr. |
| 5626–5630 | Client and server datagrams over the path maximum are refused at the call without parking, and later sends still go out. |
| 5631–5639 | Panicking write and read bridges fail every writer or waiter with `E_INTERNAL`, reset or stop the peer and return the stream slot; a stop ends a direct read waiting for budget; a panicking client session ends once and completely. |
| 5640–5649 | Rolled-back global charges wake the refused send, a full tier refuses without waking other sessions, a stream release wakes a parked datagram send, dropped and panicking connects release their references, and a parked receive loop counts one skip. |
| 5650–5657 | Poisoned server, TLS resolver and pool locks still close, serve and connect; a failed 0-RTT import keeps the vault; a ticket marks only the connect that took it; the first trust store read leaves the client worker running. |
| 5658–5662 | Oversized UDP messages and segments are skipped while the rest of the batch is sent, and dropping an idle socket does not wait out the flusher poll. |
| 5663, 5665–5668 | Locally closed connections classify as session closed, discard errors separate terminal from expected outcomes, and a close race does not mark the drain failed. |
| 5669–5671 | WASM rate-limit refusals keep their text, ingress datagrams over the rate are dropped without closing the connection, and handshake limiting answers the CONNECT with 429. |
| 5672–5676 | Session promise routes follow counted helpers, loopback covers confirmed handshake, datagram and stream paths, a closed server refuses rotation, and the write path materializes deferred budget. |
| 5677–5678 | WASM SNI upserts and removals edit the map in place, and a connection closes after the grace period once its last session ends. |
| 5679–5688 | Ring push counts drop-newest gaps and carries reset codes; a ticket marks only its connect; connect dispatch retains only its endpoint owner; platform roots load once; pacer job ids, handshake error chains, read-group key counts and parsed client limits are exact. |
| 5689–5693 | WASM reads allocate nothing without readable bytes, connect storms reset without unbounded buffers, incomplete session ids never route, and frame buffers compact and take only unread bytes. |
| 5694–5699 | Reference binaries: poisoned admission and load-lane locks keep counting, the G6 emitter stops on its flag, and the MMO client reports panicked sessions and validates arms and phase barriers when parsing. |
| 5700–5704 | Client datagram sends are charged before the copy up to the budget, return their charge on drop, timeout or failure, and a batch charges only the prefix one call carries. |
| 5705–5709 | The UDP runtime wrapper sees its socket closed, and server drain waits for the socket at most its limit, never past the phase deadline, and not at all after an abort. |
| 5710–5721 | Every error code is listed once and classified exhaustively, client connect and stream-open refusals keep their code and wire text, client timeouts keep their defaults and an explicit zero, pooled connects key on the parsed congestion controller, and the datagram retain knob is read before the session moves. |
| 5722–5726 | The platform preload leaves the parsed root store ready, a shared TLS identity is built outside its lock, the client datagram sender refuses late sends and releases every byte, SNI upserts check the name first, and an invalid vault server name is `E_INVALID_ARGUMENT`. |
| 5727–5731 | Sink framing faults are typed and checked once at resolve, an oversized ring record ends with an internal terminal, the terminal reserve ignores a corrupted head word, and every frame cut before a fault is delivered at any split point. |
| 5732–5739 | The pacer admits the prefix that fits and starts a worker only from stopped, its config clamps the queue time, and poisoned send-path diagnostic locks are recovered while the closed state follows the finalize time. |
| 5740–5750 | Allocator relief respects its disable control, QUIC windows saturate once, the Linux priority send keeps its whole payload (5742 runs on Linux only), a full reflector registry scans only when a mark can have expired, and transient send errors drop one datagram without failing the endpoint. |
| 5751–5757 | A failed reader spawn returns its error, a lost endpoint ends the accept loop and closes its sessions, log fields are built only where a line shows them, and a dropped-log storm prints the first drop and one summary per second. |
| 5758–5770 | A reuseport group installs its steering at bind (Linux only), early data and stream open attempts map to one mode, unknown handles report no 0-RTT, the close abort phase aborts registered server bridges, server datagram batches are charged at entry, and the addon refuses an early session without 0-RTT. |
| 5771–5778 | Bridged reads have one fault source, a stopped bridge returns its queue and dispose holds the write sender through the lazy-send end, a purge keeps queue order, the write gate follows the three-flag model, peer codes are unmapped once, and the relaxed ACK threshold is set. |
| 5779–5782 | Reference binaries: the adversary counts panicked flood tasks and refuses a bad target, the MMO client keeps its validated active session count, and the load client spreads uniform arrivals over one period. |
| 5783–5798 | WASM: a poisoned resolver still resolves, stream routing, direction and transmit buffers stay correct, rate-limit refusals keep their text, QPACK name references fail early, 0-RTT ticket storage follows one mode, a second or malformed SETTINGS closes once, reservations release, endpoint construction validates limits once and the pinned config cache keeps the 64 newest pin sets. 5789 is retired. |
| 5799–5803 | A stream bridge aborted at server close leaves its reader and writer the session-closed code and reports no panic, even a write bridge aborted before its first poll (5803, the rust-guide-25 job), a server datagram batch past the session cap behind a parked send is refused at the call (5800, an addon probe in the core job), an abort between a bridge's registration and its spawn still aborts it, and a send-path diagnostics refusal carries one code. |
| 5804 | Reference binaries: the MMO client leaves its QoS class unrecorded after a refused value, so a later valid class is still recorded (the rust-guide-ref-b job). |
| 5805–5821 | Rust lint policy gate (the rust-lint-policy job, which needs no addon): each weakening of `scripts/check-rust-lints.ts` — dropping the `#[allow]`/`#[warn]`, reason, `#[ignore]` allowlist, pinned `forbid(unsafe_code)`, comment-skipping or `cfg_attr` checks, the deny floor, the snapshot comparison, the guide floor, workspace opt-in, standalone parity, the nested `clippy.toml` check, or the `dev-insecure` default, wasm build branch, compile_error guard, addon build and feature-name checks — is killed by its deliberate-violation test in `internal-rust-lints.test.ts`. |
| 5822–5842 | Rust lint policy gate, phase 7 review fixes (the rust-lint-policy job): seeing `.clippy.toml` at every depth in the walk and in the nested-config check, the glued `-Aclippy::..` form and each place lint-lowering flags are rejected (cargo config, workflow `RUSTFLAGS` env and run scripts, `CLIPPY_CONF_DIR`, package scripts, shell scripts), each pinned test-job lint step, its condition, its `continue-on-error` refusal and the job's own, two newly floored lints (`mem_forget`, `unreachable_pub`), the gate-source review of floor parity exceptions, and both ways a package script is recognized as an addon or production build — each is killed by its deliberate-violation test in `internal-rust-lints.test.ts`. |
| 5843–5847 | Native rust-guide phase 8 audit fixes (the rust-guide-25 job): a server session whose teardown close or stats read panics no longer takes the process down (5843, 5844), and the `debug: true` and `WEBTRANSPORT_VERBOSE_PANICS` switches each print a contained panic's payload for both task spawns (5845–5847). |
| 5848–5853 | Reference binaries, phase 8 audit fixes (the rust-guide-ref-c job): the g6-server sweeps refilled handshake prefix buckets and keeps exhausted ones (5848, 5849), g6-server and load-client refuse unknown flags (5850, 5851), load-client refuses a stream rate whose timer period rounds to zero (5852), and an MMO client DCID plan cannot target a slot outside its shard count (5853). |
| 5854 | WASM rate limiter, phase 8 audit fix (the rust-guide-wasm-c job): a connection refused because the prefix table is full of owned prefixes leaves its per-IP bucket unowned, so the bucket stays evictable. |
| 5855–5861 | Native client, phase 8 maintainer decisions (the rust-guide-26 and rust-guide-27 jobs): an unknown `congestionControl` refused by the addon is `E_INVALID_ARGUMENT` (5855); a certificate hash with another algorithm is `E_UNSUPPORTED_ARGUMENT` and a malformed one `E_INVALID_ARGUMENT` (5856, 5857); `tls.caPem` with `tls.insecureSkipVerify`, pins with `tls.caPem`, and pins with `tls.insecureSkipVerify` are each refused rather than one silently winning, on a direct connect and the 0-RTT vault (5858–5860); and a pooled session's close is witnessed by its own session, so it settles while another session on the same endpoint stays open (5861). |
| 5862–5867 | Native streams, phase 8 maintainer decisions: a read racing a direct read in flight reports `E_SINK_READ_ACTIVE`, not `E_STREAM_RESET`, through the refusal map (5862) and the empty-slot check of the bidi and uni bridge migrations (5863, 5864); the bidi and uni migrations claim the parked stream with a CAS, so neither takes a stream a direct read has claimed (5865, 5866, the rust-guide-27 job); and the addon's `openReadSink` refuses a view over a detachable `ArrayBuffer` with `E_SINK_BAD_BUFFER` (5867, an addon probe in the core job). |
| 5868–5877 | Native core and IO, phase 8 maintainer decisions (the rust-guide-28 and rust-guide-29 jobs): the event batcher stops draining while a JS callback holds its backlog limit of untaken batches (5868), a finalized callback releases every wait (5869), a batch napi refuses leaves the backlog (5870), and the limit is one channel of full batches (5871); the bare native `[error]` stderr line is throttled to the first and then one counted summary per second (5872, 5873); and the batched UDP sender drops a datagram refused with `EPERM` or `EINVAL` instead of ending the socket (5874, 5875), sends an `EINVAL` batch to the GSO fallback before any drop (5876), and still ends the socket on a fatal errno (5877). |
| 5878–5881 | WASM engine, phase 8 maintainer decisions (the rust-guide-wasm-d job): a session or connection close is queued past the 65,536-event cap, so a host that fell behind still settles `closed` (5878), while every other event is still refused at the cap (5879); and a datagram send to a peer that never offered QUIC datagrams reports `E_SESSION_CLOSED`, as native does, not `E_QUEUE_FULL` (5880), while datagrams disabled on the local side, which only an engine misconfiguration can cause, report `E_INTERNAL` (5881). |
| 5882–5887 | Reference g6-server, phase 8 maintainer decision (the rust-guide-ref-d job): per-connection tasks are owned by a join set, so a panicked session is counted (5882) and reported in the summary (5887), a stream-rejector panic is re-raised by its session (5883), a session still running at the shutdown deadline is aborted (5884) and the join never outlasts that deadline (5885), and finished sessions are reaped on each spawn (5886). |
| 5888–5894 | Review of the phase 8 decisions (the rust-guide-29, rust-guide-12, rust-guide-wasm-d and rust-guide-ref-e jobs and the core job): the event batcher's final batch, collected when the last sender goes, still waits for room in a full backlog (5888); a receive bridge that fails before its claim leaves the stream deferred (5889) and one that fails after it marks the readable half consumed, never bridged without a bridge (5890); a repeated WASM connection close past the event cap queues nothing more, so closes past the cap stay bounded by what is live (5891); the g6-server closes its connections only after its acceptor stops (5892) and counts the close grace from that close (5893); and a Bun worker torn down with a full server event backlog ends both batchers, which were paused, not ended, by the backlog: a batcher that never resumes once paused fails the suite (5894, an addon probe). |
| 5895–5900 | Server environment teardown, the phase 8 maintainer decision (the rust-guide-30 job): a JavaScript environment torn down with its server unclosed closes that server through the close path (5895) and runs the close drain, not only its first step (5896); `close()`, once its drain ends (5897), and finalizing the handle (5898) forget the server, so the teardown never closes it again; a teardown releases only its own environment's entries (5899) and lets a reused environment key be hooked again (5900). |
| 5901–5909 | Review of the server environment teardown (the rust-guide-31, rust-guide-32 and core jobs): `close()` marks the server closing, so the teardown never closes it again (5901), and takes its first step (5902) on the JS thread before it returns, not when its drain is first polled; the teardown takes a server's event callbacks back on its own thread (5903) and a callback taken back is aborted there, never released later by another thread (5904); the client's teardown closes a session JavaScript took (5905) and takes its callbacks back (5906); a session is forgotten once it ends taken (5907) or is taken after it ended (5908); and an event batcher releases its callback when it ends, so a closed server whose handle is still held lets the process exit (5909, an addon probe). |
| 5910–5912 | Review of close's promise (the rust-guide-32 and core jobs): a worker torn down while its server's close drains still has that server's event callbacks taken back on its own thread (5910); and a promise settled as close settles its own rejects with the error a napi-rs `async fn` rejects with, `code` `"GenericFailure"` included (5911, an addon probe), and rejects, not hangs, when its settler is dropped unsettled (5912, an addon probe). |
| 5913–5916 | Session promises settled through `promise_napi` (the core job, all addon probes): a Node worker terminated with its server session's operations in flight (5913) or its client session's drain wait in flight (5914) leaves the process running, where `spawn_future` aborted it; a settle after the environment's teardown finalized its function touches nothing, where calling the freed function aborted Node (5915); and a spawned operation runs its future, so its promise resolves to the value the task returned instead of rejecting unsettled (5916). |
| 5917–5921 | Client stream, read group and TLS rotation promises settled through `promise_napi` (the core job, all addon probes): a Node worker terminated with its client session's uni (5917) or bidi (5918) stream accept or connection-closed wait (5919), its read groups' `next()` (5920) or its server's TLS rotations (5921) in flight leaves the process running, where settling through `spawn_future`, as their `async fn` did, aborted it. |
| 5922–5928 | Stream handle promises settled through `promise_napi` (the core job, all addon probes): a Node worker terminated with a bidi stream's read (5922), readBatch (5923), write (5924) or finishWait (5925), a uni receive stream's read (5926), or a uni send stream's write (5927) or finishWait (5928) in flight leaves the process running, where settling through `spawn_future`, as their `async fn` did, aborted it. |
| 5929–5933 | Rust lint policy gate against napi-rs promises (the rust-lint-policy job): refusing a `#[napi]` item that is an `async fn` (5929), seeing it past further attributes (5932) and under `napi_derive::napi` (5933), refusing `spawn_future` and `execute_tokio_future` in code (5930), and searching code only, so a mention in a comment or literal passes (5931) — each is killed by its test in `internal-rust-lints.test.ts`. |
| 5934–5938 | Review of the napi promise conversion (the core and rust-lint-policy jobs): a Node worker terminated with its client session's bidi (5934) or uni (5935) stream opens queued behind a stream that cannot write its header leaves the process running, where settling through `spawn_future` aborted it (addon probes); and the gate refuses `Env::create_deferred`, `JsDeferred` and `AsyncTask` (5936), a `#[napi]` applied through `cfg_attr` (5937), and an `async unsafe fn` or `async extern fn` (5938). |
| 5939–5944 | Parked datagram sends hear only the wakes that can free them (the rust-guide-33 job): a stream release wakes a send held by its own session through that session (5939); a send held by its session does not hear the server-wide wake (5940), one held by the global budget does (5941), and one behind its session's line does not (5942); a datagram release wakes its session's parked sends (5943); and the receive loop parks on its session's notifier, not the server-wide one (5944). |
| 5958–5963 | Bounded life of a closed server's endpoint driver (the rust-guide-34 job): a clean close arms the endpoint cut (5958), not for at once (5959), not capped by the phase deadline (5960) and not a second linger later (5961); an aborting close does not cut at once either (5962); and the cut wraps the endpoint driver, not a connection driver (5963). |
| 5964–5969 | Order and wait facts without real-time deadlines (the rust-guide-35 job): an invalid `serverName` is refused before the trust store is read (5964); each admitted step of a long write restarts its deadline (5965), and a write that times out at the gate counts its timeout (5966) and its wait (5967); a datagram send that times out gives back its waiting bytes (5968), and waiting bytes stay within the session budget (5969). |
| 5970–5972 | A closed server's endpoint linger (the rust-guide-36 job): it outlasts the time `close()` waits (5970), `close()` does not wait for it (5971), and the cut does end a driver whose slow peer is still in its closing period (5972). |
| 5973–5978 | Early end of a drained connection (the rust-guide-37 job): an established connection whose peer closed is dropped after 1 s (5973), one still in its handshake is not, so late Initials open no second connection (5974), nor is one whose peer has not confirmed the close (5975); the bound never extends the closing period (5976) and is not zero (5977); and a close in the first packet starts the closing period (5978). |
| 5979–5986 | Grouped-datagram scenario (the rust-guide-ref-e and residency jobs): a stall skips the same datagrams at group 12 as at 1 (5979), the stale cutoff stays 250 datagram periods, not slots (5980), and a grouped run whose load clock never started is an error (5981); overload clients never carry the group flag (5982); and a grouped run is not promotable (5983), is refused under `.release-evidence/` before any process starts (5984), and cannot enter the residency calibration (5985) or receive a signed disposition (5986). |
| 2003 | An extra bound UDP socket must fail the client cleanup census while stream handles remain referenced. |
| 1941–1948 | Detect prohibited HTTP/3 frames on both CONNECT directions, including read-boundary promotion. |
| 1949–1955 | Check steering capability, exact stream deadline, wake transfer and causal loss during blocked writes. |
| 1956–1967 | Exercise WASM handle ownership, timer bounds, FIN progress, stable rejection and path limits. |
| 1968–1971 | Require per-attempt browser reclamation, full reconnect duration and bounded timer slack. |
| 1893–1895 | Bound unrelayed WASM writes and reject false blocking or progress beyond the configured send window. |
| 1885–1892 | Reject empty or failed WASM links, incorrect archives, failed browser dependency checks and contradictory H7 delivery totals. |
| 1876–1877 | A zero IP or prefix limit must refuse without retaining an empty key. |
| 1860–1875 | Challenge close timers, admission evidence, typed failures, detached task shutdown, sub-microsecond precision and peer liveness before forced exit. |
| 1701 | A fallback read abandoned before delivery must leave buffered bytes uncounted until a replacement reader receives them. |
| 1702–1703 | A session panic must not count as a shutdown reap. An owner panic must reap each live sibling exactly once. |
| 1601–1602 | Join the watcher and check live session and server panic isolation, peer code and reason. |
| 1603–1605 | A successful process needs stdout EOF, stderr EOF and exit, even when each arrives last. |
| 1606–1607 | Count fallback reads through EOF and exclude buffered sink frames. |
| 1608–1609 | Verify the actual refusal and preserve earlier accepted bytes on both writers. |
| 1610 | An in-flight dispatch must start once even across reprioritization. |
| 40 | Register one cleanup hook per environment. Roll back failed registration so another attempt can succeed. |
| 82, 91 | A successful sink handoff arms the idle-send watch. Reset signals a parked writer even with a full queue. |
| 161 | Retain the sink pin until producer exit, even after stop. |
| 231 | An idle worker retires only on timeout with the queue empty. |
| 252, 393 | On Windows apply allocator relief unless it is disabled, and refuse unsupported port sharing only on opt-in. |
| 260–262 | A null finalizer hint releases nothing. External creation transfers ownership on success, copies only on explicit refusal and otherwise rejects. |
| 275, 722 | Key reuse requires both owners to release. Removing a drained queue preserves its successor in the rotation. |
| 389, 390 | Linux steering requires both port sharing and QUIC-LB configuration. |
| 482–488 | Validate backing alignment, capacity and extent. Distinguish exact fit, short tail padding and wrap in both cost and placement. |
| 489–498 | Check payload copy, high water, oversize refusal, gap admission, reserve, terminal uniqueness and first-loss accounting. |
| 535 | After the scripted interruption, writable readiness must end the poll loop within the allowed call count. |
| 12, 65 | A trusted CA or matching certificate pin permits the real handshake. |
| 142, 150 | Removing an ineligible front wakes its successor. A stale ticket cannot affect the current waiter. |
| 166, 356, 369 | Teardown releases receive handles. Delivered close and acceptance events produce no drop warnings. |
| 286, 295 | Accepted entries wake a parked consumer. The feeder reads only with credit and wakes on restoration or cancellation. |
| 357, 360 | A matched packet takes the native reflector path. A full session parks before ingesting another datagram. |
| 367, 368 | With handshake replies withheld, default resumed dispatch waits for confirmation. |
| 520 | A terminal socket failure prevents even a queued batch from being flushed. |
| 678 | An incomplete session ID preserves the prefix and allocates no stream, handle or credit, with or without FIN. A later byte can complete the unfinished case. |
| 792, 794 | Token wrap avoids live reservations. Partial release retains the balance and final release removes only its owner. |
| 1501, 1502 | Geometry accepts only a numeric address, length and capacity. Reject inserted memory access in validation and any operation before validation in ring initialization. |
| 1503, 1506 | Reject added destructor effects on an empty guard. An armed guard releases one slot. A transferred callback releases its slot only when invoked. |
| 1504, 1505 | Reject nested client runtime dispatch independently in the single-send and batch-send helpers. |

IDs 1501–1505 have `structural: true`. The runner changes the production
source text presented to the Rust syntax inspector in the inverted phase.
It never executes the injected memory operations. The byte comparisons
on allocated fixtures check for persistent writes only. The numeric
validator forbids unsafe code, and the inspector restricts its predicates
and failure paths and checks that validation comes first in `init`.
Probe 1506 exercises the compiled destructor with callback invocation suppressed.

**Equivalence of 678.** The branch in `stream_dispatch_wt.rs` is reached
only when `sid_read` is false and decoding the session ID failed. Its body
returns `None`. Falling through reaches the next `!st.sid_read` check with
no intervening write and returns the same value. Inverting `!finished`
therefore changes neither state nor result. The runner requires both inputs
in each phase and invalidates this proof when the source file changes.
The combined expected result is 2777 detected mutations and this one equivalent case.
This focused suite supplements the broader audit inventory.

### Warmup traffic and latency evidence

Warmup comparison replays the client transcript and scheduled workload for
each supported mode, reconciles server traffic by bound port, and derives
the worst per-port p99 from raw pre-close histogram snapshots. The server
histograms include setup probes. They cannot establish sustained inbound
latency or application delivery. Historical artifacts without ordered
endpoint identities and raw snapshots cannot establish this comparison.
The original limits and release promotion rules remain unchanged.

### Platform reconciliation

The default run executes all supported IDs and lists the others. Explicit
requests for an unsupported ID fail. Linux covers 2403 IDs, including 389,
390, 535, 3604 (glibc x64 or arm64) and 3720–3724. macOS covers 2394. Windows runs the two Windows-specific Rust
tests with `python -B scripts/mutations/run.py` and needs no JavaScript
installation. The same-repository PR workflow builds from the head SHA
with read-only access. It retains separate Linux and Windows artifacts.

Each native rebuild shard runs at most six probes, with original, inverted and restored builds for each probe under the same ten-minute job deadline.

Download all `probes-*` artifacts for one workflow run into `attempts/`, preserving artifact directories. Run `python3 -B scripts/mutations/select_attempts.py` with a fresh `evidence/` destination. It stages the highest numbered attempt per shard, including unchanged shards from prior attempts. Missing or unexpected shards fail reconciliation.

Run `python3 -B scripts/mutations/aggregate.py --revision "$(git rev-parse HEAD)" evidence/probes-Linux-core evidence/probes-Windows-core evidence/probes-Linux-harness evidence/probes-Linux-harness-b evidence/probes-Linux-neighbors evidence/probes-Linux-wasm-fixtures evidence/probes-Linux-engine-pairs evidence/probes-Linux-engine-pairs-b evidence/probes-Linux-rust-fixtures evidence/probes-Linux-rust-wasm evidence/probes-Linux-rust-wasm-b evidence/probes-Linux-rust-admission evidence/probes-Linux-rust-tls evidence/probes-Linux-rust-tls-b evidence/probes-Linux-rust-budget evidence/probes-Linux-rust-writes-a evidence/probes-Linux-rust-writes-b evidence/probes-Linux-rust-cadence-a evidence/probes-Linux-rust-cadence-b evidence/probes-Linux-rust-owner-a evidence/probes-Linux-rust-owner-b evidence/probes-Linux-rust-owner-c evidence/probes-Linux-rust-owner-d evidence/probes-Linux-rust-pool evidence/probes-Linux-rust-mtu-a evidence/probes-Linux-rust-mtu-b evidence/probes-Linux-rust-discard evidence/probes-Linux-rust-lifecycle evidence/probes-Linux-rust-route evidence/probes-Linux-rust-batch evidence/probes-Linux-rust-load evidence/probes-Linux-rust-early evidence/probes-Linux-rust-handles evidence/probes-Linux-rust-reexec evidence/probes-Linux-rust-tunnel evidence/probes-Linux-rust-sink evidence/probes-Linux-rust-ingress evidence/probes-Linux-rust-quinn-data evidence/probes-Linux-rust-ancillary evidence/probes-Linux-rust-handoff evidence/probes-Linux-rust-mailbox evidence/probes-Linux-rust-drain evidence/probes-Linux-rust-goaway evidence/probes-Linux-rust-layout evidence/probes-Linux-rust-bytes evidence/probes-Linux-rust-token-log evidence/probes-Linux-rust-load-open evidence/probes-Linux-rust-packet-0 evidence/probes-Linux-rust-packet-1 evidence/probes-Linux-rust-packet-2 evidence/probes-Linux-rust-packet-3 evidence/probes-Linux-rust-packet-4 evidence/probes-Linux-rust-ack-cache evidence/probes-Linux-rust-qpack evidence/probes-Linux-rust-qpack-wire evidence/probes-Linux-rust-pn evidence/probes-Linux-rust-successor evidence/probes-Linux-rust-peer-0 evidence/probes-Linux-rust-peer-1 evidence/probes-Linux-rust-peer-2 evidence/probes-Linux-rust-peer-3 evidence/probes-Linux-rust-peer-4 evidence/probes-Linux-rust-peer-5 evidence/probes-Linux-rust-peer-6 evidence/probes-Linux-rust-peer-7 evidence/probes-Linux-rust-snapshot evidence/probes-Linux-rust-snapshot-b evidence/probes-Linux-rust-ack-0 evidence/probes-Linux-rust-ack-1 evidence/probes-Linux-rust-ack-2 evidence/probes-Linux-rust-ack-3 evidence/probes-Linux-rust-ack-4 evidence/probes-Linux-rust-ack-5 evidence/probes-Linux-rust-ack-6 evidence/probes-Linux-rust-totals evidence/probes-Linux-rust-line evidence/probes-Linux-rust-line-b evidence/probes-Linux-rust-tickets evidence/probes-Linux-rust-ticket-wake evidence/probes-Linux-rust-nanos evidence/probes-Linux-rust-carry evidence/probes-Linux-rust-frames evidence/probes-Linux-rust-pacer evidence/probes-Linux-rust-session evidence/probes-Linux-rust-bridge evidence/probes-Linux-rust-child evidence/probes-Linux-rust-wire evidence/probes-Linux-rust-wire-b evidence/probes-Linux-rust-close evidence/probes-Linux-rust-order evidence/probes-Linux-rust-overlap evidence/probes-Linux-rust-wait evidence/probes-Linux-rust-wait-b evidence/probes-Linux-rust-fork evidence/probes-Linux-rust-quinn evidence/probes-Linux-evidence evidence/probes-Linux-evidence-b evidence/probes-Linux-upload evidence/probes-Linux-residency evidence/probes-Linux-repo-policy evidence/probes-Linux-rust-codec-1 evidence/probes-Linux-rust-codec-2 evidence/probes-Linux-rust-codec-3 evidence/probes-Linux-rust-codec-4 evidence/probes-Linux-rust-codec-5 evidence/probes-Linux-rust-guide-0 evidence/probes-Linux-rust-guide-1 evidence/probes-Linux-rust-guide-2 evidence/probes-Linux-rust-guide-3 evidence/probes-Linux-rust-guide-4 evidence/probes-Linux-rust-guide-5 evidence/probes-Linux-rust-guide-6 evidence/probes-Linux-rust-guide-7 evidence/probes-Linux-rust-guide-8 evidence/probes-Linux-rust-guide-9 evidence/probes-Linux-rust-guide-10 evidence/probes-Linux-rust-guide-11 evidence/probes-Linux-rust-guide-12 evidence/probes-Linux-rust-guide-wasm evidence/probes-Linux-rust-guide-ref evidence/probes-Linux-rust-guide-13 evidence/probes-Linux-rust-guide-14 evidence/probes-Linux-rust-guide-15 evidence/probes-Linux-rust-guide-16 evidence/probes-Linux-rust-guide-17 evidence/probes-Linux-rust-guide-18 evidence/probes-Linux-rust-guide-19 evidence/probes-Linux-rust-guide-20 evidence/probes-Linux-rust-guide-21 evidence/probes-Linux-rust-guide-22 evidence/probes-Linux-rust-guide-23 evidence/probes-Linux-rust-guide-24 evidence/probes-Linux-rust-guide-25 evidence/probes-Linux-rust-guide-26 evidence/probes-Linux-rust-guide-27 evidence/probes-Linux-rust-guide-28 evidence/probes-Linux-rust-guide-29 evidence/probes-Linux-rust-guide-30 evidence/probes-Linux-rust-guide-31 evidence/probes-Linux-rust-guide-32 evidence/probes-Linux-rust-guide-33 evidence/probes-Linux-rust-guide-34 evidence/probes-Linux-rust-guide-35 evidence/probes-Linux-rust-guide-36 evidence/probes-Linux-rust-guide-37 evidence/probes-Linux-rust-guide-wasm-b evidence/probes-Linux-rust-guide-wasm-c evidence/probes-Linux-rust-guide-wasm-d evidence/probes-Linux-rust-guide-ref-b evidence/probes-Linux-rust-guide-ref-c evidence/probes-Linux-rust-guide-ref-d evidence/probes-Linux-rust-guide-ref-e evidence/probes-Linux-rust-native-1 evidence/probes-Linux-rust-native-2 evidence/probes-Linux-rust-native-3 evidence/probes-Linux-rust-native-4 evidence/probes-Linux-rust-lint-policy` on downloaded artifacts.
Each directory must contain a nonempty, single-host results.jsonl. Exactly
one result per required integer ID must match the full revision, supported
host, source, test, containment and structural flags, three phase outcomes and verdict.
Reject duplicate fields, duplicate or missing IDs, mixed hosts, changed
test identities and inconsistent outcomes. The combined ledger is sorted
by ID. Only 678 may pass in the inverted phase.

IDs 40, 161, 260–262 and 482–498 are contained decision probes. They
run only on the named Rust unit-test thread. They use local registries,
recorded effects, pure decisions or checked backing storage. The runner
builds the addon from a separate snapshot without these substitutions.
The evidence covers the decision and its tested observable effects.
It does not require allowing an invalid memory access or double release.

## Optional timer diagnostics

Load sessions end with a WebTransport session close, which QUIC retransmits.
A bare CONNECTION_CLOSE is sent once and can be lost when thousands of sessions
end together, leaving their server sessions open past the reporting deadline.
This corrects the generator only and does not change how the server's receive
queue behaves. Set LOAD_CLOSE_OUTCOMES_DIR to an existing directory to
write one `closes-<pid>.json` per `--mode load` process with `confirmed`,
`alreadyClosed`, `otherPeerClose` and `unobserved` counts. Reconnect cycles and
sessions without an available clock keep the bare close and are not counted.
`unobserved` does not mean a lost
close: the client transport often ends before the answer is visible. Only the
server's timely count proves delivery. A write failure leaves the transcript and exit
status unchanged, so the reader must reject a missing or malformed file.

Set LOAD_SCHEDULE_DIAGNOSTICS to a new output file to record per-session JSON lines for the uniform, one-datagram-per-wake timer arm. The diagnostic requires whole seconds, exact nanosecond periods, streams enabled, no ramp, probes, reader token, payload padding or latency stamps. Unsupported modes fail. Each row distinguishes pre-window skips, nominal and actual window slots, consumed and late ticks, API attempts, accepted and failed submissions, in-window skips and remaining slots. Stream rows separate opens, writes, FIN outcomes, intended and actual kinds, cancellations and skipped ticks. API acceptance does not prove wire delivery. The report is written after joins and reconciled with independent counters and terminal slot state. Compare server receipt independently. The opt-in arm has instrumentation overhead and does not change stock scoring or establish full JS capacity. Direct-clock and burst arms require separate accounting.

Set LOAD_JOIN_DIAGNOSTICS=1 to enable per-task join diagnostics in the load client; the opt-in boundary is exact: only the literal value `1` enables it, while unset, empty, `0`, any other string or any whitespace variant leaves the diagnostic fully disabled: no records are stored, no phases are marked, no suffix vectors are built and nothing is printed, and the incomplete-tasks error is byte-identical to a stock run. The disabled read is not allocation-free in the strictest sense: `var_os` returns a short-lived `OsString` whenever the variable is set to any non-`1` value. The variable must be present in each load-client process environment; how a launcher composes that environment (e.g. a scale driver spreading `process.env`) is not verified by this contract. When enabled, one bounded record set (at most 4,096 tasks) is allocated once per run; an enabled reap additionally allocates two temporary vectors (captured waits and post-abort outcome labels), each capacity equal to the handle count, on every reap including a fully successful join, plus one capture per unfinished handle, and handles past the 4,096 cap are counted as `noRecord`; a compact suffix is appended only to the incomplete-tasks error — never to a successful summary or any other error path — with the primary join error kept first ahead of driver-finish and report-write cleanup errors. Presentation is bounded (suffix at most 1,600 bytes, at most 16 per-task detail lines, remainder counted as `+N more`) while the per-phase aggregate, shared-origin milestone ranges, cutoff and scan duration are never truncated. An unrecorded milestone never renders a range and a zero-age milestone is a real recorded value; a transition observed after the cutoff reports `waitedNs=unknown` instead of a wrapped duration. Phase coverage distinguishes `open_uni()`/`open_bi()` from their opening-await, and the probe suite marks datagram echo, uni echo, bidi echo, bidi reset and STOP_SENDING separately. The shared `*_OPEN` and `*_OPENING` phase names describe only the two await windows (the `conn.open_*()` call and the `opening.await` resolution); immediately after an opening resolves the corresponding operation phase is re-marked before any later await, so a stalled stream body never shows a stale open attribution. The `workloadStart` milestone is recorded at entry to the workload drive, distinct from the first phased slot of a schedule-driven task. Milestone ranges are collected after joins complete, so they may include marks made after the cutoff by late-finishing tasks; last-phase observations are sampled per task inside the reap loop, are not atomic across tasks, and do not represent a single global instant. The diagnostic never adds waits, never changes any deadline, timeout or acceptance budget, and never masks a failure. The suite maps to LOAD-JOIN in TEST_CONTRACTS.md.
