# SECURITY.md

## Threat model
Public internet UDP service exposed on a port (commonly 443). Likely threats:
- Handshake floods / connection churn (CPU exhaustion)
- Session floods (memory exhaustion)
- Stream-open floods (state explosion)
- Slow-read / never-read (buffer bloat)
- Datagram bursts (event loop / JS callback storms)
- Malformed / adversarial traffic triggering panics

Canonical release truth: `docs/release-status.json`. This document defines the security controls that feed that manifest.

## Security principles
1. Safe defaults
- TLS verification enabled by default for client.
- `insecureSkipVerify` requires explicit `tls.insecureSkipVerify: true`; emits warning log when used. Dev only — never use in production. It cannot be combined with a non-empty `serverCertificateHashes`: the pair throws `E_INVALID_ARGUMENT`, because skipping verification would drop the pin and let a wrong certificate connect. Pin or skip, not both.
- The root `createServer()` refuses to invent a certificate in production. With an
  empty `tls.certPem` or `tls.keyPem` it serves a freshly generated self-signed
  certificate (SANs `localhost`, `127.0.0.1`, `::1`, valid 14 days, a new key every
  start) so local development works without a PEM pair; when `NODE_ENV=production`
  it throws `E_TLS` instead, unless `tls.allowSelfSigned: true` opts back in. Clients
  will not trust that certificate without `insecureSkipVerify` or a pinned
  `serverCertificateHashes` entry, and it cannot carry SNI entries. `/portable`
  never takes this path: it rejects an empty PEM pair on both backends unless the wasm
  backend's own `allowSelfSigned` is set.
- Native diagnostics are redacted by default (log payload/message/session metadata and panic details).
  `createServer({ debug: true, ... })` turns redaction off: log events then carry the full
  message plus `sessionId`, `peerIp` and `peerPort`. Use it only in trusted dev/debug
  environments, and treat its logs as containing client IP addresses.
- Client log events (`connect(url, { log })`) are redacted the same way by default:
  static text and a stable `E_*` code, with no server name, address, session id or
  error chain. `connect(url, { log, debug: true })` adds the full connect error, the
  server's `host:port` and the session's `sessionId`, `peerIp` and `peerPort`. Neither
  mode logs URL paths or queries, keys, tickets, certificate hashes or PEM material, or
  a close reason the peer chose.
2. Bounded resources
- All buffering is bounded and accounted for.
- There is always a cap that prevents unbounded memory growth.
3. Graceful shedding
- When overloaded, reject new handshakes/sessions/streams first.
- If a client is abusive, close that client before impacting others.

## Required controls (must ship enabled by default)
1. Timeouts
- handshakeTimeoutMs (default 10s): one budget per incoming connection, from
  its first Initial packet to the answer to its CONNECT request (QUIC + TLS +
  CONNECT together). A handshake that runs out is dropped, gives back its
  `maxHandshakesInFlight` slot and is counted in `limitExceededCount`.
- idleTimeoutMs (default 60s)
- backpressureTimeoutMs (default 5s)
2. Limits
- maxSessions, maxHandshakesInFlight
- max streams per session and global
- maxQueuedBytes global/per-session/per-stream
- maxDatagramSize cap
3. Rate limits per peer IP and per prefix
- Both engines limit handshake rates by address and prefix (/24 IPv4,
  /64 IPv6). Native also uses `handshakesBurst` and
  `handshakesBurstPerPrefix` to cap simultaneous sessions by address and
  prefix (defaults 40 and 100). Only native exposes that configurable
  prefix cap. WASM derives its prefix burst and refill rate by multiplying
  the per-address settings by eight. WASM rate-limit diagnostics and
  aggregate counters omit peer addresses and ports.
- Over-rate traffic is refused, not punished: a handshake is refused, a stream open is reset, and a datagram over the ingress rate, or one that does not fit the queued-byte budget, is dropped and counted in `datagramsDropped` (the rate case also in `rateLimitedCount`). The session survives, on both the native and wasm engines.
- The handshake token bucket and the per-IP / per-prefix session caps are
  charged once the QUIC and TLS handshake has finished and the CONNECT
  request has been read, and a refused peer gets HTTP 429 (`E_RATE_LIMITED`).
  They are not charged earlier on purpose: the server sends no QUIC Retry, so
  the source address of an Initial is unvalidated and spoofable, and charging
  it would let anyone drain a victim's budget.
- On the native engine the per-IP token buckets (handshake, stream open,
  datagram ingress) are keyed per IPv4 address and per IPv6 /64, because one
  IPv6 client can rotate through its whole /64 for free and would otherwise
  get a fresh budget for every connection. An IPv4-mapped IPv6 peer counts as
  its IPv4 address. Each table holds at most 65,536 entries (on top of the
  idle sweep); once full, new keys share one overflow bucket per server, so
  existing peers keep their budgets and memory stays bounded.
4. Connection churn protection
- maxHandshakesInFlight (default 200) caps handshakes in progress, counted
  from the first Initial packet, before any cryptographic work. Overflow is
  refused with QUIC CONNECTION_REFUSED.
- handshakeTimeoutMs bounds how long each of those slots can be held. This
  pair, not the per-IP buckets, is what bounds pre-handshake work: a source
  that sends Initials and never finishes (one packet each is enough) can keep
  the cap occupied, but each packet holds a slot for at most
  handshakeTimeoutMs. Lower handshakeTimeoutMs to shrink that window.
- Known limitation (the WASM server; the native server behaves the same, see
  above): the server does not issue QUIC Retry, so a spoofed-source Initial
  flood can still occupy `maxHandshakesInFlight` slots for up to
  `handshakeTimeoutMs` and delay legitimate handshakes. Memory stays bounded,
  because a handshake that fails or times out is reclaimed. A pressure-gated
  Retry (sent only while handshakes in flight are near the cap) is planned
  after 1.0.
- Per-IP and per-prefix limits prevent single-source exhaustion of sessions
5. Panic containment
- Rust panics must be caught at task boundaries where possible
- convert to E_INTERNAL and close affected session/server

## Recommended operational guidance
- Run behind a UDP-capable firewall with explicit allow rules.
- Monitor:
  - rateLimitedCount
  - limitExceededCount
  - datagramsDropped
  - queuedBytesGlobal
  - backpressureTimeoutCount
- If queuedBytesGlobal climbs and stays high (it sums separately capped
  receive and send counters; see the queued-bytes alert in docs/OPERATIONS.md):
  - decrease per-session limits
  - decrease stream highWaterMarks
  - shed stale datagrams in the application: there is no drop-policy option.
    Incoming datagrams are already dropped when the receive budget is full
    (`E_QUEUE_FULL`, counted in `datagramsDropped`); outgoing sends wait and
    then fail with `E_BACKPRESSURE_TIMEOUT`, so stop sending what is no longer
    useful rather than queueing it
  - scale horizontally

## Dependency policy
- Pin wtransport and quinn-proto (vendored forks that `cargo audit` cannot see; see docs/FORK_MAINTENANCE.md) and the transitive QUIC/H3 dependencies (see Cargo.lock).
- Monthly dependency update cadence; security patches applied promptly.
- Respond to CVEs quickly; publish security advisories if needed.

## Security reporting
- Report a vulnerability privately through GitHub private vulnerability
  reporting: open
  <https://github.com/vmeansdev/webtransport-bun/security/advisories/new>
  (the repository's Security tab, "Report a vulnerability"). Do not open a
  public issue or pull request for it.
- Include the affected version or commit, the runtime and platform, a minimal
  reproduction (or the packet or message sequence that triggers it), what you
  expect to happen, what happens, and the impact you believe it has.
- This project does not publish a separate security email address or a response
  time commitment; the advisory thread is the channel.

## CI scan triage and suppressions

Pull requests, integration pushes and release analyses must pass the CodeQL severity gate for both Rust and JavaScript/TypeScript. The jobs scan the complete checkout, including the maintained forks and fuzz targets. After CodeQL uploads its findings, the job reads its own local SARIF and fails on every security result scoring 7.0 or above unless it matches a current, source-specific false-positive review. Missing, malformed, incomplete or incremental analysis also fails. The release workflow separately requires successful Cargo audit and Trivy jobs. [CI workflow](.github/workflows/codeql.yml) · [Release workflow](.github/workflows/release.yml) · [GitHub severity definitions](https://docs.github.com/en/code-security/reference/code-scanning/sarif-files/sarif-support)

Each reviewed result is bound to its rule, numerical severity, path, source range, source file digest and data-flow locations. The N-API findings also depend on the exact native Cargo lockfile. A changed or additional finding requires review. GitHub alert dismissals do not grant an exception in CI. The release maintainer owns the following reviews, which expire at 00:00 UTC on **12 January 2027**. The freeze review must still disposition the findings for the exact release candidate. [Machine-readable dispositions](.github/codeql/reviewed-findings.json)

| Alert | Reviewed expression and justification |
|---|---|
| 49, 64–69 | The seven named `#[napi]` handle declarations use the pinned napi-rs implementation to recover their wrapped native object. The reported null value initializes an out-parameter. The generated wrapper checks the status of `napi_unwrap` before using the pointer returned for the heap-backed object. Each declaration has its own entry. |

Any suppression needs a justification, exact scope and a revisit date. Track temporarily accepted risk in an issue with an owner and target fix release. Broad rule or directory exclusions are prohibited.

## Environment variables affecting security posture
- `NODE_ENV=production`: the root `createServer()` rejects an empty `tls.certPem`/`tls.keyPem` with `E_TLS` instead of serving a generated self-signed certificate (see "Safe defaults"); `tls.allowSelfSigned: true` overrides it. This is the only place the library reads `NODE_ENV`.

## Environment variables affecting security diagnostics
- `WEBTRANSPORT_LOG_EXPECTED_CHANNEL_CLOSES=1`: enables logging of expected (non-error) channel close events, and of native callbacks not delivered because their JavaScript environment (a terminated worker) is closing. Useful for debugging teardown ordering, but may produce noisy logs in production. Does not affect security enforcement.
- `WEBTRANSPORT_SUPPRESS_INSECURE_SKIP_VERIFY_WARN=1`: suppresses the warning log emitted when `insecureSkipVerify` is used. Should only be set in CI/test environments.
- `WEBTRANSPORT_SUPPRESS_LOG_CALLBACK_WARN=1`: suppresses the `log callback failed` warning printed when your `log` callback throws. Does not affect security enforcement.
These variables control diagnostic verbosity only; they do not bypass rate limits, TLS verification, or resource caps.

## The C library
`libwebtransport` (docs/C_API.md) has the same engine and the same limits and rate limits, on by default. What differs:

- It reads no environment variable, so none of the variables above applies.
- A server without a certificate is an error. `self_signed` asks for a development certificate in so many words.
- `WT_TRUST_INSECURE` is its `insecureSkipVerify`, and pinned certificates follow the same rules as `serverCertificateHashes`.
- An early request says that it may be a replay (`wt_request_details.early_data`), and is shown before the handshake ends only with `WT_EARLY_DATA_IMMEDIATE`.
- A panic in the library becomes `WT_E_INTERNAL` and does not unwind into C. Memory safety across the boundary is the caller's part: the header says who owns what, Safe C can check it, and CI runs the C program under the address, leak, undefined-behaviour and thread sanitizers.

## Native 0-RTT / early data (anti-replay)

Off by default on both sides. A server opts in with `createServer({ enable0Rtt: true })`
and a client with `connect(url, { enable0Rtt: true })` (incompatible with
`allowPooling`). A resuming client's CONNECT can then arrive as TLS early data, which an
attacker who captured it can replay.

- **Session delivery is deferred by default.** A 0-RTT session reaches `onSession` only
  once the handshake is confirmed and the request is no longer replayable.
  `allowEarlySession: true` (which requires `enable0Rtt: true`) delivers it earlier; set it only when everything `onSession`
  does before `session.handshakeConfirmed` is true is strictly idempotent, and gate side
  effects on that flag.
- **Visibility.** Sessions report `has0Rtt` (early data was used), `accepted0Rtt` and
  `handshakeConfirmed`.
- **Tickets are per process.** Resumption state lives in memory; a restart or a request
  landing on another instance falls back to a full handshake. `exportTicketVault` /
  `importTicketVault` move tickets between client identities inside one process only.

## WASM 0-RTT / early data (anti-replay)

Opt-in via endpoint option `enable0Rtt` (default **false**). When enabled, the
wasm stack configures rustls/quinn-proto for TLS 1.3 early data:

- **Server:** `max_early_data_size = u32::MAX` (QUIC requirement) with a
  **stateful** session store (`InMemoryTicketStore`). Stateless ticketing is
  intentionally not used; rustls only accepts early data on the stateful path.
- **Client:** `enable_early_data = true` with the same style of ticket store so
  a later connect can offer 0-RTT when a ticket is present.
  It offers the newest ticket first, so after a server restart only the
  first reconnect falls back to 1-RTT: the restarted server's tickets are
  used from the second.

### What is protected
- **Ticket single-use (server):** presenting a stateful session ticket consumes
  it (`StoresServerSessions::take`). A naive replay of the same ticket against
  this process should fail resumption / early-data acceptance once the ticket
  is spent.
- **Transport-parameter / ALPN consistency:** quinn/rustls reject 0-RTT when
  resumed parameters are incompatible (covered by unit tests); the handshake
  falls back to 1-RTT.

### What is not protected
- **Application-data replay:** 0-RTT stream/datagram payloads can still be
  replayed by an on-path attacker to the original server within the ticket
  lifetime. Treat early application data as **at-most-once / replay-tolerant**
  only (same rule as HTTP early data). Do not put non-idempotent WT session
  setup or mutating RPCs solely in 0-RTT.
- **Cross-process / multi-instance anti-replay:** the in-memory store is
  per-endpoint process. Shared anti-replay across horizontally scaled wasm
  hosts (or durable JS-backed stores) is **not** implemented yet; a future JS
  ticket-store bridge must supply coordinated single-use semantics if required.
- **Disabled by default:** with `enable0Rtt: false`, early data is not offered
  or accepted even if residual tickets exist in a shared store.
- **CONNECT / app policy:** wait for 1-RTT (post-handshake) before non-idempotent
  WebTransport CONNECT or application RPCs unless an explicit, documented
  exception allows early data. Export `has0Rtt` / `accepted0Rtt` so hosts can
  gate sends. In-process anti-replay uses the Rust `InMemoryTicketStore::take`
  path. JS `TicketStoreHost` participates on the **hydrate/dump** path around
  connect/close (opaque process-local vault blobs keyed by server name); it is
  not on the rustls hot path. Durable IndexedDB / cross-process ticket
  serialization remains out of scope. Do not reuse a taken ticket.

## Known limitations
### Private key memory zeroing
Private key PEM strings are parsed into `PrivateKeyDer` and stored in standard Rust heap allocations which are not zeroed on deallocation. In a process crash (core dump, swap file), key material could theoretically be recoverable from process memory. This is consistent with most non-HSM TLS libraries. For deployments requiring HSM-level key protection, use external key management with TLS termination at a trusted proxy.
