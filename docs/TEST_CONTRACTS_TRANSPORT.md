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
stamp defined in [the reference contract](TEST_CONTRACTS.md#internal-verification-rules).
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
