# Reproducing the capacity campaign

This directory indexes historical inputs. No current 1.0.0 capacity baseline has been qualified. A recovered probe revision identifies a source snapshot. It does not identify a measured binary unless a run record ties them together.

## Recover the sources

Run from the product checkout with full history. Supply the October 29 offload, the separate Git object database containing the probe branches, and a new directory outside tracked files.

```sh
bun tools/capacity/recover.ts "$OFFLOAD" "$PROBE_GIT" .release-evidence/qualification-sources
bun test scripts/check-capacity.test.ts
```

The command checks the manifest, all 1,916 file hashes and corresponding blobs at `0f8caa0d`. It then verifies and exports the [registration and conductor references](sources.json) as text. It never executes old code. The offload only contains tracked files. The probe database supplies additional conductors absent from that offload. Restore each probe's full dependency tree in isolation before attempting a run. Recheck the generator, transport fork, toolchain, hardware and registration against original run stamps. In particular, the paced source contains the earlier G10 registration, which cannot grade the paced replacement.

## Qualification contract

Keep historical configuration, unchanged shipping defaults and separately justified application settings distinct. Freeze the exact clean product revision, binary and methodology hashes, network and machine manifests, effective settings, workloads and controls before collecting measurements. Preserve failures, host observations, independently measured traffic and immutable raw outputs. A changed implementation or method requires new evidence. Never provision resources from archived scripts.

Use the [scenario table](../../docs/CAPACITY.md) for historical placement. Preserve all original clauses and repeat aggregation within each scoring unit. Compare at least five independent pairs with reversed ordering and two held-out confirmations. Report all observations, variability and uncertainty at the run level. The [comparison helper](comparison.ts) only compares two externally validated units. It checks matching identifiers and offer floors and reports candidate minus reference. It trusts caller-supplied scores and digests. It cannot certify raw evidence, decide whether higher is better or issue a release verdict.

| Family | Required comparisons and missing proof |
|---|---|
| G1 | Reproduce the staggered ladder on one Linux host. The August 19 dispatch at `10c5cccb` maps to `a8738f14` and reports 2.945 ms p99. The later 2.576 ms result needs its own stamp. Compare both products under both telemetry and mixed stress on matched hardware within each workload. |
| G2–G4 | Keep the two-host action-game floor separate from echo RTT. Check camera offloads and socket errors, then publisher-to-subscriber delivery and forwarding rate separately. |
| G5–G7 | Grade experimental and shipped batching separately. Preserve the historical ungraded G5 control. Reproduce the G6 single-process miss, sharded steady, raid and reconnect cells and 50k boundary. Isolate real JS processing from the campaign reflector. Require exact bulk and small-write G7 results. |
| G8–G9 | Keep voice, video and mutual room configurations separate, including heap settings. Recheck churn with the base population active and measure cleanup. |
| G10 | Retain the original 10k × 20 Hz diagnostic. Run paced 5k × 5 Hz independently. Arrival spread requires valid clock evidence. |
| G11 | Score RPC and duplex tunnels separately, including the home-rig miss and eight-vCPU result. Keep cross-direction coupling diagnostic. |

Require every positive scoring unit to pass. Retain historical misses as boundary comparisons. Investigate changed outcomes. A reproduced miss cannot support a positive capacity claim. Missing registrations, machine or binary identity, required measurements or comparability leave the affected claim open. Major release qualification also requires the independent mixed stress gate and full nonpublishing rehearsal.
