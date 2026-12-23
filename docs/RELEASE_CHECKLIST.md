# Release Checklist

Required gates and process for cutting a release (RC or stable).

Canonical release truth: `docs/release-status.json`. This checklist provides the evidence inputs that can move the manifest from pending to ready.

## Where release evidence lives

Evidence files are **GitHub Release assets of the candidate pre-release** (the
`vX.Y.Z-rc.N` tag of the frozen candidate commit). The repository carries only
the checksum manifest `docs/release-evidence-manifest.json` (schema
`docs/release-evidence-manifest.schema.json`; individual command records follow
`docs/release-evidence.schema.json`). Nothing else evidence-like is committed:
`scripts/check-tracked-hygiene.sh` refuses `.release-evidence/`,
`.bench-evidence/`, `.scratch/`, `docs/superpowers/` and stray `*.jsonl`.
Pre-releases are public, and so is their evidence.

Each manifest entry records the claim id(s) it supports, the asset name
(`evidence-<id>.json` or `evidence-<id>.tar.gz`), its size and sha256, the
sha256 of every scrubbed file inside it, the commit it was produced at, its
producer (GitHub Actions repository/workflow/run id/attempt/URL/head SHA, or
`local` with a description) and its creation time. `docs/release-status.json`
claims cite manifest entry ids in `evidenceIds`; they never cite repository
paths.

### The gate set is pinned

`docs/release-claims.json` is the claim registry: which claims exist, their
surface, whether each is `gaRequired`, and the positive proof a `passed` entry
must carry. `release-status.json` only records progress against it:
`scripts/check-doc-truth.ts` refuses a status file whose claim set, surfaces or
`gaRequired` flags differ from the registry. Verification reads the registry
from the candidate commit itself (its sha256 is bound into the manifest), so
changing a gate is a code change that invalidates the candidate.

Positive proof is checked in each producer's own output format
(`scripts/release-claims.ts`); an unknown document, `{}`, or a text-only bundle
is refused:

| Proof | Claims | Requires |
|---|---|---|
| command records (`scripts/generate-release-evidence.ts`) | local gates, wasm protocol gates, runtime consumers, cross-platform matrix, supply-chain provenance | Every record exited 0 at the candidate commit. The bundle contains the commands or platforms registered for the claim. |
| Playwright JSON report | Chromium native/wasm interop | `expected > 0`, no unexpected/flaky/errors, every spec ok; from a GitHub Actions run |
| `fault-matrix.json` + its Playwright report | fault matrix | `status: passed`, `sourceCommit` = candidate, exactly the registered profiles in order including seeds and nested parameters (object key order is immaterial), positive safe integer counts for forwarded packets and required injections, each payload round-tripped and its fault actually injected (loss → dropped, duplication → duplicated, reordering → reordered, delay/jitter → delayed, burst → burstDropped, black hole → blackHoled); the report passes as above; from a GitHub Actions run |
| `release-smoke.json` | fuzz gates | The eight registered targets used their respective corpora, completed the requested duration and reported positive execution counts. Both property commands ran passing tests. All ten commands exited successfully within their watchdogs in the producing GitHub Actions run. |
| llvm-cov + Bun LCOV reports | coverage gates | `scripts/check-llvm-cov-floors.py` re-run over the bundled reports passes; from a GitHub Actions run |
| soak aggregate | soak 24h / 72h | `status: pass`, candidate commit, every segment passed, the full duration |
| `run-iwa.mjs` evidence | IWA Direct Sockets | Playwright Chromium and Chrome Beta each pass every functional check at the candidate commit and report the same signed bundle SHA-256. |
| `candidate-identity.json` | package artifact | bound to the candidate and the release workflow run |
| distributed-scale artifact | scale 10k (not GA-blocking) | promotable, `source.sha` = candidate, ≥ 10 000 sessions |
| review record `{kind: "review", commit, reviewer, scope, verdict: "pass", findings: {P0..P4: 0}}` | auto-review | all counts zero |
| `{kind: "no-change-confirmation", commit, frozenAt, verdict: "pass", changedFilesSinceFreeze: []}` | final no-change | nothing changed |

The native unit proof matches the full recorded argument vector for
`cargo test --workspace` and `bun scripts/test-parallel.ts packages --ignore '**/test/wasm/**'`.
For an exact checkout, dispatch the test and coverage workflows on the candidate
tag. A pull request can test a synthetic merge commit even when the run's head
field names the branch.

The v2 IWA producer writes the two certificate fingerprints as lowercase hex.
Intact v1 base64 fingerprints remain valid. If host-path redaction consumes a
leading-slash v1 fingerprint, dispatch `iwa.yml` on a candidate containing the
v2 producer to obtain fresh evidence.

Playwright selects its default Chromium and the `chrome-beta` channel for the
release pair. Setting `WT_IWA_BROWSER_EXECUTABLE` records a `custom-executable`
local diagnostic, including when a channel was also supplied.
For either signed browser record, schemas v1 and v2 allow the
`browserExecutable` field to be absent or JSON `null`. Both represent
Playwright selection without an override. Any other value, including an
empty string or redacted path, invalidates the release pair.

### Content is allowlisted

Each proof kind in `docs/release-claims.json` declares the files its bundle may
contain (`proof.files`: a glob and a content schema from
`scripts/release-evidence-content.ts`). A member that matches no declared file
is refused; JSON must satisfy its schema exactly (unknown fields refused at any
depth, typed values); a declared text file (Bun LCOV) must match its line
grammar. Free text is capped, control-character free, and may not contain an
*opaque run*. A permissive decoder skips every non-alphabet character, so the
check works on what it would see: chunks of the base64/hex alphabet separated
by any run of other characters (`TE9L!QUxJ`, `TE9L!!QUxJ`, `TE9L!.,:QUxJ`,
line breaks, long separators) are one run unless the gap is a natural word gap
(one space, optionally after punctuation), and a 24+ character run with the
character-class churn of encoded data is refused. Across word gaps too, the
alphabet-only projection of the whole value is refused where it decodes
(base64 or hex, any alignment) to mostly printable text, or where its chunks
are mostly non-words with the churn of encoded data. Hashes and digests are accepted only in
fields declared as digests, with their exact lengths. The decode-and-rescan
privacy scanner still runs over everything as defence in depth.

### Who produces each claim's evidence

Tool output is evidence only when a GitHub Actions run produced it: every
proof kind except `review-record` and `no-change-confirmation` (human records)
refuses a `--local` producer and must come in through
`release-evidence.ts fetch --run <id> --artifact <name>` from a run whose head
SHA is the candidate.

The table below is enforced. Each machine-produced claim in
`docs/release-claims.json` lists its `producers`: the workflow file (by
repository path), that file's sha256, the job id(s) and an artifact-name glob.
`fetch` and `verify` read the run's workflow path from the Actions API
(`GET /repos/{repo}/actions/runs/{id}` → `path`) and its job listing, and
accept the run only when it is a registered workflow file whose content at the
candidate hashes to the registered sha256, a registered job ran in it and every
run of that job succeeded, and the artifact name matches. Any other successful
run at the candidate SHA is refused, however valid its bytes.
`check-doc-truth.ts` keeps the registry honest: every producer's workflow must
exist with the registered sha256 (an edited workflow fails until it is
reviewed and the hash updated), the job must exist, and it must upload an
artifact the glob accepts.

| Claim | Producer (workflow / job) | Artifact to fetch |
|---|---|---|
| `native-local-gates` | `test.yml` / `test` (ubuntu-24.04) records `cargo test --workspace` and `bun scripts/test-parallel.ts packages --ignore '**/test/wasm/**'` | `release-evidence-native-gates-ubuntu-24.04` |
| `c-api` | `test.yml` / `c-api` records the C program under the address and undefined-behaviour sanitizers and the completion queue model | `release-evidence-c-api` |
| `c-api-threads` | `test.yml` / `c-api-threads` records the C program under the thread sanitizer and C against the Bun package | `release-evidence-c-api-threads` |
| `cross-platform-matrix` | `test.yml` / `test` matrix (Linux, macOS, Windows) with `cargo test` from `macos-rust-checks` and `windows-rust-checks`, joined by `release-evidence` | `release-evidence-cross-platform` |
| `runtime-consumers` | `test.yml` / `package-consumers` matrix, joined by `release-evidence` | `release-evidence-runtime-consumers` |
| `wasm-local-gates`, `wasm-dynamic-qpack`, `wasm-multi-session`, `wasm-0rtt`, `wasm-facade-parity` | `test.yml` / `wasm` (recorded `test:wasm` and the four focused suites) | `release-evidence-wasm-gates` |
| `chromium-wasm-interop` | `test.yml` / `wasm` (`INTEROP_EVIDENCE=1` Playwright report) | `release-evidence-wasm-interop` |
| `chromium-native-interop` | `release.yml` / `interop` | `interop-evidence` (attached by `evidence-assets`) |
| `fuzz-gates` | `release.yml` / `fuzz` (or `fuzz.yml`) | `fuzz-evidence` (`--select .release-evidence/fuzz`) |
| `coverage-gates` | `coverage.yml` / `coverage` | `coverage-artifacts` (`--select native-coverage.json --select wasm-coverage.json --select bun/lcov.info`) |
| `package-artifact` | `release.yml` / `release` | `npm-publish-input-<attempt>` (`--select candidate-identity.json`) |
| `scale-10k-multisource` (not GA) | `release.yml` / `distributed-scale` | `distributed-scale-evidence` |
| `soak-24h`, `soak-72h` | `soak-long.yml` | `soak-aggregate-<hours>h-<commit>` |
| `iwa-direct-sockets` | `iwa.yml` / `iwa-interop`, dispatched on the candidate tag with its exact commit | `iwa-proof-<sha>` with `--select .release-evidence/iwa/evidence.json --select .release-evidence/iwa/evidence-chrome-beta.json` for both browser records |
| `auto-review-zero-p0-p4` | human review record, `--local` | |
| `final-no-change-confirmation` | human freeze record, `--local` | |
| `fault-matrix` | `test.yml` / `fault-matrix` (`playwright.fault.config.ts` with `INTEROP_EVIDENCE=1`: JSON reporter + sanitizer) | `release-evidence-fault-matrix` |
| `supply-chain-provenance` | `supply-chain.yml` / `audit-signatures`, dispatched on the rc tag after the staged version was approved and is live (`gh workflow run supply-chain.yml --ref v1.0.0-rc.N`): recorded `npm install` of the exact published version plus `npm audit signatures` | `release-evidence-supply-chain` |

### Flow

All through `bun scripts/release-evidence.ts`:

1. **Freeze and tag.** First check, on the package's npm settings page, that
   the `publish.yml` / `npm-publish` trusted publisher is not "Expired" (npm
   expires a publisher that does not publish within about 48 hours of being
   created, and the publish then fails with `ENEEDAUTH`); if it is, delete and
   recreate it (stage-only) right before pushing the tag. The committed `packages/webtransport/package.json`
   carries the base version (`X.Y.Z`); the published version is stamped from
   the tag at build time (`scripts/stamp-version-from-tag.ts`). Push the
   `vX.Y.Z-rc.N` tag on the candidate commit. The tag-triggered `release`
   workflow builds `X.Y.Z-rc.N`, publishes the pre-release (`prerelease` is set
   for any hyphenated tag), and `publish.yml` **stages** it on npm (`npm stage
   publish`, with provenance) under the `next` dist-tag, never `latest`. A
   staged version is not public: the job summary and the job output
   `stage_id` give its stage id. The release workflow's `evidence-assets` job fetches the run's own
   interop, fuzz, distributed-scale and package-identity artifacts, scrubs and
   attaches them plus a
   `release-evidence-fragment-release-<run>-<attempt>.json` manifest fragment. The job is `continue-on-error`: a refused bundle never
   blocks the release or the rc publish, but the failure stays on the run.
1a. **Approve the staged version.** A maintainer (Nikita) reviews the staged
   version and approves it with 2FA, on npmjs.com or with
   `npm stage approve <stage-id>` (the npm trusted publisher is stage-only and
   cannot list or approve; `npm stage list @webtransport-bun/webtransport`
   shows pending versions). Only then is the version live, and only then is
   `supply-chain.yml` dispatched on the tag: it refuses, with that reason,
   while the version is still staged.
2. **Bind.** `bind --commit <candidate-sha> --tag vX.Y.Z-rc.N` records the
   candidate, the package version at that commit and the registry's sha256 in
   the manifest and the candidate in `release-status.json`. Binding a different
   candidate drops every entry and resets every claim to pending.
3. **Collect.** `import --from-release` records the CI fragments. Evidence
   from other workflow runs (`soak-long`, `iwa`, `fuzz`, `coverage`,
   `bench-bandwidth`) comes in with
   `fetch --run <run-id> --artifact <name> --claim <claim-id>`. Only the human
   records (review, no-change confirmation) come in with
   `package --claim <claim-id> --input <file-or-dir> --local "<who, what>"`.
   Provenance is never self-attested: CI evidence enters only through `fetch`,
   which reads the run back from the Actions API (refusing a run in another
   repository, one that is not a registered producer of the claim, one that did not build the candidate, or one that
   did not succeed; the only in-progress run accepted is the release run
   fetching its own artifacts from inside itself), downloads the named
   artifact itself, and records the artifact's id, name and digest; verify
   re-checks them against the run's artifact listing. `package` accepts local
   producers only.
4. **Scrub.** `package` and `fetch` rewrite the checkout path to `<repo>`, then
   run the evidence-privacy scanner over every file. It refuses, without
   echoing the value: credential-shaped values or keys; environment dumps, by
   name (`HOME`, `PATH`, `USER`, `LOGNAME`, `HOSTNAME`, `RUNNER_*`,
   `GITHUB_*`, `*_TOKEN`, …) and by structure (three or more
   environment-shaped names that are not documented `WT_*`/`WEBTRANSPORT_*`
   knobs); the local login and hostname; host paths (POSIX absolute, Windows
   drive and UNC paths, and `file:` URIs, wherever they start after a non-path
   character such as `cache:`, `x=` or `(`; URLs are not paths); and any of these hidden
   behind base64/base64url, hex, percent-encoding or gzip. Encodings are
   rejoined across whitespace, line wraps and split JSON strings, decoded at
   every alignment, inflated when compressed (a tar.gz inside is read), and
   rescanned; anything still decodable after four layers, and any zip/xz/
   zstd/7z/bzip2 payload, is refused rather than accepted. Remaining plain host paths may be replaced
   by a marker only with `--redact-host-paths`; everything else is always
   refused. Binary files are refused because they cannot be scanned. Bundles
   are canonical: a single gzip member without header extras or trailing
   bytes, a tar archive byte-identical to the canonical archive of its listed
   members and its end-of-archive marker, so nothing can ride along unscanned.
5. **Upload.** `upload` attaches the assets with `gh release upload`. It
   resolves the tag on GitHub first and refuses unless it points at the commit
   every entry (and the manifest or fragment) is bound to. It is a dry run
   unless `--execute`, creates the pre-release only with
   `--create-prerelease` (the tag must already exist; nothing creates tags),
   refuses a release that is not a pre-release or is immutable, and refuses to
   replace an attached asset with different content (downloading and hashing
   it when the API gives no digest). Publication is the privacy boundary, so
   before it creates or uploads anything `upload` runs verify's own checks on
   the exact bytes it is about to attach: every asset's size, sha256, archive
   form and member list against its entry, the privacy re-scan, the claim's
   content allowlist and proof validator, and for a fragment the privacy
   scan, schema and repository/candidate/tag binding. Any problem refuses the
   whole upload. Every file is read once; those validated buffers are staged
   as read-only files in a private temporary directory and only the staged
   copies are given to `gh`, so a file replaced after validation is never
   what gets published. Every upload attempt, whatever its exit status
   (`gh release upload` can attach some files and then fail, or succeed and
   lose the response), ends in one reconciliation: the release and its tag
   are read back with bounded retries, and the upload succeeds only when the
   release is verified to still be a mutable pre-release in the same draft
   state whose tag points at the candidate, holding every uploaded asset with
   its validated digest. Otherwise -- including when the read-back itself
   cannot be completed -- every asset name the invocation tried to attach is
   deleted (deletes retried) and the upload fails, listing what was
   withdrawn, what was never attached, and anything STILL ATTACHED that must
   be removed by hand. The release job's own attachments outside `upload` (the
   interop report and the parity record) pass the same privacy re-scan and
   content allowlist through `release-evidence.ts scan` first.
6. **Record.** Mark claims `passed` with the manifest entry ids and commit the
   manifest and `release-status.json` (only those two files) on top of the
   candidate.
7. **Verify and promote.** `verify` downloads every evidence and fragment
   asset with `gh release download` and hashes it (a remote digest is a
   cross-check, never a substitute), checks size, sha256 and file list against
   the manifest, re-runs the privacy and proof checks, re-reads every producing
   run, checks that the tag points to the candidate and the package version
   matches, and that every `gaRequired` claim (per the candidate's registry)
   has passing evidence bound to it. Nothing evidence-named goes unchecked:
   an `evidence-*` asset the manifest does not record fails verification (as
   does any other asset named `evidence-*`/`release-evidence-*` that is
   neither form), and every `release-evidence-fragment-*` asset is parsed,
   schema-checked, bound to the repository, candidate commit and tag,
   privacy-scanned, and may only carry entries the manifest recorded
   unchanged. Run `import --from-release` before verifying a release whose
   CI fragments are not recorded yet. `verify --assets-dir <dir>` is an audit of
   assets already on disk and is never release verification.
   `bun scripts/promote-release-status.ts` runs the full verification against
   downloaded assets and refuses unless HEAD is the candidate or a descendant
   that changed only the evidence record; there is no override. It sets
   readiness `ready` and writes a **promotion lock** into the manifest: the tag
   commit and the sha256 of every evidence asset on the pre-release. Both
   records are replaced atomically, lock first; a promotion interrupted
   between them is completed by rerunning promote (which re-verifies the lock
   against the release), and rerunning a finished promotion changes nothing.
8. **Do not edit the pre-release after promotion.** The
   `release-evidence-verify` workflow re-verifies daily and on every change to
   the record (`verify --require-ready` once promoted, `verify
   --integrity-only` while evidence is still being collected) and fails if the
   tag moved or any evidence asset was added, removed or replaced.
9. **GA.** The GA tag `vX.Y.Z` points at the **candidate commit** itself, not
   at the evidence-record commit. The `release` workflow's "GA evidence gate"
   step runs `verify --ga-tag vX.Y.Z --require-ready` against the record on
   `main` before it creates the release, so the GA release (and therefore the
   npm `latest` publish) is refused unless the record is promoted, the GA tag
   is the candidate commit, and the pre-release still matches the lock.

Tags and versions: the candidate is bound with its pre-release tag
`v<base>-rc.N`, and the GA tag `v<base>` goes on the same commit. Both build
from the committed base version, stamped from the tag: the rc publishes
`<base>-rc.N` to `next`, GA publishes `<base>` to `latest`. The release build
and `publish.yml` refuse any other tag, and the published tarball's
`candidate-identity.json` records the tag, the commit and the stamped
`packageVersion`.

## Required gates (automated)

The release workflow enforces these; the pipeline fails if any are missing:

| Gate | Job | Evidence artifact |
|------|-----|-------------------|
| Security | security | cargo audit, Trivy (no CRITICAL/HIGH) |
| Code quality | codeql | CodeQL analysis |
| Parity | parity | parity-evidence.json |
| Interop | interop | interop-evidence.json |
| Fuzz/property testing | fuzz | `release-smoke.json` (Actions artifact; attached to a candidate pre-release as `evidence-fuzz-gates-release-<run>-<attempt>.tar.gz`) |
| Build | build | prebuilds + SHA256SUMS |
| Exact package consumers | package-consumers | successful exact-tarball Bun/Node/Deno smoke across the supported OS/runtime matrix |

GitHub release assets include the prebuilds, npm tarball, `parity-evidence.json`, and `interop-evidence.json`. On a pre-release tag the `evidence-assets` job additionally attaches the scrubbed `evidence-*` bundles and the run's `release-evidence-fragment-*.json` (see above); on a stable tag the GA evidence gate must pass before the release is created. The immutable npm publish input stays an attempt-qualified Actions artifact on the release workflow run and remains the only npm publish input; the exact-package consumer matrix is proven by its required successful job results.

## Rollback

Procedure for a bad release that is already live on npm, in this order:

1. **Move the dist-tag.** `npm dist-tag add @webtransport-bun/webtransport@<known-good> latest` (a bad RC: move `next` instead).
2. **Deprecate the bad version.** `npm deprecate "@webtransport-bun/webtransport@<bad>" "<what is broken; pin to <known-good>>"`. Deprecation warns on install; it does not remove the version.
3. **Annotate the GitHub release** of the bad version with the same message and the pin command.

`scripts/rollback-drill.sh <tag>` (also the `rollback` workflow) rehearses this and is read-only: it never publishes, moves a dist-tag or deprecates. It verifies that the target version exists on npm (and fails if it does not), re-hashes the `.node` assets against `SHA256SUMS`, compares the release `.tgz` with the integrity npm reports (skipped when the release has no `.tgz` asset), shows the current dist-tags, and prints the commands above as a DRY RUN. `--no-npm` skips the registry checks; `--npm-only` skips the asset download.

The only npm-published known-good before 1.0.0 is `0.3.0`, and it has a different (root-only) API. The first API-compatible rollback target for a bad `1.0.0` is therefore the last `1.0.0-rc.N` that was actually published to npm (the `rc.2` to `rc.5` tags exist only on GitHub). At least one rc must be live on npm before GA so that a rollback target exists; run the drill against it before tagging `1.0.0`.

## N-consecutive green policy

Before tagging an RC or stable release:

1. **Require** the `test` workflow to have succeeded on `development` for the commit being merged into `main`, and on the `main` release-merge commit you tag (docs/BRANCHING.md, Releases).
2. **Recommended**: Ensure at least 1–3 consecutive green `test` runs before tagging. For stable cuts, prefer a 14-day window of sustained green (no flaky reds, no force-push reverts).
3. **Verify**: Check Actions → test workflow for recent runs on your branch.

No automated enforcement of the 14-day window; this is a release checklist discipline.

## Soak evidence (RC / stable)

GitHub-hosted Actions jobs are capped at ~6 hours. A single 24h/72h soak cannot run as one GitHub-hosted job.

| Stage | Soak requirement | Artifact |
|-------|------------------|----------|
| RC | 1h soak recommended | `soak-aggregate-1h-<commit>` from `soak-long` |
| Stable | Both 24h and 72h soaks are mandatory | Separate passing aggregates for `soak-24h` and `soak-72h`, each with its complete segment chain on the same frozen candidate |

Do not start the 24h or 72h campaign until the exact release candidate commit is frozen. Any code, config, dependency, toolchain, or workflow change after segment 1 invalidates the campaign and requires a full restart from segment 1.

Campaign requirements:

1. Use `workflow_dispatch` on `soak-long` with the exact `candidate_commit`, `campaign_seed`, and `continuity_token` for every segment.
2. On GitHub-hosted runners, use `segment_count=5` for 24h and `segment_count=15` for 72h, dispatching indices in order. Each 4.8h workload leaves setup, cleanup, and artifact-upload headroom under GitHub's hard 6h job limit. Self-hosted 24h and 72h campaigns use segment_count=1: the workflow maps both durations to a single unsegmented run and refuses any other segment count. The workflow resolves each predecessor artifact and `finalStateHash` itself; a missing or invalid predecessor stops the next segment.
3. Keep the same Bun, Rust, resolved CC/CXX paths and versions, and checkout commit for the whole chain. The harness records them and aggregation rejects drift.
4. The final segment automatically downloads all prior artifacts for that candidate and performs mandatory aggregation. No manual side-loaded directory is accepted by the release workflow. For forensic local re-verification only, run `bun tools/load/soak-addon.ts aggregate /path/to/segment-artifacts`.
5. Aggregation is release-blocking. It rejects:
   - missing segments
   - non-contiguous indices
   - failed segments
   - gaps beyond the recorded maximum of at most 300,000 ms or overlaps greater than the 5,000 ms clock-skew allowance
   - commit drift
   - toolchain drift
   - seed/token drift
   - broken `previousFinalHash -> finalStateHash` chaining

Each main load and its enclosing wall interval must cover the entire configured segment duration. The aggregate proof independently checks every wall interval. Extra time in a different segment cannot compensate for a short segment.

Self-hosted runner requirements:

1. Linux x64 runner tagged `soak` with stable `clang` or `gcc-10+`, exact release-policy Bun and Rust versions, `openssl`, GitHub CLI (`gh`), `jq`, and `unzip`, plus enough headroom for the configured session/datagram/stream profile.
2. Self-hosted 24h and 72h campaigns run as one unsegmented job (`segment_count=1`) with the job timeout raised to match. The single segment must still produce the same tamper-evident hash-chained JSON/CSV artifact set, and its aggregate is mandatory.

Workflow artifact naming contract:

- Segment artifacts uploaded by `soak-long` use `soak-segment-<duration>h-<commit>-segNNofNN`, for example `soak-segment-24h-<commit>-seg01of05`.
- Final aggregate artifacts uploaded by `soak-long` use `soak-aggregate-<duration>h-<commit>`, for example `soak-aggregate-24h-<commit>`.

What the long-run harness now proves per segment:

- steady-state leak/trend guard, not just an RSS ceiling
- forced overload burst with explicit session/datagram/stream SLO checks
- idle-peer hold period
- reconnect churn burst
- certificate rotation followed by fresh reconnect traffic
- final close/drain cleanup back to queue/task baseline

Choose a short printable non-secret campaign seed, for example `ga1-soak24-a`. Avoid UUIDs and credential-like strings. Keep the seed fixed across segments. The 24h and 72h summaries include the first compiler version line and the SHA-256 digest of the complete banner. Compare the full raw toolchain across segments. Confirm the checkout is clean before starting. Only the numbered sample and heap sidecars are excluded from this source check alongside the existing artifact exclusions.

Retain each segment JSON, CSV and stdout/stderr log in restricted workflow storage for chain verification. Keep raw records out of candidate attachments. Fetch only the validated aggregate using `bun scripts/release-evidence.ts fetch --run <run-id> --artifact soak-aggregate-24h-<commit> --claim soak-24h`. Use the 72h artifact and `soak-72h` claim for the other run. After verification, use `upload --execute` for the allowlisted aggregates. Cite their manifest entries in `release-status.json`.

## H7 hosted closure lane

The 2-hour `soak-long` mode closes the H7 batched-datagram-delivery claim. It is
an addition to the table above, not a discount on it: H7 evidence supplements the
routine/RC/stable soak policy and does not replace the 24h/72h release soak. A
stable cut requires both campaigns on the frozen candidate.

| Dispatch input | Required value |
|----------------|----------------|
| workflow ref | the immutable tag `refs/tags/h7-batch-delivery-<candidate-sha>` |
| `duration_hours` | duration_hours=2 |
| `runner_type` | runner_type=self-hosted |
| `runner_mode` | runner_mode=dedicated |
| `segment_index` / `segment_count` | 1 of segment_count=1 |
| `datagram_batch` | datagram_batch=64 |
| `rss_ceiling_mb` | rss_ceiling_mb=1750 |
| `committed_abort_mb` | 2200 |
| `heap_debug` | 0 |

1. Dispatch from the candidate tag itself, never from a branch. `scripts/validate-soak-inputs.sh` re-derives the tag suffix, the workflow SHA, and the checked-out HEAD, and rejects the run unless all three equal `candidate_commit` and the whole input tuple matches exactly.
2. The workload is preregistered and capacity-independent: runner_profile=h7-fixed-large, sessions=500, datagrams_per_sec=500, streams_per_sec=5. Shared-mode halving and the small/medium downscale ladder are both bypassed on this lane.
3. The runner must provide at least 5 CPUs and 8 GiB of memory. An under-capacity runner fails closed rather than downscaling the load — a smaller load is not acceptable H7 evidence, so the job must fail instead of silently producing evidence for a different workload.
4. The `rss_ceiling_mb` input may only tighten the harness default `max(1024, sessions * 3.5)`. At the fixed 500-session profile that default is exactly 1750, so the H7 ceiling resolves to 1750 while smaller lanes keep 1024.
5. Find the run by its unique display title `soak-long-<campaign_seed>` together with the candidate SHA, then download the segment and aggregate artifacts by that exact immutable run ID rather than by name alone.
6. Acceptance is fail-closed re-verification, not a green checkmark: run `bun tools/load/soak-addon.ts verify-h7-hosted <aggregate.json> <segment.json> --sha <candidate-sha> --batch 64 --rss-ceil-mb 1750 --duration-seconds 7200 --seed <campaign_seed> --continuity-token <token> --workflow-ref refs/tags/h7-batch-delivery-<candidate-sha>`. It re-derives the aggregate from its segment and pins runner type, runner mode, profile, rates, thresholds, debug knobs, and the resolved delivery knobs.

The hosted H7 wall span must be 7,200–7,500 seconds inclusive. At the
30-second polling interval require at least 192 samples in strictly
increasing timestamp order inside the run, spanning at least 80% of the
actual wall interval. This checks count and span, without certifying
uniform spacing. Require at least 500,000 datagrams sent per configured
hour (1,000,000 for H7). Validate every sample before aggregation.
Counts and queued bytes must be nonnegative safe integers. Memory
readings must be finite and nonnegative. Apply the same rules to
optional telemetry when present.

At segment end allow increases over baseline of at most four file
descriptors, one socket, one task of each kind and 65,536 queued bytes.
Allow no increase in sessions or streams. Phase recovery allows
transient stream churn and has its own trend checks.

## Evidence links (auditable)

Per release:

- **parity-evidence.json** — parity suite passed at release time
- **interop-evidence.json** — Chromium interop passed at release time
- **SHA256SUMS** — prebuild integrity
- **evidence-*.json / evidence-*.tar.gz** (candidate pre-release only) — the
  claim evidence recorded, with sha256, in `docs/release-evidence-manifest.json`

These are linkable from the GitHub release Assets page. To audit a candidate
from assets already on disk: `gh release download <tag> --pattern 'evidence-*'
--dir <dir>`, then `bun scripts/release-evidence.ts verify --assets-dir <dir>`
(an audit only: the tag-to-commit and pre-release checks still query GitHub,
and only a verification that downloads the assets itself counts).
