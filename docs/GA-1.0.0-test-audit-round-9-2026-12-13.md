# 1.0.0 test audit, round 9 — 2026-12-13

The baseline was PR #40 at `f7d3d430`. The [register](TEST_CONTRACTS.md) links 395 suites and helpers to 77 named obligations. It includes internal invariants, tooling and test helpers. These are suite-level links. The [site index command](TESTPLAN.md) locates static assertions but cannot determine the correct answer to each one. An independently reviewed expectation for every generated case and a repository-wide branch mutation score remain open.

## Confirmed defects

- **Order conversion.** The previous implementation checked primitive BigInt and then called Number. Object coercion could still produce a BigInt that Number accepted. Unary plus performs [Web IDL numeric conversion](https://webidl.spec.whatwg.org/#abstract-opdef-converttoint) without that exception. Tests failed before repair for the helper and both client facades. They cover stream creation and datagram writers.
- **Deadline cleanup.** A pre-aborted signal won without observing the already-started operation. Its later rejection escaped. The helper now observes that failure, preserves the abort reason and starts no timer. This is an internal helper defect. The stream-open caller did not pass a signal.
- **Circular expected values.** Changing either onSession wire constant left all 18 original focused tests green. The peer and server now independently require 0 and E_INTERNAL. Log checks capture the live session ID and peer in the callback because the WASM peer address can disappear after teardown.
- **Optimized sweep.** The ignored exhaustive application-code test compiled away its interior assertions. Mapping 1234567 to its predecessor passed the original optimized sweep. The same change now fails monotonicity. The unmodified module passed all 4294967296 inputs including inverse mapping with debug assertions off. The sweep remains opt-in. See [protocol scope](WASM_PROTOCOL_SCOPE.md).

## Native stream lifetime

The old fixture released the client object while relying on its receive half. Forced collection alone still allowed the first write to win in eight of eight trials per fixture. A diagnostic build paused admission for 12 ms after starting the lazy write bridge. In ten of ten old-fixture trials the delivered client handle dropped, the peer was unreachable and the writer observed raw stop 0 before local close. The retained fixture passed ten of ten. Explicit cancellation failed ten of ten with wire code 91141958510811, the remapping of application code zero.

This reproduces a fixture lifetime error. Dropping the native receive half can stop its peer. The historical hosted run lacked a native trace, so the exact historical schedule remains unknown. The committed test forces collection and holds the peer through both write phases. No production delay or tracing was retained.

## Production mutations

Each row counts individual production changes tested against selected suites. The initial focused commands left 51 changes undetected. The final replay used passing unmodified controls. Counts include behavioral failures only. The conversion mutant was adapted to restore Number after the fix. The optimized remap counterexample above is separate.

| Scope | Tried | Detected | Discriminating checks |
|---|---:|---:|---|
| Scheduler and conversion | 11 | 11 | Coercion, signs, ties, group removal, rejection and two consecutive priority batches |
| Idle activity | 11 | 11 | Threshold equality, nested ownership, repeat close and disabled warnings |
| Pacing | 9 | 9 | Both endpoints and fractions for each field |
| Callback failure | 7 | 7 | Wire literals, log level and metadata, non-Error rejection |
| Close info | 10 | 10 | Strict keys, unsigned bounds, empty facade dictionary and three-byte UTF-8 characters |
| Limit ranges | 18 | 18 | Field floors, ceilings, unsafe and non-finite numbers |
| Plain records | 3 | 3 | Null, null prototype and class instances |
| Native send line | 12 | 12 | All six three-ticket cancellation orders, checked overflow, two registered waiters and exact byte returns |
| WASM general varints | 14 | 13 | [RFC 9000 vectors](https://www.rfc-editor.org/rfc/rfc9000.html#section-16), short prefixes, nonminimal forms and trailing bytes |

The surviving varint substitution reads zero when the first byte is absent. Only the empty slice changes that read. Zero specifies width one, so the next length check still returns None. Every nonempty slice reads its original byte. This change is equivalent for the decoder's return value.

Removing the scheduler running guard initially appeared harmless. With two submissions around a queued microtask, a redundant drain can start the next low-priority job before a previously scheduled higher-priority submission. A deterministic test now distinguishes those start orders.

## Supplemental coverage checks

The largest uncovered line groups in the local package report were datagram
diagnostics, stream crossings and the TypeScript sink writer. Some diagnostic
paths already ran in subprocesses outside the parent coverage report.
The new tests load isolated instances and verify partial consumption, EOF,
reset windows and fallback reads. The sink tests decode the shared buffer
using independent offsets from the [layout](RFC_STREAM_SINK.md).

All three additional faults were detected. Incrementing the first lost
offset and counting a terminal crossing as data failed immediately. Dividing
by delivered items instead of attempted reads survived the first test
because both counts were three at EOF. A new checkpoint before EOF requires
a mean of 5/2 with three delivered items and two read attempts.

## Verification scope

Run the package suite, tooling tests and Rust gates in [TESTPLAN](TESTPLAN.md), plus the separate WASM manifest and explicit sweep. Run `bun scripts/check-test-contracts.ts --json` to inspect memberships and locations. Hosted gates apply to their own revision. This round does not bind a frozen release candidate or change the 13.1 MiB Linux cold-start limit.

[Round 10](GA-1.0.0-test-audit-round-10-2026-12-13.md) records the follow-up assertion, mutation and uncovered-line review.
