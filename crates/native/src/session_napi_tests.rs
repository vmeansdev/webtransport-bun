// Supplemental source-shape smoke check. The separate AST contract
// classifies the receiver, output, annotation and dispatch of each method.
#[test]
fn server_spawn_sites_match_the_lexical_smoke_fixture() {
    let source = format!("{API}\n{OPS}");
    let compact: String = source.split_whitespace().collect();
    assert_eq!(compact.matches(".spawn(").count(), 2);
    assert!(compact.contains("self.spawn_counted(env,kind,asyncmove{server_runtime().spawn(fut)"));
    assert!(!compact.contains("tokio::spawn("));
    assert_eq!(source.matches("env.spawn_settled(").count(), 1);
    assert!(!source.contains("spawn_future"));
    let send = "let outcome =\n                send_datagram_batch_for_session(sessions(), &id, prepared, elapsed, place).await;";
    assert!(source.contains(send));
}

#[path = "session_napi_route_tests.rs"]
mod routes;

const API: &str = include_str!("session_napi.rs");
const OPS: &str = include_str!("session_napi/ops.rs");
const CLIENT: &str = include_str!("client/session_handle.rs");
fn client_ops() -> &'static str {
    include_str!("client/session_ops.rs")
}

// (Rust method, synchronous Rust output or exported Promise, returned
// receiver.method, ordered operations). Braces indicate async move bodies.
// A public Promise and an internal JsObject helper both return Result<JsObject>.
// Keep even synchronous aliases explicit: a new method must receive a verdict.
type Contract = (&'static str, &'static str, &'static str, &'static str);
const STATS: &str = "NapiReturn<Option<crate::metrics_napi::QuicConnectionStats>>";
const METRICS: &str = "NapiReturn<crate::metrics_napi::SessionMetricsSnapshot>";
const OBJECT: &str = "Result<JsObject>";

#[rustfmt::skip]
const SERVER: &[Contract] = &[
    ("new", "Self", "", "sessions().owner_of ops.owner_ops ops.orphan_ops sessions().get_session_metrics ?.unwrap_or_else sessions().zero_rtt_state new"),
    ("id", "String", "", "id"),
    ("peer_ip", "String", "", "peer_ip"),
    ("peer_port", "u32", "", "peer_port"),
    ("has_0rtt", "bool", "", "?.get zero_rtt"),
    ("accepted_0rtt", "bool", "self.has_0rtt", ""),
    ("handshake_confirmed", "bool", "", "?.get zero_rtt"),
    ("connection_stats", STATS, "self.connection_stats_impl", ""),
    ("close", "NapiReturn<()>", "self.close_impl", ""),
    ("drain", "NapiReturn<()>", "", "sessions().drain_session"),
    ("go_away", "NapiReturn<()>", "", "sessions().send_goaway"),
    ("try_send_datagram", "Option<String>", "", "?.err try_send_datagram_for_session refusal.code"),
    ("enable_bidi_discard", "", "", "sessions().enable_bidi_discard"),
    ("enable_uni_discard", "", "", "sessions().enable_uni_discard"),
    ("metrics_snapshot", METRICS, "self.metrics_snapshot_impl", ""),
    ("wait_draining", "Promise<void>", "self.wait_draining_impl", ""),
    ("send_datagram", "Promise<void>", "self.spawn_counted", "begin_datagram_send Datagram { await send.finish }"),
    ("send_datagram_batch", "Promise<DatagramBatchResult>", "self.send_datagram_batch_impl", ""),
    ("read_datagram", "Promise<Buffer | null>", "self.spawn_counted", "Datagram { await read_datagram_for_session }"),
    ("read_datagram_batch", "Promise<Uint8Array[] | null>", "self.spawn_counted", "Datagram { await read_datagram_batch_for_session }"),
    ("discard_datagram", "Promise<boolean | null>", "self.spawn_counted", "Datagram { await discard_datagram_for_session }"),
    ("discard_datagrams", "Promise<number | null>", "self.discard_count_impl", "Datagram { await discard_datagrams_for_session }"),
    ("discard_bidi_streams", "Promise<number | null>", "self.discard_count_impl", "Stream { await discard_bidi_streams_for_session }"),
    ("discard_uni_streams", "Promise<number | null>", "self.discard_count_impl", "Stream { await discard_uni_streams_for_session }"),
    ("create_bidi_stream", "Promise<ClientBidiStreamHandle>", "self.spawn_on_runtime", "Stream { await create_bidi_stream_for_session from_js }"),
    ("wait_bidi_capacity", "Promise<void>", "self.spawn_on_runtime", "Stream { await wait_session_stream_capacity Bidi }"),
    ("accept_bidi_stream", "Promise<ClientBidiStreamHandle | null>", "self.spawn_on_runtime", "Stream { await accept_bidi_stream_for_session }"),
    ("handle_bidi_probe", "Promise<boolean>", "self.spawn_on_runtime", "Stream { await handle_bidi_probe_for_session }"),
    ("create_uni_stream", "Promise<ClientUniSendHandle>", "self.spawn_on_runtime", "Stream { await create_uni_stream_for_session from_js }"),
    ("wait_uni_capacity", "Promise<void>", "self.spawn_on_runtime", "Stream { await wait_session_stream_capacity Uni }"),
    ("accept_uni_stream", "Promise<ClientUniRecvHandle | null>", "self.spawn_on_runtime", "Stream { await accept_uni_stream_for_session }"),
    ("handle_uni_probe", "Promise<number>", "self.spawn_on_runtime", "Stream { await handle_uni_probe_for_session }"),
];

#[rustfmt::skip]
const HELPERS: &[Contract] = &[
    ("spawn_counted", OBJECT, "env.spawn_settled", "guard kind { await }"),
    ("spawn_on_runtime", OBJECT, "self.spawn_counted", "kind { await server_runtime().spawn }"),
    ("wait_draining_impl", OBJECT, "self.spawn_counted", "Lifecycle { sessions().get return await server_runtime().spawn { draining_or_closed } }"),
    ("send_datagram_batch_impl", OBJECT, "self.spawn_counted", "batch_charge data.iter item.len begin_datagram_batch prepare_batch Datagram { return new refusal.code await send_datagram_batch_for_session }"),
    ("discard_count_impl", OBJECT, "self.spawn_on_runtime", "kind { await op }"),
    ("connection_stats_impl", STATS, "", "sessions().get return quic_stats_from_conn"),
    ("close_impl", "NapiReturn<()>", "", "sessions().close_session"),
    ("metrics_snapshot_impl", METRICS, "", "?.into_napi catch_panic session_metrics_for_handle"),
];

#[rustfmt::skip]
const CLIENT_DATAGRAMS: &[Contract] = &[
    ("send_datagram", "Promise<string | null>", "self.send_datagram_inner", ""),
    ("send_datagram_batch", "Promise<DatagramBatchResult>", "self.send_datagram_batch_inner", ""),
    ("read_datagram", "Promise<Uint8Array | null>", "self.read_datagram_inner", ""),
    ("read_datagram_batch", "Promise<Uint8Array[] | null>", "self.read_datagram_batch_inner", ""),
];

#[rustfmt::skip]
const CLIENT_HELPERS: &[Contract] = &[
    ("send_datagram_inner", OBJECT, "env.spawn_settled", "self.session.datagram_send_state Err Err state.try_send_one join_charged data.len Err Err Err { return settled.err refusal.code now ?.err await state.send_one }"),
    ("send_datagram_batch_inner", OBJECT, "env.spawn_settled", "self.session.datagram_send_state Err E_SESSION_CLOSED join_charged batch_charge data.iter item.len prepare_batch Err E_QUEUE_FULL { return new now ?.saturating_sub await send_prepared { await state.send_one } }"),
    ("read_datagram_inner", OBJECT, "env.spawn_settled", "self.session.datagram_read_state { await state.read_one }"),
    ("read_datagram_batch_inner", OBJECT, "env.spawn_settled", "self.session.datagram_read_state { await state.read_batch }"),
];

#[test]
fn session_promise_routes_follow_counted_helpers() {
    assert_eq!(routes::inspect(API, SERVER, true, false), Ok(()));
    assert_eq!(routes::inspect(OPS, HELPERS, false, false), Ok(()));
}

#[test]
fn client_datagrams_stay_on_the_napi_runtime() {
    assert_eq!(
        routes::inspect(CLIENT, CLIENT_DATAGRAMS, true, true),
        Ok(())
    );
    assert_eq!(
        routes::inspect(client_ops(), CLIENT_HELPERS, false, true),
        Ok(())
    );
    assert!(!client_ops().contains("spawn_future"));
}

fn changed(source: &str, from: &str, to: &str) -> String {
    let candidate = source.replacen(from, to, 1);
    assert_ne!(candidate, source, "missing mutation anchor {from}");
    syn::parse_file(&candidate).expect("negative fixture must still be valid Rust syntax");
    candidate
}

#[test]
fn rejects_new_alias_methods_and_changed_sync_signatures() {
    let added = format!(
        "{API}\n#[napi] impl SessionHandle {{ #[napi] pub fn hidden(&self) -> NapiReturn<JsObject> {{ unreachable!() }} }}"
    );
    assert_eq!(
        routes::inspect(&added, SERVER, true, false),
        Err("unclassified method hidden".into())
    );
    for (before, after, diagnostic) in [
        (
            "impl SessionHandle {",
            "impl AnotherHandle {",
            "missing method or changed impl receiver",
        ),
        (
            "fn id(&self)",
            "fn id(&mut self)",
            "id: receiver or async signature",
        ),
        (
            "fn close(&self",
            "fn close(self",
            "close: receiver or async signature",
        ),
        (
            "fn drain(&self) -> NapiReturn<()>",
            "fn drain(&self) -> NapiReturn<JsObject>",
            "drain: Rust output",
        ),
        (
            "fn peer_port(&self)",
            "async fn peer_port(&self)",
            "peer_port: receiver or async signature",
        ),
        (
            "fn id(&self) -> String",
            "fn id(&self) -> OtherAlias",
            "id: Rust output",
        ),
        ("self.peer_ip.clone()", "self.id.clone()", "peer_ip: body"),
    ] {
        let input = changed(API, before, after);
        let reason = routes::inspect(&input, SERVER, true, false).unwrap_err();
        assert!(reason.starts_with(diagnostic), "{before}: {reason}");
    }
}

#[test]
fn rejects_wrong_promise_annotation_receiver_kind_or_operation() {
    for (before, after, diagnostic) in [
        (
            r#"ts_return_type = "Promise<Buffer | null>""#,
            r#"ts_return_type = "Promise<void>""#,
            "read_datagram: Promise annotation",
        ),
        (
            r#"#[napi(ts_return_type = "Promise<Buffer | null>")]"#,
            "#[napi]",
            "read_datagram: Promise annotation",
        ),
        (
            "fn read_datagram(&self, env: Env) -> Result",
            "fn read_datagram(&self, env: Env) -> WtResult",
            "read_datagram: Rust output",
        ),
        (
            "self.spawn_counted(",
            "self.untracked(",
            "send_datagram: returned route",
        ),
        (
            "self.spawn_counted(",
            "other.spawn_counted(",
            "send_datagram: returned route",
        ),
        (
            "self.spawn_counted(env,",
            "self.spawn_counted(other,",
            "send_datagram: environment forwarding",
        ),
        (
            "AsyncOpKind::Datagram",
            "AsyncOpKind::Stream",
            "send_datagram: body",
        ),
        (
            "send.finish(&bytes).await",
            "other.finish(&bytes).await",
            "send_datagram: body",
        ),
        (
            "read_datagram_batch_for_session(sessions(), &id, max)",
            "read_datagram_batch_for_session(sessions(), &id, 1)",
            "read_datagram_batch: body",
        ),
        (
            "read_datagram_for_session(sessions(), &id)",
            "untracked(&id)",
            "read_datagram: body",
        ),
        (
            "let bytes = data.as_ref()",
            "if bypass { return Ok(other); } let bytes = data.as_ref()",
            "send_datagram: body",
        ),
        (
            "send.finish(&bytes).await",
            "let _ = || tokio::spawn(fut); send.finish(&bytes).await",
            "send_datagram: body",
        ),
        (
            "send.finish(&bytes).await",
            "let _ = || server_runtime().spawn(fut); send.finish(&bytes).await",
            "send_datagram: body",
        ),
    ] {
        let reason =
            routes::inspect(&changed(API, before, after), SERVER, true, false).unwrap_err();
        assert!(reason.starts_with(diagnostic), "{before}: {reason}");
    }
}

#[test]
fn detects_nested_runtime_and_counting_bypasses_inside_helpers() {
    for (before, after, diagnostic) in [
        (
            "let _guard = guard;",
            "drop(guard);",
            "spawn_counted: counter guard lifetime",
        ),
        (
            "server_runtime()\n                .spawn(fut)",
            "client_runtime()\n                .spawn(fut)",
            "spawn_on_runtime: body",
        ),
        (
            "conn.draining()",
            "tokio::spawn(fut)",
            "wait_draining_impl: body",
        ),
        (
            "let outcome =\n                send_datagram_batch_for_session",
            "let _ = server_runtime().spawn(fut); let outcome =\n                send_datagram_batch_for_session",
            "send_datagram_batch_impl: body",
        ),
    ] {
        let reason =
            routes::inspect(&changed(OPS, before, after), HELPERS, false, false).unwrap_err();
        assert!(reason.starts_with(diagnostic), "{before}: {reason}");
    }
}

#[test]
fn client_single_and_batch_reject_nested_dispatch_independently() {
    let clamped = changed(
        CLIENT,
        "self.read_datagram_batch_inner(env, max)",
        "self.read_datagram_batch_inner(env, 1)",
    );
    assert_eq!(
        routes::inspect(&clamped, CLIENT_DATAGRAMS, true, true),
        Err("read_datagram_batch: batch limit forwarding".into())
    );
    #[rustfmt::skip]
    let cases = [
        ("let (state, place, bytes) = match parked", "client_runtime().spawn(async {}).await.unwrap(); let (state, place, bytes) = match parked", "send_datagram_inner: body"),
        ("let (state, place, prepared) = match admitted", "tokio::spawn(async {}).await.unwrap(); let (state, place, prepared) = match admitted", "send_datagram_batch_inner: body"),
        (".read_one()", ".read_one().map(|v| client_runtime().spawn(v))", "read_datagram_inner: body"),
        ("state.read_batch(max)", "client_runtime().spawn(state.read_batch(max))", "read_datagram_batch_inner: body"),
        ("state.read_batch(max)", "tokio::spawn(state.read_batch(max))", "read_datagram_batch_inner: body"),
        ("state.read_batch(max)", "other.read_batch(max)", "read_datagram_batch_inner: body"),
        ("state.read_batch(max)", "state.read_batch(1)", "read_datagram_batch_inner: body"),
    ];
    for (before, after, diagnostic) in cases {
        let input = changed(client_ops(), before, after);
        let reason = routes::inspect(&input, CLIENT_HELPERS, false, true).unwrap_err();
        assert!(reason.starts_with(diagnostic), "{before}: {reason}");
    }
}

#[test]
fn forwarding_contract_rejects_shadowed_or_substituted_inputs() {
    let server = changed(
        API,
        "Ok(read_datagram_batch_for_session(sessions(), &id, max)",
        "let max = max.min(1); Ok(read_datagram_batch_for_session(sessions(), &id, max)",
    );
    assert_eq!(
        routes::inspect(&server, SERVER, true, false),
        Err("read_datagram_batch: argument forwarding".into())
    );
    let client = changed(
        CLIENT,
        "self.read_datagram_batch_inner(env, max)",
        "let max=max.min(1);self.read_datagram_batch_inner(env,max)",
    );
    assert_eq!(
        routes::inspect(&client, CLIENT_DATAGRAMS, true, true),
        Err("read_datagram_batch: argument forwarding".into())
    );
    let helper = changed(
        client_ops(),
        "Ok(state.read_batch(max)",
        "let max=max.min(1);Ok(state.read_batch(max)",
    );
    assert_eq!(
        routes::inspect(&helper, CLIENT_HELPERS, false, true),
        Err("read_datagram_batch_inner: argument forwarding".into())
    );
    let bidi = changed(
        API,
        "create_bidi_stream_for_session(sessions(), &id, OpenAttempt::from_js(already_refused))",
        "create_bidi_stream_for_session(sessions(), &id,OpenAttempt::from_js(None))",
    );
    assert_eq!(
        routes::inspect(&bidi, SERVER, true, false),
        Err("create_bidi_stream: argument forwarding".into())
    );
    let uni = changed(
        API,
        "create_uni_stream_for_session(sessions(), &id, OpenAttempt::from_js(already_refused))",
        "create_uni_stream_for_session(sessions(), &id,OpenAttempt::from_js(Some(true)))",
    );
    assert_eq!(
        routes::inspect(&uni, SERVER, true, false),
        Err("create_uni_stream: argument forwarding".into())
    );
    let batch = changed(
        API,
        "self.send_datagram_batch_impl(env, data, elapsed_ms)",
        "self.send_datagram_batch_impl(env, data, None)",
    );
    assert_eq!(
        routes::inspect(&batch, SERVER, true, false),
        Err("send_datagram_batch: argument forwarding".into())
    );
    let timeout = changed(OPS, "Ok(op(id, timeout)", "Ok(op(id, None)");
    assert_eq!(
        routes::inspect(&timeout, HELPERS, false, false),
        Err("discard_count_impl: argument forwarding".into())
    );
}
