# Test contracts

Use these IDs to find suites exercising each requirement. Public behavior follows the cited specification. Internal rules describe verification obligations and do not extend the public API. The source column points to the relevant project document. The ORDER conversion follows [Web IDL](https://webidl.spec.whatwg.org/#abstract-opdef-converttoint) and VARINT follows [RFC 9000 section 16](https://www.rfc-editor.org/rfc/rfc9000.html#section-16).

Run `bun scripts/check-test-contracts.ts --json` to look up suite paths, declaration lines, assertion sites and associated IDs. Package suites omit `packages/webtransport/test/`. Rust uses `rs/<crate>/` for `crates/<crate>/src/` and omits `.rs`. Other locations are repository relative. All aliases omit `.test.ts` where present.

The gate checks tracked TypeScript test, spec and Playwright files, package helpers calling expect, crate files containing Rust test attributes and assertion helpers under `_tests/` or marked with a test-only `_for_tests` function, Python test files, standalone Node tests, named shell suites and the vendored Rust suites and helpers. Each suite in the JSON index carries its required workflow, job, condition and command from `scripts/test-execution.ts`. Commands must occur in blocking YAML steps. The manifest checks wiring only. Runtime results, generated parameter combinations, conditional skips, shell branches and platform availability require separate execution evidence. Shell candidates identify places to inspect and are not an assertion count. The index lists static sites. Generated cases can share a declaration. Custom matchers, macros, helpers and indirect registrations can escape static discovery. A suite link identifies a review scope. It does not certify every assertion or every input partition. Add the relevant rule and suite together when expanding coverage.

| ID | Source | Required behavior | Suites |
|---|---|---|---|
| CALLBACK | SPEC.md | A thrown or rejected callback closes only its session with 0 and E_INTERNAL. Keep exception text in the server log with the failing session ID and live peer address. | cross-engine/onsession-failure |
| CLOSE | SPEC.md | Reject malformed session close keys, codes outside unsigned 32 bits and reasons over 1024 UTF-8 bytes before changing state. Preserve valid boundary values. | cross-engine/close-info-keys native/session/close-arguments unit/contract-boundaries wasm/client/wasm-close-reason |
| DICTS | SPEC.md | Accept ordinary and null-prototype option records. Reject arrays, class instances and unknown keys where the package owns the dictionary. | cross-engine/null-options cross-engine/option-container-shapes cross-engine/strict-option-values cross-engine/unknown-option-keys unit/contract-boundaries native/client/client-options-validation wasm/limits/wasm-option-errors |
| LIMITS | SPEC.md | Enforce the inclusive integer floors and ceilings in Accepted limit ranges, default omitted fields and reject unsafe integers. Apply cross-field constraints separately. | cross-engine/default-limits cross-engine/engine-parity-options native/session/boundary-limits native/session/limit-ceilings unit/contract-boundaries rs/core/limits_tests rs/native/options_json/limits_tests wasm/limits/wasm-limit-ceilings wasm/limits/wasm-limits wasm/limits/wasm-limits-errors |
| ADMISSION | SPEC.md | Reject excess sessions, handshakes and IP allocations without charging refused attempts as active sessions. Return capacity after teardown. | cross-engine/per-ip-session-cap native/session/max-sessions-admission native/session/handshake-timeout native/session/accept-error-codes native/session/session-accept native/client/client-admission-codes rs/core/rate_limit_tests rs/wasm/endpoint_tests/session_cap_refusal wasm/limits/wasm-limits-host-tokens wasm/limits/wasm-rate-limit-aliases rs/core/server_accept/request_tests |
| ERRORS | SPEC.md | Preserve documented E_ strings and distinguish session termination, refused admission and stream errors at the public boundary. | cross-engine/server-error-codes unit/contract-boundaries native/session/error-codes native/internals/internal-error-propagation native/internals/close-boundaries rs/core/error_tests rs/core/client/connect_error_tests rs/core/client/open_reply_tests rs/native/options_json/client_tests rs/wasm/endpoint_tests/datagram_unsupported rs/native/napi_error |
| CONNECT | SPEC.md | Settle connection setup exactly once even when close wins during handshake. Release pending admission and socket owners on failure. | cross-engine/connect-racing-server-close cross-engine/connect-lost-server-close cross-engine/connect-time-close native/client/connect-close-order native/client/connect-env-teardown native/client/internal-connect-race native/client/client-socket-release native/client/client-close-on-exit rs/wasm/endpoint_tests/connect_client rs/wasm/endpoint_tests/connect_server rs/wasm/endpoint/primary_tests rs/native/client/registry_tests rs/core/client/connect_cancel_tests |
| SESSION | SPEC.md | Expose the negotiated session, peer and readiness on success. Settle closed once on shutdown and stop forwarding after close. | cross-engine/engine-parity-session cross-engine/client-close-forwarder-exit cross-engine/server-close-session-closed cross-engine/server-close-in-onsession native/session/lifecycle native/session/liveness-close-contract native/client/client wasm/client/wasm-session-peer wasm/server/wasm-server-session-parity rs/core/session_tests rs/native/session_napi_tests rs/wasm/endpoint_tests/close_past_event_cap rs/native/session_napi_handle_tests rs/core/session_handle_tests |
| DRAIN | SPEC.md | Stop admitting new work during drain, deliver the closing signal and close late accepts with the registered shutdown reason. | native/session/drain native/server/native-goaway native/server/server-close-late-accept rs/wasm/endpoint_tests/shutdown_close rs/wasm/endpoint_tests/session_lifecycle/closing |
| FACADE-FAILURE | PARITY_MATRIX.md | A foreign send group or failed native stats request raises InvalidStateError. A rejected drain signal still settles the facade notification. | unit/facade-failures |
| PIN-VIEW | SPEC.md | Use only the requested BufferSource view for certificate pin bytes and refuse array-like impostors. | unit/facade-failures |
| STREAM-OPEN | SPEC.md | Enforce directional and global stream caps, distinguish immediate refusal from bounded waiting and restore each slot exactly once. | cross-engine/engine-parity-stream-open cross-engine/never-accepted-stream-slot cross-engine/stream-open-options native/client/client-stream-limits native/client/client-unaccepted-stream-close native/streams/bidi-slot-matrix native/streams/late-stream-accept native/streams/server-created-stream-slot native/internals/internal-wait-until-available rs/wasm/endpoint_tests/stream_limits rs/core/client/open_reply_tests rs/core/stream_open_wait_tests |
| STREAM-IO | SPEC.md | Preserve byte order, exact BufferSource slices and independent bidi halves through FIN. Reorder only pending work. Count successful writes and delivered reads, excluding sink frames. A worker's writes complete without releasing anything through another environment. | cross-engine/facade-stream-stats cross-engine/engine-parity-stream-io native/streams/bidi-both-directions native/streams/buffer-source-write native/streams/uni-destroy-after-end wasm/facade/wasm-buffer-source-write wasm/endpoint/wasm-stream-echo wasm/endpoint/wasm-stream-write-order rs/wasm/endpoint_tests/stream_io rs/core/client_stream/chunk native/streams/worker-stream-write rs/core/session_handle_tests |
| STREAM-ERROR | SPEC.md | Surface peer STOP_SENDING to the writer and RESET_STREAM to the reader. Preserve application codes and reject out-of-range values. | cross-engine/stream-error-code-range cross-engine/stream-write-failure native/client/client-stream-error-codes native/streams/stream-peer-error-codes native/streams/stream-reset-under-backpressure native/streams/stream-write-failure native/streams/facade-handled-stream-error wasm/endpoint/wasm-stream-signals wasm/endpoint/wasm-stream-write-failure rs/core/stream_fault_tests rs/wasm/wt_error rs/core/client_stream/bridge_fault_tests |
| STREAM-END | SPEC.md | Session end settles outstanding operations with the session outcome. Do not synthesize a reset or stop for normal session closure. | rs/core/client/stream_end_tests cross-engine/idle-writer-end cross-engine/engine-parity-stream-session-end cross-engine/server-created-stream-session-end cross-engine/session-end-sends-no-reset cross-engine/session-end-sends-no-stop native/streams/node-stream-read-at-session-end native/streams/read-beside-write-at-session-end native/streams/server-stream-session-end native/streams/foreign-session-end-destroy native/streams/foreign-session-end-relay rs/wasm/endpoint_tests/session_end_streams |
| BLOCKED | SPEC.md | Reject blocked writes on connection or session loss, return reserved bytes and prevent later success. | cross-engine/blocked-write-connection-loss cross-engine/blocked-write-session-end-native-server cross-engine/blocked-write-session-end-wasm-server cross-engine/blocked-writers helpers/blocked-write-cases.ts native/session/backpressure |
| FIN | SPEC.md | Keep finish pending until acknowledgement or terminal failure. A second finish must not create another wire FIN. | cross-engine/close-waits-for-fin-ack-native-server cross-engine/close-waits-for-fin-ack-wasm-server helpers/fin-ack-suite.ts wasm/endpoint/wasm-stream-finish-ack wasm/endpoint/wasm-stream-finish-overlap rs/wasm/endpoint_tests/stream_finished rs/core/client_stream/write_gate_tests |
| IDLE | SPEC.md | Count idle time from application activity. Include equality, exclude every active waiter and attached sink, warn once at capacity and disable at zero. | cross-engine/engine-parity-stream-idle native/streams/native-stream-idle unit/contract-boundaries |
| FAIRNESS | SPEC.md | Let other writable streams progress while one stream is blocked. Respect per-stream and session budgets. | cross-engine/stream-send-fairness native/streams/server-send-fairness native/streams/stream-oversized-write native/hardening/fairness |
| BYTES | SPEC.md | Charge accepted bytes once and return reservations on refusal, cancellation and release. Counters must distinguish rejected writes. A zero native global or session budget refuses every nonempty write and bounds receive waits. A positive one-byte limit still admits one byte. | native/streams/zero-byte-budgets cross-engine/engine-parity-stream-write-counters cross-engine/held-stream-refused-chunk rs/core/client_stream/send_admission_server_tests rs/core/client_stream/send_admission_tests rs/core/client_stream/send_budget_tests rs/core/client_stream/write_admit_tests rs/wasm/endpoint_tests/budgets_limits rs/wasm/endpoint_tests/session_budgets wasm/limits/wasm-limits-budgets wasm/limits/wasm-limits-real-wasm |
| DATAGRAM | SPEC.md | Enforce negotiated size, bounded admission and FIFO send order. Count receive overflow separately from sender refusal. | cross-engine/engine-parity-datagrams cross-engine/datagram-receive-overflow cross-engine/datagram-send-eviction native/datagrams/client-datagram-order native/datagrams/client-sync-datagram-send native/datagrams/datagram-payload-type native/client/client-datagram-drop-metrics rs/wasm/endpoint_tests/datagrams wasm/endpoint/wasm-datagram-echo rs/core/session_handle_tests |
| BATCH | SPEC.md | Preserve datagram boundaries and report admitted counts. Release outstanding buffers on batch failure and close. | native/datagrams/datagram-batch-delivery native/datagrams/datagram-batch-lifecycle native/datagrams/datagram-send-batch rs/core/datagram_batch |
| MIRROR | SPEC.md | Reflect the intended payload only to selected targets, cap mirror targets at 10000 and limit buffered reports to 4096. | native/datagrams/datagram-reflector native/datagrams/native-datagram-mirror-paced native/datagrams/native-datagram-mirror native/datagrams/native-datagram-reflector native/datagrams/numeric-input-normalization rs/core/datagram_mirror_tests rs/core/datagram_reflector_tests rs/native/datagram_reflector_napi unit/contract-boundaries |
| PACER | SPEC.md | Require integer pps in 1..1000000, optional clump in 1..64 and queueMs in 1..5000. Bound pacing queues and expose counters. | native/server/native-egress-pacer-option native/internals/internal-pacer-stats-forward rs/core/egress_pacer_tests unit/contract-boundaries |
| TLS | SPEC.md | Validate certificate material, trust and server names before use. Reject mismatches and preserve the prior working identity on rejected rotation. | cross-engine/server-pem-option-types cross-engine/server-tls-server-name native/client/client-tls-option-types native/tls/tls native/tls/tls-rotation rs/core/server_tls_tests wasm/server/wasm-cert wasm/server/wasm-cert-rotator wasm/client/wasm-ca-trust wasm/client/wasm-trust-options rs/wasm/cert rs/wasm/verify_tests rs/wasm/server_tls_tests rs/wasm/verify/pinned_cache rs/native/options_json/client_tests |
| RUNTIME-WARNING | OPERATIONS.md | Warn once on Bun 1.3.13 about the WritableStream leak and 1.3.14 fix. Suppress for 1, true or yes, missing or malformed versions, and supported versions. | unit/runtime-warning |
| DATABASE-OWNERS | OPERATIONS.md | Close abandoned IndexedDB opens without affecting the retry. Preserve transaction failures, create only missing stores and evict corrupt tickets. | wasm/client/wasm-ticket-store-hosts |
| IDLE-WARNINGS | SPEC.md | Use the matching directional stream limit and idle threshold, warn at most once per session, preserve refusal identity and omit client peer fields without debug. | unit/idle-warning |
| RESERVATION-OWNERS | ARCHITECTURE.md | Keep exact per-stream, per-session and global balances, preserve siblings, and return failed or released tokens once. | unit/reservation-ownership |
| RESERVATION-PUMP | ARCHITECTURE.md | Wake one parked writer on progress. During close, shut connections before returning held tokens and flush before freeing the endpoint exactly once. | wasm/endpoint/wasm-endpoint-pump |
| TICKET-FLUSH | ARCHITECTURE.md | Charge 64 post-connect polls only for enabled endpoints and share the store only on explicit request. | rs/wasm/endpoint_tests/tls_zero_rtt |
| WASM-TICKETS | ARCHITECTURE.md | Overflow the eight-ticket per-server bound with real TLS tickets and consume the retained queue to exhaustion. | rs/wasm/ticket_store_tests |
| RING-EPISODES | ARCHITECTURE.md | Distinguish rejected marks, completed episodes, registration replacement and removal. Disconnect releases only a restored priority mark. | rs/core/udp_send_batch_tests |
| RESUMPTION-CAPS | ARCHITECTURE.md | Keep at most 256 server names per hint or ticket map and eight tickets per server. Preserve existing hint updates, discard excess imports and drain each ticket once. | rs/core/zero_rtt_tests |
| TICKET | SPEC.md | Scope tickets to the correct peer and trust configuration. Reject invalid store parameters and distinguish accepted early data from fallback. | native/client/native-0rtt native/client/ticket-vault-arguments wasm/client/wasm-0rtt wasm/client/wasm-ticket-store-hosts wasm/client/wasm-ticket-store-option rs/core/zero_rtt_tests rs/wasm/ticket_store_tests rs/wasm/endpoint_tests/tls_zero_rtt rs/core/client/connect_0rtt_tests rs/core/server_spawn/topology rs/native/zero_rtt_napi |
| LOG | SPEC.md | Deliver session events to the configured callback without leaking callback failures into unrelated work. | native/client/client-log wasm/client/wasm-client-log wasm/client/wasm-log-events rs/core/client_log_tests rs/native/tsfn_status native/server/server-worker-teardown-backlog |
| WINDOWS | SPEC.md | Validate explicit native flow-control windows independently from application queue budgets. | native/session/flow-control-windows |
| COUNTED-OPS | ARCHITECTURE.md | Every session promise must return through the counted helper chain. Single datagram calls stay on the N-API runtime. Stream work and bulk discard use the dedicated runtime. A worker terminated with a session, stream open, read-group, TLS rotation or stream read, write or finish promise in flight leaves the process running. | rs/native/session_napi_tests rs/core/client_stream/core_tests native/session/session-promise-worker-teardown native/internals/handle-promise-worker-teardown |
| CONNECT-GUARDS | WASM_PROTOCOL_SCOPE.md | Reject DATA before initial request or final response HEADERS and prohibited known frames after successful CONNECT with connection error H3_FRAME_UNEXPECTED (RFC 9114 §§4.1 and 4.4). Skip unknown extensions, allow interim responses and process optimistic capsules only after accepting the request. A closed CONNECT ignores DATA and a single-session peer ignores per-stream flow capsules. | rs/wasm/endpoint_tests/endpoint_submodule_coverage |
| RESET-CODE | SPEC.md | Every accepted reset stream ends with E_STREAM_RESET on the error object, never clean EOF. | native/recv/stream-chunk-batch-reset |
| SYNC-SEND | TESTPLAN.md | Count distinct one-byte deliveries for a loopback majority. Check synchronous success and would-block fallback separately using a controlled handle. | native/datagrams/client-sync-datagram-send |
| OPTIONAL-COUNTERS | METRICS.md | Export present transport drops and abandoned streams including zero. Omit missing series. | native/server/prometheus-labels |
| SINK-LIMIT | RFC_STREAM_SINK.md | Hold 1024 live sinks, require E_SINK_LIMIT on the next open, release one permit, reopen and drain all permits. | sink/sink-capacity |
| SEND-TICKET | ARCHITECTURE.md | An eligible current ticket wakes the front waiter without removing its membership. An obsolete ticket cannot wake or dequeue its replacement. | rs/core/client_stream/send_admission_server |
| FEEDER | ARCHITECTURE.md | Cancel prepared keys only when startup throws before a feeder claims them. Retire completed feeders and discard late data after owner release. | unit/read-group-failures |
| CHILD-DEADLINE | TESTPLAN.md | Drain both child pipes during execution and terminate a stalled child at the configured deadline even when its pipes stay open. | unit/child-deadline |
| TICKET-OWNERSHIP | OPERATIONS.md | Preserve colliding temporary files, close owned descriptors, remove failed writes and retain the prior ticket on failure. | unit/ticket-file-ownership |
| QPACK-WIRE | OPERATIONS.md | Forward explicit QPACK values including false and zero while leaving unspecified settings absent. | unit/host-settings |
| SINK | SPEC.md | Check framing and sink options before attachment, refuse a ring that is not a SharedArrayBuffer, preserve chunk order and release the reader on sink or session close. | sink/options-validation sink/sink-native-lifecycle sink/sink-native-raw-binding sink/sink-native-session-end sink/sink-native sink/sink-wasm wasm/facade/wasm-sink-chunking rs/core/stream_sink/source rs/native/client_stream/sink_napi/options rs/core/client_stream/sink_open/producer rs/core/stream_sink_tests |
| ORDER | PARITY_MATRIX.md | Convert sendOrder once using Web IDL long long. Reject BigInt and Symbol after primitive conversion. Preserve conversion errors, higher priority first, stable ties and round-robin starts across active groups even after removal or rejection. | cross-engine/stream-open-options cross-engine/w3c-facade-conformance |
| FACADE | PARITY_MATRIX.md | Validate constructor dictionaries and preserve ready, closed, error and close mappings for each facade. | cross-engine/w3c-constructor-option-types cross-engine/w3c-facade-conformance parity/parity-baseline parity/parity-compat parity/parity-error-close parity/parity-facade-lifecycle parity/parity-options parity/parity-robustness wasm/facade/wasm-facade-options wasm/facade/wasm-facade |
| WEB-IO | PARITY_MATRIX.md | Preserve Web Streams lock, cancellation, close and datagram writable semantics across the supported facade surfaces. | parity/parity-streams parity/parity-datagrams wasm/facade/wasm-datagram-facade wasm/facade/wasm-facade-streams |
| POOL | PARITY_MATRIX.md | Reuse only compatible connection settings and isolate session shutdown from unrelated pooled sessions. | parity/parity-pooling wasm/client/wasm-client-pool wasm/client/wasm-manager-isolation wasm/client/wasm-multi-session wasm/client/wasm-parity-helpers rs/core/client_pool_tests rs/core/client/close_flush_tests |
| PORTABLE | PARITY_MATRIX.md | Keep native-only features out of the portable type surface and preserve common server and optional WebTransport-like members. | cross-engine/portable-server cross-engine/public-surface-contract wasm/facade/webtransport-like unit/webtransport-like-optional |
| INTEROP | PARITY_MATRIX.md | Native and WASM peers must exchange streams and datagrams and agree on session closure. | cross-engine/cross-engine wasm/facade/wasm-native-interop |
| DEADLINE | ARCHITECTURE.md | Use monotonic remaining time. First settlement wins, pre-abort starts no timer, and all input failures are observed even after cancellation. | unit/runtime-portability rs/core/async_ops_tests |
| LINE | ARCHITECTURE.md | Admit only the oldest live datagram ticket. Accept exact capacity, reject arithmetic overflow without charging, wake all registered successors on head removal and release charges once. | rs/core/session_registry_tests |
| OWNERS | ARCHITECTURE.md | Keep reachable stream halves usable. Release abandoned owners without double accounting or cancelling a live sibling. | cross-engine/gc-abandoned-send-half cross-engine/engine-parity-stream-session-end native/streams/collected-stream-bookkeeping native/streams/server-opened-stream-owners native/streams/server-resource-session-gone native/streams/session-streams-handles native/streams/stream-abandoned-metric native/streams/stream-retention native/streams/stream-symbols wasm/client/wasm-abandoned-streams rs/core/client_stream/bridge_release_tests rs/core/client_stream/bridges_write rs/core/client_stream/client_stream_tests rs/core/client_stream/bridge_fault_tests |
| UDP-MAPPING | OPERATIONS.md | Map only the native glibc Linux arm64 and x64 receive batch layout. Preserve alignment, zeroing, contents and ownership on resize or failure. Release the mapping on free. | rs/native/arm64_allocator rs/native/arm64_allocator/tests/miri_checks |
| INTEROP-KEY | CI.md | Reject short P-256 fixture scalars, accept the same fixed-width identity, replace stale cached material and reuse the validated pair. | native/tls/interop-key |
| NATIVE-BROWSERS | CI.md | Require every declared product, device and exchange on the same revision. Reject incomplete, duplicate, stale and simulator-only device records. | repo-gates/internal-native-matrix |
| REGISTRY-RELIEF | OPERATIONS.md | Explicit memory relief skips busy and occupied shards, preserves live entries and releases unused capacity without initializing dormant registries. | rs/core/engine/shards_tests |
| RECLAIM | ARCHITECTURE.md | Release unread datagrams, background tasks and registry entries on shutdown even when handles outlive the session. | native/datagrams/datagram-unread-session-release rs/core/session/registry_lifecycle_tests rs/core/spawn_tracked_tests rs/native/native_memory rs/core/transport_memory_tests rs/wasm/endpoint_tests/reclaim rs/wasm/endpoint_tests/stream_release rs/core/server_accept/accept_loop_tests rs/core/server_bridges_tests |
| READ | ARCHITECTURE.md | Preserve exclusive read ownership, chunk order and terminal signals across group and batch reads; a read racing a direct read in flight reports E_SINK_READ_ACTIVE. A key becomes reusable only after both its sink and feeder release it. | native/recv/native-read-group-stress native/recv/native-read-group native/recv/native-readable native/recv/stream-chunk-batch-reset native/recv/stream-chunk-batch sink/sink-native-raw-binding rs/core/read_group_tests rs/core/read_ownership rs/native/payload_buffer/napi_transfer_tests rs/native/payload_buffer_tests |
| ENGINE | ARCHITECTURE.md | An engine starts each runtime once, on first use, and refuses with E_INTERNAL when it cannot. Its shutdown closes every server and client session, settles their waiters, frees their ports and refuses new ones; a shutdown cut short says so and still leaves nothing; a dropped engine stops what it ran; another engine of the process is not affected. A request that reaches a queue as its reader leaves ends instead of waiting for ever. | rs/core/engine/runtimes rs/core/engine/shutdown_tests rs/native/napi_diagnostics rs/core/queued_reply |
| SERVER | ARCHITECTURE.md | Bind the selected host, report the actual address and isolate server workers and shutdown from process lifetime. Close a server whose JavaScript environment is torn down without closing it, through the close path, and never close a closed server again. Let a close in flight at that teardown finish on its own server and settle nothing in the torn-down environment, and take the server's callbacks back on the environment's thread. Reject close with the error the other async methods reject with, and never leave it pending or throw instead. | native/server/server-bind-host native/server/server-unreferenced-lifetime native/server/server-worker-threads native/server/server rs/native/server_napi_tests rs/core/server_spawn_tests rs/core/server_tests rs/core/lib_tests rs/core/client/client_tests rs/core/quic_runtime_tests rs/core/socket_witness rs/core/endpoint_cut_tests rs/core/server/socket_release_tests native/server/server-close-socket-release native/server/server-worker-teardown rs/native/env_teardown_tests rs/native/tsfn_slot_tests native/internals/native-promise-settle rs/core/server/close_tests rs/ffi/engine_tests rs/uniffi/engine_tests |
| UDP | ARCHITECTURE.md | Respect receive runtime, driver, ACK cadence, socket buffer and batch settings without changing packet boundaries. | native/server/server-ack-cadence native/server/server-datagram-driver native/server/server-recv-runtime native/server/server-udp-send-batch native/server/server-udp-send-buffer rs/core/ack_cadence rs/core/datagram_driver rs/core/udp_send_batch/linux_tests rs/core/udp_send_batch_tests rs/core/udp_send_batch/socket rs/core/udp_send_batch/flusher_tests |
| ROUTING | ARCHITECTURE.md | Preserve connection routing across workers, validate reuse-port steering and decode configured server identifiers. | native/server/native-quic-lb native/server/native-reuse-port-steering native/server/native-reuse-port rs/core/quic_lb_tests rs/core/reuseport_steering_tests |
| STATS | ARCHITECTURE.md | Report transport counters with stable labels and session scope. Keep diagnostic events bounded. | native/server/prometheus-labels native/server/prometheus-parity native/internals/internal-quic-stats rs/core/prometheus_tests rs/core/event_batcher_tests rs/core/metrics_tests rs/native/metrics_napi rs/core/server_metrics_tests rs/core/send_path_diagnostics_tests rs/core/runtime_events/log_tests |
| DEFENSE | ARCHITECTURE.md | Refuse malformed and excessive work without losing service for admitted peers or bypassing configured budgets. | native/hardening/abuse native/hardening/acceptance native/hardening/adversarial-protocol native/hardening/adversarial native/hardening/hardening-regressions native/hardening/hardening native/hardening/robustness wasm/limits/wasm-abuse rs/wasm/governor_tests |
| VARINT | WASM_PROTOCOL_SCOPE.md | General QUIC integers consume exactly 1, 2, 4 or 8 bytes as advertised. Accept wider valid representations, reject incomplete prefixes and leave following bytes untouched. Encode minimally. | rs/wasm/varint |
| FRAMES | WASM_PROTOCOL_SCOPE.md | Respect HTTP/3 framing, peer QPACK settings and configured table bounds. Reject malformed capsules. | native/server/native-qpack wasm/limits/wasm-qpack-options rs/wasm/capsule_tests rs/wasm/h3_tests rs/wasm/endpoint_tests/frames_qpack rs/wasm/endpoint_tests/qpack_peer_settings rs/wasm/endpoint/frame_buf_tests |
| FLOW | WASM_PROTOCOL_SCOPE.md | Enforce received flow limits and extend credit only as the corresponding capacity returns. | rs/wasm/flow_control_tests rs/wasm/endpoint_tests/session_lifecycle/flow_grants rs/wasm/endpoint_tests/session_lifecycle/flow_limits |
| ENDPOINT | WASM_PROTOCOL_SCOPE.md | Keep endpoint state isolated, route input to the addressed connection and expose only valid handles and events across the bridge. | rs/wasm/bridge_tests rs/wasm/event_tests rs/wasm/handle rs/wasm/lib rs/wasm/congestion rs/wasm/endpoint_tests/endpoint_basics rs/wasm/endpoint_tests/endpoint_submodule_coverage rs/wasm/endpoint_tests/quic_transport wasm/endpoint/wasm-backend-collaborators wasm/endpoint/wasm-backend-edge-cases wasm/endpoint/wasm-dist-behavioral wasm/endpoint/wasm-endpoint-pump wasm/endpoint/wasm-manager-events wasm/endpoint/wasm-manager-lifecycle |
| ADDRESS | WASM_PROTOCOL_SCOPE.md | Validate target and bind arguments, propagate construction errors and clean up transports on failure. | wasm/client/wasm-connect-target-args wasm/endpoint/wasm-bun-udp wasm/endpoint/wasm-endpoint-addresses wasm/endpoint/wasm-endpoint-construction-errors wasm/endpoint/wasm-relay wasm/server/wasm-create-server wasm/server/wasm-serve-over-udp-arguments wasm/server/wasm-serve-over-udp-cleanup |
| DIRECT | WASM_PROTOCOL_SCOPE.md | Bound pending Direct Sockets writes by 256 requests and 4194304 bytes. Return capacity on completion and close. | unit/direct-sockets unit/contract-boundaries |
| WASM-RAW-DELIVERY | WASM_PROTOCOL_SCOPE.md | Stop payload delivery and free reservations on stop, distinguish discarded from delivered FIN at session end, and deliver queued incoming streams once despite callback errors. | wasm/endpoint/wasm-stream-raw-delivery |
| WASM-END | WASM_PROTOCOL_SCOPE.md | Report close detail to the right session, distinguish missing stream halves and stop subsequent work on terminal errors. | rs/wasm/endpoint_tests/close_event_detail rs/wasm/endpoint_tests/session_close rs/wasm/endpoint_tests/stream_missing_half wasm/endpoint/wasm-security-close wasm/endpoint/wasm-stream-missing-half |
| LOADERS | TESTPLAN.md | Resolve the requested runtime artifact for supported targets and report missing or incompatible binaries actionably. | native/internals/internal-native-loader native/internals/native-loader unit/load-wasm-module-error |
| FIXTURE | TESTPLAN.md | Allocate isolated test ports and surface exhaustion without unbounded retry. | unit/next-port |
| SCENARIOS | TESTPLAN.md | Preserve payload identity and recipient isolation during broadcast, bulk transfer, game traffic, room membership changes, churn and RPC. | scenarios/scenario-broadcast scenarios/scenario-bulk scenarios/scenario-churn scenarios/scenario-game scenarios/scenario-rooms scenarios/scenario-rpc |
| REFERENCE | TESTPLAN.md | Preserve reference message framing, shard routing, per-client phase barriers, absolute datagram deadlines, cancellation, successful-send accounting and worker configuration. | rs/reference/g6_protocol rs/reference/g6_server_tests rs/reference/g6_sharding_tests rs/reference/load_client_tests rs/reference/load_client/deadline_tests rs/reference/load_client/schedule_diagnostics_tests rs/reference/mmo_client/thread_qos rs/reference/mmo_client_phase_barrier_tests rs/reference/mmo_client_tests |
| REFERENCE-STDOUT | TESTPLAN.md | Reference binaries whose stdout tools parse write only their records there: argument, option and configuration refusals reach stderr with empty stdout, and a live load-client run against the reference server prints exactly the transcript records and one verdict. | crates/reference/tests/stdout_contract rs/adversary/main |
| LOAD-PROBE | TESTPLAN.md | Assemble fragmented echo and reset requests through FIN within 128 bytes. Recognize a uni stop request without waiting for FIN. | rs/core/client_stream/probe rs/core/session_tests |
| SCALE-RESIDENCY | TESTPLAN.md | Reject incomplete rollups and underdriven campaigns. Replay warmup client traffic and per-port server counts and latency snapshots. Server histograms include setup probes. Preserve independent component limits, the original recovery reference, raw peak and release review. | tools/load/linux-residency tools/load/scale-residency tools/load/verify-warmup |
| MEASURE | TESTPLAN.md | Attribute receive counts and latency samples to the intended phase and participant. Keep incomplete evidence distinct from a passing measurement. | rs/reference/latency_probe_tests rs/reference/receiver_diagnostic/linux_tests rs/reference/receiver_diagnostic_tests tools/load/distributed-scale tools/load/join-failure-acceptance tools/load/egress-fanout tools/load/latency-instrumentation tools/load/soak-addon tools/load/soak-workflow-probes tools/load/soak-sampler tools/bench/bench-lib tools/bench/datagram-batch-e2e-probe tools/bench/datagram-delivery-floor |
| BROWSER | TESTPLAN.md | Establish authenticated browser transport and verify bidirectional echo, datagram boundaries, batching, negotiated QPACK and closure. | tools/interop/tests/cert-hash.pw.ts tools/interop/tests/chromium-client.pw.ts tools/interop/tests/datagram-stats tools/interop/tests/echo.pw.ts tools/interop/tests/edge-cases.pw.ts tools/interop/tests/h7-datagram-batch.pw.ts tools/interop/tests/interop-expanded.pw.ts tools/interop/tests-qpack/qpack.pw.ts tools/interop/tests-wasm/wasm-server.spec.ts |
| FAULT | TESTPLAN.md | Apply only configured UDP impairments and check bounded failure or recovery for each scenario. | tools/interop/tests/fault-matrix.spec.ts tools/interop/tests/udp-fault-proxy |
| DASHBOARD | TESTPLAN.md | Enforce dashboard access restrictions, render peer data as inert text and reject incomplete security evidence. | tools/interop/tests/compose-dashboard-security.pw.ts tools/interop/tests/compose-dashboard-security tools/interop/tests/security-evidence |
| EXAMPLE-LIMIT | TEST_CONTRACTS.md | Enforce the cumulative 256 KiB example limit and explicit lower bounds. Preserve exact equality and cancel immediately on overflow with RangeError naming the bound. | examples/stream-limit |
| OVERLOAD-CAP | TESTPLAN.md | Reserve before admission and release on close. Reconcile peak, admissions, refusals, teardown, client status and successful service after overload. | rs/reference/admission tools/load/overload-evidence |
| INSTALLED-WASM | TESTPLAN.md | Bind the health response and certificate pin to this server launch. Bound shutdown and verify exit, attempt all cleanups and remove temporary profiles after exit or failed launch. Require every installed Safari, Firefox and Chrome client to report all transfer checks, including receive flow control beyond the initial stream and byte limits. | tools/interop/installed-browser-wasm.ts tools/interop/tests/installed-browser-proof |
| BROWSER-RECLAIM | TESTPLAN.md | Each reconnect must reach ready, settle closed with the expected outcome within a deadline and release its server session before the next attempt. | tools/interop/tests/reconnect |
| BENCH-PROOF | TESTPLAN.md | Require complete client results, real measured traffic, bounded benchmark execution, pipe drainage and successful cleanup before accepting evidence. | tools/load/bench-lifecycle tools/load/bench-bandwidth-proof |
| LOAD-PROFILES | TESTPLAN.md | Bound child exit and pipe cleanup. Reconcile scheduled and eligible attempts, submissions, receipt and per-session progress with attributable policy drops. Verify companion bytes, FIN and zero teardown gauges. | tools/load/load-profiles-addon |
| LOAD-DEADLINE | TESTPLAN.md | Cancel stalled connections and streams at the shared absolute cutoff. Preserve peer refusals and close reasons, require acknowledgement before close or expiry, and reject timeouts regardless of error budget. | rs/reference/load_client/stream_deadline |
| LOAD-CLOSE | TESTPLAN.md | End each load session with a retransmitted session close so a lost first flight still ends the server session. Bound the wait, never report a local, late or foreign close as confirmed, and keep outcome files separate from the transcript. | rs/reference/load_client/close_outcome_tests rs/reference/load_client/schedule_diagnostics_tests |
| LOAD-JOIN | TESTPLAN.md | Join every load producer before reporting. Reject panic, cancellation, missed work and incomplete cleanup, even after abort. The opt-in per-task join diagnostics attribute every overdue task to its last phase (distinct stream-open vs opening waits and per-probe-operation phases) with bounded presentation and unknown durations reported explicitly. Wiring probes prove the diagnostics ride the real join path: each control is detected individually — reap capture vectors and suffix emission, the WRITE phase mark, the cutoff subtraction, the per-task waitedNs rendering and the unknown attribution — across a real blocked write await and abort. | rs/reference/load_client/join_tests rs/reference/load_client/join_diagnostics_tests rs/reference/load_client/schedule_diagnostics_tests rs/adversary/scenarios |
| SOAK-TERMINALS | TESTPLAN.md | Count each attempted datagram or stream once at completion. Distinguish probe sends from successful echoes, and opened streams from completed writes and FIN. | rs/reference/load_client/stats rs/reference/load_client_tests |
| WASM-INSTALL | CI.md | Fail if the Ubuntu toolchain cannot compile, archive and link the WASM probe. Publish tool paths only on success. | scripts/install-wasm-ubuntu.test.sh |
| FIREFOX-DEPS | CI.md | Match the pinned Playwright Firefox dependency plan exactly and verify installed packages before the browser run. | scripts/verify-firefox-ubuntu.test.sh |
| CODEQL-TRANSFER | CI.md | Transfer only a complete Rust database. Reject wrong revision, tool version or checksum before replacing the destination. | scripts/test-codeql-transfer.sh |
| NODE-READS | SPEC.md | Credit fulfilled BYOB reads only and omit unreliable counters when consumption bypasses the tracked reader. | scripts/verify-stream-progress.mjs |
| QUINN | FORK_MAINTENANCE.md | Verify QUIC wire handling, flow control, stream scheduling, congestion recovery including eligible BBR samples and expiry of stale peaks, packet accounting and connection state in the shared fork. | vendor/quinn-proto-fork/src/bloom_token_log.rs vendor/quinn-proto-fork/src/cid_generator.rs vendor/quinn-proto-fork/src/cid_queue.rs vendor/quinn-proto-fork/src/congestion/bbr/bw_estimation.rs vendor/quinn-proto-fork/src/congestion/bbr/min_max.rs vendor/quinn-proto-fork/src/congestion/bbr/mod.rs vendor/quinn-proto-fork/src/congestion/cubic.rs vendor/quinn-proto-fork/src/connection/ack_frequency.rs vendor/quinn-proto-fork/src/connection/assembler.rs vendor/quinn-proto-fork/src/connection/datagrams.rs vendor/quinn-proto-fork/src/connection/mod.rs vendor/quinn-proto-fork/src/connection/mtud.rs vendor/quinn-proto-fork/src/connection/pacing.rs vendor/quinn-proto-fork/src/connection/paths.rs vendor/quinn-proto-fork/src/connection/send_buffer.rs vendor/quinn-proto-fork/src/connection/spaces.rs vendor/quinn-proto-fork/src/connection/streams/recv.rs vendor/quinn-proto-fork/src/connection/streams/send.rs vendor/quinn-proto-fork/src/connection/streams/state.rs vendor/quinn-proto-fork/src/frame.rs vendor/quinn-proto-fork/src/packet.rs vendor/quinn-proto-fork/src/range_set/btree_range_set.rs vendor/quinn-proto-fork/src/range_set/tests.rs vendor/quinn-proto-fork/src/tests/mod.rs vendor/quinn-proto-fork/src/tests/token.rs vendor/quinn-proto-fork/src/tests/util.rs vendor/quinn-proto-fork/src/token.rs vendor/quinn-proto-fork/src/token_memory_cache.rs vendor/quinn-proto-fork/src/transport_parameters.rs |
| WT-PROTO | FORK_MAINTENANCE.md | Validate WebTransport frames, capsules, identifiers and QPACK wire data, including cancellation-safe parsing with async enabled. | vendor/wtransport-fork/wtransport-proto/src/application_error.rs vendor/wtransport-fork/wtransport-proto/src/bytes.rs vendor/wtransport-fork/wtransport-proto/src/capsule/close_wt_session.rs vendor/wtransport-fork/wtransport-proto/src/capsule/drain_wt_session.rs vendor/wtransport-fork/wtransport-proto/src/capsule/mod.rs vendor/wtransport-fork/wtransport-proto/src/datagram.rs vendor/wtransport-fork/wtransport-proto/src/frame.rs vendor/wtransport-fork/wtransport-proto/src/frame/cancellation_tests.rs vendor/wtransport-fork/wtransport-proto/src/headers.rs vendor/wtransport-fork/wtransport-proto/src/ids.rs vendor/wtransport-fork/wtransport-proto/src/qpack.rs vendor/wtransport-fork/wtransport-proto/src/session.rs vendor/wtransport-fork/wtransport-proto/src/stream.rs vendor/wtransport-fork/wtransport-proto/src/stream_header.rs vendor/wtransport-fork/wtransport-proto/src/varint.rs |
| WT-DRIVER | FORK_MAINTENANCE.md | Verify driver handoff, datagram delivery, settings, dynamic QPACK, resumed sessions, refusal, close and drain against the vendored transport. | vendor/wtransport-fork/wtransport/src/driver/datagram_handoff.rs vendor/wtransport-fork/wtransport/src/driver/mod.rs vendor/wtransport-fork/wtransport/src/driver/qpack.rs vendor/wtransport-fork/wtransport/src/driver/session_commands.rs vendor/wtransport-fork/wtransport/src/driver/streams/connect.rs vendor/wtransport-fork/wtransport/src/driver/streams/settings.rs vendor/wtransport-fork/wtransport/src/driver/utils.rs vendor/wtransport-fork/wtransport/src/error.rs vendor/wtransport-fork/wtransport/src/tls.rs vendor/wtransport-fork/wtransport/tests/datagram_driver/mod.rs vendor/wtransport-fork/wtransport/tests/datagram_legacy.rs vendor/wtransport-fork/wtransport/tests/datagram_pump.rs vendor/wtransport-fork/wtransport/tests/qpack_dynamic.rs vendor/wtransport-fork/wtransport/tests/session_close.rs vendor/wtransport-fork/wtransport/tests/session_drain.rs vendor/wtransport-fork/wtransport/tests/session_refuse.rs vendor/wtransport-fork/wtransport/tests/session_server/mod.rs vendor/wtransport-fork/wtransport/tests/utils/mod.rs vendor/wtransport-fork/wtransport/tests/zero_rtt.rs vendor/wtransport-fork/wtransport/tests/endpoint_try_accept.rs |
| SINK-EVIDENCE | RFC_STREAM_SINK.md | Verify candidate SHA, typed dispatch, idle and positive loaded duty, paired facade and sink at 8 streams × 100 Hz × 1024 bytes for 30s with 0.5ms wake, at least 1000 samples, ordered nonnegative finite quantiles and loaded sink p99 at most 5ms. | scripts/check-sink-gate |
| DEFAULTS-REGISTRY | defaults/README.md | Reject source drift, unregistered changes, duplicate entries and stale calibration evidence. | scripts/check-defaults.test.py |
| CAPACITY-COMPARISON | CAPACITY.md | Verify source digests and reject mismatched or underdriven comparisons. Keep boundary misses and diagnostic results separate from positive claims. | scripts/check-capacity |
| DARWIN-DESCRIPTORS | CI.md | Execute the live Darwin descriptor test on macOS, require one named pass and complete output, and preserve strict lsof stderr rejection. | scripts/darwin-tooling-gate |
| INDEX | CI.md | Require each tracked suite to resolve to a named requirement and each listed suite to exist. Reject duplicate IDs, blank rules, dangling sources and broad rejection matchers that accept watchdog errors. | scripts/check-test-contracts |
| SURFACE | CI.md | Reject unintended declaration changes and inconsistent experimental markers. Keep getting-started examples executable. | scripts/check-api-surface repo-gates/experimental-markers repo-gates/getting-started-samples |
| POLICY | CI.md | Pin actions, restrict workflow permissions, validate referenced scripts and enforce release-channel constraints. | repo-gates/internal-actions-policy-compatibility repo-gates/internal-actions-policy-release repo-gates/internal-actions-policy-workflows repo-gates/internal-actions-policy repo-gates/internal-release-channel repo-gates/workflow-script-paths |
| HYGIENE | CI.md | Reject tracked scratch data, unbounded waits, structural violations and inconsistent operational claims. | scripts/check-tracked-hygiene repo-gates/internal-bounded-waits repo-gates/internal-doc-truth-h7 repo-gates/internal-doc-truth-ops repo-gates/internal-doc-truth repo-gates/internal-structure |
| RUST-LINTS | CI.md | Pin every first-party Rust lint table and the root clippy.toml to the reviewed snapshot, keep every adopted lint in the guide floor at deny with floor parity exceptions reviewed in the gate source, require workspace opt-in or standalone parity, reject a nested clippy.toml or .clippy.toml and lint-lowering rustflags, RUSTFLAGS, clippy arguments or CLIPPY_CONF_DIR in cargo config, CI, package and shell scripts, reject #[allow], #[warn], reasonless #[expect] and unreviewed #[ignore], keep pinned forbid(unsafe_code), keep the test workflow's lint gate and workspace clippy steps unconditional and blocking, and keep test-only features out of production builds. Prove the shared table rejects a production unwrap under clippy -D warnings. | repo-gates/internal-rust-lints |
| PROOFS | CI.md | Reject missing or stale fuzz, parity, certificate and package evidence. Bound each test attempt through process exit and stream EOF. Fail on timeout even after a successful retry. Merge coverage by source location. Bind complete commands, browser reports, fault counters and summary members to the candidate revision, runtime, backend and platform. Check exact binary names and require the isolated package consumer to finish using the packaged addon. Compare each browser inventory to independent Playwright discovery. Verify both Ubuntu native commands. Before identity selection bind the release repository, tag, run, attempt and artifact suffix to the downloaded tarball digest. Accept only canonical package timeouts of 1 through 2147483647 milliseconds. | scripts/check-release-proofs repo-gates/internal-fuzz-proof repo-gates/internal-interop-cert-prep repo-gates/internal-lcov-merge repo-gates/internal-test-parallel repo-gates/internal-package-artifact repo-gates/internal-parity-evidence tools/fuzz/release-smoke |
| LEDGER | CI.md | Bind mandatory evidence to the exact candidate and verify fragment identity, integrity and lifecycle before recording acceptance. | repo-gates/internal-release-evidence-ci repo-gates/internal-release-evidence-fragments repo-gates/internal-release-evidence-iwa repo-gates/internal-release-evidence-lifecycle repo-gates/internal-release-evidence-proofs repo-gates/internal-release-evidence-upload repo-gates/internal-release-evidence-verify repo-gates/internal-release-evidence helpers/release-evidence-setup.ts |
| CODEQL | CI.md | Apply security thresholds to complete result sets and accept only matching unexpired dispositions. | scripts/check-codeql-results.test.py |
| REMAP | WASM_PROTOCOL_SCOPE.md | Map application codes 0 through 4294967295 monotonically to 0x52e4a40fa8db through 0x52e5ac983162. Skip every reserved value, starting at 0x52e4a40fa8f9, and invert every mapped value. | rs/wasm/wt_error |
| HASH | SPEC.md | SHA-256 pins require a 32-byte BufferSource. PEM bytes decode only the selected view and preserve line endings. | unit/contract-boundaries |
| DOM | SPEC.md | Use the strict browser error names in Mapping rules. Sink codes and the server closing reason have no browser name. | unit/contract-boundaries |
| TIMERS | ARCHITECTURE.md | Pre-aborted sleep schedules nothing. Deadline expiry preserves an explicit reason or reports E_BACKPRESSURE_TIMEOUT with the effective delay of at least one millisecond. | unit/runtime-portability |
| BATCH-ORDER | PARITY_MATRIX.md | A previous send batch must leave no extra drain that can start a low-priority job before a higher-priority job submitted before the next scheduled drain. | cross-engine/stream-open-options |
| FIXTURE-WASM | WASM_PROTOCOL_SCOPE.md | Require an established session and valid stream before driving the endpoint fixture. A failed setup must fail the test. | rs/wasm/endpoint_tests/helpers rs/wasm/endpoint_tests/session_lifecycle |
| FIXTURE-POISON | ARCHITECTURE.md | Verify the admission mutex is actually poisoned before testing recovery. | rs/core/client_stream/send_admission |
| DISCARD-WAKE | ARCHITECTURE.md | Direct discard contributes to cumulative completion without waking a wrapper waiter. Wrapper completion updates the count and wakes the waiter. | rs/core/session_registry/discard |
| DATAGRAM-RELEASE | ARCHITECTURE.md | Release queue reservations exactly once on take, drop or disconnect. Bound backing storage and keep wakeups scoped to the owning server. Timeout must not count as a drop. | rs/core/session_registry_tests |
| ABORT | ARCHITECTURE.md | A pending sleep rejects with the abort reason and cancels its timer. Runtime code must work without Bun.sleep. | unit/runtime-portability |
| SINK-RING | RFC_STREAM_SINK.md | In a 1024-byte data ring, allow 224-byte payloads, withhold 128 bytes and commit a single terminal. Preserve aligned padding and WRAP records. Count every drop and dropped byte. Report the first lost offset and count before resumed delivery and before the terminal when both records fit, including WRAP and padding. Preserve unread bytes and commit the terminal even when the gap cannot fit. | sink/ring-writer |
| BATCH-COUNTERS | OPERATIONS.md | Count delivered and abandoned datagrams separately. In batch mode divide materialized items by batch read attempts including EOF. Preserve legacy EOF and failure behavior with counters on or off. | unit/batch-diagnostics |
| STREAM-COUNTERS | OPERATIONS.md | Count data and terminal crossings separately. Divide bytes by data crossings alone. Include legacy fallback, count errors and EOF as terminal crossings and reset every counter between windows. | unit/batch-diagnostics |
| LIKE | SPEC.md | Forward stream creation, ordered datagrams and ready. Release incoming reader locks on return, EOF and error. Translate close info, keep failed ready distinct from fulfilled closed and expose numeric statistics. | unit/adapter-contracts |
| CUTTER | RFC_STREAM_SINK.md | Reassemble each frame including its header at every split. Respect both byte orders and length conventions. Reject out-of-range layouts and impossible frame lengths. | unit/frame-contracts |
| NATIVE-PATHS | SPEC.md | Preserve callback error precedence, report refused mirror positions, validate reflector ranges, distinguish unsupported operations from closure and map unexpected failures. | unit/native-paths |
| STRICT-ERROR | OPERATIONS.md | Rethrow an unhandled stream error asynchronously in strict mode. A listener takes responsibility when present. | unit/native-paths |
| HOST-PATHS | OPERATIONS.md | Keep read-group counters relative to the selected window, validate socket addresses and release locks even when cancellation fails. | unit/native-paths |
| RESOURCES | ARCHITECTURE.md | Keep the session live after a failed close request. Forward discard timeouts and release receive handles exactly once even when teardown throws. A failed delivery releases reservations for the undelivered suffix. | unit/resource-contracts |
| INTERNAL-BOUNDS | SPEC.md | Reject foreign server objects, malformed sink headers and invalid routing fields. Report per-target failures separately from admission. A new read group starts empty. | unit/resource-contracts |
| DRAIN-LIFETIME | ARCHITECTURE.md | Keep the newest pending read when earlier reads settle. Wait for both connection release and reader completion before disposal. Remove independently closed streams from tracking. | unit/end-state-contracts |
| SNAPSHOTS | SPEC.md | Preserve explicit errors, peer metadata and final endpoint totals. Clear live gauges at shutdown and prevent calls to freed endpoints. | unit/end-state-contracts |
| EVENT-WIRE | WASM_PROTOCOL_SCOPE.md | Encode v4 event tags, identifiers, lengths, direction, FIN, payload and reservation fields in order. Decode the same bytes and reject missing mandatory fields. | rs/wasm/event_tests unit/event-wire |
| HISTOGRAM | METRICS.md | Finite buckets include their upper bound. Observations above ten seconds still contribute to the total and sum. Concurrent updates must preserve coherent bucket, count and sum snapshots without blocking readers. | rs/core/metrics_tests rs/core/histogram |
| FALLBACK | SPEC.md | A fallback Node reader forwards bytes and delivers EOF or a mapped error. Cancellation signals the peer even for an invalid code. A destroyed writer reports its recorded cause or stream reset. | unit/bridge-contracts |
| UDP-HOST | WASM_PROTOCOL_SCOPE.md | Direct Sockets uses a fixed peer in connected mode and each packet's address in bound mode. Wait for writer capacity and release the reader on EOF or error. | unit/bridge-contracts |
| ENDPOINT-SETTINGS | SPEC.md | Preserve explicit endpoint settings including false and zero. Resolve native rate names to WASM fields. Explicit QPACK fields override preset defaults. | unit/endpoint-settings |
| HOST-SETTINGS | SPEC.md | Forward only supplied pacer fields to native. Treat absent tickets as misses, reject non-regular files and refuse POSIX symlinks without modifying their targets. | unit/host-settings |
| PACER-WORKER | TEST_CONTRACTS.md | Idle exit and guard drop must preserve a replacement worker. Interrupted sends release both charges, report only unfinished work to its owners, refuse admission during cleanup and allow full capacity on restart. Count lateness only beyond the departure slack. | rs/core/egress_pacer/worker_tests |
| PANIC-DETAIL | OPERATIONS.md | Contain synchronous and task panics. Include diagnostic detail only on opt-in. A report to a stderr the host has closed fails nothing. | rs/core/panic_guard rs/core/client/terminal_tests rs/core/client_stream/bridge_panic_tests rs/native/host_tests |
| ADDON-OPTIONS | SPEC.md | The addon refuses malformed options JSON, an out-of-range port and an option of the wrong type with E_INVALID_ARGUMENT, never reading them as omitted. | rs/native/options_json/server_tests rs/native/options_json/server_tls_tests rs/native/options_json/client_tests |
| STEERING-OPTIONS | OPERATIONS.md | Steering requires both port reuse and QUIC-LB configuration. | rs/native/options_json/server_tests rs/core/reuseport_steering/imp/tests |
| SINK-FRAME | RFC_STREAM_SINK.md | Enforce framing capacity, wire flags and a single record loan. Preserve the number of skipped records. | rs/core/stream_sink/options rs/core/stream_sink/reader sink/sink-reader-branches |
| HOST-DIAGNOSTICS | TEST_CONTRACTS.md | Preserve known platform details and error causes, bound loader diagnostics, isolate user logger failures and cancel settled deadlines. | native/internals/native-fallback-contracts unit/runtime-boundaries unit/runtime-failure-boundaries unit/user-log-failure rs/core/server_accept/handshake_tests |
| DIRECT-STREAM | SPEC.md | Keep direct reads active while waiting. A direct send failure must preserve receive delivery unless the session ends. | unit/bidi-send-failure unit/stream-activity-contract |
| DISPATCH | TEST_CONTRACTS.md | Wait for complete headers, isolate queue admission, preserve error codes, count terminal crossings and release operation deadlines on settlement. | unit/dispatch-contracts unit/transport-residual-paths unit/coverage-boundaries rs/core/client/datagram_line |
| WASM-FAILURES | SPEC.md | Distinguish peer close from local termination, preserve directional warnings and map sink failures. Validate trust and retain unwritten bytes across waits. | unit/wasm-session-close-log unit/wasm-sink-clock wasm/client/wasm-option-and-write-contracts |
| C-API | RFC_GENERIC_CORE.md | Each accepted operation of the C interface completes exactly once, also when it is cancelled or its queue, server or engine ends. A released or foreign handle is refused and never reaches another object. Every option of the package has a C counterpart or a stated reason. The committed header is the one the declarations make. | repo-gates/internal-c-abi repo-gates/internal-c-coverage rs/ffi/handles_tests rs/ffi/ring_tests rs/ffi/ring_model_tests crates/ffi/tests/header |
| BINDINGS | RFC_GENERIC_CORE.md | A cancelled wait ends its work and loses nothing: a result nobody took goes to the next operation of its kind. A result is taken once. | rs/uniffi/operation_tests |

See [runtime verification contracts](TEST_CONTRACTS_RUNTIME.md) and
[transport verification contracts](TEST_CONTRACTS_TRANSPORT.md) for
internal limits, message formats and observable failure behavior.

## Internal verification rules

These checks exercise implementation details outside the public API.

- The first reset code wins, including during queue closure. A lost finish
  acknowledgement must retain a recorded fault. Explicit replies take
  precedence over the shared fault slot.
- Native error normalization strips a leading N-API `GenericFailure, `
  status, avoids nested error codes and preserves already normalized text.
  Unrecognized uncoded diagnostics receive a single `E_INTERNAL: codeless:`
  prefix. An unsupported internal congestion setting begins with
  `E_INTERNAL: congestionControl`. Public option validation is separate.
- A receive forwarder that never signals exit must release shutdown after
  its one-second fallback wait and issue a diagnostic. In the normal case
  teardown proceeds as soon as the signal arrives.
- Pending operation diagnostics list nonzero categories as space-separated
  `name=count` entries in declaration order, or `none`. Preserve the shared
  orphan counter block across cleanup. Forget a private block only when idle.
- A queued payload conversion must reuse an owned vector or retain shared
  bytes without allocating a second payload. The isolated slice benchmark
  checks the primitive only. Datagram delivery diagnostics count terminal
  reads in call totals and in the mean's denominator, with no payload for EOF.
- WASM endpoint handles start at one and increase by one through the
  inclusive unsigned 32-bit maximum. Zero signals exhaustion. Once exhausted,
  all subsequent allocations fail rather than reusing a handle.
- For the retention workload, require at least 380 of 400 streams handled
  and at least 380 rejected closes. The minimum keeps the leaking rejection
  path dominant despite a small number of racing finishes. For the reset
  workload require at least 195 of 200 headers to reach acceptance. A reset
  can overtake a header, but every accepted stream must yield a terminal
  outcome. These are test workload floors, not network delivery guarantees.
- For `MMO_CLIENT_QOS`, trim surrounding whitespace. An absent or empty
  value makes no request. Accept exactly `user-interactive` and
  `user-initiated`, both lowercase, and reject other nonempty values.
- Worker environment cleanup closes untaken client handles normally with
  code zero and an empty reason. A handle transferred to the application
  is no longer an untaken handle.
- A blocked-writer fixture needs at least one writer. Setup failures must
  reach the caller unchanged before the fixture can claim backpressure.
- Read-group preparation requires positive credit and an unused key. Only
  one feeder can claim a key. Accepting an entry wakes a waiting consumer.
  A feeder consumes its positive credit, parks at zero, and wakes on a grant
  or cancellation. Cancellation retires the key without another read.
  The data and batch counters include successful
  reads of zero bytes and reads discarded after a cancellation race.
- Retry native server startup only for address-in-use errors while attempts
  remain, waiting 100 ms before the next attempt. An explicit host preserves
  the operating system's IPv6 default. With a requested UDP send-buffer size,
  require the effective size to reach the requested floor. Distinguish a
  startup timeout from a disconnected startup channel.
- Native datagram reservations measure payload bytes. Treat 1,500 bytes as
  the transport backing estimate. Copy payloads smaller than 750 bytes out
  of that backing. At or above 750, retaining it costs at most twice the
  payload under that estimate.
- The reference G6 server publishes a single newline-terminated JSON object
  by atomic rename, with schema `g6-rust-server-ready/1` and the bound port.
  Remove the marker at shutdown. Pass configured limits and rates through
  unchanged. The reference prefix burst governs admission tokens, distinct
  from the public server's concurrent session cap.
- The reference G6 server owns every per-connection task, and the two stream
  rejectors each one starts, in join sets held by the acceptor. Finished tasks
  are reaped as new ones are spawned. At shutdown it waits for the acceptor
  to stop, closes every connection, joins the tasks within the 100 ms close
  grace counted from that close and aborts any still running, then reports joined,
  panicked and aborted counts as `server.sessionTasks` in the summary. A
  rejector panic counts against its session. This revises only the
  instrument's shutdown, after the measured window; the summary keeps schema
  `g6-rust-server/1` with the added field.
- In the MMO reference client the first tick occurs after
  `(0.5 + clamp(phase, 0, 1)) × interval`. Lag is the positive part of actual
  minus scheduled time. Subtract lag from the actual nanosecond timestamp
  with saturation to recover intended time. Skip one tick per full interval
  of lag. Count a due slice only once, and sever only indices below the
  cohort cutoff.

### Reference workloads and Linux receiver diagnostics

- G6 supports 1–64 shards. Opening destination connection IDs are 8–20
  bytes and registered IDs are 20 bytes. Use the first draw that routes to
  the requested shard. Assign the cohort by global index modulo shard count.
- For MMO storm survivors, exclude severed sessions from loss and timing.
  Include drain samples only in the combined steady and drain interval.
  Derive RTT and hold time only from reflected acknowledgements. Cap wall
  clock ticks due at capacity. Unpresented ticks are the positive part of
  due minus processed. Reconciliation requires fired, skipped and
  unpresented ticks to sum to ticks due.
- G6RD1 uses a nonblocking, close-on-exec Unix datagram socket on Linux.
  Check the peer PID and UID. Disabled diagnostics perform no I/O. Use a
  64-character lowercase hexadecimal token and 1–128 distinct bound endpoints.
- Separate fields with tabs and terminate each line with LF. READY sends
  `G6RD1 READY token pid ns count` and one zero-based index and socket
  address per following line. Require positive PID and timestamp. Within
  two seconds the peer must return exactly `ARMED\n` followed by the
  original READY bytes. Limit the reply to 16,384 bytes and READY to 16,378.
- PHASE sends `G6RD1 PHASE token sequence name before after`. Start at
  sequence one. Emit connect, steady, drain, idle and stop in order.
  Storm runs insert storm and post-storm immediately after drain. Finish
  once with `G6RD1 END token sequence ns` at the next sequence. Timestamps
  must never decrease. Limit PHASE and END to 512 bytes each and total
  output to 10 frames and 32,768 bytes. A failed exchange ends the run.
- Enable diagnostics only with both the inherited descriptor (decimal,
  at least 3) and token supplied once each. Without them, call the
  application directly without phase checks or clock reads.

### Linux UDP batching

Preserve source address, ECN, GSO segment length and the final short
datagram. Submit each datagram once and in order. Back off at least 1 ms
after a false writable notification. The one-second shutdown watchdog in
the tests is a harness deadline.

### WASM packet ownership and limits

The in-memory relay snapshots packets before asynchronous delivery. Direct
Sockets snapshots outgoing packets before queueing, including while a writer
is blocked. Bun UDP transfers an owned snapshot to the receive callback.
In connected and bound modes copy only the supplied view, including when
the caller supplies a Buffer. Mutating either side must leave the other
unchanged. Retain the selected peer and release queued bytes on settlement.

The pending event queue allows 65,536 entries. Session and connection
closes are queued past it, so a full queue never loses a close; every
other event is refused at the cap. Charge an empty datagram
or empty non-FIN data event one byte and an empty FIN zero. Host token
exhaustion closes only the affected connection and preserves outstanding
tokens. The internal session limit clamps to 1–256.

### Stream and browser observations

The stream batching probe sends 512 KiB per direction in 1 KiB writes
with a 200 ms receiver pause. In this workload the default maximum chunk
is at most 4,096 bytes. With a 64 KiB budget expect a maximum above 4,096,
a larger echo maximum and fewer chunks with a higher mean in both
directions. These checks depend on backlog and do not guarantee application
chunk boundaries.

Compare browser echoes byte for byte through FIN, including a leading BOM.
The reset probe expects the sent stream error code in Chromium and Firefox.
WebKit 27.2 reports zero against both servers. Recheck that observation
when changing browser versions.

The release UDP impairment matrix fixes loss, duplication, reordering,
delay, jitter, burst loss and black-hole recovery to seeds `0x1a2b3c4d`,
`0x2a3b4c5d`, `0x3a4b5c6d`, `0x4a5b6c7d`, `0x5a6b7c8d`, `0x6a7b8c9d` and
`0x7a8b9cad` respectively. Compare each direction separately.

For WASM handshake admission, a /24 or /64 prefix multiplies both the
per-address burst and refill rate by eight. A burst of 24 distinct IPv4
addresses sharing one /24 at the same instant, with a one-token per-address
burst and one token per second, must establish eight sessions and reject
sixteen. At 125 ms the prefix can admit another address.

### Ticket and interop fixtures

Ticket stores snapshot the input view when `put` is invoked, including while
IndexedDB is still opening. Mutating a returned ticket cannot affect stored
bytes. One concurrent taker consumes a saved ticket and the others see null.

The interop certificate must have CN `localhost`, DNS SAN `localhost` and
IP SAN `127.0.0.1`. Compare complete fields. Check that the private key
matches and uses named curve P-256. Reject certificates that are not yet
valid or expire within one hour.

The game smoke test runs 20 players for 2,500 ms. Require acknowledgements
for at least 90% of actions and delivery of more than half the snapshots.

### Internal resource and protocol invariants

- Report outstanding native operations in lane order as space-separated
  `name=count` entries, omitting empty lanes. Use `none` for no pending
  work. Dropping a guard releases its count. Forgetting an idle owner
  removes its entry.
- Keep the first native stream abort code. Wake parked subscribers and
  replay the code to later subscribers. If completion and abort are both
  ready, abort wins. Coalesce concurrent receive-disposal watches and
  start none after closure. A byte target for batching whole chunks may
  be exceeded by the final chunk. It never relaxes the reservation limit.
- Strip a leading N-API `GenericFailure, ` status before mapping errors.
  Mapping an already classified message must preserve it byte for byte.
  An unknown upstream failure gets one `E_INTERNAL` classification with a
  single `codeless` marker.
- Allocate WASM endpoint handles consecutively from one through the
  maximum unsigned 32-bit value. Zero indicates permanent exhaustion.
  Subsequent allocations fail with `E_LIMIT_EXCEEDED` without reuse.
- Limit decoded HTTP/3 field sections to 64 KiB and 256 fields. Bound
  outstanding QPACK sections to 128. For ordinary peers ignore per-stream
  flow-control capsules. In negotiated multi-session mode such a capsule
  ends only the offending session and identifies the per-stream violation.
- For the reference MMO client, trim `MMO_CLIENT_QOS` and treat unset or
  empty values as opt-out. Accept only the case-sensitive class names
  `user-interactive` and `user-initiated`.

### Native shutdown and internal probes

Join the panic watcher before testing its effects. A session panic must
abort just that session. A server panic must reap all live sessions of
that owner. Both use application code zero and reason `panic teardown`.
A log-only panic must leave live sessions intact. Removing a task from
the abort map alone establishes none of these effects.

Allow five seconds for graceful drain, then five seconds for abort. Poll
every 50 ms. On exhaustion report `E_BACKPRESSURE_TIMEOUT` with
`sessionsActive`, `sessionTasksActive`, `streamTasksActive`,
`acceptTasksActive`, `trackedTasksActive`, `abortedTasks`,
`asyncOpsPending` and the pending lane breakdown.

A single datagram discard returns true on consumption, false on bounded
timeout and null at EOF. Bulk discard counts consumed datagrams and returns
null at EOF without data. Distinguish a terminal session close from a
recoverable stream reset. The uni probe returns zero for no stream, one
for a plain or empty stream and two for an echoed stream. The bidi probe
reports whether it handled a stream. Unknown connections have null stats.

### WASM cumulative grants

Grant when twice the remaining credit is at most the window. For stream
counts take the smaller of 2⁶⁰ and released plus window, and send only
an increase. A zero window never grants credit. Counters saturate. Late
initial limits fill only previously unspecified dimensions.

### Native delivery and discard controls

- A datagram discard timeout covers acquiring the receive queue and
  waiting for input under one deadline, including when a parked reader
  owns the queue. Single discard reports false and bulk discard reports
  zero on lock expiry. A positive deadline excludes input at or after
  expiry. A zero timeout polls without waiting. Bulk work is bounded by
  the initial queue occupancy. Each consumed slot releases both byte charges.
- Stream discard drains queued handles until 100 ms of inactivity or the
  caller's deadline, whichever comes first. A queued stream already being
  drained shares the same absolute deadline. Expiry wins a tie with EOF,
  drops the unfinished handle and records neither completion nor a new
  stream error. Without a deadline the drain can wait for EOF.
  The subsequent wait checks for
  closure before expiry and polls at intervals of at most 50 ms, shortened
  to the remaining deadline. Queue acquisition shares this deadline. Keep
  completed handles in the count through errors and timeouts. Report null
  when there is no session or the drain recorded nothing.
- Count failed direct and queued discards cumulatively per session and
  direction. Preserve the first diagnostic across both paths. Session closure
  ends the drain. A stream reset permits further draining. Both are expected
  and silent. For another first error, write the stream kind, completion and
  error counts and first diagnostic to stderr.
- When the requester drops the reply channel for a native stream creation,
  report one delivery failure for that stream kind whether admission succeeded
  or failed. Repeated disposal and finalization of one uni send handle subtract
  exactly one live handle in total.
- A bidi or uni echo probe that reports a reply must deliver the original
  bytes to its peer. For outgoing mirror failures, preserve the original
  target index and return the closure code for a missing session.
- The live datagram batching fixture sends 40 distinct payloads and requires
  more than half back in order without duplication. This loopback test needs
  enough observations to compare ordering. UDP has no delivery guarantee.

### Soak evidence verification

- Each segment declares each required operation exactly once in any order.
  Require a positive safe integer count for datagram echo, uni echo, bidi
  echo, stream reset, stop sending, idle peers, overload, reconnect churn and
  certificate rotation. Unknown or repeated classes invalidate the segment.
- Baseline, samples and final metrics must include nonnegative safe integer
  counts for file descriptors, sockets, sessions, streams, session tasks,
  stream tasks and queued bytes. Require finite nonnegative RSS and heap
  measurements. Additional sample memory fields follow the same numeric rule
  when present. Optional object counts must be nonnegative safe integers.
- A procfs scan may skip a descriptor that disappeared after enumeration
  (`ENOENT` on that link). Directory errors and other read errors fail the
  measurement. When using `lsof`, bound both output collection and exit.
  Reject stderr, partial output, malformed reports and unsuccessful exits.
  Only the socket filter may treat exit 1 with both pipes empty as zero
  matches. Terminate timed-out probes even if their pipes already closed.
- During each phase's recovery, compare medians with steady state. Allow the
  larger of 4 descriptors or 15% above baseline, 2 sessions or 25%, and
  1 socket or 100%. Check each independently. Active streams fluctuate during
  ongoing traffic, so apply their count limit at final drain. Evaluate memory
  drift over the whole run against the warm middle third. Default thresholds
  require growth above both 30% and 32 MB for charged memory or both 30%
  and 64 MB for heap.
- At final drain, allow at most 4 additional descriptors, 1 socket, 1 task
  of each kind and 65,536 queued bytes over the respective baselines.
  Sessions and streams must each return to baseline or lower.
- H7's declared 7,200 seconds require 7,200–7,500 seconds of elapsed wall
  time, inclusive. Sample timestamps must be finite, strictly increasing
  and inside the run. At the 30-second target interval, require at least
  192 samples covering at least 80% of the actual wall interval. Require
  at least 500,000 datagrams sent per declared hour (one million for H7)
  and received divided by sent of at least 0.95 in both evidence records.
  See [the hosted test plan](TESTPLAN.md#hosted-2-hour-soak-closure) for
  candidate, runner, memory and delivery settings.

### Internal scheduling, limits and diagnostics

- G6 placement uses 32-bit FNV-1a on the first eight destination connection
  ID bytes, modulo the shard count. Source comparison supplements reference
  vectors. It cannot establish that the deployed steering program works.
- The raw WASM governor accepts zero byte budgets and millisecond deadlines
  below the public option floors. Charge at least one logical byte for an
  empty datagram or nonterminal event. A standalone stream FIN costs zero.
  The global capacity queue holds each connection ID once in FIFO order.
  Requeue a serviced ID at the tail. The pinned IP table holds twice the
  default session limit, currently 4,000 entries.
- When both WebTransport maximum-session settings are present, select the
  greater draft-07 or draft-13 value. A write to an unknown raw WASM stream
  reports `E_STREAM_RESET: unknown stream`. A known stream missing a send
  half is a separate condition.
- Relay delivery copies the submitted bytes and schedules a macrotask.
  Use a zero-delay timer when `setImmediate` is unavailable. Successful
  accept delivery must never emit a dropped-accept diagnostic.
- Native owner diagnostics list nonzero lanes in declaration order as
  space-separated `kind=count` pairs. Return `none` for no pending work.
  Allocator relief reports the action taken without claiming a measured
  number of released bytes.
- Native send diagnostics register up to 64 components. Advance from
  unarmed through connect, steady, drain and idle in order. Repeating the
  active phase is idempotent. Close only from idle after quiescence. Each
  phase records separate gauges and histograms. Bucket indices 0 through
  30 have inclusive upper bounds of 1,000 × 2ⁱ nanoseconds. Larger values
  go to overflow.

- A successful Linux priority query records the actual real-time priority.
  On query failure report zero and ignore any stale output.
- Normal client handle insertion and removal are silent. Recovery from a
  poisoned registry lock reports the operation and handle identity.
- Public options reject null QPACK table capacity. Internal Rust JSON
  decoding treats null like an absent field. Explicit zero disables the
  dynamic table even when the preset is enabled.

### Native stream ownership and transport bounds

- Releasing stream send bytes decrements the stream, session and global
  counters before waking the session admission line and then the server
  line. It does not notify the stream's receive-capacity waiter.
- Ending the server session defers disposal of orphaned server-opened
  stream handles until the session's wire-close promise settles. This
  includes a collected stream pair whose read sink is still retained.
- Read-group crossings preserve FIFO order and count every entry toward
  the entry limit. To guarantee progress, take the first entry even if
  its payload exceeds the internal byte limit. Thereafter a nonempty
  payload must fit in the remaining bytes. A terminal costs zero bytes and
  may still cross if there is an entry slot. Six distinct 1,000-byte entries already queued before JS resumes fit in one default crossing. Verify each payload against the same reader’s identity, independent of the order protocol upgrades complete.
- Native transport policy clamps QUIC windows to 1 through 2⁶² − 1 bytes.
  The stream receive window uses its explicit value or the stream budget,
  raised to at least one maximum datagram. Each unspecified connection
  window uses the larger of that stream window and the session budget.
  Explicit connection windows override this derivation independently.
  These calculations leave application byte budgets unchanged.
- For raw internal inputs, use at least one byte as the maximum datagram
  size. Round the session budget divided by that size up to a whole number
  of channel slots and clamp to 1–2,048. The initial policy leaves both
  datagram buffers unset. Native endpoints then request 256 KiB for
  receive and 64 KiB for send. Raise each requested buffer independently
  to hold at least one maximum datagram.

### Egress pacer internals

- Trim whitespace around numeric rate, clump and queue environment values.
  Empty values count as unset. The scheduler accepts the `rr:` prefix
  without regard to ASCII case.
- Public options must pass range validation before construction. The
  internal constructor also clamps clump size to 1–64 and enforces a
  minimum queue window of one millisecond. Each departure interval is at
  least one nanosecond. The pending target limit is at least one clump.
- Charge the shared payload once, plus each target identifier's byte
  length and 24 bytes of metadata per target. When a later relaxed counter
  sample reads below an earlier one, report a zero delta for that counter.

- A native client send may resolve before the native worker reaches QUIC.
  On a live connection after both queues drain, accepted sends equal transmitted DATAGRAM frames
  plus outgoing evictions. Shutdown can discard queued sends. UDP can lose transmitted frames before receipt.
  Server delivery and server drops together cannot exceed transmitted frames.
- Native datagram waiters must recheck their FIFO position after a wake.
  A stale notification alone never grants admission. On Linux, poll after
  EAGAIN and retry an interrupted poll within the same congestion interval.
- Sink readers park on the tail at byte offset 64 (32-bit word 16). With producer notification
  (flag 8) cap waits at 1,000 ms. Otherwise poll at 0.5 ms. An exhausted
  deadline never parks.
- A WASM handshake has a host fallback at the configured timeout plus 500 ms.
  Force-close only if readiness is still pending. Missing native maximum
  datagram size maps to null.
- The process-local WASM client vault holds 64 exported tokens. Restoring
  an existing token keeps one position. Restoring a taken token to a full
  vault evicts the oldest live entry.

### Protocol limits and native client defaults

- One WASM capsule assembler push accepts up to 1,024 complete capsules,
  including skipped unknown types. The next complete capsule in that push
  produces `TooMany`. A new push starts a fresh count. A close capsule
  carries a four-byte code and at most 1,024 bytes of UTF-8 reason. HTTP/3
  DATA uses frame type zero. When compacting a partially consumed buffer,
  move only the unconsumed suffix once per feed.
- Each native QUIC stream direction receives its configured session cap,
  clamped to 65,536, plus 16 slots of HTTP/3 and QPACK headroom. The
  application admission limits stay unchanged. With no known destination IP
  or with IPv6, the client uses a dual-stack bind. An IPv4 literal uses IPv4.
  The datagram size helper takes the smaller of the application and available
  negotiated limits and saturates its result at the unsigned 32-bit maximum.
- With a positive idle timeout the native client clamps its keep-alive
  interval to half the idle timeout, rounded down in milliseconds. Zero
  disables pings. The following raw builder cases are outside the public
  range. Zero idle leaves the transport default of 30 seconds in place and
  disables pings. An idle value outside the QUIC integer range disables
  the transport idle timeout.
- Cache the native platform certificate list once per process. Import the
  roots accepted by rustls, skipping unusable entries. A valid custom CA
  adds to those roots. An empty internal vault hostname filter means no
  filter. Native vault tokens are opaque to callers. The internal format
  is `wt0rtt-vault-` followed by 16 lowercase hexadecimal digits.
- The server worker override accepts only ASCII decimal digits with a
  value from one through 1024. Reject signs, surrounding whitespace and
  empty text. An unset override gives two workers. For the native UDP
  send buffer, empty text and `0` both mean unset. The native stderr warning
  switch accepts `1` after trimming whitespace.
- On a dedicated, lossless in-memory WASM client with a 64 KiB session
  budget, account for all 100 one-thousand-byte datagrams before reading.
  Expect 65 admitted, 35 dropped and 65,000 retained bytes. Verify all 65
  distinct payloads, then zero retained bytes. Reading while packets are
  still arriving measures cumulative delivery instead of queue capacity.

### Stream and endpoint boundary checks

- A pending native sink exit returns false at its deadline. A previously
  signalled exit returns true even with zero time left. On receive EOF for a
  lazy bidirectional stream, start one send-side idle watch, including for
  batch reads. A closing event batcher never emits an empty batch.
- Native clients share one process exit hook across sessions. A failed
  steering pin lookup names both the pin role and the configured path.
- At the raw WASM certificate bridge, require finite integral Unix seconds
  in signed 64-bit range. Report `E_INTERNAL` for invalid `notBeforeUnix`,
  distinguishing nonfinite input from invalid integer conversion.
- Reject truncated or unknown WASM events as null. Dispatching null does
  nothing. Return an unhandled datagram's host token exactly once.
  Memoize a successful web module load until the test reset replaces the
  loader. The first subsequent call initializes it again.
- For a WASM datagram send without error detail, report `E_QUEUE_FULL` only
  if that connection and session pair is live. Otherwise report
  `E_SESSION_CLOSED`. Only limit and rate refusals trigger throttling logs.
  Emit one log naming the failed operation and carrying its original detail.
  On concurrent ticket and owned transport failures, report both to the
  callback and reject close with the transport error.
- A secondary CONNECT that ends before a response closes without establishment
  and reports `E_SESSION_CLOSED: CONNECT ended before a response`. A 200 and
  FIN in one read establish then close that session with empty detail in
  the same pump. Stop reading on FIN. Release rejected blocked requests
  along with their QPACK slots.
- Interop setup and startup use the current Bun executable when running
  under Bun, including Windows `bun.exe`. Quote the executable for the host
  shell in both commands. The H7 browser test navigates to the health page
  before running its burst and checks the result unconditionally.

### Internal error and ownership probes

- Native diagnostics can contain stable error codes as whole tokens within
  untyped text. Keep a leading non-wrapper code. Otherwise prefer the last
  non-wrapper code. Without a recognized token use `E_INTERNAL`.
- On the first batched receive, a missing native batch method reports
  `E_INTERNAL`, identifies a native addon/JavaScript version mismatch and
  recommends rebuilding the matching prebuild. Do not retry a legacy read.
- A parked native receiver may transfer to the sink if neither a bridge nor
  an active direct read owns it. This internal transition does not reopen
  public sink eligibility after the first pull. Closing an idle sink while
  the peer remains open produces an in-band `E_SINK_CLOSED` error and
  leaves the handle closed. Repeating close is harmless.
- Worker teardown also closes a live client session held by that worker
  with code zero and an empty reason. Teardown emits no further diagnostics.
- The raw WASM server constructor rejects nonfinite `notBeforeUnix` with
  `E_INTERNAL`. The JSON options constructor requires a finite integer.
  Empty, malformed or wrong-length raw certificate pins fail with `E_TLS`.
  Rejected constructors consume no endpoint handle. Successful server and
  client constructors share the same sequence.
- After manager shutdown, the WASM peer fallback is IP `0.0.0.0` and port
  zero. In the engine's wire tests, `WT_FLOW_CONTROL_ERROR` is
  `0x045d4487`. Refusal at the connection's session cap reports one server
  close event with code 3992 identifying `E_LIMIT_EXCEEDED` and `maxSessions`.
  Refusing a bidirectional stream at its cap sends both STOP_SENDING and
  RESET_STREAM with application zero mapped to QUIC value `0x52e4a40fa8db`.

### Reference latency measurements and soak tools

- Mixed unpadded uniform sends without stamps must progress while stream
  acknowledgement stalls at 1, 5, 10 and 15 Hz. Below 200 Hz preserve
  readiness and phase, skip stale slots and account once for the cutoff.
- The direct uniform clock assigns exactly rate × duration opportunities
  per session for integer seconds. A truncated nanosecond period cannot add
  a final slot. Missed opportunities remain visible in skipped work.

- Measure elapsed time with a monotonic clock in nanoseconds. The five
  millisecond sleep fixture allows one millisecond of tolerance on the low
  side. Only compare readings from compatible clock domains.
- Rust and TypeScript share one little-endian latency stamp. Start with
  bytes `54 4c` (hex) and a 16-bit version. Version one requires 28 bytes.
  Unsigned 64-bit intended time, actual send time and sequence begin at
  offsets 4, 12 and 20. Version two requires 36 bytes and adds an unsigned
  64-bit echo time at 28. Version three requires 48 bytes and adds a 64-bit
  hold duration at 36, a class byte at 44 and three zero padding bytes.
  Reject wrong magic, unknown versions and truncated stamps. Extra payload
  is permitted. Omitted times and initial echo and hold values are zero.
  Move is class 0, including legacy traffic. Action is 1 and acknowledgement
  is 2. A reflected action records server dwell and changes class to 2.
- Histogram format 2 uses 8 subdivision bits. Map 0 through 255 ns to
  their exact indices. For each octave from 8 through 45, split the range
  from 2ⁿ inclusive to 2ⁿ⁺¹ exclusive into 256 equal bins. Index bins in
  increasing order, saturating at slot 9,983. In range, logarithmic bin
  width divided by the reading is at most 1/256, below 0.4%.
- Emit only nonempty histogram bins, in ascending index order, as pairs
  of index and multiplicity. Set `count` to the sum of those multiplicities.
  `recordedTotal` is sampled separately and can lead a concurrent snapshot.
  Count negative readings in `negative` only.
- Accept exactly one predecessor segment with the recorded index, duration
  and count. Recompute the segment digest and both state hashes before
  handing the final hash to the next job and during aggregation. The first
  segment has no predecessor. Later segments carry a lowercase SHA-256
  digest matching the preceding final state.
- The long soak workflow must set Rust 1.100.1, Node 22.23.1 and Bun 1.5.0
  on the respective setup actions. Use one pinned setup action per tool.
  Keep these versions in sync with the release toolchain inventory.
- For predecessor and aggregate downloads, select the newest nonexpired
  artifact with the exact candidate, duration, segment index and segment count
  name across all API pages. Fail if no matching artifact exists or the
  archive does not contain exactly one segment JSON. Validate its identity and
  hash before exporting the predecessor hash. Linux workflow probes execute
  the shell steps with real jq and sha256sum and controlled GitHub responses.

### Stream lifecycle probes

- The native direct batch reader requires exclusive access. A competing
  read returns no batch and leaves the active owner in place. A successful
  nonterminal read restores the deferred reader. An already stopped reader
  reports `E_STREAM_RESET` and becomes consumed.
- Native panic containment emits one diagnostic per failure. Prefix synchronous
  reports with `webtransport-native: panic contained` and task reports with
  `webtransport-native: QUIC task panicked (contained)`. Return `E_INTERNAL`
  for caught synchronous panics, using `panic (redacted)` without opt-in.
- Explicit WASM sink close ends an active sink with `E_SINK_CLOSED` at its
  current byte offset and stops the input once. Late data returns its
  reservation without changing counters. Failed release terminates the
  sink with `E_INTERNAL` and stops the source.

### WASM endpoint and facade control cases

- The engine opens the HTTP/3 control stream first, then the QPACK encoder
  stream and then the QPACK decoder stream on each side. This order is a
  local regression check. HTTP/3 peers may choose another order.
- Flush earlier protocol bytes before later writes and send FIN last. A
  per-stream protocol backlog above 65,536 bytes closes the connection
  locally with `E_LIMIT_EXCEEDED: protocol write backlog`. A peer must
  receive an ordered close capsule even across separate queued writes.
- On each capacity change, consider only connections queued at entry,
  subject to the wake limit. A connection that parks again cannot consume
  a second turn in that pass. Remove outstanding ticket flush work when
  its connection is gone. Without pending deadlines the timeout query
  returns −1, with an expired deadline it returns zero.
- Saturate raw unsigned varint conversions to 32 bits at 4,294,967,295.
  A raw server endpoint has no client TLS configuration. Dialing from it
  returns −1 with `E_INTERNAL: client config unavailable`. When choosing
  the raw client's trust mode, treat a whitespace-only CA value as absent.
  Preserve the verifier's display text before mapping the outer error.
- A closed endpoint without a saved TLS snapshot reports no default certificate.
  On a live endpoint without snapshot support, the legacy fallback assumes
  the default is present. Both report no SNI names and reject unknown SNI.
  Updating a closed endpoint reports `E_SESSION_CLOSED`. Updating without
  the required export reports `E_UNSUPPORTED_ARGUMENT`.
- On a received unidirectional WASM stream, `finish()` and `writeAll()`
  reject with `E_STREAM_RESET` when no send half exists. Reject non-BufferSource
  stream and datagram writes with `TypeError`, including server datagram
  sends. Reject a BYOB datagram read into an undersized view with `RangeError`.
- A WASM sink processing fault without a stable code produces one
  `E_SINK_INTERNAL` terminal and attempts STOP_SENDING with code zero.
  Preserve an existing stable fault code.

### Raw stream and callback probes

- Opening an admitted WASM stream yields a positive handle. With available
  credit a short write returns the accepted byte count, including on the
  reverse side of a bidirectional stream. A terminal write returns -1.
  A reset and end replay once to a late subscriber. The first peer stop
  code remains available to each later observer.
- A native callback delivery failure increments the failure tally once,
  including when the environment closes. Expected closing is silent unless
  opted in. Other failures identify the callback and status. Successful
  delivery emits no warning. Consume a startup sender even on failure.
- Native discard drains count completed operations separately from failures.
  A timeout releases its permit without synthesizing a reset or counting a
  completion. A failed drain preserves the original reset. A waiting task
  must hold its permit before testing progress of independent drains.
- A legacy native handle without one or both pacer diagnostic exports must
  omit precisely those keys. Snapshot and JSON availability are independent.
- Server close waits for admitted callbacks up to the configured callback
  deadline. Concurrent calls share the in-flight promise. On native failure,
  notify owned sessions of shutdown and reject the attempt. Permit a retry
  with the same shutdown details. Memoize successful completion.
- Native worker overrides outside the accepted range or grammar warn once,
  naming the offending setting, supplied value and default of two.

### Native phase accounting

- The cut gate is exclusive against mutation. Outstanding intervals and
  reservations prevent a final cut. A failed cut leaves the registry open.
  A successful cut seals all components together. Later admissions fail,
  increment the diagnostic error count and do not acquire resources.
  Repeated finalization returns the same snapshot.
- Components begin at the current phase without invented earlier history.
  Track four gauges, each unsigned 30-bit, and the maximum in each phase.
  Carry the current value across a cut as the initial maximum. Invalid
  changes leave the entire gauge intact. A disabled collector remains
  unarmed but still checks phase names. A finalized collector cannot reopen.
- Attribute each completed interval to its starting phase. Count crossings
  separately. Cancellation and rejection release ownership and have separate
  counts, with no latency observation. Include each completion in exactly one
  histogram bucket. Report outstanding operations separately from completions.

### Fault proxy reproducibility

- Preserve the ordered release profiles and their hexadecimal seeds.
  Seeded loss uses 1a2b3c4d, duplication 2a3b4c5d, reordering 3a4b5c6d,
  fixed delay 4a5b6c7d, jitter 5a6b7c8d, burst loss 6a7b8c9d and recovery
  7a8b9cad. Identical seeds, directions and arrival times must reproduce
  both delivery schedules and per-cause totals, counting every copy.
- Count burst packet positions from one independently per direction. A
  black hole includes its start and excludes its end relative to the proxy
  epoch. Both kinds of drop schedule no deliveries. Validate probabilities
  within zero through one, nonnegative jitter and positive outage duration.
- An empty or short-header packet cannot claim the initial client binding.
  Once established, ignore unrelated peers before counting impairments.
  Reply to the original client with the upstream bytes intact.

### Native batch, loader and lifetime checks

- Preserve FIFO order across event batches. Use the configured channel
  capacity and distinguish a full queue from a disconnected one. Flush on
  reaching the batch cap, the interval from the first dequeued event or
  sender closure, whichever comes first.
- The allocation probe allows one allocation for the initial promotion of
  a vector-backed shared slice. Later slices and both owned and pre-shared
  payload conversions must allocate nothing.
- Example stream collection defaults to 256 KiB cumulatively and accepts
  an explicit lower bound. Keep chunks in order at equality. Above the
  bound, return the iterator and reject with a `RangeError` naming the byte limit.
- Remember the canonical path only after successful native addon loading.
  Allow the same file through aliases. Before loading any other copy, reject
  it with a diagnostic identifying both paths and the duplicate addon.
- Shared bind validation must work without Node builtins. Strip IPv6
  brackets and refuse zone identifiers with the original input in the error.
  Keep each successfully started native server alive independently of
  JavaScript references until close. Failed starts retain no extra handle.
- Clamp native stream batch targets to at least one byte and at most
  1 MiB or the smaller receive window. A probe of a pending reader returns
  immediately without an item. Pending and EOF both end the current batch.
- The WASM loopback handshake probe returns an `OK` prefix only after both
  peers report successful connection.

### Transport fixture identities and diagnostics

- A QUIC-LB generator accepts IDs with its configured length, rotation and
  server identifier, including those from another generator using the same
  configuration. Reject foreign routing fields. No time-based CID expiry is
  configured. Pure decoders return null for missing header or insufficient
  bytes and return an independent copy of the requested server identifier.
- The WASM log callback identifies established sessions by connection number
  and decimal session identifier. Preserve close codes on each side. Attribute
  a rejected outgoing datagram to sendDatagram. A successful TLS update
  reports the active certificate digest. Strip certificate and private key
  PEM outside debug mode. In debug mode retain supplied diagnostic fields.
  A resolver without a default serializes false presence and a null hash.
  Repeated removal of the same SNI key reports absence.
- The WASM browser harness must serve a successful execution identity
  identifying WASM under Bun. Reconnect waits for each close before opening
  again. The credit probe completes 450 uni writes, allowing retries only
  for Firefox's known pending-open timeout.
- Only native test internals expose reflector control. A matching action
  yields a 48-byte acknowledgement retaining sequence, echoing original
  actual time, recording monotonic server time and clearing intended time.
  Unmatched and disabled traffic reaches the application unchanged. A
  rejected rule update must leave the previous rule active.
- The WASM engine admits two sessions per connection by default. Count
  pending bidirectional HEADERS independently of unidirectional control
  streams. Raw server admission refuses a third at that default cap.
- Legacy stream handles without a unidirectional callback fall back to
  polling. Missing internal queue, batch and data-entry telemetry is zero.
  Missing connection statistics are null and absent optional diagnostics
  read as undefined. Send-group configuration remains immutable.
- The internal send scheduler rotates active groups round-robin, skipping
  exhausted groups after failure. Early facade closure rejects both ready
  and closed with one shared session error. Closed TLS mutation fails with
  E_SESSION_CLOSED.
- The 400-round native retention probe requires at least 380 accepts and
  380 rejected closes to exercise the leak path. Excluding one retained
  control, fewer than 50 writable streams and controllers may remain.
  The ten-stream probe requires fewer than ten live handles after collection.

### Repository diagnostic fixtures

- The channel CLI requires a full git object ID before shortening, reads
  HEAD without modifying the package in version mode, and emits usage on
  stderr with exit status two for an unsupported channel.
- Hygiene failures name the tracked or staged path. A clean documentation
  check emits a success marker. Diagnostics identify the offending document
  and policy. Do not claim zero known priority defects without review
  evidence. Mark obsolete native-only guidance historical and distinguish
  configured targets from verified support. The repository README follows
  release-status.json, including pending status. Keep transient channel
  wording out of the published package README.

### Parity and process fixture controls

- Each generated case for datagram delivery or stream settlement at session
  end must supply its own expected outcome. Both engines must match it.
  The silent-peer handshake control uses a four-second deadline with 50 ms
  of early tolerance. Prompt peer refusal is a different outcome.
- A server send-buffer request of zero starts without a knob warning.
  A valid nonzero request either succeeds without a knob warning or produces
  an ordinary startup failure. In the Bun subprocess this uncaught error
  exits with status one and identifies both the requested size and the
  smaller effective size. An abnormal process exit is not evidence of an
  operating-system cap.
- For the two-worker teardown fixture, allow certificate-generation output
  before the first TLS warning. Each worker uses insecure verification
  with warnings enabled. Require only those two warnings from that point.
- The soak process probe requires child exit within one second after a
  bounded read times out. The charged-memory ceiling in MB is the larger
  of 1,024 and 3.5 times the session count. A caller may reduce that ceiling.
  Record delivery settings as requested and as resolved by the library,
  including clamped batch size, payload mode and diagnostics state.

### Transport regression probes

- Native client datagram retention also requires depth below 64 and
  WEBTRANSPORT_CLIENT_DATAGRAM_RETAIN different from 0. Either path
  returns identical bytes. On native read-owner release expose a callable
  error accessor, returning undefined for clean release.
- QUIC-LB nonces must vary. The eight-octet fixture draws 1,000 values and
  treats a collision as a regression signal. A failed steering setup
  preserves the OS error and identifies the failing program path.
- A native identity with no tickets exports no vault token. A refused
  over-budget WASM datagram reports E_QUEUE_FULL. A blocked write on a
  failed connection reports a nonempty error without a session-gone marker.
- Reject pooling with explicit certificate hashes as NotSupportedError
  with E_UNSUPPORTED_ARGUMENT. Byte, packet and pool eviction totals are
  nonnegative safe integers. Do not send invalid mirror payloads to native.
- Verify that a burst triggers rate refusal before measuring concurrent
  progress, then require an exact three-byte echo from the compliant peer.
- WASM wire constants are 0x170d7b68 for WT_SESSION_GONE and 0x3994bd84
  for WT_BUFFERED_STREAM_REJECTED. The internal encoder precomputes the
  exact event size to reserve sufficient room for a single-pass encode.

### Worker and reference timing

- Lazily install a single native receive bridge on first demand. Repeated
  requests must preserve the same receiver and pending data.
- The egress worker exits after five seconds with no queued work. Clear
  its running flag on exit or failure. A clean guard must leave a successor
  running. Count every clump, marking one late only beyond 150 µs slack.
- A Direct Sockets drain may notify once per settled write plus one final
  notification. A rejected write leaves pending totals unchanged and
  increments the drop count once.
- For reference client load, select tick arrivals with `tick`, otherwise
  use uniform arrivals. Select reconnect mode with `reconnect`, defaulting
  to load for unknown modes. Missing or invalid integer arguments retain
  their supplied defaults.
- Schedule the first unshifted event one period after the grid origin.
  For staggered timers, include the shifted phase itself if it still lies
  ahead at readiness. Direct clocks keep the one-period lead. Advance both the
  monotonic deadline and intended nanoseconds by one period per index.
  Catch-up skips missed deadlines through the current instant once. Finish
  any outstanding datagram due at or before the duration boundary, even if
  a simultaneous stream tick runs first.
- Report maximum and mean drive windows in seconds and the number of
  contributing sessions, all zero when idle. Report successful reconnects
  as observed reconnects. A post-accept refusal moves one session from
  successful to failed.

### UDP output probes

- A full socket ring parks each poller with its latest waker. Recheck
  capacity after registration. On drain, wake outside the lock and report
  successful readiness unless refilled or terminal. A stale full observation
  cannot block a newer drain. Peer-specific hints cannot override a full ring.
- Count and byte credits cover both queued and in-flight output. Check
  capacity before accepting ownership. Return all credits on completion or
  terminal failure. Recovery from a poisoned lock preserves existing usage.
- Preserve the first terminal error for sends, writable polls, receives and
  output waits. Wake pending readers and writers. Shutdown signals
  `ConnectionAborted` and must not join the flusher from itself. Never
  dequeue new output after failure. A connected partial batch waits for
  its configured interval unless it fills first.
- Resume a partial send at its unsent suffix. In wait mode retry interrupted
  sends directly and wait for writable capacity on each would-block. A
  failed wait preserves its error. Zero progress or a short direct datagram
  is `WriteZero`. The legacy drop helper counts only the unsent suffix and
  never waits. Startup forbids that mode when batching is enabled.
- Preserve destination, source and ECN when splitting GSO into separate
  datagrams without segmentation flags. Stop at the first hard error.
  Priority attempts bypass the ring on complete success or hard error.
  Segmented output and would-block use ring admission instead.
- Output completion is per socket and requires zero pending credits plus
  a successful terminal check. Kernel delivery alone is insufficient.
  A deadline with outstanding work returns `TimedOut`. Queue residence
  counts retained entries and bytes independently from socket wait time.

See [test harness and fixture contracts](TEST_CONTRACTS_HARNESS.md) for the wait scanner, structure checks, platform probes, reference placement and workload measurement rules.

- Prefilled UDP output must consume full groups in FIFO order and then
  the remaining partial group. A live producer may deliver just one item
  before the flush deadline. In isolated loopback, account for each full
  ring retry and every accepted datagram through Linux batch or portable
  fallback counters. Reject any transmit larger than ten times 65,535 bytes
  with `InvalidInput` before taking ownership.

### Repository evidence checks

- Keep all 13 shipped alert identities aligned with the operations table.
  Each must link directly to the single matching incident procedure in
  `ops/README.md`. Both handshake alerts share the handshake-health procedure.
  An unrelated existing anchor or an extra URL fragment fails this check.

- Check repository-relative Markdown links in `AGENTS.md` and docs. Ignore
  external URLs, page anchors and code blocks. Exit one on missing targets
  or root escapes and name the source and broken reference. Limit
  `AGENTS.md` to 100 lines and identify that maximum on overflow.
- Validate a supplied IWA candidate against the current full commit before
  checkout. Accept an omitted candidate, reject branch names and mismatches.
- Parity discovery requires at least nine `parity-*.test.ts` suites under
  `packages/webtransport/test/parity`. Invalid CLI arguments print usage
  and exit two. Every requested backend must supply a successful process,
  at least one reported case, a pass in every listed suite and no failures.
  Name the offending suite or failed prerequisite.
- Reject unbalanced JUnit. Preserve each file, nested suite names, decoded
  case name, line and status. Distinguish todo from ordinary skipped cases,
  counting both as skipped in totals. Sum case seconds in milliseconds per
  suite and use elapsed wall time for the backend. Publish JUnit format,
  UTF-8 byte length and SHA-256 digest of the original report without its
  host metadata. Keep the output valid against the parity evidence schema.
- Interop detection looks for a configuration object. Schema validation
  checks the web server environment. Separately scan the whole document for
  private paths and secrets. Functional readiness need not be an interop
  report. Browser datagram statistics require a non-array dictionary and
  permit omitted counters.
- Validate faults against the required profile even if the submitted data
  disables them. For every required fault and for forwarding, require a
  positive safe integer count and identify the failed profile and operation.

### WASM defaults and private probes

- The JS WASM defaults export allows 2,000 sessions, 200 bidirectional and 200
  unidirectional streams per session, a 1,200-byte maximum datagram, 2 MiB
  queued per session and 256 KiB queued per stream. Backpressure times out
  at 5,000 ms and idle sessions at 60,000 ms. Dynamic QPACK uses 4,096 bytes
  and 16 blocked streams by default when enabled. Clamp raw settings to
  65,536 bytes and 128 blocked streams.
- `createIwaServer` is the WASM `createServer` alias. Without an injected
  bind or Direct Sockets, report `E_UNSUPPORTED_ARGUMENT`. Omit `localPort`
  for a zero port and expose the actual bound port. Pass nonzero ports
  explicitly. Share outstanding module initialization across callers,
  discard failures on settlement and retain successes until reset.
- Ticket store reads leave a snapshot available for a later take. Taking
  deletes the backing entry atomically. A failed file claim must preserve
  its original error and cannot authorize deletion of an unclaimed file.
- The native mirror failure table reserves index zero. Codes one through
  four represent session closed, queue full, would block and excess targets.
  Native encoding maps an unrecognized internal send refusal to queue full
  without claiming that the session closed. A consumer receiving an unknown
  numeric code reports `E_INTERNAL`.
- Taking a host reservation diagnostic returns and clears the last error.
  A subsequent take returns an empty string until a new error is recorded.

### Internal assertion boundaries

- The low-level ring writer supports power-of-two data regions starting
  at 1,024 bytes. Its maximum payload is one quarter of that region minus
  a 32-byte record header. The public sink option has its own higher floor.
- A native write failure classified as locally closed or a QUIC protocol
  failure maps to E_STREAM_RESET. Session termination maps separately to
  E_SESSION_CLOSED. The simulated shutdown fixture allows 500 ms for the
  registry event. The 30 ms drain and stream-open probes allow two seconds
  for scheduling. Stream opens allow two milliseconds of timer rounding.
- A capsule value may contain up to 1,028 bytes, including an unknown type.
  An incomplete capsule retains fewer than 1,044 bytes including both
  variable-length integers. Protocol errors terminate parsing.

### Internal lifecycle and evidence detail

- A connect completion without an ID or retrievable session is
  `E_INTERNAL`. A throwing late cleanup emits `late connect orphan cleanup
  failed` with the cause. The process-exit probe explicitly closes all
  twenty clients before exit and allows five seconds for server cleanup.
- Try native binary candidates in base and candidate order. Trim an
  override and ignore a blank one. Begin a failed search diagnostic with
  `Native addon not loaded`. Quote a rejected bind hostname in its error.
- Consume deferred write configuration on first use. A budgetless bridge
  has no oversized-budget reset. A nonempty write granted no bytes by
  a zero-sized budget rejects with `E_LIMIT_EXCEEDED`. A missing terminal
  half without a recorded fault reports `E_STREAM_RESET`.
- On a lazy send half wait until receive termination before watching for
  STOP_SENDING. Install no watch once closed. Keep one watch per send
  half, using less future and channel storage than a full write bridge.
  A reserved session-gone stop alone must not terminate sibling streams.
- Require absolute steering pin paths. Account for tracked accept tasks
  separately from session tasks. The native development TLS server must
  negotiate HTTP/3 via `h3`. Never include private key material in errors.
- Reserve the final unsigned 32-bit WASM connection identifier for
  exhaustion. This namespace is independent of endpoint handles. A
  secondary open before peer settings reports `E_HANDSHAKE_TIMEOUT`.
  Malformed pending CONNECT replies reset sending and stop receiving.
- Map unclassified transport failures including reset, version mismatch,
  protocol violation and connection ID exhaustion to code zero with empty
  reason and no additional error. A missing QUIC connection makes no read
  progress. Keep a retired primary routable for CONNECT replies but exclude it from live streams.
- When extracting a TLS server name, remove a port suffix only for a
  nonempty decimal port. This internal step does not validate the authority.
- Count a queued output interval against its start phase, including when
  it crosses phases. Measure kernel waits independently. Histogram slot
  zero covers up to 1 µs. Subsequent upper bounds double each time.
  Invoke receive-registration destructors outside the registration lock.

### Native and WASM cleanup boundaries

- A rejected session close fulfills the native draining signal when no
  earlier drain has arrived. The original failure belongs to `closed`.
  Once installed, the exit hook makes one native client close flush per
  process with a 250 ms budget.
- Without a native sink snapshot after release, report closed and zero
  native counters. Preserve ring counters in the shared buffer.
- If construction of the unified WASM facade fails, attempt session
  close once and still dispose the unpooled manager if that attempt
  throws. Reject with the original construction failure.

### Session and stream adapter boundaries

- Raw WASM endpoint `openSession(conn)` allocates on the requested
  connection and then pumps once, including when allocation returns null.
  Preserve the returned bigint exactly, including zero and values above
  the unsigned 32-bit range. The manager has a separate registration step.
- When native client close throws synchronously, propagate that same error
  and forget the unsent close request. A later peer close with absent
  metadata uses code zero and an empty reason.
- Cancelling an incoming bidirectional stream reader while accept is
  pending completes its waiting read and returns the underlying iterator
  once. A direct bidirectional send failure attempts a sender reset. When
  that reset itself throws, preserve the original write failure and leave
  the receive half available through EOF.
- Account send-group charges cumulatively under the selected group ID.
  Updating one group leaves every other group's byte total unchanged.
- For a WASM write failure without an engine diagnostic, a live connection
  and session ID pair gives `E_STREAM_RESET`. An absent pair gives
  `E_SESSION_CLOSED` even if a sibling remains open on the same connection.
  With `waitUntilAvailable`, a plain error reporting
  `E_BACKPRESSURE_TIMEOUT` can retry before the deadline. An unrelated
  internal error propagates unchanged.

### Transport adapter probes

- Keep one native `DATAGRAM_MIRROR_MAX` definition in `datagram_mirror.rs`.
  Empty target lists return before native dispatch and charge no mirror call.
- Internally view a BufferSource through its original backing store, offset
  and byte length, including shared memory. Detached buffers and their
  views contribute zero bytes. For the Bun Node Writable compatibility
  probe, require raw typed-array bytes followed by UTF-8 string bytes.
- In the serialized read-group fixture, grant exactly one chunk before
  each delivery, regardless of how many consumer requests are waiting.
- A null store in the internal WASM pool key denotes an absent store.
  Rate-limit diagnostics and aggregate snapshots omit peer IPs and ports.
  An explicit `wtMaxSessions` must be an integer from 1 through 256.
  Reject out-of-range values before allocation with `E_INVALID_ARGUMENT`.
- A failed direct bidi send attempts a single sender reset with code zero.
  Without a callback error reporter, the WASM manager logs once through
  `console.error` with `wasm transport: event callback threw:` and the original error.
  A session budget above the global budget rejects with `E_INVALID_ARGUMENT`
  before endpoint construction or UDP bind, naming both limits.
- A late native accept attempts shutdown even if the handle is gone, without
  installing a resolver or entering onSession. Count pending onSession callbacks
  individually. Only the final settlement releases and clears the drain waiter.
- In both twenty-subscriber broadcast loopbacks require no silent subscriber,
  more than half of expected deliveries, and agreement between reported delivery
  and received divided by expected to five places. The unpaced mirror makes
  one ordinary mirror call per tick and no paced calls.

When no live connection can emit the host-token exhaustion event, encode
Closed tag 4, connection ID, H3_INTERNAL_ERROR (0x102), then length-prefixed
UTF-8 `E_LIMIT_EXCEEDED: host reservation token space exhausted` using QUIC
varints for integers. Local transport completion must not duplicate a close.
The WASM sink pauses at every delivered chunk, including empty FIN. Resume
once pending data has drained and the stream remains open.

Before JS normalization, an unclassified connection failure, including QUIC
PROTOCOL_VIOLATION, preserves the wtransport ConnectingError type and its
full display diagnostic. Malformed internal client options JSON yields
`E_INTERNAL` and identifies the client options JSON. Native connect delivery
failures other than Closing remove the handle and close with code zero and `E_INTERNAL`, naming the connect
callback and N-API status. At the native JSON boundary, omitted or null
`quicLb` selects default opaque IDs. Reject other nonobjects. Public null
validation remains unchanged. Invalid option values raise WebTransportError with `E_INVALID_ARGUMENT`. WASM option diagnostics identify the offending
key and both keys for relational failures. No universal wording or code
prefix is required.

A failed `onSession` leaves no exception secret on the peer ready or closed
outcome, including nonenumerable own fields, error stacks and nested causes.
After an application close, native shutdown must finish when the WASM peer
receives the capsule but can send no ACK. The loopback regression budget is
500 ms. Native callback drain arms no timeout with zero callbacks at either
check. For a pending callback arm one timeout and cancel it when drain wins.

Native `handshakeLatency.count` counts successful CONNECT admissions.
Raw pre-CONNECT traffic and refused attempts contribute zero. A session
task may run before CONNECT completes. Use the cumulative histogram to
detect transient admissions, and report sampled active task gauges only
as observations. Isolate rate and capacity refusals in separate workloads.

Require the adversary fixture to exit zero and print `adversary: all attacks sent`.
The default-headroom control requires a successful victim connection. Only
the capped run permits an explicit refusal with a matching limit increase.
Discarding a paused Node receive buffer preserves the original `emit` property
descriptor, including inherited and locked methods, and all registered
listeners, including once wrappers. Emit neither data nor end while discarding.
Native pacer priority diagnostics set `knobMalformed` for an invalid
`WEBTRANSPORT_PACER_NICE` such as `typo` and clear it for a valid zero.
Repeated reads preserve the result without issuing another warning.

Inventory all methods of the server SessionHandle, including synchronous
methods and helpers. An added method requires independent classification
even when it uses a return type alias. The promise route must match its
receiver, annotation and return type. Client and server datagram reads
must not add a nested runtime dispatch.

Failed native connect callbacks set the closed flag and remove the handle.
Closing is quiet with code zero and an empty reason. Client single and batch
datagram sends and reads delegate directly to matching `_inner` methods.
Each read returns `env.spawn_settled` and directly awaits `state.read_one()`
or `state.read_batch(max)`. A missing architecture declaration or a routing
violation exits with status one and identifies the fault on stderr.

The server lexical fixture covers two dedicated-runtime spawn sites for
stream or bulk work and lifecycle drain, zero `tokio::spawn` sites and a
single `env.spawn_settled` entry and no `spawn_future`. Check the counted runtime wrapper and the
directly awaited batch send with ID, prepared input, elapsed time and place.
The syntax-tree contract checks individual method routing independently.
Both server and client batch-read bindings forward the caller's `max`
unchanged to the corresponding read implementation. The native session
task gauge can outlive a handshake permit. Require it to drain to zero
after the workload, alongside active sessions, streams and queued bytes.

### Process and soak evidence contracts

- Windows child cleanup invokes taskkill for the PID and descendants. Forced cleanup adds /f. Bound the command by the configured termination grace. Exercise real descendant cleanup separately on Windows.
- Validate campaign inputs unconditionally after checkout and before toolchain setup or dependency installation. Strip the ACTUAL_HEAD test seam from the validator environment. Bind each dispatch input to the validator and the applicable segment environment.
- Preserve original compiler identities when publishing. For CC and CXX publish the first version line and SHA-256 of the complete original banner.
- Require successful completion of the native-backed knob probe before consuming its JSON. Record requested and resolved values, diagnostics and delivery counts and ratio. Record the native build identity with qualification evidence.

- Mutation workflow WASM setup must run for exactly the WASM fixture and both engine-pair shards. Its executable block must install the target, system tools and pinned binding CLI. Reject unsupported conditions and comment-only commands.
- All neighbor probes in one ledger must identify the same native binary and candidate revision. Verify this with a complete ledger containing one valid but different digest.
- Independently install and import valid and missing-export package fixtures. The missing export must report the expected module-resolution error.
