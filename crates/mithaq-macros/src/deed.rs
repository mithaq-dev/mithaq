//! Mithaq 0.2's macros: `#[deed]` and `#[deed_fn]` on functions (the six rewrites), and the
//! derives of plain boundary types (`Stored`, `Request`, `Item`, `Answer`).
//!
//! Generated code names nothing that starts with `__`, so no such name reaches an error message.

use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as TS, TokenTree};
use quote::{format_ident, quote, quote_spanned, ToTokens};
use syn::spanned::Spanned;
use syn::visit_mut::{self, VisitMut};
use syn::{BinOp, Data, DeriveInput, Expr, Fields, FnArg, GenericArgument, ItemFn, Pat, PathArguments, Type, UnOp};

use crate::sites::{infer_decide_result, is_world_type, site_entries, SiteVisitor};
use crate::util::{args, check_args, snake};

// ---------------------------------------------------------------- the six rewrites

/// Rewrites comparisons, `!`, `&&`, `||`, `if`, `match` / `if let` / `let .. else` into
/// `mithaq::ops` calls, `world.ensure(c, r)` / `world.require(q, r)` into the site-keyed
/// decisions, and refuses `.unwrap()` / `.expect(..)`. Every inserted call carries the span of the
/// construct it replaces.
struct Lower<'a> {
    /// The `world` parameter's name, if the function has one.
    world: Option<&'a str>,
    errors: Vec<syn::Error>,
}

fn ops(span: Span, f: &str) -> TS {
    let f = format_ident!("{}", f, span = span);
    quote_spanned!(span=> ::mithaq::ops::#f)
}

/// A scrutinee matched once: asked if traced, passed through otherwise.
///
/// Recurses element-wise on tuple literals so mixed traced + plain tuples like
/// `(req.a, req.b, plain_enum)` ask only their traced elements.
fn case(e: &Expr) -> Expr {
    // `match &x`, `match 3`: matched as written (the way to match a non-`Copy` place by reference)
    if matches!(e, Expr::Reference(_) | Expr::Lit(_)) {
        return e.clone();
    }
    if let Expr::Tuple(t) = e {
        let span = t.span();
        let elems = t.elems.iter().map(case);
        return syn::parse_quote_spanned!(span=> (#(#elems,)*));
    }
    let span = e.span();
    syn::parse_quote_spanned!(span=> ({
        #[allow(unused_imports)]
        use ::mithaq::ops::{CasePlain as _, CaseTraced as _};
        (&&::mithaq::ops::Scrutinee::new(#e)).case()
    }))
}

fn is_pure_place(e: &Expr) -> bool {
    match e {
        Expr::Path(_) => true,
        Expr::Field(f) => is_pure_place(&f.base),
        Expr::Paren(p) => is_pure_place(&p.expr),
        Expr::Group(g) => is_pure_place(&g.expr),
        _ => false,
    }
}

fn is_diverging_macro(mac: &syn::Macro) -> bool {
    mac.path.segments.last().is_some_and(|s| {
        matches!(
            s.ident.to_string().as_str(),
            "panic" | "unreachable" | "todo" | "unimplemented"
        )
    })
}

fn is_diverging_block(b: &syn::Block) -> bool {
    for stmt in &b.stmts {
        match stmt {
            syn::Stmt::Expr(e, _) if is_diverging_expr(e) => return true,
            syn::Stmt::Macro(m) if is_diverging_macro(&m.mac) => return true,
            _ => {}
        }
    }
    false
}

fn is_diverging_expr(e: &Expr) -> bool {
    match e {
        Expr::Return(_) | Expr::Break(_) | Expr::Continue(_) => true,
        Expr::Macro(m) => is_diverging_macro(&m.mac),
        Expr::Block(b) => is_diverging_block(&b.block),
        Expr::Group(g) => is_diverging_expr(&g.expr),
        Expr::Paren(p) => is_diverging_expr(&p.expr),
        Expr::If(x) => x
            .else_branch
            .as_ref()
            .is_some_and(|(_, els)| is_diverging_block(&x.then_branch) && is_diverging_expr(els)),
        Expr::Match(m) => !m.arms.is_empty() && m.arms.iter().all(|a| is_diverging_expr(&a.body)),
        _ => false,
    }
}

fn if_chain_has_final_else(x: &syn::ExprIf) -> bool {
    match &x.else_branch {
        None => false,
        Some((_, els)) => match &**els {
            Expr::If(next) => if_chain_has_final_else(next),
            _ => true,
        },
    }
}

fn count_if_chain_non_div(x: &syn::ExprIf) -> usize {
    let mut count = usize::from(!is_diverging_block(&x.then_branch));
    if let Some((_, els)) = &x.else_branch {
        match &**els {
            Expr::If(next) => count += count_if_chain_non_div(next),
            other => count += usize::from(!is_diverging_expr(other)),
        }
    }
    count
}

fn merge_tuple_arity(arities: impl IntoIterator<Item = Option<usize>>) -> Option<usize> {
    let mut found: Option<usize> = None;
    for a in arities {
        if let Some(n) = a {
            match found {
                None => found = Some(n),
                Some(prev) if prev == n => {}
                Some(_) => return None,
            }
        }
    }
    found
}

fn block_tuple_arity(b: &syn::Block) -> Option<usize> {
    if is_diverging_block(b) {
        return None;
    }
    match b.stmts.last() {
        Some(syn::Stmt::Expr(tail, None)) => arm_tuple_arity(tail),
        _ => None,
    }
}

fn if_chain_tuple_arity(x: &syn::ExprIf) -> Option<usize> {
    let mut arities = vec![block_tuple_arity(&x.then_branch)];
    if let Some((_, els)) = &x.else_branch {
        match &**els {
            Expr::If(next) => arities.push(if_chain_tuple_arity(next)),
            other => arities.push(arm_tuple_arity(other)),
        }
    }
    merge_tuple_arity(arities)
}

fn match_tuple_arity(m: &syn::ExprMatch) -> Option<usize> {
    merge_tuple_arity(m.arms.iter().map(|a| arm_tuple_arity(&a.body)))
}

fn arm_tuple_arity(e: &Expr) -> Option<usize> {
    if is_diverging_expr(e) {
        return None;
    }
    match e {
        Expr::Tuple(t) if (2..=6).contains(&t.elems.len()) => Some(t.elems.len()),
        Expr::Block(b) => block_tuple_arity(&b.block),
        Expr::Paren(p) => arm_tuple_arity(&p.expr),
        Expr::Group(g) => arm_tuple_arity(&g.expr),
        Expr::If(x) => if_chain_tuple_arity(x),
        Expr::Match(m) => match_tuple_arity(m),
        _ => None,
    }
}

fn wrap_tree(expr: Expr, idx: usize, total: usize, span: Span) -> Expr {
    if total == 1 {
        return syn::parse_quote_spanned!(span=> ::mithaq::ops::ArmLeaf::One(#expr));
    }
    let mid = total / 2;
    if idx < mid {
        let inner = wrap_tree(expr, idx, mid, span);
        syn::parse_quote_spanned!(span=> ::mithaq::ops::ArmPair::Left(#inner))
    } else {
        let inner = wrap_tree(expr, idx - mid, total - mid, span);
        syn::parse_quote_spanned!(span=> ::mithaq::ops::ArmPair::Right(#inner))
    }
}

fn wrap_arm_expr(expr: Expr, idx: usize, total: usize, span: Span) -> Expr {
    if total == 2 {
        if idx == 0 {
            syn::parse_quote_spanned!(span=> ::mithaq::ops::Branch::A(#expr))
        } else {
            syn::parse_quote_spanned!(span=> ::mithaq::ops::Branch::B(#expr))
        }
    } else {
        wrap_tree(expr, idx, total, span)
    }
}

fn wrap_block_with(block: &mut syn::Block, idx: usize, total: usize) {
    let span = block.span();
    let inner: Expr = if block.stmts.len() == 1 {
        if let syn::Stmt::Expr(e, None) = &block.stmts[0] {
            e.clone()
        } else {
            Expr::Block(syn::ExprBlock {
                attrs: vec![],
                label: None,
                block: block.clone(),
            })
        }
    } else {
        Expr::Block(syn::ExprBlock {
            attrs: vec![],
            label: None,
            block: block.clone(),
        })
    };
    let wrapped = wrap_arm_expr(inner, idx, total, span);
    block.stmts = vec![syn::Stmt::Expr(wrapped, None)];
}

fn wrap_if_chain(x: &mut syn::ExprIf, next_idx: &mut usize, total: usize) {
    if !is_diverging_block(&x.then_branch) {
        let idx = *next_idx;
        *next_idx += 1;
        wrap_block_with(&mut x.then_branch, idx, total);
    }
    if let Some((_, els)) = &mut x.else_branch {
        match &mut **els {
            Expr::If(next) => wrap_if_chain(next, next_idx, total),
            Expr::Block(b) => {
                if !is_diverging_block(&b.block) {
                    let idx = *next_idx;
                    *next_idx += 1;
                    wrap_block_with(&mut b.block, idx, total);
                }
            }
            other => {
                if !is_diverging_expr(other) {
                    let idx = *next_idx;
                    *next_idx += 1;
                    let span = other.span();
                    *other = wrap_arm_expr(other.clone(), idx, total, span);
                }
            }
        }
    }
}

fn decide(e: &Expr) -> Expr {
    let span = e.span();
    let f = ops(span, "decide");
    syn::parse_quote_spanned!(span=> #f(#e))
}

impl Lower<'_> {
    fn is_world(&self, e: &Expr) -> bool {
        matches!((e, self.world), (Expr::Path(p), Some(w)) if p.qself.is_none() && p.path.is_ident(w))
    }
}

fn is_none_lit(e: &Expr) -> bool {
    let Expr::Path(p) = e else { return false };
    if p.qself.is_some() {
        return false;
    }
    let segs: Vec<String> = p.path.segments.iter().map(|s| s.ident.to_string()).collect();
    matches!(
        segs.iter().map(|s| s.as_str()).collect::<Vec<_>>().as_slice(),
        ["None"] | ["Option", "None"] | ["option", "Option", "None"] | ["core", "option", "Option", "None"] | ["std", "option", "Option", "None"]
    )
}

fn is_ok_path(e: &Expr) -> bool {
    let Expr::Path(p) = e else { return false };
    if p.qself.is_some() {
        return false;
    }
    let segs: Vec<String> = p.path.segments.iter().map(|s| s.ident.to_string()).collect();
    matches!(
        segs.iter().map(|s| s.as_str()).collect::<Vec<_>>().as_slice(),
        ["Ok"] | ["Result", "Ok"] | ["result", "Result", "Ok"] | ["core", "result", "Result", "Ok"] | ["std", "result", "Result", "Ok"]
    )
}

enum RecField {
    Shorthand(syn::Ident),
    Named { ident: syn::Ident, expr: Expr },
}

struct RecMacroInput {
    path: syn::Path,
    fields: Vec<RecField>,
    has_rest: bool,
}

impl syn::parse::Parse for RecMacroInput {
    fn parse(input: syn::parse::ParseStream) -> syn::Result<Self> {
        let path: syn::Path = input.parse()?;
        let content;
        syn::braced!(content in input);
        let mut fields = Vec::new();
        let mut has_rest = false;
        while !content.is_empty() {
            if content.peek(syn::Token![..]) {
                let _: syn::Token![..] = content.parse()?;
                has_rest = true;
                break;
            }
            let ident: syn::Ident = content.parse()?;
            if content.peek(syn::Token![:]) {
                let _: syn::Token![:] = content.parse()?;
                let expr: Expr = content.parse()?;
                fields.push(RecField::Named { ident, expr });
            } else {
                fields.push(RecField::Shorthand(ident));
            }
            if content.peek(syn::Token![,]) {
                let _: syn::Token![,] = content.parse()?;
            }
        }
        Ok(RecMacroInput { path, fields, has_rest })
    }
}

impl Lower<'_> {
    fn visit_block_in(&mut self, block: &mut syn::Block, value_pos: bool) {
        let n = block.stmts.len();
        for (i, stmt) in block.stmts.iter_mut().enumerate() {
            let is_tail = value_pos && i + 1 == n;
            match stmt {
                syn::Stmt::Expr(expr, None) => self.visit_expr_in(expr, is_tail),
                syn::Stmt::Expr(expr, Some(_)) => self.visit_expr_in(expr, false),
                syn::Stmt::Local(local) => self.visit_local_mut(local),
                syn::Stmt::Item(_) => {}
                syn::Stmt::Macro(m) => visit_mut::visit_stmt_macro_mut(self, m),
            }
        }
    }

    fn lower_if_chain(&mut self, x: &mut syn::ExprIf, value_pos: bool) {
        if let Expr::Let(l) = &mut *x.cond {
            self.visit_expr_in(&mut l.expr, true);
            *l.expr = case(&l.expr);
        } else {
            self.visit_expr_in(&mut x.cond, true);
            *x.cond = decide(&x.cond);
        }
        self.visit_block_in(&mut x.then_branch, value_pos);
        if let Some((_, els)) = &mut x.else_branch {
            match &mut **els {
                Expr::If(next_if) => self.lower_if_chain(next_if, value_pos),
                other => self.visit_expr_in(other, value_pos),
            }
        }
    }

    fn visit_expr_in(&mut self, e: &mut Expr, value_pos: bool) {
        match e {
            Expr::Macro(m) if m.mac.path.segments.last().is_some_and(|s| s.ident == "rec") => {
                if let Ok(mut parsed) = syn::parse2::<RecMacroInput>(m.mac.tokens.clone()) {
                    for f in &mut parsed.fields {
                        if let RecField::Named { expr, .. } = f {
                            self.visit_expr_in(expr, true);
                        }
                    }
                    let field_ts = parsed.fields.iter().map(|f| match f {
                        RecField::Shorthand(id) => quote!(#id),
                        RecField::Named { ident, expr } => quote!(#ident: #expr),
                    });
                    let rest_ts = if parsed.has_rest {
                        if parsed.fields.is_empty() { quote!(..) } else { quote!(, ..) }
                    } else {
                        quote!()
                    };
                    let path = &parsed.path;
                    m.mac.tokens = quote!(#path { #(#field_ts),* #rest_ts });
                }
                return;
            }
            Expr::Block(b) => {
                self.visit_block_in(&mut b.block, value_pos);
                return;
            }
            Expr::ForLoop(fl) => {
                self.visit_expr_in(&mut fl.expr, true);
                self.visit_block_in(&mut fl.body, false);
                return;
            }
            Expr::While(w) => {
                self.visit_expr_in(&mut w.cond, true);
                self.visit_block_in(&mut w.body, false);
                return;
            }
            Expr::Loop(l) => {
                self.visit_block_in(&mut l.body, false);
                return;
            }
            Expr::If(x) => {
                let can_unify = value_pos && if_chain_has_final_else(x);
                let is_tuple = can_unify && if_chain_tuple_arity(x).is_some();
                self.lower_if_chain(x, can_unify);
                if can_unify {
                    let total = count_if_chain_non_div(x);
                    if total >= 2 {
                        let span = x.span();
                        let mut next_idx = 0;
                        wrap_if_chain(x, &mut next_idx, total);
                        let inner = e.clone();
                        *e = match (total == 2, is_tuple) {
                            (true, true) => syn::parse_quote_spanned!(span=> ::mithaq::ops::branch_tuple(#inner)),
                            (true, false) => syn::parse_quote_spanned!(span=> ::mithaq::ops::branch(#inner)),
                            (false, true) => syn::parse_quote_spanned!(span=> ::mithaq::ops::coalesce_tuple(#inner)),
                            (false, false) => syn::parse_quote_spanned!(span=> ::mithaq::ops::coalesce(#inner)),
                        };
                    }
                }
                return;
            }
            Expr::Match(m) => {
                let is_tuple = value_pos && match_tuple_arity(m).is_some();
                self.visit_expr_in(&mut m.expr, true);
                *m.expr = case(&m.expr);
                for arm in &mut m.arms {
                    if let Pat::Guard(g) = &mut arm.pat {
                        self.visit_expr_in(&mut g.guard, true);
                        *g.guard = decide(&g.guard);
                    }
                    self.visit_expr_in(&mut arm.body, value_pos);
                }
                if value_pos {
                    let total = m.arms.iter().filter(|a| !is_diverging_expr(&a.body)).count();
                    if total >= 2 {
                        let span = m.span();
                        let mut next_idx = 0;
                        for arm in &mut m.arms {
                            if !is_diverging_expr(&arm.body) {
                                let idx = next_idx;
                                next_idx += 1;
                                let body_span = arm.body.span();
                                *arm.body = wrap_arm_expr((*arm.body).clone(), idx, total, body_span);
                            }
                        }
                        let inner = e.clone();
                        *e = match (total == 2, is_tuple) {
                            (true, true) => syn::parse_quote_spanned!(span=> ::mithaq::ops::branch_tuple(#inner)),
                            (true, false) => syn::parse_quote_spanned!(span=> ::mithaq::ops::branch(#inner)),
                            (false, true) => syn::parse_quote_spanned!(span=> ::mithaq::ops::coalesce_tuple(#inner)),
                            (false, false) => syn::parse_quote_spanned!(span=> ::mithaq::ops::coalesce(#inner)),
                        };
                    }
                }
                return;
            }
            _ => {}
        }
        visit_mut::visit_expr_mut(self, e);
        let new: Option<Expr> = match &*e {
            Expr::Binary(b) => {
                let (l, r) = (&b.left, &b.right);
                let span = b.op.span();
                if matches!(b.op, BinOp::Eq(_) | BinOp::Ne(_)) {
                    let is_eq = matches!(b.op, BinOp::Eq(_));
                    if is_none_lit(r) && !is_none_lit(l) {
                        let f = ops(span, if is_eq { "eq_none" } else { "ne_none" });
                        Some(syn::parse_quote_spanned!(span=> #f(&(#l))))
                    } else if is_none_lit(l) && !is_none_lit(r) {
                        let f = ops(span, if is_eq { "eq_none" } else { "ne_none" });
                        Some(syn::parse_quote_spanned!(span=> #f(&(#r))))
                    } else {
                        let f = ops(span, if is_eq { "eq" } else { "ne" });
                        Some(syn::parse_quote_spanned!(span=> #f(&(#l), &(#r))))
                    }
                } else {
                    let cmp = match b.op {
                        BinOp::Lt(_) => Some("lt"),
                        BinOp::Le(_) => Some("le"),
                        BinOp::Gt(_) => Some("gt"),
                        BinOp::Ge(_) => Some("ge"),
                        _ => None,
                    };
                    if let Some(c) = cmp {
                        let f = ops(span, c);
                        Some(syn::parse_quote_spanned!(span=> #f(&(#l), &(#r))))
                    } else if matches!(b.op, BinOp::And(_) | BinOp::Or(_)) {
                        let f = ops(span, if matches!(b.op, BinOp::And(_)) { "and" } else { "or" });
                        let r_inner = match &**r {
                            Expr::Paren(p) => &*p.expr,
                            other => other,
                        };
                        Some(syn::parse_quote_spanned!(span=> #f(#l, || #r_inner)))
                    } else {
                        None
                    }
                }
            }
            Expr::Unary(u) if matches!(u.op, UnOp::Not(_)) => {
                // `!(a < b)`: the call's own parentheses replace the written ones
                let x = match &*u.expr {
                    Expr::Paren(p) => &p.expr,
                    other => other,
                };
                let span = u.op.span();
                let f = ops(span, "not");
                Some(syn::parse_quote_spanned!(span=> #f(#x)))
            }
            Expr::MethodCall(m) => {
                let name = m.method.to_string();
                let span = m.method.span();
                if (name == "unwrap" && m.args.is_empty()) || (name == "expect" && m.args.len() == 1) {
                    let name = if name == "expect" { "expect(..)" } else { "unwrap()" };
                    self.errors.push(syn::Error::new(
                        span,
                        format!(
                            "`.{name}` panics on the traced path where the value is absent, so a deed cannot use it: \
                             refuse instead, with `world.require(Kind::key(..), Rejection::..)?` for a record \
                             or `.ok_or(Rejection::..)?` for any other value"
                        ),
                    ));
                    None
                } else if self.is_world(&m.receiver) && m.args.len() == 2 && (name == "ensure" || name == "require") {
                    let w = &m.receiver;
                    let (a, b) = (&m.args[0], &m.args[1]);
                    let f = format_ident!("{}", name, span = span);
                    // the condition (the read) is evaluated inside the decision, as 0.1's closure was:
                    // every question it asks is the decision's
                    Some(syn::parse_quote_spanned!(span=> ::mithaq::#f(#w, || #a, #b)))
                } else if name == "unwrap_or" && m.args.len() == 1 && m.turbofish.is_none() {
                    let recv = &m.receiver;
                    let def = &m.args[0];
                    let f = ops(span, "unwrap_or");
                    Some(syn::parse_quote_spanned!(span=> #f(#recv, #def)))
                } else if m.args.len() == 1 && is_none_lit(&m.args[0]) {
                    let recv = &m.receiver;
                    let method = &m.method;
                    let turbofish = &m.turbofish;
                    let arg_span = m.args[0].span();
                    let make = quote_spanned!(arg_span=> make_none());
                    if is_pure_place(recv) {
                        Some(syn::parse_quote_spanned!(span=> {
                            #[allow(unused_imports)]
                            use ::mithaq::ops::{AsMithaqNone as _, AsPlainNone as _};
                            let arg = (&&::mithaq::ops::SetterProbe(&(#recv))).#make;
                            (#recv).#method #turbofish(arg)
                        }))
                    } else {
                        Some(syn::parse_quote_spanned!(span=> {
                            #[allow(unused_imports)]
                            use ::mithaq::ops::{AsMithaqNone as _, AsPlainNone as _};
                            #[allow(unused_mut)]
                            let mut recv = #recv;
                            let arg = (&&::mithaq::ops::SetterProbe(&recv)).#make;
                            recv.#method #turbofish(arg)
                        }))
                    }
                } else {
                    None
                }
            }
            Expr::Call(c)
                if (1..=8).contains(&c.args.len())
                    && !is_ok_path(&c.func)
                    && c.args.iter().any(is_none_lit) =>
            {
                let span = c.span();
                let func = &c.func;
                let probe = format_ident!("CallProbe{}", c.args.len(), span = span);
                let call_none = format_ident!("call_none", span = span);
                let wrapped_args = c.args.iter().map(|arg| {
                    let arg_span = arg.span();
                    if is_none_lit(arg) {
                        quote_spanned!(arg_span=> ::mithaq::ops::BareNone)
                    } else {
                        quote_spanned!(arg_span=> ::mithaq::ops::KeepArg(#arg))
                    }
                });
                Some(syn::parse_quote_spanned!(span=> {
                    #[allow(unused_imports)]
                    use ::mithaq::ops::{MithaqCall as _, PlainCall as _};
                    (&&::mithaq::ops::#probe::new(#func, #(#wrapped_args),*)).#call_none()
                }))
            }
            _ => None,
        };
        if let Some(n) = new {
            *e = n;
        }
    }
}

impl VisitMut for Lower<'_> {
    // a nested item is a function of its own: not lowered
    fn visit_item_mut(&mut self, _: &mut syn::Item) {}

    fn visit_block_mut(&mut self, b: &mut syn::Block) {
        self.visit_block_in(b, true);
    }

    fn visit_expr_mut(&mut self, e: &mut Expr) {
        self.visit_expr_in(e, true);
    }

    fn visit_local_mut(&mut self, l: &mut syn::Local) {
        if let Some(init) = &mut l.init {
            self.visit_expr_in(&mut init.expr, true);
            if let Some((_, diverge)) = &mut init.diverge {
                *init.expr = case(&init.expr);
                self.visit_expr_in(diverge, false);
            }
        }
    }
}

fn lower(block: &mut syn::Block, world: Option<&str>) -> Vec<syn::Error> {
    let mut l = Lower { world, errors: vec![] };
    l.visit_block_mut(block);
    l.errors
}

/// Wraps `Ok(expr)` in a `#[deed]` or `#[deed_fn]`'s return positions (tail expressions and
/// `return` statements, never inside closures or nested items) with `IntoSym::into_sym`, so plain
/// `Finite` enums (`Ok(Status::Active)`), scalars (`Ok(true)`, `Ok(42)`), and bare `Ok(None)`
/// return directly as `Sym<Answer>` / `Val<T>` / `Cond`.
struct WrapOkReturns {
    ans_is_option: bool,
    target_ty: Option<Type>,
}

impl WrapOkReturns {
    fn wrap_tail(&self, e: &mut Expr) {
        match e {
            Expr::Block(b) => self.wrap_block_tail(&mut b.block),
            Expr::If(x) => {
                self.wrap_block_tail(&mut x.then_branch);
                if let Some((_, els)) = &mut x.else_branch {
                    self.wrap_tail(els);
                }
            }
            Expr::Match(m) => {
                for arm in &mut m.arms {
                    self.wrap_tail(&mut arm.body);
                }
            }
            Expr::Paren(p) => self.wrap_tail(&mut p.expr),
            Expr::Group(g) => self.wrap_tail(&mut g.expr),
            Expr::Call(c) if is_ok_path(&c.func) && c.args.len() == 1 => {
                let arg = &mut c.args[0];
                let span = arg.span();
                if self.ans_is_option && is_none_lit(arg) {
                    *arg = syn::parse_quote_spanned!(span=> ::mithaq::Val::none());
                } else {
                    let inner = arg.clone();
                    *arg = match &self.target_ty {
                        Some(ty) => syn::parse_quote_spanned!(span=> <_ as ::mithaq::IntoSym<#ty>>::into_sym(#inner)),
                        None => syn::parse_quote_spanned!(span=> ::mithaq::IntoSym::into_sym(#inner)),
                    };
                }
            }
            _ => {}
        }
    }

    fn wrap_block_tail(&self, block: &mut syn::Block) {
        if let Some(syn::Stmt::Expr(e, None)) = block.stmts.last_mut() {
            self.wrap_tail(e);
        }
    }
}

impl VisitMut for WrapOkReturns {
    fn visit_item_mut(&mut self, _: &mut syn::Item) {}
    fn visit_expr_closure_mut(&mut self, _: &mut syn::ExprClosure) {}
    fn visit_expr_async_mut(&mut self, _: &mut syn::ExprAsync) {}

    fn visit_expr_return_mut(&mut self, r: &mut syn::ExprReturn) {
        visit_mut::visit_expr_return_mut(self, r);
        if let Some(expr) = &mut r.expr {
            self.wrap_tail(expr);
        }
    }
}

fn wrap_ok_returns(block: &mut syn::Block, ans_is_option: bool, target_ty: Option<Type>) {
    let mut w = WrapOkReturns { ans_is_option, target_ty };
    w.visit_block_mut(block);
    w.wrap_block_tail(block);
}

/// Wraps tail and `return` expressions of a `#[deed_fn]` returning `Val<T>`, `Cond`, or `Sym<T>`
/// with `<_ as ::mithaq::IntoSym<#target_ty>>::into_sym(..)` (and bare `None` -> `Val::none()` for
/// optional targets) so `return false;`, `return true;`, `return 0;`, and plain/mixed `if`/`match`
/// arms convert cleanly without manual `Val::from(..)` wrappers.
struct WrapSymReturns {
    target_ty: Type,
    inner_is_option: bool,
}

impl WrapSymReturns {
    fn wrap_tail(&self, e: &mut Expr) {
        if is_diverging_expr(e) {
            return;
        }
        match e {
            Expr::Block(b) => self.wrap_block_tail(&mut b.block),
            Expr::If(x) => {
                self.wrap_block_tail(&mut x.then_branch);
                if let Some((_, els)) = &mut x.else_branch {
                    self.wrap_tail(els);
                }
            }
            Expr::Match(m) => {
                for arm in &mut m.arms {
                    self.wrap_tail(&mut arm.body);
                }
            }
            Expr::Paren(p) => self.wrap_tail(&mut p.expr),
            Expr::Group(g) => self.wrap_tail(&mut g.expr),
            _ => {
                let span = e.span();
                if self.inner_is_option && is_none_lit(e) {
                    *e = syn::parse_quote_spanned!(span=> ::mithaq::Val::none());
                } else {
                    let inner = e.clone();
                    let ty = &self.target_ty;
                    *e = syn::parse_quote_spanned!(span=> <_ as ::mithaq::IntoSym<#ty>>::into_sym(#inner));
                }
            }
        }
    }

    fn wrap_block_tail(&self, block: &mut syn::Block) {
        if is_diverging_block(block) {
            return;
        }
        if let Some(syn::Stmt::Expr(e, None)) = block.stmts.last_mut() {
            self.wrap_tail(e);
        }
    }
}

impl VisitMut for WrapSymReturns {
    fn visit_item_mut(&mut self, _: &mut syn::Item) {}
    fn visit_expr_closure_mut(&mut self, _: &mut syn::ExprClosure) {}
    fn visit_expr_async_mut(&mut self, _: &mut syn::ExprAsync) {}

    fn visit_expr_return_mut(&mut self, r: &mut syn::ExprReturn) {
        visit_mut::visit_expr_return_mut(self, r);
        if let Some(expr) = &mut r.expr {
            self.wrap_tail(expr);
        }
    }
}

fn wrap_sym_returns(block: &mut syn::Block, target_ty: Type, inner_is_option: bool) {
    let mut w = WrapSymReturns { target_ty, inner_is_option };
    w.visit_block_mut(block);
    w.wrap_block_tail(block);
}

pub(crate) fn lower_expr(expr: &mut Expr) -> Vec<syn::Error> {
    let mut l = Lower { world: None, errors: vec![] };
    l.visit_expr_mut(expr);
    l.errors
}

/// The original tokens untouched, with the error: an editor keeps completing inside the function.
fn untouched(e: syn::Error, item: TS) -> TokenStream {
    let err = e.to_compile_error();
    quote!(#err #item).into()
}

fn errors_ts(errors: Vec<syn::Error>) -> TS {
    errors.into_iter().map(|e| e.to_compile_error()).collect()
}

/// The world parameter: its index, name and the arena `A` of `&World<A>`.
fn world_arg(f: &ItemFn) -> Option<(usize, String, Type)> {
    for (i, a) in f.sig.inputs.iter().enumerate() {
        let FnArg::Typed(t) = a else { continue };
        if !is_world_type(&t.ty) {
            continue;
        }
        let Pat::Ident(p) = &*t.pat else { continue };
        let mut ty: &Type = &t.ty;
        while let Type::Reference(r) = ty {
            ty = &r.elem;
        }
        let Type::Path(tp) = ty else { continue };
        let seg = tp.path.segments.last()?;
        let PathArguments::AngleBracketed(ab) = &seg.arguments else { continue };
        let Some(GenericArgument::Type(arena)) = ab.args.first() else { continue };
        return Some((i, p.ident.to_string(), arena.clone()));
    }
    None
}

/// Rewrites `world: &World<A>` (or `&'a World<A>`) to `world: &World<D>` (preserving `'a`).
fn retype_world(f: &mut ItemFn, i: usize, d: TS) {
    if let Some(FnArg::Typed(t)) = f.sig.inputs.iter_mut().nth(i) {
        let span = t.ty.span();
        let lt = if let Type::Reference(r) = &*t.ty {
            r.lifetime.clone()
        } else {
            None
        };
        *t.ty = syn::parse_quote_spanned!(span=> &#lt ::mithaq::World<#d>);
    }
}

/// Extracts `T` from `Val<T>`, `mithaq::Val<T>`, `::mithaq::Val<T>`, or `bool` from `Cond` /
/// `mithaq::Cond` / `::mithaq::Cond`.
fn unwrap_val_ty(ty: &Type) -> Option<Type> {
    let mut cur = ty;
    loop {
        match cur {
            Type::Group(g) => cur = &g.elem,
            Type::Paren(p) => cur = &p.elem,
            _ => break,
        }
    }
    let Type::Path(p) = cur else { return None };
    if p.qself.is_some() {
        return None;
    }
    let segs: Vec<String> = p.path.segments.iter().map(|s| s.ident.to_string()).collect();
    let names: Vec<&str> = segs.iter().map(|s| s.as_str()).collect();
    if matches!(names.as_slice(), ["Cond"] | ["mithaq", "Cond"]) {
        if matches!(p.path.segments.last()?.arguments, PathArguments::None) {
            let span = p.span();
            return Some(syn::parse_quote_spanned!(span=> bool));
        }
        return None;
    }
    let is_val = matches!(names.as_slice(), ["Val"] | ["mithaq", "Val"]);
    if !is_val {
        return None;
    }
    let PathArguments::AngleBracketed(ab) = &p.path.segments.last()?.arguments else {
        return None;
    };
    if ab.args.len() != 1 {
        return None;
    }
    match ab.args.first()? {
        GenericArgument::Type(inner) => Some(inner.clone()),
        _ => None,
    }
}

/// Extracts `T` from `Sym<T>`, `mithaq::Sym<T>`, or `::mithaq::Sym<T>`.
fn unwrap_sym_ty(ty: &Type) -> Option<Type> {
    let mut cur = ty;
    loop {
        match cur {
            Type::Group(g) => cur = &g.elem,
            Type::Paren(p) => cur = &p.elem,
            _ => break,
        }
    }
    let Type::Path(p) = cur else { return None };
    if p.qself.is_some() {
        return None;
    }
    let segs: Vec<String> = p.path.segments.iter().map(|s| s.ident.to_string()).collect();
    if !matches!(
        segs.iter().map(|s| s.as_str()).collect::<Vec<_>>().as_slice(),
        ["Sym"] | ["mithaq", "Sym"]
    ) {
        return None;
    }
    let PathArguments::AngleBracketed(ab) = &p.path.segments.last()?.arguments else {
        return None;
    };
    if ab.args.len() != 1 {
        return None;
    }
    match ab.args.first()? {
        GenericArgument::Type(inner) => Some(inner.clone()),
        _ => None,
    }
}

enum DeedFnReturn {
    Direct { target_ty: Type, inner_is_option: bool },
    OkResult { ok_ty: Type, inner_is_option: bool },
}

fn classify_deed_fn_return(sig: &syn::Signature) -> Option<DeedFnReturn> {
    let skip_params = generic_type_param_names(&sig.generics);
    let syn::ReturnType::Type(_, ret) = &sig.output else { return None };
    if let Some((ok_ty, _)) = infer_decide_result(sig) {
        if let Some(inner) = unwrap_val_ty(ok_ty) {
            if !mentions_any_ident(&inner, &skip_params) {
                return Some(DeedFnReturn::OkResult {
                    ok_ty: ok_ty.clone(),
                    inner_is_option: is_option_ty(&inner),
                });
            }
        }
        if let Some(inner) = unwrap_sym_ty(ok_ty) {
            if !mentions_any_ident(&inner, &skip_params) {
                return Some(DeedFnReturn::OkResult {
                    ok_ty: ok_ty.clone(),
                    inner_is_option: is_option_ty(&inner),
                });
            }
        }
        return None;
    }
    if let Some(inner) = unwrap_val_ty(ret) {
        if !mentions_any_ident(&inner, &skip_params) {
            return Some(DeedFnReturn::Direct {
                target_ty: (**ret).clone(),
                inner_is_option: is_option_ty(&inner),
            });
        }
    }
    if let Some(inner) = unwrap_sym_ty(ret) {
        if !mentions_any_ident(&inner, &skip_params) {
            return Some(DeedFnReturn::Direct {
                target_ty: (**ret).clone(),
                inner_is_option: is_option_ty(&inner),
            });
        }
    }
    None
}

/// Generic type parameters declared on `f` (`Val<T>` mentioning any of them is left as `Val<T>`
/// so type inference and turbofish stay unambiguous, since `Val<X>` implements both `IntoVal<X>`
/// and `IntoVal<Option<X>>`).
fn generic_type_param_names(generics: &syn::Generics) -> Vec<String> {
    generics.type_params().map(|p| p.ident.to_string()).collect()
}

fn mentions_any_ident(ty: &Type, names: &[String]) -> bool {
    if names.is_empty() {
        return false;
    }
    match ty {
        Type::Path(p) => {
            if p.qself.is_none() && p.path.segments.len() == 1 && names.iter().any(|n| p.path.segments[0].ident == n) {
                return true;
            }
            p.path.segments.iter().any(|seg| match &seg.arguments {
                PathArguments::AngleBracketed(ab) => ab.args.iter().any(|a| match a {
                    GenericArgument::Type(t) => mentions_any_ident(t, names),
                    GenericArgument::AssocType(at) => mentions_any_ident(&at.ty, names),
                    _ => false,
                }),
                _ => false,
            })
        }
        Type::Array(a) => mentions_any_ident(&a.elem, names),
        Type::Tuple(t) => t.elems.iter().any(|e| mentions_any_ident(e, names)),
        Type::Reference(r) => mentions_any_ident(&r.elem, names),
        Type::Group(g) => mentions_any_ident(&g.elem, names),
        Type::Paren(p) => mentions_any_ident(&p.elem, names),
        _ => false,
    }
}

/// Rewrites concrete `x: Val<T>` (and `mut x: Val<T>`) parameters of a `#[deed_fn]` into
/// `x: impl ::mithaq::IntoVal<T>` and returns `let [mut] x: ::mithaq::Val<T> = ...;` bindings to
/// prepend to the function body.
fn rewrite_deed_fn_val_args(f: &mut ItemFn) -> Vec<syn::Stmt> {
    let skip_params = generic_type_param_names(&f.sig.generics);
    let mut bindings = Vec::new();
    for arg in &mut f.sig.inputs {
        let FnArg::Typed(pat_ty) = arg else { continue };
        let Pat::Ident(pat_ident) = &mut *pat_ty.pat else { continue };
        if pat_ident.by_ref.is_some() || pat_ident.subpat.is_some() {
            continue;
        }
        let Some(inner_ty) = unwrap_val_ty(&pat_ty.ty) else { continue };
        if mentions_any_ident(&inner_ty, &skip_params) {
            continue;
        }
        let span = pat_ty.ty.span();
        let ident = pat_ident.ident.clone();
        let mut_tok = pat_ident.mutability.take();
        *pat_ty.ty = syn::parse_quote_spanned!(span=> impl ::mithaq::IntoVal<#inner_ty>);
        bindings.push(syn::parse_quote_spanned!(span=>
            let #mut_tok #ident: ::mithaq::Val<#inner_ty> = ::mithaq::IntoVal::into_val(#ident);
        ));
    }
    bindings
}

/// The writes of a lowered body indexed: `world.write(..)` to `world.write_at(&SITES[n], ..)`.
fn index_writes(block: &mut syn::Block, world: &str, statics: &syn::Ident) -> Vec<crate::sites::SiteInfo> {
    let mut v = SiteVisitor { param: world, statics: statics.clone(), sites: vec![], parts: vec![], guess_parts: false };
    v.visit_block_mut(block);
    v.sites
}

/// The 0.2 write verbs: a body calling one lists the verbs' site.
const VERBS: &[&str] = &["insert", "insert_or_skip", "insert_or_same", "put", "insert_each", "insert_each_joined", "put_each", "update", "delete", "insert_into", "replace_with"];

/// Skips an optional turbofish (`::<...>`, tracking nested `<...>` depth) starting at `start`.
fn skip_turbofish(tt: &[TokenTree], start: usize) -> usize {
    let is_punct = |idx: usize, ch: char| matches!(tt.get(idx), Some(TokenTree::Punct(p)) if p.as_char() == ch);
    if is_punct(start, ':') && is_punct(start + 1, ':') && is_punct(start + 2, '<') {
        let mut depth = 1usize;
        let mut j = start + 3;
        while j < tt.len() && depth > 0 {
            match &tt[j] {
                TokenTree::Punct(p) if p.as_char() == '<' => depth += 1,
                TokenTree::Punct(p) if p.as_char() == '>' => depth -= 1,
                _ => {}
            }
            j += 1;
        }
        if depth == 0 {
            return j;
        }
    }
    start
}

/// Does the body write with a 0.2 verb (`.update(`, `.insert(`, `.insert::<K>(`, ..)?
fn uses_verbs(ts: TS) -> bool {
    let tt: Vec<TokenTree> = ts.into_iter().collect();
    tt.iter().enumerate().any(|(i, t)| match t {
        TokenTree::Group(g) => uses_verbs(g.stream()),
        TokenTree::Punct(p) if p.as_char() == '.' => {
            matches!(tt.get(i + 1), Some(TokenTree::Ident(id)) if VERBS.contains(&id.to_string().as_str()))
                && matches!(
                    tt.get(skip_turbofish(&tt, i + 2)),
                    Some(TokenTree::Group(g)) if g.delimiter() == proc_macro2::Delimiter::Parenthesis
                )
        }
        _ => false,
    })
}

/// `#[deed]` on a function.
pub fn deed(attr: TokenStream, item: TokenStream) -> TokenStream {
    let attr: TS = attr.into();
    let item_ts: TS = item.into();
    if let Err(e) = check_args(&attr, "deed", &["trace", "isolation"]) {
        return untouched(e, item_ts);
    }
    let parsed_args = args(attr);
    let paths = match parsed_args.iter().find(|(n, _)| n == "trace").map(|(_, v)| v.to_string()) {
        None => false,
        Some(t) if t == "paths" => true,
        Some(t) if t == "cover" => false,
        Some(t) => return untouched(syn::Error::new(Span::call_site(), format!("#[deed(trace = {t})]: trace is `paths` or `cover`")), item_ts),
    };
    let isolation_ts = match parsed_args.iter().find(|(n, _)| n == "isolation").map(|(_, v)| v.to_string()) {
        None => quote!(Planned),
        Some(i) if i == "planned" => quote!(Planned),
        Some(i) if i == "serializable" => quote!(Serializable),
        Some(i) => return untouched(syn::Error::new(Span::call_site(), format!("#[deed(isolation = {i})]: isolation is `planned` or `serializable`")), item_ts),
    };
    let mut f: ItemFn = match syn::parse2(item_ts.clone()) {
        Ok(f) => f,
        Err(e) => return untouched(e, item_ts),
    };
    let shape = "a `#[deed]` is `fn name(world: &World<Arena>, req: Request) -> Result<Answer, Rejection>`";
    if !f.sig.generics.params.is_empty() {
        return untouched(syn::Error::new_spanned(&f.sig.generics, format!("{shape}, with no generic parameters")), item_ts);
    }
    let Some((wi, world, arena)) = world_arg(&f) else {
        return untouched(syn::Error::new_spanned(&f.sig, shape), item_ts);
    };
    if f.sig.inputs.len() != 2 || wi != 0 {
        return untouched(syn::Error::new_spanned(&f.sig.inputs, shape), item_ts);
    }
    let Some(FnArg::Typed(req)) = f.sig.inputs.iter().nth(1).cloned() else {
        return untouched(syn::Error::new_spanned(&f.sig.inputs, shape), item_ts);
    };
    let req_ty = (*req.ty).clone();
    let Some((ans, rej)) = infer_decide_result(&f.sig).map(|(a, r)| (a.clone(), r.clone())) else {
        return untouched(syn::Error::new_spanned(&f.sig.output, shape), item_ts);
    };
    let name = f.sig.ident.clone();
    let name_s = name.to_string();
    let statics = format_ident!("MITHAQ_SITES_{}", name_s.to_uppercase());

    // the signature rule: plain request and answer outside, their symbolic twins inside
    retype_world(&mut f, 0, quote!(#name));
    if let Some(FnArg::Typed(t)) = f.sig.inputs.iter_mut().nth(1) {
        let span = t.ty.span();
        *t.ty = syn::parse_quote_spanned!(span=> ::mithaq::Sym<#req_ty>);
    }
    let out_span = f.sig.output.span();
    f.sig.output = syn::parse_quote_spanned!(out_span=> -> ::core::result::Result<::mithaq::Sym<#ans>, #rej>);

    let ans_sym_ty: Type = syn::parse_quote_spanned!(out_span=> ::mithaq::Sym<#ans>);
    wrap_ok_returns(&mut f.block, is_option_ty(&ans), Some(ans_sym_ty));
    let errors = lower(&mut f.block, Some(&world));
    let sites = index_writes(&mut f.block, &world, &statics);
    let n = sites.len();
    let support = quote!(::mithaq::support);
    let verbs = if uses_verbs(f.block.to_token_stream()) { quote!(.chain(::core::iter::once(&#support::V2_SITE))) } else { quote!() };
    let entries = site_entries(&sites, |i| { let id = format!("{name_s}#{i}"); quote!(#id) }, quote!(#name_s), support.clone());
    let w = format_ident!("{}", world);
    let body = &f.block;
    let (attrs, vis) = (&f.attrs, &f.vis);
    let mut run_sig = f.sig.clone();
    run_sig.ident = format_ident!("run_deed", span = name.span());
    let tracing = if paths { quote!(#support::Tracing::Paths) } else { quote!(#support::Tracing::Cover) };
    let errs = errors_ts(errors);
    let name_line = quote_spanned!(name.span()=> ::core::line!());
    let doc = format!("The deed `{name_s}`: pass `{name_s}` to `app.run({name_s}, req)` or register it in `mithaq::app!`.");
    quote! {
        #errs
        #[allow(non_upper_case_globals)]
        static #statics: [#support::Site; #n] = [#(#entries),*];
        #[doc = #doc]
        #(#attrs)*
        #[allow(non_camel_case_types)]
        #[derive(::core::clone::Clone, ::core::marker::Copy, ::core::fmt::Debug, ::core::default::Default)]
        #vis struct #name;
        impl #name {
            #run_sig {
                #support::enter_part(#w, #name_s, &#statics);
                #body
            }
        }
        impl #support::Named for #name {
            const NAME: &'static str = #name_s;
        }
        impl #support::DeedRequest for #name {
            type Req = ::mithaq::Req<#req_ty>;
            fn of(_: &::mithaq::Req<#req_ty>) -> &Self {
                &#name
            }
        }
        impl ::mithaq::Deed for #name {
            type In = #arena;
            type Answer = ::mithaq::Out<#ans>;
            type Rejection = #rej;
            type Precondition = #support::NoPrecondition;
            const TRACING: #support::Tracing = #tracing;
            const ISOLATION: #support::Isolation = #support::Isolation::#isolation_ts;
            const FILE: &'static str = file!();
            const LINE: u32 = #name_line;
            fn sites() -> ::std::vec::Vec<&'static #support::Site> {
                #statics.iter()#verbs.collect()
            }
            fn decide(&self, _: &::mithaq::World<Self>) -> ::core::result::Result<::mithaq::Out<#ans>, #rej> {
                ::core::unreachable!("a 0.2 deed runs from its request (`decide_req`)")
            }
            fn decide_req(req: &::mithaq::Req<#req_ty>) -> ::core::result::Result<::mithaq::Out<#ans>, #rej> {
                #support::decide::<#name, #req_ty, #ans>(req, #name::run_deed)
            }
            fn from_ended() -> ::core::option::Option<fn(&::mithaq::hooks::Ended) -> ::core::option::Option<::mithaq::Req<#req_ty>>> {
                #[allow(unused_imports)]
                use #support::{NotFromEnded as _, ViaFromEnded as _};
                (&&#support::EndedProbe::<#req_ty>::NEW).from_ended_fn()
            }
        }
    }
    .into()
}

/// `#[deed_fn]` on a helper function or method.
pub fn deed_fn(attr: TokenStream, item: TokenStream) -> TokenStream {
    let attr: TS = attr.into();
    let item_ts: TS = item.into();
    if let Err(e) = check_args(&attr, "deed_fn", &[]) {
        return untouched(e, item_ts);
    }
    let mut f: ItemFn = match syn::parse2(item_ts.clone()) {
        Ok(f) => f,
        Err(e) => return untouched(e, item_ts),
    };
    let world = world_arg(&f);
    match classify_deed_fn_return(&f.sig) {
        Some(DeedFnReturn::Direct { target_ty, inner_is_option }) => {
            wrap_sym_returns(&mut f.block, target_ty, inner_is_option);
        }
        Some(DeedFnReturn::OkResult { ok_ty, inner_is_option }) => {
            wrap_ok_returns(&mut f.block, inner_is_option, Some(ok_ty));
        }
        None => {}
    }
    let errors = lower(&mut f.block, world.as_ref().map(|w| w.1.as_str()));
    let val_bindings = rewrite_deed_fn_val_args(&mut f);
    if !val_bindings.is_empty() {
        let mut stmts = val_bindings;
        stmts.append(&mut f.block.stmts);
        f.block.stmts = stmts;
    }
    let Some((wi, world, arena)) = world else {
        let errs = errors_ts(errors);
        return quote!(#errs #f).into();
    };
    // a helper serves every deed deciding in the arena: `World<D>` for any such `D`
    let d = format_ident!("MithaqDeed");
    retype_world(&mut f, wi, quote!(#d));
    f.sig.generics.params.push(syn::parse_quote!(#d: ::mithaq::Deed<In = #arena>));
    let statics = format_ident!("MITHAQ_SITES");
    let enter_verbs = if uses_verbs(f.block.to_token_stream()) { quote!(::mithaq::support::enter_verbs();) } else { quote!() };
    let sites = index_writes(&mut f.block, &world, &statics);
    let n = sites.len();
    let fname = f.sig.ident.to_string();
    let support = quote!(::mithaq::support);
    let part = quote!(::core::concat!(::core::module_path!(), "::", #fname));
    let entries = site_entries(&sites, |i| { let s = format!("::{fname}#{i}"); quote!(::core::concat!(::core::module_path!(), #s)) }, part.clone(), support.clone());
    let w = format_ident!("{}", world);
    let body = &f.block;
    let (attrs, vis, sig) = (&f.attrs, &f.vis, &f.sig);
    let errs = errors_ts(errors);
    quote! {
        #errs
        #(#attrs)*
        #vis #sig {
            static #statics: [#support::Site; #n] = [#(#entries),*];
            #support::enter_part(#w, #part, &#statics);
            #enter_verbs
            #body
        }
    }
    .into()
}

// ---------------------------------------------------------------- derives

fn derive_input(item: TokenStream) -> Result<DeriveInput, TokenStream> {
    syn::parse(item).map_err(|e: syn::Error| e.to_compile_error().into())
}

/// `#[derive(Stored)]` on `struct X(pub i64)`, `struct X(pub String)`, `struct X(pub Instant)`,
/// or `struct X(pub uuid::Uuid)`.
pub fn stored(item: TokenStream) -> TokenStream {
    let d = match derive_input(item) {
        Ok(d) => d,
        Err(e) => return e,
    };
    let name = &d.ident;
    let inner = match &d.data {
        Data::Struct(s) => match &s.fields {
            Fields::Unnamed(u) if u.unnamed.len() == 1 => u.unnamed[0].ty.clone(),
            _ => return syn::Error::new_spanned(&d.ident, "`#[derive(Stored)]` is on a newtype: `struct Name(pub i64);`, `struct Name(pub String);`, `struct Name(pub Instant);`, or `struct Name(pub uuid::Uuid);`").to_compile_error().into(),
        },
        _ => return syn::Error::new_spanned(&d.ident, "`#[derive(Stored)]` is on a newtype: `struct Name(pub i64);`, `struct Name(pub String);`, `struct Name(pub Instant);`, or `struct Name(pub uuid::Uuid);`").to_compile_error().into(),
    };
    let inner_s = inner.to_token_stream().to_string();
    let mut flags = Vec::new();
    for a in d.attrs.iter().filter(|a| a.path().is_ident("stored")) {
        let ts: TS = match a.parse_args() {
            Ok(t) => t,
            Err(e) => return e.to_compile_error().into(),
        };
        for t in ts {
            match t {
                TokenTree::Ident(i) if ["fresh", "key", "uuid", "arithmetic", "ordered"].contains(&i.to_string().as_str()) => flags.push(i.to_string()),
                TokenTree::Punct(p) if p.as_char() == ',' => {}
                other => return syn::Error::new(other.span(), "#[stored(..)] takes `fresh`, `key`, `uuid`, `ordered`, and `arithmetic`").to_compile_error().into(),
            }
        }
    }
    let is_key = flags.iter().any(|f| f == "key" || f == "uuid");
    let is_fresh = flags.iter().any(|f| f == "fresh");
    let order = if flags.iter().any(|f| f == "arithmetic") {
        quote!(, arithmetic)
    } else if flags.iter().any(|f| f == "ordered") {
        quote!(, ordered)
    } else {
        quote!()
    };
    let base = match inner_s.as_str() {
        "i64" if is_key => {
            return syn::Error::new_spanned(&inner, "`key` and `uuid` are for `String` or `uuid::Uuid` newtypes, not `i64`").to_compile_error().into()
        }
        "i64" => quote!(::mithaq::stored_newtype!(#name(i64) #order);),
        "String" if order.is_empty() && (is_key || is_fresh) => {
            quote!(::mithaq::stored_newtype!(#name(String), key);)
        }
        "String" if order.is_empty() => quote!(::mithaq::stored_newtype!(#name(String));),
        "String" => return syn::Error::new_spanned(&inner, "`ordered` and `arithmetic` are for a number: a `String` newtype is compared with `==` only").to_compile_error().into(),
        "Instant" | "mithaq :: Instant" | ":: mithaq :: Instant" if is_key => {
            return syn::Error::new_spanned(&inner, "`key` and `uuid` are for `String` or `uuid::Uuid` newtypes, not `Instant`").to_compile_error().into()
        }
        "Instant" | "mithaq :: Instant" | ":: mithaq :: Instant" if !flags.iter().any(|f| f == "arithmetic") => {
            quote!(::mithaq::stored_newtype!(#name(Instant));)
        }
        "Instant" | "mithaq :: Instant" | ":: mithaq :: Instant" => {
            return syn::Error::new_spanned(&inner, "an `Instant` newtype is `ordered`, not `arithmetic`").to_compile_error().into()
        }
        "Date" | "mithaq :: Date" | ":: mithaq :: Date" if is_key => {
            return syn::Error::new_spanned(&inner, "`key` and `uuid` are for `String` or `uuid::Uuid` newtypes, not `Date`").to_compile_error().into()
        }
        "Date" | "mithaq :: Date" | ":: mithaq :: Date" if !flags.iter().any(|f| f == "arithmetic") => {
            quote!(::mithaq::stored_newtype!(#name(Date));)
        }
        "Date" | "mithaq :: Date" | ":: mithaq :: Date" => {
            return syn::Error::new_spanned(&inner, "a `Date` newtype is `ordered`, not `arithmetic`").to_compile_error().into()
        }
        "Uuid" | "uuid :: Uuid" | ":: uuid :: Uuid" if order.is_empty() => {
            quote!(::mithaq::stored_newtype!(#name(uuid: #inner));)
        }
        "Uuid" | "uuid :: Uuid" | ":: uuid :: Uuid" => {
            return syn::Error::new_spanned(&inner, "`ordered` and `arithmetic` are for a number: a `Uuid` newtype is compared with `==` only").to_compile_error().into()
        }
        _ => return syn::Error::new_spanned(&inner, "a `#[derive(Stored)]` newtype wraps `i64`, `String`, `Instant`, or `uuid::Uuid`").to_compile_error().into(),
    };
    let fresh = is_fresh.then(|| quote!(impl ::mithaq::FreshId for #name {}));
    quote! {
        #base
        ::mithaq::mithaq_scalar!(#name);
        #fresh
    }
    .into()
}

/// A struct's fields: (member for access, name for its input, type, visibility).
fn members(fields: &Fields) -> Vec<(TS, String, Type, syn::Visibility)> {
    fields
        .iter()
        .enumerate()
        .map(|(i, f)| match &f.ident {
            Some(id) => (quote!(#id), id.to_string(), f.ty.clone(), f.vis.clone()),
            None => {
                let idx = syn::Index::from(i);
                (quote!(#idx), i.to_string(), f.ty.clone(), f.vis.clone())
            }
        })
        .collect()
}

/// True if `ty` syntactically mentions `Vec<..>` (whose symbolic twin `List<I>` is not `Copy`).
fn contains_vec(ty: &Type) -> bool {
    match ty {
        Type::Path(p) => p.path.segments.iter().any(|seg| {
            if seg.ident == "Vec" {
                return true;
            }
            if let PathArguments::AngleBracketed(ab) = &seg.arguments {
                ab.args.iter().any(|a| matches!(a, GenericArgument::Type(t) if contains_vec(t)))
            } else {
                false
            }
        }),
        Type::Array(a) => contains_vec(&a.elem),
        Type::Tuple(t) => t.elems.iter().any(contains_vec),
        Type::Group(g) => contains_vec(&g.elem),
        Type::Paren(p) => contains_vec(&p.elem),
        _ => false,
    }
}

/// The symbolic twin of a struct: the same fields, each its type's twin.
fn sym_struct(d: &DeriveInput, fields: &Fields, sym: &syn::Ident, derive_copy: bool) -> TS {
    let vis = &d.vis;
    let doc = format!("The symbolic twin of [`{}`]: what a deed sees in its place (`Sym<{}>`).", d.ident, d.ident);
    let derives = if derive_copy {
        quote!(#[derive(::core::clone::Clone, ::core::marker::Copy)])
    } else {
        quote!(#[derive(::core::clone::Clone)])
    };
    match fields {
        Fields::Named(_) => {
            let fs = members(fields).into_iter().map(|(m, _, t, v)| quote!(#v #m: ::mithaq::Sym<#t>));
            quote!(#[doc = #doc] #derives #vis struct #sym { #(#fs),* })
        }
        Fields::Unnamed(_) => {
            let fs = members(fields).into_iter().map(|(_, _, t, v)| quote!(#v ::mithaq::Sym<#t>));
            quote!(#[doc = #doc] #derives #vis struct #sym(#(#fs),*);)
        }
        Fields::Unit => quote!(#[doc = #doc] #derives #vis struct #sym;),
    }
}

/// A field marked `#[logged]`: its values are told to the service's observer.
fn is_logged(f: &syn::Field) -> bool {
    f.attrs.iter().any(|a| a.path().is_ident("logged"))
}

fn no_generics(d: &DeriveInput, what: &str) -> Option<TokenStream> {
    (!d.generics.params.is_empty()).then(|| syn::Error::new_spanned(&d.generics, format!("`#[derive({what})]` is on a type with no generic parameters")).to_compile_error().into())
}

fn request_struct(d: &DeriveInput, fields: &Fields, item: bool) -> TS {
    let name = &d.ident;
    let sym = format_ident!("{}Sym", name);
    let ms = members(fields);
    if item {
        for (_, n, t, _) in &ms {
            if contains_vec(t) {
                return syn::Error::new_spanned(
                    t,
                    format!("`#[derive(Item)]` field `{n}` cannot contain a nested `Vec<..>` list"),
                )
                .to_compile_error();
            }
        }
    }
    let decl = sym_struct(d, fields, &sym, true);
    let slots = ms.iter().zip(fields.iter()).map(|((_, n, t, _), f)| {
        let slots = quote!(<#t as ::mithaq::Request>::slots(&::mithaq::support::join(name, #n), out););
        if is_logged(f) {
            quote!({ let start = out.len(); #slots for s in &mut out[start..] { s.logged = true; } })
        } else {
            slots
        }
    });
    let flat = ms.iter().map(|(m, _, _, _)| quote!(::mithaq::Request::flatten(&self.#m, out);));
    let items = ms.iter().map(|(m, n, _, _)| quote!(::mithaq::Request::items(&self.#m, &::mithaq::support::join(name, #n), out);));
    let build = match fields {
        Fields::Named(_) => {
            let bs = ms.iter().map(|(m, _, t, _)| quote!(#m: <#t as ::mithaq::Request>::build(src)));
            quote!(#sym { #(#bs),* })
        }
        Fields::Unnamed(_) => {
            let bs = ms.iter().map(|(_, _, t, _)| quote!(<#t as ::mithaq::Request>::build(src)));
            quote!(#sym(#(#bs),*))
        }
        Fields::Unit => quote!(#sym),
    };
    let item_impl = item.then(|| quote!(impl ::mithaq::Item for #name {}));
    quote! {
        #decl
        impl ::mithaq::HasSym for #name {
            type Sym = #sym;
            type OptSym = ::mithaq::OptSym<#sym>;
        }
        impl ::mithaq::ops::MithaqNoneRet for #sym {}
        impl ::mithaq::Request for #name {
            #[allow(unused_variables)]
            fn slots(name: &str, out: &mut ::std::vec::Vec<::mithaq::Slot>) { #(#slots)* }
            #[allow(unused_variables)]
            fn flatten(&self, out: &mut ::std::vec::Vec<::mithaq::Value>) { #(#flat)* }
            #[allow(unused_variables)]
            fn build(src: &mut dyn ::core::iter::Iterator<Item = ::mithaq::support::Expr>) -> #sym { #build }
            #[allow(unused_variables)]
            fn items(&self, name: &str, out: &mut ::std::vec::Vec<(::std::string::String, ::mithaq::Value)>) { #(#items)* }
            fn opt_slots(name: &str, out: &mut ::std::vec::Vec<::mithaq::Slot>) {
                ::mithaq::support::opt_sym_slots::<Self>(name, out);
            }
            fn opt_flatten(opt: &::core::option::Option<Self>, out: &mut ::std::vec::Vec<::mithaq::Value>) {
                ::mithaq::support::opt_sym_flatten(opt, out);
            }
            fn opt_build(src: &mut dyn ::core::iter::Iterator<Item = ::mithaq::support::Expr>) -> ::mithaq::OptSym<#sym> {
                ::mithaq::support::opt_sym_build::<Self>(src)
            }
            fn opt_items(opt: &::core::option::Option<Self>, name: &str, out: &mut ::std::vec::Vec<(::std::string::String, ::mithaq::Value)>) {
                ::mithaq::support::opt_sym_items(opt, name, out);
            }
        }
        impl ::mithaq::IntoSym<#sym> for #sym {
            fn into_sym(self) -> #sym { self }
        }
        #item_impl
    }
}

/// An enum with data in a request: one input for its variant (`name.case`), and each variant's
/// data as optional inputs (`name.variant.field?`), absent where another variant is given.
/// Variant `Vec<I>` fields lower to list inputs (`name.variant.field`, `Ty::Raw`) without `?` so
/// their `name.variant.field[*]` item lists round-trip in both trace and concrete runs.
fn request_enum(d: &DeriveInput, e: &syn::DataEnum, item: bool) -> TS {
    let name = &d.ident;
    let vis = &d.vis;
    let sym = format_ident!("{}Sym", name);
    let case_ty = format_ident!("{}Case", name);
    let names: Vec<String> = e.variants.iter().map(|v| snake(&v.ident.to_string())).collect();
    // every variant's fields in order: (variant index, member, input name, type)
    let mut all: Vec<(usize, TS, String, Type)> = Vec::new();
    let mut logged: Vec<bool> = Vec::new();
    for (vi, v) in e.variants.iter().enumerate() {
        for ((m, n, t, _), f) in members(&v.fields).into_iter().zip(v.fields.iter()) {
            logged.push(is_logged(f));
            if item && contains_vec(&t) {
                return syn::Error::new_spanned(
                    &t,
                    format!("`#[derive(Item)]` variant `{}::{}` cannot contain a nested `Vec<..>` list", name, v.ident),
                )
                .to_compile_error();
            }
            all.push((vi, m, format!("{}.{}", names[vi], n), t));
        }
    }
    let sym_fields = all.iter().map(|(_, _, _, t)| quote!(::mithaq::Sym<#t>));
    let slots = all.iter().zip(&logged).map(|((_, _, n, t), logged)| {
        quote! {
            let start = out.len();
            <#t as ::mithaq::Request>::slots(&::mithaq::support::join(name, #n), out);
            for s in &mut out[start..] {
                s.logged |= #logged;
                if s.ty != ::mithaq::support::Ty::Raw && !s.name.ends_with('?') { s.name.push('?'); }
                if !s.domain.is_empty() && !s.domain.contains(&::mithaq::Value::Null) {
                    s.domain.insert(0, ::mithaq::Value::Null);
                }
            }
        }
    });
    let case_decl = e.variants.iter().map(|v| {
        let vi = &v.ident;
        match &v.fields {
            Fields::Named(_) => {
                let fs = members(&v.fields).into_iter().map(|(m, _, t, _)| quote!(#m: ::mithaq::Sym<#t>));
                quote!(#vi { #(#fs),* })
            }
            Fields::Unnamed(_) => {
                let fs = members(&v.fields).into_iter().map(|(_, _, t, _)| quote!(::mithaq::Sym<#t>));
                quote!(#vi(#(#fs),*))
            }
            Fields::Unit => quote!(#vi),
        }
    });
    // flatten: the variant's name, then every variant's data (absent for the others)
    let flat_arms = e.variants.iter().enumerate().map(|(vi, v)| {
        let vid = &v.ident;
        let binds: Vec<syn::Ident> = (0..v.fields.len()).map(|k| format_ident!("f{}", k)).collect();
        let pat = match &v.fields {
            Fields::Named(n) => {
                let ids = n.named.iter().map(|f| f.ident.as_ref().unwrap());
                quote!(#name::#vid { #(#ids: #binds),* })
            }
            Fields::Unnamed(_) => quote!(#name::#vid(#(#binds),*)),
            Fields::Unit => quote!(#name::#vid),
        };
        let tag = &names[vi];
        let mut parts = Vec::new();
        let mut k = 0;
        for (fvi, _, n, t) in &all {
            if *fvi == vi {
                let b = &binds[k];
                k += 1;
                parts.push(quote!(::mithaq::Request::flatten(#b, out);));
            } else {
                parts.push(quote! {{
                    let mut s = ::std::vec::Vec::new();
                    <#t as ::mithaq::Request>::slots(#n, &mut s);
                    for slot in s {
                        if slot.ty == ::mithaq::support::Ty::Raw {
                            out.push(::mithaq::Value::List(::std::vec::Vec::new()));
                        } else {
                            out.push(::mithaq::support::absent());
                        }
                    }
                }});
            }
        }
        quote!(#pat => { out.push(::mithaq::Value::Text(#tag.to_string())); #(#parts)* })
    });
    let item_arms = e.variants.iter().enumerate().map(|(vi, v)| {
        let vid = &v.ident;
        let binds: Vec<syn::Ident> = (0..v.fields.len()).map(|k| format_ident!("f{}", k)).collect();
        let pat = match &v.fields {
            Fields::Named(n) => {
                let ids = n.named.iter().map(|f| f.ident.as_ref().unwrap());
                quote!(#name::#vid { #(#ids: #binds),* })
            }
            Fields::Unnamed(_) => quote!(#name::#vid(#(#binds),*)),
            Fields::Unit => quote!(#name::#vid),
        };
        let mut parts = Vec::new();
        let mut k = 0;
        for (fvi, _, n, _) in &all {
            if *fvi == vi {
                let b = &binds[k];
                k += 1;
                parts.push(quote!(::mithaq::Request::items(#b, &::mithaq::support::join(name, #n), out);));
            }
        }
        quote!(#pat => { #(#parts)* })
    });
    let builds = all.iter().map(|(_, _, _, t)| quote!(<#t as ::mithaq::Request>::build(src)));
    let idx: Vec<syn::Ident> = (0..all.len()).map(|k| format_ident!("x{}", k)).collect();
    let case_arms = e.variants.iter().enumerate().map(|(vi, v)| {
        let vid = &v.ident;
        let mine: Vec<(&TS, &syn::Ident)> = all.iter().zip(&idx).filter(|((fvi, ..), _)| *fvi == vi).map(|((_, m, ..), x)| (m, x)).collect();
        let body = match &v.fields {
            Fields::Named(_) => {
                let fs = mine.iter().map(|(m, x)| quote!(#m: #x));
                quote!(#case_ty::#vid { #(#fs),* })
            }
            Fields::Unnamed(_) => {
                let xs = mine.iter().map(|(_, x)| x);
                quote!(#case_ty::#vid(#(#xs),*))
            }
            Fields::Unit => quote!(#case_ty::#vid),
        };
        quote!(#vi => #body,)
    });
    let domain = names.iter().map(|n| quote!(::mithaq::Value::Text(#n.to_string())));
    // `is_<variant>()`: whether the request gives that variant, as a lazy condition
    let is_fns = e.variants.iter().zip(&names).map(|(v, tag)| {
        let f = format_ident!("is_{}", tag);
        let doc = format!("Whether the request gives [`{name}::{}`], as a lazy [`Cond`](::mithaq::Cond) (no `match`).", v.ident);
        quote! {
            #[doc = #doc]
            #vis fn #f(&self) -> ::mithaq::Cond {
                self.0.equals(::mithaq::Val::lit(#tag))
            }
        }
    });
    let sym_doc = format!("The symbolic twin of [`{name}`] (`Sym<{name}>`): `match` it to get a [`{case_ty}`], asking once which variant it is, or test one variant with `is_<variant>()`.");
    let case_doc = format!("[`{name}`] as a deed matches it: the variant asked, its data symbolic.");
    let item_impl = item.then(|| quote!(impl ::mithaq::Item for #name {}));
    quote! {
        #[doc = #sym_doc]
        #[derive(::core::clone::Clone, ::core::marker::Copy)]
        #vis struct #sym(::mithaq::Val<::std::string::String> #(, #sym_fields)*);
        #[doc = #case_doc]
        #[derive(::core::clone::Clone, ::core::marker::Copy)]
        #vis enum #case_ty { #(#case_decl),* }
        impl #sym {
            #(#is_fns)*
        }
        impl ::mithaq::HasSym for #name {
            type Sym = #sym;
            type OptSym = ::mithaq::OptSym<#sym>;
        }
        impl ::mithaq::ops::MithaqNoneRet for #sym {}
        impl ::mithaq::Request for #name {
            #[allow(unused_variables)]
            fn slots(name: &str, out: &mut ::std::vec::Vec<::mithaq::Slot>) {
                out.push(::mithaq::Slot {
                    name: ::mithaq::support::join(name, "case"),
                    ty: ::mithaq::support::Ty::Enum,
                    domain: ::std::vec![#(#domain),*],
                    logged: false,
                });
                #(#slots)*
            }
            fn flatten(&self, out: &mut ::std::vec::Vec<::mithaq::Value>) {
                match self { #(#flat_arms)* }
            }
            #[allow(unused_variables)]
            fn build(src: &mut dyn ::core::iter::Iterator<Item = ::mithaq::support::Expr>) -> #sym {
                #sym(::mithaq::Val::from_expr(::mithaq::support::next_input(src)) #(, #builds)*)
            }
            #[allow(unused_variables)]
            fn items(&self, name: &str, out: &mut ::std::vec::Vec<(::std::string::String, ::mithaq::Value)>) {
                match self { #(#item_arms)* }
            }
            fn opt_slots(name: &str, out: &mut ::std::vec::Vec<::mithaq::Slot>) {
                ::mithaq::support::opt_sym_slots::<Self>(name, out);
            }
            fn opt_flatten(opt: &::core::option::Option<Self>, out: &mut ::std::vec::Vec<::mithaq::Value>) {
                ::mithaq::support::opt_sym_flatten(opt, out);
            }
            fn opt_build(src: &mut dyn ::core::iter::Iterator<Item = ::mithaq::support::Expr>) -> ::mithaq::OptSym<#sym> {
                ::mithaq::support::opt_sym_build::<Self>(src)
            }
            fn opt_items(opt: &::core::option::Option<Self>, name: &str, out: &mut ::std::vec::Vec<(::std::string::String, ::mithaq::Value)>) {
                ::mithaq::support::opt_sym_items(opt, name, out);
            }
        }
        impl ::mithaq::IntoSym<#sym> for #sym {
            fn into_sym(self) -> #sym { self }
        }
        impl ::mithaq::ops::CaseOp for #sym {
            type Output = #case_ty;
            #[track_caller]
            fn op_case(self) -> #case_ty {
                let #sym(tag #(, #idx)*) = self;
                match ::mithaq::support::variant_of(tag, &[#(#names),*]) {
                    #(#case_arms)*
                    _ => ::core::unreachable!("a variant outside the enum's"),
                }
            }
        }
        #item_impl
    }
}

/// `#[derive(Request)]` (and `#[derive(Item)]`).
pub fn request(item: TokenStream, is_item: bool) -> TokenStream {
    let what = if is_item { "Item" } else { "Request" };
    let d = match derive_input(item) {
        Ok(d) => d,
        Err(e) => return e,
    };
    if let Some(e) = no_generics(&d, what) {
        return e;
    }
    match &d.data {
        Data::Struct(s) => request_struct(&d, &s.fields, is_item).into(),
        Data::Enum(e) => request_enum(&d, e, is_item).into(),
        _ => syn::Error::new_spanned(&d.ident, format!("`#[derive({what})]` is on a struct or an enum")).to_compile_error().into(),
    }
}

fn unwrap_option_ty(ty: &Type) -> Option<Type> {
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

fn is_option_ty(ty: &Type) -> bool {
    unwrap_option_ty(ty).is_some()
}

/// `#[derive(Answer)]` on a struct.
pub fn answer(item: TokenStream) -> TokenStream {
    let d = match derive_input(item) {
        Ok(d) => d,
        Err(e) => return e,
    };
    if let Some(e) = no_generics(&d, "Answer") {
        return e;
    }
    let Data::Struct(s) = &d.data else {
        return syn::Error::new_spanned(&d.ident, "`#[derive(Answer)]` is on a struct (an enum of answers is not in the 0.2 kit yet)").to_compile_error().into();
    };
    let name = &d.ident;
    let vis = &d.vis;
    let tname = name.to_string();
    let sym = format_ident!("{}Sym", name);
    let ms = members(&s.fields);
    let can_copy = !ms.iter().any(|(_, _, t, _)| contains_vec(t));
    let decl = sym_struct(&d, &s.fields, &sym, can_copy);
    let tree = ms.iter().map(|(m, n, t, _)| quote!((#n, <#t as ::mithaq::Answer>::tree(&s.#m))));
    let decode = match &s.fields {
        Fields::Named(_) => {
            let fs = ms.iter().map(|(m, _, t, _)| quote!(#m: <#t as ::mithaq::Answer>::decode(&it.next()?.1)?));
            quote!(#name { #(#fs),* })
        }
        Fields::Unnamed(_) => {
            let fs = ms.iter().map(|(_, _, t, _)| quote!(<#t as ::mithaq::Answer>::decode(&it.next()?.1)?));
            quote!(#name(#(#fs),*))
        }
        Fields::Unit => quote!(#name),
    };
    let builder_ts = match &s.fields {
        Fields::Named(named) => {
            let builder_ty = format_ident!("{}Builder", name);
            let fields_mod = format_ident!("{}_fields", snake(&tname));
            let fs: Vec<(&syn::Ident, &Type)> = named
                .named
                .iter()
                .map(|f| (f.ident.as_ref().unwrap(), &f.ty))
                .collect();
            let req_indices: Vec<usize> = fs
                .iter()
                .enumerate()
                .filter(|(_, (_, ty))| !is_option_ty(ty))
                .map(|(i, _)| i)
                .collect();
            let req_consts: Vec<syn::Ident> = req_indices
                .iter()
                .map(|&i| format_ident!("SET_{}", fs[i].0.to_string().to_uppercase()))
                .collect();
            let req_markers: Vec<TS> = req_indices
                .iter()
                .map(|&i| {
                    let fi = fs[i].0;
                    quote!(pub struct #fi;)
                })
                .collect();
            let g_decls: Vec<TS> = req_consts.iter().map(|c| quote!(const #c: bool = false)).collect();
            let g_params: Vec<TS> = req_consts.iter().map(|c| quote!(const #c: bool)).collect();
            let g_args: Vec<TS> = req_consts.iter().map(|c| quote!(#c)).collect();
            let g_false: Vec<TS> = req_consts.iter().map(|_| quote!(false)).collect();
            let struct_fields = fs.iter().map(|(fi, ty)| quote!(#fi: ::core::option::Option<::mithaq::Sym<#ty>>));
            let init_fields = fs.iter().map(|(fi, _)| quote!(#fi: ::core::option::Option::None));
            let mut setters = Vec::new();
            for (idx, (fi, ty)) in fs.iter().enumerate() {
                if let Some(req_pos) = req_indices.iter().position(|&r| r == idx) {
                    let ret_args: Vec<TS> = req_consts
                        .iter()
                        .enumerate()
                        .map(|(p, c)| if p == req_pos { quote!(true) } else { quote!(#c) })
                        .collect();
                    let pass_fields = fs.iter().map(|(other, _)| quote!(#other: self.#other));
                    setters.push(quote! {
                        /// Sets required answer field `#fi`.
                        pub fn #fi(mut self, value: impl ::mithaq::IntoSym<::mithaq::Sym<#ty>>) -> #builder_ty<#(#ret_args),*> {
                            self.#fi = ::core::option::Option::Some(::mithaq::IntoSym::into_sym(value));
                            #builder_ty { #(#pass_fields),* }
                        }
                    });
                } else if let Some(inner_ty) = unwrap_option_ty(ty) {
                    setters.push(quote! {
                        /// Sets optional answer field `#fi`.
                        pub fn #fi(mut self, value: impl ::mithaq::IntoOptVal<#inner_ty>) -> Self {
                            self.#fi = ::core::option::Option::Some(::mithaq::IntoOptVal::into_opt_val(value));
                            self
                        }
                    });
                } else {
                    setters.push(quote! {
                        /// Sets optional answer field `#fi`.
                        pub fn #fi(mut self, value: impl ::mithaq::IntoSym<::mithaq::Sym<#ty>>) -> Self {
                            self.#fi = ::core::option::Option::Some(::mithaq::IntoSym::into_sym(value));
                            self
                        }
                    });
                }
            }
            let provided_bounds: Vec<TS> = req_indices
                .iter()
                .zip(&req_consts)
                .map(|(&idx, c)| {
                    let fi = fs[idx].0;
                    quote!((): ::mithaq::FieldProvided<#name, #fields_mod::#fi, #c>)
                })
                .collect();
            let where_provided = if provided_bounds.is_empty() {
                quote!()
            } else {
                quote!(where #(#provided_bounds),*)
            };
            let finish_fields = fs.iter().map(|(fi, ty)| {
                if is_option_ty(ty) {
                    quote!(#fi: self.#fi.unwrap_or_else(::mithaq::Val::none))
                } else {
                    quote!(#fi: self.#fi.expect("required answer field checked at compile time"))
                }
            });
            let doc = format!("Typestate builder for [`{tname}`]'s symbolic answer (`{tname}::new()`).");
            quote! {
                #[doc(hidden)]
                #[allow(non_camel_case_types, dead_code)]
                #vis mod #fields_mod {
                    #(#req_markers)*
                }
                #[doc = #doc]
                #vis struct #builder_ty<#(#g_decls),*> {
                    #(#struct_fields),*
                }
                impl<#(#g_params),*> ::mithaq::ops::MithaqSetter for #builder_ty<#(#g_args),*> {}
                #[allow(dead_code)]
                impl<#(#g_params),*> #builder_ty<#(#g_args),*> {
                    #(#setters)*
                    /// Finishes building the symbolic answer once all required fields are set.
                    pub fn build(self) -> #sym
                    #where_provided
                    {
                        #sym { #(#finish_fields),* }
                    }
                }
                #[allow(dead_code)]
                impl #name {
                    /// Starts a typestate builder for this answer struct.
                    pub fn new() -> #builder_ty<#(#g_false),*> {
                        #builder_ty { #(#init_fields),* }
                    }
                }
            }
        }
        _ => quote!(),
    };
    quote! {
        #decl
        #builder_ts
        impl ::mithaq::HasSym for #name {
            type Sym = #sym;
            type OptSym = ::mithaq::OptSym<#sym>;
        }
        impl ::mithaq::ops::MithaqNoneRet for #sym {}
        impl ::mithaq::Answer for #name {
            #[allow(unused_variables)]
            fn tree(s: &#sym) -> ::mithaq::Tree {
                ::mithaq::Tree::Node(#tname, ::std::vec![#(#tree),*])
            }
            #[allow(unused_variables, unused_mut)]
            fn decode(t: &::mithaq::Tree) -> ::core::option::Option<Self> {
                let ::mithaq::Tree::Node(_, fs) = t else { return ::core::option::Option::None };
                let mut it = fs.iter();
                ::core::option::Option::Some(#decode)
            }
        }
        impl ::mithaq::IntoSym<#sym> for #sym {
            fn into_sym(self) -> #sym { self }
        }
    }
    .into()
}

// ---------------------------------------------------------------- #[opaque]

/// `#[opaque]` on a plain function (`fn fold_code(code: &str) -> String`): the function stays
/// plain inside, and its public twin takes and gives values (`fold_code(req.code)`,
/// `fold_code(c.code)`): the tracer names the call and its arguments, it does not look in.
pub fn opaque(attr: TokenStream, item: TokenStream) -> TokenStream {
    let attr: TS = attr.into();
    if !attr.is_empty() {
        return syn::Error::new_spanned(attr, "#[opaque] takes no arguments").to_compile_error().into();
    }
    let f = syn::parse_macro_input!(item as ItemFn);
    let name = &f.sig.ident;
    let lit = name.to_string();
    let syn::ReturnType::Type(_, ret) = &f.sig.output else {
        return syn::Error::new_spanned(&f.sig, "#[opaque]: an opaque function gives a value").to_compile_error().into();
    };
    let mut ids = Vec::new();
    let mut tys = Vec::new();
    let mut param_bounds = Vec::new();
    let mut arg_exprs = Vec::new();
    let mut calls = Vec::new();
    for a in &f.sig.inputs {
        let FnArg::Typed(p) = a else {
            return syn::Error::new_spanned(a, "#[opaque]: a free function").to_compile_error().into();
        };
        let Pat::Ident(id) = &*p.pat else {
            return syn::Error::new_spanned(&p.pat, "#[opaque]: name each parameter").to_compile_error().into();
        };
        let id = &id.ident;
        // `&str` is given a `String`, `&T` a `T`
        let (ty, call): (Type, TS) = match &*p.ty {
            Type::Reference(r) if matches!(&*r.elem, Type::Path(tp) if tp.path.is_ident("str")) => (syn::parse_quote!(::std::string::String), quote!(&#id)),
            Type::Reference(r) => ((*r.elem).clone(), quote!(&#id)),
            t => (t.clone(), quote!(#id)),
        };
        if let Some(inner) = unwrap_option_ty(&ty) {
            param_bounds.push(quote!(#id: impl ::mithaq::IntoOptVal<#inner>));
            arg_exprs.push(quote!(::mithaq::IntoOptVal::into_opt_val(#id).to_expr()));
        } else {
            param_bounds.push(quote!(#id: impl ::mithaq::IntoVal<#ty>));
            arg_exprs.push(quote!(::mithaq::IntoVal::into_val(#id).to_expr()));
        }
        ids.push(id.clone());
        tys.push(ty);
        calls.push(call);
    }
    let vis = &f.vis;
    let attrs = &f.attrs;
    let inputs = &f.sig.inputs;
    let body = &f.block;
    if let Type::Tuple(tup) = &**ret {
        if tup.elems.len() >= 2 {
            let elem_tys: Vec<&Type> = tup.elems.iter().collect();
            let concrete_extracts: Vec<TS> = (0..elem_tys.len())
                .map(|i| {
                    let idx = syn::Index::from(i);
                    quote!(::mithaq::Val::from_expr(::mithaq::support::Expr::Lit(
                        ::mithaq::Stored::to_value(&out.#idx)
                    )))
                })
                .collect();
            let sym_calls: Vec<TS> = elem_tys
                .iter()
                .enumerate()
                .map(|(i, ety)| {
                    let proj_name = format!("{lit}.{i}");
                    let idx = syn::Index::from(i);
                    let ix = 0..ids.len();
                    quote! {
                        ::mithaq::support::opaque_call_val::<#ety>(
                            #proj_name,
                            args.clone(),
                            precomputed.as_ref().map(|out| ::mithaq::Stored::to_value(&out.#idx)),
                            |v| {
                                let _ = &v;
                                #(let #ids: #tys = <#tys as ::mithaq::Stored>::from_value(&v[#ix]).expect(::core::concat!("an argument of `", #lit, "`"));)*
                                ::mithaq::Stored::to_value(&plain(#(#calls),*).#idx)
                            },
                        )
                    }
                })
                .collect();
            let ix_c = 0..ids.len();
            let ix_p = 0..ids.len();
            return quote! {
                #(#attrs)*
                #[track_caller]
                #vis fn #name(#(#param_bounds),*) -> (#(::mithaq::Val<#elem_tys>),*) {
                    fn plain(#inputs) -> #ret #body
                    let args = ::std::vec![#(#arg_exprs),*];
                    if let ::core::option::Option::Some(v) = ::mithaq::support::opaque_concrete_args(&args) {
                        let _ = &v;
                        #(let #ids: #tys = <#tys as ::mithaq::Stored>::from_value(&v[#ix_c]).expect(::core::concat!("an argument of `", #lit, "`"));)*
                        let out = plain(#(#calls),*);
                        return (#(#concrete_extracts),*);
                    }
                    let precomputed: ::core::option::Option<#ret> = args
                        .iter()
                        .map(|a| a.val())
                        .collect::<::core::option::Option<::std::vec::Vec<::mithaq::Value>>>()
                        .map(|v| {
                            let _ = &v;
                            #(let #ids: #tys = <#tys as ::mithaq::Stored>::from_value(&v[#ix_p]).expect(::core::concat!("an argument of `", #lit, "`"));)*
                            plain(#(#calls),*)
                        });
                    (#(#sym_calls),*)
                }
            }
            .into();
        }
    }
    let ix = 0..ids.len();
    quote! {
        #(#attrs)*
        #[track_caller]
        #vis fn #name(#(#param_bounds),*) -> ::mithaq::Val<#ret> {
            fn plain(#inputs) -> #ret #body
            let args = ::std::vec![#(#arg_exprs),*];
            ::mithaq::support::opaque_call::<#ret>(#lit, args, |v| {
                let _ = &v;
                #(let #ids: #tys = <#tys as ::mithaq::Stored>::from_value(&v[#ix]).expect(::core::concat!("an argument of `", #lit, "`"));)*
                ::mithaq::Stored::to_value(&plain(#(#calls),*))
            })
        }
    }
    .into()
}

#[cfg(test)]
mod tests {
    use super::uses_verbs;

    /// Regression test for R2-P1-15: `uses_verbs` must recognize turbofish method calls such as
    /// `world.insert::<K>(..)` and nested generic arguments `world.insert_each::<K, Vec<Item>, _>(..)`.
    #[test]
    fn uses_verbs_recognizes_turbofish_calls() {
        let plain: proc_macro2::TokenStream = quote::quote!({ world.insert(rec); });
        assert!(uses_verbs(plain));

        let turbofish: proc_macro2::TokenStream = quote::quote!({ world.insert::<Order>(rec); });
        assert!(uses_verbs(turbofish));

        let nested: proc_macro2::TokenStream =
            quote::quote!({ world.insert_each::<Order, Vec<Item>, _>(req.items, |x| x); });
        assert!(uses_verbs(nested));

        let field_access: proc_macro2::TokenStream = quote::quote!({ let _ = req.insert; });
        assert!(!uses_verbs(field_access));

        let read_only: proc_macro2::TokenStream = quote::quote!({ let _ = world.get(Order::key(id)); });
        assert!(!uses_verbs(read_only));
    }
}
