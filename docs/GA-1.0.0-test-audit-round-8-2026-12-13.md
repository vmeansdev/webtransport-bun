# 1.0.0 test audit, round 8 — 2026-12-13

This follows [round 7](GA-1.0.0-test-audit-round-7-2026-12-13.md) at PR #40 revision `6a6aa4fa`.

## Teardown verdict

**The test assumed a stronger ordering than the API guarantees.** A native write succeeds when the writer admits all bytes locally. The receiver initiating close and the writer observing that close are separate events. The test treated one second without progress as proof that no write could finish between those events.

Six 256 KiB stream caps total 1.5 MiB. The default 2 MiB session budget allocates 1 MiB to sends. A writer can wait for shared capacity with room in its own queue. In the native driver, `close_session` stops pending streams with WT_SESSION_GONE before issuing the session close command. When their bridges release reservations, other streams can admit more data. A stop on one stream does not close its siblings. The native write path checks the local lifecycle before and after reservation and after enqueue. See [driver](../vendor/wtransport-fork/wtransport/src/driver/mod.rs), [write admission](../crates/native/src/client_stream/write_admit.rs) and [the contract](SPEC.md).

### Reproduction

The forward trace in round 7 covered a native Node client closing. For the reverse direction a native portable server closed its session with a native W3C writer client. The instrumented trials used isolated processes and the original smaller write setup. The staggered schedule started the four unread writers first, then the buffered bidi and uni writers at 150 and 220 ms. All six were quiet before close. Only the writer's session cap changed between columns.

| Reverse schedule | 2 MiB session | 4 MiB session |
| --- | --- | --- |
| Ordinary start | 4 failures in 1,200 trials, 1,196 trials with new grants after close initiation | 100 passes, zero new grants |
| Staggered start | 60 failures in 60 trials, both buffered writes resolved every time | 60 passes, zero new grants |

In all 64 failing trials a pending stream stop preceded release, a new grant and successful local admission before the client observed session end. No fresh stream credit arrived between close initiation and those admissions. In staggered trial 0, the server initiated close at time zero. A stop arrived at 284 microseconds, the first release at 297 and the first new grant at 345. Both buffered writes were admitted by 837 microseconds. The first client end marker came at 27,112 microseconds. These are local event times. Admission cannot establish application delivery. The original uninstrumented failure has no recoverable timestamp trace.

### Fix and falsification

The new [Rust regression](../crates/native/src/client_stream/write_admit_tests.rs) parks a partially admitted write behind a sibling's reservation. It forces both orders without depending on network timing. Releasing capacity and awaiting admission before local close succeeds. Marking the local lifecycle closed before releasing capacity gives E_SESSION_CLOSED. Both paths drain their chunks and finish with an empty wait line and zero global and session send bytes. Reversing either setup independently failed the corresponding assertion.

The [integration suite](../packages/webtransport/test/cross-engine/session-end-sends-no-stop.test.ts) retains default-budget 2 MiB stress writes. Dedicated 256 KiB tests in both directions give only the writer enough shared capacity for all six stream caps. Both passed 15 fresh runs each. Substituting a successful buffered bidi outcome or E_STOP_SENDING with stream code zero failed the new reverse check. Neither the transport nor any production limit changed.

## The 13 macOS skips

| Count | Reason | Coverage |
| --- | --- | --- |
| 2 | Windows process-tree cleanup and refusal of unsupported reusePort | Windows matrix. The two Windows-only assertions also have round 7 mutation evidence. |
| 2 | Linux missing steering map and reuse-port group round trip | Linux matrix. These tests require Linux socket semantics. |
| 7 | The pacer reads process configuration once | The ordinary process tests the unpaced contract. A new Linux step runs the scheduled cases in a separate process at 30,000 packets/s and clump 32. All seven passed locally. |
| 2 | connectWasm rejects the entire rateLimits option | Both payloads now run and require E_INVALID_ARGUMENT naming the parent. Server tests still require the nested path. Restoring the nested expectation failed both client cases. |

Eleven skips remain appropriate on a default macOS process. Forcing platform checks or switching the pacer after initialization would test the wrong environment.

## Shutdown log todo

The old equality assertion failed when explicitly executed. Native shutdown sent 3993 and E_SERVER_CLOSING with one informational log event. WASM shutdown sent 0 and `endpoint closed` with no such event. Both behaviors are specified in the [parity matrix](PARITY_MATRIX.md). The replacement waits for the actual client close and asserts both exact pairs and log sequences. Changing either code or either log expectation failed independently. Shared scenarios still require equality. This closes the missing test coverage while retaining the documented difference.

Local evidence is under `.release-evidence/branch-audit-6a6aa4fa/round8/`. The trials directory includes the probe patch, per-process records, aggregate script, order inversions and negative controls. These observations distinguish the two event orders in question. They cannot exclude every possible schedule or unrelated defect.

## Coverage follow-up

The [coverage job](https://github.com/vmeansdev/webtransport-bun/actions/runs/49108648998/job/151063068275) found two additional failures. Both passed in isolation. The first failures still counted.

- Parked datagrams arrived as 1, 2, 3, 4 and tag 5 was refused. Native Promise callbacks ran as 1, 2, 4, 3. The send line orders transmission. JavaScript callback timing is independent. The test now checks the exact refusal and zero completions before releasing capacity, all four successful identities afterward, and the original receive order. Reversing completion bookkeeping passed. Reversing receives, inserting early success or changing the refused tag failed.
- In the immediate-close test the accepted stream already had E_STOP_SENDING with code 0 **before** the server called close. The fixture had released its reference to the initiating peer. Forced collection confirmed that the native peer readable was collectible. The revised helper holds it through both write phases. The peer survived forced collection on both engines. Deliberately cancelling it before acceptance and allowing the stop to arrive failed the test with E_STOP_SENDING. Collection alone did not reproduce the hosted stop, so the exact trigger of this separate incident remains unconfirmed.

[Round 9](GA-1.0.0-test-audit-round-9-2026-12-13.md) adds the controlled stream lifetime reproduction and contract review.
