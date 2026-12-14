# 1.0.0 test audit, round 11 — 2026-12-13

PR #40 started this round at `56269949`. Changes through `d566a45b` address
the [round 10 review](GA-1.0.0-test-audit-round-10-2026-12-13.md) and the
separate deep test audit of `74791f16`. Architect and Critic reviewed the plan
in sequence and rechecked the implementation. Release sign-off remains open.

## What the tests now establish

| Area | Evidence and limits |
| --- | --- |
| Native errors and fairness | Reject message-only reset and stop errors. Only a rate-limit error counts as a refused admission. Account for elapsed token refill. |
| Batch delivery | A scripted pull requests 64, receives five ordered datagrams and then observes EOF. The live smoke distinguishes an elapsed observation window from EOF and propagates iterator failures. The child deadline includes pipe draining. |
| Send and receive pressure | Exercise synchronous success and a single fallback on would-block. Observe a saturated 512-byte queue repeatedly and reject an immediate timeout on a 500 ms stall. Sampling cannot exclude brief overshoot. |
| Stream teardown | Require the full reply and the shared Duplex error, even if a readable end arrives first. Check late native rejections, synchronous read failures and balanced pull callbacks. |
| Lifecycle and parity | Observe ready before close. A silent loopback socket forces timeout classification. WASM wraps an established session. Native close during connection rejects closed. Check native placeholder stats and unsupported stream members. Peer reset and stop codes remain covered by cross-engine tests. |
| Scenarios | Label aggregate delivery thresholds as smoke checks. Send tagged packets in two rooms to check recipient identity independently of delivery ratio. |
| Test discovery | Use the native target resolver for platform suffixes. Split optional WASM cases. The paced schedule runs under its dedicated environment. Discard and probe forwarding and fixed wire fixtures remain covered by round 10. |
| Wait checker | Parse child templates, including interpolations and aliases. The scanner regression file contains intentionally failing source examples. Dynamic strings and nested generated programs still need separate review. |
| Native Rust | Inspect configured QUIC windows, buffers and concurrency through the pinned dependency's debug representation. Observe reader thread exit through a thread-local destructor. Verify TLS classification, repeated relief status, budgetless data, counted spawn sites and isolated exhaustion of all 1,024 sink slots. The spawn check is structural. Slot exhaustion alone does not assert the public error conversion. |
| WASM Rust | Remove both installed SNI names, verify queued finish prevents more writes, observe stale waiter removal and reject duplicate close events. |
| Resumption | Hold server replies during a resumed handshake. The callback sees an unconfirmed handshake only with early delivery enabled. Both branches passed three runs. Store identity, ALPN and resumed transport are observable. The private rustls verifier pointer remains unverified. |

## A false failure during mutation testing

A bridge test sampled 229,379 session bytes and 262,144 global bytes.
The production release path updates separate atomic counters in sequence.
The test could observe an intermediate state. It now waits for agreement
within the existing deadline, checks both counters for outstanding work
and still requires both to remain zero after drain. Twenty repetitions
of the five bridge tests passed. Five paired control and mutant replays
passed after the repair. The live-handle counter mutation remains a survivor.

## Mutation and assertion evidence

The following snapshot combines the condition census with focused replays
during development. It includes different test selections from round 10.
A triggered failure in a selected suite is provisional until reproduced.
Later redundant runs can change these observations. The package source was
unchanged. The Rust scan excluded test code and used the same conditions as
round 10. Neither census exhausts arithmetic, data-flow or other operators.

| Observation at review | TypeScript | Rust |
| --- | ---: | ---: |
| Trigger and failure | 639 | 637 |
| Trigger and passing tests | 170 | 64 |
| Unreached or no addressable trace | 459 | 154 |
| Test or process timeout | 106 | 28 |
| Failed control | 0 | 2 |
| Crash | 0 | 1 |
| Excluded ring and handle conditions | 0 | 18 |
| Total | 1,374 | 904 |

Of the 236 prior survivors, 230 survived again, three showed failures,
two timed out and one was unreached in this snapshot. Separate controlled
substitutions forced early delivery always on or always off, changed the
four native placeholder stats individually and discarded short batches.
All seven failed their focused tests with passing controls.

The test register found 11,488 static assertion sites. Matching by source,
enclosing case, expression and occurrence identified 132 new or rewritten
entries and 75 superseded entries, including renamed tests. The local review
ledger records 123 focused comparisons including retained reviews. The other
11,365 still require semantic or caller-context review. These counts do not
establish correctness of every instantiated case.

The six-worker package coverage run with WASM required observed 336 of
the original 636 missing lines. The other 300 still need investigation,
including teardown races, loader paths, host failures and platform-specific
branches. No missing line was declared unreachable on coverage alone.

## Verification scope

Local checks included both TypeScript projects, the package pool, both
parity backends, 307 tooling tests, seven scheduled pacer cases, the
workspace and standalone WASM Rust suites, the optimized ignored remap
sweep, formatting, Clippy, documentation, structural checks, bounded
waits and tracked-file hygiene. Use the PR checks for hosted status.
The official candidate ledger and 13.1 MiB cold-start limit are unchanged.

## Follow-up through `1dc3b4de`

The Ubuntu pool exposed a peer-cap test that opened two writers before
identifying the admitted stream. The test now retains the first writer,
observes its byte before the next open and requires `E_STOP_SENDING`.
It passed 24 runs and caught a forced cap of two. The Linux WASM job
also observed a UDP relay send to a closed port. Ticket priming now goes
directly to the same server and return forwarding stops before teardown.
Both early-dispatch substitutions still fail. The runner explicitly calls
Bun's Glob matcher and the old CodeQL #72 exception was removed.

Two unmutated Rust controls observed server occupancy zero while session
occupancy was still one. The test now subscribes before releasing the slot
and checks both counts after the notification that follows abandonment
accounting. Each of the two affected inversions failed ten paired runs
with passing controls.

The completed replay combines focused suites, broader survivor checks and
targeted retests across the round. It is not a full-suite run per mutant.

| Observation | TypeScript | Rust including WASM |
| --- | ---: | ---: |
| Triggered with test failure | 667 | 644 |
| Survived | 143 | 59 |
| Mixed on repeat | 1 | 0 |
| Unreached or no attributed trace | 456 | 154 |
| Test or process timeout | 107 | 28 |
| Crash | 0 | 1 |
| Excluded | 0 | 18 |

Of the 236 earlier survivors, 34 showed failures, 199 survived, two timed
out and the session-event filter inversion gave mixed results. All eight
additional behavioral substitutions failed with passing controls. The
updated register has 11,491 assertion sites with 130 focused comparisons
and 11,361 pending reviews. Two subsequent package runs each observed
335 of the 636 tracked lines. Keep 301 open, including a stream-open
closure path observed intermittently. These counts supersede the
intermediate snapshots above.
