# Vendored wtransport fork

`git archive` of https://github.com/vmeansdev/wtransport at
`c1888a890525ad79b58a3f1970afcfdec60d46f7` (the rev pinned in the root
Cargo.toml), limited to the workspace manifest, licenses and the two crates,
plus the local changes listed below. Vendored so reviewed local changes can be
built from this repository without publishing a new fork revision. Wired in via
the root `[patch."https://github.com/vmeansdev/wtransport"]`, so the build
compiles this tree, not the pinned rev.

## Local changes on top of c1888a89

| Commit | Change | Files |
|---|---|---|
| Local | Report the failing echo index, endpoint statistics and pump state on the original five-second timeout. | `wtransport/tests/datagram_driver/mod.rs` |
| Local | Bound connection identifiers at u64::MAX in both server examples to avoid the implicit i32 counter overflow. | `wtransport/examples/{server,full}.rs` |
| Local | Consume unsupported extension bodies before continuing, reject reserved HTTP/2 types and enforce initial control SETTINGS. Synchronous and async paths retain the 4,096-byte resource limit. | `wtransport-proto/src/{frame,stream,frame/reader,frame/cancellation_tests}.rs` |
| Local | Store queued CONNECT, H3 and WebTransport streams by pointer so unused Tokio channel slots no longer contain space for the entire stream. Settings and close messages use boxed payloads. Queued QPACK instructions use boxed slices instead of growable buffers. Channel capacities and datagram paths are unchanged. | `wtransport/src/driver/{mod,session_commands,qpack,streams/qpack}.rs` |
| Local | Serialize ready-only consumer reads with pump publication. Keep the one-slot reservation, FIFO, cancellation and pump error handling. | `wtransport/src/driver/{mod,datagram_handoff}.rs` |
| Local | `Endpoint<Server>::try_accept()` returns `None` once the endpoint is closed or quinn lost its driver, so a caller can end its accept loop instead of panicking; `accept()` keeps its signature and its `expect`, delegating to it. Not yet on the fork branch (no push in this change) | `wtransport/src/endpoint.rs`, `wtransport/tests/endpoint_try_accept.rs` |
| Local | `Endpoint::quic_endpoint()` (feature `quinn`) borrows the underlying `quinn::Endpoint`, so a test can close it beneath a running accept loop. Not yet on the fork branch | `wtransport/src/endpoint.rs` |
| `1e5281d4` | Datagrams are read in a dedicated per-connection driver task (`WTRANSPORT_DATAGRAM_PUMP=0` restores the inline path); `datagram_driver_stats()` | `wtransport/src/driver/mod.rs`, `wtransport/src/lib.rs`, `wtransport/tests/datagram_*` |
| `7c5ca26a` | A `Cargo.lock` so the vendored crate tests run reproducibly | `Cargo.lock` |
| `1495034f` | `ConnectionClose::is_connection_refused()`, so a refused dial maps to `E_LIMIT_EXCEEDED` by its QUIC error code | `wtransport/src/error.rs` |
| `350f7305` | `ConnectionError::is_tls_handshake_failure()`, so certificate failures map to `E_TLS` by the QUIC TLS error range | `wtransport/src/error.rs` |
| `a6cd3425` | A close capsule still buffered on the CONNECT stream explains a lost connection, so a peer that closes the connection right behind the capsule (Firefox) keeps its code and reason | `wtransport/src/driver/mod.rs`, `wtransport/tests/session_close.rs` |
| `d67694bc` | On transport loss the driver collects a registered CONNECT stream still in the queue before reading its buffered close code and reason | `wtransport/src/driver/mod.rs`, `wtransport/src/driver/streams/connect.rs`, `wtransport/tests/session_close.rs` |
| `017658ec`, `a7c7fbdc` | Preserve the first application close, pending drain and first GOAWAY in FIFO order. Wait for the worker to install the registered CONNECT stream before consuming commands. | `wtransport/src/driver/mod.rs`, `wtransport/src/driver/session_commands.rs`, `wtransport/tests/session_drain.rs` |
| `42c4f711` | Start the close deadline on the first enqueue. A pending command write, close capsule and FIN acknowledgement share the three-second budget. A completed flush retains the separate peer grace period. | `wtransport/src/driver/mod.rs`, `wtransport/src/driver/session_commands.rs`, `wtransport/src/driver/streams/connect.rs`, `wtransport/Cargo.toml` |
| `9c5220ee` | `SessionRequest::close(code, reason)` closes the connection without answering the CONNECT, so a refused client never sees a `200` | `wtransport/src/endpoint.rs`, `wtransport/tests/session_refuse.rs` |
| `ba7c1d6a` | `Connection::session_ended()` resolves once the driver is done with the session (a local close's capsule acknowledged or its flush given up) without waiting for the connection, so a native server's shutdown waits for an application close to get out rather than for the peer to close its connection | `wtransport/src/connection.rs`, `wtransport/src/driver/mod.rs`, `wtransport/tests/session_close.rs` |
| `8b6a3449` | `Endpoint<Server>::refuse_queued()` answers the connection attempts still queued at a closed endpoint instead of dropping them, and `ConnectionClose::is_application_close_in_handshake()` lets a server's close before the handshake completed map to `E_SESSION_CLOSED` | `wtransport/src/endpoint.rs`, `wtransport/src/error.rs` |

Re-vendoring a new fork revision means re-applying these changes, or upstreaming
them to the fork first. The vendored tests need the fork's features:
`cargo test -p wtransport --features dangerous-configuration,self-signed,quinn`
from this directory (without them the integration tests compile to nothing).

### Validate incoming GOAWAY before publishing drain state

RFC 9114 §§7.1, 7.2.6 and 5.2 require one complete variable-length
identifier. Accept nonminimal encodings. Reject malformed payloads with
H3_FRAME_ERROR, server IDs outside the client bidirectional stream space
and increasing IDs with H3_ID_ERROR. Client push IDs have no stream-bit
restriction. Preserve the last valid ID and drain state on rejection.
The settings-stream tests send raw control frames from both peer roles.
