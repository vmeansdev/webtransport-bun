# 1.0.0 Release Status

Canonical release truth: `docs/release-status.json`.

Package version: committed base `1.0.0`; published versions are stamped
from the release tag (`v1.0.0-rc.N` → `1.0.0-rc.N` on npm `next`, `v1.0.0` →
`1.0.0` on npm `latest`). No release candidate has reached npm so far. The
remote has the git tags `v1.0.0-rc.2`, `v1.0.0-rc.3`, `v1.0.0-rc.4` and
`v1.0.0-rc.5` (there is no `v1.0.0-rc.1` tag) and no `v1.0.0` tag; only
`v1.0.0-rc.5` has a GitHub release (a pre-release; checked 2026-12-12 with
`git ls-remote --tags origin 'v1.0.0*'` and `gh release list`). npm `latest` is
still the pre-1.0 `0.3.0`, and the 1.0 surface is published only under the
`canary` and `nightly` dist-tags by `.github/workflows/channels.yml`. No 1.0
release date is set.

**Coupled GA model:** `1.0.0` only when every `gaRequired: true` claim is
`passed` with commit-bound evidence and
`bun scripts/promote-release-status.ts` succeeds. `scale-10k-multisource` is
`gaRequired: false`.

## 1.0.0 is held for the generic core (2026-12-22)

1.0.0 will ship on a language-neutral Rust core with a stable C ABI, so no candidate is frozen
before phase 6 of [RFC_GENERIC_CORE.md](RFC_GENERIC_CORE.md). Release fixes still land on
`development`, and the canary and nightly channels keep publishing from it.

## Current state on 2026-12-13

`docs/release-status.json` is bound to no candidate (`candidate.commit: null`,
readiness `pending`) and every claim is `pending` with no evidence IDs.

At `659f9c4f`, ten fresh glibc Linux arm64 processes passed the unchanged
20-session cold-start cap of 13.1 MiB across Bun 1.3.14 and 1.4.5.
The hosted Ubuntu x64 PR run and all ten arm64 service-ready checks passed. The campaign ledger has 0 of 20 mandatory claims passed.
[12 December remediation audit](GA-1.0.0-remediation-audit-2026-12-12.md)

Why: all previously recorded evidence was bound to the pre-rewrite candidate
`875dfbfe…`, which no longer exists after the 2026-10 history rewrite (see
`docs/HISTORY_REWRITE_2026-10.md`), and was already stale (the branch had moved
967 commits past it). The evidence files themselves (`docs/release-evidence/`,
`.release-evidence/`, `.bench-evidence/`) were removed from the repository on
2026-10-29 together with the other measurement-campaign material and archived
outside it.

Evidence will be regenerated at the next frozen candidate and stored outside
the repository.

**Decision (2026-10-29, resolves the earlier open question):** release
evidence is stored as **GitHub Release assets of the candidate pre-release**
(the `vX.Y.Z-rc.N` tag of the frozen candidate), and the repository carries
only a committed checksum manifest, `docs/release-evidence-manifest.json`
(schema `docs/release-evidence-manifest.schema.json`). A separate evidence
repository was not chosen. `release-status.json` (schema version 2) claims
cite manifest entry ids; the in-status `evidence` list with repository paths
is retired and `scripts/check-doc-truth.ts` rejects it. Every entry binds an
asset name, size and sha256 (and the sha256 of each scrubbed file inside it)
to the candidate commit, its claim ids and its producer (workflow run or
`local`). Packaging runs the evidence-privacy scanner and refuses
credentials, environment dumps, logins/hostnames and host paths.
`bun scripts/release-evidence.ts verify` and
`bun scripts/promote-release-status.ts` download the assets and check them
against the manifest, check that the tag points to the candidate, and check
that every `gaRequired` claim has passing evidence bound to it. The flow is in
`docs/RELEASE_CHECKLIST.md` § Where release evidence lives.

Follow-on decisions (2026-10-30):

- The GA gate set is pinned in `docs/release-claims.json` (read from the
  candidate commit); `release-status.json` cannot add, drop or downgrade a
  gate. Every `passed` entry must carry the registered positive proof in its
  producer's own format.
- Promotion always verifies assets downloaded from the release, has no
  stale-candidate override, and writes a promotion lock (tag commit + asset
  sha256s) into the manifest. The pre-release must not be edited after
  promotion; `release-evidence-verify.yml` re-verifies daily and the stable
  release job's GA evidence gate refuses to release if anything changed.
- **The GA tag `v1.0.0` points at the candidate commit**, not at the
  evidence-record commit.
- rc tags publish to npm under the `next` dist-tag; stable tags under
  `latest`.
- Pre-releases, and the evidence attached to them, are public.
- Self-attaching evidence from `soak-long`, `iwa`, `fuzz`, `coverage` and
  `bench-bandwidth` runs is a later follow-up; until then their artifacts are
  pulled in with `release-evidence.ts fetch`.
- Evidence content is allowlisted per proof kind (declared files, strict
  schemas, typed strings, no opaque runs outside digest fields), and tool
  output is accepted only from the GitHub Actions producer the claim registry
  names for it (workflow file and its reviewed sha256, job, artifact name);
  `--local` is limited to the human review/no-change records. Every
  machine-checked claim has a CI producer: `fault-matrix` comes from
  `test.yml` / `fault-matrix`, and `supply-chain-provenance` from
  `supply-chain.yml`, dispatched on the rc tag after it is published (see
  docs/RELEASE_CHECKLIST.md).

**Decision (2026-10-30): the version comes from the tag.** The committed
`packages/webtransport/package.json` carries the base version (`1.0.0`). The
release workflow stamps the version from the pushed tag before building the
tarball (`scripts/stamp-version-from-tag.ts`): `v1.0.0-rc.N` builds
`1.0.0-rc.N` (npm `next`), `v1.0.0` on the same commit builds `1.0.0` (npm
`latest`). Any tag other than `v<base>` or `v<base>-<pre-release>` is refused
by the release build and by `publish.yml`, which also checks that the tarball
and its `candidate-identity.json` (which records tag, commit and
`packageVersion`) carry the stamped version. Evidence verification accepts the
rc tag and the GA tag on the same candidate commit. Tracked files under
`.release-evidence/` and `.bench-evidence/` stay refused by CI
(`scripts/check-tracked-hygiene.sh`).

### Pending (block promote)

Every `gaRequired: true` claim: `native-local-gates`, `c-api`, `c-api-threads`, `wasm-local-gates`,
`wasm-facade-parity`, `wasm-dynamic-qpack`, `wasm-multi-session`, `wasm-0rtt`,
`chromium-native-interop`, `chromium-wasm-interop`, `iwa-direct-sockets`,
`runtime-consumers`, `cross-platform-matrix`, `fault-matrix`, `coverage-gates`,
`fuzz-gates`, `package-artifact`, `supply-chain-provenance`, `soak-24h`,
`soak-72h`, `auto-review-zero-p0-p4`, `final-no-change-confirmation`.

#### Gate results on 12 December 2026

- `coverage-gates` checks line, function and branch coverage on the pinned Rust toolchain. The `development` push at `ace1dc6a` failed the Bun test for a timed-out portable stream write. The audit branch corrected the test, and its coverage dispatch at `a8e35150` passed. A later branch dispatch exposed a Linux descriptor-reuse test race. The [remediation audit](GA-1.0.0-remediation-audit-2026-12-12.md#findings-from-the-subsequent-branch-run) records that correction. [Development run](https://github.com/vmeansdev/webtransport-bun/actions/runs/48982331001) · [Audit branch run](https://github.com/vmeansdev/webtransport-bun/actions/runs/49021232469)
- `fuzz-gates` runs on Linux CI with a daily 03:00 UTC schedule. Its 12 December run passed. The audit branch also passed the stricter checks for the eight corpus runs and their public proof. [Scheduled run](https://github.com/vmeansdev/webtransport-bun/actions/runs/49005847603) · [Audit branch run](https://github.com/vmeansdev/webtransport-bun/actions/runs/49021232999)
- `iwa-direct-sockets` uses an installed, signed Isolated Web App under a virtual display on Ubuntu. The 12 December scheduled run passed in Playwright Chromium and Chrome Beta. The audit branch recorded successful certificate rotation in both channels. Both reports matched the SHA-256 of the downloaded signed bundle. [Branch proof](https://github.com/vmeansdev/webtransport-bun/actions/runs/49021232644) · [Scheduled run](https://github.com/vmeansdev/webtransport-bun/actions/runs/49015447455) · [Evidence requirements](RELEASE_CHECKLIST.md)
- These claims require evidence bound to the frozen candidate. The two soaks require their full wall-clock campaigns, and the final confirmation follows all other gates.

### Not GA-blocking

| Claim | Harness | Evidence artifact |
|---|---|---|
| `scale-10k-multisource` (`gaRequired: false`, `pending`) | `tools/load/distributed-scale.ts` | `tools/load/distributed-scale.test.ts` exercises the harness. CI uploads `.release-evidence/load/distributed-scale-artifact.json` as an Actions artifact. The release workflow attaches scale evidence to the candidate pre-release only after a successful campaign. |

`distributed-scale.ts` is the authoritative multisource harness; the earlier
single-source scale scripts it replaced are not release evidence.

## What is safe to say today

- npm `latest` is `0.3.0` (pre-1.0, root entrypoint only); the 1.0 surface is
  installable only as `@canary` / `@nightly`, and no 1.0 release candidate is
  on npm. Readiness remains `pending`.
- No gate is currently `passed` in `docs/release-status.json`; earlier passes
  were bound to a commit that no longer exists and are history, not evidence.
- Promote refuses until every `gaRequired` claim passes at a new candidate.

## History: session progress 2026-08-04 (candidate advanced beyond `c7a1e78…`)

The branch has advanced well past the recorded candidate. This section records
the state honestly; it does **not** re-bind `release-status.json` or claim any
`gaRequired` gate, which still require commit-bound evidence regenerated at the
new head.

- **Local gates green at the August revision** (native `cargo test -p native`
  169/0; wasm crate 250/0; `bun test packages/` 511/0; `bun run test:wasm`
  96/0; `bun x tsc --noEmit` clean). This is local truth, not release evidence.
- **Functional 1.0-readiness plan tasks 1–9 landed** (bounded waits; package
  process-tree reaping; accept-loop task accounting; ECDSA-key contract locked
  with tests; WASM single-use tickets, real queued-bytes, zero-skip error
  parity; recursive evidence-privacy scanner; three-surface API contract
  frozen). Several plan premises proved false on inspection and were recorded
  as such; the diagnostic steps still surfaced real defects, which were fixed.
- **CI environment repaired**: the cross-OS matrix went from failing at
  `build:native` on every OS to running the full suites. Fixes: install-before-
  build ordering, per-OS wasm32 LLVM toolchain, coverage `RUSTC_BOOTSTRAP`,
  Node-appropriate npm in the consumer matrix, and a repaired fuzz-target /
  adversary-fixture build. Heavy load and stress campaigns moved to a dedicated
  Linux `load` job (they saturate loopback UDP on shared runners; the strict
  200-session RSS evidence is generated deliberately, not per push).
- **RSS recovery gate validated on real CI Linux** (charged `smaps-lazyfree`
  metric: cold-start residency delta 11.03 MB under the pre-registered 13.1 MB
  Linux cap; service-ready ratio 1.11 under 1.25).
- **Known CI reds, all traced to one shared-runner root cause** — loopback UDP
  datagram delivery is unreliable under concurrency on GitHub runners. This
  flakes the `load` job's flood profiles and one datagram-triggered Chromium
  interop close test (`interop-expanded.pw.ts` "close … propagates to client",
  which passes on macOS and fails on loaded ubuntu/windows). Neither is a code
  defect; both belong to the `chromium-native-interop` / load-evidence gates.
- **Still open for GA** (unchanged, still blocking): re-bind the candidate and
  regenerate every `gaRequired` evidence artifact at the new head; the pending
  gates above; external `LOKALISE_API_TOKEN` rotation and published-history
  purge; the interactive IWA Direct Sockets proof; and the 24h/72h soaks.
- The 2026-10-29 history rewrite replaced the August commits cited in this
  section. [Commit mapping](HISTORY_REWRITE_2026-10.md)

## Audit fix series (2026-12)

The December readiness work landed in PRs #32, #35, #36 and #38.
Hosted checks ran the Linux prebuild and glibc floor, Debian 12 load,
i686 WASM, package-consumer and interop jobs. The audit-branch push
`d307739d` failed the strict Linux cold-start residency check at 14.00 MB
against the 13.1 MB cap. Its PR check passed. At `a8e35150` both Ubuntu
x64 jobs passed. With the corrected native writer at `bfea50d5`, three
strict Linux arm64 trials exceeded the cap on Bun 1.4.5, as did one of
three trials on Bun 1.3.14. The candidate manifest still
has zero entries. [Memory measurements](GA-1.0.0-remediation-audit-2026-12-12.md#linux-cold-start-memory) · [Push](https://github.com/vmeansdev/webtransport-bun/actions/runs/48995048011) · [PR](https://github.com/vmeansdev/webtransport-bun/actions/runs/48995052751)

The last public npm staging attempt at rc.5 failed with `ENEEDAUTH`.
On 2026-12-12 the GitHub `npm-publish` environment had zero protection rules
and no deployment-branch policy. The maintainer must verify the private npm
trusted-publisher binding and configure the intended GitHub protections.
The live integration ruleset still differs from its tracked definition.
[Publishing procedure](CI.md#npm-trusted-publishing-rollout) · [Branch protection](BRANCHING.md#protection)

## Capacity gates ruling 2026-10-28

Nikita ruled the bare-metal capacity gates G1–G11 passed for 1.0, each stated
with its own figure and placement phrase as recorded in the capacity chapter
(the verdict ledger). That chapter and the campaign records behind it were
moved out of the repository on 2026-10-29 with the other campaign material.
The operator-facing summary of the ledger is [`CAPACITY.md`](CAPACITY.md), and
the [scenario guides](scenarios/README.md) turn each gate into a runnable
setup. G10 carries a remark: no cloud
verdict exists (DigitalOcean reruns stopped on provider-side loss between the
NICs), its scenario is superseded by the paced-broadcast PASS, and a dedicated
bare-metal rerun is parked. These gates are capacity evidence for the
documentation; they are not `release-status.json` claims and do not change the
coupled GA model above.

## Rust exception review schedule

Review the error typing and codec exceptions in native client_stream/idle_send,
client/config, client/qpack, zero_rtt/shared_cache and WASM varint by
**2027-03-31** or at the next relevant pass, whichever comes first.
When environment knobs move to module initialization, revisit egress_pacer/priority,
native_memory and server_accept. Revisit server_spawn when Rust callers branch
on the cause, and both session_registry/ops entries when an rlib or another
Rust consumer appears. Review mmo_client/session at the next instrument revision,
WASM governor/budget at its documented trigger and endpoint/events at the
timer-heap revision. These 14 triggers are independent of the CodeQL review
expiry in `.github/codeql/reviewed-findings.json`.
