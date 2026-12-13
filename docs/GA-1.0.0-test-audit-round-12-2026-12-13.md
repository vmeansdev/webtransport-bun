# 1.0.0 test audit, round 12

Checkpoint on PR #40 through `ee813c72`, 2026-12-13. The broader review remains open.
This records branch testing only. It grants no frozen-candidate evidence or memory exception.

## Round-two findings

- Isolated parallel 0-RTT fixtures by server owner and TLS cache. Three failures in 100 shared runs became zero in 100 isolated runs. Owner isolation alone also passed 100 runs, so the specific contributor remains uncertain.
- Corrected the loader fixture's literal type and used an ephemeral bound metrics port.
- Checked CONNECT event and state changes for duplicate success, late rejection, stale deadlines and unknown or closed handles. The old stream-data test sent a stream-count capsule.
- Checked session Promise accounting with syntax-tree inspection of 17 methods and five helpers, including a bypass control.
- Required the peer reset code and split majority-delivery checks with distinct payloads from routing checks.
- Held 1,024 real sinks across 11 clients. The next open had to report E_SINK_LIMIT, a released slot had to reopen and teardown had to restore zero.

## Additional findings and fixes

Exclusive file creation failures could remove another writer's file. Cleanup now requires ownership.
A blocked IndexedDB open could deliver a connection after rejection. Late success now closes that connection.
Chromium, Firefox and WebKit exercised concurrent take and retry using a forced version upgrade to induce blocking.
The normal host requests version one. The experiment does not establish how frequently blocking occurs in deployment.

The child runner could hang draining pipes before enforcing its deadline. Read-group startup rejection now has owner-release checks.
Read-ahead tests could observe a prior 100-byte charge alongside the next 300 bytes. Both counters must settle before the second send. All 100 repeats passed.

Additional checks cover TLS cache capacity and isolation, UDP diagnostics before repeated unregister,
QPACK zero and omission, optional metrics, WASM mirrored charges, idle warnings, owner retention,
directional counters and first-abandonment warnings. Internal zero idle retains the pinned transport's
30-second default. The public minimum remains 1,000 ms.

## Evidence and limits

- The package coverage run at `e1fafef3` passed 3,408 tests across 279 files. Mapping the original 636 lines to that run found 461 hits and 175 unresolved lines. Moved or missing lines need review before any exclusion.
- The assertion inventory at `ee813c72` contained 11,811 sites. Review covered 531 retained and 340 new or rewritten sites. Another 10,782 require semantic comparison and 158 require helper context. Twenty baseline expressions were superseded.
- At the replay checkpoint, 661 of 967 historical mutations had an observed failure, including 112 of 202 prior survivors. There were 206 green, 51 unreached, 30 timed out, 18 excluded and one unattributed. A failure alone does not establish causality. Replays span multiple revisions and environments. Five final isolated native inversions each failed their intended test after a passing control.
- These are interim counts. Green replays need equivalence or test-gap analysis. Platform-specific and unsafe cases remain separate. The Linux cold-start limit remains 13.1 MiB.

## Follow-up checkpoint

The reflector now has a full-registry test at and just beyond the hint TTL.
Its FIFO test has a finite deadline. Further tests exercise WASM callback ownership,
session identity, malformed mirror targets and invalid ring sizes. All six targeted
TypeScript inversions failed with passing controls. The parallel native parity rig
could select an occupied UDP port. Holding that port reproduced the startup failure.
An OS-assigned port passed the same control and the full 3,411-test run at
`8ca7057b`. This brought historical coverage to 469 hits and 167 unresolved lines.

The runtime warning test uses isolated module instances with simulated versions.
It passed under Bun 1.3.14 and 1.4.5 and detected six inversions. Including that
test, 1,093 of 11,831 assertion sites have a recorded comparison. The outstanding
10,738 include 158 requiring helper context.

The updated replay breakdown is 671 observed failures, 196 green, 51 unreached,
30 timeouts, 18 excluded and one unattributed. Of 202 original survivors, 116
had observed failures. Two timeouts were traced to inverted conditions that
prevented key allocation and scheduler queue removal. Both clean controls
passed with the same diagnostic loop guard. They remain in the timeout count
because the guard was specific to the investigation.
