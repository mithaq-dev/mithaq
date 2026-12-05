//! The declared state machines (`mithaq::machine`), checked over every traced path of a catalog.
//!
//! Its values after are the written values (a literal, a value the path's questions narrow,
//! `set_with` on the value held). Each pair of states is an edge, which must be declared. A write
//! whose path left every state possible never checked its "from" state: reported. Then over the
//! edges every deed takes: the dead ends (non-final states nothing leaves, unless declared so), the
//! unreachable states, the declared edges no deed takes, and each declared rule across two records
//! on every path writing either.

use crate::checks::Finding;
use mithaq::inspect::{Joint, Machine, V};
use mithaq::*; use mithaq::inspect::*;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// One traced transition.
#[derive(Clone, Debug)]
pub struct Taken {
    pub machine: &'static str,
    pub from: String,
    pub to: String,
    pub deed: String,
    pub at: String,
    /// The path tested the record's state before writing it (or wrote it earlier on the path).
    pub checked: bool,
}

pub struct MachineCheck {
    pub lines: Vec<String>,
    pub findings: Vec<Finding>,
    pub taken: Vec<Taken>,
}

type Facts<'a> = Vec<(&'a Atom, usize)>;

/// A record's handle: the sources its fields are read through, and the selections it came from.
struct Rec {
    srcs: Vec<Src>,
    /// The predicates (in disjunctive form) of the selections the record is one of, with the
    /// element source their literals name it by.
    dnf: Vec<(Vec<Vec<Lit>>, Src)>,
    id: String,
}

fn field_ix(m: &Machine, srcs: &[Src], e: &Expr) -> Option<usize> {
    match e {
        Expr::Field { src, field, .. } if srcs.contains(src) => m.fields.iter().position(|(f, _)| f == field),
        _ => None,
    }
}

fn mentions(a: &Atom, hit: &dyn Fn(&Expr) -> bool) -> bool {
    let seen = std::cell::Cell::new(false);
    let _ = a.map(&|e| {
        if hit(e) {
            seen.set(true);
        }
        None
    });
    seen.get()
}

fn to_v(m: &Machine, i: usize, v: &Value) -> V {
    let dom = m.fields[i].1;
    match v {
        Value::Null => V::Null,
        _ if dom.contains(&V::Some) => V::Some,
        Value::Text(t) => dom.iter().copied().find(|d| matches!(d, V::Text(x) if x == t)).unwrap_or(V::Some),
        Value::Bool(b) => V::Bool(*b),
        Value::Int(n) => V::Int(*n),
        Value::List(_) => V::Some,
    }
}

/// Whether the tuple of field values `t` agrees with every question about the record's fields.
fn agrees(m: &Machine, rec: &Rec, facts: &Facts, t: &[V]) -> bool {
    let sub = |srcs: &[Src]| {
        let srcs = srcs.to_vec();
        move |e: &Expr| field_ix(m, &srcs, e).map(|i| Expr::Lit(t[i].value()))
    };
    let s = sub(&rec.srcs);
    for (a, ans) in facts {
        if !mentions(a, &|e| field_ix(m, &rec.srcs, e).is_some()) {
            continue;
        }
        if let Some(x) = a.map(&s).eval() {
            if x != *ans {
                return false;
            }
        }
    }
    for (dnf, elem) in &rec.dnf {
        if dnf.is_empty() {
            continue;
        }
        let es = vec![elem.clone()];
        let s = sub(&es);
        let any = dnf.iter().any(|conj| {
            conj.iter().all(|l| {
                if !mentions(&l.atom, &|e| field_ix(m, &es, e).is_some()) {
                    return true;
                }
                l.atom.map(&s).eval().is_none_or(|x| x == l.answer)
            })
        });
        if !any {
            return false;
        }
    }
    true
}

/// The values a written expression can give field `i`, from the record's values before (`t`).
fn values(m: &Machine, i: usize, rec: &Rec, facts: &Facts, t: &[V], e: &Expr) -> Vec<V> {
    let srcs = rec.srcs.clone();
    let subst = |x: &Expr| match x {
        Expr::Old => Some(Expr::Lit(t[i].value())),
        _ => field_ix(m, &srcs, x).map(|j| Expr::Lit(t[j].value())),
    };
    let e2 = e.map(&subst);
    if let Some(v) = e2.val() {
        return vec![to_v(m, i, &v)];
    }
    if let Expr::If { test, then, els } = e {
        return match test.map(&subst).eval() {
            Some(0) => values(m, i, rec, facts, t, then),
            Some(_) => values(m, i, rec, facts, t, els),
            None => {
                let mut v = values(m, i, rec, facts, t, then);
                for x in values(m, i, rec, facts, t, els) {
                    if !v.contains(&x) {
                        v.push(x);
                    }
                }
                v
            }
        };
    }
    // a hatch whose values the machine declares (`failure_reason`: the failure's kind)
    if let Expr::Call { name, .. } = &e2 {
        if let Some((_, vs)) = m.opaques.iter().find(|(n, _)| n == name) {
            return vs.to_vec();
        }
    }
    // a value the path's questions narrow (a request's enum asked, a field of another record);
    // a value that is never absent (a request's instant, a field not optional) is not the null
    let never = crate::checks::never_null(&e2);
    m.fields[i]
        .1
        .iter()
        .copied()
        .filter(|cand| !(never && *cand == V::Null))
        .filter(|cand| {
            facts.iter().all(|(a, ans)| {
                if !mentions(a, &|x| x == e) {
                    return true;
                }
                a.map(&|x| if x == e { Some(Expr::Lit(cand.value())) } else { None }).eval().is_none_or(|x| x == *ans)
            })
        })
        .collect()
}

fn key_src(kind: &str, key: &[(String, Expr)]) -> Src {
    // the record a key names: the source its key fields were read from, else the key itself
    let mut via: Option<&Src> = None;
    for (c, e) in key {
        match e {
            Expr::Field { src, field, .. } if field == c && via.is_none_or(|v| v == src) => via = Some(src),
            _ => {
                via = None;
                break;
            }
        }
    }
    match via {
        Some(s) if !key.is_empty() => s.clone(),
        _ => Src::Rec { kind: kind.into(), key: key.to_vec() },
    }
}

fn rec_of(kind: &str, key: &[(String, Expr)], sels: &[&SelRef]) -> Rec {
    let s = key_src(kind, key);
    let mut srcs = vec![s.clone(), Src::Rec { kind: kind.into(), key: key.to_vec() }];
    let mut dnf = vec![];
    match &s {
        Src::Aggregate { sel, .. } => {
            let el = Src::Elem { kind: sel.kind.clone(), depth: sel.depth };
            // a picked record's own predicate (`select(..).one()`)
            dnf.push((sel.pred.clone(), el.clone()));
            if let Some(w) = &sel.within {
                dnf.push((w.pred.clone(), el));
            }
        }
        Src::Elem { kind: k, depth } => {
            for sel in sels.iter().filter(|x| &x.kind == k && x.depth == *depth) {
                dnf.push((sel.pred.clone(), s.clone()));
                if let Some(w) = &sel.within {
                    dnf.push((w.pred.clone(), s.clone()));
                }
            }
        }
        _ => {}
    }
    srcs.dedup();
    Rec { id: format!("{s:?}"), srcs, dnf }
}

fn sel_rec(sel: &SelRef) -> Rec {
    let el = Src::Elem { kind: sel.kind.clone(), depth: sel.depth };
    let mut dnf = vec![(sel.pred.clone(), el.clone())];
    if let Some(w) = &sel.within {
        dnf.push((w.pred.clone(), el.clone()));
    }
    Rec { id: format!("{el:?}{}", sel.site), srcs: vec![el], dnf }
}

struct PathCx<'a> {
    deed: &'a str,
    after: HashMap<(&'static str, String), Vec<Vec<V>>>,
    out: Vec<Taken>,
    fs: Vec<Finding>,
}

impl PathCx<'_> {
    fn find(&mut self, at: &str, what: &'static str, text: String) {
        self.fs.push(Finding { deed: self.deed.into(), what, at: at.into(), text });
    }
}

fn state_name(m: &Machine, t: &[V]) -> Result<&'static str, usize> {
    m.state_of(t)
}

/// Whether the path holds a record in `state` past its deadline at the request's instant: a
/// question (or a predicate of the selection it came from) comparing the deadline's field of this
/// record with an instant not of it. `None`: the path asked no such question; the record may be in
/// either.
fn past_deadline(rec: &Rec, facts: &Facts, field: &str) -> Option<bool> {
    let mine = |srcs: &[Src]| {
        let srcs = srcs.to_vec();
        let f = field.to_string();
        move |e: &Expr| {
            let mut l = Vec::new();
            e.leaves(&mut l);
            let hit = |x: &&Expr| matches!(x, Expr::Field { src, field, .. } if srcs.contains(src) && *field == f);
            let other = |x: &&Expr| matches!(x, Expr::Field { src, .. } if srcs.contains(src));
            (l.iter().any(hit), l.iter().any(other))
        }
    };
    // `yes` answers "past" when the deadline's side is on the right of `>=`/`>`, or on the left of
    // `<=`/`<`; an equality says neither
    let reads = |a: &Atom, ans: usize, srcs: &[Src]| -> Option<bool> {
        let Atom::Cmp { l, op, r } = a else { return None };
        let side = mine(srcs);
        let ((ld, lo), (rd, ro)) = (side(l), side(r));
        let past_if_yes = match (ld && !ro, rd && !lo, op) {
            (true, false, CmpOp::Le | CmpOp::Lt) | (false, true, CmpOp::Ge | CmpOp::Gt) => true,
            (true, false, CmpOp::Ge | CmpOp::Gt) | (false, true, CmpOp::Le | CmpOp::Lt) => false,
            _ => return None,
        };
        Some(past_if_yes == (ans == 0))
    };
    for (a, ans) in facts {
        if let Some(p) = reads(a, *ans, &rec.srcs) {
            return Some(p);
        }
    }
    for (dnf, elem) in &rec.dnf {
        // every alternative of the selection says the same of it
        let each: Vec<Option<bool>> = dnf.iter().map(|conj| conj.iter().find_map(|l| reads(&l.atom, l.answer, std::slice::from_ref(elem)))).collect();
        if let Some(Some(p)) = each.first() {
            if each.iter().all(|x| *x == Some(*p)) {
                return Some(*p);
            }
        }
    }
    None
}

/// A write of fields `sets` on a present record, and (`insert`) the record inserted where absent.
fn on_write(m: &Machine, cx: &mut PathCx, facts: &Facts, rec: &Rec, at: &str, sets: Option<&[(String, Expr)]>, insert: Option<&[(String, Expr)]>, delete: bool) {
    let all = m.tuples();
    let names = m.field_names();
    let mut edges: BTreeSet<(String, String)> = BTreeSet::new();
    let mut nostate = 0usize;
    let mut combos = 0usize;
    let mut checked = true;
    let mut from_states: BTreeSet<&str> = BTreeSet::new();
    if sets.is_some() || delete {
        let prior = cx.after.get(&(m.name, rec.id.clone())).cloned();
        let before: Vec<Vec<V>> = match &prior {
            Some(p) => p.clone(),
            None => all.iter().filter(|t| agrees(m, rec, facts, t)).cloned().collect(),
        };
        let every: BTreeSet<&str> = all.iter().filter_map(|t| state_name(m, t).ok()).collect();
        from_states = before.iter().filter_map(|t| state_name(m, t).ok()).collect();
        checked = prior.is_some() || from_states != every;
        let mut after = vec![];
        // the state at the request's instant: a stored state with a deadline is its `then` once
        // past it; a write the path made earlier left it as written (not past)
        let at_now = |f: &'static str| -> Vec<&'static str> {
            match m.deadlines.iter().find(|d| d.0 == f) {
                Some((_, then, _, field)) if prior.is_none() => match past_deadline(rec, facts, field) {
                    Some(true) => vec![*then],
                    Some(false) => vec![f],
                    None => vec![f, *then],
                },
                _ => vec![f],
            }
        };
        // a write of the deadline's own field enters its state again (a lease taken again)
        let renews = |f: &str| m.deadlines.iter().any(|d| d.0 == f && sets.is_some_and(|ss| ss.iter().any(|(x, _)| x == d.3)));
        for t in &before {
            let Ok(stored) = state_name(m, t) else { continue };
            for f in at_now(stored) {
                from_states.insert(f);
            }
            if delete {
                for f in at_now(stored) {
                    edges.insert((f.into(), m.absent_name().into()));
                }
                continue;
            }
            let sets = sets.unwrap();
            let mut outs: Vec<Vec<V>> = vec![t.clone()];
            for (field, e) in sets {
                let Some(i) = names.iter().position(|n| n == field) else { continue };
                let vs = values(m, i, rec, facts, t, e);
                outs = outs.into_iter().flat_map(|o| vs.iter().map(move |v| {
                    let mut o = o.clone();
                    o[i] = *v;
                    o
                })).collect();
            }
            for o in outs {
                combos += 1;
                after.push(o.clone());
                let Ok(to) = state_name(m, &o) else {
                    nostate += 1;
                    continue;
                };
                for f in at_now(stored) {
                    // the fields unchanged: no move, unless the deadline's field is written (`then`
                    // back to its state, the deadline renewed)
                    if o == *t && !(f != stored && renews(stored)) {
                        continue;
                    }
                    edges.insert((f.into(), to.into()));
                }
            }
        }
        if !delete {
            cx.after.insert((m.name, rec.id.clone()), after);
        }
    }
    if let Some(fields) = insert {
        let none: Vec<V> = vec![V::Null; names.len()];
        let mut outs: Vec<Vec<V>> = vec![none.clone()];
        for (i, n) in names.iter().enumerate() {
            let e = fields.iter().find(|(f, _)| f == n).map(|(_, e)| e.clone()).unwrap_or(Expr::Lit(Value::Null));
            let vs = values(m, i, rec, facts, &none, &e);
            outs = outs.into_iter().flat_map(|o| vs.iter().map(move |v| {
                let mut o = o.clone();
                o[i] = *v;
                o
            })).collect();
        }
        for o in &outs {
            combos += 1;
            match state_name(m, o) {
                Ok(to) => {
                    edges.insert((m.absent_name().into(), to.into()));
                }
                Err(_) => nostate += 1,
            }
        }
        cx.after.entry((m.name, rec.id.clone())).or_default().extend(outs);
    }
    if combos > 0 && nostate == combos {
        cx.find(at, "state machine: no state", format!("{}: the write leaves the record in no declared state", m.name));
    }
    let declared = |f: &str, t: &str| m.edges.iter().any(|(a, b)| *a == f && *b == t);
    let undeclared: Vec<String> = edges.iter().filter(|(f, t)| !declared(f, t)).map(|(f, t)| format!("{f} → {t}")).collect();
    // a creation needs no from; any other write of the state whose path tested nothing is
    // reported where some state it could leave has no declared edge to where it goes
    let state_write = sets.is_some() || delete;
    if state_write && !checked {
        let tos: BTreeSet<&str> = edges.iter().map(|(_, t)| t.as_str()).collect();
        let what = if undeclared.is_empty() { "state machine: from not checked" } else { "state machine: from not checked, edge undeclared" };
        cx.find(
            at,
            what,
            format!(
                "{}: writes {} without testing the state it leaves (any of {}){}",
                m.name,
                if tos.is_empty() { "the same state".to_string() } else { tos.into_iter().collect::<Vec<_>>().join("/") },
                from_states.into_iter().collect::<Vec<_>>().join(", "),
                if undeclared.is_empty() { "; every edge from there is declared".to_string() } else { format!("; undeclared from there: {}", undeclared.join(", ")) }
            ),
        );
    } else if !undeclared.is_empty() {
        cx.find(at, "state machine: undeclared edge", format!("{}: {}", m.name, undeclared.join(", ")));
    }
    for (f, t) in edges {
        cx.out.push(Taken { machine: m.name, from: f, to: t, deed: cx.deed.into(), at: at.into(), checked });
    }
}

fn walk<'a>(ms: &[Machine], cx: &mut PathCx, facts: &Facts<'a>, sels: &[&'a SelRef], ws: &'a [W]) {
    for w in ws {
        if let Write::Each { sel, branches } = &w.write {
            // each record of the selection, through every branch of the loop's body
            for b in branches {
                let mut fast = facts.clone();
                fast.extend(b.asked.iter().map(|a| (&a.atom, a.answer)));
                let mut s2 = sels.to_vec();
                s2.push(sel);
                walk(ms, cx, &fast, &s2, &b.writes);
            }
            continue;
        }
        for m in ms.iter().filter(|m| m.kind == w.write.kind()) {
            on_one(m, cx, facts, sels, w);
        }
    }
}

fn on_one(m: &Machine, cx: &mut PathCx, facts: &Facts, sels: &[&SelRef], w: &W) {
    match &w.write {
        Write::Set { kind, key, sets, if_absent } => {
            let names = m.field_names();
            let rec = rec_of(kind, key, sels);
            // a deadline's field written moves a record past it back to its state
            let deadline_field = |f: &str| m.deadlines.iter().any(|d| d.3 == f);
            if sets.iter().any(|(f, _)| names.contains(&f.as_str()) || deadline_field(f)) {
                on_write(m, cx, facts, &rec, &w.at, Some(sets), None, false);
            }
            if let Some(ins) = if_absent {
                on_write(m, cx, facts, &rec, &w.at, None, Some(ins), false);
            }
        }
        Write::Insert { kind, fields, .. } => {
            let key: Vec<(String, Expr)> =
                kind_info(kind).map(|i| i.key.iter().map(|c| (c.to_string(), fields.iter().find(|(f, _)| f == c).map(|(_, e)| e.clone()).unwrap_or(Expr::Lit(Value::Null)))).collect()).unwrap_or_default();
            on_write(m, cx, facts, &rec_of(kind, &key, sels), &w.at, None, Some(fields), false);
        }
        Write::InsertAll { kind, fields, .. } => {
            let rec = Rec { srcs: vec![], dnf: vec![], id: format!("insert_all {kind} {}", w.at) };
            on_write(m, cx, facts, &rec, &w.at, None, Some(fields), false);
        }
        Write::Delete { kind, key, .. } => on_write(m, cx, facts, &rec_of(kind, key, sels), &w.at, None, None, true),
        Write::DeleteWhere { sel } => on_write(m, cx, facts, &sel_rec(sel), &w.at, None, None, true),
        Write::ReplaceAll { sel, fields, .. } => {
            on_write(m, cx, facts, &sel_rec(sel), &w.at, None, None, true);
            let rec = Rec { srcs: vec![], dnf: vec![], id: format!("replace_all {} {}", sel.kind, w.at) };
            on_write(m, cx, facts, &rec, &w.at, None, Some(fields), false);
        }
        Write::Each { .. } | Write::Message { .. } => {}
        // (merge +) a pool's take moves a part's counter, which no machine declares; one that did
        // would need the take's rule here, so it is refused rather than passed unchecked
        Write::Take { used, .. } => {
            assert!(!m.field_names().contains(&used.as_str()), "fault: machine {} reads the pool counter `{used}` a take writes ({}); not checked yet", m.kind, w.at)
        }
    }
}

/// The machines' check over the traces (every path of each deed, or its default trace when over
/// the budget), with the edges each deed takes.
pub fn check(traces: &[&DeedTrace]) -> MachineCheck {
    let ms = mithaq::inspect::machines();
    let mut taken: Vec<Taken> = vec![];
    let mut fs: Vec<Finding> = vec![];
    let mut joint_fs: BTreeMap<(String, String, String), Finding> = BTreeMap::new();
    for t in traces {
        for p in &t.paths {
            let Outcome::Done { writes } = &p.outcome else { continue };
            let facts: Facts = p.asked.iter().map(|a| (&a.atom, a.answer)).collect();
            let mut cx = PathCx { deed: t.name, after: HashMap::new(), out: vec![], fs: vec![] };
            walk(&ms, &mut cx, &facts, &[], writes);
            for j in mithaq::inspect::joints() {
                joint(&j, &cx.out, t, &mut joint_fs);
            }
            taken.extend(cx.out);
            fs.extend(cx.fs);
        }
    }
    // one finding per (deed, line, text)
    let mut seen = BTreeSet::new();
    fs.retain(|f| seen.insert((f.deed.clone(), f.at.clone(), f.text.clone())));
    fs.extend(joint_fs.into_values());
    for m in &ms {
        fs.extend(declaration(m));
    }
    // a deadline's edge is taken by the clock, with no write
    for m in &ms {
        for (s, t, w, _) in m.deadlines {
            taken.push(Taken { machine: m.name, from: s.to_string(), to: t.to_string(), deed: "(deadline)".into(), at: w.to_string(), checked: true });
        }
    }
    let mut lines = vec![];
    for m in &ms {
        let mine: Vec<&Taken> = taken.iter().filter(|x| x.machine == m.name).collect();
        let mut by_edge: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();
        let mut unchecked: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();
        for x in &mine {
            by_edge.entry((x.from.clone(), x.to.clone())).or_default().insert(x.deed.clone());
            if !x.checked {
                unchecked.entry((x.from.clone(), x.to.clone())).or_default().insert(x.deed.clone());
            }
        }
        lines.push(format!("\n== {} (kind {}): {}", m.name, m.kind, m.read));
        lines.push(format!(
            "states: {}{}; absent: {}; initial: {}; final: {}",
            m.states.iter().map(|s| s.name).collect::<Vec<_>>().join(", "),
            m.deadlines.iter().map(|(s, t, w, _)| format!(", {t} ({s} past its deadline, {w})")).collect::<String>(),
            m.absent_name(),
            m.initial().join(", "),
            if m.finals.is_empty() { "none".into() } else { m.finals.join(", ") }
        ));
        for (g, ss) in m.groups {
            lines.push(format!("group {g}: {}", ss.join(" | ")));
        }
        lines.push("edges taken (deeds; `from not tested` where a deed writes it without testing the state):".into());
        for ((f, t), ds) in &by_edge {
            let decl = if m.edges.iter().any(|(a, b)| a == f && b == t) { "" } else { "  UNDECLARED" };
            let un = unchecked.get(&(f.clone(), t.clone())).map(|u| format!("  [from not tested: {}]", u.iter().cloned().collect::<Vec<_>>().join(", "))).unwrap_or_default();
            lines.push(format!("  {f} → {t}: {}{decl}{un}", ds.iter().cloned().collect::<Vec<_>>().join(", ")));
        }
        let none: Vec<String> = m.edges.iter().filter(|(a, b)| !by_edge.contains_key(&(a.to_string(), b.to_string()))).map(|(a, b)| format!("{a} → {b}")).collect();
        if !none.is_empty() {
            lines.push(format!("declared, taken by no deed: {}", none.join(", ")));
            fs.push(Finding { deed: m.name.into(), what: "state machine: edge no deed takes", at: m.kind.into(), text: format!("{}: {}", m.name, none.join(", ")) });
        }
        // over the declared edges the deeds take (an undeclared one is its own finding): reachable
        // from the absent record; the states nothing leaves
        let absent = m.absent_name();
        let ok: Vec<&(String, String)> = by_edge.keys().filter(|(f, t)| m.edges.iter().any(|(a, b)| a == f && b == t)).collect();
        let mut reach: BTreeSet<String> = [absent.to_string()].into();
        loop {
            let n = reach.len();
            for (f, t) in &ok {
                if reach.contains(f) {
                    reach.insert(t.clone());
                }
            }
            if reach.len() == n {
                break;
            }
        }
        for name in m.states.iter().map(|s| s.name).chain(m.timed().map(|(t, _)| t)) {
            let leaves = ok.iter().any(|(f, t)| f == name && t != name);
            let by_design = m.dead_ends.iter().find(|(d, _)| *d == name);
            if !reach.contains(name) {
                lines.push(format!("unreachable: {name} (no deed's edges lead to it)"));
                fs.push(Finding { deed: m.name.into(), what: "state machine: unreachable", at: m.kind.into(), text: format!("{}: {name} is reached by no deed", m.name) });
            } else if !leaves && !m.finals.contains(&name) {
                match by_design {
                    Some((_, why)) => lines.push(format!("dead end by design: {name} ({why})")),
                    None => {
                        lines.push(format!("dead end: {name} (not final, and no deed leaves it)"));
                        fs.push(Finding { deed: m.name.into(), what: "state machine: dead end", at: m.kind.into(), text: format!("{}: {name} is not final and no deed leaves it", m.name) });
                    }
                }
            }
        }
    }
    for j in mithaq::inspect::joints() {
        lines.push(format!("\n== rule {}: {} in {} exactly when the {} its `{}` names is in {}", j.name, j.a, j.a_states.join("|"), j.b, j.link, j.b_states.join("|")));
        let n = fs.iter().filter(|f| f.what == "state machine: joint rule").count();
        lines.push(format!("paths breaking it: {n}"));
    }
    MachineCheck { lines, findings: fs, taken }
}

/// The declaration itself: every state it names is one of its states, and no field values make
/// two states at once.
fn declaration(m: &Machine) -> Vec<Finding> {
    let mut fs = vec![];
    let mut bad = |text: String| fs.push(Finding { deed: m.name.into(), what: "state machine: declaration", at: m.kind.into(), text });
    // a deadline's `then` is a state too (read at the request's time, never stored)
    let known = |x: &str| x == m.absent_name() || m.states.iter().any(|s| s.name == x) || m.timed().any(|(t, _)| t == x);
    // kernel `well_timed`: every expiry is a declared transition, out of a state that is not final
    for (s, t, _, _) in m.deadlines {
        if m.finals.contains(s) {
            bad(format!("{}: {s} is final and has a deadline (a final state has none)", m.name));
        }
        if s == t || !m.edges.iter().any(|(a, b)| a == s && b == t) {
            bad(format!("{}: the deadline of {s} moves to {t} along no declared edge (well_timed)", m.name));
        }
    }
    let named = m.edges.iter().flat_map(|(a, b)| [*a, *b]).chain(m.finals.iter().copied()).chain(m.dead_ends.iter().map(|(d, _)| *d)).chain(m.groups.iter().flat_map(|(_, g)| g.iter().copied()));
    for x in named.collect::<BTreeSet<_>>() {
        if !known(x) {
            bad(format!("{}: names {x}, which is not one of its states", m.name));
        }
    }
    for s in m.states {
        for (f, _) in s.when {
            if !m.fields.iter().any(|(g, _)| g == f) {
                bad(format!("{}: {} reads {f}, which is not one of its fields", m.name, s.name));
            }
        }
    }
    for t in m.tuples() {
        if let Err(n) = m.state_of(&t) {
            if n > 1 {
                bad(format!("{}: the values {t:?} make {n} states at once", m.name));
            }
        }
    }
    fs
}

/// A declared rule across two records, on one path: a path moving one side into (or out of) its
/// states moves the other side alike.
fn joint(j: &Joint, out: &[Taken], t: &DeedTrace, fs: &mut BTreeMap<(String, String, String), Finding>) {
    let ms = mithaq::inspect::machines();
    let name_of = |kind: &str| ms.iter().find(|m| m.kind == kind).map(|m| m.name).unwrap_or("");
    let (an, bn) = (name_of(j.a), name_of(j.b));
    let moves = |mname: &str, states: &[&str]| -> (Vec<&Taken>, Vec<&Taken>) {
        let enter = out.iter().filter(|x| x.machine == mname && !states.contains(&x.from.as_str()) && states.contains(&x.to.as_str())).collect();
        let leave = out.iter().filter(|x| x.machine == mname && states.contains(&x.from.as_str()) && !states.contains(&x.to.as_str())).collect();
        (enter, leave)
    };
    let (ae, al) = moves(an, j.a_states);
    let (be, bl) = moves(bn, j.b_states);
    let mut miss = |xs: &[&Taken], other: &str, dir: &str| {
        for x in xs {
            let text = format!("{}: {} {} → {} here, and no {} moves {} on this path", j.name, x.machine, x.from, x.to, other, dir);
            fs.entry((t.name.to_string(), x.at.clone(), text.clone())).or_insert(Finding { deed: t.name.into(), what: "state machine: joint rule", at: x.at.clone(), text });
        }
    };
    if be.is_empty() {
        miss(&ae, j.b, "in");
    }
    if bl.is_empty() {
        miss(&al, j.b, "out");
    }
    if ae.is_empty() {
        miss(&be, j.a, "in");
    }
    if al.is_empty() {
        miss(&bl, j.a, "out");
    }
}

/// One mermaid state diagram per machine: each edge labelled with the deeds taking it; a declared
/// edge no deed takes is labelled so; final states drawn bold.
pub fn diagrams(taken: &[Taken]) -> String {
    let mut s = String::from("# The declared state machines\n\nDrawn from the model's declarations and every traced path of the catalog. Each edge is labelled with the deeds taking it; `*` marks a deed that writes it without testing the state it leaves; `(declared, no deed)` is a declared edge no deed takes. Bold states are final. `[*]` is no record.\n");
    for m in mithaq::inspect::machines() {
        let id = |x: &str| if x == mithaq::inspect::ABSENT { "[*]".to_string() } else { x.to_string() };
        let mut by: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();
        for x in taken.iter().filter(|x| x.machine == m.name) {
            by.entry((x.from.clone(), x.to.clone())).or_default().insert(if x.checked { x.deed.clone() } else { format!("{}*", x.deed) });
        }
        s += &format!("\n## {} (`{}`)\n\nRead from: {}.", m.name, m.kind, m.read);
        if !m.dead_ends.is_empty() {
            s += &format!(" Dead ends by design: {}.", m.dead_ends.iter().map(|(d, w)| format!("{d} ({w})")).collect::<Vec<_>>().join("; "));
        }
        // (kernel) a deadline moves the state with no write: read at the request's time
        if !m.deadlines.is_empty() {
            s += &format!(" Deadlines (read at the request's time, no write): {}.", m.deadlines.iter().map(|(a, b, w, _)| format!("{a} is {b} {w}")).collect::<Vec<_>>().join("; "));
        }
        s += "\n\n```mermaid\nstateDiagram-v2\n";
        if let Some(a) = m.absent {
            s += &format!("    [*] --> {a}\n");
        }
        for ((f, t), ds) in &by {
            // a deed may take one edge with or without a test; name it once, starred if ever untested
            let names: BTreeSet<String> = ds.iter().filter(|d| d.ends_with('*') || !ds.contains(&format!("{d}*"))).cloned().collect();
            let undeclared = if m.edges.iter().any(|(a, b)| a == f && b == t) { "" } else { " (UNDECLARED)" };
            s += &format!("    {} --> {}: {}{undeclared}\n", id(f), id(t), names.into_iter().collect::<Vec<_>>().join(", "));
        }
        for (f, t) in m.edges {
            if !by.contains_key(&(f.to_string(), t.to_string())) {
                s += &format!("    {} --> {}: (declared, no deed)\n", id(f), id(t));
            }
        }
        if !m.finals.is_empty() {
            s += &format!("    classDef final font-weight:bold,stroke-width:3px\n    class {} final\n", m.finals.join(","));
        }
        s += "```\n";
    }
    s
}
