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

/// Declares a fire-and-forget post-commit message sent by an arena/store after a committing deed.
///
/// - **Mithaq 0.2 form:** `#[message(in = MyStore, channel = "notices")]` (where `channel` is
///   optional and defaults to the struct's snake_case name). Generates a typestate builder
///   `Msg::new().field(..)`, `KindSpec` (for `app! { kinds: [.., Msg] }`), and `MessageKind`
///   for `world.notify(Msg::new()..)`.
/// - **Legacy 0.1 form:** `#[message(arena = MyArena)]` (uses `KitVal<T>` fields and `Msg::send`).
pub fn message(attr: TokenStream, item: TokenStream) -> TokenStream {
    let krate = krate();
    let attr_ts: TS = attr.into();
    if let Err(e) = check_args(&attr_ts, "message", &["arena", "in", "channel"]) {
        return e.to_compile_error().into();
    }
    let a = args(attr_ts);
    let s = parse_macro_input!(item as ItemStruct);
    if let Some(store_ty) = arg(&a, "in") {
        return message_v2(&s, store_ty, arg(&a, "channel"));
    }
    let Some(arena) = arg(&a, "arena") else {
        return syn::Error::new_spanned(&s.ident, "#[message(in = Store, channel = \"..\")] or #[message(arena = Arena)]: missing `in` or `arena`").to_compile_error().into();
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
        impl #krate::MessageKind for #name {}
        impl #krate::IntoRecord<#name> for #name {
            fn into_values(self) -> ::std::vec::Vec<(::std::string::String, #krate::support::Expr)> {
                <#name as #krate::Kind>::values(&self)
            }
        }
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

fn to_snake_case(s: &str) -> String {
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if ch.is_uppercase() {
            if i > 0 {
                out.push('_');
            }
            for c in ch.to_lowercase() {
                out.push(c);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn unwrap_option_ty(ty: &Type) -> Option<&Type> {
    let Type::Path(tp) = ty else { return None };
    let seg = tp.path.segments.last()?;
    if seg.ident != "Option" {
        return None;
    }
    let syn::PathArguments::AngleBracketed(ab) = &seg.arguments else { return None };
    if ab.args.len() != 1 {
        return None;
    }
    match &ab.args[0] {
        syn::GenericArgument::Type(inner) => Some(inner),
        _ => None,
    }
}

fn message_v2(s: &ItemStruct, store_ty: TS, channel_arg: Option<TS>) -> TokenStream {
    let fs = match fields_of(s) {
        Ok(fs) => fs,
        Err(e) => return e.to_compile_error().into(),
    };
    let name = &s.ident;
    let vis = &s.vis;
    let attrs = &s.attrs;
    let name_str = name.to_string();
    let rec_ty = format_ident!("{}Rec", name);
    let builder_ty = format_ident!("{}Builder", name);

    let channel_str = match channel_arg {
        Some(ts) => match syn::parse2::<syn::LitStr>(ts.clone()) {
            Ok(ls) => ls.value(),
            Err(_) => {
                return syn::Error::new_spanned(ts, "#[message(channel = \"..\")]: expected a string literal")
                    .to_compile_error()
                    .into();
            }
        },
        None => to_snake_case(&name_str),
    };

    let total_fields = fs.len();
    let field_names_array: Vec<String> = fs.iter().map(|f| f.ident.to_string()).collect();
    let field_tys: Vec<TS> = fs
        .iter()
        .map(|f| {
            let l = f.ident.to_string();
            let t = &f.ty;
            quote!((#l, <#t as ::mithaq::Stored>::TY))
        })
        .collect();
    let optional_lits: Vec<String> = fs
        .iter()
        .filter(|f| unwrap_option_ty(&f.ty).is_some())
        .map(|f| f.ident.to_string())
        .collect();
    let struct_values: Vec<TS> = fs
        .iter()
        .map(|f| {
            let i = &f.ident;
            let l = i.to_string();
            quote!((#l.to_string(), ::mithaq::support::Expr::Lit(::mithaq::Stored::to_value(&self.#i))))
        })
        .collect();

    let mut req_indices = Vec::new();
    for (idx, f) in fs.iter().enumerate() {
        if unwrap_option_ty(&f.ty).is_none() {
            req_indices.push(idx);
        }
    }
    let builder_generic_params: Vec<Ident> = req_indices.iter().map(|i| format_ident!("F{i}")).collect();
    let builder_generic_decls: Vec<TS> = builder_generic_params.iter().map(|p| quote!(const #p: bool = false)).collect();
    let builder_generic_impl: Vec<TS> = builder_generic_params.iter().map(|p| quote!(const #p: bool)).collect();
    let builder_generic_args: Vec<TS> = builder_generic_params.iter().map(|p| quote!(#p)).collect();
    let builder_all_false: Vec<TS> = req_indices.iter().map(|_| quote!(false)).collect();
    let builder_all_true: Vec<TS> = req_indices.iter().map(|_| quote!(true)).collect();

    let mut setters = Vec::new();
    for (idx, f) in fs.iter().enumerate() {
        let fi = &f.ident;
        let ft = &f.ty;
        let out_args: Vec<TS> = req_indices
            .iter()
            .zip(&builder_generic_params)
            .map(|(ri, p)| if *ri == idx { quote!(true) } else { quote!(#p) })
            .collect();
        if let Some(inner_ty) = unwrap_option_ty(ft) {
            setters.push(quote! {
                pub fn #fi(mut self, v: impl ::mithaq::IntoOptVal<#inner_ty>) -> #builder_ty<#(#out_args),*> {
                    self.slots[#idx] = ::core::option::Option::Some(::mithaq::IntoOptVal::into_opt_val(v).to_expr());
                    #builder_ty { slots: self.slots }
                }
            });
        } else {
            setters.push(quote! {
                pub fn #fi(mut self, v: impl ::mithaq::IntoVal<#ft>) -> #builder_ty<#(#out_args),*> {
                    self.slots[#idx] = ::core::option::Option::Some(::mithaq::IntoVal::into_val(v).to_expr());
                    #builder_ty { slots: self.slots }
                }
            });
        }
    }

    let plain_fields = fs.iter().map(|f| {
        let (a, v, i, t) = (&f.attrs, &f.vis, &f.ident, &f.ty);
        quote!(#(#a)* #v #i: #t)
    });
    let derive_clone = if has_derive_clone(attrs) { quote!() } else { quote!(#[derive(Clone)]) };

    quote! {
        #(#attrs)*
        #derive_clone
        #vis struct #name {
            #(#plain_fields),*
        }

        #[doc(hidden)]
        #[derive(Clone)]
        #vis struct #rec_ty(pub ::mithaq::support::RecRef);

        impl ::mithaq::support::FromRef for #rec_ty {
            fn from_ref(r: ::mithaq::support::RecRef) -> Self { #rec_ty(r) }
            fn rec_ref(&self) -> &::mithaq::support::RecRef { &self.0 }
        }

        #vis struct #builder_ty<#(#builder_generic_decls),*> {
            slots: [::core::option::Option<::mithaq::support::Expr>; #total_fields],
        }

        impl<#(#builder_generic_impl),*> ::mithaq::ops::MithaqSetter for #builder_ty<#(#builder_generic_args),*> {}

        #[allow(dead_code)]
        impl<#(#builder_generic_impl),*> #builder_ty<#(#builder_generic_args),*> {
            #(#setters)*
        }

        impl ::mithaq::IntoRecord<#name> for #builder_ty<#(#builder_all_true),*> {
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

        #[allow(dead_code)]
        impl #name {
            /// Starts a typestate builder for this post-commit message.
            pub fn new() -> #builder_ty<#(#builder_all_false),*> {
                #builder_ty {
                    slots: ::core::array::from_fn(|_| ::core::option::Option::None),
                }
            }
        }

        impl ::mithaq::support::CommitsIn<#store_ty> for #name {}
        impl ::mithaq::MessageKind for #name {}

        impl ::mithaq::Kind for #name {
            type Arena = #store_ty;
            type Rec = #rec_ty;
            type Guard = ::mithaq::support::Free;
            const INFO: &'static ::mithaq::support::KindInfo = &::mithaq::support::KindInfo {
                name: #name_str,
                arena: <#store_ty as ::mithaq::Arena>::NAME,
                key: &[],
                fields: &[#(#field_tys),*],
                refs: &[],
                outbox: false,
                message: true,
                optional: &[#(#optional_lits),*],
                outside: <#store_ty as ::mithaq::Arena>::OUTSIDE,
            };
            fn values(&self) -> ::std::vec::Vec<(::std::string::String, ::mithaq::support::Expr)> {
                ::std::vec![#(#struct_values),*]
            }
        }

        impl ::mithaq::KindKey for #name {
            type Key = ();
        }

        impl ::mithaq::KindSpec for #name {
            const SCHEMA: &'static ::mithaq::KindSchema = &::mithaq::KindSchema {
                name: #name_str,
                arena: <#store_ty as ::mithaq::Arena>::NAME,
                stored_as: #channel_str,
                key: &[],
                uniques: &[],
                references: &[],
                owner_field: ::core::option::Option::None,
                group_fields: &[],
                indexes: &[],
            };
        }
    }
    .into()
}
