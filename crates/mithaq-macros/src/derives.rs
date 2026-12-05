//! Derives for `Finite`, `Rejection`, and `Payload` (the last under `mithaq::hooks`).

use proc_macro::TokenStream;
use proc_macro2::Ident;
use quote::{format_ident, quote};
use syn::{parse_macro_input, Data, DeriveInput, Fields};

use crate::util::{arg, args, krate, snake};

/// Derives `mithaq::Finite` and `mithaq::Stored` for an enum of unit variants.
///
/// Each variant maps to its `snake_case` stored text name.
pub fn finite(item: TokenStream) -> TokenStream {
    let krate = krate();
    let d = parse_macro_input!(item as DeriveInput);
    let name = &d.ident;
    let Data::Enum(e) = &d.data else {
        return syn::Error::new_spanned(&d, "mithaq: `#[derive(Finite)]` requires an enum of unit variants").to_compile_error().into();
    };
    let vs = e.variants.iter().map(|v| {
        let i = &v.ident;
        let s = snake(&i.to_string());
        quote!((#name::#i, #s))
    });
    let vs_stored = e.variants.iter().map(|v| {
        let i = &v.ident;
        let s = snake(&i.to_string());
        quote!(#name::#i => #s)
    });
    // `is_<variant>()` on `Val<Name>`, through a trait named after the enum (`<Name>Is`), in scope
    // wherever the enum is declared
    let vis = &d.vis;
    let is_trait = format_ident!("{}Is", name);
    let is_doc = format!("`is_<variant>()` on a traced [`{name}`] (`Val<{name}>`): `status.is_active()` is `status == {name}::Active`.");
    let is_sigs: Vec<_> = e.variants.iter().map(|v| {
        let f = format_ident!("is_{}", snake(&v.ident.to_string()));
        let doc = format!("Whether the value is [`{name}::{}`], as a lazy condition.", v.ident);
        (f, doc, &v.ident)
    }).collect();
    let is_decl = is_sigs.iter().map(|(f, doc, _)| quote!(#[doc = #doc] fn #f(self) -> #krate::Cond;));
    let is_impl = is_sigs.iter().map(|(f, _, i)| quote!(fn #f(self) -> #krate::Cond { #krate::Val::is(self, #name::#i) }));
    quote! {
        #[doc = #is_doc]
        #vis trait #is_trait {
            #(#is_decl)*
        }
        impl #is_trait for #krate::Val<#name> {
            #(#is_impl)*
        }
        impl #name {
            #[doc(hidden)]
            pub const fn __mithaq_stored(self) -> &'static str {
                match self { #(#vs_stored,)* }
            }
        }
        impl #krate::Finite for #name { const VARIANTS: &'static [(Self, &'static str)] = &[#(#vs),*]; }
        impl #krate::__private::AnswerValue for #name {
            fn answer_values(&self, name: &str, at: &str, out: &mut Vec<(String, String, #krate::__private::Expr)>) {
                out.push((name.to_string(), at.to_string(), #krate::__private::FieldValue::expr(self)));
            }
        }
        impl #krate::__private::FieldValue for #name {
            const TY: #krate::__private::Ty = #krate::__private::Ty::Enum;
            fn read(e: #krate::__private::Expr) -> Self { <Self as #krate::Finite>::read_finite(e) }
            fn expr(&self) -> #krate::__private::Expr { #krate::__private::Expr::Lit(#krate::__private::Value::Text(<Self as #krate::Finite>::stored(self).to_string())) }
            fn domain() -> Vec<#krate::__private::Value> { <Self as #krate::Finite>::VARIANTS.iter().map(|(_, s)| #krate::__private::Value::Text(s.to_string())).collect() }
        }
        impl #krate::__private::Stored for #name { type Held = #krate::__private::Few<#name>; }
        impl #krate::Stored for #name {
            type Owned = #name;
            const TY: #krate::__private::Ty = #krate::__private::Ty::Enum;
            fn to_value(&self) -> #krate::Value { #krate::Value::Text(<Self as #krate::Finite>::stored(self).to_string()) }
            fn from_value(v: &#krate::Value) -> ::core::option::Option<#name> {
                match v {
                    #krate::Value::Text(t) => <Self as #krate::Finite>::VARIANTS.iter().find(|(_, s)| *s == t.as_str()).map(|(x, _)| *x),
                    _ => ::core::option::Option::None,
                }
            }
            fn domain() -> Vec<#krate::Value> { <Self as #krate::Finite>::VARIANTS.iter().map(|(_, s)| #krate::Value::Text(s.to_string())).collect() }
        }
        #krate::mithaq_scalar!(#name);
        #krate::mithaq_eq_plain!(#name);
        impl<'a> #krate::__private::Plain<'a> for #name {
            type Kit = #krate::__private::Few<#name>;
            fn from_value(v: &'a #krate::__private::Value) -> Self {
                let t = match v { #krate::__private::Value::Text(t) => t.as_str(), _ => "" };
                <Self as #krate::Finite>::VARIANTS.iter().find(|(_, s)| *s == t).map(|(x, _)| *x).unwrap_or_else(|| panic!("fault: `{t}` is no {}", stringify!(#name)))
            }
            fn to_value(self) -> #krate::__private::Value { #krate::__private::Value::Text(<Self as #krate::Finite>::stored(&self).to_string()) }
        }
    }
    .into()
}

/// Derives structured JSON payload encoding for a struct or enum, for use with `mithaq::hooks`.
pub fn payload(item: TokenStream) -> TokenStream {
    let krate = krate();
    let d = parse_macro_input!(item as DeriveInput);
    let name = &d.ident;
    let lit = name.to_string();
    if let Data::Enum(e) = &d.data {
        return payload_enum(&d, e);
    }
    let Data::Struct(s) = &d.data else {
        return syn::Error::new_spanned(&d, "mithaq: `#[derive(Payload)]` requires a struct or enum").to_compile_error().into();
    };
    let Fields::Named(named) = &s.fields else {
        return syn::Error::new_spanned(&s.fields, "mithaq: `#[derive(Payload)]` requires named fields").to_compile_error().into();
    };
    let mut keys = Vec::new();
    let mut args = Vec::new();
    for f in &named.named {
        let i = f.ident.clone().unwrap();
        let key = match f.attrs.iter().find(|a| a.path().is_ident("stored_as")) {
            Some(a) => match a.parse_args::<syn::LitStr>() {
                Ok(l) => l.value(),
                Err(e) => return e.to_compile_error().into(),
            },
            None => i.to_string(),
        };
        keys.push(key);
        args.push(quote!(#krate::__private::FieldValue::expr(&self.#i)));
    }
    quote! {
        impl #krate::__private::Payload for #name {
            const NAME: &'static str = #lit;
            const KEYS: &'static [&'static str] = &[#(#keys),*];
            fn args(&self) -> Vec<#krate::__private::Expr> { vec![#(#args),*] }
        }
    }
    .into()
}

fn stored_key(f: &syn::Field) -> Result<String, syn::Error> {
    match f.attrs.iter().find(|a| a.path().is_ident("stored_as")) {
        Some(a) => a.parse_args::<syn::LitStr>().map(|l| l.value()),
        None => Ok(f.ident.as_ref().unwrap().to_string()),
    }
}

fn payload_enum(d: &DeriveInput, e: &syn::DataEnum) -> TokenStream {
    let krate = krate();
    let name = &d.ident;
    let Some(k) = d.attrs.iter().find(|a| a.path().is_ident("payload")).and_then(|a| arg(&args(a.parse_args().ok()?), "kind")) else {
        return syn::Error::new_spanned(name, "#[derive(Payload)] on an enum needs #[payload(kind = K)]: the stored kind's enum").to_compile_error().into();
    };
    let mut arms = Vec::new();
    for v in &e.variants {
        let vi = &v.ident;
        let vl = vi.to_string();
        let Fields::Named(named) = &v.fields else {
            return syn::Error::new_spanned(v, "a payload's variant has named fields").to_compile_error().into();
        };
        let fi: Vec<&Ident> = named.named.iter().map(|f| f.ident.as_ref().unwrap()).collect();
        if v.attrs.iter().any(|a| a.path().is_ident("given")) {
            arms.push(quote!((#name::#vi { kind, .. }, 0) => #krate::__private::FieldValue::expr(kind)));
            arms.push(quote!((#name::#vi { data, .. }, _) => #krate::__private::FieldValue::expr(data)));
            continue;
        }
        let mut keys = Vec::new();
        for f in &named.named {
            match stored_key(f) {
                Ok(key) => keys.push(key),
                Err(e) => return e.to_compile_error().into(),
            }
        }
        arms.push(quote!((#name::#vi { .. }, 0) => #krate::__private::FieldValue::expr(&<#krate::__private::KitVal<#k>>::from(#k::#vi))));
        arms.push(quote!((#name::#vi { #(#fi),* }, _) => #krate::__private::FieldValue::expr(&#krate::__private::Raw::of_parts(#vl, &[#(#keys),*], vec![#(#krate::__private::FieldValue::expr(#fi)),*]))));
    }
    quote! {
        impl #krate::__private::MultiField for #name {
            const TYS: &'static [#krate::__private::Ty] = &[<#krate::__private::KitVal<#k> as #krate::__private::FieldValue>::TY, #krate::__private::Ty::Raw];
            fn expr(&self, n: usize) -> #krate::__private::Expr {
                match (self, n) { #(#arms,)* }
            }
            fn domain(n: usize) -> Vec<#krate::__private::Value> {
                if n == 0 { <#krate::__private::KitVal<#k> as #krate::__private::FieldValue>::domain() } else { vec![] }
            }
        }
    }
    .into()
}

/// Derives `mithaq::Rejection` for a deed's rejection enum.
///
/// Enum attributes:
/// - `#[from(Fault)]` or `#[from(Fault, prefix = Prefix)]`: generates `From<Fault>` by matching
///   each unit variant whose name starts with `Prefix` against `Fault::<Rest>`. Mark non-fault
///   variants that share the prefix with `#[from_skip]`.
///
/// Variant attributes:
/// - `#[from(Fault::Variant, ..)]`: maps specific fault variants.
/// - `#[from_skip]`: excludes a variant from enum-level `#[from(..)]` prefix matching.
pub fn rejection(item: TokenStream) -> TokenStream {
    let krate = krate();
    let d = parse_macro_input!(item as DeriveInput);
    let name = &d.ident;
    let Data::Enum(e) = &d.data else {
        return syn::Error::new_spanned(&d, "mithaq: `#[derive(Rejection)]` requires an enum").to_compile_error().into();
    };
    let mut enum_froms: Vec<(syn::Path, Option<syn::Ident>)> = Vec::new();
    for at in d.attrs.iter().filter(|a| a.path().is_ident("from")) {
        let parsed = at.parse_args_with(|input: syn::parse::ParseStream| {
            let fault: syn::Path = input.parse()?;
            let mut prefix: Option<syn::Ident> = None;
            if input.peek(syn::Token![,]) {
                let _: syn::Token![,] = input.parse()?;
                if !input.is_empty() {
                    let key: syn::Ident = input.parse()?;
                    if key != "prefix" {
                        return Err(syn::Error::new_spanned(&key, format!("#[from(..)]: unknown argument `{key}` (expected `prefix = <Ident>`)")));
                    }
                    let _: syn::Token![=] = input.parse()?;
                    prefix = Some(input.parse()?);
                    if input.peek(syn::Token![,]) {
                        let _: syn::Token![,] = input.parse()?;
                    }
                }
            }
            if !input.is_empty() {
                return Err(syn::Error::new(input.span(), "#[from(..)]: unexpected trailing tokens"));
            }
            Ok((fault, prefix))
        });
        match parsed {
            Ok(pair) => enum_froms.push(pair),
            Err(err) => return err.to_compile_error().into(),
        }
    }
    let mut skipped: Vec<bool> = Vec::with_capacity(e.variants.len());
    let mut variant_froms: Vec<(String, syn::Path, Vec<(syn::Ident, syn::Ident)>)> = Vec::new();
    for v in &e.variants {
        let mut is_skip = false;
        for at in v.attrs.iter().filter(|a| a.path().is_ident("from_skip")) {
            if !matches!(at.meta, syn::Meta::Path(_)) {
                return syn::Error::new_spanned(at, "#[from_skip] takes no arguments").to_compile_error().into();
            }
            is_skip = true;
        }
        skipped.push(is_skip);
        for at in v.attrs.iter().filter(|a| a.path().is_ident("from")) {
            if !matches!(v.fields, Fields::Unit) {
                return syn::Error::new_spanned(at, "#[from(..)] on a variant requires a unit variant").to_compile_error().into();
            }
            let ps = match at.parse_args_with(syn::punctuated::Punctuated::<syn::Path, syn::Token![,]>::parse_terminated) {
                Ok(ps) => ps,
                Err(err) => return err.to_compile_error().into(),
            };
            for p in ps {
                if p.segments.len() < 2 {
                    return syn::Error::new_spanned(&p, "#[from(..)] on a variant expects `FaultType::Variant`").to_compile_error().into();
                }
                let mut fault_ty = p.clone();
                let fault_var = fault_ty.segments.pop().unwrap().ident;
                let _ = fault_ty.segments.pop_punct();
                let key = quote!(#fault_ty).to_string();
                if let Some((_, _, arms)) = variant_froms.iter_mut().find(|(k, _, _)| k == &key) {
                    arms.push((fault_var, v.ident.clone()));
                } else {
                    variant_froms.push((key, fault_ty, vec![(fault_var, v.ident.clone())]));
                }
            }
        }
    }
    let mut from_impls = Vec::new();
    for (fault, prefix) in enum_froms {
        let pfx = prefix.as_ref().map(|i| i.to_string()).unwrap_or_default();
        let mut arms = Vec::new();
        for (v, &skip) in e.variants.iter().zip(skipped.iter()) {
            if skip || !matches!(v.fields, Fields::Unit) {
                continue;
            }
            let v_str = v.ident.to_string();
            if let Some(rest) = v_str.strip_prefix(&pfx) {
                if rest.is_empty() {
                    return syn::Error::new_spanned(&v.ident, format!("#[from(.., prefix = {pfx})]: variant `{v_str}` has nothing after prefix")).to_compile_error().into();
                }
                let fault_var = format_ident!("{}", rest, span = v.ident.span());
                let target_var = &v.ident;
                arms.push(quote!(#fault::#fault_var => Self::#target_var));
            }
        }
        from_impls.push(quote! {
            impl ::core::convert::From<#fault> for #name {
                fn from(f: #fault) -> Self {
                    match f {
                        #(#arms,)*
                    }
                }
            }
        });
    }
    for (_, fault_ty, arms) in variant_froms {
        let match_arms = arms.into_iter().map(|(fv, tv)| quote!(#fault_ty::#fv => Self::#tv));
        from_impls.push(quote! {
            impl ::core::convert::From<#fault_ty> for #name {
                fn from(f: #fault_ty) -> Self {
                    match f {
                        #(#match_arms,)*
                    }
                }
            }
        });
    }
    let names: Vec<String> = e.variants.iter().map(|v| v.ident.to_string()).collect();
    let codes = e.variants.iter().map(|v| {
        let (i, l) = (&v.ident, v.ident.to_string());
        quote!(#name::#i { .. } => #l)
    });
    let froms = e.variants.iter().filter(|v| matches!(v.fields, Fields::Unit)).map(|v| {
        let (i, l) = (&v.ident, v.ident.to_string());
        quote!(#l => Some(#name::#i))
    });
    quote! {
        impl #krate::Rejection for #name {
            const VARIANTS: &'static [&'static str] = &[#(#names),*];
            #[allow(unreachable_code, unreachable_patterns)]
            fn code(&self) -> &'static str { match *self { #(#codes,)* } }
            fn from_code(c: &str) -> Option<Self> { match c { #(#froms,)* _ => None } }
        }
        #(#from_impls)*
    }
    .into()
}
