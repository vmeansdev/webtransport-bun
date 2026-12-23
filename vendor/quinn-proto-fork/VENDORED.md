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
| local, pending qualification | Respect the 62-bit ceiling when decoding a truncated packet number per RFC 9000 Appendix A.3. Cover previous windows, ties and high packet numbers in `packet::tests::pn_expand_independent_windows`. | `src/packet.rs` |
| this import | `Cargo.toml` gains an empty `[workspace]` table so the crate builds and tests on its own instead of being claimed by an enclosing workspace. `Cargo.toml.orig` and `.cargo_vcs_info.json` are not copied; `Cargo.toml`, `Cargo.lock`, `src/` and both licences are byte-for-byte the published files. The crate publishes no README. | `Cargo.toml` |
| local, pending qualification | Size explicit expected-item Bloom logs by each expiration filter’s half of the byte budget. Preserve the shipped default of 58 hashes and the explicit hash-count constructor. See `size_by_period_without_changing_the_default`. |
| local, pending qualification | Keep short packet headers inline in queued connection events. Allocate extended headers after validating declared lengths. Check payload and token lengths before narrowing on 32-bit targets. Preserve CID, header protection position, packet space and coalesced bytes. See `packet::routed_header_tests`. Recheck handshake cost and release memory before promotion. |
| fork `f8265342` | `ConnectionStats::datagrams_dropped: u64` (the struct is `#[non_exhaustive]`, so adding a field breaks no caller). `DatagramState::received` increments it once per buffered datagram it evicts ("dropping stale datagram") to make room for a newer one; `datagram_recv_buffer_overflow` asserts it. Nothing else changes: the eviction itself, its order and the `debug!` log stay as upstream has them. | `src/connection/{datagrams,mod,stats}.rs`, `src/tests/mod.rs` |
| local, not yet on the fork | `poll_transmit` exempts a closing connection's packet (ACK and CONNECTION_CLOSE only) from congestion control and pacing, as RFC 9002 section 7 says. Upstream applied both whenever stream data or control frames were still queued, so a connection closed with its congestion window full never sent the close: a wasm endpoint frees the connection at shutdown, and its peer waited for the idle timeout. `close_is_not_blocked_by_congestion_control` covers it. **This commit must be added to the fork branch** (`git format-patch` it from this repository with `--relative=vendor/quinn-proto-fork`), so the tree is again "published crate + fork commits". | `src/connection/mod.rs`, `src/tests/mod.rs` |
| local, not yet on the fork | `ConnectionStats::datagrams_dropped_outgoing: u64`: `Datagrams::send` with `drop` set counts each queued datagram `make_space_for` discards, oldest first, to fit a newer one in the full send buffer (upstream logs it at `trace!` only). `make_space_for` returns the count; the eviction itself is unchanged. `datagram_send_buffer_overflow_is_counted` covers it. **Add this commit to the fork branch** as for the row above. | `src/connection/{datagrams,stats}.rs`, `src/tests/mod.rs` |
| local, not on the fork | Connection credit is shared among the streams waiting for it. Upstream kept the streams blocked on connection-level flow control in a `Vec`, woke them last in first out and let whichever woken writer ran first take all of the freed credit; that writer retries at once (quinn's `write_all` loops on a partial write), so it blocks again ahead of the writers that have not run yet and wins the next increase too. 64 concurrent 256 KiB writes through a 1.5 MiB/s path then went out one stream after another: 48 streams waited over 2.5 s for their first byte, up to 10.7 s. Now `connection_blocked` is a FIFO `VecDeque` paired with `connection_blocked_dry` (streams that got zero bytes in their last woken round, drained first so tail streams cannot starve in strict wake order), and when credit is available `poll` wakes every blocked stream, oldest first, with a share (`Send::connection_credit`, a `CreditShare`) of `max(ceil(peer credit / takers), 1200)`. The 1,200-byte floor (~one QUIC packet payload) prevents throughput collapse from tiny STREAM frames when many streams share a small connection window. Peer credit is `max_data - data_sent`; takers are the woken streams plus earlier holders that have not written since they were woken (they may not have run yet), the latter only while `max_data` is still the limit they were woken under. A share lasts one round: the next round ends the share of every earlier holder that has written, and sets the cap of those that have not to the new share. The local send window, which acknowledgements free a packet at a time, is not shared: splitting it cut small writes into pieces of a few bytes. A share reserves nothing, so credit a woken stream never uses stays available. Streams that never blocked write as upstream. **Liveness rule**: a write is held back by its share only while the stream is writable and not stopped, and either the share has bytes left or `buffered_data > 0` (some stream has unacknowledged bytes), because then an acknowledgement, a loss timer or the connection's close is certain to run the connection's driver and so `StreamsState::poll`, which wakes the stream with a new share. quinn 0.11 registers a blocked writer's waker without waking the driver, so a stream queued with nothing in flight would sleep until an unrelated event; in that case (or when the stream is stopped/closed) the share is dropped and the write proceeds (or reports `Stopped`/`ClosedStream` immediately). So with the peer's window open a write always makes progress, reports its terminal error, or is queued with a poll certain to follow. Tests: `connection_credit_reaches_every_blocked_stream` (fairness; fails with FIFO order alone), `connection_credit_share_floor_prevents_tiny_fragments`, `connection_credit_does_not_starve_tail_streams_in_wake_order`, `stopped_stream_with_spent_share_reports_stopped_immediately`, `spent_connection_credit_share_does_not_block_at_rest`, `spent_connection_credit_share_waits_for_the_ack_in_flight`, `connection_credit_share_does_not_outlive_its_round`, `idle_holders_do_not_dilute_connection_credit_share`, and `connection_credit_leaves_no_stream_asleep`, a model of quinn's driver (it polls only after a successful write or an arriving packet) run on the 155 seeds that left a stream asleep under the first version of this change; the full 2 × 2000-seed sweep is `#[ignore]`d for time: `cargo test --release --manifest-path vendor/quinn-proto-fork/Cargo.toml -- --ignored connection_credit_leaves_no_stream_asleep_sweep`. Re-applying on a new quinn-proto: the change is the `connection_blocked`/`connection_blocked_dry`/`poll` code in `src/connection/streams/state.rs` (`share_connection_credit`), `CreditShare` and the `connection_credit` field in `send.rs`, and its uses in `SendStream::write_source` (`mod.rs`); `git format-patch --relative=vendor/quinn-proto-fork` the commits that touch them. If quinn ever wakes its driver on a blocked write, the liveness rule is still correct, only no longer needed. Not offered upstream (maintainer decision). | `src/connection/streams/{mod,send,state}.rs`, `src/tests/mod.rs` |
| local, not yet on the fork | `Recv::reset` returns `Ok(false)` for a redundant `RESET_STREAM` (already in `RecvState::ResetRecvd` with a matching `final_offset`) before calling `credit_consumed_by`. Upstream checked flow control first without having advanced `self.end`, so a retransmitted `RESET_STREAM` arriving before the application observed the first reset could double-charge connection flow control and close the connection with `FLOW_CONTROL_ERROR`. `duplicate_reset_stream_near_flow_control_limit` covers it. | `src/connection/streams/{recv,state}.rs` |
| local, not on the fork | `handle_first_packet` arms the Close timer when the client's first packet already closes the connection, as `handle_packet` does for later packets. Upstream left such a connection without one, so it stayed until its idle timeout, or for good without one. `close_in_the_first_packet_ends_the_connection` covers it. | `src/connection/mod.rs`, `src/tests/mod.rs` |
| local, not on the fork | An established connection whose peer has closed drains for at most `MAX_DRAINING` (1 s) instead of three PTOs, which an overloaded path stretches to many seconds while streams and buffers stay allocated. It never extends the timer. Two cases keep three PTOs: a connection that still has its Initial keys, because the peer's late Initials carry the original destination CID and would open a new connection; and a closing connection whose peer has not confirmed, which must still answer. **Deliberate deviation from RFC 9000 section 10.2**, where both states SHOULD last three PTOs and a server that keeps its socket open to accept connections SHOULD NOT end them early, and from 10.2.2, where a closing endpoint that receives a close keeps its end time. It applies to clients and servers where the PTO is above about 333 ms. Consequences: a packet arriving over 1 s after its sender's own close draws a stateless reset (rate limited by `min_reset_interval`); if the single close reply was lost too, the peer's connection then records a reset after its own close, and an operation started later may report that (`E_INTERNAL` on the native client) instead of the local close. If the socket stays blocked for over 1 s the close reply can be lost; the peer ends by its own timer. Rejected: capping only once the server closes (its connections are already draining by then) and a CID tombstone for the remaining time (new endpoint state; the better design if the resets ever matter). `draining_is_short_after_an_established_peer_closed`, `abandoned_handshake_opens_no_second_connection` and `closing_keeps_three_ptos_until_the_peer_confirms` cover it. | `src/connection/mod.rs`, `src/tests/mod.rs` |
| lockfile bump | rustls 0.23.45 → 0.23.46 and rustls-webpki 0.103.15 → 0.103.16, the versions the root lockfile uses, to clear RustSec advisories against the suite's test dependencies. webpki-root-certs 1.0.9 (RUSTSEC-2026-0383) is unchanged. Nothing that ships reads this lockfile. | `Cargo.lock` |

`git log -- vendor/quinn-proto-fork` lists every change; `diff -r` of `src/`
against `~/.cargo/registry/src/index.crates.io-*/quinn-proto-0.11.19/src`
shows exactly the fork commit and the local changes above.

## Tests

```sh
cargo test --locked --manifest-path vendor/quinn-proto-fork/Cargo.toml
```

runs the crate's unit tests and doctests against the
published `Cargo.lock` with the bumps listed above. CI runs it next to the wtransport fork's suite.

## Regenerating for a new quinn-proto release X

1. Rebase the fork branch onto the upstream `quinn-proto-X` tag (tag the old
   tip first so the commit above stays reachable) and run quinn-proto's suite
   there.
2. Replace `src/`, `Cargo.toml`, `Cargo.lock` and the licences here with the
   published `quinn-proto-X` crate (`cargo fetch` puts it in
   `~/.cargo/registry/src/`), keeping this file, and re-add the empty
   `[workspace]` table.
3. Reapply each still-needed change in the patch table, including local
   patches and test lockfile adjustments. Compare the resulting source tree
   with the registry copy and record upstream equivalents in the ledger.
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

Retire the vendored copy after upstream covers both drop counters, close
delivery, duplicate-reset handling and the required credit-sharing behavior.
Verify both engines, the standalone suite and fairness before removing this
directory and all four workspace patches and refreshing their lockfiles.
Monitor advisories manually while Cargo resolves this path package.

Local memory change: recycled receive state stays in the connection pool until
a stream actually needs it. Extending peer credit no longer assigns an assembler
to an unused ID. Preserve the sequential reset and reuse test on fork updates.

Unused remote credit is an implicit suffix per direction. Accessing a valid
remote ID materializes the prefix through that ID, including skipped streams.
Absent halves below the frontier remain closed. Preserve this distinction in
both direct stream accessors and frame processing, including control frames.

Keep the packet padding debug assertion in `src/packet.rs` with a static
message. The original message formatted the minimum length using the header
key interface. The size check stays intact and diagnostics no longer format
any value derived through that interface.

### BBR delivery-rate filter

The local fork corrects the estimator in
[src/congestion/bbr/bw_estimation.rs](src/congestion/bbr/bw_estimation.rs).
Quinn 0.11.19 fed it only strictly higher samples from senders with data
available. A peak could then persist for the lifetime of a slower path.
The controller follows the packet-round model in
[draft-cardwell-iccrg-bbr-congestion-control-00 §4.1.1.5](https://datatracker.ietf.org/doc/html/draft-cardwell-iccrg-bbr-congestion-control-00#section-4.1.1.5).
Every valid non-application-limited sample advances the filter. An
application-limited sample must match or exceed the estimate. A missing
measurement interval cannot supply a rate. Keep the existing ten-round
window and its inclusive age boundary. A peak remains at distance ten
and expires at eleven when eligible lower samples continue.

This differs from the later two-ProbeBW-cycle estimate in
[draft-ietf-ccwg-bbr-03](https://datatracker.ietf.org/doc/html/draft-ietf-ccwg-bbr-03).
On rebase, retain the controller tests for expiry, slower and faster
application-limited samples, equal-rate refresh and the estimator test
for simultaneous acknowledgements. This local change affects the
explicit BBR selection. Cubic remains the default.

### Additional local tests

The fork tests use distinct connection IDs and reset tokens, check exact
retirement ranges, vary ACK frequency limits independently, and compare
CUBIC loss reduction against an independent value. Bloom tests verify
membership across rotation and split allocation. The doc comment now
reflects the existing budget. These changes leave those algorithms intact.

The assembler tests check byte contents and offsets through partial reads
and overlapping frames. Fixtures distinguish out-of-order arrival from
unordered delivery and require consistent retransmitted bytes.

Datagram tests separate payload costs from metadata and count evictions.
Close packet tests inspect the encoded padding, token, ACK ranges and reason.

### Local MTU discovery fix

The fork treats an explicit `MtuDiscoveryConfig::minimum_change(0)` as
one-byte resolution. With zero, the upstream binary search could repeatedly
send the same successful probe without reducing the search interval. One
byte is the smallest positive increment of a UDP payload. At a one- or
two-byte step, loss of a probe near the lower bound could also cause the
search to probe the already confirmed size. The fork considers only the
remaining larger candidate if it meets the requested step. The shipped
20-byte default is unchanged. Keep the adjacent-size, loss and cooldown controls when
rebasing. The WebTransport bindings do not set this option.
