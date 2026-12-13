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
must wake blocked users with an I/O error of kind Other identifying
`UDP flusher panicked`.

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
steady, drain and idle separately. Percentiles use the nearest zero-based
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
