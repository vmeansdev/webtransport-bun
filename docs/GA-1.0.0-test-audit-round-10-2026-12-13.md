# 1.0.0 test audit, round 10 — 2026-12-13

**Open.** This round compares PR #40 at `74791f16` with the tests through
`61c9b0cd`. No production code or release threshold changed. The Architect and
Critic reviewed the plan in sequence and subsequently reviewed the changes.

## Which expectations changed?

* The H7 test constructed its samples with the benchmark's own constants.
  Of five independent changes, only the speedup change broke the original
  focused suites. With [TESTPLAN](TESTPLAN.md) as the reference, the tests
  now catch 49,999 instead of 50,000 items/s, 1.99 instead of 2 times,
  eight instead of seven samples, zero warmup instead of one second and
  1,999 instead of 2,000 ms of measurement. The clean control passed 58 tests.
* Re-encoding an event could reproduce the same mistake. Both languages
  now check fixed [wire examples](WASM_PROTOCOL_SCOPE.md#internal-v4-event-fixtures).
  Inverting bidirectionality or FIN failed the Rust fixture. Decoder checks
  cover mandatory truncation, optional trailing fields and UTF-8 byte lengths.
* The [histogram](METRICS.md) test records each finite bound and one
  nanosecond above it. The last finite bucket contains 23 samples while the
  total contains 24. Inverting the inclusive comparison fails the test.
* [New obligations](TEST_CONTRACTS.md) cover adapter forwarding, stream
  disposal, native diagnostics, Direct Sockets, frame splits, endpoint
  settings, pacer arguments and ticket files. The symlink checks run on POSIX.
  The Direct Sockets fixture controls a simulated host.

## Assertion review

Running `bun scripts/check-test-contracts.ts --json` on tracked files found
11,230 baseline assertion sites and 11,431 after the changes. The review
ledger distinguishes sites by file, line and ordinal. It records focused
comparisons for 69 sites across framing, adapters, wire events, settings,
histograms and H7. Of the rest, 163 require caller or helper context and
11,199 still require individual semantic review. Some comparisons formalize
previously implicit behavior. Their new written requirements are not
independent historical evidence. A single site can cover many generated
cases. The register cannot establish completeness of input partitions.

## Production mutations at review

The census covers TypeScript if and conditional expressions under the package
source tree and ordinary Rust if conditions under native and WASM source
trees. It excludes Rust pattern conditions and identified test code. It does
not include all operators, macro expansions, host configurations or crates.
The Rust parser reported errors in native_memory.rs, so its discovery there
is provisional. Each selected fault inverts one condition. The harness
tracks activation, gates groups on controls and retries selected cases with
focused tests. An initial native-session control exceeded its process limit.
A longer control passed. This table freezes observations during review,
before the last redundant module replays completed.

| Observation | TypeScript | Rust |
| --- | ---: | ---: |
| Trigger and test failure observed | 632 | 655 |
| Trigger observed and tests passed | 172 | 64 |
| Unreached or no addressable test trace | 480 | 136 |
| Process or test timeout | 90 | 24 |
| Failure without attribution | 0 | 6 |
| Crash | 0 | 1 |
| Excluded from execution | 0 | 18 |
| Total conditions | 1,374 | 904 |

Repeated observations count once. A triggered failure takes precedence over
a pass in a narrower suite. These are screening results. A failure still needs
causal review before counting it as a confirmed detection. Timeouts, crashes
and missing traces receive no detection credit. The Rust exclusions were
17 conditions in the native sink ring files and one WASM handle condition.
Review these separately before changing bounds or ownership checks.
The five benchmark substitutions above are separate from this census.

## Coverage of the original 636 lines

The six-worker package pool passed 3,346 tests in 272 files. It used
`bun scripts/test-parallel.ts packages --workers 6 --coverage-dir <dir> --together packages/webtransport/test/wasm`.
The join checked source identity across all 79 baseline files and found
323 hits, 313 misses and zero absent lines. The following categories describe
the next investigation for each miss. They do not prove unreachability.

| Area | Misses |
| --- | ---: |
| Races, teardown, timing and lifetime | 146 |
| Injected faults, fixtures and diagnostics | 69 |
| Loader, host, filesystem, configuration, process and platform | 60 |
| Validation, adapters, defensive checks, boundaries and GC | 38 |

Start with pending reads during close, late feeder results and failed stream
handoffs. Check subprocess coverage separately for loader and exit paths.
Use platform-specific runs for Windows file operations. A hit alone cannot
establish the expected outcome. No release sign-off follows from this audit.

[Round 11](GA-1.0.0-test-audit-round-11-2026-12-13.md) follows up on these gaps and the separate deep test audit.
