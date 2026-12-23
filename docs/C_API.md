# C API

`webtransport.h` is the stable C interface of the library, for C, C++ and every language that can
call C. `webtransport_experimental.h` holds what may still change between minor versions. Both are
generated from `crates/ffi`, and their comments are the reference for each function. This page has
the rules that hold for all of them. [`examples/c/echo.c`](../examples/c/echo.c) is a whole program.

## Getting it

Each release has an archive per platform, `webtransport-c-<platform>.tar.gz`, for macOS (arm64 and
x64), Linux x64 with glibc 2.28 or later, and Windows x64. It holds the headers, the shared and the
static library, and the files for CMake and, outside Windows, pkg-config:

```cmake
find_package(webtransport CONFIG REQUIRED) # with the archive's directory in CMAKE_PREFIX_PATH
target_link_libraries(app PRIVATE webtransport::webtransport) # or webtransport::static
```

```bash
export PKG_CONFIG_PATH=<directory>/lib/pkgconfig
cc app.c $(pkg-config --cflags --libs webtransport)
```

The shared library is found at run time by its major ABI version, `libwebtransport.so.1` or
`@rpath/libwebtransport.1.dylib`. A Windows program that links the static library defines
`WT_STATIC`, which the CMake target does. Two Rust static libraries in one program can clash, so
prefer the shared one when there may be another.

From a checkout, `bun run package:c` makes the archive for your machine in `dist/c`.

## Calls

- Every function may be called from any thread. Only `wt_cq_wait` blocks.
- Functions return a `wt_status`, `WT_OK` or a `WT_E_` value. Those that return a buffer give null
  instead. Where the reason matters there is an optional `wt_error *error`, filled in either way: its
  `detail` is for people, so decide by `code`.
- Text is UTF-8 with a length and needs no terminating zero. What you pass in is read during the
  call and may be freed after it.
- Config structs have a `_init` function. Call it first: it sets the defaults and the struct's
  size, by which a newer library knows what an older program did not know about.
- Unknown values, bad UTF-8 and numbers out of range are refused, never replaced by a default.
- An engine's servers share two threads. `wt_engine_config.server_threads` changes that; see
  [Native server threads](OPERATIONS.md#native-server-threads) for when it helps.
- Engines, queues, servers, requests, sessions, streams and sinks are numbers. A released one is
  refused with `WT_E_INVALID_HANDLE` and never means another object. Releasing 0 is fine.

## Queues

What takes time is submitted to a queue and comes back as a `wt_completion`.

1. Make a queue with room for the operations that will be pending at once.
2. Submit with a `user_data` that tells you later what it was.
3. Take completions with `wt_cq_wait`.

- An accepted operation completes exactly once: with a result, an error or `WT_E_CANCELLED`. One
  that was refused at the call never completes.
- `error.code` is the outcome and `kind` says what came with it: a handle to release, a buffer to
  release, the end of something, or nothing.
- In an event loop pass a wake function. It is called when the queue stops being empty, on any
  thread and even inside a submit. Let it only signal the loop, then take completions with a
  timeout of 0 until there are none.
- `wt_op_cancel` asks. The operation still completes, with `WT_E_CANCELLED` or with its own result
  if that came first. A cancelled read loses nothing. A cancelled write resets its stream, because
  the peer must not take half of it for the whole.

## Memory and pressure

- A `wt_buf` holds what was received without copying, and counts against the receive limits until
  it is released. A program that keeps buffers slows its peers down instead of growing.
- A stream takes one write at a time. The next is refused with `WT_E_BUSY` until that completes.
- For datagrams the `try_` functions are the fast way. After `WT_E_WOULD_BLOCK`, submit one
  operation and go on when it completes.

## Ending

- `wt_session_close` says why; `wt_session_release` without it closes with code 0.
- `wt_server_close` stops a server and completes when its port is free.
- `wt_engine_shutdown` closes everything, waits up to the time you give, and completes on the
  queue. Release the queue after that and the engine last.

The library installs no signal handler, reads no environment variable and writes to no stream. It
uses the system's memory allocator.

## Compatibility

`wt_abi_version` gives the major version in its upper 16 bits and the minor one in the lower.
Within a major version functions and constants stay as they are, and only structs whose size you
pass, in `struct_size` or as an argument, get new fields, at the end. `scripts/check-c-abi.ts`
holds the header to that. The experimental header promises nothing.

[Safe C](https://safe-c-project.github.io) understands the headers' notes on ownership and bounds:
it refuses a program that leaks a buffer, uses one after its release or passes a wrong length. CI
runs it over the example. The notes are empty for other compilers.

## What the Bun package has

Every option of the Bun package and where it is in C. CI checks that the table is complete and that
the C names exist. `—` marks what C leaves to its user, with the reason.

| TypeScript | C |
|---|---|
| **Server** | |
| `ServerOptions.host` | `wt_server_config.host` |
| `ServerOptions.port` | `wt_server_config.port` |
| `ServerOptions.tls` | `wt_server_config.cert_pem` |
| `ServerOptions.limits` | `wt_server_config.limits` |
| `ServerOptions.rateLimits` | `wt_server_config.rate_limits` |
| `ServerOptions.congestionControl` | `wt_server_config.congestion_control` |
| `ServerOptions.enable0Rtt` | `wt_server_config.early_data` |
| `ServerOptions.allowEarlySession` | `WT_EARLY_DATA_IMMEDIATE` |
| `ServerOptions.qpackMaxTableCapacity` | `wt_server_config.qpack_max_table_capacity` |
| `ServerOptions.enableDynamicQpack` | `wt_server_config.qpack_max_table_capacity` |
| `ServerOptions.reusePort` | `wt_server_config.reuse_port` |
| `ServerOptions.quicLb` | `wt_server_config.quic_lb` |
| `ServerOptions.reusePortSteering` | `wt_server_config.steering` |
| `ServerOptions.reusePortSteering.sockArrayPinPath` | `wt_steering_config.sock_array_pin_path` |
| `ServerOptions.reusePortSteering.key` | `wt_steering_config.key` |
| `ServerOptions.reusePortSteering.attachProgPinPath` | `wt_steering_config.attach_prog_pin_path` |
| `ServerOptions.egressPacer` | `wt_experimental_server_listen_paced` |
| `ServerOptions.onSession` | `wt_server_accept`, which can also refuse |
| `ServerOptions.log` | `wt_server_config.log`, read with `wt_engine_read_log` |
| `ServerOptions.debug` | `wt_server_config.debug` |
| `QuicLbOptions.serverId` | `wt_quic_lb_config.server_id` |
| `QuicLbOptions.nonceLen` | `wt_quic_lb_config.nonce_len` |
| `QuicLbOptions.configRotation` | `wt_quic_lb_config.config_rotation` |
| `EgressPacerOptions.pps` | `wt_experimental_pacer.rate` |
| `EgressPacerOptions.clump` | `wt_experimental_pacer.clump` |
| `EgressPacerOptions.queueMs` | `wt_experimental_pacer.queue_ms` |
| `WebTransportServer.address` | `wt_server_port`; the host is the one you gave |
| `WebTransportServer.congestionControl` | — what you passed |
| `WebTransportServer.updateCert` | `wt_server_update_tls` |
| `WebTransportServer.updateTls` | `wt_server_update_tls` |
| `WebTransportServer.replaceSniCerts` | `wt_tls_update.replace_sni` |
| `WebTransportServer.upsertSniCert` | `wt_tls_update.sni_certs` |
| `WebTransportServer.removeSniCert` | `wt_tls_update.remove_names` |
| `WebTransportServer.setUnknownSniPolicy` | `wt_tls_update.unknown_sni` |
| `WebTransportServer.tlsSnapshot` | — what you passed |
| `WebTransportServer.sendDatagramMirror` | `wt_server_mirror_datagram` |
| `WebTransportServer.sendDatagramMirrorPaced` | `wt_experimental_server_mirror_datagram_paced` |
| `WebTransportServer.readMirrorReports` | `wt_experimental_server_mirror_reports` |
| `WebTransportServer.close` | `wt_server_close` |
| `WebTransportServer.metricsSnapshot` | `wt_server_get_stats`; `wt_server_prometheus` has all of it |
| **TLS** | |
| `ServerTlsOptions.certPem` | `wt_server_config.cert_pem` |
| `ServerTlsOptions.keyPem` | `wt_server_config.key_pem` |
| `ServerTlsOptions.sni` | `wt_server_config.sni_certs` |
| `ServerTlsOptions.unknownSniPolicy` | `wt_server_config.unknown_sni` |
| `ServerTlsOptions.allowSelfSigned` | `wt_server_config.self_signed` |
| `ServerTlsSniEntry.serverName` | `wt_sni_cert.server_name` |
| `ServerTlsSniEntry.certPem` | `wt_sni_cert.cert_pem` |
| `ServerTlsSniEntry.keyPem` | `wt_sni_cert.key_pem` |
| `ServerTlsUpdate.certPem` | `wt_tls_update.cert_pem` |
| `ServerTlsUpdate.keyPem` | `wt_tls_update.key_pem` |
| `ServerTlsUpdate.sni` | `wt_tls_update.replace_sni` |
| `ServerTlsUpdate.sniUpsert` | `wt_tls_update.sni_certs` |
| `ServerTlsUpdate.sniRemove` | `wt_tls_update.remove_names` |
| `ServerTlsUpdate.unknownSniPolicy` | `wt_tls_update.unknown_sni` |
| **Client** | |
| `ClientOptions.tls` | `wt_client_config.trust` |
| `ClientOptions.tls.caPem` | `wt_client_trust.ca_pem` |
| `ClientOptions.tls.serverName` | `wt_client_config.server_name` |
| `ClientOptions.tls.insecureSkipVerify` | `WT_TRUST_INSECURE` |
| `ClientOptions.limits` | `wt_client_config.limits` |
| `ClientOptions.log` | `wt_client_config.log`, read with `wt_engine_read_log` |
| `ClientOptions.debug` | `wt_client_config.debug` |
| `ClientOptions.serverCertificateHashes` | `wt_client_trust.certificate_hashes` |
| `ClientOptions.serverCertificateHashes.algorithm` | — always SHA-256, the only one there is |
| `ClientOptions.serverCertificateHashes.value` | `wt_client_trust.certificate_hashes` |
| `ClientOptions.congestionControl` | `wt_client_config.congestion_control` |
| `ClientOptions.allowPooling` | `wt_client_config.allow_pooling` |
| `ClientOptions.requireUnreliable` | `wt_client_config.require_unreliable` |
| `ClientOptions.strictW3CErrors` | — about JavaScript error classes |
| `ClientOptions.enable0Rtt` | `wt_client_config.enable_0rtt` |
| `ClientOptions.qpackMaxTableCapacity` | `wt_client_config.qpack_max_table_capacity` |
| `ClientOptions.enableDynamicQpack` | `wt_client_config.qpack_max_table_capacity` |
| **Limits** | |
| `LimitsOptions.maxSessions` | `wt_limits.max_sessions` |
| `LimitsOptions.maxHandshakesInFlight` | `wt_limits.max_handshakes_in_flight` |
| `LimitsOptions.maxStreamsPerSessionBidi` | `wt_limits.max_streams_per_session_bidi` |
| `LimitsOptions.maxStreamsPerSessionUni` | `wt_limits.max_streams_per_session_uni` |
| `LimitsOptions.maxStreamsGlobal` | `wt_limits.max_streams_global` |
| `LimitsOptions.maxDatagramSize` | `wt_limits.max_datagram_size` |
| `LimitsOptions.maxQueuedBytesGlobal` | `wt_limits.max_queued_bytes_global` |
| `LimitsOptions.maxQueuedBytesPerSession` | `wt_limits.max_queued_bytes_per_session` |
| `LimitsOptions.maxQueuedBytesPerStream` | `wt_limits.max_queued_bytes_per_stream` |
| `LimitsOptions.streamReceiveWindow` | `wt_limits.stream_receive_window` |
| `LimitsOptions.receiveWindow` | `wt_limits.receive_window` |
| `LimitsOptions.sendWindow` | `wt_limits.send_window` |
| `LimitsOptions.backpressureTimeoutMs` | `wt_limits.backpressure_timeout_ms` |
| `LimitsOptions.handshakeTimeoutMs` | `wt_limits.handshake_timeout_ms` |
| `LimitsOptions.idleTimeoutMs` | `wt_limits.idle_timeout_ms` |
| `LimitsOptions.keepAliveIntervalMs` | `wt_limits.keep_alive_interval_ms` |
| `LimitsOptions.streamIdleWarningMs` | — warns about JavaScript streams nobody reads |
| `RateLimitOptions.handshakesPerSec` | `wt_rate_limits.handshakes_per_sec` |
| `RateLimitOptions.handshakesBurst` | `wt_rate_limits.handshakes_burst` |
| `RateLimitOptions.handshakesBurstPerPrefix` | `wt_rate_limits.handshakes_burst_per_prefix` |
| `RateLimitOptions.streamsPerSec` | `wt_rate_limits.streams_per_sec` |
| `RateLimitOptions.streamsBurst` | `wt_rate_limits.streams_burst` |
| `RateLimitOptions.datagramsPerSec` | `wt_rate_limits.datagrams_per_sec` |
| `RateLimitOptions.datagramsBurst` | `wt_rate_limits.datagrams_burst` |
| **Sessions** | |
| `ServerSession.incomingBidirectionalStreams` | `wt_session_accept_bidi` |
| `ServerSession.incomingUnidirectionalStreams` | `wt_session_accept_uni` |
| `ServerSession.createBidirectionalStream` | `wt_session_open_bidi` |
| `ServerSession.createUnidirectionalStream` | `wt_session_open_uni` |
| `ServerSession.metricsSnapshot` | `wt_session_get_stats` |
| `ServerSession.goAway` | `wt_session_go_away` |
| `StreamOpenOptions.waitUntilAvailable` | the `timeout_ms` of `wt_session_open_bidi` |
| **Exports** | |
| `connect` | `wt_client_connect` |
| `createServer` | `wt_server_listen` |
| `exportTicketVault` | `wt_engine_export_tickets` |
| `importTicketVault` | `wt_engine_import_tickets` |
| `metricsToPrometheus` | `wt_server_prometheus` |
| `clientPoolMetricsSnapshot` | `wt_engine_get_pool_stats` |
| `openReadSink` | `wt_experimental_stream_open_sink` |
| `releaseNativeMemory` | — the program's own allocator does this |
