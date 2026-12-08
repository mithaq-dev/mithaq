//! Top-level single-record pick substitution for path writes.

use std::collections::{BTreeMap, BTreeSet};

use mithaq::inspect::{Branch, Expr, Over, SelRef, Src, W};

pub fn path_top_picks(p: &mithaq::inspect::PathModel, writes: &[W]) -> BTreeMap<String, Src> {
    let mut by_kind: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut first_src: BTreeMap<String, Src> = BTreeMap::new();
    let mut visit_expr = |e: &Expr| {
        let mut ls = Vec::new();
        e.leaves(&mut ls);
        for l in ls {
            if let Expr::Field {
                src: src @ Src::Aggregate { sel, .. },
                ..
            } = l
            {
                let sig = format!("{src:?}");
                by_kind.entry(sel.kind.clone()).or_default().insert(sig);
                first_src
                    .entry(sel.kind.clone())
                    .or_insert_with(|| src.clone());
            }
        }
    };
    for a in &p.asked {
        for e in a.atom.exprs() {
            visit_expr(e);
        }
    }
    for w in writes {
        match &w.write {
            mithaq::inspect::Write::Insert { fields, .. }
            | mithaq::inspect::Write::InsertAll { fields, .. }
            | mithaq::inspect::Write::ReplaceAll { fields, .. } => {
                for (_, e) in fields {
                    visit_expr(e);
                }
            }
            mithaq::inspect::Write::Set {
                key,
                sets,
                if_absent,
                ..
            } => {
                for (_, e) in key.iter().chain(sets).chain(if_absent.iter().flatten()) {
                    visit_expr(e);
                }
            }
            mithaq::inspect::Write::Delete { key, .. } => {
                for (_, e) in key {
                    visit_expr(e);
                }
            }
            _ => {}
        }
    }
    first_src
        .into_iter()
        .filter(|(k, _)| by_kind.get(k).is_some_and(|s| s.len() == 1))
        .collect()
}

fn subst_pick_sel(sel: &SelRef, repl: &[(Src, Src)]) -> SelRef {
    let mut o = sel.clone();
    for l in o.pred.iter_mut().flatten() {
        l.atom = subst_pick_atom(&l.atom, repl);
    }
    o.limit = o.limit.as_ref().map(|e| subst_pick_expr(e, repl));
    o.within = o.within.as_ref().map(|w| Box::new(subst_pick_sel(w, repl)));
    o
}

fn subst_pick_expr(e: &Expr, repl: &[(Src, Src)]) -> Expr {
    match e {
        Expr::Field { src, field, val } => {
            let new_src = repl
                .iter()
                .find(|(f, _)| f == src)
                .map(|(_, t)| t.clone())
                .unwrap_or_else(|| match src {
                    Src::Rec { kind, key } => Src::Rec {
                        kind: kind.clone(),
                        key: key
                            .iter()
                            .map(|(c, x)| (c.clone(), subst_pick_expr(x, repl)))
                            .collect(),
                    },
                    Src::Aggregate { sel, order } => Src::Aggregate {
                        sel: Box::new(subst_pick_sel(sel, repl)),
                        order: order.clone(),
                    },
                    other => other.clone(),
                });
            Expr::Field {
                src: new_src,
                field: field.clone(),
                val: val.clone(),
            }
        }
        Expr::Agg {
            sel,
            op,
            field,
            val,
        } => Expr::Agg {
            sel: Box::new(subst_pick_sel(sel, repl)),
            op: *op,
            field: field.clone(),
            val: val.clone(),
        },
        Expr::Bin { op, l, r } => Expr::Bin {
            op: *op,
            l: Box::new(subst_pick_expr(l, repl)),
            r: Box::new(subst_pick_expr(r, repl)),
        },
        Expr::Call { name, args, val, f } => Expr::Call {
            name: name.clone(),
            args: args.iter().map(|a| subst_pick_expr(a, repl)).collect(),
            val: val.clone(),
            f: *f,
        },
        Expr::If { test, then, els } => Expr::If {
            test: Box::new(subst_pick_atom(test, repl)),
            then: Box::new(subst_pick_expr(then, repl)),
            els: Box::new(subst_pick_expr(els, repl)),
        },
        other => other.clone(),
    }
}

fn subst_pick_atom(a: &mithaq::inspect::Atom, repl: &[(Src, Src)]) -> mithaq::inspect::Atom {
    match a {
        mithaq::inspect::Atom::NonEmpty(s) => mithaq::inspect::Atom::NonEmpty(subst_pick_sel(s, repl)),
        other => other.map(&|x| Some(subst_pick_expr(x, repl))),
    }
}

fn subst_pick_w(w: &W, repl: &[(Src, Src)]) -> W {
    let mut out = w.clone();
    out.write = match &w.write {
        mithaq::inspect::Write::Insert {
            kind,
            fields,
            same,
            on,
        } => mithaq::inspect::Write::Insert {
            kind: kind.clone(),
            fields: fields
                .iter()
                .map(|(c, e)| (c.clone(), subst_pick_expr(e, repl)))
                .collect(),
            same: *same,
            on: on.clone(),
        },
        mithaq::inspect::Write::Set {
            kind,
            key,
            sets,
            if_absent,
        } => mithaq::inspect::Write::Set {
            kind: kind.clone(),
            key: key
                .iter()
                .map(|(c, e)| (c.clone(), subst_pick_expr(e, repl)))
                .collect(),
            sets: sets
                .iter()
                .map(|(c, e)| (c.clone(), subst_pick_expr(e, repl)))
                .collect(),
            if_absent: if_absent.as_ref().map(|fs| {
                fs.iter()
                    .map(|(c, e)| (c.clone(), subst_pick_expr(e, repl)))
                    .collect()
            }),
        },
        mithaq::inspect::Write::Delete {
            kind,
            key,
            if_present,
        } => mithaq::inspect::Write::Delete {
            kind: kind.clone(),
            key: key
                .iter()
                .map(|(c, e)| (c.clone(), subst_pick_expr(e, repl)))
                .collect(),
            if_present: *if_present,
        },
        mithaq::inspect::Write::DeleteWhere { sel } => mithaq::inspect::Write::DeleteWhere {
            sel: subst_pick_sel(sel, repl),
        },
        mithaq::inspect::Write::InsertAll { kind, over, fields } => mithaq::inspect::Write::InsertAll {
            kind: kind.clone(),
            over: match over {
                Over::List(e) => Over::List(subst_pick_expr(e, repl)),
                Over::Sel(s) => Over::Sel(subst_pick_sel(s, repl)),
            },
            fields: fields
                .iter()
                .map(|(c, e)| (c.clone(), subst_pick_expr(e, repl)))
                .collect(),
        },
        mithaq::inspect::Write::ReplaceAll {
            sel,
            kind,
            over,
            fields,
        } => mithaq::inspect::Write::ReplaceAll {
            sel: subst_pick_sel(sel, repl),
            kind: kind.clone(),
            over: match over {
                Over::List(e) => Over::List(subst_pick_expr(e, repl)),
                Over::Sel(s) => Over::Sel(subst_pick_sel(s, repl)),
            },
            fields: fields
                .iter()
                .map(|(c, e)| (c.clone(), subst_pick_expr(e, repl)))
                .collect(),
        },
        mithaq::inspect::Write::Each { sel, branches } => mithaq::inspect::Write::Each {
            sel: subst_pick_sel(sel, repl),
            branches: branches
                .iter()
                .map(|b| subst_pick_branch(b, repl))
                .collect(),
        },
        other => other.clone(),
    };
    out
}

pub(super) fn subst_pick_branch(b: &Branch, repl: &[(Src, Src)]) -> Branch {
    Branch {
        asked: b
            .asked
            .iter()
            .map(|a| mithaq::inspect::Asked {
                atom: subst_pick_atom(&a.atom, repl),
                ..a.clone()
            })
            .collect(),
        writes: b.writes.iter().map(|w| subst_pick_w(w, repl)).collect(),
    }
}

