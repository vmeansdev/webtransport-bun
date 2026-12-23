# OPERATIONS.md

## Running an in-process server (example)
A complete echo server (datagrams and bidi streams) with a dev-certificate
command is in [`GETTING_STARTED.md`](GETTING_STARTED.md#minimal-server-example).

Operational requirements:
- UDP port must be reachable from the internet (firewall rules).
- Certificates must be valid for the hostname used by clients/browsers.

Canonical release truth: `docs/release-status.json`. This page describes operational guidance for the current candidate surfaces.

## Private UDP preflight for distributed tests

Check the data path from the actual generator to the server's private address.
An SSH session proves access to the management port only. For each client,
check its route and source address. On the Linux server, check the return
route with `ip route get "$CLIENT"`, the ingress zone with
`firewall-cmd --get-zone-of-interface="$IFACE"` and the bound socket with
`ss -Hulnp "sport = :$PORT"`. Use the UDP port assigned by the OS to the
running test server. Confirm its PID and local address before admitting traffic.

If firewalld blocks the path and you administer the test machines, a
short-lived runtime rule can admit just the generator and test socket. Run the
following in a dedicated Bash subshell on the server. Set `ZONE` to the
verified ingress zone, `CLIENT` and `SERVER` to the approved private IPv4
addresses, and `PORT` to the verified UDP port. Pass the generator control
command as the subshell's arguments. This assumes one rule
owner per port and a workload shorter than 210 seconds.

```bash
set -eu
test "$#" -gt 0
rule="rule family=\"ipv4\" source address=\"$CLIENT/32\" destination address=\"$SERVER/32\" port port=\"$PORT\" protocol=\"udp\" accept"
fw() { sudo -n firewall-cmd --zone="$ZONE" "$@"; }
if fw --query-rich-rule="$rule"; then
  echo "Existing rule left untouched" >&2
  exit 1
else
  test "$?" -eq 1
fi
fw --add-rich-rule="$rule" --timeout=210
cleanup() {
  fw --remove-rich-rule="$rule" || exit 1
  if fw --query-rich-rule="$rule"; then exit 1; else test "$?" -eq 1; fi
}
trap cleanup EXIT
fw --query-rich-rule="$rule"
"$@"
```

For a causal check, use a temporary nonce echo listener and a fresh client
source port for each attempt. Verify refusal or timeout before admission,
a matching response from the bound peer during admission, then refusal or
timeout after cleanup. An established UDP flow can survive rule removal.
Repeat admission on the actual campaign port. Share that rule across the
main and overload clients using the same address pair and port. Keep the
port bound while the rule is active. Never open an ephemeral range or
make the test rule permanent.

A successful echo does not establish capacity. Send the workload directly
over UDP, then check the artifact's server-observed peer addresses, offered
traffic, deliveries, overload recovery and memory. Compare Linux UDP
`RcvbufErrors` before and after the run. Kernel packet counts and application
datagram counts are different units.

## Linux UDP receive capacity

On Linux the native server requests up to 4 MiB of `SO_RCVBUF` per UDP
socket to absorb brief scheduling delays. It respects `net.core.rmem_max`
and preserves larger existing defaults. If the limit cannot be read from
procfs or the hint is denied, the server uses the system default. Linux
reports twice the accepted request, up to 8 MiB including accounting
overhead. This is a kernel queue limit per socket, shared across sessions.
It does not preallocate that amount or change the application queue caps.
Monitor socket drops in `/proc/net/udp` and `/proc/net/udp6` alongside
process RSS. Sustained overload can still exhaust this queue.

## Recommended defaults
- Keep maxSessions conservative initially (e.g., 200–500) until tested.
- Keep per-session queued bytes low (<= 2 MiB).
- Prefer backpressure over drops. Streams always apply backpressure; datagrams are
  inherently lossy. A server whose session budget is full stops pulling them,
  and they wait in the transport's 256 KiB per-connection receive buffer,
  which drops its oldest past that; a datagram that reaches a full receive
  queue is dropped (`E_QUEUE_FULL`, counted in `datagramsDropped`) rather than
  stalling the session (docs/SPEC.md, "Receive overflow policy"). The
  buffer's drops are counted in `datagramsDropped` and
  `datagramsDroppedTransportBuffer` as they happen: a snapshot taken while a
  session is not reading already shows them.
- Sending side: a `sendDatagram()` resolves once the datagram is in the QUIC
  transport's datagram send buffer, not once it is on the wire. Sends faster
  than the congestion window lets out (an unpaced loop, or a peer slow to
  acknowledge, such as a WASM server sharing the sender's JavaScript thread)
  fill that buffer, and the transport then drops the oldest queued datagrams
  unsent, on both engines. A native client counts them in its session's
  `metricsSnapshot().datagramsDroppedOutgoing` (docs/METRICS.md); a native
  server and the WASM engine do not count them yet. Pace datagram sends when
  every one matters. This loss is not the UDP socket buffer: the datagrams
  never leave the transport.

## WASM footguns (multi-session / 0-RTT / QPACK)

- **Closing a session closes only that session.** Any session, the primary
  CONNECT included, ends with a `WT_CLOSE_SESSION` capsule and leaves the QUIC
  connection and its sibling sessions up (`SessionClosed`). Closing the primary connection before its CONNECT completes ends the
  connection. Cancelling or timing out a pending secondary CONNECT resets
  that CONNECT and releases its state while sibling sessions stay open. There is
  no public per-connection close: close each session, or the transport
  manager (`manager.close()`), which ends every connection on the endpoint.
- **Await WASM server shutdown before rebinding.** Closing settles active
  stream writes and FIN waiters, persists configured tickets and waits for
  the owned UDP transport. A Direct Sockets server allows up to one second
  for queued writes, including its closing packets, to drain. The transport
  close has a five-second deadline. A stalled close rejects with
  `E_BACKPRESSURE_TIMEOUT`; a socket-release failure reports `E_INTERNAL`.
  Ticket persistence keeps its own `handshakeTimeoutMs` deadline.
- **Queued-byte budgets are per session.** `maxQueuedBytesPerSession` is
  charged per WebTransport session, as on native, so a session that stops
  reading fills only its own budget: its streams wait and its server
  `sendDatagram` calls wait, while sibling sessions on the same QUIC
  connection keep receiving and sending. Its further datagrams wait in QUIC
  only while every session on the connection is full; while a sibling has
  room they are read, and dropped (and counted) if they do not fit
  (docs/SPEC.md, "Receive overflow policy").
  `maxQueuedBytesGlobal` bounds the sum over every session of the endpoint.
  Until 1.0.0 the budget was per QUIC connection and its sessions shared it.
- **Stream caps are per session.** `maxStreamsPerSessionBidi` and
  `maxStreamsPerSessionUni` count each WebTransport session's streams, the
  peer's and its own, as on native: a session at its cap has its next peer
  stream refused with code 0 and its next local open fail with
  `E_LIMIT_EXCEEDED`, while sibling sessions on the same QUIC connection open
  streams up to their own caps. `maxStreamsGlobal` bounds the sum. Until 1.0.0
  the caps were counted per QUIC connection and its sessions shared them.
- **`enable0Rtt`**: default false. Ticket stores are **per-endpoint** unless
  you set `shareProcess0RttTicketStore: true` (loopback / same-process resume
  only; the endpoints then share their TLS config, and each keeps its own
  limits, idle timeout and congestion control). `shareProcess0RttTicketStore:
  true` without `enable0Rtt: true` is refused with `E_INVALID_ARGUMENT` (until
  1.0.0 it was accepted and did nothing). Optional `ticketStore` (JS `TicketStoreHost`) hydrates opaque client
  tickets into the Rust store before connect. Manager `close()` auto-dumps when
  a store is configured; `dumpTicketsToHost(authority)` remains available for
  explicit dump after NST. Hosts: `MemoryTicketStoreHost`, `FileTicketStoreHost`
  (Bun/Node), `IndexedDBTicketStoreHost` (IWA/browser).
  The file host uses a private directory (0700) and tickets (0600) on POSIX.
  Writes create a temporary file exclusively and rename it into place.
  A name collision preserves both existing files. A write or rename failure
  closes the descriptor and attempts to remove only the temporary file
  created by that operation.

  The IndexedDB host rejects a blocked open so a later call can retry.
  The [IndexedDB open algorithm](https://www.w3.org/TR/IndexedDB-3/#open-a-database)
  can still deliver a connection after the blocking handles close. The host
  closes that abandoned connection immediately and retains the retry's cache.
  A version change closes the active connection and invalidates its cache.
  Failed transactions reject with their original error. A take deletes corrupt
  rows and returns no ticket.
- **`enableDynamicQpack`**: default off (SETTINGS capacity 0). Opt-in emits
  decoder-stream ICI/section-acks, applies peer ICI to encoder KRC, and may
  index outbound CONNECT/status; expect extra encoder/decoder-stream traffic.
  The encoder tracks up to 128 outstanding dynamic header sections per
  connection and uses literal headers when the tracking allowance is full.
  Peer section acknowledgements and stream cancellations release that state.
- **CONNECT admission (wasm)**: concurrent unlatched + active WT sessions are
  capped by `wtMaxSessions` / peer `SETTINGS_WT_MAX_SESSIONS`; over-cap
  CONNECTs get early RESET (no MiB HEADERS buffering). The handshake
  rate-limit bucket is charged once per connection, at its first CONNECT
  (answered 429 when over, as native); further CONNECTs on the same
  connection are not charged, and the stream-open bucket gates WT stream
  opens only. Size `wtMaxSessions` for CONNECT storm resistance; do not
  assume handshake rate limits alone throttle Extended CONNECT floods.

- **Session flow control (wasm)**: with `wtMaxSessions > 1` (the default is
  2) the engine grants each session stream and data credit with
  `WT_MAX_STREAMS` / `WT_MAX_DATA` capsules as soon as the session is
  established. It advertises no flow-control SETTINGS: Safari closes the
  connection when it sees any. The stream grant is a per-session window of
  `maxStreamsPerSessionBidi` / `maxStreamsPerSessionUni` (default 200 each),
  raised with a new capsule as the peer's streams finish. It is a grant, not
  a guarantee: those two limits are still enforced on each session, counting
  its own streams too, and a peer stream over them is refused with code 0 as
  before. Only a peer known to run flow control (one that has sent a
  flow-control capsule, or a true multi-session peer) is held to the window;
  opening past it ends that session with `WT_FLOW_CONTROL_ERROR`. Chromium,
  Firefox and Safari on macOS 27 ignore the capsules and are limited by QUIC
  and the per-session caps alone. The data grant is the maximum value, so
  the queued-byte budgets remain the real cap on memory. Capsules the peer sends are honoured per dimension
  (bidirectional streams, unidirectional streams, data): once the peer has
  sent a limit for one, opening past it fails with `E_LIMIT_EXCEEDED:
  WebTransport stream limit reached` and writes past it wait like any closed
  window (`E_BACKPRESSURE_TIMEOUT` after `backpressureTimeoutMs`). A peer
  that lowers a limit, or sends one above 2^60, has that session closed with
  `WT_FLOW_CONTROL_ERROR`; its other sessions stay up. `wtMaxSessions: 1`
  turns all of this off.

## Enforced caps
- Datagram size: maxDatagramSize (must respect negotiated QUIC max)
- Stream opens: maxStreamsPerSessionBidi, maxStreamsPerSessionUni, maxStreamsGlobal
- WT sessions per QUIC connection (WASM backend only): `wtMaxSessions` /
  `SETTINGS_WT_MAX_SESSIONS` (pending client CONNECTs and server unlatched
  admitted CONNECTs count toward the admission occupied set; see the WASM
  footguns section above). The native backend has no such option.

### Native event callbacks while the event loop is stalled

The native server hands `session`/`session_closed` events and `log` events,
and a native client hands its `log` events, to JavaScript in batches through
a bounded channel: 512 events for each server channel, 64 for each client
connect. Batches the event loop has not yet taken are bounded too: at most
`ceil(channel capacity / batch size)` of them, one channel's worth of full
batches (server sessions 8 batches of up to 64 events, server log 4 of up to
128, client log 2 of up to 32). While that many are waiting, the batcher
stops draining its channel, so a stalled event loop holds at most about twice
the channel's events. Producers then meet the full channel exactly as under
any other burst: a log event is dropped and counted (see the `log event
dropped` line below), and a session event waits for room, holding up only
that session's announcement or close report. Nothing is reordered, and
everything still queued arrives once the loop runs again. The bound is
derived from the channel and batch sizes and has no knob of its own.

## Metrics to monitor
- sessionsActive, handshakesInFlight, streamsActive
- wasm: wtSessionsActive, sessionClosedCount (governor snapshot)
- queuedBytesGlobal
- datagramsDropped
- backpressureTimeoutCount (datagram sends)
- streamWriteWaitCount, streamWriteTimeoutCount (stream writes; see "Alerting on stream writes")
- rateLimitedCount, limitExceededCount
- streamsAbandoned (native; above zero is an application stream leak, see "Abandoned streams")
- streamsIdle on session snapshots, and the `stream limit reached with <N> idle stream(s)` warning (both engines; see "Abandoned streams")

See docs/METRICS.md for full metrics reference and structured log format.

## Prometheus export

There is no built-in OpenTelemetry exporter. To feed OTel, scrape the Prometheus
endpoint below with the collector's Prometheus receiver, or poll
`metricsSnapshot()` and record the fields as OTel gauges/counters yourself.

Use `metricsToPrometheus(snapshot)` to convert `server.metricsSnapshot()` to Prometheus text format. Wire to an HTTP endpoint:

```ts
import { createServer, metricsToPrometheus } from "@webtransport-bun/webtransport";

const server = createServer({ ... });

// Expose /metrics for Prometheus scrape
Bun.serve({
  port: 9090,
  fetch(req) {
    if (new URL(req.url).pathname === "/metrics") {
      const text = metricsToPrometheus(server.metricsSnapshot(), { server_id: "main" });
      return new Response(text, {
        headers: { "Content-Type": "text/plain; version=0.0.4; charset=utf-8" },
      });
    }
    return new Response("Not Found", { status: 404 });
  },
});
```

**Cardinality**: Metrics are per-server; add labels sparingly (e.g. `server_id`). Avoid per-session labels to prevent high cardinality.

**Scrape config**: Point Prometheus at `http://host:9090/metrics`. Recommended `scrape_interval`: 15s.

## Dashboards (P3.1)

Recommended panels for Grafana (or equivalent):

| Panel | Query | Unit |
|-------|-------|------|
| Sessions active | `webtransport_sessions_active` | short |
| Handshake p99 | `histogram_quantile(0.99, rate(webtransport_handshake_latency_seconds_bucket[5m]))` | s |
| Datagram enqueue p99 | `histogram_quantile(0.99, rate(webtransport_datagram_enqueue_latency_seconds_bucket[5m]))` | s |
| Stream open p99 | `histogram_quantile(0.99, rate(webtransport_stream_open_latency_seconds_bucket[5m]))` | s |
| Queued bytes | `webtransport_queued_bytes_global` | bytes |
| Backpressure timeouts | `rate(webtransport_backpressure_timeout_total[5m])` | 1/s |
| Stream write waits | `rate(webtransport_stream_write_wait_total[5m])` | 1/s |
| Stream write timeouts | `rate(webtransport_stream_write_timeout_total[5m])` | 1/s |
| Rate limited | `rate(webtransport_rate_limited_total[5m])` | 1/s |
| Limit exceeded | `rate(webtransport_limit_exceeded_total[5m])` | 1/s |

## Alert rules and paging thresholds

Configure Prometheus alerts. Severity: **page** for Sev-2, **ticket** for Sev-3.

The shipped rules file `ops/prometheus-alerts.yml` is the single alert set; this
table mirrors it name for name (a doc-truth test compares them). The last
column is the `metric_owner` label: `webtransport` series come from
`metricsToPrometheus()`; `application` and `host` series
(`webtransport_service_*`, `webtransport_host_*`, `process_resident_memory_bytes`)
are NOT emitted by this package and must be exported by your service or
process collector, or those alerts never fire. Package alerts aggregate
`by (server_id)`, so pass `{ server_id: "..." }` to `metricsToPrometheus()`.

| Alert | Expression | For | Severity | Metric owner |
|-------|-----------|-----|----------|--------------|
| `WebTransportQueuePressureHigh` | `max by (server_id) (webtransport_queued_bytes_global) > 214748365` | 10m | ticket | webtransport |
| `WebTransportBackpressureTimeoutRateHigh` | `sum by (server_id) (rate(webtransport_backpressure_timeout_total[5m])) > 0.1` | 10m | page | webtransport |
| `WebTransportRateLimitingHigh` | `sum by (server_id) (rate(webtransport_rate_limited_total[5m])) > 10` | 10m | ticket | webtransport |
| `WebTransportLimitExceededRateHigh` | `sum by (server_id) (rate(webtransport_limit_exceeded_total[5m])) > 5` | 10m | ticket | webtransport |
| `WebTransportHandshakeLatencyP99High` | `histogram_quantile(0.99, sum by (le, server_id) (rate(webtransport_handshake_latency_seconds_bucket[5m]))) > 0.3` | 10m | page | webtransport |
| `WebTransportDatagramEnqueueLatencyP99High` | `histogram_quantile(0.99, sum by (le, server_id) (rate(webtransport_datagram_enqueue_latency_seconds_bucket[5m]))) > 0.01` | 10m | page | webtransport |
| `WebTransportStreamOpenLatencyP99High` | `histogram_quantile(0.99, sum by (le, server_id) (rate(webtransport_stream_open_latency_seconds_bucket[5m]))) > 0.02` | 10m | page | webtransport |
| `WebTransportTaskLeakSuspected` | `(sum by (server_id) (webtransport_session_tasks_active + webtransport_stream_tasks_active) > 0) and on (server_id) (max by (server_id) (webtransport_sessions_active) == 0)` | 10m | page | webtransport |
| `WebTransportHandshakeFailureRatioHigh` | `sum by (service) (rate(webtransport_service_handshake_failures_total[5m])) / clamp_min(sum by (service) (rate(webtransport_service_handshake_attempts_total[5m])), 1) > 0.05` | 10m | page | application |
| `WebTransportCloseLatencyP99High` | `histogram_quantile(0.99, sum by (le, service) (rate(webtransport_service_close_latency_seconds_bucket[5m]))) > 2` | 10m | page | application |
| `WebTransportSocketLeakSuspected` | `max by (service) (webtransport_service_udp_sockets_open - webtransport_service_servers_expected) > 0` | 10m | page | application |
| `WebTransportRssGrowthSustained` | `deriv(process_resident_memory_bytes{service=~"webtransport.*"}[30m]) > 87381` | 30m | ticket | host |
| `WebTransportEventLoopLagHigh` | `max by (service) (webtransport_host_event_loop_lag_seconds) > 0.1` | 10m | page | host |

`214748365` is 40% of the default 512 MiB `maxQueuedBytesGlobal`; scale it to
your configured value. `queued_bytes_global` is a sum of two separately
capped counters, not one budget, so a percentage of the cap does not read as
"how full":

- the receive counter holds datagrams in both directions (up to the whole
  `maxQueuedBytesGlobal`) and stream receives (up to half of it);
- the send counter holds stream sends (up to half of it).

Stream receives and stream sends each cap at 50% independently, so a server
exhausted in only one stream direction reads 50% and an 80% threshold never
sees it; only a workload saturated in both directions (or one that also fills
the datagram budget) can read above 80%. The shipped alert therefore fires at
a sustained 40% as the early warning, and
`webtransport_backpressure_timeout_total` is the signal that a datagram budget
actually ran out. That alert pages (>0.1/s for 10m) because the queue runbook
already says to page when pressure comes with timeouts, and each timeout is a
failed send (`E_BACKPRESSURE_TIMEOUT`) that users see. It counts server
datagram sends only; stream writes have their own counters, below.

### Alerting on stream writes

`webtransport_stream_write_wait_total` (`streamWriteWaitCount`) counts stream
writes that could not be taken at once and had to wait, once per write;
`webtransport_stream_write_timeout_total` (`streamWriteTimeoutCount`) counts
stream writes that failed with `E_BACKPRESSURE_TIMEOUT` because a peer took
none of their bytes (native: no admission step) for `backpressureTimeoutMs`.
Both engines count them the same way (docs/METRICS.md, "Stream write waits
and timeouts"). The shipped rules file does not alert on them yet; these are
the expressions to start from:

- A timeout is a failed write the application sees and its stream is reset,
  so alert on any sustained rate, the way the datagram timeout alert does:
  `sum by (server_id) (rate(webtransport_stream_write_timeout_total[5m])) > 0.1`
  for 10m. On a server whose clients may legitimately stall, alert on the
  share of waiting writes that time out instead:
  `sum by (server_id) (rate(webtransport_stream_write_timeout_total[15m])) / clamp_min(sum by (server_id) (rate(webtransport_stream_write_wait_total[15m])), 1e-9) > 0.05`.
- Waits are not failures: a writer faster than the path waits on every large
  write by design. Use the wait rate as a ticket-level trend (a step change
  after a deploy or in one region means readers or paths got slower), not as
  a page.

A timeout is always also a wait, so the ratio stays at most 1. A write that
fails after a timeout on the same stream reports the same error and is not
counted again, so the timeout counter is the number of writes that stalled
to failure (in practice one per stalled stream), not the number of rejected
`write()` calls. Per session, read
`session.metricsSnapshot().streamWriteTimeoutCount` to find the sessions whose
peers stall; sessions are not labelled in the Prometheus export.

The 0.3 s handshake threshold includes the clients' round trips (see "Runbook:
handshake p99 high"); raise it when your clients are far from the server.

## Admission control: refusal is load-shaping, not rejection

At `maxHandshakesInFlight`, the server answers a new dial with QUIC
`CONNECTION_REFUSED`; the client's `connect()` rejects with
`E_LIMIT_EXCEEDED` (in 1.0.0-rc.5 and earlier, a code-less `E_INTERNAL`).
At `maxSessions`, the server completes the handshake and then closes the
session with code 3992 / reason `E_LIMIT_EXCEEDED`; `connect()` rejects with
`E_LIMIT_EXCEEDED`. A session's `maxSessions` slot is free again as soon as the
session closes, on both engines: a wasm connection left without sessions
lingers up to `handshakeTimeoutMs` before it closes, but holds no slot (until
1.0.0 it held its slot for that whole time, so a full server refused new
dials for about 10 s after a session closed). Both engines do this, and either client reports both
refusals as `E_LIMIT_EXCEEDED` against either server. Both servers close when
the CONNECT arrives, without answering it, so no client ever sees a refused
session as established (until 1.0.0 the native server sent the CONNECT `200`
first, and a client's `ready` could resolve before the 3992 close landed:
about 6 rounds in 1000 with 6 concurrent connects). Until 1.0.0 the wasm server refused an
over-cap connection at the QUIC level instead, and its clients saw
`E_SESSION_CLOSED`. The cost of the native shape: a peer over `maxSessions`
now completes a TLS handshake and holds one `maxHandshakesInFlight` slot (no
session slot, no streams, no datagrams) until its CONNECT arrives or
`handshakeTimeoutMs` runs out. Both increment `limitExceededCount`, as does a handshake
that runs out of `handshakeTimeoutMs`. Both are a
**transient admission signal from a healthy server** — "not right now", never
"go away". The handshake cap in particular bounds *instantaneous concurrency*
(how many handshakes are simultaneously incomplete), not arrival rate: a
server clearing a handshake in ~10 ms sustains hundreds of establishments per
second under a cap of 200, while a single synchronized wave deeper than the
cap sees its overflow refused in the first instant, however idle the server
was a moment earlier.

Over the per-IP handshake rate (`rateLimits.handshakesPerSec` /
`handshakesBurst`), the server completes the QUIC handshake and answers the
CONNECT with HTTP 429; `connect()` rejects with `E_RATE_LIMITED`, counted in
`rateLimitedCount`, on both engines and against either server (until 1.0.0 the
wasm server refused such a connection at the QUIC level and its clients saw
`E_LIMIT_EXCEEDED`; a wasm client also read a 429 as `E_SESSION_CLOSED`). A
connection carrying several wasm sessions (`wtMaxSessions` > 1) is charged one
handshake. A native client reports any non-2xx CONNECT answer as
`E_RATE_LIMITED` (a known limitation: a 404 or 500 from a non-WebTransport
server reads as a rate limit too); a wasm client reports 429 so and any other
status as `E_SESSION_CLOSED`.

A native server's `close()` waits, for at most 1 s once the server is idle and
never past the 5 s grace period, for its UDP socket to close (checked every
50 ms), so on most paths the same port can be bound again as soon as `close()`
resolves. A socket still held when that wait runs out is logged at debug level
("server close: the UDP socket was still held after the drain; close resolved
without it").

The socket can outlive `close()`. A closed connection stays in its QUIC closing
period (three probe timeouts, about 3 s before a round trip was measured) so
that the server can repeat its close to a peer that missed it, and on a slow or
lossy path that takes longer than the wait. The server ends its endpoint, and
releases the socket, at most 5 s after it went idle or after it aborted what
was left. A caller that binds the same port again right after `close()` must
therefore be ready to retry for that long. Two limits remain:

- A connection still referenced inside the server keeps the socket bound past
  those 5 s.
- A peer that misses the server's close is told again only while the endpoint
  runs. The 5 s cut a closing period short on a path whose probe timeout is
  above about 1.7 s. A peer that is cut off for longer, or whose close never
  left a server with saturated worker threads, sees no `3993`; its session ends
  at its own idle timeout.

A native client
that dials the port while the endpoint is still draining is refused at the
QUIC level and rejects with `E_LIMIT_EXCEEDED` ("admission limit") at once;
once the endpoint is gone the dial gets no answer and rejects with
`E_HANDSHAKE_TIMEOUT`. Treat either code from a server you just closed as
"not listening", not as overload.

A third limit looks like a rate but caps concurrency:
`rateLimits.handshakesBurst` (default 40) is also the most sessions one client
IP may hold open at once on both engines (each session on a pooled wasm
connection counts), and `handshakesBurstPerPrefix` (default 100, native only)
the most per /24 (IPv4) or /64 (IPv6). The slot is held until the session closes.
Over either, the dial is answered with HTTP 429 and `connect()` rejects with
`E_RATE_LIMITED`, counted in `rateLimitedCount`. Size both for the most users
you expect behind one address (carrier-grade NAT, offices, campuses), not for
one user.

**Clients must treat refusal as retryable**: retry with **jittered** backoff
(e.g. 100–300 ms base, ±50% jitter, a handful of attempts), and treat only
repeated exhaustion as an outage. The jitter is load-bearing — a fleet that
retries on a fixed timer re-arrives as the same synchronized wave it was just
refused for. The canonical scenario: a network blip drops 800 long-lived
clients, all redial in the same second; with jittered retry the event is a
sub-second hiccup, with single-shot dials it reads as a total outage — same
server, same event.

Operationally: a `limitExceededCount` burst that coincides with reconnect
waves and drains within seconds is the admission gate doing its job; sustained
growth under steady load is the signal to scale out or raise the cap toward
what the host's handshake memory actually tolerates.

## Idle timeout behavior

- `idleTimeoutMs` (default 60s): connection closed if no activity for this duration.
- Activity: any data sent or received (handshake, datagrams, stream data). QUIC keepalives may extend the window.
- When idle timeout fires: session closes with appropriate code; `closed` promise resolves.
- Slow-reader detection: a stream write that gets no step of its bytes admitted for `backpressureTimeoutMs` (see the native step size under "Flow-control windows" below) fails with `E_BACKPRESSURE_TIMEOUT` and its send half is reset. A write that keeps making progress does not time out however long it takes, but progress reaches a native writer in jumps, not at the reader's rate: the reader's QUIC stack announces more stream credit only once an eighth of its stream window (`streamReceiveWindow`, by default `maxQueuedBytesPerStream`, 256 KiB) has been read, and at default limits a full step needs 16 KiB of available capacity, so a jump a little short of a step can leave the next step waiting for a second one. A reader keeps a native writer alive if it drains at least the larger of 32 KiB and an eighth of its stream window within every `backpressureTimeoutMs`: 6.4 KiB/s at the defaults. Measured (one native writer, one 1 MiB write, the reader pacing itself per chunk, defaults on both sides): 4 and 6 KiB/s fail with `E_BACKPRESSURE_TIMEOUT` 5 s after the reader's buffers fill, 7 KiB/s ran 120 s without failing, 8, 9, 10 and 16 KiB/s complete; with the reader's `maxQueuedBytesPerStream` at 16 KiB (a 2 KiB window update), 3.4, 4 and 5 KiB/s still fail and 6 KiB/s completes, so do not size the reader below the 32 KiB floor. These timeouts are counted in `streamWriteTimeoutCount` (`webtransport_stream_write_timeout_total`), not in `backpressureTimeoutCount`, which counts datagram sends only; see "Alerting on stream writes".

## Runbook: handshake p99 high

When `histogram_quantile(0.99, rate(webtransport_handshake_latency_seconds_bucket[5m])) > 0.3`:

The histogram runs from a connection's first Initial packet to its CONNECT
request being accepted, so it includes the clients' round trips (at least two:
the QUIC/TLS flight and the CONNECT exchange). A p99 of a few RTTs is normal
for distant clients; set the threshold from your RTT distribution, not only
from 300 ms. Successful handshakes only: handshakes that time out are not in
it.
- **Cause**: CPU saturation (TLS signing); network RTT or loss toward clients
  (lost handshake packets wait for a retransmission timeout); an oversized
  certificate chain (more handshake flights, amplification limit). The
  histogram stops before `onSession` runs, so application code is not a
  cause.
- **Check**: `handshakesInFlight` (near `maxHandshakesInFlight` means queueing
  or stalled handshakes), CPU, RTT to clients, and the rate of
  `limitExceededCount`: a rise with `handshakesInFlight` pinned at the cap
  usually means handshakes that never finish (a flood of Initials), each held
  for up to `handshakeTimeoutMs`.
- **Actions**: Scale out; for stalled-handshake floods lower
  `handshakeTimeoutMs` (each slot frees sooner); reduce `maxHandshakesInFlight`
  to shed CPU load; verify the cert chain is not oversized.

## Runbook: datagram enqueue p99 high

When datagram enqueue p99 > 10ms:
- **Cause**: a server `sendDatagram()` waits (on native and wasm alike) when the
  session's or the server's queued-bytes budget is full, which happens when datagrams are produced faster than QUIC
  can send them (congestion window, a slow path, CPU contention).
- **Check**: `backpressureWaitCount` and `backpressureTimeoutCount` (rising
  together with the p99 confirms budget waits), `datagramSendsAsync` (native:
  sends that had to park), `queuedBytesGlobal`, and per-session
  `session.metricsSnapshot().queuedBytes` to find the sessions holding bytes.
- **Actions**: Pace the producer (await each `sendDatagram()` promise, or drop
  stale datagrams at the application layer); lower `backpressureTimeoutMs` so
  a stuck session fails fast with `E_BACKPRESSURE_TIMEOUT` instead of
  queueing; scale out. Datagrams use `maxQueuedBytesPerSession` and
  `maxQueuedBytesGlobal`, never `maxQueuedBytesPerStream`, and raising those
  budgets lengthens the waits rather than shortening them. A budget that unread
  inbound datagrams or stream data fill is freed by reading them. Client sends
  never wait: they fail at once with `E_QUEUE_FULL`.

## Runbook: stream open p99 high

When stream open p99 > 20ms:
- **Cause**: QUIC flow control; rate limits; global stream cap saturation.
- **Check**: `streamsActive`, `limitExceededCount`, `rateLimitedCount`.
- **Actions**: Increase `maxStreamsPerSessionBidi`/`Uni` if within capacity; verify rate limits not too strict.

## Runbook: queued bytes climb
When `queuedBytesGlobal` rises and stays high:
- **Cause**: Slow consumers (clients not reading), too many concurrent streams, or bursty senders.
- **Check**: `streamsActive`, `backpressureWaitCount` / `backpressureTimeoutCount`
  (datagram sends), `streamWriteWaitCount` / `streamWriteTimeoutCount` (stream
  writes waiting on those readers),
  `datagramsDroppedQueueSession` / `datagramsDroppedQueueGlobal`, and per-session
  `session.metricsSnapshot().queuedBytes` to find the sessions holding the bytes.
  (`datagramsIn` and `datagramsOut` count opposite directions; their difference
  is not a backlog.)
- **Actions**:
  - Reduce `maxQueuedBytesPerStream` or `maxQueuedBytesPerSession` to shed slow readers sooner.
  - Lower `maxStreamsPerSessionBidi`/`Uni` to limit per-session concurrency.
  - Enable debug logging to identify high-queue sessions.
- **Scale**: Add server instances and load-balance; reduce per-instance `maxSessions`.

## Runbook: tuning limits safely
- **Start conservative**: `maxSessions` 200–500, `maxQueuedBytesPerStream` 256 KiB.
- **Increase gradually**: After soak/load tests, bump by ~20% and re-run tests.
- **Monitor**: Track `limitExceededCount`, `rateLimitedCount`, `backpressureTimeoutCount`, `streamWriteTimeoutCount` after changes.
- **Avoid**: Setting `maxQueuedBytesGlobal` > 512 MiB without load testing; unbounded growth risks OOM.

## RSS trend analysis

### Linux x64 server memory after drain

For a dedicated Bun server on glibc Linux x64, compare a fresh process
with the same launch using `glibc.malloc.tcache_count=0`. This disables
glibc's per-thread allocation cache for that process. Use it only when
measured recovery improves and throughput and latency still pass. It can
increase allocator contention. The addon leaves the host allocator settings
alone. Never set this system-wide. If the service already sets
`GLIBC_TUNABLES`, review the existing configuration first.

```bash
# Dedicated service only. Start from an environment without existing tunables.
test -z "${GLIBC_TUNABLES+x}" &&
  env GLIBC_TUNABLES=glibc.malloc.tcache_count=0 bun server.ts
```

Restart without the prefix to roll back. Child processes inherit the variable.
Keep generators outside this environment. With a previously unset variable,
prefix local generator commands with `env -u GLIBC_TUNABLES`. Verify the
server and clients separately. Leave the workload, warmup and sampling
unchanged.

On revision `fe7ff448` with glibc 2.44 and Bun 1.4.5, a Linux host ran
nine generators and the server on separate CPU groups. A Mac on the LAN
ran the tenth generator. Each generator owned 1,000 sessions. The server
used six native workers, dedicated receive, two Tokio workers and batch
size 64. Post-close charged memory was 1.464–1.481× service-ready with
default glibc caching and 1.206–1.218× with the server-only setting.
The latter two runs peaked at 1,010.309 and 1,012.488 MiB. One Mac run
skipped 242,388 of its 12 million slots. The two cold deltas of 20.125
and 19.414 MiB still exceeded the 13.1 MiB Linux limit. These measurements
do not qualify the release. See [the full acceptance criteria](TESTPLAN.md).

### Short-run RSS triage

`bun run test:load-addon` writes RSS samples to `tools/load/rss-trend.json` and `rss-trend.csv` (override with `RSS_TREND_OUT`). Format: `ts_ms,rss_mb,sessions,streams`.

**Acceptable growth heuristics** (short load, ~15–30s):
- RSS should plateau or decline after load ends; sustained growth suggests a leak.
- Typical baseline: 50–150 MiB depending on platform. Post-load should return within ~2× baseline.
- If final RSS > 3× initial, triage: run with longer duration, check `sessionTasksActive`/`streamTasksActive` drain.

**Triage steps**:
1. Compare first vs last sample: `rss_mb` delta. If >100 MiB growth over 15s with 4 sessions, investigate.
2. Check `queuedBytesGlobal` in metrics—high queue can inflate RSS.
3. Run `bun run test:soak-addon` with `SOAK_DURATION=300`; if RSS grows linearly, suspect leak.

**Explicit memory relief.** `releaseNativeMemory()` first frees unused table storage in empty session and tracked-task registry shards. It skips busy or occupied shards and leaves uninitialized registries alone. A later insertion can allocate storage again. This best-effort step runs once per explicit request, before allocator collection. Setting `WEBTRANSPORT_DISABLE_ALLOCATOR_RELIEF=1` disables both steps. Ordinary server shutdown does not request relief.

**Raw RSS vs charged memory on long-running servers.** On glibc Linux arm64 and x64, the addon uses private anonymous mappings for the Quinn receive batch layout (1472 × 64 × 32 bytes, alignment 1). Any Rust allocation with that exact layout follows this path. Closing and dropping an endpoint releases the mapping. Other layouts use the system allocator. This avoids changing process-wide glibc thresholds.
`releaseNativeMemory()` requests that glibc return free pages with `malloc_trim(0)`.
On other targets the addon uses mimalloc, which can retain freed pages as
reclaimable `MADV_FREE` arenas rather than returning them to the OS
immediately. Explicit relief attempts to collect on each distinct mimalloc
worker in the server and client runtimes. Only the calling thread waits for
completion, for up to 500 ms per runtime. A diagnostic reports incomplete
worker coverage. The return value describes collection on the calling thread.
On a many-hour run allocator retention makes **raw RSS climb even when the
process's charged/working-set memory is flat** — harmless with headroom, but
on a memory-constrained host the kernel OOM-killer counts raw RSS and can
kill an otherwise-healthy server. Call `releaseNativeMemory()` to request allocator relief **periodically** — e.g. every
few minutes on a timer — for servers that run for hours on small instances.
It is safe under live traffic (proven non-disruptive by the RSS soak) and is
what the soak harness itself does via `SOAK_RELIEF_INTERVAL_MS`. Provision at
least ~2× the observed steady-state RSS, and always configure swap on small
instances.

**Committed memory, not RSS, is what the OOM-killer's world bounds.** When
swap is active the kernel pages out cold anonymous memory, so a leaking
process can show a flat RSS while `RssAnon + VmSwap` grows without bound.
The soak harness samples both from `/proc/self/status` (fields `rssAnonMb`,
`vmSwapMb`, `committedMb` in the samples sidecar) and gates on committed
drift. Its debug knobs:

- `SOAK_COMMITTED_ABORT_MB` — circuit breaker; the segment aborts with a
  partial artifact once committed memory crosses this (0 = off). Prefer this
  on small hosts over letting the kernel SIGKILL with no evidence.
- `SOAK_HEAP_DEBUG=1` — appends the top JSC object-type counts to a
  `.heap-types.jsonl` sidecar every `SOAK_HEAP_DEBUG_INTERVAL_MS` (default
  10 min). Heap scans are stop-the-world: they perturb the measurement, and
  the knobs are recorded in the segment artifact (`debugKnobs`) so evidence
  readers can see when they were active.

**Supported Bun runtime: 1.5.x.** Bun `<= 1.3.13` permanently leaks one
`WritableStream` + rejection `Error` per stream whose close is rejected
(peer STOP_SENDING racing a close). The soak harness refuses to record or
aggregate evidence outside the stable 1.5.x line, and the library warns once at
startup on them.

## Troubleshooting
1) Browser cannot connect
- Verify UDP port open
- Verify cert valid (SAN matches hostname)
- Verify you are using https:// URL and WebTransport is enabled in the browser
2) Frequent disconnects
- Check idleTimeoutMs
- Check rate limiting thresholds
3) High memory
- queuedBytesGlobal near cap indicates slow consumers or too-large buffers
- reduce highWaterMark, reduce per-session/per-stream limits, scale out
4) Poor performance
- verify batching enabled
- reduce per-message overhead (larger chunk sizes, fewer crossings)

## Diagnostics modes

- **Default (recommended for production):** native diagnostics are redacted/minimal.
- **Debug mode:** set `createServer({ debug: true, ... })` to turn native redaction off:
  full messages plus `sessionId`, `peerIp` and `peerPort` in log events. Use only in
  trusted environments.
- **Client logs:** `connect(url, { log })` reports, at most once per session each,
  a failed connect with its `E_*` code, a session the server refused or that idled
  out, a local stream-cap refusal, a backpressure timeout and the first abandoned
  stream (the full list is in docs/SPEC.md, "Client log events"). By default the
  text is static plus the code; `connect(url, { log, debug: true })` adds the
  connect error chain, the server's `host:port`, and `sessionId`, `peerIp` and
  `peerPort` on session events. Unlike the server, whose redacted events read
  `native warning (redacted)`, a redacted client event keeps its static text and
  code, because neither names anything about the peer. Without `log` the client
  runs no log task at all.
- **A failing `onSession`:** when the callback throws or rejects, the server
  closes that session with code `0` / reason `E_INTERNAL` and writes one
  `error` event to its `log`, `E_INTERNAL: onSession callback
  threw|rejected: <message>` with `sessionId`, `peerIp` and `peerPort`, on both
  engines and with or without `debug` (the message is your own code's, so it
  is not redacted, and it never reaches the peer). Without a `log` the same
  text goes to `console.error`. See docs/SPEC.md, "onSession failure".

## Tuning guide

- **Low latency**: reduce maxQueuedBytesPerStream, use smaller datagrams, lower backpressureTimeoutMs
- **Throughput**: raise `maxQueuedBytesPerStream` / `maxQueuedBytesPerSession` (and the
  QUIC windows that derive from them, see "Flow-control windows"), write larger chunks
- **queuedBytesGlobal rising**: slow consumers or too many concurrent streams; reduce limits or scale out

### Stream limits and per-connection cost

`maxStreamsPerSessionBidi` and `maxStreamsPerSessionUni` are not free numbers:
on the native engine quinn allocates one map entry for every permitted remote
stream when the connection is created, so a higher cap costs more time and
memory on every handshake, whether or not the peer ever opens that many streams.
The accepted ceiling is 65,536 (above it `E_INVALID_ARGUMENT`); the default is
200. Choose the cap from real peak concurrency, not as a large safety margin.
The QUIC limit on concurrent peer streams is the cap plus 16 for HTTP/3's own
streams; the wasm engine, whose connections can carry `wtMaxSessions`
sessions, sets that per session, so a connection's limit is `(cap + 16) ×
wtMaxSessions`, at most 65,552 per type, and costs that many entries.
Per-connection bytes are not quoted here because they have not been measured.
Millisecond limits (`backpressureTimeoutMs`, `handshakeTimeoutMs`,
`idleTimeoutMs`, `keepAliveIntervalMs`, `streamIdleWarningMs`) are capped at
2,147,483,647.

### Abandoned streams

Every open stream holds one slot against `maxStreamsPerSessionBidi` or
`maxStreamsPerSessionUni` and against `maxStreamsGlobal`. On the native engine
the slot is released when one of these happens:

- an incoming unidirectional stream is read to the end (consume it, or call
  `resume()` to discard the data), or the application calls `destroy()` on it
  or stops it;
- an outgoing unidirectional stream is ended with `end()`, reset, destroyed
  or stopped by the peer;
- both halves of a bidirectional stream are done: its readable side read to
  the end, reset by the peer or stopped, and its writable side ended (the FIN
  acknowledged), reset or stopped by the peer. `destroy()` does both;
- the session closes.

Either half alone does not release a bidirectional stream. The engine reads
the stream only when the application asks, so it never sees the peer finish a
stream that nobody reads; and a writable that is never ended holds the slot
(and the peer's QUIC stream credit) after the readable is done. One exception:
once the readable side has ended by any means (read to the peer's end, reset
by the peer, stopped locally, or handed to a read sink), an untouched writable
is also ended by the peer's STOP_SENDING, as a destroyed peer stream sends. A
small watcher (no write queue) waits for it, and ends with the stream, its
first write, a reset or the session.

A stream the application drops without doing any of this keeps its slot until
the JavaScript garbage collector finalises the stream object or its session
closes, whichever comes first; the collector has no deadline. A stream the
application still holds gives its slot back when its session closes, whatever
the ending (until 1.0.0 a native server's root `createBidirectionalStream()`
stream, and its `createUnidirectionalStream()` stream when the session ended
other than by the client's close, kept the slot, against
`maxStreamsGlobal` too, until the object was collected). Enough of them make new streams on that session fail with
`E_LIMIT_EXCEEDED`. When the collector takes a stream whose sending half was
neither finished nor reset, it finishes that half, as 0.3.0 did: the peer
reads every byte of the writes that resolved, then a clean end of stream.
The peer cannot tell it from a stream the application completed, so
`streamsAbandoned` is the only signal that one was forgotten. A session that
ends first sends nothing for its streams, neither the FIN nor a reset: the
release then runs after the connection has closed. Each slot released this way is counted in
`streamsAbandoned` on the session's `metricsSnapshot()`, for server and client
sessions alike. A server also sums its sessions in its own `streamsAbandoned`
(`webtransport_streams_abandoned_total`) and writes one `warn` log line for the
first; a client session writes the same line to its `connect()` `log` callback,
once per session, when it has one. The count should stay at zero;
anything above it is a stream leak in the application.

A native server retains incoming W3C streams it accepts on either the root
`ServerSession` or `/portable` surface. Dropping one leaves its slot held
until the stream or session ends. The collector can release streams a native
`/portable` server opens itself. For an unfinished send half, the peer reads
every byte from completed writes and then receives FIN. The native session
and server count the abandoned stream. Holding just the readable or writable
half keeps a bidirectional stream visible to the idle-stream check. If the
application keeps only a read sink, the server releases its native stream
handle when the connection closes.

Wasm sessions on both servers and clients retain every stream they open or
accept. A dropped stream keeps its slot until it ends on the wire or the
session closes. A bidirectional stream ends once both halves finish.
To monitor slot use on wasm, compare `streamsActive`
with the configured caps. The `streamsAbandoned` counter is native-only.

The recommended signal on both engines is the idle-stream check
(`limits.streamIdleWarningMs`, default 30000 ms; docs/SPEC.md, "Idle
streams"). Every session's `metricsSnapshot()` reports `streamsIdle`, the
streams the application holds and has not read, written, closed, cancelled,
reset or stopped for that long, whatever the engine or the stream form. A
session that reaches a stream cap while any of them are idle logs one `warn`
event to its `log` (`stream limit reached with <N> idle stream(s) ...`),
before the caps run out rather than after garbage collection. A stream the
application is waiting on is not idle however quiet the peer is: a read
outstanding (a pending `read()`, a `pipeTo` or `for await`, a flowing Node
stream, a group-fed server read) or a read sink attached. So a long-lived
control stream parked on a read stays out of `streamsIdle`; what remains is a
stream nobody reads or writes, which is what a leak looks like. Set the
threshold above the longest gap you expect between one read being answered
and the next being asked for, or 0 to turn the check off.

### Flow-control windows

Two different things bound memory, and they used to be one knob:

- **Byte governors** (`maxQueuedBytesGlobal` / `PerSession` / `PerStream`) —
  application-level accounting of bytes queued across the JS boundary. They
  drive backpressure, `E_QUEUE_FULL`, and the native datagram channel. Stream
  bytes are accounted per direction: queued sends and queued receives each get
  half of the global and per-session caps, and each direction of a stream the
  whole per-stream cap, so a write backlog cannot starve reading. Datagrams
  use the full caps. Worst case at defaults is unchanged for streams (512 MiB
  global); with datagrams and stream sends both saturated it is 768 MiB.
- **QUIC flow-control windows** (`streamReceiveWindow`, `receiveWindow`,
  `sendWindow`) — what the transport advertises to the peer. They decide how
  much data can be in flight, and therefore throughput on a path with any
  meaningful bandwidth-delay product.

Leave the window fields unset and each one is derived from a governor, exactly
as it always has been: `streamReceiveWindow` from `maxQueuedBytesPerStream`,
and both connection windows from `maxQueuedBytesPerSession` (raised, if needed,
to cover one stream window). Set them and only the transport moves — the
governors, backpressure and the datagram channel stay where you put them.
Native backend only.

QUIC windows are bounded to 1 through 2⁶² − 1 bytes. The stream receive
window has a further minimum of one maximum datagram payload. The default
connection windows cover at least that stream window, but explicit connection
windows can be smaller. The base policy leaves transport datagram buffers
unspecified. The H1B policy requests 256 KiB for receive and 64 KiB for send,
each raised as needed to hold one maximum payload.

**Budget them explicitly.** Per session, the advertised worst case is

```
receiveWindow + sendWindow + datagramChannelCapacity × maxDatagramSize
```

where `datagramChannelCapacity` is the server's per-session datagram channel:
a fixed 2048 entries (the client's is a fixed 256). It is not derived from your
limits. The diagnostic divides the session byte limit by the maximum payload,
treating each as at least one, rounds up and clamps the result to 1–2048.
It does not resize the channel. The datagram term is in
practice `min(2048 × maxDatagramSize, maxQueuedBytesPerSession)`, because every
queued datagram is also charged to the per-session byte budget.
`maxQueuedBytesGlobal` does **not** bound the windows — it is a different
accounting, so a 512 MiB global governor gives no protection at all against
the window ceiling.

The wasm engine derives the same three windows from the same governors (it
takes no explicit windows), for each of the `wtMaxSessions` sessions a QUIC
connection may carry: a connection's receive and send windows are
`wtMaxSessions` times the session window. Unlike native, no wasm stream
window is below 16 KiB, so HTTP/3's own streams always fit with tiny byte
budgets. Until 1.0.0 it kept quinn's
defaults, 1.25 MB per stream and no connection limit on what a peer could
send it unread, and 10 MB of unacknowledged sends per connection, whatever
the governors said.

The wasm governors charge only what the engine has received and the
application has not read (datagrams and stream data, each against the
per-session cap in full), per WebTransport session. Stream sends are not
charged and `queuedBytes` does not show them: a wasm write goes straight
into QUIC's send buffer, bounded by the peer's stream window and the send
window, where native first queues up to `maxQueuedBytesPerStream` per stream
ahead of QUIC and counts it. A writer whose peer does not read sees the same
thing on both engines: writes complete until those bounds are full, then a
write waits and fails with `E_BACKPRESSURE_TIMEOUT` after
`backpressureTimeoutMs`; native accepts about one stream budget more before
it waits. `backpressureTimeoutMs` bounds how long one write goes without progress (a
byte accepted on wasm, an admission step on native), not how long the
connection goes without progress, so
concurrent writes on one connection depend on how freed send capacity is
shared out:

- **Both engines, below the write call:** when the peer's connection
  flow-control window is what holds writes back, QUIC hands each increase
  of it to waiting streams. Streams that got zero bytes in their last round
  go first, FIFO within each group. The nominal share is the available
  credit divided among takers, rounded up, with a 1,200-byte floor. Total
  sends still respect the peer window (`vendor/quinn-proto-fork/VENDORED.md`). A spent share holds a stream back
  only while data is in flight, so an acknowledgement is sure to wake it; a
  stream that spent its share and then went quiet writes on at once when it
  next writes (1-byte and 1-40 byte messages 60 ms apart after a blocked
  burst: 0 stalls in 6,000 messages on each of 8 runs, both directions,
  keep-alive off and default).
  Before 1.0.0 the first stream to write took the whole increase and kept
  winning, so bytes already accepted from 64 concurrent 256 KiB native writes
  through a 1.5 MiB/s path waited up to 10.7 s to leave, 48 streams over
  2.5 s; now no stream goes longer than 0.41 to 0.83 s without one (3 runs
  each, before and after the liveness fix above).
- **Wasm** offers freed send capacity to one parked write at a time, the
  one that has waited longest since it last got bytes in; a write that gets
  bytes in wakes the next, and a write that gets none ends the turn. When
  the connection window is the limit each write gets only its share of an
  increase, so concurrent writes progress together instead of completing
  whole one after another. Measured (3 runs each), a WASM client with 64
  streams each writing 256 KiB at once through a path capped at 1.5 MiB/s:
  all 64 to a native server and to a WASM server (45 to 47 of 64 to a WASM
  server before 1.0.0), the last byte read at 10.9 to 11.0 s; four such
  writes per stream, all 256 to either server (57 to 59 of 64 streams
  before); 128 writers echoed on loopback, all 128 (94, 99 and 128
  before). A WASM server reading 64 such streams at 1.5 MiB/s in total from
  a WASM client completes all 64 and stops none, but receive order is not
  promised: 9 to 12 streams went more than 2.5 s without a byte reaching
  the reader (longest 2.9 to 3.6 s; a native pair, longest 0.16 s). A
  write that waits for its turn still fails with `E_BACKPRESSURE_TIMEOUT` after
  `backpressureTimeoutMs` without a byte; size bursts the path can carry or
  raise `backpressureTimeoutMs`. Until 1.0.0 every parked write
  retried on every pump of the endpoint (about 320,000 empty writes for those
  16 MiB, half the JS thread), and the echo case failed 21 to 35 of the 64
  writes with `E_BACKPRESSURE_TIMEOUT` after 5 s.
- **Native** admits a write into its stream's queue ahead of QUIC in pieces
  charged to `maxQueuedBytesPerStream` and to the send halves of
  `maxQueuedBytesPerSession` and `maxQueuedBytesGlobal`. While nobody in the
  session waits, a write's piece is as large as the reservation allows (256
  KiB at the defaults). Once a write has to wait, the session's writes form
  a line in the order they started to wait (the first poll of the write,
  not the call): later writes join its back even if they would fit, freed
  bytes go to the first waiting write whose own stream has room for one
  step. The step is the minimum of 16 KiB, the remaining write length,
  the stream byte cap and the session and global send halves. Temporary
  occupancy does not change it. The writer takes one step while another
  waiting write could also go, else all the room there is.
  A queued piece's bytes are given back as QUIC accepts them, in steps of
  at least 16 KiB or the remaining piece, so `queuedBytes` falls while
  the piece drains.
  `backpressureTimeoutMs` bounds each step, not the write: a write fails
  only after that long with none of its bytes admitted. Writes on one
  stream go in one at a time, whole and in order; a write that fails after
  part of it was admitted resets the send half (code 0), and nothing,
  not even a FIN, follows its truncated bytes. W writes waiting on a path
  of R bytes/s each get a step about every `W × 16 KiB / R` (0.67 s for 64
  writes at 1.5 MiB/s); measured, the longest wait between two admitted
  16 KiB writes of one stream was 1.37 to 1.38 s. Until 1.0.0 parked writes
  retried every 50 ms in no set order and needed room for a whole piece, so
  64 writes of 256 KiB through 1.5 MiB/s completed 34 of 64.
  **Scope: all sessions of a server.** A write refused by the send half of
  the server-wide cap (`maxQueuedBytesGlobal`) puts its session in the
  server's line, one entry per session in the order sessions first waited.
  While anyone is in it, only the session at its front takes global bytes,
  one step while another session waits; an admitted session rejoins at the
  back for its next piece, so sessions take turns, and a fresh write of a
  session with nothing waiting queues behind them too. A session keeps its
  place only while it can use bytes: one whose own send half is full (its
  peer reads nothing) is skipped and never holds the front, so it delays
  nobody, though its admitted bytes count against the global half until
  they are sent or its session ends; size `maxQueuedBytesGlobal` above what
  stalled sessions can pin. Every release and every departure offers the
  bytes on; nothing on the send path polls. While any session waits on the
  global half, every write of every session takes the ordered path, in
  steps. A client session has its own global budget, so this matters on a
  server. Freed bytes stay with the first ready write (and the front
  session) even when a later write's smaller remainder would fit (bounded:
  one step).

  Measured (`tools/bench/stream-fairness-server.ts`, 3 runs each, 1-minute
  load 2.6 to 3.6): a native server with a 1.5 MiB global send half, two
  sessions keeping it full with fresh 16 KiB writes on 32 streams each for
  9 s through 1.5 MiB/s paths, and four more sessions each writing two
  256 KiB writes back to back on two streams from 1.5 s: all 16 writes
  complete, the longest wait between two of a stream's writes 0.35 to
  0.50 s, about 2,050 fresh writes going through meanwhile. With one of
  the two replaced by a session whose peer reads nothing, its half pinned at
  about 1 MiB and a write of it always waiting: all 16 again, longest wait
  0.34 to 0.49 s. Before the server line, a write refused by the global half
  re-checked every 50 ms and the fresh writes took the bytes first: 0 of 8
  parked writes completed in four of those six runs. Datagram sends do not take part:
  they reserve on the receive side of the session budget and release right
  after the send, so they compete with inbound stream data, not with stream
  writes.

  Measured on the 1.0.0 code (macOS arm64, 10 cores, 1-minute load 1.6 to
  3.95, 3 runs each, `backpressureTimeoutMs` 5 s, `tools/bench/stream-fairness.ts`),
  through a path capped at 1.5 MiB/s unless stated: 64 streams writing 256
  KiB at once, 64 of 64, the last byte read at 10.9 to 11.0 s (the path's
  minimum is 10.7 s), to a native server and to a WASM server; the same
  bytes as 16 KiB writes, 1024 of 1024; 8 writes parked behind 32 streams
  that kept writing 16 KiB for 9 s, all 8 (about 910 fresh writes went
  through meanwhile; none of the 8 completed before 1.0.0); one stream
  writing three 256 KiB writes back to back at 40 KiB/s, 3 of 3 (the third
  timed out before 1.0.0); 64 streams writing four 256 KiB writes each, 256
  of 256 (10 to 16 of the 64 streams completed before 1.0.0). No admitted
  byte waited more than 1.75 s at the receiver in any of these runs. On
  loopback 128 streams echoing 256 KiB each complete in under 0.8 s. A
  native server that reads 64 inbound 256 KiB streams at 1.5 MiB/s in total
  stopped none of them.

For bursts that the path carries in more than `backpressureTimeoutMs`, raise
`backpressureTimeoutMs` or write fewer streams at once. A QUIC
connection carrying `wtMaxSessions` sessions can therefore hold up to
`wtMaxSessions × maxQueuedBytesPerSession` of unread bytes (4 MiB at the
defaults of 2 sessions and 2 MiB), and `maxQueuedBytesGlobal` caps the whole
endpoint. Bytes that arrive before their session is known are not charged
because none are read: a stream's payload is read only after its session id,
which is read one byte at a time, and a datagram for a session that is not
established is dropped.

| config | per session | × 2000 sessions | sessions that fit 8 GiB |
|---|---|---|---|
| defaults (256 KiB / 2 MiB) | 6.00 MiB | 11.7 GiB | 1365 |
| windows 8 MiB / 32 MiB, governors default | 66.0 MiB | 128.9 GiB | 124 |
| governor route to the same windows (`maxQueuedBytesPerSession` 64 MiB) | 130.3 MiB | 254.6 GiB | 62 |

Read that table as the reason `maxSessions` and the windows are one decision:
even the shipped defaults over-commit an 8 GiB box at `maxSessions` 2000 by 1.5×.
Nothing is allocated up front — a window is a ceiling a peer must actually
drive you to, and a session that reads promptly never approaches it — but it is
the only bound the transport gives you, so pick `maxSessions` against the
window you configure rather than against the default.

**What widening buys.** Measured on the 4 vCPU rig over loopback, 4 sessions ×
4 concurrent uni streams (run 32193538952): 256 KiB → 16 MiB per-stream, a 64×
memory increase, moved delivered throughput 0.781 → 1.037 Gbps (+33%), with no
knee below 8 MiB. On loopback the bandwidth-delay product is far below even the
256 KiB default, so that curve is the *cost* of a window on this rig, not the
benefit on a real path: over a WAN, where BDP routinely exceeds 256 KiB, the
default window — not the CPU — is what caps a single stream. Widen when you
measure a stalled sender on a long path; do not widen speculatively.

## Egress pacer (experimental)

The paced mirror (`sendDatagramMirrorPaced` / `readMirrorReports`) needs the
native egress pacer. Turn it on with the server option:

```ts
createServer({ port, tls, onSession, egressPacer: { pps: 30_000, clump: 32, queueMs: 250 } });
```

The pacer is **process-wide**: one schedule and one OS thread. The first
configuration a process resolves wins. A later `createServer` asking for a
different one fails with `E_INVALID_ARGUMENT`; the identical one is accepted.
`WEBTRANSPORT_PACER_PPS` (with `WEBTRANSPORT_PACER_CLUMP` /
`WEBTRANSPORT_PACER_QUEUE_MS`) remains a documented fallback for processes
where no server passes the option. It is read on the pacer's first use, and
the option takes precedence when it comes first. The configuration is
committed only once the server that asked for it has been created, so a
`createServer` that fails (TLS, bind) does not consume it.

**Bounds.** `pps` is 1–1,000,000, `clump` 1–64 and `queueMs` 1–5000. An
option outside them fails `createServer` with `E_INVALID_ARGUMENT`. A
malformed or out-of-range `WEBTRANSPORT_PACER_*` value logs one warning and
falls back to its default: the rate falls back to off, the clump to 32 and the
window to 250. The schedule holds at most
`max(clump, floor(pps × queueMs / 1000))` targets. Even at one packet per
second with a 1 ms window, the default clump permits 32 targets. The
**64 MiB** byte limit charges each job's payload once, plus each target id's
UTF-8 length and 24 bytes per target. This is the pacer's own cap, separate from the `maxQueuedBytes*`
governors, which see a datagram only when the pacer hands it to a session.
Targets past either bound are refused in the admission envelope
(`E_QUEUE_FULL`). The whole surface is
experimental (`docs/SPEC.md`, "Experimental surfaces"). See
`crates/core/docs/egress-pacer.md` for how the schedule behaves.

## Transport defaults that changed for 1.0

Two native transport defaults changed after `1.0.0-rc.1`. Neither has a
public knob; both are recorded here so a capacity plan made against the
release candidate can be redone.

- **Per-connection datagram receive buffer: 256 KiB** (was 64 KiB). This is
  quinn's cap on inbound datagrams buffered per connection before the oldest
  are dropped. At 30k sessions the 64 KiB cap dropped datagrams under
  read-task contention. It is a ceiling, not an allocation: the worst case is
  256 KiB per connection that is not being read, on top of the flow-control
  budget in "Flow-control windows" above. The WASM engine uses the same cap
  since 1.0.0 (quinn's default, 1.25 MB, before), now that a WASM server
  also stops pulling datagrams while its session budget is full. What the
  buffer drops is counted in `datagramsDroppedTransportBuffer` (and
  `datagramsDropped`) on both engines, live, by a counter the vendored
  quinn-proto adds (`vendor/quinn-proto-fork/`, docs/FORK_MAINTENANCE.md).
- **The wtransport fork uses one datagram pump per connection.** The pump
  reserves the only channel slot before waiting on QUIC. After the first
  handoff, the serialized consumer can take a buffered datagram directly
  when the slot is empty and the pump is outside the read gate. It polls
  once and never waits on QUIC. The pump holds the same gate through
  publication so direct reads cannot overtake queued data. A decode error
  stops direct reads until the driver handles the error and a new pump
  publishes. This adds no queue capacity or per-packet tasks.
  `WTRANSPORT_DATAGRAM_PUMP=0` restores the inline path. It is an unsupported
  knob (see below), kept for paired A/B measurement.

## Cross-stream read group

Server-accepted incoming streams (bidi and uni) are read through one
process-level native **read group by default**. One Node-API crossing hands
JavaScript every queued stream's chunks. At high stream counts this replaces a
crossing per stream per read. Native server only: client streams and the wasm
backend always pull directly. Semantics are in `docs/SPEC.md` ("Cross-stream
read group").

- **Opt out with `WEBTRANSPORT_STREAM_READ_GROUP=0`.** It is read once at module
  load, and only the exact value `0` turns the group off. Every readable then
  pulls the addon directly, one crossing per read. Use it to rule the group in
  or out of a regression. It is supported and keeps its meaning across 1.x.
- **Memory is bounded by the same budgets as the direct path.** The group,
  like the direct pull, reads at most one chunk ahead: a stream's feeder makes
  one native read per read its consumer has outstanding, plus one after each
  chunk a waiting read took (Bun pulls a byte stream once for several waiting
  reads; `docs/SPEC.md`, "Read-ahead"). That chunk waits in the readable's
  queue still charged to `maxQueuedBytesGlobal` / `PerSession` / `PerStream`
  and shows in `queuedBytes`, so a session whose consumers all stall holds up
  to one chunk per stream there. Everything else a stalled reader has not
  asked for stays in the transport, under QUIC flow control and the same
  budgets. On top of that, the
  group holds at most one crossing in flight: up to 4096 entries and 1 MiB of
  payload. Each entry's native buffer and reservation are released as soon as
  its JavaScript copy exists. Per-stream state (a key and a feeder) leaves the
  group when the stream is released (dispose, reset, session close), whether
  or not it was ever read.

## Native server threads

All servers of a process, those created in Workers included, share one native
runtime (`wt-server`) with two threads. `WEBTRANSPORT_NATIVE_SERVER_WORKERS`
changes that count. It is supported and keeps its meaning across 1.x: an
integer from `1` to `1024`, default `2`. The upper bound only catches slips; it
is not advice. The library reads the setting once, when the first server
starts, so set it in the environment that starts the process. An invalid value
logs one warning on stderr and the default is used.

The C library and the Python and Swift packages read no environment. There each
engine has its own threads, and it is made with their number:
`wt_engine_config.server_threads` in C, `Engine(server_threads=...)` in Python
and `WebTransportEngine(serverThreads:)` in Swift. A number out of range is
refused. In C, `wt_experimental_set_knob` with the variable's name still replaces
the default of 2 for engines whose config names no number.

On Linux and macOS, if the system has fewer threads to give, for example under
a container's limit, servers run on those they got and no error is reported.
At least one thread must start. Without any, the first server is refused with
`E_INTERNAL`, and in C, Python and Swift its start can also wait until the engine
is shut down. Keep the number well below the limit, because the rest of the
process needs threads too. Do not rely on this on Windows: if the system refuses
a thread there with an error other than "try again", starting the first server
can hang.

**Leave it at 2 unless those two threads are saturated.** More threads cost CPU
and are not faster by themselves. Raise it when both `wt-server` threads sit
near 100% of a core (`top -H -p <pid>` on Linux) while the process has idle
cores and its JavaScript threads have time left. That takes several busy
Workers, each with its own server: one JavaScript thread usually saturates
first. Then try `4` and measure.

Measured with a 256-byte datagram echo over loopback on a 48-vCPU Linux host,
16 Workers with one server each, 20 sessions per server:

| Threads | Median RTT at 320,000/s | Median RTT at 480,000/s | CPU per echo at 480,000/s |
|---|---|---|---|
| 2 (default) | 7.1 ms | 15.3 ms | 21 µs |
| 3 | 0.6 ms | 3.0 ms | 23 µs |
| 4 | 0.4 ms | 0.6 ms | 24 µs |
| 8 | 0.4 ms | 0.7 ms | 33 µs |

With 8 Workers at 160,000/s the two default threads were 84% busy and had the
lowest median. When JavaScript was the bottleneck, more threads lowered
throughput (59,200/s at 2, 54,700/s at 4, 49,500/s at 8). The count does not
help p99: with 16 Workers it stayed at 31 ms or more at every setting, against
4 to 7 ms for 16 separate processes. Streams were not measured.

## Escape hatches

Three supported variables change how datagrams reach JavaScript or leave it.
All are read once per process (at addon load or module load), default to the
shipped path, and
exist so an operator can rule a regression in or out without a rebuild. They
are supported: they keep their meaning across 1.x. Use them for diagnosis, not
as a standing configuration.

- **`WEBTRANSPORT_DATAGRAM_BATCH`** (JavaScript side, default `64`). How many
  incoming datagrams one Node-API crossing hands JavaScript: `0` restores the
  pre-1.0 one-call-per-datagram path, `1`–`256` sets the batch size, larger
  values clamp to `256`, invalid values keep `64`. It also changes how much
  tail a consumer sees when the peer closes cleanly. Full table and semantics:
  `docs/SPEC.md`, "`WEBTRANSPORT_DATAGRAM_BATCH`".
- **`WEBTRANSPORT_PAYLOAD_DELIVERY=buffer-copy`** (native addon). By default,
  payloads of 256 KiB or less reach JavaScript as engine-owned `ArrayBuffer`
  copies. Their bytes are reported to the engine, so its garbage collector
  sees the pressure. Measured at 1000 datagrams/s, that keeps RSS flat. The
  pre-1.0 path, `buffer-copy` (`napi_create_buffer_copy`), never triggered a
  full collection under the same load and grew about 100 MB/h. Any other value
  keeps the default. Larger payloads keep the zero-copy handover either way.
- **`WEBTRANSPORT_DATAGRAM_SEND_SYNC=0`** (JavaScript side). By default,
  `session.sendDatagram()` first tries a synchronous, promise-free native
  send. It falls back to the parking Node-API call, which returns a promise,
  only when the session's byte budget is full. `datagramSendsAsync` in the
  server snapshot counts those fallbacks. `=0` sends every datagram through
  the parking call, as before 1.0. Each one hands JavaScript a promise that is
  a reference on the host event loop, so an echo server under overload can
  again outlive its own `close()`. Any other value keeps the default.

## Diagnostics and warning switches

Supported variables that change what the library prints or where it loads
from, never what it enforces. Each is read once per process, except
`WEBTRANSPORT_VERBOSE_PANICS`, `WEBTRANSPORT_LOG_EXPECTED_CHANNEL_CLOSES` and
`WEBTRANSPORT_SUPPRESS_INSECURE_SKIP_VERIFY_WARN`, which are read again each
time the event they govern happens, so changing them in a running process
takes effect.

Independently of these switches, native `error`-level log events also write
a bare `webtransport-native: [error]` line to stderr (no message: the
redaction policy applies, and the full event goes to your `log` hook). A peer
that fails handshakes in a loop makes one such event per attempt, so only the
process's first prints that line; later ones print at most one
`webtransport-native: [error] xN (error events since the last line)` summary
per second, counting every error event since the previous line. A
`webtransport-native: log event dropped (queue full or closed)` line means the
bounded log channel to your hook was full. Only the process's first dropped
event prints that line; later drops print at most one
`webtransport-native: N log events dropped (queue full or closed)` summary per
second, counting every drop since the previous line (drops after the last
summary print with the next drop). Neither can be turned off; set
`WEBTRANSPORT_NATIVE_STDERR_WARNINGS=1` to get the full text on stderr
instead.

| Variable | Default | Effect |
|---|---|---|
| `WEBTRANSPORT_NATIVE_ADDON_PATH` | unset | Load the native addon from this exact path instead of `prebuilds/` |
| `WEBTRANSPORT_METRICS_PREFIX` | `webtransport_` | Name prefix used by `metricsToPrometheus` (`METRICS_PREFIX`) |
| `WEBTRANSPORT_NATIVE_STDERR_WARNINGS=1` | off | Also write native `warn`/`error` log events straight to stderr, bypassing the bounded log channel (so they survive a connect storm) |
| `WEBTRANSPORT_VERBOSE_PANICS=1` | off | Print the payload of a contained native task panic, not just the one-line notice (a server created with `debug: true` prints it too) |
| `WEBTRANSPORT_STRICT_STREAM_ERRORS=1` | off | Rethrow a stream error that has no `error` listener (as an uncaught exception) instead of only warning; per-stream `strictStreamErrors` overrides it. Node streams only: a W3C facade stream reports its errors through its rejected promises and never warns or rethrows |
| `WEBTRANSPORT_SUPPRESS_UNHANDLED_STREAM_ERROR_LOGS=1` | off | Silence the `unhandled ... stream error` warning for streams with no `error` listener |
| `WEBTRANSPORT_SUPPRESS_READY_REJECTION_WARN=1` | off | Silence the warning when a facade closed during connect later sees `ready` reject |
| `WEBTRANSPORT_SUPPRESS_RUNTIME_VERSION_WARN=1` | off | Silence the startup warning for Bun versions with the known `WritableStream` leak |
| `WEBTRANSPORT_SUPPRESS_LOG_CALLBACK_WARN=1`, `WEBTRANSPORT_SUPPRESS_INSECURE_SKIP_VERIFY_WARN=1`, `WEBTRANSPORT_LOG_EXPECTED_CHANNEL_CLOSES=1` | off | See `SECURITY.md`, "Environment variables affecting security diagnostics" |

One standard variable changes what the library enforces:

| Variable | Default | Effect |
|---|---|---|
| `NODE_ENV=production` | unset | The root `createServer()` throws `E_TLS` for an empty `tls.certPem`/`tls.keyPem` instead of serving a generated self-signed development certificate; `tls.allowSelfSigned: true` overrides it. See `SECURITY.md`, "Safe defaults" |

## Reading batch diagnostics

In datagram batch mode, mean batch size divides materialized datagrams by
attempted batch reads, including EOF and failed reads. A reader that stops
mid-batch leaves the remaining materialized items counted as abandoned.
Legacy reads have a separate count. Use a fresh process for each mode.

For stream reads, mean bytes per crossing divides bytes by data crossings
only. EOF and error results count as terminal crossings. The crossing rate
includes both kinds. Reset the counters at the start of each measurement
window. These diagnostics are internal.

## Unsupported tuning knobs

The variables below exist for measurement campaigns. They are **not** part
of the supported surface: they may change meaning or disappear in any
release, and the getters that report their values back are internal
(`__TESTING__.serverInternals(server)`; see `docs/SPEC.md`, "Semver rules").
Leave them unset in production. Each one is read once per process, except
`WEBTRANSPORT_DISABLE_ALLOCATOR_RELIEF`, which is read at every drained server
close. An invalid
value logs one `webtransport-native: warning: ...` line on stderr and the knob
falls back to its default. The process is never aborted.

The C library reads no environment variables. `wt_experimental_set_knob` sets the native ones by these
names, before the first engine is created, and `wt_experimental_read_reports` gives the warnings.

| Variable | Default | Accepted values |
|---|---|---|
| `WEBTRANSPORT_NATIVE_SERVER_RECV_RUNTIME` | `shared` | `shared` \| `dedicated` (endpoint driver on its own thread) |
| `WEBTRANSPORT_NATIVE_ACK_CADENCE` | `default` | `default` \| `relaxed` (requests ACK_FREQUENCY from the client with an ack-eliciting threshold of 10 and a maximum ACK delay of 100 ms) |
| `WEBTRANSPORT_NATIVE_UDP_SEND_BATCH` | `0` (off) | `0` or `2..=1024` (cross-connection `sendmmsg` batch) |
| `WEBTRANSPORT_NATIVE_UDP_SEND_BATCH_WAIT_US` | `0` | `0..=5000` |
| `WEBTRANSPORT_NATIVE_UDP_SEND_EAGAIN_MODE` | `wait` | `wait` \| `drop` |
| `WEBTRANSPORT_NATIVE_REFLECT_RING_BYPASS` | `0` | `0` \| `1` (internal datagram reflector only) |
| `WEBTRANSPORT_NATIVE_SEND_PATH_DIAGNOSTICS` | `0` | `0` \| `1` (process-wide send-path phase banks) |
| `WEBTRANSPORT_NATIVE_SERVER_UDP_SNDBUF_BYTES` | unset | `0` or `65536..=67108864` |
| `WTRANSPORT_DATAGRAM_PUMP` | pump on | `0` selects the legacy inline datagram read |
| `WEBTRANSPORT_PACER_NICE`, `WEBTRANSPORT_PACER_SCHED` | unset | thread priority of the (experimental) egress pacer: a nice value, or `rr:<prio>` |
| `WEBTRANSPORT_DATAGRAM_BATCH_DIAGNOSTICS` | off | `1` arms per-process incoming-datagram batch counters, readable only through `__TESTING__` (JavaScript side, read at module load) |
| `WEBTRANSPORT_STREAM_BATCH_DIAGNOSTICS` | off | `1` accumulates per-process stream-chunk crossing counters, readable only through `__TESTING__` (JavaScript side) |
| `WEBTRANSPORT_CLIENT_DATAGRAM_RETAIN` | on | `0` copies every received client datagram instead of retaining large transport buffers; read once, at the process's first `connect` |
| `WEBTRANSPORT_DISABLE_ALLOCATOR_RELIEF` | off | `1` disables explicit allocator relief in `releaseNativeMemory()`, including the purge-disabled RSS campaign and cycle controls |

Two cases are refused at `createServer` rather than replaced by a default,
because the request itself cannot be honoured. Both fail with a recoverable
`E_INTERNAL: server startup failed: ...`, never an abort:

- `WEBTRANSPORT_NATIVE_UDP_SEND_EAGAIN_MODE=drop` together with a non-zero
  `WEBTRANSPORT_NATIVE_UDP_SEND_BATCH` (two valid values that conflict);
- a well-formed `WEBTRANSPORT_NATIVE_SERVER_UDP_SNDBUF_BYTES` that the OS caps
  below the requested size at bind.

A *malformed* `WEBTRANSPORT_NATIVE_SERVER_UDP_SNDBUF_BYTES` warns and falls
back like every other knob.

With `WEBTRANSPORT_NATIVE_UDP_SEND_BATCH` on, a send error the kernel reports
for one datagram does not always end the endpoint. As quinn-udp does, the
batched sender skips the datagram as a lost packet, and QUIC retransmission
recovers it, when the error is `EMSGSIZE` (an MTU probe larger than the path)
or a transient refusal: `ENOBUFS`; `ECONNREFUSED`, `EHOSTUNREACH` or
`ENETUNREACH` reported by ICMP; `EPERM` from a packet filter (an iptables or
nftables reject, a BPF cgroup hook); or `EINVAL` for one datagram's
arguments. A `sendmmsg` batch refused with `EINVAL` or `EIO` is how Linux
refuses GSO, so it is first retried one segment at a time and only a segment
the fallback cannot send either is skipped. This applies to `sendmmsg`
batches, the one-at-a-time fallback and the reflector's priority send alike.
The datagrams after the refused one are still sent. Transient skips are
counted in the internal `udpSendBatchTransientDropped` metric. Every other
error (`EBADF`, say) still latches and ends the endpoint.

## Sizing the JS read side (stream tail latency)

Everything a stream delivers to JavaScript is surfaced by **one event loop**,
and app-observed tail latency is a queueing function of that thread's
utilization — it degrades *nonlinearly* as the loop approaches saturation. The
mechanism was measured end-to-end (2026-08-25, T-100 shape: 100 bidi streams,
3 Mbps each direction, ~26.4k frames/s aggregate): with loop headroom the
app-level p99 is **2.5 ms**; starving the same workload's CPU produced 5.2 ms
at ~82 % and 11.5 ms at ~95 % utilization; and the graded run on a slower
4-core host, where the benchmark conductor ran inside the server process and
the host sat at ~87.7 %, measured **348 ms** — a ~140× tail inflation with
near-identical throughput. Wire-level delivery was 17 ms p99 throughout: the
frames arrive; a saturated loop just doesn't run your callback.

The rules that follow from the measurements, in order of leverage:

1. **Keep the reader loop below ~80 % of a core.** On the reference hardware
   (dedicated Intel vCPU), 100 tunnels of the shape above cost 0.9–1.15
   cores of loop time — plan roughly **70 such streams per JS process** and
   shard processes beyond that. The simplest multi-process layout gives
   each process its own port (or address) and hands clients the exact URL
   through DNS or your own rendezvous. Sharing one port takes `reusePort` +
   `quicLb` + `reusePortSteering` with the CID-steering eBPF program
   (Linux, [`quic-lb.md`](quic-lb.md)); `reusePort` alone hashes the
   4-tuple and breaks sessions on a client address change. Watch the
   loop's own utilization, not host CPU: the host can be 90 % idle while the
   one loop that matters is critical.
2. **Drain latency-critical streams with a native sink
   (`openReadSink`).** A native task timestamps stream data into a
   SharedArrayBuffer ring that a `SinkReader` in a Worker consumes with zero
   event-loop crossings on the hot path (`docs/RFC_STREAM_SINK.md`). The
   productized path reproduces the harness result: at 90 % loop saturation
   the facade read path measured p50 5.2 ms / p99 9.5 ms while the sink held
   p50 0.7 ms / p99 2.3 ms — flat against its unsaturated numbers
   (`tools/load/bench-sink.ts`; local macOS run, the authoritative gate is
   the Linux dedicated runner). Open the sink before consuming the stream's
   readable, post `handle.buffer`/`handle.descriptor` to your Worker, and
   size `ringBytes` for your burst tolerance — `overflow: 'block'` (default)
   throttles the sender losslessly via QUIC flow control when the ring
   fills; `'drop-newest'` never blocks the wire and discloses counted gaps.
   The wasm backend exposes the same API as shape parity only: its producer
   runs on the main loop, so it cannot isolate latency from saturation.
3. **Worker threads help the processing, not the delivery.** Offloading
   parse/deframe work to workers reduces loop load, but the read callback
   itself still lands on the one loop — workers alone cannot fix a saturated
   reader. (The sink in rule 2 is the exception by construction: delivery
   itself moves off the loop.)
4. **`WEBTRANSPORT_STREAM_BATCH_BYTES` is damping, not prevention.** Batching
   coalesces only what has accumulated: a keeping-up reader measured 1.07
   frames per crossing (no benefit — 11.0 vs 11.5 ms p99 at 95 %
   utilization, identical CPU). It softens a backlog once you are already
   behind; it does not keep you out of the critical region.

## Known limitations and compatibility

- Client `connect()` surface: datagrams, bidi/uni streams, metrics, configurable limits
- Configured target matrix: macOS + Linux + Windows (arm64/x64 on macOS, x64 on Linux/Windows)
- Configured runtime matrix: Bun 1.5.x, Node, Deno
- Node-API addon portability applies across the configured runtime matrix

## Public internet deployment

- **UDP firewalling**: Allow inbound UDP on your WebTransport port (e.g. 443). Many cloud providers require explicit security-group rules for UDP.
- **Certificates**: Use a valid TLS cert (e.g. Let's Encrypt). SAN must include the hostname clients use. Self-signed works only for dev/testing.
- **Browser failure modes**: CORS does not apply to WebTransport. Common issues: wrong URL scheme (must be https://), cert mismatch, UDP blocked by network.

## Deployment notes
- Run the runtime process as a dedicated service user.
- Use systemd on Linux; ensure Restart=on-failure.
- Collect logs centrally; scrape metrics via exposed endpoint (if you add one) or poll metricsSnapshot.

## Multi-process binds (`reusePort`)

*Experimental: may change in a 1.x minor (`docs/SPEC.md`, "Experimental surfaces").*

`createServer({ reusePort: true })` sets `SO_REUSEPORT` on the bind socket so
several server processes can listen on one port. It is **native-backend only**
(the WASM backend has its own options type and owns no socket) and **unix
only**: on a platform without `SO_REUSEPORT` the call throws
`E_UNSUPPORTED_ARGUMENT` rather than binding without it. It also requires an
explicit `port` — `port: 0` throws `E_INVALID_ARGUMENT`, since each instance
would get its own ephemeral port and share nothing.

**The flag alone is not a load-balancing answer.** Read these two before
turning it on:

- **4-tuple hashing breaks long-lived sessions.** Plain kernel steering picks a
  group member by hashing the packet's source/destination address and port. A
  QUIC connection survives a client address change by design (the connection ID
  identifies it, not the 4-tuple), but the kernel does not read connection IDs
  — after a NAT rebind or a client interface change the same connection hashes
  to a *different* process, which does not recognize it. The connection does not
  close: it **stalls until the idle timeout expires (60 s by default,
  `crates/core/src/limits.rs:47`)**, so what the application sees is a hang
  followed by a timeout, not a clean drop. The mechanism was traced in
  quinn-proto's source; [`scenarios/deployment.md`](scenarios/deployment.md)
  ("What not to do") summarizes it.
  The same argument applies to plain ECMP.
- **Group membership changes re-hash the whole group.** Adding or removing a
  socket changes the hash distribution for every flow, not just new ones.
  Restarting one instance therefore re-steers surviving connections that belong
  to its *siblings*, so a routine rolling restart drops sessions fleet-wide.

What the flag is for:

- **eBPF-steered topologies.** An `SK_REUSEPORT` program attached to the group
  can pick the socket by reading the QUIC connection ID's server-ID bytes
  instead of the 4-tuple, which is rebind-stable. That requires the server to
  encode a server ID in the connection IDs it issues.
- **Benchmarks and load-generation rigs**, where sessions are short and
  distribution does not have to be stable.

Neither the rebind failure nor the restart re-hash has been measured on this
project's rigs; both are deductions from RFC 9000 §5.1/§9 and the kernel's
documented reuseport behavior. Distribution across the group is the kernel's,
not this library's: Linux hashes across members, BSD/macOS delivers to the last
binder.

The deployment patterns, including the one-port sharded setup with eBPF
steering, are walked through in [`scenarios/deployment.md`](scenarios/deployment.md);
the measured sizing figures are in [`CAPACITY.md`](CAPACITY.md) and the wire
format in [`quic-lb.md`](quic-lb.md).

## QUIC-LB connection IDs (`quicLb`)

*Experimental: may change in a 1.x minor (`docs/SPEC.md`, "Experimental surfaces").*

`reusePort` gives you a group of processes on one port; `quicLb` gives the
thing steering that group something rebind-stable to steer *by*. With

```ts
createServer({
  port: 4433,
  quicLb: { serverId: new Uint8Array([0x00, 0x07]), nonceLen: 8 },
  tls, onSession,
});
```

every connection ID this instance issues carries `00 07` in the clear, so an
`SK_REUSEPORT` eBPF program or an external L4 balancer can read the backend out
of the packet header instead of hashing the 4-tuple. That is what makes the
steering survive a client's NAT rebind: the connection ID is the connection's
own name and travels with it, while the 4-tuple does not.

**Native backend only** — the WASM backend has its own options type and issues
no connection IDs of its own. Absent, the option changes nothing: quinn's
opaque 8-octet connection IDs are the default.

### The layout

Written against **draft-ietf-quic-load-balancers-21**, the **keyless**
configuration of §5.3:

```text
first octet   3 config-rotation bits + 5 random bits    §3.1, §3.3
server ID     serverId.length octets, >= 1              §5.3
nonce         nonceLen octets, >= 4, random per CID     §5.4
```

`serverId.length + nonceLen` must be 19 or less, because QUIC v1 caps
connection IDs at 20 octets and the first one is spent on the first octet. The
keyed configuration is the same format with the plaintext block encrypted; it
is a later option, not a different scheme.

### `nonceLen` is required on purpose

Nothing in the connection ID encodes the nonce length or the server-ID length —
a balancer learns both from its own configuration. A default here would let the
server write one layout while the balancer decodes another, and the symptom
would be traffic landing on arbitrary backends, which reads as a flaky network
rather than as a misconfiguration. So `nonceLen` has no default and an absent
one throws `E_INVALID_ARGUMENT`. Every other bound is checked the same way, in
JS, before the addon is touched.

`configRotation` (0–6, default 0) labels which configuration generation issued
a connection ID, so a fleet can roll to new parameters while connections issued
under the old ones stay routable. `7` (0b111) is reserved for unroutable
connection IDs (§3.2) and is rejected.

### Cost 1: the topology is in cleartext

The draft states the tradeoff in its own words (§5.3): "failure to define a key
means that observers can determine the assigned server of any connection,
significantly increasing the linkability of QUIC address migration." Anyone on
the path can tell which backend serves a connection, count your fleet, and link
a connection across a migration that QUIC otherwise makes unlinkable. That is
the price of keyless routing; the keyed configuration is what buys it back, and
it is not built.

### Cost 2: bytes on every packet

A QUIC-LB connection ID is `1 + serverId.length + nonceLen` octets — **11** for
the example above, **6** at minimum, up to 20 — against quinn's **8**-octet
default. Once the client adopts a server-issued connection ID, that difference
is paid on the destination-CID field of **every short-header packet** in both
directions, for the life of the connection.

Put against this rig's measured egress, that is small but not free. G7's stream
cell moved **1.2498 Gbps** with byte-exact ledgers (the run's 79.1% host-CPU
maximum was measured on a *different* cell, B-1k; see
[`CAPACITY.md`](CAPACITY.md)); at the ~1,400-byte datagrams that path carries,
three extra header octets is roughly **0.2%** of the wire bytes, and G3's egress cell ran with GSO
and GRO active at 64 segments, so the added bytes ride the same syscalls rather
than costing new ones. The overhead has **not been isolated in a
measurement**; the G6 sharded cells ran with `quicLb` on, but nothing compared
them with it off. Size a minimal `nonceLen` (4) and a minimal `serverId` if your
fleet is small and the bytes matter; note that a short nonce shrinks the
unlinkability budget §5.4 asks you to keep.

### Reading connection IDs on the balancer side

The package exports the decoders, pure and addon-free, so an eBPF loader or a
routing test can read a connection ID without opening a socket:

```ts
import {
  decodeQuicLbServerId,
  decodeQuicLbConfigRotation,
} from "@webtransport-bun/webtransport";

const serverId = decodeQuicLbServerId(cid, 2); // null if the CID is too short
const rotation = decodeQuicLbConfigRotation(cid); // 7 means unroutable (§3.2)
```

`serverIdLen` is yours to supply from configuration; it is never on the wire.

### What it does not do

The first flight is still unrouted by connection ID: the client picks its own
random destination CID for the Initial, so routing falls back to the 4-tuple
until the server's CID is adopted, and a rebind inside that window still breaks
the connection. See disclosure (b) in the capacity document. Rotation, Retry,
version negotiation, and the unroutable codepoint are all the balancer's
problem, not this option's.

A worked configuration — how `reusePort` + `quicLb` + an eBPF steering program
compose on one box, and how `quicLb` composes with an external L4 balancer
across machines — is in [quic-lb.md](quic-lb.md), with a reference
`SK_REUSEPORT` program (an example, not a shipped component) in
[examples/quic-lb/](https://github.com/vmeansdev/webtransport-bun/blob/main/examples/quic-lb/README.md).

---

## Runbook: Rollback to known-good release

Use when a release introduces critical regressions (crashes, data corruption, security issues) and reverting code is not immediately feasible.

### Trigger conditions

- Critical bug or security issue in the current release discovered post-publish
- Production incidents traced to the latest release
- Decision by maintainers to revert users to a previous stable version

### Prerequisites

- GitHub CLI (`gh`) installed (for local drill) or access to run the `rollback` workflow
- Identify the known-good release tag (e.g. `v0.3.0`) from release history.
  The target must also exist on npm (`bun pm view @webtransport-bun/webtransport versions`):
  the `v1.0.0-rc.N` releases are GitHub pre-releases only, so pinning users to
  one of them fails.

### Option A: CI workflow (recommended)

1. Open **Actions → rollback** workflow.
2. Click **Run workflow**.
3. Enter the rollback target tag (e.g. `v0.3.0`).
4. Run the workflow.
5. On success: the job summary contains the exact pin command. Proceed to **Operator action** below.

### Option B: Local script

```bash
./scripts/rollback-drill.sh v0.3.0
```

Requires the `gh` CLI (authenticated) and `npm`. The drill is read-only. It
validates the tag shape, fails if the target version is not on npm, verifies the
release assets against `SHA256SUMS`, compares the release tarball with the
integrity npm reports (skipped when the release has no `.tgz`), and prints the
dist-tag and deprecate commands as a dry run that it does not execute.
`--no-npm` skips the registry checks and `--npm-only` skips the asset download.
The rollback procedure itself, and the first API-compatible target for a bad
`1.0.0`, are in [`RELEASE_CHECKLIST.md`](RELEASE_CHECKLIST.md) ("Rollback").

### Operator action (after validation)

Instruct users to pin to the validated release:

```bash
bun add @webtransport-bun/webtransport@<VERSION>
npm i @webtransport-bun/webtransport@<VERSION>
pnpm add @webtransport-bun/webtransport@<VERSION>
yarn add @webtransport-bun/webtransport@<VERSION>
```

Example: for rollback target `v0.3.0`, users run:

```bash
bun add @webtransport-bun/webtransport@0.3.0
npm i @webtransport-bun/webtransport@0.3.0
pnpm add @webtransport-bun/webtransport@0.3.0
yarn add @webtransport-bun/webtransport@0.3.0
```

### Expected validation signals

- **Target is on npm**: the drill exits non-zero if `@webtransport-bun/webtransport@<VERSION>` is not published
- **Checksum verification passes**: `shasum -a 256 -c SHA256SUMS` exits 0
- **Tarball matches npm**: the release `.tgz` integrity equals npm's `dist.integrity`
- **Assets present**: `SHA256SUMS`, the package tarball
  `webtransport-bun-webtransport-<VERSION>.tgz`,
  `webtransport-native.{darwin-arm64,darwin-x64,linux-x64-gnu,win32-x64-msvc}.node`,
  and `interop-evidence.json` / `parity-evidence.json`. That full set exists
  from `v0.3.0` on. Older releases carry less: none before `v0.3.0` has the
  Windows addon, `v0.2.0` has no tarball, and `v0.1.0` has only
  `SHA256SUMS` and the darwin and linux addons.
- **SHA256SUMS exists**: Required; releases before the combined checksum change may not have it (run a new release first if needed)

### Follow-up

- Open an issue to track the regression and fix
- Consider deprecating the bad release on npm: `npm deprecate @webtransport-bun/webtransport@<bad_version> "Critical regression; use <known_good_version>"`
- Cut a patch release once the fix is merged and tested

### Sustained high-rate UDP reception

For a busy server where the shared runtime falls behind on socket reads,
set `WEBTRANSPORT_NATIVE_SERVER_RECV_RUNTIME=dedicated` before startup.
This gives each endpoint a reader thread. Connection work stays on the
existing server runtime. Budget the additional thread per endpoint and
compare UDP drops, actual delivery and process memory under the same load.
A larger kernel queue alone cannot compensate for sustained reader starvation.
