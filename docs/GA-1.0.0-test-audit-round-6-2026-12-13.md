# 1.0.0 test audit, round 6 — 2026-12-13

The baseline was PR #40 at `ee76eb8760a4fd964c508ce08cf281033cfab136`. This round follows the [round 5 findings and repairs](GA-1.0.0-test-audit-round-5-2026-12-13.md). The initial pass found two test defects. The full suite and hosted checks exposed two additional setup problems, described below. The repairs affect tests and their fixtures only.

## Findings and repairs

**P2 — Real WASM host-token callbacks hid failures.** In `wasm-limits-real-wasm.test.ts`, inverting the server echo's send result or the client's second token release still produced a passing test. The operations had already happened when the callback swallowed the assertion error. Inverting the server release instead prevented the echo and failed a later check.

The awaited test now checks the callback records after each packet, both accepted sends, refusal while full, double release, and both endpoints' final budgets. The unmodified case passed. Flipping each of three recorded results after the real operation, dropping a release record, reversing the two accepted-send expectations and changing the expected server token count failed separately. Each of the 22 matcher inversions in the repaired case failed too.

**P2 — Browser stats accepted a null dictionary.** In `interop-expanded.pw.ts`, the property could exist with a null value. Both the fallback and `Object.keys` produced arrays, so the array check passed. The installed Chromium also passed without checking stats when the method was absent.

The browser test now bounds the call, closes the connection in cleanup and explicitly skips an unavailable method. It checks the returned datagram value directly for a non-null, non-array object. The Playwright fixture accepted an empty dictionary and rejected null, missing, numeric and array values individually. All three new Bun matcher inversions failed. Native Chromium reported one skip. The fixture establishes the check's behavior, leaving real browser stats support unverified.

## Inventory and method

The local ledger contains 11,049 distinct baseline source sites. A site shared by many generated cases counts once. The probes ran in an isolated checkout with clean or instrumented passing controls. The usual TypeScript probe threw immediately before calling `expect`. The usual Rust probe panicked after the original assertion. A test failure with the selected marker counted as detected. Timeouts, skipped cases and compilation failures were investigated separately. The compile-time Rust assertion was deliberately inverted and produced E0080 at its own line.

| Baseline family | Sites | Outcome |
| --- | ---: | --- |
| Direct TypeScript `expect` calls | 5,567 | 5,538 ordinary or targeted detections, 17 fixture detections, 7 unexpected successes rejected, 1 indirect failure, 2 surviving inversions, 2 Windows gaps |
| Rust `assert!`, `assert_eq!`, `assert_ne!` under crates | 5,469 | 5,460 runtime detections, 3 forced polling schedules, 1 unexpected write success rejected, 1 compile-time detection, 4 privileged Linux gaps |
| WASM error sweep debug assertions | 2 | Both detected with debug assertions enabled in the optimized standalone sweep |
| Python CodeQL checker exception contexts | 11 | Each rejected an incorrect exception class |

The 17 TypeScript fixtures cover seven dormant WASM-only registrations, two buffered reads, three alternate close paths, two smaller socket-buffer requests and three browser branches. The browser stats pair detected injected throws but accepted the null payload. That distinction is why a forced failure alone cannot establish that the expected value is correct. The seven unexpected-success probes bypassed the operations expected to reject and exercised their failure guards. The Rust schedule controls delayed progress by one poll. The ignored WASM error sweep was run separately across the full 32-bit input range.

## Open coverage

- Windows-only `native-reuse-port.test.ts` refusal and `internal-package-artifact.test.ts` process-tree timing still need Windows mutation runs.
- Four assertions in `live_sockarray_insert_and_noexist_refusal` require a privileged Linux runner with the appropriate BPF filesystem. The ordinary Linux run did not exercise them.
- The inventory covers the named syntactic forms in first-party test sources and helpers. It does not enumerate every possible behavior mutation, generated input, implicit failure through a helper or runtime combination. A normal hosted pass cannot close the six missing mutation results.
- The optional standalone interop TypeScript project reported 89 diagnostics on both revisions, identical after normalizing line locations. The root typecheck excludes that project.

The evidence is branch-local. No frozen-candidate claim or memory threshold changed.

## Supplemental matcher inversions

A second pass toggled matcher negation at 5,558 of the 5,567 TypeScript sites. Seven failure-only guards were tested by forcing the operation to succeed instead. Two Windows sites remain unrun. Of the 5,558 inversions, 5,544 failed the test process, including all 82 Playwright sites with the fixture qualifications above. The other 14 were investigated individually.

- Two were the WASM callback results repaired above.
- Twelve were positive `toThrow` checks using asymmetric expectations in native 0-RTT, WASM limits, certificate handling and server-session parity. Bun 1.4.5 passed both the positive and negated forms for matching exceptions, including in an isolated reproduction. At every site, substituting a bogus expected code failed and replacing the operation with a nonthrowing function failed. The original positive assertions were retained. Negation alone is an unreliable mutation for this matcher on this runtime.

## Full-suite follow-up

**P2 — A blocked-write helper could return a completed write.** The original package run recorded 3,198 passes, 13 skips, one todo and one failure. Two buffered writes resolved in the native Node receiver and native server case. Independently, a controlled writer that completed at 1,100 ms was returned as blocked when another writer's separate quiet interval expired at about 1,300 ms. The shared helper now refills progressing writers until all outstanding writes share a one-second quiet interval. It bounds setup at 15 seconds and 100 MiB per writer. The stale implementation failed the staggered regression. Both regression tests passed on Bun 1.3.14 and 1.4.5.

**Open boundary behavior.** The corrected helper alone did not eliminate the native failure. With six streams, 256 KiB writes and the default window, two of 50 trials recorded successful completion after local close initiation. With 64 KiB and 128 KiB receive windows the counts were 15 and 10 respectively. These observations cannot order write admission against receipt of the close at the remote peer. The case now uses 2 MiB writes to keep the peer blocked through teardown. All 50 trials with that input passed. Only this combination uses the larger input. All six promises still have to reject with `E_SESSION_CLOSED` and no stream code. Injecting either a resolved outcome or `E_STOP_SENDING` failed the case. This change does not establish a production fix for the smaller-write race.

**P2 — Installed-browser reset setup depended on unreliable delivery.** The [Firefox job](https://github.com/vmeansdev/webtransport-bun/actions/runs/49050009649/job/150878172235) showed a session opening and a five-second timeout with no reset command logged by the server. Where delivery failed remains unknown. Installed browsers now send each marked command on a reliable uni stream. The server acts at FIN and the client waits for the target stream before firing the reset. The original datagram route and datagram tests remain. Local Firefox passed all nine checks with code 211 and failed only the reset check with a substituted code of 212. Chromium passed all eight WASM interop checks.

## Follow-up

[Round 7](GA-1.0.0-test-audit-round-7-2026-12-13.md) covers the six outstanding platform sites, smaller-write trace, standalone typecheck and focused mutation replays.
