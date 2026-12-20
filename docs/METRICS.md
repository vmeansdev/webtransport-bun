# Metrics reference

All metrics are exposed via `server.metricsSnapshot()` and `session.metricsSnapshot()`.

## Prometheus export

Use `metricsToPrometheus(snapshot, labels?)` to produce Prometheus exposition format. See `docs/OPERATIONS.md` for scrape setup.

It emits exactly these series (prefix `webtransport_`, overridable with
`WEBTRANSPORT_METRICS_PREFIX`; `labels` such as `{ server_id: "main" }` are added to
every series). A valid label name is emitted as given (no camelCase
conversion); in any other name every character outside `[A-Za-z0-9_]` becomes
`_`, and a name that then starts with a digit gets a leading `_` (`server-id`
becomes `server_id`, `9x` becomes `_9x`). Two names that end up equal (say
`server-id` and `server_id`) give a series with a duplicate label, which
Prometheus rejects, so pass valid names. The shipped alert rules in `ops/prometheus-alerts.yml`
aggregate `by (server_id)`: use `server_id`, or those aggregations collapse
every server into one group. Snapshot fields not listed here are available from
`metricsSnapshot()` only.

| Series | Type | Meaning |
|---|---|---|
| `webtransport_sessions_active` | gauge | Current open sessions |
| `webtransport_handshakes_in_flight` | gauge | Handshakes in progress |
| `webtransport_streams_active` | gauge | Active streams |
| `webtransport_session_tasks_active` | gauge | Internal session tasks |
| `webtransport_stream_tasks_active` | gauge | Internal stream tasks |
| `webtransport_queued_bytes_global` | gauge | Queued receive bytes plus queued stream-send bytes, server-wide (see `queuedBytesGlobal`) |
| `webtransport_datagrams_in` | counter | Datagrams received |
| `webtransport_datagrams_out` | counter | Datagrams sent |
| `webtransport_datagrams_dropped` | counter | Datagrams dropped (sum of the drop causes below) |
| `webtransport_datagrams_dropped_transport_buffer` | counter | The share of `datagrams_dropped` the transport evicted from a full receive buffer (`datagramsDroppedTransportBuffer`), live |
| `webtransport_backpressure_wait_total` | counter | Server datagram sends that found the byte budget full and waited, each counted once however often it is retried |
| `webtransport_backpressure_timeout_total` | counter | Server datagram sends that timed out waiting for byte budget (stream writes are in `stream_write_timeout_total`) |
| `webtransport_stream_write_wait_total` | counter | Stream writes that had to wait to be taken, each counted once (`streamWriteWaitCount`) |
| `webtransport_stream_write_timeout_total` | counter | Stream writes that failed at their own deadline with `E_BACKPRESSURE_TIMEOUT` (`streamWriteTimeoutCount`) |
| `webtransport_rate_limited_total` | counter | Handshakes, stream opens and incoming datagrams refused by a per-IP rate limit |
| `webtransport_limit_exceeded_total` | counter | Sessions rejected by limits |
| `webtransport_streams_abandoned_total` | counter | Native only: stream slots released by garbage collection because the application never read the stream to the end, stopped it or destroyed it. Not emitted on WASM. |
| `webtransport_tls_sni_cert_selections_total` | counter | Handshakes served by a hostname-specific SNI cert |
| `webtransport_tls_default_cert_selections_total` | counter | Handshakes served by the default certificate |
| `webtransport_tls_unknown_sni_rejected_total` | counter | Handshakes rejected because SNI matched no configured hostname |
| `webtransport_handshake_latency_seconds` | histogram | Handshake latency: first Initial to CONNECT accepted |
| `webtransport_datagram_enqueue_latency_seconds` | histogram | Datagram enqueue latency |
| `webtransport_stream_open_latency_seconds` | histogram | Stream open latency |

## Server metrics

| Field | Type | Description |
|-------|------|-------------|
| nowMs | number | Wall-clock time the snapshot was taken, in milliseconds since the Unix epoch. Use it to turn two snapshots' counter deltas into rates. |
| sessionsActive | number | Current open sessions |
| handshakesInFlight | number | Handshakes in progress |
| streamsActive | number | Active streams (bidi + uni); a refused stream (cap or rate limit) counts on neither engine. A stream this side opened and then dropped without closing differs: native gives its slot back when the stream object is garbage-collected, wasm keeps it until the stream or its session ends, so after a collection native can read lower |
| sessionTasksActive | number | Native: internal session tasks. WASM has no tasks: an alias of `sessionsActive`, kept because the shared snapshot type and the Prometheus export carry it |
| streamTasksActive | number | Native: internal stream tasks. WASM has no tasks: an alias of `streamsActive`, as above |
| datagramsIn | number | Datagrams received. Native counts dropped ones too (`datagramsDropped`); WASM counts only delivered ones. Neither counts a datagram the transport holds while the server is not pulling (a full session budget): it is counted when it is pulled, or in `datagramsDroppedTransportBuffer` if the transport evicts it first |
| datagramsOut | number | Datagrams sent |
| datagramsDropped | number | Inbound datagrams dropped: at ingest (oversize, datagram rate-limit, or queued-bytes budget), or evicted by the transport's full receive buffer before ingest pulled them (`datagramsDroppedTransportBuffer`). WASM also counts here a datagram that arrives on a connection for no live session (one that has ended while its pooled connection lingers). Native identity: this equals the five reason fields below when those fields are present. A datagram still in the transport's receive buffer when the session ends, by either side's close or by `server.close()`, is delivered nowhere and counted nowhere (not in `datagramsIn` either), on both engines (native drops it with the connection; a WASM server drops it when the connection's last session ends, and until 1.0.0 counted it here). WASM still counts one that arrives after that. One that waits in the session's queue unread at session end is neither delivered nor counted |
| datagramsDroppedTooLarge | number? | Inbound datagram larger than the server's `maxDatagramSize`, dropped at ingest after the rate check and counted in `datagramsDropped` too. Native and WASM (WASM up to 1.0.0-rc.5 delivered such a datagram and omitted the field). A client delivers an inbound datagram over its own `maxDatagramSize` on both engines and counts nothing. |
| datagramsDroppedQueueSession | number? | Native ingest refuses a datagram when the per-session byte budget is exhausted or the 2,048-entry receive channel is full. Omitted on WASM. |
| datagramsDroppedTransportBuffer | number? | Both engines: received datagrams the QUIC transport evicted, oldest first, from a server connection's full 256 KiB datagram receive buffer, which fills while a session's budget is full and the server stops pulling. Counted in `datagramsDropped` too. Live: the transport counts each eviction (`ConnectionStats::datagrams_dropped` in the vendored quinn-proto, `vendor/quinn-proto-fork/`), and every `metricsSnapshot()` adds what each open connection evicted since the previous one; a connection's end adds its remainder, so ended sessions stay counted. Reading it costs one transport-stats read per open connection per snapshot and nothing per datagram. A pooled WASM connection reports its sessions' evictions together. |
| datagramsSkippedQueueFull | number? | Native ingest: times the session task parked `receive_datagram` because remaining session slack could not fit `maxDatagramSize`. If the entire session budget is smaller than that maximum, ingest instead attempts a reservation for the actual payload. Count each park once. Not part of the drop-reason identity. Omitted on WASM. |
| datagramsDroppedQueueGlobal | number? | Native ingest: global queued-bytes budget. Omitted on WASM. |
| datagramsDroppedRateLimited | number? | Native ingest: per-IP datagram ingress rate limit. Also counted in `rateLimitedCount`. Omitted on WASM. |
| queuedBytesGlobal | number | Server-wide sum of two separately capped counters: queued receive bytes (datagrams in both directions, up to `maxQueuedBytesGlobal`, plus stream receives, up to half of it) and queued stream-send bytes (up to half of it). It can therefore read at most 1.5 × `maxQueuedBytesGlobal`, and a workload that exhausts only the stream-receive budget reads 50%. See `docs/OPERATIONS.md`, "Alert rules". |
| backpressureWaitCount | number | Server datagram sends that waited for byte credit or for a preceding send, including empty payloads behind a predecessor. Each waiting send counts once, however often it is retried and whether it is then sent or times out (docs/SPEC.md, `sendDatagram()` semantics). A send that rejects at once with `E_QUEUE_FULL` does not wait and is not counted |
| backpressureTimeoutCount | number | Server datagram sends that waited for the full `backpressureTimeoutMs` and rejected with `E_BACKPRESSURE_TIMEOUT`. This and `backpressureWaitCount` count the same events on native and wasm (docs/SPEC.md, `sendDatagram()` semantics); client sends count in neither, including native clients waiting for send-channel capacity. Stream writes count in neither on either engine: they have their own two counters below |
| streamWriteWaitCount | number | Both engines: stream writes on this server's sessions that could not be taken at once and had to wait, each counted once however long or often it waits. See "Stream write waits and timeouts" below |
| streamWriteTimeoutCount | number | Both engines: stream writes on this server's sessions that failed at their own deadline with `E_BACKPRESSURE_TIMEOUT`. Each is also in `streamWriteWaitCount`. See "Stream write waits and timeouts" below |
| datagramMirrorCalls | number? | Native only: `server.sendDatagramMirror()` calls served. Never counted in `datagramSendsAsync` — the mirror hands JavaScript no promise, so it creates none of the host-loop exposure that counter names. Omitted on WASM. |
| datagramMirrorTargets | number? | Native only: targets those mirror calls **attempted** (an over-cap tail is reported, never attempted, and is not counted here). Delivery is per-session `datagramsOut`, which the mirror increments exactly as every other send path does, so a mirrored datagram is indistinguishable from a looped one there. Omitted on WASM. |
| datagramMirrorPacedCalls | number? | Native only: `server.sendDatagramMirrorPaced()` calls served. Its own meter rather than a share of `datagramMirrorCalls`, because the two envelopes report different things — delivery and admission to the egress pacer's schedule — and a counter that summed them would name neither. Omitted on WASM. |
| datagramMirrorPacedTargets | number? | Native only: targets those paced calls **offered to admission**. `offered − admitted` is the pacer's own `refusedTargets`; delivery stays per-session `datagramsOut`. Omitted on WASM. |
| mirrorReportsDropped | number? | Native only: deferred mirror reports lost to overflow of the fixed 4,096-entry ring `server.readMirrorReports()` drains — the visible cost of polling too slowly. Process-wide, like the pacer's schedule, so a second server in the process reads the same number. `drained + this` reconciles against the pacer's `deferredFailures`. Omitted on WASM. |
| datagramSendsAsync | number? | Native only: single sends that fall back to the parking Node-API call, plus each prepared element submitted to the batch send path after session lookup. A batch shares one promise across its elements. This measures exposure to host event-loop references, independently of send success. It is not a latency signal. Omitted on WASM. |
| streamsAbandoned | number? | Native only: streams whose slot was released only when the garbage collector finalised them, because the application never read them to the end, stopped them or destroyed them. Above zero is a stream leak in the application (docs/OPERATIONS.md, "Abandoned streams"). Omitted on WASM, where a dropped stream keeps its slot until its session closes and is never released by garbage collection. |
| sessionsClosedByIdle | number? | Native only: sessions the QUIC idle timeout ended (peer went away). Omitted on WASM. |
| sessionsClosedByReap | number? | Native only: sessions this server ended itself while shutting down. Omitted on WASM. |
| sessionsClosedOther | number? | Native only: every other way a session ended (peer close, transport error). Omitted on WASM. |
| nativeAsyncOpsPending | number? | **Diagnostic** (see below). Native only: unsettled Node-API async operations this server still owns. Non-zero after `close()` resolves means the addon still holds the host event loop open. Omitted on WASM. |
| sinksActive | number? | **Experimental.** Native only, process-wide: stream sinks (`openReadSink`) currently running in this process, on client and server streams alike. Returns to 0 once every sink has ended; a sink leak gauge. Omitted on WASM. |
| sinkDroppedRecords | number? | **Experimental.** Native only, process-wide and cumulative: records dropped by sinks in `overflow: "drop-newest"` mode. Each sink also discloses its drops in-band as `drops` records. Omitted on WASM. |
| nativeSessionRegistryEntries, nativeTrackedTasks, nativeRateLimitEntries, nativeBidiHandlesLive, nativeUniSendHandlesLive, nativeUniRecvHandlesLive | number? | **Diagnostic** (see below). Native only: live sizes of the addon's registries and handle tables. Use them as leak gauges: after load stops they should return to their idle values. Omitted on WASM. |
| rateLimitedCount | number | Refusals by any per-IP rate limit: handshakes (token bucket and per-IP/per-prefix burst), stream opens, and incoming datagrams dropped by the datagram ingress bucket (also in `datagramsDroppedRateLimited`) |
| limitExceededCount | number | Admissions refused at a cap: sessions (maxSessions, maxHandshakesInFlight), handshakes dropped because they ran out of handshakeTimeoutMs, and streams refused at `maxStreamsGlobal` or a per-session stream cap. An open with `waitUntilAvailable` counts its refusal once however long it waits, on both engines (wasm counted every retry until 1.0.0) |
| sniCertSelections | number | Handshakes served by hostname-specific SNI certificates |
| defaultCertSelections | number | Handshakes served by the default certificate |
| unknownSniRejectedCount | number | Handshakes rejected because SNI did not match a configured hostname |
| handshakeLatency | HistogramSnapshot? | Server handshake duration histogram; see "Latency histograms" below. Native only; omitted on WASM |
| datagramEnqueueLatency | HistogramSnapshot? | Server `sendDatagram()` enqueue duration histogram; see "Latency histograms" below. Native only; omitted on WASM |
| streamOpenLatency | HistogramSnapshot? | Server stream-open duration histogram; see "Latency histograms" below. Native only; omitted on WASM |

After `server.close()` resolves, the snapshot keeps the final value of every
cumulative counter on both engines (`datagramsIn`, `datagramsOut`, the
`datagramsDropped` family, `rateLimitedCount`, `limitExceededCount`, the SNI
counters, the backpressure counters and the stream write counters), and the live gauges
(`sessionsActive`, `handshakesInFlight`, `streamsActive`, `queuedBytesGlobal`)
read 0. Until 1.0.0 a WASM server read its engine-held counters (every one
above except `datagramsIn`, `datagramsOut` and the backpressure counters) as 0
once closed.

### Diagnostic fields

`nativeSessionRegistryEntries`, `nativeTrackedTasks`, `nativeRateLimitEntries`,
`nativeBidiHandlesLive`, `nativeUniSendHandlesLive`, `nativeUniRecvHandlesLive`
and `nativeAsyncOpsPending` report the addon's own bookkeeping. They are on the
public snapshot so leak checks can read them, but they describe the
implementation, not the protocol: the name and presence of each may change in
a minor release, unlike the other fields of this table (`docs/SPEC.md`,
"Semver rules"). Read them for diagnosis; do not build alerts or dashboards
that fail when one disappears.

`nativeSessionRegistryEntries` counts both live server sessions and sessions
whose local close is still tracked. It falls when their transport cleanup
removes the entry. A closing session has already stopped accepting new work.

## Session metrics

`session.metricsSnapshot()` on a server or client session returns a
`SessionMetricsSnapshot`:

| Field | Type | Description |
|-------|------|-------------|
| datagramsIn | number | Native server counts incoming packets including subsequent drops. Native client counts successful reader-queue handoffs, excluding drops and without waiting for application reads. WASM counts delivery. |
| datagramsOut | number | Datagrams this session sent |
| streamsActive | number | Open streams (bidi + uni) on this session |
| streamWriteWaitCount | number | This session's stream writes that had to wait to be taken, each counted once, on server and client sessions of both engines. A server session's count is also part of the server's `streamWriteWaitCount` |
| streamWriteTimeoutCount | number | This session's stream writes that failed at their own deadline with `E_BACKPRESSURE_TIMEOUT`, on server and client sessions of both engines; also part of the server's `streamWriteTimeoutCount` |
| queuedBytes | number | Server session: this session's queued receive bytes plus queued stream-send bytes, the per-session counterpart of `queuedBytesGlobal` (so it can exceed `maxQueuedBytesPerSession` the same way). Bytes of a peer stream the application has not taken yet are not counted on either engine: they wait in the QUIC receive window until it is taken (a WASM server counted them until 1.0.0). Client session: the same kind of sum over its own two budgets, the queued datagram bytes plus the stream bytes charged to its stream budget (a chunk read ahead included). Each budget is capped at `maxQueuedBytesPerSession` on its own, so the sum can read up to twice that. Until 1.0.0 a native client reported its datagram bytes only. On native, a stream write's bytes count from when the write is admitted until QUIC accepts them, falling in steps of at least 16 KiB (or the rest of a write piece) as it does; until 1.0.0 a write piece's bytes all stayed counted until QUIC had taken its last byte. |
| streamsAbandoned | number? | Native only: this session's streams whose slot was released only by garbage collection, on server and client sessions alike. A server session's count is also part of the server's `streamsAbandoned`. Omitted on WASM, where a dropped stream keeps its slot until the session closes. |
| datagramsDroppedOutgoing | number? | Native client only, cumulative: datagrams this session's sends had queued (each `sendDatagram()` had resolved) that the QUIC transport then dropped unsent, oldest first, to make room in its full datagram send buffer, because sends outran the congestion window. Read from the connection's transport statistics at each snapshot (`ConnectionStats::datagrams_dropped_outgoing` in the vendored quinn-proto, `vendor/quinn-proto-fork/`) and when the session ends; it keeps its last value after close. Until 1.0.0 these losses were counted nowhere: 1200 unpaced sends to a WASM server in the same process delivered about 140 with every count at 0. Omitted on server sessions and on WASM, whose transports drop the same way uncounted (docs/OPERATIONS.md, "Recommended defaults"). |
| datagramsDroppedIncoming | number? | Native client only, cumulative: inbound datagrams this session dropped before the application read them, because the 256-slot incoming channel was full (newest arrival refused), over its datagram budget (`maxQueuedBytesPerSession`) or evicted from the QUIC transport's full receive buffer (`ConnectionStats::datagrams_dropped` in the vendored quinn-proto, read at each snapshot and when the session ends). The same count the `WebTransport` facade's `getStats().datagrams.droppedIncoming` reports. The last value persists after close. Unread queued data discarded at shutdown is outside this overflow counter. Until 1.0.0 the root `connect()` session had no inbound drop counter. Omitted on server sessions, whose drops count in the server's `datagramsDropped`, and on WASM sessions, whose drops count in their manager's `datagramsDropped`. |
| streamsIdle | number? | Active streams the application holds on this session and has not used (read, written, closed, aborted, cancelled, reset, stopped, handed to a sink) for `limits.streamIdleWarningMs`, computed at snapshot time; peer activity does not count. A stream with a read outstanding (a pending `read()`, `pipeTo`, a flowing Node stream, a group-fed read) or a read sink attached is never idle. 0 after the session closes and when the threshold is 0. Both engines, every session type (docs/SPEC.md, "Idle streams"). |

The session counters are cumulative for the session's lifetime and reset with
it; they are not labelled per session in `metricsToPrometheus()` (that would
be unbounded cardinality). After the session closes, its object keeps
reporting the last counters on both engines: `datagramsIn`, `datagramsOut`,
`streamWriteWaitCount`, `streamWriteTimeoutCount` and `streamsAbandoned` keep
their final values, while `streamsActive` and `queuedBytes` read 0 once the
session's streams and queues are released.

## Stream write waits and timeouts

`streamWriteWaitCount` and `streamWriteTimeoutCount` are on the server
snapshot (every session of the server, kept after a session ends), on every
server and client session snapshot, on the `/portable` session snapshot, and
in the Prometheus export as `webtransport_stream_write_wait_total` and
`webtransport_stream_write_timeout_total`. They count one engine-level write:
one `writer.write(chunk)`, one Node `Writable` chunk, one raw handle write.

- **A wait** is a write that could not be taken at once. It counts once, at
  the first moment it has to wait, however many times it waits after that and
  however it ends. A 1 MiB write that is taken 16 KiB at a time over a slow
  path counts 1, not 64. A write that is taken whole at once counts nothing,
  so a write path that never fills costs nothing here.
  - Native: the write had to wait for send budget (its stream's
    `maxQueuedBytesPerStream`, the session's or the server's send half, in
    turn behind other writes), for an earlier write on the same stream to
    finish (only raw-handle callers can have two writes on one stream at
    once), or for room in the stream's command queue (256 queued writes: with
    the default 256 KiB stream budget, writes under 1 KiB to a stalled peer
    fill the queue before their bytes fill the budget).
  - WASM: the transport did not take all of the write's bytes at the first
    attempt (the peer's stream or connection credit, or the send window, is
    used up), so the write waited for progress. WASM has no send queue of its
    own, so a write waits as soon as the transport is full, where native first
    fills up to `maxQueuedBytesPerStream` of its own queue: the same sequence
    of writes can start waiting at a different write on each engine. A write
    larger than both counts one wait on both.
- **A timeout** is a write that failed at its own deadline with
  `E_BACKPRESSURE_TIMEOUT`: on native no 16 KiB step of it (or the rest of the
  write) was taken for `backpressureTimeoutMs`; on WASM no byte of it was. It
  is counted once, and it is always counted as a wait too, so
  `streamWriteTimeoutCount <= streamWriteWaitCount`. The write's failure resets
  the stream's send half, and every later write on that stream reports the
  same `E_BACKPRESSURE_TIMEOUT`; those later writes are not counted again. A
  write that waited and then failed for another reason (the session ended,
  the stream was reset or stopped) stays in the wait count only. A
  `finishWait()` / `writer.close()` that times out is not a write and is not
  counted.

The datagram counters `backpressureWaitCount` and `backpressureTimeoutCount`
count server datagram sends only, on both engines, so a stream write never
appears there and a datagram send never appears here: no event is in both
pairs. Neither counter is on the hot path: both are incremented only where a
write waits or times out.

## Internal counters (not public)

The native addon also counts things that only a measurement campaign can
interpret. Before 1.0 some of them sat on `MetricsSnapshot`; they are **not**
part of the public snapshot. The public `metricsSnapshot()` strips them at
runtime, and `metricsToPrometheus()` never emitted them. Harnesses read them
through the unstable `__TESTING__.serverInternals(server).metricsSnapshot()`
(see `docs/SPEC.md`, "Semver rules"). No compatibility promise applies:

- `datagramReflect*` (14 fields): the internal datagram reflector. Hits include unsuccessful sends. Track sent packets, send errors by reason and in total, and queue saturation separately. The hold-time histogram appears after its first observation and records count and cumulative time in seconds.
- `udpSendBatch*` (10 fields): the unsupported
  `WEBTRANSPORT_NATIVE_UDP_SEND_BATCH` path; all zero while it is off.
  `udpSendBatchOversized` counts datagrams skipped after EMSGSIZE.
  `udpSendBatchTransientDropped` counts datagrams skipped as lost after a
  transient send error (see `docs/OPERATIONS.md`).
- `datagramPumpsSpawned`, `datagramPumpsLive`: the wtransport fork's
  per-connection datagram pump tasks.
- `quicSessions`, `quicUdpDatagramsReceived`, `quicUdpDatagramsSent`,
  `quicDatagramFramesReceived`, `quicDatagramFramesSent`, `quicPacketsSent`,
  `quicPacketsLost`: quinn counters summed over live connections. They are a
  boundary sample for loss attribution, not lifetime totals.

## WASM governor snapshot (`governor_snapshot_json`)

In addition to the shared governor fields (`sessionsActive`, queued bytes, rate-limit counters), the wasm endpoint snapshot includes:

| Field | Type | Description |
|-------|------|-------------|
| wtSessionsActive | number | Live primary/extra WT sessions + client pending CONNECTs (excludes server unlatched admitted CONNECTs that still count toward admission occupied) |
| sessionClosedCount | number | Cumulative `SessionClosed` events (extra-session / timed-out CONNECT) |
| limitExceededCount | number | Admissions refused at `maxHandshakesInFlight`, `maxSessions`, `maxStreamsGlobal` or a per-session stream cap, and server handshakes that ran out of `handshakeTimeoutMs` (not counted until 1.0.0) |

The manager's `metricsSnapshot()` maps these onto the shared fields:
`rateLimitedCount` is `rateLimitedHandshakeCount + rateLimitedStreamOpenCount +
rateLimitedDatagramIngressCount` (`rateLimitedByPrefixCount` is a subset of
those, not added again), `limitExceededCount` is the field above, and the SNI
counters come from the endpoint's TLS snapshot.

`datagramsDropped` adds `rateLimitedDatagramIngressCount`: the endpoint drops a
datagram over the per-IP ingress rate before the host sees it and keeps the
session, as native does.

Per-connection `has0Rtt` / `accepted0Rtt` remain on connection getters (not rolled into this snapshot).

## Latency histograms (P3.1)

Histograms are emitted as Prometheus `histogram` type (`_bucket`, `_count`, `_sum`). Inclusive bounds in seconds are 0.000001, 0.000005, 0.00001, 0.000025, 0.00005, 0.0001, 0.00025, 0.0005, 0.001, 0.005, 0.01, 0.02, 0.025, 0.05, 0.1, 0.25, 0.3, 0.5, 1.0, 2.5, 5.0, 10.0 and +Inf.

The distribution keeps every previous boundary. Group by version or restrict aggregation to shared boundaries during a rolling upgrade. Earlier snapshots cannot resolve sub-millisecond values or distinguish 10–20 ms from 20–25 ms and 250–300 ms from 300–500 ms. The distributed harness uses the worst per-port p99 bucket upper bound. An expected port with absent, empty, invalid or overflowing p99 evidence fails the check. A null upper bound beyond the last finite bucket is censored. Each artifact records per-port counts and p50, p95, p99 and p99.9 bounds in milliseconds. These cover the server lifetime through the pre-close snapshot, including probes. Prometheus quantiles can interpolate within a bucket.

For native server snapshots, each observation contributes whole nanoseconds,
capped at the largest unsigned 64-bit value. Sum those contributions in an
unsigned 128-bit integer, including observations above the last finite bound.
Round the total to binary64, then divide by 1,000,000,000 in binary64 to
obtain `sumSecs`. The scale harness requires a feasible total for the bucket
populations that produces the reported value by that conversion. Multiplying
seconds back by one billion can introduce a rounding error. For example,
4,500,000,000,000,007 ns is valid even though the inverse product lands
between integers. Adjacent representable totals of 9,007,200,000,000,012
and 9,007,200,000,000,014 ns leave the intervening binary64 seconds value
unreachable. This requirement applies to native scale evidence only.

The operational objectives below originated in `5af8e5c8`. The scale harness adopted the same numbers in `87ee9783` and fails when the measured bound exceeds 300, 10 or 20 ms respectively. These thresholds have no established workload-specific calibration.

| Field | Description | SLO target (in-region) |
|-------|-------------|------------------------|
| handshakeLatency | Server side, from the connection's first Initial packet reaching the accept loop to its CONNECT request being accepted: QUIC + TLS handshake, the CONNECT exchange and the client's round trips. Only successful handshakes are recorded; refused and timed-out ones are not. | p99 < 300ms |
| datagramEnqueueLatency | Successful server native submission through capacity release, starting after capacity acquisition. Excludes waiting for a send slot, JS Promise settlement and peer receipt | p99 < 10ms |
| streamOpenLatency | createBidiStream / createUniStream duration | p99 < 20ms |

Use `histogram_quantile(0.99, rate(webtransport_handshake_latency_seconds_bucket[5m]))` for p99.

## Drop reasons (datagramsDropped)

Native snapshots expose five optional reason fields; WASM exposes
`datagramsDroppedTooLarge` and `datagramsDroppedTransportBuffer`. When all
five are present (native):

`datagramsDropped == datagramsDroppedTooLarge + datagramsDroppedQueueSession + datagramsDroppedQueueGlobal + datagramsDroppedRateLimited + datagramsDroppedTransportBuffer`

- **datagramsDroppedTooLarge**: datagram larger than `maxDatagramSize`
- **datagramsDroppedQueueSession** counts either per-session byte pressure or a full 2,048-entry receive channel. A full channel refuses the datagram before byte reservation.
- **datagramsDroppedQueueGlobal**: global queued-bytes budget
- **datagramsDroppedRateLimited**: per-IP datagram ingress rate limit (also counted in `rateLimitedCount`)
- **datagramsDroppedTransportBuffer**: evicted from the transport's full receive buffer before ingest pulled it (see the table above)

WASM omits the other three reason fields; its `datagramsDropped` beyond its two shares covers the queued-bytes budget, the ingress rate limit, and datagrams for no live session. Do not treat omitted-or-undefined reasons as
zero, and do not use mixed `rateLimitedCount` (handshakes + streams + datagrams)
to attribute datagram drops. Prometheus `datagrams_dropped` remains the sum.

`datagramsSkippedQueueFull` is a separate native counter of **park events**
(ingest did not call `receive_datagram` because remaining per-session slack
could not fit `maxDatagramSize`). It is not a drop reason and is omitted
on WASM, whose server parks the same way. Do not treat omit as zero. The
datagrams that pile up while ingest is parked wait in the transport's receive
buffer; those it evicts are `datagramsDroppedTransportBuffer`.

Send-path queued-bytes waits time out as `E_BACKPRESSURE_TIMEOUT` and do **not**
increment `datagramsDropped`.

## Structured logs

Use the `log` option for structured events:

```ts
createServer({
  port: 4433,
  tls: { certPem, keyPem },
  onSession: (s) => { ... },
  log: (event) => {
    console.log(JSON.stringify({
      ...event,
      ts: Date.now(),
    }));
  },
});
```

Security default:
- Native log payloads are **redacted by default** (`msg` may be sanitized/omitted).
- Sensitive identifiers (`sessionId`, `peerIp`, `peerPort`) are omitted by default.
  Debug mode (`debug: true`) includes them.

## Debug mode

Set `debug: true` and provide a log hook that emits all levels. This turns native
redaction off for local debugging: messages are logged in full and events carry
`sessionId`, `peerIp` and `peerPort`. Don't enable it where logs leave a trusted
environment:

```ts
createServer({
  debug: true,
  log: (e) => {
    if (e.level === 'debug' || e.level === 'error') {
      console.error(JSON.stringify(e));
    }
  },
  ...
});
```

No rebuild required; enable at runtime.
