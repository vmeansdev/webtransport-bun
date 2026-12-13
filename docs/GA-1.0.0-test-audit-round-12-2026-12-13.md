# 1.0.0 test audit, round 12

PR #40, 2026-12-13. This records branch testing only. It grants no
frozen-candidate evidence or memory exception. The 13.1 MiB cap is unchanged.

## Round 3 report and follow-up checks

The external report examined `80b3af72`. Both remaining concerns reproduced.

- Client datagram reads entered a separate executor. Both read wrappers now
  await the receive state directly on the N-API executor. Connection drain
  retains its separate lifecycle dispatch. The source gate checks the client
  entry points and delegates as well as the server. Restoring either hop
  independently fails the gate. This establishes scheduling behavior without
  making a throughput claim.
- The server spawn-site count was a lexical check. It now has a narrower
  name and an independent syntax-tree check inventories synchronous methods
  too. An unexpected method returning a type alias fails classification.
  Controls cover receiver, annotation, helper selection and nested dispatch.

The late CONNECT, distinct datagram majority and RESET_STREAM checks remain
in place. A live sink test verifies the 1,025th refusal and permit recovery.
The previous specification lacked the sink prefix guarantee attributed to
it. The revised contract and test allow diagnostic text after the complete
token. A different code, a prefixed message and a longer code all failed.
The cold Cargo bootstrap now has a 600-second limit and a separate
605-second hook budget. A shared build lock alone is insufficient evidence
of a product race.

Additional probes found unread bytes available after Node stream destruction.
With no read in flight, both native receive surfaces discard those bytes
without emitting them. The buffered FIN and listener cases passed on Bun,
Node and Deno. The pending-read path remains separate. Two Rust write tests
also mistook byte reservation for completed channel delivery. They now wait
for the actual chunks before verifying sizes.

The 16 supplemental checks retain their original smoke-test limits. Added
controls exercise deterministic pacing, compiled Linux socket dispatch,
receiver send attempts, shutdown without peer acknowledgements, exposure
of hidden peer error fields, option inventory completeness, cumulative
admission counts, refusal deltas and actual SNI rejection. The dispatch
fixture checks 605 packets for each of 4 and 24 sockets. The final gate
results and mutation classifications belong to the exact revision run.

## Follow-up through `c8c33e8d`

Six reviewers reopened the full 11,836-site baseline. The current inventory
has 13,291 static assertion sites. Of these, 10,306 map one-to-one to
unchanged baseline expressions and 2,985 need separate judgments. Counts
refer to source sites. A parameterized site can run more than once.
The earlier checkpoints below describe previous revisions.

- The native read-group stress test assumed concurrent stream upgrades
  completed in opening order. Six concurrent controls reproduced failures
  with intact data. Match each body to its own header and still require
  all six distinct streams in a single crossing. Thirty repeats passed.
- WASM pooling could read a different trust policy after validation.
  Capture inputs once, including nested limits and pin entries. A pooled
  pin is forbidden, so the former pool-key branch was removed. Its
  historical mutant is obsolete and must not count as a kill.
- Injected WASM conversion exceptions stalled a waiting reader. Enqueue
  refusal and cancellation could also retain a live hook and payload
  reservation. The first test masked this by manually flushing all hooks.
  The revised test measures each release before session close and keeps an
  unrelated hook live. Eleven recovery cases passed and six isolated
  mutations failed between green controls. Reachability of the injected
  exceptions through ordinary public inputs remains unproven.
- The four platform-specific guard inversions failed at their intended
  assertions on [Windows and Linux](https://github.com/vmeansdev/webtransport-bun/actions/runs/49149456185).
  The temporary workflow was removed. The six remaining coverage shards
  classify 147 historical lines, including child-process execution,
  unsupported inputs and one deleted branch.

A failure elsewhere in a suite is insufficient mutation evidence. An
unrelated stream failure initially hid a surviving diagnostic change.
The dedicated panic test now checks the message with diagnostics enabled
and disabled. Watchdog expirations and unsafe substitutions remain separate
from assertion failures. Passing PR checks alone cannot freeze a release.

## Individual review restarted on 2026-12-13

The earlier counts below describe historical comparisons. Some relied on
one rationale for several assertions. Those comparisons do not establish
individual correctness. All 11,836 sites at `5e3e2004` were reopened and
split by file among six reviewers. Each judgment requires its own reference,
rationale and verdict. New and rewritten assertions need separate review.

At the checkpoint through `285da8ad`, 7,346 baseline judgments were recorded
and 4,490 remained pending. A recorded finding does not count as a fix.
Coverage and mutation results below are also historical. Neither a line hit
nor a failing mutant alone proves that an assertion checks the right thing.

### Confirmed regressions and verification

- Native finish acknowledgement loss could erase the original peer stop
  code. The rebuilt addon preserved it in 8,000 repeated stop operations.
  Concurrent rate bucket creation could overrun the table or admit a key
  twice. The revised path passed 100 repeats of each concurrency regression.
- The pacer evicted recent marks at counter wrap. The test now compares
  the surviving 64 entries. The WASM HTTP/3 tests now distinguish duplicate
  SETTINGS, malformed settings and incomplete input.
- Buffer views shared writable bytes across QUIC-LB decoding, reflection,
  relays and UDP adapters. Offset-view regressions caught those aliases.
  Memory tickets also shared storage. Chromium, Firefox and WebKit all
  persisted modified ticket bytes when IndexedDB opened asynchronously.
  All three stored the original bytes after the correction.
- A prefix-rate test assumed a burst never refilled. A 200 ms delay
  reproduced nine admissions instead of eight. At a fixed instant the
  corrected test requires eight admissions and sixteen refusals.
- The release proof checker accepted disabled packet loss under the
  registered name. It now verifies the complete profile and requires
  integer counters for the registered impairment and forwarded packets.
  All 63 proof tests passed. Interop certificate checks now reject prefix
  impostors, future certificates and mismatched private keys.
- Corrected fixtures that allowed a connection to establish before testing
  an early FIN, treated a timeout as a reset, or returned success without
  loading the required native backend. A short game scenario also leaked a
  delayed interval. Controlled short and normal runs now leave zero timers
  and zero sends after return.

The [hosted test workflow](https://github.com/vmeansdev/webtransport-bun/actions/runs/49143242012)
passed at `7ab04ad4`. Later changes need their own hosted checks. The local
coverage checkpoint hit 481 of 636 historical lines, leaving 155 open.
This audit does not bind a frozen candidate or change the 13.1 MiB cap.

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
