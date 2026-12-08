//! Mithaq 0.2 schema and application macros: `#[mithaq::store]`, `#[mithaq::kind]`,
//! and `mithaq::app!`.
//!
//! Zero generated identifiers start with `__`, keeping compiler diagnostics clean.

use proc_macro::TokenStream;
use proc_macro2::TokenStream as TS;
use quote::{format_ident, quote, quote_spanned, ToTokens};
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{bracketed, Expr, Fields, GenericArgument, Ident, ItemStruct, Path, PathArguments, Token, Type, Visibility};

use crate::util::{arg, args, check_args, snake};
use crate::deed::lower_expr;

// ---------------------------------------------------------------------------
// #[mithaq::store(keeper = postgres)]
// ---------------------------------------------------------------------------

/// The store properties `#[store(..)]` takes on an outside store, as `Promises` fields.
const PROMISES: [&str; 6] = ["once_per_key", "readable", "written_once", "honours_deadline", "cancel_wins", "version_match"];

/// The keepers that are a database: their store is the arena `Records` unless named otherwise.
/// Any other keeper is an outside store, its arena the type's name.
const DATABASES: [&str; 3] = ["postgres", "memory", "sqlite"];

pub fn store(attr: TokenStream, item: TokenStream) -> TokenStream {
    let attr_ts: TS = attr.into();
    let item_ts: TS = item.into();
    if let Err(e) = check_args(&attr_ts, "store", &["keeper", "arena", "once_per_key", "readable", "written_once", "honours_deadline", "cancel_wins", "version_match"]) {
        return e.to_compile_error().into();
    }
    let s: ItemStruct = match syn::parse2(item_ts) {
        Ok(s) => s,
        Err(e) => return e.to_compile_error().into(),
    };
    let parsed = args(attr_ts);
    let keeper_name = match arg(&parsed, "keeper") {
        None => "postgres".to_string(),
        Some(ts) => match syn::parse2::<Ident>(ts) {
            Ok(k) => k.to_string(),
            Err(_) => {
                return syn::Error::new_spanned(&s.ident, "#[store(keeper = ..)]: the keeper is a name, such as `postgres`, `memory` or `sqlite`")
                    .to_compile_error()
                    .into();
            }
        },
    };
    let keeper = match keeper_name.as_str() {
        "postgres" => quote!(::mithaq::KeeperKind::Postgres),
        "memory" => quote!(::mithaq::KeeperKind::Memory),
        n => quote!(::mithaq::KeeperKind::Custom(#n)),
    };
    let database = DATABASES.contains(&keeper_name.as_str());
    let name = &s.ident;
    let promised: Vec<&str> = PROMISES.iter().copied().filter(|p| parsed.iter().any(|(n, v)| n == p && v.is_empty())).collect();
    if database && !promised.is_empty() {
        let msg = format!("#[store(keeper = {keeper_name}, {})]: store properties are declared on an outside store; a database's offer is its adapter's", promised.join(", "));
        return syn::Error::new_spanned(&s.ident, msg).to_compile_error().into();
    }
    let arena_name: String = match arg(&parsed, "arena") {
        None if database => "Records".to_string(),
        None => name.to_string(),
        Some(ts) => match syn::parse2::<syn::LitStr>(ts) {
            Ok(lit) => lit.value(),
            Err(e) => return e.to_compile_error().into(),
        },
    };
    let outside = if database {
        quote!()
    } else {
        let flags = PROMISES.iter().map(|p| {
            let f = format_ident!("{}", p);
            let on = promised.contains(p);
            quote!(#f: #on)
        });
        quote! {
            const OUTSIDE: ::core::option::Option<::mithaq::Outside> =
                ::core::option::Option::Some(::mithaq::Outside { keeper: #keeper_name, promises: ::mithaq::Promises { #(#flags),* } });
        }
    };
    // the bounds an effect's plan asks of its store (`keep_asking` needs `OncePerKey`, ..)
    let bounds = [("once_per_key", "OncePerKey"), ("honours_deadline", "HonoursDeadline"), ("cancel_wins", "CancelWins")]
        .iter()
        .filter(|(p, _)| promised.contains(p))
        .map(|(_, t)| {
            let t = format_ident!("{}", t);
            quote!(impl ::mithaq::hooks::#t for #name {})
        })
        // a store that can still tell after a deadline whether a step was made (`give_up_after`)
        .chain((promised.contains(&"once_per_key") || promised.contains(&"readable")).then(|| quote!(impl ::mithaq::hooks::TellsAfterDeadline for #name {})));
    quote! {
        #s
        impl ::mithaq::Arena for #name {
            const NAME: &'static str = #arena_name;
            #outside
        }
        impl ::mithaq::StoreDef for #name {
            const KEEPER: ::mithaq::KeeperKind = #keeper;
        }
        #(#bounds)*
    }
    .into()
}

// ---------------------------------------------------------------------------
// #[mithaq::kind(in = Store, stored_as = "table", ids = ..)]
// ---------------------------------------------------------------------------

struct V2Field {
    attrs: Vec<syn::Attribute>,
    vis: Visibility,
    ident: Ident,
    ty: Type,
    key: bool,
    unique: bool,
    references: Vec<RefAttr>,
    owner: bool,
    group: bool,
}

struct RefAttr {
    to: Path,
    mode: RefAttrMode,
}

enum RefAttrMode {
    Plain,
    Enforced { deferred: bool },
    MayBeGone,
}

struct UniqueAttr {
    fields: Vec<Ident>,
    expr: Option<(Path, Ident)>,
    when: Option<Expr>,
}

struct IndexAttr {
    fields: Vec<Ident>,
}

struct CheckAttr {
    expr: Expr,
    refuses_path: Path,
    refuses_variant: String,
    name: Option<String>,
}

fn unwrap_option(ty: &Type) -> Option<Type> {
    let Type::Path(p) = ty else { return None };
    let seg = p.path.segments.last()?;
    if seg.ident != "Option" {
        return None;
    }
    let PathArguments::AngleBracketed(ab) = &seg.arguments else { return None };
    match ab.args.first()? {
        GenericArgument::Type(inner) => Some(inner.clone()),
        _ => None,
    }
}

fn parse_reference_attr(a: &syn::Attribute) -> syn::Result<RefAttr> {
    let ts: TS = a.parse_args()?;
    let mut to: Option<Path> = None;
    let mut enforced = false;
    let mut deferred = false;
    let mut may_be_gone = false;

    let parser = |input: ParseStream| -> syn::Result<()> {
        while !input.is_empty() {
            let key: Ident = input.parse()?;
            match key.to_string().as_str() {
                "to" => {
                    let _: Token![=] = input.parse()?;
                    to = Some(input.parse()?);
                }
                "enforced" => enforced = true,
                "deferred" => deferred = true,
                "may_be_gone" => may_be_gone = true,
                other => {
                    return Err(syn::Error::new_spanned(
                        &key,
                        format!("#[reference(..)]: unknown option `{other}` (expected `to = Kind`, `enforced`, `deferred`, or `may_be_gone`)"),
                    ));
                }
            }
            if input.peek(Token![,]) {
                let _: Token![,] = input.parse()?;
            }
        }
        Ok(())
    };
    syn::parse::Parser::parse2(parser, ts)?;
    let Some(to) = to else {
        return Err(syn::Error::new_spanned(a, "#[reference(to = Kind)]: missing `to = Kind`"));
    };
    if enforced && may_be_gone {
        return Err(syn::Error::new_spanned(a, "#[reference(..)]: cannot specify both `enforced` and `may_be_gone`"));
    }
    if deferred && !enforced {
        return Err(syn::Error::new_spanned(a, "#[reference(..)]: `deferred` requires `enforced`"));
    }
    let mode = if enforced {
        RefAttrMode::Enforced { deferred }
    } else if may_be_gone {
        RefAttrMode::MayBeGone
    } else {
        RefAttrMode::Plain
    };
    Ok(RefAttr { to, mode })
}

struct StructRefAttr {
    cols: Vec<Ident>,
    to: Path,
    target_cols: Option<Vec<Ident>>,
    mode: RefAttrMode,
}

fn parse_struct_reference_attr(a: &syn::Attribute) -> syn::Result<StructRefAttr> {
    let ts: TS = a.parse_args()?;
    let mut cols: Option<Vec<Ident>> = None;
    let mut to: Option<Path> = None;
    let mut target_cols: Option<Vec<Ident>> = None;
    let mut enforced = false;
    let mut deferred = false;
    let mut may_be_gone = false;

    let parser = |input: ParseStream| -> syn::Result<()> {
        while !input.is_empty() {
            let key: Ident = input.parse()?;
            match key.to_string().as_str() {
                "cols" => {
                    let _: Token![=] = input.parse()?;
                    let content;
                    syn::parenthesized!(content in input);
                    let list: Punctuated<Ident, Token![,]> = Punctuated::parse_terminated(&content)?;
                    let v: Vec<Ident> = list.into_iter().collect();
                    if v.is_empty() {
                        return Err(syn::Error::new_spanned(&key, "#[reference(cols = (..))]: expected at least one field"));
                    }
                    cols = Some(v);
                }
                "to" => {
                    let _: Token![=] = input.parse()?;
                    to = Some(input.parse()?);
                    if input.peek(syn::token::Paren) {
                        let content;
                        syn::parenthesized!(content in input);
                        let list: Punctuated<Ident, Token![,]> = Punctuated::parse_terminated(&content)?;
                        let v: Vec<Ident> = list.into_iter().collect();
                        if v.is_empty() {
                            return Err(syn::Error::new_spanned(&key, "#[reference(to = Target(..))]: expected at least one target column"));
                        }
                        target_cols = Some(v);
                    }
                }
                "enforced" => enforced = true,
                "deferred" => deferred = true,
                "may_be_gone" => may_be_gone = true,
                other => {
                    return Err(syn::Error::new_spanned(
                        &key,
                        format!("#[reference(..)]: unknown option `{other}` (expected `cols = (a, b)`, `to = Kind` or `to = Kind(x, y)`, `enforced`, `deferred`, or `may_be_gone`)"),
                    ));
                }
            }
            if input.peek(Token![,]) {
                let _: Token![,] = input.parse()?;
            }
        }
        Ok(())
    };
    syn::parse::Parser::parse2(parser, ts)?;
    let Some(cols) = cols else {
        return Err(syn::Error::new_spanned(a, "struct-level #[reference(..)]: missing `cols = (a, b)`"));
    };
    let Some(to) = to else {
        return Err(syn::Error::new_spanned(a, "struct-level #[reference(..)]: missing `to = Kind`"));
    };
    if let Some(ref tc) = target_cols {
        if tc.len() != cols.len() {
            return Err(syn::Error::new_spanned(
                a,
                format!("#[reference(..)]: `cols` has {} fields but `to` specifies {} target columns", cols.len(), tc.len()),
            ));
        }
    }
    if enforced && may_be_gone {
        return Err(syn::Error::new_spanned(a, "#[reference(..)]: cannot specify both `enforced` and `may_be_gone`"));
    }
    if deferred && !enforced {
        return Err(syn::Error::new_spanned(a, "#[reference(..)]: `deferred` requires `enforced`"));
    }
    let mode = if enforced {
        RefAttrMode::Enforced { deferred }
    } else if may_be_gone {
        RefAttrMode::MayBeGone
    } else {
        RefAttrMode::Plain
    };
    Ok(StructRefAttr { cols, to, target_cols, mode })
}

fn expr_to_sql_pred(e: &Expr) -> String {
    match e {
        Expr::Paren(p) => format!("({})", expr_to_sql_pred(&p.expr)),
        Expr::Group(g) => expr_to_sql_pred(&g.expr),
        Expr::Binary(b) => {
            let l = expr_to_sql_pred(&b.left);
            let r = expr_to_sql_pred(&b.right);
            match b.op {
                syn::BinOp::And(_) => format!("({l} AND {r})"),
                syn::BinOp::Or(_) => format!("({l} OR {r})"),
                syn::BinOp::Eq(_) => format!("({l} = {r})"),
                syn::BinOp::Ne(_) => format!("({l} <> {r})"),
                syn::BinOp::Lt(_) => format!("({l} < {r})"),
                syn::BinOp::Le(_) => format!("({l} <= {r})"),
                syn::BinOp::Gt(_) => format!("({l} > {r})"),
                syn::BinOp::Ge(_) => format!("({l} >= {r})"),
                _ => e.to_token_stream().to_string(),
            }
        }
        Expr::Unary(u) if matches!(u.op, syn::UnOp::Not(_)) => {
            format!("(NOT {})", expr_to_sql_pred(&u.expr))
        }
        Expr::MethodCall(m) if m.args.is_empty() => {
            let recv = expr_to_sql_pred(&m.receiver);
            match m.method.to_string().as_str() {
                "is_none" => format!("({recv} IS NULL)"),
                "is_some" => format!("({recv} IS NOT NULL)"),
                _ => e.to_token_stream().to_string(),
            }
        }
        Expr::Path(p) => {
            if p.path.segments.len() >= 2 {
                // Finite enum variant `Status::Open` -> `'open'`
                let variant = p.path.segments.last().unwrap().ident.to_string();
                format!("'{}'", snake(&variant))
            } else {
                p.path.segments[0].ident.to_string()
            }
        }
        Expr::Lit(l) => match &l.lit {
            syn::Lit::Str(s) => format!("'{}'", s.value().replace('\'', "''")),
            syn::Lit::Bool(b) => if b.value { "true".into() } else { "false".into() },
            syn::Lit::Int(i) => i.to_string(),
            _ => e.to_token_stream().to_string(),
        },
        _ => e.to_token_stream().to_string(),
    }
}

fn parse_struct_unique(a: &syn::Attribute) -> syn::Result<UniqueAttr> {
    let ts: TS = a.parse_args()?;
    let parser = |input: ParseStream| -> syn::Result<UniqueAttr> {
        let mut fields = Vec::new();
        let mut expr: Option<(Path, Ident)> = None;
        let mut when: Option<Expr> = None;
        while !input.is_empty() {
            if input.peek(Ident) && input.peek2(Token![=]) {
                let key: Ident = input.parse()?;
                let _: Token![=] = input.parse()?;
                match key.to_string().as_str() {
                    "by" => {
                        let call: syn::ExprCall = input.parse().map_err(|_| {
                            syn::Error::new_spanned(&key, "#[unique(by = fn_name(field))] expects a call `fn_name(field)`")
                        })?;
                        let Expr::Path(func_path) = &*call.func else {
                            return Err(syn::Error::new_spanned(&call.func, "#[unique(by = fn_name(field))] expects a function path"));
                        };
                        if call.args.len() != 1 {
                            return Err(syn::Error::new_spanned(&call.args, "#[unique(by = fn_name(field))] expects exactly one field argument"));
                        }
                        let Expr::Path(arg_path) = &call.args[0] else {
                            return Err(syn::Error::new_spanned(&call.args[0], "#[unique(by = fn_name(field))] expects a field identifier"));
                        };
                        let Some(field_ident) = arg_path.path.get_ident() else {
                            return Err(syn::Error::new_spanned(arg_path, "#[unique(by = fn_name(field))] expects a field identifier"));
                        };
                        expr = Some((func_path.path.clone(), field_ident.clone()));
                    }
                    "when" => {
                        when = Some(input.parse()?);
                    }
                    other => {
                        return Err(syn::Error::new_spanned(&key, format!("#[unique(..)]: unknown option `{other}` (expected field names, `by = fn(field)`, or `when = cond`)")));
                    }
                }
            } else {
                fields.push(input.parse::<Ident>()?);
            }
            if input.peek(Token![,]) {
                let _: Token![,] = input.parse()?;
            }
        }
        if fields.is_empty() && expr.is_none() && when.is_none() {
            return Err(syn::Error::new_spanned(
                a,
                "#[unique(..)] requires at least one field, `by = fn_name(field)`, or `when = cond`",
            ));
        }
        Ok(UniqueAttr { fields, expr, when })
    };
    syn::parse::Parser::parse2(parser, ts)
}

fn parse_struct_index(a: &syn::Attribute) -> syn::Result<IndexAttr> {
    let fields: Punctuated<Ident, Token![,]> = a.parse_args_with(Punctuated::parse_terminated)?;
    let fields: Vec<Ident> = fields.into_iter().collect();
    if fields.is_empty() {
        return Err(syn::Error::new_spanned(a, "#[index(..)] requires at least one field name"));
    }
    Ok(IndexAttr { fields })
}

fn parse_struct_check(a: &syn::Attribute) -> syn::Result<CheckAttr> {
    let ts: TS = a.parse_args()?;
    let parser = |input: ParseStream| -> syn::Result<CheckAttr> {
        let expr: Expr = input.parse()?;
        let _: Token![,] = input.parse()?;
        let mut refuses_path: Option<Path> = None;
        let mut name: Option<String> = None;
        while !input.is_empty() {
            let key: Ident = input.parse()?;
            let _: Token![=] = input.parse()?;
            match key.to_string().as_str() {
                "refuses" => {
                    refuses_path = Some(input.parse()?);
                }
                "name" => {
                    let lit: syn::LitStr = input.parse()?;
                    name = Some(lit.value());
                }
                other => {
                    return Err(syn::Error::new_spanned(
                        &key,
                        format!("#[check(..)]: unknown option `{other}` (expected `refuses = Refuse::Variant` or `name = \"..\"`)"),
                    ));
                }
            }
            if input.peek(Token![,]) {
                let _: Token![,] = input.parse()?;
            }
        }
        let Some(refuses_path) = refuses_path else {
            return Err(syn::Error::new_spanned(a, "#[check(expr, refuses = Refuse::Variant)]: missing `refuses`"));
        };
        if refuses_path.segments.len() < 2 {
            return Err(syn::Error::new_spanned(
                &refuses_path,
                "#[check(.., refuses = Refuse::Variant)] expects `Enum::Variant`",
            ));
        }
        let refuses_variant = refuses_path.segments.last().unwrap().ident.to_string();
        Ok(CheckAttr { expr, refuses_path, refuses_variant, name })
    };
    syn::parse::Parser::parse2(parser, ts)
}

fn parse_v2_fields(s: &ItemStruct) -> syn::Result<Vec<V2Field>> {
    let Fields::Named(named) = &s.fields else {
        return Err(syn::Error::new_spanned(s, "#[mithaq::kind] requires a struct with named fields"));
    };
    named
        .named
        .iter()
        .map(|f| {
            let key = f.attrs.iter().any(|a| a.path().is_ident("key"));
            let unique = f.attrs.iter().any(|a| a.path().is_ident("unique"));
            let owner = f.attrs.iter().any(|a| a.path().is_ident("owner"));
            let group = f.attrs.iter().any(|a| a.path().is_ident("group"));
            let mut references = Vec::new();
            for a in f.attrs.iter().filter(|a| a.path().is_ident("reference")) {
                references.push(parse_reference_attr(a)?);
            }
            let own = ["key", "unique", "reference", "owner", "group"];
            let attrs = f
                .attrs
                .iter()
                .filter(|a| !own.iter().any(|o| a.path().is_ident(o)))
                .cloned()
                .collect();
            Ok(V2Field {
                attrs,
                vis: f.vis.clone(),
                ident: f.ident.clone().unwrap(),
                ty: f.ty.clone(),
                key,
                unique,
                references,
                owner,
                group,
            })
        })
        .collect()
}

pub fn kind(attr: TokenStream, item: TokenStream) -> TokenStream {
    let attr_ts: TS = attr.into();
    let item_ts: TS = item.into();
    if let Err(e) = check_args(&attr_ts, "kind", &["in", "stored_as", "ids"]) {
        return e.to_compile_error().into();
    }
    let s: ItemStruct = match syn::parse2(item_ts) {
        Ok(s) => s,
        Err(e) => return e.to_compile_error().into(),
    };
    if !s.generics.params.is_empty() {
        return syn::Error::new_spanned(&s.generics, "#[mithaq::kind] does not support generic structs")
            .to_compile_error()
            .into();
    }

    let parsed = args(attr_ts);
    let Some(store_ty) = arg(&parsed, "in") else {
        return syn::Error::new_spanned(&s.ident, "#[mithaq::kind(in = Store, ..)]: missing `in = Store`")
            .to_compile_error()
            .into();
    };
    let name = &s.ident;
    let vis = &s.vis;
    let name_str = name.to_string();
    let stored_as: String = match arg(&parsed, "stored_as") {
        None => snake(&name_str),
        Some(ts) => match syn::parse2::<syn::LitStr>(ts) {
            Ok(lit) => lit.value(),
            Err(e) => return e.to_compile_error().into(),
        },
    };

    // Parse struct-level Mithaq attributes and strip them from the plain struct.
    let mut struct_uniques = Vec::new();
    let mut struct_indexes = Vec::new();
    let mut struct_checks = Vec::new();
    let mut struct_refs = Vec::new();
    let mut plain_struct_attrs = Vec::new();
    for a in &s.attrs {
        if a.path().is_ident("unique") {
            match parse_struct_unique(a) {
                Ok(u) => struct_uniques.push(u),
                Err(e) => return e.to_compile_error().into(),
            }
        } else if a.path().is_ident("index") {
            match parse_struct_index(a) {
                Ok(ix) => struct_indexes.push(ix),
                Err(e) => return e.to_compile_error().into(),
            }
        } else if a.path().is_ident("check") {
            match parse_struct_check(a) {
                Ok(c) => struct_checks.push(c),
                Err(e) => return e.to_compile_error().into(),
            }
        } else if a.path().is_ident("reference") {
            match parse_struct_reference_attr(a) {
                Ok(r) => struct_refs.push(r),
                Err(e) => return e.to_compile_error().into(),
            }
        } else {
            plain_struct_attrs.push(a.clone());
        }
    }

    let fs = match parse_v2_fields(&s) {
        Ok(fs) => fs,
        Err(e) => return e.to_compile_error().into(),
    };
    let keys: Vec<&V2Field> = fs.iter().filter(|f| f.key).collect();
    if keys.is_empty() {
        return syn::Error::new_spanned(&s.ident, "#[mithaq::kind]: mark at least one field with `#[key]`")
            .to_compile_error()
            .into();
    }

    // Parse `ids = fresh | natural | store | counter(K::f)`
    let mut id_check = quote!();
    let ids_const = match arg(&parsed, "ids").map(|t| (t.span(), t.to_string())) {
        None => quote!(),
        Some((span, v)) => {
            let variant = match v.as_str() {
                "fresh" => {
                    if keys.len() != 1 {
                        return syn::Error::new(
                            span,
                            "`ids = fresh` requires a single `#[key]` field marked `#[stored(fresh)]`",
                        )
                        .to_compile_error()
                        .into();
                    }
                    let key_ty = &keys[0].ty;
                    let key_span = key_ty.span();
                    id_check = quote_spanned! {key_span=>
                        const _: () = {
                            fn require_fresh_id<T: ::mithaq::FreshId>() {}
                            let _ = require_fresh_id::<#key_ty>;
                        };
                    };
                    quote!(CallerSupplied)
                }
                "natural" => quote!(Derived),
                "store" => quote!(Generated),
                _ if v.starts_with("counter") => {
                    let two = v
                        .trim_start_matches("counter")
                        .trim()
                        .strip_prefix('(')
                        .and_then(|r| r.strip_suffix(')'))
                        .and_then(|r| {
                            let (k, f) = r.split_once("::").or_else(|| r.split_once(','))?;
                            let (k, f) = (k.trim(), f.trim());
                            (!k.is_empty() && !f.is_empty() && !f.contains(',')).then_some((k, f))
                        });
                    let Some((k, f)) = two.filter(|(k, f)| {
                        syn::parse_str::<Ident>(k).is_ok() && syn::parse_str::<Ident>(f).is_ok()
                    }) else {
                        return syn::Error::new(
                            span,
                            format!("#[kind(ids = {v})]: counter takes `counter(Kind::field)`"),
                        )
                        .to_compile_error()
                        .into();
                    };
                    let (k_id, f_id) = (format_ident!("{}", k), format_ident!("{}", f));
                    id_check = quote!(const _: () = { let _ = #k_id::#f_id; };);
                    let (k_lit, f_lit) = (syn::LitStr::new(k, span), syn::LitStr::new(f, span));
                    quote!(Counter { kind: #k_lit, field: #f_lit })
                }
                _ => {
                    return syn::Error::new(
                        span,
                        format!("#[kind(ids = {v})]: ids must be `fresh`, `natural`, `store`, or `counter(Kind::field)`"),
                    )
                    .to_compile_error()
                    .into();
                }
            };
            quote!(const IDS: ::core::option::Option<::mithaq::support::Ids> = ::core::option::Option::Some(::mithaq::support::Ids::#variant);)
        }
    };

    // Validate owner / group attributes.
    let owners: Vec<&V2Field> = fs.iter().filter(|f| f.owner).collect();
    if owners.len() > 1 {
        return syn::Error::new_spanned(&owners[1].ident, "#[mithaq::kind]: at most one field may be marked `#[owner]`")
            .to_compile_error()
            .into();
    }
    if let Some(o) = owners.first() {
        if unwrap_option(&o.ty).is_some() {
            return syn::Error::new_spanned(&o.ty, "`#[owner]` field cannot be `Option<..>`")
                .to_compile_error()
                .into();
        }
    }

    // Plain user struct (kept untouched with plain Rust field types!).
    let plain_fields = fs.iter().map(|f| {
        let (a, v, i, t) = (&f.attrs, &f.vis, &f.ident, &f.ty);
        quote!(#(#a)* #v #i: #t)
    });
    let plain_struct = quote! {
        #(#plain_struct_attrs)*
        #vis struct #name {
            #(#plain_fields),*
        }
    };

    // Compile-time reference key-type checks.
    let mut ref_type_checks = Vec::new();
    for f in &fs {
        let unwrapped_ty = unwrap_option(&f.ty).unwrap_or_else(|| f.ty.clone());
        let ty_span = f.ty.span();
        for r in &f.references {
            let to = &r.to;
            ref_type_checks.push(quote_spanned! {ty_span=>
                const _: () = {
                    fn check_reference<Target: ::mithaq::ReferenceTarget<Found>, Found>() {}
                    let _ = check_reference::<#to, #unwrapped_ty>;
                };
            });
        }
    }

    // KindKey and ReferenceTarget impls.
    let key_type_ts = if keys.len() == 1 {
        let kt = &keys[0].ty;
        quote!(#kt)
    } else {
        let kts = keys.iter().map(|k| &k.ty);
        quote!((#(#kts),*))
    };

    // <Kind>Fields (Copy) and <Kind>Rec(RecRef, <Kind>Fields) with Deref.
    let fields_ty = format_ident!("{}Fields", name);
    let rec_ty = format_ident!("{}Rec", name);
    let fields_struct_members = fs.iter().map(|f| {
        let (i, t) = (&f.ident, &f.ty);
        quote!(pub #i: ::mithaq::Val<#t>)
    });
    let fields_from_ref = fs.iter().map(|f| {
        let (i, l) = (&f.ident, f.ident.to_string());
        quote!(#i: ::mithaq::Val::from_expr(r.field(#l)))
    });

    // Key constructor: `K::key(...) -> ByKey<K>`.
    let key_fn = if keys.len() == 1 {
        let kt = &keys[0].ty;
        let kl = keys[0].ident.to_string();
        quote! {
            /// Lookup descriptor for one record by its primary key.
            pub fn key(id: impl ::mithaq::IntoVal<#kt>) -> ::mithaq::Query<#name, ::mithaq::One> {
                ::mithaq::Query::key(::std::vec![(
                    #kl.to_string(),
                    ::mithaq::IntoVal::into_val(id).to_expr(),
                )])
            }
        }
    } else {
        let k_params = keys.iter().map(|f| {
            let fi = &f.ident;
            let kt = &f.ty;
            quote!(#fi: impl ::mithaq::IntoVal<#kt>)
        });
        let multi_parts = keys.iter().map(|f| {
            let fi = &f.ident;
            let kl = fi.to_string();
            quote!((#kl.to_string(), ::mithaq::IntoVal::into_val(#fi).to_expr()))
        });
        let k_generics: Vec<Ident> = (0..keys.len()).map(|i| format_ident!("K{}", i)).collect();
        let k_bounds = keys.iter().zip(&k_generics).map(|(f, g)| {
            let kt = &f.ty;
            quote!(#g: ::mithaq::IntoVal<#kt>)
        });
        let tuple_parts = keys.iter().enumerate().map(|(i, f)| {
            let kl = f.ident.to_string();
            let idx = syn::Index::from(i);
            quote!((#kl.to_string(), ::mithaq::IntoVal::into_val(id.#idx).to_expr()))
        });
        quote! {
            /// Lookup descriptor for one record by its composite primary key.
            pub fn key(#(#k_params),*) -> ::mithaq::Query<#name, ::mithaq::One> {
                ::mithaq::Query::key(::std::vec![#(#multi_parts),*])
            }
            /// Lookup descriptor for one record by a tuple of its composite primary key fields.
            pub fn key_tuple<#(#k_bounds),*>(id: (#(#k_generics),*)) -> ::mithaq::Query<#name, ::mithaq::One> {
                ::mithaq::Query::key(::std::vec![#(#tuple_parts),*])
            }
        }
    };

    // IntoKey impls for plain key types (single or composite) and Rec handles.
    let into_key_impls = if keys.len() == 1 {
        let kt = &keys[0].ty;
        let kl = keys[0].ident.to_string();
        quote! {
            impl ::mithaq::support::IntoKey<#name> for #kt {
                fn key(self) -> ::std::vec::Vec<(::std::string::String, ::mithaq::support::Expr)> {
                    ::std::vec![(#kl.to_string(), ::mithaq::support::Expr::Lit(::mithaq::Stored::to_value(&self)))]
                }
            }
            impl ::mithaq::support::IntoKey<#name> for &#kt {
                fn key(self) -> ::std::vec::Vec<(::std::string::String, ::mithaq::support::Expr)> {
                    ::std::vec![(#kl.to_string(), ::mithaq::support::Expr::Lit(::mithaq::Stored::to_value(self)))]
                }
            }
        }
    } else {
        let plain_tys: Vec<&Type> = keys.iter().map(|k| &k.ty).collect();
        let plain_parts = keys.iter().enumerate().map(|(i, f)| {
            let kl = f.ident.to_string();
            let idx = syn::Index::from(i);
            quote!((#kl.to_string(), ::mithaq::support::Expr::Lit(::mithaq::Stored::to_value(&self.#idx))))
        });
        let val_tys: Vec<TS> = keys.iter().map(|k| { let t = &k.ty; quote!(::mithaq::Val<#t>) }).collect();
        let val_parts = keys.iter().enumerate().map(|(i, f)| {
            let kl = f.ident.to_string();
            let idx = syn::Index::from(i);
            quote!((#kl.to_string(), self.#idx.to_expr()))
        });
        quote! {
            impl ::mithaq::support::IntoKey<#name> for (#(#plain_tys),*) {
                fn key(self) -> ::std::vec::Vec<(::std::string::String, ::mithaq::support::Expr)> {
                    ::std::vec![#(#plain_parts),*]
                }
            }
            impl ::mithaq::support::IntoKey<#name> for (#(#val_tys),*) {
                fn key(self) -> ::std::vec::Vec<(::std::string::String, ::mithaq::support::Expr)> {
                    ::std::vec![#(#val_parts),*]
                }
            }
        }
    };

    // Unique metadata + generated `by_<unique>` helpers.
    let mut unique_schema_entries = Vec::new();
    let mut unique_methods = Vec::new();
    let mut seen_unique_methods = std::collections::HashSet::new();

    for f in fs.iter().filter(|f| f.unique) {
        let fi = &f.ident;
        let fl = fi.to_string();
        let ft = &f.ty;
        let inner_opt = unwrap_option(ft);
        let nullable = inner_opt.is_some();
        unique_schema_entries.push(quote! {
            ::mithaq::UniqueSchema {
                fields: &[#fl],
                expr: ::core::option::Option::None,
                when: ::core::option::Option::None,
                offer_cols: &[#fl],
                nullable: #nullable,
            }
        });
        let mname = format_ident!("by_{}", fi);
        if seen_unique_methods.insert(mname.to_string()) {
            if let Some(inner_ty) = inner_opt {
                unique_methods.push(quote! {
                    /// Lookup descriptor matching the nullable unique field `#fl`.
                    #[track_caller]
                    pub fn #mname(value: impl ::mithaq::IntoVal<#inner_ty>) -> ::mithaq::Query<#name, ::mithaq::One> {
                        let target = ::mithaq::IntoVal::into_val(value);
                        ::mithaq::Query::unique(::mithaq::support::select::<#name>(move |r| {
                            match ::mithaq::ops::case(r.#fi) {
                                ::core::option::Option::Some(v) => ::mithaq::ops::decide(::mithaq::ops::eq(&v, &target)),
                                ::core::option::Option::None => false,
                            }
                        }))
                    }
                });
            } else {
                unique_methods.push(quote! {
                    /// Lookup descriptor matching the unique field `#fl`.
                    #[track_caller]
                    pub fn #mname(value: impl ::mithaq::IntoVal<#ft>) -> ::mithaq::Query<#name, ::mithaq::One> {
                        let target = ::mithaq::IntoVal::into_val(value);
                        ::mithaq::Query::unique(::mithaq::support::select::<#name>(move |r| {
                            ::mithaq::ops::decide(::mithaq::ops::eq(&r.#fi, &target))
                        }))
                    }
                });
            }
        }
    }

    for u in &struct_uniques {
        for fi in &u.fields {
            if !fs.iter().any(|f| f.ident == *fi) {
                return syn::Error::new_spanned(fi, format!("#[unique(..)]: `{name_str}` has no field `{fi}`"))
                    .to_compile_error()
                    .into();
            }
        }
        if let Some((_, fi)) = &u.expr {
            if !fs.iter().any(|f| f.ident == *fi) {
                return syn::Error::new_spanned(fi, format!("#[unique(by = ..)]: `{name_str}` has no field `{fi}`"))
                    .to_compile_error()
                    .into();
            }
        }
        let field_strs: Vec<String> = u.fields.iter().map(|i| i.to_string()).collect();
        let nullable = u.fields.iter().any(|fi| {
            fs.iter()
                .find(|f| f.ident == *fi)
                .is_some_and(|f| unwrap_option(&f.ty).is_some())
        }) || u.expr.as_ref().is_some_and(|(_, fi)| {
            fs.iter()
                .find(|f| f.ident == *fi)
                .is_some_and(|f| unwrap_option(&f.ty).is_some())
        });
        let mut offer_cols: Vec<String> = Vec::new();
        let expr_opt = match &u.expr {
            Some((func, fi)) => {
                let func_name = func.segments.last().map(|s| s.ident.to_string()).unwrap_or_default();
                let s = format!("{func_name}({fi})");
                offer_cols.push(s.clone());
                quote!(::core::option::Option::Some(#s))
            }
            None => {
                offer_cols.extend(field_strs.iter().cloned());
                quote!(::core::option::Option::None)
            }
        };
        let when_opt = match &u.when {
            Some(w) => {
                let s = expr_to_sql_pred(w);
                offer_cols.push(format!("where {s}"));
                quote!(::core::option::Option::Some(#s))
            }
            None => quote!(::core::option::Option::None),
        };
        unique_schema_entries.push(quote! {
            ::mithaq::UniqueSchema {
                fields: &[#(#field_strs),*],
                expr: #expr_opt,
                when: #when_opt,
                offer_cols: &[#(#offer_cols),*],
                nullable: #nullable,
            }
        });

        // Generate lookup helper method for struct-level #[unique(...)].
        if let Some((func, fi)) = &u.expr {
            let fdecl = fs.iter().find(|f| f.ident == *fi).unwrap();
            let ft = &fdecl.ty;
            let mname = format_ident!("by_{}", fi);
            if seen_unique_methods.insert(mname.to_string()) {
                if let Some(inner_ty) = unwrap_option(ft) {
                    unique_methods.push(quote! {
                        /// Lookup descriptor matching the nullable expression unique constraint.
                        #[track_caller]
                        pub fn #mname(value: impl ::mithaq::IntoVal<#inner_ty>) -> ::mithaq::Query<#name, ::mithaq::One> {
                            let target = #func(::mithaq::IntoVal::into_val(value));
                            ::mithaq::Query::unique(::mithaq::support::select::<#name>(move |r| {
                                match ::mithaq::ops::case(r.#fi) {
                                    ::core::option::Option::Some(v) => ::mithaq::ops::decide(::mithaq::ops::eq(&#func(v), &target)),
                                    ::core::option::Option::None => false,
                                }
                            }))
                        }
                    });
                } else {
                    unique_methods.push(quote! {
                        /// Lookup descriptor matching the expression unique constraint.
                        #[track_caller]
                        pub fn #mname(value: impl ::mithaq::IntoVal<#ft>) -> ::mithaq::Query<#name, ::mithaq::One> {
                            let target = #func(::mithaq::IntoVal::into_val(value));
                            ::mithaq::Query::unique(::mithaq::support::select::<#name>(move |r| {
                                ::mithaq::ops::decide(::mithaq::ops::eq(&#func(r.#fi), &target))
                            }))
                        }
                    });
                }
            }
        } else if !u.fields.is_empty() {
            let mname_str = format!("by_{}", field_strs.join("_and_"));
            let mname = format_ident!("{}", mname_str);
            if seen_unique_methods.insert(mname_str) {
                let params: Vec<TS> = u
                    .fields
                    .iter()
                    .map(|fi| {
                        let ft = &fs.iter().find(|f| f.ident == *fi).unwrap().ty;
                        if let Some(inner_ty) = unwrap_option(ft) {
                            quote!(#fi: impl ::mithaq::IntoVal<#inner_ty>)
                        } else {
                            quote!(#fi: impl ::mithaq::IntoVal<#ft>)
                        }
                    })
                    .collect();
                let binds: Vec<TS> = u
                    .fields
                    .iter()
                    .map(|fi| quote!(let #fi = ::mithaq::IntoVal::into_val(#fi);))
                    .collect();
                let mut cond_parts: Vec<TS> = u
                    .fields
                    .iter()
                    .map(|fi| {
                        let ft = &fs.iter().find(|f| f.ident == *fi).unwrap().ty;
                        if let Some(inner_ty) = unwrap_option(ft) {
                            quote!(::mithaq::ops::and(
                                r.#fi.is_some(),
                                || ::mithaq::ops::eq(&::mithaq::Val::<#inner_ty>::from_expr(r.#fi.to_expr()), &#fi)
                            ))
                        } else {
                            quote!(::mithaq::ops::eq(&r.#fi, &#fi))
                        }
                    })
                    .collect();
                let mut extra_binds = Vec::new();
                if let Some(when_expr) = &u.when {
                    let mut lowered_when = when_expr.clone();
                    let errs = lower_expr(&mut lowered_when);
                    if let Some(e) = errs.into_iter().next() {
                        return e.to_compile_error().into();
                    }
                    for f in &fs {
                        let fi = &f.ident;
                        extra_binds.push(quote!(let #fi = r.#fi;));
                    }
                    cond_parts.push(quote!(#lowered_when));
                }
                let combined = cond_parts
                    .into_iter()
                    .reduce(|acc, c| quote!(::mithaq::ops::and(#acc, || #c)))
                    .unwrap();
                unique_methods.push(quote! {
                    /// Lookup descriptor matching the unique constraint.
                    #[allow(unused_variables)]
                    #[track_caller]
                    pub fn #mname(#(#params),*) -> ::mithaq::Query<#name, ::mithaq::One> {
                        #(#binds)*
                        ::mithaq::Query::unique(::mithaq::support::select::<#name>(move |r| {
                            #[allow(unused_variables)]
                            {
                                #(#extra_binds)*
                                ::mithaq::ops::decide(#combined)
                            }
                        }))
                    }
                });
            }
        }
    }

    // Field tokens: `Booking::paid: mithaq::Field<Booking, Cents>`.
    // When a field name collides with a generated inherent method on `impl #name` (such as
    // `pub key: CacheKey` colliding with `CacheEntry::key(k)`), emit an uppercase token (`KEY`)
    // instead so the method constructor stays intact with no E0592 duplicate definition error.
    let mut reserved_methods: std::collections::HashSet<String> = [
        "new",
        "key",
        "all",
        "insert",
        "insert_or_same",
        "insert_or_nothing",
        "set_or_insert",
        "put",
        "at",
        "delete",
        "delete_if_present",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    if keys.len() > 1 {
        reserved_methods.insert("key_tuple".to_string());
    }
    if fs.iter().any(|f| f.group) {
        reserved_methods.insert("group".to_string());
    }
    reserved_methods.extend(seen_unique_methods.iter().cloned());
    let all_field_names: std::collections::HashSet<String> = fs.iter().map(|f| f.ident.to_string()).collect();
    let field_consts: Vec<TS> = fs
        .iter()
        .filter_map(|f| {
            let (i, t, l) = (&f.ident, &f.ty, f.ident.to_string());
            if !reserved_methods.contains(&l) {
                Some(quote!(pub const #i: ::mithaq::Field<#name, #t> = ::mithaq::Field::new(#l);))
            } else {
                let upper = l.to_uppercase();
                if !reserved_methods.contains(&upper) && !all_field_names.contains(&upper) {
                    let ui = format_ident!("{}", upper, span = i.span());
                    Some(quote!(pub const #ui: ::mithaq::Field<#name, #t> = ::mithaq::Field::new(#l);))
                } else {
                    None
                }
            }
        })
        .collect();

    // Index metadata.
    let mut index_schema_entries = Vec::new();
    for ix in &struct_indexes {
        for fi in &ix.fields {
            if !fs.iter().any(|f| f.ident == *fi) {
                return syn::Error::new_spanned(fi, format!("#[index(..)]: `{name_str}` has no field `{fi}`"))
                    .to_compile_error()
                    .into();
            }
        }
        let strs: Vec<String> = ix.fields.iter().map(|i| i.to_string()).collect();
        index_schema_entries.push(quote!(::mithaq::IndexSchema { fields: &[#(#strs),*] }));
    }

    // Reference metadata for both KindInfo.refs and KindSchema.references.
    let mut kind_info_refs = Vec::new();
    let mut ref_schema_entries = Vec::new();
    for f in &fs {
        let fl = f.ident.to_string();
        for r in &f.references {
            let to = &r.to;
            let target_name = to
                .segments
                .last()
                .map(|s| s.ident.to_string())
                .unwrap_or_default();
            kind_info_refs.push(quote!((#fl, #target_name)));
            let mode_ts = match r.mode {
                RefAttrMode::Plain => quote!(::mithaq::RefMode::Plain),
                RefAttrMode::Enforced { deferred } => quote!(::mithaq::RefMode::Enforced { deferred: #deferred }),
                RefAttrMode::MayBeGone => quote!(::mithaq::RefMode::MayBeGone),
            };
            ref_schema_entries.push(quote! {
                ::mithaq::RefSchema {
                    field: #fl,
                    field_slice: &[#fl],
                    target_kind: #target_name,
                    target_key: <#to as ::mithaq::Kind>::INFO.key,
                    mode: #mode_ts,
                }
            });
        }
    }

    for r in &struct_refs {
        for ci in &r.cols {
            if !fs.iter().any(|f| f.ident == *ci) {
                return syn::Error::new_spanned(ci, format!("#[reference(..)]: `{name_str}` has no field `{ci}`"))
                    .to_compile_error()
                    .into();
            }
        }
        let col_lits: Vec<String> = r.cols.iter().map(|i| i.to_string()).collect();
        let first_col = col_lits[0].clone();
        let to = &r.to;
        let target_name = to
            .segments
            .last()
            .map(|s| s.ident.to_string())
            .unwrap_or_default();
        let target_key_ts = match &r.target_cols {
            Some(tc) => {
                let t_lits: Vec<String> = tc.iter().map(|i| i.to_string()).collect();
                quote!(&[#(#t_lits),*])
            }
            None => quote!(<#to as ::mithaq::Kind>::INFO.key),
        };
        let mode_ts = match r.mode {
            RefAttrMode::Plain => quote!(::mithaq::RefMode::Plain),
            RefAttrMode::Enforced { deferred } => quote!(::mithaq::RefMode::Enforced { deferred: #deferred }),
            RefAttrMode::MayBeGone => quote!(::mithaq::RefMode::MayBeGone),
        };
        ref_schema_entries.push(quote! {
            ::mithaq::RefSchema {
                field: #first_col,
                field_slice: &[#(#col_lits),*],
                target_kind: #target_name,
                target_key: #target_key_ts,
                mode: #mode_ts,
            }
        });
    }

    // #[check(expr, refuses = Refuse::Variant)] -> generated ConstraintDef types!
    let mut check_items = Vec::new();
    let mut check_defs = Vec::new();
    for (ci, chk) in struct_checks.iter().enumerate() {
        let mut lowered = chk.expr.clone();
        let errs = lower_expr(&mut lowered);
        if let Some(e) = errs.into_iter().next() {
            return e.to_compile_error().into();
        }
        let check_ty = format_ident!("{}Check{}", name, ci);
        let check_name = chk
            .name
            .clone()
            .unwrap_or_else(|| format!("{}_{}", snake(&name_str), snake(&chk.refuses_variant)));
        let refuses_code = &chk.refuses_variant;
        let refuses_path = &chk.refuses_path;
        let mut enum_path = refuses_path.clone();
        enum_path.segments.pop();
        let _ = enum_path.segments.pop_punct();
        let field_binds = fs.iter().map(|f| {
            let fi = &f.ident;
            quote!(let #fi = r.#fi;)
        });
        check_items.push(quote! {
            #[doc(hidden)]
            #vis struct #check_ty;
            impl ::mithaq::support::ConstraintDef for #check_ty {
                type On = #name;
                const NAME: &'static str = #check_name;
                const REFUSES: &'static str = #refuses_code;
                #[allow(unused_variables)]
                fn holds(r: &#rec_ty, _world: &::mithaq::support::World) -> bool {
                    #(#field_binds)*
                    ::mithaq::ops::decide(#lowered)
                }
            }
            const _: fn() = || {
                let _: fn(&#enum_path) -> &'static str = ::mithaq::Rejection::code;
                let _ = #refuses_path;
            };
        });
        check_defs.push(quote!(<#check_ty as ::mithaq::support::ConstraintDef>::def()));
    }

    // Typestate builder `<Kind>Builder<const F0: bool = false, ...>`.
    let builder_ty = format_ident!("{}Builder", name);
    let fields_mod = format_ident!("{}_fields", snake(&name_str));
    let total_fields = fs.len();
    let required_indices: Vec<usize> = fs
        .iter()
        .enumerate()
        .filter(|(_, f)| unwrap_option(&f.ty).is_none() && !f.owner)
        .map(|(i, _)| i)
        .collect();
    let req_consts: Vec<Ident> = required_indices
        .iter()
        .map(|&i| format_ident!("SET_{}", fs[i].ident.to_string().to_uppercase()))
        .collect();
    let req_marker_structs: Vec<TS> = required_indices
        .iter()
        .map(|&i| {
            let fi = &fs[i].ident;
            quote!(pub struct #fi;)
        })
        .collect();
    let builder_generic_decls: Vec<TS> = req_consts.iter().map(|c| quote!(const #c: bool = false)).collect();
    let builder_generic_params: Vec<TS> = req_consts.iter().map(|c| quote!(const #c: bool)).collect();
    let builder_generic_args: Vec<TS> = req_consts.iter().map(|c| quote!(#c)).collect();
    let builder_all_false: Vec<TS> = req_consts.iter().map(|_| quote!(false)).collect();
    let field_names_array: Vec<String> = fs.iter().map(|f| f.ident.to_string()).collect();

    let mut setters = Vec::new();
    for (idx, f) in fs.iter().enumerate() {
        let fi = &f.ident;
        let ft = &f.ty;
        if f.owner {
            // filled by the owner's group (`notes.insert(..)`): no setter
            continue;
        }
        if let Some(req_pos) = required_indices.iter().position(|&r| r == idx) {
            let ret_args: Vec<TS> = req_consts
                .iter()
                .enumerate()
                .map(|(p, c)| if p == req_pos { quote!(true) } else { quote!(#c) })
                .collect();
            setters.push(quote! {
                /// Sets required field `#fi`.
                pub fn #fi(mut self, value: impl ::mithaq::IntoVal<#ft>) -> #builder_ty<#(#ret_args),*> {
                    self.slots[#idx] = ::core::option::Option::Some(::mithaq::IntoVal::into_val(value).to_expr());
                    #builder_ty { slots: self.slots }
                }
            });
        } else if let Some(inner_ty) = unwrap_option(ft) {
            setters.push(quote! {
                /// Sets optional field `#fi` (may be omitted to store `None`).
                pub fn #fi(mut self, value: impl ::mithaq::IntoOptVal<#inner_ty>) -> Self {
                    self.slots[#idx] = ::core::option::Option::Some(::mithaq::IntoOptVal::into_opt_val(value).to_expr());
                    self
                }
            });
        } else {
            setters.push(quote! {
                /// Sets optional field `#fi` (may be omitted to store `None`).
                pub fn #fi(mut self, value: impl ::mithaq::IntoVal<#ft>) -> Self {
                    self.slots[#idx] = ::core::option::Option::Some(::mithaq::IntoVal::into_val(value).to_expr());
                    self
                }
            });
        }
    }

    let provided_bounds: Vec<TS> = required_indices
        .iter()
        .zip(&req_consts)
        .map(|(&idx, c)| {
            let fi = &fs[idx].ident;
            quote!((): ::mithaq::FieldProvided<#name, #fields_mod::#fi, #c>)
        })
        .collect();
    let where_provided = if provided_bounds.is_empty() {
        quote!()
    } else {
        quote!(where #(#provided_bounds),*)
    };

    // Kind::INFO metadata.
    let key_lits: Vec<String> = keys.iter().map(|f| f.ident.to_string()).collect();
    let field_tys = fs.iter().map(|f| {
        let (l, t) = (f.ident.to_string(), &f.ty);
        quote!((#l, <#t as ::mithaq::Stored>::TY))
    });
    let optional_lits: Vec<String> = fs
        .iter()
        .filter(|f| unwrap_option(&f.ty).is_some())
        .map(|f| f.ident.to_string())
        .collect();
    let plain_values = fs.iter().map(|f| {
        let (i, l) = (&f.ident, f.ident.to_string());
        quote!((#l.to_string(), ::mithaq::support::Expr::Lit(::mithaq::Stored::to_value(&self.#i))))
    });
    let domain_arms = fs.iter().map(|f| {
        let (l, t) = (f.ident.to_string(), &f.ty);
        quote!(#l => <#t as ::mithaq::Stored>::domain())
    });
    let owner_opt = match owners.first() {
        Some(o) => {
            let l = o.ident.to_string();
            quote!(::core::option::Option::Some(#l))
        }
        None => quote!(::core::option::Option::None),
    };
    let group_lits: Vec<String> = fs.iter().filter(|f| f.group).map(|f| f.ident.to_string()).collect();

    let upd_ty = format_ident!("{}Update", name);
    let upd_fields: Vec<&V2Field> = fs.iter().filter(|f| !f.key && !f.owner).collect();
    let upd_members = upd_fields.iter().map(|f| {
        let (i, t) = (&f.ident, &f.ty);
        quote!(pub #i: ::mithaq::Assign<#name, #t>)
    });
    let upd_inits = upd_fields.iter().map(|f| {
        let (i, l) = (&f.ident, f.ident.to_string());
        quote!(#i: ::mithaq::Assign::new(#l))
    });
    let upd_doc = format!("The fields of a [`{name_str}`] an `update` closure writes.");
    let (owner_ty, via_ty, owned_impl) = match owners.first() {
        Some(o) => {
            let Some(r) = o.references.first() else {
                return syn::Error::new_spanned(&o.ident, "`#[owner]` is on a reference: `#[owner] #[reference(to = Owner, enforced)]`")
                    .to_compile_error()
                    .into();
            };
            let to = &r.to;
            let oi = &o.ident;
            let ol = oi.to_string();
            (
                quote!(#to),
                quote!(#fields_mod::#oi),
                quote! {
                    impl ::mithaq::Owned for #name {
                        const FIELD: &'static str = #ol;
                    }
                },
            )
        }
        None => (
            quote!(()),
            quote!(()),
            quote!(impl ::mithaq::FreeTarget for #name {}),
        ),
    };
    // the owner field's marker names the field in the message of an owned kind written directly
    let owner_marker = owners.first().filter(|o| !required_indices.iter().any(|&i| fs[i].ident == o.ident)).map(|o| {
        let oi = &o.ident;
        quote!(pub struct #oi;)
    });
    let group_fn = fs.iter().find(|f| f.group).map(|f| {
        let (fi, ft) = (&f.ident, &f.ty);
        let fl = fi.to_string();
        quote! {
            /// The records of one group: every record whose `#[group]` field is `value`.
            pub fn group(value: impl ::mithaq::IntoVal<#ft>) -> ::mithaq::Query<#name, ::mithaq::Grouped> {
                ::mithaq::Query::group(#fl, ::mithaq::IntoVal::into_val(value).to_expr())
            }
        }
    });

    let builder_doc = format!("Typestate builder for a new [`{name_str}`] record (`{name_str}::new()`).");
    let rec_doc = format!("A [`{name_str}`] record read from the store; dereferences to its `Val<T>` fields.");
    let fields_doc = format!("Symbolic `Val<T>` field view of [`{name_str}`].");

    quote! {
        #plain_struct
        #id_check
        #(#ref_type_checks)*
        #(#check_items)*

        #[doc(hidden)]
        #[allow(non_camel_case_types, dead_code)]
        #vis mod #fields_mod {
            #(#req_marker_structs)*
            #owner_marker
        }

        #[doc = #upd_doc]
        #[allow(dead_code)]
        #vis struct #upd_ty {
            #(#upd_members),*
        }

        impl ::mithaq::KindView for #name {
            type Fields = #fields_ty;
            type Upd = #upd_ty;
            type Owner = #owner_ty;
            type Via = #via_ty;
            fn upd() -> #upd_ty {
                #upd_ty { #(#upd_inits),* }
            }
        }

        #owned_impl

        #[doc = #fields_doc]
        #[derive(Clone, Copy)]
        #vis struct #fields_ty {
            #(#fields_struct_members),*
        }

        #[doc = #rec_doc]
        #[derive(Clone)]
        #vis struct #rec_ty(::mithaq::support::RecRef, #fields_ty);

        impl ::core::ops::Deref for #rec_ty {
            type Target = #fields_ty;
            fn deref(&self) -> &Self::Target {
                &self.1
            }
        }

        impl ::mithaq::support::FromRef for #rec_ty {
            fn from_ref(r: ::mithaq::support::RecRef) -> Self {
                let fields = #fields_ty {
                    #(#fields_from_ref),*
                };
                #rec_ty(r, fields)
            }
            fn rec_ref(&self) -> &::mithaq::support::RecRef {
                &self.0
            }
        }

        impl ::mithaq::support::AnswerValue for #rec_ty {
            fn answer_values(
                &self,
                name: &str,
                at: &str,
                out: &mut ::std::vec::Vec<(::std::string::String, ::std::string::String, ::mithaq::support::Expr)>,
            ) {
                ::mithaq::support::answer_record(self, <#name as ::mithaq::Kind>::INFO, name, at, out)
            }
        }

        #[allow(dead_code)]
        impl #rec_ty {
            /// Sets field `f` on this record to `v`.
            pub fn set<T: ::mithaq::Stored<Owned = T> + 'static>(
                &self,
                f: ::mithaq::Field<#name, T>,
                v: impl ::mithaq::IntoVal<T>,
            ) -> ::mithaq::SetSpec<#name> {
                ::mithaq::support::set_on::<#name>(self).set(f, v)
            }

            /// Sets field `f` on this record to a function of its value at commit time.
            pub fn set_with<T: ::mithaq::Stored<Owned = T> + 'static>(
                &self,
                f: ::mithaq::Field<#name, T>,
                g: impl ::core::ops::FnOnce(::mithaq::Val<T>) -> ::mithaq::Val<T>,
            ) -> ::mithaq::SetSpec<#name> {
                ::mithaq::support::set_on::<#name>(self).set_with(f, g)
            }
        }

        #[doc = #builder_doc]
        #vis struct #builder_ty<#(#builder_generic_decls),*> {
            slots: [::core::option::Option<::mithaq::support::Expr>; #total_fields],
        }

        impl<#(#builder_generic_params),*> ::mithaq::ops::MithaqSetter for #builder_ty<#(#builder_generic_args),*> {}

        #[allow(dead_code)]
        impl<#(#builder_generic_params),*> #builder_ty<#(#builder_generic_args),*> {
            #(#setters)*

            /// Finishes building the record once every required field has been provided.
            pub fn build(self) -> ::mithaq::NewRecord<#name>
            #where_provided
            {
                ::mithaq::NewRecord::from_values(::mithaq::support::collect_builder_slots(
                    [#(#field_names_array),*],
                    self.slots,
                ))
            }
        }

        impl<#(#builder_generic_params),*> ::mithaq::IntoRecord<#name> for #builder_ty<#(#builder_generic_args),*>
        #where_provided
        {
            fn into_values(self) -> ::std::vec::Vec<(::std::string::String, ::mithaq::support::Expr)> {
                ::mithaq::support::collect_builder_slots(
                    [#(#field_names_array),*],
                    self.slots,
                )
            }
        }

        impl ::mithaq::IntoRecord<#name> for #name {
            fn into_values(self) -> ::std::vec::Vec<(::std::string::String, ::mithaq::support::Expr)> {
                <#name as ::mithaq::Kind>::values(&self)
            }
        }

        #[allow(non_upper_case_globals, dead_code)]
        impl #name {
            #(#field_consts)*

            /// Starts a typestate builder for a new record of this kind.
            pub fn new() -> #builder_ty<#(#builder_all_false),*> {
                #builder_ty {
                    slots: ::core::array::from_fn(|_| ::core::option::Option::None),
                }
            }

            #key_fn

            #group_fn

            /// Selects every record of this kind.
            pub fn all() -> ::mithaq::Query<#name, ::mithaq::All> {
                ::mithaq::Query::all()
            }

            #(#unique_methods)*

            /// Inserts a new record (refused if its key already exists).
            pub fn insert(rec: impl ::mithaq::IntoRecord<#name>) -> ::mithaq::support::SpecOf<#name> {
                ::mithaq::support::insert_record::<#name>(rec, false)
            }

            /// Inserts a new record, or accepts an already-present identical record.
            pub fn insert_or_same(rec: impl ::mithaq::IntoRecord<#name>) -> ::mithaq::support::SpecOf<#name> {
                ::mithaq::support::insert_record::<#name>(rec, true)
            }

            /// Inserts a new record, or does nothing if its unique key already exists.
            pub fn insert_or_nothing(rec: impl ::mithaq::IntoRecord<#name>) -> ::mithaq::support::SpecOf<#name> {
                ::mithaq::support::insert_or_nothing_record::<#name>(rec)
            }

            /// Updates fields at the record's key, or inserts it if absent.
            pub fn set_or_insert(rec: impl ::mithaq::IntoRecord<#name>) -> ::mithaq::SetSpec<#name> {
                ::mithaq::support::set_or_insert_record::<#name>(rec)
            }

            /// Upserts every non-key field of this record at its key.
            pub fn put(rec: impl ::mithaq::IntoRecord<#name>) -> ::mithaq::SetSpec<#name> {
                ::mithaq::support::put_record::<#name>(rec)
            }

            /// Targets the record at key `k` for field updates (refused if absent).
            pub fn at(k: impl ::mithaq::support::IntoKey<#name>) -> ::mithaq::SetSpec<#name> {
                ::mithaq::support::set_on::<#name>(k)
            }

            /// Deletes the record at key `k` (refused if absent).
            pub fn delete(k: impl ::mithaq::support::IntoKey<#name>) -> ::mithaq::support::SpecOf<#name> {
                ::mithaq::support::delete_parts::<#name>(::mithaq::support::IntoKey::key(k), false)
            }

            /// Deletes the record at key `k` if present.
            pub fn delete_if_present(k: impl ::mithaq::support::IntoKey<#name>) -> ::mithaq::support::SpecOf<#name> {
                ::mithaq::support::delete_parts::<#name>(::mithaq::support::IntoKey::key(k), true)
            }
        }

        impl ::mithaq::support::CommitsIn<#store_ty> for #name {}

        impl ::mithaq::Kind for #name {
            type Arena = #store_ty;
            type Rec = #rec_ty;
            type Guard = ::mithaq::support::Free;
            const INFO: &'static ::mithaq::support::KindInfo = &::mithaq::support::KindInfo {
                name: #name_str,
                arena: <#store_ty as ::mithaq::Arena>::NAME,
                key: &[#(#key_lits),*],
                fields: &[#(#field_tys),*],
                refs: &[#(#kind_info_refs),*],
                outbox: false,
                message: false,
                optional: &[#(#optional_lits),*],
                outside: <#store_ty as ::mithaq::Arena>::OUTSIDE,
            };
            #ids_const
            fn values(&self) -> ::std::vec::Vec<(::std::string::String, ::mithaq::support::Expr)> {
                ::std::vec![#(#plain_values),*]
            }
            fn domain(field: &str) -> ::std::vec::Vec<::mithaq::Value> {
                match field {
                    #(#domain_arms,)*
                    _ => ::std::vec::Vec::new(),
                }
            }
        }

        impl ::mithaq::KindKey for #name {
            type Key = #key_type_ts;
        }

        impl ::mithaq::ReferenceTarget<#key_type_ts> for #name {}

        impl ::mithaq::KindSpec for #name {
            const SCHEMA: &'static ::mithaq::KindSchema = &::mithaq::KindSchema {
                name: #name_str,
                arena: <#store_ty as ::mithaq::Arena>::NAME,
                stored_as: #stored_as,
                key: &[#(#key_lits),*],
                uniques: &[#(#unique_schema_entries),*],
                references: &[#(#ref_schema_entries),*],
                owner_field: #owner_opt,
                group_fields: &[#(#group_lits),*],
                indexes: &[#(#index_schema_entries),*],
            };

            fn constraints() -> ::std::vec::Vec<::mithaq::support::Constraint> {
                ::std::vec![#(#check_defs),*]
            }
        }

        impl ::mithaq::support::IntoKey<#name> for &#rec_ty {
            fn key(self) -> ::std::vec::Vec<(::std::string::String, ::mithaq::support::Expr)> {
                ::mithaq::support::key_of_rec(<#name as ::mithaq::Kind>::INFO, &self.0)
            }
        }

        impl ::mithaq::support::IntoKey<#name> for #rec_ty {
            fn key(self) -> ::std::vec::Vec<(::std::string::String, ::mithaq::support::Expr)> {
                ::mithaq::support::key_of_rec(<#name as ::mithaq::Kind>::INFO, &self.0)
            }
        }

        #into_key_impls
    }
    .into()
}

// ---------------------------------------------------------------------------
// mithaq::app! { pub Venue { kinds: [...], deeds: [...] } }
// ---------------------------------------------------------------------------

struct AppInput {
    vis: Visibility,
    store: Ident,
    kinds: Vec<Path>,
    deeds: Vec<Path>,
    constraints: Vec<Path>,
    arena_predicates: Vec<Path>,
}

impl Parse for AppInput {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let vis: Visibility = input.parse()?;
        let store: Ident = input.parse()?;
        let body;
        syn::braced!(body in input);
        let mut kinds = Vec::new();
        let mut deeds = Vec::new();
        let mut constraints = Vec::new();
        let mut arena_predicates = Vec::new();
        while !body.is_empty() {
            let key: Ident = body.parse()?;
            let _: Token![:] = body.parse()?;
            let list;
            bracketed!(list in body);
            let items: Punctuated<Path, Token![,]> = Punctuated::parse_terminated(&list)?;
            match key.to_string().as_str() {
                "kinds" => kinds.extend(items),
                "deeds" => deeds.extend(items),
                "constraints" => constraints.extend(items),
                "arena_predicates" => arena_predicates.extend(items),
                other => {
                    return Err(syn::Error::new_spanned(
                        &key,
                        format!("app!: unknown section `{other}` (expected `kinds`, `deeds`, `constraints`, or `arena_predicates`)"),
                    ));
                }
            }
            if body.peek(Token![,]) {
                let _: Token![,] = body.parse()?;
            }
        }
        Ok(AppInput {
            vis,
            store,
            kinds,
            deeds,
            constraints,
            arena_predicates,
        })
    }
}

pub fn app(input: TokenStream) -> TokenStream {
    let parsed: AppInput = match syn::parse(input) {
        Ok(p) => p,
        Err(e) => return e.to_compile_error().into(),
    };
    let vis = &parsed.vis;
    let store = &parsed.store;
    let store_str = store.to_string();
    let kinds = &parsed.kinds;
    let deeds = &parsed.deeds;
    let constraints = &parsed.constraints;
    let arena_predicates = &parsed.arena_predicates;

    quote! {
        impl ::mithaq::AppSpec for #store {
            fn schema() -> ::mithaq::AppSchema {
                ::mithaq::AppSchema {
                    store: #store_str,
                    arena: <#store as ::mithaq::Arena>::NAME,
                    keeper: <#store as ::mithaq::StoreDef>::KEEPER,
                    kinds: ::std::vec![#(<#kinds as ::mithaq::KindSpec>::SCHEMA),*],
                }
            }

            fn catalog() -> ::mithaq::support::Catalog {
                ::mithaq::support::Catalog::builder()
                    #(.kind::<#kinds>())*
                    #(.deed::<#deeds>())*
                    #(.constraints([<#constraints as ::mithaq::support::ConstraintDef>::def()]))*
                    #(.arena_predicates([<#arena_predicates as ::mithaq::ArenaPredicateDef>::def()]))*
                    .build()
            }

            fn each_deed<V: ::mithaq::EachDeed>(v: &mut V) {
                let _ = &v;
                #(v.deed::<#deeds>();)*
            }
        }

        #(impl ::mithaq::DeedOf<#store> for #deeds {})*

        #[allow(dead_code)]
        impl #store {
            /// Returns the derived application schema (tables, uniques, enforced references).
            #vis fn schema() -> ::mithaq::AppSchema {
                <Self as ::mithaq::AppSpec>::schema()
            }

            /// Builds the full isolated catalog (kinds, deeds, constraints, reference policies).
            #vis fn catalog() -> ::mithaq::support::Catalog {
                <Self as ::mithaq::AppSpec>::catalog()
            }

            /// Validates the SSI isolation mix guard across all deeds in this application.
            #vis fn validate_isolation() -> ::core::result::Result<(), ::mithaq::IsolationError> {
                <Self as ::mithaq::AppSpec>::validate_isolation()
            }
        }
    }
    .into()
}
