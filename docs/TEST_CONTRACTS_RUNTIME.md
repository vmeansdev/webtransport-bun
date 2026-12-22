# Runtime verification contracts

These are internal conformance rules for the test fixtures and engine boundaries.
Public option and error semantics are defined in [SPEC.md](SPEC.md).

## Native resources

The native endpoint pool admits up to 256 compatibility keys. A new key
when all slots are occupied and busy fails with `E_LIMIT_EXCEEDED: connection pool full`.
Reuse remains possible through 500 live references per key. A further
reservation fails with `E_LIMIT_EXCEEDED: max sessions per pool key`.
Neither refusal takes a reference. Count each admitted acquisition once
as a hit on reuse or a miss on creation, even when the handshake fails.
A failed connect releases its reference and evicts the broken entry only
if the map still contains that same identity. Leave replacements untouched.

Session and token accounting belongs to each server. Normalize IPv4-mapped
IPv6 addresses to IPv4 before looking up any allowance. Charge both address
and prefix on admission and release both on close, removing empty entries.
Destroying one server must preserve every other server's counters.
Native handshakes default to 20 per second with burst 40 and stream opens
to 200 per second with burst 400. The internal JSON decoder accepts the
legacy `handshakesBurstTokens` only as a fallback for the handshake token
burst when `handshakesBurst` is absent.
A token bucket starts full and earns credit only for positive elapsed time.
A zero refill rate preserves exhaustion. Count every overflow lookup, including
refusals. Count both primary and overflow entries for the owning server.
Sweeping removes idle entries from both sets after the configured lifetime.

A test ring requires power-of-two data capacity of at least 1,024 bytes.
The public sink retains its larger 64 KiB minimum. A UDP batch flusher panic
must wake blocked users with an I/O error of kind Other. The propagated stored error reads
`UDP batch output terminated`.

## Native test reflector

A null rule removes only its owner's registration. Require
`1 <= replyLength <= minLength <= 1200`. Match one to eight nonempty byte
ranges within the guaranteed input and require all to match. Start the
reply with exactly the requested prefix. Apply up to 16 ordered operations
within the reply. Accept only copy, zero, set, nowNs and holdNs. Copy and
zero require positive lengths. Both copy ranges must fit. Set accepts one
byte and timestamps occupy eight little-endian bytes. Reject missing fields,
unknown operations and invalid list counts as shape errors. Reject numeric
bound violations as range errors.

The G6 action rule requires 48 bytes, little-endian magic 0x4c54, version
three and class one at byte 44. Send a 48-byte ACK with class two. Preserve
sequence, echo the original timestamp from byte 12 at byte 28, clear bytes
4–11 and write send time and hold duration at offsets 12 and 36.
A sender panic must issue one diagnostic before starting the next job.
Restoring a hint always inserts it. Configuration gates marking and cancellation.

## G6 workloads

Count MOVE, ACTION, SNAPSHOT, RAID and RAID_JOIN individually at the server.
An unknown class cannot increment a recognized class. Refuse admission at
zero capacity. Charge each size or capacity failure once to limits, and
each exhausted admission token once to rate refusals. Preserve the requested
ready file path. On publication replace the whole marker by atomic rename,
leaving no staging file on success. A staging failure preserves the old file.

The client driver report records mode (pump or legacy), pumps spawned and
pumps live. With action interval zero every tick is movement. Start a fresh
schedule for each active phase. Closing the window on reconnect failure
must book it before returning, count one reconnect error, and retain the
failure text. The workload size defaults to the requested realm and must
be between one and that size inclusive. Only the leading active indices send.
A v2 MMO report requires a 64-hex preregistration SHA-256 and a real UTC
start timestamp with seconds, optional fractional seconds and trailing Z.
Missing options identify the required option and report version. Malformed
values name the expected format and the supplied input. Preserve both
validated strings verbatim in JSON.

Count every ACK, including one with no echoed timestamp. In that case also
count an unreflected ACK and omit the timing sample. A reflected ACK contributes
one RTT sample and one server hold sample to each applicable window. Keep
negative RTT counts separate. A snapshot only increments its receive class.
Unstamped data increments its own counter before class dispatch. A planned
sever is not a lost session. Charge unexpected survivor losses once to the
lifetime and storm survivor reports. Record each phase's observations only in
the windows that include that phase.
The role names are `realm`, `publisher` and `raid-subscriber` in arguments
and reports. Encode unavailable and nonfinite numeric fields as JSON null.
Escape quotes and backslashes in strings and flatten line breaks to spaces.
The parser also accepts `raid` as an alias for `raid-subscriber`.

### MMO diagnostics and placement

Host UDP diagnostics are opt-in. Read InDatagrams, NoPorts, InErrors,
OutDatagrams, RcvbufErrors and SndbufErrors by name. A missing or malformed
selected field invalidates the sample. Ignore extras. Preserve connect,
steady, drain and idle separately, using null for absent samples. Percentiles use the nearest zero-based
rank to p × (n − 1), rounding halves up. An empty set has no percentile.

A phase barrier requires a directory, identity and quorum. Time out if
quorum is missing. Each party records positive ready and release monotonic
nanoseconds. Release occurs after readiness, or at the same clock reading,
and shares wall and monotonic timestamps across all parties. Entry fields
start at zero and are updated only on actual entry. Use a separate
`-sever` identity and release file for a later sever barrier.

Require positive connect concurrency and an unsigned value for each explicit
rate. A zero rate disables pacing. At rate r launch index i at i/r seconds.
Measure achieved rate from the number of intervals between the first and
last starts divided by elapsed seconds. Fewer than two starts give no rate.
Report offered and achieved starts and format the rate to three decimals.
Distribute sessions over endpoints round-robin from index zero. Reserve 64
file descriptors beyond the endpoint count. Limit distinct loopback IPs to
250. Default binding and fixed source ports have no such limit. Fixed binds
use 0.0.0.0 and base plus endpoint index in 1–65535. Fail on conflict and
report each bound address in endpoint order.

Keep lifetime counts independent of window counts. Replicate each observation
only to its own shard and applicable windows. Report live counts in slot
order for sharded runs and omit the vector otherwise. The sever transition
has no sending window and contributes to neither steady nor survivor timing.
Sharding, explicit raid membership and anchored storms default off. Target
slots require a shard count and start at zero. Custom opening CID lengths
require sharding. Explicit realm membership requires all sessions active.
Raid subscribers may have a passive suffix. Anchored storms need a cohort.
Report shard count, target slot and one-based server ID, both CID lengths
(20 opening and 11 server by default), hash placement and membership mode.
Key per-shard windows and phase counts by server ID. Preserve absent
snapshots as null. Include the storm timeline, Unix sever milliseconds,
reconnect Initial count and nullable sever barrier.

## WASM endpoint state

A server endpoint is built from a role that carries its server crypto
configuration, so construction cannot lack one. Early data is opt-in. A missing
connection neither offers nor accepts it. The generated default certificate
uses a base64-encoded SHA-256 pin equal to its TLS snapshot fingerprint.
Start all active session and closed session counters at zero. Clamp the raw
WebTransport session setting to 1–256. Primary session ID is zero. Additional
sessions have positive IDs. Count a primary only with a live CONNECT stream,
established and still open. Count established secondary sessions separately.

The handshake timer defaults to 10,000 ms and starts during connect.
Preserve the configured idle timeout independently. The next wake is the
earliest pending deadline in milliseconds, positive for future deadlines,
zero for due deadlines and −1 for none. Expire a pending CONNECT only once.
Ignore a closed attempt and the stale handshake deadline of a live primary.
After an established primary closes, include the sessionless grace timer.
A pending secondary timeout reports closure of that session ID.

Only queue a nonempty UDP transmit with a known destination. Preserve its
bytes and destination together. Both roles require establishment before
sending application datagrams. Refuse pending sessions with
`E_SESSION_CLOSED: session not established` before considering budget.
An established sender out of byte credit reports
`E_WOULD_BLOCK: datagram byte budget full`. Ingress rate refusal applies
on the server before accounting delivery bytes.

Emit stream data for positive length or FIN, including on self-opened
bidirectional streams. An open empty read makes no progress. Stop a batch
on termination or lack of progress. Park an open stalled read on byte
backpressure only when its byte allowance is zero. Wait for event capacity
only when the required event count is positive and cannot fit. QPACK can
block only with a nonzero blocked-stream allowance.

Accept a valid Initial into pending state when capacity allows. On timeout,
protocol failure or peer termination issue one connection close. Oversized
control frames use H3_EXCESSIVE_LOAD. During closing repeat the original
close for subsequent peer traffic. Preserve code and reason until QUIC
drains after three probe timeouts, or at most 1 s once an established peer
has closed too. Forward pending endpoint events before
retiring the connection and release its ID and slot exactly once.
Bound closing connections by session plus in-flight handshake limits.
Evict the oldest first. Unknown closing handles are inert.
Malformed capsules including per-push overflow end only the session,
with H3_MESSAGE_ERROR, an empty peer reason and separate diagnostic
`E_PROTOCOL: malformed WebTransport capsule`.

### Session lifecycle and streams

Close or cancel an existing session once with one local session close event.
Reject a second close with E_SESSION_CLOSED. Missing sessions cannot drain.
Deliver the application close code once. On server close defer STOP_SENDING
on the CONNECT receive half until the peer acknowledges the close capsule
and FIN, then release that half and any pending stop state.

After establishment, losing the last live session arms a grace period equal
to the handshake timeout. Keep the connection available until expiry.
A new session cancels the grace timer and its later close starts a new one.
While armed include the deadline in the next wake. When due and still
sessionless, retire the transport after the session event. Emit one normal
connection close, code zero, with no error or diagnostic on either side.

Distinguish raw signed stream handles from unsigned endpoint handles.
Assign stream IDs visible to the host from one through 2,147,483,647.
Exhaustion returns −1 with `E_LIMIT_EXCEEDED: stream handle space exhausted`
before opening another QUIC stream. Never recycle or wrap handles.
A slot refusal counts once per logical open. A retry while full returns
−1 without recounting. An unknown owner fails with
`E_SESSION_CLOSED: unknown WebTransport session id`.
Saturate raw stream reset codes at the unsigned 32-bit maximum.

Treat control and QPACK encoder and decoder tags as protocol instructions.
HEADERS starts CONNECT handling only for bidirectional streams. Classify
WT unidirectional and bidirectional markers as application streams, with
wire type 0x41 for bidirectional. Ignore other unsupported stream tags.
For a missing or protocol-only stream reserve no application event slots.
Reserve two before classification or first WT delivery for opening plus
data. Once opened, including a locally opened bidi, reserve only one.
Read one byte at a time until the type and WT session ID are known.
Use 64 KiB reads for protocol data. A missing owner or missing application
handle has zero payload allowance. Otherwise use remaining byte credit.

On the WASM endpoint, each buffered QPACK instruction stream accepts
exactly 1 MiB of valid instructions and rejects a larger buffer with the
corresponding encoder or decoder stream error. During one read pass, process
queued WebTransport data before CONNECT capsules. Poll each idle CONNECT
stream once even if a stale bidirectional index also lists it.

## Runtime probes

A native sink that reaches clean EOF does not stop the finished source.
Closing a sink or stalling it past the configured heartbeat interval stops
the source with zero. Fullness alone cannot shorten the stall interval.
The native send-buffer eviction fixture must exercise both transmission
and eviction. Require a live receiver, at least one delivered packet and
unchanged eviction totals after a drained close. Do not require losslessness.
The interop certificate subprocess fixture records the real descendant PID
before failure. Its marker must appear within one second and that process
must be gone within the following 1.5-second observation window on Unix.

## Raw WASM governor

Default limits are 2,000 sessions, 200 in-flight handshakes, 200 streams
of each direction per session, 50,000 streams globally and 1,200 bytes per
datagram. Queued bytes default to 512 MiB globally, 2 MiB per session and
256 KiB per stream. Backpressure, handshake and idle timers default to
5,000, 10,000 and 60,000 ms respectively. Preserve explicit internal limits
including zero queue caps. Durations must be positive through 2,147,483,647
ms and handshake must not exceed idle. Report an internal error naming
any out-of-range field. Stream limits cannot exceed global stream capacity.
A stream budget cannot exceed the session budget or a session budget the
global one. Available bytes are the minimum remaining at applicable levels.
Datagrams bypass stream limits. A bare FIN requires no byte credit.

Handshake, stream-open and datagram-ingress buckets default to rates of
20, 200 and 2,000 per second and bursts of 40, 400 and 5,000 respectively.
Require positive integer rates internally. Use independent dimensions.
Ignore ports and canonicalize mapped IPv4 before address and prefix lookup.
Native IPv6 addresses have individual WASM allowances under a shared /64.
Use a /24 for IPv4 aggregation. Buckets start full. Refill in millionths of
a token up to burst, preserving the previous clock until a full quantum
accrues. Record each denial once under its dimension and identify prefix
denials separately. Open-session refusals count as handshake refusals.

Limit each address and prefix table to the larger of 64, twice maxSessions
and twice maxHandshakesInFlight. Never scan below capacity. To admit a
fresh key at capacity scan once, removing all expired unowned entries or,
if necessary, the least recently used unowned entry. Do not evict live
owners. An all-owned table rejects a new key with E_RATE_LIMITED.
Each connection pins its address and prefix. Reattaching replaces ownership
and releases old sessions. Clearing removes all buckets and ownership.
Missing ownership raises E_INTERNAL naming the requested operation.
Each session, including another on the same connection, consumes one of
the IP's handshake burst slots. Repeated acquisition of the same session
is idempotent. Return each slot once, remove empty records and return all
remaining slots on connection teardown. Keep other owners' balances intact.

Transfer only a live queued-byte reservation to the host. Distinguish the
wrong kind, a consumed reservation and a missing governor as internal errors.
Retain all byte charges until the host releases the positive unsigned
32-bit token. Wrap past the maximum to one and skip every outstanding token.
When exhausted report `E_LIMIT_EXCEEDED: host reservation token space exhausted`
and refund only the failed transfer. Release succeeds once per token.
Bulk release returns the number of tokens retired. Partial byte release
subtracts only from that owner and removes an entry when it reaches zero.

## Runtime and evidence fixtures

Of three normal client teardowns at least two must complete before the
one-second receive-forwarder fallback. In the portable loopback datagram
fixture require at least six of eight deliveries on each engine. These
are regression thresholds for these workloads only.

Parse trimmed stream batch size as decimal digits only. Invalid or nonfinite
values disable batching. Count batch calls including terminal crossings,
and report largest payload without accumulating across reads. For a read
group use dispatched data, terminal, total byte and largest-entry counts.
Compute mean over data entries. If every native entry was batched, report
the dispatched data count as batched. Otherwise report native batched entries.
Recognize peer resets only in wire strings and Error instances carrying peer
reset detail. Local resets and plain message objects are not peer signals.
An empty addon search diagnoses no load attempts. A missing explicitly
requested addon names its path. Freeze batch configuration. Enable datagram
batch diagnostics only on `1`. Payload delivery defaults to arraybuffer unless
`buffer-copy` is requested. Engine-owned allocations cap at 262,144 bytes.

On child failure report label, exit code and signal, spelling a missing signal
as none. Leave ownerless certificate locks younger than 60 seconds in place.
Publish each prepared certificate and private key together in a fresh
`generation-<milliseconds>-<pid>-<hex>` directory selected by the current
marker. Preserve both staged files byte for byte as cert.pem and key.pem.
Success prints only `prepared interop certs`. Cold-loop verification defaults
to ten iterations. Honor a positive explicit count and isolate roots,
certificate directories and both QUIC and health ports by iteration.

Reject evidence-named release assets outside recorded entries and recognized
fragments with status one and identify the unclassified name. Reject malformed
archives and preserve every member's raw bytes. The manifest requires schema
version, repository, package version, candidate, registry digest, promotion
and entries. Each entry requires ID, claim IDs, asset, size, SHA-256, commit,
status, producer, creation timestamp and files. A null candidate commit
requires null tag, version, registry hash and promotion with zero entries.
A bound commit requires string tag, version and registry hash.
Fault reports use a full 40-hex source commit in CI and for bound runs.
Only an unbound local probe may identify itself as `local-unbound`.

### Runtime adapters

Direct Sockets must fail explicitly if UDPSocket is unavailable. Expose a
bound local port when supplied and do not invent one for a connected peer.
A WASM debug session ID combines connection and session numbers with a colon.
Missing or failed snapshots produce zero transport statistics. Logging with
no sink or a throwing sink cannot affect operations. Clearing a sink disables
later delivery. Reject unavailable TLS updates before logging an attempt.
Preserve existing error codes or classify uncoded TLS refusal as E_TLS.
Emit one tls_update_failed event with the refusal. Invalid live TLS snapshots
fall back to default certificate present, unknown SNI rejected and no names.
Preserve valid names and policy. Ticket retrieval failure skips import, logs
ticket_hydrate_failed with the authority and reports the original error once.
Hold releases, mark sessions, begin close, settle datagrams, streams and
reservations, capture metrics, finish close, close transport and notify the
listener in order. Report individual failures and continue even if reporting
throws. Parse destinations into unbracketed addresses and numeric ports.
Keep coded constructor errors intact and prefix unclassified failures once
with E_INTERNAL. Limits select options, an event callback alone does not.
On manager shutdown before establishment or a closed sentinel without detail
use E_SESSION_CLOSED. Reject ready and closed with one shared WebTransportError
preserving engine detail such as E_HANDSHAKE_TIMEOUT or identifying closure
before session establishment when detail is missing.

## Throughput and fan-out fixtures

For the datagram receive probe compare legacy arm 0 with batch size 64.
Require exactly one run per arm for rounds one through three in any order.
Offered and received rates, saturation values and the final throughput
ratio must be finite and positive. Incomplete or invalid runs are
inconclusive. For each arm report minimum and median received rates and
maximum saturation. If legacy receives at least 90% of offered load the
comparison is inconclusive. Only the legacy arm determines this check.
Otherwise divide batched median by legacy median. Proceed at or above 2×.
For smaller ratios report stop with the ratio to four decimal places.

When measured, include mean fill, batch read calls, materialized items and
the percent call reduction (one minus calls divided by items). Explain
why few items per batch leave little to amortize. With measured drain data
include its rate, source and rounded gap relative to legacy throughput.
Batching depends on backlog at the reader. Omit unmeasured explanations.
Saturation determines whether comparison is possible, not the cause of a
measured slowdown.

The fan-out arithmetic below is a local regression contract for finite
fixture inputs. The historical amendment cited for this workload is absent
from this checkout. These unit checks do not establish prior registration,
a live measurement or the operation of a release gate.

Use either a fixed per-subscriber rate or a constant aggregate divided by
the subscriber count. Round rate divided by tick frequency to the nearest
integer with halves up and at least one datagram per tick. The nominal
frame-gap fraction is one divided by datagrams per tick. Accept half to
twice this fraction inclusive. Require median ingest-to-forward lag of at
least 100,000 ns, positive arrivals and publisher stamps on at least 99%.
Report every failed check in order of lag, cadence and stamp provenance.

A saturated generator or missing delivery or latency measurement makes the
sink precheck inconclusive. Require delivery of at least 99% and one-way
p99 strictly below 33,300,000 ns. Otherwise report sink saturation.
Require publisher sends of at least 90% of effective rate times drive
duration and fewer than 10% skipped ticks out of skipped plus sent events.
Forward at least 90% of arrivals times subscribers. No arrivals imply no
forwarding obligation.

## Runtime failure boundaries

A failing session callback closes the peer with code 0 and E_INTERNAL. A
throwing error hook cannot replace the original callback failure in the
session_callback_failed log. Include the callback outcome, session ID and
peer endpoint. Web module initialization failures preserve the cause and
point to the build or reinstall remedy. Retry on the next call and cache
only successful initialization.

Release and read-ahead may race with an already settled byte controller.
Attempt to deliver the original failure without letting a secondary
controller error escape. Balance each outstanding pull once, even if the
EOF hook throws, and reject that read with the hook error. Destroying a live
send stream with an error resets it before best-effort disposal. Emit only
the original error even if disposal fails.

A missing Bun UDP API fails explicitly. Treat a thrown send as packet loss,
tolerate a closed socket at teardown and suppress sends after close. Direct
Sockets must retain FIFO order for a write arriving at drain completion and
clear all queued bytes and packets without counting a successful delivery
as dropped. Ignore a duplicate reader unlock at EOF. Rejection of the
socket's closed promise does not confirm release. If close also fails,
report E_INTERNAL with the operation, detail and original cause.

### Endpoint option inventory

`normalizeWasmEndpointOptions` accepts exactly `limits`, `rateLimits`,
`wtMaxSessions`, `enable0Rtt`, `shareProcess0RttTicketStore`,
`qpackMaxTableCapacity`, `qpackBlockedStreams`, `enableDynamicQpack`,
`ticketStore`, `congestionControl`, `log` and `debug`.

- `limits` accepts `maxSessions`, `maxHandshakesInFlight`,
  `maxStreamsPerSessionBidi`, `maxStreamsPerSessionUni`, `maxStreamsGlobal`,
  `maxDatagramSize`, `maxQueuedBytesGlobal`, `maxQueuedBytesPerSession`,
  `maxQueuedBytesPerStream`, `backpressureTimeoutMs`, `handshakeTimeoutMs`,
  `idleTimeoutMs` and `streamIdleWarningMs`.
- `rateLimits` accepts `handshakesPerSec`, `handshakesBurst`, `streamsPerSec`,
  `streamsBurst`, `datagramsPerSec`, `datagramsBurst`, `streamOpensPerSec`,
  `streamOpensBurst`, `datagramsIngressPerSec` and `datagramsIngressBurst`.
  Normalize native aliases to the corresponding WASM names. Reject
  simultaneous duplicate rate fields.

Host objects and logging controls stay out of normalized wire options.

### Pacer and receiver diagnostics

For 32 packets per clump at 75,000 packets/s, use a 426,666 ns interval.
Preserve the cursor through two clump intervals inclusive and restart above
that threshold. Attempt one nonblocking diagnostic send per frame, even on
EAGAIN. After a failure, issue no more sends.

### Native cleanup and external buffer ownership

- The first connect for a JavaScript environment installs one cleanup hook.
  Subsequent connects reuse it and every successful watch returns that
  environment's key. Propagate a registration error and undo the reservation
  so a later connect can retry.
- A sink release request returns false and keeps the buffer pinned until the
  producer exits, even after a stop request. After exit, dispatch release for
  the producer's own pin and report success. A detached sink has no pin left
  to release and also reports success.
- A null finalizer hint performs no release. A present hint identifies the
  allocation to release exactly once. Only successful external buffer creation
  transfers ownership to the finalizer. If the engine forbids external
  buffers, copy into engine storage and reclaim the original locally. Any
  other creation error requires local reclamation and failure propagation.
