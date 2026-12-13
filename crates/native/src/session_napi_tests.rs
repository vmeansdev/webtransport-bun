/// `spawn_counted`'s own doc states the invariant this pins: "Every async
/// method on this handle goes through here: an operation invisible to the
/// counters is an operation that can pin the event loop past
/// `server.close()` with no evidence."
#[test]
fn every_async_session_method_goes_through_spawn_counted() {
    let source = format!(
        "{}\n{}",
        include_str!("session_napi.rs"),
        include_str!("session_napi/ops.rs")
    );
    let compact: String = source.split_whitespace().collect();
    assert_eq!(compact.matches(".spawn(").count(), 2);
    assert!(compact.contains("self.spawn_counted(env,kind,asyncmove{RUNTIME.spawn(fut)"));
    assert!(!compact.contains("tokio::spawn("));
    assert_eq!(
        source.matches("env.spawn_future(").count(),
        1,
        "the only raw env.spawn_future may be the one inside spawn_counted; \
         every async method must go through spawn_counted so an unsettled \
         operation stays visible to the close contract"
    );
    assert!(
        source.contains("Ok(send_datagram_batch_for_session(&id, prepared, elapsed, place).await)"),
        "the batched datagram send must be spawned counted, like its peers"
    );
}

// A global spawn count cannot detect a method that silently returns an
// untracked promise. Check the returned expression of each method instead.
fn routes(api: &str, helpers: &str) -> std::collections::BTreeMap<String, String> {
    let mut found = std::collections::BTreeMap::new();
    for (source, public) in [(api, true), (helpers, false)] {
        for item in syn::parse_file(source).unwrap().items {
            let syn::Item::Impl(block) = item else {
                continue;
            };
            for item in block.items {
                let syn::ImplItem::Fn(method) = item else {
                    continue;
                };
                let declared = method.attrs.iter().any(|attr| {
                    matches!(&attr.meta, syn::Meta::List(list)
                        if list.tokens.to_string().contains("Promise<"))
                });
                let object = match &method.sig.output {
                    syn::ReturnType::Type(_, ty) => matches!(ty.as_ref(), syn::Type::Path(p)
                        if p.path.segments.last().is_some_and(|s| s.ident == "Result")),
                    _ => false,
                };
                if !declared && !object && method.sig.asyncness.is_none() {
                    continue;
                }
                let name = method.sig.ident.to_string();
                if public {
                    assert!(declared, "unclassified method {name}");
                }
                let receiver = if name == "spawn_counted" {
                    "env"
                } else {
                    "self"
                };
                let route = match method.block.stmts.last() {
                    Some(syn::Stmt::Expr(syn::Expr::MethodCall(call), None)) if matches!(call.receiver.as_ref(),syn::Expr::Path(p) if p.path.is_ident(receiver)) => {
                        call.method.to_string()
                    }
                    _ => "untracked".into(),
                };
                assert!(found.insert(name, route).is_none());
            }
        }
    }
    found
}

#[test]
fn session_promise_routes_follow_counted_helpers() {
    let api = include_str!("session_napi.rs");
    let ops = include_str!("session_napi/ops.rs");
    let expected = [
        ("spawn_counted", "spawn_future"),
        ("spawn_on_runtime", "spawn_counted"),
        ("wait_draining_impl", "spawn_counted"),
        ("send_datagram_batch_impl", "spawn_counted"),
        ("send_datagram", "spawn_counted"),
        ("read_datagram", "spawn_counted"),
        ("read_datagram_batch", "spawn_counted"),
        ("discard_datagram", "spawn_counted"),
        ("wait_draining", "wait_draining_impl"),
        ("send_datagram_batch", "send_datagram_batch_impl"),
        ("discard_datagrams", "discard_count_impl"),
        ("discard_bidi_streams", "discard_count_impl"),
        ("discard_uni_streams", "discard_count_impl"),
        ("discard_count_impl", "spawn_on_runtime"),
        ("create_bidi_stream", "spawn_on_runtime"),
        ("wait_bidi_capacity", "spawn_on_runtime"),
        ("accept_bidi_stream", "spawn_on_runtime"),
        ("handle_bidi_probe", "spawn_on_runtime"),
        ("create_uni_stream", "spawn_on_runtime"),
        ("wait_uni_capacity", "spawn_on_runtime"),
        ("accept_uni_stream", "spawn_on_runtime"),
        ("handle_uni_probe", "spawn_on_runtime"),
    ]
    .into_iter()
    .map(|(name, route)| (name.to_owned(), route.to_owned()))
    .collect();
    assert_eq!(routes(api, ops), expected);
    let bypass = api.replacen("self.spawn_counted(", "self.untracked(", 1);
    assert_eq!(routes(&bypass, ops)["send_datagram"], "untracked");
}
