"""Round 12 Rust conditions. Require exactly one source match per target."""

# ID -> (file, unique context, boolean expression within that context).
TARGETS = {
    1702: ("crates/core/src/panic_guard.rs", None, 'engine.sessions.abort_session(&id, 0, b"panic teardown");'),
    1703: ("crates/core/src/session_registry/lifecycle.rs", None, "self.reap_session(&key, code, reason);"),
    1601: ("crates/core/src/panic_guard.rs", None, 'engine.sessions.abort_session(&id, 0, b"panic teardown");'),
    1602: ("crates/core/src/panic_guard.rs", None, 'engine\n                .sessions\n                .close_all_for_owner(owner, 0, b"panic teardown");'),
    1506: ("crates/core/src/spawn_tracked.rs", None, "            f();"),
    12: ('crates/core/src/client/config.rs', None, 'ca_pem.is_some() || !pinned_hashes.is_empty()'),
    65: ('crates/core/src/client/tls.rs', None, '!pinned_hashes.is_empty()'),
    142: ('crates/core/src/client_stream/send_admission_server.rs', None, 'session.stream_send_line.offer_front(ticket, &session, self) == Offer::Woken'),
    150: ('crates/core/src/client_stream/send_admission_server.rs', None, 'inner.server_entry != Some(ticket)'),
    166: ('crates/core/src/client_stream/uni_recv_init.rs', None, '!self.released.swap(true, Ordering::AcqRel)'),
    286: ('crates/core/src/read_group/shared.rs', None, 'rejected.is_none()'),
    295: ('crates/core/src/read_group/shared.rs', None, 'credit.available.load(Ordering::Acquire) > 0'),
    356: ('crates/core/src/server_accept/session_end.rs', None, 'tx\n                .send(SessionEvent::Closed { id, code, reason })\n                .await\n                .is_err()'),
    357: ('crates/core/src/server_accept/datagram_loop.rs', None, '!datagram_reflector::any_installed()'),
    360: ('crates/core/src/server_accept/datagram_loop.rs', None, 'server_metrics::ServerMetrics::session_queue_cannot_fit(\n                    &sm_dgram.queued_bytes,\n                    lim_dgram.max_queued_bytes_per_session,\n                    lim_dgram.max_datagram_size as u64,\n                )'),
    367: ('crates/core/src/server_accept/session_driver.rs', 'if arrival == session_registry::Arrival::EarlyData {', 'arrival == session_registry::Arrival::EarlyData'),
    368: ('crates/core/src/server_accept/session_driver.rs', 'if early_data.surfaces_early_session() {',
          'early_data.surfaces_early_session()'),
    369: ('crates/core/src/server_accept/session_driver.rs', None, 'tx\n            .send(SessionEvent::Accepted(SessionAccepted {\n                id: id.to_string(),\n                peer_ip,\n                peer_port,\n            }))\n            .await\n            .is_err()'),
    520: ('crates/core/src/udp_send_batch/flusher.rs', None, 'backpressure.check().is_err()'),
    678: ('crates/wasm/src/endpoint/stream_dispatch_wt.rs', None, '!finished'),
    792: ('crates/wasm/src/governor/budget_tokens.rs', None, 'candidate == start'),
    794: ('crates/wasm/src/governor/budget_tokens.rs', None, '*value <= bytes'),
    5800: ('crates/native/src/session_napi/ops.rs', 'crate::session::begin_datagram_batch(sessions(), &id, charge)', 'charge'),
    5867: ('crates/native/src/client_stream/sink_napi/pin.rs', 'Ok(detachable)', 'detachable'),
    5894: ('crates/core/src/event_batcher/backlog.rs', None, 'taken.await'),
    5909: ('crates/native/src/event_sink_napi.rs', None, 'self.callback.tsfn.release()'),
    5911: ('crates/native/src/napi_error.rs', None, 'object.set("code", error.visible_code())?;'),
    5912: ('crates/native/src/promise_napi.rs', None, 'self.send(Err(WtError::exact(self.unsettled)))'),
    5913: ('crates/native/src/session_napi/ops.rs', None, 'env.spawn_settled(UNSETTLED, async move {\n            // Uncounted before it settles, so a caller that has seen it\n            // settle reads the counters without it.\n            let _guard = guard;\n            fut.await\n        })'),
    5914: ('crates/native/src/client/session_ops.rs', None, 'env.spawn_settled(UNSETTLED, async move {\n            let Some(conn) = conn else { return Ok(()) };\n            client_runtime()\n                .spawn(async move { conn.draining().await })\n                .await\n                .map_err(wt_from_upstream_error)?;\n            Ok(())\n        })'),
    5915: ('crates/native/src/promise_napi.rs', 'if *gone {', '*gone'),
    5916: ('crates/native/src/promise_napi.rs', None, 'settle.is_live()'),
    5917: ('crates/native/src/client/session_handle.rs', None, "env.spawn_settled(UNSETTLED, async move {\n            Ok(accepted.await?.map(ClientUniRecvHandle::from))\n        })"),
    5918: ('crates/native/src/client/session_handle.rs', None, "env.spawn_settled(UNSETTLED, async move {\n            Ok(accepted.await?.map(ClientBidiStreamHandle::from))\n        })"),
    5919: ('crates/native/src/client/session_handle.rs', None, 'let opened = self.session.create_bidi_stream();\n        env.spawn_settled(UNSETTLED, async move {\n            Ok(match opened.await {\n                Ok(stream) => Either::A(ClientBidiStreamHandle::from(stream)),\n                Err(error) => Either::B(Failure(error)),\n            })\n        })'),
    5920: ('crates/native/src/read_group/napi_handle.rs', None, 'env.spawn_settled(\n            NEXT_UNSETTLED,\n            async move { Ok(batch.await.map(GroupBatch)) },\n        )'),
    5921: ('crates/native/src/server_napi/ops.rs', None, 'env.spawn_settled(ROTATION_UNSETTLED, self.rotation(f))'),
    5922: ('crates/native/src/client_stream/bidi_napi.rs', None, "env.spawn_settled(STREAM_UNSETTLED, async move {\n            Ok(read_outcome(core.read_inner().await))\n        })"),
    5923: ('crates/native/src/client_stream/bidi_napi.rs', None, "env.spawn_settled(STREAM_UNSETTLED, async move {\n            Ok(read_outcome(core.read_batch_inner(max_bytes).await))\n        })"),
    5924: ('crates/native/src/client_stream/bidi_napi.rs', None, "env.spawn_settled(STREAM_UNSETTLED, async move {\n            Ok(failure(core.write_bytes(bytes).await))\n        })"),
    5925: ('crates/native/src/client_stream/bidi_napi.rs', None, "env.spawn_settled(STREAM_UNSETTLED, async move {\n            Ok(failure(core.finish_wait_inner().await))\n        })"),
    5926: ('crates/native/src/client_stream/uni_recv_napi.rs', None, "env.spawn_settled(STREAM_UNSETTLED, async move {\n            Ok(read_outcome(core.read_inner().await))\n        })"),
    5927: ('crates/native/src/client_stream/uni_send_napi.rs', None, "env.spawn_settled(STREAM_UNSETTLED, async move {\n            Ok(failure(core.write_bytes(bytes).await))\n        })"),
    5928: ('crates/native/src/client_stream/uni_send_napi.rs', None, "env.spawn_settled(STREAM_UNSETTLED, async move {\n            Ok(failure(core.finish_wait_inner().await))\n        })"),
    5934: ('crates/native/src/client/session_handle.rs', "let opened = self.session.create_bidi_stream();\n        env.spawn_settled(UNSETTLED, async move {\n            Ok(match opened.await {\n                Ok(stream) => Either::A(ClientBidiStreamHandle::from(stream)),\n                Err(error) => Either::B(Failure(error)),\n            })\n        })", "env.spawn_settled(UNSETTLED, async move {\n            Ok(match opened.await {\n                Ok(stream) => Either::A(ClientBidiStreamHandle::from(stream)),\n                Err(error) => Either::B(Failure(error)),\n            })\n        })"),
    5935: ('crates/native/src/client/session_handle.rs', "let opened = self.session.create_uni_stream();\n        env.spawn_settled(UNSETTLED, async move {\n            Ok(match opened.await {\n                Ok(stream) => Either::A(ClientUniSendHandle::from(stream)),\n                Err(error) => Either::B(Failure(error)),\n            })\n        })", "env.spawn_settled(UNSETTLED, async move {\n            Ok(match opened.await {\n                Ok(stream) => Either::A(ClientUniSendHandle::from(stream)),\n                Err(error) => Either::B(Failure(error)),\n            })\n        })"),
}

# Values, not conditions: the probe swaps in this expression for the target.
ALTERNATE = {
    5800: '0',
    5867: 'false',
    5894: 'std::future::pending::<()>().await',
    5909: '()',
    5911: '',
    5912: '()',
    5913: 'env.spawn_future(async move {\n            // Uncounted before it settles, so a caller that has seen it\n            // settle reads the counters without it.\n            let _guard = guard;\n            fut.await.map_err(crate::napi_error::IntoNapi::into_napi)\n        })',
    5914: 'env.spawn_future(async move {\n            let Some(conn) = conn else { return Ok(()) };\n            client_runtime()\n                .spawn(async move { conn.draining().await })\n                .await\n                .map_err(wt_from_upstream_error)\n                .map_err(crate::napi_error::IntoNapi::into_napi)?;\n            Ok(())\n        })',
    5915: 'false',
    5916: 'false',
    5917: "env.spawn_future(async move {\n            Ok(accepted.await.map_err(crate::napi_error::IntoNapi::into_napi)?.map(ClientUniRecvHandle::from))\n        })",
    5918: "env.spawn_future(async move {\n            Ok(accepted.await.map_err(crate::napi_error::IntoNapi::into_napi)?.map(ClientBidiStreamHandle::from))\n        })",
    5919: 'let opened = self.session.create_bidi_stream();\n        env.spawn_future(async move {\n            Ok(match opened.await {\n                Ok(stream) => Either::A(ClientBidiStreamHandle::from(stream)),\n                Err(error) => Either::B(Failure(error)),\n            })\n        })',
    5920: 'env.spawn_future(async move { Ok(batch.await.map(GroupBatch)) })',
    5921: '{ let rotation = self.rotation(f); env.spawn_future(async move { crate::napi_error::IntoNapi::into_napi(rotation.await) }) }',
    5922: "env.spawn_future(async move {\n            Ok(read_outcome(core.read_inner().await))\n        })",
    5923: "env.spawn_future(async move {\n            Ok(read_outcome(core.read_batch_inner(max_bytes).await))\n        })",
    5924: "env.spawn_future(async move {\n            Ok(failure(core.write_bytes(bytes).await))\n        })",
    5925: "env.spawn_future(async move {\n            Ok(failure(core.finish_wait_inner().await))\n        })",
    5926: "env.spawn_future(async move {\n            Ok(read_outcome(core.read_inner().await))\n        })",
    5927: "env.spawn_future(async move {\n            Ok(failure(core.write_bytes(bytes).await))\n        })",
    5928: "env.spawn_future(async move {\n            Ok(failure(core.finish_wait_inner().await))\n        })",
    5934: "env.spawn_future(async move {\n            Ok(match opened.await {\n                Ok(stream) => Either::A(ClientBidiStreamHandle::from(stream)),\n                Err(error) => Either::B(Failure(error)),\n            })\n        })",
    5935: "env.spawn_future(async move {\n            Ok(match opened.await {\n                Ok(stream) => Either::A(ClientUniSendHandle::from(stream)),\n                Err(error) => Either::B(Failure(error)),\n            })\n        })",
}

# (test name, required failure fragments). One explicit equivalent case.
PANIC = "session::tests::registry_lifecycle::panic_watcher_isolates_live_sessions_by_scope"
RUST = {
    1702: (PANIC, ["session panic must not count as shutdown"]),
    1703: (PANIC, ["server panic must reap each owned live session once"]),
    1601: (PANIC, ["session panic must remove target"]),
    1602: (PANIC, ["server panic must remove each sibling"]),
    1506: ("spawn_tracked::tests::drop_guard_releases_exactly_one_slot_unless_the_callback_was_taken", ["armed guard must release once"]),
    142: ("client_stream::send_admission_server_tests::a_session_joining_behind_an_ineligible_front_removes_it",
          ["b is the front now"]),
    150: ("client_stream::send_admission_server::offer_front_wakes_only_the_current_ticket",
          ["current ticket must wake the eligible front"]),
    286: ("read_group::tests::accepted_feeder_entry_wakes_a_waiting_consumer",
          ["accepted entry must wake the parked next"]),
    295: ("read_group::tests::feeder_reads_only_with_positive_credit_and_wakes_on_grant_or_cancel",
          ["initial positive credit must admit exactly one read"]),
    520: ("udp_send_batch::tests::flusher_honors_sticky_failure_before_dequeue_and_nonzero_batch_wait",
          ["terminal output must never flush"]),
    678: ("endpoint::tests::stream_io::incomplete_wt_session_id_never_routes_or_allocates_even_at_fin", []),
    792: ("governor::tests::host_token_allocation_wraps_without_overwriting_live_reservations",
          ["collision-free token", "host reservation token space exhausted"]),
    794: ("governor::tests::queued_byte_release_preserves_partial_balance_and_removes_only_the_finished_owner",
          ["left: {2: 19}", "1: 8"]),
}

TLS = "native/tls/tls.test.ts"
UNTRUSTED = ["WebTransportError: E_TLS: TLS handshake failed", "invalid peer certificate: UnknownIssuer"]
RESUMPTION = ("native/client/native-0rtt.test.ts",
              "resumed dispatch while handshake replies are held (allowEarlySession=false)",
              ["error: resumed dispatch before peer confirmation", "Expected: false", "Received: true"])
DELIVERY = ("native/internals/native-fallback-contracts.test.ts",
            "dedicated receive runtime delivers stream responses and session events without spurious failures")

TEARDOWN = "native/session/session-promise-worker-teardown.test.ts"
HANDLE_TEARDOWN = "native/internals/handle-promise-worker-teardown.test.ts"
# The process did not outlive the worker: Node aborts (exit 134) or napi-rs
# panics releasing the refused function, whichever the settle hits first.
TEARDOWN_ABORT = ['"exitCode": ', '"stderr": ']

ADDON = {
    12: (TLS, "connect with serverName and caPem passes strict SNI/cert verification", UNTRUSTED),
    65: (TLS, "connect with serverCertificateHashes (pinned) succeeds against the matching cert", UNTRUSTED),
    166: (*DELIVERY, ["error: uni receive handle survived shutdown"]),
    356: (*DELIVERY, ["webtransport-native: session closed event dropped for id="]),
    357: ("native/datagrams/native-datagram-reflector.test.ts",
          "answers a matched datagram in native and never delivers it to JS",
          ["matched datagram must take the native reflector path"]),
    360: ("native/session/backpressure.test.ts",
          "server sendDatagram waits for queued datagram capacity to be released",
          ["full session must park before a second receive"]),
    367: RESUMPTION,
    368: RESUMPTION,
    369: (*DELIVERY, ["webtransport-native: session accepted event dropped for id="]),
    5800: ("native/session/backpressure.test.ts",
           "server sendDatagramBatch is refused at the call when its bytes would pass the session cap behind a parked send",
           ["error: a batch past the session cap must be refused at the call", 'Received: "pending"']),
    5867: ("sink/sink-native-raw-binding.test.ts",
           "openReadSink refuses a detachable ArrayBuffer and gives the stream back",
           ["error: a detachable ArrayBuffer must be refused"]),
    5894: ("native/server/server-worker-teardown-backlog.test.ts",
           "ends the server's event batchers with the worker",
           ["waitFor timed out after 5000ms: the batchers end with the worker"]),
    5909: ("native/server/server-unreferenced-lifetime.test.ts",
           "a closed server lets the process exit while its handle is still held",
           ["child did not exit within 10000ms"]),
    5911: ("native/internals/native-promise-settle.test.ts",
           "rejects with an Error carrying its code, as a TLS rotation does",
           ['Expected: "E_INTERNAL"', "Received: undefined"]),
    5912: ("native/internals/native-promise-settle.test.ts",
           "rejects when its settler is dropped unsettled",
           ["timeout after 3000ms: unsettled rejects"]),
    5913: (TEARDOWN, "leaves the node process running (server session)", ['"exitCode": 134']),
    5914: (TEARDOWN, "leaves the node process running (client session)", ['"exitCode": 134']),
    5915: (TEARDOWN, "leaves the node process running (server session)", TEARDOWN_ABORT),
    5916: ("native/internals/native-promise-settle.test.ts",
           "resolves to the value its task returned, made on the JS thread",
           ["error: E_INTERNAL: promise probe ended unsettled"]),
    5917: (HANDLE_TEARDOWN, "leaves the node process running (client-streams)", TEARDOWN_ABORT),
    5918: (HANDLE_TEARDOWN, "leaves the node process running (client-streams)", TEARDOWN_ABORT),
    5919: (HANDLE_TEARDOWN, "leaves the node process running (client-streams)", TEARDOWN_ABORT),
    5920: (HANDLE_TEARDOWN, "leaves the node process running (read-group)", TEARDOWN_ABORT),
    5921: (HANDLE_TEARDOWN, "leaves the node process running (tls)", TEARDOWN_ABORT),
    5922: (HANDLE_TEARDOWN, "leaves the node process running (streams)", TEARDOWN_ABORT),
    5923: (HANDLE_TEARDOWN, "leaves the node process running (streams)", TEARDOWN_ABORT),
    5924: (HANDLE_TEARDOWN, "leaves the node process running (streams)", TEARDOWN_ABORT),
    5925: (HANDLE_TEARDOWN, "leaves the node process running (streams)", TEARDOWN_ABORT),
    5926: (HANDLE_TEARDOWN, "leaves the node process running (streams)", TEARDOWN_ABORT),
    5927: (HANDLE_TEARDOWN, "leaves the node process running (streams)", TEARDOWN_ABORT),
    5928: (HANDLE_TEARDOWN, "leaves the node process running (streams)", TEARDOWN_ABORT),
    5934: (HANDLE_TEARDOWN, "leaves the node process running (client-streams)", TEARDOWN_ABORT),
    5935: (HANDLE_TEARDOWN, "leaves the node process running (client-streams)", TEARDOWN_ABORT),
}

# Each ID has exactly one source anchor and one independently named oracle.
import bidi_cases
import owner_cases
import platform_cases
import ring_cases
import ts_cases
import source_cases
import pool_cases

for cases in (bidi_cases, owner_cases, platform_cases, ring_cases, ts_cases, source_cases, pool_cases):
    if TARGETS.keys() & cases.TARGETS.keys():
        raise ValueError(f"duplicate target in {cases.__name__}")
    TARGETS.update(cases.TARGETS)
    if cases is ts_cases:
        ADDON.update(cases.ADDON)
    else:
        RUST.update(cases.RUST)

CONTAINED = owner_cases.TARGETS.keys() | ring_cases.TARGETS.keys()

# These probes replace one exact source fragment in the disposable snapshot.
from harness import CASES
for number, (path, old, new, suite, pattern, diagnostic) in CASES.items():
    if number in TARGETS:
        raise ValueError(f"duplicate target {number}")
    TARGETS[number] = (path, old, new)
    ADDON[number] = (suite, pattern, [diagnostic])
