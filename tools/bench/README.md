# Benchmark scripts

All of them run in-process against the native addon (`bun run build:native`
first). None of them is a latency gate; see `docs/BENCHMARK_BASELINES.md` for
how regressions are judged.

| Command | Script | What it reports |
|---|---|---|
| `bun run bench:handshake` | `handshake-latency.ts` | handshake p50/p95/p99 and close-latency p99 (JSON line); fails if any handshake fails |
| `bun run bench:stream` | `stream-throughput.ts` | bidi echo throughput in MB/s (JSON line) |
| `bun run bench:datagram` | `datagram-throughput.ts` | datagram throughput, loss ratio, event-loop delay, CPU user time, peak RSS |
| `bun run bench:baseline` | `baseline.ts` | the three above in one machine-readable summary |
| `bun run bench:regress` | `bench-regress.ts` (`bench-lib.ts`) | repeated runs with 95% confidence intervals, compared against `approved-baselines.json`; writes `.release-evidence/bench/bench-regress-artifact.json`. Fails while no baseline is approved |
| `bun tools/bench/stream-bulk.ts` | `stream-bulk.ts` (`stream-rig.ts`) | bulk stream lanes on both engines: one stream writing 256 KiB or 100 KiB writes back to back, and 64 streams × 256 KiB; 3 warmups and 15 interleaved rounds with CI95, recorded in `stream-bulk-results.json` |
| `STREAM_FAIRNESS_RUN=1 bun tools/bench/stream-fairness.ts` | `stream-fairness.ts` (`stream-rig.ts`) | concurrent stream writes on both engines through a rate-capped loopback path: per-write outcome, time to first admission, longest gap; recorded in `stream-fairness-results.json` |
| `STREAM_FAIRNESS_RUN=1 bun tools/bench/stream-fairness-server.ts` | `stream-fairness-server.ts` (`stream-rig.ts`) | one native server writing to several sessions that compete for a small global send half, one of them with a peer that reads nothing: parked writes' outcomes and longest gap; recorded in `stream-fairness-server-results.json` |
| `bun run bench:h7-floor` | `datagram-delivery-floor.ts` | the JavaScript-side ceiling of batched datagram delivery (H7 evidence; `docs/TESTPLAN.md`) |
| `bun run bench:h7-e2e-probe` | `datagram-batch-e2e-probe.ts` | batched vs unbatched delivery through the real addon receive path |

`mirror-send/` holds the `sendDatagramMirror` fan-out benchmark, its design
notes and recorded runs (`mirror-send/RUNS.md`).
