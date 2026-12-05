use proc_macro::TokenStream;
use proc_macro2::{Ident, TokenStream as TS, TokenTree};
use quote::{format_ident, quote};
use syn::{parse_macro_input, ItemFn, ReturnType};

use crate::util::{arg, args, ident_of, is_punct, krate, snake};

// ---------------------------------------------------------------- state machines

/// Declares a state machine on an enum (`#[state_machine(kind = Kind, field = field)]`).
/// states, `#[initial]`, `#[to(A, B)]`, `#[terminal]` (`final` is a reserved word), `#[deletable]`
/// (an edge to the record's absence), `#[group(Name)]` on them. Two forms:
///
/// - **the field's own enum** (the enum is the stored type of `field`; `optional` where the field
/// is `Option<Enum>`, its null read as the machine's `[*]`): the declaration `Enum::MACHINE`, as
/// `mithaq::machine::Machine` data, plus the typestate: a marker type per state in the module
/// `enum_name`, `rec.state()` (an enum of `In<Marker>` to match on), `In<S>::to::<T>()` only where
/// the edge `S → T` is declared (`#[diagnostic::on_unimplemented]` names the edges that are), and
/// `rec.try_to::<Enum>(target)` (`mithaq::machine::Moves`) for a target computed at request time.
/// - **a projection** (any variant has `#[when(..)]` or `#[absent]`): the state is read from a
/// field that is not the enum (`#[when(None)]`, `#[when(Some)]` for a nullable instant,
/// `#[when(true)]` for a flag, `#[when("text")]`), `#[absent]` names the record's absence as a
/// state. The declaration only: no typestate (a move there writes the state's own data, an
/// instant, or inserts and deletes the record).
pub fn state_machine(attr: TokenStream, item: TokenStream) -> TokenStream {
    let krate = krate();
    let a = args(attr.into());
    let mut e = parse_macro_input!(item as syn::ItemEnum);
    let err = |m: String| syn::Error::new_spanned(&e.ident, format!("#[state_machine(..)]: {m}")).to_compile_error();
    let Some(kind) = arg(&a, "kind") else { return err("`kind = Kind` is missing".into()).into() };
    // `fields = [a, b]`: the state is a function of these fields (`#[state_of(Kind)]`)
    let by_fn: Option<Vec<String>> = arg(&a, "fields").map(|ts| {
        let ts: Vec<TokenTree> = ts.into_iter().collect();
        match ts.first() {
            Some(TokenTree::Group(g)) => args(g.stream()).into_iter().map(|(n, _)| n).collect(),
            _ => vec![],
        }
    });
    let field = match (arg(&a, "field"), &by_fn) {
        (Some(f), None) => f.to_string(),
        (None, Some(fs)) => fs.join(", "),
        _ => return err("`field = name` (the state is one field's) or `fields = [a, b]` (a function of these, `#[state_of(Kind)]`)".into()).into(),
    };
    let optional = a.iter().any(|(n, _)| n == "optional");
    if let Some((bad, _)) = a.iter().find(|(n, _)| !["kind", "field", "fields", "optional", "name", "read", "opaque", "method"].contains(&n.as_str())) {
        return err(format!("unknown argument `{bad}` (kind, field, fields, optional, name, read, opaque, method)")).into();
    }
    let ename = e.ident.clone();
    let mname = arg(&a, "name").map(|n| n.to_string()).unwrap_or_else(|| ename.to_string());
    let kind_s = kind.to_string();

    struct St {
        ident: Ident,
        initial: bool,
        terminal: bool,
        deletable: bool,
        absent: bool,
        to: Vec<String>,
        groups: Vec<String>,
        when: Option<TS>,
        dead_end: Option<String>,
        data: Vec<String>,
        /// `#[deadline(Duration, then = S, from = field)]` or `#[deadline(at =
        /// field, then = S)]`: the deadline's instant (an expression of `rec`), its text, and `S`;
        /// And the field it is an instant of.
        deadline: Option<(TS, String, Ident, String)>,
    }
    let mut sts = Vec::new();
    for v in e.variants.iter_mut() {
        let mut s = St { ident: v.ident.clone(), initial: false, terminal: false, deletable: false, absent: false, to: vec![], groups: vec![], when: None, dead_end: None, data: vec![], deadline: None };
        let mut kept = Vec::new();
        for at in std::mem::take(&mut v.attrs) {
            let p = at.path();
            let names = |at: &syn::Attribute| -> Vec<String> { at.parse_args::<TS>().map(|ts| args(ts).into_iter().map(|(n, _)| n).collect()).unwrap_or_default() };
            if p.is_ident("initial") {
                s.initial = true;
            } else if p.is_ident("terminal") {
                s.terminal = true;
            } else if p.is_ident("deletable") {
                s.deletable = true;
            } else if p.is_ident("absent") {
                s.absent = true;
            } else if p.is_ident("to") {
                s.to.extend(names(&at));
            } else if p.is_ident("group") {
                s.groups.extend(names(&at));
            } else if p.is_ident("when") {
                s.when = at.parse_args::<TS>().ok();
            } else if p.is_ident("data") {
                s.data.extend(names(&at));
            } else if p.is_ident("deadline") {
                let ts: TS = match at.parse_args() {
                    Ok(t) => t,
                    Err(e) => return e.to_compile_error().into(),
                };
                // the duration (an expression, first) and the named arguments
                let tt: Vec<TokenTree> = ts.into_iter().collect();
                let parts: Vec<TS> = tt.split(|t| is_punct(Some(t), ',')).map(|p| p.iter().cloned().collect()).collect();
                let named = |k: &str| parts.iter().find_map(|p| {
                    let v: Vec<TokenTree> = p.clone().into_iter().collect();
                    (ident_of(v.first()).as_deref() == Some(k) && is_punct(v.get(1), '=')).then(|| v[2..].iter().cloned().collect::<TS>())
                });
                let bad = || syn::Error::new_spanned(&at, "#[deadline(Duration, then = State, from = field)] or #[deadline(at = field, then = State)]").to_compile_error();
                let Some(then) = named("then").and_then(|t| syn::parse2::<Ident>(t).ok()) else { return bad().into() };
                let d = match (named("at"), named("from")) {
                    (Some(f), None) => (quote!(rec.#f()), format!("at {f}"), f.to_string()),
                    (None, Some(f)) => {
                        let dur = parts[0].clone();
                        (quote!(rec.#f() + (#dur)), format!("{} after {f}", dur.to_string().replace(" :: ", "::").replace(" (", "(")), f.to_string())
                    }
                    _ => return bad().into(),
                };
                s.deadline = Some((d.0, d.1, then, d.2));
            } else if p.is_ident("dead_end") {
                match at.parse_args::<syn::LitStr>() {
                    Ok(l) => s.dead_end = Some(l.value()),
                    Err(e) => return e.to_compile_error().into(),
                }
            } else {
                kept.push(at);
            }
        }
        v.attrs = kept;
        sts.push(s);
    }
    let names: Vec<String> = sts.iter().map(|s| s.ident.to_string()).collect();
    for s in &sts {
        if let Some(bad) = s.to.iter().find(|t| !names.contains(t)) {
            return syn::Error::new_spanned(&s.ident, format!("#[to({bad})]: `{bad}` is no state of `{ename}` (its states: {})", names.join(", "))).to_compile_error().into();
        }
    }
    let projection = by_fn.is_none() && sts.iter().any(|s| s.when.is_some() || s.absent);
    let absent = sts.iter().find(|s| s.absent).map(|s| s.ident.to_string());
    let star = absent.clone().unwrap_or_else(|| "[*]".into());
    // (kernel) a deadline's `then`: no stored state, read at the request's time
    let timed: Vec<String> = sts.iter().filter_map(|s| s.deadline.as_ref().map(|d| d.2.to_string())).collect();
    for s in sts.iter().filter(|s| s.deadline.is_some()) {
        let then = &s.deadline.as_ref().unwrap().2;
        if !projection {
            return syn::Error::new_spanned(&s.ident, "#[deadline(..)] is read on a projection's state (`#[when(..)]`)").to_compile_error().into();
        }
        match sts.iter().find(|t| t.ident == *then) {
            Some(t) if t.when.is_none() && !t.absent && t.ident != s.ident => {}
            _ => return syn::Error::new_spanned(then, format!("#[deadline(.., then = {then})]: `{then}` is a state of `{ename}` with no `#[when]`: it is read at the request's time, never stored")).to_compile_error().into(),
        }
    }
    let present: Vec<&St> = sts.iter().filter(|s| !s.absent && !timed.contains(&s.ident.to_string())).collect();

    // a state's value, and its condition, as the declaration names them
    let mut values: Vec<TS> = Vec::new();
    let mut whens: Vec<TS> = Vec::new();
    if optional && !projection {
        values.push(quote!(#krate::__private::V::Null));
    }
    for s in present.iter().filter(|_| by_fn.is_none()) {
        let (v, is) = match &s.when {
            None if projection => return syn::Error::new_spanned(&s.ident, "a projection's state says its value: #[when(None | Some | true | false | \"text\")]").to_compile_error().into(),
            None => {
                let t = snake(&s.ident.to_string());
                (quote!(#krate::__private::V::Text(#t)), quote!(#krate::__private::Is::Eq(#krate::__private::V::Text(#t))))
            }
            Some(w) => match w.to_string().as_str() {
                "None" => (quote!(#krate::__private::V::Null), quote!(#krate::__private::Is::Null)),
                "Some" => (quote!(#krate::__private::V::Some), quote!(#krate::__private::Is::Some)),
                "true" | "false" => (quote!(#krate::__private::V::Bool(#w)), quote!(#krate::__private::Is::Eq(#krate::__private::V::Bool(#w)))),
                _ => (quote!(#krate::__private::V::Text(#w)), quote!(#krate::__private::Is::Eq(#krate::__private::V::Text(#w)))),
            },
        };
        values.push(v);
        whens.push(is);
    }
    let state_decls = present.iter().zip(&whens).map(|(s, is)| {
        let n = s.ident.to_string();
        quote!(#krate::__private::State { name: #n, when: &[(#field, #is)] })
    });
    let mut edges: Vec<(String, String)> = Vec::new();
    // creations, then moves, then deletions (each in the variants' order)
    edges.extend(sts.iter().filter(|s| s.initial).map(|s| (star.clone(), s.ident.to_string())));
    // a deadline's edge, after its state's own moves: `S → then`, the clock's
    edges.extend(sts.iter().flat_map(|s| s.to.iter().map(|t| (s.ident.to_string(), t.clone())).chain(s.deadline.as_ref().map(|d| (s.ident.to_string(), d.2.to_string())))));
    edges.extend(sts.iter().filter(|s| s.deletable).map(|s| (s.ident.to_string(), star.clone())));
    let edge_ts: Vec<TS> = edges.iter().map(|(f, t)| quote!((#f, #t))).collect();
    let finals: Vec<String> = sts.iter().filter(|s| s.terminal).map(|s| s.ident.to_string()).collect();
    let dead_ends: Vec<TS> = sts.iter().filter_map(|s| s.dead_end.as_ref().map(|w| (s.ident.to_string(), w))).map(|(n, w)| quote!((#n, #w))).collect();
    let mut groups: Vec<(String, Vec<String>)> = Vec::new();
    for s in &sts {
        for g in &s.groups {
            match groups.iter_mut().find(|(n, _)| n == g) {
                Some((_, m)) => m.push(s.ident.to_string()),
                None => groups.push((g.clone(), vec![s.ident.to_string()])),
            }
        }
    }
    let group_ts: Vec<TS> = groups.iter().map(|(g, m)| quote!((#g, &[#(#m),*]))).collect();
    let read = if let Some(r) = arg(&a, "read") {
        let r: syn::LitStr = match syn::parse2(r) {
            Ok(r) => r,
            Err(e) => return e.to_compile_error().into(),
        };
        r.value()
    } else if by_fn.is_some() {
        format!("several fields: {field}")
    } else if projection {
        format!("a projection of {field}{}", if absent.is_some() { ", and whether a row exists" } else { "" })
    } else {
        format!("one enum field ({field}{})", if optional { ", its null outside the machine" } else { "" })
    };
    let hatches: Vec<TS> = match arg(&a, "opaque") {
        None => vec![],
        Some(ts) => {
            let ts: Vec<TokenTree> = ts.into_iter().collect();
            match (ts.first(), ts.get(1)) {
                (Some(TokenTree::Ident(h)), Some(TokenTree::Group(g))) => {
                    let h = h.to_string();
                    let inner: Vec<TokenTree> = g.stream().into_iter().collect();
                    if let [TokenTree::Group(arr)] = &inner[..] {
                        if arr.delimiter() == proc_macro2::Delimiter::Bracket {
                            let mut variants = Vec::new();
                            let mut cur: Vec<TokenTree> = Vec::new();
                            for t in arr.stream().into_iter().chain(std::iter::once(TokenTree::Punct(proc_macro2::Punct::new(',', proc_macro2::Spacing::Alone)))) {
                                match &t {
                                    TokenTree::Punct(p) if p.as_char() == ',' => {
                                        if !cur.is_empty() {
                                            let path: TS = cur.drain(..).collect();
                                            variants.push(quote!(#krate::__private::V::Text((#path).__mithaq_stored())));
                                        }
                                    }
                                    _ => cur.push(t),
                                }
                            }
                            vec![quote!((#h, &[#(#variants),*]))]
                        } else {
                            let vs = args(g.stream()).into_iter().map(|(n, _)| n);
                            vec![quote!((#h, &[#(#krate::__private::V::Text(#vs)),*]))]
                        }
                    } else {
                        let vs = args(g.stream()).into_iter().map(|(n, _)| n);
                        vec![quote!((#h, &[#(#krate::__private::V::Text(#vs)),*]))]
                    }
                }
                _ => return err("`opaque = name([Enum::Variant, ..])` or `opaque = name(value, ..)`: the values a named opaque function can give a state field".into()).into(),
            }
        }
    };
    let deadline_ts: Vec<TS> = sts.iter().filter_map(|s| s.deadline.as_ref().map(|(_, w, t, f)| {
        let (a, b) = (s.ident.to_string(), t.to_string());
        quote!((#a, #b, #w, #f))
    })).collect();
    let absent_ts = match &absent {
        Some(n) => quote!(Some(#n)),
        None => quote!(None),
    };
    let machine = quote! {
        #krate::__private::Machine {
            name: #mname,
            kind: #kind_s,
            read: #read,
            fields: &[(#field, &[#(#values),*])],
            states: &[#(#state_decls),*],
            absent: #absent_ts,
            edges: &[#(#edge_ts),*],
            finals: &[#(#finals),*],
            dead_ends: &[#(#dead_ends),*],
            groups: &[#(#group_ts),*],
            opaques: &[#(#hatches),*],
            deadlines: &[#(#deadline_ts),*],
        }
    };
    let field_checks: Vec<TS> = match &by_fn {
        Some(fs) => fs.iter().map(|f| { let fid = format_ident!("{}", f); quote!(let _ = #kind::#fid;) }).collect(),
        None => { let fid = format_ident!("{}", field); vec![quote!(let _ = #kind::#fid;)] }
    };
    let all_vids: Vec<&Ident> = sts.iter().map(|s| &s.ident).collect();
    let all_vnames: Vec<String> = all_vids.iter().map(|i| i.to_string()).collect();
    let machine_state_impl = quote! {
        const _: () = { #(#field_checks)* };
        impl #krate::__private::MachineState for #ename {
            type Kind = #kind;
            fn state_name(&self) -> &'static str { match self { #(#ename::#all_vids => #all_vnames,)* } }
        }
    };
    if projection {
        // (kernel) the state at the request's instant: the stored state, then its deadline
        let rec = format_ident!("{}Rec", kind_s);
        let fid = format_ident!("{}", field);
        let mut fns = TS::new();
        for s in sts.iter().filter(|s| s.deadline.is_some()) {
            let (when, text, then, _) = s.deadline.as_ref().unwrap();
            let ends = format_ident!("{}_ends", snake(&s.ident.to_string()));
            let past = format_ident!("{}", snake(&then.to_string()));
            let (sn, tn) = (s.ident.to_string(), then.to_string());
            let d1 = format!("When a record in `{sn}` is `{tn}`: {text}.");
            let d2 = format!("A record in `{sn}` is `{tn}` at `now` (no write moves it): `now >= {}_ends`.", snake(&sn));
            fns.extend(quote! {
                #[doc = #d1]
                pub fn #ends(rec: &#rec) -> #krate::__private::Instant { #when }
                #[doc = #d2]
                #[track_caller]
                pub fn #past(rec: &#rec, now: &#krate::__private::Instant) -> bool { *now >= Self::#ends(rec) }
            });
        }
        if !timed.is_empty() {
            // each stored state's test but the last's (it is what is left), its deadline after it
            let stored: Vec<&&St> = present.iter().collect();
            let mut body = TS::new();
            for (i, s) in stored.iter().enumerate().rev() {
                let id = &s.ident;
                let this = match &s.deadline {
                    Some((_, _, then, _)) => {
                        let past = format_ident!("{}", snake(&then.to_string()));
                        quote!(if Self::#past(rec, now) { #ename::#then } else { #ename::#id })
                    }
                    None => quote!(#ename::#id),
                };
                if i + 1 == stored.len() {
                    body = this;
                    continue;
                }
                let test = match s.when.as_ref().map(|w| w.to_string()).as_deref() {
                    Some("None") => quote!(rec.#fid().is_none().get()),
                    Some("Some") => quote!(rec.#fid().is_some().get()),
                    _ => return syn::Error::new_spanned(id, "#[deadline(..)]: the state is read here from `#[when(None)]` or `#[when(Some)]` only").to_compile_error().into(),
                };
                body = quote!(if #test { #this } else { #body });
            }
            let doc = format!("The state of a present record at the request's instant `now`: the stored state, moved by its deadline with no write.");
            fns.extend(quote! {
                #[doc = #doc]
                #[track_caller]
                pub fn at(rec: &#rec, now: &#krate::__private::Instant) -> #ename { #body }
            });
        }
        return quote! {
            #e
            #machine_state_impl
            impl #ename {
                /// The machine, as `mithaq::machine` data (generated by `#[state_machine]`).
                pub const MACHINE: #krate::__private::Machine = #machine;
                #fns
            }
        }
        .into();
    }

    // ---- the typestate (the field's own enum; or the state function's)
    if by_fn.is_some() && absent.is_some() {
        return err("a state function's machine has no `#[absent]` state (the record's absence is `[*]`)".into()).into();
    }
    let fn_fields: Vec<String> = by_fn.clone().unwrap_or_else(|| vec![field.clone()]);
    let present_names: Vec<String> = present.iter().map(|s| s.ident.to_string()).collect();
    let module = format_ident!("{}", snake(&ename.to_string()));
    let rec = format_ident!("{}Rec", kind_s);
    let field_id = format_ident!("{}", field.split(", ").next().unwrap_or_default());
    let vids: Vec<&Ident> = sts.iter().map(|s| &s.ident).collect();
    let wrap = |v: TS| if optional { quote!(Some(#v)) } else { v };
    let words: Vec<String> = kind_s.chars().enumerate().fold(String::new(), |mut o, (i, c)| {
        if c.is_uppercase() && i > 0 {
            o.push(' ');
        }
        o.extend(c.to_lowercase());
        o
    }).split(' ').map(String::from).collect();
    let noun = words.join(" ");
    let article = if noun.starts_with(['a', 'e', 'i', 'o', 'u']) { "an" } else { "a" };
    // `In<S>::to::<T>()` needs `T: FromS`, implemented for every state `T`; where `S → T` is no edge
    // the impl needs `(): SToT`, a trait with no impl whose own message names the move (a `{Self}`
    // in one message per source would print `model::order_status::Refunded`: rustc
    // shortens a name only where no other type is named so, and the enum's variants are)
    let per_state = sts.iter().map(|s| {
        let id = &s.ident;
        let n = id.to_string();
        let from_tr = format_ident!("From{}", id);
        let can = if s.to.is_empty() { format!("from `{n}` {article} {noun} goes nowhere") } else { format!("from `{n}` {article} {noun} can go to: {}", s.to.join(", ")) };
        let not_state = format!("`{{Self}}` is not a state of `{ename}`");
        let impls = sts.iter().map(|t| {
            let ti = &t.ident;
            let tn = ti.to_string();
            if s.to.contains(&tn) {
                quote!(impl<X> #from_tr<X> for #ti { const TO: super::#ename = super::#ename::#ti; })
            } else {
                let pair = format_ident!("{}To{}", id, ti);
                let message = format!("`{n} → {tn}` is not a transition of `{ename}`; {can}");
                let label = format!("not an edge of `{ename}`");
                quote! {
                    #[doc(hidden)]
                    #[diagnostic::on_unimplemented(message = #message, label = #label)]
                    pub trait #pair {}
                    impl<X: #pair> #from_tr<X> for #ti { const TO: super::#ename = super::#ename::#ti; }
                }
            }
        });
        let move_data: Vec<String> = s.data.iter().filter(|d| !fn_fields.contains(d)).cloned().collect();
        let set = wrap(quote!(T::TO));
        let to_body = if by_fn.is_some() {
            quote!(<T as #krate::__private::MoveData<super::#kind>>::apply(<super::#ename as #krate::__private::StateMachine>::write(&self.0, T::TO), data))
        } else {
            quote!(self.0.set(super::#kind::#field_id, #set))
        };
        let to_sig = if by_fn.is_some() {
            quote!(pub fn to<T: #from_tr + #krate::__private::MoveData<super::#kind>>(&self, data: <T as #krate::__private::MoveData<super::#kind>>::Args) -> #krate::__private::SetSpec<super::#kind>)
        } else {
            quote!(pub fn to<T: #from_tr>(&self) -> #krate::__private::SetSpec<super::#kind>)
        };
        // a state function's state: the data a move to it takes, typed by the fields
        let data_impl = if by_fn.is_some() {
            let ty_mod = format_ident!("__mithaq_{}_ty", snake(&kind_s));
            let fs: Vec<Ident> = s.data.iter().map(|f| format_ident!("{}", f)).collect();
            let fl: Vec<String> = s.data.clone();
            let vars: Vec<Ident> = (0..fs.len()).map(|k| format_ident!("d{}", k)).collect();
            let st_name = id.to_string();
            quote! {
                impl #krate::__private::MoveData<super::#kind> for #id {
                    type Args = (#(#krate::__private::KitVal<super::#ty_mod::#fs>,)*);
                    const FIELDS: &'static [&'static str] = &[#(#fl),*];
                    #[allow(unused_variables, unused_mut)]
                    fn apply(mut s: #krate::__private::SetSpec<super::#kind>, data: Self::Args) -> #krate::__private::SetSpec<super::#kind> {
                        let (#(#vars,)*) = data;
                        #( s = s.set(super::#kind::#fs, #vars); )*
                        s
                    }
                }
                impl #krate::__private::MachineNamed for #id { const NAME: &'static str = #st_name; }
            }
        } else {
            quote!()
        };
        let tr_doc = format!(" The states `{n}` may move to (for the others, the impl needs a trait nothing implements).");
        let to_doc = format!(" The move `{n} → T`, only where `{ename}` declares it: the write that sets `{field}` (add the other fields the move writes with `.set(..)`).");
        quote! {
            /// The state's marker.
            pub struct #id;
            impl #krate::__private::Moved for #id {
                const KIND: &'static str = <super::#kind as #krate::Kind>::INFO.name;
                // a move to this state sets the machine's fields and its data
                const FIELDS: &'static [&'static str] = &[#(#fn_fields,)* #(#move_data),*];
            }
            #data_impl
            #[doc = #tr_doc]
            #[diagnostic::on_unimplemented(message = #not_state)]
            pub trait #from_tr<X = ()> { const TO: super::#ename; }
            #(#impls)*
            impl In<#id> {
                #[doc = #to_doc]
                #to_sig {
                    #to_body
                }
            }
        }
    });
    let (state_ret, of_body, state_body) = if by_fn.is_some() {
        (
            quote!(#module::State),
            quote!(Some(<#ename as #krate::__private::StateOf>::state_of(rec))),
            quote!(match <#ename as #krate::__private::StateOf>::state_of(self) { #(#ename::#vids => #module::State::#vids(#module::In(self.clone(), ::core::marker::PhantomData)),)* }),
        )
    } else if optional {
        (
            quote!(Option<#module::State>),
            quote!(rec.#field_id().get()),
            quote!(match self.#field_id().get() { #(Some(#ename::#vids) => Some(#module::State::#vids(#module::In(self.clone(), ::core::marker::PhantomData))),)* None => None }),
        )
    } else {
        (
            quote!(#module::State),
            quote!(Some(rec.#field_id().get())),
            quote!(match self.#field_id().get() { #(#ename::#vids => #module::State::#vids(#module::In(self.clone(), ::core::marker::PhantomData)),)* }),
        )
    };
    let write = if by_fn.is_some() {
        quote! {{
            let mut s = #krate::__private::set_on::<#kind>(rec);
            for (f, e) in #krate::__private::fixed(&<Self as #krate::__private::StateMachine>::machine(), <Self as #krate::__private::StateMachine>::name(to)) {
                s = s.set_named(f, e);
            }
            s
        }}
    } else {
        let w = wrap(quote!(to));
        quote!(rec.set(#kind::#field_id, #w))
    };
    let data_ts: Vec<TS> = present.iter().map(|s| { let n = s.ident.to_string(); let d = &s.data; quote!((#n, &[#(#d),*])) }).collect();
    let select_in = if by_fn.is_some() {
        quote! {
            impl #kind {
                /// The records of the kind in the state `S` (and `pred`): typed `In<S>`,
                /// the state not asked again (the selection's predicate holds the state's condition).
                #[track_caller]
                pub fn select_in<S: #krate::__private::MachineNamed>(pred: impl Fn(&#rec) -> bool) -> #krate::__private::SelectIn<#kind, #module::In<S>> {
                    let sel = #krate::__private::select::<#kind>(move |r| pred(r) && #krate::__private::in_state(&<#ename as #krate::__private::StateMachine>::machine(), #krate::__private::FromRef::rec_ref(r), S::NAME).get());
                    #krate::__private::SelectIn::new(sel, |r| #module::In(r, ::core::marker::PhantomData))
                }
            }
        }
    } else {
        quote!()
    };
    let (machine_const, machine_fn) = if by_fn.is_some() {
        (
            quote! {
                impl #krate::__private::StateOf for #ename {
                    const SHAPE: #krate::__private::Shape = #krate::__private::Shape {
                        name: #mname,
                        kind: #kind_s,
                        read: #read,
                        fields: &[#(#fn_fields),*],
                        states: &[#(#present_names),*],
                        absent: None,
                        edges: &[#(#edge_ts),*],
                        finals: &[#(#finals),*],
                        dead_ends: &[#(#dead_ends),*],
                        groups: &[#(#group_ts),*],
                        opaques: &[#(#hatches),*],
                        data: &[#(#data_ts),*],
                    };
                    #[track_caller]
                    fn state_of(rec: &#rec) -> Self { #ename::__state_of(rec) }
                    fn state_of_at_own_lines(rec: &#rec) -> Self { #ename::__state_of_at_own_lines(rec) }
                }
            },
            quote! {{
                static M: ::std::sync::OnceLock<#krate::__private::Machine> = ::std::sync::OnceLock::new();
                *M.get_or_init(#krate::__private::derive::<#ename>)
            }},
        )
    } else {
        (
            quote! {
                impl #ename {
                    /// The machine, as `mithaq::machine` data (generated by `#[state_machine]`).
                    pub const MACHINE: #krate::__private::Machine = #machine;
                }
            },
            quote!(#ename::MACHINE),
        )
    };
    let vnames: Vec<String> = names.clone();
    // a state function's groups: `rec.counts_as_use`, a lazy yes/no on its fields
    let group_fns: Vec<TS> = if by_fn.is_some() {
        groups.iter().map(|(g, m)| {
            let f = format_ident!("{}", snake(g));
            let doc = format!(" (phase SM3) In the group `{g}` ({}): a lazy yes/no on the fields, asking nothing (`.get()` asks it).", m.join(", "));
            quote! {
                #[doc = #doc]
                pub fn #f(&self) -> #krate::__private::Few<bool> {
                    #krate::__private::in_group(&<#ename as #krate::__private::StateMachine>::machine(), #krate::__private::FromRef::rec_ref(self), #g)
                }
            }
        }).collect()
    } else {
        vec![]
    };
    // the record's method (`state` unless named: two machines of one kind)
    let method = arg(&a, "method").map(|m| format_ident!("{}", m.to_string())).unwrap_or_else(|| format_ident!("state"));
    let mod_doc = format!(" (phase SM2) The typestate of `{ename}` (generated by `#[state_machine]`).");
    let state_doc = format!(" (phase SM2) The record's state in `{ename}` (asks `{field}`, as `.get()` does).");
    quote! {
        #e

        #machine_const
        #select_in
        #machine_state_impl

        impl #krate::__private::Moved for #ename {
            const KIND: &'static str = <#kind as #krate::Kind>::INFO.name;
            const FIELDS: &'static [&'static str] = &[#(#fn_fields),*];
        }

        impl #krate::__private::StateMachine for #ename {
            type Kind = #kind;
            type Rec = #rec;
            fn machine() -> #krate::__private::Machine { #machine_fn }
            fn name(self) -> &'static str { match self { #(#ename::#vids => #vnames,)* } }
            #[track_caller]
            fn of(rec: &#rec) -> Option<Self> { #of_body }
            fn write(rec: &#rec, to: Self) -> #krate::__private::SetSpec<#kind> { #write }
        }

        #[doc = #mod_doc]
        #[allow(dead_code)]
        pub mod #module {
            use super::*;
            /// A record known to be in the state `S` (made only by `state()`).
            pub struct In<S>(pub(crate) #rec, pub(crate) ::core::marker::PhantomData<S>);
            impl<S> ::core::ops::Deref for In<S> {
                type Target = #rec;
                fn deref(&self) -> &#rec { &self.0 }
            }
            /// The record's state, to `match` on.
            pub enum State { #(#vids(In<#vids>),)* }
            #(#per_state)*
        }

        #[allow(dead_code)]
        impl #rec {
            #[doc = #state_doc]
            #[track_caller]
            pub fn #method(&self) -> #state_ret { #state_body }
            #(#group_fns)*
        }
    }
    .into()
}

/// The tracer reads it to derive each state's condition (`mithaq::machine::derive`); `rec.state`
/// calls it (asking what it asks, at the caller's line).
pub fn state_of(attr: TokenStream, item: TokenStream) -> TokenStream {
    let krate = krate();
    let kind: TS = attr.into();
    let mut f = parse_macro_input!(item as ItemFn);
    let err = |m: &str| syn::Error::new_spanned(&f.sig, format!("#[state_of({kind})]: {m}")).to_compile_error();
    let ReturnType::Type(_, ret) = &f.sig.output else { return err("the function returns the state enum").into() };
    let ret = ret.clone();
    if f.sig.inputs.len() != 1 {
        return err("the function takes the record only (`p: &KindRec`)").into();
    }
    let name = f.sig.ident.clone();
    // the function as written, its questions at its own lines (the derivation names an opaque function's
    // line), and the one `rec.state()` calls, its questions at the deed's line (`#[track_caller]`)
    let mut own = f.clone();
    own.sig.ident = format_ident!("__{}_at_own_lines", name);
    own.vis = syn::Visibility::Inherited;
    own.attrs.push(syn::parse_quote!(#[allow(dead_code)]));
    let own_name = own.sig.ident.clone();
    f.attrs.push(syn::parse_quote!(#[track_caller]));
    quote! {
        #f
        #own
        impl #ret {
            #[doc(hidden)]
            #[track_caller]
            pub fn __state_of(rec: &<#kind as #krate::Kind>::Rec) -> Self { #name(rec) }
            #[doc(hidden)]
            pub fn __state_of_at_own_lines(rec: &<#kind as #krate::Kind>::Rec) -> Self { #own_name(rec) }
        }
    }
    .into()
}

