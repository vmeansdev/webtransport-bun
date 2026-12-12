# Vendored quinn-proto fork

The `quinn-proto` 0.11.19 crate as published on crates.io, plus the local
change listed below. Vendored so the server can report received datagrams that
quinn-proto evicts from a full receive buffer while the session is still open;
upstream 0.11.19 drops them with only a `debug!` log and counts nothing.

- Upstream: https://github.com/quinn-rs/quinn, tag `quinn-proto-0.11.19`
  (commit `8192ed399a26a6e8f0aba43d10ec8badaa5b905e`, the commit the published
  crate's `.cargo_vcs_info.json` names).
- Fork: https://github.com/vmeansdev/quinn, branch `feat/datagram-drop-stats`
  at `f8265342aa21513f4b6a684fae1b845159d73d9b`, one commit on top of
  `8192ed39`.

The version stays `0.11.19` on purpose. Every workspace that uses it
(the root one, `crates/wasm`, `tools/fuzz`, `vendor/wtransport-fork`)
redirects crates.io's `quinn-proto` here with `[patch.crates-io]`, so `quinn 0.11` (through
wtransport) and `crates/native`'s own `quinn-proto = "=0.11.19"` resolve to
this one copy. A second quinn-proto would make the `ConnectionIdGenerator`
that `crates/native` implements a different trait from the one quinn's
`EndpointConfig` accepts. `cargo tree -i quinn-proto` in each workspace must
show exactly one.

## What differs from the published crate

| Commit | Change | Files |
|---|---|---|
| this import | `Cargo.toml` gains an empty `[workspace]` table so the crate builds and tests on its own instead of being claimed by an enclosing workspace. `Cargo.toml.orig` and `.cargo_vcs_info.json` are not copied; `Cargo.toml`, `Cargo.lock`, `src/` and both licences are byte-for-byte the published files. The crate publishes no README. | `Cargo.toml` |
| fork `f8265342` | `ConnectionStats::datagrams_dropped: u64` (the struct is `#[non_exhaustive]`, so adding a field breaks no caller). `DatagramState::received` increments it once per buffered datagram it evicts ("dropping stale datagram") to make room for a newer one; `datagram_recv_buffer_overflow` asserts it. Nothing else changes: the eviction itself, its order and the `debug!` log stay as upstream has them. | `src/connection/{datagrams,mod,stats}.rs`, `src/tests/mod.rs` |
| local, not yet on the fork | `poll_transmit` exempts a closing connection's packet (ACK and CONNECTION_CLOSE only) from congestion control and pacing, as RFC 9002 section 7 says. Upstream applied both whenever stream data or control frames were still queued, so a connection closed with its congestion window full never sent the close: a wasm endpoint frees the connection at shutdown, and its peer waited for the idle timeout. `close_is_not_blocked_by_congestion_control` covers it. **This commit must be added to the fork branch** (`git format-patch` it from this repository with `--relative=vendor/quinn-proto-fork`), so the tree is again "published crate + fork commits". | `src/connection/mod.rs`, `src/tests/mod.rs` |
| local, not yet on the fork | `ConnectionStats::datagrams_dropped_outgoing: u64`: `Datagrams::send` with `drop` set counts each queued datagram `make_space_for` discards, oldest first, to fit a newer one in the full send buffer (upstream logs it at `trace!` only). `make_space_for` returns the count; the eviction itself is unchanged. `datagram_send_buffer_overflow_is_counted` covers it. **Add this commit to the fork branch** as for the row above. | `src/connection/{datagrams,stats}.rs`, `src/tests/mod.rs` |
| local, not on the fork | Connection credit is shared among the streams waiting for it. Upstream kept the streams blocked on connection-level flow control in a `Vec`, woke them last in first out and let whichever woken writer ran first take all of the freed credit; that writer retries at once (quinn's `write_all` loops on a partial write), so it blocks again ahead of the writers that have not run yet and wins the next increase too. 64 concurrent 256 KiB writes through a 1.5 MiB/s path then went out one stream after another: 48 streams waited over 2.5 s for their first byte, up to 10.7 s. Now `connection_blocked` is a FIFO `VecDeque`, and when credit is available `poll` wakes every blocked stream, oldest first, with a share of `ceil(peer credit / takers)` (peer credit: `max_data - data_sent`; takers: the woken streams plus streams still holding an unspent share) stored in `Send::connection_credit`. The local send window, which acknowledgements free a packet at a time, is not shared: splitting it cut small writes into pieces of a few bytes. A write is capped by that share; once it is spent the next write blocks and queues the stream behind the others. A share reserves nothing, so credit a woken stream never uses stays available. Streams that never blocked write as upstream. `connection_credit_reaches_every_blocked_stream` covers it. Re-applying on a new quinn-proto: the change is the `connection_blocked`/`poll` code in `src/connection/streams/state.rs` (`share_connection_credit`), the `connection_credit` field in `send.rs` and its four uses in `SendStream::write_source` (`mod.rs`); `git format-patch --relative=vendor/quinn-proto-fork` this commit. Not offered upstream (maintainer decision). | `src/connection/streams/{mod,send,state}.rs`, `src/tests/mod.rs` |
| lockfile bump | rustls 0.23.45 → 0.23.46 and rustls-webpki 0.103.15 → 0.103.16, the versions the root lockfile uses, to clear RustSec advisories against the suite's test dependencies. webpki-root-certs 1.0.9 (RUSTSEC-2026-0383) is unchanged. Nothing that ships reads this lockfile. | `Cargo.lock` |

`git log -- vendor/quinn-proto-fork` lists every change; `diff -r` of `src/`
against `~/.cargo/registry/src/index.crates.io-*/quinn-proto-0.11.19/src`
shows exactly the fork commit and the local changes above.

## Tests

```sh
cargo test --locked --manifest-path vendor/quinn-proto-fork/Cargo.toml
```

runs the crate's own suite (316 unit tests plus 3 doc tests) against the
published `Cargo.lock` with the bumps listed above. CI runs it next to the wtransport fork's suite.

## Regenerating for a new quinn-proto release X

1. Rebase the fork branch onto the upstream `quinn-proto-X` tag (tag the old
   tip first so the commit above stays reachable) and run quinn-proto's suite
   there.
2. Replace `src/`, `Cargo.toml`, `Cargo.lock` and the licences here with the
   published `quinn-proto-X` crate (`cargo fetch` puts it in
   `~/.cargo/registry/src/`), keeping this file, and re-add the empty
   `[workspace]` table.
3. Apply the fork commit (`git -C <fork> format-patch -1 <commit>`, then
   `git apply -p2 --directory=vendor/quinn-proto-fork` from the repository
   root), in its own commit.
4. Bump the version in every `quinn-proto` pin that names it (`crates/native`
   pins it exactly), refresh the four lockfiles with
   `cargo update -p quinn-proto` in each workspace, and check that
   `cargo tree -i quinn-proto` still shows one copy everywhere.
5. Update the upstream and fork commits above.

## Dropping it

The connection-credit sharing above has no upstream counterpart and is not
offered upstream, so the fork cannot be dropped while it is needed: a
quinn-proto without it lets one stream take every connection credit increase
while the others wait (re-measure with `STREAM_FAIRNESS_RUN=1
STREAM_FAIRNESS_ONLY=i-256-wide bun tools/bench/stream-fairness.ts`).

When a quinn-proto release ships an equivalent counter (or upstream accepts the
fork commit), delete this directory and the four `[patch.crates-io]`
entries, switch the reads of `ConnectionStats::datagrams_dropped` to the
upstream field, and refresh the lockfiles. Until then `cargo audit` does not
see this crate (it is a path package), so quinn-proto advisories must be
watched by hand; see `docs/FORK_MAINTENANCE.md`.
