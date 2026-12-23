# WASM backend — protocol scope

What the wasm QUIC/H3/WebTransport backend implements, delegates, or still
owes for **coupled package 1.0.0**. Canonical release truth:
`docs/release-status.json`.

## Coupled 1.0 bar (product requirement)

Package GA is **coupled**: native and `/wasm` promote together. WASM 1.0
requires, in addition to evidence gates:

| Capability | 1.0 requirement | Claim id | Status |
|---|---|---|---|
| Dynamic QPACK | RFC 9204 dynamic table with hard caps | `wasm-dynamic-qpack` | implemented; release claim **pending**: opt-in `qpackMaxTableCapacity` / `enableDynamicQpack` (default 0); peer decoder ICI/section-ack applied to encoder KRC; indexed outbound CONNECT/status when capacity > 0. **Native parity:** the native backend now implements the same RFC 9204 dynamic-table decode + decoder stream (Section-Ack / ICI / Stream-Cancellation) + peer-sized encoder machinery via the wtransport fork, opt-in through the same `qpackMaxTableCapacity` / `enableDynamicQpack` options — dynamic QPACK is no longer wasm-only. **Deliberate divergence:** native always advertises `SETTINGS_QPACK_BLOCKED_STREAMS = 0` (whereas the wasm `enableDynamicQpack` preset uses 16), so native never emits a dynamic-table *reference* on the single CONNECT exchange — it populates and acknowledges the table but encodes the CONNECT literally. See `docs/PARITY_MATRIX.md` |
| Multi-session | `SETTINGS_WT_MAX_SESSIONS > 1`, demux by session id | `wasm-multi-session` | implemented; release claim **pending**: WtEvent `session_id` demux, session-scoped APIs, JS `(conn,sessionId)` map, `openSession`, SessionClosed vs ConnectionClosed. Closing any session, the primary CONNECT included, sends `WT_CLOSE_SESSION` and leaves the QUIC connection and its sibling sessions up |
| 0-RTT / early data | Session tickets + anti-replay | `wasm-0rtt` | implemented; release claim **pending**: process-local Rust ticket store + `has0Rtt`/`accepted0Rtt` when `enable0Rtt: true` (default false); JS `TicketStoreHost` hydrate/dump bridges opaque process-local vault blobs (pinned-client resume without `shareProcess0RttTicketStore`); `FileTicketStoreHost` (Bun/Node) and `IndexedDBTicketStoreHost` (IWA/browser) persist tickets across restarts. **Native parity:** the native backend now implements the same session-object shape (`enable0Rtt`, `has0Rtt`/`accepted0Rtt`/`handshakeConfirmed`, opaque `exportTicketVault`/`importTicketVault`) via the wtransport fork — 0-RTT is no longer wasm-only. See `docs/PARITY_MATRIX.md` and `docs/FORK_MAINTENANCE.md` |
| Facade / API parity | W3C-shaped options + `E_*` parity with native | `wasm-facade-parity` | **pending** — the earlier **passed** stamp rested on a session-map smoke and was demoted once the server session converged. All 9 `parity-*.test.ts` now run on both backends through `@webtransport-bun/webtransport/portable` (74 pass / 0 fail on each as of 2026-11-22; wasm via `WEBTRANSPORT_PARITY_BACKEND=wasm WEBTRANSPORT_REQUIRE_WASM=1 bun run test:parity`), but a `passed` stamp needs evidence bound to `candidate.commit`. Implemented: `allowPooling` endpoint pool, `waitUntilAvailable` with timeout, quinn-backed `getStats`, congestion factories (Cubic/BBR/NewReno), sendGroup/sendOrder scheduler, auto ticket dump + Memory/File/IndexedDB hosts, metricsSnapshot, live TLS/SNI resolver, log/debug hooks, and a `WasmServerSession` that mirrors native `ServerSession` (`id`/`peer`/`incomingDatagrams()`/incoming stream `ReadableStream`s/`getStats()`) |

These are **1.0 requirements**, not permanent product omissions. Treat
`docs/release-status.json` as canonical for claim pass/fail.

## Implemented today (hand-rolled)

- HTTP/3 framing: control stream, SETTINGS, Extended CONNECT, HEADERS.
  Chromium-facing default advertises QPACK capacity **0** / blocked streams
  **0** (literal-only). Opt-in dynamic table emits decoder-stream ICI /
  section-acks, applies peer ICI/section-acks to encoder Known Received Count,
  and indexes outbound CONNECT/status when capacity > 0 (`wasm-dynamic-qpack`
  release claim pending).
- WebTransport session establishment (Extended CONNECT → 200), datagrams
  (quarter-session-id framing), and uni/bidi streams.
- **Session capsules on the CONNECT stream** (`capsule.rs`), encode and decode,
  with the bounded partial-frame accumulation the rest of the H3 parser uses so
  a capsule split across DATA frames still parses:
  - `WT_CLOSE_SESSION` — a session close now reaches the peer as a capsule
    carrying the application code and reason, instead of a QUIC
    `CONNECTION_CLOSE` that told a browser only that the connection vanished.
    The QUIC connection is left up for sibling sessions
    (`endpoint_tests/session_close.rs::primary_session_close_conveys_code_and_reason_over_capsule`).
    A capsule write is gated on the session being established, so nothing is
    written before the 2xx (§3.2).
  - `WT_DRAIN_SESSION` — received drains resolve `draining` without ending the
    session (`endpoint_tests/session_close.rs::drain_capsule_notifies_the_peer_without_closing_the_session`).
  - `WT_BUFFERED_STREAM_REJECTED` for streams that never associate with a
    session (`endpoint_tests/stream_limits.rs::unassociated_wt_stream_is_rejected_with_buffered_stream_rejected`).
    A stream refused over a limit (`maxStreamsPerSession*`, `maxStreamsGlobal`,
    the stream-open rate) is stopped and reset with WT application code 0
    instead, the code the native server sends, so either client reads
    `E_STOP_SENDING` / `E_STREAM_RESET` with `streamErrorCode: 0`
    (`endpoint_tests/session_end_streams.rs::an_over_cap_peer_stream_is_refused_with_application_code_0`).
  - `WT_SESSION_GONE` is written raw on every stream of an ended session and,
    inbound, is not a stream error: the stream is retired without a reset or
    stop event and the session-close sweep reports it as `E_SESSION_CLOSED`,
    as native reads it. Any other inbound code outside the application range
    passes through clamped to u32, as on native
    (`endpoint_tests/session_end_streams.rs`).
- WebTransport application error codes are mapped onto the reserved QUIC range
  and back per draft §4.4 (`wt_error.rs`), for QUIC **stream** codes only — the
  close capsule carries the raw 32-bit code. Proven against real Chromium in
  `tools/interop/tests-wasm/wasm-server.spec.ts`.
- **`GOAWAY` is a deliberate non-goal on wasm.** The wasm backend signals a
  session drain only; the wasm h3 module has no control-stream `GOAWAY` handling,
  so there is no connection-level GOAWAY send path. (Native does send it, via
  `ServerSession.goAway()` — see `docs/PARITY_MATRIX.md`; that stays native-only.)
- Frame-size bound: a single buffered H3 control/CONNECT/HEADERS frame is
  capped at `MAX_H3_FRAME_SIZE` (1 MiB); a peer advertising more is closed with
  H3_EXCESSIVE_LOAD (see `endpoint.rs`).
- CONNECT handshake timeout (`connect_deadline`, 10 s) so an unanswered
  handshake fails `ready` instead of hanging.
- `maxSessions` refusal as native sends it: a connection admitted while the
  session cap is full holds only its handshake reservation and is closed with
  application code 3992 / reason `E_LIMIT_EXCEEDED` when its CONNECT arrives
  (no response is written). The client side maps a 3992 close and a QUIC
  `CONNECTION_REFUSED` to `E_LIMIT_EXCEEDED`. Unit tests:
  `endpoint_tests/session_cap_refusal.rs`.
- Client certificate pinning via `serverCertificateHashes` (ECDSA P-256,
  ≤ 14-day validity — enforced in `verify.rs`). The pinned handshake and CA-root
  handshake both have end-to-end coverage.
- Client CA-root trust via `caPem` (user-supplied roots) is **implemented and
  end-to-end verified**. `wasm-ca-trust.test.ts` runs a server holding a
  CA-issued leaf against a client trusting only that CA over the in-memory
  relay: the handshake completes and stream data echoes. A client handed a
  different CA's PEM is refused with `E_TLS: handshake failed with TLS alert
  48` (unknown_ca). The same chain is proven at the QUIC layer natively in
  `spike_tests::loopback_handshake_over_ca_root_trust`. Test chains come from
  `cert::generate_ca_signed`, gated behind `dev-insecure` exactly like the
  accept-any client verifier, so no shipped artifact can mint a CA.

## WebTransport session flow control

Hand-rolled, in `crates/wasm/src/flow_control.rs` and `endpoint.rs`, and
shaped by what browsers do rather than by one draft:

- **Granted by capsule, never advertised.** When a session is established and
  `wtMaxSessions > 1`, the engine writes `WT_MAX_STREAMS` (bidirectional and
  unidirectional, each the configured `maxStreamsPerSession*` window) and
  `WT_MAX_DATA` (2^62-1) on its CONNECT stream, and raises the stream limits
  with further capsules as the peer's streams finish.
  Safari on macOS 26 runs flow control with zero initial credit whenever the
  server allows more than one session, and opens no stream until it gets
  these. Safari (26 and 27) closes the connection if the server advertises
  any `SETTINGS_WT_INITIAL_MAX_*`, so the engine sends none. Chromium and
  Firefox ignore the capsules.
- **Peer limits honoured per dimension.** A dimension is unlimited until the
  peer sends a capsule for it. Safari sends stream credit but no data credit,
  and enforces none of the limits in its own SETTINGS, so limiting by those
  SETTINGS would stall a transfer at 8 MiB. The exception is a peer that
  announces more than one session on the draft-13 codepoint (0x14e9cd29): its
  initial SETTINGS limits apply from the start.
- **Stream accounting is approximate where QUIC hides the facts.** A peer
  stream that ends before its session id is read cannot be attributed, so it
  is counted as opened and released on every session of the connection. It
  never holds a slot of the per-session caps; QUIC's limit on concurrent
  streams per connection bounds how many such streams can be open.
- **Not implemented:** a receive-side data window (the data grant is the
  maximum), `WT_*_BLOCKED` capsules from our side, and the draft-17 enabling
  rule. The data counter over-counts when we reset a
  stream with unsent bytes, because quinn-proto has no `RESET_STREAM_AT`.

## Delegated to quinn-proto (transport layer)

- Connection migration, key update, loss recovery, congestion control, ACKs,
  QUIC flow control, retry / stateless reset, and the QUIC idle timeout. These are
  handled by quinn-proto and inherit its correctness and defaults. Early data
  (0-RTT) is wired here under `enable0Rtt` (`ticket_store.rs`);
  `wasm-0rtt` covers the Rust process-local store path and the JS
  `TicketStoreHost` hydrate/dump bridge (opaque in-process vault blobs); its
  release claim is pending.
  Durable IndexedDB / cross-reload ticket serialization is available via
  `IndexedDBTicketStoreHost`; Bun/Node file durability via `FileTicketStoreHost`.
  Tickets auto-dump on manager close when a store is configured.

## Session limits and identifiers

The internal `wtMaxSessions` setting clamps to 1–256 per connection.
A session exposes its own decimal identifier. Client debug logs qualify
that identifier as `connection:session` to disambiguate pooled connections.

## Datagram accounting

Both the configured maximum and the QUIC path limit constrain outgoing
datagrams. On receive, drive the endpoint connection that owns the packet.
Unknown packets do not authorize a scan of all live connections. For a live
server session, check ingress rate before the configured size and event
budget. Size and queue rejection have separate drop counters. The server
may defer reads for budget pressure. A client keeps pulling and drops
unaffordable datagrams. See [the receive overflow policy](SPEC.md) for
limits, transport-buffer eviction and the permanently undersized case.

## Still out of 1.0 scope (non-goals)

- Porting `wtransport` into wasm32 (Tokio / native UDP).
- Browser server outside Chromium Isolated Web App + Direct Sockets.
- Treating `scale-10k-multisource` as a GA blocker (`gaRequired: false`).

## Server-in-browser constraint

The in-browser server path requires Direct Sockets in a Chromium Isolated Web
App; see `README.md` and `docs/COMPATIBILITY.md`. On that path,
`await createServer(...)` / `createIwaServer` from
`@webtransport-bun/webtransport/wasm` is the plug-and-play entry (auto-loads
`wasm-dist/web`, binds UDP, returns `WasmWebTransportServer` with live
`certHashBase64`). It is not the root native sync `createServer`. `/wasm`
remains a **candidate** surface until coupled promote succeeds — tracked in
`docs/WASM_1.0_PLAN.md` and `docs/release-status.json`.

## Application error mapping checks

The [HTTP/3 WebTransport draft](https://datatracker.ietf.org/doc/html/draft-ietf-webtrans-http3-17#section-4.4)
assigns the inclusive range `0x52e4a40fa8db` through `0x52e5ac983162`.
Map each unsigned 32-bit input in increasing order and skip reserved HTTP/3
codes. The first gap follows input 29. Decoding must reject gaps and recover
every original input. The normal suite checks fixed vectors and sampled inputs.
Run the full sweep explicitly with
`cargo test --release --manifest-path crates/wasm/Cargo.toml wt_error::tests::exhaustive_property_holds -- --ignored`.

### Internal v4 event fixtures

Each record starts with a one-byte tag and a QUIC variable-length connection
identifier. The following fields are in wire order. Integers use QUIC varints,
flags use one byte (0 or 1), and byte strings carry a varint byte length.
Reason and detail strings use UTF-8. These records cross the engine/host
boundary inside the package.

| Tag | Event | Fields after connection |
| --- | --- | --- |
| 1 | connected | none |
| 2 | session established | session ID |
| 3 | datagram | session ID, payload bytes, host token |
| 4 | closed | code, detail |
| 5 | stream opened | session ID, stream ID, bidirectional flag |
| 6 | stream data | stream ID, FIN flag, payload bytes, host token |
| 7 | stream reset | stream ID, code |
| 8 | stream stopped | stream ID, code |
| 9 | session closed | session ID, code, reason, detail |
| 10 | session draining | session ID |
| 11 | stream finished | stream ID |

For compatibility the decoder treats an absent or truncated trailing detail as empty and
a missing or zero host token as no reservation. Reject a record truncated
inside its mandatory prefix. Encoder and decoder tests use fixed byte
examples so a coordinated change to both ends still requires review.

## Raw stream delivery

After a raw receive stream is stopped, release buffered and newly dispatched
payload reservations without delivering more data, even when the stop occurs
inside a callback. Session shutdown signals session end to late subscribers if
it discards an unread FIN. A previously delivered FIN remains settled.

When a subscriber drains queued incoming streams, offer each stream once.
Continue after callback failures, then rethrow a single failure or report
multiple failures together in an `AggregateError`.
