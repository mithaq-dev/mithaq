use proc_macro2::{TokenStream as TS, TokenTree};
use quote::quote;

pub(crate) fn krate() -> TS {
    quote!(::mithaq)
}

pub(crate) fn is_punct(t: Option<&TokenTree>, c: char) -> bool {
    matches!(t, Some(TokenTree::Punct(p)) if p.as_char() == c)
}

pub(crate) fn ident_of(t: Option<&TokenTree>) -> Option<String> {
    match t {
        Some(TokenTree::Ident(i)) => Some(i.to_string()),
        _ => None,
    }
}

/// `name = value` and bare `name` arguments of an attribute.
pub(crate) fn args(attr: TS) -> Vec<(String, TS)> {
    let mut out = Vec::new();
    let mut cur: Vec<TokenTree> = Vec::new();
    let flush = |cur: &mut Vec<TokenTree>, out: &mut Vec<(String, TS)>| {
        if cur.is_empty() {
            return;
        }
        let name = cur[0].to_string();
        let val: TS = if cur.len() > 2 { cur[2..].iter().cloned().collect() } else { TS::new() };
        out.push((name, val));
        cur.clear();
    };
    for t in attr {
        match &t {
            TokenTree::Punct(p) if p.as_char() == ',' => flush(&mut cur, &mut out),
            _ => cur.push(t),
        }
    }
    flush(&mut cur, &mut out);
    out
}

pub(crate) fn arg(a: &[(String, TS)], name: &str) -> Option<TS> {
    a.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone())
}

pub(crate) fn check_args(attr: &TS, macro_name: &str, allowed: &[&str]) -> syn::Result<()> {
    let mut cur: Vec<TokenTree> = Vec::new();
    let check = |cur: &mut Vec<TokenTree>| -> syn::Result<()> {
        if let Some(first) = cur.first() {
            let name = first.to_string();
            if !allowed.contains(&name.as_str()) {
                let list = if allowed.is_empty() {
                    "no arguments accepted".to_string()
                } else {
                    allowed.join(", ")
                };
                return Err(syn::Error::new(
                    first.span(),
                    format!("#[{macro_name}(..)]: unknown argument `{name}` ({list})"),
                ));
            }
        }
        cur.clear();
        Ok(())
    };
    for t in attr.clone() {
        match &t {
            TokenTree::Punct(p) if p.as_char() == ',' => check(&mut cur)?,
            _ => cur.push(t),
        }
    }
    check(&mut cur)
}

pub(crate) fn snake(s: &str) -> String {
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if c.is_uppercase() {
            if i > 0 {
                out.push('_');
            }
            out.extend(c.to_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

