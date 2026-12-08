use std::collections::{BTreeMap, BTreeSet};

use mithaq::inspect::{PathModel, W};
use mithaq_ir::{
    ClaimOwner, Deed, Design, FieldId, GroupingSpec, KindId, OptimisticCheck, Pred, Query, ReadId,
    ReadSource, Val, Write,
};

use crate::export::env::DeedEnv;
use crate::export::protect::{DeedSide, QuestionRecord};
use crate::Verdict;

/// See the call in `export_deed_into`.
pub(super) fn guard_plan_by_its_pick(deed: &mut Deed) {
    if deed.writes.is_empty() {
        return;
    }
    let picks = |w: &Write| -> BTreeSet<mithaq_ir::ReadId> {
        use mithaq_ir::{visit::walk_val, Visit};
        struct PickReads(BTreeSet<mithaq_ir::ReadId>);
        impl Visit for PickReads {
            fn visit_val(&mut self, val: &Val) {
                if let Val::OrderStatistic { source: ReadSource::Top { read }, .. } = val {
                    self.0.insert(*read);
                }
                walk_val(self, val);
            }
        }
        let mut p = PickReads(BTreeSet::new());
        p.visit_write(w);
        p.0
    };
    let mut common: Option<BTreeSet<mithaq_ir::ReadId>> = None;
    for w in &deed.writes {
        if matches!(w, Write::When { .. } | Write::Each { .. }) {
            return;
        }
        let p = picks(w);
        common = Some(match common {
            None => p,
            Some(c) => c.intersection(&p).copied().collect(),
        });
    }
    let Some(common) = common else { return };
    let [r] = common.into_iter().collect::<Vec<_>>()[..] else { return };
    let found = Pred::Found { source: ReadSource::Top { read: r } };
    if deed.premises.iter().any(|p| p.holds == found) {
        return;
    }
    let body = std::mem::take(&mut deed.writes);
    deed.writes = vec![Write::When { cond: found, body }];
}

/// Typed read-ID collector helper over IR nodes.
pub(super) struct ReadIdCollector<'a>(pub &'a mut BTreeSet<u64>);

impl mithaq_ir::Visit for ReadIdCollector<'_> {
    fn visit_read_id(&mut self, read: ReadId) {
        self.0.insert(read);
    }
}

/// The `(slot field, constant)` equality pins of a read's spec (`scan.. where slot 0.f == c`), in
/// any operand order.
fn spec_pins(spec: &mithaq_ir::ReadKind, out: &mut Vec<(FieldId, i64)>) {
    use mithaq_ir::{visit::walk_pred, Atom, CmpOp, Visit};
    struct PinCollector<'a>(&'a mut Vec<(FieldId, i64)>);
    impl Visit for PinCollector<'_> {
        fn visit_pred(&mut self, pred: &Pred) {
            if let Pred::Cmp { l, op: CmpOp::Eq, r } = pred {
                let slot = |x: &Val| match x {
                    Val::Atom { a: Atom::Slot { field, .. } } => Some(*field),
                    _ => None,
                };
                let konst = |x: &Val| match x {
                    Val::Const { n } => Some(*n),
                    _ => None,
                };
                for (sl, c) in [(slot(l), konst(r)), (slot(r), konst(l))] {
                    if let (Some(sl), Some(c)) = (sl, c) {
                        self.0.push((sl, c));
                    }
                }
            }
            walk_pred(self, pred);
        }
    }
    PinCollector(out).visit_read_kind(spec);
}

/// Read `r`, used on the current path: its pins, each tied by this path's questions to one request
/// input (`(slot field, the constant's code, the input)`) — or `None`, where it has a pin no
/// resolved variant answers, or two uses disagree. A read a premise names is never rewritten (its
/// predicate is then asserted deed-wide, where no path's tie holds); `pins_as_inputs` drops it.
pub(super) fn note_pin(env: &mut DeedEnv, r: ReadId) {
    let Some(read) = env.reads.get(r as usize) else { return };
    let mut pins = Vec::new();
    spec_pins(&read.spec, &mut pins);
    let mut tied: Vec<(FieldId, i64, FieldId)> = Vec::new();
    for (field, code) in pins {
        let mut hit: Option<FieldId> = None;
        for (txt, v) in &env.resolved {
            let Some(Val::Atom { a: mithaq_ir::Atom::Input { field: f } }) = v else { continue };
            // a lookup, not `text_id`: interning here would number every later text of the batch
            if env.shared.texts.get(txt).copied() == Some(code) {
                if hit.is_some_and(|h| h != *f) {
                    hit = None;
                    break;
                }
                hit = Some(*f);
            }
        }
        match hit {
            Some(f) => tied.push((field, code, f)),
            None => {
                env.pinned_reads.insert(r, None);
                return;
            }
        }
    }
    match env.pinned_reads.get_mut(&r) {
        Some(slot) => {
            if slot.as_ref() != Some(&tied) {
                *slot = None;
            }
        }
        None => {
            env.pinned_reads.insert(r, Some(tied));
        }
    }
}

/// A read pinned to a request input's value instead of the trace's constant: rewrite its pin
/// (`input f`) and return `(kind, field, code, input)` pairs so `apply_lock_repins` can rewrite
/// matching lock pins after `plan_claims::render`; then equal reads merge into one (the first, its
/// references kept; the others stay as unused copies, so no index moves). Sound on every path
/// using the read: its guard says `input f == <that constant>` (`note_pin`), so both predicates
/// select the same records.
pub(super) fn pins_as_inputs(deed: &mut Deed, env: &mut DeedEnv) -> Vec<(KindId, FieldId, i64, FieldId)> {
    use mithaq_ir::Visit;
    let mut repins = Vec::new();
    let pinned = std::mem::take(&mut env.pinned_reads);
    // a read a premise, a validation or a dependent entry names is used where no path's tie holds
    let mut wide = BTreeSet::new();
    {
        let mut col = ReadIdCollector(&mut wide);
        for p in &deed.premises {
            col.visit_premise(p);
        }
        for (_, v) in &deed.notes {
            col.visit_val(v);
        }
        for v in &deed.payload {
            col.visit_val(v);
        }
        for s in &deed.staged {
            col.visit_staged(s);
        }
        for b in &deed.before {
            col.visit_before_msg(b);
        }
        for w in &deed.owed {
            col.visit_write(w);
        }
    }
    let mut rewrite: Vec<(ReadId, Vec<(FieldId, i64, FieldId)>)> = Vec::new();
    for (r, ties) in pinned {
        let Some(ties) = ties.filter(|t| !t.is_empty() && !wide.contains(&r)) else { continue };
        if deed.reads.get(r as usize).is_some() {
            rewrite.push((r, ties));
        }
    }
    if rewrite.is_empty() {
        return repins;
    }
    // 1. rewrite the read pins and record the `(kind, field, code, input)` repins for post-plan locks
    for (r, ties) in &rewrite {
        let kind = deed.reads[*r as usize].kind;
        for (field, code, input) in ties {
            repin(&mut deed.reads[*r as usize].spec, *field, *code, *input);
            repins.push((kind, *field, *code, *input));
        }
    }
    let mut first: Vec<((KindId, mithaq_ir::ReadKind), ReadId)> = Vec::new();
    let mut map: BTreeMap<u64, u64> = BTreeMap::new();
    for i in 0..deed.reads.len() {
        let key = (deed.reads[i].kind, deed.reads[i].spec.clone());
        match first.iter().find(|(k, _)| *k == key) {
            Some((_, r0)) => {
                map.insert(i as u64, *r0);
            }
            None => first.push((key, i as ReadId)),
        }
    }
    if !map.is_empty() {
        renumber_reads(deed, &map);
    }
    repins
}

/// Applies the constant-to-input repins recorded by [`pins_as_inputs`] to each deed's rendered
/// pessimistic claims (after `plan_claims::render` has populated `protections.pessimistic` and
/// declared each kind's groupings on `design.kinds`).
pub(super) fn apply_lock_repins(design: &mut Design, repins_all: &[Vec<(KindId, FieldId, i64, FieldId)>]) {
    let groupings_by_kind: BTreeMap<KindId, Vec<GroupingSpec>> = design
        .kinds
        .iter()
        .map(|k| (k.kind, k.groupings.clone()))
        .collect();
    for (deed, repins) in design.deeds.iter_mut().zip(repins_all) {
        if repins.is_empty() || deed.protections.pessimistic.is_empty() {
            continue;
        }
        let mut changed = false;
        for &(kind, field, code, input) in repins {
            let groupings = groupings_by_kind.get(&kind);
            for c in deed.protections.pessimistic.iter_mut() {
                if c.kind != kind {
                    continue;
                }
                let spec = groupings.and_then(|g| g.get(c.grouping as usize));
                if !matches!(spec, Some(GroupingSpec::ByFields { fields, by_fn: None }) if fields.as_slice() == [field]) {
                    continue;
                }
                if let ClaimOwner::Values { vals } = &mut c.owner {
                    for v in vals.iter_mut() {
                        if *v == Val::constant(code) {
                            *v = Val::input(input);
                            changed = true;
                        }
                    }
                }
            }
        }
        if changed {
            // a lock the rewrite made equal to another is one claim (the store takes one name)
            let mut seen = BTreeSet::new();
            deed.protections.pessimistic.retain(|c| seen.insert(c.clone()));
        }
    }
}

/// `Cmp { slot depth 0 field, Eq, const code }` -> `Cmp { slot depth 0 field, Eq, input }`.
fn repin(spec: &mut mithaq_ir::ReadKind, field: FieldId, code: i64, input: FieldId) {
    use mithaq_ir::{visit::walk_pred_mut, Atom, CmpOp, VisitMut};
    struct Repinner {
        field: FieldId,
        code: i64,
        input: FieldId,
    }
    impl VisitMut for Repinner {
        fn visit_pred_mut(&mut self, pred: &mut Pred) {
            if let Pred::Cmp { l, op: CmpOp::Eq, r } = pred {
                let is_slot = |x: &Val| {
                    matches!(x, Val::Atom { a: Atom::Slot { depth: 0, field } } if *field == self.field)
                };
                let is_const = |x: &Val| matches!(x, Val::Const { n } if *n == self.code);
                if is_slot(l) && is_const(r) {
                    **r = Val::input(self.input);
                    return;
                }
                if is_const(l) && is_slot(r) {
                    **l = Val::input(self.input);
                    return;
                }
            }
            walk_pred_mut(self, pred);
        }
    }
    Repinner { field, code, input }.visit_read_kind_mut(spec);
}

/// Every `ReadId` `n` in `deed` becomes `map[n]`.
fn renumber_reads(deed: &mut Deed, map: &BTreeMap<u64, u64>) {
    use mithaq_ir::VisitMut;
    struct Renumberer<'a>(&'a BTreeMap<u64, u64>);
    impl VisitMut for Renumberer<'_> {
        fn visit_read_id_mut(&mut self, read: &mut ReadId) {
            if let Some(&to) = self.0.get(read) {
                *read = to;
            }
        }
    }
    Renumberer(map).visit_deed_mut(deed);
}

/// Substitutes every sub-`Val` equal to `from` with `to` (top-down).
struct ValReplacer<'a> {
    from: &'a Val,
    to: &'a Val,
}

impl mithaq_ir::VisitMut for ValReplacer<'_> {
    fn visit_val_mut(&mut self, val: &mut Val) {
        if val == self.from {
            *val = self.to.clone();
            return;
        }
        mithaq_ir::visit::walk_val_mut(self, val);
    }
}

pub(super) fn pins_as_equal_inputs(deed: &mut Deed) {
    use mithaq_ir::VisitMut;
    // fact -> input
    let mut fact_is: Vec<(Val, Val)> = Vec::new();
    for p in &deed.premises {
        if let Pred::Cmp { l, op: mithaq_ir::CmpOp::Eq, r } = &p.holds {
            for (a, b) in [(&**l, &**r), (&**r, &**l)] {
                if matches!(a, Val::Atom { a: mithaq_ir::Atom::Fact { .. } }) && matches!(b, Val::Atom { a: mithaq_ir::Atom::Input { .. } }) {
                    fact_is.push((a.clone(), b.clone()));
                }
            }
        }
    }
    let norm = |v: &Val| -> Val {
        let mut out = v.clone();
        for (f, i) in &fact_is {
            ValReplacer { from: f, to: i }.visit_val_mut(&mut out);
        }
        out
    };
    // normalized expression -> input
    let mut subst: Vec<(Val, Val)> = Vec::new();
    for p in &deed.premises {
        if let Pred::Cmp { l, op: mithaq_ir::CmpOp::Eq, r } = &p.holds {
            for (a, b) in [(&**l, &**r), (&**r, &**l)] {
                if matches!(a, Val::Atom { a: mithaq_ir::Atom::Input { .. } }) && !matches!(b, Val::Atom { .. } | Val::Const { .. }) {
                    subst.push((norm(b), a.clone()));
                }
            }
        }
    }
    if subst.is_empty() {
        return;
    }
    for r in deed.reads.iter_mut() {
        let mithaq_ir::ReadKind::Select { .. } = &r.spec else { continue };
        for (e, i) in &subst {
            ValReplacer { from: e, to: i }.visit_read_kind_mut(&mut r.spec);
        }
    }
}

/// Each set read the trace derives (`derive_set_reads`) that is a `select` over a bare `scan`,
/// written `{"at": "/reads/<z>/spec/q", "as": "set"}`; returns those written, with their class.
pub(super) fn declared_set_reads(deed: &mut Deed, derived: &[(u64, &'static str)]) -> Vec<(u64, String)> {
    let mut entries = Vec::new();
    let mut written: Vec<(u64, String)> = Vec::new();
    for &(z, class) in derived {
        let Some(r) = deed.reads.get(z as usize) else { continue };
        if !matches!(&r.spec, mithaq_ir::ReadKind::Select { q: Query::Scan { .. } }) {
            continue;
        }
        entries.push(mithaq_ir::ScanEntry { at: format!("/reads/{z}/spec/q"), as_: mithaq_ir::ScanAs::Set, when: None });
        written.push((z, class.to_string()));
    }
    if entries.is_empty() {
        return written;
    }
    let opt = &mut deed.protections.optimistic;
    match opt.iter_mut().find_map(|o| match o {
        OptimisticCheck::ReadsSnapshot { scans } => Some(scans),
        _ => None,
    }) {
        Some(scans) => {
            for e in entries {
                if !scans.contains(&e) {
                    scans.push(e);
                }
            }
        }
        None => opt.push(OptimisticCheck::ReadsSnapshot { scans: entries }),
    }
    written
}


/// The reads a deed's landing re-checks as a set, from the trace: every selection a guarded
/// question of the landing compares record by record — a fold's rows (`AggOp::Records`, a
/// `Scope::Opaque` question's leaf: `sql.rs` `rows_as_read`) and the records an `each` ranges over
/// (`AggOp::Keys` equal to the list as read: `sql.rs` `atom` → `keys_as_read`, which the opaque
/// branch does not take) — plus every bare scan of the same kind whose predicate is a refinement of
/// one of those (every conjunct of the pinned scan appears in it): the check holds the pinned
/// scan's records exactly as read, so a filtered subset of them is held too, over the key and every
/// field a writer can change.
///
/// Only what the store really compares: a numeric aggregate (`sum(points)`, `AggOp::Sum`) re-checks
/// the value it answered, not the scan's records; a `Safe` question is not re-checked at all; a
/// question across an arena or under an accepted gap is skipped by the landing. Each entry is
/// `(read, class)`, the class naming the form the store's comparison takes (`rows`: the whole
/// records; `changeable`: the key and the changeable fields).
pub(super) fn derive_set_reads(env: &DeedEnv, done: &[(&PathModel, &Vec<W>)], per_path_qs: &[Vec<QuestionRecord>], deed: &Deed) -> Vec<(u64, &'static str)> {
    // the same selection: `mithaq`'s own signature (the selection's own record at depth 0, constants
    // folded, no site)
    fn sel_sig(s: &mithaq::inspect::SelRef) -> String {
        mithaq::inspect::sel_sig(s)
    }
    // one conjunct's signature: a one-conjunct selection of the same kind at the same depth
    fn lit_sig(kind: &str, depth: u32, l: &mithaq::inspect::Lit) -> String {
        mithaq::inspect::sel_sig(&mithaq::inspect::SelRef { kind: kind.to_string(), depth, site: String::new(), pred: vec![vec![l.clone()]], order: vec![], limit: None, within: None, lock_by: vec![] })
    }
    // 1. the selections a guarded question of the landing compares as a set: a fold's rows (a
    //    `Scope::Opaque` leaf, `sql.rs` `rows_as_read`) or the records an `each` ranges over (an
    //    `AggOp::Keys` equal to the list as read, `sql.rs` `atom` -> `keys_as_read`, which the
    //    opaque branch does not take). A deed-level `set` entry claims the re-check on **every**
    //    landing, so a selection counts only where every done path that reads it asks it: a
    //    question of one branch (`value of ...` copied from a set on the paths that craft a name, a
    //    written list on some case) over a selection every path reads pins nothing deed-wide, while
    //    a selection read only on the paths that ask it (one loop pass's records, read where that
    //    pass runs) is re-checked wherever it is read.
    let mut pinned: Vec<(mithaq::inspect::SelRef, &'static str, BTreeSet<usize>)> = Vec::new();
    for (pi, recs) in per_path_qs.iter().enumerate() {
        for q in recs {
            let Verdict::Guard { scope, .. } = &q.verdict else { continue };
            if q.across_gap || q.partial_gap || q.answer != 0 {
                continue;
            }
            // (`source: the list <name> written`, mithaq `world.rs` `Source for List`) the compared value
            // is the list the deed computed and will write, not the rows a read returned: no pin
            if q.label.starts_with(mithaq::inspect::SOURCE) && q.label.ends_with(" written") {
                continue;
            }
            let opaque = matches!(scope, crate::Scope::Opaque);
            let keys_atom = matches!(
                &q.atom,
                mithaq::inspect::Atom::Cmp { l: mithaq::inspect::Expr::Agg { op: mithaq::inspect::AggOp::Keys, .. }, op: mithaq::inspect::CmpOp::Eq, .. }
            );
            for (sel, class) in q
                .atom
                .exprs()
                .into_iter()
                .flat_map(|e| {
                    let mut leaves = Vec::new();
                    e.leaves(&mut leaves);
                    leaves
                })
                .filter_map(|l| match l {
                    mithaq::inspect::Expr::Agg { sel, op, .. } => match op {
                        mithaq::inspect::AggOp::Records if opaque => Some((&**sel, "rows")),
                        mithaq::inspect::AggOp::Keys if keys_atom && !opaque => Some((&**sel, "changeable")),
                        _ => None,
                    },
                    _ => None,
                })
                .collect::<Vec<_>>()
            {
                // a bare scan of the kind only: an ordered or limited selection's rows are its first
                // n (`records_of`), not the kind's records a top read's set entry names
                if sel.limit.is_some() || sel.within.is_some() {
                    continue;
                }
                let sig = sel_sig(sel);
                match pinned.iter_mut().find(|(s, _, _)| sel_sig(s) == sig) {
                    Some((_, _, paths)) => {
                        paths.insert(pi);
                    }
                    None => pinned.push((sel.clone(), class, [pi].into_iter().collect())),
                }
            }
        }
    }
    // the done paths that read a selection of this signature
    let reading = |sig: &str| -> BTreeSet<usize> {
        done.iter().enumerate().filter(|(_, (p, _))| p.reads.iter().any(|r| matches!(r, mithaq::inspect::ReadRef::Sel(s) if sel_sig(s) == sig))).map(|(pi, _)| pi).collect()
    };
    pinned.retain(|(s, _, paths)| reading(&sel_sig(s)).is_subset(paths));
    // 2. each top read: the pinned selection itself, or a bare scan of the same kind its predicate
    //    refines (one conjunction each, the pinned scan's conjuncts all present)
    let refines = |s: &mithaq::inspect::SelRef, r: &mithaq::inspect::SelRef| -> bool {
        s.kind == r.kind
            && s.pred.len() == 1
            && r.pred.len() == 1
            && s.pred[0].iter().all(|l| {
                let sig = lit_sig(&s.kind, s.depth, l);
                r.pred[0].iter().any(|m| lit_sig(&r.kind, r.depth, m) == sig)
            })
    };
    let mut out: Vec<(u64, &'static str)> = Vec::new();
    for (z, r) in deed.reads.iter().enumerate() {
        if !matches!(&r.spec, mithaq_ir::ReadKind::Select { q: Query::Scan { .. } }) {
            continue;
        }
        let Some(sel) = env.read_meta.get(z).and_then(|m| m.sel.as_ref()) else { continue };
        let class = pinned
            .iter()
            .find(|(s, _, _)| sel_sig(s) == sel_sig(sel))
            .or_else(|| pinned.iter().find(|(s, _, _)| refines(s, sel)))
            .map(|(_, c, _)| *c);
        if let Some(c) = class {
            out.push((z as u64, c));
        }
    }
    out
}

/// (item 3, Lean diag-next4b) A top-level `when c [each.., each..]` whose body is `each`es with no
/// condition of their own is written as those `each`es with `c` as their `cond`. The same writes:
/// `c` names no bound record (no `slot`: it reads only inputs, facts and top reads, the pre-state),
/// so it is the same for every item and an `each` under a false `c` writes nothing either way. A
/// `when` with anything else in its body, a `c` naming a slot, a `when` a precondition validation
/// targets, or any write of a deed reading `asWritten` (writes counted by place) is left; later
/// validations' write paths and placed `selected` locks follow the shift. The deed's top writes
/// only.
pub(super) fn eaches_carry_their_when(deed: &mut Deed, side: &mut DeedSide) {
    // a read `asWritten` counts writes by their place: left as it is
    {
        use mithaq_ir::{visit::walk_query, Visit};
        struct HasAsWritten(bool);
        impl Visit for HasAsWritten {
            fn visit_query(&mut self, query: &Query) {
                if matches!(query, Query::AsWritten { .. }) {
                    self.0 = true;
                    return;
                }
                walk_query(self, query);
            }
        }
        let mut h = HasAsWritten(false);
        h.visit_deed(deed);
        if h.0 {
            return;
        }
    }
    use mithaq_ir::{Clause, OptimisticClause, RetestTarget};
    let perm = deed.permission;
    // the top writes a precondition validation names (`RetestTarget::Write`, deed-level): kept as `when`s
    let targeted = |side: &DeedSide, i: usize| {
        side.arena_required.values().chain(side.arena_runs.values()).flatten().any(|c| {
            matches!(c, Clause::Optimistic { mech: OptimisticClause::PredicateCas { perm: p, target: RetestTarget::Write { kase: None, write_path }, .. } } if *p == perm && write_path.first() == Some(&(i as u64)))
        })
    };
    let slotless = |c: &Pred| {
        use mithaq_ir::{visit::walk_atom, Atom, Visit};
        struct HasSlot(bool);
        impl Visit for HasSlot {
            fn visit_atom(&mut self, atom: &Atom) {
                if matches!(atom, Atom::Slot { .. }) {
                    self.0 = true;
                }
                walk_atom(self, atom);
            }
        }
        let mut h = HasSlot(false);
        h.visit_pred(c);
        !h.0
    };
    let mut i = 0usize;
    while i < deed.writes.len() {
        let n = match &deed.writes[i] {
            Write::When { cond, body } if !body.is_empty() && body.iter().all(|b| matches!(b, Write::Each { cond: None, .. })) && slotless(cond) && !targeted(side, i) => body.len(),
            _ => {
                i += 1;
                continue;
            }
        };
        let Write::When { cond, body } = deed.writes.remove(i) else { unreachable!() };
        for (k, b) in body.into_iter().enumerate() {
            let Write::Each { items, joins, body, .. } = b else { unreachable!() };
            deed.writes.insert(i + k, Write::Each { items, joins, cond: Some(cond.clone()), body });
        }
        // later top writes move by n - 1: their validations' paths follow (`plan_claims::render`
        // runs later against the final `deed.writes`, so `Selected` claims already see final indices)
        for c in side.arena_required.values_mut().chain(side.arena_runs.values_mut()).flatten() {
            if let Clause::Optimistic { mech: OptimisticClause::PredicateCas { perm: p, target: RetestTarget::Write { kase: None, write_path }, .. } } = c {
                if *p == perm && write_path.first().is_some_and(|f| *f as usize > i) {
                    write_path[0] += n as u64 - 1;
                }
            }
        }
        i += n;
    }
}

/// A read some `readSetValidation` entry names is left as it is (an entry names a bare scan).
pub(super) fn opaque_tests_as_filters(deed: &mut Deed) {
    let named: BTreeSet<String> = deed.protections.optimistic.iter().flat_map(|o| match o {
        OptimisticCheck::ReadsSnapshot { scans } => scans.iter().map(|e| e.at.clone()).collect::<Vec<_>>(),
        _ => vec![],
    }).collect();
    for (z, r) in deed.reads.iter_mut().enumerate() {
        if named.iter().any(|a| a.starts_with(&format!("/reads/{z}/"))) {
            continue;
        }
        if let mithaq_ir::ReadKind::Select { q } = &mut r.spec {
            split_opaque(q);
        }
    }
}

/// Whether a value is an opaque test: a call with non-call-only arguments.
fn opaque_v(v: &Val) -> bool {
    match v {
        Val::Apply { args, .. } => !args.iter().all(mithaq_ir::call_only_val),
        Val::Bin { l, r, .. } => opaque_v(l) || opaque_v(r),
        _ => false,
    }
}

fn opaque_test(p: &Pred) -> bool {
    matches!(p, Pred::Cmp { l, r, .. } if opaque_v(l) || opaque_v(r))
}

/// The arms of a condition (an `or` of `and`s, or one `and`), each a list of conjuncts.
fn test_arms(p: &Pred) -> Vec<&Vec<Pred>> {
    match p {
        Pred::Or { ps } => ps.iter().map(|a| match a { Pred::And { ps } => Some(ps), _ => None }).collect::<Option<Vec<_>>>().unwrap_or_default(),
        Pred::And { ps } => vec![ps],
        _ => vec![],
    }
}

pub(super) fn split_opaque(q: &mut Query) {
    match q {
        Query::Limit { inner, .. } | Query::Filter { inner, .. } | Query::AsWritten { inner, .. } => split_opaque(inner),
        Query::Scan { kind, when: Some(w) } => {
            let a = test_arms(w);
            let Some(first) = a.first() else { return };
            let common: Vec<Pred> = first.iter().filter(|c| opaque_test(c) && a.iter().all(|arm| arm.contains(c))).cloned().collect();
            if common.is_empty() {
                return;
            }
            let strip = |ps: &[Pred]| -> Vec<Pred> { ps.iter().filter(|c| !common.contains(c)).cloned().collect() };
            let kept = match &**w {
                Pred::Or { ps } => Pred::Or { ps: ps.iter().map(|arm| match arm { Pred::And { ps } => Pred::And { ps: strip(ps) }, x => x.clone() }).collect() },
                Pred::And { ps } => Pred::And { ps: strip(ps) },
                x => x.clone(),
            };
            let test = if common.len() == 1 { common[0].clone() } else { Pred::And { ps: common } };
            let scan = Query::Scan { kind: *kind, when: Some(Box::new(kept)) };
            *q = Query::Filter { inner: Box::new(scan), when: Box::new(test) };
        }
        Query::Scan { .. } => {}
    }
}

/// A key of several fields is written paired, `((k1 pair k2) pair k3)` in the kind's key order. Where
/// every part is the same pick's key field, in key order (`nth0(r10).f0,.f1,.f2`: delivery's
/// deletes, whole_tpcc's), the paired value is the pick's key itself: written `orderStatistic (top
/// r) nth k` with no field (the pick's key), so the write's key is the selection's record and the
/// selection's pins are its group's.
pub(super) fn packed_keys_as_picks(env: &DeedEnv, deed: &mut Deed) {
    use mithaq_ir::{visit::walk_val_mut, BinOp, VisitMut};

    fn parts(v: &Val) -> Vec<&Val> {
        if let Val::Bin { op: BinOp::Pair, l, r } = v {
            let mut p = parts(l);
            p.push(r);
            return p;
        }
        vec![v]
    }
    let key_fields = |r: u64| -> Option<Vec<FieldId>> {
        let read = env.reads.get(r as usize)?;
        let (name, _) = env.shared.kinds.iter().find(|(_, k)| **k == read.kind)?;
        let info = mithaq::inspect::kind_info(name)?;
        info.key.iter().map(|k| info.fields.iter().position(|(f, _)| f == k).map(|p| p as FieldId)).collect()
    };
    struct Unpacker<'a> {
        key_fields: &'a dyn Fn(u64) -> Option<Vec<FieldId>>,
    }
    impl VisitMut for Unpacker<'_> {
        fn visit_val_mut(&mut self, val: &mut Val) {
            let replacement = {
                let ps = parts(val);
                if ps.len() >= 2 {
                    if let Val::OrderStatistic { source: src0 @ ReadSource::Top { read }, op: op0, field: Some(_) } = ps[0] {
                        let fields: Option<Vec<FieldId>> = ps.iter().map(|p| match p {
                            Val::OrderStatistic { source, op, field: Some(f) } if source == src0 && op == op0 => Some(*f),
                            _ => None,
                        }).collect();
                        fields.and_then(|fs| {
                            (self.key_fields)(*read)
                                .filter(|k| k == &fs)
                                .map(|_| Val::OrderStatistic { source: src0.clone(), op: op0.clone(), field: None })
                        })
                    } else {
                        None
                    }
                } else {
                    None
                }
            };
            if let Some(new_val) = replacement {
                *val = new_val;
                return;
            }
            walk_val_mut(self, val);
        }
    }
    let mut unpacker = Unpacker { key_fields: &key_fields };
    for ws in std::iter::once(&mut deed.writes).chain(deed.cases.iter_mut().map(|c| &mut c.writes)) {
        for w in ws.iter_mut() {
            unpacker.visit_write_mut(w);
        }
    }
}

/// An answer field that reads nothing (a constant, an enum's variant, an input) is its own slot:
/// two such fields with the same value are two answers, not one read noted twice.
pub(crate) fn answer_reads_nothing(v: &Val) -> bool {
    matches!(v, Val::Const { .. } | Val::Atom { a: mithaq_ir::Atom::Input { .. } })
}

/// (item 1) `restate_payload` for a whole design: each entry names a deed, the declaration's index
/// in the whole `design.payload` and the branch (a case, or the deed's own plan) it restates.
pub(super) fn restate_payload_for(design: &mut Design, entries: &[(usize, usize, usize)]) {
    for &(d, i, b) in entries {
        let (Some(deed), Some(decl)) = (design.deeds.get(d), design.payload.get(i)) else { continue };
        let given = deed.cases.get(b).map(|c| &c.payload).unwrap_or(&deed.payload);
        let Some(v) = given.get(decl.field as usize).cloned() else { continue };
        if let Some(decl) = design.payload.get_mut(i) {
            decl.value = v;
        }
    }
}

/// A deed's upsert (`set.. ifAbsent`) at the store key of a record it reads by that
/// whole key (a scan pinning each key field to the insert's value) under an exclusive lock of its
/// own on that group: the landing's `INSERT.. ON CONFLICT (<key>) DO UPDATE` sets the record the
/// read found, else inserts it, and the lock keeps the read's finding to the landing.
pub(super) fn split_upserts(env: &DeedEnv, deed: &mut Deed, deed_plan: Option<&crate::lockplan::DeedLockPlan>) {
    let name_of = |k: KindId| env.shared.kinds.iter().find(|(_, &id)| id == k).map(|(n, _)| n.clone());
    let reads = deed.reads.clone();
    let split = |w: &Write| -> Option<Write> {
        let Write::Set { kind, key, field, mode, if_absent: Some(fs) } = w else { return None };
        let kname = name_of(*kind)?;
        let info = mithaq::inspect::kind_info(&kname)?;
        let kf: BTreeSet<FieldId> = info.key.iter().map(|f| env.shared.field_id(&kname, f)).collect::<Option<_>>()?;
        let val_of = |f: FieldId| fs.iter().find(|(g, _)| *g == f).map(|(_, v)| v);
        let pins = |p: &Pred| -> Option<BTreeSet<FieldId>> {
            let ps: Vec<&Pred> = match p { Pred::And { ps } => ps.iter().collect(), p => vec![p] };
            ps.iter().map(|q| match q {
                Pred::Cmp { l, op: mithaq_ir::CmpOp::Eq, r } => match l.as_ref() {
                    Val::Atom { a: mithaq_ir::Atom::Slot { depth: 0, field } } if val_of(*field) == Some(r.as_ref()) => Some(*field),
                    _ => None,
                },
                _ => None,
            }).collect()
        };
        let r = reads.iter().position(|rd| rd.kind == *kind && matches!(&rd.spec, mithaq_ir::ReadKind::Select { q: Query::Scan { when: Some(p), .. } } if pins(p).as_ref() == Some(&kf)))?;
        let key_set: BTreeSet<&str> = info.key.iter().copied().collect();
        let locked = deed_plan.is_some_and(|plan| {
            plan.locks.iter().any(|l| {
                l.kind == kname
                    && l.mode == crate::lockplan::LockMode::Exclusive
                    && l.exported == crate::lockplan::Exported::Claim
                    && matches!(
                        &l.granularity,
                        crate::lockplan::Granularity::Fields { cols, call: None }
                            if cols.len() == key_set.len() && cols.iter().all(|c| key_set.contains(c.as_str()))
                    )
            })
        });
        if !locked {
            return None;
        }
        let found = Pred::Found { source: ReadSource::Top { read: r as mithaq_ir::ReadId } };
        Some(Write::When { cond: Pred::And { ps: vec![] }, body: vec![
            Write::When { cond: found.clone(), body: vec![Write::Set { kind: *kind, key: Val::Atom { a: mithaq_ir::Atom::KeyOf { read: r as mithaq_ir::ReadId } }, field: *field, mode: mode.clone(), if_absent: None }] },
            Write::When { cond: Pred::Not { p: Box::new(found) }, body: vec![Write::Insert { kind: *kind, key: key.clone(), fields: fs.clone(), on_conflict: mithaq_ir::InsertConflict::Refuse }] },
        ] })
    };
    for ws in std::iter::once(&mut deed.writes).chain(deed.cases.iter_mut().map(|c| &mut c.writes)) {
        for w in ws.iter_mut() {
            if let Some(n) = split(w) {
                *w = n;
            }
        }
    }
}
