//! Phase 3: one path's locks made canonical, then checked. In order: duplicates merged, a shared
//! or intent key dropped where the landing holds the same key exclusively (no upgrade), the
//! canonical sort, and the soundness gate (`S1`: what the store takes conflicts with at least
//! everything the claim conflicts with).
//!
//! Example: a deed that checks "no booking of room R on day D" (exclusive `Booking[day, room]`)
//! and inserts that booking (its writer's intent on the same key) keeps the exclusive lock only:
//! Postgres takes one key once, in its strongest mode, and Lean's `lockModesOverlap` refuses an
//! intent lock beside a non-intent lock of the same values.

use mithaq::inspect::{Atom, Expr, Src, Value};

use super::types::*;

/// A value's identity: its value where the path has one, else its expression.
fn value_id(e: &Expr) -> String {
    match e.val() {
        Some(v) => format!("{v:?}"),
        None => format!("{e:?}"),
    }
}

fn term_id(t: &Term) -> String {
    match t {
        Term::Given(e) => value_id(e),
        Term::Through(e) => format!("through {}", value_id(e)),
        Term::Call { name, args } => format!("{name}({})", args.iter().map(value_id).collect::<Vec<_>>().join(",")),
    }
}

/// The values a selection's key lock names, where its equality fields are pinned to them.
pub fn selection_key_terms(sel: &mithaq::inspect::SelRef) -> Option<Vec<Term>> {
    let sel = sel.base();
    let fields = crate::eq_fields(sel);
    if fields.is_empty() {
        // a key over a call: `f(r.c) == f(x)` names the group `f(x)`
        let elem = |e: &Expr| matches!(e, Expr::Call { args, .. } if args.iter().any(|a| matches!(a, Expr::Field { src: Src::Elem { depth, .. }, .. } if *depth == sel.depth)));
        return sel.pred.first()?.iter().find_map(|l| match &l.atom {
            Atom::Cmp { l: a, op: mithaq::inspect::CmpOp::Eq, r: b } if l.answer == 0 => {
                let (e, other) = if elem(a) { (a, b) } else if elem(b) { (b, a) } else { return None };
                let (Expr::Call { name, .. }, Expr::Call { name: n2, args, .. }) = (e, other) else { return None };
                (name == n2).then(|| vec![Term::Call { name: name.clone(), args: args.clone() }])
            }
            _ => None,
        });
    }
    fields
        .iter()
        .map(|c| {
            crate::checks_pinned(sel, c).or_else(|| {
                sel.pred.first()?.iter().find_map(|l| match &l.atom {
                    Atom::Variant { e: Expr::Field { src: Src::Elem { depth, .. }, field, .. }, of } if field == c && *depth == sel.depth => Some(Expr::Lit(Value::Text(of[l.answer].clone()))),
                    _ => None,
                })
            })
        })
        .map(|e| e.map(Term::Given))
        .collect()
}

/// The store's identity of a lock: two locks of one identity are one lock in Postgres (the label
/// and the values; a key lock on `[id]` and a group lock on fields `[id]` are one key). Mode and
/// origin are not part of it.
pub fn identity(l: &PlannedLock) -> String {
    let values = |ts: &[Term]| ts.iter().map(term_id).collect::<Vec<_>>().join("|");
    let target = match (&l.target, &l.store) {
        (LockTarget::Values(ts), _) => values(ts),
        (LockTarget::Record { key }, _) => key.iter().map(|(_, e)| value_id(e)).collect::<Vec<_>>().join("|"),
        (LockTarget::SelectionKey(sel), StoreForm::Advisory { label: Label::Kind | Label::Call(_) }) => match selection_key_terms(sel) {
            Some(ts) => values(&ts),
            None => format!("{sel:?}"),
        },
        // a key per record or per stored group: its grouping names the key's parts
        (t, _) => format!("{:?} {t:?}", l.granularity),
    };
    match &l.store {
        StoreForm::Advisory { label } => format!("adv {} {label:?} {target}", l.kind),
        StoreForm::RowLock { .. } | StoreForm::MemberHolds => format!("row {} {:?} {target}", l.kind, l.granularity),
    }
}

/// A lock taken in the landing's list of keys taken after the shadow step (`whole`): a whole-kind
/// lock the path asked for itself, or the shared whole-kind lock a holder of a wholly held kind
/// takes. The store neither drops them nor lets them drop others.
fn in_whole_list(l: &PlannedLock) -> bool {
    l.granularity == Granularity::WholeKind && l.role == Role::Holder && (matches!(l.origin, Origin::Explicit(_)) || (matches!(l.origin, Origin::Guard(_)) && l.mode != LockMode::Exclusive))
}

/// A key named by values the landing knows before its pass (not one per record of a selection).
fn known_key(l: &PlannedLock) -> bool {
    match &l.target {
        LockTarget::Values(_) | LockTarget::Record { .. } | LockTarget::SelectionKey(_) | LockTarget::StoredGroup { .. } => true,
        LockTarget::SelectionRows { .. } | LockTarget::SelectionGroups { .. } | LockTarget::PerItem { .. } | LockTarget::TakeParts { .. } => false,
    }
}

fn advisory(l: &PlannedLock) -> bool {
    match l.store {
        StoreForm::Advisory { .. } => true,
        StoreForm::RowLock { .. } | StoreForm::MemberHolds => false,
    }
}

/// Merges locks equal but for the paths that take them and their origin.
pub fn merge(locks: Vec<PlannedLock>) -> Vec<PlannedLock> {
    let mut out: Vec<PlannedLock> = Vec::new();
    for l in locks {
        let same = |o: &PlannedLock| identity(o) == identity(&l) && o.mode == l.mode && o.phase == l.phase && o.store == l.store && o.exported == l.exported && o.role == l.role && in_whole_list(o) == in_whole_list(&l);
        match out.iter_mut().find(|o| same(o)) {
            Some(o) => o.branches.extend(l.branches.iter().copied()),
            None => out.push(l),
        }
    }
    out
}

/// (I8) A shared or intent key the landing also takes exclusively is taken exclusively only.
pub fn shadow(locks: Vec<PlannedLock>) -> Vec<PlannedLock> {
    let exclusive: Vec<String> = locks.iter().filter(|l| l.mode == LockMode::Exclusive && advisory(l) && known_key(l) && !in_whole_list(l)).map(identity).collect();
    locks.into_iter().filter(|l| l.mode == LockMode::Exclusive || !advisory(l) || !known_key(l) || in_whole_list(l) || !exclusive.contains(&identity(l))).collect()
}

/// The pinned `(column, value_id)` pairs of a plain-fields advisory lock, if all values are known.
fn field_pins(l: &PlannedLock) -> Option<Vec<(&str, String)>> {
    let Granularity::Fields { cols, call: None } = &l.granularity else { return None };
    let ts: Vec<Term> = match &l.target {
        LockTarget::Values(ts) => ts.clone(),
        LockTarget::SelectionKey(sel) => selection_key_terms(sel)?,
        _ => return None,
    };
    (cols.len() == ts.len()).then(|| cols.iter().zip(&ts).map(|(c, t)| (c.as_str(), term_id(t))).collect())
}

/// A guarded advisory field-group holder lock is subsumed when the same path already holds a
/// strictly coarser exclusive advisory lock on the same kind (`WholeKind`, or a strict subset of
/// its pinned fields with identical values): both Postgres and Lean already cover the narrower
/// selection with the coarser lock, and keeping the narrower lock would only force unrelated
/// writers under the same coarse lock to name the narrower grouping too.
pub fn subsume_narrower(locks: Vec<PlannedLock>) -> Vec<PlannedLock> {
    let is_kind_adv = |l: &PlannedLock| matches!(l.store, StoreForm::Advisory { label: Label::Kind });
    let subsumed = |l: &PlannedLock| -> bool {
        if l.role != Role::Holder || !matches!(l.origin, Origin::Guard(_)) || !is_kind_adv(l) {
            return false;
        }
        let Some(narrow) = field_pins(l) else { return false };
        locks.iter().any(|c| {
            c.role == Role::Holder
                && c.mode == LockMode::Exclusive
                && c.exported == Exported::Claim
                && is_kind_adv(c)
                && c.arena == l.arena
                && c.kind == l.kind
                && match &c.granularity {
                    Granularity::WholeKind => true,
                    Granularity::Fields { cols, call: None } if cols.len() < narrow.len() => {
                        field_pins(c).is_some_and(|coarse| coarse.iter().all(|p| narrow.contains(p)))
                    }
                    _ => false,
                }
        })
    };
    locks.iter().filter(|l| !subsumed(l)).cloned().collect()
}

/// (S1) The store's form of the lock conflicts with everything its claim conflicts with.
pub fn store_covers_claim(l: &PlannedLock) -> Result<(), String> {
    let ok = match (&l.exported, l.mode, &l.store) {
        // the IR claims nothing: the store's lock is extra
        (Exported::StoreOnly(_), _, _) => true,
        // an advisory key in the claim's mode: the same conflicts
        (Exported::Claim, _, StoreForm::Advisory { .. }) => true,
        // a row lock: `FOR UPDATE` excludes every writer and every other row lock
        (Exported::Claim, LockMode::Exclusive, StoreForm::RowLock { strength, .. }) => *strength == RowStrength::Update,
        // a shared row lock (or stronger) excludes every writer of the row
        (Exported::Claim, LockMode::Shared | LockMode::Intent, StoreForm::RowLock { .. }) => true,
        // fixed membership: each member's `K#row` held shared, which every set or delete of the
        // kind takes exclusively, and no write moves a record in or out (I6)
        (Exported::Claim, LockMode::Exclusive | LockMode::Shared, StoreForm::MemberHolds) => true,
        (Exported::Claim, LockMode::Intent, StoreForm::MemberHolds) => false,
    };
    if ok {
        Ok(())
    } else {
        Err(format!("S1: {:?} {:?} claimed, the store takes {:?} ({:?})", l.mode, l.target, l.store, l.origin))
    }
}

/// The canonical order (§5): arena, kind, granularity, target kind, mode, values.
pub fn sort(mut locks: Vec<PlannedLock>) -> Vec<PlannedLock> {
    locks.sort_by_cached_key(|l| l.sort_key());
    locks
}

/// Phase 3 for one path: merge, subsume narrower holders, shadow, sort, gate. `Err` names the lock that broke `S1`.
pub fn reconcile(locks: Vec<PlannedLock>) -> Result<Vec<PlannedLock>, String> {
    let locks = sort(shadow(subsume_narrower(merge(locks))));
    for l in &locks {
        store_covers_claim(l)?;
    }
    Ok(locks)
}

/// The claim form a lock renders as is a group of a written record (`groupOf`, `groupOfTarget`,
/// `selected`, `groupOfWhere`), not values.
fn group_form(l: &PlannedLock) -> bool {
    l.granularity != Granularity::WholeKind && matches!(l.target, LockTarget::StoredGroup { .. } | LockTarget::SelectionGroups { .. } | LockTarget::SelectionRows { write: Some(_), .. })
}

/// The claim form a lock renders as is values (`ClaimOwner::Values`, `lockplan::ir::claim`): the whole
/// kind's, named values, a record's key, or a selection's pinned key.
fn values_form(l: &PlannedLock) -> bool {
    l.granularity == Granularity::WholeKind || matches!(l.target, LockTarget::Values(_) | LockTarget::Record { .. } | LockTarget::SelectionKey(_))
}

/// (Lean `intentBesideValues`, `wf_check::intent_beside_values` on the plan) An intent group lock,
/// or an intent values lock on other values, may stand beside an exclusive values lock of its
/// grouping. An intent values lock on the exclusive lock's own values adds nothing (the store takes
/// that key once, exclusive): it is left to the store, as before.
fn intent_beside_values(intent: &PlannedLock, other: &PlannedLock) -> bool {
    (group_form(intent) || (values_form(intent) && identity(intent) != identity(other))) && other.mode == LockMode::Exclusive && values_form(other)
}

/// (I10, Lean `lockModesOverlap`) A deed's intent claim beside a non-intent claim of the same
/// (arena, kind, grouping) is not claimed (it is unless `intent_beside_values` allows the pair).
/// The store still takes it: the IR lists fewer locks than the store takes, never more.
pub fn resolve_modes(locks: Vec<PlannedLock>) -> Vec<PlannedLock> {
    let claimed: Vec<PlannedLock> = locks.iter().filter(|l| l.exported == Exported::Claim).cloned().collect();
    locks
        .into_iter()
        .map(|mut l| {
            let overlaps = l.exported == Exported::Claim
                && l.mode == LockMode::Intent
                && claimed.iter().any(|o| o.mode != LockMode::Intent && o.arena == l.arena && o.kind == l.kind && o.granularity == l.granularity && !intent_beside_values(&l, o));
            if overlaps {
                l.exported = Exported::StoreOnly(StoreOnlyWhy::Unnameable("an intent lock beside a non-intent lock of its grouping (lockModesOverlap)".into()));
            }
            l
        })
        .collect()
}

/// A deed's plan: the union of its paths' plans (each lock keeps the paths that take it), its
/// claims' modes resolved.
pub fn union(deed: &str, paths: &[PathLockPlan]) -> DeedLockPlan {
    let locks = sort(resolve_modes(merge(paths.iter().flat_map(|p| p.locks.iter().cloned()).collect())));
    let mut groupings: Vec<(String, Granularity)> = Vec::new();
    for l in locks.iter().filter(|l| l.exported == Exported::Claim) {
        let g = (l.kind.clone(), l.granularity.clone());
        if !groupings.contains(&g) {
            groupings.push(g);
        }
    }
    let mut regions: Vec<(String, String, String)> = paths.iter().flat_map(|p| p.regions.iter().cloned()).collect();
    regions.sort();
    regions.dedup();
    DeedLockPlan { deed: deed.into(), locks, groupings, regions }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mithaq::inspect::{Expr, Value};
    use std::collections::BTreeSet;

    fn lock(mode: LockMode, role: Role, v: i64) -> PlannedLock {
        PlannedLock {
            arena: "A".into(),
            kind: "K".into(),
            granularity: Granularity::Fields { cols: vec!["f".into()], call: None },
            target: LockTarget::Values(vec![Term::Given(Expr::Lit(Value::Int(v)))]),
            mode,
            phase: LockPhase::Sorted,
            store: StoreForm::Advisory { label: Label::Kind },
            exported: Exported::Claim,
            branches: BTreeSet::from([0]),
            role,
            origin: Origin::Region,
        }
    }

    /// (Lean `intentBesideValues`) A deed's intent values claim beside its exclusive values claim
    /// of the same grouping stays claimed; beside a shared values claim it is left to the store.
    #[test]
    fn an_intent_values_claim_beside_an_exclusive_values_claim_stays() {
        let got = resolve_modes(vec![lock(LockMode::Intent, Role::Writer, 1), lock(LockMode::Exclusive, Role::Holder, 2)]);
        assert!(got.iter().all(|l| l.exported == Exported::Claim), "{got:#?}");
        let got = resolve_modes(vec![lock(LockMode::Intent, Role::Writer, 1), lock(LockMode::Shared, Role::Holder, 2)]);
        assert!(got[0].exported != Exported::Claim, "{got:#?}");
        // on the exclusive claim's own values: the exclusive one alone is claimed
        let got = resolve_modes(vec![lock(LockMode::Intent, Role::Writer, 1), lock(LockMode::Exclusive, Role::Holder, 1)]);
        assert!(got[0].exported != Exported::Claim && got[1].exported == Exported::Claim, "{got:#?}");
    }

    /// A writer's intent key beside the holder's exclusive key of the same values: one lock, the
    /// exclusive one; of other values: both stay.
    #[test]
    fn an_exclusive_key_shadows_the_same_shared_key() {
        let got = reconcile(vec![lock(LockMode::Intent, Role::Writer, 1), lock(LockMode::Exclusive, Role::Holder, 1), lock(LockMode::Intent, Role::Writer, 2)]).unwrap();
        assert_eq!(got.len(), 2);
        assert!(got.iter().any(|l| l.mode == LockMode::Exclusive));
        assert!(got.iter().any(|l| l.mode == LockMode::Intent && l.target == LockTarget::Values(vec![Term::Given(Expr::Lit(Value::Int(2)))])));
    }

    /// An exclusive claim realized by a shared row lock breaks S1.
    #[test]
    fn an_exclusive_claim_needs_an_exclusive_store_lock() {
        let mut l = lock(LockMode::Exclusive, Role::Holder, 1);
        l.store = StoreForm::RowLock { strength: RowStrength::Share, ordered: false };
        assert!(store_covers_claim(&l).is_err());
        l.store = StoreForm::RowLock { strength: RowStrength::Update, ordered: false };
        assert!(store_covers_claim(&l).is_ok());
    }

    /// A coarser exclusive advisory holder (`WholeKind`, or a strict subset of pinned fields with
    /// matching values) subsumes narrower guarded field-group holders on the same path, while
    /// keeping different values, explicit locks, and writer locks intact.
    #[test]
    fn a_coarser_exclusive_holder_subsumes_narrower_guarded_holders() {
        let fields = |cols: &[&str], vals: &[i64], role: Role, origin: Origin| PlannedLock {
            arena: "A".into(),
            kind: "K".into(),
            granularity: Granularity::Fields { cols: cols.iter().map(|s| (*s).into()).collect(), call: None },
            target: LockTarget::Values(vals.iter().map(|&v| Term::Given(Expr::Lit(Value::Int(v)))).collect()),
            mode: if role == Role::Writer { LockMode::Intent } else { LockMode::Exclusive },
            phase: LockPhase::Sorted,
            store: StoreForm::Advisory { label: Label::Kind },
            exported: Exported::Claim,
            branches: BTreeSet::from([0]),
            role,
            origin,
        };
        let whole = PlannedLock {
            granularity: Granularity::WholeKind,
            target: LockTarget::Values(vec![]),
            ..fields(&[], &[], Role::Holder, Origin::Explicit("whole".into()))
        };
        let narrow_guard = fields(&["name"], &[7], Role::Holder, Origin::Guard("q1".into()));
        let narrow_explicit = fields(&["name"], &[8], Role::Holder, Origin::Explicit("exp".into()));
        let writer = fields(&["name"], &[7], Role::Writer, Origin::Region);
        let got = subsume_narrower(vec![whole.clone(), narrow_guard, narrow_explicit.clone(), writer.clone()]);
        assert_eq!(got.len(), 3, "WholeKind drops guarded Fields holder only");
        assert!(got.contains(&whole));
        assert!(got.contains(&narrow_explicit));
        assert!(got.contains(&writer));

        let coarse = fields(&["owner"], &[1], Role::Holder, Origin::Guard("q0".into()));
        let same_owner = fields(&["id", "owner"], &[99, 1], Role::Holder, Origin::Guard("q1".into()));
        let other_owner = fields(&["id", "owner"], &[99, 2], Role::Holder, Origin::Guard("q2".into()));
        let got = subsume_narrower(vec![coarse.clone(), same_owner, other_owner.clone()]);
        assert_eq!(got.len(), 2, "Fields([owner]=1) drops Fields([id,owner]=[99,1]) but keeps owner=2");
        assert!(got.contains(&coarse));
        assert!(got.contains(&other_owner));
    }

    /// Regression test for R2-P1-7: expression-key (`Label::Call`) `SelectionKey` and `Values`
    /// locks share an identity, and `intent_beside_values` compares `identity` so an `Intent`
    /// `Values` lock on the same value as an `Exclusive` `SelectionKey` lock is deduplicated.
    #[test]
    fn call_label_selection_key_and_values_share_identity_and_deduplicate_intent() {
        use mithaq::inspect::{CmpOp, Lit, SelRef};

        let call_sel = SelRef {
            kind: "Booking".into(),
            site: "s:1".into(),
            pred: vec![vec![Lit {
                atom: Atom::Cmp {
                    l: Expr::Call {
                        name: "bucket".into(),
                        args: vec![Expr::Field {
                            src: Src::Elem { kind: "Booking".into(), depth: 0 },
                            field: "day".into(),
                            val: None,
                        }],
                        val: None,
                        f: None,
                    },
                    op: CmpOp::Eq,
                    r: Expr::Call {
                        name: "bucket".into(),
                        args: vec![Expr::Input("day".into())],
                        val: None,
                        f: None,
                    },
                },
                answer: 0,
            }]],
            depth: 0,
            limit: None,
            order: vec![],
            within: None,
            lock_by: vec![],
        };
        let call_gran = Granularity::Fields { cols: vec!["day".into()], call: Some("bucket(day)".into()) };
        let call_store = StoreForm::Advisory { label: Label::Call("bucket(day)".into()) };
        let sel_excl = PlannedLock {
            arena: "A".into(),
            kind: "Booking".into(),
            granularity: call_gran.clone(),
            target: LockTarget::SelectionKey(call_sel),
            mode: LockMode::Exclusive,
            phase: LockPhase::Sorted,
            store: call_store.clone(),
            exported: Exported::Claim,
            branches: BTreeSet::from([0]),
            role: Role::Holder,
            origin: Origin::Guard("g".into()),
        };
        let val_intent = PlannedLock {
            arena: "A".into(),
            kind: "Booking".into(),
            granularity: call_gran,
            target: LockTarget::Values(vec![Term::Call {
                name: "bucket".into(),
                args: vec![Expr::Input("day".into())],
            }]),
            mode: LockMode::Intent,
            phase: LockPhase::Sorted,
            store: call_store,
            exported: Exported::Claim,
            branches: BTreeSet::from([1]),
            role: Role::Writer,
            origin: Origin::Region,
        };
        assert_eq!(identity(&sel_excl), identity(&val_intent));

        // Across different branches (`resolve_modes`), the `Intent` `Values` lock on the exact
        // same key as the `Exclusive` `SelectionKey` lock must be demoted to StoreOnly.
        let resolved = resolve_modes(vec![val_intent, sel_excl]);
        assert!(resolved[0].exported != Exported::Claim, "duplicate intent should not stay Claim: {resolved:#?}");
        assert_eq!(resolved[1].exported, Exported::Claim);
    }
}
