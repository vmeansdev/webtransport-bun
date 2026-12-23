//! The C headers, generated from the declarations in `src`. The committed
//! files must be what this makes; `WT_UPDATE_HEADERS=1` rewrites them.

#![expect(clippy::unwrap_used, reason = "a generator that only runs as a test")]

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::{Attribute, Expr, Item, Lit, Meta, Token, Type};

struct Function {
    doc: Vec<String>,
    name: String,
    params: Vec<(String, Type)>,
    /// `None` for `wt_status`.
    returns: Option<Type>,
}

impl Parse for Function {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let doc = docs(&input.call(Attribute::parse_outer)?);
        input.parse::<Token![fn]>()?;
        let name = input.parse::<syn::Ident>()?.to_string();
        let list;
        syn::parenthesized!(list in input);
        let params = Punctuated::<syn::FnArg, Token![,]>::parse_terminated(&list)?;
        let params = params.into_iter().map(|param| match param {
            syn::FnArg::Typed(param) => match *param.pat {
                syn::Pat::Ident(name) => (name.ident.to_string(), *param.ty),
                _ => unreachable!("a plain name"),
            },
            syn::FnArg::Receiver(_) => unreachable!("no methods"),
        });
        let params = params.collect();
        let returns = match input.parse::<syn::ReturnType>()? {
            syn::ReturnType::Default => None,
            syn::ReturnType::Type(_, returns) => Some(*returns),
        };
        input.parse::<syn::Block>()?;
        Ok(Self {
            doc,
            name,
            params,
            returns,
        })
    }
}

struct Functions(Vec<Function>);

impl Parse for Functions {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let mut all = Vec::new();
        while !input.is_empty() {
            all.push(input.parse()?);
        }
        Ok(Self(all))
    }
}

struct Module {
    title: String,
    items: Vec<Item>,
    functions: Vec<Function>,
}

fn docs(attributes: &[Attribute]) -> Vec<String> {
    let line = |attribute: &Attribute| match &attribute.meta {
        Meta::NameValue(doc) if doc.path.is_ident("doc") => match &doc.value {
            Expr::Lit(text) => match &text.lit {
                Lit::Str(text) => Some(text.value().trim().to_owned()),
                _ => None,
            },
            _ => None,
        },
        _ => None,
    };
    attributes.iter().filter_map(line).collect()
}

fn module(path: &Path) -> Module {
    let source = std::fs::read_to_string(path).unwrap();
    let file = syn::parse_file(&source).unwrap();
    let mut functions = Vec::new();
    let mut items = Vec::new();
    for item in file.items {
        match item {
            Item::Macro(call) if call.mac.path.segments.last().unwrap().ident == "export" => {
                functions.extend(call.mac.parse_body::<Functions>().unwrap().0);
            }
            other => items.push(other),
        }
    }
    let title = docs(&file.attrs).join(" ").replace('`', "");
    Module {
        title,
        items,
        functions,
    }
}

fn sentence(text: &str) -> String {
    text.split_inclusive('.').next().unwrap().to_owned()
}

fn comment(out: &mut String, indent: &str, doc: &[String]) {
    match doc {
        [] => {}
        [one] if one.len() < 70 => writeln!(out, "{indent}/* {one} */").unwrap(),
        many => {
            for (at, line) in many.iter().enumerate() {
                let open = if at == 0 { "/*" } else { " *" };
                writeln!(out, "{}", format!("{indent}{open} {line}").trim_end()).unwrap();
            }
            writeln!(out, "{indent} */").unwrap();
        }
    }
}

/// A type's name and what is in its angle brackets.
fn named(ty: &Type) -> (String, Option<Type>) {
    let Type::Path(path) = ty else {
        unreachable!("not a named type: {ty:?}")
    };
    let last = path.path.segments.last().unwrap();
    let inner = match &last.arguments {
        syn::PathArguments::AngleBracketed(list) => list.args.iter().find_map(|a| match a {
            syn::GenericArgument::Type(inner) => Some(inner.clone()),
            _ => None,
        }),
        _ => None,
    };
    (last.ident.to_string(), inner)
}

fn scalar(name: &str) -> &str {
    match name {
        "u8" => "uint8_t",
        "u16" => "uint16_t",
        "u32" => "uint32_t",
        "u64" => "uint64_t",
        "i32" => "int32_t",
        "usize" => "size_t",
        "f64" => "double",
        "c_void" => "void",
        own if own.starts_with("wt_") || own == "bool" => own,
        other => unreachable!("no C name for {other}"),
    }
}

/// `declarator` is what follows the type: a name, or nothing.
fn declare(ty: &Type, declarator: &str, nullable: bool, counted: Option<&str>) -> String {
    let nullable = if nullable { "WT_NULLABLE " } else { "" };
    let counted = counted.map_or(String::new(), |by| format!("WT_COUNTED_BY({by}) "));
    let pointer = |constant: &str, to: &Type, notes: &str| {
        let to = declare(to, "", false, None);
        let to = to.trim_end();
        let star = if to.ends_with('*') { "*" } else { " *" };
        format!("{constant}{to}{star}{notes}{counted}{declarator}")
    };
    match ty {
        Type::Ptr(ptr) => {
            let constant = if ptr.mutability.is_none() {
                "const "
            } else {
                ""
            };
            pointer(constant, &ptr.elem, nullable)
        }
        Type::Reference(reference) => pointer("const ", &reference.elem, nullable),
        Type::Array(array) => {
            let Expr::Lit(len) = &array.len else {
                unreachable!("array lengths are literals")
            };
            let Lit::Int(len) = &len.lit else {
                unreachable!("array lengths are numbers")
            };
            let element = declare(&array.elem, "", false, None);
            // Long byte arrays are zero-terminated text.
            let text = element.trim_end() == "uint8_t" && len.base10_parse::<u32>().unwrap() > 32;
            let element = if text { "char" } else { element.trim_end() };
            format!("{element} {declarator}[{}]", len.base10_digits())
        }
        Type::Path(_) => match named(ty) {
            (name, Some(to)) if name == "Out" => pointer("", &to, nullable),
            (name, Some(inner)) if name == "Option" => match &inner {
                Type::Reference(to) => pointer("const ", &to.elem, "WT_NULLABLE "),
                owned => {
                    let (name, to) = named(owned);
                    assert_eq!(name, "Box");
                    pointer("", &to.unwrap(), "WT_OWNED WT_NULLABLE ")
                }
            },
            (name, _) => format!("{} {declarator}", scalar(&name)),
        },
        other => unreachable!("no C type for {other:?}"),
    }
}

fn is_pointer(ty: &Type) -> bool {
    match ty {
        Type::Ptr(_) => true,
        Type::Path(_) => matches!(named(ty).0.as_str(), "Out" | "Option"),
        _ => false,
    }
}

/// The parameter or field after a pointer that says how much is behind it.
fn count_of<'a>(pointer: &Type, next: Option<&'a (String, Type)>) -> Option<&'a str> {
    let (name, ty) = next?;
    let counts = ["len", "count", "capacity"]
        .iter()
        .any(|end| name == end || name.ends_with(&format!("_{end}")));
    let number = !is_pointer(ty) && matches!(ty, Type::Path(_)) && named(ty).0 == "usize";
    (matches!(pointer, Type::Ptr(_)) && counts && number).then_some(name.as_str())
}

/// What a caller may leave out: null, or a pointer with length 0.
fn may_be_null(name: &str, ty: &Type, counted: bool) -> bool {
    counted
        || matches!(
            name,
            "op" | "error"
                | "len"
                | "context"
                | "wake_context"
                | "statuses"
                | "trust"
                | "rule"
                | "options"
        )
        || matches!(ty, Type::Ptr(to) if matches!(&*to.elem, Type::Path(_)) && matches!(named(&to.elem).0.as_str(), "wt_client_config" | "wt_engine_config"))
}

fn function(out: &mut String, function: &Function) {
    comment(out, "", &function.doc);
    let returns = function.returns.as_ref().map(|ty| match ty {
        Type::Tuple(_) => "void ".to_owned(),
        ty => declare(ty, "", true, None),
    });
    let returns = returns.unwrap_or_else(|| "wt_status ".to_owned());
    let params = function.params.iter().enumerate().map(|(at, (name, ty))| {
        let count = count_of(ty, function.params.get(at + 1));
        let nullable = may_be_null(name, ty, count.is_some());
        let owned = declare(ty, "", false, None).contains("WT_OWNED");
        // The one pointer that is kept: the wake function's own.
        let escape = if is_pointer(ty) && !owned && name != "wake_context" {
            " WT_NOESCAPE"
        } else {
            ""
        };
        format!("{}{escape}", declare(ty, name, nullable, count))
    });
    let params: Vec<_> = params.collect();
    let params = if params.is_empty() {
        "void".to_owned()
    } else {
        params.join(",\n    ")
    };
    let gap = if params.contains('\n') { "\n    " } else { "" };
    writeln!(out, "WT_API {returns}{}({gap}{params});\n", function.name).unwrap();
}

fn constant(out: &mut String, item: &syn::ItemConst) {
    comment(out, "", &docs(&item.attrs));
    let source = match &*item.expr {
        Expr::Lit(value) => match &value.lit {
            Lit::Int(value) => value.base10_digits().to_owned(),
            other => unreachable!("not a number: {other:?}"),
        },
        Expr::Path(path) if path.path.segments.last().unwrap().ident == "MAX" => {
            "UINT64_MAX".to_owned()
        }
        Expr::Binary(_) => "(1u << 16)".to_owned(),
        other => unreachable!("not a constant this knows: {other:?}"),
    };
    let unsigned = named(&item.ty).0 == "u32" && !source.contains('(');
    let suffix = if unsigned { "u" } else { "" };
    writeln!(out, "#define {} {source}{suffix}", item.ident).unwrap();
}

fn structure(out: &mut String, item: &syn::ItemStruct) {
    comment(out, "", &docs(&item.attrs));
    let name = &item.ident;
    let is_c = item.attrs.iter().any(|a| a.path().is_ident("repr"));
    if !is_c {
        writeln!(out, "typedef struct {name} {name};\n").unwrap();
        return;
    }
    let fields: Vec<(String, Type)> = item
        .fields
        .iter()
        .map(|f| (f.ident.as_ref().unwrap().to_string(), f.ty.clone()))
        .collect();
    writeln!(out, "typedef struct {name} {{").unwrap();
    for (at, field) in item.fields.iter().enumerate() {
        comment(out, "    ", &docs(&field.attrs));
        let (name, ty) = &fields[at];
        // Whoever fills it in keeps what it points to alive.
        let lent = if matches!(ty, Type::Ptr(_)) {
            "WT_LENT "
        } else {
            ""
        };
        let line = declare(ty, &format!("{lent}{name}"), is_pointer(ty), None);
        writeln!(out, "    {line};").unwrap();
    }
    writeln!(out, "}} {name};\n").unwrap();
}

fn alias(out: &mut String, item: &syn::ItemType) {
    comment(out, "", &docs(&item.attrs));
    if let (name, Some(Type::BareFn(function))) = named(&item.ty) {
        assert_eq!(name, "Option");
        let params = function.inputs.iter().map(|input| {
            let name = input.name.as_ref().unwrap().0.to_string();
            declare(&input.ty, &name, true, None)
        });
        let params: Vec<_> = params.collect();
        writeln!(
            out,
            "typedef void (*WT_NULLABLE {})({});\n",
            item.ident,
            params.join(", ")
        )
        .unwrap();
        return;
    }
    let to = declare(&item.ty, "", false, None);
    writeln!(out, "typedef {}{};\n", to, item.ident).unwrap();
}

const PROLOGUE: &str = r#"#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

/*
 * Notes for Safe C (https://safe-c-project.github.io), which checks ownership,
 * bounds and null. They mean nothing to other compilers.
 */
#ifndef WT_OWNED
#ifdef __SAFE_C__
#include <safec.h>
#define WT_OWNED _Owned
#define WT_LENT _Unchecked
#define WT_NULLABLE _Nullable
#define WT_NOESCAPE _Noescape
#define WT_COUNTED_BY(n) __counted_by(n)
/* Moves an owned pointer out of a struct. */
#define WT_TAKE(place) _Take(place)
#else
#define WT_OWNED
#define WT_LENT
#define WT_NULLABLE
#define WT_NOESCAPE
#define WT_COUNTED_BY(n)
#define WT_TAKE(place) (place)
#endif
#endif

#ifndef WT_API
#if defined(_WIN32) && !defined(WT_STATIC)
#define WT_API __declspec(dllimport)
#else
#define WT_API extern
#endif
#endif
"#;

fn header(modules: &[Module], guard: &str, about: &str, prologue: &str) -> String {
    let mut out = String::from("/* Generated by crates/ffi/tests/header.rs. Do not edit. */\n");
    let about: Vec<_> = about.lines().map(str::to_owned).collect();
    comment(&mut out, "", &about);
    writeln!(out, "#ifndef {guard}\n#define {guard}\n\n{prologue}").unwrap();
    writeln!(out, "#ifdef __cplusplus\nextern \"C\" {{\n#endif\n").unwrap();
    let items = || modules.iter().flat_map(|module| &module.items);
    let public = |vis: &syn::Visibility| matches!(vis, syn::Visibility::Public(_));
    for item in items() {
        if let Item::Const(item) = item
            && public(&item.vis)
        {
            constant(&mut out, item);
        }
    }
    out.push('\n');
    // Numbers first, then structs once all they hold by value is known.
    let is_number = |item: &syn::ItemType| match &*item.ty {
        Type::Path(_) => !named(&item.ty).0.starts_with("wt_"),
        _ => true,
    };
    for item in items() {
        if let Item::Type(item) = item
            && public(&item.vis)
            && item.ident.to_string().starts_with("wt_")
            && is_number(item)
        {
            alias(&mut out, item);
        }
    }
    let structs = items().filter_map(|item| match item {
        Item::Struct(item) if public(&item.vis) => Some(item),
        _ => None,
    });
    let mut left: Vec<_> = structs.collect();
    while !left.is_empty() {
        let names: BTreeSet<_> = left.iter().map(|item| item.ident.to_string()).collect();
        let waits = |item: &syn::ItemStruct| {
            let opaque = !item.attrs.iter().any(|a| a.path().is_ident("repr"));
            !opaque
                && item.fields.iter().any(|field| {
                    let mut ty = field.ty.clone();
                    loop {
                        ty = match ty {
                            Type::Ptr(to) => *to.elem,
                            Type::Path(_) => match named(&ty) {
                                (_, Some(inner)) => inner,
                                (name, None) => return names.contains(&name),
                            },
                            _ => return false,
                        };
                    }
                })
        };
        let (later, now): (Vec<_>, Vec<_>) = left.iter().partition(|item| waits(item));
        assert!(!now.is_empty(), "structs that hold each other");
        for item in now {
            structure(&mut out, item);
        }
        left = later;
    }
    for item in items() {
        if let Item::Type(item) = item
            && public(&item.vis)
            && item.ident.to_string().starts_with("wt_")
            && !is_number(item)
        {
            alias(&mut out, item);
        }
    }
    for module in modules.iter().filter(|m| !m.functions.is_empty()) {
        writeln!(out, "/* ---- {} ---- */\n", sentence(&module.title)).unwrap();
        for one in &module.functions {
            function(&mut out, one);
        }
    }
    writeln!(
        out,
        "#ifdef __cplusplus\n}}\n#endif\n\n#endif /* {guard} */"
    )
    .unwrap();
    out
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

const STABLE: &[&str] = &[
    "lib",
    "fault",
    "engine",
    "log",
    "queue",
    "buffer",
    "config",
    "config/client",
    "config/engine",
    "config/server",
    "config/tls",
    "config/trust",
    "session",
    "datagram",
    "stream",
    "server",
    "request",
    "stats",
    "mirror",
    "vault",
];

const EXPERIMENTAL: &[&str] = &[
    "experimental/sink",
    "experimental/pacer",
    "experimental/reflector",
    "experimental/process",
];

fn check(file: &str, made: &str) {
    let path = root().join("include").join(file);
    if std::env::var_os("WT_UPDATE_HEADERS").is_some() {
        std::fs::write(&path, made).unwrap();
    }
    let committed = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        committed == made,
        "{file} is not current; run: WT_UPDATE_HEADERS=1 cargo test -p webtransport-ffi --test header"
    );
}

#[test]
fn the_headers_are_current() {
    let read = |names: &[&str]| -> Vec<Module> {
        let path = |name: &&str| root().join("src").join(format!("{name}.rs"));
        names.iter().map(|name| module(&path(name))).collect()
    };
    let about = "WebTransport over HTTP/3: the stable C interface.\n\
        \n\
        Every function may be called from any thread. Only wt_cq_wait blocks. Memory\n\
        passed in is read during the call and not kept. Results come through a\n\
        completion queue: each accepted operation completes exactly once.\n\
        docs/C_API.md explains the rules.";
    let made = header(&read(STABLE), "WEBTRANSPORT_H", about, PROLOGUE);
    check("webtransport.h", &made);
    let about = "WebTransport over HTTP/3: what may still change in a minor version.\n\
        The rules of webtransport.h hold here too.";
    let made = header(
        &read(EXPERIMENTAL),
        "WEBTRANSPORT_EXPERIMENTAL_H",
        about,
        "#include \"webtransport.h\"\n",
    );
    check("webtransport_experimental.h", &made);
}
