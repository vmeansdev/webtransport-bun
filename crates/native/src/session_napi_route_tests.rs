use super::*;
use std::collections::BTreeSet;
use syn::{
    Expr, ExprMethodCall, ImplItemFn, Meta, ReturnType, Stmt, Token, Type, Visibility, parse_quote,
    visit::{self, Visit},
};

fn annotation(method: &ImplItemFn, exported: bool) -> Result<Option<String>, String> {
    let attributes: Vec<_> = method
        .attrs
        .iter()
        .filter(|a| a.path().is_ident("napi"))
        .collect();
    if attributes.len() != usize::from(exported) {
        return Err("napi attribute count".into());
    }
    let mut promise = None;
    for attr in attributes {
        if matches!(attr.meta, Meta::Path(_)) {
            continue;
        }
        let args = attr
            .parse_args_with(syn::punctuated::Punctuated::<Meta, Token![,]>::parse_terminated)
            .map_err(|e| e.to_string())?;
        for arg in args {
            if !arg.path().is_ident("ts_return_type") {
                continue;
            }
            let Meta::NameValue(value) = arg else {
                return Err("ts_return_type must have a value".into());
            };
            let Expr::Lit(literal) = value.value else {
                return Err("expected literal".into());
            };
            let syn::Lit::Str(text) = literal.lit else {
                return Err("expected string".into());
            };
            if promise.replace(text.value()).is_none() {
                continue;
            }
            return Err("invalid or duplicate ts_return_type".into());
        }
    }
    Ok(promise)
}

/// The process's engine, or a part of it: reading one does nothing, and the
/// method called on it carries its name.
fn host_accessor(expr: &Expr) -> Option<String> {
    let Expr::Call(call) = expr else { return None };
    let Expr::Path(path) = call.func.as_ref() else {
        return None;
    };
    let name = path.path.segments.last()?.ident.to_string();
    let known = ["engine", "sessions", "server_runtime", "client_runtime"];
    (call.args.is_empty() && known.contains(&name.as_str())).then(|| format!("{name}()"))
}

fn receiver_name(call: &ExprMethodCall) -> String {
    let receiver = match call.receiver.as_ref() {
        Expr::Path(p) => p.path.get_ident().map(ToString::to_string),
        // The core session a client handle wraps.
        field if field == &parse_quote!(self.session) => Some("self.session".to_string()),
        accessor => host_accessor(accessor),
    };
    format!("{}.{}", receiver.as_deref().unwrap_or("?"), call.method)
}

// Only inert conversions and field accessors are omitted. An unknown
// invocation in a closure, an early return, or a second dispatch is visible.
struct Body<'a> {
    getter: bool,
    tail: Option<&'a ExprMethodCall>,
    operations: Vec<String>,
}

impl<'ast> Visit<'ast> for Body<'ast> {
    fn visit_expr(&mut self, expr: &'ast Expr) {
        match expr {
            Expr::Async(body) => {
                self.operations.push(
                    if body.capture.is_some() {
                        "{"
                    } else {
                        "borrowed"
                    }
                    .into(),
                );
                visit::visit_expr(self, expr);
                self.operations.push("}".into());
                return;
            }
            Expr::Field(field) if self.getter => {
                if let syn::Member::Named(name) = &field.member {
                    self.operations.push(name.to_string());
                }
            }
            Expr::Await(_) => self.operations.push("await".into()),
            Expr::Return(_) => self.operations.push("return".into()),
            Expr::MethodCall(call) if !self.tail.is_some_and(|t| std::ptr::eq(t, call)) => {
                if call.method == "read_batch" && expr != &parse_quote!(state.read_batch(max)) {
                    self.operations.push("incorrect_batch_call".into());
                }
                match call.method.to_string().as_str() {
                    "clone" | "to_string" | "as_ref" | "to_vec" | "into" | "into_iter" | "map"
                    | "map_err" | "is_some_and" | "is_none_or" | "load" | "collect" | "min"
                    | "unwrap_or" | "unwrap_or_default" => {}
                    _ => self.operations.push(receiver_name(call)),
                }
            }
            Expr::Call(_) if host_accessor(expr).is_some() => {}
            Expr::Call(call) => {
                let name = match call.func.as_ref() {
                    Expr::Path(p) => p.path.segments.last().unwrap().ident.to_string(),
                    _ => "indirect".into(),
                };
                if name == "read_datagram_batch_for_session"
                    && expr != &parse_quote!(read_datagram_batch_for_session(sessions(), &id, max))
                {
                    self.operations.push("incorrect_batch_call".into());
                }
                match name.as_str() {
                    "Ok" | "Some" | "from" | "from_millis" | "get" => {}
                    "new" if *call.func == parse_quote!(AsyncOpGuard::new) => {
                        self.operations.push("guard".into())
                    }
                    _ => self.operations.push(name),
                }
            }
            Expr::Path(p)
                if p.path
                    .segments
                    .first()
                    .is_some_and(|s| s.ident == "AsyncOpKind" || s.ident == "StreamKind") =>
            {
                self.operations
                    .push(p.path.segments.last().unwrap().ident.to_string());
            }
            Expr::Path(p) if p.path.is_ident("kind") => self.operations.push("kind".into()),
            Expr::Lit(lit) => {
                if let syn::Lit::Str(s) = &lit.lit {
                    self.operations.push(s.value());
                }
            }
            _ => {}
        }
        visit::visit_expr(self, expr);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        // syn does not descend into macro token streams. Only this known
        // lifecycle select is allowed, so a hidden spawn is never ignored.
        let expected: syn::ExprMacro = parse_quote!(tokio::select! {
            _ = conn.draining() => {}
            _ = conn.closed() => {}
        });
        self.operations.push(
            if mac == &expected.mac {
                "draining_or_closed"
            } else {
                "unknown_macro"
            }
            .into(),
        );
    }
}

fn check(method: &ImplItemFn, contract: Contract, exported: bool) -> Result<(), String> {
    let (name, output, route, operations) = contract;
    let sig = &method.sig;
    let receiver: Option<syn::Receiver> = (name != "new").then(|| parse_quote!(&self));
    if sig.receiver() != receiver.as_ref() || sig.asyncness.is_some() {
        return Err("receiver or async signature".into());
    }
    let visibility: Visibility = if exported {
        parse_quote!(pub)
    } else {
        parse_quote!(pub(super))
    };
    if method.vis != visibility {
        return Err("visibility".into());
    }
    let promise = output.starts_with("Promise<").then_some(output);
    if annotation(method, exported)?.as_deref() != promise {
        return Err("Promise annotation".into());
    }
    let rust = if promise.is_some() { OBJECT } else { output };
    let expected = if rust.is_empty() {
        ReturnType::Default
    } else {
        syn::parse_str::<ReturnType>(&format!("-> {rust}")).unwrap()
    };
    if sig.output != expected {
        return Err("Rust output".into());
    }
    let tail = if route.is_empty() {
        None
    } else {
        let Some(Stmt::Expr(Expr::MethodCall(call), None)) = method.block.stmts.last() else {
            return Err("missing returned method call".into());
        };
        if receiver_name(call) != route {
            return Err("returned route".into());
        }
        if (route == "self.send_datagram_inner"
            && call != &parse_quote!(self.send_datagram_inner(env, data)))
            || (route == "self.send_datagram_batch_inner"
                && call != &parse_quote!(self.send_datagram_batch_inner(env, data, elapsed_ms)))
        {
            return Err("send argument forwarding".into());
        }
        if route == "self.read_datagram_batch_inner"
            && call != &parse_quote!(self.read_datagram_batch_inner(env, max))
        {
            return Err("batch limit forwarding".into());
        }
        if rust == OBJECT
            && route != "env.spawn_settled"
            && call.args.first() != Some(&parse_quote!(env))
        {
            return Err("environment forwarding".into());
        }
        if (route.starts_with("self.spawn_") || route == "env.spawn_settled")
            && !matches!(call.args.last(), Some(Expr::Async(_)))
        {
            return Err("missing direct future".into());
        }
        Some(call)
    };
    if name == "spawn_counted"
        && method.block
            != parse_quote!({
                let guard = AsyncOpGuard::new(&self.ops, kind);
                env.spawn_settled(UNSETTLED, async move {
                    let _guard = guard;
                    fut.await
                })
            })
    {
        return Err("counter guard lifetime".into());
    }
    let mut body = Body {
        getter: matches!(
            name,
            "id" | "peer_ip" | "peer_port" | "has_0rtt" | "handshake_confirmed"
        ),
        tail,
        operations: vec![],
    };
    body.visit_block(&method.block);
    let observed = body.operations.join(" ");
    if observed != operations {
        return Err(format!("body expected {operations:?}, got {observed:?}"));
    }
    check_forwarding(method, name)
}

#[derive(Default)]
struct Impls<'a>(Vec<&'a syn::ItemImpl>);
impl<'a> Visit<'a> for Impls<'a> {
    fn visit_item_impl(&mut self, item: &'a syn::ItemImpl) {
        self.0.push(item);
        visit::visit_item_impl(self, item);
    }
}

pub(super) fn inspect(
    source: &str,
    contracts: &[Contract],
    exported: bool,
    client: bool,
) -> Result<(), String> {
    let handle: Type = if client {
        parse_quote!(ClientSessionHandle)
    } else {
        parse_quote!(SessionHandle)
    };
    let mut seen = BTreeSet::new();
    let file = syn::parse_file(source).map_err(|e| e.to_string())?;
    let mut impls = Impls::default();
    impls.visit_file(&file);
    let wrap: syn::ItemImpl = parse_quote! {
        impl From<ClientSession> for ClientSessionHandle {
            fn from(session: ClientSession) -> Self {
                Self { session }
            }
        }
    };
    for block in impls.0 {
        if client && *block == wrap {
            continue;
        }
        if *block.self_ty != handle || block.trait_.is_some() {
            return Err("missing method or changed impl receiver".into());
        }
        if block.attrs.iter().any(|a| a.path().is_ident("napi")) != exported {
            return Err("impl napi attribute".into());
        }
        for item in &block.items {
            let syn::ImplItem::Fn(method) = item else {
                return Err("unclassified impl item".into());
            };
            let name = method.sig.ident.to_string();
            if client && !name.starts_with("read_datagram") && !name.starts_with("send_datagram") {
                continue;
            }
            let Some(contract) = contracts.iter().find(|c| c.0 == name) else {
                return Err(format!("unclassified method {name}"));
            };
            if !seen.insert(name.clone()) {
                return Err(format!("duplicate method {name}"));
            }
            check(method, *contract, exported).map_err(|e| format!("{name}: {e}"))?;
        }
    }
    if seen.len() != contracts.len() {
        return Err("missing method or changed impl receiver".into());
    }
    Ok(())
}

// Matching the final call alone would let a local binding replace max,
// a timeout, or the retry marker before the unchanged-looking call.
#[derive(Default)]
struct Forwarding {
    invalid: bool,
    timeout_bindings: usize,
    elapsed_bindings: usize,
}

impl<'ast> Visit<'ast> for Forwarding {
    fn visit_pat_ident(&mut self, pat: &'ast syn::PatIdent) {
        match pat.ident.to_string().as_str() {
            "max" | "refused" | "ms" | "timeout_ms" | "elapsed_ms" => self.invalid = true,
            "timeout" => self.timeout_bindings += 1,
            "elapsed" => self.elapsed_bindings += 1,
            _ => {}
        }
        visit::visit_pat_ident(self, pat);
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        if let syn::Pat::Ident(binding) = &local.pat {
            if binding.ident == "timeout" {
                // Checked whole, so its closure's `ms` is not a shadowed input.
                self.invalid |= Stmt::Local(local.clone())
                    != parse_quote!(let timeout=timeout_ms.map(|ms| std::time::Duration::from_millis(ms.into())););
                return self.visit_pat(&local.pat);
            }
            if binding.ident == "elapsed"
                && Stmt::Local(local.clone())
                    != parse_quote!(let elapsed=u64::from(elapsed_ms.unwrap_or(0));)
            {
                self.invalid = true;
            }
        }
        visit::visit_local(self, local);
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if let Expr::Path(path) = call.func.as_ref() {
            let expected: syn::ExprCall =
                match path
                    .path
                    .segments
                    .last()
                    .unwrap()
                    .ident
                    .to_string()
                    .as_str()
                {
                    "create_bidi_stream_for_session" => {
                        parse_quote!(create_bidi_stream_for_session(
                            sessions(),
                            &id,
                            OpenAttempt::First
                        ))
                    }
                    "create_uni_stream_for_session" => parse_quote!(create_uni_stream_for_session(
                        sessions(),
                        &id,
                        OpenAttempt::First
                    )),
                    "open_bidi_stream_within" => parse_quote!(open_bidi_stream_within(
                        sessions(),
                        id,
                        ms,
                        OpenAttempt::after(refused)
                    )),
                    "open_uni_stream_within" => parse_quote!(open_uni_stream_within(
                        sessions(),
                        id,
                        ms,
                        OpenAttempt::after(refused)
                    )),
                    "discard_datagram_for_session" => {
                        parse_quote!(discard_datagram_for_session(sessions(), &id, timeout))
                    }
                    "discard_datagrams_for_session" => {
                        parse_quote!(discard_datagrams_for_session(sessions(), &id, t))
                    }
                    "discard_bidi_streams_for_session" => {
                        parse_quote!(discard_bidi_streams_for_session(sessions(), &id, t))
                    }
                    "discard_uni_streams_for_session" => {
                        parse_quote!(discard_uni_streams_for_session(sessions(), &id, t))
                    }
                    "send_datagram_batch_for_session" => parse_quote!(
                        send_datagram_batch_for_session(sessions(), &id, prepared, elapsed, place)
                    ),
                    "op" => parse_quote!(op(id, timeout)),
                    _ => return visit::visit_expr_call(self, call),
                };
            self.invalid |= *call != expected;
        }
        visit::visit_expr_call(self, call)
    }

    fn visit_expr_method_call(&mut self, call: &'ast ExprMethodCall) {
        match call.method.to_string().as_str() {
            "send_datagram_batch_impl" => {
                self.invalid |=
                    call != &parse_quote!(self.send_datagram_batch_impl(env, data, elapsed_ms))
            }
            "discard_count_impl" => {
                self.invalid |= call.args.get(2) != Some(&parse_quote!(timeout_ms))
            }
            "saturating_sub" => self.invalid |= call.args.first() != Some(&parse_quote!(elapsed)),
            _ => {}
        }
        visit::visit_expr_method_call(self, call)
    }
}

fn check_forwarding(method: &ImplItemFn, name: &str) -> Result<(), String> {
    let mut forwarding = Forwarding::default();
    forwarding.visit_block(&method.block);
    let expects_timeout = matches!(name, "discard_datagram" | "discard_count_impl");
    let expects_elapsed = matches!(
        name,
        "send_datagram_batch_impl" | "send_datagram_batch_inner"
    );
    if forwarding.invalid
        || forwarding.timeout_bindings != usize::from(expects_timeout)
        || forwarding.elapsed_bindings != usize::from(expects_elapsed)
    {
        return Err("argument forwarding".into());
    }
    Ok(())
}
