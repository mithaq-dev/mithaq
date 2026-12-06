//! Contention predicted before load testing, from the index: each lock key a landing takes (named
//! as the Postgres adapter names it: `Kind(fields)` for a key lock, `Kind#row` for a held record,
//! `clause|name` for a guarantee's records, `Kind row` for a row lock), which deeds take it, in
//! which mode, and from which values; the pairs of deeds that can wait on each other, with the key
//! that joins them; and the keys every request of a deed shares (a hot key).
//!
//! What it reads: every traced path's guarded questions (`Index::verdict_in`, as the landing does),
//! its writes against `Index::watched` and `Index::row_held`, its claims, and the guarantees'
//! clauses.

use crate::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Mode {
    Shared,
    Exclusive,
}

/// One deed's take of a key: its mode, the values it is keyed by, and why it takes it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Take {
    pub deed: &'static str,
    pub mode: Mode,
    pub from: String,
    pub why: String,
}

pub struct Contention {
    /// key -> every take of it
    pub keys: BTreeMap<String, BTreeSet<Take>>,
}

/// How a value a key is made of is given: a request value, a value read, a constant.
pub fn show(e: &Expr) -> String {
    match e {
        Expr::Input(n) => format!("request.{}", n.trim_end_matches('?')),
        Expr::Lit(Value::Text(t)) => format!("'{t}'"),
        Expr::Lit(v) => format!("{v:?}"),
        Expr::Field { src: Src::Rec { kind, .. }, field, .. } => format!("{kind}.{field} (read)"),
        Expr::Field { src: Src::Aggregate { sel, .. }, field, .. } => format!("{}.{field} (read)", sel.kind),
        Expr::Field { src: Src::Elem { kind, .. }, field, .. } => format!("each {kind}'s {field}"),
        Expr::Agg { sel, .. } => format!("a figure of {}", sel.kind),
        Expr::Call { name, .. } => format!("{name}(..)"),
        _ => "a computed value".into(),
    }
}

/// A selection's equality fields and the value each is compared with.
fn eq_values(sel: &SelRef) -> Vec<(String, String)> {
    let sel = sel.base();
    let fields = eq_fields(sel);
    let mut out = Vec::new();
    for f in &fields {
        let mut v = "?".to_string();
        for l in sel.pred.first().into_iter().flatten() {
            match (&l.atom, l.answer) {
                (Atom::Cmp { l: x, op: CmpOp::Eq, r: y }, 0) => {
                    for (a, o) in [(x, y), (y, x)] {
                        if matches!(a, Expr::Field { src: Src::Elem { depth, .. }, field, .. } if *depth == sel.depth && field == f) {
                            v = show(o);
                        }
                    }
                }
                (Atom::Variant { e: Expr::Field { src: Src::Elem { depth, .. }, field, .. }, of }, ans) if *depth == sel.depth && field == f => v = format!("'{}'", of[ans]),
                _ => {}
            }
        }
        out.push((f.clone(), v));
    }
    out
}

fn key_of(kind: &str, fields: &[String]) -> String {
    if fields.is_empty() {
        kind.to_string()
    } else {
        format!("{kind}({})", fields.join(","))
    }
}

/// The values a write gives the fields of a key shape.
fn written(w: &Write, fields: &[String]) -> String {
    if fields.is_empty() {
        return "the kind (no value)".into();
    }
    let (main, other): (&[(String, Expr)], &[(String, Expr)]) = match w {
        Write::Insert { fields, .. } | Write::InsertAll { fields, .. } | Write::ReplaceAll { fields, .. } => (fields, &[]),
        Write::Set { key, sets, .. } => (key, sets),
        Write::Delete { key, .. } => (key, &[]),
        _ => (&[], &[]),
    };
    fields
        .iter()
        .map(|f| match main.iter().chain(other).find(|(n, _)| n == f) {
            Some((_, e)) => format!("{f} = {}", show(e)),
            None => format!("{f} = the record's"),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn predict(ix: &Index, traces: &[&DeedTrace], guarantees: &[(Constraint, Vec<Vec<Lit>>, u32)]) -> Contention {
    let mut keys: BTreeMap<String, BTreeSet<Take>> = BTreeMap::new();
    let mut put = |key: String, deed: &'static str, mode: Mode, from: String, why: String| {
        keys.entry(key).or_default().insert(Take { deed, mode, from, why });
    };
    for t in traces {
        for p in &t.paths {
            let Outcome::Done { writes } = &p.outcome else { continue };
            if !writes.iter().any(|w| !matches!(w.write, Write::Each { .. }) || matches!(&w.write, Write::Each { branches, .. } if !branches.is_empty())) {
                continue;
            }
            let inserted = inserted_kinds(writes);
            let (plain, answers) = split_answers(&p.asked);
            let mut asked = path_questions(&plain, writes);
            asked.extend(answers);
            // the guarded questions: the reader's locks
            for a in &asked {
                let v = ix.gapped(t.name, a, ix.verdict_in(&a.atom, a.answer, writes, &inserted));
                let Verdict::Guard { scope, .. } = v else { continue };
                let what = a.label.clone().unwrap_or_else(|| format!("(unnamed, {})", a.at));
                let what = what.strip_prefix(mithaq::inspect::SOURCE).map(String::from).unwrap_or(what);
                // a premise by its enum variant, the position as a hint
                let what = crate::diagram::shown_line(&what);
                match &scope {
                    Scope::Set { by_constraint: false, .. } => {
                        for sel in sels_of(&a.atom) {
                            if ix.fixed_membership(sel) {
                                put(format!("{}#row", sel.kind), t.name, Mode::Shared, "each record of the selection".into(), format!("holds {what}"));
                                continue;
                            }
                            let ev = eq_values(sel);
                            let mut fields: Vec<String> = ev.iter().map(|(f, _)| f.clone()).collect();
                            let mut from = if ev.is_empty() { "the kind (no value)".into() } else { ev.iter().map(|(f, v)| format!("{f} = {v}")).collect::<Vec<_>>().join(", ") };
                            // a call a unique key is over: its value's key
                            if let (true, Some(k)) = (ev.is_empty(), ix.expr_lock_key(sel)) {
                                from = format!("{k} = the value compared");
                                fields = vec![k];
                            }
                            put(key_of(&sel.kind, &fields), t.name, Mode::Exclusive, from, format!("guards {what}"));
                        }
                        if let Atom::Exists { kind, key } = &a.atom {
                            let fields: Vec<String> = key.iter().map(|(f, _)| f.clone()).collect();
                            put(key_of(kind, &fields), t.name, Mode::Exclusive, key.iter().map(|(f, e)| format!("{f} = {}", show(e))).collect::<Vec<_>>().join(", "), format!("guards {what}"));
                        }
                    }
                    Scope::Set { by_constraint: true, .. } => {}
                    Scope::Row | Scope::Opaque => {
                        // a fold's rows under "hold inputs": its selection held as the index
                        // watches it (`Index::build`): the selection's key lock, or each record's
                        // hold where no writer can change its membership
                        if scope == Scope::Opaque {
                            for (sel, _) in folded_sels(&a.atom) {
                                if ix.fixed_membership(sel) {
                                    put(format!("{}#row", sel.kind), t.name, Mode::Shared, "each record of the fold".into(), format!("holds {what}"));
                                } else {
                                    let fields = ix.lock_fields(sel);
                                    let ev = eq_values(sel);
                                    let from = if fields.is_empty() { "the kind (no value)".into() } else { fields.iter().map(|f| format!("{f} = {}", ev.iter().find(|(g, _)| g == f).map_or("the record's", |(_, v)| v.as_str()))).collect::<Vec<_>>().join(", ") };
                                    put(key_of(&sel.kind, &fields), t.name, Mode::Exclusive, from, format!("holds the fold of {what}"));
                                }
                            }
                        }
                        let mut leaves = Vec::new();
                        for e in a.atom.exprs() {
                            deep_leaves(e, &mut leaves);
                        }
                        for l in leaves {
                            if let Expr::Field { src: Src::Rec { kind, key }, .. } = l {
                                let from = key.iter().map(|(f, e)| format!("{f} = {}", show(e))).collect::<Vec<_>>().join(", ");
                                if ix.row_held.contains(kind) {
                                    put(format!("{kind}#row"), t.name, Mode::Shared, from, format!("holds {what}"));
                                } else {
                                    put(format!("{kind} row"), t.name, Mode::Shared, from, format!("holds {what} (for share)"));
                                }
                            }
                        }
                    }
                }
            }
            for c in &p.locks {
                // a claim with no key holds the whole kind: every request of the deed shares it
                let from = if c.key.is_empty() { "the kind (no value)".into() } else { c.key.iter().map(|(f, e)| format!("{f} = {}", show(e))).collect::<Vec<_>>().join(", ") };
                put(format!("{} row", c.kind), t.name, if c.shared { Mode::Shared } else { Mode::Exclusive }, from, format!("claims it (at {})", c.at));
            }
            // the writes: the writers' locks
            let mut ws = Vec::new();
            checks::flat(&[], writes, &mut ws);
            for (_, w) in ws {
                let kind = w.write.kind();
                if dep_arena(kind) != t.decides_in || matches!(w.step, Step::Outbox { .. } | Step::Before) || matches!(w.write, Write::Message { .. } | Write::Each { .. }) {
                    continue;
                }
                for full in ix.watched.get(kind).into_iter().flatten() {
                    let shape: Vec<String> = full.iter().filter(|c| !c.starts_with('@')).cloned().collect();
                    let sites: Vec<&str> = full.iter().filter_map(|c| c.strip_prefix('@')).collect();
                    if !sites.is_empty() && !sites.contains(&w.at.as_str()) {
                        continue;
                    }
                    put(key_of(kind, &shape), t.name, Mode::Shared, written(&w.write, &shape), format!("writes {kind} by {}", crate::diagram::write_line(&w)));
                }
                if matches!(w.write, Write::Insert { .. } | Write::InsertAll { .. }) && ix.row_held.contains(kind) {
                    let key: Vec<String> = kind_info(kind).map(|i| i.key.iter().map(|s| s.to_string()).collect()).unwrap_or_default();
                    put(format!("{kind}#row"), t.name, Mode::Exclusive, written(&w.write, &key), format!("{} {kind} by {}", w.write.op(), crate::diagram::write_line(&w)));
                }
                if matches!(w.write, Write::Set { .. } | Write::Delete { .. } | Write::DeleteWhere { .. } | Write::ReplaceAll { .. }) {
                    let key: Vec<String> = kind_info(kind).map(|i| i.key.iter().map(|s| s.to_string()).collect()).unwrap_or_default();
                    // a `replace_all` (or `delete_where`) locks the rows it deletes: the
                    // selection's records
                    let from = match &w.write {
                        Write::DeleteWhere { sel } | Write::ReplaceAll { sel, .. } => {
                            let ev = eq_values(sel);
                            if ev.is_empty() { "each record of the selection".into() } else { format!("each record with {}", ev.iter().map(|(f, v)| format!("{f} = {v}")).collect::<Vec<_>>().join(", ")) }
                        }
                        _ => written(&w.write, &key),
                    };
                    if ix.row_held.contains(kind) {
                        put(format!("{kind}#row"), t.name, Mode::Exclusive, from.clone(), format!("{} {kind} by {}", w.write.op(), crate::diagram::write_line(&w)));
                    }
                    put(format!("{kind} row"), t.name, Mode::Exclusive, from, format!("{} {kind} by {}", w.write.op(), crate::diagram::write_line(&w)));
                }
                // a guarantee's clause on the records the write can change
                for (g, alts, _) in guarantees {
                    if alts.iter().flatten().any(|l| checks_touches(ix, &l.atom, l.answer, w)) {
                        put(format!("clause|{}", g.name), t.name, Mode::Exclusive, format!("each {} the write can change", g.on.name), format!("{} {kind} by {}", w.write.op(), crate::diagram::write_line(&w)));
                    }
                }
            }
        }
    }
    Contention { keys }
}

fn dep_arena(kind: &str) -> String {
    kind_info(kind).map(|i| i.arena.to_string()).unwrap_or_default()
}

impl Contention {
    /// Per deed and key, the modes it takes it in.
    fn modes(&self) -> BTreeMap<&str, BTreeMap<&'static str, BTreeSet<Mode>>> {
        let mut out: BTreeMap<&str, BTreeMap<&'static str, BTreeSet<Mode>>> = BTreeMap::new();
        for (k, takes) in &self.keys {
            for t in takes {
                out.entry(k.as_str()).or_default().entry(t.deed).or_default().insert(t.mode.clone());
            }
        }
        out
    }

    /// The pairs of deeds that can wait on each other, with the keys that join them: a key both
    /// take, one of them exclusively (two shared takes never wait).
    pub fn pairs(&self) -> BTreeMap<(&'static str, &'static str), BTreeSet<String>> {
        let mut out: BTreeMap<(&'static str, &'static str), BTreeSet<String>> = BTreeMap::new();
        for (k, by) in self.modes() {
            let ds: Vec<(&&str, &BTreeSet<Mode>)> = by.iter().collect();
            for (i, (a, ma)) in ds.iter().enumerate() {
                for (b, mb) in &ds[i..] {
                    let a_x = ma.contains(&Mode::Exclusive);
                    let b_x = mb.contains(&Mode::Exclusive);
                    if a_x || b_x {
                        out.entry((**a, **b)).or_default().insert(k.to_string());
                    }
                }
            }
        }
        out
    }

    /// Keys every request of a deed takes exclusively with the same value: no value from the request
    /// at all (a kind, a constant, a counter row).
    pub fn hot(&self) -> Vec<(String, &'static str, String)> {
        let mut out = Vec::new();
        for (k, takes) in &self.keys {
            for t in takes.iter().filter(|t| t.mode == Mode::Exclusive) {
                let constant = |v: &str| v.starts_with('\'') || v == "Null";
                if t.from == "the kind (no value)" || t.from.split(", ").all(|p| p.split_once(" = ").is_some_and(|(_, v)| constant(v))) {
                    out.push((k.clone(), t.deed, t.from.clone()));
                }
            }
        }
        out.sort();
        out.dedup();
        out
    }

    /// Keys a deed takes exclusively from a request value: two of its requests naming the same
    /// value wait on each other.
    pub fn same_value(&self) -> Vec<(String, &'static str, String)> {
        let mut out = Vec::new();
        for (k, takes) in &self.keys {
            for t in takes.iter().filter(|t| t.mode == Mode::Exclusive && t.from.contains("request.")) {
                out.push((k.clone(), t.deed, t.from.clone()));
            }
        }
        out.sort();
        out.dedup();
        out
    }

    pub fn print(&self) -> Vec<String> {
        let mut out = vec!["# Contention predicted (from the planner's index)".to_string(), String::new(), "## Each lock key: who takes it, how, from which values".into()];
        for (k, takes) in &self.keys {
            out.push(format!("{k}"));
            for t in takes {
                out.push(format!("  {} {:?} from {} ({})", t.deed, t.mode, t.from, t.why));
            }
        }
        out.push(String::new());
        out.push("## Deeds that can wait on each other (a key both take, one exclusively)".into());
        for ((a, b), ks) in self.pairs() {
            out.push(format!("{a} <-> {b}: {}", ks.iter().cloned().collect::<Vec<_>>().join(", ")));
        }
        out.push(String::new());
        out.push("## Hot keys: taken exclusively with no value of the request (every request of the deed shares it)".into());
        for (k, d, from) in self.hot() {
            out.push(format!("HOT {k}: {d} ({from})"));
        }
        out.push(String::new());
        out.push("## Keys a deed takes exclusively from a request value: its requests naming the same value wait on each other (hot under a rush on that value)".into());
        for (k, d, from) in self.same_value() {
            out.push(format!("SAME {k}: {d} ({from})"));
        }
        out
    }
}
