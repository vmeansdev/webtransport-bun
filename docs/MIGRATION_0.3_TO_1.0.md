# Migrating from 0.3.x to 1.0

0.3.0 is the last published release before 1.0. Only the root entry point
(`@webtransport-bun/webtransport`) existed then; `/wasm`, `/portable` and
`/sink-reader` are new and cannot break 0.3.x code. The full list, with the
reason for each change, is in
[`CHANGELOG.md`](../CHANGELOG.md) under "Changed (breaking from 0.3.0)".

Work down the list. It is ordered by how likely an application is to hit
each item: the first ones affect almost every upgrade, the last ones only
specific setups.

## Checklist

- [ ] **Upgrade Bun to 1.3.14 or newer.** `engines.bun` is `>=1.3.14`.
- [ ] **Fix options the validator now refuses.** Run your startup path once:
  `createServer`, `connect` and the TLS methods throw `E_INVALID_ARGUMENT`
  naming any unknown key, a non-boolean flag, or a `limits`/`rateLimits` value
  that is `null`, non-finite, negative, fractional, below its floor or above
  its ceiling (`docs/SPEC.md`, "Accepted limit ranges"), and any option set
  to `null` (`<path> must not be null`): leave the key out instead, as 0.3.0
  read `host: null` as `0.0.0.0` and a `null` `tls.serverName` or `tls.caPem`
  as omitted. A client `tls.serverName` must be a DNS host name (not an IP
  literal and without a port: it is the SNI only, and the client dials the
  URL host), a
  `tls.caPem` a non-empty string or `Uint8Array`, and `tls.caPem` cannot be
  combined with `insecureSkipVerify: true`. `new WebTransport()` takes only a boolean
  `strictW3CErrors`, an options argument that is a plain object (or
  `undefined`/`null`) and a `tls` that is a plain object. In 0.3.0 these were ignored or
  silently defaulted, so the fix may change effective settings.
  The session stream opens (`ClientSession` and `ServerSession`
  `createBidirectionalStream`/`createUnidirectionalStream`) take only
  `waitUntilAvailable`: drop a `sendOrder` or `sendGroup` passed there, which
  0.3.0 ignored (send ordering is a `WebTransport` facade feature).
- [ ] **Use an IP address for the server `host`.** `"localhost"` and other
  names throw; 0.3.0 bound `0.0.0.0` for them. Use `"127.0.0.1"`, `"::1"`,
  `"0.0.0.0"` or `"::"`.
- [ ] **Treat incoming datagrams as `Uint8Array`.** They are no longer
  `Buffer`s. Replace `d.toString("utf8")` with
  `new TextDecoder().decode(d)` or wrap with
  `Buffer.from(d.buffer, d.byteOffset, d.byteLength)`.
- [ ] **Send bytes, not strings.** Stream writes on the `WebTransport` facade
  and `sendDatagram` reject a string with `TypeError`; encode it first.
- [ ] **Give `ErrorCode` switches a `default` branch.** The union gained
  `E_INVALID_ARGUMENT`, `E_UNSUPPORTED_ARGUMENT`, `E_SERVER_CLOSING` and the
  experimental `E_SINK_*` codes, and may gain more in minor releases.
- [ ] **Match error codes, not messages, and update the ones that moved.**
  Stream errors are now `WebTransportError`s with `.code`. Codes that changed:
  admission refusals on `connect()` (`E_LIMIT_EXCEEDED`, was `E_INTERNAL`),
  a `connect()` the server closes during the handshake (`E_SESSION_CLOSED`,
  was `E_INTERNAL`),
  writes on a failed stream (`E_SESSION_CLOSED` / `E_STREAM_RESET`, was
  `E_INTERNAL`), idle timeout on facade incoming streams
  (`E_SESSION_IDLE_TIMEOUT`, was `E_INTERNAL`), and the TLS refusals listed in
  the changelog entry "TLS refusals have specific codes".
- [ ] **Match the new server shutdown close.** Sessions ended by
  `server.close()` report code `3993`, reason `E_SERVER_CLOSING` (was `0` /
  `"server closing"`).
- [ ] **Catch what must not end a session inside `onSession`.** A callback
  that throws or rejects now closes its session (code `0`, reason
  `E_INTERNAL`); 0.3.0 left it open. Its `log` event still starts
  `E_INTERNAL: onSession callback`, and without a `log` it is printed with
  `console.error`.
- [ ] **Handle `closed` rejecting on the facade.** `new WebTransport(url).closed`
  rejects when the connection fails to establish; add a `catch`.
- [ ] **Re-check `updateTls()` calls.** It is a patch now: omitted fields keep
  their current value. Pass `sni: []` where you relied on it clearing the SNI
  map, `unknownSniPolicy: "reject"` where you relied on the reset.
- [ ] **Convert certificate pins.** `connect()` takes
  `serverCertificateHashes: [{ algorithm: "sha-256", value: bytes }]`;
  replace `valueBase64: s` with `value: Buffer.from(s, "base64")`.
- [ ] **Stop writing to `DEFAULT_LIMITS` / `DEFAULT_RATE_LIMITS`.** They are
  frozen. Spread them into your own object.
- [ ] **Check the client limits you never set.** The client now applies
  `idleTimeoutMs` (60 s), keep-alive and the per-session stream caps (200
  each direction). Raise `maxStreamsPerSessionBidi`/`Uni` if a client opens
  more streams at once, or pass `waitUntilAvailable: true`.
- [ ] **Validate `close()` and stream error codes.** Codes must be integers in
  `0..2^32-1` and close reasons at most 1024 UTF-8 bytes. A session's
  `close(info)` takes only `code` and `reason`; pass `{ code }`, not the
  `WebTransport` facade's `{ closeCode }`.
- [ ] **Drop the server `tls.caPem` and `tls.serverName`.** The server refuses
  both with `E_UNSUPPORTED_ARGUMENT`, and `ServerOptions.tls` is now typed
  `ServerTlsOptions`, which has neither. Give every `certPem` its `keyPem`: a
  half pair is refused instead of falling back to a generated certificate.
- [ ] **Update mocks and wrappers of the exported interfaces.**
  `ServerSession`, `ClientSession` and `WebTransportServer` gained required
  members; `new WebTransport()` has separate URL and session overloads, and a
  wrapped session refuses connect-time options. Code that used `__TESTING__`,
  the `_`-prefixed facade methods or `LogEvent.data` must stop: they are no
  longer declared.
- [ ] **Re-test stream teardown paths.** A write over the byte budget now
  waits instead of failing at once with `E_QUEUE_FULL`, and fails with
  `E_BACKPRESSURE_TIMEOUT` only after `backpressureTimeoutMs` without
  progress (on native, a 16 KiB step or the write's rest), so drop retry
  loops around `E_QUEUE_FULL` on stream writes. A failed write now destroys the Node
  stream, `reset()` is immediate, unread bytes are discarded when a session
  ends, and the facade's bidirectional halves fail independently. A
  bidirectional Node stream destroyed before `end()` is reset with code 0
  (0.3.0 finished it), so the peer may lose bytes it had not read: call
  `end()` first. An outgoing unidirectional Node stream destroyed while
  writes are still buffered or in flight is reset with code 0 too (0.3.0
  finished it, and the peer usually read a clean end and none of the data):
  wait for `end()`'s callback before `destroy()`.
- [ ] **Create send groups with `createSendGroup()`.** `new
  WebTransportSendGroup()` throws `TypeError`.
- [ ] **Facade `sendOrder`.** A higher `sendOrder` is now sent first.
- [ ] **Rate limits for IPv6 clients.** Peers in one /64 share a budget.
- [ ] **Pooling.** With `allowPooling`, connects that differ in endpoint
  options no longer share an endpoint.
- [ ] **Capacity planning.** The native server runs two worker threads and
  buffers up to 256 KiB of inbound datagrams per connection
  (`docs/OPERATIONS.md`, "Transport defaults that changed for 1.0").
