//! Write-site indexing helpers shared by `#[deed]` and `#[deed_fn]`.

use proc_macro2::{Ident, TokenStream as TS, TokenTree};
use quote::{format_ident, quote, ToTokens};
use syn::visit_mut::{self, VisitMut};
use syn::{Expr, ExprCall, ExprMethodCall, Type};

use crate::util::{ident_of, is_punct};

const OPS: &[&str] = &[
    "insert",
    "insert_or_same",
    "insert_or_nothing",
    "upsert",
    "delete",
    "delete_if_present",
    "delete_all",
    "insert_all",
    "replace_all",
    "outbox",
    "send",
    "take",
];

struct SiteW {
    kind: String,
    op: String,
    fields: Vec<String>,
    mark: bool,
    typed: Option<Result<TS, &'static str>>,
}

pub(crate) struct SiteInfo {
    line: usize,
    writes: Vec<SiteW>,
}

fn site_writes(ts: TS, mark: bool, out: &mut Vec<SiteW>) {
    let tt: Vec<TokenTree> = ts.into_iter().collect();
    for i in 0..tt.len() {
        if let (Some(k), true, true, Some(op)) = (ident_of(tt.get(i)), is_punct(tt.get(i + 1), ':'), is_punct(tt.get(i + 2), ':'), ident_of(tt.get(i + 3))) {
            let op = match op.as_str() {
                "put" | "set_or_insert" => "upsert".to_string(),
                "delete_where" | "delete_each" => "delete_all".to_string(),
                _ => op,
            };
            if k.chars().next().is_some_and(char::is_uppercase) && OPS.contains(&op.as_str()) {
                let fields = if op.starts_with("delete") { vec![] } else { vec!["*".to_string()] };
                let k = if k == "Pool" { "?".to_string() } else { k };
                out.push(SiteW { kind: k, op, fields, mark, typed: None });
            }
        }
        if is_punct(tt.get(i), '.') && matches!(ident_of(tt.get(i + 1)).as_deref(), Some("set" | "set_with" | "patch")) {
            if let Some(TokenTree::Group(g)) = tt.get(i + 2) {
                let inner: Vec<TokenTree> = g.stream().into_iter().collect();
                if let (Some(k), true, true, Some(f)) = (ident_of(inner.first()), is_punct(inner.get(1), ':'), is_punct(inner.get(2), ':'), ident_of(inner.get(3))) {
                    out.push(SiteW { kind: k, op: "set".into(), fields: vec![f], mark, typed: None });
                }
            }
        }
        if is_punct(tt.get(i), '.') && matches!(ident_of(tt.get(i + 1)).as_deref(), Some("to" | "try_to")) {
            let method = ident_of(tt.get(i + 1)).unwrap();
            if is_punct(tt.get(i + 2), ':') && is_punct(tt.get(i + 3), ':') && is_punct(tt.get(i + 4), '<') {
                let (mut depth, mut j, mut ty) = (1, i + 5, Vec::new());
                while let Some(t) = tt.get(j) {
                    if is_punct(Some(t), '<') {
                        depth += 1;
                    } else if is_punct(Some(t), '>') {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    ty.push(t.clone());
                    j += 1;
                }
                let ty: TS = ty.into_iter().collect();
                out.push(SiteW { kind: String::new(), op: "set".into(), fields: vec![], mark, typed: Some(Ok(ty)) });
            } else if method == "try_to" {
                out.push(SiteW { kind: String::new(), op: "set".into(), fields: vec![], mark, typed: Some(Err("write `.try_to::<Machine>(..)`: the write site names the kind and field it sets from the machine")) });
            }
        }
        if let TokenTree::Group(g) = &tt[i] {
            site_writes(g.stream(), mark, out);
        }
    }
}

pub(crate) struct SiteVisitor<'a> {
    pub(crate) param: &'a str,
    pub(crate) statics: Ident,
    pub(crate) sites: Vec<SiteInfo>,
    pub(crate) parts: Vec<TS>,
    pub(crate) guess_parts: bool,
}

impl SiteVisitor<'_> {
    fn is_param(&self, expr: &Expr) -> bool {
        matches!(expr, Expr::Path(p) if p.qself.is_none() && p.path.is_ident(self.param))
    }

    fn is_write_chain(&self, mut call: &ExprMethodCall) -> bool {
        loop {
            if call.method == "write" && self.is_param(&call.receiver) {
                return true;
            }
            if call.method == "after_mark" {
                if let Expr::MethodCall(inner) = &*call.receiver {
                    call = inner;
                    continue;
                }
            }
            return false;
        }
    }

    fn record_write_chain(&mut self, node: &ExprMethodCall) -> usize {
        let mut cur = node;
        let mut mark_args: Vec<TS> = Vec::new();
        loop {
            if cur.method == "write" && self.is_param(&cur.receiver) {
                let mut writes = Vec::new();
                site_writes(cur.args.to_token_stream(), false, &mut writes);
                for m in mark_args.iter().rev() {
                    site_writes(m.clone(), true, &mut writes);
                }
                if writes.iter().all(|w| w.mark) {
                    writes.push(SiteW { kind: "?".into(), op: "?".into(), fields: vec!["*".into()], mark: false, typed: None });
                }
                let n = self.sites.len();
                self.sites.push(SiteInfo { line: cur.method.span().start().line, writes });
                return n;
            }
            mark_args.push(cur.args.to_token_stream());
            let Expr::MethodCall(inner) = &*cur.receiver else { unreachable!() };
            cur = inner;
        }
    }

    fn rewrite_write_chain(&mut self, call: &mut ExprMethodCall, n: usize) {
        if call.method == "write" && self.is_param(&call.receiver) {
            call.method = format_ident!("write_at", span = call.method.span());
            for arg in &mut call.args {
                self.visit_expr_mut(arg);
            }
            let statics = &self.statics;
            call.args.insert(0, syn::parse_quote!(&#statics[#n]));
        } else {
            if let Expr::MethodCall(inner) = &mut *call.receiver {
                self.rewrite_write_chain(inner, n);
            }
            for arg in &mut call.args {
                self.visit_expr_mut(arg);
            }
        }
    }
}

impl VisitMut for SiteVisitor<'_> {
    fn visit_expr_method_call_mut(&mut self, node: &mut ExprMethodCall) {
        if self.is_write_chain(node) {
            let n = self.record_write_chain(node);
            self.rewrite_write_chain(node, n);
            return;
        }
        let method_str = node.method.to_string();
        // `world.send(Effect, step, mark)` is indexed as `outbox`, past its first argument
        let send = method_str == "send" && node.turbofish.is_none() && node.args.len() == 3;
        if self.is_param(&node.receiver)
            && (send || node.turbofish.is_some() && matches!(method_str.as_str(), "outbox" | "outbox_unmarked" | "queue" | "lift"))
        {
            let writes = if send || matches!(method_str.as_str(), "outbox" | "outbox_unmarked") {
                let mut ws = Vec::new();
                let first = usize::from(send);
                if let Some(step) = node.args.iter().nth(first) {
                    site_writes(step.to_token_stream(), false, &mut ws);
                }
                if let Some(mark) = node.args.iter().nth(first + 1) {
                    site_writes(mark.to_token_stream(), true, &mut ws);
                }
                if ws.iter().all(|w| w.mark) {
                    ws.push(SiteW { kind: "?".into(), op: "?".into(), fields: vec!["*".into()], mark: false, typed: None });
                }
                ws
            } else {
                vec![SiteW { kind: "?".into(), op: "?".into(), fields: vec!["*".into()], mark: false, typed: None }]
            };
            let n = self.sites.len();
            self.sites.push(SiteInfo { line: node.method.span().start().line, writes });
            node.method = format_ident!("{method_str}_at", span = node.method.span());
            for arg in &mut node.args {
                self.visit_expr_mut(arg);
            }
            let statics = &self.statics;
            node.args.insert(0, syn::parse_quote!(&#statics[#n]));
            return;
        }
        visit_mut::visit_expr_method_call_mut(self, node);
    }

    fn visit_expr_call_mut(&mut self, node: &mut ExprCall) {
        if self.guess_parts && node.args.iter().any(|a| self.is_param(a)) {
            if let Expr::Path(p) = &*node.func {
                let mut part = p.path.clone();
                if let Some(last) = part.segments.last_mut() {
                    last.arguments = syn::PathArguments::None;
                }
                let t = quote!(#part::sites);
                let s = t.to_string();
                if !self.parts.iter().any(|x| x.to_string() == s) {
                    self.parts.push(t);
                }
            }
        }
        visit_mut::visit_expr_call_mut(self, node);
    }
}

pub(crate) fn is_world_type(mut ty: &Type) -> bool {
    while let Type::Reference(r) = ty {
        ty = &r.elem;
    }
    if let Type::Path(p) = ty {
        return p.path.segments.last().is_some_and(|s| s.ident == "World");
    }
    false
}

pub(crate) fn site_entries(sites: &[SiteInfo], id: impl Fn(usize) -> TS, part: TS, support: TS) -> Vec<TS> {
    sites
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let id = id(i);
            let line = s.line as u32;
            let ws = s.writes.iter().map(|w| {
                let (k, o, m) = (&w.kind, &w.op, w.mark);
                let fs = &w.fields;
                match &w.typed {
                    Some(Ok(t)) => quote!(#support::SiteWrite { kind: <#t as ::mithaq::__private::Moved>::KIND, op: #o, fields: <#t as ::mithaq::__private::Moved>::FIELDS, mark: #m }),
                    Some(Err(why)) => quote!(#support::SiteWrite { kind: { ::core::compile_error!(#why); "" }, op: #o, fields: &[], mark: #m }),
                    None => quote!(#support::SiteWrite { kind: #k, op: #o, fields: &[#(#fs),*], mark: #m }),
                }
            });
            quote!(#support::Site { id: #id, file: file!(), line: #line, part: #part, writes: &[#(#ws),*] })
        })
        .collect()
}

pub(crate) fn infer_decide_result(sig: &syn::Signature) -> Option<(&syn::Type, &syn::Type)> {
    let syn::ReturnType::Type(_, ty) = &sig.output else { return None };
    let mut ty: &syn::Type = ty;
    while let syn::Type::Group(g) = ty {
        ty = &g.elem;
    }
    let syn::Type::Path(tp) = ty else { return None };
    if tp.qself.is_some() {
        return None;
    }
    let segs: Vec<_> = tp.path.segments.iter().collect();
    let is_result = match segs.as_slice() {
        [s] => s.ident == "Result",
        [a, b, c] => (a.ident == "core" || a.ident == "std") && b.ident == "result" && c.ident == "Result",
        _ => false,
    };
    if !is_result {
        return None;
    }
    let syn::PathArguments::AngleBracketed(ab) = &segs.last()?.arguments else {
        return None;
    };
    if ab.args.len() != 2 {
        return None;
    }
    match (&ab.args[0], &ab.args[1]) {
        (syn::GenericArgument::Type(a), syn::GenericArgument::Type(r)) => Some((a, r)),
        _ => None,
    }
}
