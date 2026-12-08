# PARITY_MATRIX.md

## Scope

Track API parity against the WebTransport W3C Editor's Draft snapshot:

- Snapshot: `docs/w3c/w3c.github.io-2026-02-04.md`
- Living: <https://w3c.github.io/webtransport/>

This matrix is the single source of truth for parity. Release readiness is
tracked in `docs/release-status.json`.

Parity is asked separately of two different surfaces, because they promise
different things, and this document is organised accordingly:

1. **W3C/browser-shaped client facade parity** — how close the `WebTransport`
   client object is to the spec, on each backend.
2. **Portable server/session parity** — the `/portable` common contract, field
   by field, native versus wasm.
3. **Intentional backend-specific extensions** — capabilities that exist on
   exactly one backend on purpose, and are therefore *not* parity gaps.
4. **Environment and distribution evidence** — interop, IWA, and packaging.

`test/engine-parity.test.ts` compares native and wasm with both ends on the
same engine; `test/cross-engine.test.ts` runs the client-visible cases (session
and stream refusals, reset and stop codes, close code and reason both ways,
idle timeout, server shutdown, use after close, datagram echo) with all four
client × server engine pairs and requires one result, or the per-server value
a row below records.

## Reading the matrix

- `implemented`: the behavior exists in the current codebase.
- `release pending`: the behavior exists, but `docs/release-status.json` still
  keeps the release claim pending.
- `missing`: the behavior is not present.

The implementation rows below intentionally separate code coverage from release
verification. Code can be present while the release claim is still pending.

---

## 1. W3C / browser-shaped client facade parity

`packages/webtransport/test/parity-baseline.test.ts` freezes the current facade
surface:

- Required members: `ready`, `closed`, `draining`, `datagrams`,
  `incomingBidirectionalStreams`, `incomingUnidirectionalStreams`,
  `createBidirectionalStream`, `createUnidirectionalStream`, `close`
- Datagrams: `readable`, `writable`, `createWritable()`, `maxDatagramSize` (the configured `limits.maxDatagramSize`, lowered to the path maximum, on both backends; an oversize write is discarded and resolves, per the W3C write algorithm, on both backends). **Timing differs right after `ready`:** both engines start from QUIC's 1200-byte initial MTU (a 1161-byte datagram payload) and raise it by path MTU discovery. A native client and server have usually finished that discovery when `ready` resolves, so they allow 1200 at once; a wasm client and server answer the CONNECT earlier and report 1161 for the first few milliseconds after `ready` (about 5 ms on loopback, real UDP or the in-memory relay), during which a 1200-byte `sendDatagram()` rejects with `E_QUEUE_FULL` and a 1200-byte writable chunk is discarded. Neither engine raises the initial MTU: doing so would send unvalidated packets above 1200 bytes. Send at most `maxDatagramSize` bytes as read at send time
  (`WebTransportDatagramDuplexStream`)
- Stream readables (created and incoming, client facades and server
  sessions) are readable byte streams, as W3C specifies receive streams, on
  both backends: `getReader({ mode: "byob" })` works, a read fills at most the
  given view and leaves the rest queued, and a BYOB reader's `cancel(code)`
  sends STOP_SENDING with that code (wasm threw `TypeError` until 1.0.0;
  pinned by `test/engine-parity.test.ts`)
- `getStats()`: returns a `WebTransportConnectionStats`-shaped object; only a
  subset of its members is real, see "Known divergences" below for exactly
  which
- Constructor options: `allowPooling`, `requireUnreliable` accepted with
  deterministic runtime semantics

| Area | Members / behavior | Implementation source | Implementation evidence | Release verification |
|---|---|---|---|---|
| Session lifecycle | `new WebTransport(url, options)`, `ready`, `closed`, `draining`, `close()` | `packages/webtransport/src/index.ts` | `packages/webtransport/test/parity-facade-lifecycle.test.ts`; `packages/webtransport/test/parity-error-close.test.ts`; `packages/webtransport/test/parity-baseline.test.ts` | `docs/release-status.json` still `pending` |
| Datagrams | `transport.datagrams.readable`, `transport.datagrams.writable`, `createWritable()`, `maxDatagramSize`, datagram send order/group options | `packages/webtransport/src/index.ts`; `packages/webtransport/src/backend.ts` | `packages/webtransport/test/parity-datagrams.test.ts`; `packages/webtransport/test/parity-options.test.ts`; `packages/webtransport/test/parity-error-close.test.ts` | `docs/release-status.json` still `pending` |
| Streams | `createBidirectionalStream()`, `createUnidirectionalStream()`, `incomingBidirectionalStreams`, `incomingUnidirectionalStreams`, `waitUntilAvailable` | `packages/webtransport/src/index.ts`; `packages/webtransport/src/wasm-webtransport.ts` | `packages/webtransport/test/parity-streams.test.ts`; `packages/webtransport/test/parity-options.test.ts`; `packages/webtransport/test/parity-facade-lifecycle.test.ts`; `packages/webtransport/test/accept-error-codes.test.ts` (idle timeout errors the incoming readables, clean closes end them); `packages/webtransport/test/wasm-facade-streams.test.ts` | `docs/release-status.json` still `pending` |
| Stream control | reset / stop-sending semantics and close propagation. W3C stream error codes round-trip on BOTH backends: `writable.abort(reason)` and `readable.cancel(reason)` map through one shared `extractStreamErrorCode` (`errors.ts`) to RESET_STREAM / STOP_SENDING application codes (number or `{streamErrorCode}`/`{code}` object reasons; anything else → 0). An explicit numeric code outside `0..2^32-1` is refused with `E_INVALID_ARGUMENT` on both backends rather than wrapped: `WT_RESET`/`WT_STOP_SENDING` and the wasm stream's `reset()`/`stop()` throw and change nothing, while `abort()`/`cancel()` (whose JS stream the Streams algorithms have already errored or closed) still reset/stop the half with code 0 and reject with that error (`docs/SPEC.md`, "Stream control extensions"). Before this convergence the wasm facade hardcoded STOP_SENDING to 0 and only honoured numeric reset reasons. The receiving side sees the peer's code on both backends too: a peer RESET_STREAM fails the readable, and a peer STOP_SENDING fails the next write, with a `WebTransportError` whose `streamErrorCode` is the peer's application code (native: client Node streams, facade streams and server streams; `null` for local resets and session loss); a second write after a peer STOP_SENDING fails with the same code. **Bidirectional halves are independent on both engines** (W3C), on the client facade and on server streams in W3C form: a peer RESET_STREAM fails only the readable and the writable stays usable; a peer STOP_SENDING fails only the writable and the readable keeps delivering; `writable.abort()` sends RESET_STREAM alone and `readable.cancel()` STOP_SENDING alone. Until 1.0.0 native ended the whole stream on a peer reset (later writes failed with `E_STREAM_RESET`) and its `abort()` also sent STOP_SENDING (the native bidi `reset` stopped the receive half; it is send-only now, `crates/native/src/client_stream.rs`). On native a bidi stream's slot is held until both halves are done; an untouched writable ends on the peer's STOP_SENDING once the readable has ended by any means (read, peer reset, local stop or a read sink), so the slot comes back as it does on wasm (until 1.0.0 only a read that saw the peer end the readable started that watch). Pinned by `test/bidi-slot-matrix.test.ts`. A Node `Duplex` (root API) still ends both halves on a failed read or write, and its `WT_RESET` still resets both (`docs/SPEC.md`, "Stream control extensions"). Pinned by `test/engine-parity.test.ts` (peer reset, peer stop-sending and abort cases). | `packages/webtransport/src/index.ts`; `packages/webtransport/src/backend.ts`; `packages/webtransport/src/errors.ts`; `packages/webtransport/src/wasm-webtransport.ts`; `crates/native/src/stream_fault.rs` | `packages/webtransport/test/parity-error-close.test.ts`; `packages/webtransport/test/parity-facade-lifecycle.test.ts`; `packages/webtransport/test/wasm-facade-streams.test.ts`; `packages/webtransport/test/stream-peer-error-codes.test.ts`; `packages/webtransport/test/stream-error-code-range.test.ts` | `docs/release-status.json` still `pending` |
| Error model | W3C-shaped error classes, browser names, internal `E_*` preservation | `packages/webtransport/src/index.ts` | `packages/webtransport/test/error-codes.test.ts`; `packages/webtransport/test/parity-error-close.test.ts` | `docs/release-status.json` still `pending` |
| Stats | `getStats()` dictionaries backed by transport counters | `packages/webtransport/src/index.ts`; `packages/webtransport/src/backend.ts` | `packages/webtransport/test/parity-compat.test.ts`; `packages/webtransport/test/parity-baseline.test.ts` | `docs/release-status.json` still `pending` |
| Security / auth | `serverCertificateHashes` validation and pinned-certificate connect | `packages/webtransport/src/index.ts`; `packages/webtransport/src/backend.ts`; `packages/webtransport/src/wasm-webtransport.ts` | `packages/webtransport/test/tls.test.ts`; `packages/webtransport/test/parity-pooling.test.ts`; `packages/webtransport/test/parity-error-close.test.ts`; `packages/webtransport/test/wasm-facade-options.test.ts` | `docs/release-status.json` still `pending` |
| Security / auth (CA roots) | wasm client `caPem` trust over user-supplied roots | `crates/wasm/src/verify.rs`; `packages/webtransport/src/backend.ts` | `packages/webtransport/test/wasm-ca-trust.test.ts` | **Implemented and end-to-end verified.** A server holding a CA-issued leaf completes the handshake against a client trusting only that CA, and stream data echoes over it; a client given a different CA's PEM is refused with `E_TLS: handshake failed with TLS alert 48` (unknown_ca). Also proven at the QUIC layer natively (`spike_tests::loopback_handshake_over_ca_root_trust`). Test chains come from `cert::generate_ca_signed`, gated behind `dev-insecure` like the accept-any verifier, so shipped artifacts cannot mint a CA |
| Transport states | `connecting → connected → draining → closed / failed` | `packages/webtransport/src/index.ts`; `packages/webtransport/src/backend.ts` | `packages/webtransport/test/parity-facade-lifecycle.test.ts`; `packages/webtransport/test/parity-robustness.test.ts` | `docs/release-status.json` still `pending` |
| Static capabilities and option mapping | `supportsReliableOnly`, `congestionControl`, `datagramsReadableType`, `allowPooling`, `requireUnreliable`, `strictW3CErrors` | `packages/webtransport/src/index.ts`; `packages/webtransport/src/backend.ts` | `packages/webtransport/test/parity-options.test.ts`; `packages/webtransport/test/parity-pooling.test.ts`; `packages/webtransport/test/parity-compat.test.ts` | `docs/release-status.json` still `pending` |
| 0-RTT session resumption / early data | `enable0Rtt` (server + client), `allowEarlySession`, session-object `has0Rtt`/`accepted0Rtt`/`handshakeConfirmed`, `exportTicketVault`/`importTicketVault` | `crates/native/src/{zero_rtt.rs,client.rs,lib.rs,server_napi.rs,session_napi.rs,session_registry.rs}`; `packages/webtransport/src/index.ts` | `packages/webtransport/test/native-0rtt.test.ts` (7 pass); `crates/native` `zero_rtt` unit + loopback resumption tests (`shared_config_resumes_with_early_data`, `fresh_config_per_connect_never_resumes`) | `docs/release-status.json` still `pending` |

### Not implemented (W3C members absent from both facades)

These members of the snapshot's `WebTransport` interface are `missing` on the
native and wasm facades. The corresponding constructor options are not
declared in `WebTransportOptions`, so TypeScript rejects them in an options
literal; plain JavaScript callers should know they are ignored like any other
unknown key. Both W3C constructors ignore unknown keys, inside `tls` and
`limits` too; every other options object of the package refuses them with
`E_INVALID_ARGUMENT` (`docs/SPEC.md`, "Unknown option keys").

| W3C member | Kind | Status | Notes |
|---|---|---|---|
| `reliability` | attribute (`"pending"` / `"reliable-only"` / `"supports-unreliable"`) | `missing` | `requireUnreliable` covers the connect-time guarantee; the attribute is not exposed |
| `protocol` / `protocols` | attribute / constructor option (subprotocol negotiation, `WT-Available-Protocols`) | `missing` | No subprotocol header is sent or parsed |
| `exportKeyingMaterial()` | method (TLS exporter) | `missing` | |
| `anticipatedConcurrentIncomingUnidirectionalStreams`, `anticipatedConcurrentIncomingBidirectionalStreams` | attributes / constructor options | `missing` | Incoming stream concurrency is governed by `limits` instead |

`createSendGroup()` / `WebTransportSendGroup` and `sendOrder` are implemented
(Datagrams and Streams rows above). `sendOrder` follows the draft's direction:
among writes of one send group, the HIGHER `sendOrder` is dispatched first and
ties keep enqueue order. Its real scope is narrow: one shared `SendScheduler`
(`packages/webtransport/src/send-scheduler.ts`, used by both facades) orders
the send tasks enqueued within the same microtask turn before they are handed
to the transport. It is not a transport-level priority: bytes already handed
over, retransmissions and QUIC's own stream scheduling are not reordered, and
the draft's "starve lower send orders until higher ones are sent" is therefore
not guaranteed on the wire.

### Known divergences from the W3C draft (both facades unless noted)

Every row is a deliberate or known gap against the snapshot, not an
unreported no-op.

| Area | Divergence | Native `WebTransport` | `WasmWebTransport` |
|---|---|---|---|
| Datagram attributes | `incomingMaxAge`, `outgoingMaxAge`, `incomingHighWaterMark`, `outgoingHighWaterMark` on `datagrams` | Not implemented: the properties are absent (`undefined`) and assigning one does nothing | Same. The incoming queue has a fixed internal bound instead (`DATAGRAM_QUEUE_MAX_ITEMS` / `DATAGRAM_QUEUE_MAX_BYTES` in `wasm-webtransport.ts`, drop-oldest), the fixed equivalent of `incomingHighWaterMark` |
| Session cleanup on idle timeout | W3C cleanup closes `incomingBidirectionalStreams` / `incomingUnidirectionalStreams` only on a clean close and errors them on an abrupt end such as a connection timeout | Matches the draft: a local `close()` or peer application close gives `done: true`; an idle timeout rejects pending and later reads with `WebTransportError` `E_SESSION_IDLE_TIMEOUT` (`InvalidStateError` under `strictW3CErrors`). The remaining difference is by design: the Node-style `ClientSession.incomingBidirectionalStreams()` iterators and `ServerSession` incoming readables end cleanly on idle timeout, with the cause read from `closed`. `datagrams.readable` also still closes cleanly on idle timeout | Same as native for the incoming-stream readables (idle is recognised from the `E_SESSION_IDLE_TIMEOUT` close reason); `datagrams.readable` closes cleanly too |
| Stream `sendOrder` | `writable.sendOrder` as a mutable attribute | Not implemented: `sendOrder` is fixed when the stream is created (`createUnidirectionalStream({ sendOrder })`) | Same |
| Per-stream stats | `getStats()` on send and receive streams | Not implemented | Not implemented |
| `getStats()` members | `WebTransportConnectionStats` | Real, from quinn: `bytesSent`, `bytesReceived`, `packetsSent`, `packetsReceived`, `smoothedRtt`, `packetsLost`. Hardcoded 0: the four `datagrams.*` counters. `estimatedSendRate` is `null`. Omitted: `minRtt`, `rttVariation`, `bytesLost`, `atSendCapacity`, `bytesSentOverhead`, `bytesAcknowledged`. After close it falls back to facade byte tallies (`packetsSent`/`packetsReceived` then read 0) | Returns the session's `connectionStats()`. Real, from quinn: `bytesSent`, `bytesReceived`, `packetsSent`, `packetsReceived`. Real, counted per session: `datagrams.droppedIncoming`, every inbound datagram of the session dropped before the application read it (over the ingress rate, over the queued-byte budget, or pushed out of the facade's bounded queue), the same drops `metricsSnapshot().datagramsDropped` sums over the endpoint. Omitted: `datagrams.expiredIncoming`, `datagrams.expiredOutgoing` (no max-age, so nothing expires) and `datagrams.lostOutgoing` (quinn-proto counts no lost datagrams); W3C makes every `datagrams` member optional. Until 1.0.0 all four `datagrams.*` read a hardcoded 0. No RTT, loss or rate members |
| `close(closeInfo)` arguments | An invalid `closeCode` (not an integer in `0..2^32-1`) or a `reason` over 1024 UTF-8 bytes | Throws `WebTransportError` with `E_INVALID_ARGUMENT` before any state changes (with `strictW3CErrors`, named `TypeError`); the draft instead truncates an over-long reason to 1024 UTF-8 bytes (close step 6) and converts `closeCode` through WebIDL `unsigned long`, throwing only a `TypeError` for non-numeric input | Same: one validator (`src/close-info.ts`) serves both engines, including `WasmSession.close` and `WasmServerSession.close`, with the same messages. **Unknown keys:** the W3C `close()` ignores them as a W3C dictionary does, so `close({ code: 7 })` (this package's own spelling) closes with code 0 on both engines — the facade reads only `closeCode`. Our own `close(info)` (`ServerSession`, `ClientSession`, `WasmSession`, `WasmServerSession`, `/portable` sessions, `WebTransportLike`) takes only `code` and `reason` and refuses any other key, the W3C `closeCode` included, with `E_INVALID_ARGUMENT: unknown close info key "<key>"` (until 1.0.0 `close({ closeCode: 7 })` there closed with 0). Pinned by `test/close-info-keys.test.ts` |
| Datagram `BufferSource` | `sendDatagram` and the W3C datagram writables | Accept any `BufferSource` | Same |
| Datagram batch APIs | `sendDatagramBatch`, `sendDatagramMirror*` (extensions, not in the draft) | Accept `Uint8Array` only; any other element throws `TypeError` | Not present |
| Constructor URL | Unparsable URL, non-`https` scheme, or a URL with a fragment | Throws synchronously from the constructor with a `WebTransportError` that keeps the stable `E_*` code (`E_INVALID_ARGUMENT`, or `E_UNSUPPORTED_ARGUMENT` for a non-https scheme). With `strictW3CErrors: true` the error is named `SyntaxError`, as the draft requires; without it the name stays `WebTransportError`. Node-style `connect()` is unchanged: it returns a rejected promise and does not apply the fragment rule | Not applied: the wasm facade wraps an established `WasmSession`, so URL validation belongs to its connect path |
| `close()` while connecting | The draft cleans up with a `WebTransportError` of source `"session"` | `ready` and `closed` both reject with `E_SESSION_CLOSED` (source `"session"`), the state becomes `failed`, and a session that finishes connecting afterwards is closed on arrival | Not applicable: the facade is only built over an established session |
| Error naming convention | Browser `name` on thrown errors | The stable `E_*` code is always set; the W3C `name` (`TypeError`, `SyntaxError`, `InvalidStateError`, ...) is applied only when `strictW3CErrors` is on, from the one mapping table in docs/SPEC.md ("Mapping rules"), otherwise the name is `WebTransportError` | Same. **Equal** for every facade failure, pinned by a table-driven case in `test/engine-parity.test.ts` (stop-sending and reset on bidi and uni streams, the client's own stream cap, a read, a stream write, both opens, a datagram write and `datagrams.createWritable()` after close, strict on and off). Until 1.0.0 a wasm stream writable ignored `strictW3CErrors` (`WebTransportError` for a peer stop-sending or a write after close), a wasm open over the own cap was not renamed, a stream open after close was `WebTransportError` on both, a native datagram write after close was not renamed while a wasm one was `InvalidStateError` even with strict off, and native `createWritable()` after close threw a code-less `DOMException` |

---

## 2. Portable server/session parity

`@webtransport-bun/webtransport/portable` is the *only* surface that promises
the same thing on both backends. Its contract is frozen three ways by
`packages/webtransport/test/public-surface-contract.test.ts`: the export list at
runtime, structural conformance at compile time (`tsc --noEmit`), and the live
behavior of a real session from each backend.

Every public field below was audited for semantic equality, not merely matching
types. "Equal" means the two backends agree on observable behavior, not just on
the TypeScript signature.

### `PortableServerSession`

| Field | Native | WASM | Verdict |
|---|---|---|---|
| `id: string` | Opaque addon session id, unique process-wide | `String(sessionId)`, unique per QUIC connection | **Equal within the contract.** `/portable` promises only a non-empty opaque string identifying the session within its server; do not treat it as a global key across connections |
| `peer: { ip, port }` | Remote address from the addon | Remote address from the endpoint router | Equal |
| `ready: Promise<void>` | Settles when the session is usable | Same | Equal |
| `closed: Promise<{ code?, reason? }>` | Carries the peer's `WT_CLOSE_SESSION` code/reason; an idle timeout resolves `{ code: 3990, reason: "E_SESSION_IDLE_TIMEOUT" }` | Same | Equal — proven on the wire in the shutdown table below; the idle-timeout pair is pinned by `test/engine-parity.test.ts` |
| `close(info?): void` | Synchronous, fire-and-forget; sends `WT_CLOSE_SESSION`; a malformed `info`, or one with a key other than `code` and `reason`, throws `E_INVALID_ARGUMENT` and leaves the session open | Same, with the same validator and messages | **Equal, and deliberately synchronous.** Distinct from `PortableServer.close()`, which is async. Pinned by `test/engine-parity.test.ts` |
| `drain(): void` | Synchronous; sends `WT_DRAIN_SESSION`, session stays usable | Same | Equal |
| `sendDatagram(data): Promise<void>` | Resolves once sent, rejects on a closed session; a payload longer than `maxDatagramSize` (the session's value at send time, which can be below the configured one right after `ready` on wasm; see "Datagrams" above) rejects at once with `E_QUEUE_FULL` (message `E_QUEUE_FULL`). A payload the session's or server's queued-byte budget cannot fit waits, retried on every release, and rejects with `E_BACKPRESSURE_TIMEOUT` after `backpressureTimeoutMs`, or with `E_SESSION_CLOSED` as soon as either side closes the session. A send that would take the session's waiting payload bytes past `maxQueuedBytesPerSession` rejects at once with `E_QUEUE_FULL` and counts no wait | Same, and wasm also emits a `limit_exceeded` log event for the oversize refusal. Up to 1.0.0-rc.5 a wasm send never checked the byte budget | **Equal** (docs/SPEC.md, `sendDatagram()` semantics): the wait, the timeout, the close, five concurrent waiters, the oversize refusal, the cap on waiting bytes (20,000 sends: one waits, the rest fail at once; waiting sends were unbounded on both engines until 1.0.0) and the client's at-once `E_QUEUE_FULL` are pinned by `test/engine-parity.test.ts`. Both engines charge each session's own budget (wasm charged one budget per QUIC connection, shared by its sessions, until 1.0.0; native never puts two sessions on one connection). One difference of mechanism, not of contract: native retries wake on any release in the process's server while wasm retries on the next microtask after one, so under contention the exact `backpressureWaitCount` differs |
| `sendDatagramBatch(datagrams): Promise<{ sent, error? }>` | Sends many datagrams across one Node-API crossing; resolves a prefix envelope | **Absent** | **Native-only, by the same rule as batched receiving.** It amortizes the Node-API crossing, which wasm does not have, so `/portable` keeps `sendDatagram()` as the whole sending contract and the surface test asserts the method never appears there. See `docs/SPEC.md` → "Outgoing datagram batching" |
| `incomingDatagrams(): AsyncIterable<Uint8Array>` | Memoized single-consumer generator, fed by batched Node-API reads of `WEBTRANSPORT_DATAGRAM_BATCH` items (default 64, native-only, read once at module load) | Memoized single-consumer generator over `datagrams.readable`; **not batched** — plain Web Streams buffering | **Equal within the contract.** Both promise the same item type, memoization, backend receive order, bounded termination, and drop tolerance; wasm previously returned a *new* view per call, so a second call raced the first for the reader lock, and it now memoizes exactly as native does. Hidden buffering is **not** equal and is not promised: native may hold up to `max` already-materialized items after close, discards up to `max - 1` on mid-batch abandonment, and drops rather than drains datagrams still queued natively at close time (`2048 + max` effective buffering per server session, `256 + max` per client session). Wasm is not a draining backend either — its datagram source runs at `highWaterMark: 0`, delivering one chunk per `pull`, and `close()` releases the pending backlog before closing the controller — so both backends drop their close-time backlog and only a chunk already handed to the wasm controller survives. On a clean peer close the delivered tail therefore depends on the configured native batch size and no count is guaranteed. The facade's own incoming queue is a **fixed internal bound** (256 datagrams and 256 KiB, whichever is hit first) that **drops the oldest** entry and releases its reservation at once — the fixed equivalent of the W3C `incomingHighWaterMark`, which is not exposed. Drops are counted in `metricsSnapshot().datagramsDropped`. The facade subscribes at construction, so datagrams that arrive before the first read are **retained up to that bound** and a late reader receives the most recent ones in order, as on native; datagrams arriving after `cancel()` are released on arrival and counted as dropped. Because the bound is small next to the per-session byte budget, a consumer that never reads (a streams-only app) holds at most 256 KiB of reservations and never pins the session's budget. See `docs/SPEC.md` → "Incoming datagram delivery" |
| `incomingBidirectionalStreams` | `ReadableStream` of W3C `{ readable, writable }` pairs | Same | Equal. Server sessions end it cleanly on every session end, idle timeout included (cause on `closed`; wasm did not until 1.0.0, pinned by `test/engine-parity.test.ts`); the browser-shaped client facades (`WebTransport`, `WasmWebTransport`) instead error it on an idle timeout, per the W3C cleanup algorithm; see "Known divergences" |
| `incomingUnidirectionalStreams` | `ReadableStream` of `WebTransportReceiveStream` | `ReadableStream` of `ReadableStream<Uint8Array>` | **Equal within the contract.** The native element type is a superset (a `ReadableStream` carrying extra reset/stop members); `/portable` promises only the `ReadableStream<Uint8Array>` both provide |
| `createBidirectionalStream(options?)` | W3C pair on the native handle, the same resource the session's incoming streams use (until 1.0.0 a `Duplex.toWeb` adapter, which never resolved `writer.close()` while the peer's half was open, put code 0 on every `abort()`/`cancel()`, tore down the writable on `cancel()`, and took strings but refused `ArrayBuffer`) | Native W3C pair | **Equal**, pinned by `test/engine-parity.test.ts`: `writer.close()` resolves once the FIN is acknowledged; `abort(reason)` and `cancel(reason)` send the reason's code (number, `{ streamErrorCode }` or `WebTransportError`); cancelling the readable leaves the writable usable; `BufferSource` chunks are taken and anything else is refused with a `TypeError`; an open with no stream available (its own cap reached, or no stream credit from the peer) rejects at once with `E_LIMIT_EXCEEDED` on both, and with `waitUntilAvailable` waits at most `backpressureTimeoutMs` (`E_BACKPRESSURE_TIMEOUT`) or until the session ends (`E_SESSION_CLOSED`), client and server, bidi and uni (until 1.0.0 a native open without peer credit waited with no bound, `waitUntilAvailable` or not); `waitUntilAvailable` waits for a slot on both; a read or write after the session ends fails with `E_SESSION_CLOSED`; aborting the writable leaves the readable usable (native `abort()` also stopped the readable until 1.0.0); a refused chunk sends nothing, so the peer sees no reset (native reset the send half with code 0 until 1.0.0) |
| `createUnidirectionalStream(options?)` | `WritableStream` on the native handle (until 1.0.0 `Writable.toWeb`) | `WritableStream<Uint8Array>` | **Equal**, with the same pins as the bidirectional row |
| Streams when the session ends | A read, write or writable `close()` on an open stream after a local or peer close fails with `E_SESSION_CLOSED` (`source: "session"`, no `streamErrorCode`), with or without a read pending at the close, and a second write fails the same way, on the server and the client; bytes and a FIN received before the close but not yet read are discarded | Same. A peer stream over the stream cap is refused with WebTransport application code 0 on both halves on both (mapped into the WebTransport range on the wire; until 1.0.0 native left the receive half of a refused bidi stream to quinn, which sent a raw STOP_SENDING 0), read as `E_STOP_SENDING` / `streamErrorCode: 0` | Equal (the native client write reported `E_INTERNAL` until 1.0.0; until 1.0.0 a native client stream with no read pending accepted the first write after the end, failed the next with `E_STREAM_RESET` or, never accepted by the server, with `E_STOP_SENDING` 0, and a wasm `writer.close()` resolved). Pinned by `test/engine-parity.test.ts` and, for every client and server engine pair, `test/cross-engine.test.ts` |
| Server `metricsSnapshot().backpressureWaitCount` / `backpressureTimeoutCount` (root servers) | Every failed budget attempt of a waiting server send / every send that timed out | Same; up to 1.0.0-rc.5 both read 0 on wasm because wasm sends never waited | **Equal, including meaning** (docs/METRICS.md). Exact counts under contention depend on wake timing on both engines. Pinned by `test/engine-parity.test.ts` |
| `metricsSnapshot()` | `{ datagramsIn, datagramsOut, streamsActive, queuedBytes }` | Same four fields | **Equal, including meaning.** `datagramsIn`/`datagramsOut` are cumulative counters; `streamsActive` is a live gauge; `queuedBytes` is *retained* bytes under the same reserve/release accounting the limit governor charges against on both backends — not cumulative traffic. After close both keep the final `datagramsIn`/`datagramsOut` (native server sessions used to read 0) and read `streamsActive`/`queuedBytes` as 0. Pinned by `test/engine-parity.test.ts`. `queuedBytes` differs in what it covers: native counts queued stream sends too, wasm only unread inbound bytes (see the flow-control windows row). `datagramsIn` differs for dropped datagrams: native counts every datagram it received, including those it then drops (over the ingress rate, over `maxDatagramSize`), wasm only those it delivered, so under drops the native count is higher. A stream the application drops holds its slot until the session closes on wasm, as native's W3C server streams do; native's root streams instead release it at garbage collection and count it in the native-only `streamsAbandoned`, which wasm omits (`test/wasm-abandoned-streams.test.ts`; docs/OPERATIONS.md, "Abandoned streams") |

### `PortableServer` and options

| Field | Native | WASM | Verdict |
|---|---|---|---|
| `backend: BackendKind` | `"native"` | `"wasm"` | Equal. The `backend` option takes `"native"`, `"wasm"` or nothing (the runtime's default); any other value throws `E_INVALID_ARGUMENT` (until 1.0.0 it started a native server). Pinned by `test/portable-server.test.ts` |
| `address: { host, port }` | Bound address; `port: 0` reads back the OS-assigned port; an omitted `host` binds `127.0.0.1`; `host` must be an IP literal (brackets stripped), anything else is `E_INVALID_ARGUMENT` | Same, with the same validator (`src/bind-host.ts`) and message | Equal (the root native `createServer` alone defaults to `0.0.0.0`). Pinned by `test/engine-parity.test.ts` |
| `certHashBase64?: string` | `undefined` | SHA-256(DER) of the default cert | **Deliberately optional.** Wasm clients pin a hash; native clients chain-validate. The only optional field in the contract, and typed as such |
| `close(): Promise<void>` | Wraps `WebTransportServer.close()` | Wraps `WasmWebTransportServer.close()`, which awaits `WasmTransportManager.close()` | Equal — resolves to `undefined` on both |
| `tls.certPem` / `tls.keyPem` | Required: an empty or missing pair rejects with `E_TLS`, and a half-specified pair with `E_INVALID_ARGUMENT` (the root `createServer`'s development self-signed fallback is not reachable through `/portable`) | Optional when `allowSelfSigned`; otherwise an empty pair rejects with `E_TLS`; a half-specified pair is `E_INVALID_ARGUMENT` | Equal where supplied |
| `tls.allowSelfSigned` | **Rejected** at `createServer` with `E_UNSUPPORTED_ARGUMENT` (a `wasm-only` message) | Generates a short-lived self-signed cert | **Wasm-only, and it fails loudly.** Native refuses rather than silently serving a certificate the caller did not choose. Together with `certPem`/`keyPem` it is refused on both backends with `E_INVALID_ARGUMENT` (until 1.0.0 native accepted the pair and ignored the flag, and wasm served the PEM pair) |
| `limits.maxStreamsPerSessionBidi` / `maxStreamsGlobal` / `backpressureTimeoutMs` | Honoured; defaults `200` / `50000` / `5000` | Honoured; identical defaults (`DEFAULT_WASM_LIMITS`) | Equal, defaults and per-field ranges included (one table, `src/limit-ranges.ts`; `0` accepted for the stream caps on both). Wasm alone adds the cross-field checks and a u32 ceiling listed in `docs/SPEC.md`, "Accepted limit ranges". Pinned by `test/engine-parity.test.ts` (`LIMIT_RANGES`). Both engines count the per-session stream caps per WebTransport session, peer-opened and own streams against one cap per type (wasm counted them per QUIC connection, shared by its sessions, until 1.0.0; pinned by `test/wasm-multi-session.test.ts`). QUIC lets a peer open the cap plus 16 streams of each type per session on both engines, so the caps, not QUIC, refuse streams: wasm left quinn's default of 100 per connection in place until 1.0.0, which stopped a session at 99 concurrent bidi streams whatever its cap (pinned by `test/engine-parity.test.ts`) |
| `log` / `debug` | `PortableLogEvent` `{ type, level, msg, ... }`: native `{ level, msg, sessionId?, peerIp?, peerPort? }` events gain `type: "log"` (native messages are free text); redaction off under `debug` | `PortableLogEvent`: the wasm `{ type, ...fields }` events gain `level` (failures and refusals `"warn"`, lifecycle `"info"`) and `msg` (the type plus its `detail`); PEM fields stripped unless `debug` | **Equal shape.** Both deliver `type`, `level` and `msg`; the `type` vocabulary and the extra context fields are backend-specific, and neither is promised portably |

### Session shutdown on the wire

These rows cover how a session close, a drain, and a stream error actually reach
the peer. **Two of the five capsule/remap behaviors below are implemented on both
backends (`WT_CLOSE_SESSION`, `WT_DRAIN_SESSION`), plus the
`WT_APPLICATION_ERROR` remap; `GOAWAY` is native-only and buffered-stream reject
is wasm-only, both by design** — see section 3. The last row is not a capsule at
all but the close *values* a server shutdown puts on the wire, and it is the one
recorded divergence here. The evidence that matters here is Chromium, not
native-to-native: a QUIC `CONNECTION_CLOSE` looks like a valid close to another
copy of ourselves while telling a browser nothing, which is exactly how the old
interop gates passed while the defect was live.

| Behavior | Native | WASM | Implementation source | Implementation evidence |
|---|---|---|---|---|
| `WT_CLOSE_SESSION` capsule (send + receive) | `implemented` | `implemented` | `crates/native/src/{session_registry.rs,client.rs,lib.rs}` (via the fork's `Connection::close_session`); `crates/wasm/src/{capsule.rs,endpoint.rs}` | Real Chromium reads back both fields on both backends: `tools/interop/tests/edge-cases.pw.ts`, `tools/interop/tests/interop-expanded.pw.ts`, `tools/interop/tests-wasm/wasm-server.spec.ts`. Backend-to-backend: `packages/webtransport/test/parity-error-close.test.ts` ("close code and reason cross the wire from the peer"). WASM unit: `crates/wasm/src/endpoint_tests.rs::primary_session_close_conveys_code_and_reason_over_capsule` |
| `WT_DRAIN_SESSION` capsule (send + receive) | `implemented` | `implemented` | `crates/native/src/{session_napi.rs,session_registry.rs,client.rs}` over the fork's `drain_session`/`draining`; `packages/webtransport/src/{index.ts,portable.ts,portable-native.ts}`; `crates/wasm/src/{capsule.rs,endpoint.rs}` | `packages/webtransport/test/parity-facade-lifecycle.test.ts` ("draining resolves on a peer drain, and the session stays usable") runs on **both** backends. WASM unit: `crates/wasm/src/endpoint_tests.rs::drain_capsule_notifies_the_peer_without_closing_the_session` |
| `WT_APPLICATION_ERROR` remap (§4.4, QUIC stream codes only) | `implemented` | `implemented` | fork `wtransport/src/stream.rs` (`reset`/`stop` take a `u32` and map it); `crates/wasm/src/wt_error.rs` | Chromium round-trips the code on both backends: `tools/interop/tests/interop-expanded.pw.ts` and `tools/interop/tests-wasm/wasm-server.spec.ts` ("stream reset code round-trips … through the remap"). Both were verified to fail when the server shifts the code by one |
| Close code/reason on `server.close()` | Code `3993`, reason `E_SERVER_CLOSING` — a stable, well-known pair alongside `3990` (idle) and `3992` (limit exceeded); see `docs/SPEC.md`, "Server shutdown close semantics" | Code `0`, reason `"endpoint closed"` — a plain application close. A client of either engine observes `{ closeCode: 0, reason: "endpoint closed" }`, and a client of either engine observes native's pair as `{ closeCode: 3993, reason: "E_SERVER_CLOSING" }` (the wasm client dropped the peer's CONNECTION_CLOSE reason until 1.0.0, reading `""`; all four client × server pairs pinned by `test/cross-engine.test.ts`) | `crates/native/src/{lib.rs,server.rs,server_napi.rs}` + `packages/webtransport/src/server-close.ts`; wasm: `packages/webtransport/src/backend-wasm.ts` (`wt_close_all(eid, 0, "endpoint closed")`) and `packages/webtransport/src/backend.ts` (`WasmTransportManager.close()` marking owned sessions `{ code: 0, reason: "endpoint closed" }`) | `packages/webtransport/test/liveness-close-contract.test.ts` (native, literal values pinned); `packages/webtransport/test/parity-error-close.test.ts` ("server shutdown close values are backend-specific and pinned") asserts the pair on whichever backend is selected; `packages/webtransport/test/cross-engine.test.ts` pins what each client engine reads from each server engine |

**`draining` is wire-driven on both backends, with the local-close fallback
kept.** It resolves on a received `WT_DRAIN_SESSION` (and, on native, a received
`GOAWAY` — the fork folds both into one signal), and *also* on the local
`close()` path and on `closed`. Those fallbacks are deliberate: a peer that never
drains must not leave consumers waiting forever.

**The shutdown close pair is a live divergence, not an oversight.** Native has a
server-owned session registry, so "the server is shutting this session down" is a
state it can name; every native shutdown path therefore emits `3993` /
`E_SERVER_CLOSING`. Wasm has no such distinction to make: `WasmTransportManager`
is one endpoint manager shared by clients and servers, and its `close()` is the
same call whether a `/wasm` server is shutting down or a client is releasing its
own endpoint. Emitting a server-shutdown code from that path would put
`E_SERVER_CLOSING` on the wire when a *client* closes, which is worse than the
divergence. Aligning wasm needs a server-owned close path first, so the value is
recorded here rather than changed. Native remains the authority for the code:
`docs/SPEC.md` documents the pair, and the wasm value is pinned by the parity
test above so it cannot drift silently either.

**The native backend builds a vendored copy of the fork**
(`vendor/wtransport-fork/`: rev `c1888a89` on branch
`fix/cancellation-safe-frame-reads`, which stacks on `feat/qpack-dynamic`,
`feat/track1-conformance` and `feat/0rtt`, plus local commits), which is where `close_session`, the drain/GOAWAY
methods, the §4.4 remap, and the dynamic QPACK decode + encoder machinery live.
See `docs/FORK_MAINTENANCE.md`.

---

## 3. Intentional backend-specific extensions

Nothing in this section is a parity gap. Rows marked **Experimental** ship in
1.0 but may change in a 1.x minor (`docs/SPEC.md`, "Experimental surfaces"). Each row is a capability one backend
has and the other deliberately does not, which is why none of them appear on the
`/portable` contract — the compile-time assertions in
`packages/webtransport/test/public-surface-contract.test.ts` fail if any of them
leak onto it.

| Capability | Lives on | Why it is not portable | Evidence |
|---|---|---|---|
| `ServerSession.goAway()` — connection-scoped H3 `GOAWAY` | Native root surface | **Deliberate non-goal on wasm:** the wasm h3 module has no control-stream `GOAWAY` handling, and wasm signals session drain only. Promising it on `/portable` would be a lie | `packages/webtransport/test/native-goaway.test.ts`: a native server calls `goAway()` and the native client peer observes it — its `draining` settles while the session stays usable (a fresh stream still opens). Negative control: without the send, `draining` stays pending on the wire. **Scope caveat:** native is single-session-per-connection, so `GOAWAY`'s real use is a server-initiated graceful-shutdown signal ("don't start new sessions"); the "refuse a second session" enforcement is not reachable through the public API |
| Buffered-stream reject (`WT_BUFFERED_STREAM_REJECTED`) | WASM | **n/a on native:** native is single-session, so there is no unassociated-stream buffer to reject from | `crates/wasm/src/endpoint_tests.rs::unassociated_wt_stream_is_rejected_with_buffered_stream_rejected` |
| `WebTransportServer.sendDatagramMirror(targets, payload)` — one payload to many sessions across one Node-API crossing | Native root surface | **Deliberate non-goal on wasm, and a stronger case than batched sending.** The API's entire content is amortizing the Node-API crossing, which wasm does not have, *and* the wasm backend has no session registry to fan out through — a portable promise would be a caller-side loop wearing a server method's name. Its semantics are native-shaped too: the envelope is a set of per-target failures (not the batch API's prefix), it never parks, and it is owner-scoped by server id. Send-side sibling of the native-only `sendDatagramBatch` row above | `packages/webtransport/test/native-datagram-mirror.test.ts` (set-not-prefix envelope, owner scoping across two servers, duplicates, copy-before-return, one-payload peak reservation, the cap and its split-equals-union rule, metrics); `packages/webtransport/test/public-surface-contract.test.ts` (absent from `PortableServer` at compile time and from the live portable server of both backends at runtime) |
| **Experimental.** `WebTransportServer.sendDatagramMirrorPaced(targets, payload)` + `readMirrorReports(max?)`, turned on by `ServerOptions.egressPacer` (env fallback `WEBTRANSPORT_PACER_PPS`) — the same fan-out handed to the native egress pacer's schedule, with per-target outcomes drained out of band | Native root surface | **Native-only for the same reasons as the row above, plus one of its own:** the schedule is an OS thread inside the addon, which wasm has no counterpart for. Kept separate from `sendDatagramMirror` deliberately — the paced envelope reports *admission*, not delivery, and folding the two would change what the synchronous contract's success count means | `packages/webtransport/test/native-datagram-mirror-paced.test.ts` (admission as a set with a bogus id mid-list, deferred reap and retry reports, owner scoping, duplicates behind a drain barrier, starved governor, ring FIFO/max/overflow, the `drained + dropped == deferredFailures` identity, metrics, and the pacer-off typed error); `native-egress-pacer-option.test.ts` (the option without the env, one process-wide configuration, env fallback, validation); `native-datagram-mirror.test.ts` passing 15/15 with `WEBTRANSPORT_PACER_PPS` set is the falsifier that the synchronous path is untouched |
| Explicit QUIC flow-control windows: `limits.streamReceiveWindow`, `limits.receiveWindow`, `limits.sendWindow` | Native root `LimitsOptions` (server and client) | **Native-only.** They configure quinn's transport (`QuicTransportConfig`), and the wasm backend exposes no transport config. Omitted (the default), each window is derived from its byte governor as before. Set, only the advertised window moves. Not on `WasmLimitsOptions` or `PortableLimits`. The wasm engine derives the same windows from the same governors (with a 16 KiB floor on the stream window so HTTP/3's own streams fit), per session a connection may carry, on every client config including the process-shared 0-RTT one (until 1.0.0 it kept quinn's defaults: 1.25 MB per stream, no connection receive limit, 10 MB send window; the shared 0-RTT client also kept quinn's 100 streams and ignored `idleTimeoutMs` and `congestionControl`). Stream sends: native queues up to `maxQueuedBytesPerStream` per stream ahead of QUIC, charged to the send half of the session and global caps and shown in `queuedBytes`; wasm writes straight into QUIC's send buffer, uncharged, bounded by the windows. A writer whose peer does not read completes writes, then waits and fails with `E_BACKPRESSURE_TIMEOUT` after `backpressureTimeoutMs` on both, native accepting about one stream budget more first (pinned by `test/engine-parity.test.ts`) | `packages/webtransport/test/flow-control-windows.test.ts` (derived defaults, explicit override, governors untouched); `packages/webtransport/test/public-surface-contract.test.ts` (present on the root `LimitsOptions` and absent from the wasm and portable limits at compile time; a root server accepts all three and the addon applies them); `docs/OPERATIONS.md` ("Flow-control windows") |
| **Experimental.** Multi-process binds: `ServerOptions.reusePort`, `quicLb` (QUIC-LB connection IDs) and `reusePortSteering` (BPF `SK_REUSEPORT` steering), plus the balancer-side decoders `decodeQuicLbServerId` / `decodeQuicLbConfigRotation` / `quicLbCidLength` | Native root surface | **Native-only.** All three act on the server's own UDP socket and quinn's connection-ID generator. The wasm backend binds no socket of its own and issues no connection IDs. `reusePort` is unix-only and steering is Linux-only (`E_UNSUPPORTED_ARGUMENT` elsewhere) | `packages/webtransport/test/native-reuse-port.test.ts`, `native-quic-lb.test.ts`, `native-reuse-port-steering.test.ts`; `docs/OPERATIONS.md` ("Multi-process binds", "QUIC-LB connection IDs") |
| **Experimental.** Native stream sink: `openReadSink()` / `SinkReader` (ring drained off the JS event loop into a `SharedArrayBuffer` for a Worker) and the `E_SINK_*` codes | Root surface and native streams; the wasm W3C streams carry the same `openReadSink` | **Shape parity, not latency parity.** Same TS API, ring layout and `SinkReader` on both backends. On wasm the producer is a TypeScript ring writer on the main thread, so a saturated loop still delays production (`docs/RFC_STREAM_SINK.md` §7) | `packages/webtransport/test/sink-native.test.ts`, `sink-wasm.test.ts`; `public-surface-contract.test.ts` (every `E_SINK_*` code is on `ErrorCode`) |
| WebTransport stream credit (`WT_MAX_STREAMS`): the wasm engine grants its peer stream credit by capsule, each the configured `maxStreamsPerSession*`, and honours the credit a peer grants (`docs/WASM_PROTOCOL_SCOPE.md`, "WebTransport session flow control") | WASM backend (both ends) | **Wasm-only; native neither sends nor reads the capsules** (wtransport has no session flow control); Safari on macOS 26 needs them. What a client sees when it opens past the server's per-session cap therefore depends on the pair: a wasm client of a wasm server has no credit and its open rejects at once with `E_LIMIT_EXCEEDED` (or waits under `waitUntilAvailable`), while in every pair with a native end the open succeeds and the server refuses the stream with `STOP_SENDING` code 0, so the first writes fail with `E_STOP_SENDING`. A server open past the client's cap runs out of credit on both engines (wasm: the client's capsule credit; native: the client's QUIC stream limit, its cap plus 16), with the same results. **Known wasm limitation:** the grant travels by capsule after the session is up, so a wasm end opening past a wasm peer's cap within that first round trip has not seen the credit yet, and the peer closes the session with `WT_FLOW_CONTROL_ERROR` (`E_PROTOCOL: WebTransport flow control violated`) instead of refusing the stream | `packages/webtransport/test/cross-engine.test.ts` ("a client open beyond the server's stream cap", all four pairs pinned); `packages/webtransport/test/engine-parity.test.ts` ("… without peer stream credit", server side, bidi and uni, equal on both); `crates/wasm/src/flow_control.rs` unit tests |
| Cross-stream read group (default ON; `WEBTRANSPORT_STREAM_READ_GROUP=0` opts out): server-accepted incoming readables are fed by one process-level native group, so every stream whose read completed while the event loop was busy crosses Node-API in one `next()` | Native backend, **server side only** | **Native-only, and server-only within native.** It amortizes Node-API crossings, which wasm does not have: wasm readables are fed by the wasm stream's own `onData` (direct pull). Native **client** readables always pull the addon directly, one crossing per read. The same contract on every path: no read-ahead, demand-driven, terminal events never merged | `packages/webtransport/test/native-readable.test.ts` (group pump, demand credit, teardown across batches, the `=0` opt-out); `crates/native/src/read_group.rs` unit tests (crossing caps, release on take); `docs/SPEC.md` ("Cross-stream read group"); `docs/OPERATIONS.md` ("Cross-stream read group") |
| **Experimental.** Incoming stream chunk batching (`WEBTRANSPORT_STREAM_BATCH_BYTES`, off by default) | Native backend | **Native-only.** It coalesces Node-API crossings, which wasm does not have. Changes chunk sizes only | `packages/webtransport/test/stream-chunk-batch.test.ts`, `stream-chunk-batch-reset.test.ts`; `docs/SPEC.md` ("Incoming stream chunk delivery") |
| Client log events: `ClientOptions.log` / `debug` | Native root `connect()` | **Native-only as an option.** Native `connect()` delivers `{ level, msg, sessionId?, peerIp?, peerPort? }` events — a failed connect (`connect failed: <E_CODE>`), a server refusal (`session refused by the server: E_LIMIT_EXCEEDED`/`E_RATE_LIMITED`), an idle timeout, a server shutdown, a local stream-cap refusal, a native backpressure timeout (datagram send, stream write, stream read) and the first abandoned stream — each at most once per session; `debug` adds the connect error chain, the server's `host:port` and `sessionId`/`peerIp`/`peerPort` (vocabulary and redaction: `docs/SPEC.md`, "Client log events"). The wasm client takes no `log` or `debug`: `connectWasm`, `connectWasmUnified` and `createUnifiedClient` refuse both as unknown keys. Its only log path is `WasmTransportManager.setLog(log, debug)` on the manager `connectWasm` returns, which is set after that connect, so the connect's own failure is never delivered; the manager's events are `{ type, ...fields }` (`handshake_failed`, `session_established`, `session_closed`, `limit_exceeded`, `rate_limited`, ...), not latched, and `debug` there only keeps PEM fields. Neither W3C constructor (`new WebTransport(url, options)`, `WasmWebTransport`) takes `log` or `debug` | `packages/webtransport/test/client-log.test.ts`; `crates/native/src/client_log.rs` unit tests |
| `releaseNativeMemory()` | Native root surface | Node-API allocator release; there is no wasm or portable analogue | `packages/webtransport/test/internal-*.test.ts` (native memory lane) |
| `exportTicketVault()` / `importTicketVault()`, `connect()`, `metricsToPrometheus()` | Native root surface | Node-stream client and Node-API-shaped ticket vault | Frozen in `public-surface-contract.test.ts` |
| Keep-alive and congestion-control knobs | Native root surface (`WebTransportServer`) | No wasm server equivalent; would silently no-op if promised portably | `packages/webtransport/test/tls.test.ts` |
| SNI cert map and live TLS rotation: `sni`, `unknownSniPolicy`, `updateCert`, `updateTls`, `replaceSniCerts`, `upsertSniCert`, `removeSniCert`, `setUnknownSniPolicy`, `tlsSnapshot` | Both (`WebTransportServer` on native, the `/wasm` server from `createServer`) | **Implemented on both** (`packages/webtransport/src/wasm-create-server.ts`). The error codes follow one rule on both engines: a rotation refused because the certificate or key material is invalid is `E_TLS`; a malformed request (an invalid or duplicate `serverName`, an invalid `unknownSniPolicy`, malformed update JSON, SNI management without a default certificate) is `E_INVALID_ARGUMENT`; wasm derives the code from the `E_*:` prefix of the Rust refusal (`packages/webtransport/src/backend.ts`). `removeSniCert` / `sniRemove` of an unknown name is `E_INVALID_ARGUMENT` on both engines (wasm applies nothing from a refused batch), and both cap the SNI map at 1024 entries (`E_LIMIT_EXCEEDED`). A half-specified `certPem`/`keyPem` pair is `E_INVALID_ARGUMENT` on both. Every method's argument is type-checked before either engine sees it, by one shared checker (`packages/webtransport/src/server-tls-args.ts`): a missing or non-object argument, a PEM field that is not a string or `Uint8Array`, an `sni`/`sniUpsert`/`replaceSniCerts` that is not an array of entries with a string `serverName`, an `sniRemove` that is not an array of strings, a non-string `removeSniCert` name and an `unknownSniPolicy` other than `"reject"`/`"default"` (`setUnknownSniPolicy(undefined)` included) are `E_INVALID_ARGUMENT` on both (until 1.0.0 native reported several of them as `E_INTERNAL` and wasm let some through, applied `undefined` as "no change", or threw a raw `TypeError`). A server `tls.caPem` (non-empty) or `tls.serverName` on `createServer` or `updateTls` is `E_UNSUPPORTED_ARGUMENT` on both (wasm called them unknown keys until 1.0.0). Pinned by `test/engine-parity.test.ts`. `tlsSnapshot()` returns `sniServerNames` (normalized, sorted) and `unknownSniPolicy` on both. SNI names are normalized identically (trim, trailing dots, IDNA/punycode, lowercase; one `*.` wildcard shape), stored, matched at handshake (exact, then single-label wildcard), matched for removal and echoed in refusals in that form; two entries of one `sni`/`sniUpsert` batch that normalize alike are `E_INVALID_ARGUMENT` on both. Both engines run `crates/conformance/sni-server-names.json`. The wasm binary carries the IDNA tables (about 185 KB). `updateTls` is the same patch on both engines (`ServerTlsUpdate`: optional `certPem`/`keyPem`, `sni` whole-map replacement where `[]` clears, `sniUpsert`, `sniRemove`, `unknownSniPolicy`; an omitted field keeps its value, edits apply as replace, then remove, then upsert, and a refused patch changes nothing). The one engine difference left is that native refuses SNI or policy changes on a server created without an explicit default certificate unless the patch supplies the pair; the single-purpose methods behave the same on both. The `/portable` surface does not expose these methods | `packages/webtransport/test/tls.test.ts` (native); `crates/native/src/server.rs` unit tests (codes); `crates/conformance/sni-server-names.json` (shared name rules, run by `crates/native/src/server_tls.rs` and `crates/wasm/src/server_tls.rs`); `packages/webtransport/test/wasm-create-server.test.ts` (wasm) |
| `serveOverUdp`, `UdpTransport` injection, `DirectSocketsUdpTransport`, `InMemoryRelay`, ticket-store hosts, `generateCert`, `certHashBase64` pinning | `/wasm` | IWA / bring-your-own-socket model with no native counterpart | `packages/webtransport/test/wasm-*.test.ts` |
| **Experimental.** Wasm engine internals: the raw `WasmModule` ABI, the `WasmSession`/`WasmStream` constructors and their `conn`/`handle` fields, `WasmTransportManager` beyond `close()`, `metricsSnapshot()` and `setLog()`, `WasmWebTransportServer.unwrap()`, `selectBackend` and the `W3C*` helpers | `/wasm` | The engine's own plumbing, exported for custom hosts and tests; no native counterpart | `packages/webtransport/test/experimental-markers.test.ts` (tags match `docs/SPEC.md`) |
| `tls.allowSelfSigned` | `/portable` options, wasm-honoured only | Accepted in the options type but **rejected loudly** on native (`E_UNSUPPORTED_ARGUMENT`), as is an empty PEM pair (`E_TLS`), so callers cannot ship an unintended certificate. Beside `certPem`/`keyPem` it is `E_INVALID_ARGUMENT` on both backends | `packages/webtransport/test/portable-server.test.ts` ("rejects wasm-only allowSelfSigned on the native backend", "requires a certificate on the native backend instead of generating one", "refuses allowSelfSigned together with a PEM pair on the native/wasm backend") |
| `wasmOptions` (`strictW3CErrors`, `datagramsReadableType`) | `/portable` options, wasm-honoured only | The W3C facade options each wasm server session is built on; validated when the server starts (`E_INVALID_ARGUMENT`), ignored on native, whose sessions have no facade to configure. Until 1.0.0 it also took `congestionControl`, `allowPooling`, `requireUnreliable` and `serverCertificateHashes`, which nothing applied to a server session; they are unknown keys now | `packages/webtransport/test/portable-server.test.ts` ("wasmOptions reach the wasm server sessions", "invalid wasmOptions fail createServer on the wasm backend") |
| Callback-style `onDatagram` / `onIncomingStream` | `/wasm` (`WasmServerSession`, deprecated) | Back-compat only; mutually exclusive with the W3C surface on the same session | `packages/webtransport/test/wasm-server-session-parity.test.ts` |
| `rateLimits` names | Both | The native names (`streamsPerSec`, `streamsBurst`, `datagramsPerSec`, `datagramsBurst`) are canonical and accepted on both; wasm also takes its engine's names (`streamOpens*`, `datagramsIngress*`) as aliases, same validation and effect, and refuses one limit named both ways with `E_INVALID_ARGUMENT`. `handshakesBurstPerPrefix` is native-only (unknown on wasm) | `docs/SPEC.md` ("Rate limits on `/wasm`"); `packages/webtransport/test/wasm-rate-limit-aliases.test.ts` |
| Dynamic QPACK blocked-streams posture | Both, configured differently | Native always advertises `SETTINGS_QPACK_BLOCKED_STREAMS = 0`; the wasm `enableDynamicQpack` preset uses 16. Capability parity, deliberate wire divergence. Out-of-range values are refused, not clamped, on both: `qpackMaxTableCapacity` outside `0..65536` is `E_INVALID_ARGUMENT` on both backends, and the wasm-only `qpackBlockedStreams` outside `0..128` is `E_INVALID_ARGUMENT` on wasm (native has no such option) | `docs/WASM_PROTOCOL_SCOPE.md`; `packages/webtransport/test/native-qpack.test.ts`; `packages/webtransport/test/strict-option-values.test.ts` |

### Excluded from the 1.0 surface (internal, native)

The native datagram reflector (`setDatagramReflector(rule | null)`: answer
matching datagrams in native under a per-server byte rule, never delivering
them to JS) is a capacity-campaign instrument and is **not** public API on any
backend. It, its `datagramReflect*` counters, the `serverReflectRingBypass`
getter and the `WEBTRANSPORT_NATIVE_REFLECT_RING_BYPASS` knob are reachable
only through the unstable `__TESTING__.serverInternals(server)` accessor
(`packages/webtransport/src/server-internals.ts`); see `docs/SPEC.md`, "Semver
rules". Evidence: `packages/webtransport/test/native-datagram-reflector.test.ts`
(behavior through the accessor, and absence from the public server and its
public snapshot); `public-surface-contract.test.ts` (absent from
`WebTransportServer` and `PortableServer` at compile time).

### Upstream-gated capabilities (native backend)

No native capabilities are `missing` for want of an upstream API any longer. The
two that were — 0-RTT and the dynamic QPACK table — are now implemented on the
`vmeansdev/wtransport` fork; the table is kept for history.

| Capability | Status | Notes |
| --- | --- | --- |
| Dynamic QPACK table | **implemented (on the fork)** | Was `missing` on stock wtransport 0.7.1 (the QPACK decoder was static-table-only, returning `DecodingError::DynamicNotSupported`, and local SETTINGS hardcoded capacity 0). The fork adds RFC 9204 dynamic-table decode, the local decoder stream (Section-Ack / Insert-Count-Increment / Stream-Cancellation), and the peer-sized encoder machinery. Native exposes it opt-in via `qpackMaxTableCapacity` / `enableDynamicQpack` (default 0 = static-only). `SETTINGS_QPACK_BLOCKED_STREAMS` is always 0, so native decodes + acknowledges the peer's table but never emits a dynamic-table *reference* on the single CONNECT exchange (an encoder may not reference an unacknowledged entry at blocked-streams 0). Interop/completeness, not throughput. Decode is covered by the fork's RFC 9204 Appendix B vectors; a Chromium interop test (`tools/interop/tests-qpack/`) proves native no longer rejects an advertised table |

Server-side capabilities that became available in wtransport 0.7.1 — congestion
control (`ServerOptions.congestionControl`) and keep-alive
(`limits.keepAliveIntervalMs`, clamped to `min(interval, idleTimeout/3)`) — are
implemented on native and no longer upstream-gated.

**0-RTT and dynamic QPACK are no longer upstream-gated.** The native backend now
depends on a fork of wtransport (`vmeansdev/wtransport` at rev `c1888a89`,
built from the vendored copy in `vendor/wtransport-fork/`) that adds `enable_0rtt`,
`connect_0rtt`, `SessionRequest::is_0rtt`/`handshake_confirmed`, and
0-RTT-rejection recovery — the exact APIs 0.7.1 lacked — plus the
`qpack_max_table_capacity` config method and the dynamic QPACK decode + encoder
machinery. The 0-RTT plumbing lives in `crates/native/src/zero_rtt.rs`; the QPACK
options thread through `crates/native/src/{client,server_napi,lib}.rs`. Both are
surfaced through the facade; see the implemented rows above and
`docs/FORK_MAINTENANCE.md` for the obligations the git dependency creates.

---

## 4. Environment and distribution evidence

| Surface | Implementation source | Implementation evidence | Release verification |
|---|---|---|---|
| Native addon path | `crates/native/src/{client.rs,lib.rs,limits.rs,rate_limit.rs,server.rs}` | `packages/webtransport/test/{acceptance,adversarial,backpressure,drain,fairness,hardening*,parity-*,tls}.test.ts` | `docs/release-status.json` still `pending` |
| WASM candidate path (coupled 1.0 target) | `crates/wasm/src/{bridge.rs,cert.rs,endpoint.rs,event.rs,h3.rs,lib.rs,verify.rs,server_tls.rs,congestion.rs}`; `packages/webtransport/src/{backend.ts,backend-wasm.ts,wasm-webtransport.ts,webtransport-like-wasm.ts,send-scheduler.ts,wasm-endpoint-pool.ts,ticket-store-hosts.ts,wasm-server-session.ts}` | `packages/webtransport/test/{wasm-*.test.ts,parity-*.test.ts}`; `tools/interop/interop-evidence-wasm.json` | `docs/release-status.json` still `pending` (earlier passes of `wasm-dynamic-qpack` / `wasm-multi-session` / `wasm-0rtt` / `wasm-facade-parity` were bound to a pre-rewrite candidate and must be regenerated); all `parity-*.test.ts` run on both backends via `@webtransport-bun/webtransport/portable` (`WEBTRANSPORT_PARITY_BACKEND=wasm` selects wasm) |

| Scenario | Implementation source | Evidence path | Release verification |
|---|---|---|---|
| Chromium native client ↔ native addon server | `tools/interop/{addon-server.ts,tests/*.pw.ts,playwright.config.ts}` | `tools/interop/interop-evidence.json` when generated by the workflow | `docs/release-status.json` still `pending` |
| Chromium native client ↔ wasm server | `tools/interop/tests-wasm/wasm-server.spec.ts`; `tools/interop/playwright.wasm.config.ts` | `tools/interop/interop-evidence-wasm.json` | `docs/release-status.json` still `pending` |
| IWA browser server proof | `examples/webtransport-wasm-iwa/{README.md,app.js,.well-known/manifest.webmanifest}`; `tools/interop/run-iwa.mjs` | `.release-evidence/iwa/*` (untracked run output; release evidence is stored outside the repo) | `iwa-direct-sockets` **pending**: the Chrome 150 proof is real but bound to a pre-alignment commit, so it does not carry to the rebound candidate |

### Surface stability labels

`docs/release-status.json` is canonical. Both `native` and `wasm` are currently
labelled `candidate`; neither is `stable`. Note that the *export lists* of all
four entrypoints (root, `/wasm`, `/portable` and the experimental
`/sink-reader`) are frozen by
`packages/webtransport/test/public-surface-contract.test.ts` regardless of the
stability label — freezing names is a semver promise about the API shape, not a
claim that the behavior behind unpassed gates is settled. See `docs/SPEC.md`,
"API stability and semver".

## Candidate notes

- The browser-shaped client facade is implemented as an additive surface.
- The wasm backend is a **candidate** toward coupled package 1.0.0 — not GA
  until `gaRequired` claims (including protocol bar + facade parity) pass.
- Protocol targets (dynamic QPACK, multi-session, 0-RTT) are required for
  coupled GA; see `docs/WASM_PROTOCOL_SCOPE.md`.
- Treat remaining differences as implementation progress or release-verification
  status, not as silent no-ops.
- Release verification always defers to commit-bound evidence in
  `docs/release-status.json`.
