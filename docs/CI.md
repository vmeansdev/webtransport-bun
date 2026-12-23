# CI.md

## CI goals
- Build + test on macOS, Linux, and Windows
- Produce prebuilt binaries for napi-rs addon
- Run Bun unit/integration tests on all supported OSes
- Run Chromium interop tests on all supported OSes
- Soak test for leak detection

Canonical release truth: `docs/release-status.json`. CI evidence feeds that manifest; it does not by itself mark a surface stable or GA.

## Supported targets (shipped prebuilds)
| Target           | Runner         | Architecture |
|------------------|----------------|--------------|
| `darwin-arm64`   | `macos-latest` | aarch64      |
| `darwin-x64`     | `macos-latest` | x86_64       |
| `linux-x64`      | `ubuntu-24.04`| x86_64       |
| `win32-x64-msvc` | `windows-latest` | x86_64    |

## Workflows

### Runner image pin

Every Linux job in every workflow runs on `ubuntu-24.04`, never `ubuntu-latest`. In November 2026 GitHub moved `ubuntu-latest` to Ubuntu 26.04, and the Playwright pinned then (`@playwright/test` 1.58.2 in `tools/interop`) refused to install Chromium there ("Playwright does not support chromium on ubuntu26.04-x64"), which broke every Chromium job (release `interop`, test `test`/`wasm`/`fault-matrix`, `iwa`). The pin also keeps release evidence reproducible on one image. Playwright is now 1.65.2 (upgraded for its WebKit build, the first with WebTransport); it has not been tried on Ubuntu 26.04, so the image pin stays. Lifting it later is its own change; that change moves the producer workflow sha256s in `docs/release-claims.json`, so it is a reviewed change made before a candidate is tagged, never during evidence collection.

Ubuntu WASM builds use `scripts/install-wasm-ubuntu.sh`. Both APT operations use the signed Ubuntu archive configuration so failures in unrelated runner feeds cannot skip LLVM installation. The script compiles, archives and links a wasm32 object before exporting tool paths. IWA also installs Xvfb. The Firefox runner checks the signed Ubuntu package list against the installed Playwright CLI before installing dependencies. A package status check and the unmodified Playwright dependency simulation must both pass before Firefox installation. G6 and the fuzz symbolizer fallback use the same archive isolation. The setup checks leave system repository configuration unchanged.

### test.yml (integration pushes, release tags, pull requests and manual dispatch)

The Linux test job verifies the [production defaults register](defaults/README.md), exercises its mutation controls and uploads the reviewed inventory with the commit identifier.

**test** job — matrix: `{ubuntu-24.04, macos-latest, windows-latest}` × `{1.5.0}`

The test matrix runs `bun scripts/check-doc-truth.ts` against the checkout on every OS. This checks the production client datagram routes independently of the checker’s fixture tests.

Both vendored Rust fork suites run on every OS: macOS runs them in the dedicated unconditional `macos-rust-checks` job, Windows runs them in parallel with the native matrix in `windows-forks`, and Linux runs them in the dedicated `linux-rust-checks` job, which alone also runs the `wtransport-proto` async-feature suite. The required evidence collector fails if these jobs fail or skip. The collector downloads each native-gates artifact as its own source, requires exactly the five expected sources (`release-evidence-native-gates-ubuntu-24.04`, `-macos-latest`, `-windows-latest`, `-macos-rust` and `-windows-rust`), rejects unexpected sources, requires the `cargo-test-macOS` and `cargo-test-Windows` records to exist exactly once each and to come from `macos-rust-checks` and `windows-rust-checks`, aborts on any record path shared by two sources, and only then flattens the verified contents into `cross-platform/` so the joined artifact keeps `commands/<record>.json` at its root (the download no longer uses `merge-multiple`, which overwrote silently).

Deterministic suites only; the heavy load/stress campaigns live in the
dedicated `load` job below so shared-runner UDP contention cannot fail the
three OS jobs. The Linux WASM job also runs the full package suite on the declared Bun 1.5.0 minimum.

0. Repository hygiene: `scripts/check-tracked-hygiene.sh` fails if any tracked path is under `.release-evidence/`, `.bench-evidence/`, `.scratch/` or `docs/superpowers/`, or is a `*.jsonl` outside a test-fixture directory (the same check runs in `.githooks/pre-commit`)
1. Rust quality gates: `cargo fmt --check`, `cargo audit` (on the Linux runner only: the advisory database and the lockfiles are the same on every OS), the Rust lint policy (`bun scripts/check-rust-lints.ts`, step "Rust lint policy ...": every first-party lint table and the root `clippy.toml` must match the reviewed snapshot `docs/rust-lints/policy.json`, members must opt into `[workspace.lints]`, and it rejects `#[allow]`, `#[expect]` without a reason, unreviewed `#[ignore]` and `dev-insecure` in a production build), `cargo clippy --locked --workspace --all-targets -- -D warnings` (Linux and macOS; Windows runs `cargo clippy --workspace --locked --all-targets -- -D clippy::all -D warnings`), `cargo test --workspace`. The WASM crate is not a workspace member and so is skipped by the workspace steps; its three gates run in the dedicated unconditional `linux-rust-checks` job (`ubuntu-24.04`, 10-minute limit, pinned toolchain plus cargo-downloads cache, no conditional steps or error forgiveness): `cargo fmt --manifest-path crates/wasm/Cargo.toml --check`, `cargo clippy --locked --manifest-path crates/wasm/Cargo.toml --all-targets -- -D warnings` and the same with `--all-features`, `cargo test --manifest-path crates/wasm/Cargo.toml` (steps "cargo fmt --check (wasm crate)", "cargo clippy (wasm crate)", "cargo clippy (wasm crate, all features)", "cargo test (wasm crate)"). The standalone wtransport and quinn-proto suites run on macOS in the dedicated unconditional `macos-rust-checks` job (`macos-latest`, 10-minute limit, pinned toolchain plus an isolated cargo-downloads cache, no conditional steps or error forgiveness; it also runs `cargo clippy --workspace --locked --all-targets -- -D warnings` and the recorded `cargo test --workspace`, which the main matrix runs only on Linux; Windows runs its strict Clippy and the recorded `cargo test --workspace` in the equally unconditional `windows-rust-checks` job, which restores the build output `windows-build-cache` saved, so each `cargo-test-<os>` record keeps exactly one producer), on Windows in `windows-forks`, and on Linux in `linux-rust-checks`, which also runs the standalone `wtransport-proto` async test and compile-checks the fuzz targets, `cargo check --locked --manifest-path tools/fuzz/Cargo.toml --bins` (step "cargo check (fuzz targets)") and lints them with `cargo clippy --locked --manifest-path tools/fuzz/Cargo.toml --all-targets -- -D warnings` (step "cargo clippy (fuzz targets)"), because `fuzz.yml` runs only on a schedule
2. Install deps, then the bounded-wait policy check (`bun scripts/check-bounded-waits.ts`, AGENTS.md rule 8). The step is blocking: an unbounded awaited read in a test fails the job. Then the public API gate (`bun scripts/check-api-surface.ts`, step "Public API declarations match docs/api-surface"): it emits the package's `.d.ts` in memory from `packages/webtransport/tsconfig.build.json` (no prior build), keeps the files reachable from each `exports` entry point, drops comments except `@experimental`/`@deprecated`/`@internal` tags, normalizes whitespace and line endings, and compares the result with `docs/api-surface/<entry>.d.ts.txt` (`root`, `wasm`, `portable`, `sink-reader`). A renamed option, an optional field turned required, a changed signature or a moved stability tag fails it with a unified diff. It runs on all three OSes, so the reports are checked to be byte-identical on each. Then build the native addon
3. Typecheck (`bun run typecheck`)
4. Unit tests run through `bun scripts/test-parallel.ts packages --ignore '**/test/wasm/**'` with two workers per core. When selected outside an explicit group, `internal-package-artifact.test.ts` runs alone before the pool to limit contention during timed process cleanup. The first failure fails the job and prints the retained output tails (up to 128 Ki characters per stream). An isolated rerun supplies diagnostics, and only successful attempts contribute LCOV. Linux runs the seven scheduled datagram mirror cases in a fresh Bun process with `WEBTRANSPORT_PACER_PPS=30000` and `WEBTRANSPORT_PACER_CLUMP=32`. The ordinary run checks the unpaced mode. Linux also runs `bun test scripts/ tools/load/ tools/bench/ tools/fuzz/ tools/interop/tests/*.test.ts`. Native certificate fixtures require working OpenSSL. Every full-suite step (`Unit tests`, the minimum-Bun full package suite, and both Bun coverage steps) installs the pinned Node 24.17.0 immediately beforehand on every OS, unconditionally, and sets `WEBTRANSPORT_FIXTURE_LIFECYCLE=1` step-locally so the package fixture lifecycle reports the resolved node/npm identity paths and the manifest-read npm version exactly once per test, including on failure.
   Linux also runs `node scripts/verify-stream-progress.mjs` on Node 24 for partial BYOB reads, reader transitions and pipe failure. The tooling suite scans tracked TypeScript test suites for broad rejection matchers such as `rejects.toBeDefined()`. Use a specific error code, type or injected cause. This syntax check cannot prove the semantics of arbitrary helpers.
   Each attempt has 180 seconds for process exit and both output streams to reach EOF. `--timeout-ms` can shorten this deadline. Every 30 seconds the runner prints outstanding files, PID, elapsed time, exit status and pipe state. On timeout it attempts bounded process-group cleanup on POSIX or tree cleanup on Windows. If cleanup is unproven it stops the pool and skips retries. A successful diagnostic retry cannot clear a timeout. The matrix, minimum-Bun and both coverage steps have a separate 10-minute backstop. PR jobs in the test, prebuild, coverage, mutation, Trivy and CodeQL workflows have a maximum of 10 minutes of runner time each. GitHub job timeouts exclude queueing and do not bound an entire workflow with dependent jobs.
   Every scheduled file must produce a nonempty file-level Bun JUnit suite, including each member of a coverage group. An empty module, an early successful exit without results or a missing group member fails the job. A nested console summary cannot satisfy this check. Counts use the first attempt only and separate passed, skipped, todo and failed cases from failed jobs. Platform-conditional suites may register only skips. The overall run must execute at least one test. Diagnostic retries never add to these counts. Successful subprocess-only tests may legitimately produce no LCOV records.
5. Interop — Playwright Chromium (`cd tools/interop && bun run playwright test`)
6. Smoke test — `bun add` from built package

**fault-matrix** job — `ubuntu-24.04` only

Runs the seeded user-space UDP fault matrix (`tools/interop/playwright.fault.config.ts`, seven profiles: loss, duplication, reordering, fixed delay, jitter, burst loss, black-hole recovery) against the native addon server with `INTEROP_EVIDENCE=1`, verifies the sanitized Playwright report with `verify-evidence.ts --interop`, and uploads it with the matrix's own `fault-matrix.json` as `release-evidence-fault-matrix` (the `fault-matrix` claim's producer).

**load** job — `ubuntu-24.04` only, `LOAD_CLIENT_PROBE_TIMEOUT_MS=15000` job-wide

1. Build reference + load-client
2. Load-addon test (`bun run test:load-addon`)
3. Load-scale-addon — strict RSS gate, right-sized to 20 sessions / 15s for
   shared runners (the full 200-session campaign is generated deliberately as
   release evidence, not per push)
4. Benchmark — handshake latency (`bun run bench:handshake`); reports percentiles only, with no latency threshold (it fails if any handshake fails)
5. Overload-addon test (`bun run test:overload-addon`)
6. Load profiles (`bun run test:load-profiles-addon`)

Test log hygiene:
- Set `WEBTRANSPORT_SUPPRESS_INSECURE_SKIP_VERIFY_WARN=1` in CI test jobs to suppress repeated dev-only TLS warning logs when tests intentionally use `tls.insecureSkipVerify: true`.

**package-consumers** job — matrix: `{ubuntu-24.04, macos-latest, windows-latest}`

1. Builds the exact npm tarball with the current-platform native addon and the production WASM export.
2. Verifies a reproducible logical package manifest and SHA-256-covered prebuilds.
3. Installs the tarball with lifecycle scripts disabled.
4. Runs the same native addon load, datagram, unidirectional-stream, bidirectional-stream, and deterministic-close smoke under exact Bun, Node, and Deno versions.

**wasm** job — `ubuntu-24.04`

1. Builds the native addon (for the cross-backend interop suite), the wasm test
   package and `wasm-dist`, then runs `bun run test:wasm` (recorded as
   release evidence) and `bun run test:wasm:interop`.
2. Records the QPACK, multi-session, 0-RTT and facade suites as one evidence
   record each (`release-evidence-wasm-gates`).
3. Hole tests: deletes `crates/wasm/pkg`, then `wasm-dist`, and requires the
   suites that need them to fail, so a missing build cannot skip-green.
4. Rebuilds both, runs the standalone interop typecheck (`cd tools/interop && bun run typecheck`),
   then runs the Chromium-native-client → wasm-server Playwright
   suite (`playwright.wasm.config.ts`) with `INTEROP_EVIDENCE=1`
   (`release-evidence-wasm-interop`).

The `packages/webtransport/test/wasm/` tree (every `wasm-*.test.ts` plus
`webtransport-like.test.ts`) is excluded from the OS matrix above; `test:wasm`
runs every test file under it (a count guard fails the script if fewer than 22
`wasm-*.test.ts` exist), so a new WASM test file is picked up without editing
the script
(see docs/COMPATIBILITY.md, "CI scope").

**parity** job — `ubuntu-24.04`

1. Build native addon + install deps
2. Run W3C facade parity suite (`bun run test:parity`)

**soak** job — `ubuntu-24.04`, 45 seconds of main load plus 20-second phase slots on pull requests, or 120 seconds of main load on integration pushes and manual dispatches. **soak-long** workflow (1h/2h/24h/72h) — trigger via workflow_dispatch; each run retains `soak-artifacts-seg-*.json`/CSV plus logs, and the final segment emits the validated `.release-evidence/soak-aggregate-<duration>h.json` campaign record.

The short soak uses a separate `soak-build` job. It builds the addon and load client for the same commit and records both checksums. The execution job verifies both before running and uploads the segment and incremental JSONL samples even on a failed workload when available. Both jobs have a ten-minute execution limit. A timeout or interrupted segment fails the check.

The i686 job installs multilib from signed Ubuntu sources. It redirects the hosted Azure archive to Ubuntu’s HTTPS archive and bounds update and install time independently.

#### H7 hosted closure lane

The 2-hour mode exists for one purpose: closing the H7 batched-datagram-delivery
claim on a hosted runner under a fixed, preregistered workload. Dispatch it from
the immutable tag `refs/tags/h7-batch-delivery-<candidate-sha>` — never a mutable
branch — with `duration_hours=2`, `runner_type=self-hosted`,
`runner_mode=dedicated`, `segment_index=1`, `segment_count=1`,
`datagram_batch=64`, `rss_ceiling_mb=1750`, `committed_abort_mb=2200`, and
`heap_debug=0`. `scripts/validate-soak-inputs.sh` pins that whole tuple and
rejects any other combination on an H7 tag. The run appears in Actions under the
display title `soak-long-<campaign_seed>`, so pick a campaign seed unique to the
attempt and find the run by that title together with the candidate SHA — the
seed alone does not distinguish a re-dispatch on a different candidate. Download
its segment and aggregate artifacts by that run's immutable ID.

The workload is fixed rather than capacity-derived: `runner_profile=h7-fixed-large`,
`sessions=500`, `datagrams_per_sec=500`, `streams_per_sec=5`, with no shared-mode
halving. The runner must provide at least 5 CPUs and 8 GiB of memory; an
under-capacity runner fails closed rather than downscaling the load, because a
downscaled run is evidence for a workload the claim does not name. The dispatched
`rss_ceiling_mb` may only tighten the harness default `max(1024, sessions * 3.5)`,
which at 500 sessions is exactly 1750, so H7 keeps its ceiling while smaller
lanes stay at 1024.

Acceptance is not "the run was green". Download the segment and aggregate JSON by
that run's immutable ID and re-verify them with the fail-closed
`bun tools/load/soak-addon.ts verify-h7-hosted` mode against the same candidate
SHA and the same workload tuple. This lane supplements the release soak policy in
docs/RELEASE_CHECKLIST.md: it does not replace the 24h/72h release soak.

**c-api** and **c-api-threads** test the C library on Linux. The first compares the header with the frozen ABI, checks the headers and the example with a pinned Safe C, runs the C program under the address, leak and undefined-behaviour sanitizers, and runs the completion queue's `shuttle` model. The second runs the program with the library and Rust's own instrumented by the thread sanitizer, and runs C against the Bun package, each as server and as client. `crates/ffi/conformance/tsan.supp` lists the one false report and its reason.

**bindings.yml** is a workflow of its own for the Swift and Python packages, run when they, the core or `crates/uniffi` change. It builds the Swift package for macOS, iOS and its simulator and tests it on macOS and on a simulator. It builds a wheel each for Linux, macOS and Windows and tests it installed in a clean environment. No release of the npm package waits for it. The packages have versions of their own, `0.x`: a tag `bindings-v0.x.y`, equal to the version in `bindings/python/pyproject.toml`, makes a GitHub pre-release with the packed files and their checksums. Nothing goes to PyPI.

### Release evidence artifacts from test.yml

`scripts/record-command.ts` wraps gate commands and writes release-evidence command records, uploaded as named artifacts that `release-evidence.ts fetch` pulls in for the candidate: `release-evidence-native-gates-<os>` (recorded `bun scripts/test-parallel.ts packages --ignore '**/test/wasm/**'` per matrix OS, with the recorded `cargo test --workspace` on Linux), `release-evidence-native-gates-macos-rust` and `-windows-rust` (that `cargo test` record from the two Rust jobs), `release-evidence-runtime-consumers-<os>-node<version>` (exact-package consumers), `release-evidence-wasm-gates` (`test:wasm` plus the QPACK, multi-session, 0-RTT and facade suites), `release-evidence-wasm-interop` (the sanitized `INTEROP_EVIDENCE=1` Playwright report, verified with `verify-evidence.ts --interop`), `release-evidence-fault-matrix` (the `fault-matrix` job: the seeded UDP fault matrix's `fault-matrix.json` plus its sanitized Playwright report), `release-evidence-supply-chain` (`supply-chain.yml`, dispatched on a release tag after publish: the recorded install of the exact published version and `npm audit signatures`), and the joined `release-evidence-cross-platform` / `release-evidence-runtime-consumers` from the `release-evidence` job. Which workflow file, job and artifact may produce each claim is pinned in `docs/release-claims.json` (`producers`, with each workflow's reviewed sha256) and enforced by `fetch` and `verify`; editing a producer workflow fails `check-doc-truth.ts` until its registered sha256 is updated after review. `iwa.yml` is the only producer of the IWA Direct Sockets claim: dispatch it on the candidate tag. See docs/RELEASE_CHECKLIST.md § Who produces each claim's evidence.

### release.yml (tag push `v*`, workflow_dispatch)

The release jobs depend on the security checks listed below. A manual branch run can set `defer_distributed_scale=true` to run qualification without the advisory distributed campaign. The default runs the campaign. Tag runs always require both measurement reports.

1. **security** — cargo audit, Trivy filesystem scan, Trivy library vulnerability scan (CRITICAL/HIGH blocking)
2. **codeql** — full JavaScript/TypeScript and Rust analysis, with a blocking check of each local SARIF for high and critical findings

3. **parity** — needs [security, codeql, build]; loads the run's own linux-x64 prebuild (downloaded `prebuilds-linux-x64`, checksum-verified against its `SHA256SUMS`) through `WEBTRANSPORT_NATIVE_ADDON_PATH` and does not build the addon itself; every `parity-*.test.ts` suite against the native and the wasm backend via `scripts/parity-evidence.ts`; produces `parity-evidence.json` from the runs' JUnit reports (per backend: exact command, exit code, per-suite and per-test results, sha256 of the raw report). `passed` is computed and the job fails unless both backends exited 0, reported tests, failed none, and every suite in the checkout had a passing test
4. **interop** — needs [security, codeql, build]; Chromium WebTransport interop (P3.3) against the same downloaded, checksum-verified linux-x64 prebuild (`WEBTRANSPORT_NATIVE_ADDON_PATH`; no local addon build, and a step fails the job if any other addon exists for the loader to fall back to); runs reconnect storms, mixed concurrency, close/reset semantics; runs the release-content scan before uploading `interop-evidence.json`. The parity producer likewise scans `parity-evidence.json` before uploading it. Both scans run during branch dispatch as well as tag builds.
4a. **native-browsers** uses three macOS runners to check the checksum-verified darwin-arm64 prebuild. The pairs are Chrome and Edge, Firefox and Opera, and Safari and Brave. Each runner runs its installed browser first (two minutes maximum), then its pinned download (five minutes maximum), within a ten-minute job. A failed first probe still allows the second probe to run after successful checksum verification. Either failure fails the job. Each successful browser uploads only its own JSON record. The harness generates P-256 keys through the crypto API and checks the original PKCS#8 encoding before reusing a cached pair. Some macOS LibreSSL versions omit a leading zero from the required 32-byte scalar, which the native TLS provider rejects. The harness replaces those cached pairs atomically. User-supplied TLS material bypasses fixture generation. See [native device qualification](../tools/interop/README.md#native-browser-qualification).
5. **build** — matrix: `{linux-x64, darwin-arm64, darwin-x64, win32-x64-msvc}` — builds native addon, generates prebuilds + SHA256 checksums, uploads artifacts. Also packs the C library for the target (`scripts/package-c-library.ts`) and builds and runs `examples/c` from that archive, except darwin-x64, which the arm64 runner only builds. The glibc floor holds for its shared library too
5a. **fuzz**, **coverage** — blocking. fuzz runs the release fuzz smoke with fuzz.yml's setup; coverage enforces the native, WASM and Bun floors on Rust 1.100.1. A required read-only job builds the locked coverage and wasm-bindgen tools alongside security and CodeQL. Coverage waits for all three jobs, verifies the same-run artifact by ID and SHA-256, then checks both tool versions before building and testing.
5b. **bench-regress**, **distributed-scale** — advisory (step-level `continue-on-error`): they run and upload `bench-regress-evidence` / `distributed-scale-evidence`, which the release job requires to exist, but a failing measurement cannot block a release. The benchmark has no approved baseline. The single-source hosted rehearsal fell short of 10,000 live sessions. The multisource 10k claim is optional. [Measured results](GA-1.0.0-remediation-audit-2026-12-12.md#release-status)
6. **package-consumers** — needs [build]; builds the exact tarball from the downloaded release prebuilds and runs the native addon, datagram, unidirectional-stream, bidirectional-stream, and deterministic-close smoke under Bun, Deno, and the supported Node engine floor/current versions across Linux, macOS, and Windows. On the macOS / Node 22.23.1 leg one extra step ("Smoke the exact tarball's darwin-x64 prebuild under Rosetta 2") installs that tarball and runs the Bun smoke with a SHA-256-pinned x64 Bun under `arch -x86_64`, so the darwin-x64 prebuild (cross-compiled on arm64) is actually loaded. test.yml's lane builds only the host-arch addon and has no darwin-x64 prebuild to load.
7. **release** runs on version tags after build, interop, native-browsers, parity, coverage, bench-regress, distributed-scale, fuzz and package-consumers. It verifies the evidence and four target prebuilds and C library archives, regenerates and checks SHA256SUMS, and smoke-tests the exact package under Bun, Node and Deno. It uploads the tarball and a run-, attempt-, commit-, tag- and digest-bound `candidate-identity.json` as the immutable `npm-publish-input-<run_attempt>` artifact before creating the GitHub release. A branch dispatch runs the prerequisite jobs and skips the tag-only release and evidence-asset jobs. A hyphenated tag (`vX.Y.Z-rc.N`) creates a pre-release.
   On a stable tag the release job fails if the C header is not frozen (`scripts/check-c-abi.ts --frozen`), then runs the **GA evidence gate**: `release-evidence.ts verify --ga-tag <tag> --require-ready` against the evidence record on `main`, which requires readiness `ready`, the GA tag on the candidate commit, and the candidate pre-release unchanged since the promotion lock.
8. **evidence-assets** — needs [release, distributed-scale]; pre-release tags only; `continue-on-error`. Takes the run's interop, fuzz, distributed-scale (only when the advisory campaign passed) and npm-publish-input artifacts, privacy-scrubs and packages them per claim with `bun scripts/release-evidence.ts fetch --run <this run> --artifact <name>` (which reads this run and its artifact listing back from the Actions API, downloads the named artifact itself, records its id/name/digest, and applies the claim's registered proof validator), and attaches the `evidence-*` assets plus a `release-evidence-fragment-release-<run>-<attempt>.json` manifest fragment to the candidate pre-release with `bun scripts/release-evidence.ts upload --execute` (`contents: write`, job-scoped), which re-runs verify's member, privacy, content, proof and fragment checks on the exact bytes and uploads nothing if any fails. The release job scans the interop report and parity record it attaches to every release with `release-evidence.ts scan` (privacy re-scan + content allowlist) before "Create release". It runs after the release job, so a refused bundle never blocks the existing release assets. The fragment is recorded in `docs/release-evidence-manifest.json` with `release-evidence.ts import --from-release`; see docs/RELEASE_CHECKLIST.md § Where release evidence lives.

Limit: the release run's gates now test that run's own prebuilds, so the binary that passes parity and interop is the one in the tarball. Soak evidence stays bound to the commit, not to the binary, and promoting release-candidate binaries into the GA tarball is deferred. fuzz and coverage still build their own targets (cargo-fuzz and instrumented builds respectively), and the advisory load jobs build their own addon.

The blocking **fuzz** job runs `bun run fuzz:release-smoke`, which now covers cargo-fuzz targets, stable Rust parser/property tests, and the Bun-side `WASM event decoder property harness` from `packages/webtransport/test/wasm/limits/wasm-limits.test.ts`. Its canonical artifact path is `.release-evidence/fuzz/release-smoke.json`.

The scheduled `fuzz.yml` also fuzzes the C interface for five minutes: `bun scripts/fuzz-c-api.ts` calls the library in any order with configs, text and handles made of the input, under the address sanitizer, and checks that every accepted operation completes exactly once. It keeps its inputs from run to run. It is not part of the release smoke.

The report records all eight corpus runs and both property-test commands. Each successful libFuzzer run contributes its measured run count and duration. The release and scheduled workflows scan the report before upload.

### release-evidence-verify.yml (daily, record changes on main, workflow_dispatch)

Re-verifies `docs/release-evidence-manifest.json` against the candidate pre-release: downloads and hashes every evidence asset, re-reads producing runs, checks the tag still points at the candidate, and — once readiness is `ready` — that nothing changed since the promotion lock (`verify --require-ready`; `--integrity-only` while evidence is still being collected). Read-only (`contents: read`, `actions: read`).

### publish.yml (successful release workflow_run, workflow_dispatch)

The published version is stamped from the tag: the release build runs `scripts/stamp-version-from-tag.ts` over the committed base version before building the tarball (`v1.0.0-rc.N` → `1.0.0-rc.N`, `v1.0.0` → `1.0.0`; any other tag is refused) and records `packageVersion` in `candidate-identity.json`. `publish.yml` re-checks the tag against the committed base version and requires the tarball and identity to carry the stamped version. Pre-release versions are published under the `next` dist-tag and stable versions under `latest`; the policy checker requires `--tag "$DIST_TAG"` computed from the identity's `packageVersion` on every publish command.


Automatic publishing accepts only a successful same-repository `release.yml` run caused by a semantic-version tag push. Manual retry is accepted only when dispatching `publish.yml` from `main` and requires the exact numeric `release_run_id`; a tag is not an acceptable retry identity. The job verifies the release run through the GitHub Actions API, downloads only the attempt-qualified `npm-publish-input-<run_attempt>` artifact from that exact run ID, validates candidate repository/workflow/run/attempt/commit/tag/tarball identity and SHA-256, checks out the bound commit, then smokes, dry-runs, and publishes that exact downloaded tarball. Both the dry-run and real publish step reload the candidate-bound digest and re-hash the exact tarball immediately before invoking npm, closing the post-verification replacement window. GitHub release bodies and assets are never trusted as npm input and the package is not rebuilt in the publish job. The repository policy checker parses the publish job and required steps structurally, requires live dataflow from the queried release-run JSON through exact step outputs and candidate environment mappings, and rejects hardcoded metadata, conditional/dead handoff steps, alternate acquisition paths, rebuilds, digest omissions, a different tarball, a second publish path, or a missing immediate digest recheck.

The job uses npm Trusted Publishing only: job-scoped `id-token: write`, the `npm-publish` GitHub environment, exact npm `11.18.0` on Node `22.23.1` (staged publishing needs npm ≥ 11.15.0, trusted publishing needs Node ≥ 22.14.0, and `package.json` `repository.url` must be exactly the repository, which the job checks), and no npm authentication secret. The trusted publisher is **stage-only**: the job runs `npm stage publish --provenance --tag "$DIST_TAG"`, which uploads the version without making it public, and reports the stage id in the job summary and as the job output `stage_id`. A maintainer then approves the staged version with 2FA (npmjs.com, or `npm stage approve <stage-id>`; OIDC tokens cannot list or approve staged versions). The policy checker refuses a direct `npm publish` in this job. The npm package must have a trusted publisher configured for repository `vmeansdev/webtransport-bun`, workflow `publish.yml`, and environment `npm-publish`; that registry-side configuration is an external release prerequisite and must be verified before the stable tag.

### supply-chain.yml (workflow_dispatch on a release tag)

Producer for the `supply-chain-provenance` claim. Dispatch it on the rc tag once the version `publish.yml` staged has been approved and is live; until then the job refuses with that reason (`gh workflow run supply-chain.yml --ref v1.0.0-rc.N`); the job refuses any ref that is not a `v*` tag. It resolves the version from the tag with `scripts/stamp-version-from-tag.ts --check`, installs exactly that version from the npm registry into an empty project, and records the install and `npm audit signatures` (registry signatures and provenance attestations) with `scripts/record-command.ts`, uploading `release-evidence-supply-chain`. `contents: read` only; no credentials.

### channels.yml (green `test` runs on development, daily schedule, workflow_dispatch)

Builds the `canary` and `nightly` channel packages and moves the `canary` /
`nightly` branches and `channel-*` pre-releases; see "Canary and nightly
channels" below and docs/BRANCHING.md. npm publishing is gated on the
repository variable `CHANNELS_NPM_PUBLISH`: unless it is `true`, the `npm`
job is skipped and the `npm-disabled` job warns that the version was built but
not published (the channel branch and pre-release still move).

### codeql.yml (push and pull requests to main/development, weekly schedule)

Rust reuses Cargo downloads and Cargo build output outside the checkout. Each scan creates a fresh CodeQL database and SARIF report.

The Rust extraction job finalizes the full database and passes it to the analysis matrix through a one-day artifact. The Rust query job checks the producing job’s artifact ID, SHA-256 digest, checkout revision and CodeQL version before restoring it. Both stages have independent ten-minute execution limits. A failed extraction blocks the matrix and its dependents. Both language jobs run full analysis with build mode `none`. PR and release jobs use the same source coverage, query configuration and severity gate. The pinned analysis action writes one SARIF file per matrix job. The gate reads its `sarif-output` directory directly, resolves the security severity from the CodeQL rule metadata, and fails on an unreviewed result scoring 7.0 or above. Only an unexpired match against the committed, source-specific dispositions can pass. CodeQL continues to upload all findings to GitHub. [Pinned action outputs](https://github.com/github/codeql-action/blob/e4c79b4e9ebfe577d446333c2e31ed81079e7b03/analyze/action.yml) · [Triage rules and reviewed findings](../SECURITY.md#ci-scan-triage-and-suppressions)

### trivy.yml (push and pull requests to main/development, workflow_dispatch)

Trivy filesystem and dependency scans; a CRITICAL or HIGH finding fails the job.
`release.yml`'s `security` job runs the same scans before a release.

### pages.yml (push to main, workflow_dispatch)

Builds the documentation site with `mkdocs build --strict` from `mkdocs.yml`
and deploys it to GitHub Pages. It runs from `main` only, so the site shows the
last release line, not `development`.

### bench-bandwidth.yml (workflow_dispatch)

Bandwidth saturation ladder for an exact `candidate_commit` on the self-hosted
`heavy` (or `soak`) runner pool. Measurement only, never a release gate.

### rollback.yml (workflow_dispatch)

**RELEASE-OPS-A**: Rollback drill for known-good release restore.

- **rollback-drill** — workflow_dispatch with input `rollback_target` (e.g. `v0.3.0`; the target must be a version that is on npm)
  1. Validates the tag shape and requires the target version to be published on npm
  2. Downloads release assets from GitHub and verifies SHA256 checksums against SHA256SUMS
  3. Compares the release tarball's integrity with npm's
  4. Prints the pin command and the dist-tag/deprecate commands as a dry run (read-only: nothing is published, moved or deprecated)

  `scripts/rollback-drill.sh` also takes `--no-npm` and `--npm-only`; see docs/RELEASE_CHECKLIST.md § Rollback.
- Run via **Actions → rollback → Run workflow**. See docs/OPERATIONS.md § Runbook: Rollback to known-good release.

## CI-EVIDENCE-A: Sustained evidence closure

- **Release pipeline** requires security, CodeQL, fuzz, build, exact-package consumers, parity, and interop gates; fails on any missing blocker or required release evidence.
- **Evidence retention**: prebuilds, the npm tarball, `parity-evidence.json`, and `interop-evidence.json` are attached to every GitHub release. Claim evidence is attached to the candidate pre-release as scrubbed `evidence-*` assets and recorded by sha256 in the committed `docs/release-evidence-manifest.json`; no evidence file is committed (`scripts/check-tracked-hygiene.sh`). The immutable npm publish input remains an attempt-qualified Actions artifact under the release workflow's retention policy.
- **Release status**: `docs/release-status.json` stays the canonical readiness record for native and wasm candidate surfaces.
- **N-consecutive green**: Release checklist (docs/RELEASE_CHECKLIST.md) documents policy; recommend 1–3 green test runs before RC, 14-day sustained green before stable.
- See docs/RELEASE_CHECKLIST.md for full gates and soak requirements.

## Release flow
- Tag `vX.Y.Z`
- CI runs security, CodeQL, fuzz, parity, interop, build, and exact-package consumer gates; verifies required evidence
- GitHub release created with prebuilds, C library archives, checksums, parity-evidence, interop-evidence (a pre-release for `-rc.N` tags, which also receives the scrubbed claim evidence assets)
- `bun scripts/release-evidence.ts verify` / `bun scripts/promote-release-status.ts` check every manifest entry against the downloaded assets before readiness can become `ready`
- Successful completion of the tag-triggered release workflow triggers `publish.yml`; manual dispatch from `main` is reserved for retrying an exact successful release workflow run ID.

## Branch protection policy
- Branch model, channels and tags: docs/BRANCHING.md.
- `development` and `main` accept changes only through pull requests whose required checks are green (`.github/rulesets/integration-branches.json`).
- `development`, `main`, `canary` and `nightly` reject deletion and force-push (`.github/rulesets/protected-branches.json`); `v*` tags cannot be deleted or moved (`.github/rulesets/release-tags.json`).
- Apply with GitHub CLI (repo admin):
  - `gh api --method POST repos/<owner>/<repo>/rulesets --input .github/rulesets/<file>.json`

### Applying the integration-branches ruleset (maintainer only)

`.github/rulesets/integration-branches.json` is the reviewed source; merging it changes nothing on GitHub until it is applied to the live ruleset (id 27714051).

- The nine `Exact package consumers (<os> / Node <version>)` lanes are required directly. The `Collect matrix release evidence` job `needs` them, and a job whose dependency failed is skipped, which GitHub counts as passing, so requiring the collector alone never blocked a failing lane. Changing the consumer OS/Node matrix in `test.yml` requires editing these contexts in the same change.
- `WASM crate tests (32-bit i686)` and `Linux prebuild loads on Debian 12 (glibc 2.36)` are listed directly; both are plain jobs, so their contexts are the job `name:`. `Linux Rust fmt/clippy/test gates` (`linux-rust-checks`), `macOS Rust clippy/test gates` (`macos-rust-checks`) and `Windows Rust clippy/test gates` (`windows-rust-checks`) are not listed in the JSON directly; the Rust gates block pull requests only indirectly, through the required `Collect matrix release evidence` collector, which runs with `if: always()` so a failed or skipped upstream job cannot pass silently and the collector fails closed on every Rust gate job.
- Not listed yet: `Linux prebuild (glibc floor)` (`linux-glibc-floor-build`) calls the reusable `build-prebuilds.yml`, so its contexts are `<caller name> / <called job name>` (a `plan` job and the matrix `build (...)` job). Read the exact strings from the first run on `development`: `gh api repos/<owner>/<repo>/commits/<development head sha>/check-runs --paginate -q '.check_runs[].name' | sort -u`. Add them to the JSON with `"integration_id": 15368` before applying.

Order matters: a required context that never reports blocks every pull request. Apply only after the pull requests that add `wasm-i686`, `linux-glibc-floor-build` and `linux-old-distro-smoke` have merged and those checks have reported on `development`:
1. Merge the phase pull requests that add the jobs.
2. Confirm the new check names appear in the check-runs of the `development` head (command above).
3. Add the reusable-workflow contexts to the JSON and merge that change.
4. Apply: `gh api --method PUT repos/<owner>/<repo>/rulesets/27714051 --input .github/rulesets/integration-branches.json`
5. Verify read-only: `gh api repos/<owner>/<repo>/rulesets/27714051 -q '.rules[] | select(.type=="required_status_checks") | .parameters.required_status_checks[].context'` and compare with the JSON.

The JSON's pull_request rule carries `required_reviewers: []` and `require_extra_approval_for_unattributed_changes: true`, matching the live ruleset, so a PUT does not drop that setting.

`release-evidence-verify.yml` runs on a schedule, which always executes on the default branch; its checkout therefore pins `ref: main` for scheduled runs, where the bound manifest and promotion lock live.

## Immutable workflow and toolchain policy

- Every third-party action is pinned to a full 40-character commit SHA with a human-readable release comment.
- Exact Bun, Rust, Node, Deno, Python, npm, wasm-bindgen, cargo-audit, cargo-llvm-cov, Playwright, and IWA packaging versions are allowlisted in `.github/release-toolchain.json`.
- `rust-toolchain.toml` pins local `cargo` to the same Rust version (with rustfmt and clippy); `internal-actions-policy-release.test.ts` fails when it drifts from `.github/release-toolchain.json`. CI jobs install that version with `dtolnay/rust-toolchain`, so the file selects the toolchain they already set as default and only adds rustfmt/clippy where a job did not request them.
- `bun scripts/check-actions-pinned.ts` rejects mutable action refs, floating or unapproved tool versions, workflow-wide write access, unjustified write scopes, token-based npm publishing, publish jobs without OIDC/provenance, and any publish workflow that does not consume an exact release workflow-run artifact.
- Release-critical jobs declare explicit permissions, timeouts, concurrency behavior, artifact retention, and checksum validation.

## npm trusted-publishing rollout

1. Confirm the npm package already exists and the release actor has package-administration authority.
2. In npm package settings, configure the GitHub Actions trusted publisher for repository `vmeansdev/webtransport-bun`, workflow `publish.yml`, and environment `npm-publish`.
3. Protect the GitHub `npm-publish` environment according to the release-approver policy.
4. Verify the registry configuration with a release-candidate workflow run before creating the stable tag. The workflow intentionally has no fallback npm token path.

### Diagnosis of the `v1.0.0-rc.5` publish failure

The rc.5 publish run passed the exact-tarball dry run and failed at
`npm stage publish` with `ENEEDAUTH`. The job requested OIDC and used the
`npm-publish` environment. The log does not identify which npm-side binding
or permission failed. On 2026-12-12 the GitHub environment had zero protection
rules and no deployment-branch policy. Only a successful stage of the exact RC
tarball can verify the trusted-publishing path. [Publish run](https://github.com/vmeansdev/webtransport-bun/actions/runs/42548019871)

### Maintainer-only prerequisites (before the next release-candidate tag)

1. On npmjs.com, package `@webtransport-bun/webtransport` -> Settings -> Trusted publisher: GitHub Actions, repository `vmeansdev/webtransport-bun`, workflow filename `publish.yml`, environment `npm-publish` (stage-only, matching the `npm stage publish` step).
2. On GitHub, add protection rules to the `npm-publish` environment (required reviewers, deployment branches/tags limited to `main` and `v*`).

### What the next release-candidate publish run must show

Push `vX.Y.Z-rc.N` (the `rc.6` run is the first to prove this path), let `release.yml` finish green, then the `publish` workflow (`workflow_run`) must show:

- Job `Publish immutable release-run artifact to npm`: every step green through "Dry-run the exact tarball", and "Stage on npm with trusted publishing and provenance" green. Its log must contain no `ENEEDAUTH`, a `::notice::Staged @webtransport-bun/webtransport@<version> (dist-tag next) as stage id <id>` line, and a step summary "Staged on npm (awaiting maintainer approval)" with package, dist-tag `next` and stage id. Pre-releases never target `latest`.
- Job output `stage_id` is non-empty. If the step ends with "staged but npm reported no stage id", the version is staged: find it with `npm stage list` and do not rerun.
- After a maintainer approves the stage (`npm stage approve <stage-id>` or npmjs.com, 2FA): `npm view @webtransport-bun/webtransport@<version>` resolves, `npm view @webtransport-bun/webtransport dist-tags` shows `next` -> `<version>` and `latest` unchanged, and the version page shows a provenance attestation tied to `publish.yml` at the tag commit.
- Only then dispatch `supply-chain.yml` on the tag.

## Canary and nightly channels
- `channels.yml` builds `canary` from every development commit whose push `test` run is green and `nightly` once a day from development's newest green commit, publishing to the rolling `channel-canary` / `channel-nightly` pre-releases and, when the repository variable `CHANNELS_NPM_PUBLISH` is `true`, to npm `@canary` / `@nightly` (docs/BRANCHING.md).
- Release candidates stay tag-driven: `vX.Y.Z-rc.N` on `main`, npm `@next` once `publish.yml` stages one and a maintainer approves it. No rc has reached npm so far as of 2026-12-12. Git tags exist for rc.2 through rc.5. Only rc.5 has a GitHub pre-release. Both 24h and 72h soaks must pass on the frozen candidate.

The macOS matrix runs the live descriptor check through `bun scripts/darwin-tooling-gate.ts`. The blocking command records the selected named pass and requires complete output. The Linux tooling suite remains unchanged. An lsof stderr warning fails the check.

### Additional Rust checks

The Linux Rust job also lints the wasm32 library and all targets in the
standalone mirror-send fanout benchmark. Only the two existing nonshipping
fanout functions may use `spawn_future`. The policy checks their names,
call sites and count. The shipping addon must use settled promises throughout.

### Native timing and interpreter safety checks

Manual qualification runs the 21 entries in `scripts/miri-deadlines.txt` under
stable Rust with the original workloads, deadlines and performance assertions.
Each also has an exact-name Miri check: the interpreter runs the sibling test
ending in `_safety`, never the original. Under Miri's virtual clock and fixed
seed, the schedule of one build alone can pass or fail a real-time test, so its
result says little about the code under test. The siblings also run in the
native workspace suite. Schedules that need several worker threads and real
deadlines are therefore exercised natively only.

| Native scenario | Interpreter check |
| --- | --- |
| First trust store read | Block the loader until another task makes progress, then verify initialization |
| Session and writer admission | Stage queue joins, credit release, cancellation and close, verify ordering, progress and byte accounting |
| Concurrent relief and cross-session wakes | Synchronize real threads, join them and check surviving entries or returned credit |
| Parked datagram budget | Poll each send by hand around its deadline, check the waiting bytes, the refusal over the cap and both timeouts |
| Write gate and FIN | Poll parked writes, advance Tokio time at known boundaries, verify data, errors, counters and cleanup |
| Pacer microbenchmark | Feed 2,000 instants through the production scheduler, including debt and reset boundaries |
| Stalled event consumer | Saturate the backlog, acknowledge batches and check ordered delivery and cleanup |
| Server abort | Hold the socket through the first idle poll on a paused runtime |
| Sink overflow | Fill the ring before driving drops and idle shutdown |

The pinned inventory and `plan.json` bind each pair to the workflow revision.
Each invocation must report exactly one passing test under its expected name.
A missing test, timeout, panic, leak or unsupported operation fails the lane.
The three focused allocator and rate-limit checks run separately. Interpreter
checks do not establish native throughput or replace native race stress.
