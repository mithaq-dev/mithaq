//! Canonical expression/atom formatting, optional-field nothing-written check, and machine filter.

use mithaq::inspect::*;
use std::collections::BTreeSet;

pub(crate) fn kinfo(kind: &str) -> Option<&'static KindInfo> {
    kind_info(kind)
}

/// Inside `Expr::If { test: Atom::Null(x), then, els }`, `els` knows `x` is present.
pub(crate) fn may_be_nothing_in(e: &Expr, known: &BTreeSet<String>) -> bool {
    if !known.is_empty() && known.contains(&canon(e)) {
        return false;
    }
    match e {
        Expr::Lit(v) => *v == Value::Null,
        Expr::Input(l) => l.ends_with('?') || l.starts_with(mithaq::inspect::UNSET),
        Expr::Field { src: Src::Rec { kind, .. } | Src::Elem { kind, .. }, field, .. } => kinfo(kind).is_none_or(|i| i.optional.contains(&field.as_str())),
        Expr::Field { src: Src::Aggregate { sel, .. }, field, .. } => kinfo(&sel.kind).is_none_or(|i| i.optional.contains(&field.as_str())),
        Expr::Agg { op: AggOp::Count | AggOp::Sum, .. } => false,
        Expr::Agg { .. } | Expr::Call { .. } | Expr::Old => true,
        Expr::Bin { l, r, .. } => may_be_nothing_in(l, known) || may_be_nothing_in(r, known),
        Expr::If { test, then, els } => {
            if may_be_nothing_in(then, known) {
                return true;
            }
            if let Atom::Null(x) = &**test {
                let mut els_known = known.clone();
                els_known.insert(canon(x));
                may_be_nothing_in(els, &els_known)
            } else {
                may_be_nothing_in(els, known)
            }
        }
    }
}

/// Collect optional fields `(kind, field)` that some write of the catalog may write as 0 rather
/// than absent (`Unset`). Explicit `Write::Set { if_absent: None }` with `Expr::Lit(Value::Null)`
/// is exported via `WriteData::Unset` (absent, not 0); writes whose value is proven present on
/// their path (`known`, including `sel.pred` and `b.asked` inside `Write::Each`) cannot write
/// nothing.
pub(crate) fn collect_nothing_written(traces: &[DeedTrace], out: &mut BTreeSet<(String, String)>) {
    fn check(kind: &str, f: &str, e: &Expr, known: &BTreeSet<String>, allow_unset: bool, out: &mut BTreeSet<(String, String)>) {
        let Some(info) = kinfo(kind) else { return };
        if !info.optional.contains(&f) {
            return;
        }
        if allow_unset && matches!(e, Expr::Lit(Value::Null)) {
            return;
        }
        if may_be_nothing_in(e, known) {
            out.insert((kind.to_string(), f.to_string()));
        }
    }
    fn walk_writes(ws: &[W], known: &BTreeSet<String>, out: &mut BTreeSet<(String, String)>) {
        for w in ws {
            match &w.write {
                Write::Insert { kind, fields, same, on } => {
                    // Primary-key `insert_or_same` (`same && on != [UNIQUE_KEY]`) keeps all fields
                    // in its `fids` equality check, so keep `allow_unset = false` there.
                    let allow_unset = !*same || (on.len() == 1 && on[0] == mithaq::inspect::UNIQUE_KEY);
                    for (f, e) in fields {
                        check(kind, f, e, known, allow_unset, out);
                    }
                }
                Write::InsertAll { kind, fields, .. } | Write::ReplaceAll { kind, fields, .. } => {
                    for (f, e) in fields {
                        check(kind, f, e, known, true, out);
                    }
                }
                Write::Set { kind, sets, if_absent: None, .. } => {
                    for (f, e) in sets {
                        check(kind, f, e, known, true, out);
                    }
                }
                Write::Set { kind, sets, if_absent: Some(rec), .. } => {
                    for (f, e) in sets {
                        check(kind, f, e, known, false, out);
                    }
                    // Optional non-key fields written as explicit `Value::Null` only in `if_absent`
                    // are omitted from the inserted record (`omit_insert_null`), leaving them
                    // absent.
                    for (f, e) in rec {
                        let in_sets = sets.iter().any(|(sf, _)| sf == f);
                        check(kind, f, e, known, !in_sets, out);
                    }
                }
                Write::Each { sel, branches } => {
                    let mut sel_known = known.clone();
                    if !sel.pred.is_empty() {
                        for l in &sel.pred[0] {
                            if let Atom::Null(x) = &l.atom {
                                if l.answer == 1 && sel.pred[1..].iter().all(|alt| alt.iter().any(|m| m.answer == 1 && canon_atom(&m.atom) == canon_atom(&l.atom))) {
                                    sel_known.insert(canon(x));
                                }
                            }
                        }
                    }
                    for b in branches {
                        let mut bk = sel_known.clone();
                        for a in &b.asked {
                            if let Atom::Null(x) = &a.atom {
                                if a.answer == 1 {
                                    bk.insert(canon(x));
                                }
                            }
                        }
                        walk_writes(&b.writes, &bk, out);
                    }
                }
                _ => {}
            }
        }
    }
    for t in traces {
        for p in &t.paths {
            if let Outcome::Done { writes } = &p.outcome {
                let mut known = BTreeSet::new();
                for a in &p.asked {
                    if let Atom::Null(x) = &a.atom {
                        if a.answer == 1 {
                            known.insert(canon(x));
                        }
                    }
                }
                walk_writes(writes, &known, out);
            }
        }
        for s in &t.sites {
            if t.reached.contains(s.id) && !t.truncated {
                continue;
            }
            for sw in s.writes {
                let Some(info) = kinfo(sw.kind) else { continue };
                let all: Vec<&str> = if sw.fields.contains(&"*") { info.fields.iter().map(|c| c.0).collect() } else { sw.fields.to_vec() };
                for f in all {
                    if info.optional.contains(&f) {
                        out.insert((sw.kind.to_string(), f.to_string()));
                    }
                }
            }
        }
    }
}

fn write_canon_val(v: &Value, out: &mut String) {
    use std::fmt::Write;
    match v {
        Value::Null => out.push('N'),
        Value::Bool(b) => out.push(if *b { 'T' } else { 'F' }),
        Value::Int(i) => {
            let _ = write!(out, "i{i}");
        }
        Value::Text(s) => {
            let _ = write!(out, "t{}:{s}", s.len());
        }
        Value::List(xs) => {
            out.push('[');
            for (i, x) in xs.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canon_val(x, out);
            }
            out.push(']');
        }
    }
}

fn write_canon_src(s: &Src, out: &mut String) {
    use std::fmt::Write;
    match s {
        Src::Rec { kind, key } => {
            let _ = write!(out, "R({}:{kind},[", kind.len());
            for (i, (c, e)) in key.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                let _ = write!(out, "{}:{c}=", c.len());
                write_canon_expr(e, out);
            }
            out.push_str("])");
        }
        Src::Elem { kind, depth } => {
            let _ = write!(out, "E({}:{kind},{depth})", kind.len());
        }
        Src::Aggregate { sel, order } => {
            out.push_str("G(");
            write_canon_sel(sel, out);
            match order {
                Some((f, desc)) => {
                    let _ = write!(out, ",S({}:{f},{desc})", f.len());
                }
                None => out.push_str(",N"),
            }
            out.push(')');
        }
    }
}

fn write_canon_sel(s: &SelRef, out: &mut String) {
    use std::fmt::Write;
    let _ = write!(out, "Sel({}:{},{},[", s.kind.len(), s.kind, s.depth);
    for (ci, conj) in s.pred.iter().enumerate() {
        if ci > 0 {
            out.push(',');
        }
        out.push('[');
        for (li, lit) in conj.iter().enumerate() {
            if li > 0 {
                out.push(',');
            }
            let _ = write!(out, "{}:", lit.answer);
            write_canon_atom(&lit.atom, out);
        }
        out.push(']');
    }
    out.push_str("],[");
    for (i, (f, desc)) in s.order.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(out, "{}:{f}:{desc}", f.len());
    }
    out.push_str("],");
    match &s.limit {
        Some(e) => {
            out.push('S');
            write_canon_expr(e, out);
        }
        None => out.push('N'),
    }
    out.push(',');
    match &s.within {
        Some(w) => {
            out.push('S');
            write_canon_sel(w, out);
        }
        None => out.push('N'),
    }
    out.push(')');
}

pub fn write_canon_atom(a: &Atom, out: &mut String) {
    use std::fmt::Write;
    match a {
        Atom::Cmp { l, op, r } => {
            out.push_str("Cmp(");
            write_canon_expr(l, out);
            let _ = write!(out, ",{op:?},");
            write_canon_expr(r, out);
            out.push(')');
        }
        Atom::Truth(e) => {
            out.push_str("Tr(");
            write_canon_expr(e, out);
            out.push(')');
        }
        Atom::Variant { e, of } => {
            out.push_str("Va(");
            write_canon_expr(e, out);
            out.push_str(",[");
            for (i, s) in of.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                let _ = write!(out, "{}:{s}", s.len());
            }
            out.push_str("])");
        }
        Atom::Null(e) => {
            out.push_str("Nu(");
            write_canon_expr(e, out);
            out.push(')');
        }
        Atom::Exists { kind, key } => {
            let _ = write!(out, "Ex({}:{kind},[", kind.len());
            for (i, (c, e)) in key.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                let _ = write!(out, "{}:{c}=", c.len());
                write_canon_expr(e, out);
            }
            out.push_str("])");
        }
        Atom::NonEmpty(s) => {
            out.push_str("Ne(");
            write_canon_sel(s, out);
            out.push(')');
        }
        Atom::In { e, list } => {
            out.push_str("In(");
            write_canon_expr(e, out);
            out.push(',');
            write_canon_expr(list, out);
            out.push(')');
        }
    }
}

pub fn write_canon_expr(e: &Expr, out: &mut String) {
    use std::fmt::Write;
    match e {
        Expr::Lit(v) => {
            out.push('L');
            write_canon_val(v, out);
        }
        Expr::Input(s) => {
            let _ = write!(out, "I{}:{s}", s.len());
        }
        Expr::Field { src, field, .. } => {
            out.push_str("F(");
            write_canon_src(src, out);
            let _ = write!(out, ",{}:{field})", field.len());
        }
        Expr::Agg { sel, op, field, .. } => {
            out.push_str("A(");
            write_canon_sel(sel, out);
            let _ = write!(out, ",{op:?},");
            match field {
                Some(f) => {
                    let _ = write!(out, "S{}:{f}", f.len());
                }
                None => out.push('N'),
            }
            out.push(')');
        }
        Expr::Bin { op, l, r } => {
            let _ = write!(out, "B({op:?},");
            write_canon_expr(l, out);
            out.push(',');
            write_canon_expr(r, out);
            out.push(')');
        }
        Expr::Call { name, args, .. } => {
            let _ = write!(out, "C({}:{name},[", name.len());
            for (i, a) in args.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canon_expr(a, out);
            }
            out.push_str("])");
        }
        Expr::Old => out.push('O'),
        Expr::If { test, then, els } => {
            out.push_str("If(");
            write_canon_atom(test, out);
            out.push(',');
            write_canon_expr(then, out);
            out.push(',');
            write_canon_expr(els, out);
            out.push(')');
        }
    }
}

/// A kit expression as one source: its tree without the values one trace gave it (`val`, not
/// serialized) and without the sites of its selections (one selection asked at two sites is one
/// source).
pub fn canon(e: &Expr) -> String {
    let mut out = String::with_capacity(64);
    write_canon_expr(e, &mut out);
    out
}

/// Canonical form of an `Atom`, ignoring selection sites (as `canon` does for `Expr`).
pub(crate) fn canon_atom(a: &Atom) -> String {
    let mut out = String::with_capacity(64);
    write_canon_atom(a, &mut out);
    out
}

/// Mithaq's machines the form holds: over one field, each state that field's value, none stored as
/// 0 (the form reads 0 as absent), no edge to absence (the form's field machine knows no delete's
/// from-state), no deadline. The others, with why not.
pub fn machines_in_form() -> (Vec<mithaq::inspect::Machine>, Vec<(mithaq::inspect::Machine, String)>) {
    use mithaq::inspect::{Is, V, ABSENT};
    let (mut yes, mut no) = (vec![], vec![]);
    for m in mithaq::inspect::machines() {
        let why = if m.fields.len() != 1 {
            Some(format!("a machine over {}", m.read))
        } else if !m.deadlines.is_empty() {
            Some("a machine with a deadline over a nullable instant".to_string())
        } else if !m.states.iter().all(|st| matches!(st.when, [(_, Is::Eq(V::Text(_) | V::Bool(_) | V::Int(_)))])) {
            Some(format!("a machine whose states are not one value each of its field ({})", m.read))
        } else if m.states.iter().any(|st| matches!(st.when, [(_, Is::Eq(V::Bool(false) | V::Int(0)))])) {
            Some("a machine with a state stored as 0 or false, which the form's field machine reads as absent".to_string())
        } else if m.absent.is_some() {
            Some("a machine naming the record's absence as one of its states".to_string())
        } else if m.edges.iter().any(|(_, t)| *t == m.absent_name()) {
            Some("a machine whose records may be deleted (the form's field machine knows no delete's from-state)".to_string())
        } else {
            None
        };
        let _ = ABSENT;
        match why {
            None => yes.push(m),
            Some(w) => no.push((m, w)),
        }
    }
    (yes, no)
}
