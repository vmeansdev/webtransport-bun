# Maintaining the forked dependencies

This project builds two forked dependencies from vendored copies in
`vendor/`: `wtransport` (native engine only, most of this page) and
`quinn-proto` (both engines; see
[The vendored quinn-proto fork](#the-vendored-quinn-proto-fork) at the end).

The native backend depends on a **fork** of `wtransport`, not the crates.io
release, because upstream 0.7.1 has neither 0-RTT support, the WebTransport
session-lifecycle conformance work, nor dynamic QPACK, and we need all three.
The build does not fetch that fork, though: it compiles a vendored copy of it
from this repository.

- Fork: [`vmeansdev/wtransport`](https://github.com/vmeansdev/wtransport),
  branched from `BiagioFesta/wtransport` `master` at `a11e6a8`. The pinned rev
  is `c1888a89` on branch `fix/cancellation-safe-frame-reads`, which stacks on
  `probe/server-with-runtime` (`afe6528`), `fix/close-capsule-race`
  (`7dc1a03`) and `feat/qpack-dynamic` (`ac515b1`), itself on
  `feat/track1-conformance` and `feat/0rtt`.
- The root `Cargo.toml` names the fork in `[workspace.dependencies]`:

  ```toml
  wtransport = { git = "https://github.com/vmeansdev/wtransport", rev = "c1888a890525ad79b58a3f1970afcfdec60d46f7", features = ["dangerous-configuration", "quinn"] }
  ```

  and then redirects that git source to the vendored tree:

  ```toml
  [patch."https://github.com/vmeansdev/wtransport"]
  wtransport = { path = "vendor/wtransport-fork/wtransport" }
  ```

  `crates/native` and `crates/reference` both use
  `wtransport = { workspace = true }`, so the `[patch]` applies to every
  build. The committed `Cargo.lock` therefore records `wtransport
  0.7.1-zerortt-qpack.1` (and `wtransport-proto`) as **path** packages with no
  `source` line; the git rev is not in the lockfile.
- The vendored tree starts at `c1888a89`. Its local patches cover datagram
  delivery (including the single-slot receive handoff), TLS and refusal errors, CONNECT stream lifecycle, and endpoint
  shutdown. Reapply the changes recorded in the [wtransport patch ledger](../vendor/wtransport-fork/VENDORED.md)
  when updating the fork.

This document is the standing obligation list that the fork and its vendored
copy create. Read it before touching the dependency, cutting a release, or
triaging a security advisory.

## What the pinned rev is still for

`release.yml` builds the native addon **from source** (`bun run build:native`
compiles `crates/native`), and that compile reads `vendor/wtransport-fork/`,
not GitHub. A release build does not need the fork repository to be reachable.

The rev still matters:

- It records which fork commit the vendored tree started from, so a bump can
  diff against it and the local commits can be re-applied (see the checklist).
- Older release tags of this project predate the vendored copy (added in
  `1b751014`, 2026-10-01) and build the git rev directly; they break if their
  rev becomes unreachable.

Therefore, for `vmeansdev/wtransport`:

- The repository must stay **public**.
- Every rev this project has ever pinned must remain reachable: `aa45f37`,
  `b0b9f5c`, `d3ff84d`, `ac515b1`, `7dc1a03`, `afe6528` and `c1888a89`. **No
  force-push that orphans one, no history rewrite, no garbage collection.**
  Keep a branch or tag on each: today `feat/0rtt` holds `aa45f37`,
  `feat/track1-conformance` holds `b0b9f5c`, `feat/qpack-dynamic` holds
  `ac515b1` and its ancestor `d3ff84d`, `fix/close-capsule-race` holds
  `7dc1a03`, `probe/server-with-runtime` holds `afe6528`, and
  `fix/cancellation-safe-frame-reads` holds `c1888a89`. If a branch is rebased
  forward, tag the old tip first (e.g. `pinned/c1888a89`).

## Advisory coverage for the vendored crate

Cargo builds the local wtransport source. `cargo audit` checks registry
dependencies in the resolved lockfile against RustSec advisories. A successful
audit provides no advisory verdict on the local fork itself. The same limitation
applies to the vendored quinn-proto described below.

1. Watch RustSec and GitHub advisories for `wtransport`, `wtransport-proto`,
   `quinn`, `quinn-proto` and `rustls`.
2. When an upstream fix applies to the vendored code, rebase or backport it and
   update the patch ledger. Registry dependencies shared with upstream remain
   in scope for the automated lockfile audits. [Security scans](../SECURITY.md#ci-scan-triage-and-suppressions)

## Keeping up with upstream

Track `BiagioFesta/wtransport` as `upstream` on the fork clone and **rebase,
don't merge**:

```sh
git remote add upstream https://github.com/BiagioFesta/wtransport   # once
git fetch upstream
git rebase upstream/master           # rebase feat/qpack-dynamic onto master
```

Rebasing keeps the feature commits proposable upstream and keeps the branch a
clean series. Before rebasing away the current tip, tag it so the pinned rev
stays reachable (see above). After a rebase, run the fork's own test suite.
Its integration tests are compiled only with the right features, so a plain
`cargo test` runs the unit tests and **zero** integration tests:

```sh
cargo test --locked -p wtransport --features dangerous-configuration,self-signed,quinn
```

That includes `wtransport/tests/zero_rtt.rs`, `session_close.rs`,
`session_drain.rs`, `qpack_dynamic.rs` and the datagram-pump tests. Run the
same command in `vendor/wtransport-fork/` after changing the vendored tree.
webtransport-bun CI runs the vendored copy's suite (`test.yml`, Linux, macOS and Windows) but not
the fork repository's.

Cadence: at minimum whenever upstream ships a correctness or security fix that
touches the transport/H3/TLS paths, and opportunistically otherwise so the
delta stays small and MR-able.

## HTTP/3 frame parsing

[Reserved HTTP/2 types](https://www.rfc-editor.org/rfc/rfc9114.html#section-7.2.8)
2, 6, 8 and 9 require a connection error (`H3_FRAME_UNEXPECTED`).
[Unknown extensions](https://www.rfc-editor.org/rfc/rfc9114.html#section-9)
must be skipped as complete frames. The first control frame must be
[SETTINGS](https://www.rfc-editor.org/rfc/rfc9114.html#section-6.2.1).
The local 4,096-byte payload ceiling still applies before allocation.
Retain progress when interrupted mid-frame and commit buffered reads only
when the next accepted frame is complete. Test both direct and retained
async readers. The session-ID header of a WebTransport stream remains a
separate case. Role-specific behavior for CANCEL_PUSH (3), PUSH_PROMISE
(5) and MAX_PUSH_ID (13) requires separate verification.

## Session shutdown patches

Preserve the application close code and reason when QUIC closes immediately
after acknowledging the close capsule. The receiver may still have the CONNECT
stream queued for registration when the transport ends. It collects that
stream before reading its buffered frames. The fork test covers both the
registration case and an acknowledged capsule followed by a connection close.
[Close tests](../vendor/wtransport-fork/wtransport/tests/session_close.rs)

The bounded FIFO holds at most one pending drain, one GOAWAY and one close.
A drain can be sent again after the worker takes the previous drain. The first
GOAWAY and the first close are final for that connection. The worker installs
the registered CONNECT stream before consuming those commands, so an
immediate close retains the application’s code and reason.
[Command queue and tests](../vendor/wtransport-fork/wtransport/src/driver/session_commands.rs) · [Peer delivery tests](../vendor/wtransport-fork/wtransport/tests/session_drain.rs)

The first close starts the three-second deadline for writing the capsule
and receiving its acknowledgement. This budget also covers a worker waiting
to write an earlier advisory. On expiry the driver tears down the connection,
including any partially written frame. A completed flush gets up to one more
second for the peer to close its transport. [Driver](../vendor/wtransport-fork/wtransport/src/driver/mod.rs)

## MR-later intent

The fork's feature commits are written to be proposable to upstream as they
stand (conventional-commit subjects, upstream formatting/lints, no
fork-specific naming, no references to this project). See the fork's `FORK.md`
for the suggested MR order. If/when upstream accepts these features, this
project can drop back to a crates.io release and delete this document. Until
then, the obligations above hold.

## Checklist for bumping the pin

1. Rebase the pinned branch on the fork; tag the old tip so its rev stays
   reachable.
2. Push the fork (a maintainer action; agents do not push).
3. Update `rev` in the root `Cargo.toml` `[workspace.dependencies]`.
4. Re-vendor: replace `vendor/wtransport-fork/` with a `git archive` of the new
   rev (the workspace manifest, licenses, `wtransport/` and
   `wtransport-proto/`), keeping `VENDORED.md`.
5. Re-apply every local commit listed by `git log -- vendor/wtransport-fork`
   since the last vendoring, or upstream them into the fork first and drop
   them here. Update `VENDORED.md` with the new rev and the remaining local
   changes.
6. Run `cargo build` to refresh `Cargo.lock` (the `[patch]` keeps wtransport a
   path package there); commit the lockfile with the re-vendored tree.
7. Run the vendored suite (`cargo test --locked -p wtransport --features
   dangerous-configuration,self-signed,quinn` in `vendor/wtransport-fork/`),
   rebuild the native addon and run the canonical suites.
8. Manually re-check advisories for wtransport/quinn/rustls, since `cargo audit`
   will not.

## The vendored quinn-proto fork

Both engines compile the same vendored quinn-proto 0.11.19. Its five source
patches count received and outgoing datagram evictions, deliver close packets
under congestion, share connection credit fairly and handle repeated
`RESET_STREAM` frames idempotently. The receive counter is on the fork branch.
The ledger identifies each additional local delta and its tests. The
connection-credit change is maintained here by decision and must be reapplied
at every re-vendor. Run the ignored `connection_credit_leaves_no_stream_asleep_sweep`
and `i-256-wide` fairness case when refreshing it. [Patch ledger](../vendor/quinn-proto-fork/VENDORED.md)

- Upstream: `quinn-rs/quinn` tag `quinn-proto-0.11.19` (`8192ed39`).
- Fork: [`vmeansdev/quinn`](https://github.com/vmeansdev/quinn), branch
  `feat/datagram-drop-stats` at `f8265342`, that one commit on top of the tag.
  Unlike wtransport it is not pinned as a git dependency: nothing in any
  manifest names the fork, so the build never needs it. Keep the branch (or
  a tag on `f8265342`) so the vendored commit can be traced and rebased.
- The root `Cargo.toml`, `crates/wasm/Cargo.toml`, `tools/fuzz/Cargo.toml`
  and `vendor/wtransport-fork/Cargo.toml` are four separate workspaces, and a
  `[patch]` applies only in the workspace that declares it, so each has

  ```toml
  [patch.crates-io]
  quinn-proto = { path = "…/vendor/quinn-proto-fork" }
  ```

  The vendored crate keeps version `0.11.19` so that `quinn 0.11` (through
  wtransport), `crates/native`'s exact `quinn-proto = "=0.11.19"` pin and
  `crates/wasm` all resolve to it. Two quinn-protos in one graph would make
  the `ConnectionIdGenerator` that `crates/native` implements a different
  trait from the one quinn accepts. `cargo tree -i quinn-proto` in each
  workspace must show one copy, a path package with no `source` line in the
  lockfile.
- The [quinn-proto patch ledger](../vendor/quinn-proto-fork/VENDORED.md)
  records the published source, local transport changes, and dependency updates
  for the vendored test suite. Use it to reconstruct the tree and check its
  differences from the registry release.

### Standing obligations

- **Advisories are watched by hand.** `cargo audit` (`test.yml`, the
  `security` job of `release.yml`, `trivy.yml` and `scripts/test_ci_local.sh`,
  over the root and `crates/wasm` lockfiles) matches registry packages only,
  and a path package is not one: a RustSec advisory against `quinn-proto`
  will **not** fail it. The same holds for Dependabot. Trivy's filesystem
  scans do read `vendor/quinn-proto-fork/Cargo.lock`, the published crate's
  own lock with advisory-affected entries bumped (it pins the crate's test and optional dependencies, and is used
  only by the vendored suite), so an advisory there can fail them without
  touching what ships. Watch RustSec and GitHub advisories for
  `quinn-proto` along with the wtransport list above; a `cargo audit` pass
  says nothing about it.
- **A quinn-proto release is not picked up.** `cargo update` cannot move a
  path package, so a fix upstream ships in a new quinn-proto version reaches
  this project only by re-vendoring (below).
- **The suite runs in CI.** `test.yml` runs
  `cargo test --locked --manifest-path vendor/quinn-proto-fork/Cargo.toml`
  on Linux, macOS and Windows next to the wtransport suite.
  The local CI script also runs it against that lockfile.
- **Do not edit the vendored tree beyond the changes `VENDORED.md` lists.**
  `Cargo.lock` may be bumped to clear an advisory against a test or optional
  dependency (record it in `VENDORED.md`). A further source change belongs on
  the fork branch first, so the vendored tree stays "published crate + fork
  commits", except a change the maintainer keeps local (the connection-credit
  sharing); `VENDORED.md` marks each one and says how to re-apply it.

### Rebasing onto a new quinn-proto release

1. In a clone of the fork, tag the current tip, then rebase
   `feat/datagram-drop-stats` onto the upstream `quinn-proto-X` tag and run
   quinn-proto's suite there (`cargo test -p quinn-proto`).
2. Push the fork (a maintainer action; agents do not push).
3. Replace `vendor/quinn-proto-fork/` with the published `quinn-proto-X`
   crate (`src/`, `Cargo.toml`, `Cargo.lock`, licences), keep `VENDORED.md`,
   and re-add the empty `[workspace]` table to `Cargo.toml`. Commit that
   verbatim import on its own.
4. Reapply each source patch and needed test-lockfile update in the ledger.
   Compare the resulting source tree with the registry copy, account for every
   difference and record any patch whose equivalent shipped upstream.
5. Move `crates/native`'s exact pin to `=X`, then run
   `cargo update -p quinn-proto` in each of the four workspaces and confirm
   no other package moved and `cargo tree -i quinn-proto` shows one copy.
6. Run the vendored suite, `cargo test --workspace`, the wasm crate's tests,
   rebuild the addon and both WASM packages, and run the canonical suites
   (`test/cross-engine/datagram-receive-overflow.test.ts` covers the
   counter on both engines).
7. Re-check quinn-proto advisories by hand.

Retire the fork only after upstream covers each required behavior, including
the credit-sharing and liveness guarantees, and both engines pass the fork,
interop and fairness checks against that release. Then remove the vendored
tree and four workspace patches together and refresh all four lockfiles.
