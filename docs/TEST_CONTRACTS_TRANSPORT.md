# Transport verification contracts

These rules supplement the [test register](TEST_CONTRACTS.md) for internal
protocols and fixtures. They do not add public API guarantees.

## Native delivery

A raw datagram mirror call attempts the first 10,000 targets in input order.
Return a failure index and a matching reason for every remaining target.
Use reason 4 for excess targets and reason 2 for an unrecognized send failure.
The report ring holds at most 4,096 entries. An omitted maximum or positive
infinity requests the whole ring. Otherwise floor finite positive numbers
and clamp to 4,096. All other inputs, including strings and NaN, request zero.

A client receiving fewer than 750 bytes copies out of the transport buffer.
For payloads at least that large retain the buffer only at queue depths below
64 with retention enabled. Keep payload bytes identical in every case.
Native client and server sessions expose a nullable internal QUIC sample.
An absent sampling method or unavailable observation yields null. A working
loopback echo records sent and received DATAGRAM frames and UDP packets.
Public getStats omits the raw UDP counters. Both the pump and legacy paths
must preserve complete datagrams in each direction.

The server's shared and dedicated receive settings use lowercase literals.
An invalid explicit spelling must not select dedicated mode. In that mode
only the first endpoint driver spawn goes to the dedicated thread. Count
every spawn and keep the thread alive until the runtime owner is released.

The UDP flusher stops at a sticky terminal error. A partial batch waits
for more input up to the configured interval or the control polling bound,
unless the channel disconnects. The fallback path records one congestion
interval from the first blocked send to the successful retry.

## Wire fixtures

G6 snapshots use class 3 and a 1,150-byte datagram with the version-three
stamp defined in [the reference contract](TEST_CONTRACTS.md#reference-latency-measurements-and-soak-tools).
An acknowledgement uses class 2, carries the original sequence and echoes
the client send time alongside the server send and hold times. Barrier file
names are `<scan>.<party>.ready`. The role is the default party.

Browser tests pin the complete certificate with SHA-256 for WebTransport.
The browser's development trust switch uses SHA-256 of DER SubjectPublicKeyInfo
instead. Both digests must match an independent OpenSSL conversion.
An explicit server close in the browser fixture delivers 4001 and
`interop-close`. Its idle fixture sends 3990 and `E_SESSION_IDLE_TIMEOUT`
before transport expiry. Require the current session's event on both sides.
Byte echoes compare the full ordered payload independently of chunk boundaries.

## WASM identity

Generated P-256 leaves must contain usable certificate and private key material
in DER and PEM. The pin is standard padded Base64 of the SHA-256 certificate
digest. Clamp validity to 1–14 days measured from the supplied start instant.
Reject unrepresentable instants or end dates with a descriptive error.
A generated CA must be an issuer with a distinct non-CA leaf naming that issuer.

The internal WASM ticket handle is the four ASCII bytes `WT0T` followed by
32 opaque bytes. Export transfers ownership. Import consumes the matching
handle once. A malformed, legacy or unknown handle cannot consume another
entry. Use the [vault capacity and restore rules](TEST_CONTRACTS.md).

## Bounded workload checks

In the unread-stream regression, send 300 chunks of 64 KiB with the receiver
left unread for 1.5 seconds. At least one chunk must clear and fewer than
100 may complete. This gives the stalled sender less than one third of the
transfer and leaves room for buffering. A send failure cannot satisfy it.
The churn fixture maintains ten base sessions and targets twenty opens per
second for 2.5 seconds. Require at least 40 launches (80% of target) and an
achieved rate above ten per second to distinguish churn from a serial trickle.
These are fixture thresholds, not service performance promises.

## Stream and datagram boundaries

The internal native limits debug view identifies the session limit by name.
For a positive configured server keepalive cap the interval at one third
of idle time, rounded down with a one-millisecond minimum. The client
uses its own half-idle rule.
Clean uni receive disposal leaves stop handling to the handle. If an
explicit terminal operation fails, the warning must name the operation
and include its cause. Direct read owners must address the current handle.
Cancellation sends the application stop code before applying the selected
half-close or destruction policy. A cleanup error cannot prevent destruction.

Report WASM queue exhaustion as `E_QUEUE_FULL` with the exhausted limit name.
A stream overflow delivers previously admitted bytes before its reset.
Notify an already subscribed reset consumer synchronously with code zero.
The raw datagram sender validates maximum size before connection lookup.
Use `E_LIMIT_EXCEEDED` for oversized datagrams, `E_SESSION_CLOSED` for
a missing connection or inactive session and a retryable `E_WOULD_BLOCK`
for exhausted byte budgets. A write to a reset stream returns −1 with
`E_STREAM_RESET`. Pausing or resuming an unknown stream has no effect.
Opening with closed send credit can defer the header, but application
payload must wait behind it. Reset discards only that stream's backlog.

The portable entry must not statically load Node built-ins or the native
adapter. Select native on Bun without Direct Sockets and load the adapter
dynamically. A module-load failure preserves the missing dependency name.
A transport wiring failure must preserve its own cause across cleanup.
Free only acquired endpoints once and transfer disposal responsibility to
the manager after successful setup.

## Cumulative flow control

Keep bidirectional stream, unidirectional stream and data limits separate.
Each MAX capsule supplies an absolute value. Repeats are idempotent.
A value below the previous grant, a stream limit above 2⁶⁰ or an absent
MAX integer leaves existing state intact. Distinguish the three diagnostics
as `flow-control limit decreased`, `WT_MAX_STREAMS above 2^60` and
`malformed flow-control capsule`. BLOCKED messages give no credit and
change no limit, even when their advisory value is missing.

Account for earlier opens and written bytes when adopting an initial limit.
Only an unset dimension can take an initial value. An opening needs unused
credit. Bound each write by both the request and remaining credit. Accrue
only written bytes. Saturate counters and clamp negative remainders to zero.

For each receive direction advertise the configured window up to 2⁶⁰.
Count every observed opening even when it exceeds that grant. Count at most
one release per opening. Apply the [cumulative grant threshold](TEST_CONTRACTS.md#wasm-cumulative-grants)
to each direction separately. Taking a grant updates the advertised value
immediately. A zero window never opens, even after an unauthorized attempt.

## Campaign controls

Ordinary soak dispatch defaults to one hour in shared mode. Require a
datagram batch (default 64, inclusive range 0–256) and a positive RSS
ceiling in MB (default 1,750). The optional committed-memory abort limit
defaults to 1,500 MB and zero disables it. Heap debugging accepts exactly
0 or 1. Refer to the [release checklist](RELEASE_CHECKLIST.md) for the
stricter fixed H7 tuple. A shared four-CPU, 8 GiB fixture uses the medium
profile with 150 sessions, 150 datagrams per second and two streams per second.

Campaign numbers use canonical unsigned decimal strings without leading
zeroes and may not exceed 9,007,199,254,740,991. Ordinary campaigns allow
an optional candidate ref up to 200 shell-safe characters. Require a seed
of 1–128 and a continuity token of 1–256 shell-safe characters. Evidence
identifiers combine claim, artifact, run and attempt separated by hyphens.

Scale workloads require a positive whole session count, finite positive
recovery threshold and at least one enabled stream or datagram rate.
Compare active stream counts against their pre-overload baseline at
recovery, allowing transient work during the overload. Convert numeric
`ps` RSS readings from KiB to MiB by dividing by 1,024. Column labels are
not measurements. Record the last observation separately from the peak
and preserve child exit metadata.

Handshake p99 is mandatory. Enqueue and stream-opening p99 are mandatory
when the respective workload rate is positive. Inactive lanes may omit
measurements. All supplied latency measurements, including zero, must be
finite and nonnegative. Report missing observations separately from invalid
ones and name the affected measurement.

## Failure isolation

A missing or broken Node WASM artifact must reject loading with an Error.
Preserve the original cause, including primitive throws. Include its message
or string value, the source checkout build command and reinstall guidance.

When inspecting attached readers, remove dead weak registrations even if
finalization has yet to run. An owner gone at first demand closes its
readable without launching a feeder. Detach failed feeders before calling
error hooks and isolate a throwing hook from other readers. After a
connection settles, attempt disposal of each retained handle in order on
both success and failure. Continue past a handle that throws.

If a parked datagram retry throws, remove its byte and count charges,
reject it with the original error and retry the next eligible send on
the same wake. A failed retry must not consume capacity.

Reject a missing WASM certificate generator with E_INVALID_ARGUMENT.
If the rotation error callback throws, log the original failure once
and retain the one-minute retry.

A legacy histogram missing cumulative counts emits zero for unknown finite
buckets. Preserve the observed total for the infinite bucket and count,
and preserve the sum in seconds.

## Datagram registration and ownership

Drain requests without a connection ID never enter the capacity queue.
Only a blocked drain may park. When event slots run out, park the mapped
connection ID, independent of the internal transport handle.

Reflector replies own a copy of the requested prefix. The input may be
a view with a nonzero offset or a Buffer. Preserve the entire input backing
store and prevent subsequent mutations in either direction from crossing
the ownership boundary.

### WASM controller boundaries

After a sink takes ownership, a Web read fails with `E_SINK_ACTIVE`.
A byte enqueue failure rejects with the original error, releases each pending
reservation once and clears read activity. Register one live hook per readable.
Attempt one terminal controller signal for FIN, reset or session end and detach
even if it throws. If an incoming uni cannot become a readable, stop it with
code zero without resuming it or exposing it to the waiting reader.
Idle close attempts to error each incoming direction independently, even if
the first controller throws.

A failed incoming conversion preserves outstanding demand for the next
convertible stream, whether already queued or delivered later. Stop the
failed stream once with zero and also reset a bidi sender with zero.
Unregister partial live hooks and release retained and late reservations
exactly once. Cancellation prevents further delivery. An enqueue refusal
rejects the converted stream without resuming it.
Abandon a converted adapter if enqueue fails, cancellation intervenes or
bidi construction fails. Release its retained bytes immediately and remove
only its own session hook. A successful transfer leaves the reader in charge.

The local pacer smoke test schedules 2,000 clumps of 32 at 75,000 packets/s.
Mean scheduling cost must be below one tenth of the nominal interval, and
mean interdeparture spacing at least three quarters of that interval.
Round both thresholds down to whole nanoseconds. Scheduler delays can increase spacing. These are local smoke thresholds.

The WASM CONNECT fixture encoder emits exactly five pseudo-fields, namely
`:method`, `:protocol`, `:scheme`, `:authority` and `:path`. The Rust QPACK
decoder requires UTF-8 strings, including inserted values with a dynamic
name reference. Invalid UTF-8 or malformed Huffman EOS yields `Invalid`.
UTF-8 validation is a local policy. Treat 103 as interim. Final CONNECT
HEADERS without `:status` emit `SessionClosed` for the request with
`no valid status` in the detail.

The room loopback uses three rooms of two publishers and four subscribers
at 500 kbps per publisher for two seconds. Each submission has five other
recipients. Require aggregate delivery above one half and at most one as
a smoke check. Verify routing independently.
