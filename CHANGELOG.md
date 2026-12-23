# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## Unreleased (1.0.0)

This section is the 1.0.0 release, which has not been tagged: the committed
package version is the base `1.0.0` (published versions are stamped from the
tag) and the newest tag is `v1.0.0-rc.5`. Surfaces under **Experimental** ship in 1.0 but may change in a 1.x minor
(`docs/SPEC.md`, "Experimental surfaces"). **Removed and internalized** lists
what was on the release-candidate branch and is deliberately not public in
1.0.

The last published release is 0.3.0. If you are upgrading from it, read
**Changed (breaking from 0.3.0)** below and work through
[`docs/MIGRATION_0.3_TO_1.0.md`](docs/MIGRATION_0.3_TO_1.0.md). The
`/wasm`, `/portable` and `/sink-reader` entry points are new in 1.0, so only
the root entry point can break for 0.3.x code.

### Changed (breaking from 0.3.0)

Checked against the `v0.3.0` tag: its emitted declarations were diffed against
this release's, and its source against today's behavior. Each entry says what
changed, why, and how to migrate.

- **Bun 1.3.14 or newer.** `engines.bun` was `>=1.3.9`; it is `>=1.3.14`,
  because Bun up to 1.3.13 leaks every `WritableStream` the stream facades
  create. Upgrade Bun. Node `>=18`, `os` and `cpu` are unchanged.
- **`connect()` certificate pins take raw digest bytes.**
  `ClientOptions.serverCertificateHashes` entries were
  `{ algorithm: "sha-256", valueBase64: string }`; they are now
  `{ algorithm: "sha-256", value: BufferSource }`, the shape
  `new WebTransport()` and the W3C spec already used, so one pin list works for
  both. The old shape throws `E_INVALID_ARGUMENT: unknown option
  "serverCertificateHashes[0].valueBase64"` (`new WebTransport()`, which
  ignores unknown keys, throws `E_INVALID_ARGUMENT: serverCertificateHashes
  entry value must be BufferSource` for it). Migrate with
  `value: Buffer.from(valueBase64, "base64")`.
- **`ErrorCode` has more members.** `E_INVALID_ARGUMENT`,
  `E_UNSUPPORTED_ARGUMENT` and `E_SERVER_CLOSING` were added, and the union
  also includes the experimental `ExperimentalSinkErrorCode` set
  (`E_SINK_*`). A `switch` over `ErrorCode` that TypeScript checked as
  exhaustive no longer is; give it a `default` branch. More codes may be added
  in minor releases (`docs/SPEC.md`, "Semver rules").
- **Exported interfaces have new required members.** `ServerSession` and
  `ClientSession` gained `has0Rtt`, `accepted0Rtt`, `handshakeConfirmed`,
  `draining`, `drain()` and `sendDatagramBatch()` (and `ServerSession` gained
  `goAway()`); `sendDatagram` now takes any `BufferSource`.
  `WebTransportServer` gained `congestionControl`, `sendDatagramMirror()`,
  `sendDatagramMirrorPaced()` and `readMirrorReports()`. Calling code is
  unaffected; hand-written mocks or wrappers that implement these interfaces
  must add the members (or be typed `Partial<…>`).
- **Internal members left the declarations.** `__TESTING__`, the
  underscore-prefixed `WebTransport` methods (`_getSession()`, `_getState()`,
  `_resolveSendPolicy()` and the rest) and `WebTransportSendGroup`'s
  `_getTransport()` / `_getId()` are no longer declared: they were never
  supported API. `LogEvent.data` is gone too; no log event ever carried it, so
  a read of it always got `undefined`. Delete those uses.
- **`new WebTransport()` has two overloads.** `constructor(urlOrSession:
  string | ClientSession, options)` is now `(url: string, options?:
  WebTransportClientOptions)` and `(session: ClientSession, options?:
  WebTransportWrapOptions)`, so an argument typed `string | ClientSession` no
  longer type-checks; narrow it first. Wrapping a session with a connect-time
  option (`congestionControl`, `allowPooling`, `requireUnreliable`,
  `serverCertificateHashes`, `tls`, `limits`) throws `E_INVALID_ARGUMENT`:
  0.3.0 accepted and ignored them and echoed `congestionControl`. Pass them to
  `connect()`.
- **`DEFAULT_LIMITS` and `DEFAULT_RATE_LIMITS` are frozen** and typed
  `Readonly<…>`. In 0.3.0 a write such as `DEFAULT_LIMITS.maxSessions = 10`
  changed the defaults of every later `createServer`/`connect`. Writes now
  throw in strict mode; build your own object with
  `{ ...DEFAULT_LIMITS, maxSessions: 10 }`. The default values are unchanged.
- **`server.updateTls()` is a patch.** In 0.3.0 it replaced the whole TLS
  configuration: an omitted `sni` cleared the SNI map and an omitted
  `unknownSniPolicy` reset it to `"reject"`. It now takes a
  `ServerTlsUpdate` whose every field is optional and keeps what is omitted
  (`sni`, `sniUpsert`, `sniRemove`, `unknownSniPolicy`, `certPem` with
  `keyPem`). To clear the map pass `sni: []`; to reset the policy pass
  `unknownSniPolicy: "reject"`.
- **Options are validated instead of ignored, coerced or defaulted.** Every
  options object throws `E_INVALID_ARGUMENT` for an unknown key, naming it
  (0.3.0 ignored a misspelled key such as `limits.maxSesions`, so the default
  stayed in force); for a boolean option that is not `true`/`false` (0.3.0 read
  `allowPooling: 1` as false); and for a `limits` or `rateLimits` value that is
  `null`, non-finite, negative, fractional, below its floor or above its
  ceiling (0.3.0 silently kept the default for a negative, fractional, `NaN` or
  `null` value and applied `0` and short timeouts as given). The floors are
  `maxSessions`, `maxHandshakesInFlight` and `maxDatagramSize` >= 1,
  `backpressureTimeoutMs` and `handshakeTimeoutMs` >= 100 and `idleTimeoutMs`
  >= 1000; the ceilings are 65,536 for the per-session stream caps and
  2,147,483,647 ms for timeouts (`docs/SPEC.md`, "Accepted limit ranges").
  `connect()` refuses an unknown `congestionControl` with `E_INVALID_ARGUMENT`
  where 0.3.0 failed in the addon with `E_INTERNAL`. `new WebTransport()`
  still ignores unknown keys, as W3C dictionaries do. Fix the values the error
  names.
- **`null` is never an omitted option.** Any option key set to `null`, on
  `createServer`, `connect()`, the ticket-vault functions and the TLS update
  methods (their own arguments and list entries included, such as
  `updateTls(null)`, `removeSniCert(null)` or `sniRemove: [null]`), is
  `E_INVALID_ARGUMENT: <path> must not be null`. 0.3.0 read
  `createServer({ host: null })` as `0.0.0.0` and a `null` `tls.serverName` or
  `tls.caPem` on `connect()` as omitted, and reported other `null`s as a wrong
  type. Leave the key out (or set it to `undefined`) for the default.
- **`connect()` checks `tls.serverName` and `tls.caPem`.** A `serverName`
  that is not a non-empty string, or that the TLS stack does not take as a
  DNS name (a label over 63 octets, a name over 253, an IP literal such as
  `127.0.0.1`, `[::1]` or `0x7f.1`, a name with a port such as
  `localhost:443`), and a `caPem` that is not a
  non-empty string or `Uint8Array`, or that is passed with
  `insecureSkipVerify: true`, are `E_INVALID_ARGUMENT` before dialing, on
  `connect()` and `new WebTransport(url)`. 0.3.0 dropped a non-string
  `serverName` and connected to the URL host, read `caPem: ""` as no CA,
  ignored a `caPem` beside `insecureSkipVerify`, threw a raw `TypeError` for a
  non-string `caPem`, reported an over-long name as `E_INTERNAL`, dialed an
  IP-literal `serverName` instead of the URL host (`[::1]` was `E_INTERNAL`),
  and dropped a port from it. `serverName` is the SNI only; the client always
  dials the URL host. Pass a DNS host name, and drop `caPem` where
  verification is skipped.
- **`new WebTransport()` checks `strictW3CErrors`.** A value that is not a
  boolean is `E_INVALID_ARGUMENT`; 0.3.0 read `1` or `"yes"` as `false`. Pass
  `true` or `false`.
- **`new WebTransport()` checks the shape of its options and `tls`.** An
  options argument that is not a plain object (`5`, `"x"`, an array, a
  function), on `new WebTransport(url, options)` and `new
  WebTransport(session, options)`, and a `tls` that is not a plain object
  (`null` included, as for `limits`) on the URL constructor, are
  `E_INVALID_ARGUMENT: options must be an object` / `tls must be an object`,
  where WebIDL throws a `TypeError`. 0.3.0 read them as omitted, so a
  misplaced `tls` silently dialed with default verification. `undefined` and
  `null` options still mean none. Pass an object literal.
- **Server `host` must be an IP address.** 0.3.0 bound `0.0.0.0` (every IPv4
  interface) for any `host` it could not parse, `"localhost"` included, while
  `address.host` echoed the string. A hostname or malformed literal now throws
  `E_INVALID_ARGUMENT`. Pass `"127.0.0.1"`, `"::1"` or `"0.0.0.0"`.
- **TLS refusals have specific codes.** Server `tls.caPem` is
  `E_UNSUPPORTED_ARGUMENT` (was `E_TLS`); server `tls.serverName`, which 0.3.0
  accepted and never read, is `E_UNSUPPORTED_ARGUMENT`; a `certPem` without a
  `keyPem` (or the reverse) is `E_INVALID_ARGUMENT` (0.3.0 silently served a
  generated development certificate); an invalid or duplicate SNI
  `serverName`, or one no handshake could match (an over-long or empty label,
  an all-digit last label), is `E_INVALID_ARGUMENT` (was `E_INTERNAL` or
  accepted); bad certificate material in `updateCert`/`updateTls`/the SNI
  methods is `E_TLS` (was `E_INTERNAL`); a TLS method argument of the wrong
  type (`updateTls(undefined)`, `removeSniCert(5)`, a non-array
  `replaceSniCerts` argument, a non-string PEM) is `E_INVALID_ARGUMENT` (was
  `E_INTERNAL`); an unparsable client URL or SNI
  override is `E_INVALID_ARGUMENT` (was `E_TLS`). On the client, pins together
  with `tls.caPem` or with `tls.insecureSkipVerify` are `E_INVALID_ARGUMENT`
  (0.3.0 accepted both, and with `insecureSkipVerify` it dropped the pin), and
  `allowPooling` with pins is `E_UNSUPPORTED_ARGUMENT` (was `E_INTERNAL`).
  A ClientHello name that does not normalize now follows `unknownSniPolicy`
  instead of aborting the handshake. Match on the new codes.
- **Server shutdown close code.** Sessions ended by `server.close()` close with
  code `3993` and reason `E_SERVER_CLOSING`, on the wire and in the local
  `closed`. 0.3.0 sent code `0` with `"server closing"` and reported
  `"server closed"` locally. Match on the new pair.
- **A throwing or rejecting `onSession` ends its session.** The server now
  closes that session with code `0` and reason `E_INTERNAL` and keeps serving
  the others; 0.3.0 left it open. The exception message stays on the server:
  the `log` event reads `E_INTERNAL: onSession callback
  threw|rejected: <message>` as in 0.3.0, and a server without a `log` prints
  it with `console.error` (0.3.0 dropped it). Catch inside `onSession`
  anything that should not end the session. See `docs/SPEC.md`, "onSession failure".
- **`close()` validates its argument.** `code` must be an integer in
  `0..2^32-1` and `reason` at most 1024 UTF-8 bytes, or `close()` throws
  `E_INVALID_ARGUMENT` and the session stays open; 0.3.0 wrapped the code
  modulo `2^32` and sent any reason. Likewise an explicit stream error code
  (`WT_RESET`, `WT_STOP_SENDING`, a numeric `abort()`/`cancel()` reason) that
  is not such an integer throws `E_INVALID_ARGUMENT` instead of being wrapped,
  and a fractional `abort()`/`cancel()` reason no longer means 0. Pass
  `code >>> 0` to keep the old wrapping. A session's `close(info)` also
  refuses any key other than `code` and `reason`, so `close({ closeCode: 7 })`
  (the `WebTransport` facade's spelling), which 0.3.0 read as code 0, throws;
  pass `{ code: 7 }`.
- **Incoming datagrams are plain `Uint8Array`s, read in batches.** 0.3.0
  yielded Node `Buffer`s from `incomingDatagrams()`, one Node-API call per
  datagram. They are now `Uint8Array`s over an engine-owned `ArrayBuffer`
  (the declared type was always `Uint8Array`), read up to 64 per crossing.
  Wrap with `Buffer.from(d.buffer, d.byteOffset, d.byteLength)` where you
  used `Buffer` methods; `WEBTRANSPORT_PAYLOAD_DELIVERY=buffer-copy` restores
  `Buffer`s and `WEBTRANSPORT_DATAGRAM_BATCH=0` the single reads.
- **Native server resource profile.** The server runs 2 Tokio worker threads
  (0.3.0: 1), one extra datagram pump task per connection and a 256 KiB
  inbound datagram buffer per connection, and reads server streams through a
  cross-stream read group (chunk sizes and timing can differ; bytes and order
  per stream do not; `WEBTRANSPORT_STREAM_READ_GROUP=0` restores direct
  reads). See `docs/OPERATIONS.md`, "Transport defaults that changed for 1.0".
- **The client applies `idleTimeoutMs`, keep-alive and the stream caps.** The
  0.3.0 client read none of them. It now closes a session idle for
  `limits.idleTimeoutMs` (default 60000), so `closed` settles on a dead path, pings
  every `keepAliveIntervalMs` (default a third of the idle timeout), and
  enforces `maxStreamsPerSessionBidi`/`Uni` (default 200): a local open over
  the cap rejects with `E_LIMIT_EXCEEDED` (`waitUntilAvailable: true` waits)
  and a peer stream over it is refused. Raise the caps if you opened more.
- **Admission refusals reject `connect()` with `E_LIMIT_EXCEEDED`.** A dial
  refused at the server's `maxHandshakesInFlight` rejected with a codeless
  `E_INTERNAL` in 0.3.0. Treat `E_LIMIT_EXCEEDED` as retryable.
- **A connect the server closes during the handshake rejects with
  `E_SESSION_CLOSED`.** QUIC carries no close code or reason that early, so
  0.3.0 passed the bare connection error through and `connect()` rejected
  with a codeless `E_INTERNAL`; it is now `E_SESSION_CLOSED` ("the server
  closed the connection during the handshake"), as on wasm. A native server
  closes connections that way when `server.close()` races their handshake.
  Treat it as a refused connect and retry elsewhere or later.
- **Stream errors are `WebTransportError`s with a stable code.** Client and
  server Node streams failed with plain `Error`s whose message began with the
  code; they now carry `.code`. A write on a failed stream rejects with the
  error that ended it (`E_SESSION_CLOSED`, `E_STREAM_RESET` with the peer's
  `streamErrorCode`) instead of `E_INTERNAL` ("Cannot call write after a
  stream was destroyed"). Messages are unchanged, so code reading
  `err.message` keeps working; prefer `err.code`.
- **Stream lifecycle.** A failed write (`E_STOP_SENDING`, or the new
  `E_BACKPRESSURE_TIMEOUT` once a write goes `backpressureTimeoutMs` without
  progress, a step of 16 KiB or the write's rest on native; 0.3.0 had no
  write deadline and refused a write over the byte budget at once with
  `E_QUEUE_FULL`) destroys the Node
  stream and resets its send half, where 0.3.0 left it open with later write
  callbacks never running. `reset()` takes effect at once instead of queueing
  behind pending data. When a session ends, bytes a server stream received but
  the application had not read are discarded and the read fails with
  `E_SESSION_CLOSED`, as W3C session cleanup does. On the `WebTransport` facade
  and server streams in W3C form the two halves of a bidirectional stream are
  independent: a peer reset fails only the readable, a peer stop-sending only
  the writable, and `abort()` sends RESET_STREAM alone. A Node `Duplex` still
  ends both halves on `WT_RESET`. Check each half's own result. An outgoing
  unidirectional Node stream destroyed without an error while writes are
  still buffered or in flight (`end(data)` then `destroy()` at once) resets
  its sending half with code 0, so its peer reads `E_STREAM_RESET`; 0.3.0
  finished it, and the peer usually read none of the data and a clean end of
  stream, indistinguishable from a complete empty one. A stream destroyed
  after its writes went out is still finished. Wait for `end()`'s callback
  (or `finish`) before destroying it.
- **Idle timeout ends incoming-stream iteration with a code.** The Node
  `incomingBidirectionalStreams()` / `incomingUnidirectionalStreams()`
  iterators end cleanly on an idle timeout (0.3.0 threw a nested
  `E_INTERNAL`; read the cause from `closed`), and the `WebTransport` facade's
  incoming-stream readables error with `E_SESSION_IDLE_TIMEOUT` (was
  `E_INTERNAL`).
- **Writables and `sendDatagram` take a `BufferSource` by its bytes.** 0.3.0
  passed chunks through `Buffer.from`, which converted a `Float32Array` or
  other typed array element by element and accepted a string as UTF-8. The
  underlying bytes are now sent, and a chunk that is not a `BufferSource`
  rejects with `TypeError`. Encode strings yourself
  (`new TextEncoder().encode(s)`).
- **The `WebTransport` facade follows the W3C spec more closely.** A higher
  `sendOrder` is sent first (0.3.0: lower first). The constructor throws
  synchronously for a URL with a fragment, a non-`https` scheme or one that
  does not parse (0.3.0 rejected `ready` with `E_TLS`). `closed` rejects with
  the connect error when the connection fails (0.3.0 resolved it with code 0;
  its documentation said it never rejects). `close()` while connecting
  rejects `ready` and `closed` with `E_SESSION_CLOSED` (0.3.0 resolved `ready`
  and left the connection open). Add a `catch` to `closed`.
- **Native rate limits.** IPv6 peers share one budget per /64 (0.3.0: per
  address), each per-IP table holds at most 65,536 entries with further peers
  sharing one overflow bucket, and `handshakesBurst: 0` admits nothing (0.3.0
  fell back to a cap of 40). Raise the rates if many clients share a /64.
- **Client pooling keys on every endpoint-shaping option.** With
  `allowPooling`, connects that differ in idle timeout, keep-alive, QUIC
  windows, stream caps or QPACK capacity no longer share an endpoint (0.3.0
  keyed only on address, TLS and congestion settings), so the later caller's
  settings are no longer silently replaced.
- **`WebTransportSendGroup` has no public constructor.** W3C gives it none;
  `new WebTransportSendGroup(transport, id)` (and `new
  WasmWebTransportSendGroup()` on `/wasm`) now throws `TypeError: Illegal
  constructor` and is declared `private`. Get a group from
  `transport.createSendGroup()`.
- **`ServerOptions.tls` is a `ServerTlsOptions`.** The new type has no `caPem`
  or `serverName`, which the server refuses at runtime with
  `E_UNSUPPORTED_ARGUMENT`, so an object literal that sets them no longer
  compiles. `TlsOptions` stays exported (it is `ServerTlsOptions` plus those
  two fields, marked `@deprecated`), so code that names it still compiles.
  Drop the two fields, or type the object as `ServerTlsOptions`.

#### Changes between the 1.0.0 release candidates

This subsection is for users of the `1.0.0-rc` canary and nightly builds;
0.3.x users can skip it, because everything in it that reaches 0.3.x code is
listed above. Entries say which candidate they compare with: the first group
is relative to `v1.0.0-rc.5`, the second to the first release candidate
(rc.1, which has no tag in this repository).

- **A failing `onSession` closes with a fixed reason on both engines.** Up to
  1.0.0-rc.5 a native server closed the session with code `0` and the reason
  `onSession callback threw: <message>` (or `rejected`), sending the
  application's exception text to the peer, and a wasm server left the session
  open and printed the error on the console without reaching `log`. Both now
  close with code `0` / reason `E_INTERNAL`, put the message only in the
  server's `log` (`console.error` without one), and keep serving. Peers that
  matched the old reason must match `E_INTERNAL`.
- **`WebTransportSendGroup` has no public constructor.** W3C gives it none;
  `new WebTransportSendGroup(transport, id)` (and `new
  WasmWebTransportSendGroup()` on `/wasm`) now throws `TypeError: Illegal
  constructor` and is declared `private`. Get a group from
  `transport.createSendGroup()`.
- **`ServerOptions.tls` is a `ServerTlsOptions`.** The new type has no `caPem`
  or `serverName`, which the server refuses at runtime with
  `E_UNSUPPORTED_ARGUMENT`, so an object literal that sets them no longer
  compiles. `TlsOptions` stays exported (it is `ServerTlsOptions` plus those
  two fields, marked `@deprecated`), so code that names it still compiles.
  Drop the two fields, or type the object as `ServerTlsOptions`.
- **`DEFAULT_WASM_LIMITS` and `DEFAULT_WASM_RATE_LIMITS` are frozen and
  number-typed.** Up to 1.0.0-rc.5 they were mutable `as const` objects that
  every wasm endpoint read its missing limits from, so a write such as
  `DEFAULT_WASM_LIMITS.maxSessions = 7` changed the default of every later
  wasm server and client, and each field was declared as its literal value
  (`2000`), which made any change of a default a type change. They are now
  `Object.freeze`d, as the root `DEFAULT_LIMITS` is, and typed
  `Readonly<Required<WasmLimitsOptions>>` and
  `Readonly<WasmNormalizedRateLimits>`. Writes throw in strict mode; build your
  own object with `{ ...DEFAULT_WASM_LIMITS, maxSessions: 7 }`. Code that
  relied on a field's literal type should use `number`.
- **A W3C facade wrapping an existing session refuses connect-time options.**
  Up to 1.0.0-rc.5 `new WebTransport(session, options)` and
  `new WasmWebTransport(session, options)` accepted `congestionControl`,
  `allowPooling`, `requireUnreliable`, `serverCertificateHashes`, `tls` and
  `limits`, applied none of them, and echoed `congestionControl` from the
  getter (`"throughput"` on a session connected with the default). They now
  throw `E_INVALID_ARGUMENT: <option> cannot apply to an existing session; pass
  it when connecting` on both engines, and the getter reports the congestion
  control the session was connected with. Only `strictW3CErrors` and
  `datagramsReadableType` apply to a wrapper, and the wrap overloads are typed
  that way (`WebTransportWrapOptions`, `WasmWebTransportOptions`); unknown keys
  are still ignored. `/portable` `wasmOptions` takes only those two as well, so
  the others there are refused as unknown keys. Pass connect-time options to
  `connect()` / `connectWasm` instead. `connectWasm` (and so
  `connectWasmUnified` and `createUnifiedClient`) now checks them before it
  dials with the native URL constructor's validator, messages and browser names
  (an invalid `congestionControl` used to reach the endpoint unchecked), and
  takes the W3C `serverCertificateHashes` array as well as `certHashBase64`:
  it pins exactly those digests, is refused beside `certHashBase64`, `caPem`
  or `allowPooling` (`NotSupportedError`, as in W3C), and checks each entry
  as native does (`sha-256`, 32 bytes).
- **`toWasmServerSession(session, options)` checks its options when called.**
  Up to 1.0.0-rc.5 it (and `new WasmServerSession`) accepted any value and the
  facade underneath refused a bad one only on the first stream the session
  opened, while `sendDatagram()` worked; `null` was a raw `TypeError` there.
  It now refuses, with `E_INVALID_ARGUMENT` before returning, everything
  `new WasmWebTransport(session, options)` refuses, and, as a package function
  rather than a W3C constructor, `null` (`options must not be null`), a
  non-object and unknown keys. Pass only `strictW3CErrors` and
  `datagramsReadableType`.

- **The `/wasm` server treats SNI names exactly as the native server does.**
  Up to 1.0.0-rc.5 it compared names ASCII-case-insensitively, kept the last of
  two duplicate entries and stored names as written. Now every name is
  normalized (trim, trailing dots dropped, IDNA/punycode, lowercase), matched at
  handshake time and for `removeSniCert`/`sniRemove` in that form, a single
  `*.` wildcard label is supported, and `tlsSnapshot().sniServerNames` returns
  the normalized names sorted (it was insertion order). Two entries of one
  `sni`/`sniUpsert` batch, or of `replaceSniCerts()`/`createServer`, that
  normalize to the same name are refused with `E_INVALID_ARGUMENT` and nothing
  is applied; names native refuses (for example `bad name`, `*`, `a.*.x`) are
  refused with the same detail. An unknown-name refusal now echoes the
  normalized name on both engines. The wasm binary grows by about 185 KB for
  the IDNA tables. Both engines run `crates/conformance/sni-server-names.json`.
- **Configured SNI names that could never match a handshake are refused.** On
  both servers a name with a label over 63 octets or a total over 253, an empty
  label, a label with a leading or trailing hyphen, or an all-digit last label
  (`127.0.0.1`, `a.123`) is now `E_INVALID_ARGUMENT` from `createServer`,
  `updateTls`, `replaceSniCerts`, `upsertSniCert` and `removeSniCert`. Before, it
  was accepted and stored as an entry no client could select. To restore the old
  behavior, drop those entries. A ClientHello name that does not normalize used
  to abort the handshake even under `unknownSniPolicy: "default"`; it is now an
  unknown name on both engines and follows the policy.
- **Unknown option keys are refused.** Up to 1.0.0-rc.5 a misspelled or
  unknown key (`limits: { maxSesions: 10 }`) was silently ignored, so the
  default stayed in force. Now every options object of the root, `/wasm` and
  `/portable` entry points throws `E_INVALID_ARGUMENT: unknown option
  "<path>"` naming the key, nested objects included (`tls`, `tls.sni[]`,
  `limits`, `rateLimits`, `egressPacer`, `quicLb`, `reusePortSteering`,
  `wasmOptions`, and the TLS update methods' arguments); stream-sink options
  throw `E_SINK_BAD_OPTIONS` the same way. The session stream opens
  (`ClientSession`/`ServerSession`, and on `/wasm` and `/portable` the server
  session's) take only `waitUntilAvailable`, so a `sendOrder` or `sendGroup`
  there, which 0.3.0 ignored because only the facades order sends, is
  `E_INVALID_ARGUMENT: unknown option "sendOrder"`; the raw `WasmSession`
  opens take no options at all. The native-only
  `rateLimits.handshakesBurstPerPrefix` passed to `/wasm` is refused too (the
  other native `rateLimits` names are aliases there, see Added).
  `new WebTransport()` and
  `new WasmWebTransport()` still ignore unknown keys, as W3C dictionaries do.
  To restore the old behavior, remove or correct the keys the error names.
- **Boolean options must be booleans.** Up to 1.0.0-rc.5 a non-boolean flag
  was coerced: on `/wasm` `enable0Rtt: "no"` turned 0-RTT on, while native
  `createServer` read `enable0Rtt: 1`, `allowEarlySession: 1` or `debug: 1` as
  off. Now every boolean option of the root, `/wasm` and `/portable` entry
  points throws `E_INVALID_ARGUMENT: <path> must be a boolean` for any value
  but `true`, `false` or omitted (`docs/SPEC.md`, "Boolean options");
  `SinkReader`'s `copy` throws `E_SINK_BAD_OPTIONS`. The W3C constructors are
  unchanged. To restore the old behavior, pass `true`/`false`.
- **The `/wasm` QPACK settings are refused past their caps, not clamped.**
  `qpackMaxTableCapacity` above 65536 and `qpackBlockedStreams` above 128 were
  silently lowered to the cap; they now throw `E_INVALID_ARGUMENT:
  <name> must be an integer between 0 and <cap>, got <value>`, the message
  native already used for the capacity. To restore the old behavior, pass the
  cap itself.
- **Out-of-range stream error codes are refused, not wrapped.** A reset or
  stop-sending code given explicitly (to `WT_RESET`/`WT_STOP_SENDING`, a wasm
  stream's `reset()`/`stop()`, or as a numeric `abort()`/`cancel()` reason or
  its `streamErrorCode`/`code`) that is not an integer in `0..2^32-1` was
  converted to a u32 on the way to either engine and sent modulo `2^32`; it now
  throws `E_INVALID_ARGUMENT` on both backends, as a session `close()` code
  does. A fractional `abort()`/`cancel()` reason used to mean 0 and now throws
  too. The direct calls change
  nothing when they throw; `abort()`/`cancel()` still tear the half down with
  code 0 and reject. Reasons with no numeric code still mean 0. To restore the
  old behavior, pass `code >>> 0`.
- **Server `tls.serverName` is refused.** The root `createServer` accepted it
  and documented it as "used in logs/metrics", but no server ever read it. It
  now throws `E_UNSUPPORTED_ARGUMENT`, as server `tls.caPem` does, and so does
  `serverName` in the argument of `updateTls()`. The client's
  `tls.serverName` (its SNI override) and `tls.sni[].serverName` are
  unchanged; `/portable` and the `/wasm` server never declared it and refuse it
  as an unknown key. To restore the old behavior, drop the field.
- **`LogEvent.data` is removed.** The type declared an optional `data` record
  that no log event ever carried. Code that read `event.data` always got
  `undefined`; delete the read.
- **WASM `close()` validates its argument as native does.** Up to
  1.0.0-rc.5 `WasmSession.close`, `WasmServerSession.close`, the `/portable`
  wasm session and `WasmWebTransport.close` accepted any value (`"7"`, `-1`,
  `1.5`, `NaN`, `2^32 + 5`, a 3000-character reason) and closed the session,
  reporting the raw value on the local `closed` while the peer saw a coerced
  one. They now throw `E_INVALID_ARGUMENT` with native's message before any
  state changes and leave the session open; both engines share one validator.
  To restore the old behavior, pass an integer code in `0..2^32-1` and a
  reason of at most 1024 UTF-8 bytes.
- **`/portable` on native binds `127.0.0.1` when `host` is omitted.** Up to
  1.0.0-rc.5 the native backend of `/portable` `createServer` fell through to
  the root default `0.0.0.0` and listened on every interface, while the wasm
  backend bound `127.0.0.1`. Both now bind loopback; the root native
  `createServer` still defaults to `0.0.0.0`. To restore the old behavior,
  pass `host: "0.0.0.0"`.
- **A wasm server `sendDatagram` waits for the byte budget, then times out.**
  Up to 1.0.0-rc.5 a wasm send ignored the queued-byte budgets: it never
  waited and `backpressureWaitCount` / `backpressureTimeoutCount` stayed 0.
  Like native, a server send (`WasmSession`, `WasmServerSession`, the
  `/portable` wasm session) whose payload the session's or server's budget
  (`maxQueuedBytesPerSession`, `maxQueuedBytesGlobal`) cannot fit now waits up
  to `backpressureTimeoutMs` and rejects with `E_BACKPRESSURE_TIMEOUT`, or with
  `E_SESSION_CLOSED` when the session closes first, and the two counters count
  those waits and timeouts. A wasm client send (`connectWasm`, the W3C
  `datagrams.writable`) that does not fit now fails at once with
  `E_QUEUE_FULL`, as native's does. Code that relied on a wasm send never
  waiting should await it, bound it, or read the datagrams that hold the
  budget.
- **A wasm `maxQueuedBytesPerSession` is charged per WebTransport session.**
  Up to 1.0.0-rc.5 the wasm engine charged it per QUIC connection, so with
  `wtMaxSessions` above 1 the sessions sharing a connection shared one
  budget: one session that did not read its datagrams or streams held back
  its siblings' streams and datagrams and made their server `sendDatagram`
  wait. Each session now has its own budget, as on native (whose sessions
  never share a connection): unread datagrams and stream data are charged to
  the session they belong to, a datagram that does not fit its session's
  budget is dropped and counted, a stream that does not fit waits, a send
  waits only on its own session's budget, and closing a session releases only
  its bytes. `maxQueuedBytesGlobal` is unchanged and still bounds the sum, and
  `metricsSnapshot().queuedBytes` is the session's own charge. A
  single-session connection (`wtMaxSessions: 1`, or one session open) behaves
  as before.
- **Wasm `maxStreamsPerSessionBidi` and `maxStreamsPerSessionUni` count per
  WebTransport session.** Up to 1.0.0-rc.5 the wasm engine counted them per
  QUIC connection, so with `wtMaxSessions` above 1 a session holding its
  streams made its siblings' streams be refused with code 0 and their opens
  fail with `E_LIMIT_EXCEEDED`, even within the credit the engine had granted
  them. Each session now has its own caps, as on native, counting the peer's
  streams and its own against one cap per type; `maxStreamsGlobal` is
  unchanged. A single-session connection behaves as before.
- **Wasm QUIC flow-control windows follow the byte budgets, as on native.**
  Up to 1.0.0-rc.5 the wasm engine kept quinn's default windows: a peer
  could leave 1.25 MB unread on every stream with no limit per connection,
  and a writer could buffer up to 10 MB of unacknowledged sends per
  connection, none of it bounded by `maxQueuedBytesPerStream`,
  `maxQueuedBytesPerSession` or `maxQueuedBytesGlobal`. The stream window is
  now `maxQueuedBytesPerStream` (at least `maxDatagramSize` and 16 KiB) and the
  connection's receive and send windows are `maxQueuedBytesPerSession` (at
  least one stream window) per session it may carry, as native derives them.
  A writer whose peer does not read now waits after about 256 KiB at the
  defaults instead of about 1.2 MB; a single stream over a long path may be
  slower, as on native.
- **Wasm sessions report the peer's connection close reason.** Up to
  1.0.0-rc.5 a wasm session whose QUIC connection the peer closed with an
  application close (a native `server.close()`, a wasm `manager.close()`)
  reported the close code with an empty reason, so a wasm client read a
  native server shutdown as `{ closeCode: 3993, reason: "" }` instead of
  `E_SERVER_CLOSING`, and a wasm shutdown as `""` instead of
  `"endpoint closed"`. Wasm clients and servers now read the reason as native
  ones do.
- **A wasm session can hold as many streams as its caps allow.** Up to
  1.0.0-rc.5 the wasm engine left quinn's default QUIC limit of 100
  concurrent peer streams of each type per connection in place, so a session
  stopped at 99 bidirectional streams with the default
  `maxStreamsPerSessionBidi` of 200: a wasm client's next open failed with
  `E_LIMIT_EXCEEDED: stream capacity unavailable` and a native client's
  waited. The QUIC limit is now native's, the cap plus 16 per session, for
  each of the `wtMaxSessions` sessions a connection may carry (at most 65,552
  per type).
- **An oversize wasm `sendDatagram` rejects with `E_QUEUE_FULL`.** Up to
  1.0.0-rc.5 `WasmSession.sendDatagram` (and so `WasmServerSession` and the
  `/portable` wasm session) rejected a payload longer than `maxDatagramSize`
  with `E_LIMIT_EXCEEDED: maxDatagramSize exceeded`; it now rejects with
  `E_QUEUE_FULL`, the code and message native uses. The `limit_exceeded` log
  event is still emitted, and the W3C `datagrams.writable` still discards an
  oversize write and resolves. Code that matched `E_LIMIT_EXCEEDED` there
  should match `E_QUEUE_FULL`.
- **Wasm `limits` follow native's per-field ranges.** Up to 1.0.0-rc.5 the
  `/wasm` and `/portable` wasm paths required every `limits` field to be a
  positive integer and had no timeout floors. Both engines now read one range
  table: `backpressureTimeoutMs` and `handshakeTimeoutMs` below 100 and
  `idleTimeoutMs` below 1000 are refused on wasm too, while `0` is now
  accepted for `maxStreamsPerSessionBidi`, `maxStreamsPerSessionUni`,
  `maxStreamsGlobal` and the three `maxQueuedBytes*` budgets (it refuses
  everything the cap governs, as on native). The wasm messages are native's
  (`limits.<field> must be an integer >= <floor>, got <value>`, `must be a
  finite number`, `must be <= <ceiling>`). The wasm cross-field checks and the
  u32 ceiling are unchanged. To restore the old behavior, raise a shorter
  timeout to its floor.
- **Wasm `closed` reports `reason: ""` when there is no reason.** Up to
  1.0.0-rc.5 a wasm session (and `WasmWebTransport`, `WasmServerSession` and
  the `/portable` wasm session) resolved `closed` with `reason: undefined`
  when no reason was given locally or by the peer, and with an undefined
  `code` if none was known; native reports `""` and `0`. Wasm now does the
  same. Code that tested `reason === undefined` should test `reason === ""`.
- **Wasm reports an idle timeout as code `3990`, reason `E_SESSION_IDLE_TIMEOUT`.**
  Up to 1.0.0-rc.5 a wasm session idling out resolved `closed` with code `0`
  and reason `E_SESSION_IDLE_TIMEOUT: connection idle timeout`; native reports
  `3990` and the bare constant, which `docs/SPEC.md` tells callers to compare
  against. Wasm now reports the same pair, and its open streams no longer see
  the close code as a reset code. Code that matched the old reason with
  `startsWith("E_SESSION_IDLE_TIMEOUT")` keeps working.
- **A wasm server session's incoming-stream readables end cleanly on idle
  timeout.** Up to 1.0.0-rc.5 `WasmServerSession` (and so a `/portable` wasm
  server session) errored a pending `incomingBidirectionalStreams` /
  `incomingUnidirectionalStreams` read with `E_SESSION_IDLE_TIMEOUT`, the
  client-facade behavior; native `ServerSession` ends them with `done: true`.
  Wasm now does the same and the cause stays on `closed`. The client facades
  (`WebTransport`, `WasmWebTransport`) still error them, per the W3C cleanup
  algorithm.
- **A wasm server refuses a session over `maxSessions` with close code 3992,
  and a wasm client reports admission refusals as `E_LIMIT_EXCEEDED`.** Up to
  1.0.0-rc.5 the wasm server refused such a connection at the QUIC level, and
  a wasm client rejected `connect()`/`ready` with `E_SESSION_CLOSED` (code 0)
  for it, for a native server's 3992 close and for a `CONNECTION_REFUSED`.
  The wasm server now completes the handshake and closes with 3992 /
  `E_LIMIT_EXCEEDED` at the CONNECT, as native does, and the wasm client
  rejects with `E_LIMIT_EXCEEDED`. An over-cap peer now costs the wasm server a
  TLS handshake (`docs/OPERATIONS.md`, "Admission control"). Retry logic keyed
  on `E_SESSION_CLOSED` should key on `E_LIMIT_EXCEEDED`.
- **Wasm streams fail with `E_SESSION_CLOSED` when their session ends, and an
  over-cap wasm stream is refused with code 0.** Up to 1.0.0-rc.5 a read or
  write on a wasm stream whose session closed (locally or by the peer) failed
  with `E_STREAM_RESET` / `E_STOP_SENDING` and `streamErrorCode: 386759528`
  (`WT_SESSION_GONE`) or `E_STREAM_RESET: unknown stream`; native reports
  `E_SESSION_CLOSED`, and wasm now does too. A wasm server refused a peer
  stream over `maxStreamsPerSession*` with the raw
  `WT_BUFFERED_STREAM_REJECTED` code, which clients read as
  `streamErrorCode: 966049156`; it now sends application code 0, as the native
  server does. Code that matched either number should match the error code.
- **Streams a `/portable` session opens on native behave like the wasm ones.**
  Up to 1.0.0-rc.5 `createBidirectionalStream()` / `createUnidirectionalStream()`
  on a native `/portable` session adapted a Node stream with `Duplex.toWeb` /
  `Writable.toWeb`: `writer.close()` on a bidirectional stream never resolved
  while the peer's half was open, `abort(reason)` and `cancel(reason)` always
  sent code 0, cancelling the readable also tore down the writable, and a
  string chunk was accepted while an `ArrayBuffer` was refused. They now sit on
  the native handle like the session's incoming streams: `close()` resolves
  once the FIN is acknowledged, the reason's code reaches the peer, the halves
  are independent (except that a native `abort()` still stops the readable),
  `BufferSource` chunks are taken and a string is refused with a `TypeError`,
  and the streams fail with `E_SESSION_CLOSED` when the session ends. A
  dropped one now keeps its slot until the session closes instead of until
  garbage collection, as accepted streams already did. On native server
  streams, accepted ones included, a non-`BufferSource` chunk now rejects with
  `TypeError` instead of an `E_INTERNAL` `WebTransportError`.
- **The halves of a native bidirectional stream are independent, as on wasm
  and in W3C.** Up to 1.0.0-rc.5 a peer RESET_STREAM ended the whole native
  stream on the client facade and on server streams in W3C form (the writable
  failed with `E_STREAM_RESET` and sent a reset with code 0), a peer
  STOP_SENDING that failed a client facade write also tore down its readable,
  `writable.abort()` sent STOP_SENDING along with RESET_STREAM, and a refused
  (non-`BufferSource`) chunk on a server stream reset its send half with code 0.
  Now a peer reset fails only the readable, a peer stop-sending only the
  writable, `abort()` sends RESET_STREAM alone, and a refused chunk sends
  nothing. The native handle's `reset()` resets the sending half only; a Node
  `Duplex` keeps ending both halves on `WT_RESET`, `destroy()` and a failed
  read or write; `destroy()` before `end()` resets the sending half with code
  0 where 0.3.0 finished it, so call `end()` first to complete the stream. A native bidirectional stream now holds its slot until both
  halves are done (it was released when the readable ended, while the writable
  could still be open); a writable that is never ended keeps it, except that
  once a read has seen the peer end the readable, an untouched writable is also
  ended by the peer's STOP_SENDING (an outgoing unidirectional stream now
  gives its slot back on the peer's STOP_SENDING too, without waiting for a
  write). A stream the application drops with either
  half open counts in `streamsAbandoned`. Code that read on after a peer reset
  expecting the writable to fail should check the write result instead.
- **A write on a failed native facade or server stream reports the real
  cause.** Up to 1.0.0-rc.5 a write on a native `WebTransport` client stream
  after its session closed, or after its read failed, rejected with
  `E_INTERNAL` ("Cannot call write after a stream was destroyed"), and a
  native server stream whose read failed on a peer reset rejected later writes
  with `E_SESSION_CLOSED`. A write now rejects with the error that ended the
  stream (`E_SESSION_CLOSED` after the session closed, `E_STREAM_RESET` with
  the peer's `streamErrorCode` after a peer reset), and every later write with
  the same error; after a session close that is what wasm reports. Code that matched `E_INTERNAL` here should match
  those codes. On native a peer reset still ends both halves, where wasm keeps
  the writable (`docs/PARITY_MATRIX.md`, "Stream control").
- **The wasm `createServer` accepts IP literals only for `host`.** Up to
  1.0.0-rc.5 the `/wasm` `createServer` (and `createIwaServer` and the
  `/portable` wasm backend) handed any `host` string to the UDP bind, and a
  bracketed IPv6 literal came back in `address.host` with its brackets. It now
  runs native's check: a hostname (`"localhost"` included) or a malformed
  literal throws `E_INVALID_ARGUMENT` with native's message, and `"[::1]"`
  binds and reports `"::1"`. On both engines an IPv6 zone id
  (`"fe80::1%en0"`) is refused by that check; native used to refuse it only
  at bind time, as `E_INVALID_ARGUMENT` with an `E_INTERNAL: server startup
  failed` message. To restore the old behavior, pass the IP address the name
  resolves to.
- **A certificate pin and `tls.insecureSkipVerify` together are refused.** Up
  to 1.0.0-rc.5 native `connect()` and `new WebTransport()` accepted a
  non-empty `serverCertificateHashes` with `tls.insecureSkipVerify: true` and
  the addon dropped the pin, so a server with a different certificate
  connected. The pair now throws `E_INVALID_ARGUMENT: serverCertificateHashes
  and tls.insecureSkipVerify are mutually exclusive`, beside the existing pin
  plus `tls.caPem` check. The wasm client has no skip-verify option (it
  refuses `insecureSkipVerify` as an unknown key). To restore the old
  behavior, drop the pin; to keep the protection, drop `insecureSkipVerify`.

- **`null` options, a client's `tls.serverName` and `tls.caPem`, and
  `strictW3CErrors` are checked.** These changes are new since 1.0.0-rc.5
  too; the 0.3.0 list above describes them ("`null` is never an omitted
  option", "`connect()` checks `tls.serverName` and `tls.caPem`", "`new
  WebTransport()` checks `strictW3CErrors`"). Each refusal is
  `E_INVALID_ARGUMENT`.

Relative to the first release candidate (rc.1): everything an application
written against it can observe differently. Each entry says how to restore the
old behavior where an escape hatch exists. The entries from "Server stream
readables error when the session ends" through "Alert rules" were added by the
2026-12 audit fixes and were checked against the code and tests on that
branch, relative to `v1.0.0-rc.5`.

- **Native `server.updateTls()` is a patch, like the `/wasm` server's.** It took
  a full replacement up to 1.0.0-rc.5: `certPem`/`keyPem` were required and an
  omitted `sni` cleared the SNI map while an omitted `unknownSniPolicy` reset
  it to `"reject"`. Now every field is optional (`ServerTlsUpdate`: `certPem` and
  `keyPem` together, `sni`, `sniUpsert`, `sniRemove`, `unknownSniPolicy`) and an
  omitted field keeps its current value, so `updateTls({ certPem, keyPem })`
  no longer drops the SNI certificates. To clear the map pass `sni: []`; to
  reset the policy pass `unknownSniPolicy: "reject"`. The patch is validated as
  a whole and applied atomically, an unknown `sniRemove` name or a result over
  the 1024-entry cap refuses it, and the error codes are unchanged.
- **The `/wasm` server's `tlsSnapshot()` field is `sniServerNames`.** It was
  `sniNames` up to 1.0.0-rc.5; the native server already used
  `sniServerNames`, so one reader now works on both engines.
- **WASM option validation throws `WebTransportError` `E_INVALID_ARGUMENT`.**
  Relative to `v1.0.0-rc.5`, an invalid `limits`, `rateLimits`, `wtMaxSessions`
  or `qpack*` option on the `/wasm` path (`normalizeWasmEndpointOptions`,
  `createWasmServer`, `connectWasm`) used to throw a bare `RangeError` (out of
  range, cross-field) or `TypeError` (non-finite or non-integer). It now throws
  `WebTransportError` with code `E_INVALID_ARGUMENT` and the same detail text,
  matching native. Code that caught `RangeError`/`TypeError` there should check
  `error.code === "E_INVALID_ARGUMENT"` instead.
- **`limits` and `rateLimits` are validated instead of silently defaulted.**
  `createServer`, `connect` and `new WebTransport` now throw
  `E_INVALID_ARGUMENT` for any of these, where rc.1 quietly used the default:
  - a `limits` / `rateLimits` value that is `null` or not a plain object
    (for example an array or a `Map`);
  - a numeric field set to `null` or to a non-finite value (`NaN`,
    `Infinity`, a string);
  - a `limits` field that is negative, fractional or below its documented
    floor (`maxSessions`, `maxHandshakesInFlight` and `maxDatagramSize` >= 1,
    `backpressureTimeoutMs` and `handshakeTimeoutMs` >= 100, `idleTimeoutMs`
    >= 1000, everything else >= 0). rc.1 kept the default for a negative or
    fractional value and silently raised `0` to `1` and short timeouts to
    their floor (while the client's own handshake timer and stream-open
    waits used the unraised value);
  - a negative `rateLimits` rate, or a burst that is negative or fractional.
  An absent field still means "default", and every value at or above its
  floor behaves exactly as before. The native addon refuses the same values
  when called directly. See `docs/SPEC.md` ("Accepted limit ranges").
- **`connect()` validates its options like `new WebTransport()`.** Both now
  run one validator before dialing, so `connect()` reports `E_INVALID_ARGUMENT`
  for an unknown `congestionControl`, a non-boolean `allowPooling`,
  `requireUnreliable` or `enable0Rtt`, and a malformed
  `serverCertificateHashes`, where rc.1 reached the addon and failed with
  `E_INTERNAL` (or silently ignored the non-boolean). `allowPooling` combined
  with `serverCertificateHashes` or with `enable0Rtt` is
  `E_UNSUPPORTED_ARGUMENT` (`NotSupportedError` under `strictW3CErrors`, and
  always for the hashes case) on `connect()` too; rc.1 gave `E_INTERNAL`.
- **`DEFAULT_LIMITS` and `DEFAULT_RATE_LIMITS` are frozen.** rc.1 exported
  plain objects, and every `createServer`/`connect` merged over them, so a
  write such as `DEFAULT_LIMITS.maxSessions = 10` silently changed the defaults
  of every later server and client. Writes now throw in strict mode (and are
  ignored otherwise); build your own object with
  `{ ...DEFAULT_LIMITS, maxSessions: 10 }`.
- **`/portable` on native requires a certificate.** An empty or missing
  `tls.certPem`/`tls.keyPem` now rejects with `E_TLS`, as
  `docs/PARITY_MATRIX.md` always said; rc.1 passed it to the root
  `createServer`, which served an auto-generated self-signed certificate. A
  native `tls.allowSelfSigned` rejection is now a `WebTransportError` with
  `E_UNSUPPORTED_ARGUMENT` instead of a plain `Error`.
- **`/portable` `log` events have one shape on both backends.** They are now
  `PortableLogEvent` `{ type, level, msg, ... }`. rc.1 typed them `{ type, ... }`
  but the native backend delivered its raw `{ level, msg, ... }` events with no
  `type`. Native events now carry `type: "log"`, and wasm events gain `level`
  (`"warn"` for failures and refusals, `"info"` otherwise) and `msg`. Both
  changes only add fields.
- **Server shutdown close code.** Sessions ended by `server.close()` now close
  with code `3993` and reason `E_SERVER_CLOSING`, on the wire and in the local
  `closed` fallback. rc.1 used application code `0` with reason
  `"server closing"` on the wire and `"server closed"` locally; match on the
  new pair. An accept still in flight when `close()` starts is closed with the
  same pair and never reaches `onSession`.
- **Incoming datagrams are plain `Uint8Array`s (native).** Payloads now
  arrive as a `Uint8Array` over an engine-owned `ArrayBuffer`. In rc.1 they
  were Node `Buffer`s. The declared type was always `Uint8Array`, but code
  that called `Buffer` methods on them (`toString("utf8")`, `readUInt16LE`,
  ...) must wrap them with `Buffer.from(d.buffer, d.byteOffset,
  d.byteLength)`. `WEBTRANSPORT_PAYLOAD_DELIVERY=buffer-copy` restores
  `Buffer` delivery.
- **Incoming datagrams are read in batches by default (native).**
  `WEBTRANSPORT_DATAGRAM_BATCH` defaults to `64`, where rc.1 used one Node-API
  crossing per datagram. Delivery order and the item type are unchanged.
  Buffering grows by up to one batch per session, and how much of a backlog
  survives a clean peer close can differ (`docs/SPEC.md`, "Incoming datagram
  delivery"). `WEBTRANSPORT_DATAGRAM_BATCH=0` restores the rc.1 path.
- **Server incoming streams are read through the cross-stream read group by
  default (native).** Chunk sizes and timing across streams can differ; the
  bytes and their order per stream do not. `WEBTRANSPORT_STREAM_READ_GROUP=0`
  restores the rc.1 direct pull.
- **Resource profile of the native server.** It now runs 2 Tokio worker
  threads (rc.1: 1), buffers up to 256 KiB of inbound datagrams per
  connection (rc.1: 64 KiB), and runs one extra datagram pump task per
  connection. There is no public knob for these (`docs/OPERATIONS.md`,
  "Transport defaults that changed for 1.0").
- **Server `host` must be an IP address.** `createServer` throws
  `E_INVALID_ARGUMENT` for a hostname (`"localhost"` included) or a malformed
  literal, where rc.1 silently bound `0.0.0.0` (every IPv4 interface) for any
  string it could not parse, `"::"` among them. `"::"` (brackets optional) now
  binds every interface dual-stack on all platforms. To keep rc.1's behavior
  for a hostname, pass `"0.0.0.0"` explicitly.
- **Client stream caps are enforced.** `limits.maxStreamsPerSessionBidi` and
  `maxStreamsPerSessionUni` (default 200 each) were accepted by `connect` and
  `new WebTransport` but ignored. The client now counts open streams per
  direction like the server: a local open over the cap rejects with
  `E_LIMIT_EXCEEDED` (`waitUntilAvailable: true` waits for a slot instead), and
  a peer stream over the cap is refused rather than surfaced. The QUIC stream
  concurrency the client grants its peer follows the caps (cap + 16 for HTTP/3
  control streams), as on the server. Raise the caps to restore rc.1's
  unbounded opens.
- **Handshake-cap refusals reject with `E_LIMIT_EXCEEDED`.** A dial refused at
  `maxHandshakesInFlight` (QUIC `CONNECTION_REFUSED`) used to reject
  `connect()` with a codeless `E_INTERNAL`. It now carries `E_LIMIT_EXCEEDED`,
  the same code as a `maxSessions` refusal; both are transient and retryable.
- **Client stream errors are `WebTransportError`s.** Client Node streams
  (`createBidirectionalStream`, `createUnidirectionalStream`, incoming
  streams) failed with plain `Error`s whose message began with the code. They
  now emit a `WebTransportError` with the same message and `.code` set, like
  the server's streams; code reading `err.message` is unaffected.
- **A wasm server drops over-rate datagrams instead of closing the
  connection.** A datagram over the per-IP ingress rate
  (`rateLimits.datagramsIngressPerSec` / `datagramsIngressBurst`) used to
  close the sender's whole connection on the wasm engine, while native drops
  the datagram and keeps the session. wasm now matches native: the datagram
  is dropped, counted in `rateLimitedCount` and `datagramsDropped`, and the
  session stays open. There is no option to restore the close.
- **Server stream readables error when the session ends.** A server-side
  stream whose session ends before it delivered its end now errors with
  `E_SESSION_CLOSED` (`E_STREAM_RESET` if the peer reset it first); it used to
  close cleanly, so a truncated upload read as complete. Bytes received but not
  yet read at that moment are discarded, as the W3C session cleanup does. Only
  a delivered FIN closes a readable normally. There is no option to restore the
  clean close.
- **Facade incoming-stream readables error on an idle timeout.** On the
  browser-shaped `WebTransport` and `WasmWebTransport` facades, an idle timeout
  now rejects a pending or later `read()` of `incomingBidirectionalStreams` and
  `incomingUnidirectionalStreams` with `WebTransportError` `E_SESSION_IDLE_TIMEOUT`
  (`InvalidStateError` under `strictW3CErrors`), as the W3C cleanup algorithm
  does for an abrupt end. Relative to `v1.0.0-rc.5` they used to close with
  `done: true`. A local `close()` and a peer application close still close them
  cleanly, and the Node-style `incomingBidirectionalStreams()` /
  `incomingUnidirectionalStreams()` iterators and `ServerSession` readables are
  unchanged: they end cleanly and the cause is read from `closed`. To restore the
  clean end, treat that error code as end of iteration in the read loop.
- **Streams the application never accepted are reset.** When the session ends,
  a stream the server application never took is reset, so the peer's pending
  read rejects with `E_SESSION_CLOSED` instead of ending cleanly.
- **A failed stream write ends the stream.** After `E_STOP_SENDING` or
  `E_BACKPRESSURE_TIMEOUT` from a write, the Node `Duplex` is destroyed with
  that error, the send half is reset and later writes fail. On a bidirectional
  stream both halves end, on the W3C facade too. Before, the stream stayed open
  and later write callbacks never ran.
- **Stream write deadlines and `reset()`.** The `backpressureTimeoutMs` deadline
  now covers the whole write admission, and `reset()` takes effect immediately
  even while a write to a stalled peer is pending (it used to queue behind the
  data).
- **W3C writables and `sendDatagram` take a `BufferSource` by its bytes.** Typed
  arrays other than `Uint8Array` and `DataView`s were silently mangled, and a
  `DataView` or `ArrayBuffer` sent nothing (or hung) on the wasm facade. They now send
  the underlying bytes, and a chunk that is not a `BufferSource` rejects with
  `TypeError`. `sendDatagramBatch` and `sendDatagramMirror*` still require
  `Uint8Array` elements.
- **Limits above a ceiling are rejected.** `limits.maxStreamsPerSessionBidi` and
  `maxStreamsPerSessionUni` above 65,536, and `backpressureTimeoutMs`,
  `handshakeTimeoutMs`, `idleTimeoutMs` or `keepAliveIntervalMs` above
  2,147,483,647, throw `E_INVALID_ARGUMENT` on native and on the wasm path. Earlier, a huge stream cap hung the runtime
  and a huge timeout fired after 1 ms. See `docs/SPEC.md` ("Accepted limit ranges").
- **`close()` validates its argument.** On server sessions, client sessions and
  the `WebTransport` facade, `code` (`closeCode`) must be an integer in
  `0..4294967295` and `reason` at most 1024 UTF-8 bytes, otherwise `close()`
  throws `E_INVALID_ARGUMENT` and the session stays open. Out-of-range codes
  are no longer coerced and long reasons are no longer truncated. A server
  session's own `closed` now reports the code and reason the application
  passed; it used to report the transport's code, `256`.
- **Incoming-stream iteration ends cleanly.** A local `close()`, a peer close
  and an idle timeout all end the incoming-stream iterators without throwing
  (an idle timeout used to throw a nested `E_INTERNAL`; read the cause from
  `closed`). Opening a stream after the session ended rejects with one stable
  code and message.
- **Rotation refusals for bad certificate material are `E_TLS`.** `updateCert`,
  `updateTls` and the SNI mutations now report unparseable or mismatched
  certificate or key material as `E_TLS`, the code `createServer` already used;
  they reported `E_INTERNAL`. Refusals that are not about TLS material are
  `E_INVALID_ARGUMENT` (see the next entry).
- **One error-code rule for TLS configuration refusals, on both engines.**
  `E_TLS` now means only that the certificate, key or CA material itself is
  missing, unparseable, mismatched or unusable. Compared with
  `v1.0.0-rc.5`, a caller that switches on `code` sees these differences:
  - a malformed request is `E_INVALID_ARGUMENT` instead of `E_INTERNAL` (native)
    or `E_TLS` (wasm): an unknown, invalid or duplicate `serverName`
    (`removeSniCert`, `upsertSniCert`, `replaceSniCerts`, `createServer`
    `tls.sni`), an invalid `unknownSniPolicy`, malformed update JSON, a
    `sniRemove` that is not an array of strings, an SNI entry missing its
    `serverName`, `certPem` or `keyPem`,
    SNI management or `tls.sni` without an explicit default certificate, a
    `certPem` without a `keyPem` (or the reverse) in every `createServer`
    (the root one used to generate a dev certificate silently) and in native
    `updateCert`/`updateTls`, `certHashBase64` or `serverCertificateHashes`
    together with `caPem` on a client (native now refuses it too), an
    unparsable native client URL (it was `E_TLS`), and removing an unknown SNI
    name on wasm (it used to succeed; native already refused it);
  - an SNI map over the 1024-entry cap is `E_LIMIT_EXCEEDED` (wasm reported
    `E_INVALID_ARGUMENT`); native now enforces the same cap;
  - server `tls.caPem` is `E_UNSUPPORTED_ARGUMENT` instead of `E_TLS`
    (also in `updateTls()`), and a wasm endpoint that has no live TLS resolver
    (a client endpoint) reports `E_UNSUPPORTED_ARGUMENT` for a TLS update;
  - a TLS update refused on a wasm endpoint that was already closed now reports
    `E_SESSION_CLOSED` instead of `E_TLS`;
  - wasm `createServer` reports unusable certificate material as a
    `WebTransportError` with `code` `E_TLS` (it was a plain `Error` whose
    message contained `E_TLS`).
  Unusable material and a missing required `certPem`/`keyPem` stay `E_TLS`, and
  so does an invalid client `caPem`. The native client reports an unusable SNI
  `serverName` override as `E_INVALID_ARGUMENT` (it was `E_TLS`).
- **Native rate limits.** IPv6 peers share one budget per /64, each per-IP table
  holds at most 65,536 entries with further peers sharing one overflow bucket,
  and `handshakesBurst: 0` admits nothing (the per-IP session cap no longer
  falls back to 40). Clients that share a /64 now share a budget.
- **W3C facade behaviour.** A higher `sendOrder` is sent first on both facades
  (it was lower first). `new WebTransport(url)` throws synchronously for a URL
  with a fragment, a scheme other than `https`, or a URL that does not parse;
  the stable `E_*` code is kept and the error is named `SyntaxError` only with
  `strictW3CErrors`. Before, the constructor returned an object whose `ready`
  rejected and accepted fragments. `close()` while still connecting rejects `ready` and
  `closed` with `E_SESSION_CLOSED`.
- **Native client pooling.** The endpoint-shaping options (idle timeout,
  keep-alive, the QUIC windows, stream caps, QPACK capacity) are part of the
  pool key, so a pooled connect no longer silently inherits another caller's
  settings. The 0-RTT identity and ticket-vault caches are bounded (64 client
  identities, 256 exported tokens, least recently used dropped, which only
  costs a full handshake).
- **wasm engine protocol limits.** A connection with no sessions closes one
  handshake timeout after its last session ended. An inbound datagram that does
  not fit the byte budget is dropped and counted (`datagramsDropped`) instead
  of closing the connection. A `WT_DRAIN_SESSION` capsule with a payload, and
  more than 1,024 capsules in one DATA frame, are protocol errors for that
  session. A decoded header section is capped at 64 KiB and 256 fields (the
  cap is advertised in SETTINGS). With dynamic QPACK the encoder stays
  literal-only until the peer's SETTINGS arrive and then follows them, and a
  zero or excessive Insert Count Increment is a decoder-stream error.
- **wasm facade and sink.** The datagram facade keeps at most 256 datagrams and
  256 KiB (half the per-session budget if smaller) unread and drops the oldest
  first; reads of a `datagramsReadableType: "bytes"` readable settle after
  close; a session nobody reads datagrams from drops on overflow instead of
  closing. Close reasons come from the close event, so a clean close no longer
  reports an earlier error from another connection. The read sink splits chunks
  larger than the ring's record cap and rejects a `maxFrameBytes` above it with
  `E_SINK_BAD_OPTIONS`.
- **wasm certificates, pool and tickets.** `WasmCertRotator` clamps to the
  14-day certificate lifetime, takes an `onError` callback and throws
  `RangeError` for a non-positive or non-finite `validityDays`. The client pool
  keys on every endpoint-shaping option; `enable0Rtt` with `allowPooling` is
  `E_UNSUPPORTED_ARGUMENT`; `connectWasm` owns the transport it is given and
  closes an unused one on a pool hit; a connect that needs a new endpoint while
  every pooled one is busy fails with `E_LIMIT_EXCEEDED`; and a non-pooled
  manager closes itself when its last connection ends. A `ticketStore` passed to
  a wasm server path is `E_UNSUPPORTED_ARGUMENT`, and a client ticket store that
  fails or is slow degrades to a full handshake.
- **Native addon loading and platforms.** The loader tries the packaged
  prebuild first and uses the repository build path only inside the workspace,
  so an unrelated `node_modules` or `crates` package cannot supply native code.
  An unsupported platform fails on first use with an explicit "unsupported
  platform" error. The Linux prebuild is built in a glibc 2.28 container and
  CI fails the build if the binary needs a newer glibc; the rc.5 binary
  required glibc 2.38 and could not load on Debian 12, Ubuntu 22.04 or RHEL 9.
  That build and its check are CI configuration that has not yet run.
- **Alert rules.** The shipped Prometheus queue-pressure alert in
  `ops/prometheus-alerts.yml` fires at 40% of the default global budget (it
  fired at 80%), three alert rules were added (13 in total), and the label
  examples use `server_id`. Re-apply the file if you copied it.
- **Not breaking, listed for completeness.** The surfaces under "Removed and
  internalized" below were never in rc.1, so no rc.1 caller can depend on
  them: the reflector, the campaign getters, `__sendPathDiagnostics`, the
  `__pacerStats*` accessors and the campaign metrics. The same goes for the
  new validation on options rc.1 did not have: sink options, `egressPacer`,
  `quicLb`, `reusePort`, `reusePortSteering` and the QUIC windows.

### Added

- **C library.** `libwebtransport` puts the whole native engine behind a C
  interface, for C, C++ and any language that can call C: clients, servers that
  see a request before they accept or reject it, datagrams, streams, limits,
  0-RTT, QUIC-LB, statistics. Everything is asynchronous over completion
  queues, without callbacks from foreign threads. Each release has archives for
  macOS, Linux and Windows with CMake and pkg-config files. Experimental
  features have a header of their own. See `docs/C_API.md`.
- **Swift and Python packages, `0.x`.** `bindings/swift` (iOS 16, macOS 13) and
  `bindings/python` (asyncio, Python 3.11) are thin layers over the same
  engine, with their own versions and no promise of compatibility yet.

- **Stream write counters: `streamWriteWaitCount` and
  `streamWriteTimeoutCount`.** Both engines, on the server `MetricsSnapshot`,
  every server and client `SessionMetricsSnapshot` and the `/portable` session
  snapshot, and as `webtransport_stream_write_wait_total` and
  `webtransport_stream_write_timeout_total` in `metricsToPrometheus()`. A
  stream write that could not be taken at once counts one wait however often
  it waits; a write that fails at its own deadline with
  `E_BACKPRESSURE_TIMEOUT` counts one timeout (also a wait), and the later
  writes that report the same failure count nothing. Until now no public
  metric counted stream write timeouts: `backpressureWaitCount` /
  `backpressureTimeoutCount` count server datagram sends only, on both
  engines, and still do (their Prometheus `HELP` now says so). How to alert
  on them: `docs/OPERATIONS.md`, "Alerting on stream writes"; exact
  definitions and where the engines differ: `docs/METRICS.md`, "Stream write
  waits and timeouts", and `docs/PARITY_MATRIX.md`.

- **`datagramsDroppedTransportBuffer`** on the server `MetricsSnapshot`, both
  engines, and `webtransport_datagrams_dropped_transport_buffer` in
  `metricsToPrometheus()`: the share of `datagramsDropped` the transport
  evicted from a server connection's full datagram receive buffer while the
  session's budget was full, counted live, as the evictions happen
  (docs/METRICS.md). The count comes from a vendored quinn-proto 0.11.19
  carrying one added counter (`vendor/quinn-proto-fork/`,
  docs/FORK_MAINTENANCE.md).

- **Idle streams: `limits.streamIdleWarningMs` and `streamsIdle`.** Both
  engines, servers and clients (default 30000 ms, 0 off). Every session's
  `metricsSnapshot()` reports `streamsIdle`, the active streams the
  application holds and has not read, written, closed, aborted, cancelled,
  reset, stopped or handed to a sink for that long (what the peer does does
  not count). A stream the application is waiting on is never idle: one with
  a read outstanding (a pending `read()`, a `pipeTo` or `for await`, a
  flowing native Node stream, a group-fed server read) or a read sink
  attached, so a quiet control stream parked on a read is not reported. A
  session that reaches a stream cap while streams are idle
  logs one `warn` to its `log`: `stream limit reached with <N> idle
  stream(s) ...`. It names streams the application dropped without
  `close()` or `cancel()` before the caps run out, on wasm too, where no
  garbage collection ever releases them (docs/SPEC.md, "Idle streams").

- `log` and `debug` on the wasm client: `connectWasm()`,
  `connectWasmUnified()` and `createUnifiedClient()` take the callback and the
  flag native `connect()` takes and report the same `LogEvent`s with the same
  text, once per session: a failed connect, a server refusal, an idle
  timeout, a server shutdown, a local stream-cap refusal and a stream-write
  backpressure timeout, code-only unless `debug`. Each connect's events reach
  only its own session, also on a pooled endpoint. They refused both as
  unknown keys before. `LogEvent` is exported from `/wasm` too.

- **Named and documented types.** `WebTransportCongestionControl` (the W3C
  name) is the one congestion-control union every `congestionControl` option
  and getter uses, exported from the root and `/wasm` (`W3CCongestionControl`
  is now its alias). `MetricsSnapshot`, `SessionMetricsSnapshot` and
  `HistogramSnapshot` have one declaration each. The addon-bookkeeping
  `native*` fields of `MetricsSnapshot` are documented as diagnostic: their
  names and presence may change in a minor release (`docs/METRICS.md`,
  "Diagnostic fields"). `docs/SPEC.md` now states that `exportTicketVault` /
  `importTicketVault`, `releaseNativeMemory`, `clientPoolMetricsSnapshot`,
  `goAway` and `allowEarlySession` are stable.
- **Native client log events.** `connect(url, { log })` used to receive only
  the TypeScript `tls.insecureSkipVerify` warning: the native client emitted
  nothing. It now reports a failed connect with the code the promise rejects
  with, a session the server refused or that idled out, a local stream-cap
  refusal, a native backpressure timeout and the first stream released by
  garbage collection, each at most once per session, through a bounded
  per-connect channel that is released when the connect fails or the session
  ends (no channel at all without `log`). The new `ClientOptions.debug` adds
  the connect error chain, the server's `host:port` and the session's
  `sessionId`/`peerIp`/`peerPort`; by default events carry static text and an
  `E_*` code only. A throwing `log` callback, including on the
  `insecureSkipVerify` warning, no longer rejects `connect()`, and a `log` that
  is not a function is `E_INVALID_ARGUMENT`. `docs/SPEC.md`, "Client log
  events".
- **Native `rateLimits` names on `/wasm`.** The wasm `rateLimits` accept
  `streamsPerSec`, `streamsBurst`, `datagramsPerSec` and `datagramsBurst`, the
  native (canonical) names, as aliases of `streamOpensPerSec`,
  `streamOpensBurst`, `datagramsIngressPerSec` and `datagramsIngressBurst`, with
  the same validation and effect, so one `rateLimits` object configures either
  engine. Naming one limit both ways in the same object throws
  `E_INVALID_ARGUMENT: rateLimits.<wasm name> and rateLimits.<native name>
  name the same limit; pass one`. The wasm names keep working.
- **`streamsAbandoned` (native).** Server and client sessions count streams
  whose slot was released only by garbage collection, because the application
  never read them to the end, stopped them or destroyed them. The server sums
  its sessions, exports the total as `webtransport_streams_abandoned_total`
  and logs one warning for the first. The release
  rule is now documented in `docs/OPERATIONS.md` ("Abandoned streams").
- **Batched incoming datagrams (native).** `incomingDatagrams()` drains the
  native channel in batches of up to `WEBTRANSPORT_DATAGRAM_BATCH` items per
  Node-API crossing (default `64`; `0` restores one crossing per datagram,
  range `0`–`256`). The public iterator still yields one `Uint8Array` at a
  time, in receive order. Buffering and close-tail deviations are in
  `docs/SPEC.md` ("Incoming datagram delivery").
- **`session.sendDatagramBatch(datagrams)` (native).** Many datagrams in one
  crossing with a resolved **prefix** envelope `{ sent, error? }`. Payloads are
  copied before it returns, there is one backpressure deadline for the whole
  call, and an array longer than the 256-element native cap is chunked
  transparently. Native-only; `/portable` keeps `sendDatagram()`.
- **Promise-free `sendDatagram()` (native, server and client).**
  `session.sendDatagram()` first tries a synchronous native send that hands
  JavaScript no promise. It falls back to the parking call, and counts it in
  `datagramSendsAsync`, only when the byte budget is full. The call signature
  is unchanged. `WEBTRANSPORT_DATAGRAM_SEND_SYNC=0` is the escape hatch
  (`docs/OPERATIONS.md`, "Escape hatches").
- **Explicit QUIC flow-control windows (native).** `limits.streamReceiveWindow`,
  `limits.receiveWindow` and `limits.sendWindow` set the advertised transport
  windows independently of the `maxQueuedBytes*` governors. Each window is
  still derived from its governor when omitted, which is the old behavior.
  Native-only (server and client). See `docs/OPERATIONS.md` ("Flow-control
  windows") for the memory budget.
- New server metrics: `datagramSendsAsync`, `sessionsClosedByIdle`,
  `sessionsClosedByReap`, `sessionsClosedOther`, `nativeAsyncOpsPending`, and the
  native handle and registry gauges (`nativeSessionRegistryEntries`,
  `nativeTrackedTasks`, `nativeRateLimitEntries`, `native*HandlesLive`). All
  are documented in `docs/METRICS.md`.
- **One payload to many sessions.** `WebTransportServer.sendDatagramMirror(targets, payload)`
  fans one datagram out to many of that server's sessions across a single
  Node-API crossing. Synchronous and non-parking — the fan-out of the
  promise-free fast path `session.sendDatagram()` tries first, not of its
  parking fallback (there is no public `trySendDatagram`; that name is the
  addon's internal binding) — with a failures-only envelope that
  is a **set, not a prefix**: every target is attempted independently, so a
  reaped subscriber never stops a broadcast. Targets are owner-scoped by server,
  duplicates are delivered to twice, the peak byte reservation is one payload,
  and the cap is 10,000 targets (over it throws `RangeError` before anything is
  sent). Native-only, additive, no knob. See `docs/SPEC.md` → "One payload to
  many sessions". New metrics: `datagramMirrorCalls`, `datagramMirrorTargets`;
  `datagramSendsAsync` deliberately does not move, because the call creates no
  promise.
- **Native GOAWAY send.** `ServerSession.goAway()` sends the connection-scoped
  H3 `GOAWAY`, surfacing the fork's `Connection::send_goaway`. The peer observes
  it as its `draining` settling (the fork folds a received `GOAWAY` into the same
  signal as `WT_DRAIN_SESSION`), and the session stays usable. Scope caveat:
  native is single-session-per-connection, so `GOAWAY`'s practical use is a
  server-initiated graceful-shutdown signal — the "refuse a second session"
  enforcement it implies is not reachable through the public API. Wasm sends no
  `GOAWAY` and that remains a deliberate non-goal (no control-stream handling in
  the wasm h3 module).
- Server-side `congestionControl` on `ServerOptions` (`"default"` → Cubic, `"throughput"` → BBR, `"low-latency"` → NewReno), matching the existing client option; the effective mode is exposed as `WebTransportServer.congestionControl`.
- Server keep-alive: `limits.keepAliveIntervalMs` now emits QUIC keep-alive packets on server sessions so idle-but-healthy connections survive `idleTimeoutMs`; the interval is clamped to `min(keepAliveIntervalMs, idleTimeoutMs / 3)`, and `0`/omitted keeps keep-alive disabled.
- New `webtransport-bun/portable` entrypoint: an async `createServer` that runs one
  server codebase against the native addon and the wasm backend, dispatching on the
  runtime. The module stays free of static `node:` imports so it loads inside a
  Chromium Isolated Web App; the native adapter is behind a dynamic import.
- `WasmSession.peer` / `WasmServerSession.peer`, backed by a new `wt_conn_peer`
  wasm bridge export over quinn-proto's `Connection::remote_address()`.
- **Native 0-RTT session resumption.** `createServer` accepts `enable0Rtt` (and
  `allowEarlySession`); `connect` and the `WebTransport` client accept
  `enable0Rtt`. Sessions expose `has0Rtt`, `accepted0Rtt`, and
  `handshakeConfirmed`. Opaque, process-local ticket movement is available via
  `exportTicketVault`/`importTicketVault`. 0-RTT is off by default; the session
  request is replayable early data, so by default the server `onSession`
  callback is deferred until the handshake is confirmed (`allowEarlySession`
  opts out for idempotent pre-confirmation work). Resumption state and
  anti-replay are per-process (a restart or a different load-balanced instance
  falls back to a full 1-RTT handshake); durable ticket persistence is out of
  scope. This required forking `wtransport` — see below and
  `docs/FORK_MAINTENANCE.md`.

- **Native dynamic QPACK (opt-in).** `createServer` and the client (`connect` /
  `WebTransport`) accept `qpackMaxTableCapacity` (bytes, clamped to 64 KiB) and
  the `enableDynamicQpack` boolean preset (capacity 4096). Off by default
  (capacity 0 = static-only, unchanged wire behavior). When set, native
  advertises `SETTINGS_QPACK_MAX_TABLE_CAPACITY`, decodes the peer's dynamic
  table, and drives its decoder stream (Section-Ack / Insert-Count-Increment /
  Stream-Cancellation). `SETTINGS_QPACK_BLOCKED_STREAMS` is always advertised as
  0 and is not configurable — the decision that keeps header decoding
  synchronous. A consequence worth stating: because a WebTransport session
  carries a single CONNECT header exchange and at blocked-streams 0 an encoder
  may not reference an unacknowledged entry, native never emits a dynamic-table
  *reference* on the wire; it populates and acknowledges the table but encodes
  the CONNECT literally. This is an interop/completeness feature, not a
  throughput one. Backed by the fork (see below); decode correctness is covered
  by the fork's RFC 9204 Appendix B vectors, and a Chromium interop test proves
  native no longer rejects a peer that advertises a table.

- **WebTransport session capsules on both backends.** A session close now
  reaches the peer as a `WT_CLOSE_SESSION` capsule carrying the application
  code and reason, and a received `WT_DRAIN_SESSION` resolves `draining`
  without ending the session. The wasm backend gained a capsule encoder and
  decoder; the native backend routes `session.close({code, reason})` through
  the fork's `Connection::close_session`.
- Sessions expose `drain()` and a wire-driven `draining` promise on both
  backends and on `webtransport-bun/portable`. `drain()` sends a
  `WT_DRAIN_SESSION` capsule — the session stays fully usable — and `draining`
  resolves when the peer sends one. The existing local-`close()` fallback is
  unchanged, so a peer that never drains still cannot hang a consumer.
- WebTransport application error codes are mapped onto the reserved QUIC range
  and back per draft §4.4, for QUIC **stream** codes only — the close capsule
  carries the raw 32-bit code.
- The wasm backend rejects streams that never associate with a session using
  `WT_BUFFERED_STREAM_REJECTED`.

- **The number of native server threads is a supported setting.**
  `WEBTRANSPORT_NATIVE_SERVER_WORKERS` (1 to 1024, default 2) keeps its meaning across
  1.x. Raise it when many busy Workers saturate the two threads all servers of
  a process share. See `docs/OPERATIONS.md`, "Native server threads". In C, Python
  and Swift each engine is made with its own count.

### Experimental

- **Wasm engine internals on `/wasm`.** `/wasm` is under semver for its
  documented names. The plumbing it also exports is tagged `@experimental`
  and listed in `docs/SPEC.md` ("Experimental surfaces"): the raw `WasmModule`
  ABI, the `WasmSession`/`WasmStream` constructors and their `conn`/`handle`
  fields, `WasmTransportManager` beyond `close()`, `metricsSnapshot()` and
  `setLog()`, `WasmWebTransportServer.unwrap()`, `WasmSessionEvents`,
  `WasmCertModule`, `WasmCertRotator`, `selectBackend`, `isWasmRuntime`,
  `createW3CMappedError`, `normalizeW3CBrowserName`, `validateW3CClientOptions`
  and `validateWasmWebTransportOptions`. `/portable`'s `wasmModule` option is typed as the
  opaque `PortableWasmModule`, so the stable `/portable` surface no longer
  exposes the ABI; the module `loadWasmModule()` returns is still accepted.
  `ErrorCode` is documented as an open union. A test now checks that the SPEC
  table and the `@experimental` tags in the emitted declarations match.
- **Egress pacer and the paced mirror.** `createServer({ egressPacer: { pps,
  clump?, queueMs? } })` turns on a process-wide native egress pacer.
  `server.sendDatagramMirrorPaced(targets, payload)` hands a fan-out to its
  schedule and returns an **admission** envelope `{ admitted, refused }`.
  `server.readMirrorReports(max?)` drains per-target failures out of band from
  a 4,096-entry ring; `mirrorReportsDropped` counts what overflowed. New
  metrics: `datagramMirrorPacedCalls`, `datagramMirrorPacedTargets`,
  `mirrorReportsDropped`. The first pacer configuration a process resolves
  wins, and a conflicting `egressPacer` fails with `E_INVALID_ARGUMENT`.
  `WEBTRANSPORT_PACER_PPS` / `_CLUMP` / `_QUEUE_MS` remain a documented fallback
  when no server passes the option. `sendDatagramMirror` itself is never paced.
- **Multi-process binds.** `ServerOptions.reusePort` (`SO_REUSEPORT`, unix),
  `quicLb` (QUIC-LB keyless connection IDs carrying a cleartext server ID,
  draft-ietf-quic-load-balancers-21 §5.3) and `reusePortSteering` (attach a
  pinned BPF `SK_REUSEPORT` program and sockarray, Linux). Plus the
  balancer-side decoders `decodeQuicLbServerId`, `decodeQuicLbConfigRotation`
  and `quicLbCidLength` on the root entrypoint. Costs and topology are in
  `docs/OPERATIONS.md`.
- **Native stream sink.** `openReadSink(stream, opts?)` (and the
  `openReadSink` method on native streams) drains a stream's readable half off
  the JS event loop into a `SharedArrayBuffer` ring. A Worker consumes it with
  `SinkReader`, also importable from the native-free `./sink-reader` subpath.
  The wasm backend has the same API shape (shape parity, not latency parity).
  Its `E_SINK_*` codes join the `ErrorCode` union as the experimental
  `ExperimentalSinkErrorCode` subset. See `docs/RFC_STREAM_SINK.md`.
- **Incoming stream chunk batching** (`WEBTRANSPORT_STREAM_BATCH_BYTES`, off by
  default). One crossing coalesces the chunks that have already arrived on a
  stream. Terminal events are never merged and byte accounting is unchanged.

### Changed

- **The native engine is a library of its own.** Sessions, streams, limits and
  shutdown moved from the addon into `crates/core`, which knows no JavaScript,
  and rules that TypeScript kept moved there too: connect and open deadlines,
  how a stream ends, and the close of a session that came too late. The public
  API is the same. What can be noticed:
  - A connect that ran out of time always says
    `E_HANDSHAKE_TIMEOUT: connect timed out after <n>ms`.
  - A native runtime that cannot start is `E_INTERNAL`; it aborted the process.
  - `updateTls` reports an unknown `unknownSniPolicy` before bad certificate
    material.
  - `server.close()` waits about 10 ms longer, for the operating system to let
    go of the port.

- **Native stream writes share send capacity in order, a step at a time.**
  While a stream write of a session waits for send bytes, later writes on
  that session wait behind it instead of taking the bytes it waits for, in
  the order the writes started to wait (their first poll, not call order);
  freed bytes go to the first waiting write whose own stream has room for
  16 KiB (or the rest of the write), which takes 16 KiB while another
  waiting write could also go, else all the room there is. Send bytes are
  given back as QUIC accepts them, in steps of at least 16 KiB, so
  `queuedBytes` and `queuedBytesGlobal` fall while a piece drains.
  `backpressureTimeoutMs` now bounds each step: a write fails with
  `E_BACKPRESSURE_TIMEOUT` only after that long with none of its bytes
  admitted, however long the whole write takes. Writes on one native send
  handle run one at a time, whole, first come by first poll; a write waiting
  behind another counts that wait against its first step. A write that fails
  or is abandoned after part of it was admitted resets the send half (code
  0) before the next write runs, and later writes and `finishWait()` report
  its error (`E_BACKPRESSURE_TIMEOUT` or `E_SESSION_CLOSED`, else
  `E_STREAM_RESET`); a FIN never follows truncated data. `finish()` during a
  write still returns at once: the FIN goes out when that write ends whole,
  the half is reset if it leaves a prefix, and a write that had admitted
  nothing is rejected before a clean FIN. A write waiting for send room
  settles at once when its half ends (`reset()`, `finish()`,
  `finishWait()`, `dispose()`, the peer's STOP_SENDING, a failed transport
  write, the connection closing). On a server the order spans sessions:
  sessions waiting on the server-wide cap (`maxQueuedBytesGlobal`) take
  global bytes in turn, in the order they first waited, and a session whose
  own half is full (its peer reads nothing) is skipped and delays nobody.
  Measured through a 1.5 MiB/s path (3 runs each,
  `docs/OPERATIONS.md`, "Flow-control windows"): 64 concurrent 256 KiB
  writes, 64 of 64 (34 before); 8 writes parked behind 32 streams of fresh
  16 KiB writes, 8 of 8 (0 before); three back-to-back 256 KiB writes at 40
  KiB/s, 3 of 3 (the third timed out before); four back-to-back 256 KiB
  writes on each of 64 streams, all 64 streams (10 to 16 before); with two
  sessions of a server keeping a 1.5 MiB global send half full of fresh
  writes, four other sessions' 256 KiB writes, 16 of 16 (0 of 8 in four of
  six runs before). Until 1.0.0 a waiting write re-checked every 50 ms, any
  later write of any session could take the bytes first, it needed room for its whole piece (up to 256 KiB at the
  defaults), concurrent writes on one stream could interleave, and a failed
  write's admitted prefix could be followed by later data or a FIN.
- **Engine-owned payload delivery (native).** Datagrams and stream chunks of
  256 KiB or less now reach JavaScript as engine-owned `ArrayBuffer` copies
  whose bytes the engine's garbage collector accounts for. Under sustained
  load RSS stays flat where `napi_create_buffer_copy` delivery grew about
  100 MB/h. `WEBTRANSPORT_PAYLOAD_DELIVERY=buffer-copy` is the escape hatch.
- **Native server runtime: 2 Tokio workers** (was 1). The per-datagram
  injection-queue hops are gone, so the second worker is headroom. Every other
  count measured worse. Not configurable through the public API.
- **Server close contract.** `server.close()` resolves only after the server's
  owned sessions are closed and every pending `onSession` callback has
  settled. `nativeAsyncOpsPending` exposes what the addon still holds on the
  host event loop. Sessions it ends carry the wire-visible pair below.
- **Two native transport defaults** (no public knob, recorded in
  `docs/OPERATIONS.md`): the per-connection datagram receive buffer is now
  256 KiB (was 64 KiB), and the wtransport fork reads datagrams in a
  dedicated per-connection pump task instead of inline in the driver's
  `select!`.
- **Cross-stream read group, on by default (native server).** Server-accepted
  incoming streams are read through one process-level native read group, so
  every stream whose read completed while the event loop was busy crosses
  Node-API in a single `next()`. Consumer-visible semantics are the direct
  pull's: one native read per outstanding consumer read plus at most one
  chunk read ahead, still charged to the budgets (see the concurrent-reads
  entry under Fixed), terminal events never merged, and memory bounded by the
  existing QUIC windows and
  `maxQueuedBytes*` budgets plus one in-flight crossing (at most 4096 entries
  and 1 MiB). `WEBTRANSPORT_STREAM_READ_GROUP=0` opts out (read once at module
  load). Native client streams and the wasm backend keep the direct pull. See
  `docs/SPEC.md` ("Cross-stream read group"), `docs/OPERATIONS.md` and
  `docs/PARITY_MATRIX.md`.
- **Wire-visible: sessions closed by `server.close()` now report close code
  `3993` with reason `E_SERVER_CLOSING`** (previously application code `0` with
  the free-text reason `"server closing"`). The new pair is a stable, well-known
  code alongside `3990` (idle timeout) and `3992` (limit exceeded), and it lets a
  peer tell a deliberate server shutdown — reconnect now — from a session that
  was simply lost. `E_SERVER_CLOSING` joins the stable error codes and is
  exported from the root entrypoint; it is a close *reason* only and never
  appears as a thrown `WebTransportError.code`. Documented in `docs/SPEC.md`
  ("Server shutdown close semantics"). Native only: the wasm backend still
  closes its endpoint with code `0` / `"endpoint closed"` (the peer sees
  `{ closeCode: 0 }` and no reason), a divergence recorded in
  `docs/PARITY_MATRIX.md`. Applications matching on the old pair must update.
- Upgraded `wtransport` from `=0.7.0` to `=0.7.1`, then switched both the native
  addon and the reference server from the crates.io release to a Git dependency
  on the `vmeansdev/wtransport` fork (branch `feat/qpack-dynamic`, which stacks
  on `feat/track1-conformance`, pinned by rev `ac515b1`, version
  `0.7.1-zerortt-qpack.1`) via `[workspace.dependencies]`. The fork adds the
  0-RTT APIs upstream 0.7.1 lacked, the session lifecycle work above, and the
  dynamic QPACK decode + encoder machinery; the swap is behavior-neutral while
  the QPACK capacity default stays 0. The reference crate keeps the `quinn`
  feature for compile parity.
- The wasm `SETTINGS_WT_MAX_SESSIONS` codepoint was corrected to Chromium's
  `0xc671706a`; the previous value was fabricated.
- `docs/PARITY_MATRIX.md` now lists native 0-RTT **and** native dynamic QPACK as
  **implemented (on the fork)** rather than upstream-gated; the upstream-gated
  table is now empty. `docs/WASM_PROTOCOL_SCOPE.md` notes the native/wasm 0-RTT
  and dynamic-QPACK parity, including the deliberate blocked-streams divergence
  (native always 0, wasm defaults 16).
- `WasmServerSession` now mirrors the native `ServerSession` surface (`id`, `peer`,
  `incomingDatagrams()`, incoming stream `ReadableStream`s, `getStats()`), delegating
  to a `WasmWebTransport` over the same session. `createBidirectionalStream` and
  `createUnidirectionalStream` are now async and resolve to W3C `{ readable, writable }`
  pairs; the synchronous raw-stream form remains reachable through `unwrap()`.
  The callback API (`onDatagram`/`onIncomingStream`) is deprecated but retained, and
  now throws if combined with the W3C surface on the same session rather than
  silently dropping datagrams. `/wasm` remains a candidate surface.
- All nine `parity-*.test.ts` suites now run against both backends.

### Removed and internalized

None of these were in a published release. They existed on the 1.0
release-candidate branch for measurement campaigns and are not public in 1.0.
They remain reachable for this repository's tests and harnesses through the
unstable `__TESTING__.serverInternals(server)` accessor (`docs/SPEC.md`,
"Semver rules").

- **Datagram reflector:** `WebTransportServer.setDatagramReflector()`, the
  `DatagramReflectorRule` / `ReflectorMatch` / `ReflectorOp` type exports, the
  `serverReflectRingBypass()` getter, and 14 `datagramReflect*` metrics.
- **Campaign getters and diagnostics:** `serverWorkerThreads()`,
  `serverRecvRuntime()`, `serverAckCadence()`, `serverUdpSendBufferBytes()`,
  `serverUdpSendBatch()`, `serverDatagramDriver()`,
  `serverUdpSendEagainMode()`, `__sendPathDiagnostics()`,
  `__pacerStatsSnapshot()` and `__pacerStatsJson()`.
- **Campaign metrics:** `udpSendBatch*` (8), `datagramPumpsSpawned`,
  `datagramPumpsLive`, `quicSessions` and the six `quic*` loss-attribution
  sums. The public `metricsSnapshot()` strips them at runtime.
- **Unsupported tuning knobs** (`WEBTRANSPORT_NATIVE_*` except the supported
  `WEBTRANSPORT_NATIVE_SERVER_WORKERS`, `WTRANSPORT_DATAGRAM_PUMP`,
  `WEBTRANSPORT_DATAGRAM_BATCH_DIAGNOSTICS`, `WEBTRANSPORT_PACER_NICE` /
  `_SCHED`, `WEBTRANSPORT_PACER_PPS` / `_CLUMP` / `_QUEUE_MS`) are listed
  in `docs/OPERATIONS.md` as unsupported or fallback-only. A malformed or
  out-of-range value now logs one warning and falls back to the default; it
  never aborts the process and never fails `createServer`. Two
  well-formed requests that cannot be honoured still fail `createServer`
  with a recoverable `E_INTERNAL: server startup failed`: EAGAIN `drop` mode
  combined with UDP send batching, and a UDP send buffer the OS caps below
  the requested size.
- **Comparison supervisor out of the addon crate.** The comparison-campaign
  supervisor (`comparison-supervisor`, `observe-directory-identity`, and its
  secure filesystem boundary) moved from `crates/native` to its own workspace
  crate, `crates/compare-supervisor`. The addon crate is a plain `cdylib` again
  (no `rlib`, no bins) and no longer depends on `ed25519-dalek` or `rand_core`.

### Fixed

- A native server's UDP socket no longer outlives `server.close()` by as long
  as its slowest peer takes to finish closing (52.7 and 62.9 s were measured
  under stress). The server now ends its QUIC endpoint at most 5 s after it is
  idle, or after a close that had to abort sessions, unless something inside
  the server still holds a connection. `close()` itself still waits about 1 s
  at most, so on a slow or lossy path the port can stay bound for a few seconds
  after it resolves. See `docs/OPERATIONS.md`.

- Memory of closed sessions is freed sooner on slow or overloaded paths: once
  the peer has closed as well, an established connection is dropped after at
  most 1 s instead of three probe timeouts. A late packet from such a peer may
  draw a QUIC stateless reset (`docs/SPEC.md`, "Session end at the
  QUIC level").

- A client whose very first packet already closes the connection no longer
  leaves that connection on the server until the idle timeout (60 s by
  default); it ends after QUIC's closing period like any other.

- A native client refuses an invalid URL or `serverName` before it reads the
  system trust store. The first read can be slow, and a short
  `handshakeTimeoutMs` could expire first and hide the real error. When both
  the name and the trust store are bad, the name is now the error reported.

- Closing a WASM stream sink now wakes a blocked producer and waits for
  its active reservation release before reporting exit. Concurrent close
  calls wait for the same cleanup, including after a reset or session end.

- A WASM stream sink now reports the committed wire position even when a
  reset, session end or local close follows a write in the same turn.
  Deliberately dropped records advance the offset once. Blocked writes
  and unprocessed queued data do not advance it.

- A full native client receive channel used to stall the reader and let
  traffic accumulate in QUIC. The client now keeps pulling, drops the newest
  arrival and increments `datagramsDroppedIncoming`. Send backpressure and
  server admission limits are unchanged.

- Native sessions release tracking records when the garbage collector reclaims
  their streams. A native `/portable` server now releases a stream handle at
  connection close even if the application keeps its read sink. Holding either
  half of an open bidirectional stream keeps it visible in `streamsIdle`.
- If a native session closes during an incoming stream accept, the client
  iterator and server readable end cleanly. The browser-shaped client reports
  the documented idle-timeout error when that was the cause. The session
  disposes the undelivered handle after the wire closes.
- No stream is starved of connection flow-control credit by streams that
  wrote after it. When the peer's connection window held writes back, the
  vendored quinn-proto woke the waiting streams last in, first out and the
  first one to write took the whole increase, then queued again ahead of the
  rest; one stream won every increase until it was done. Streams that received no bytes in their previous round
  now have first claim, FIFO within each group. Each share is rounded up
  with a 1,200-byte minimum, subject to the available connection credit; a spent share holds a stream back only while data
  is in flight, so the acknowledgement is sure to wake it, and a stream that
  spent its share and went quiet writes on at once.
  Measured through a 1.5 MiB/s path with 64 streams writing 256 KiB at once:
  native, with caps raised so all 64 writes are accepted at once, accepted
  bytes waited up to 10.7 s before leaving and 48 streams went over 2.5 s
  without a byte; now the longest gap is 0.41 to 0.83 s (3 runs each). A WASM
  client to a WASM server now completes all 64 writes (45 to 47 before), and
  128 WASM writers echoed on loopback all complete (94, 99 and 128 before).
  `docs/OPERATIONS.md` states how each engine shares send capacity.
- The vendored QUIC engine treats a repeated `RESET_STREAM` with the same
  final offset as already received. Repeated resets no longer consume receive
  credit twice. Both engines use this patch.
- Concurrent wasm stream writes on one connection share freed send capacity
  in turn: the endpoint wakes the write that has waited longest since it last
  got bytes in, and each write that gets bytes in wakes the next. Every parked
  write retried on every pump of the endpoint, so 64 writes of 256 KiB made
  about 320,000 empty writes, and with the server echoing them back 21 to 35
  of the 64 failed with `E_BACKPRESSURE_TIMEOUT` after 5 s without a byte
  accepted; all 64 now complete in about 4 s (wasm client and server on
  loopback). At this intermediate revision, before the connection-credit
  change above, 18–19 of the 64 writes to a WASM server still failed on the
  1.5 MiB/s path. All 64 completed after the credit change. `docs/OPERATIONS.md` states
  how each engine shares send capacity, the measured cases, and the limit
  each engine keeps.
  The raw `WasmEndpoint.waitForProgress(maxMs?, since?)` takes the time the
  caller last got bytes in, which orders the parked writes.

- `backpressureWaitCount` is described as it counts: each server
  `sendDatagram()` that waits counts once, however often it is retried, on
  both engines. `docs/METRICS.md` and the Prometheus `HELP` line of
  `backpressure_wait_total` said every failed reservation attempt counted; the
  `HELP` text now reads `Datagram sends that waited for byte budget`.

- Two copies of the package in one process that resolve the native addon to
  different files no longer crash the process. The second copy's load crashed
  inside the addon's allocator; it is now refused, so that copy's native API
  throws `Native addon not loaded` with a candidate error naming the path
  already loaded (`docs/COMPATIBILITY.md`). Copies that resolve to the same
  file share it as before.

- A native client now counts the datagrams its QUIC transport drops unsent
  from a full datagram send buffer, in the session's
  `metricsSnapshot().datagramsDroppedOutgoing`. Unpaced sends that outrun the
  congestion window had every `sendDatagram()` resolve while the transport
  discarded the oldest queued ones, and no counter on either end moved (1200
  sends to a same-process WASM server: about 140 delivered, 0 drops counted).
  The vendored quinn-proto gains `ConnectionStats::datagrams_dropped_outgoing`
  for it. A native server and the WASM engine still drop such datagrams
  uncounted (docs/OPERATIONS.md, "Recommended defaults").

- A native root `connect()` session counts the inbound datagrams it drops
  before the application reads them, over its datagram budget or evicted
  from the transport's full receive buffer, in
  `metricsSnapshot().datagramsDroppedIncoming`, kept after close. Only the
  `WebTransport` facade's `getStats().datagrams.droppedIncoming` reported
  them; a root session reading 749 of 3000 datagrams showed the other 2251
  nowhere.

- A native stream with a read in flight as its session ends now reaches its
  reader whole when the peer finished it: a server that writes a reply,
  awaits `close()` and closes the session at once no longer loses the reply
  to a native client reading it in a loop (more than half the runs at 100 KB,
  now and then for a small reply, as in the rooms example's "refuses a
  session that never joins"). The bytes still in the transport were
  discarded the moment the session ended; a stream with a read waiting at
  that moment now reads on to the end of what the transport received (the
  peer's FIN, or `E_SESSION_CLOSED` when it had not finished), before its
  handle is let go, as wasm already delivered them. A write in flight on the
  same bidi stream fails with `E_SESSION_CLOSED` without cutting that read
  short: the W3C reader gets the whole reply and a clean end (it could fail
  with `E_STREAM_RESET` and a null code), a root Node `Duplex` every byte
  and then `E_SESSION_CLOSED`. Not covered: a reader that awaits other work
  between reads has no read waiting at that instant and still loses the rest
  with `E_SESSION_CLOSED` (with a 3 ms pause per chunk, most runs at 100 KB),
  a stream nobody was reading fails the same way, and an unfinished stream
  delivers only what had arrived (docs/SPEC.md, "Streams at session end").

- A native connect whose JavaScript environment (a worker, say) is torn down
  between the established connect and its callback no longer leaves its
  session open in the addon. Nothing would ever take the handle, so the
  session and its connection lived on until the peer's idle timeout or the
  process exit; the environment's teardown now closes it with code 0. The
  close occurs when the runtime disposes the worker environment. Bun
  1.3.14 can defer termination until a synchronous `Atomics.wait` returns.
  An application needing prompt shutdown on this runtime can signal the
  shared wait after requesting termination. Bun 1.4.5 interrupted the
  wait directly in the same check. The
  close is quiet whichever path takes it: a connect whose callback the
  closing environment refuses no longer sends the peer the reason
  `E_INTERNAL: connect callback delivery failed: Closing`, and a callback
  refused that way no longer prints `webtransport-native: on_closed callback
  delivery failed: Closing` to stderr for every torn-down worker with a
  session (set `WEBTRANSPORT_LOG_EXPECTED_CHANNEL_CLOSES=1` to see it); any
  other delivery failure is still printed.

- A worker terminated while it still held native client sessions, or a native
  server it never closed, no longer leaves them open on Deno, which does not
  finalize the handles at a worker's teardown: the session kept its
  connection, and the server kept accepting, until the process exited. The
  worker's environment teardown now closes the sessions with code 0 and the
  server as `server.close()` would. A worker terminated while a
  `server.close()` it started was still draining no longer aborts a Node
  process: the close's promise settled into the torn-down worker. On Bun, which
  finalizes the server handle at teardown, the close in flight now ends as
  promptly as one that was awaited (it used to take about a second).

- A worker (Node `worker_threads`, a Bun or Deno `Worker`) that writes to a
  native stream no longer crashes the process. Each written chunk held a
  reference into the worker that the addon released from the main thread
  (V8 `Check failed: node->IsInUse()`, a segmentation fault, or a Bun trap);
  the chunk is now copied when the write is made, as it was copied before
  sending anyway.

- A worker terminated, or a worker that calls `process.exit()`, while one of
  its native promises is still pending no longer aborts a Node process or
  crashes Bun. This covers session datagram sends and reads, stream opens and
  accepts, drain and capacity waits, stream reads, writes and finishes, read
  group reads and the server's TLS rotations. Each of these promises settled
  through a napi-rs function that the worker's teardown had already freed,
  or its operation read a native handle that the teardown had finalized
  (Node `uv_mutex_lock` abort, a Bun segmentation fault). They now settle
  through the same guarded path as `server.close()`. Resolve values and
  rejection errors are unchanged, with one exception: an operation that
  panics inside the addon now rejects with `E_INTERNAL: … ended unsettled`
  instead of the napi-rs panic message.

- Datagram sends parked on a full session queue, and the datagram receive
  loops of sessions whose application is not reading, no longer slow every
  other stream on the server. Each of them used to wake on every stream
  receive release of the whole server, so 1024 parked sends made a stream
  round trip twelve times slower and cut upload throughput from 41 to under
  1 MiB/s, and a peer could cause the same by filling its own receive queue.
  A waiter now wakes only for what can free it: its own session's releases,
  or the server-wide budget while that budget is what holds it.

- A W3C stream a `/portable` native server session opens and the application
  drops is collected and finished, as the SPEC says of every dropped native
  stream: the peer reads the written bytes and a clean end, and the slot comes
  back. The session's own list of opened streams and the stream read group
  (for a readable never read) held them strongly, so they sent nothing and
  kept their slot until the session ended. A readable the application never
  reads no longer keeps a read-group entry;
  `readGroupStateSnapshot().attached` still counts it while it lives.

- A native send half that the peer stopped with `WT_SESSION_GONE` answers
  with RESET_STREAM carrying that bare QUIC code. It mapped the code into the
  WebTransport application range first, so the reset read as an application
  code of 386759528. The peer's session had already ended, so no application
  could see it; an application code still round-trips unchanged.

- A connect racing a native `server.close()` fails promptly with a stable
  code. A connect that reached the server while its shutdown waited for an
  application's close to go out was left queued and dropped unanswered, and
  its client waited for the handshake timeout; the server now refuses it
  (`E_LIMIT_EXCEEDED`, as any refused connect). The client's code for a
  close during the handshake changed too: see "A connect the server closes
  during the handshake rejects with `E_SESSION_CLOSED`" under "Changed
  (breaking from 0.3.0)".

- A native client with `enable0Rtt` resumes on its second connect to a
  restarted or replaced server. It took its stored tickets oldest first, so
  after a restart it spent every stale ticket (up to four) on a full
  handshake each before offering one the new server had issued.

- A native `new WebTransport()` stream no longer reports an error the
  application handled. A write that failed (for example `E_STOP_SENDING` or
  `E_BACKPRESSURE_TIMEOUT`) rejected its promise and also printed
  `[webtransport] unhandled ... stream error`, and under
  `WEBTRANSPORT_STRICT_STREAM_ERRORS=1` threw an uncaught exception, because
  the check looked for an `error` listener on a Node stream the application
  cannot reach. The facade now owns those errors: they surface only through
  the web stream's promises.

- A native client that closes its session to a wasm server ends its datagram
  receive task at once. A wasm server ends the session but keeps the QUIC
  connection, and the task waited for the connection, not the session: each
  such close printed `webtransport-native: client receive forwarder did not
  signal exit within 1s` to stderr and kept the task until the client's
  connection was gone.

- A wasm server's `server.close()` always reaches its clients. A connection
  closed while its congestion window was full of unacknowledged packets, with
  stream data still queued, never sent its CONNECTION_CLOSE: quinn-proto held
  the close packet to congestion control and pacing, and the wasm endpoint
  frees the connection at shutdown, so the client's `closed` and pending reads
  waited for its idle timeout (about 1 run in 100 with unfinished streams on
  loopback). The vendored quinn-proto now exempts a closing connection's
  packet, as RFC 9002 section 7 requires; native servers use the same copy.

- A wasm server's `server.close()` called synchronously inside `onSession`
  puts the CONNECTION_CLOSE on the wire. The close arrived while the endpoint
  was already dispatching events, so its send waited for that dispatch to end,
  by which time the endpoint had been freed: the client's `closed` waited for
  its idle timeout.

- `/wasm` sessions carry the members SPEC's `CommonSession` lists. A
  `WasmServerSession` gains `draining` (the server could see a client's
  `drain()` only through `unwrap().draining`), `has0Rtt`, `accepted0Rtt` and
  `handshakeConfirmed`; a `connectWasm()` session gains `id` and
  `handshakeConfirmed`. `handshakeConfirmed` is read from a new engine export,
  `wt_conn_handshake_confirmed`, and is false only while a 0-RTT handshake is
  still completing, as on native.

- A wasm server's and `WasmTransportManager`'s `tlsSnapshot()` return only
  their declared fields (`unknownSniPolicy`, `defaultCertPresent`,
  `sniServerNames`, `defaultCertHashBase64`). They also carried
  `defaultCertSelections`, `sniCertSelections` and `unknownSniRejectedCount`,
  undeclared copies of the counters `metricsSnapshot()` reports.

- `datagrams.createWritable()` on a closed wasm `WasmWebTransport` throws
  `E_SESSION_CLOSED` (`InvalidStateError` under `strictW3CErrors`) at once, as
  native and the W3C algorithm do. It used to return a writable whose first
  write rejected.

- A native client's `getStats().datagrams.droppedIncoming` counts the inbound
  datagrams it dropped, over its datagram budget or evicted from the
  transport's full receive buffer, as the wasm client does; it read a
  hardcoded 0. The transport share is read from the vendored quinn-proto's
  per-connection counter when `getStats()` is called, so nothing is added per
  datagram.

- A wasm server no longer counts in `datagramsDropped` the datagrams still
  waiting in the transport's receive buffer when a connection's last session
  ends; it drops them uncounted, as native does when the connection goes with
  its session. For the same workload wasm read higher (27 of 30 in the
  cross-engine case). The same holds when `server.close()` ends a live
  session: freeing the closing sessions' budget let the engine pull those
  datagrams into them first, so 25 of 30 counted both in `datagramsIn` and in
  `datagramsDropped` (and, under a datagram rate limit, in
  `rateLimitedCount`); the releases now wait for the connections' close.

- A native server session's `handshakeConfirmed` read for the first time
  after the session ended reads what it read while the session was open
  (`true` without 0-RTT); it read `false`, because the addon looked the
  session up in a registry it had already left. The addon session handle now
  keeps its 0-RTT state, so the JavaScript latch is gone.

- Raw wasm streams (`WasmStream`) no longer deliver or buffer data after
  `stop()`. An event the engine had queued before the call still reached
  `onData`, or stayed charged to the session's budget until it closed. A
  throwing `onIncomingStream` callback no longer strands the queued streams
  behind it, or hands the same stream out twice on a second subscribe: every
  queued stream is delivered once and the error (an `AggregateError` when
  several calls threw) is rethrown. A FIN dropped unread at session end now
  raises the stream's internal session-ended signal
  (`test/wasm/endpoint/wasm-stream-raw-delivery.test.ts`).

- The wasm engine opens a peer stream paused: its bytes stay in the QUIC
  receive window, charged to no budget, until the application takes the
  stream (from `incomingBidirectionalStreams` /
  `incomingUnidirectionalStreams` or an `onIncomingStream` callback), as on
  native. A wasm server read them at once and counted them in `queuedBytes`
  and `queuedBytesGlobal`, where native read 0. **Experimental** raw-ABI
  hosts (`WasmEndpoint` with their own `onStreamOpened`) must call
  `streamResume(stream)` to receive a peer stream's data. Until taken, such
  a stream also keeps its WebTransport stream credit, as it keeps its slot,
  however its peer ends it: a wasm server granted a wasm client new credit
  for a stream the client had finished and stopped but the application had
  not taken, then refused the client's next stream over the cap anyway
  (`test/cross-engine/never-accepted-stream-slot.test.ts`).

- A wasm server counts a handshake that runs out of `handshakeTimeoutMs`
  before its CONNECT is answered in `limitExceededCount`, as native does and
  docs/METRICS.md says; it released the slot and counted nothing.

- A wasm server's `metricsSnapshot()` after `server.close()` keeps its final
  `limitExceededCount`, `rateLimitedCount`, `sniCertSelections`,
  `defaultCertSelections`, `unknownSniRejectedCount`, `datagramsDropped`,
  `datagramsDroppedTooLarge` and `datagramsDroppedTransportBuffer`, as native
  does; they read 0 once the endpoint was freed, so a last scrape showed the
  counters going backwards. `tlsSnapshot()` and `certHashBase64` after close
  report the last configuration instead of an empty one and an `E_TLS` throw.

- `connectWasm`, `connectWasmUnified` and `createUnifiedClient` check their
  connect target before dialing: an `addr` or `peerAddr` that is not a socket
  address is `E_INVALID_ARGUMENT` naming both, as on `createWasmServer` (a
  junk `addr` connected, a bad `peerAddr` was `E_INTERNAL`), and an
  `authority` that is not a string holding a `host` or `host:port` is
  `E_INVALID_ARGUMENT` (a non-string trapped inside the wasm module with an
  out-of-bounds `RuntimeError`, `""` was code `E_SESSION_CLOSED` with an
  `E_INVALID_ARGUMENT` message, and `"https://host"` or a bad port was
  `E_INTERNAL: quic connect rejected`). An engine refusal of the connect whose
  message starts `E_INVALID_ARGUMENT` now carries that code.

- `exportTicketVault()` and `importTicketVault()` check the identity fields
  they read as `connect()` does: a non-string `tls.caPem` or a non-array
  `serverCertificateHashes` was a raw `TypeError`, another hash algorithm or a
  short digest a plain `Error` with `E_INTERNAL` in its message, and a
  non-string `tls.serverName`, or `tls.caPem` beside `insecureSkipVerify`, was
  accepted. A `serverName` or `token` argument that is not a string, a plain
  `Error` from the addon, is `E_INVALID_ARGUMENT` too, and a `null`
  `serverName` is `serverName must not be null` (it exported every name).

- A server `tls.certPem` or `tls.keyPem` that is not a string or
  `Uint8Array` is `E_INVALID_ARGUMENT: tls.<key> must be a string or
  Uint8Array` on `/portable` `createServer` too; on the native backend it was a
  raw `TypeError` from the PEM decoder. A wrong-typed server `tls.caPem` (`5`,
  `{}`, `[]`) gets the same refusal on the wasm `createServer`,
  `createIwaServer` and `/portable` on both backends, which accepted it as an
  empty CA; the root `createServer` and `updateTls()` already refused it.

- A wasm `serveOverUdp` with `localPort: 0`, or `createServer` with `port:
  0`, whose `bind()` returns a transport that does not report the port it
  bound throws `E_INVALID_ARGUMENT` ("bind() requested ephemeral port 0 but
  the transport did not report a bound localPort"); it was a plain `Error`.

- A refusal from the wasm engine's endpoint constructor that carried no
  `E_*` prefix (unreadable `limits` or `rateLimits`, a malformed config, an
  unexpected `wt_new_server` answer) is a `WebTransportError` with a stable
  code, `E_INVALID_ARGUMENT` for options and `E_INTERNAL` otherwise, on
  `createWasmServer`, `connectWasm` and `serveOverUdp`; it was a plain `Error`
  ("wt_new_endpoint failed: ..."). Most engine limit refusals carry
  `E_INVALID_ARGUMENT` (an unreadable or negative `limits` or `rateLimits`
  field, an unknown `congestionControl`); two range checks inside the engine,
  `limits.maxDatagramSize: 0` and an `idleTimeoutMs` past the host timer
  range, still say `E_INTERNAL`, and engine options it does not read as
  numbers or booleans (`congestionControl: 5`, `wtMaxSessions: "x"`,
  `enable0Rtt: "yes"`) are taken as their defaults. All of these are reachable
  only by bypassing `normalizeWasmEndpointOptions`, which every public entry
  point runs and which refuses them with `E_INVALID_ARGUMENT` first.

- `new WasmWebTransport(session, options)` and `new WebTransport(session,
  options)` refuse `certHashBase64` and `caPem` as connect-time options, as
  they refuse `serverCertificateHashes`; they were ignored as unknown keys, so
  a caller could believe a wrapped session was pinned.

- `connectWasm` with `allowPooling` and a `certHashBase64` pin names
  `certHashBase64` in its `E_UNSUPPORTED_ARGUMENT` (it named
  `serverCertificateHashes`, which the caller had not passed) and is named
  `NotSupportedError` like the `serverCertificateHashes` refusal; `enable0Rtt`
  with `allowPooling` is named as `strictW3CErrors` asks, as on native.

- The W3C constructors (`new WebTransport(url)`, `new WebTransport(session)`,
  `new WasmWebTransport(session)`) refuse a non-boolean `strictW3CErrors` with
  `E_INVALID_ARGUMENT`, as they refuse their other booleans; `1` or `"yes"`
  read as `false`. `new WebTransport(url)` refuses a `serverCertificateHashes`
  entry that is not an object as `connect()` does; `[null]` threw a raw
  `TypeError` and `[5]` was `E_UNSUPPORTED_ARGUMENT`.

- With `strictW3CErrors: true`, `connectWasm` names every option refusal as
  native `connect()` does (`TypeError` for `E_INVALID_ARGUMENT`), the
  endpoint options (`limits`, `congestionControl`, unknown keys) included;
  those were named `WebTransportError`.

- Every `/wasm` entry point that takes the endpoint options (`connectWasm`,
  `connectWasmUnified`, `createUnifiedClient`, `createServer`,
  `createWasmServer`, `serveOverUdp`, `normalizeWasmEndpointOptions`) refuses
  `shareProcess0RttTicketStore: true` without `enable0Rtt: true` with
  `E_INVALID_ARGUMENT`, as it refuses a `ticketStore` without it; it was
  accepted and did nothing. Native has no such option and refuses it as an
  unknown key.

- Native `createServer` refuses `allowEarlySession: true` without
  `enable0Rtt: true` with `E_INVALID_ARGUMENT`; it was accepted and did
  nothing, since only a 0-RTT session can reach `onSession` before its
  handshake is confirmed. The wasm and `/portable` servers have no such
  option and refuse it as an unknown key.

- `connectWasm`, `connectWasmUnified` and `createUnifiedClient` check
  `ticketStore` before dialing: it must have `take()` and `put()`, and it
  needs `enable0Rtt: true`, the only mode that calls it. Any value was
  accepted, a store without `enable0Rtt` was silently unused, and a value that
  was not a store connected and then failed `manager.close()` with a raw
  `TypeError`.

- The wasm servers and `normalizeWasmEndpointOptions` refuse a
  `congestionControl` other than `"default"`, `"throughput"` or
  `"low-latency"` with `E_INVALID_ARGUMENT`, as native and every client do,
  from one shared set. They took `5`, `true`, `{}` and `[]` as the default
  (the engine reads only strings), and `normalizeWasmEndpointOptions` returned
  any value unchanged.

- `null` means the same thing for every option on both engines and
  `/portable`: it is refused with `E_INVALID_ARGUMENT: <path> must not be
  null`, and only `undefined` or a missing key means "omitted". Before, the
  wasm `createServer`, `serveOverUdp`, `createWasmServer` and
  `normalizeWasmEndpointOptions` took `host: null`, every `rateLimits` field
  and `congestionControl` set to `null` as their defaults, `connectWasm` took
  `ticketStore: null` as no store, and a server `tls.serverName: null` was
  `E_UNSUPPORTED_ARGUMENT`, while the same `null` in `limits` or a boolean was
  refused as a wrong type. Pinned key by key for every entry point in
  `test/cross-engine/null-options.test.ts` and across engines in
  `engine-parity-options.test.ts`.

- A native server session the application closed right before
  `server.close()` keeps its own close code and reason on the wire. The
  shutdown closed the endpoint, and with it every connection, with
  `3993` / `E_SERVER_CLOSING` as soon as it began, often before the session's
  close capsule had gone out, so its client read the shutdown pair (3 of 240
  runs before; 34 of 400 with tracing slowing the driver). The endpoint now
  closes once the close of every session the application ended is out (its
  capsule acknowledged, or twice the round-trip time plus 25 ms for a peer
  that does not answer, at most 3 s), so `server.close()` stays at tens of
  milliseconds; waiting for those sessions to end instead took about 1 s with
  a wasm client and 3 s with a gone peer. A session
  whose handshake completes after the shutdown sweep is closed with the
  shutdown pair as the sweep would have. The wasm server was not affected
  (0 of 2,240 runs). `test/cross-engine/server-close-session-closed.test.ts`
  no longer accepts either pair from that client.

- A native write parked on the session's shared byte budget no longer
  resolves after the session ended. When the session ended, another stream's
  write failed and its bytes went back to the budget; the parked write took
  them and resolved before its own stream noticed the end, for bytes nothing
  sent (1 of 540 runs of the native-writer W3C-client case of
  `test/cross-engine/session-end-sends-no-stop.test.ts`). The session now has
  one ended flag, shared by its datagram paths and every stream budget, set by
  whatever learns of the end first (a write bridge included) before any bytes
  go back, and setting it wakes a write waiting for budget: a write the end
  admits or wakes fails with `E_SESSION_CLOSED`, and so does one whose chunk
  entered the queue after the end. Pinned by
  `a_write_granted_bytes_the_sessions_end_freed_fails_with_session_closed`.

- `docs/SPEC.md` said ending a stream with its session sends nothing on the
  wire. draft-ietf-webtrans-http3 §6 requires resetting and stopping the
  session's streams with `WT_SESSION_GONE`, which wasm does on every stream
  and native on the streams it never handed to the application; the
  contract now says so, and that no stream code the peer could take for the
  application's goes out. Pinned for every engine pair, the receiver as
  client and server, uni and bidi, held with unread bytes or never accepted,
  by `test/cross-engine/session-end-sends-no-stop.test.ts`.

- A wasm write on a stream whose peer stopped it with `WT_SESSION_GONE`
  (a native peer does that for the streams it never accepted as its session
  ends) now fails with `E_SESSION_CLOSED`. The engine retired the half at
  once, so a write still waiting when the stop arrived, ahead of the close,
  found an unknown stream and failed with `E_STREAM_RESET` (2 to 4 of 5 runs
  against a native client in
  `test/cross-engine/session-end-sends-no-stop.test.ts`). The half keeps its
  slot until the session ends. Pinned by
  `endpoint_tests/session_end_streams.rs`.

- A native server W3C stream whose read, write or `close()` fails with
  `E_SESSION_CLOSED` (the connection lost, or the peer's `WT_SESSION_GONE`)
  now ends with its session: its teardown waits for the session's close as
  every other stream's does, and later writes fail with the same error. It
  used to stop and reset itself with code 0 at once, on a connection that
  could still be open. Pinned by
  `test/native/streams/server-resource-session-gone.test.ts`.

- A native client Node stream that holds bytes received but unread when its
  session ends no longer stops the peer with code 0 ahead of the close: the
  session's end destroyed a unidirectional `Readable` with buffered bytes and
  disposed its handle at once, which stopped the unread half on the
  still-open connection (3 of 10 runs in
  `test/cross-engine/session-end-sends-no-stop.test.ts`, as
  `E_STOP_SENDING` code 0 on the peer's write). The handle is released after
  the connection closed, as 1.0.0 already did for bidi and send streams. A
  native Node stream whose read or write fails with `E_SESSION_CLOSED` (the
  peer's `WT_SESSION_GONE` included) now ends with its session the same way,
  instead of stopping and resetting with code 0.

- A native Node stream destroyed with an `E_SESSION_CLOSED` that came from
  another session now resets (and a receive half stops sending) as for any
  other error. The rule above keyed on the code of the error handed to
  `destroy()`, so `pipeline(streamOfA, streamOfB)` with session A ending
  left B's stream without a reset, and B's peer, its session still open,
  read a clean end of stream on truncated data. Only the stream's own
  session ending, or its own native read, write or finish failing with
  `E_SESSION_CLOSED`, ends it with the session. Pinned by
  `test/native/streams/foreign-session-end-relay.test.ts` and
  `test/native/streams/foreign-session-end-destroy.test.ts`.

- A native `stopSending` (or dispose) racing the start of a read on the same
  receive half now always reaches the peer. The read tested the abort flag
  before arming its abort waiter, and a read falling back to a bridge could
  install the bridge after the stop had looked for one: in either window the
  stop was lost, the read waited on the peer with the stream in hand, and no
  `STOP_SENDING` was sent until the handle was released. Seen as a rare
  "timed out waiting for stop_sending" in the soak campaign. Pinned by the
  Rust test `a_stop_racing_the_start_of_a_direct_read_reaches_the_peer`.

- A stream still in a native accept queue when its session ends is now
  stopped with `WT_SESSION_GONE`, as draft-ietf-webtrans-http3 §6 asks and
  as its send half already was reset, so the peer reads the session ending.
  Quinn's drop of the unread receive half stopped it with a raw 0, and a
  peer's pending write failed with `E_STOP_SENDING` code 0 ahead of the
  close (native server, session close: 5 of 5 runs with a native writer, up
  to 3 of 5 with a wasm writer, in
  `test/cross-engine/session-end-sends-no-stop.test.ts`). Pinned by
  `an_undelivered_receive_half_is_stopped_with_session_gone`.

- A native write waiting on the session's byte budget when the connection
  closed under its stream now fails with `E_SESSION_CLOSED`. A stream whose
  write bridge sat idle saw the connection close without recording it, so
  the waiting write later either resolved, its bytes taken after the
  session's end, or, once the session let go of the handle, failed with a
  bare `E_STREAM_RESET` (5 of 5 runs of each native-writer case with a
  stream the peer never accepted in
  `test/cross-engine/session-end-sends-no-stop.test.ts` before this series).
  Pinned by `an_idle_send_half_reports_the_connection_closing_as_the_session_ending`.

- A wasm server whose session's `maxQueuedBytesPerSession` cannot take one
  more `maxDatagramSize` datagram stops pulling datagrams from QUIC, as a
  native server does and docs/SPEC.md said of both engines; they wait in
  quinn's receive buffer and arrive once the application reads. It pulled
  and dropped them instead: with a 4 KiB budget and 30 unread 1000-byte
  datagrams it delivered 4 and dropped 26 where native delivered all 30. The
  wasm receive buffer is now native's 256 KiB per connection (quinn's 1.25 MB
  default before). A connection carrying several sessions stops pulling only
  when all of them are full, so one session that does not read never stalls
  its siblings. Clients keep pulling and dropping on both engines, unchanged.

- Datagrams the QUIC transport's receive buffer dropped while a native
  server session's budget was full are counted. Native parks ingest and
  quinn's 256 KiB buffer then drops its oldest datagrams, which reached no
  counter: with a 64 KiB budget and 1500 unread datagrams, 879 were lost and
  `datagramsDropped` read 0, though the docs said queue-full drops are
  counted. Both engines now count them in `datagramsDropped` as they are
  dropped, while the session is open. A wasm server also counts there a
  datagram that arrives on a pooled connection for a session that has
  ended, which it used to discard uncounted.

- A wasm `writer.close()` (and the raw `WasmStream.finish()`, which now
  returns a promise) resolves once the peer has acknowledged every byte and
  the FIN, as native's does and the parity matrix said; until then the
  stream keeps its slot. It resolved as soon as the FIN was queued and freed
  the slot at once, so `await writer.close(); session.close()` lost the bytes
  still in flight (about 95% of a 200 KB stream on loopback). A wasm close()
  now takes a round trip. Every other ending settles it as on native: the
  peer's STOP_SENDING (before the ACK or before the call) rejects it with
  `E_STOP_SENDING` and the peer's code, where it used to resolve; a local
  reset with `E_STREAM_RESET`; the session ending first with
  `E_SESSION_CLOSED`. Client and server, bidi and uni, against either engine
  (`test/cross-engine/close-waits-for-fin-ack-{native,wasm}-server.test.ts`,
  `test/wasm/endpoint/wasm-stream-finish-ack.test.ts`). The wasm event wire
  version is now 4 (a `StreamFinished` event).

- The raw `WasmStream.finish()` called while a `writeAll()` on the same
  stream is still blocked on flow control now sends the FIN after that
  write's last byte, and rejects with the write's error if it fails (the
  half is then reset, not finished). It sent the FIN at once: the write
  failed at the FIN's offset with `E_STREAM_RESET`, finish() resolved as
  acknowledged, and the peer read a clean end of stream on truncated data.
  A `writeAll()` started after finish() and before that FIN fails with
  `E_STREAM_RESET`, as one after the FIN does. W3C writers queue their
  writes and were not affected. Pinned by
  `test/wasm/endpoint/wasm-stream-finish-overlap.test.ts`.

- The raw `WasmStream.finish()` on a peer-opened unidirectional stream,
  which has no send half, now rejects with `E_STREAM_RESET` as `writeAll()`
  on it does. It resolved as if a FIN had been sent and acknowledged.
  Pinned by `test/wasm/endpoint/wasm-stream-finish-ack.test.ts`.

- A wasm stream write that fails with `E_BACKPRESSURE_TIMEOUT` now ends the
  stream by reset, as native does and the docs said: the send half is reset
  with code 0, the peer's read fails with `E_STREAM_RESET` and
  `streamErrorCode` 0 after the bytes it had taken in, the stream gives back
  its slot, and later writes fail with the same error. The write only
  rejected: the peer's read hung after the delivered bytes and both sides
  held the stream until the session ended, so repeated timeouts could use up
  the stream caps. Holds for W3C writers and the raw `WasmStream.writeAll`,
  client and server, bidi and uni, against either engine
  (`test/cross-engine/stream-write-failure.test.ts`,
  `test/wasm/endpoint/wasm-stream-write-failure.test.ts`). A refused chunk, a
  write after `finish()` and a write after the session ended still send
  nothing.

- A wasm stream whose sending half the peer stopped (`STOP_SENDING`) now
  answers with `RESET_STREAM` carrying the peer's code, as native does, so
  the peer frees the stream. The wasm engine retired the half without
  resetting it, and quinn keeps a stopped half open until it is reset, so the
  peer held the stream and its QUIC stream credit until the connection
  closed: against a native peer a wasm client could open 213 stopped uni
  streams and then failed with `E_LIMIT_EXCEEDED`. Writes still fail with
  `E_STOP_SENDING` and the peer's code.

- A native session closed while the application held a Node stream with
  bytes buffered but unread and an unfinished sending half no longer ends
  that stream on the wire ahead of the close. The session's end destroyed
  the stream at once and released its native handle while the connection
  was still open, so the half went out with a FIN that could reach the peer
  before the close: the peer's pending read ended instead of failing with
  `E_SESSION_CLOSED` (2 of 16 client and server cases in
  `test/cross-engine/session-end-sends-no-reset.test.ts` at the previous
  commit). The handle is now released once the connection has closed, and
  the session holds every handle it releases that way until then.

- A native client stream from `WebTransport.createUnidirectionalStream()`
  whose writable refused a chunk (anything that is not a `BufferSource`) now
  stays open while the application holds the writable, as on wasm: the peer's read stays pending, nothing goes
  on the wire, and `streamsAbandoned` stays 0. The refused write errors the
  writable, which drops its sink and with it the only reference to the
  underlying Node stream, so the collector released the stream although the
  application held it: the peer read the bytes written so far and then a
  clean end of stream, which it could not tell from a complete one, and the
  stream counted as abandoned. Each writable now keeps its Node stream alive.

- A stream a native server opened with `session.createBidirectionalStream()`
  or `createUnidirectionalStream()` now gives back its slot (session and
  server `streamsActive`, `maxStreamsGlobal`, its byte reservations) when its
  session ends, while the application still holds it, as the docs said. A held
  bidi stream kept the slot until garbage collection, whatever the ending, and
  a held uni stream did too unless the client closed the session: with
  `maxStreamsGlobal: 4` and one ended session holding three, a fresh session
  could open one stream. The session never disposed the native handles of the
  root Node streams it created, as it does on the client and for W3C streams.
  A held stream still fails a read or write with `E_SESSION_CLOSED`.

- A native stream write whose session ends while the write is waiting on
  flow control now fails with `E_SESSION_CLOSED` (`source: "session"`, no
  `streamErrorCode`), as on wasm. It failed with `E_STREAM_RESET`, including
  on the side that closed, and against a wasm peer with `E_STOP_SENDING`
  carrying the raw `WT_SESSION_GONE` code 386759528; every later write
  repeated that error. The native send half read a connection closing under a
  write as a stream reset, and passed the peer's session-gone stop-sending
  through as an application code. A peer's `STOP_SENDING` with an application
  code on a live session still surfaces as `E_STOP_SENDING` with its code.
  Two races at the same moment are closed too: a write parked on the byte
  budget could resolve once the failed write ahead of it released its bytes,
  although the bridge then dropped its data unsent, and a write that found
  its half already reset by the session's teardown reported `E_STREAM_RESET`.
  Both now fail with `E_SESSION_CLOSED`; a local `reset()` or `finish()` on a
  live session still gives `E_STREAM_RESET`. Holds for client and server,
  bidi and uni, Node streams and W3C writers, whether the session ends by
  either side's `close()`, `server.close()` or an idle timeout. The native
  stream sink likewise reports a peer's `WT_SESSION_GONE` reset as
  `E_SESSION_CLOSED` instead of a RESET record with the raw code.

- A server-side session ended by `server.close()` now reports the shutdown
  pair in its own `closed`, as the docs said: `{ code: 3993, reason:
  "E_SERVER_CLOSING" }` on native and `{ code: 0, reason: "endpoint closed" }`
  on wasm. Both engines resolved it with `{ code: 0, reason: "" }`: the
  shutdown closes each connection locally, and the close event for a locally
  closed connection settled `closed` before the shutdown pair was applied. A
  session the application or the peer closed first keeps its own pair, and
  what the client reads is unchanged. Closing a wasm client's own manager
  likewise reports `{ code: 0, reason: "endpoint closed" }` for the sessions
  it still held, where it reported `""`.

- A wasm server now caps the sessions one client IP holds open at
  `rateLimits.handshakesBurst`, as the native server always did and as the
  docs said both engines do. It applied the option only to the handshake
  token bucket, so once the bucket refilled the same address could open
  sessions without limit (`{ handshakesPerSec: 2, handshakesBurst: 2 }`: two
  held sessions, then two more admitted, `rateLimitedCount` 0). A connect past
  the cap is now answered with HTTP 429, rejects with `E_RATE_LIMITED` on
  either client engine and counts in `rateLimitedCount`; the slot is freed
  when the session ends however it ends. Each session on a pooled wasm
  connection takes its own slot, as each native session does.

- A native client keeps the server's close code and reason when the server
  closes the session as soon as it is established, e.g. `session.close({
  code: 401, reason: "nope" })` inside a wasm server's `onSession`. The addon
  dropped the session's handle when the session ended before the connect
  callback took it, so `connect()` rejected with a bare `E_SESSION_CLOSED:
  session closed during connect`, and through `new WebTransport(url)` both
  `ready` and `closed` rejected with it. The connect now resolves and
  `closed` carries `{ code: 401, reason: "nope" }`, as in the other three
  client × server pairs. A close that reached JavaScript before the connect
  result also left `closed` pending forever; it now settles.

- A wasm client given `certHashBase64: ""` or `caPem: ""` (or `null`) no
  longer accepts any server certificate. Both read as omitted, so in a
  `dev-insecure` build the client fell back to accept-any, and a caller
  passing `process.env.PIN ?? ""` verified nothing; the W3C spelling of the
  same mistake, `serverCertificateHashes: []`, was already refused. A present
  `certHashBase64` or `caPem` must now be a non-empty string, otherwise
  `connectWasm`, `connectWasmUnified` and `createUnifiedClient` throw
  `E_INVALID_ARGUMENT` naming the key before dialing. Omitting both is
  unchanged.

- The shipped wasm build refuses `connectWasm` with neither a pin nor a CA
  with `E_TLS`, the code native gives for missing trust material. It threw a
  plain `Error` ("wt_new_endpoint failed: accept-any client path
  unavailable") with no `E_*` code.

- A native `createServer` keeps listening until `close()` even when the app
  holds no reference to the returned server. Only that object referenced the
  native handle, so once it was unreachable the garbage collector finalized
  the handle, the accept loop stopped and the port was released with no log
  or error; the Getting Started and README server samples, a module-level
  `const server = createServer(...)` nothing else touches, exited about 40 ms
  after printing their port. The handle is now held from a successful start
  until its native close settles, so `/portable` on native is covered too,
  and a closed server is collectable and lets the process exit as before.

- Two or more wasm stream writes parked on flow control at once no longer
  stall until `backpressureTimeoutMs`. A parked write retried after each
  endpoint pump, and its own retry pumped, so two parked writers woke each
  other through microtasks forever and starved the event loop of the
  packets that would have granted credit: two client streams each written
  256 KiB before the server accepted them both failed with
  `E_BACKPRESSURE_TIMEOUT`. A write that wrote nothing no longer wakes the
  other writers.

- A BYOB read pending on a native `WebTransport`'s `datagrams.readable`
  with `datagramsReadableType: "bytes"` settles `done` when the session
  ends, as a default read and wasm do. The readable closed without
  answering the pending read-into, so it never settled.

- A write on a native stream made right after its session's `close()`
  returns fails with `E_SESSION_CLOSED`, as on wasm. The native root
  `ServerSession` and `ClientSession` ended their streams only when `closed`
  settled, so a write in between resolved; that held for the Node streams,
  the `/portable` server's streams (opened and accepted) and the native
  `WebTransport` client's streams. `close()` now ends them before it
  returns.

- A wasm stream readable, and a wasm `datagrams.readable` with
  `datagramsReadableType: "bytes"`, serve every read waiting at once, default
  and BYOB. Bun pulls a byte stream once for several waiting reads, and the
  readable enqueued only on a pull, so the second concurrent `read()` waited
  forever. After serving a read the readable keeps serving while the queue
  shows a read took the chunk; a chunk nobody waited for waits in the queue
  and keeps its receive reservation until the next pull. Native had the same
  Bun limit; see the next entry.

- A native stream readable (server or client, direct or fed by the read
  group), and a native `datagrams.readable` with `datagramsReadableType:
  "bytes"`, serve every read waiting at once, default and BYOB, as wasm does.
  They read the addon only from `pull`, and Bun pulls a byte stream once for
  several waiting reads and never again after serving one, so the third
  concurrent default read, and the second BYOB or bytes-datagram read, waited
  until another read arrived. After each chunk a waiting read took they now
  read once more: at most one chunk per stream is read ahead of the reader.
  That chunk stays charged to `maxQueuedBytesGlobal` / `PerSession` /
  `PerStream` while it waits in the readable's queue (the addon keeps the
  reservation of a stream's last read until its next read, a STOP_SENDING or
  its release), so it counts toward the caps and shows in `queuedBytes`
  (a native client's `queuedBytes` now adds its stream budget to its
  datagram budget, as a server session's does; it used to report datagram
  bytes only); a cancel or the session's end discards it and releases the
  charge, on the native client too, which until 1.0.0 still served a chunk
  read ahead after the session ended. A FIN
  that arrives after the reader took the last byte now closes the readable
  before the session ends, as on wasm, so the next read ends cleanly instead
  of failing with `E_SESSION_CLOSED`. `docs/SPEC.md` ("Read-ahead") has the
  bound.

- A raw `WasmStream` op on the half a unidirectional stream does not have no
  longer kills the wasm engine. `stop()` on an outgoing uni stream, and
  `finish()`, `reset()` or `write()` on an incoming one, reached an assertion
  inside quinn-proto: the module trapped and every later call on that endpoint
  failed with `E_INTERNAL: endpoint registry unavailable`. The Rust core now
  asks only for the halves a stream has: `stop()`, `finish()` and `reset()` on
  a missing half are no-ops, and `write()` returns `-1` with
  `E_INVALID_ARGUMENT: stream has no send half`. Pausing an unknown stream
  handle no longer records it. The facade streams never made these calls.

- A native stream open that completes just as its session is closed rejects
  with `E_SESSION_CLOSED` instead of resolving with a stream that is already
  ended, whose first write then failed. A `waitUntilAvailable` open woken by a
  slot freed while `close()` ran could still be in the addon, and the open
  returned whatever the addon handed back. Every native open, client and
  server, Node and W3C streams, now re-checks the session after the addon
  answers; the stream it got is ended with the session. Wasm opens complete
  synchronously and were not affected.

- Native client datagram sends that wait for room in the session's send
  channel go out in the order they were called, and a send made while one
  waits goes behind it, as parked server sends do. They took their turn in
  the order the addon first ran their futures, so a burst of sends could
  arrive reordered (176 of 3000 with every send on the promise path). Waiting
  sends now join a per-session line at the call, and a place leaving the front
  wakes only the next one.

- A closed native client session gives its UDP socket back even while the
  application still holds its stream objects. Each native stream handle owns
  a quinn stream, which owns the connection, so a held stream kept the
  connection and the socket bound until it was garbage-collected. The session
  now disposes the native handles of the streams it handed out once its QUIC
  connection has closed (at most 5 s after the session ended, so nothing they
  drop reaches the wire ahead of the close).

- A wasm session whose unread datagrams fill `maxQueuedBytesPerSession`
  delivers all of them once the application reads, as native does. The facade
  queue was bounded by half the session budget, so a late reader of two
  1050-byte datagrams under a 2200-byte budget got one and the second read
  never came; the bound is now the budget itself (still at most 256 KiB).

- A wasm endpoint holds at most `maxSessions + maxHandshakesInFlight`
  connections in QUIC's closing period; past that the oldest is retired at
  once. The closing period was bounded by time only (three PTOs), so a burst
  of closes could hold any number of connections' QUIC state for that long.

- A wasm stream open with `waitUntilAvailable` counts its refusal once in
  `limitExceededCount`, as native does, instead of once per retry while it
  waits (34 for one 1.5 s wait). The engine takes a retry through a
  non-counting reservation (`wt_retry_open_stream`). The `streamsActive`
  difference METRICS.md described (wasm counting refused peer streams) was
  misattributed: neither engine counts a refused stream; native frees the slot
  of a stream it opened and the application dropped once that object is
  garbage-collected, wasm when the stream or session ends. The docs now say so.

- SPEC states that a client's `limits.maxDatagramSize` caps what it sends
  only: a larger inbound datagram is delivered on both engines, while a server
  drops one. The old wording ("both sides enforce maxDatagramSize") read as if
  clients dropped them too.

- The W3C facades (`WebTransport`, `WasmWebTransport`) convert `sendOrder` as
  WebIDL `long long` without `[EnforceRange]`, as the draft declares it: `"x"`
  is `0`, `1.5` is `1` and `2 ** 70` wraps to `0`, where both facades threw
  `TypeError` for the first two and kept the third unwrapped. A facade now
  passes only `waitUntilAvailable` on to its session, which refuses any other
  key (see the breaking entry on unknown option keys).

- A native error whose only detail is its code reads `E_SESSION_CLOSED`, not
  `E_SESSION_CLOSED: E_SESSION_CLOSED` (seen on a stream read racing a client
  idle timeout). The addon built `E_CODE: detail` even when the detail was the
  code; it now sends the bare code, as wasm does. `.code` was already right.

- `/portable` `createServer` refuses `tls.serverName` and a non-empty
  `tls.caPem` with `E_UNSUPPORTED_ARGUMENT`, as the root and wasm servers do,
  instead of `E_INVALID_ARGUMENT: unknown option`.

- `createServer()` with no options, or with options but no `tls`, throws
  `E_INVALID_ARGUMENT: options must be an object` / `tls must be an object` on
  the root, wasm and `/portable` entry points, as `null` already did, instead
  of a raw `TypeError` from reading `opts.tls`.

- `createWasmServer` refuses a positional `onSession` that is not a function
  with `E_INVALID_ARGUMENT: onSession must be a function` (`5` was accepted
  and failed on the first session), and every wasm endpoint refuses an
  `addr`/`peerAddr` that is not a socket address with `E_INVALID_ARGUMENT`
  instead of a plain `Error` ("wt_new_endpoint failed: invalid addr or
  peerAddr").

- `serveOverUdp` applies `createServer`'s port and host rule to `localPort` and
  `localAddress`: an integer in `0..65535` and an IP literal, anything else
  `E_INVALID_ARGUMENT` before it binds. It accepted `localPort: "0"` and
  `localAddress: "localhost"`, and `localPort: -1` failed with Bun's raw
  `TypeError`. One helper (`bind-host.ts`) now holds the port rule for every
  server entry point.

- `serveOverUdp` refuses a `certPem` without `keyPem` (or the reverse) with
  `E_INVALID_ARGUMENT: certPem and keyPem must both be set or both omitted`,
  as `createServer` does, before it binds. It used to generate a certificate
  and ignore the half it was given.

- Server `sendDatagram()` calls that wait for byte budget go out in the order
  they were called on native, as on wasm. Every native waiter woke on each
  release and raced for the budget, so five 500-byte sends parked behind a
  full 2200-byte budget arrived as `[3,2,4,1]` in nine runs of ten; and the
  waiting-bytes cap of `maxQueuedBytesPerSession` was checked when each send's
  future first ran rather than at the call, so it sometimes refused call 2
  instead of call 5. A send now takes its place in its session's line at the
  call; only the earliest still waiting takes budget, and a send made while
  others wait goes behind them. Wasm keeps the same order strictly too (a later
  smaller send could pass an earlier one that did not fit yet). Each waiting
  send now counts one `backpressureWaitCount` on both engines instead of one
  per failed retry, so the count no longer depends on wake-ups.

- A wasm server's `limits.idleTimeoutMs` ends a healthy session that has gone
  quiet, as a native server's does. The wasm server sent QUIC keep-alives on
  every connection, so only a dead path ever idled out: with a 1.5 s idle
  timeout a quiet session from either client engine stayed open past 20 s,
  where native closes it at 1.5 s with `3990` `E_SESSION_IDLE_TIMEOUT`. A wasm
  server now sends none, as SPEC documents for servers; clients still ping.

- A closed native client session gives its UDP socket back when it ends. Each
  `connect()` (and `new WebTransport()`) binds its own socket, and two holders
  kept it: the closing-connection list behind the 250 ms exit flush only
  dropped an entry on a later `close()` or flush, and never saw its close go
  out (quinn does not count a sent CONNECTION_CLOSE, so the check it used was
  always false), so 20 connect/close cycles left 20 sockets bound for the life
  of the process, through GC and server close; and the session's handle and
  request loops kept the connection until JavaScript garbage-collected the
  session. The list now retires each entry once the connect's endpoint has no
  open connection (or after 3.5 s), and the handle and loops let go of the
  connection when the session ends. The exit flush also returns as soon as the
  closes are out instead of always waiting its full 250 ms.

- A wasm server keeps a connection it closed in QUIC's closing period (three
  PTOs) instead of forgetting it at once, so a packet the peer sent before it
  saw the close is answered with the close again, not a stateless reset. A
  native client refused over `maxSessions` by a wasm server got `E_INTERNAL`
  "connection has been reset" in about one dial in five, because quinn keeps
  only the last error when it reads the close and the reset together; it now
  always gets `E_LIMIT_EXCEEDED`. Only the QUIC connection is kept; every
  budget and session slot is still released at the close.

- The stream options' `nativeHandle` (`BidiStreamOptions`, `SendStreamOptions`,
  `RecvStreamOptions`) is typed `unknown` instead of `any`, so no public
  declaration carries `any`. It is the addon's opaque handle, set only by this
  package.

- Native error messages no longer start with the host's N-API status
  (`GenericFailure, E_SESSION_CLOSED: …` is `E_SESSION_CLOSED: …`).
  `docs/SPEC.md` ("Semver rules") now says messages are not stable and only
  `.code` is, and that an `E_*` token inside a message (the wasm
  `E_PROTOCOL: …` detail) is text, not a code.

- `WasmWebTransport` keeps its engine session and its draining resolver in
  private fields: `wt.session` and `wt.resolveDraining` were reachable at run
  time (TypeScript-only `private`), so a caller could close the session behind
  the facade or settle `draining` early. The native facade never exposed
  either.

- `new WasmWebTransport(session, null)` builds a facade with no options, as
  `new WebTransport(session, null)` does on native; it threw a raw
  `TypeError`.

- The server TLS methods check their arguments the same way on both engines.
  A wrong type (`updateTls(undefined)`, `updateCert({ certPem: 5 })`,
  `replaceSniCerts("x")`, `removeSniCert(5)`, an SNI entry with a numeric
  `serverName`, ...) is `E_INVALID_ARGUMENT`: native reported several as
  `E_INTERNAL`, and wasm threw a raw `TypeError` or accepted some
  (`replaceSniCerts(undefined)`, `setUnknownSniPolicy(undefined)`,
  `updateTls({ unknownSniPolicy: 3 })`). Wasm `updateCert()` with half a pair
  is `E_INVALID_ARGUMENT` as on native (it was `E_TLS`), and wasm
  `createServer` / `updateTls()` refuse a server `tls.caPem` or
  `tls.serverName` with native's `E_UNSUPPORTED_ARGUMENT` (they were unknown
  keys).

- `connect()`, `exportTicketVault()`, `importTicketVault()`, `connectWasm`,
  `connectWasmUnified` and `createUnifiedClient` refuse an unknown key in a
  `serverCertificateHashes` entry (`unknown option
  "serverCertificateHashes[0].valueBase64"`), so the 0.3.0 pin shape no longer
  reaches the value check with its old field silently ignored. Every server
  entry point (root and wasm `createServer`, `serveOverUdp`, `/portable`
  `createServer`) refuses an `onSession` that is not a function and a `log`
  that is given and not a function with `E_INVALID_ARGUMENT: <path> must be a
  function`; they failed on the first session or event.

- `/portable` `createServer` refuses `tls.allowSelfSigned: true` beside
  `tls.certPem`/`tls.keyPem` with `E_INVALID_ARGUMENT` on both backends. Native
  accepted it and ignored the flag, though `docs/PARITY_MATRIX.md` said it was
  refused, and wasm served the PEM pair.

- `validateWasmWebTransportOptions(options)` applies the rule
  `new WasmWebTransport(session, options)` applies and takes
  `WasmWebTransportOptions`: it refuses a connect-time option
  (`congestionControl`, `allowPooling`, `requireUnreliable`,
  `serverCertificateHashes`) with the constructor's `E_INVALID_ARGUMENT`. It
  validated the connect-time surface, so it accepted options the constructor
  refuses. `connectWasm` validates the connect-time options.

- Wasm `createServer` refuses a `tls.validityDays` that is not an integer in
  `1..14` and a `tls.commonName` that is not a non-empty string with
  `E_INVALID_ARGUMENT` (`serveOverUdp` the same for `validityDays` and
  `commonName`); `365` and `-5` were clamped, `1.5` floored, `"x"` and
  `commonName: 5` passed through.

- `new WebTransport(url, options)` refuses a non-boolean
  `tls.insecureSkipVerify` with `E_INVALID_ARGUMENT`, as `connect()` does and
  `docs/SPEC.md` promised; `1` was read as `false`. It no longer validates
  `enable0Rtt`, which it never applied: the key is not part of
  `WebTransportClientOptions`, so it is ignored like any unknown key
  (`enable0Rtt` with `allowPooling` threw `E_UNSUPPORTED_ARGUMENT` for an option
  that had no effect).

- `close(info)` on `ServerSession`, `ClientSession`, `WasmSession`,
  `WasmServerSession`, the `/portable` session and `WebTransportLike` refuses a
  key other than `code` and `reason` with `E_INVALID_ARGUMENT: unknown close
  info key "<key>"`. The W3C spelling `close({ closeCode: 7 })` closed with
  code 0. The W3C facades still ignore unknown keys, as a W3C dictionary does,
  so `WebTransport.close({ code: 7 })` closes with 0; `docs/PARITY_MATRIX.md`
  says so.

- `/portable` `createServer` refuses a `backend` other than `"native"` or
  `"wasm"` with `E_INVALID_ARGUMENT`; `backend: "quic"` started a native server.

- `connectWasm`, `connectWasmUnified` and `createUnifiedClient({ kind: "wasm" })`
  refuse `rateLimits` with `E_INVALID_ARGUMENT: unknown option "rateLimits"`, as
  native `connect()` does. The key was validated, split the client pool, and had
  no effect: rate limits are server admission control on both engines.

- Server `sendDatagram()` calls waiting on backpressure are bounded on both
  engines: the payload bytes of one session's waiting sends stay within
  `maxQueuedBytesPerSession`, and a send that would take them past it (or a
  payload larger than that budget, which could never fit) rejects at once with
  `E_QUEUE_FULL` and counts no wait. Waiting sends were unbounded, each holding
  a copy of its payload (200,000 on wasm took about 700 MB). 0.3.0 never waited,
  so this is not a break from it.

- Every W3C facade error is named from the one `strictW3CErrors` mapping table
  on both engines and carries its `E_*` code. A wasm stream write after a peer
  stop-sending or after close and a wasm open over the own stream cap kept the
  name `WebTransportError` under strict; a stream open after close was
  `WebTransportError` on both engines; a native datagram write after close was
  not renamed and a wasm one was `InvalidStateError` even with strict off; and
  native `datagrams.createWritable()` on a closed transport threw a code-less
  `DOMException` instead of `E_SESSION_CLOSED`.

- Wasm stream readables are readable byte streams, as native ones and W3C
  receive streams are, so `getReader({ mode: "byob" })` works on them; it threw
  a `TypeError`. Default readers and backpressure are unchanged.

- Documented that right after `ready` a wasm session can still report
  `maxDatagramSize` 1161 for a few milliseconds, until QUIC path MTU discovery
  raises it, while native has usually finished discovery by then; the docs
  claimed 1200 at once on both.

- A wasm server gives a session's `maxSessions` slot back when the session
  closes, as native does. A connection left without sessions lingers up to
  `handshakeTimeoutMs` before it closes, and it kept the slot all that time,
  so a full server refused new dials with `E_LIMIT_EXCEEDED` for about 10 s
  after a session closed. A connection carrying several sessions keeps its
  slot while any of them is open.

- A wasm server over its handshake rate answers the CONNECT with 429 after the
  QUIC handshake, as native does, and a wasm client reports a 429 as
  `E_RATE_LIMITED`, so a rate-limited connect rejects with `E_RATE_LIMITED`
  for every client and server engine pair. The wasm server refused the QUIC
  connection, which clients read as `E_LIMIT_EXCEEDED`, and a wasm client of a
  native server got `E_SESSION_CLOSED`. A wasm server also takes the
  `maxSessions` slot at the CONNECT, as native counts it, so a rate-limited
  dial no longer adds to `limitExceededCount`.

- A wasm server drops an inbound datagram larger than its `maxDatagramSize`
  and counts it in `datagramsDropped`, the new wasm `datagramsDroppedTooLarge`
  and the session's `getStats()` `droppedIncoming`, as native does. It
  delivered it.

- Bytes a peer sent before closing the session, with or without a FIN, on a
  receive stream the application was not reading (no read waiting) are
  discarded and the next read fails with `E_SESSION_CLOSED`, on both engines
  and both sides (`docs/SPEC.md`, session-end semantics); a stream being read
  as its session ends is read on to its end (see "A native stream being read
  as its session ends" above). A native client delivered them and
  the FIN, and so did a wasm client of a native server, while a wasm client of
  a wasm server and every server discarded them.

- A stream of an ended session fails every later write, read and writable
  `close()` with `E_SESSION_CLOSED` on both engines, with or without a read
  pending when the session ended. A native client stream with no read pending
  accepted the first write after the session ended and failed the next with
  `E_STREAM_RESET`, or with `E_STOP_SENDING` code 0 when the server had never
  accepted it; a wasm `writer.close()` resolved. The native root Node streams
  (`ClientSession` and `ServerSession` streams) follow the same rule, and bytes
  they had buffered but not delivered are discarded, as on the W3C surfaces.

- Every options container on every entry point must be a plain object, as
  native `limits` and `rateLimits` already had to be: the options object
  itself, `tls`, `limits`, `rateLimits` and `wasmOptions` on `/wasm`,
  `/portable` (both backends) and the native `createServer`/`connect()` `tls`.
  `null`, arrays, strings, numbers, `Map`s and functions are refused with
  `E_INVALID_ARGUMENT: <path> must be an object` instead of being read as
  omitted (or, for some `/wasm` options objects, failing with a raw
  `TypeError`). The W3C constructors keep their dictionary rules.

- A native server refuses a session over `maxSessions` by closing the
  connection with 3992 / `E_LIMIT_EXCEEDED` when its CONNECT arrives, as the
  wasm server does, instead of answering it with `200` first. With concurrent
  connects a refused client's `ready` could resolve before the close landed,
  so `connect()` did not always reject with `E_LIMIT_EXCEEDED` (seen as a
  rare "connected twice" in `cross-engine.test.ts`). Admission itself was
  never wrong: the server never held two sessions under `maxSessions: 1`.

- `InMemoryRelay` (`/wasm`) delivers each packet as a macrotask, as a real
  socket does, instead of a microtask. Two endpoints that kept answering each
  other starved every timer, so a timer-bounded wait could never fire and a
  test hung instead of failing (seen in `wasm-limits.test.ts` with sub-16 KiB
  QUIC windows, which the engine itself handles: that file passes with them
  over the new relay).

- A `/wasm` client with `enable0Rtt` and `shareProcess0RttTicketStore` and no
  certificate pin applies its own limits to QUIC: `idleTimeoutMs`, the stream
  limits and flow-control windows derived from `maxStreamsPerSession*` and the
  queued-byte budgets, `congestionControl` and `wtMaxSessions`. It shared one
  process-wide QUIC config that kept quinn's defaults (100 streams, its
  windows, a 30 s idle timeout, default congestion control). Only the TLS
  config, which 0-RTT resumption needs, is still shared.

- A native stream open with no stream credit from the peer rejects at once
  with `E_LIMIT_EXCEEDED`, as wasm and the W3C draft do. It waited for the
  credit with no bound and held every later open of the session behind it,
  `waitUntilAvailable` included, which waited past `backpressureTimeoutMs`.
  With `waitUntilAvailable: true` the open now retries until
  `backpressureTimeoutMs` (`E_BACKPRESSURE_TIMEOUT`) or the session's end
  (`E_SESSION_CLOSED`), on both engines and from both sides.

- Contributor builds: `bun run build:native` and `crates/wasm/build-wasm.sh`
  recompile the addon and wasm crates on every build when the cargo target
  dir lies outside the checkout (`build.target-dir`, `CARGO_TARGET_DIR`).
  With a target dir shared between checkouts, cargo counted a checkout whose
  sources were older than another checkout's last build as up to date and
  handed it that checkout's addon or module, so tests ran against code that
  was not in the tree. A target dir inside the checkout keeps cargo's
  incremental build.

- `docs/OPERATIONS.md` ("Abandoned streams") and `docs/METRICS.md` say what
  happens to a wasm stream the application drops: it keeps its slot until the
  stream ends on the wire or its session closes, garbage collection releases
  nothing, and so wasm has no `streamsAbandoned`.

- `docs/METRICS.md` says what `sessionTasksActive` and `streamTasksActive`
  are on a wasm server: aliases of `sessionsActive` and `streamsActive`, since
  the wasm engine runs no tasks. They were documented as internal task counts
  on both engines.

- A wasm `getStats()` (client facade and `WasmServerSession`) reports
  `datagrams.droppedIncoming` as the inbound datagrams of that session dropped
  before the application read them, the drops `metricsSnapshot()` counts in
  `datagramsDropped`. Up to 1.0.0-rc.5 it was always 0, and so were
  `expiredIncoming`, `expiredOutgoing` and `lostOutgoing`, which the wasm
  engine cannot count: they are now absent, as W3C allows.

- A native bidirectional stream whose sending half was never written now gives
  its slot back when the peer stops that half after the receiving half was
  stopped locally or handed to a read sink, in either order, as on wasm. Only a
  read that saw the peer end the receiving half started the watch for the
  peer's STOP_SENDING, so such a stream held its slot until the session closed
  (or, on the root API, until garbage collection). The watch is now a small
  task without a write queue (about 0.3 KB instead of about 4.6 KB per idle
  stream), and a read that finds the session closed no longer starts one.

- A native peer bidirectional stream refused over a stream cap or the
  stream-open rate now gets STOP_SENDING with WebTransport application code 0
  on its receive half, as its reset half already did and as the wasm server
  sends. The native server and client dropped that half instead, so quinn sent
  STOP_SENDING with raw QUIC code 0, which a browser peer may not read as a
  WebTransport code; the native client's uni refusal did the same.

- `createUnifiedClient({ kind: "wasm", ... })` accepts `caPem`. Its args
  type listed every `WasmConnectOptions` field but that one, so CA-root
  trust was reachable through `connectWasm` and refused here as an unknown
  option; the args now extend `WasmConnectOptions`, so the two cannot drift.

- `nativeToWebTransportLike()` now returns a `getStats()`, as
  `wasmToWebTransportLike()` always did and as `WebTransportLike` documents
  for both adapters; it reads the native facade's `getStats()` and always
  fills `bytesSent`, `bytesReceived`, `packetsSent` and `packetsReceived`.

- A native server session's `metricsSnapshot()` read all zeros once the
  session had closed, because the handle looked its counters up in the
  session registry after the session had stopped accepting work. The handle now keeps
  its own counter block (the atomics only, not the registry entry), so
  `datagramsIn`, `datagramsOut` and `streamsAbandoned` keep their final
  values after close, as on wasm and on native client sessions.

- Safari on macOS 26 can open streams against the wasm server. The server
  allows two sessions per connection by default, which makes that Safari run
  WebTransport session flow control with no initial credit, and the engine
  never granted any, so `createBidirectionalStream()` and
  `createUnidirectionalStream()` never resolved. The engine now grants credit
  by capsule when a session is established (a stream window of
  `maxStreamsPerSession*`, raised as streams finish) and honours the limits a peer
  sends: `E_LIMIT_EXCEEDED` when a stream limit is reached, the usual
  backpressure when the data limit is, and `WT_FLOW_CONTROL_ERROR` on the
  session for a peer that lowers a limit.
- A wasm client opening a second session honours a session count the server
  announces only on the draft-13 `SETTINGS_WT_MAX_SESSIONS` codepoint.
- A second HTTP/3 SETTINGS frame from a wasm peer is ignored instead of
  replacing the first.
- A wasm stream stopped with `stopSending` is no longer read again afterwards.
  It could be released twice and deliver an empty final chunk for a stream
  already gone.
- A native session reports the peer's close code and reason when the peer
  closes its QUIC connection right behind the close capsule, as Firefox does.
  The connection close could be reported first and the session then ended with
  the transport's code, `256`, and no reason.
  This also covers a CONNECT stream queued for registration when the
  connection ends. Repeated local drain or GOAWAY calls preserve delivery of
  the first session close with its original application code and reason.
  Its three-second flush deadline includes time spent waiting on earlier
  writes. Simultaneous local and peer shutdown release the tracked connection.
  Closing from the server’s session-accepted callback delivers the application
  code and reason to the peer and completes the server’s closed notification.
- The W3C facade's `datagrams.maxDatagramSize` reports the configured
  `limits.maxDatagramSize` (lowered to the QUIC path maximum) instead of the
  raw path maximum, which read 1413 on loopback against a 1200 default and
  ignored a configured cap. A write larger than it is now discarded and the
  write resolves, as the W3C write algorithm specifies; it used to reject and
  leave `datagrams.writable` errored for every later write (native), or
  reject with `E_LIMIT_EXCEEDED` (wasm). Session-level `sendDatagram()` still
  rejects oversize payloads.
- `/portable` `createServer({ wasmOptions })` is honored. The option was typed
  and documented as forwarded to the wasm W3C facade but never read, so
  `strictW3CErrors` and the other facade options silently did nothing. Each
  wasm server session is now built with them, and invalid values fail
  `createServer` with `E_INVALID_ARGUMENT`. Native still ignores them.
- `createServer()` failures and the server TLS methods (`updateCert`,
  `updateTls`, `replaceSniCerts`, `upsertSniCert`, `removeSniCert`,
  `setUnknownSniPolicy`, `tlsSnapshot`) now throw or reject a
  `WebTransportError` with the stable `code`. They threw the raw Node-API
  error (`code: "GenericFailure"`, the `E_*` only inside the message). A
  missing or invalid `port` is now `E_INVALID_ARGUMENT` before the addon is
  reached (it was a "Failed to convert napi value" error, `-1` was accepted
  and `70000` was clamped to 65535), and an unknown `unknownSniPolicy` is
  `E_INVALID_ARGUMENT` rather than `E_INTERNAL`.
- `connect()` now rejects certificate failures with `E_TLS`, as documented.
  An untrusted issuer, a certificate not valid for the requested name, and a
  server with no certificate for the requested server name (its TLS alert)
  used to surface as `E_INTERNAL`. The native client now recognizes the QUIC
  `CRYPTO_ERROR` range that every TLS handshake failure ends in, on the
  dedicated and the pooled connect path alike.
- Native streams now report the peer's application error code. A peer
  `RESET_STREAM` or `STOP_SENDING` failed the receiving side with
  `streamErrorCode: null`, because the code was dropped where the transport
  error became an `E_*` string; wasm already reported it. Client Node streams,
  the `WebTransport` facade's streams and the server's streams now carry it on
  `WebTransportError.streamErrorCode`, and the message reads
  `E_STREAM_RESET: stream reset by peer (code N)` /
  `E_STOP_SENDING: stream stopped by peer (code N)` on both backends (the
  `E_*` prefix and `.code` are unchanged). A native sink's `reset` record also
  carried the on-wire HTTP/3 value (clamped to `4294967295`) instead of the
  peer's code; it now carries the code.
- The wasm manager's `metricsSnapshot()` reported 0 for `rateLimitedCount`,
  `limitExceededCount`, `sniCertSelections`, `defaultCertSelections` and
  `unknownSniRejectedCount`: it read keys the governor snapshot does not have,
  and the wasm governor counted no cap refusals at all. `rateLimitedCount` is
  now the sum of the handshake, stream-open and datagram-ingress rate-limit
  counters, `limitExceededCount` counts refusals at `maxHandshakesInFlight`,
  `maxSessions` and the stream caps (also exposed as the governor snapshot's
  `limitExceededCount`), and the SNI counters come from the TLS resolver.
- `build:wasm:dist` (also run by `prepublishOnly`) exited 0 with a broken
  artifact when only a versioned Homebrew LLVM (`llvm@NN`) was installed: the
  system `ar` archived ring's wasm32 objects without a symbol index, so the
  module imported 44 ring symbols from `env` and failed to load. The script
  now finds `llvm@NN` (newest first) or a wasm32-capable `clang` on PATH with
  a matching `llvm-ar`, fails with the unresolved symbol names when the module
  still imports `env`, and reads the cargo target directory from
  `cargo metadata`, so `CARGO_TARGET_DIR` and `.cargo/config.toml`
  `build.target-dir` no longer break it.
- `loadWasmModule()` from `webtransport-bun/wasm` said "prebuilt wasm module
  not found" for every load failure, including a present but broken
  `wasm-dist` artifact (for example glue that still imports `env` because
  ring's C code was not built for wasm32). The error now includes the
  underlying load error, so `Cannot find package 'env'` is visible.
- `handshakeTimeoutMs` now bounds the whole server-side handshake. It used to
  start only after the CONNECT request had been read, so a handshake that
  stalled in QUIC or TLS (one replayed client Initial is enough) held its
  `maxHandshakesInFlight` slot until the idle timeout; a few hundred such
  packets could refuse every new client for a minute. One budget now runs from
  the connection's first Initial to the answer to its CONNECT request; a
  handshake that runs out is dropped, gives its slot back, is counted in
  `limitExceededCount` and is logged at debug level. The per-IP handshake
  bucket is still charged after the handshake, against the validated address
  (`SECURITY.md`).
- The `handshakeLatency` histogram (`webtransport_handshake_latency_seconds`)
  timed only the CONNECT response write, a few microseconds. It now measures
  what `docs/METRICS.md` says: from the connection's first Initial to its
  CONNECT request being accepted. Expect values of a few round trips;
  dashboards and the p99 alert built on the old numbers read differently.
- `bun run bench:handshake` made 50 handshakes from one address against the
  default per-IP burst of 40, logged the `E_RATE_LIMITED` failures and still
  printed PASS. Its server now opens the handshake rate limits, and any failed
  sample fails the run.
- Bidirectional streams no longer stall when both directions are busy. One
  byte budget served both directions, so writes queued faster than the peer
  drained them filled it, the receive side could not reserve, and both peers
  failed with `E_BACKPRESSURE_TIMEOUT` (a 1 MiB echo in 16 KiB writes stalled
  at about 55 KB at default limits; with 16 busy streams the shared session
  budget deadlocked the same way). Stream sends and receives now draw on
  separate halves of the global and per-session caps, and each direction of a
  stream gets the whole per-stream cap. Datagrams keep the full caps. In
  same-host measurements this fixed every stall case and cost no throughput
  (16 uni streams × 64 MiB: 1.27 vs 1.22 Gbps).
- `connect()` could reject with a plain `Error` ("handle not found in
  registry") when the session closed, for example a server at `maxSessions`
  closing it, between the native connect and the JavaScript hand-off. It now
  rejects with the close's own code (`E_LIMIT_EXCEEDED` for that case) or
  `E_SESSION_CLOSED`.
- A client that called `session.close()` and then `process.exit()` killed the
  addon's client thread before the close was sent, leaving its sessions open
  on the server until the idle timeout (60 s by default). The process now
  waits, at most 250 ms, for those closes to go out.
- A single stream write larger than `maxQueuedBytesPerStream` (or the session
  or global budget) waited on a reservation that could never succeed and failed
  with `E_BACKPRESSURE_TIMEOUT`. It is now queued in budget-sized pieces, each
  waiting for headroom like any other write.
- A client given `serverName` dialed the `serverName` instead of the URL host
  whenever that host was a name or a bracketed IPv6 literal, so
  `connect("https://localhost:4433", { tls: { serverName } })` and
  `https://[::1]:4433` failed DNS lookup. The dial now always targets the URL
  host and `serverName` only sets TLS SNI.
- Clients bind their endpoint in the destination's address family, so an
  ephemeral port draw can no longer take a port a local IPv4 socket already
  owns.
- The platform trust store is read once per process instead of once per
  `WebTransport` connect.
- A clean connection end no longer discards datagrams still queued for the
  application.
- A receive batch that consumed a `RESET_STREAM` latches it, so batching can
  no longer downgrade a reset to a clean EOF.
- Hot async Node-API calls resolve an error string instead of rejecting. Under
  Bun, a rejection leaked a strong self-reference on its handle.
- The client session handle implements the promise-free datagram send, so the
  fast path is live on clients too.

- A wasm session that closed itself reported `reason: undefined` from `closed`; the
  caller's close reason is now retained locally, matching native.
- A server-initiated close reached a browser as a bare QUIC `CONNECTION_CLOSE`,
  so Chromium reported only "Connection lost" with no code or reason. Both
  backends now send the close capsule, and the Chromium interop specs assert the
  real code and reason instead of tolerating the loss.
- Reading a peer's close took the code from `closed()`, which reports the QUIC
  connection's fate — `H3_NO_ERROR` once a close capsule has been handled — and
  so lost the session's real close code. The code and reason are now taken from
  the session operation that carries them.
- **Release blockers from the 2026-12 audit.** A malformed QPACK encoder-stream
  instruction could abort the wasm instance on 32-bit targets (length
  arithmetic is now checked). wasm connections closed by the handshake deadline
  or a protocol error were never reclaimed and kept re-emitting
  `ConnectionClosed`; they are now reaped and quinn is told they drained. A
  native server session whose application never read its datagrams was never
  released after the peer disconnected; unread datagrams are now dropped (and
  counted) when the queue is full, so the session can end.
- wasm capsule parsing is linear: a payload of many tiny capsules no longer costs
  quadratic time, and a DATA frame handles at most 1,024 capsules.
- The wasm engine no longer drives every connection for each UDP datagram quinn
  cannot attribute to one.
- wasm stream headers and protocol bytes blocked by the send window are queued
  instead of dropped under send backpressure.
- A wasm session that has closed no longer accepts operations, and its CONNECT
  stream state is retired when the session ends, so the stream credit returns
  and it no longer counts against admission caps.
- The wasm manager keys stream-to-session accounting by connection and session,
  so one client closing session 0 can no longer zero another connection's
  stream accounting.
- The read sink does its frame-length arithmetic in `u64` with a checked add (a
  peer-supplied length could wrap to a zero or tiny frame) and releases its
  `SharedArrayBuffer` reference on every way a sink ends.
- Server stream admission takes an atomic reservation before opening, so the
  stream caps cannot be overshot under concurrency.
- wasm ticket-store host operations always settle and cleanup errors no longer
  mask the original, so a failed open or aborted transaction cannot hang
  `connect()`.

## [0.3.0](https://github.com/vmeansdev/webtransport-bun/compare/v0.2.4...v0.3.0) - 2026-03-08

### Changed

- Bumped the published package and native addon metadata to `0.3.0` for the first release-candidate cut.
- Status, CI, release, and publish documentation now describe the `0.3.0` RC process and examples consistently.

## [0.2.4](https://github.com/vmeansdev/webtransport-bun/compare/v0.2.3...v0.2.4) - 2026-03-05

### Fixed

- `waitUntilAvailable` server-side stream opens now use native capacity signaling (`waitBidiCapacity`/`waitUniCapacity`) instead of JS-only polling, reducing wake latency and avoiding unnecessary retry loops under stream-pressure.
- Native server session limits are now scoped per session/server instance, fixing cross-server limit leakage where the first server's limits could affect subsequent servers in the same process.

### Added

- Regression coverage for native `waitUntilAvailable` signaling paths on server sessions.
- Multi-server regression coverage that verifies per-server datagram limits remain isolated.

### Changed

- Documentation consistency refresh for `0.2.4` status and CI gate descriptions.

## [0.2.3](https://github.com/vmeansdev/webtransport-bun/compare/v0.2.2...v0.2.3) - 2026-03-03

### Fixed

- Eliminated a server-side close propagation race that could surface client-initiated closes as `code: 0, reason: ""` instead of the client-provided close info.
- Hardened native session and stream paths to return explicit, stable `E_*` diagnostics across additional error branches.
- Improved TypeScript-side propagation of non-close errors vs session-close EOF semantics for incoming iterators and stream wrappers.

### Added

- Chromium interop regression coverage that asserts browser-initiated close `code`/`reason` is observable on the server side.
- Additional regression coverage for reset/stopSending-related error mapping and CA PEM TLS validation edge cases.
- Internal tests for native addon loader diagnostics and connect-time race handling.
- Echo playground close-code/reason demo controls and server-side close logging showcase.

### Changed

- NPM/package docs and metadata now consistently describe runtime support as Bun + Node + Deno.
- Release/publish guidance updated with cross-runtime install/import smoke checks and updated `0.2.3` examples.

## [0.2.2](https://github.com/vmeansdev/webtransport-bun/compare/v0.2.1...v0.2.2) - 2026-03-02

### Fixed

- `session.closed` now consistently propagates close `code` and `reason` from client-initiated close events to both client and server session surfaces.
- Close info mapping now normalizes unset values to deterministic defaults (`code: 0`, `reason: ""`) for stable consumer behavior.

### Added

- Regression coverage for client-initiated close propagation to `serverSession.closed` with bounded-time assertions.

## [0.2.1](https://github.com/vmeansdev/webtransport-bun/compare/v0.2.0...v0.2.1) - 2026-03-01

### Changed

- Release and publish workflows now build package `dist/` explicitly before tarball verification and npm publish, preventing missing runtime artifacts when scripts are ignored during publish.
- GitHub release artifacts now include a packaged npm `.tgz` in addition to native prebuilds and evidence files.
- README install guidance now documents npm package contents (`dist/`, `prebuilds/`) and clarifies that GitHub source archives are not equivalent to published package outputs.

### Documentation

- CI and release docs now include branch protection policy details and checked-in ruleset payload guidance for protecting `main` from direct pushes.

## [0.2.0](https://github.com/vmeansdev/webtransport-bun/compare/v0.1.0...v0.2.0) - 2026-02-25

### Added

- Browser-shaped `WebTransport` facade parity coverage and option support, including `congestionControl`, `datagramsReadableType`, `supportsReliableOnly`, and `getStats()` mapping.
- Datagram facade enhancements: duplex shape (`readable`/`writable`), `createWritable(...)`, `maxDatagramSize`, and BYOB-readable support for `datagramsReadableType: "bytes"`.
- Stream option acceptance and deterministic scheduling for `sendOrder`/`sendGroup` on datagram and stream write paths.
- Endpoint pooling behavior for compatible client connects (`allowPooling`) with explicit compatibility-key semantics.
- Runtime error-path coverage for `E_RATE_LIMITED`, `E_SESSION_IDLE_TIMEOUT`, and `E_STOP_SENDING`.
- Observability additions: latency histograms, Prometheus SLO alert surfaces, and backpressure-timeout counters.
- CI and release hardening workflows, including dedicated parity CI, rollback drill safeguards, and expanded interop evidence collection.

### Changed

- W3C parity lifecycle semantics to align closure and termination behavior for facade streams and iterators.
- Server incoming stream surface for tighter W3C alignment.
- TLS handling for deterministic client handshake behavior (SNI normalization and CA PEM validation).
- Test strategy to enforce bounded waits and reduce nondeterministic hangs in CI.

### Fixed

- TypeScript facade stream typings and DOM-specific typecheck issues in CI.
- Interop script execution for Playwright-based runs.
- Metrics timing and race-related CI flakes in parity/backpressure/fairness/drain/adversarial suites.
- Client connect path clippy issues and assorted CI regressions.
- Server startup now fails fast during `createServer(...)` when endpoint initialization/bind fails, returning `E_INTERNAL` immediately instead of surfacing as downstream timeout behavior.
- `maxSessions` overflow handling now rejects excess connects with stable `E_LIMIT_EXCEEDED` signaling, making limit-boundary behavior deterministic for clients and CI.
- Test harness port allocation is now collision-resistant per process/range to reduce nondeterministic bind flakes in parallel CI runs.

### Documentation

- Refreshed and expanded `README.md`, `docs/SPEC.md`, `docs/PARITY_MATRIX.md`, `docs/TESTPLAN.md`, `docs/CI.md`, and related operational docs to reflect parity and hardening status.

## [0.1.0](https://github.com/vmeansdev/webtransport-bun/releases/tag/v0.1.0) - 2026-02-04

### Added

- Initial public beta release of `@webtransport-bun/webtransport`.
- Bun in-process WebTransport server/client powered by Rust `wtransport` via `napi-rs`.
- Datagram and stream APIs with production-focused limits, abuse controls, and CI coverage.
