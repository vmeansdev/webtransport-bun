# 1.0.0 audit round 5 — test correctness, 13 December 2026

**Initial findings and subsequent corrections.** Audited PR #40 at `c1b971d88096d59dc7b1f8616f9b37a497dcec89` with Bun 1.4.5. Four experiments demonstrated false passes. A fifth finding concerns which tests CI runs. Severity describes the assurance lost. These experiments establish defects in the tests and evidence pipeline. They do not establish corresponding transport defects.

## Correction and verification

The following findings describe the original revision. The corrected runner fails on the first failure and prints the original diagnostics before its isolated retry. A first-fail fixture returned exit 1 despite a passing retry. The clean control returned 0. Both TLS files passed together locally (32 cases). The original Ubuntu failure cause remains unknown.

Required OpenSSL generation errors propagate after cleanup. With OpenSSL hidden the handshake and client-close cases failed and the TLS module failed during setup. Browser certificate hash tests require the prepared certificate. Both hash tests and all three Chromium echo controls passed.

The client burst now fills the shared byte budget with an unread datagram, requires all 16 overlapping submissions to reject with E_QUEUE_FULL, drains the holder and verifies the recovered send on the peer. The load guard requires 80 successful submissions and validates one distinct echo on each of four connections. Replacing submissions with fulfilled no-ops or E_INTERNAL rejections independently failed both tests. Linux CI now runs 294 tooling and interop unit tests across 13 files. The workflow registry pins the revised producer.

## Additional mutation checks

| Subject | Deliberate fault | Observed result |
|---|---|---|
| Native Rust limits | Reject the inclusive ceiling | The stream and timer boundary test failed |
| WASM Rust flow control | Reject the largest legal stream count | One test failed |
| WASM Rust flow control | Allow opening at exhausted credit | Three tests failed |
| WASM Rust flow control | Delay the half-window grant at equality | One test failed |
| Chromium | Change the transmitted data while keeping expected data fixed | Bidi, uni and datagram echo each failed |
| Generated native options | Resolve instead of rejecting an unknown key | All ten cases failed, all ten original controls passed |

Each Rust mutation ran against an isolated source copy. WASM logic ran in the Rust host test harness. Browser corruption ran in actual Chromium against the native server. These results cover the named faults and execution paths. They cannot establish semantic correctness for every input or browser.

## P1 — Certificate setup failure counts as success

The certificate helper catches generation errors and returns null (`packages/webtransport/test/helpers/certs.ts:144`). Test bodies return normally in `native/session/handshake-timeout.test.ts:45,112`, `native/client/client-unaccepted-stream-close.test.ts:80,106,132,163,193,228` and `native/tls/tls-rotation.test.ts:29,106` under the package test directory. This bypasses handshake slot recovery, latency, six stream-close cases and both successful and failed certificate rotation.

On macOS, invoke Bun by absolute path with PATH set to /nonexistent for the first two files and separately for the rotation file filtered by `server.updateCert rotates identity|server.updateCert failure leaves`. All ten reported success with zero expectations. With normal PATH the same ten passed with 25 expectations. Other tests in the wider suite can still fail when OpenSSL is absent. This experiment isolates the affected cases. Require certificate creation in mandatory lanes, preserve the original setup error, and explicitly skip only optional cases. Repeat the missing-tool control and require failure.

## P1 — A successful retry erases an unexplained failure from the gate

The native matrix records the exit status of `scripts/test-parallel.ts` through `.github/workflows/test.yml:535`. The runner retains the failed job's paths and drops its output. At lines 139–151 it accepts a successful rerun. A one-file suite with one worker wrote a marker and asserted that it already existed. Its first assertion failed, its retry passed and the runner exited zero. No competing test was needed.

On this revision Ubuntu reported first-attempt failures for both `native/tls/tls.test.ts` and `native/tls/tls-rotation.test.ts`, then reported 2,738 tests passed. The discarded diagnostics prevent attribution to runner contention, certificate generation or product behavior. Preserve both attempts and require review of recovered failures before promoting evidence. [Ubuntu job](https://github.com/vmeansdev/webtransport-bun/actions/runs/49041865580/job/150849942171)

## P2 — Rapid sends never have to encounter backpressure

In `packages/webtransport/test/native/session/backpressure.test.ts:68–105`, the sole unconditional assertion requires one non-Error result. The timeout check repeats the predicate used to find timeouts. In isolated copies with real connection setup, replacing the send expression with 400 fulfilled promises passed. One fulfillment plus 399 E_INTERNAL rejections also passed. Force a bounded queue to remain full, prove a send stays pending, then release capacity and verify delivery. Reject every unexpected outcome. The separate server-side blocked-send tests exercise a different path.

## P2 — The repeated moderate-load guard passes with zero successful sends

In `packages/webtransport/test/native/hardening/acceptance.test.ts:182–229`, four connections must become visible, but both echo-loop errors and client send rejections are swallowed. Replacing all 80 client sends with rejected E_INTERNAL promises passed P3-10. CI repeats this test three times. Require successful submissions and bounded evidence that each session carried traffic. Propagate unexpected handler failures while allowing expected shutdown.

## P2 — Gate regression tests fall outside the package matrix

The package runner scans its named directory. The working tree has ten additional test files under scripts, tools/load, tools/bench and tools/fuzz. Running `bun test tools/load/ tools/bench/ tools/fuzz/ scripts/` passed 217 tests. The standard test workflow invokes the campaigns but omits this group of unit tests, including the cold-start decision, aborted-campaign and review-required cases. Add the group explicitly and verify that breaking a decision predicate fails CI.

## Scope and limits

The static screen covered 302 tracked TypeScript test, spec and helper files, including all 259 package test files. It recognized 1,716 direct test or it calls. Generated cases, conditional registrations and delegated assertions require separate interpretation. The screen checked for unawaited standalone promise matchers, assertion-catching handlers and bodies without obvious checks. For example, the catch in native hardening at line 465 is followed by checks of the error class, code and elapsed time, so it was excluded.

Targeted review also followed the Rust first-datagram boundary test to the session loop, the cycle relief measurement to its regression test, and the cold-start review verdict to the command exit. The audit did not mutation-test every Rust, browser, WASM or generated case. The four controlled failures above are reproducible lower bounds. A green run alone cannot certify every assertion. Re-run the controls after correction and recover the original TLS failures under parallel execution before closing the findings.

## Failures exposed by first-attempt enforcement

At `1653a49e`, three jobs failed despite passing isolated retries. The logs show the observed outcomes. The causes of those particular scheduling interleavings cannot be recovered with certainty.

- **P1, stream admission.** The WASM-client/native-server reset case reported “taken” after 25 writes without a refusal. A local write can complete before the server allocates the first slot. The test now waits for the server's occupancy gauge before ending the first stream. The positive control requires an actual second acceptance and payload read. A missing refusal can no longer count as acceptance. [Coverage run](https://github.com/vmeansdev/webtransport-bun/actions/runs/49044771218/job/150859450748)
- **P1, stream ownership.** The native/native cap case returned “never refused”. The fixture discarded both slot owners. It now retains the streams through the refusal and checks the active count before and after the probe. The related generated cap test also retains both ends of its first stream. Six selected cases passed in three consecutive local coverage runs. [WASM and minimum Bun run](https://github.com/vmeansdev/webtransport-bun/actions/runs/49044771194/job/150859510007)
- **P2, structure check.** The macOS test killed its child at 5.008 seconds. The layering and cycle checks now share one parse of each TypeScript file per command. Both policies still run, including their negative fixtures, within the original timeout. [macOS run](https://github.com/vmeansdev/webtransport-bun/actions/runs/49044771194/job/150859510025)

## Reset race and second ownership fixture

The [coverage job at 537077be](https://github.com/vmeansdev/webtransport-bun/actions/runs/49045725787/job/150862543428) exposed another discarded pair of slot owners in the engine parity suite. It also observed a clean EOF after 8,192 bytes in a test that deliberately resets every stream. Both passed on isolated reruns.

A deterministic native regression reproduced one way to lose a reset. The bridge polled its abort signal, then the sender requested reset and dropped the last command sender before the queue poll returned. The bridge chose implicit FIN. It now rechecks the stored reset code when the queue closes. The regression failed before the change and passed afterward, preserving the first reset code. Normal disposal without a reset still finishes. The historical CI trace cannot identify the exact ordering of that one EOF.

The parity fixture now retains both streams and checks slot occupancy. Five local coverage runs against the rebuilt addon passed both the parity case and the original 200-stream reset test, with its EOF assertion intact.

## Follow-up

[Round 6](GA-1.0.0-test-audit-round-6-2026-12-13.md) records the assertion inventory, surviving mutations, repairs and remaining platform gaps.
