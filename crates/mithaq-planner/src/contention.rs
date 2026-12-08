//! Contention predicted before load testing, from the catalog's lock plan (`lockplan`): each lock
//! key a landing takes (named as the Postgres adapter names it: `Kind(fields)` for a group/key
//! advisory lock, `Kind#row` for a held record, `Kind@f>T.tf` for a join lock, `clause|name` for a
//! guarantee's records, `Kind row` for a row lock), which deeds take it, in which mode, and from
//! which values; the pairs of deeds that can wait on each other, with the key that joins them; and
//! the keys every request of a deed shares (a hot key).
//!
//! What it reads: `CatalogLockPlan` (so it automatically reflects `regions` elision, `StoreView`
//! write-held deductions, `I17`/`I18` mode upgrades, and `subsume_narrower`), plus Postgres's
//! implicit row locks on deciding `UPDATE`/`DELETE` writes and guarantee clause locks.

use crate::lockplan::{
    CatalogLockPlan, Granularity, Label, LockMode, LockTarget, Origin, PlannedLock, RowStrength,
    StoreForm, Term,
};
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

fn show_term(t: &Term) -> String {
    match t {
        Term::Given(e) => show(e),
        Term::Through(e) => format!("through {}", show(e)),
        Term::Call { name, args } => format!("{name}({})", args.iter().map(show).collect::<Vec<_>>().join(", ")),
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

fn key_cols(kind: &str) -> Vec<String> {
    kind_info(kind).map(|i| i.key.iter().map(|s| s.to_string()).collect()).unwrap_or_default()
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

fn clean_label(label: &str) -> String {
    let s = label.strip_prefix(mithaq::inspect::SOURCE).unwrap_or(label);
    crate::diagram::shown_line(s)
}

/// The contention key name corresponding to one `PlannedLock`, matching the Postgres adapter's
/// lock namespaces (`Kind row`, `Kind#row`, `Kind`, `Kind(cols)`, `Kind(call)`, `Kind@f>T.tf`).
/// When `multi_arena` is true, prefixes the key with `<arena>:` so same-named kinds in distinct
/// arenas do not collide.
fn lock_key(l: &PlannedLock, multi_arena: bool) -> String {
    let base = match &l.store {
        StoreForm::RowLock { .. } => format!("{} row", l.kind),
        StoreForm::MemberHolds | StoreForm::Advisory { label: Label::Row } => format!("{}#row", l.kind),
        StoreForm::Advisory { label: Label::Call(c) } => key_of(&l.kind, std::slice::from_ref(c)),
        StoreForm::Advisory { label: Label::Join { col, target, target_col } } => {
            format!("{}@{col}>{target}.{target_col}", l.kind)
        }
        StoreForm::Advisory { label: Label::Kind } => match &l.granularity {
            Granularity::WholeKind => l.kind.clone(),
            Granularity::Key => key_of(&l.kind, &key_cols(&l.kind)),
            Granularity::Fields { cols, call: None } => key_of(&l.kind, cols),
            Granularity::Fields { call: Some(c), .. } => key_of(&l.kind, std::slice::from_ref(c)),
            Granularity::Join { col, target, target_col } => {
                format!("{}@{col}>{target}.{target_col}", l.kind)
            }
        },
    };
    if multi_arena && !l.arena.is_empty() {
        format!("{}:{base}", l.arena)
    } else {
        base
    }
}

fn lock_mode(m: LockMode) -> Mode {
    match m {
        LockMode::Exclusive => Mode::Exclusive,
        LockMode::Shared | LockMode::Intent => Mode::Shared,
    }
}

fn lock_from(l: &PlannedLock) -> String {
    if l.granularity == Granularity::WholeKind {
        return "the kind (no value)".into();
    }
    match &l.target {
        LockTarget::Values(ts) => {
            if ts.is_empty() {
                return "the kind (no value)".into();
            }
            match &l.granularity {
                Granularity::Fields { cols, call: None } if cols.len() == ts.len() => cols
                    .iter()
                    .zip(ts)
                    .map(|(c, t)| format!("{c} = {}", show_term(t)))
                    .collect::<Vec<_>>()
                    .join(", "),
                Granularity::Fields { call: Some(c), .. } => {
                    format!("{c} = {}", ts.iter().map(show_term).collect::<Vec<_>>().join(", "))
                }
                Granularity::Key => {
                    let ks = key_cols(&l.kind);
                    if ks.len() == ts.len() {
                        ks.iter()
                            .zip(ts)
                            .map(|(c, t)| format!("{c} = {}", show_term(t)))
                            .collect::<Vec<_>>()
                            .join(", ")
                    } else {
                        ts.iter().map(show_term).collect::<Vec<_>>().join(", ")
                    }
                }
                Granularity::Join { col, .. } => {
                    format!("{col} = {}", ts.iter().map(show_term).collect::<Vec<_>>().join(", "))
                }
                _ => ts.iter().map(show_term).collect::<Vec<_>>().join(", "),
            }
        }
        LockTarget::Record { key } => {
            if key.is_empty() {
                "the kind (no value)".into()
            } else {
                key.iter().map(|(f, e)| format!("{f} = {}", show(e))).collect::<Vec<_>>().join(", ")
            }
        }
        LockTarget::SelectionKey(sel) => {
            if l.store == StoreForm::MemberHolds {
                return "each record of the selection".into();
            }
            if let Granularity::Fields { call: Some(c), .. } = &l.granularity {
                return format!("{c} = the value compared");
            }
            if let Granularity::Join { col, target, target_col } = &l.granularity {
                return match join_pin(sel.base()) {
                    Some(j) => format!("{col} > {target}.{target_col} = {}", show(&j.value)),
                    None => format!("{col} > {target}.{target_col} = the value compared"),
                };
            }
            let ev = eq_values(sel);
            if ev.is_empty() {
                "the kind (no value)".into()
            } else {
                ev.iter().map(|(f, v)| format!("{f} = {v}")).collect::<Vec<_>>().join(", ")
            }
        }
        LockTarget::SelectionRows { sel, .. } | LockTarget::SelectionGroups { sel, .. } => {
            let ev = eq_values(sel);
            if ev.is_empty() {
                "each record of the selection".into()
            } else {
                format!("each record with {}", ev.iter().map(|(f, v)| format!("{f} = {v}")).collect::<Vec<_>>().join(", "))
            }
        }
        LockTarget::StoredGroup { key, set, .. } => match &l.granularity {
            Granularity::Fields { cols, call: None } if !cols.is_empty() => cols
                .iter()
                .map(|c| {
                    if let Some((_, e)) = set.iter().find(|(f, _)| f == c) {
                        format!("{c} = the record's -> {}", show(e))
                    } else if let Some((_, e)) = key.iter().find(|(f, _)| f == c) {
                        format!("{c} = {}", show(e))
                    } else {
                        format!("{c} = the record's")
                    }
                })
                .collect::<Vec<_>>()
                .join(", "),
            Granularity::Fields { call: Some(c), .. } => format!("{c} = the record's"),
            _ if !key.is_empty() => {
                key.iter().map(|(f, e)| format!("{f} = {}", show(e))).collect::<Vec<_>>().join(", ")
            }
            _ => "the record's".into(),
        },
        LockTarget::PerItem { cols, .. } => {
            if cols.is_empty() {
                "each item".into()
            } else {
                cols.iter().map(|(f, e)| format!("{f} = {}", show(e))).collect::<Vec<_>>().join(", ")
            }
        }
        LockTarget::TakeParts { among, vals, .. } => {
            if !vals.is_empty() {
                vals.iter().map(|(t, _)| show_term(t)).collect::<Vec<_>>().join(", ")
            } else if !among.is_empty() {
                among.iter().map(|(f, e)| format!("{f} = {}", show(e))).collect::<Vec<_>>().join(", ")
            } else {
                "each pool part".into()
            }
        }
    }
}

fn lock_why(l: &PlannedLock) -> String {
    match &l.origin {
        Origin::Explicit(at) => format!("claims it (at {at})"),
        Origin::Guard(label) => format!("guards {}", clean_label(label)),
        Origin::Hold(label) => {
            if matches!(l.store, StoreForm::RowLock { strength: RowStrength::Share, .. }) {
                format!("holds {} (for share)", clean_label(label))
            } else {
                format!("holds {}", clean_label(label))
            }
        }
        Origin::Write(w) => format!("writes {} (at {})", l.kind, w.at),
        Origin::Region => format!("keeps region owner {}", l.kind),
    }
}

/// Predicts contention directly from a `CatalogLockPlan`, plus implicit Postgres row locks on
/// deciding `UPDATE`/`DELETE` writes and guarantee clause locks.
pub fn predict_from_plan(
    plan: &CatalogLockPlan,
    ix: &Index,
    traces: &[&DeedTrace],
    guarantees: &[(Constraint, Vec<Vec<Lit>>, u32)],
) -> Contention {
    let mut keys: BTreeMap<String, BTreeSet<Take>> = BTreeMap::new();
    let mut put = |key: String, deed: &'static str, mode: Mode, from: String, why: String| {
        keys.entry(key).or_default().insert(Take { deed, mode, from, why });
    };

    let deed_names: BTreeMap<&str, &'static str> = traces.iter().map(|t| (t.name, t.name)).collect();
    let arenas: BTreeSet<&str> = plan
        .deeds
        .iter()
        .flat_map(|dp| dp.locks.iter().map(|l| l.arena.as_str()))
        .chain(traces.iter().map(|t| t.decides_in))
        .filter(|a| !a.is_empty())
        .collect();
    let multi_arena = arenas.len() > 1;

    // 1. Every lock in the reconciled `CatalogLockPlan` (captures `regions`, `StoreView`,
    //    `I17`/`I18`, `subsume_narrower`).
    for dp in &plan.deeds {
        let Some(&deed) = deed_names.get(dp.deed.as_str()) else { continue };
        for l in &dp.locks {
            put(lock_key(l, multi_arena), deed, lock_mode(l.mode), lock_from(l), lock_why(l));
        }
    }

    // 2. Implicit Postgres DML row locks (`UPDATE`/`DELETE`) and guarantee clause locks.
    for t in traces {
        for p in &t.paths {
            let Outcome::Done { writes } = &p.outcome else { continue };
            if !writes.iter().any(|w| {
                !matches!(w.write, Write::Each { .. })
                    || matches!(&w.write, Write::Each { branches, .. } if !branches.is_empty())
            }) {
                continue;
            }
            let mut ws = Vec::new();
            checks::flat(&[], writes, &mut ws);
            for (_, w) in ws {
                let kind = w.write.kind();
                if ix.deployment.arena_of(kind) != t.decides_in
                    || matches!(w.step, Step::Outbox { .. } | Step::Before)
                    || matches!(w.write, Write::Message { .. } | Write::Each { .. })
                {
                    continue;
                }
                if matches!(
                    w.write,
                    Write::Set { .. }
                        | Write::Delete { .. }
                        | Write::DeleteWhere { .. }
                        | Write::ReplaceAll { .. }
                ) {
                    let key = key_cols(kind);
                    let from = match &w.write {
                        Write::DeleteWhere { sel } | Write::ReplaceAll { sel, .. } => {
                            let ev = eq_values(sel);
                            if ev.is_empty() {
                                "each record of the selection".into()
                            } else {
                                format!(
                                    "each record with {}",
                                    ev.iter()
                                        .map(|(f, v)| format!("{f} = {v}"))
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                )
                            }
                        }
                        _ => written(&w.write, &key),
                    };
                    let row_key = if multi_arena {
                        format!("{}:{kind} row", t.decides_in)
                    } else {
                        format!("{kind} row")
                    };
                    put(
                        row_key,
                        t.name,
                        Mode::Exclusive,
                        from,
                        format!("{} {kind} by {}", w.write.op(), crate::diagram::write_line(&w)),
                    );
                }
                // a guarantee's clause on the records the write can change
                for (g, alts, _) in guarantees {
                    if alts.iter().flatten().any(|l| checks_touches(ix, &l.atom, l.answer, w)) {
                        put(
                            format!("clause|{}", g.name),
                            t.name,
                            Mode::Exclusive,
                            format!("each {} the write can change", g.on.name),
                            format!("{} {kind} by {}", w.write.op(), crate::diagram::write_line(&w)),
                        );
                    }
                }
            }
        }
    }

    Contention { keys }
}

/// Predicts contention for `traces` by constructing `CatalogLockPlan::of_deployment` and
/// delegating to [`predict_from_plan`].
pub fn predict(ix: &Index, traces: &[&DeedTrace], guarantees: &[(Constraint, Vec<Vec<Lit>>, u32)]) -> Contention {
    let (plan, _) = CatalogLockPlan::of_deployment_refs(traces, ix, &ix.deployment);
    predict_from_plan(&plan, ix, traces, guarantees)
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
        let constant = |v: &str| {
            v.starts_with('\'')
                || v == "Null"
                || (v.starts_with("Int(") && v.ends_with(')'))
                || v == "Bool(true)"
                || v == "Bool(false)"
        };
        let mut out = Vec::new();
        for (k, takes) in &self.keys {
            for t in takes.iter().filter(|t| t.mode == Mode::Exclusive) {
                let all_const = !t.from.is_empty()
                    && t.from.split(", ").all(|p| {
                        let v = p.split_once(" = ").map_or(p, |(_, v)| v);
                        constant(v)
                    });
                if t.from == "the kind (no value)" || all_const {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lockplan::{DeedLockPlan, Exported, LockPhase, Role, StoreOnlyWhy};

    fn empty_trace(name: &'static str) -> DeedTrace {
        DeedTrace {
            name,
            decides_in: "db",
            tracing: mithaq::inspect::Tracing::Paths,
            paths: vec![],
            truncated: false,
            sites: vec![],
            reached: std::collections::HashSet::new(),
            entered: std::collections::HashSet::new(),
            unindexed: vec![],
            variants: &[],
            file: "test.rs",
            line: 1,
            millis: 0,
            anomalies: &[],
            defects: vec![],
            binding: vec![],
            inputs: vec![],
            policies: vec![],
            domains: vec![],
            written_sels: vec![],
            written_folds: vec![],
            idempotency_key: false,
            isolation: mithaq::Isolation::Planned,
        }
    }

    fn planned(
        kind: &str,
        granularity: Granularity,
        target: LockTarget,
        mode: LockMode,
        store: StoreForm,
        role: Role,
        origin: Origin,
    ) -> PlannedLock {
        PlannedLock {
            arena: "db".into(),
            kind: kind.into(),
            granularity,
            target,
            mode,
            phase: LockPhase::Sorted,
            store,
            exported: Exported::Claim,
            branches: BTreeSet::from([0]),
            role,
            origin,
        }
    }

    #[test]
    fn predict_from_plan_reports_conflicts_hot_and_same_value() {
        let holder_t = empty_trace("book_room");
        let writer_t = empty_trace("cancel_booking");
        let shared_t = empty_trace("check_room");
        let plan = CatalogLockPlan {
            deeds: vec![
                DeedLockPlan {
                    deed: "book_room".into(),
                    locks: vec![
                        planned(
                            "Booking",
                            Granularity::Fields { cols: vec!["room".into(), "day".into()], call: None },
                            LockTarget::Values(vec![
                                Term::Given(Expr::Input("room".into())),
                                Term::Given(Expr::Input("day".into())),
                            ]),
                            LockMode::Exclusive,
                            StoreForm::Advisory { label: Label::Kind },
                            Role::Holder,
                            Origin::Guard("no booking".into()),
                        ),
                        planned(
                            "Counter",
                            Granularity::WholeKind,
                            LockTarget::Values(vec![]),
                            LockMode::Exclusive,
                            StoreForm::Advisory { label: Label::Kind },
                            Role::Holder,
                            Origin::Explicit("a.rs:1".into()),
                        ),
                    ],
                    groupings: vec![],
                    regions: vec![],
                },
                DeedLockPlan {
                    deed: "cancel_booking".into(),
                    locks: vec![planned(
                        "Booking",
                        Granularity::Fields { cols: vec!["room".into(), "day".into()], call: None },
                        LockTarget::Values(vec![
                            Term::Given(Expr::Input("room".into())),
                            Term::Given(Expr::Input("day".into())),
                        ]),
                        LockMode::Intent,
                        StoreForm::Advisory { label: Label::Kind },
                        Role::Writer,
                        Origin::Write(crate::lockplan::WriteRef { deed: "cancel_booking".into(), at: "b.rs:2".into(), index: 0 }),
                    )],
                    groupings: vec![],
                    regions: vec![],
                },
                DeedLockPlan {
                    deed: "check_room".into(),
                    locks: vec![planned(
                        "Booking",
                        Granularity::Fields { cols: vec!["room".into(), "day".into()], call: None },
                        LockTarget::Values(vec![
                            Term::Given(Expr::Input("room".into())),
                            Term::Given(Expr::Input("day".into())),
                        ]),
                        LockMode::Shared,
                        StoreForm::Advisory { label: Label::Kind },
                        Role::Holder,
                        Origin::Explicit("c.rs:3".into()),
                    )],
                    groupings: vec![],
                    regions: vec![],
                },
            ],
        };
        let ix = Index::default();
        let c = predict_from_plan(&plan, &ix, &[&holder_t, &writer_t, &shared_t], &[]);
        let pairs = c.pairs();
        // Exclusive holder waits on Intent writer and Shared reader
        assert!(pairs.get(&("book_room", "cancel_booking")).is_some_and(|ks| ks.contains("Booking(room,day)")));
        assert!(pairs.get(&("book_room", "check_room")).is_some_and(|ks| ks.contains("Booking(room,day)")));
        // Shared + Intent do NOT wait on each other
        assert!(!pairs.contains_key(&("cancel_booking", "check_room")));
        // Hot key: Counter whole-kind exclusive
        assert_eq!(c.hot(), vec![("Counter".into(), "book_room", "the kind (no value)".into())]);
        // Same-value key: Booking(room,day) from request inputs
        assert_eq!(
            c.same_value(),
            vec![("Booking(room,day)".into(), "book_room", "room = request.room, day = request.day".into())]
        );
    }

    #[test]
    fn predict_from_plan_reflects_regions_i18_and_subsumption() {
        // Region owner key (StoreOnly(RegionOwnerKey)), I18 upgraded Exclusive key lock on `#row`,
        // and subsumed WholeKind lock (narrower Fields lock already dropped by `CatalogLockPlan`).
        let a = empty_trace("edit_parent");
        let b = empty_trace("audit_parent");
        let mut region_lock = planned(
            "Parent",
            Granularity::Key,
            LockTarget::Record { key: vec![("id".into(), Expr::Input("parent_id".into()))] },
            LockMode::Exclusive,
            StoreForm::Advisory { label: Label::Kind },
            Role::Holder,
            Origin::Region,
        );
        region_lock.exported = Exported::StoreOnly(StoreOnlyWhy::RegionOwnerKey);

        let i18_upgraded = planned(
            "Account",
            Granularity::Key,
            LockTarget::Record { key: vec![("id".into(), Expr::Input("from".into()))] },
            LockMode::Exclusive,
            StoreForm::Advisory { label: Label::Row },
            Role::Holder,
            Origin::Hold("from balance".into()),
        );
        let shared_row = planned(
            "Account",
            Granularity::Key,
            LockTarget::Record { key: vec![("id".into(), Expr::Input("acct".into()))] },
            LockMode::Shared,
            StoreForm::Advisory { label: Label::Row },
            Role::Holder,
            Origin::Hold("audit balance".into()),
        );
        let whole_subsuming = planned(
            "Sheet",
            Granularity::WholeKind,
            LockTarget::Values(vec![]),
            LockMode::Exclusive,
            StoreForm::Advisory { label: Label::Kind },
            Role::Holder,
            Origin::Explicit("s.rs:1".into()),
        );

        let plan = CatalogLockPlan {
            deeds: vec![
                DeedLockPlan {
                    deed: "edit_parent".into(),
                    locks: vec![region_lock, i18_upgraded, whole_subsuming],
                    groupings: vec![],
                    regions: vec![("Parent".into(), "Child".into(), "parent_id".into())],
                },
                DeedLockPlan {
                    deed: "audit_parent".into(),
                    locks: vec![shared_row],
                    groupings: vec![],
                    regions: vec![],
                },
            ],
        };

        let ix = Index::default();
        let c = predict_from_plan(&plan, &ix, &[&a, &b], &[]);
        // Region owner key is reported; no spurious Child advisory key exists.
        assert!(c.keys.contains_key("Parent"));
        assert!(!c.keys.keys().any(|k| k.starts_with("Child")));
        // I18 upgraded Exclusive Account#row conflicts with audit_parent's Shared Account#row.
        assert!(c.pairs().get(&("audit_parent", "edit_parent")).is_some_and(|ks| ks.contains("Account#row")));
        // Subsumed Sheet lock appears only as WholeKind ("Sheet"), reported as HOT.
        assert!(c.hot().iter().any(|(k, d, _)| k == "Sheet" && *d == "edit_parent"));
        assert!(!c.keys.keys().any(|k| k.starts_with("Sheet(")));
    }

    /// Regression test for R2-P1-12: `hot()` detects integer and boolean constants (including
    /// bare `Values`/`TakeParts` terms), and multi-arena plans qualify lock keys by arena.
    #[test]
    fn hot_detects_int_and_bool_constants_and_multi_arena_distinguishes_keys() {
        let a = empty_trace("tick_a");
        let mut b = empty_trace("tick_b");
        b.decides_in = "ledger";

        let int_const = planned(
            "Seq",
            Granularity::Fields { cols: vec!["id".into()], call: None },
            LockTarget::Values(vec![Term::Given(Expr::Lit(Value::Int(1)))]),
            LockMode::Exclusive,
            StoreForm::Advisory { label: Label::Kind },
            Role::Holder,
            Origin::Explicit("a.rs:1".into()),
        );
        let bool_const = planned(
            "Flag",
            Granularity::Fields { cols: vec!["active".into()], call: None },
            LockTarget::Values(vec![Term::Given(Expr::Lit(Value::Bool(true)))]),
            LockMode::Exclusive,
            StoreForm::Advisory { label: Label::Kind },
            Role::Holder,
            Origin::Explicit("a.rs:2".into()),
        );
        let mut other_arena_lock = planned(
            "Seq",
            Granularity::Fields { cols: vec!["id".into()], call: None },
            LockTarget::Values(vec![Term::Given(Expr::Lit(Value::Int(1)))]),
            LockMode::Exclusive,
            StoreForm::Advisory { label: Label::Kind },
            Role::Holder,
            Origin::Explicit("b.rs:1".into()),
        );
        other_arena_lock.arena = "ledger".into();

        let plan = CatalogLockPlan {
            deeds: vec![
                DeedLockPlan {
                    deed: "tick_a".into(),
                    locks: vec![int_const, bool_const],
                    groupings: vec![],
                    regions: vec![],
                },
                DeedLockPlan {
                    deed: "tick_b".into(),
                    locks: vec![other_arena_lock],
                    groupings: vec![],
                    regions: vec![],
                },
            ],
        };
        let ix = Index::default();
        let c = predict_from_plan(&plan, &ix, &[&a, &b], &[]);
        let hot = c.hot();
        assert!(hot.iter().any(|(k, d, _)| k == "db:Seq(id)" && *d == "tick_a"), "{hot:#?}");
        assert!(hot.iter().any(|(k, d, _)| k == "db:Flag(active)" && *d == "tick_a"), "{hot:#?}");
        assert!(hot.iter().any(|(k, d, _)| k == "ledger:Seq(id)" && *d == "tick_b"), "{hot:#?}");
        // Separate arenas must NOT appear as conflicting pair on the same key.
        assert!(!c.pairs().contains_key(&("tick_a", "tick_b")), "{:#?}", c.pairs());
    }
}
