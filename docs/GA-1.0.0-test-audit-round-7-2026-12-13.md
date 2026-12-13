# 1.0.0 test audit, round 7 — 2026-12-13

This follows [round 6](GA-1.0.0-test-audit-round-6-2026-12-13.md) on PR #40. The baseline was `4112babd`. The repairs through `6eae6b9f` change tests, fixtures, CI and documentation. Transport behavior, production limits and the 13.1 MiB cold-start gate are unchanged.

## Platform coverage

All six outstanding sites from the **round 6 inventory** now have passing controls and failing probes.

- The [Windows job](https://github.com/vmeansdev/webtransport-bun/actions/runs/49102447372/job/151043440669) ran at `93c6b737`. The reuse-port refusal rejected an impossible error pattern. The internal package artifact test rejected an impossible elapsed-time bound. Both controls exited 0 and both mutants exited 1. The temporary workflow step was removed after verification.
- An isolated Linux container with BPF privileges and a private bpffs ran the live sockarray insertion and duplicate-refusal test. The control reached all four markers (1510–1513). Each separate forced panic exited 101 at its selected site. The native Rust sources were unchanged from the instrumented baseline.

These results establish that the checks can fail on the intended platforms. They do not prove every expected value is correct or extend the old site count to newly added assertions.

## P2 — Five undetected changes in production behavior

The focused campaign used 22 TypeScript changes, 12 Rust changes and four changes to browser test-server behavior. Tests detected 33 before repairs, including cases that needed a broader suite. Each remaining change was replayed independently after its control passed.

| Area | Original gap | New check |
| --- | --- | --- |
| WASM governor | Rejected equal handshake and idle timeouts | Accept both at the same legal maximum |
| WASM governor | Rejected the inclusive host timer maximum | Accept signed 32-bit maximum and reject maximum plus one for each of three timers with the field-specific message |
| Certificate rotation | Raised the minimum validity to two days | A positive half-day input generates a one-day certificate |
| Certificate rotation | Scheduled another timer after stop inside the callback | One callback runs and the pending timer count returns to baseline |
| Native asynchronous datagram fallback | Discarded a returned error string | Require a WebTransportError with E_BACKPRESSURE_TIMEOUT and accept null success |

Both Rust mutations failed the new assertion after compiling. The three TypeScript mutations failed the corresponding tests. **All 38 selected changes were detected across the campaign.** The four browser changes covered reset code, close code, datagram data and uni-stream data. They exercise the test server. Overlapping TypeScript trials, a comment-only Rust edit and an incorrectly targeted echo probe were excluded and rerun individually on executable code.

Seven generated parity suites had 176 passing cases. A changed WASM observation broke each of 172 paired comparisons. Separate inversions broke the other four native-only cases in options and stream I/O. Case names were compared individually, including repeated display names. The existing server-shutdown log divergence remains a todo under [session shutdown on the wire](PARITY_MATRIX.md). A shared engine error can still pass a parity comparison.

## P2 — Smaller blocked writes depended on sibling reservations

Two of 100 traced native trials with six 256 KiB writers completed a write during teardown. The send side of a 2 MiB session budget has 1 MiB available. Six 256 KiB stream caps total 1.5 MiB. A writer could therefore be waiting for shared space even while it had room in its own queue.

In trial 67 the client initiated close. Pending streams received WT_SESSION_GONE and released reservations. Two siblings obtained their final 16 KiB grants at offset 245,760. Local admission completed 694 and 771 microseconds after client close. The first server session-end trace followed at 829 microseconds. The trace shows no new receive credit in that interval. Local admission establishes nothing about remote receipt. A single stream stop cannot be treated as a session close.

The new case gives only the native test server a 4 MiB session budget. The send half accommodates all six caps. All 100 instrumented trials passed without post-close refills, followed by 12 clean runs of the committed setup. Both a substituted success and E_STOP_SENDING with stream code zero failed the new case. All six held writers must report E_SESSION_CLOSED without a stream code. The existing 2 MiB write stress case remains. The default-budget scheduling race can still occur.

## P2 — Standalone browser typecheck

The root project excludes tools/interop. Its separate project had 89 diagnostics. The interop project now loads DOM and DOM.Iterable, types five payload reads and narrows optional getStats before calling it. Both typechecks pass. The Chromium WASM job runs the standalone check after frozen installation. No runtime expectation was removed.

## Evidence boundary

The local ignored archive under `.release-evidence/branch-audit-4112babd/round7/` holds gate logs, the Windows excerpt and trial records. Key files are `live.log`, `deep.report`, `deep67.log`, `wide.report`, `seq.report`, `retry.report`, `check.report`, `rust.report`, `remap.log`, `browser.report`, `echo.report`, `gen.report`, `cases.log` and `replay.report` under `trials/`. The campaign samples production faults and schedules. It cannot certify universal test correctness or satisfy frozen-candidate release claims.

## Follow-up from the first gate run

**P2 — Reverse-direction teardown setup.** The parallel package suite passed, then the standard-order run at `672f22a5` saw the buffered bidi write resolve during native portable server session close with a native client writer. The 2 MiB stress input now covers both directions for every native/native pairing. Mixed pairs and the independent 256 KiB regression retain their original sizes. All 19 cases passed together. The reverse-direction case also rejected a substituted success and a substituted E_STOP_SENDING. This addresses the test precondition. The precise interleaving in that failure was not traced.

**P2 — Package cleanup timing.** The [macOS job](https://github.com/vmeansdev/webtransport-bun/actions/runs/49103851761/job/151047852117) took 9.2 seconds in a hanging-runtime test with a five-second outer guard. It passed alone. The failed matrix member also blocked evidence collection. To reduce contention the runner now executes the standalone artifact test before the pool. Explicit groups keep their membership. The 1.5-second smoke timeout, outer guard, descendant checks and first-failure exit status remain intact. A one-file injected failure exited 1 and the passing control exited 0. The cause of the original scheduling delay remains unconfirmed.

**P2 — Server export fixture retained UDP 4433.** A concurrent run failed to bind the fixed port while the standard-order process still owned it after the export test. Holding 4433 separately reproduced the failure. The export test now requests an ephemeral port, checks its range and awaits shutdown in a finally block. The collision test checks the exact requested port. Both passed three consecutive runs with 4433 occupied.

**CodeQL review.** The scheduling change invalidated the whole-file digest for reviewed finding #72. The old digest matched the baseline runner. Lines 23–116, including argument parsing and glob filtering at line 66, were byte-identical. Only the reviewed source hash was updated. The gate continues to check the original rule, location, flow hash and expiry.

**P2 — QUIC counters fixture port collision.** The [WASM job](https://github.com/vmeansdev/webtransport-bun/actions/runs/49105381934/job/151052860821) failed at native server startup with an occupied address. Reserving all 400 candidate ports reproduced the failure. The server now binds an ephemeral port and the client uses the assigned address. Server cleanup covers client setup and teardown failures. Three runs passed with the old range occupied.

**P2 — Repository scan lost its subprocess.** In the [macOS job](https://github.com/vmeansdev/webtransport-bun/actions/runs/49105381934/job/151052860834) Bun reported a killed dangling process and null exit status at 5,007 ms. The isolated retry passed. The full scan now has a 20-second subprocess bound inside a 25-second test. The negative fixtures are unchanged. The test requires no child error, status zero and success text. A control that printed success and exited 1 failed the test. The reason for the original delay remains uncertain.

[Round 8](GA-1.0.0-test-audit-round-8-2026-12-13.md) resolves the teardown classification and covers the 13 skips and shutdown log todo.
