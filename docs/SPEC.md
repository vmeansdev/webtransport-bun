# SPEC.md

The [production defaults register](defaults/README.md) tracks effective values, implementation references and calibration status.

## Package name (suggested)
`@webtransport-bun/webtransport`

## High-level API
The API provides:
- `createServer(options)` for in-process server.
- `connect(url, options)` for client.
- `new WebTransport(url, options)` as additive browser-shaped client facade.
- Sessions expose datagrams (Promise send + async iterable receive) and streams (Node streams).

All streams must use standard Node stream backpressure semantics (write() returns false + 'drain').

The same native engine is available to C and to languages that can call C, with its own contract:
[C_API.md](C_API.md).

## Protocol posture

Both backends speak the draft-02/07 wire format, because that is what Chromium
interoperates with and interop is the bar. Elements of draft-16 are adopted
**additively, where they are free** — a session close now travels as a
`WT_CLOSE_SESSION` capsule, drains as `WT_DRAIN_SESSION`, and stream error
codes go through the §4.4 `WT_APPLICATION_ERROR` mapping. The wasm backend
also grants and honours session flow-control credit by capsule
(`docs/WASM_PROTOCOL_SCOPE.md`), which Safari on macOS 26 requires. None of that changes
the wire format Chromium sees, and all of it is verified against a real browser
(`tools/interop/`).

This is **not** a claim of draft-16 conformance. Full conformance is blocked
upstream on `RESET_STREAM_AT`, which quinn does not implement; see
`docs/PARITY_MATRIX.md` for what is and is not present on each backend.

## W3C facade parity status (current)
Source of truth: `docs/PARITY_MATRIX.md` (W3C snapshot: `docs/w3c/w3c.github.io-2026-02-04.md`).

- Implemented in facade:
  - lifecycle (`ready`, `closed`, `draining`)
  - datagram duplex shape (`readable`, `writable`, `createWritable`, `maxDatagramSize`). `maxDatagramSize` is the configured `limits.maxDatagramSize` (default 1200), lowered to the QUIC path maximum once known; QUIC starts from a 1200-byte MTU (1161-byte payloads) until path MTU discovery raises it, which on wasm can still be running for a few milliseconds after `ready` (docs/PARITY_MATRIX.md, "Datagrams"). A write larger than it resolves and the datagram is discarded, as the W3C write algorithm specifies, so the writable stays usable; the session-level `sendDatagram()` keeps rejecting oversize payloads
  - datagram send options (`sendOrder`, `sendGroup`) with ownership validation + deterministic scheduling
  - stream creation/incoming stream surfaces; every stream readable is a readable byte stream, so `getReader({ mode: "byob" })` works on both engines
  - stream send options (`sendOrder`, `sendGroup`) with deterministic scheduling
  - On the native and WASM W3C client facades, each unidirectional send stream and each bidirectional writable (including accepted streams) has mutable `sendOrder`. The initial value defaults to zero. Assignments use Web IDL signed 64-bit conversion and affect subsequent writes and queued work awaiting dispatch in that send group. Higher values dispatch first, FIFO on ties. In-flight data is unaffected.
  - Stream `getStats()` returns a promise for a fresh snapshot, also after close. Send streams expose `bytesWritten` for successfully completed writes. Receive streams expose `bytesRead` for delivered application bytes, excluding unread buffered data and frames consumed through the separate sink API. For BYOB use `stream.getReader({ mode: "byob" })`. If an untracked pull-into or internal cancellation makes consumption uncertain, the snapshot omits `bytesRead`. A clean FIN allows counting the remaining queued bytes as the application drains them.
  - As permitted by the [W3C per-stream statistics algorithms](https://www.w3.org/TR/2026/CR-webtransport-20260730/#webtransportsendstream), only selected members are exposed. Neither facade reports per-stream transport `bytesSent`, `bytesAcknowledged` or `bytesReceived`. Application byte counts cannot establish transmission, contiguous acknowledgements or contiguous QUIC receipt.
  - browser-shaped stream control mapping (`writable.abort` -> reset, `readable.cancel` -> stopSending)
  - static capability `supportsReliableOnly`
  - `getStats()` connection counters (`bytesSent`, `bytesReceived`, packet counters, datagrams)
  - `congestionControl` option validation with explicit runtime mapping: `default` -> Cubic, `throughput` -> BBR, `low-latency` -> NewReno
  - `serverCertificateHashes` pinning support in native TLS verify path
  - `datagramsReadableType`: `"bytes"` creates ReadableByteStream with BYOB; `"default"` uses a normal ReadableStream. Message mode delivers zero-length datagrams. Byte mode consumes them and keeps the read pending for bytes or closure
  - `allowPooling`: when true, reuses pooled endpoints for compatible connects; when false, uses dedicated sessions
  - `requireUnreliable`: accepted; satisfied by QUIC/WebTransport transport capabilities
- Remaining parity tracking is in `docs/PARITY_MATRIX.md`, split into client-facade parity, portable server/session parity, intentional backend-specific extensions, and environment/distribution evidence.

## Pooling Semantics (allowPooling)

When `allowPooling: true`, the runtime uses **endpoint-level pooling**:

- **What is pooled:** `Endpoint` instances (UDP socket + TLS config) are reused per compatibility key.
- **What is not pooled:** Each `connect()` still creates a new `Connection` (new QUIC handshake + WebTransport CONNECT); sessions are independent.
- **Compatibility key dimensions:** scheme, host, port, SNI (`serverName`), TLS mode (`insecureSkipVerify`, `caPem`, `serverCertificateHashes`), `requireUnreliable`, requested congestion preference, and every option applied once when the endpoint is created: `limits.idleTimeoutMs`, `limits.keepAliveIntervalMs`, the QUIC flow-control windows (`streamReceiveWindow`, `receiveWindow`, `sendWindow`, including the values derived from the queued-byte limits), the per-session stream caps (`maxStreamsPerSessionBidi`/`Uni`), and `qpackMaxTableCapacity`/`enableDynamicQpack`. The key uses effective values (after defaults and clamping), so equivalent settings share an endpoint. Connects with identical key reuse the pooled endpoint; a differing value creates a separate pooled endpoint instead of inheriting the first caller's. The pool holds at most 256 endpoints: idle ones are evicted least-recently-used first, and a connect that needs a new endpoint while all 256 are in use fails with `E_LIMIT_EXCEEDED`.
- **Non-reuse conditions:** Different origin, TLS config, or transport options; `serverCertificateHashes` is incompatible with pooling (rejected at validation).
- **wasm client pool (`connectWasm` with `allowPooling`).** The pool key is built from effective (normalised) values, so equivalent settings share a manager: scheme, host, port, SNI, `requireUnreliable`, `congestionControl`, the TLS mode (accept-any or the SHA-256 of `caPem`), the local `addr` and the `peerAddr` the endpoint talks to, the full normalised `limits`, `wtMaxSessions`, the effective `qpackMaxTableCapacity`/`qpackBlockedStreams` (`enableDynamicQpack` folds into them), `enable0Rtt`, `shareProcess0RttTicketStore`, and the `ticketStore` object (by identity). WASM client entry points read each supplied configuration property once, including limits and hash entries, before dialing. Validation, CA fingerprinting, manager creation and wrapper cleanup use that snapshot. Module, UDP transport, logger and ticket store retain their identities. A pool hit never applies the first caller's values to a caller that asked for different ones, its destination included. `enable0Rtt` together with `allowPooling` is rejected with `E_UNSUPPORTED_ARGUMENT`, as on native.
  - **Lifetime.** A pooled manager that has been closed leaves the pool and is never handed out again. Each pooled connect holds a lease on its manager until its session closes (or the connect fails); eviction closes only idle managers (no lease, no live session), least recently used first. At the cap (32) with every manager in use, a connect that needs a new endpoint fails with `E_LIMIT_EXCEEDED`.
  - **Transport ownership.** After option validation `connectWasm` owns the `UdpTransport` it was given. A new manager closes it when the manager closes (explicitly, by eviction, or on a failed connect); on a pool hit the caller's unused transport is closed before `connectWasm` returns, and the pooled manager keeps its own. Validation errors are thrown before ownership moves. A manager that is not pooled closes itself, and releases its transport, once its QUIC connection has ended (the engine ends it one handshake timeout after the last session closes), so a program that only calls `session.close()` can exit; it is a single-connection manager. A pooled manager stays in the pool, with its socket, until it is closed or evicted.
  - **W3C connect-time options.** `connectWasm`, and through it `connectWasmUnified` / `createUnifiedClient`, takes the W3C options native takes on `new WebTransport(url, options)` and applies them to the connection: `allowPooling`, `requireUnreliable`, `congestionControl`, and `serverCertificateHashes` (the W3C array `serverCertificateHashes(cert)` returns; it pins exactly those SHA-256 digests, like `certHashBase64`). They are checked before anything is dialed, with the native constructor's validator, messages and `strictW3CErrors` names, so an invalid option leaves nothing established on the server: `allowPooling` with a pin is `E_UNSUPPORTED_ARGUMENT` named `NotSupportedError`, an empty array, a non-32-byte digest or a pin beside `certHashBase64` or `caPem` is `E_INVALID_ARGUMENT`, another algorithm `E_UNSUPPORTED_ARGUMENT`. `createUnifiedClient`'s wasm args are `connectWasmUnified`'s positional arguments plus every `WasmConnectOptions` field, `caPem` included.
  - **Trust options.** `certHashBase64` (comma-separated base64 SHA-256 pins) or `caPem` (the PEM CA roots to verify against, the only roots trusted) decides how a wasm client trusts the server; they are mutually exclusive. Only omitting a key means "no pin" or "no CA": a present `certHashBase64` or `caPem` must be a non-empty string, and `""`, a whitespace-only string, `null` or a non-string is `E_INVALID_ARGUMENT` naming the key, refused before anything is dialed on `connectWasm`, `connectWasmUnified` and `createUnifiedClient`. With neither key (nor `serverCertificateHashes`) the test build (`crates/wasm/pkg`, `dev-insecure`) accepts any server certificate, and the shipped build, which has no accept-any client, refuses with `E_TLS`. Until 1.0.0 an empty or `null` value read as omitted, so a test build accepted any certificate for `certHashBase64: ""`, and the shipped build's refusal was a plain `Error` with no code.
  - **Ticket store (client).** A `ticketStore` must be an object with `take()` and `put()` methods and is only used with `enable0Rtt: true`; anything else, or a store without `enable0Rtt: true`, is `E_INVALID_ARGUMENT` before anything is dialed on `connectWasm`, `connectWasmUnified` and `createUnifiedClient` (until 1.0.0 any value was accepted, a store without `enable0Rtt` was never called, and a value that was not a store failed in `manager.close()` with a raw `TypeError`). `ticketStore.take()` that rejects or does not settle within `limits.handshakeTimeoutMs` degrades the connect to a full handshake (no 0-RTT) and is reported through the manager's callback-error reporting (`onCallbackError`, `takeResourceError()`); a `put()` that rejects or does not settle within the same bound cannot hang `manager.close()`, which rejects and reports. A wasm server rejects `ticketStore` with `E_UNSUPPORTED_ARGUMENT` (it is a client-ticket option; the server keeps its ticket keys inside the engine).
- **Terminology:** Use "endpoint pooling" (reuse of `Endpoint`) — not "connection pooling" or "session pooling."

See `docs/PARITY_MATRIX.md` for parity status.

## requireUnreliable Invariant

On supported targets (Bun/Node/Deno on macOS/Linux/Windows), the transport backend is QUIC/WebTransport, which supports unreliable (datagram) delivery. Therefore `requireUnreliable: true` is satisfiable and accepted. This option participates in the pool compatibility key; connects with differing `requireUnreliable` values do not share a pooled endpoint.

## Error Model and Browser-Style Names

- **Stable `E_*` codes:** Transport errors expose a string `code`, such as `E_TLS` or `E_HANDSHAKE_TIMEOUT`. W3C operations that require a native `InvalidStateError` DOMException retain its standard numeric code. Examples are using a send group from another transport and querying native facade stats after a failed connection. The experimental `WasmCertRotator` rejects an invalid validity period with `RangeError`.
- **One option validator for both client APIs:** `connect()` and `new WebTransport()` run the same validation before anything is dialed. A malformed option (wrong type, unknown `congestionControl`, an empty `serverCertificateHashes`) is `E_INVALID_ARGUMENT`; a combination the client cannot honor is `E_UNSUPPORTED_ARGUMENT`: `allowPooling` with `serverCertificateHashes`, and (on `connect()`, the only API that takes it) `enable0Rtt` with `allowPooling`. `new WebTransport(url, options)` declares no `enable0Rtt` and ignores it, whatever its value, like any other unknown key; its `tls.insecureSkipVerify` and `strictW3CErrors` must be booleans and each `serverCertificateHashes` entry an object, as on `connect()` (until 1.0.0 a non-boolean `strictW3CErrors` read as `false` on all three W3C constructors, and a `null` entry threw a raw `TypeError`).
- **Deterministic browser name for validation:** `allowPooling + serverCertificateHashes` throws with `name: "NotSupportedError"` and `code: E_UNSUPPORTED_ARGUMENT`, whether or not `strictW3CErrors` is set (W3C mandates `NotSupportedError` here).
- **The addon refuses the same options itself:** a caller of the native addon that skips this validator gets the validator's codes. An unknown `congestionControl`, on a client connect and on server creation, is `E_INVALID_ARGUMENT` with the validator's message; a `serverCertificateHashes` entry whose algorithm is not `sha-256` is `E_UNSUPPORTED_ARGUMENT`, and one whose value is not 32 bytes `E_INVALID_ARGUMENT`, on a connect and on `exportTicketVault()` / `importTicketVault()` (until 1.0.0 the addon labelled all three `E_INTERNAL`). Two trust inputs together are `E_INVALID_ARGUMENT` there too, with the validator's message and order: `tls.insecureSkipVerify: true` beside a non-empty `tls.caPem`, then a non-empty `serverCertificateHashes` beside a `tls.caPem` or `tls.insecureSkipVerify: true` (until 1.0.0 the addon let skip-verify override a CA or a pin, and a pin override a CA, without an error). An option of the wrong type is `E_INVALID_ARGUMENT` there as well, never read as omitted: a boolean option that is not a boolean, a `serverCertificateHashes` that is not an array, a `tls` or `egressPacer` that is not an object, a `tls.caPem` or `tls.serverName` that is not a string, server options that are not a JSON object, and a port above 65535 (until 1.0.0 the addon used the default or clamped the port). A server with neither certificate nor key is `E_TLS` unless its `tls` carries `selfSigned: true`, which `createServer()` sends where it allows a generated certificate.
- **strictW3CErrors option:** When `strictW3CErrors: true` is passed to `connect()` or `new WebTransport()`, connect-path, session, and Web Streams facade errors use browser-style DOMException names while retaining `code: E_*`. Each mapped transport failure on either facade is a `WebTransportError` carrying its `E_*` code, named from the one table below with strict on and `WebTransportError` with it off, whatever the strictness of a session the facade wraps; `datagrams.createWritable()` on a closed transport throws `E_SESSION_CLOSED` (named `InvalidStateError` under strict, as W3C requires). Default is `false` for backward compatibility. Strict mode affects error surface only, not transport internals.
- **Mapping rules (when strictW3CErrors):** E_TLS → NetworkError; E_HANDSHAKE_TIMEOUT/E_BACKPRESSURE_TIMEOUT → TimeoutError; E_SESSION_CLOSED/E_SESSION_IDLE_TIMEOUT → InvalidStateError; E_STREAM_RESET/E_STOP_SENDING → AbortError; E_LIMIT_EXCEEDED/E_QUEUE_FULL/E_RATE_LIMITED → QuotaExceededError; E_INVALID_ARGUMENT → TypeError; E_UNSUPPORTED_ARGUMENT → NotSupportedError; E_INTERNAL → OperationError.
- **Session end on incoming-stream iteration:** A local `close()`, a peer application close and an idle timeout all end the Node-style incoming-stream iterators (`ClientSession.incomingBidirectionalStreams()` and its uni twin) and the server-session incoming readables (native `ServerSession`, `WasmServerSession`, and so the `/portable` server session on either engine) cleanly, without throwing; the cause is read from `closed` (`E_SESSION_IDLE_TIMEOUT` for an idle timeout). The browser-shaped client facades (`WebTransport`, `WasmWebTransport`) follow the W3C cleanup algorithm instead: a local `close()` or a peer application close closes `incomingBidirectionalStreams` / `incomingUnidirectionalStreams` (`done: true`), while an idle timeout errors them, so a pending or later `read()` rejects with `WebTransportError` `code: E_SESSION_IDLE_TIMEOUT` (named `InvalidStateError` under `strictW3CErrors`). `closed` still resolves with the close info. The facade `datagrams.readable` ends cleanly on an idle timeout. Only an unexpected transport failure throws, with one stable code and a single message. Opening a stream on an ended session rejects with `E_SESSION_CLOSED` (or `E_SESSION_IDLE_TIMEOUT` when the call raced the idle close); `E_LIMIT_EXCEEDED` is unchanged.
- **Unknown errors:** No broad catch-all; unmapped cases keep `name: "WebTransportError"`.
- **Close-reason-only codes:** `E_SERVER_CLOSING` is in the `ErrorCode` union and exported like its peers, but it is only ever produced as a `CloseInfo.reason` (with close code `3993`), never as a thrown `WebTransportError.code` — so it has no `strictW3CErrors` mapping. See "Server shutdown close semantics".

## TypeScript API (authoritative)

### Unknown option keys

Every options object this package defines refuses a key it does not declare,
with `E_INVALID_ARGUMENT: unknown option "<path>"` naming the first one (for
example `unknown option "limits.maxSesions"` or `unknown option
"tls.sni[0].bogus"`), before anything is bound or dialed. Only own enumerable
string keys are checked, and a key set to `undefined` is still refused. This
covers, on the root (native) entrypoint, `createServer` options and their
`tls`, `tls.sni[]`, `limits`, `rateLimits`, `egressPacer`, `quicLb` and
`reusePortSteering` objects; `connect()`, `exportTicketVault()` and
`importTicketVault()` options with their `tls`, `limits` and
`serverCertificateHashes[]` entries; and the argument
of `updateTls()` (and its `sni`/`sniUpsert` entries), `updateCert()`,
`upsertSniCert()` and `replaceSniCerts()`. On `/wasm` it covers
`normalizeWasmEndpointOptions`, `createWasmServer`, `serveOverUdp`,
`connectWasm`, `connectWasmUnified`, `createUnifiedClient` (with their
`serverCertificateHashes[]` entries), `createServer` /
`createIwaServer` (including `tls` and `tls.sni[]`), their `limits` and
`rateLimits`, and the wasm server's TLS update methods. The wasm `rateLimits`
accept the native names and their wasm aliases (see "Rate limits on `/wasm`"
below); the native-only `handshakesBurstPerPrefix` is unknown there. On
`/portable` it covers
`createServer` options, `tls`, `limits` and `wasmOptions`, on both backends.

Server callbacks are checked the same way: `onSession` must be a function and
`log`, when given, a function, or the server throws `E_INVALID_ARGUMENT:
<path> must be a function` before it binds. This covers the root
`createServer`, the wasm `createServer` / `createIwaServer`,
`serveOverUdp` and `createWasmServer` (its positional `onSession`), every wasm
entry point that takes the endpoint options (`log`), and `/portable`
`createServer` on both backends. Until 1.0.0 `onSession: 5` failed on the
first session and `log: 5` on the first event. A `createWasmServer`,
`connectWasm` or other wasm endpoint `addr`/`peerAddr` that is not a socket
address (`"127.0.0.1:4433"`, `"[::1]:4433"`) throws `E_INVALID_ARGUMENT`
naming both (until 1.0.0 a plain `Error`, "wt_new_endpoint failed"; on
`connectWasm`, `connectWasmUnified` and `createUnifiedClient` a junk `addr`
was accepted and a bad `peerAddr` was `E_INTERNAL`). Their `authority` must
be a string holding a `host` or `host:port` with nothing around it (no
scheme, path or user info), or the connect throws `E_INVALID_ARGUMENT`
before dialing (until 1.0.0 a non-string trapped inside the wasm module, an
empty one was `E_SESSION_CLOSED`, and a scheme or bad port `E_INTERNAL`). Any
other refusal from the engine's endpoint constructor (`createWasmServer`,
`connectWasm`, `serveOverUdp`) is a `WebTransportError` too: `E_INVALID_ARGUMENT`
for options the engine cannot read (reachable only by bypassing
`normalizeWasmEndpointOptions`), the TLS codes below for certificate material,
and `E_INTERNAL` for the rest; until 1.0.0 those were plain `Error`s. A
`serveOverUdp` `localPort: 0` (or wasm `createServer` `port: 0`) whose `bind()`
returns a transport that does not report the port it bound is
`E_INVALID_ARGUMENT` too, and the transport is closed (until 1.0.0 a plain
`Error`).
Stream-sink options (`openReadSink`) refuse unknown keys, `framing` included,
with their own code: `E_SINK_BAD_OPTIONS: unknown option "<path>"`.

Each of those objects, and the options object itself, must be a plain object
(an object literal or one with a `null` prototype). Only `undefined` means
"use the default": an array, a string, a number, a `Map`, a function or a
class instance is refused with `E_INVALID_ARGUMENT: <path> must be an object`
(`options must be an object` for the options object itself), never read as
omitted, on every entry point above and on both engines. Until 1.0.0
the `/wasm` and `/portable` entry points and the native `tls` objects took
`null` and other non-objects as omitted, or failed on them with a raw
`TypeError`. A server's options and its `tls` have no default, so on the
root, wasm and `/portable` `createServer` leaving either out is the same
`E_INVALID_ARGUMENT` (until 1.0.0 a raw `TypeError` on both engines).
`connect()` refuses a missing or unparsable URL with `E_INVALID_ARGUMENT`.

### `null` options

Only `undefined` or a missing key means "omitted". Any option set to `null`,
a container or a single field (`host`, `congestionControl`, `limits`,
`limits.maxSessions`, `rateLimits.handshakesBurst`, `tls.serverName`,
`ticketStore`, a callback, a boolean), is refused with `E_INVALID_ARGUMENT:
<path> must not be null` before anything is bound or dialed, on every entry
point listed under "Unknown option keys" on both engines and `/portable`
(stream-sink options keep their own code, `E_SINK_BAD_OPTIONS`). The same
message answers a `null` argument or list entry of the server TLS methods
(`updateTls(null)` is `tls must not be null`, `removeSniCert(null)`
`serverName must not be null`, `sniRemove: [null]` `sniRemove[0] must not be
null`) and a `null` `log` or `debug` on `connectWasm` and
`connectWasmUnified`, where they were reported as a wrong type. Until 1.0.0
some `null`s read as omitted and others were refused: `createServer({ host:
null })` bound `0.0.0.0` on native, every wasm `rateLimits` field and a wasm
server `congestionControl` took their defaults, and `connectWasm`'s
`ticketStore` and native `tls.serverName` / `tls.caPem` were ignored; a
refused `null` was reported as a wrong type (`must be a boolean`, `must be an
object`, `must be a finite number`). The W3C constructors keep their own
option rules (`docs/PARITY_MATRIX.md`). Pinned table-driven, every key of
every entry point, by `test/cross-engine/null-options.test.ts`.

The W3C-shaped constructors are the exception: `new WebTransport(url,
options)`, `new WebTransport(session, options)` and `new WasmWebTransport(session,
options)` ignore unknown keys, at the top level and inside `tls` and `limits`,
as a W3C dictionary does (`docs/PARITY_MATRIX.md`). Their options argument
follows WebIDL's dictionary conversion: `undefined` and `null` mean no
options, and anything else that is not a plain object (`5`, `"x"`, an array,
a function) is refused with `E_INVALID_ARGUMENT: options must be an object`,
where WebIDL throws a `TypeError`. On the URL constructor the package's own
containers keep the package rule, `null` included: `tls` and `limits` that
are not plain objects are `E_INVALID_ARGUMENT: tls must be an object` (until
1.0.0 a non-object options argument or `tls` was read as omitted). Pass the same options to
`connect()` to have them checked.

The two that wrap a session that is already connected take only the options
that apply to the facade, `strictW3CErrors` and `datagramsReadableType`. A
connect-time option (`congestionControl`, `allowPooling`, `requireUnreliable`,
`serverCertificateHashes`, `tls`, `limits`, and the wasm client's trust
options `certHashBase64` and `caPem`, which until 1.0.0 were ignored there as
unknown keys) is refused with
`E_INVALID_ARGUMENT: <option> cannot apply to an existing session; pass it when
connecting`, on both engines; pass it to `connect()` / `connectWasm`.
`toWasmServerSession(session, options)` (and `new WasmServerSession`) runs the
same checks when called, and, being no W3C constructor, refuses `null`, a
non-object and unknown keys as every package option does (until 1.0.0 it
checked nothing and the facade refused a bad option on the first stream
open). The
wrapper's `congestionControl` reports what the session was connected with.

### Boolean options

A boolean option is either omitted (its default) or a boolean. Any other value
(`1`, `"no"`) throws `E_INVALID_ARGUMENT: <path> must be a boolean` instead of
being read as truthy or falsy, and `null` is `<path> must not be null`. This covers, on the root entrypoint,
`createServer`'s `tls.allowSelfSigned`, `enable0Rtt`, `allowEarlySession`,
`enableDynamicQpack`, `reusePort` and `debug`, and the `tls.insecureSkipVerify`,
`allowPooling`, `requireUnreliable`, `strictW3CErrors`, `enable0Rtt`,
`enableDynamicQpack` and `debug` options of `connect()`, `exportTicketVault()` and
`importTicketVault()`, `tls.insecureSkipVerify` on `new WebTransport(url,
options)`, and `strictW3CErrors` on `new WebTransport(url, options)`,
`new WebTransport(session, options)` and `new WasmWebTransport(session,
options)` (where `null` is `must be a boolean` too); on `/wasm`, `enable0Rtt`, `shareProcess0RttTicketStore`,
`enableDynamicQpack` and `debug` wherever the endpoint options are accepted,
`allowPooling`, `requireUnreliable` and `strictW3CErrors` on `connectWasm`,
`connectWasmUnified` and `createUnifiedClient`, and `createServer`'s
`tls.allowSelfSigned`; on `/portable`, `createServer`'s `tls.allowSelfSigned`,
`debug` and `wasmOptions.strictW3CErrors`.
`SinkReader`'s `copy` throws `E_SINK_BAD_OPTIONS: copy must be a boolean`; a
stream open's `waitUntilAvailable` already threw. A session's stream open
(`ClientSession` and `ServerSession` on native, `WasmServerSession`, the
`/portable` server session) takes only `waitUntilAvailable`, and the raw
`WasmSession` open takes no options: any other key, `sendOrder` and
`sendGroup` included (send ordering belongs to the W3C facades), is
`E_INVALID_ARGUMENT: unknown option "<key>"`. The W3C constructors keep
their own option rules (`docs/PARITY_MATRIX.md`).

### Server

```ts
export type ServerTlsOptions = {
  certPem: string | Uint8Array;
  keyPem: string | Uint8Array;
  /** Additional hostname-specific certificates for server mode. */
  sni?: Array<{
    serverName: string;
    certPem: string | Uint8Array;
    keyPem: string | Uint8Array;
  }>;
  /**
   * Server-only policy for unknown SNI hostnames when `sni` entries exist.
   * Default is "reject". No-SNI clients still receive the default cert.
   */
  unknownSniPolicy?: "reject" | "default";
  /** Serve the generated development certificate for an empty cert/key even
   * when NODE_ENV=production (see "Development certificate fallback"). */
  allowSelfSigned?: boolean;
};

/**
 * The type `ServerOptions.tls` had before ServerTlsOptions; kept exported.
 * createServer (and updateTls) reject both extra fields with
 * E_UNSUPPORTED_ARGUMENT: the server does no client-certificate verification,
 * and selects certificates by SNI through `sni`. The client's options are
 * ClientOptions.tls.
 * @deprecated Use ServerTlsOptions.
 */
export type TlsOptions = ServerTlsOptions & {
  caPem?: string | Uint8Array;
  serverName?: string;
};

export type RateLimitOptions = {
  // handshakesBurst is two limits: the per-IP handshake token bucket's size,
  // and the most sessions one IP may hold open at once (default 40). The slot
  // is held for the session's lifetime, so N users behind one NAT need N.
  handshakesPerSec: number; handshakesBurst: number;
  // Most sessions open at once per /24 IPv4 or /64 IPv6 prefix; default 100.
  handshakesBurstPerPrefix?: number;
  // streams/datagrams limits are keyed PER PEER IP, not per session: N
  // sessions from one address (NAT/CGNAT, proxies, load tests from one
  // host) share a single budget. Size the limits for the address, not the
  // session, when many clients can share an IP. On the native engine IPv6
  // peers are keyed by /64, so every client in one /64 shares one budget;
  // each table holds at most 65,536 keys and further keys share one
  // per-server overflow bucket. A burst of 0 admits nothing.
  streamsPerSec: number; streamsBurst: number;
  datagramsPerSec: number; datagramsBurst: number;
};

export type LimitsOptions = {
  /** Max concurrent sessions. At limit, the server completes the next
   * handshake and closes the session with code 3992 / reason
   * E_LIMIT_EXCEEDED; the client's connect() rejects with E_LIMIT_EXCEEDED.
   * Transient: clients retry with jittered backoff (see OPERATIONS.md
   * "Admission control"). */
  maxSessions: number;
  /** Max handshakes in progress (inclusive: limit is allowed). Bounds
   * instantaneous concurrency, not arrival rate: sustained dial rates far
   * above the cap establish fine when handshakes are fast; a synchronized
   * wave deeper than the cap has its overflow answered CONNECTION_REFUSED —
   * transient, retry with jittered backoff. */
  maxHandshakesInFlight: number;
  // A stream open with no stream available (this cap reached, or no stream
  // credit from the peer) rejects at once with E_LIMIT_EXCEEDED. With
  // `waitUntilAvailable: true` it waits for a stream instead, at most
  // backpressureTimeoutMs (then E_BACKPRESSURE_TIMEOUT), and rejects with
  // E_SESSION_CLOSED if the session ends first. The slots a session's own
  // streams give back as it ends never open a waiting stream, and an open
  // still completing when close() runs rejects with E_SESSION_CLOSED instead
  // of resolving with a stream that is already ended. Same on both engines,
  // client and server.
  /** Max bidi streams per session. At limit, createBidirectionalStream rejects with E_LIMIT_EXCEEDED. */
  maxStreamsPerSessionBidi: number;
  /** Max uni streams per session. At limit, createUnidirectionalStream rejects with E_LIMIT_EXCEEDED. */
  maxStreamsPerSessionUni: number;
  // Both stream caps count every stream of the session, the ones the peer
  // opened and its own, per WebTransport session on both engines, also when
  // several wasm sessions share one QUIC connection (wtMaxSessions > 1).
  /** Max streams across all sessions. At limit, new streams (accept or create) are rejected. */
  maxStreamsGlobal: number;

  maxDatagramSize: number; // hard cap in bytes (also must respect negotiated max); a server drops a larger inbound datagram and counts it in datagramsDroppedTooLarge, on both engines. A client applies it to what it sends only: a larger inbound datagram is delivered, on both engines (bounded by QUIC's path maximum and the receive byte budget)
  // Byte governors for queued data. Stream bytes are accounted per direction:
  // queued sends and queued receives each get half of maxQueuedBytesGlobal and
  // of maxQueuedBytesPerSession, and each direction of a stream gets the whole
  // maxQueuedBytesPerStream, so a backlog of writes can never block reading
  // (and the reverse). Datagrams use the full session and global caps.
  // maxQueuedBytesPerSession is charged per WebTransport session on both
  // engines, also when several wasm sessions share one QUIC connection
  // (wtMaxSessions > 1). The wasm engine charges only unread inbound bytes,
  // each against the full caps; its stream sends are not charged: a write
  // goes straight into QUIC's send buffer, which the derived sendWindow
  // bounds, and waits there like a native write (E_BACKPRESSURE_TIMEOUT after
  // backpressureTimeoutMs).
  maxQueuedBytesGlobal: number;
  maxQueuedBytesPerSession: number;
  maxQueuedBytesPerStream: number;

  // QUIC flow-control windows, native backend only. Omitted, each is derived
  // from a byte governor above (the shipped behaviour); set, it moves the
  // transport window without moving the governor. See docs/OPERATIONS.md
  // ("Flow-control windows") for the per-session memory math.
  streamReceiveWindow?: number;
  receiveWindow?: number;
  sendWindow?: number;

  backpressureTimeoutMs: number;
  /** Client: bounds connect(). Server (both engines): one budget per
   * incoming connection, from its first Initial packet to the answer to its
   * CONNECT request (QUIC + TLS + CONNECT); a handshake that runs out is
   * dropped, releases its maxHandshakesInFlight slot and counts in
   * limitExceededCount (a wasm server did not count it until 1.0.0). */
  handshakeTimeoutMs: number;
  idleTimeoutMs: number;
  /** Keep-alive ping interval, clamped below idleTimeoutMs. Client default:
   * idleTimeoutMs / 3; server: off unless set. 0 disables. */
  keepAliveIntervalMs?: number;
  /** A stream the application has not used for this long is idle: it counts
   * in its session's `streamsIdle`, and a session that reaches a stream cap
   * with idle streams logs one warning. Default 30000; 0 turns both off.
   * Both engines, servers and clients; read by the TypeScript layer only
   * (see "Idle streams"). */
  streamIdleWarningMs?: number;
};
// Server-only fields: maxSessions, maxHandshakesInFlight and maxStreamsGlobal
// govern the server's admission; a client accepts them but has nothing to
// apply them to. Both sides enforce the per-session stream caps, the queued-
// byte budgets and the timeouts; maxDatagramSize caps what either side sends,
// and only a server also drops larger inbound datagrams.

export type ServerOptions = {
  host?: string;          // IP literal only; "::" binds dual-stack; default: 0.0.0.0
  port: number;
  tls: ServerTlsOptions;
  limits?: Partial<LimitsOptions>;
  rateLimits?: Partial<RateLimitOptions>;

  // Cubic ("default"), BBR ("throughput") or NewReno ("low-latency"), for all connections.
  congestionControl?: "default" | "throughput" | "low-latency";
  // Native 0-RTT. Off by default; see SECURITY.md "Native 0-RTT / early data".
  enable0Rtt?: boolean;
  // Deliver 0-RTT sessions to onSession before the handshake is confirmed
  // (replayable). Off by default; true without enable0Rtt: true is E_INVALID_ARGUMENT,
  // refused with the same text by the facade and by the native addon itself.
  allowEarlySession?: boolean;
  // SETTINGS_QPACK_MAX_TABLE_CAPACITY, 0..65536 bytes; default 0 (static table only).
  qpackMaxTableCapacity?: number;
  // Preset for a 4096-byte dynamic table; qpackMaxTableCapacity wins if both are set.
  enableDynamicQpack?: boolean;
  // Experimental (see "Experimental surfaces"): multi-process binds and CID routing.
  reusePort?: boolean;
  quicLb?: QuicLbOptions;
  reusePortSteering?: { sockArrayPinPath: string; key: number; attachProgPinPath?: string };
  // Experimental: native egress pacing for the paced mirror.
  egressPacer?: EgressPacerOptions;

  // Called on each accepted session (must not block; long work should be async)
  onSession: (session: ServerSession) => void | Promise<void>;

  // Optional logging hook
  log?: (event: LogEvent) => void;
  // Turns native log redaction off: full messages plus sessionId, peerIp and
  // peerPort. Trusted environments only.
  debug?: boolean;
};

export type LogEvent = {
  level: "debug" | "info" | "warn" | "error";
  msg: string; // may be sanitized/empty under redaction policy
  sessionId?: string; // optional, may be redacted/omitted
  peerIp?: string; // optional, may be redacted/omitted
  peerPort?: number; // optional, may be redacted/omitted
};

export interface WebTransportServer {
  readonly address: { host: string; port: number };
  /** Effective congestion-control mode applied to all server connections. */
  readonly congestionControl: "default" | "throughput" | "low-latency";
  /**
   * Hot-swap TLS leaf cert/key material in place.
   * Existing sessions stay open; only new handshakes observe the new certificate.
   * Transport-config or bind-address changes still require rebuilding/restarting the server.
   */
  updateCert(tls: { certPem: string | Uint8Array; keyPem: string | Uint8Array }): Promise<void>;
  /**
   * Patch the server TLS configuration atomically, in place. Every field is
   * optional and an omitted field keeps its current value; `sni: []` clears the map.
   * Existing sessions stay open; only new handshakes observe the new configuration.
   * Transport-config or bind-address changes still require rebuilding/restarting the server.
   */
  updateTls(tls: ServerTlsUpdate): Promise<void>;
  /** Replace only the full SNI cert map, preserving the default cert/key and unknown-SNI policy. */
  replaceSniCerts(sni: Array<{
    serverName: string;
    certPem: string | Uint8Array;
    keyPem: string | Uint8Array;
  }>): Promise<void>;
  /** Add or replace one hostname-specific SNI certificate. */
  upsertSniCert(sni: {
    serverName: string;
    certPem: string | Uint8Array;
    keyPem: string | Uint8Array;
  }): Promise<void>;
  /** Remove one hostname-specific SNI certificate. */
  removeSniCert(serverName: string): Promise<void>;
  /** Update only the unknown-SNI policy. */
  setUnknownSniPolicy(policy: "reject" | "default"): Promise<void>;
  /** Inspect active SNI names and policy without exposing key material. */
  tlsSnapshot(): { sniServerNames: string[]; unknownSniPolicy: "reject" | "default" };
  /**
   * Send one payload to many of this server's sessions across one Node-API
   * crossing. Synchronous and non-parking; native-only.
   * See "One payload to many sessions".
   */
  sendDatagramMirror(
    targets: readonly string[],
    payload: Uint8Array,
  ): {
    sent: number;
    failures: readonly {
      target: string;
      index: number;
      error: WebTransportError;
    }[];
  };
  /**
   * Experimental. Hand one payload and many targets to the native egress
   * pacer; `admitted` counts scheduled targets, failures arrive later through
   * readMirrorReports(). Throws E_UNSUPPORTED_ARGUMENT when the pacer is off.
   * See "The paced mirror (experimental)".
   */
  sendDatagramMirrorPaced(
    targets: readonly string[],
    payload: Uint8Array,
  ): DatagramMirrorAdmission;
  /** Experimental. Drain up to `max` deferred paced-mirror failures, oldest first. */
  readMirrorReports(max?: number): readonly MirrorReport[];
  close(): Promise<void>;
  metricsSnapshot(): MetricsSnapshot;
}

export function createServer(opts: ServerOptions): WebTransportServer;
```

**Accepted limit ranges** (`createServer`, `connect` and `new WebTransport` on the native
backend; `createServer`, `connectWasm` and `normalizeWasmEndpointOptions` on the
wasm backend). Both engines read one range table
(`packages/webtransport/src/shared/options/limit-ranges.ts`), so the per-field rule below is
the same on both and so are the messages. Every `limits` field is an integer; a
value that is negative, fractional, not a number, or below its floor throws
`E_INVALID_ARGUMENT` rather than being clamped or replaced by the default. An
absent field means the default.

| Field | Floor |
|---|---|
| `maxSessions`, `maxHandshakesInFlight`, `maxDatagramSize` | 1 |
| `maxStreamsPerSessionBidi`, `maxStreamsPerSessionUni`, `maxStreamsGlobal` | 0 |
| `maxQueuedBytesGlobal`, `maxQueuedBytesPerSession` | 0 (native). WASM’s cross-field checks require both to cover at least one stream byte. |
| `maxQueuedBytesPerStream` | 1 |
| `streamReceiveWindow`, `receiveWindow`, `sendWindow` (when set; native only) | 1 |
| `backpressureTimeoutMs`, `handshakeTimeoutMs` | 100 |
| `idleTimeoutMs` | 1000 |
| `keepAliveIntervalMs` (0 disables; native only) | 0 |
| `streamIdleWarningMs` (0 disables) | 0 |

A cap of 0 refuses everything it governs: no stream of that kind opens, and no
byte is queued against that budget.

**Ceilings.** Both engines also reject values above a ceiling:
`maxStreamsPerSessionBidi` and `maxStreamsPerSessionUni` are at most 65,536
(quinn allocates one map entry per permitted remote stream when a connection
is created, so the cost of a cap is linear in its value and a cap near 1e9
hangs the runtime), and `backpressureTimeoutMs`, `handshakeTimeoutMs`,
`idleTimeoutMs`, `keepAliveIntervalMs` and `streamIdleWarningMs` are at most 2,147,483,647 (2^31 - 1;
JS timers take a signed 32-bit delay and larger values fire after 1 ms). An
out-of-range value throws `E_INVALID_ARGUMENT` with the same message on both
backends (`limits.<field> must be <= <ceiling>, got <value>`). The wasm engine
does not pass the stream caps to quinn (they are application-level governor
limits there), so for wasm the ceiling keeps the two engines' accepted ranges
identical rather than preventing a hang.

**Wasm-only checks.** Two rules remain on the wasm backend alone, both
`E_INVALID_ARGUMENT`:

- every field without a ceiling above is at most 4,294,967,295 (2^32 - 1),
  because the wasm32 governor counts in 32-bit integers
  (`limits.<field> exceeds the supported WASM integer range`);
- the cross-field checks `maxQueuedBytesPerStream <= maxQueuedBytesPerSession
  <= maxQueuedBytesGlobal`, `maxStreamsPerSessionBidi` and
  `maxStreamsPerSessionUni <= maxStreamsGlobal`, and `handshakeTimeoutMs <=
  idleTimeoutMs`. Native does not apply them: each would refuse a documented
  native configuration (`idleTimeoutMs` at its floor of 1000 with the default
  10000 ms handshake timeout; a `maxQueuedBytesPerSession` below the default
  per-stream budget, whose derived windows native raises to cover one stream
  window; a per-session stream cap above the default `maxStreamsGlobal` of
  50,000 up to its 65,536 ceiling; `maxStreamsGlobal: 0` or a small
  `maxQueuedBytesGlobal` on its own). Whether native adopts them or wasm drops
  them is an open decision.

`rateLimits` rates (`handshakesPerSec`, `streamsPerSec`, `datagramsPerSec`)
are finite numbers `>= 0` and may be fractional; bursts (`handshakesBurst`,
`handshakesBurstPerPrefix`, `streamsBurst`, `datagramsBurst`) are integers
`>= 0`. The wasm backend validates its own limits (`wasm/api.ts`).

#### Rate limits on `/wasm`

The native names are canonical. The wasm `rateLimits` take `handshakesPerSec`,
`handshakesBurst`, `streamsPerSec`, `streamsBurst`, `datagramsPerSec` and
`datagramsBurst`, and accept the wasm engine's own names as aliases:
`streamOpensPerSec` for `streamsPerSec`, `streamOpensBurst` for
`streamsBurst`, `datagramsIngressPerSec` for `datagramsPerSec` and
`datagramsIngressBurst` for `datagramsBurst`. Either spelling is validated the
same way (positive integers, burst `>=` rate, errors naming the spelling given)
and sets the same limit. Naming one limit both ways in one object throws
`E_INVALID_ARGUMENT: rateLimits.<wasm name> and rateLimits.<native name> name
the same limit; pass one`; a key set to `undefined` counts as absent, and one
set to `null` is `E_INVALID_ARGUMENT: rateLimits.<key> must not be null`.
`handshakesBurstPerPrefix` is native-only. Rate limits are server admission
control on both engines: a client (`connectWasm`, `connectWasmUnified`,
`createUnifiedClient`) refuses the `rateLimits` key with
`E_INVALID_ARGUMENT: unknown option "rateLimits"`, as native `connect()` does,
even when its value is `undefined`.

### Server TLS / SNI semantics

- **Development certificate fallback (root `createServer` only).** An empty `tls.certPem` or `tls.keyPem` makes the server generate a self-signed certificate at startup (SANs `localhost`, `127.0.0.1`, `::1`; valid 14 days; a new key on every start), so local development needs no PEM pair. With `NODE_ENV=production` that input throws `E_TLS` instead, unless `tls.allowSelfSigned: true` is set. Clients only accept that certificate with `insecureSkipVerify` or a matching `serverCertificateHashes` pin. `/portable` never takes this path: it requires a PEM pair on native and on wasm (unless the wasm backend's `allowSelfSigned` is set), and refuses `allowSelfSigned` beside `certPem`/`keyPem` with `E_INVALID_ARGUMENT` on both. See `SECURITY.md`. The wasm `createServer`'s generated certificate takes `tls.commonName` (a non-empty string, default `"localhost"`) and `tls.validityDays` (an integer in `1..14`, default `14`; browsers accept a hash-pinned certificate for at most 14 days), and `serveOverUdp` the same two without `tls.`; any other value throws `E_INVALID_ARGUMENT` (until 1.0.0 `validityDays` was clamped into range, `1.5` floored, and `"x"` or a non-string `commonName` passed through). `serveOverUdp` takes a `certPem`/`keyPem` pair whole or not at all, as `createServer` does: one half alone throws `E_INVALID_ARGUMENT: certPem and keyPem must both be set or both omitted` before anything is bound (until 1.0.0 it generated a certificate and ignored the half).
- `tls.certPem` / `tls.keyPem` are the default server certificate and key.
- `tls.keyPem` accepts unencrypted PKCS#8 (`BEGIN PRIVATE KEY`), SEC1 ECDSA (`BEGIN EC PRIVATE KEY`), and PKCS#1 RSA (`BEGIN RSA PRIVATE KEY`) PEM. Encrypted keys are not supported. A key that does not match the leaf certificate's public key fails server construction.
- `tls.sni` adds hostname-specific certificates chosen from the client SNI value.
- Server names are normalized identically on native and wasm: surrounding whitespace and trailing dots are dropped, then IDNA (punycode, lowercase) is applied, so Unicode, mixed-case and already-punycode spellings of one name are the same entry. The normalized name is what is stored, matched at handshake time, matched by `removeSniCert()` / `sniRemove`, reported by `tlsSnapshot().sniServerNames` (sorted) and echoed in an unknown-name refusal. Two entries of one `sni` or `sniUpsert` batch (or `replaceSniCerts()`/`createServer`) that normalize to the same name are refused with `E_INVALID_ARGUMENT` (`duplicate serverName entry after normalization: "<later>" conflicts with "<earlier>" as "<normalized>"`), and nothing is applied. Both engines run the cases in `crates/conformance/sni-server-names.json`. Names that could never match a real handshake are refused with `E_INVALID_ARGUMENT` on both engines: a label over 63 octets or a name over 253 octets (after IDNA; a wildcard counts its `*.`), an empty label, a label with a leading or trailing hyphen (hyphens in other positions, as in `r3---sn-abc.example.com`, are accepted), and an IPv4-literal-shaped name whose last label is all digits (`serverName must be a DNS name, not an IP address: <name>`). Underscores are accepted. A client SNI that does not normalize matches no entry, so it is an unknown name and follows `unknownSniPolicy` like any other (counted in `unknownSniRejectedCount` under `"reject"`).
- A wildcard must occupy the entire left-most label and have at least two labels after `*.`. For example, `*.example.com` is valid and `*.com` is refused with `E_INVALID_ARGUMENT`.
- Wildcards match exactly one label: `*.example.com` matches `api.example.com`, but not `example.com` or `a.b.example.com`.
- Exact hostname entries take precedence over wildcard entries.
- If `tls.sni` is empty, the server always serves the default certificate.
- If `tls.sni` is non-empty and `unknownSniPolicy` is `"reject"` (default), unknown SNI names, including names that fail normalization, are rejected during TLS handshake.
- If `tls.sni` is non-empty and `unknownSniPolicy` is `"default"`, unknown SNI names, including names that fail normalization, fall back to the default certificate.
- Clients that send no SNI still receive the default certificate.
- `updateCert()` changes only the default certificate/key.
- `updateTls()` is a patch with the same shape and semantics on native and wasm. `ServerTlsUpdate` has the optional fields `certPem`/`keyPem` (both or neither), `sni` (replaces the whole map; `[]` clears it), `sniUpsert`, `sniRemove` and `unknownSniPolicy`; an omitted field keeps its current value, so `updateTls({ certPem, keyPem })` leaves the SNI map and policy alone. The edits apply in the order `sni` replacement, then `sniRemove`, then `sniUpsert`. Every `sniRemove` name must exist (after normalization) in the map as it stands after the `sni` replacement, and the 1024-entry cap applies to the resulting map. The whole patch is validated first and applied under one lock, so a refused patch changes nothing and a handshake never sees a half-applied state. On native, a patch that touches `sni`, `sniUpsert`, `sniRemove` or `unknownSniPolicy` on a server without an explicit default certificate is refused with `E_INVALID_ARGUMENT` unless the same patch supplies `certPem`/`keyPem`.
- `replaceSniCerts()` atomically replaces only the SNI cert map, preserving the default certificate/key and `unknownSniPolicy`.
- `upsertSniCert()` adds or replaces one SNI hostname mapping in place.
- `removeSniCert()` removes one SNI hostname mapping in place. An unknown name is refused with `E_INVALID_ARGUMENT` on native and wasm alike (on wasm also for `updateTls({ sniRemove })`, which then applies nothing).
- The SNI map holds at most 1024 entries; going over is `E_LIMIT_EXCEEDED` and leaves the live map unchanged.
- `setUnknownSniPolicy()` changes only unknown-SNI behavior in place.
- `tlsSnapshot()` returns sorted active SNI hostnames in canonical ASCII form plus the current `unknownSniPolicy`. After `server.close()` it returns the last configuration on both engines (and a wasm server's `certHashBase64` the last default hash; until 1.0.0 a closed wasm server reported an empty configuration and its `certHashBase64` threw `E_TLS`).
- Operators should review configured Unicode hostnames for homograph/confusable risk; IDNA normalization makes names protocol-correct, not human-safe.
- `tls.sni` and `unknownSniPolicy` require a non-empty default `certPem` / `keyPem`; they do not participate in the dev self-signed fallback path.

Server construction and TLS management errors:

- `createServer()` throws synchronously, and the TLS methods reject, with a `WebTransportError` whose `code` is the stable `E_*` (never a raw Node-API error).
- `port` must be an integer in `0..65535` (`0` picks an ephemeral port); anything else, including a missing `port`, is `E_INVALID_ARGUMENT`. The same rule holds on every server entry point, wasm `createServer` and `serveOverUdp` (`localPort`) included, and so does the `host` rule (an IP literal; `serveOverUdp`'s `localAddress`): until 1.0.0 `serveOverUdp` passed `localPort: "0"` and `localAddress: "localhost"` through and `localPort: -1` reached Bun's bind as a raw `TypeError`. Other malformed options are `E_INVALID_ARGUMENT` too, and an option this build or platform cannot honor is `E_UNSUPPORTED_ARGUMENT`.
- TLS configuration refusals follow one rule on native and wasm. `E_TLS`: the certificate/key/CA material itself is missing, unparseable, mismatched or unusable (no certificate in the PEM, a key that does not match the certificate, a required `certPem`/`keyPem` absent, a wasm client with neither a pin nor `caPem` in the shipped build, which has no accept-any client). `E_INVALID_ARGUMENT`: the request is malformed (an invalid, duplicate or unknown `serverName`, an invalid `unknownSniPolicy`, malformed update JSON, SNI entries without an explicit default certificate, a `certPem` without a `keyPem` or the reverse on the root, `/portable` and wasm `createServer` alike (and in `updateCert()` / `updateTls()`), a client `serverCertificateHashes` (`certHashBase64` on wasm) together with `caPem`, a wasm client `certHashBase64` or `caPem` that is present but not a non-empty string, a native client `serverCertificateHashes` or `tls.caPem` together with `tls.insecureSkipVerify: true` (the wasm client has no skip-verify option), a native client `tls.serverName` that is not a non-empty string or that the TLS stack does not take as a DNS name (a label over 63 octets, a name over 253, an IP literal in any spelling the URL parser reads as one, such as `127.0.0.1`, `[::1]`, `0x7f.1` or `2130706433`, or a name with a port, path or user info; `serverName` is the SNI only and never changes where the client dials, which is always the URL host), a native client `tls.caPem` that is not a non-empty string or `Uint8Array`, a server `tls.certPem`, `tls.keyPem` or `tls.caPem` that is not a string or `Uint8Array` on the root, wasm and `/portable` `createServer` (checked before the `caPem` refusal, so a wrong-typed server `caPem` is this code, not `E_UNSUPPORTED_ARGUMENT` and not accepted), an unparsable client URL; until 1.0.0 a native `tls.serverName` of another type was dropped, an IP-literal `serverName` was dialed instead of the URL host (`[::1]` was `E_INTERNAL`), a port in it was dropped, a `tls.caPem` of another type threw a raw `TypeError`, an over-long name was `E_INTERNAL`, and a `tls.caPem` beside `insecureSkipVerify` was ignored). `E_LIMIT_EXCEEDED`: an SNI map over its 1024-entry cap, on native and wasm alike (`createServer`, `updateTls`, `replaceSniCerts`, or an `upsertSniCert` of a new name); replacing an existing name at the cap is allowed. `E_UNSUPPORTED_ARGUMENT`: the build or endpoint cannot honor the option (a non-empty server `tls.caPem` and a server `tls.serverName`, on `createServer` and `updateTls()` of both engines and on `/portable` `createServer`, which declares neither but refuses them with this code rather than as unknown keys; a wasm endpoint with no live TLS resolver). A TLS method argument of the wrong type (a missing or non-object argument, a PEM that is not a string or `Uint8Array`, a non-array `sni`/`sniUpsert`/`sniRemove`/`replaceSniCerts` argument, a non-string `serverName`, `setUnknownSniPolicy(undefined)`) is `E_INVALID_ARGUMENT` on both engines, never `E_INTERNAL`. `E_INTERNAL` is kept for genuine internal failures only.
- A server that cannot start (for example the port is already in use) is `E_INTERNAL` with a `server startup failed` message.
- `unknownSniPolicy` other than `"reject"` or `"default"` is `E_INVALID_ARGUMENT`, in `createServer()`, `updateTls()` and `setUnknownSniPolicy()` alike; the policy in force is left unchanged.
- A rotation (`updateCert()`, `updateTls()`, `replaceSniCerts()`, `upsertSniCert()`) refused because the certificate or key material is invalid (unparseable PEM, no certificate or key in the PEM, a key that does not match the certificate, an unsupported key type, a certificate the TLS stack rejects, or an SNI entry with such material) rejects with `E_TLS`, the same code `createServer()` reports for the same input. The message keeps its `tls rotation failed` / `certificate rotation failed` wording and the live identity is left unchanged. A refusal that is about the request rather than the material (an unknown name passed to `removeSniCert()`, an invalid or duplicate `serverName`, an invalid TLS config JSON, SNI management without an explicit default certificate) rejects with `E_INVALID_ARGUMENT`, and `tls.caPem` with `E_UNSUPPORTED_ARGUMENT`, both with a `tls rotation failed` message on native. On a closed server the TLS methods reject with `E_SESSION_CLOSED`. Earlier candidates reported every refused rotation, including invalid material, as `E_INTERNAL`; invalid material is `E_TLS` and a malformed request is `E_INVALID_ARGUMENT`.

### Client

```ts
export type ClientOptions = {
  tls?: {
    /** PEM-encoded CA cert(s) added to trust store. Combined with platform native CAs. */
    caPem?: string | Uint8Array;
    /** Override host for TLS SNI (e.g. connect to 127.0.0.1 with cert for "localhost"). */
    serverName?: string;
    /** Skip cert verification (dev only; emits warning). With a non-empty serverCertificateHashes: E_INVALID_ARGUMENT. */
    insecureSkipVerify?: boolean;
  };
  limits?: Partial<LimitsOptions>;
  /** This connect's log events (see "Client log events"). Must be a function. */
  log?: (event: LogEvent) => void;
  /** Detailed client log events; off by default (see "Client log events"). */
  debug?: boolean;
  /** Pin the server leaf by SHA-256 (W3C semantics; cert validity <= 14 days). */
  serverCertificateHashes?: Array<{ algorithm: "sha-256"; value: BufferSource }>;
  congestionControl?: "default" | "throughput" | "low-latency";
  /** Reuse a pooled endpoint for compatible connects; each connect still makes its own connection (see "Pooling Semantics"). */
  allowPooling?: boolean;
  /** Requires datagram support; participates in pool compatibility. */
  requireUnreliable?: boolean;
  /** Browser-style DOMException names; `code` keeps the E_* (see "Error Model"). */
  strictW3CErrors?: boolean;
  /** Offer 0-RTT to servers this process has seen; incompatible with allowPooling. */
  enable0Rtt?: boolean;
  qpackMaxTableCapacity?: number;
  enableDynamicQpack?: boolean;
};

export function connect(url: string, opts?: ClientOptions): Promise<ClientSession>;

/** Move this process's in-memory 0-RTT tickets between client identities.
 * Tokens are not durable across restarts. A token is a process-local handle,
 * not a secret: it is only ever presented by code in the same process.
 * Bounds: at most 64 client TLS identities keep a ticket store (an identity is
 * the trust inputs, with `serverCertificateHashes` compared as a set), and at
 * most 256 exported tokens are held; past either bound the least recently used
 * entry and its tickets are dropped, which only costs a full handshake. */
export function exportTicketVault(opts?: ClientOptions, serverName?: string): string | null;
export function importTicketVault(token: string, opts?: ClientOptions): boolean;

/** Wrap a connect() session in the W3C-shaped facade (same as
 * `new WebTransport(session)`; see "Unknown option keys" for its options). */
export function toWebTransport(session: ClientSession): WebTransport;
/** Pool counters (hits, misses, evictIdle, evictBroken) for allowPooling. */
export function clientPoolMetricsSnapshot(): {
  hits: number; misses: number; evictIdle: number; evictBroken: number;
};
```

`exportTicketVault()` and `importTicketVault()` read only the identity fields
of their options (`tls`, `serverCertificateHashes`). The other keys, `log` and
`debug` included, are accepted so one options object serves `connect()` too,
and do nothing there. The options get `connect()`'s checks, so a malformed
`tls` or `serverCertificateHashes` is refused as `connect()` refuses it, and a
`serverName` or `token` that is not a string is `E_INVALID_ARGUMENT` (an
omitted `serverName` exports every name; `null` is `serverName must not be
null`). A string `serverName` the TLS stack does not take as a server name is
`E_INVALID_ARGUMENT: invalid vault serverName: <name>` (until 1.0.0 it was
`E_INTERNAL`, a plain `Error` from the addon).

#### Client log events

`connect()` delivers native log events to `log` as `LogEvent`s
(`{ level, msg, sessionId?, peerIp?, peerPort? }`), the server's shape. Each
connect has its own bounded channel (64 events, delivered in batches of up to
32 or every 10 ms; an event that finds it full is dropped with a
`webtransport-native: log event dropped` line on stderr, rate-limited to one
summary line per second; see OPERATIONS.md). Without `log` no
channel, task or callback reference exists. The channel and its callback are
released when the connect fails or its session ends, so a logging client never
keeps the process alive past its session; an event raised after that (a stream
the garbage collector finalises later) is not delivered. A callback that
throws is ignored, with a `log callback failed` console warning
(`WEBTRANSPORT_SUPPRESS_LOG_CALLBACK_WARN=1` silences it). The
`tls.insecureSkipVerify` warning goes through the same callback.

Each kind of event is reported at most once per session (a connect failure at
most once per connect), so a misbehaving peer cannot turn one condition into a
callback per packet or per stream.

| Event | Level | Text (default) | Extra with `debug: true` |
|---|---|---|---|
| The connect failed | `warn` | `connect failed: <E_CODE>`, the code the `connect()` promise rejects with (`E_TLS`, `E_HANDSHAKE_TIMEOUT`, `E_LIMIT_EXCEEDED`, `E_RATE_LIMITED`, ...; a pool-level refusal is logged by the connect that hit it) | text becomes `connect failed to <host>:<port>: <full error message>` |
| The server refused a session after accepting the handshake | `warn` | `session refused by the server: E_LIMIT_EXCEEDED` (or `E_RATE_LIMITED`) | `sessionId`, `peerIp`, `peerPort` |
| The session idled out | `info` | `session closed: idle timeout (E_SESSION_IDLE_TIMEOUT)` | same |
| The server sent the shutdown pair (3993, `E_SERVER_CLOSING`) | `info` | `session closed: the server is shutting down (E_SERVER_CLOSING)` | same |
| A local stream open refused at the session's cap | `warn` | `limit exceeded: maxStreamsPerSessionBidi (E_LIMIT_EXCEEDED)` (or `...Uni`) | same |
| A native wait for queue room ran out | `warn` | `backpressure timeout: datagram send (E_BACKPRESSURE_TIMEOUT)`, `... stream write ...` or `... stream read ...` | same |
| The first stream of the session released by garbage collection | `warn` | the server's abandoned-stream warning (see docs/OPERATIONS.md) | same |
| The session reached a stream cap while streams sat idle | `warn` | `stream limit reached with <N> idle stream(s) ...` (see "Idle streams") | same |

A session the application closes, or that its peer closes with any other
reason, logs nothing: a peer-chosen close reason is never echoed. The client
has no local stream-open rate limit, so there is no client `E_RATE_LIMITED`
stream event. Timeouts the TypeScript layer enforces itself (the `connect()`
handshake timer, `waitUntilAvailable`) reject their promise and log nothing.

Without `debug`, messages are static text plus a stable code: no server name,
address, session id, certificate detail or error chain. With `debug`, a
connect failure carries its full error message and the URL's `host:port` (never
its path or query). An unparseable URL yields an empty target. Session events carry `sessionId`, `peerIp` and
`peerPort`. No event carries keys, tickets, certificate hashes or PEM material
with or without `debug`. The W3C `new WebTransport(url, options)` constructor
takes neither `log` nor `debug`.

On `/wasm`, `connectWasm()` (and so `connectWasmUnified()` and
`createUnifiedClient()`) takes the same `log` and `debug` with the same
events, text, latches and redaction, from TypeScript instead of a native
channel, so events arrive synchronously and there is no batch window. Each
connect's events go to its own session only, also on a pooled endpoint, and
neither option is part of the pool key. The idle-stream warning comes from
TypeScript on both engines (see "Idle streams"). Wasm has no datagram-send or
stream-read backpressure timeout, no abandoned-stream event and no
`tls.insecureSkipVerify` warning; `docs/PARITY_MATRIX.md` ("Client log
events") lists the differences.

### Sessions (server + client)

```ts
import type { Duplex, Readable, Writable } from "node:stream";

export type CloseInfo = { code?: number; reason?: string };

export type WebTransportBidirectionalStream = {
  readable: ReadableStream<Uint8Array>;
  writable: WritableStream<Uint8Array>;
};

export type WebTransportReceiveStream = ReadableStream<Uint8Array>;

export interface CommonSession {
  readonly id: string;
  readonly peer: { ip: string; port: number };

  /** 0-RTT state. Without 0-RTT: has0Rtt and accepted0Rtt are false,
   * handshakeConfirmed is true, also when first read after the session
   * ended. The /wasm `WasmSession` and
   * `WasmServerSession` carry the same members (`id` is `String(sessionId)`);
   * `WasmSession.drain()` returns whether the capsule was queued. */
  readonly has0Rtt: boolean;
  readonly accepted0Rtt: boolean;
  readonly handshakeConfirmed: boolean;

  readonly ready: Promise<void>;
  readonly closed: Promise<CloseInfo>;
  /** Resolves when the peer signals the session is going away
   * (WT_DRAIN_SESSION or GOAWAY). The session stays usable. */
  readonly draining: Promise<void>;

  close(info?: CloseInfo): void;
  /** Send WT_DRAIN_SESSION: tell the peer this session ends soon, without ending it. */
  drain(): void;

  // Datagrams
  sendDatagram(data: Uint8Array): Promise<void>;
  // Native-only; see "Outgoing datagram batching".
  sendDatagramBatch(
    datagrams: readonly Uint8Array[],
  ): Promise<{ sent: number; error?: WebTransportError }>;
  incomingDatagrams(): AsyncIterable<Uint8Array>;
}

export interface ServerSession extends CommonSession {
  // Streams
  createBidirectionalStream(options?: { waitUntilAvailable?: boolean }): Promise<Duplex>;
  readonly incomingBidirectionalStreams: ReadableStream<WebTransportBidirectionalStream>;

  createUnidirectionalStream(options?: { waitUntilAvailable?: boolean }): Promise<Writable>;
  readonly incomingUnidirectionalStreams: ReadableStream<WebTransportReceiveStream>;

  /** Send GOAWAY on this session's connection; the peer sees `draining`. */
  goAway(): void;

  // Metrics (per session)
  metricsSnapshot(): SessionMetricsSnapshot;
}

export interface ClientSession extends CommonSession {
  // Streams
  createBidirectionalStream(options?: { waitUntilAvailable?: boolean }): Promise<Duplex>;
  incomingBidirectionalStreams(): AsyncIterable<Duplex>;

  createUnidirectionalStream(options?: { waitUntilAvailable?: boolean }): Promise<Writable>;
  incomingUnidirectionalStreams(): AsyncIterable<Readable>;

  // Metrics (per session)
  metricsSnapshot(): SessionMetricsSnapshot;
}
```

### Stream ownership and directional errors

Keep a reference to each native stream half while relying on it. If the
application abandons a receive half, collection may cancel reception. A
peer write can then fail with `E_STOP_SENDING` even while the session is
open. Collection timing is unspecified. A write already admitted locally
can succeed before the stop arrives. A reset of the opposite direction
affects the reader and reports `E_STREAM_RESET`. See
[stream termination](https://www.rfc-editor.org/rfc/rfc9000.html#section-3.5).

### Stream control extensions

All outgoing streams must additionally expose:
```ts 
reset(code?: number): void
```
All incoming-capable streams must additionally expose:
```ts
stopSending(code?: number): void
```
In JS, implement as symbol-based methods on the stream object (to avoid name collisions), and also export helpers:

```ts
export const WT_RESET: unique symbol;
export const WT_STOP_SENDING: unique symbol;

export type Resettable = { [WT_RESET](code?: number): void };
export type StopSendable = { [WT_STOP_SENDING](code?: number): void };
``` 

For browser-shaped facade streams, the control mapping is:
- Writable stream `abort(reason)` -> RESET_STREAM on the sending half alone
- Readable stream `cancel(reason)` -> STOP_SENDING on the receiving half alone
- Symbol controls remain available for Node-first compatibility. On a Node
  `Duplex`, `WT_RESET` tears the whole stream down (STOP_SENDING and
  RESET_STREAM with its code, then `destroy()`), because a `Duplex` has one
  `destroy()`; `WT_STOP_SENDING` stops only the receiving half. On a W3C
  stream pair, `WT_RESET` likewise ends both halves.

The code is an application error code: an integer in `0..2^32-1`, as a session
`close()` code is. A code given explicitly — to `WT_RESET`/`WT_STOP_SENDING`,
to a wasm stream's `reset()`/`stop()`, or as an `abort()`/`cancel()` reason
that is a number or carries a number in `streamErrorCode` or `code` — that is
outside that range throws `E_INVALID_ARGUMENT` on both backends instead of
being wrapped modulo `2^32`. A reason with no numeric code (a string, a plain
`Error`, none) still means 0. The direct calls throw before anything changes,
so the stream stays usable. `abort()`/`cancel()` cannot leave it usable: the
Streams algorithms error the writable or close the readable before the sink
sees the reason, so the half is still reset or stopped, with code 0, and the
returned promise rejects with the `E_INVALID_ARGUMENT` error.

The receiving side sees the peer's code. A peer reset fails the readable, and a
peer stop-sending fails the next write, with a `WebTransportError` whose `code`
is `E_STREAM_RESET` / `E_STOP_SENDING`, `source` is `"stream"`, and
`streamErrorCode` is the peer's application code. This holds for Node streams,
facade streams and server streams on both backends. Local resets and session
loss leave `streamErrorCode` null. The two halves of a bidirectional stream are
independent on both engines, as W3C specifies, for browser-shaped facade
streams and server streams in W3C form: a peer reset fails only the readable
and the writable stays usable; a peer stop-sending fails only the writable and
the readable keeps delivering. A Node `Duplex` read or written through Node's
own API is destroyed by a failed read or write, which ends both halves.

Every stream must be finished by the application. A unidirectional stream
holds a slot against the per-session and global stream caps until it is read
to the end, stopped or destroyed (an outgoing one: ended, reset or destroyed),
or its session closes. A bidirectional stream holds its slot until both halves
are done: the receiving half read to the end, reset by the peer or stopped,
and the sending half finished, reset or stopped by the peer; destroying it
ends both. A peer stream the application has not accepted yet keeps its slot,
and on wasm its WebTransport stream credit, whatever the peer does with it
(finish, reset, stop-sending), until the application accepts it or the
session ends, on both engines (`test/cross-engine/never-accepted-stream-slot.test.ts`). On native, once the receiving half has ended by any means (read to
the peer's end, reset by the peer, stopped, or handed to a read sink), an
untouched sending half also ends on the peer's stop-sending without waiting
for a write, as on wasm. On the native engine a stream dropped without any of
these keeps its slot until the garbage collector finalises it or its session
closes, and one the collector took first is counted
in `streamsAbandoned` on its session and, for a server session, on the server
(docs/OPERATIONS.md, "Abandoned streams"). That includes the W3C streams a
`/portable` native server session opens (until 1.0.0 the session and the
stream read group held them until the session ended, so a dropped one kept
its slot and sent nothing). The collector finishes the
sending half of such a stream, unless it was finished or reset already, as
0.3.0 did: the bytes of every write that resolved are sent, and the peer
reads all of them, then a clean end of stream; a bidirectional stream never
written ends with no bytes. The same holds for an outgoing unidirectional Node
stream destroyed without an error before `end()`, once every write it took
has gone out; one destroyed with writes still buffered or in flight (for
example `end(data)` then `destroy()` at once) resets its sending half with
code 0 instead, so the peer never reads a clean end of truncated data (until
1.0.0 it was finished, and its peer usually read no bytes and a clean end).
A bidirectional Node
`Duplex` differs: `destroy()` without an error before `end()` resets its
sending half with code 0, so the peer reads `E_STREAM_RESET` and may lose
bytes it had not read yet; 0.3.0 finished that half. Call `end()` first to
complete it. The peer cannot tell a stream finished this way from one the
application completed, so finish every stream you mean
to complete (`end()`, `writer.close()`) and watch `streamsAbandoned` for the
ones you forgot. A session that ends first sends nothing for its streams,
neither the FIN nor a reset. A stream still held is never collected, a
writable that refused a chunk included.

Finishing a sending half (a W3C `writer.close()`, a Node stream's `end()`,
the raw `WasmStream.finish()`, whose FIN waits for any `writeAll()` still
running and which rejects with that write's error if it fails) completes once
the peer has acknowledged every byte and the FIN, on both engines, for streams either side opened: until then
it stays pending and the stream keeps its slot (`streamsActive`). The ACK
needs only the peer's transport to receive the bytes, not its application to
read them: each write already waited for the peer's flow-control credit. The
wait is not bounded by `backpressureTimeoutMs`. If the peer stops the half
before acknowledging it, the finish rejects with `E_STOP_SENDING` and the
peer's code (also when it is called after the stop); if the session ends first
(either side closes it, the idle timeout, a lost connection) with
`E_SESSION_CLOSED`; after a local reset with `E_STREAM_RESET`. If the WASM endpoint throws during FIN submission, the original finish
promise rejects with that error. Repeated calls return the same promise
without retrying submission. The exception alone does not confirm delivery
or release the stream slot. A wasm finish
on a session that the application closed locally rejects at once, a native
one when the connection has closed. So after `await writer.close()` the peer's
transport has the whole stream, although a session closed right after still
discards whatever the peer's application had not read (see "At session end"
below). Until 1.0.0 a wasm finish completed as soon as the FIN was queued and
gave the slot back at once, so `await writer.close(); session.close()` lost
the bytes still in flight.

A successful native write means the local send queue accepted the entire
write. It does not confirm delivery. A peer can initiate close before the
writer observes it. A stopped sibling can release shared capacity during
that interval, allowing the last piece to enter the queue. Once the writer
observes session closure, a write still waiting for capacity fails with
`E_SESSION_CLOSED`.

Native stream writes are admitted in steps. A write's bytes enter the
stream's queue ahead of QUIC in pieces charged to the byte budgets; a write
that has to wait for budget takes at least one step each time its turn
comes. A step is the smallest of 16 KiB, the remaining write length and
the largest reservation allowed by the stream cap and the session and
global send halves. Each send half is half its configured byte cap rounded
down, with a minimum of one byte for positive caps only. A zero global or
session byte cap leaves both directions at zero. On an open stream it
refuses a nonempty native write immediately with `E_LIMIT_EXCEEDED`.
An incoming byte that needs queue space waits for the bounded receive
deadline (`E_BACKPRESSURE_TIMEOUT`) unless the read ends first.
For example, a 4 KiB stream cap limits
the step to 4 KiB even for a 256 KiB write. Temporary occupancy does not
shrink the step. A native stream write fails with `E_BACKPRESSURE_TIMEOUT`
only after `backpressureTimeoutMs` with no progress. Admitting at least one
such step counts as progress. There is no cap on the whole write's time (a wasm write fails after
`backpressureTimeoutMs` with no byte accepted by QUIC; `docs/PARITY_MATRIX.md`).
While one of a session's writes waits, later writes of that session wait
behind it, in the order their write promises were first polled (not call
order). On a server, writes waiting on the server-wide cap
(`maxQueuedBytesGlobal`) are ordered across sessions as well: sessions take
global bytes in turn, in the order they first waited, a step at a time while
another session waits, and a session whose own send half is full (its peer
reads nothing) is skipped, so it delays no other session; its admitted bytes
still count against the cap until they are sent or its session ends
(`docs/OPERATIONS.md`, "Flow-control windows"). Writes on one stream run one at a time, first come by first poll,
each admitted whole before the next starts; a write waiting behind another on
the same stream counts that wait against its first step and can fail with
`E_BACKPRESSURE_TIMEOUT` while the stream is still progressing. A write that
fails (or whose promise is dropped) after part of it was admitted resets the
send half natively (RESET_STREAM code 0) before the next write may start, so
the peer never reads a FIN after truncated data; its error becomes the half's
error, so later writes and `finishWait()` reject with it
(`E_BACKPRESSURE_TIMEOUT` or `E_SESSION_CLOSED`, else `E_STREAM_RESET`).
Because pieces are small, a reset can also discard bytes of an earlier write
on that stream that had resolved but were still queued. A sync `finish()`
during a write returns at once as before: the FIN is queued when that write
ends whole, the half is reset instead if the write leaves a prefix, and a
write that had admitted nothing is rejected and followed by a clean FIN.
`finishWait()` does not wait for a write in flight to complete: it ends the
half the same way, so that write stops at its next piece (a write with a
prefix admitted fails with `E_STREAM_RESET` and the peer reads a reset), and
then reports the real outcome, rejecting with the truncated write's error.
Await the write before calling `finishWait()` to send all of it.

Both engines count stream writes that wait and writes that time out, in
`streamWriteWaitCount` and `streamWriteTimeoutCount` on every session snapshot
and the server snapshot: a write counts one wait the first time any part of it
has to wait (for budget, for an earlier write on the same stream, or for room
in the stream's queue on native; for transport credit on wasm), however often
it waits, and one timeout when it fails at its own deadline with
`E_BACKPRESSURE_TIMEOUT`; later writes that report that same error count
nothing. Datagram sends are counted in `backpressureWaitCount` /
`backpressureTimeoutCount` instead (`docs/METRICS.md`, "Stream write waits
and timeouts").

A failed write ends the stream. When a write or the closing `finish` fails
(the peer's STOP_SENDING, or `E_BACKPRESSURE_TIMEOUT`), the failing callback or
promise carries that error, the send half is reset natively (RESET_STREAM
echoing the peer's code for a STOP_SENDING, otherwise 0), every queued write
fails, and a Node `Duplex` is destroyed with the error, which closes it and
releases its accounting; its receive half ends with it. On browser-shaped
facade streams and server streams in W3C form only the writable ends. This is
a behaviour change: earlier releases left the stream open with its later write
callbacks never invoked.

Every later write fails with the error that ended the stream: the write
failure, or on a browser-shaped facade or server stream the read failure that
ended both halves (`E_SESSION_CLOSED` once the session is gone; a peer reset
ends only the readable), and `E_STREAM_RESET` after a local reset. A Node stream follows Node instead: a `write()` on a
destroyed stream calls back with Node's `ERR_STREAM_DESTROYED` without
reaching the transport, and the cause is the stream's `errored` property (also
emitted as its `'error'` event).

### Metrics

The block below lists the core fields. `docs/METRICS.md` is the full
reference (paced-mirror, native send-path, sink and close-cause counters
included), and `metricsToPrometheus(snapshot, labels?)` renders a snapshot in
Prometheus text format with the `METRICS_PREFIX` name prefix
(`webtransport_`, overridable via `WEBTRANSPORT_METRICS_PREFIX`).
`DEFAULT_LIMITS` and `DEFAULT_RATE_LIMITS` export the defaults as frozen
objects; spread them into a new object to derive your own.

```ts
export type MetricsSnapshot = {
  nowMs: number;

  sessionsActive: number;
  sessionTasksActive: number;
  streamTasksActive: number;
  handshakesInFlight: number;
  streamsActive: number;

  datagramsIn: number;
  datagramsOut: number;
  datagramsDropped: number;
  datagramsDroppedRateLimited?: number;
  datagramsDroppedTooLarge?: number;
  datagramsDroppedQueueGlobal?: number;
  datagramsDroppedQueueSession?: number;
  datagramsSkippedQueueFull?: number;

  queuedBytesGlobal: number;
  /** Server datagram sends that waited / timed out. */
  backpressureWaitCount: number;
  backpressureTimeoutCount: number;
  /** Stream writes that waited, once per write / failed with E_BACKPRESSURE_TIMEOUT. */
  streamWriteWaitCount: number;
  streamWriteTimeoutCount: number;
  datagramMirrorCalls?: number;
  datagramMirrorTargets?: number;

  rateLimitedCount: number;
  limitExceededCount: number;
  /** Native only. Stream slots released by garbage collection. */
  streamsAbandoned?: number;
  sniCertSelections: number;
  defaultCertSelections: number;
  unknownSniRejectedCount: number;
  handshakeLatency?: HistogramSnapshot | null;
  datagramEnqueueLatency?: HistogramSnapshot | null;
  streamOpenLatency?: HistogramSnapshot | null;
};

export type HistogramSnapshot = {
  le: number[];
  cumulativeCount: number[];
  count: number;
  sumSecs: number;
};

export type SessionMetricsSnapshot = {
  datagramsIn: number;
  datagramsOut: number;
  streamsActive: number;
  queuedBytes: number;
  /** This session's stream writes that waited / timed out. */
  streamWriteWaitCount: number;
  streamWriteTimeoutCount: number;
  /** Native only. This session's stream slots released by garbage collection. */
  streamsAbandoned?: number;
  /** Active streams unused for limits.streamIdleWarningMs (see "Idle streams"). */
  streamsIdle?: number;
};
```

### Idle streams

`limits.streamIdleWarningMs` (default 30000, `0` turns everything below off;
both engines, servers and clients, `/portable` included) is how long a stream
may go without application activity before it counts as idle. Activity is
anything the application does with the stream: the stream being handed to it
(an open resolving, an incoming stream delivered), a read asked for or served,
a write, close, abort, cancel, reset, stop-sending, or attaching a read sink.
What the peer does never counts: a stream the peer keeps writing to that the
application never reads goes idle.

A stream the application is consuming or waiting on is never idle, however
long it waits:

- **A read outstanding.** From the moment the readable asks the stream for
  data on behalf of a reader (a pull: a pending default or BYOB `read()`, a
  `pipeTo` or `for await` in progress) until that read is answered by data,
  the end or an error. A quiet control stream parked on a read is not idle.
  On native, a server stream fed by the read group counts the same way while
  the group is feeding that read, and a Node stream counts while a `_read` is
  waiting on the transport (a flowing stream, or a `read()` below the
  high-water mark).
- **A read sink attached.** From `openReadSink` until the sink's `close()`.

A stream is idle once none of that holds and the application has not touched
it for the threshold, counted from its last operation or from when its last
read was answered. Both engines apply the same rule. One limit, from the
runtimes: a readable asks again only when its last request was answered, so
of several `read()` calls made at once only the ones the runtime asked for
count (on Bun the first two); the rest are served (see "Read-ahead") but a
stream waiting only on them can read as idle.

Every session's `metricsSnapshot()` reports `streamsIdle`: the active streams
of the session the application holds and has left idle for at least the
threshold, computed when the snapshot is taken. It is 0 after the session
closes and when the threshold is 0. On native, the streams a session holds
weakly (its Node streams, and the W3C client streams built on them) count
while they are alive; one the garbage collector took is no longer active and
is counted in `streamsAbandoned` instead. Streams the peer opened that the
application has not taken yet are not counted.

When a session reaches a stream cap while at least one of its streams is
idle, it logs one `warn` event, once per session:

```
stream limit reached with <N> idle stream(s) (no application activity for <T> ms or more): a stream dropped without close() or cancel() keeps its slot until the stream ends or the session closes (or, for some native streams, until garbage collection)
```

The check runs only where the TypeScript layer already is, never on a
timer: when a local stream open is refused for want of a stream (or has to
wait for one under `waitUntilAvailable`), and when the application is handed
a stream (an open resolving, an incoming stream delivered) that takes the
session to its cap. Wasm compares the session's active streams of that kind
with `maxStreamsPerSessionBidi` / `maxStreamsPerSessionUni`; the native
addon reports one `streamsActive` for both kinds, so native compares that
total with the sum of the two caps, and a native session at its bidi cap
with uni room left warns only on a refused open.

The event goes to the session's `log`: a native server's `log` and a client's
`connect()` `log` get `{ level: "warn", msg }`; a wasm server's `log` gets
`{ type: "streams_idle", level: "warn", msg }` and a `connectWasm()` client's
`log` the native shape; `/portable` passes `level` and `msg` through on both
engines. With `debug` the event also carries `sessionId`, `peerIp` and
`peerPort`; without, nothing beyond the text. A throwing callback is
reported on the console and otherwise ignored. Without a `log` there is no
event, and `streamsIdle` is still reported.


### Semantics (must be implemented)
- `sendDatagram()` behaves the same on both engines (native and wasm, every server-session surface: root, `/portable`, `WasmServerSession`). A payload longer than `maxDatagramSize` rejects at once with `E_QUEUE_FULL` and never waits. On native the limit is also what the connection's path carries when the send is made, which can be lower than the configured `maxDatagramSize` and can shrink during a session: a payload over it rejects the same way, and the session keeps sending (until 1.0.0 the server reported `E_SESSION_CLOSED` and a client's later sends were all lost). If the path shrinks after a client send was admitted, that datagram is dropped, as datagrams may be, and later ones still go out. Otherwise the payload must fit the session's and the server's queued-byte budgets (`maxQueuedBytesPerSession`, `maxQueuedBytesGlobal`), which inbound datagrams and stream data the application has not read yet occupy; a sent datagram holds no budget past the call. A **server** send that does not fit waits: it is retried whenever budget is released or another datagram is sent, resolves once it fits, and rejects with `E_BACKPRESSURE_TIMEOUT` once `backpressureTimeoutMs` has passed since the call (`E_SESSION_CLOSED` at once if the session closes first, locally or by the peer). A session's waiting sends go out in the order they were called: only the earliest one still waiting takes budget, a send made while others wait goes behind them even if it would fit, and when the earliest leaves (sent, timed out or closed) the next one tries at once. Every send that waits counts once in the server's `backpressureWaitCount`, however often it is retried, and every timeout counts in `backpressureTimeoutCount`. Each waiting send has its own deadline and holds only its own payload, and the payload bytes of one session's waiting sends never exceed `maxQueuedBytesPerSession`: a server send that would take them past it rejects at once with `E_QUEUE_FULL` and counts no wait (so does a payload larger than `maxQueuedBytesPerSession`, which could never fit). Payload bytes are what is capped, so many tiny waiting sends still cost a promise each. A **client** send (`connect()`'s session, `connectWasm`, the W3C `datagrams.writable`) that does not fit fails at once with `E_QUEUE_FULL` and counts nothing; the W3C writable errors with it. A native client send that fits waits only when its session's send channel (256 datagrams) is full, until `backpressureTimeoutMs` (`E_BACKPRESSURE_TIMEOUT`); sends that wait go out in the order they were called, and a send made while one waits goes behind it (until 1.0.0 waiting client sends left in the order the addon happened to run them). The payload bytes of one native client session's waiting sends never exceed the smaller of `maxQueuedBytesPerSession` and `maxQueuedBytesGlobal`: a send that would take them past it fails at once with `E_QUEUE_FULL`, copies nothing and counts no wait. A `sendDatagramBatch` is charged its whole payload (up to its first 256 elements) when called, before anything is copied, gives each element's share back as it enters the send channel, and resolves `{ sent: 0, error }` with `E_QUEUE_FULL` past the cap, except that a batch is always let in when none of the session's sends is waiting, so a batch larger than the cap still goes out on an idle session. At worst one session holds that cap, or one batch of up to 256 datagrams if larger, waiting, plus what its send channel holds (until 1.0.0 waiting client sends were unbounded). The W3C writable discards an oversize chunk and resolves. On a connection that cannot carry QUIC datagrams (the peer did not offer them) sends fail with `E_SESSION_CLOSED` on both engines: a native server or wasm send rejects at once, and a native client's sender stops, so its later sends reject. The wasm engine used to report `E_QUEUE_FULL`, which promised a retry that could never succeed. Every transport the wasm engine builds enables QUIC datagrams locally, so a send refused for datagrams disabled on the local side is an engine fault and reports `E_INTERNAL`.
- Reliable-stream receive paths apply the same bound: when the byte budget (`maxQueuedBytesPerStream`/`maxQueuedBytesPerSession`) stays exhausted — a reader that consumes nothing for a full `backpressureTimeoutMs` — the stream is stopped and pending reads reject with `E_BACKPRESSURE_TIMEOUT`. A reader that frees any capacity within the window keeps the stream. This bound is load-bearing for memory: an abandoned reader must not pin the stream's native state for the life of the process.
- Incoming datagrams are delivered via AsyncIterable on both server/client sessions. See "Incoming datagram delivery" below for the delivery contract and the native batching knob.
- Incoming streams are delivered as ReadableStream properties on `ServerSession` and as AsyncIterable methods on `ClientSession`.
- On session close, iterators/streams must terminate promptly.
- On the WASM facade, a read sink opened before the first pull takes over buffered bytes and receives exactly one EOF for a prior FIN, including an empty FIN. A session ending before takeover discards unread bytes and FIN. After a receive reset or session shutdown, opening the sink throws the first mapped terminal error synchronously. A reset retains its application code. Opening after a pull, cancellation or prior takeover fails with `E_SINK_READ_ACTIVE`.
- Session end errors open Web Streams writers even between writes. On both engines and both endpoints, an attached writer’s `closed` rejects with `E_SESSION_CLOSED`, `source` is `"session"`, and `streamErrorCode` is null. A successful FIN or prior error remains final. Pending operations must settle and release their reservations. A later write or writer close on that errored stream rejects with the session error. See [WebTransport cleanup](https://www.w3.org/TR/webtransport/#webtransport-cleanup).
- Session end at the QUIC level: a connection whose peer has closed too is kept for three probe timeouts, but for at most 1 s once its handshake has left the Initial phase. On paths with a probe timeout above about 333 ms this is shorter than RFC 9000 section 10.2 recommends, deliberately, to free memory. A packet that arrives later than that from a peer that has already closed may be answered with a stateless reset. `closed` keeps the reason it settled with; if the close reply was lost as well, a native-client operation started afterwards may reject with `E_INTERNAL` instead of `E_SESSION_CLOSED`.
- At session end (peer close, idle timeout or local `close()`) every receive stream, on the server and on the client and on both engines, that has not delivered its end to the application errors with `E_SESSION_CLOSED` (or `E_STREAM_RESET` if the peer reset it first); bytes received but not yet read are discarded, and so is a FIN the transport received but the application has not read yet: data the peer sent, even with its FIN, before closing the session is lost unless the application read it to the end first. This is the W3C cleanup algorithm, which errors every receive stream of the session (erroring a `ReadableStream` drops its queue). Only a delivered FIN closes a readable normally, and a local `cancel()` still resolves. A stream with a read in flight at the moment its session ends is read to the end of what the transport had received first, on both engines and both roles, with the W3C readables (read group on or off) and the native root Node streams: when a read is waiting at that moment (a pull or a read-ahead in flight, a Node `_read` crossing, a read-group feeder holding credit), every byte the transport received for the stream reaches the reader, followed by a clean end if the peer's FIN was among them, or by `E_SESSION_CLOSED` if it was not, never a clean end on truncated data. A peer that writes, awaits `close()` and then closes the session therefore delivers the whole stream to a reader that has a read waiting when the session ends, such as one looping on `read()` with nothing else to await. What is not guaranteed: a reader between reads (one that awaits other work after each chunk, as in `for await (const chunk of stream) await work(chunk)`) has no read in flight at that instant, so its stream fails with `E_SESSION_CLOSED` and its unread bytes are discarded; measured with a 3 ms await between reads of a 100 KB reply, the reply was lost in 16 to 40 runs of 40 depending on the surface, on both engines. For a stream the peer had not finished, only the bytes the transport had received reach the reader, not every byte the peer wrote (a peer's `write()` resolving does not mean its bytes arrived): a small unfinished stream from a wasm sender can arrive with none. A write in flight on the same bidi stream fails with `E_SESSION_CLOSED` and does not cut the read short: the W3C readable still reads to its clean end; a root Node `Duplex`, whose two halves share one error state, delivers every byte and then fails with `E_SESSION_CLOSED` instead of a clean end, the write's failure being held until the read has drained (until 1.0.0 the read stopped where the write failed, and the facade's reader got `E_STREAM_RESET` with a null code; pinned by `test/native/streams/read-beside-write-at-session-end.test.ts`). A session end is never reported to a reader as `E_STREAM_RESET` unless the peer reset the stream first. Wasm delivers what reaches JavaScript before the session's end straight to a waiting reader; native reads on from the handle, without waiting for demand, before it lets go of it (until 1.0.0 native discarded the bytes still in the transport, so a native client reading a 100 KB reply lost it in more than half of the runs, and a small one now and then; pinned by `test/cross-engine/engine-parity-stream-session-end.test.ts` and `test/native/streams/node-stream-read-at-session-end.test.ts`). A stream with no read waiting, one the application had not started reading or whose reader had stopped, still fails with `E_SESSION_CLOSED` and its unread bytes are discarded. A FIN that arrives after the reader took every byte before it counts as delivered on both engines: the readable reads one chunk ahead of its reader ("Read-ahead", below), so it reaches the FIN and closes before the session ends (until 1.0.0 native left such a FIN unread and the next read failed with `E_SESSION_CLOSED`). Holds with the read group on or off. On both engines a read, a write or a writable `close()` on a stream whose session has ended (closed locally or by the peer) fails with `E_SESSION_CLOSED` (`source: "session"`, `streamErrorCode: null`), on the server and on the client, whether or not a read was pending when the session ended and however long after (but for the late transport reset described under "Session end at the QUIC level" above), and also when the write was already waiting on flow control or on the byte budget as the session ended (until 1.0.0 such a native write failed with `E_STREAM_RESET`, or against a wasm peer with `E_STOP_SENDING` and the raw code 386759528, and one parked on the budget could resolve although its bytes were never sent); no write resolves once the session has ended. The peer's `WT_SESSION_GONE` stream resets and its stop-sending of streams it never accepted, which go with the close, are not surfaced as `E_STREAM_RESET` / `E_STOP_SENDING`. A later write fails with the same error again. The native root Node streams (`ClientSession` / `ServerSession` `Duplex`, `Writable` and `Readable`) follow the same rule: a write, `end()` or read after the session ended fails with `E_SESSION_CLOSED`. A local `close()` ends the session for its streams when it returns, on every role and both engines: a write made right after `close()`, before `closed` settles, fails with `E_SESSION_CLOSED` (until 1.0.0 the native sessions ended their streams only when `closed` settled, so such a write resolved). Ending a stream with its session sends no FIN and no stream code the peer could take for the application's, so the peer sees the session end, never a stream reset racing ahead of it: a stream the application holds is left to the session's close, and the only per-stream frames are the `WT_SESSION_GONE` RESET_STREAM and STOP_SENDING that draft-ietf-webtrans-http3 §6 asks for (wasm sends them on every stream of the ended session, since its connection may outlive the session; native on the streams the application never received, still in the accept queue, and leaves the rest to the connection's close). Both engines read `WT_SESSION_GONE` as the session ending, so the peer's pending read, write or writable `close()` fails with `E_SESSION_CLOSED`. A read or write the session's end fails (`E_SESSION_CLOSED`) ends its stream with the session the same way, with nothing on the wire. That is decided by the stream's own session and its own native calls, never by the error handed to a native Node stream's `destroy()`: a stream destroyed with another session's `E_SESSION_CLOSED` (a `pipeline()` relaying a stream of a session that ended into one of a session still open) resets its sending half and stops its receiving half as for any other error, so the peer on the open session never reads a clean end of stream on truncated data. Until 1.0.0 a native receive half the application held with bytes buffered but unread, or never accepted, was stopped with code 0 as the session ended, a native server stream whose read or write the session's end failed was stopped and reset with code 0, and a wasm writer read a native peer's `WT_SESSION_GONE` stop as `E_STREAM_RESET`: the peer's pending write could fail with `E_STOP_SENDING` code 0 or `E_STREAM_RESET` instead of `E_SESSION_CLOSED` (pinned for every engine pair by `test/cross-engine/session-end-sends-no-stop.test.ts`). On the native client, every stream the session handed out lets go of its native handle, and so of the QUIC connection and the UDP socket the `connect()` bound, once that connection has closed (at most 5 s after the session ended), even while the application still holds the stream objects; until 1.0.0 a held stream kept the socket bound until it was garbage-collected. Known limit on wasm: a peer that resets a stream with `WT_SESSION_GONE` and never closes the session leaves a read on that stream pending until the session ends, at the latest at the idle timeout; one that stops a sending half with it fails every write on that half with `E_SESSION_CLOSED`, and the half keeps its stream slot until the session ends.
- Node stream backpressure:
* writing beyond buffer returns `false`, then `'drain'` fires when writable resumes.
- `close(info)` on a server session, a client session and the `WebTransport` facade, on both engines (`WasmSession`, `WasmServerSession` and `WasmWebTransport` included), validates its argument before changing any state: `code` (facade: `closeCode`) must be an integer in `0..4294967295` and `reason` a string of at most 1024 UTF-8 bytes. Anything else throws `E_INVALID_ARGUMENT` synchronously and leaves the session open. The session APIs (everything but the `WebTransport`/`WasmWebTransport` facades, `WebTransportLike` included) also refuse any key other than `code` and `reason` (`E_INVALID_ARGUMENT: unknown close info key "<key>"`), so the facade spelling `{ closeCode }` cannot pass as a close with no code; the facades ignore unknown keys as a W3C dictionary does, so `{ code }` there is code `0`. A missing, `undefined` or empty `info` means code `0` and an empty reason; a repeated valid `close()` stays a no-op. `closed` always resolves with a number `code` and a string `reason`, `""` when no reason was given or the peer sent none, on both engines. That holds for a session the peer closes as soon as it is established (a server calling `close()` inside `onSession`): `connect()` and `ready` resolve and `closed` carries the peer's pair, for all four client × server pairs (until 1.0.0 a native client of a wasm server rejected both with a bare `E_SESSION_CLOSED: session closed during connect` and lost the pair). The session is marked closed only once the native close has been issued, so a native failure cannot leave it closed in JS but alive on the wire.
- Idle timeout: `limits.idleTimeoutMs` is QUIC's idle timeout, which ends a connection that receives no packet for that long; the connection's timeout is the smaller of the two ends' values. A client sends keep-alive pings (native: every `limits.keepAliveIntervalMs`, default `idleTimeoutMs / 3`; wasm: every `min(3 s, idleTimeoutMs / 3)`), so its own timeout never ends a healthy session; a server sends none (native: unless `limits.keepAliveIntervalMs` is set; wasm takes no keep-alive option), so a server's shorter `idleTimeoutMs` ends a healthy session that has gone quiet whenever the client pings less often than that (a native client with the default 60 s timeout pings every 20 s). Both engines behave alike as server and as client, over UDP or a relay. The session then closes with `E_SESSION_IDLE_TIMEOUT` / close info: on both engines `closed` resolves with code `3990` and the bare reason `E_SESSION_IDLE_TIMEOUT` (the facade: `closeCode: 3990`), on the server and the client side. Until 1.0.0 a wasm server pinged every session itself, so its `idleTimeoutMs` only ended a session whose path had failed.
- During `server.close()`, native sessions close with code `3993` and reason `E_SERVER_CLOSING`. WASM sessions close with code `0` and reason `endpoint closed`. See "Server shutdown close semantics" below.
- A failing `onSession`: when the callback throws or returns a rejected promise, the server closes that session with code `0` / reason `E_INTERNAL` and keeps serving. See "onSession failure" below.
- Limits and rate limits must be enforced before allocating unbounded buffers.

Examples (expected to work):
- Datagram echo server and client
- Bidi stream echo server and client
- Uni stream upload and download

## Server shutdown close semantics

When `server.close()` ends sessions the native server still owns, those sessions close
with a dedicated, wire-visible code and reason:

| Field | Value |
|---|---|
| Close code | `3993` |
| Close reason | `"E_SERVER_CLOSING"` (`E_SERVER_CLOSING`, exported from the root entrypoint) |

**When it is sent.** Every path by which `server.close()` terminates a session
uses this pair, so the peer sees one answer regardless of which one ran:

- the registry sweep that closes each session this server still owns, and a
  session whose handshake completes after the sweep;
- the accept loop's endpoint close, once the shutdown signal fires and the
  close of every session the application ended is out: its capsule
  acknowledged by the peer, or after twice the connection's round-trip time
  plus 25 ms (at most 3 s), since a peer that is gone never acknowledges;
- the drain watchdog's abort phase, when the grace period expires with sessions
  still live;
- the JS-side fallback in `createServerCloseContract`, which resolves the
  `closed` promise of every still-owned session with the same `{ code, reason }`
  so an app sees identical values whether the event arrived off the wire or from
  the local fallback.

The package exports no close-code constants: compare against the numbers.
The well-known codes are `3990` (idle timeout: reported locally with reason
`E_SESSION_IDLE_TIMEOUT` when the QUIC idle timer ends the connection),
`3992` (the server refused the session over a limit, reason
`E_LIMIT_EXCEEDED`) and `3993` (server closing, reason `E_SERVER_CLOSING`).
The reason strings are exported as constants of the same names.

**A session already closing keeps its own pair.** The server preserves an
application or peer close that precedes `server.close()`. On native, the
application close marks the registry entry as closing and stops new work.
Server shutdown waits for that close within the acknowledgement bound above.
For an ordinary session close, the three-second deadline starts when the
first close is requested and covers pending command writes and the capsule’s
acknowledgement. After a successful flush, the driver gives the peer up to
one additional second to finish its own transport teardown. Until 1.0.0 a native server's endpoint close could
overtake an application close issued just before `server.close()`, and its
client read `3993` / `E_SERVER_CLOSING` (pinned by
`test/cross-engine/server-close-session-closed.test.ts`). The wait does not
outlast the capsule: it took about 1 s with a wasm client (which keeps its
connection open after the session) and 3 s with a gone peer before 1.0.0, and
takes tens of milliseconds now.

**The peer always hears the close.** A `server.close()` called synchronously
inside `onSession` closes the connection on the wire as any other call does,
for all four client × server pairs (until 1.0.0 a wasm server freed its
endpoint before the close left, so its client's `closed` waited for the idle
timeout; pinned by `test/cross-engine/server-close-in-onsession.test.ts`).
The CONNECTION_CLOSE is never held back by congestion control or pacing (RFC
9002 section 7): until 1.0.0 a wasm server that shut down with its congestion
window full and stream data queued sent no close at all, about once in a
hundred runs with unfinished streams.

**A connect racing `server.close()`** on a native server completes or fails
promptly, on both client engines: `E_LIMIT_EXCEEDED` when the closing server
refused it before taking it on (a QUIC `CONNECTION_REFUSED`, which the client
cannot tell from an admission refusal), and `E_SESSION_CLOSED` when the server
closed it during the connect: with `3993` / `E_SERVER_CLOSING` in its message
after the QUIC handshake, or with no code before it, since QUIC carries none
that early. Attempts that reached the server while its shutdown waited are
refused rather than dropped. Until 1.0.0 a native client reported the second
kind as `E_INTERNAL`, and an attempt that arrived during that wait was dropped
unanswered and waited for its handshake timeout. A connect whose first packet
reaches the server only after its socket closed still waits for its handshake
timeout: nothing is left to answer it.

**Why it is distinct.** `3993` sits with the other well-known server-originated
close codes (`3990` idle timeout, `3992` limit exceeded) and answers a question
the application close code `0` could not: *this session was taken down
deliberately by its server, it was not lost*. A peer can therefore reconnect
immediately instead of treating the close as a transport failure, and the server's
own `sessionsClosedByReap` metric is keyed off the same code.

**`E_SERVER_CLOSING` is a close reason, not a thrown error.** It never appears as
`WebTransportError.code`, so it is deliberately absent from the native
error-message parser's code list and from the `strictW3CErrors` mapping table
above; it is in the `ErrorCode` union and exported alongside its peers because
the reason string is API and callers compare against it.

**Changed in 1.0.0-pre:** these sessions previously closed with application code
`0` and the free-text reason `"server closing"`, which was indistinguishable
from an ordinary application close and carried no stable code. Applications
matching on the old pair must switch to `3993` / `E_SERVER_CLOSING`.

The wasm backend does not send this pair — its endpoint close is code `0` /
`"endpoint closed"`, and a client of either engine observes `{ closeCode: 0,
reason: "endpoint closed" }`. See
`docs/PARITY_MATRIX.md`, "Session shutdown on the wire", for the recorded
divergence and why it stands.

## onSession failure

When the application's `onSession` callback throws, or returns a promise that
rejects, the server ends that one session; every other session and the server
itself carry on. The same holds on both engines, through the root
`createServer`, the wasm `createServer` / `createIwaServer` and `/portable`.

| Field | Value |
|---|---|
| Close code | `0` |
| Close reason | `"E_INTERNAL"` |

The pair is the same for a throw and a rejection, and it is all the peer
learns: the exception's message never goes on the wire, because an
application's error text is server-side detail. The peer's `closed` resolves
with `{ closeCode: 0, reason: "E_INTERNAL" }` on the facade (`{ code: 0,
reason: "E_INTERNAL" }` on a session API), and so does the failing session's
own `closed` on the server. Code `0` because no well-known code fits: `3993`
says the server is shutting down, which it is not.

The error goes to the server's `log` callback, once, as
`{ level: "error", msg: "E_INTERNAL: onSession callback threw: <message>" }`
(`rejected` for a rejection) with `sessionId`, `peerIp` and `peerPort`, on
both engines; a wasm server's event also carries
`type: "session_callback_failed"`, and `/portable` delivers it with that
`type` on wasm and `"log"` on native. A server without a `log` prints the same
`msg`, prefixed `[webtransport] `, with `console.error` instead, so the
failure is never dropped. On wasm a manager `onCallbackError` hook, when one is
installed, also receives the error, and then the console is skipped.

The close is sent from inside `onSession`'s failure handling, so on a wasm
server it can leave in the same flight as the CONNECT response; every client
still sees the session established and then closed with the pair.

In 0.3.0 a throwing or rejecting `onSession` left the session open and logged
the same `E_INTERNAL: onSession callback threw: <message>`. The 1.0.0 release
candidates closed a native session with the exception's message as the
reason, and left a wasm session open with the error printed on the console.

## Outgoing datagram batching

`sendDatagramBatch(datagrams)` sends many datagrams across one Node-API
crossing. It is **native-only**, for the same reason batched receiving is: the
crossing is what it amortizes, and the wasm backend has none. `/portable` keeps
`sendDatagram()` as the whole of its sending contract.

It **resolves** rather than rejects for transport conditions, with **prefix**
semantics:

```ts
const { sent, error } = await session.sendDatagramBatch(datagrams);
// datagrams[0 .. sent) went out, in order.
// error (when present) is why datagrams[sent] failed.
// datagrams[sent + 1 ..] were not attempted.
```

A partial send is normal on an unreliable transport, and throwing would discard
the `sent` count that makes the outcome actionable: the caller drops or retries
`datagrams[sent]` and re-calls with the remainder. `error` carries the same
codes the single-datagram path throws — `E_QUEUE_FULL` for an element longer
than `maxDatagramSize`, `E_BACKPRESSURE_TIMEOUT`, `E_SESSION_CLOSED` — because
the batch inherits each handle's per-datagram semantics element by element and
does not invent behavior of its own.

It still **throws** synchronously, before any crossing: `TypeError` for a
non-array argument or a non-`Uint8Array` element, and `WebTransportError` with
`E_SESSION_CLOSED` on an already-closed session.

Contract points worth stating:

- **Payloads are copied before the promise is returned.** A caller may reuse or
  overwrite its arrays immediately.
- **One backpressure deadline for the whole call.** A caller who made one call
  waits at most one `backpressureTimeoutMs`, not one per element — and not one
  per crossing either. An array longer than the 256-element native cap is split
  into several calls (see "No length limit" below), and each crossing is told
  how much of the budget the call has already spent, so the deadline is what
  remains rather than a fresh one. A crossing that begins with the budget spent
  still sends every element that does not have to wait: the byte reservation is
  attempted before the deadline is consulted.
- **The byte reservation is per element**, never `sum(len)` against
  `maxQueuedBytesPerSession`: a whole-batch reservation larger than the session
  budget would wait on a release that can never come.
- **The copies are capped while they wait.** A server session's batch is
  charged its whole payload (the elements one crossing carries) against the
  session's waiting payload bytes when it is called, before anything is
  copied, and each element gives its share back as it takes its reservation.
  A batch that would take the waiting bytes past `maxQueuedBytesPerSession`
  resolves `{ sent: 0, error: "E_QUEUE_FULL" }` at once and copies nothing,
  except that a batch is always let in when nothing of the session's is
  waiting, so a batch larger than the cap still goes out on an idle session.
  Concurrent batches that together pass the cap therefore see `E_QUEUE_FULL`
  even when budget is free (until 1.0.0 a server batch was charged one
  element at a time, after all of it was copied). The native client charges
  its batches the same way (see `sendDatagram()` semantics).
- **No length limit.** Native carries at most 256 elements per call (the same
  constant as the receive cap) and the JavaScript layer chunks, so `sent` is
  always an absolute index into the caller's array. A raw-addon caller that
  exceeds the cap gets `{sent: ≤256, code: "E_BATCH_TOO_LARGE"}` rather than a
  silently truncated send.
- **Send one datagram with `sendDatagram()`.** Array marshalling has a fixed
  cost that a batch of one has nothing to amortize it over.

The W3C `datagrams.writable` surface has **no** batch API and is not planned to
grow one. A single `WritableStream` writer structurally cannot present more than
one chunk to its sink — the microtask that would flush a coalesced batch runs
between two sink invocations — so a batching sink measures a mean batch size of
1.00 in practice, and reaching a real batch through one writer would require
either a timer-based fill or resolving `write()` before delivery. Applications
that need batched sending must hold the native session handle; the W3C path
costs roughly one crossing per datagram and that asymmetry is deliberate.

## One payload to many sessions

`server.sendDatagramMirror(targets, payload)` sends the same payload to many of
that server's sessions across a single Node-API crossing. It is **native-only**,
for a stronger reason than batched sending: the crossing it amortizes does not
exist on wasm, and the wasm backend has no session registry to fan out through.

It is the fan-out of the promise-free fast path that `session.sendDatagram()`
tries first, **not** of its parking fallback: the call is synchronous, hands
JavaScript no promise, and never waits. (That fast path is the addon's
internal `trySendDatagram`; it is not a method on the public session.) A promise costs more
than the whole fan-out below roughly a thousand targets; a serial parking
fan-out would let one slow subscriber hold every other; a concurrent one would
allocate a future per target — the allocation the API exists to avoid.

The envelope is a **set, not a prefix**:

```ts
const { sent, failures } = server.sendDatagramMirror(targets, payload);
// Every target was attempted, independently and in list order.
// sent + failures.length === targets.length, always.
```

A target list has no ordering obligation — subscriber 4 being gone says nothing
about subscriber 5 — so a dead target never stops the broadcast. This is the
sharpest difference from `sendDatagramBatch`, whose prefix envelope is correct
only because element `k+1` of one session's batch genuinely cannot precede
element `k`.

`failures` is the actionable half, and it names the failing **session id** as
well as its index:

- `E_SESSION_CLOSED` — unknown, reaped, or owned by another server in this
  process. At ten thousand subscribers reaping is normal, so this list *is* the
  reap list.
- `E_QUEUE_FULL` — the payload is longer than `maxDatagramSize`, or the target
  had no queued-byte budget at this instant, or a `session.sendDatagram()` to
  that target is still waiting (parked) for budget: the mirror never goes ahead
  of a waiting send, so such a target refuses it even when its budget has room.
  Internally the last two are the non-parking send's `E_WOULD_BLOCK`, which has
  no public identity and reads as `E_QUEUE_FULL`. The mirror never waits, so
  this is where backpressure lands; the remedy is `session.sendDatagram()` on
  just those targets, which is the only path allowed to park.

Contract points worth stating:

- **The payload is copied once, before the fan-out**, and shared by reference
  with every target: `N` copies out of JavaScript become one. A caller may
  overwrite its array the moment the call returns.
- **The peak byte reservation is one payload**, never `N × len`. Reserving a
  whole fan-out against a per-session budget is meaningless (they are different
  sessions) and against the global budget it would fail broadcasts every
  individual send would have made.
- **No deadline, because nothing waits.** The call performs `N`
  reserve/try-send/release triples and returns.
- **Targets are owner-scoped.** An id belonging to another server in the same
  process is reported `E_SESSION_CLOSED` and receives nothing.
- **Duplicate targets are delivered to twice.** The parameter is a list, not a
  set; deduplicating would cost a hash set per call to second-guess a caller who
  may have meant it.
- **At most 10,000 targets per call**, a JavaScript-thread stall budget
  expressed in targets. Over-cap throws `RangeError` synchronously, before
  anything is sent — safe precisely because the call is synchronous, so there is
  no promise to reject. The JavaScript layer deliberately does **not** chunk:
  splitting a target list across two calls is observably identical to one call
  over the union (no deadline to divide, no ordering across targets), so the
  caller owns the decision of when to yield the loop. That is exactly the
  property `sendDatagramBatch` lacks, which is why *it* chunks.
- **It throws only for programming errors**: `TypeError` for a non-array target
  list, a non-string element or a non-`Uint8Array` payload, and `RangeError`
  over the cap. Never for a transport condition.
- **Metrics.** `datagramMirrorCalls` and `datagramMirrorTargets` count the
  calls and the targets they attempted. `datagramSendsAsync` deliberately does
  **not** move: the mirror creates no promise, and that counter's meaning is
  host-loop exposure. Per-session `datagramsOut` increments once per delivered
  target, so a mirrored datagram is indistinguishable from a looped one in the
  per-session counters a delivery ratio reads.

### The paced mirror (experimental)

*Experimental: see "Experimental surfaces" below.*

`server.sendDatagramMirrorPaced(targets, payload)` is a **separate** method that
hands the same fan-out to the native egress pacer's schedule. It exists so that
the contract above can stay exactly what it says: `sendDatagramMirror` is not
paced and never will be, whatever the pacer is configured to. Pacing
changes what a successful count *means* — from "quinn took it" to "a schedule
accepted it" — and that is the one word the synchronous contract sells, so the
paced envelope is a different object with a different vocabulary.

- **The envelope is admission, not delivery.** `{ admitted, refused }`. When the
  call returns, no target has been resolved, owner-checked or budget-checked.
  `admitted` is targets the schedule took; `refused` names, per index, the ones
  it would not, always `E_QUEUE_FULL` and always because the queue was already
  holding its bound of outstanding work (targets or bytes).
  **Admission is a prefix**, unlike the synchronous envelope: the schedule
  takes targets in list order until a bound is reached and refuses the rest of
  the list, so `refused` is always the tail. Under sustained saturation the
  same trailing positions are refused call after call; a caller that needs
  fairness must rotate its own target list between calls. Refusals are still
  reported per index, so the caller never reconstructs the boundary.
- **No worker, no admission.** If the pacer thread cannot be started (thread
  exhaustion), nothing is admitted: every in-cap target of that call is
  refused with `E_QUEUE_FULL`, and any work a dead pacer thread left queued is
  released and reported as `E_QUEUE_FULL` through `readMirrorReports()`. The
  call never claims an admission no thread will deliver.
- **Per-target outcomes are drained out of band.**
  `server.readMirrorReports(max?)` returns `{ target, error }` entries for
  **failures only** — synchronous, promise-free, never throwing, `[]` when
  nothing is pending. A caller counts deliveries as `admitted` minus the
  failures it drains. `E_SESSION_CLOSED` reports are the reap list and
  `E_QUEUE_FULL` reports are the retry list, the same two lists the synchronous
  envelope hands back immediately. A payload too long for a target's path also lands
  in the retry list, and retrying it there cannot succeed: keep payloads within
  the session's `maxDatagramSize`.
- **The ring is fixed at 4,096 entries** and drops oldest on overflow, counting
  every drop in `metricsSnapshot().mirrorReportsDropped`. Bounded by
  construction: a caller that never polls costs a constant. `drained +
  mirrorReportsDropped` reconciles against the pacer's own `deferredFailures`,
  which is the falsifier for the reporting path itself.
- **Two backpressure signals, separately named.** `refused` at admission means
  the schedule was full; an `E_QUEUE_FULL` *report* means that target had no
  byte budget when its turn came. The synchronous API conflates them.
- **The cap stays 10,000, with a different justification.** On the synchronous
  path it is a JS-thread stall budget; a paced call's cost on that thread does
  not grow with the list, so here it is an argument-sanity bound, kept because a
  `RangeError` is cheaper to debug than a silent mass refusal.
- **Metrics.** `datagramMirrorPacedCalls` and `datagramMirrorPacedTargets` move;
  `datagramMirrorCalls`, `datagramMirrorTargets` and `datagramSendsAsync` do
  not. No promise is created here either.
- **Turning the pacer on.** `createServer({ egressPacer: { pps, clump?,
  queueMs? } })` configures it (clump 1–64, default 32; queueMs default 250).
  The pacer is process-wide: one schedule and one thread. The first
  configuration a process resolves wins, either this option on the first
  server that passes it or, failing that, the environment fallback
  `WEBTRANSPORT_PACER_PPS` / `_CLUMP` / `_QUEUE_MS` on first use. A later server
  that asks for a different configuration fails with `E_INVALID_ARGUMENT`;
  the identical one is accepted. The configuration is committed only after
  the server is created, so a failed `createServer` does not consume it.
  Bounds: `pps` 1–1,000,000, `queueMs` 1–5000. The queue is capped at
  `max(clump, floor(pps × queueMs / 1000))` targets and at 64 MiB of queued
  bytes (payload once per job plus the UTF-8 length of each target id and
  24 bytes of overhead per target). Admission refuses past either bound.
- **With the pacer off** it throws a `WebTransportError` with code
  `E_UNSUPPORTED_ARGUMENT` rather than quietly running the inline loop, with a
  distinct message from the one an addon built without the pacer produces.
  Native-only, like the synchronous mirror.

## Incoming datagram delivery

`incomingDatagrams()` is the same public API on both native session classes and
on `/portable`: an `AsyncIterable<Uint8Array>`, memoized per session, yielding
one datagram at a time, in the order the backend received them, terminating
once the session is closed. Datagrams are droppable by contract — nothing below
turns a lost datagram into an error.

Internally the native backend no longer crosses Node-API once per datagram. The
generator calls `readDatagramBatch(max)` on the native handle, which resolves
`Uint8Array[] | null`, and yields the returned items one by one before asking
for the next batch. `max` is clamped silently to `1..=256` in native; the
JavaScript layer clamps first, so the native clamp is a backstop. The batch
methods are reject-free: data, EOF, closure, and an out-of-range `max` all
resolve rather than throw. Only a runtime panic or an unrecoverable Node-API
allocation failure can still reject, exactly as on the pre-existing single-read
path.

Receive overflow policy (both engines):

1. When a server session's byte budget cannot take one more datagram of
   `maxDatagramSize`, the server stops pulling datagrams from QUIC. They wait
   in the transport's datagram receive buffer (256 KiB per connection on both
   engines, which drops its oldest datagram to make room past that) and are
   delivered once the application reads and frees budget. A budget smaller
   than `maxDatagramSize` never stops the pull. A WASM connection carrying
   several sessions (a pooling client) stops pulling only when every one of
   its sessions is full: while one has room, a datagram read for a full
   session is dropped if it does not fit, so a session that does not read
   never stalls its siblings. A native session is its own connection, so the
   case does not arise there. Until 1.0.0 a WASM server never stopped pulling
   and dropped every datagram past the budget. What the transport buffer
   drops is counted in `datagramsDropped` and
   `datagramsDroppedTransportBuffer` as it happens, while the session is
   open (docs/METRICS.md). When the last session ends, both engines
   discard datagrams still in the transport buffer without counting them
   as received or dropped. A WASM server counts a later datagram arriving
   without a live session in `datagramsDropped`.
2. A client never stops pulling: a datagram that does not fit the client
   session's budget is dropped, on both engines.
   The native client also refuses the newest arrival immediately when its
   256-slot channel is full. It preserves queued FIFO order and counts each
   refusal once in `datagramsDroppedIncoming`. WASM reports receive drops
   through the manager's `datagramsDropped`. Outbound sends retain backpressure.
3. On the server, a datagram already pulled that cannot be queued for the
   application counts under `datagramsDropped` (queue-session reason).
4. Overflow never closes the connection, and the engine never awaits an
   enqueue without also watching for close, so an application that does not
   read datagrams cannot keep its session alive after the peer closes.

### `WEBTRANSPORT_DATAGRAM_BATCH`

| Value | Effect |
| --- | --- |
| unset or invalid | `64` (the default) |
| `0` | legacy path: one `readDatagram()` call per datagram |
| `1` | the new batch path with degenerate one-item batches |
| `2`–`256` | batch size |
| negative | `0` |
| greater than `256` | `256` |

"Invalid" means empty, non-decimal, non-finite, or non-integer. The variable is
read **once at module initialization**, so a process cannot change delivery
shape halfway through a session's lifetime, and it is **native-only** — wasm
datagram delivery does not go through Node-API and is unaffected.

The knob is a performance dial, but it is not purely one: because batching wins
the close race by needing one round-trip instead of one per datagram, the batch
size visibly changes how much tail a consumer receives when the peer ends the
connection cleanly (see deviation 3 below). Do not treat a change in observed
tail length as a bug.

### Buffering bounds

Draining moves up to `max` items out of the native channel per acquisition, so
effective buffering becomes `2048 + max` datagrams per server session and
`256 + max` per client session, and the per-session byte budget
(`maxQueuedBytesPerSession` on the server, the client datagram budget) is
loosened by up to one batch of payload bytes. The pull model still bounds total
in-flight data: no new batch is requested until the consumer has drained the
previous one.

### Semantic deviations

Three JS-visible behaviors changed. All three are permitted for an unreliable,
droppable transport, and all three are stated rather than hidden.

1. **Post-close prefetch.** The generator may yield up to `max` already-
   delivered datagrams after the session is closed, instead of at most 1.
2. **Mid-batch abandonment.** Abandoning the iterator mid-batch discards up to
   `max - 1` already-received datagrams, instead of at most 1.
3. **Close-time drop-not-drain.** On a sticky close, a parked or newly entered
   read returns EOF immediately and datagrams still queued natively are
   discarded. Previously a parked read drained every buffered item before
   yielding EOF. This applies to **both** handles and **both** lanes — the
   legacy `WEBTRANSPORT_DATAGRAM_BATCH=0` path shares the same sticky lifecycle
   wake, so it is not confined to batch mode. It is JS-visible delivery only:
   reservation accounting for the discarded remainder is settled internally in
   both directions, so no budget or gauge is stranded, but settlement is
   bounded rather than instantaneous.

On a clean connection end, how much of the remaining tail a consumer receives
**depends on the configured batch size, and no count is guaranteed**. In one
measured run over the same 12-datagram tail: 2 of 12 delivered at
`WEBTRANSPORT_DATAGRAM_BATCH=0` versus 12 of 12 at `64`. Those counts are an
illustration of the effect, not a specification of it — the quantity is racy,
which is why the tests that cover it assert ranges rather than equalities. The forwarder is no longer an independent
unconditional discarder, but in production forwarder EOF and connection end
coincide and the terminal drain still discards that remainder — the improvement
is a **race window that batching is more likely to win, not a delivery
guarantee**.

### `iter.throw()` mapping

The shared generator now yields outside its `try`, so an error injected with
`iter.throw()` at a yield point is no longer passed through the error mapper: it
propagates as the caller's own error. Nothing in this repository calls
`iter.throw()`, and `AsyncIterator.prototype.throw` is optional in the language
spec so `AsyncIterable<Uint8Array>` promises nothing about it, but the method is
reachable from user code because `incomingDatagrams()` returns the generator and
its `[Symbol.asyncIterator]()` returns itself. The new behavior is strictly
better than the old: previously an injected error whose message merely resembled
a session-close error was silently converted into a clean `done: true`, and any
other injected error was rewrapped as a `WebTransportError` the caller never
threw.

## Incoming stream chunk delivery

*Chunk batching (`WEBTRANSPORT_STREAM_BATCH_BYTES`) is experimental: see
"Experimental surfaces" below. The default, unbatched path is stable.*

Receive-side stream data crosses Node-API once per quinn assembler chunk by
default. `WEBTRANSPORT_STREAM_BATCH_BYTES` turns on a coalescing crossing
instead: the addon's `readBatch(maxBytes)` parks for the first chunk and then
takes only what is *already* queued — no timer and no fill wait — and delivers
the run as one `Uint8Array`, one copy, straight into the engine's allocation.

The knob is **off by default**: unset, invalid, or non-positive means every
receive path calls the pre-existing `read()` and behaves exactly as before.
Positive values are the per-crossing byte budget, clamped to `1 MiB` in
JavaScript and again in native against the per-stream receive window
(`maxQueuedBytesPerStream`) — a budget above the window can never be filled.
Like the datagram knob, it is read **once at module initialization**.

Batching changes chunk sizes and nothing else:

- **Terminal events are never merged.** A batch that runs into FIN, RESET or
  STOP_SENDING delivers its bytes and leaves the terminal event for the next
  call, which observes it exactly as an unbatched read would. Chunk boundaries
  were never framing (they are not in QUIC either), so a larger chunk is
  within the existing contract.
- **Byte accounting is unchanged.** Each coalesced chunk keeps its three-tier
  reservation until the payload has been materialized for JavaScript, so
  reservations are released on consumption, never at coalesce time, and the
  documented `E_BACKPRESSURE_TIMEOUT` bound above still applies per chunk.
- **Node `push()` and BYOB are unaffected.** One crossing still produces one
  `push()`, so `push() === false` stops the reader where it did before, and
  BYOB readers see a larger view and nothing else.

### Read-ahead

A native incoming stream readable, direct or group-fed, and a native
`datagrams.readable` with `datagramsReadableType: "bytes"`, serve every read
waiting at once, default and BYOB, in order. Bun pulls a readable byte stream
once for several waiting reads and never again after serving one, so after
each chunk a waiting read took, the readable reads the addon once more
whether or not another read waits. That bounds read-ahead to **one chunk**
(one crossing: a quinn chunk, or one batch with
`WEBTRANSPORT_STREAM_BATCH_BYTES`) per stream:

- The chunk nobody waited for waits in the readable's queue and stops the
  reading; the next read takes it without crossing the addon, and the read
  after that pulls again.
- It stays charged to `maxQueuedBytesGlobal` / `maxQueuedBytesPerSession` /
  `maxQueuedBytesPerStream`, and shows in the session's `queuedBytes`, on
  server and client sessions alike (see docs/METRICS.md): the addon keeps the
  reservation of a stream's most recent read until the stream's next read
  begins, a `STOP_SENDING` (the readable's `cancel()`), or the stream's
  release (a reset, dispose or the session's end). A chunk a reader takes
  from the queue therefore stays charged until that reader reads again.
- Like any byte budget, it counts toward the session's and the endpoint's
  caps: when held chunks and queued bytes fill them, further reads on that
  session wait for room, and fail with `E_BACKPRESSURE_TIMEOUT` after
  `backpressureTimeoutMs`, as before.
- When the session ends, a chunk still in the queue is discarded with the
  rest of the stream's unread bytes (the readable errors with
  `E_SESSION_CLOSED`); a cancel discards and releases it too. A FIN read
  ahead, after the reader took the last byte, has closed the readable
  already, so the next read ends cleanly.
- A datagram read ahead comes out of the batch the incoming-datagram
  iterator already holds (see "Incoming datagram delivery"), so it adds one
  datagram to that bound and is not charged to a stream budget.

Until 1.0.0 native read only from `pull`, served two concurrent default reads
and one BYOB or bytes-datagram read, and parked the rest.

`WEBTRANSPORT_STREAM_BATCH_DIAGNOSTICS=1` accumulates per-process crossing
counters — crossings/s, mean bytes per crossing, largest batch — over both the
batched and the unbatched path, so a comparison between them is measured by one
instrument. The snapshot is reachable only through the unstable `__TESTING__`
bag.

### Cross-stream read group

Server-accepted incoming readables (bidi and uni) are fed by one
process-level native read group **by default**. Each stream gets a native
feeder that loops the handle's own `read()` (or `readBatch` when
`WEBTRANSPORT_STREAM_BATCH_BYTES` is set); one `next()` crossing hands
JavaScript every queued stream's chunks, which are demultiplexed into each
stream's byte stream. The consumer's `read()` resolves on the JS thread as
before; only the number of Node-API crossings changes.

- `WEBTRANSPORT_STREAM_READ_GROUP=0` turns it off: every readable then pulls
  the addon directly, one crossing per read. Unset or any other value leaves
  it on. Read **once at module initialization**.
- **At most one chunk of read-ahead.** A feeder makes one read per read the
  consumer has outstanding, plus one after each chunk a waiting read took,
  exactly the reads the direct pull makes (see "Read-ahead" above). The
  chunk read ahead stays charged to the receive budgets while it waits in
  the readable's queue; everything else a stalled consumer has not asked for
  stays in the transport, under QUIC flow control and `maxQueuedBytesGlobal`
  / `maxQueuedBytesPerSession` / `maxQueuedBytesPerStream`. (An earlier
  read-ahead window, `WEBTRANSPORT_STREAM_READ_GROUP_WINDOW`, let up to
  256 KiB per stream sit in JavaScript queues outside those budgets and was
  removed; the variable is ignored.)
- A stream's state leaves the group when its owner releases it (dispose,
  reset, session close), whether or not it was ever read.
- Feeders start lazily, on a readable's first pull: a stream that is never
  read holds no read-ahead, and `openReadSink` can still claim it. Once the
  feeder has started the stream counts as read and `openReadSink` throws
  `E_SINK_READ_ACTIVE`; a read on a sink-owned stream errors with
  `E_SINK_ACTIVE`, exactly as on the direct path.
- Client-side readables always use the direct pull.

## Experimental surfaces

The surfaces below ship in 1.0 but are **experimental**. They are documented,
tested and supported, but their shape **may change in a 1.x minor release**,
not only in a major one. Each export is tagged `@experimental` in its TSDoc,
and `docs/PARITY_MATRIX.md` marks each one. Everything else in this spec is
stable.

| Surface | What may change | Reference |
|---|---|---|
| Stream chunk batching (`WEBTRANSPORT_STREAM_BATCH_BYTES`, off by default) | the knob's name and its byte-budget semantics | "Incoming stream chunk delivery" above |
| Egress pacer: `ServerOptions.egressPacer`, `sendDatagramMirrorPaced()`, `readMirrorReports()`, `EgressPacerOptions`, `DatagramMirrorAdmission`, `MirrorReport`, and the metrics `datagramMirrorPacedCalls`, `datagramMirrorPacedTargets`, `mirrorReportsDropped` | the option's shape, admission and report semantics, the ring size, and the `WEBTRANSPORT_PACER_*` fallback | "The paced mirror" above; `crates/core/docs/egress-pacer.md` |
| Multi-process binds: `ServerOptions.reusePort`, `quicLb` (`QuicLbOptions`), `reusePortSteering`, and the decoders `decodeQuicLbServerId`, `decodeQuicLbConfigRotation`, `quicLbCidLength` | option shapes and validation, and the CID layout version (draft-ietf-quic-load-balancers) | `docs/OPERATIONS.md` ("Multi-process binds", "QUIC-LB connection IDs"); `docs/quic-lb.md` |
| Wasm engine internals on `/wasm`: the `WasmModule` interface (the raw wasm-bindgen ABI), the `WasmSession` and `WasmStream` constructors and their `conn` and `handle` fields, `WasmTransportManager`, `WasmWebTransportServer.unwrap()`, the engine's callback set `WasmSessionEvents`, the cert plumbing `WasmCertModule` and `WasmCertRotator`, and the helpers `selectBackend`, `isWasmRuntime`, `createW3CMappedError`, `normalizeW3CBrowserName`, `validateW3CClientOptions` and `validateWasmWebTransportOptions` | anything: they expose the engine's plumbing. The loaders that return a `WasmModule` (`loadWasmModule()`, `loadWasmWebModule()`) are stable, and so are `close()`, `metricsSnapshot()` and `setLog()` on the manager that `serveOverUdp()` and `connectWasm()` return | `packages/webtransport/src/wasm.ts` |
| Native stream sink: `openReadSink()` (and the stream methods of the same name), `SinkReader`, `StreamSink*`, `SinkRecord*`, `SinkTaskStateName`, the `./sink-reader` subpath, the `E_SINK_*` error codes (`ExperimentalSinkErrorCode`), and the metrics `sinksActive` and `sinkDroppedRecords` | options, ring layout version, record types, and the set of `E_SINK_*` codes | `docs/RFC_STREAM_SINK.md` |

A raw `WasmStream` operation on a missing half sends no frame and leaves
the existing half usable. On a locally opened unidirectional stream,
`stop()` has no effect. On a peer-opened unidirectional stream, `reset()`
has no effect. `finish()` and `writeAll()` with a nonempty payload reject with
`E_STREAM_RESET` because the stream has no send half. The synchronous
`write()` returns `-1` and the endpoint's `takeStreamWriteError()` reports
`E_INVALID_ARGUMENT: stream has no send half`. The endpoint stays usable.

The engine opens every peer stream paused: its bytes stay in the QUIC receive
window, charged to no budget, until the host resumes it. The package's own
sessions, servers and facades resume a peer stream when the application takes
it. A host that drives the raw ABI (`WasmEndpoint` with its own
`WasmSessionEvents.onStreamOpened`) must call `streamResume(stream)` on the
endpoint (or `resume()` on its `WasmStream`) once it takes the stream;
otherwise the stream never delivers data, and it keeps its slot and its
stream credit. Until 1.0.0 the engine read every peer stream at once, so a
raw-ABI host received data without resuming.

An experimental surface becomes stable when this table stops listing it.
Removing one outright still takes a major release.

Not every stable export is described elsewhere in this spec, so to be
explicit: `exportTicketVault()` / `importTicketVault()`,
`releaseNativeMemory()`, `clientPoolMetricsSnapshot()`,
`ServerSession.goAway()` and `ServerOptions.allowEarlySession` are **stable**
root API under the semver rules below, not experimental.

## API stability and semver

### The exported surfaces

The package exports exactly **four** entrypoints: the three API surfaces below
and the experimental `./sink-reader` subpath. They promise different things.
`packages/webtransport/test/cross-engine/public-surface-contract.test.ts` freezes all four
export lists at runtime. It also checks the shared session/server contract of
the three API surfaces at compile time (`tsc --noEmit`) and against a live
session from each backend. `scripts/check-api-surface.ts` freezes their
declarations: every exported type, option and signature of each entry point is
committed under `docs/api-surface/`, and CI fails on any change not committed
there (`docs/CI.md`).

| Entrypoint | Contract |
| --- | --- |
| `@webtransport-bun/webtransport` (root) | Native Node-API server/client API. `createServer()` is **synchronous**. Node streams (`Duplex`/`Writable`) on the session stream constructors. Native-only capabilities live here and only here: `releaseNativeMemory()`, `exportTicketVault`/`importTicketVault`, `connect()`, `metricsToPrometheus()`, `ServerSession.goAway()`, SNI/cert rotation, keep-alive and congestion-control knobs. |
| `@webtransport-bun/webtransport/wasm` | Async WASM/IWA API. `createServer()` returns a promise. Backend-specific extensions are allowed and documented here: Direct Sockets binding, `UdpTransport` injection, ticket-store hosts, `serveOverUdp`, self-signed cert generation and `certHashBase64` pinning. |
| `@webtransport-bun/webtransport/sink-reader` (**experimental**) | The Worker-side consumer of the native stream sink: `SinkReader` and its record types, importable without loading any native code. It is the same `SinkReader` the root re-exports, and it may change in a 1.x minor with the rest of the sink (see "Experimental surfaces"). |
| `@webtransport-bun/webtransport/portable` | The common async subset implemented by *both* backends: one `createServer()` returning `PortableServer` (it binds `127.0.0.1` when `host` is omitted, on both backends; the root native `createServer` binds `0.0.0.0`), whose sessions expose `id`, `peer`, `ready`, `closed`, `close()`, `drain()`, `sendDatagram()`, `incomingDatagrams()`, the two incoming-stream `ReadableStream`s, the two stream constructors, and `metricsSnapshot()`. Stream constructors resolve to W3C `{ readable, writable }` pairs on both backends (on native, streams on the native handle with independent halves, as the incoming streams are; `docs/PARITY_MATRIX.md` lists the two differences left). The `log` option receives one event shape on both backends, `PortableLogEvent` `{ type, level, msg, ... }` (native events are all `type: "log"`; the `type` vocabulary and extra fields are backend-specific). `incomingDatagrams()` is equal *within the contract*: same item type, memoization, receive order, and bounded termination, but not identical hidden buffering — native batching stays active behind `/portable`, with the bounds in "Incoming datagram delivery" above. |

Capabilities only one backend can honour stay out of `/portable` by design —
native `goAway()` (the wasm h3 module has no control-stream `GOAWAY` handling),
native keepalive and ticket-vault APIs, wasm ticket hosts, and IWA Direct
Sockets. `PortableServer.certHashBase64` is the one deliberately optional field:
wasm clients pin a hash, native clients chain-validate, so it is present on wasm
and `undefined` on native.

`/wasm` is under semver for its documented names, like the root: its export
list is frozen, and what this spec, the README's wasm section and
`docs/WASM_PROTOCOL_SCOPE.md` document for those names changes only in a major
release. The engine internals it also exports are experimental (see
"Experimental surfaces"); `normalizeWasmEndpointOptions` and `InMemoryRelay`
are documented APIs and stay stable. `InMemoryRelay` delivers each packet as a
macrotask, like a socket, so endpoints exchanging packets never starve timers. Separately, `docs/release-status.json`
labels `/wasm` `candidate` until its release claims pass: that records missing
release evidence, not permission to break documented names.

### Frozen exports this spec does not spell out

The TypeScript API above is the core contract, not the full export list.
These frozen exports are public too; their contract lives in their TSDoc and
in the document named:

- **Root, W3C-shaped client:** the `WebTransport` class with
  `WebTransportClientOptions`, `WebTransportSendGroup`,
  `WebTransportCloseInfo`, `WebTransportCongestionControl` (the one
  congestion-control union every `congestionControl` option and getter uses;
  `/wasm` exports it too, and its older `W3CCongestionControl` is an alias),
  `WebTransportConnectionStats`,
  `WebTransportDatagramDuplexStream`, `WebTransportBidirectionalStream`,
  `WebTransportReceiveStream`, `WebTransportErrorOptions` and
  `WebTransportErrorSource` (`docs/RFC_CLIENT_FACADE.md`,
  `docs/PARITY_MATRIX.md`), and `WebTransportWrapOptions`, the options of
  `new WebTransport(session, options)`: `strictW3CErrors` and
  `datagramsReadableType` only ("Unknown option keys").
- **Root, backend-agnostic client contract:** `nativeToWebTransportLike()`,
  `WebTransportLike`, `WtBidiStream` and `WtCloseInfo`
  (`packages/webtransport/src/shared/types.ts`; `/wasm` exports the same types).
- **Root, server TLS and mirror types:** `ServerTlsSnapshot`,
  `ServerTlsSniEntry` and `UnknownSniPolicy` ("Server TLS / SNI semantics"),
  and `DatagramMirrorResult`, `DatagramMirrorFailure`,
  `DatagramMirrorAdmission`, `MirrorReport` ("One payload to many sessions").
- **Root, experimental:** the `StreamSink*`, `SinkRecord*` and egress-pacer
  types listed in "Experimental surfaces".
- **`./sink-reader`:** `SinkReaderOptions` alongside `SinkReader`
  (`docs/RFC_STREAM_SINK.md`).
- **`./portable`:** `PortableCreateServerOptions`, `PortableServer`,
  `PortableLimits`, `PortableTlsOptions`, `PortableStreamOpenOptions`,
  `PortableServerSession`, `PortableLogEvent`, `BackendKind` and
  `PortableWasmModule` (an opaque `object`: the initialized wasm module
  `loadWasmModule()` / `loadWasmWebModule()` return, passed through as
  `wasmModule`) (`packages/webtransport/src/portable.ts`).
- **`./wasm`:** the whole entrypoint (`packages/webtransport/src/wasm.ts`, the
  README's wasm section, `docs/WASM_PROTOCOL_SCOPE.md`), except the engine
  internals listed in "Experimental surfaces". Its stable names beyond those
  described above: the defaults `DEFAULT_WASM_LIMITS` and
  `DEFAULT_WASM_RATE_LIMITS`; the option and argument types
  `WasmEndpointOptions`, `WasmLimitsOptions`, `WasmRateLimitOptions`,
  `WasmNormalizedEndpointOptions`, `WasmNormalizedLimits`,
  `WasmNormalizedRateLimits`, `WasmConnectOptions`, `WasmClientArgs`,
  `NativeClientArgs` (the native side of `createUnifiedClient`),
  `WasmCreateServerOptions`, `WasmCreateServerTls`, `WasmSniEntry`,
  `WasmWebTransportOptions`, `W3CClientOptionSurface`,
  `W3CDatagramsReadableType`; the ticket hosts `TicketStoreHost`,
  `MemoryTicketStoreHost`, `FileTicketStoreHost` and
  `IndexedDBTicketStoreHost`; `wasmClientPoolMetricsSnapshot()`;
  `toWasmServerSession()`; `WasmWebTransportSendGroup`; the Direct Sockets
  transport `DirectSocketsUdpTransport`; and the cert helpers `generateCert()`,
  `GeneratedCert` and `serverCertificateHashes()`.

### Semver rules

- **Stable surface**: Types and functions in this spec are the public API.
- **C library**: `webtransport.h` keeps its promises within a major version of its own ABI number, `WT_ABI_VERSION`; `webtransport_experimental.h` promises nothing. See `docs/C_API.md`, "Compatibility".
- **Semver**: Major (X.0.0) for breaking changes; minor (x.Y.0) for additive changes; patch (x.y.Z) for fixes.
- **Error codes**: E_* codes are stable: none is removed or changes meaning
  outside a major release. The `ErrorCode` union is **open**: a minor release
  may add a code, so code that switches over it must have a `default` branch
  (TypeScript exhaustiveness over `ErrorCode` is not a promise this package
  makes). The stable set is `E_TLS`, `E_HANDSHAKE_TIMEOUT`, `E_SESSION_CLOSED`,
  `E_SESSION_IDLE_TIMEOUT`, `E_SERVER_CLOSING` (close reason only), `E_STREAM_RESET`,
  `E_STOP_SENDING`, `E_QUEUE_FULL`, `E_BACKPRESSURE_TIMEOUT`, `E_LIMIT_EXCEEDED`,
  `E_RATE_LIMITED`, `E_INVALID_ARGUMENT`, `E_UNSUPPORTED_ARGUMENT` and `E_INTERNAL`.
  The `ErrorCode` union also carries the native stream sink's codes
  (`ExperimentalSinkErrorCode`: `E_SINK_ACTIVE`, `E_SINK_ALREADY_OPEN`,
  `E_SINK_BAD_BUFFER`, `E_SINK_BAD_OPTIONS`, `E_SINK_CLOSED`,
  `E_SINK_FRAME_FAULT`, `E_SINK_INTERNAL`, `E_SINK_LIMIT`, `E_SINK_OVERSIZED`,
  `E_SINK_READ_ACTIVE`, `E_SINK_STALLED`). Those are **experimental** with the
  sink and may change in a 1.x minor. Native sink admission failures use a plain `Error` whose message starts with the complete sink code. The capacity refusal is `E_SINK_LIMIT`, optionally followed by a colon or whitespace and diagnostic text.
  Called directly on the addon's stream handle, `openReadSink` refuses a
  view whose buffer is not a `SharedArrayBuffer` with `E_SINK_BAD_BUFFER` (a
  plain or resizable `ArrayBuffer` can be detached while the sink writes into
  it), and a read issued while another direct read on the same handle is in
  flight resolves `E_SINK_READ_ACTIVE` instead of `E_STREAM_RESET`. The
  package always passes a fresh `SharedArrayBuffer` and serializes reads, so
  neither refusal is reachable through it.
- **Error messages are not stable**: match on `.code` (and `.name` under
  `strictW3CErrors`), never on `.message`. The two engines word the same
  refusal differently (a bare code, a code repeated as a prefix, a wrapper code
  such as `E_SESSION_CLOSED: connection closed by peer: E_LIMIT_EXCEEDED` whose
  `.code` is the causal `E_LIMIT_EXCEEDED`), and an `E_*` token inside a
  message, such as the wasm engine's `E_PROTOCOL: …` detail on a session closed
  for a protocol violation, is text, not a code: `E_PROTOCOL` is in no
  `ErrorCode` set and the error's `.code` is `E_SESSION_CLOSED`. Wording may
  change in any release.
- **Metrics fields**: `MetricsSnapshot` and `SessionMetricsSnapshot` field names are stable; new fields may be added in minor releases. The exception is the **diagnostic** addon-bookkeeping fields of `MetricsSnapshot` (`nativeSessionRegistryEntries`, `nativeTrackedTasks`, `nativeRateLimitEntries`, `nativeBidiHandlesLive`, `nativeUniSendHandlesLive`, `nativeUniRecvHandlesLive`, `nativeAsyncOpsPending`): their names and presence may change in a minor release (`docs/METRICS.md`, "Diagnostic fields"). The experimental metrics are listed in "Experimental surfaces".
- **`__TESTING__` is explicitly unstable**: the root module's `__TESTING__`
  export is a bag of internal test seams (addon loading, session/stream
  construction hooks). It is not part of this spec, is excluded from the frozen
  export list, and may be reshaped or removed in any release without a major
  bump. Do not depend on it outside this repository's own tests.
- **Server internals are excluded, not hidden by convention**:
  `__TESTING__.serverInternals(server)` is the one mechanism for server
  surfaces kept off the 1.0 contract (the native datagram reflector, the
  measurement-campaign getters and diagnostics, and campaign-only counters).
  The public `WebTransportServer` does not carry them and the public
  `metricsSnapshot()` strips those counters at runtime. Like the rest of
  `__TESTING__`, it is unstable.

### WebTransportLike adapter lifecycle

The native and WASM adapters forward the underlying ready promise, including
connection failures. They translate closeCode to code on completion and
code to closeCode on local close. Validate local codes before invoking the
transport. A rejected underlying closed promise produces a terminal snapshot
with code zero and an empty reason. Connection failure remains visible on ready.

Forward created streams by identity and preserve datagram contents. Acquire
incoming reader locks on demand and release them at EOF, reader failure or
early iterator return. Native statistics default missing sent and received
byte and packet counters to zero.

### Endpoint normalization and ticket storage

The WASM HTTP/3 control stream buffers a partial frame. A second complete
SETTINGS frame closes that connection with `H3_FRAME_UNEXPECTED` (0x105).
A complete first SETTINGS frame ending inside an identifier or value closes
it with `H3_FRAME_ERROR` (0x106) before any fields take effect. Repeated
identifiers within a single frame retain the last value. See
[RFC 9114 sections 7.1 and 7.2.4](https://www.rfc-editor.org/rfc/rfc9114.html#section-7.1).

At the WASM endpoint boundary preserve explicit false and zero values. Omit
unspecified optional settings unless a preset supplies them. A positive QPACK
capacity defaults blocked streams to 16. An explicit capacity of zero disables
the dynamic table even when the preset is enabled. A supplied blocked-stream
limit takes precedence. See [the parity matrix](PARITY_MATRIX.md) for native
behavior. At the native server boundary pass the supplied pacer fields through
to the addon, leaving omitted fields for the addon to default.

The file ticket host returns null on a missing key. It refuses non-regular
ticket files. On POSIX, refuse symbolic links at the ticket directory and
ticket file, including during a single-use claim. Leave the target untouched
and remove any claimed link after a failed read.
