//! Deterministic negative controls for the consolidated IR, and the audit that each one changes
//! exactly the parts it names.
//!
//! Each control is the whole design with one feature of deed `j` taken away — its re-check, its
//! claims, the store clauses it rests on, its windows, or one premise put back at its landing —
//! and every other deed left as it is. The audit here is the invariant that a control moves nothing
//! else (a control that forgot to put its change back shows up in the next one's diff).

use crate::ir::{
    Claim, Clause, Deed, Design, OptimisticCheck, OptimisticClause, Rest, StructuralClause,
};

/// A deed's claims of both families (pessimistic, then lease checks), as one list.
fn claims_of(d: &Deed) -> Vec<(&Claim, bool)> {
    d.protections.all_claims().collect()
}

/// Keep only the claims (of either family) `keep` accepts.
fn retain_claims(d: &mut Deed, keep: fn(&Claim) -> bool) {
    d.protections.pessimistic.retain(keep);
    d.protections.optimistic.retain(|c| match c {
        OptimisticCheck::LeaseCheck(cl) => keep(cl),
        _ => true,
    });
}

/// Whether kind `k` appears anywhere in the deed outside its protections (a read, an inline query, a
/// write, a case, an outbox entry ...).
fn touches_kind(d: &Deed, k: crate::ir::KindId) -> bool {
    use crate::visit::{walk_deed, Visit};
    struct Finder {
        target: crate::ir::KindId,
        found: bool,
    }
    impl Visit for Finder {
        fn visit_deed_protections(&mut self, _: &crate::ir::DeedProtections) {}
        fn visit_kind_id(&mut self, kind: crate::ir::KindId) {
            if kind == self.target {
                self.found = true;
            }
        }
    }
    let mut f = Finder { target: k, found: false };
    walk_deed(&mut f, d);
    f.found
}

/// One negative control: a copy of the design with `label`'s feature of deed `deed` removed, and the
/// design parts that removal is allowed to touch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ControlCase {
    /// `"<deed>: <label>"`, the id the control is checked and compared under.
    pub id: String,
    pub deed_id: String,
    /// The index of the deed the control takes a protection from.
    pub deed: usize,
    pub label: String,
    /// The only parts of the design this control may change (the audit's contract).
    pub changed_parts: Vec<&'static str>,
    pub design: Design,
}

/// The parts an audit compares: `Design`'s `kinds`/`others`/`windows`/`clauses`, and the deed's
/// behaviour and protection fields.
const PARTS: [&str; 16] = [
    "kinds",
    "others",
    "claims",
    "re-check",
    "clauses",
    "windows",
    "reads",
    "premises",
    "writes",
    "cases",
    "payload",
    "versions",
    "staged",
    "before",
    "owed",
    "marks",
];

/// Whether clause `c` is one deed `d` rests on: a commit-time check of its own permission, or a
/// store clause on a kind it touches (a parent-version clause: its child kind or its parent).
fn rests_on(c: &Clause, d: &Deed) -> bool {
    match c {
        Clause::Optimistic { mech: OptimisticClause::PredicateCas { perm, .. } } => *perm == d.permission,
        Clause::Optimistic { mech: OptimisticClause::ParentVersionCas { child_kind, parent_kind, .. } } => touches_kind(d, *child_kind) || touches_kind(d, *parent_kind),
        Clause::Structural { mech: StructuralClause::ForeignKey { kind, .. } | StructuralClause::Unique { kind, .. } } => touches_kind(d, *kind),
        _ => true,
    }
}

fn has_clause(design: &Design, d: &Deed, kind: fn(&Clause) -> bool) -> bool {
    design.arenas.iter().any(|a| a.required.iter().chain(&a.runs).any(|c| kind(c) && rests_on(c, d)))
}

fn drop_clauses(design: &mut Design, j: usize, kind: fn(&Clause) -> bool) {
    let d = design.deeds[j].clone();
    for arena in &mut design.arenas {
        arena.required.retain(|c| !(kind(c) && rests_on(c, &d)));
        arena.runs.retain(|c| !(kind(c) && rests_on(c, &d)));
    }
}

fn clauses_differ(a: &Design, b: &Design) -> bool {
    a.arenas.len() != b.arenas.len()
        || a.arenas
            .iter()
            .zip(&b.arenas)
            .any(|(x, y)| x.required != y.required || x.runs != y.runs)
}

/// Generate every control deed `j` of `design` actually has a target for, in a fixed order.
pub fn generate_controls(deed_id: &str, j: usize, design: &Design) -> Vec<ControlCase> {
    let mut out: Vec<ControlCase> = Vec::new();
    let Some(dd) = design.deeds.get(j) else {
        return out;
    };
    let perm = dd.permission;

    let mut add = |label: String, changed_parts: Vec<&'static str>, f: &dyn Fn(&mut Design)| {
        let mut d = design.clone();
        f(&mut d);
        out.push(ControlCase {
            id: format!("{deed_id}: {label}"),
            deed_id: deed_id.to_string(),
            deed: j,
            label,
            changed_parts,
            design: d,
        });
    };

    if dd.protections.reads_snapshot() {
        add("without its validation".into(), vec!["re-check"], &|d| {
            d.deeds[j]
                .protections
                .optimistic
                .retain(|c| !matches!(c, OptimisticCheck::ReadsSnapshot { .. }))
        });
    }
    // (Lean) the read-set validation's scan entries (`scans`: an inline query or a `found`
    // precondition the keeper re-checks at the landing) keep what a re-test clause keeps, so
    // "without its commit-time checks" can pass on them alone: this takes the entries away
    let has_scans = |p: &crate::ir::DeedProtections| p.optimistic.iter().any(|c| matches!(c, OptimisticCheck::ReadsSnapshot { scans } if !scans.is_empty()));
    if has_scans(&dd.protections) {
        add("without its validated scans".into(), vec!["re-check"], &|d| {
            for c in &mut d.deeds[j].protections.optimistic {
                if let OptimisticCheck::ReadsSnapshot { scans } = c {
                    scans.clear();
                }
            }
        });
    }
    if !claims_of(dd).is_empty() {
        add("without its locks".into(), vec!["claims"], &|d| {
            retain_claims(&mut d.deeds[j], |_| false)
        });
    }
    if claims_of(dd).iter().any(|(c, _)| c.fields.is_some()) {
        add(
            "without its field-scoped locks".into(),
            vec!["claims"],
            &|d| retain_claims(&mut d.deeds[j], |c| c.fields.is_none()),
        );
    }
    // A deed with both a re-check and a lock: a shared lock alone, or a
    // lock alone, can cover what the re-check covers, so "without its validation" and "without its
    // claims" each test nothing there; these take the lock away beside it a shared lock on a
    // kind the deed neither reads nor writes (a `FOR SHARE` on the acting user, which
    // decides nothing) protects nothing the deed reads: no control for it. Its re-check can cover
    // the same read as a shared lock that does, so the pair goes too.
    if dd.protections.reads_snapshot() && claims_of(dd).iter().any(|(c, _)| c.shared && touches_kind(dd, c.kind)) {
        add("without its shared lock".into(), vec!["claims"], &|d| retain_claims(&mut d.deeds[j], |c| !c.shared));
        add("without its shared lock and its validation".into(), vec!["claims", "re-check"], &|d| {
            retain_claims(&mut d.deeds[j], |c| !c.shared);
            d.deeds[j].protections.optimistic.retain(|c| !matches!(c, OptimisticCheck::ReadsSnapshot { .. }))
        });
    }
    if dd.protections.reads_snapshot() && !claims_of(dd).is_empty() {
        add("without its locks and its validation".into(), vec!["claims", "re-check"], &|d| {
            retain_claims(&mut d.deeds[j], |_| false);
            d.deeds[j].protections.optimistic.retain(|c| !matches!(c, OptimisticCheck::ReadsSnapshot { .. }))
        });
    }
    for (label, drop) in [
        (
            "without its commit-time checks",
            (|c: &Clause| {
                matches!(
                    c,
                    Clause::Optimistic {
                        mech: OptimisticClause::PredicateCas { .. }
                    }
                )
            }) as fn(&Clause) -> bool,
        ),
        ("without its foreign-key clauses", |c: &Clause| {
            matches!(
                c,
                Clause::Structural {
                    mech: StructuralClause::ForeignKey { .. }
                }
            )
        }),
        ("without its unique clauses", |c: &Clause| {
            matches!(
                c,
                Clause::Structural {
                    mech: StructuralClause::Unique { .. }
                }
            )
        }),
        ("without its parent-version clauses", |c: &Clause| {
            matches!(
                c,
                Clause::Optimistic {
                    mech: OptimisticClause::ParentVersionCas { .. }
                }
            )
        }),
    ] {
        if has_clause(design, dd, drop) {
            let label = label.to_string();
            add(label, vec!["clauses"], &|d| drop_clauses(d, j, drop));
        }
    }
    // the deed's windows: those of its permission
    let own = |w: &crate::ir::Window| w.perm == perm;
    if design.windows.iter().flatten().any(own) {
        add("without its windows".into(), vec!["windows"], &|d| {
            if let Some(ws) = d.windows.as_mut() {
                ws.retain(|w| !own(w));
            }
            if d.windows.as_ref().is_some_and(Vec::is_empty) {
                d.windows = None;
            }
        });
    }
    // shortcut: a deed's first window carries its premises' rests; give each window its own ids if
    // the wire ever carries several for one deed.
    if let Some(w0) = design.windows.iter().flatten().find(|w| own(w)) {
        for (i, rest) in w0.rests.iter().enumerate() {
            if !matches!(rest, Rest::Gap) {
                continue;
            }
            add(
                format!("premise {i} at its landing, not on its gap"),
                vec!["windows"],
                &|d| {
                    if let Some(w) = d.windows.iter_mut().flatten().find(|w| own(w)) {
                        w.rests[i] = Rest::AtLanding;
                    }
                },
            );
        }
    }

    for ctrl in &out {
        if let Err(e) = audit_control(design, ctrl) {
            panic!("generated control changes more than it names: {e}");
        }
    }
    out
}

/// Check that `ctrl` changes exactly the parts it names: every named part of its deed changed, no
/// unnamed part changed, no other deed changed, and no field outside `PARTS` changed.
pub fn audit_control(base: &Design, ctrl: &ControlCase) -> Result<(), String> {
    let j = ctrl.deed;
    let (Some(b), Some(c)) = (base.deeds.get(j), ctrl.design.deeds.get(j)) else {
        return Err(format!("{}: no deed {j} to compare", ctrl.id));
    };

    let mut changed: Vec<&'static str> = Vec::new();
    if base.kinds != ctrl.design.kinds {
        changed.push("kinds");
    }
    if base.others != ctrl.design.others {
        changed.push("others");
    }
    if claims_of(b) != claims_of(c) {
        changed.push("claims");
    }
    let snapshot = |d: &Deed| d.protections.optimistic.iter().filter(|x| matches!(x, OptimisticCheck::ReadsSnapshot { .. })).cloned().collect::<Vec<_>>();
    if snapshot(b) != snapshot(c) {
        changed.push("re-check");
    }
    if clauses_differ(base, &ctrl.design) {
        changed.push("clauses");
    }
    if base.windows != ctrl.design.windows {
        changed.push("windows");
    }
    if b.reads != c.reads {
        changed.push("reads");
    }
    if b.premises != c.premises {
        changed.push("premises");
    }
    if b.writes != c.writes {
        changed.push("writes");
    }
    if b.cases != c.cases {
        changed.push("cases");
    }
    if b.payload != c.payload {
        changed.push("payload");
    }
    if !b.protections.row_cas().eq(c.protections.row_cas()) {
        changed.push("versions");
    }
    if b.staged != c.staged {
        changed.push("staged");
    }
    if b.before != c.before {
        changed.push("before");
    }
    if b.owed != c.owed {
        changed.push("owed");
    }
    if b.marks != c.marks {
        changed.push("marks");
    }
    changed.sort_unstable();

    let mut named = ctrl.changed_parts.clone();
    named.sort_unstable();
    named.dedup();
    if named.is_empty() {
        return Err(format!("{}: names no part", ctrl.id));
    }
    if let Some(part) = named.iter().copied().find(|p| !PARTS.contains(p)) {
        return Err(format!("{}: names {part}, which the audit does not compare", ctrl.id));
    }
    if changed != named {
        return Err(format!(
            "{}: changed {changed:?}, names {named:?}",
            ctrl.id
        ));
    }

    // Everything PARTS does not name, so a mutation cannot hide outside the compared parts.
    // Destructure Design, Arena, and Deed exhaustively so any new field added to the IR is a
    // compile error here until explicitly classified.
    let Design {
        time: b_time,
        clock: b_clock,
        kinds: _,
        arenas: b_arenas,
        deeds: b_deeds,
        others: _,
        pessimistic: b_pessimistic,
        written: b_written,
        payload: b_payload,
        references: b_references,
        machines: b_machines,
        ties: b_ties,
        deadlines: b_deadlines,
        timed_ties: b_timed_ties,
        endings: b_endings,
        windows: _,
        compared: b_compared,
        sagas: b_sagas,
        tombs: b_tombs,
        record_bounds: b_record_bounds,
        group_folds: b_group_folds,
        arena_predicates: b_arena_predicates,
    } = base;
    let Design {
        time: c_time,
        clock: c_clock,
        kinds: _,
        arenas: c_arenas,
        deeds: c_deeds,
        others: _,
        pessimistic: c_pessimistic,
        written: c_written,
        payload: c_payload,
        references: c_references,
        machines: c_machines,
        ties: c_ties,
        deadlines: c_deadlines,
        timed_ties: c_timed_ties,
        endings: c_endings,
        windows: _,
        compared: c_compared,
        sagas: c_sagas,
        tombs: c_tombs,
        record_bounds: c_record_bounds,
        group_folds: c_group_folds,
        arena_predicates: c_arena_predicates,
    } = &ctrl.design;

    let mut hidden: Vec<&'static str> = Vec::new();
    if b_time != c_time || b_clock != c_clock {
        hidden.push("time/clock");
    }
    if b_arenas.len() != c_arenas.len()
        || b_arenas.iter().zip(c_arenas).any(|(x, y)| {
            let crate::ir::Arena { arena: xa, readable: xr, required: _, runs: _, owed: xo, answers: xans } = x;
            let crate::ir::Arena { arena: ya, readable: yr, required: _, runs: _, owed: yo, answers: yans } = y;
            (xa, xr, xo, xans) != (ya, yr, yo, yans)
        })
    {
        hidden.push("arenas");
    }
    if b_pessimistic != c_pessimistic {
        hidden.push("pessimistic policy");
    }
    if b_written != c_written {
        hidden.push("written");
    }
    if b_payload != c_payload {
        hidden.push("payload declarations");
    }
    if b_references != c_references {
        hidden.push("references");
    }
    if b_machines != c_machines {
        hidden.push("machines");
    }
    if b_ties != c_ties {
        hidden.push("ties");
    }
    if b_deadlines != c_deadlines {
        hidden.push("deadlines");
    }
    if b_timed_ties != c_timed_ties {
        hidden.push("timed ties");
    }
    if b_endings != c_endings {
        hidden.push("endings");
    }
    if b_compared != c_compared {
        hidden.push("compared");
    }
    if b_sagas != c_sagas {
        hidden.push("sagas");
    }
    if b_tombs != c_tombs {
        hidden.push("tombs");
    }
    if b_record_bounds != c_record_bounds {
        hidden.push("record bounds");
    }
    if b_group_folds != c_group_folds {
        hidden.push("group folds");
    }
    if b_arena_predicates != c_arena_predicates {
        hidden.push("arena predicates");
    }
    let Deed {
        permission: b_perm,
        claimed: b_claimed,
        decides_in: b_decides_in,
        protections: _,
        reads: _,
        premises: _,
        writes: _,
        payload: _,
        notes: b_notes,
        staged: _,
        cases: _,
        before: _,
        owed: _,
        marks: _,
        sagas: b_deed_sagas,
        ends: b_ends,
        key: b_key,
    } = b;
    let Deed {
        permission: c_perm,
        claimed: c_claimed,
        decides_in: c_decides_in,
        protections: _,
        reads: _,
        premises: _,
        writes: _,
        payload: _,
        notes: c_notes,
        staged: _,
        cases: _,
        before: _,
        owed: _,
        marks: _,
        sagas: c_deed_sagas,
        ends: c_ends,
        key: c_key,
    } = c;
    if b_perm != c_perm || b_claimed != c_claimed || b_decides_in != c_decides_in {
        hidden.push("deed header");
    }
    if b_notes != c_notes {
        hidden.push("notes");
    }
    if b_deed_sagas != c_deed_sagas {
        hidden.push("deed sagas");
    }
    if b_ends != c_ends {
        hidden.push("deed ends");
    }
    if b_key != c_key {
        hidden.push("deed key");
    }
    if b_deeds.len() != c_deeds.len() || b_deeds.iter().zip(c_deeds).enumerate().any(|(k, (x, y))| k != j && x != y) {
        hidden.push("other deeds");
    }
    if !hidden.is_empty() {
        return Err(format!(
            "{}: changes parts outside the compared ones: {hidden:?}",
            ctrl.id
        ));
    }
    Ok(())
}

/// Generate, audit, and scope-validate the negative controls of every deed of the whole design
/// `item` (`deeds`: their names, by index), pushing each valid control `BatchItem` into `enc`.
pub fn emit_controls_for_whole(
    item: &crate::wire::BatchItem,
    deeds: &[&str],
    enc: &mut crate::text_ir::TextIrBatchEncoder,
) -> Result<usize, String> {
    let mut count = 0;
    // a whole design with no scope error: a control's other deeds (the audit: unchanged) have none
    // either, so only its own deed's write forms are validated again
    let message_kinds = |d: &Design| d.kinds.iter().filter(|k| k.message).map(|k| k.kind).collect::<Vec<_>>();
    let base_clean = crate::analyze::validate_scopes(&item.design).is_empty();
    let base_messages = message_kinds(&item.design);
    for (j, name) in deeds.iter().enumerate() {
        for ctrl in generate_controls(name, j, &item.design) {
            audit_control(&item.design, &ctrl)?;
            let scope_errs = if base_clean && message_kinds(&ctrl.design) == base_messages {
                crate::analyze::validate_scopes_of_changed_deed(&ctrl.design, j)
            } else {
                crate::analyze::validate_scopes(&ctrl.design)
            };
            if !scope_errs.is_empty() {
                return Err(format!("{}: scope errors: {scope_errs:?}", ctrl.id));
            }
            enc.push(&crate::wire::BatchItem { id: ctrl.id, design: ctrl.design, offers: item.offers.clone() });
            count += 1;
        }
    }
    Ok(count)
}
