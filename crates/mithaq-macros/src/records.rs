//! `#[message]` hook macro (re-exported under `mithaq::hooks`).

use proc_macro::TokenStream;
use proc_macro2::{TokenStream as TS, TokenTree};
use quote::{format_ident, quote};
use syn::{parse_macro_input, Fields, Ident, ItemStruct, Type};

use crate::util::{arg, args, check_args, krate};

struct FieldDecl {
    attrs: Vec<syn::Attribute>,
    vis: syn::Visibility,
    ident: Ident,
    ty: Type,
    split: Vec<String>,
}

fn fields_of(s: &ItemStruct) -> syn::Result<Vec<FieldDecl>> {
    let Fields::Named(named) = &s.fields else {
        return Err(syn::Error::new_spanned(s, "mithaq: a message must be a struct with named fields"));
    };
    named
        .named
        .iter()
        .map(|f| {
            let split = match f.attrs.iter().find(|a| a.path().is_ident("stored_as")) {
                Some(a) => {
                    let ts: TS = a.parse_args().map_err(|_| syn::Error::new_spanned(a, "#[stored_as(column, ..)]"))?;
                    ts.into_iter().filter_map(|t| if let TokenTree::Ident(i) = t { Some(i.to_string()) } else { None }).collect()
                }
                None => Vec::new(),
            };
            let attrs = f.attrs.iter().filter(|a| !a.path().is_ident("stored_as")).cloned().collect();
            Ok(FieldDecl { attrs, vis: f.vis.clone(), ident: f.ident.clone().unwrap(), ty: f.ty.clone(), split })
        })
        .collect()
}

fn has_derive_clone(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|at| {
        if !at.path().is_ident("derive") {
            return false;
        }
        let mut found = false;
        let _ = at.parse_nested_meta(|meta| {
            if meta.path.segments.last().is_some_and(|s| s.ident == "Clone") {
                found = true;
            }
            Ok(())
        });
        found
    })
}

fn held_struct(s: &ItemStruct, fs: &[FieldDecl]) -> TS {
    let krate = krate();
    let attrs = &s.attrs;
    let vis = &s.vis;
    let name = &s.ident;
    let decls = fs.iter().map(|f| {
        let (a, v, i, t) = (&f.attrs, &f.vis, &f.ident, &f.ty);
        if !f.split.is_empty() {
            return quote!(#(#a)* #v #i: #t);
        }
        quote!(#(#a)* #v #i: #krate::__private::KitVal<#t>)
    });
    let derive_clone = if has_derive_clone(attrs) { quote!() } else { quote!(#[derive(Clone)]) };
    quote!(#(#attrs)* #derive_clone #vis struct #name { #(#decls),* })
}

/// Declares a fire-and-forget message sent by an arena after a committing deed.
pub fn message(attr: TokenStream, item: TokenStream) -> TokenStream {
    let krate = krate();
    let attr_ts: TS = attr.into();
    if let Err(e) = check_args(&attr_ts, "message", &["arena"]) {
        return e.to_compile_error().into();
    }
    let a = args(attr_ts);
    let s = parse_macro_input!(item as ItemStruct);
    let Some(arena) = arg(&a, "arena") else {
        return syn::Error::new_spanned(&s.ident, "#[message(arena = Arena)]: missing `arena`").to_compile_error().into();
    };
    let fs = match fields_of(&s) {
        Ok(fs) => fs,
        Err(e) => return e.to_compile_error().into(),
    };
    let name = &s.ident;
    let vis = &s.vis;
    let rec = format_ident!("{}Rec", name);
    let lit = name.to_string();
    let decl = held_struct(&s, &fs);
    let field_tys = fs.iter().flat_map(|f| {
        let (l, t) = (f.ident.to_string(), &f.ty);
        if !f.split.is_empty() {
            return f.split.iter().enumerate().map(|(n, c)| quote!((#c, <#t as #krate::__private::MultiField>::TYS[#n]))).collect::<Vec<_>>();
        }
        vec![quote!((#l, <#krate::__private::KitVal<#t> as #krate::__private::FieldValue>::TY))]
    });
    let values = fs.iter().flat_map(|f| {
        let (i, l, t) = (&f.ident, f.ident.to_string(), &f.ty);
        if !f.split.is_empty() {
            return f.split.iter().enumerate().map(|(n, c)| quote!((#c.to_string(), <#t as #krate::__private::MultiField>::expr(&self.#i, #n)))).collect::<Vec<_>>();
        }
        vec![quote!((#l.to_string(), #krate::__private::FieldValue::expr(&self.#i)))]
    });
    quote! {
        #decl
        #[doc(hidden)]
        #[derive(Clone)]
        #vis struct #rec(pub #krate::__private::RecRef);
        impl #krate::__private::FromRef for #rec {
            fn from_ref(r: #krate::__private::RecRef) -> Self { #rec(r) }
            fn rec_ref(&self) -> &#krate::__private::RecRef { &self.0 }
        }
        impl #name {
            /// Sent after the commit, only if it commits.
            pub fn send(msg: #name) -> #krate::__private::SpecOf<#name> { #krate::__private::SpecOf::new(#krate::__private::send(msg)) }
        }
        impl #krate::__private::CommitsIn<#arena> for #name {}
        impl #krate::Kind for #name {
            type Arena = #arena;
            type Rec = #rec;
            type Guard = #krate::__private::Free;
            const INFO: &'static #krate::__private::KindInfo = &#krate::__private::KindInfo {
                name: #lit,
                arena: <#arena as #krate::Arena>::NAME,
                key: &[],
                fields: &[#(#field_tys),*],
                refs: &[],
                outbox: false,
                message: true,
                optional: &[],
                outside: <#arena as #krate::Arena>::OUTSIDE,
            };
            fn values(&self) -> Vec<(String, #krate::__private::Expr)> { vec![#(#values),*] }
        }
    }
    .into()
}
