//! (pass 3; Lean) A read keyed by an earlier read's field becomes a `dependent` entry: the value
//! carried by the call at a new input, pinned by a precondition `cmp (carried) eq (input i)`. The
//! carried value is one of the three forms of Lean's `dependentValue`: `fact r f`, `orderStatistic
//! (top r) (nth (const n)) (some f)`, `aggregate (top r) op (some f)` (not `sumJoined`, which Lean
//! never recognises as pinned).
//!
//! A read the field form leaves naming a read (a `keyOf`, an aggregate count, a value computed from
//! earlier reads) is carried again from its original spec: each largest value over earlier reads
//! alone (no call, slot, stored value, list or `asWritten`) that is not a field form becomes a
//! `source` entry `{input i, source v}`, pinned by `cmp (input i) eq v`. A read still naming a read
//! after that is left whole and listed. Locks keyed by reads take a dependent entry's carried input
//! below (the checker's dependent locks); what is left is counted (`fact_keyed_granules`).

use std::collections::{BTreeMap, BTreeSet};

use mithaq_ir::{
    visit::{
        walk_atom, walk_deed_case_mut, walk_items, walk_pred, walk_pred_mut, walk_query,
        walk_query_mut, walk_read_source, walk_read_source_mut, walk_val, walk_val_mut,
        walk_write_mut,
    },
    AggregateOp, Atom, BinOp, ClaimOwner, CmpOp, Deed, DeedCase, FieldId, Items, KindId,
    OptimisticCheck, OrderStatisticOp, PickOp, Pred, Premise, Query, Read, ReadId, ReadKind,
    ReadSource, Staged, Val, Visit, VisitMut, Write,
};

use super::env::{DeedEnv, STAGED_CODE};

/// What the pass did to one deed.
#[derive(Clone, Debug, Default)]
pub struct Staging {
    /// `read r: input i = <carried>` per dependent entry made.
    pub made: Vec<String>,
    /// Reads still naming an earlier read, with why.
    pub left: Vec<String>,
    /// Carried values written as their input inside inline queries.
    pub inline: usize,
}

pub fn apply(deed: &mut Deed, env: &mut DeedEnv) -> Staging {
    let mut out = Staging::default();
    // one input per carried value (a read and its field, and the op over a selection; a source)
    let mut carried_input: BTreeMap<Val, FieldId> = BTreeMap::new();
    for r in 0..deed.reads.len() {
        let spec = deed.reads[r].spec.clone();
        let mut found: Vec<Val> = Vec::new();
        let mut rewritten = spec.clone();
        let mut alloc = |c: &Val| {
            *carried_input
                .entry(c.clone())
                .or_insert_with(|| env.input_id(&format!("dependent {c:?}")))
        };
        carry_read_kind(&mut rewritten, r as u64, &mut found, false, &mut alloc);
        if names_a_read(&rewritten) {
            if !names_a_read(&spec) {
                continue;
            }
            // Carry again from the spec, the largest values over earlier reads as sources
            let mut again = spec.clone();
            let mut found2 = Vec::new();
            carry_read_kind(&mut again, r as u64, &mut found2, true, &mut alloc);
            if names_a_read(&again) {
                out.left.push(format!(
                    "read {r}: {} (after carrying {} values)",
                    shape_read_kind(&again),
                    found2.len()
                ));
                continue;
            }
            rewritten = again;
            found = found2;
        }
        if found.is_empty() {
            continue;
        }
        deed.reads[r].spec = rewritten;
        for c in found {
            let i = carried_input[&c];
            if deed.staged.iter().any(|s| s.input == i) {
                continue;
            }
            if field_form(&c, r as u64) {
                let (read, field, op) = parts(&c);
                deed.staged.push(Staged { input: i, read, field, pick: op, source: None });
                deed.premises.push(Premise {
                    holds: Pred::cmp(c.clone(), CmpOp::Eq, Val::input(i)),
                    code: STAGED_CODE,
                });
            } else {
                deed.staged.push(Staged {
                    input: i,
                    read: 0,
                    field: 0,
                    pick: None,
                    source: Some(c.clone()),
                });
                deed.premises.push(Premise {
                    holds: Pred::cmp(Val::input(i), CmpOp::Eq, c.clone()),
                    code: STAGED_CODE,
                });
            }
            out.made.push(format!("read {r}: input {i} = {}", shape_val(&c)));
        }
    }
    // Pessimistic lock granules are rendered and carried natively by `plan_claims::render`
    // (`lockplan::ir::DesignNames::carry` + `canonicalize`), which runs after `export_whole_inner`.
    // Carry the staged read values inside inline queries of writes, cases, payloads, outboxes and
    // compensatables.
    out.inline = carry_inline(deed, &super::optional_atoms(env));
    out
}

/// Every value a `dependent` entry carries, written as its carried input inside the inline queries
/// (`query` sources, `whereOp` scans) of the writes, cases, payload, outbox and compensatables.
/// Those run after every precondition, the code-8 pins included, so the value and its input are
/// equal there: the meaning is unchanged. Preconditions are left alone (the pins come after them).
/// No input or precondition is added: a value no entry carries stays as it is. A field that may be
/// absent (`optional`) is left as it is: its pin takes the guarded form (`guard_pins`), which says
/// nothing of the input where the field is absent, so the two are not equal everywhere. Returns
/// the number of values replaced.
fn carry_inline(deed: &mut Deed, optional: &super::guard::Optional) -> usize {
    let mut m: BTreeMap<Val, FieldId> = BTreeMap::new();
    for p in deed.premises.iter().filter(|p| p.code == STAGED_CODE) {
        let Pred::Cmp { l, op: CmpOp::Eq, r } = &p.holds else { continue };
        let input = |v: &Val| match v {
            Val::Atom { a: Atom::Input { field } } => Some(*field),
            _ => None,
        };
        let (c, i) = match (input(l), input(r)) {
            (Some(i), None) => (&**r, i),
            (None, Some(i)) => (&**l, i),
            _ => continue,
        };
        let absent = matches!(c, Val::Atom { a: Atom::Fact { read, field } } if optional.contains(&(*read, *field)));
        if !absent && deed.staged.iter().any(|s| s.input == i) {
            m.insert(c.clone(), i);
        }
    }
    if m.is_empty() {
        return 0;
    }

    struct QuerySubst<'a> {
        m: &'a BTreeMap<Val, FieldId>,
        n: usize,
    }
    impl VisitMut for QuerySubst<'_> {
        fn visit_val_mut(&mut self, val: &mut Val) {
            if let Val::Holds { a } = val {
                if let Some(&i) = self.m.get(&Val::Atom { a: *a }) {
                    *val = Val::Holds { a: Atom::Input { field: i } };
                    self.n += 1;
                    return;
                }
            } else if let Some(&i) = self.m.get(val) {
                *val = Val::input(i);
                self.n += 1;
                return;
            }
            walk_val_mut(self, val);
        }
        fn visit_pred_mut(&mut self, pred: &mut Pred) {
            if let Pred::Holds { a } = pred {
                if let Some(&i) = self.m.get(&Val::Atom { a: *a }) {
                    *pred = Pred::Holds { a: Atom::Input { field: i } };
                    self.n += 1;
                    return;
                }
            }
            walk_pred_mut(self, pred);
        }
    }

    struct InlineQueries<'a> {
        sub: QuerySubst<'a>,
    }
    impl VisitMut for InlineQueries<'_> {
        fn visit_read_source_mut(&mut self, source: &mut ReadSource) {
            if let ReadSource::Query { q } = source {
                self.sub.visit_query_mut(q);
                return;
            }
            walk_read_source_mut(self, source);
        }
        fn visit_write_mut(&mut self, write: &mut Write) {
            if let Write::WhereOp { query, action } = write {
                self.sub.visit_query_mut(query);
                if let mithaq_ir::WhereAction::Set { val, .. } = action {
                    self.visit_val_mut(val);
                }
                return;
            }
            walk_write_mut(self, write);
        }
    }

    let mut iq = InlineQueries { sub: QuerySubst { m: &m, n: 0 } };
    for w in &mut deed.writes {
        iq.visit_write_mut(w);
    }
    for v in &mut deed.payload {
        iq.visit_val_mut(v);
    }
    for c in &mut deed.cases {
        iq.visit_deed_case_mut(c);
    }
    for b in &mut deed.before {
        iq.visit_before_msg_mut(b);
    }
    for w in &mut deed.owed {
        iq.visit_write_mut(w);
    }
    iq.sub.n
}

/// What `design_pass` did, per deed (`deed i:..`).
#[derive(Clone, Debug, Default)]
pub struct DesignPass {
    /// ′: a read's pins added to a scan that names the read's first record by its key.
    pub pinned: Vec<String>,
    /// The presence tests hoisted into declared reads.
    pub hoisted: Vec<String>,
    /// Presence tests of a read's first row left inline (their query is not the read's).
    pub not_hoisted: Vec<String>,
    pub factored: Vec<String>,
    /// write and lock keys written as a selected row's store key, per deed.
    pub store_keys: Vec<String>,
    /// the `scans` entries written.
    pub scans: Vec<String>,
}

/// The kind a read source ranges over: a declared read's (`top`) or an inline query's base scan.
fn source_kind(src: &ReadSource, reads: &[Read]) -> Option<KindId> {
    match src {
        ReadSource::Top { read } => reads.get(*read as usize).map(|r| r.kind),
        ReadSource::Query { q } => {
            let mut cur = &**q;
            loop {
                match cur {
                    Query::Scan { kind, .. } => return Some(*kind),
                    Query::Limit { inner, .. } | Query::Filter { inner, .. } => cur = inner,
                    Query::AsWritten { .. } => return None,
                }
            }
        }
    }
}

/// (4c /) See the call in `design_pass`.
struct EachStoreKeys<'a> {
    reads: &'a [Read],
    key_fields: &'a dyn Fn(KindId) -> Option<Vec<FieldId>>,
    kept: &'a mut BTreeSet<KindId>,
    n: usize,
}

impl EachStoreKeys<'_> {
    fn body_keys(&mut self, ws: &mut [Write], item: KindId) {
        for w in ws {
            match w {
                Write::When { body, .. } => self.body_keys(body, item),
                Write::Set { key, .. }
                | Write::Fill { key, .. }
                | Write::Unset { key, .. }
                | Write::Delete { key, .. }
                | Write::Insert { key, .. } => {
                    if let Val::Atom { a: Atom::Slot { depth: 0, field } } = key {
                        if *field >= 0 && (self.key_fields)(item).as_deref() == Some(&[*field][..]) {
                            *field = -1;
                            self.n += 1;
                        } else if *field >= 0 {
                            self.kept.insert(item);
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

impl VisitMut for EachStoreKeys<'_> {
    fn visit_write_mut(&mut self, write: &mut Write) {
        if let Write::Each { items, joins, body, .. } = write {
            let row = match joins.last() {
                Some(j) => source_kind(&j.source, self.reads),
                None => match items {
                    Items::Source { s } => source_kind(s, self.reads),
                    _ => None,
                },
            };
            if let Some(item) = row {
                self.body_keys(body, item);
            }
        }
        walk_write_mut(self, write);
    }

    fn visit_read_source_mut(&mut self, source: &mut ReadSource) {
        if let ReadSource::Query { q } = source {
            // the base scan's top-level pins
            let mut cur = &mut **q;
            loop {
                match cur {
                    Query::Scan { kind, when } => {
                        let key = (self.key_fields)(*kind);
                        if let Some(w) = when {
                            self.n += packed_key_pin(w, key.as_deref());
                            let cs: Vec<&mut Pred> = match &mut **w {
                                Pred::And { ps } => ps.iter_mut().collect(),
                                other => vec![other],
                            };
                            for c in cs {
                                if let Pred::Cmp { l, op: CmpOp::Eq, r } = c {
                                    for side in [&mut **l, &mut **r] {
                                        if let Val::Atom { a: Atom::Slot { depth: 0, field } } = side {
                                            if *field >= 0 && key.as_deref() == Some(&[*field][..]) {
                                                *field = -1;
                                                self.n += 1;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        break;
                    }
                    Query::Limit { inner, .. }
                    | Query::Filter { inner, .. }
                    | Query::AsWritten { inner, .. } => cur = inner,
                }
            }
        }
        walk_read_source_mut(self, source);
    }
}

/// A scan's condition `all [s0.a == s1.x, s0.b == s1.y, ..]` pinning every field of its kind's
/// composite `#[key]` (`key`, in key order) to columns of one outer item compares the record's store key instead: `s0.-1 == (x pair y)`,
/// packed as a lookup's key is (`follow k[(x pair y)]`), the other conjuncts kept. The same record,
/// named by key, so a per-item lock by key covers it as it covers a single-field key's pin.
/// Returns 1 where it rewrote `w`.
fn packed_key_pin(w: &mut Pred, key: Option<&[FieldId]>) -> usize {
    let Some(key) = key.filter(|k| k.len() > 1) else { return 0 };
    let Pred::And { ps } = w else { return 0 };
    let slot0 = |v: &Val| match v {
        Val::Atom { a: Atom::Slot { depth: 0, field } } => Some(*field),
        _ => None,
    };
    // per key field, the conjunct pinning it and the value it is pinned to
    let mut pinned: Vec<(usize, Val)> = Vec::new();
    for f in key {
        let hit = ps.iter().enumerate().find_map(|(i, c)| {
            let Pred::Cmp { l, op: CmpOp::Eq, r } = c else { return None };
            match (slot0(l), slot0(r)) {
                (Some(g), None) if g == *f => Some((i, (**r).clone())),
                (None, Some(g)) if g == *f => Some((i, (**l).clone())),
                _ => None,
            }
        });
        match hit {
            Some(h) if !pinned.iter().any(|(i, _)| *i == h.0) => pinned.push(h),
            _ => return 0,
        }
    }
    // every part a column of one outer item (`s1.0`, `s1.1`): a key mixing in a call value
    // (`(in0 pair s1.0)`) keeps its field pins, which a group lock by that value covers
    let outer = |v: &Val| match v {
        Val::Atom { a: Atom::Slot { depth, .. } } if *depth > 0 => Some(*depth),
        _ => None,
    };
    let depths: Vec<Option<u64>> = pinned.iter().map(|(_, v)| outer(v)).collect();
    if depths[0].is_none() || depths.iter().any(|d| *d != depths[0]) {
        return 0;
    }
    let packed = pinned
        .iter()
        .map(|(_, v)| v.clone())
        .reduce(|a, b| Val::bin(BinOp::Pair, a, b))
        .expect("two parts or more");
    let pin = Pred::cmp(Val::slot(0, -1), CmpOp::Eq, packed);
    let mut rest: Vec<Pred> = vec![pin];
    rest.extend(
        ps.iter()
            .enumerate()
            .filter(|(i, _)| !pinned.iter().any(|(j, _)| j == i))
            .map(|(_, c)| c.clone()),
    );
    *w = if rest.len() == 1 { rest.pop().expect("one") } else { Pred::And { ps: rest } };
    1
}

/// In a write's key (`in_key`: inside one already) or a lock's value: every `orderStatistic` whose
/// field is its kind's single `#[key]` field reads the row's store key instead (`field: None`).
struct StoreKeys<'a> {
    reads: &'a [Read],
    key_fields: &'a dyn Fn(KindId) -> Option<Vec<FieldId>>,
    in_key: bool,
    n: usize,
}

impl VisitMut for StoreKeys<'_> {
    fn visit_val_mut(&mut self, val: &mut Val) {
        if self.in_key {
            if let Val::OrderStatistic { source, field, .. } = val {
                if let (Some(f), Some(k)) = (*field, source_kind(source, self.reads)) {
                    if (self.key_fields)(k).as_deref() == Some(&[f][..]) {
                        *field = None;
                        self.n += 1;
                    }
                }
            }
        }
        walk_val_mut(self, val);
    }

    fn visit_write_mut(&mut self, write: &mut Write) {
        match write {
            Write::Insert { key, fields, on_conflict, .. } => {
                let saved = self.in_key;
                self.in_key = true;
                self.visit_val_mut(key);
                self.in_key = saved;
                for (_, val) in fields {
                    self.visit_val_mut(val);
                }
                if let mithaq_ir::InsertConflict::Nothing { filter, .. } = on_conflict {
                    self.visit_unique_filter_mut(filter);
                }
            }
            Write::Set { key, mode, if_absent, .. } => {
                let saved = self.in_key;
                self.in_key = true;
                self.visit_val_mut(key);
                self.in_key = saved;
                match mode {
                    mithaq_ir::UpdateMode::Fixed { val, .. }
                    | mithaq_ir::UpdateMode::Live { val }
                    | mithaq_ir::UpdateMode::ValueCas { val, .. } => self.visit_val_mut(val),
                }
                if let Some(fs) = if_absent {
                    for (_, val) in fs {
                        self.visit_val_mut(val);
                    }
                }
            }
            Write::Delete { key, .. } | Write::Unset { key, .. } => {
                let saved = self.in_key;
                self.in_key = true;
                self.visit_val_mut(key);
                self.in_key = saved;
            }
            Write::Fill { key, val, .. } => {
                let saved = self.in_key;
                self.in_key = true;
                self.visit_val_mut(key);
                self.in_key = saved;
                self.visit_val_mut(val);
            }
            _ => walk_write_mut(self, write),
        }
    }
}

/// (Lean `pinsWhereHeld`) The pin of a dependent entry whose field may be absent, in the guarded
/// form: `cmp (fact r f) eq (input i)`, `f` optional in read `r`'s kind, becomes `or [not (holds
/// (fact r f)), cmp (fact r f) eq (input i)]`. The bare comparison would read the absent field's
/// default, which the checker refuses (`unguardedRead`). A pin over a field that is always present
/// keeps the bare form.
///
/// *Example.* `Part.parent_id: Option<Int>`, carried at `in1`: `require r0.1 == in1` becomes
/// `require any [not(?r0.1), r0.1 == in1]`.
///
/// The guarded pin says the field is the input only where the field is held, so the checker credits
/// no write keyed by the field itself under the lock the input names. A write keyed by the field
/// inside a guard that holds it (its case's `when`, an enclosing `when`, a precondition) is
/// therefore keyed by the input: there the two are equal, so the write is the same one.
///
/// *Example.* In the case `when: all [?r0.1, found r0, found r1]`, `set k1[r0.1].2 -= 1` becomes
/// `set k1[in1].2 -= 1`.
///
/// The deed's fallback writes (`writes`, taken where no case's condition holds) are under the guard
/// each case's negated condition gives.
///
/// *Example.* With the one case `when: any [not(?r0.1), not(found r1)]`, the fallback runs where
/// `?r0.1` holds, so its `set k1[r0.1].2 -= 1` becomes `set k1[in1].2 -= 1`.
///
/// Several cases can give together what none gives alone (`held_where_none`).
///
/// *Example.* A deed with two optional reads has the cases `all [found r1, any [not(?r0.3),
/// not(found r2)]]`, `all [?r0.3, found r1, found r2]` and `any [all [not(?r0.3), not(found r1)],
/// all [not(found r1), not(found r2)]]`. None holds only where `?r0.3`, `found r2` and `not(found
/// r1)` do, so the fallback's `set k5[r0.3].2 -= 1` becomes `set k5[in2].2 -= 1`.
///
/// Runs on an assembled design, after the passes that add pins; a second run changes nothing.
/// Returns the pins guarded.
pub fn guard_pins(design: &mut mithaq_ir::Design) -> usize {
    type Held = BTreeSet<(ReadId, FieldId)>;
    fn keys(ws: &mut [Write], held: &Held, carried: &BTreeMap<(ReadId, FieldId), FieldId>) {
        for w in ws {
            match w {
                Write::Insert { key, .. }
                | Write::Set { key, .. }
                | Write::Delete { key, .. }
                | Write::Unset { key, .. }
                | Write::Fill { key, .. } => {
                    if let Val::Atom { a: Atom::Fact { read, field } } = key {
                        if let Some(i) = carried.get(&(*read, *field)).filter(|_| held.contains(&(*read, *field))) {
                            *key = Val::input(*i);
                        }
                    }
                }
                Write::When { cond, body } => {
                    let mut h = held.clone();
                    super::guard::held_conjuncts(cond, &mut h);
                    keys(body, &h, carried);
                }
                Write::Each { cond, body, .. } => {
                    let mut h = held.clone();
                    if let Some(c) = cond {
                        super::guard::held_conjuncts(c, &mut h);
                    }
                    keys(body, &h, carried);
                }
                Write::WhereOp { .. } | Write::Message { .. } | Write::SetOneOf { .. } => {}
            }
        }
    }
    let optional: BTreeMap<KindId, Vec<FieldId>> =
        design.kinds.iter().map(|k| (k.kind, k.optional.clone())).collect();
    let mut guarded = 0;
    for deed in design.deeds.iter_mut() {
        // the field-form entries whose field may be absent, each with its carried input
        let carried: BTreeMap<(ReadId, FieldId), FieldId> = deed
            .staged
            .iter()
            .filter(|s| s.source.is_none() && s.pick.is_none())
            .filter(|s| {
                deed.reads
                    .get(s.read as usize)
                    .and_then(|r| optional.get(&r.kind))
                    .is_some_and(|o| o.contains(&s.field))
            })
            .map(|s| ((s.read, s.field), s.input))
            .collect();
        if carried.is_empty() {
            continue;
        }
        for p in deed.premises.iter_mut().filter(|p| p.code == STAGED_CODE) {
            let Pred::Cmp { l, op: CmpOp::Eq, r } = &p.holds else { continue };
            let (
                Val::Atom { a: a @ Atom::Fact { read, field } },
                Val::Atom { a: Atom::Input { field: i } },
            ) = (&**l, &**r)
            else {
                continue;
            };
            if carried.get(&(*read, *field)) != Some(i) {
                continue;
            }
            p.holds = Pred::or(vec![Pred::negate(Pred::Holds { a: *a }), p.holds.clone()]);
            guarded += 1;
        }
        let mut pre = Held::new();
        for p in &deed.premises {
            super::guard::held_conjuncts(&p.holds, &mut pre);
        }
        for c in deed.cases.iter_mut() {
            let mut h = pre.clone();
            super::guard::held_conjuncts(&c.when, &mut h);
            keys(&mut c.writes, &h, &carried);
        }
        // the fallback writes run where no case's condition holds: what each `not(when)` gives,
        // and what they give together
        let mut fallback = pre;
        for c in &deed.cases {
            negated_held_conjuncts(&c.when, &mut fallback);
        }
        held_where_none(&deed.cases.iter().map(|c| &c.when).collect::<Vec<_>>(), &mut fallback);
        keys(&mut deed.writes, &fallback, &carried);
    }
    guarded
}

/// The atoms `not(p)` asserts held: `not(not(q))` is `q`, and `not(or [a, b])` is `and [not(a),
/// not(b)]`. An `and` gives nothing: `not(and [a, b])` is `or [not(a), not(b)]`, which holds
/// neither for sure.
///
/// *Example.* The case `when: any [not(?r0.1), not(found r1)]` not holding gives `?r0.1`.
fn negated_held_conjuncts(p: &Pred, out: &mut BTreeSet<(ReadId, FieldId)>) {
    match p {
        Pred::Not { p } => super::guard::held_conjuncts(p, out),
        Pred::Or { ps } => ps.iter().for_each(|q| negated_held_conjuncts(q, out)),
        _ => {}
    }
}

/// The fields held wherever none of `whens` holds, read off the conditions' propositional form:
/// each part that is not an `and`, an `or` or a `not` is one variable, and a field is held where
/// its `holds` is true under every assignment that makes every condition false. Parts that depend
/// on each other only rule assignments out, so what every assignment gives, every state gives.
/// Nothing where no assignment makes them all false, or over 16 variables (65536 assignments).
///
/// *Example.* `all [a, any [not(h), not(b)]]`, `all [h, a, b]` and `any [all [not(h), not(a)], all
/// [not(a), not(b)]]` are all false only at `h, b, not(a)`: `h` is held.
fn held_where_none(whens: &[&Pred], out: &mut BTreeSet<(ReadId, FieldId)>) {
    fn vars<'a>(p: &'a Pred, out: &mut Vec<&'a Pred>) {
        match p {
            Pred::Not { p } => vars(p, out),
            Pred::And { ps } | Pred::Or { ps } => ps.iter().for_each(|q| vars(q, out)),
            _ if out.contains(&p) => {}
            _ => out.push(p),
        }
    }
    fn eval(p: &Pred, vs: &[&Pred], bits: u32) -> bool {
        match p {
            Pred::Not { p } => !eval(p, vs, bits),
            Pred::And { ps } => ps.iter().all(|q| eval(q, vs, bits)),
            Pred::Or { ps } => ps.iter().any(|q| eval(q, vs, bits)),
            _ => vs.iter().position(|v| *v == p).is_some_and(|i| bits >> i & 1 == 1),
        }
    }
    let mut vs = Vec::new();
    whens.iter().for_each(|w| vars(w, &mut vs));
    if vs.len() > 16 {
        return;
    }
    // the variables true in every assignment that makes every condition false
    let always = (0..1u32 << vs.len())
        .filter(|bits| whens.iter().all(|w| !eval(w, &vs, *bits)))
        .reduce(|a, b| a & b);
    for (i, v) in vs.iter().enumerate() {
        if always.is_some_and(|a| a >> i & 1 == 1) {
            super::guard::held_conjuncts(v, out);
        }
    }
}

/// Helper to run a `VisitMut` over the deed's body sections (`writes`, `payload`, `cases`,
/// `before`, `owed`) and optionally `premises`.
fn visit_deed_parts_mut<V: VisitMut>(v: &mut V, deed: &mut Deed, include_premises: bool) {
    if include_premises {
        for p in &mut deed.premises {
            v.visit_premise_mut(p);
        }
    }
    for w in &mut deed.writes {
        v.visit_write_mut(w);
    }
    for val in &mut deed.payload {
        v.visit_val_mut(val);
    }
    for c in &mut deed.cases {
        v.visit_deed_case_mut(c);
    }
    for b in &mut deed.before {
        v.visit_before_msg_mut(b);
    }
    for w in &mut deed.owed {
        v.visit_write_mut(w);
    }
}

/// Rewrites `Val::OrderStatistic` single-key-field projections into store keys (`field: None`)
/// inside `protections.pessimistic` (`ClaimOwner::Values`) and `protections.optimistic`
/// (`OptimisticCheck::LeaseCheck`) after `plan_claims::render` has populated `pessimistic`.
pub fn store_keys_on_claims(
    design: &mut mithaq_ir::Design,
    shared: &super::env::SharedIds,
) -> usize {
    let key_fields = |kind: KindId| -> Option<Vec<FieldId>> {
        let (name, _) = shared.kinds.iter().find(|(_, id)| **id == kind)?;
        let info = mithaq::inspect::kind_info(name)?;
        info.key.iter().map(|f| shared.field_id(name, f)).collect()
    };
    let mut total = 0;
    for deed in design.deeds.iter_mut() {
        let reads: Vec<Read> = deed.reads.clone();
        let mut sk = StoreKeys { reads: &reads, key_fields: &key_fields, in_key: true, n: 0 };
        for c in &mut deed.protections.pessimistic {
            if let ClaimOwner::Values { vals } = &mut c.owner {
                for v in vals {
                    sk.visit_val_mut(v);
                }
            }
        }
        for o in &mut deed.protections.optimistic {
            if let OptimisticCheck::LeaseCheck(c) = o {
                if let ClaimOwner::Values { vals } = &mut c.owner {
                    for v in vals {
                        sk.visit_val_mut(v);
                    }
                }
            }
        }
        total += sk.n;
    }
    total
}

/// On the assembled design, after every protection is chosen (so neither adds a lock or a
/// re-check):
/// - **′**: an inline scan of kind `k` that pins every key field of `k` to read `r`'s first record
///   (`orderStatistic (top r) (nth (const 0)) (some key)`), `r` a declared select of `k`, gains
///   `r`'s own top-level pins `slot0.f = <call value>` on fields `f` no deed changes (not in `k`'s
///   `raise`/`lower`/`clear`/`fill`): the key names `r`'s record, whose `f` is that value in every
///   state the deed runs on, so the scan selects the same records.
/// - **the hoist**: `found (query (filter (limit q 1) (holds (slot 0 f))))` (`expr.rs`
///   `translate_null_atom`), where `q` is exactly a declared select read `r`'s query, becomes
///   `found (top r')`, `r'` a declared read (appended; deduplicated) of `filter (limit q 1) (holds
///   (slot 0 f))`: the same selection, read from the same snapshot. Not inside a declared read, not
///   under `asWritten`, not in a `whereOp`'s scan.
pub fn design_pass(design: &mut mithaq_ir::Design, shared: &super::env::SharedIds) -> DesignPass {
    let mut out = DesignPass::default();
    let changed: BTreeMap<KindId, BTreeSet<FieldId>> = design
        .kinds
        .iter()
        .map(|k| {
            let f = k.raise.iter().chain(&k.lower).chain(&k.clear).chain(&k.fill).copied().collect();
            (k.kind, f)
        })
        .collect();
    let key_fields = |kind: KindId| -> Option<Vec<FieldId>> {
        let (name, _) = shared.kinds.iter().find(|(_, id)| **id == kind)?;
        let info = mithaq::inspect::kind_info(name)?;
        info.key.iter().map(|f| shared.field_id(name, f)).collect()
    };
    for (di, deed) in design.deeds.iter_mut().enumerate() {
        let reads: Vec<Read> = deed.reads.clone();
        let mut pinned = Vec::new();
        {
            let mut pinner = PinScans {
                reads: &reads,
                changed: &changed,
                key_fields: &key_fields,
                out: &mut pinned,
            };
            visit_deed_parts_mut(&mut pinner, deed, false);
        }
        // the hoist
        let mut new_reads: Vec<Read> = Vec::new();
        let mut hoisted = Vec::new();
        let mut not_hoisted = Vec::new();
        {
            let mut hoister = Hoister {
                reads: &reads,
                new_reads: &mut new_reads,
                done: &mut hoisted,
                left: &mut not_hoisted,
            };
            visit_deed_parts_mut(&mut hoister, deed, true);
        }
        let mut factored = {
            let mut f = FactorRowGuards(0);
            visit_deed_parts_mut(&mut f, deed, true);
            f.0
        };
        if factored > 0 {
            out.factored.push(format!("deed {di}: {factored} conditions"));
        }
        let bounded = {
            let mut g = GuardAggregates { held: BTreeSet::new(), n: 0 };
            visit_deed_parts_mut(&mut g, deed, true);
            g.n
        };
        if bounded > 0 {
            out.factored.push(format!("deed {di}: {bounded} max/min comparisons guarded"));
            factored += bounded;
        }
        // a write's or a lock's key that is a selected row's `#[key]` field is that row's store key
        // (`orderStatistic … (some k)` -> `… none`, `k` the kind's one key field)
        let w1 = {
            let mut sk = StoreKeys { reads: &reads, key_fields: &key_fields, in_key: false, n: 0 };
            for w in &mut deed.writes {
                sk.visit_write_mut(w);
            }
            for c in &mut deed.cases {
                sk.visit_deed_case_mut(c);
            }
            for b in &mut deed.before {
                sk.visit_before_msg_mut(b);
            }
            for w in &mut deed.owed {
                sk.visit_write_mut(w);
            }
            sk.in_key = true;
            for o in &mut deed.protections.optimistic {
                if let OptimisticCheck::LeaseCheck(c) = o {
                    if let ClaimOwner::Values { vals } = &mut c.owner {
                        for v in vals {
                            sk.visit_val_mut(v);
                        }
                    }
                }
            }
            sk.n
        };
        if w1 > 0 {
            out.store_keys.push(format!("deed {di}: {w1}"));
            factored += w1;
        }
        // (Lean) an `each` write keyed by its item's field that is the item kind's one `#[key]`
        // field keys by the item's store key (`slot 0 -1`); (Lean) an inline scan pinning its
        // kind's one key field compares the record's store key (`slot0.-1 = v`): the same record,
        // named by key. A field that is not the store key stays, its kind listed.
        let mut kept: BTreeSet<KindId> = BTreeSet::new();
        let sk = {
            let mut esk = EachStoreKeys {
                reads: &reads,
                key_fields: &key_fields,
                kept: &mut kept,
                n: 0,
            };
            visit_deed_parts_mut(&mut esk, deed, true);
            esk.n
        };
        if sk > 0 {
            out.store_keys
                .push(format!("deed {di}: {sk} each items / inline pins by store key"));
            factored += sk;
        }
        for k in kept {
            let n = shared
                .kinds
                .iter()
                .find(|(_, x)| **x == k)
                .map(|(n, _)| n.clone())
                .unwrap_or_default();
            out.store_keys.push(format!(
                "deed {di}: an each item keyed by a field of {n}, not its store key: kept"
            ));
        }
        if pinned.is_empty() && hoisted.is_empty() && factored == 0 {
            out.not_hoisted
                .extend(not_hoisted.into_iter().map(|s| format!("deed {di}: {s}")));
            continue;
        }
        deed.reads.extend(new_reads);
        out.pinned.extend(pinned.into_iter().map(|s| format!("deed {di}: {s}")));
        out.hoisted.extend(hoisted.into_iter().map(|s| format!("deed {di}: {s}")));
        out.not_hoisted
            .extend(not_hoisted.into_iter().map(|s| format!("deed {di}: {s}")));
    }
    for deed in design.deeds.iter_mut() {
        let targets: Vec<usize> = design
            .arenas
            .iter()
            .filter(|a| a.arena == deed.decides_in)
            .flat_map(|a| a.runs.iter())
            .filter_map(|c| match c {
                mithaq_ir::Clause::Optimistic {
                    mech:
                        mithaq_ir::OptimisticClause::PredicateCas {
                            perm,
                            target: mithaq_ir::RetestTarget::Premise { idx },
                            ..
                        },
                } if *perm == deed.permission => Some(*idx as usize),
                _ => None,
            })
            .collect();
        let follow = |p: &Pred| match p {
            Pred::Every { items: Items::List { l }, joins, body } if joins.is_empty() => match &**body {
                Pred::Follow { kind, key, when } => {
                    Some((l.clone(), *kind, key.clone(), when.clone()))
                }
                _ => None,
            },
            _ => None,
        };
        let mut entries: Vec<mithaq_ir::ScanEntry> = Vec::new();
        for (i, p) in deed.premises.iter().enumerate() {
            let Some((l, k, key, when)) = follow(&p.holds) else { continue };
            let backed = targets.contains(&i)
                || (matches!(&*when, Pred::And { ps } if ps.is_empty())
                    && targets.iter().any(|t| {
                        deed.premises
                            .get(*t)
                            .and_then(|q| follow(&q.holds))
                            .is_some_and(|(l2, k2, key2, _)| l2 == l && k2 == k && key2 == key)
                    }));
            if backed {
                entries.push(mithaq_ir::ScanEntry {
                    at: format!("/preconditions/{i}/holds/body"),
                    as_: mithaq_ir::ScanAs::Found,
                    when: None,
                });
            }
        }
        if entries.is_empty() {
            continue;
        }
        for c in deed.protections.optimistic.iter_mut() {
            if let OptimisticCheck::ReadsSnapshot { scans } = c {
                out.scans.extend(entries.iter().map(|e| e.at.clone()));
                scans.extend(entries.clone());
            }
        }
    }
    // (Lean `asWrittenNested`) the export never writes an `asWritten` inside another's query (Lean
    // would apply the prefix twice)
    for (di, deed) in design.deeds.iter().enumerate() {
        assert!(
            !as_written_nested(deed),
            "export: deed {di} has an asWritten nested in another's query"
        );
    }
    // the arenas' constraints (re-test targets copy the deeds' conditions)
    let mut arena_n = 0usize;
    {
        let mut f = FactorRowGuards(0);
        let mut g = GuardAggregates { held: BTreeSet::new(), n: 0 };
        for a in &mut design.arenas {
            f.visit_arena_mut(a);
            g.visit_arena_mut(a);
        }
        arena_n += f.0 + g.n;
    }
    if arena_n > 0 {
        out.factored.push(format!("arenas: {arena_n}"));
    }
    // the pins over fields that may be absent, guarded
    guard_pins(design);
    out
}

/// (z, f) of a (P) guard.
fn p_guard(p: &Pred) -> Option<(ReadId, FieldId)> {
    match p {
        Pred::Not { p: inner } => match &**inner {
            Pred::Every {
                items: Items::Source { s: ReadSource::Top { read } },
                joins,
                body,
            } if joins.is_empty() => match &**body {
                Pred::Not { p: holds } => match &**holds {
                    Pred::Holds { a: Atom::Slot { depth: 0, field } } if *field >= 0 => {
                        Some((*read, *field))
                    }
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        },
        _ => None,
    }
}

/// The (P) guards a predicate's truth gives (its `and` conjuncts, nested).
fn p_held(p: &Pred, g: &mut BTreeSet<(ReadId, FieldId)>) {
    if let Some(x) = p_guard(p) {
        g.insert(x);
    }
    if let Pred::And { ps } = p {
        ps.iter().for_each(|q| p_held(q, g));
    }
}

/// `max`/`min` of a field over a top read, reached through arithmetic only (not inside a call, an
/// `ite`, a fold or a query): absent where no row holds the field, and then the arithmetic is absent.
fn direct_aggs(v: &Val, out: &mut Vec<(ReadId, FieldId)>) {
    match v {
        Val::Aggregate {
            source: ReadSource::Top { read },
            op: AggregateOp::Max { field } | AggregateOp::Min { field },
            ..
        } if *field >= 0 => {
            if !out.contains(&(*read, *field)) {
                out.push((*read, *field));
            }
        }
        Val::Bin { l, r, .. } => {
            direct_aggs(l, out);
            direct_aggs(r, out);
        }
        _ => {}
    }
}

fn p_pred_inner(z: ReadId, f: FieldId) -> Pred {
    Pred::Every {
        items: Items::Source { s: ReadSource::Top { read: z } },
        joins: vec![],
        body: Box::new(Pred::Not { p: Box::new(Pred::Holds { a: Atom::Slot { depth: 0, field: f } }) }),
    }
}

fn p_pred(z: ReadId, f: FieldId) -> Pred {
    Pred::Not { p: Box::new(p_pred_inner(z, f)) }
}

struct GuardAggregates {
    held: BTreeSet<(ReadId, FieldId)>,
    n: usize,
}

impl VisitMut for GuardAggregates {
    fn visit_pred_mut(&mut self, pred: &mut Pred) {
        match pred {
            Pred::And { ps } => {
                let saved = self.held.clone();
                for q in ps.iter() {
                    p_held(q, &mut self.held);
                }
                for q in ps.iter_mut() {
                    self.visit_pred_mut(q);
                }
                self.held = saved;
            }
            Pred::CountAtLeast { n, .. } => {
                let mut aggs = Vec::new();
                direct_aggs(n, &mut aggs);
                aggs.retain(|a| !self.held.contains(a));
                if !aggs.is_empty() {
                    let me = pred.clone();
                    let ps: Vec<Pred> = aggs
                        .iter()
                        .map(|(z, f)| p_pred(*z, *f))
                        .chain([me])
                        .collect();
                    *pred = Pred::And { ps };
                    self.n += 1;
                }
            }
            Pred::Cmp { l, op, r } => {
                let mut aggs = Vec::new();
                direct_aggs(l, &mut aggs);
                direct_aggs(r, &mut aggs);
                aggs.retain(|a| !self.held.contains(a));
                if !aggs.is_empty() {
                    let ne = *op == CmpOp::Ne;
                    let me = pred.clone();
                    *pred = if ne {
                        Pred::Or {
                            ps: aggs
                                .iter()
                                .map(|(z, f)| p_pred_inner(*z, *f))
                                .chain([me])
                                .collect(),
                        }
                    } else {
                        Pred::And {
                            ps: aggs
                                .iter()
                                .map(|(z, f)| p_pred(*z, *f))
                                .chain([me])
                                .collect(),
                        }
                    };
                    self.n += 1;
                }
            }
            _ => walk_pred_mut(self, pred),
        }
    }

    fn visit_write_mut(&mut self, write: &mut Write) {
        if let Write::When { cond, body } = write {
            let saved = self.held.clone();
            let mut g2 = self.held.clone();
            p_held(cond, &mut g2);
            self.visit_pred_mut(cond);
            self.held = g2;
            for w in body {
                self.visit_write_mut(w);
            }
            self.held = saved;
            return;
        }
        walk_write_mut(self, write);
    }

    fn visit_val_mut(&mut self, val: &mut Val) {
        if let Val::Ite { cond, t, f } = val {
            let saved = self.held.clone();
            let mut g2 = self.held.clone();
            p_held(cond, &mut g2);
            self.visit_pred_mut(cond);
            self.held = g2;
            self.visit_val_mut(t);
            self.held = saved.clone();
            self.visit_val_mut(f);
            self.held = saved;
            return;
        }
        walk_val_mut(self, val);
    }

    fn visit_deed_case_mut(&mut self, kase: &mut DeedCase) {
        let saved = self.held.clone();
        let mut g2 = self.held.clone();
        p_held(&kase.when, &mut g2);
        self.visit_pred_mut(&mut kase.when);
        self.held = g2;
        for w in &mut kase.writes {
            self.visit_write_mut(w);
        }
        for val in &mut kase.payload {
            self.visit_val_mut(val);
        }
        if let Some(bs) = &mut kase.before {
            for b in bs {
                self.visit_before_msg_mut(b);
            }
        }
        if let Some(ws) = &mut kase.owed {
            for w in ws {
                self.visit_write_mut(w);
            }
        }
        self.held = saved;
    }
}

/// The top-level conjuncts of a scan's `when`.
fn conjuncts(p: Option<&Pred>) -> Vec<Pred> {
    match p {
        Some(Pred::And { ps }) => ps.clone(),
        Some(other) => vec![other.clone()],
        None => Vec::new(),
    }
}

/// `cmp (slot 0 f) eq v` (either side) as `(f, v)`.
fn slot_eq(c: &Pred) -> Option<(FieldId, Val)> {
    let Pred::Cmp { l, op: CmpOp::Eq, r } = c else { return None };
    let slot = |v: &Val| match v {
        Val::Atom { a: Atom::Slot { depth: 0, field } } => Some(*field),
        _ => None,
    };
    match (slot(l), slot(r)) {
        (Some(f), None) => Some((f, (**r).clone())),
        (None, Some(f)) => Some((f, (**l).clone())),
        _ => None,
    }
}

struct PinScans<'a> {
    reads: &'a [Read],
    changed: &'a BTreeMap<KindId, BTreeSet<FieldId>>,
    key_fields: &'a dyn Fn(KindId) -> Option<Vec<FieldId>>,
    out: &'a mut Vec<String>,
}

impl VisitMut for PinScans<'_> {
    fn visit_query_mut(&mut self, query: &mut Query) {
        if let Query::Scan { kind, when } = query {
            if let Some(add) = scan_pins(*kind, when.as_deref(), self.reads, self.changed, self.key_fields) {
                let mut ps = conjuncts(when.as_deref());
                let n = add.len();
                ps.extend(add);
                *when = Some(Box::new(Pred::And { ps }));
                self.out.push(format!("scan of kind {kind}: {n} pin(s) of its read added"));
            }
        }
        walk_query_mut(self, query);
    }
}

/// ′'s pins for one scan, if it names a declared read's first record by its whole key.
fn scan_pins(
    kind: KindId,
    when: Option<&Pred>,
    reads: &[Read],
    changed: &BTreeMap<KindId, BTreeSet<FieldId>>,
    key_fields: &dyn Fn(KindId) -> Option<Vec<FieldId>>,
) -> Option<Vec<Pred>> {
    let keys = key_fields(kind)?;
    if keys.is_empty() {
        return None;
    }
    let cs = conjuncts(when);
    let eqs: Vec<(FieldId, Val)> = cs.iter().filter_map(slot_eq).collect();
    // the one read whose first record every key field is pinned to
    let mut read = None;
    for k in &keys {
        let v = eqs.iter().find(|(f, v)| {
            f == k && matches!(v, Val::OrderStatistic { field: Some(vf), .. } if vf == k)
        }).map(|(_, v)| v)?;
        let Val::OrderStatistic {
            source: ReadSource::Top { read: r },
            op: OrderStatisticOp::Nth { index },
            ..
        } = v
        else {
            return None;
        };
        if !matches!(**index, Val::Const { n: 0 }) {
            return None;
        }
        if read.is_some_and(|x| x != *r) {
            return None;
        }
        read = Some(*r);
    }
    let r = reads.get(read? as usize)?;
    if r.kind != kind {
        return None;
    }
    let ReadKind::Select { q: Query::Scan { kind: qk, when: qwhen } } = &r.spec else {
        return None;
    };
    if *qk != kind {
        return None;
    }
    let ch = changed.get(&kind)?;
    let add: Vec<Pred> = conjuncts(qwhen.as_deref())
        .into_iter()
        .filter(|c| slot_eq(c).is_some_and(|(f, v)| !ch.contains(&f) && mithaq_ir::call_only_val(&v)))
        .filter(|c| !cs.contains(c))
        .collect();
    (!add.is_empty()).then_some(add)
}

struct Hoister<'a> {
    reads: &'a [Read],
    new_reads: &'a mut Vec<Read>,
    done: &'a mut Vec<String>,
    left: &'a mut Vec<String>,
}

impl VisitMut for Hoister<'_> {
    fn visit_query_mut(&mut self, query: &mut Query) {
        if matches!(query, Query::AsWritten { .. }) {
            return;
        }
        walk_query_mut(self, query);
    }

    fn visit_write_mut(&mut self, write: &mut Write) {
        if let Write::WhereOp { action, .. } = write {
            if let mithaq_ir::WhereAction::Set { val, .. } = action {
                self.visit_val_mut(val);
            }
            return;
        }
        walk_write_mut(self, write);
    }

    fn visit_pred_mut(&mut self, pred: &mut Pred) {
        if let Pred::Found { source } = pred {
            if let Some((q, inner)) = presence(source) {
                match self
                    .reads
                    .iter()
                    .position(|r| matches!(&r.spec, ReadKind::Select { q: rq } if rq == &inner))
                {
                    Some(r) => {
                        let read = Read {
                            kind: self.reads[r].kind,
                            spec: ReadKind::Select { q },
                            proposal: false,
                        };
                        let id = match self
                            .reads
                            .iter()
                            .chain(self.new_reads.iter())
                            .position(|x| *x == read)
                        {
                            Some(i) => i,
                            None => {
                                self.new_reads.push(read);
                                self.reads.len() + self.new_reads.len() - 1
                            }
                        };
                        *source = ReadSource::Top { read: id as ReadId };
                        self.done.push(format!("read {r}'s first row: read {id}"));
                    }
                    None => self.left.push(format!(
                        "presence test over a query that is no declared read: {}",
                        shape_query(&inner)
                    )),
                }
                return;
            }
        }
        walk_pred_mut(self, pred);
    }
}

/// `query (filter (limit q [] (const 1)) (holds (slot 0 f)))`: returns `(filter_query, q)`.
fn presence(src: &ReadSource) -> Option<(Query, Query)> {
    let ReadSource::Query { q } = src else { return None };
    let Query::Filter { inner, when } = &**q else { return None };
    let Query::Limit { inner: base, order, n } = &**inner else { return None };
    if order.is_empty()
        && matches!(**n, Val::Const { n: 1 })
        && matches!(**when, Pred::Holds { a: Atom::Slot { depth: 0, .. } })
    {
        Some(((**q).clone(), (**base).clone()))
    } else {
        None
    }
}

/// Replace, inside `spec`, every value carried from an earlier read by `input i`; `found`
/// gets each carried value (new or not, in order). With `sources`, a value over earlier reads that
/// is no field form is carried whole, its largest such value.
struct Carrier<'a> {
    r: u64,
    found: &'a mut Vec<Val>,
    sources: bool,
    alloc: &'a mut dyn FnMut(&Val) -> FieldId,
}

impl VisitMut for Carrier<'_> {
    fn visit_val_mut(&mut self, val: &mut Val) {
        let c = carried_value(val, self.r)
            .or_else(|| (self.sources && source_value(val, self.r)).then(|| val.clone()));
        if let Some(c) = c {
            let i = (self.alloc)(&c);
            if !self.found.contains(&c) {
                self.found.push(c);
            }
            *val = match val {
                Val::Holds { .. } => Val::Holds { a: Atom::Input { field: i } },
                _ => Val::input(i),
            };
            return;
        }
        walk_val_mut(self, val);
    }

    fn visit_pred_mut(&mut self, pred: &mut Pred) {
        if let Pred::Holds { a } = pred {
            if let Atom::Fact { read, .. } = *a {
                if read < self.r {
                    let c = Val::Atom { a: *a };
                    let i = (self.alloc)(&c);
                    if !self.found.contains(&c) {
                        self.found.push(c);
                    }
                    *pred = Pred::Holds { a: Atom::Input { field: i } };
                    return;
                }
            }
        }
        walk_pred_mut(self, pred);
    }
}

fn carry_read_kind(
    spec: &mut ReadKind,
    r: u64,
    found: &mut Vec<Val>,
    sources: bool,
    alloc: &mut dyn FnMut(&Val) -> FieldId,
) {
    Carrier { r, found, sources, alloc }.visit_read_kind_mut(spec);
}

/// `c` (a carried value) is one of the field forms (`carried_value`'s shapes).
fn field_form(c: &Val, r: u64) -> bool {
    carried_value(c, r).is_some()
}

/// `x` is a `Val` over earlier reads alone (Lean's `sourceReadsTheCall` / `sourceReadsLater`): it
/// names a read, every read it names is before `r`, and it reads no call input, list, slot, stored
/// value, inline query or `asWritten`.
fn source_value(x: &Val, r: u64) -> bool {
    let valid_root = matches!(
        x,
        Val::Atom { .. }
            | Val::Bin { .. }
            | Val::Ite { .. }
            | Val::Apply { .. }
            | Val::OpaqueFold { .. }
            | Val::OrderStatistic { .. }
            | Val::Aggregate { .. }
            | Val::Among { .. }
            | Val::OpaqueRead { .. }
    );
    if !valid_root || !reads_any_val(x) {
        return false;
    }
    struct Clean {
        r: u64,
        ok: bool,
    }
    impl Visit for Clean {
        fn visit_atom(&mut self, atom: &Atom) {
            if matches!(atom, Atom::Input { .. } | Atom::Slot { .. } | Atom::Old) {
                self.ok = false;
                return;
            }
            walk_atom(self, atom);
        }
        fn visit_query(&mut self, query: &Query) {
            if matches!(query, Query::AsWritten { .. }) {
                self.ok = false;
                return;
            }
            walk_query(self, query);
        }
        fn visit_read_source(&mut self, source: &ReadSource) {
            if matches!(source, ReadSource::Query { .. }) {
                self.ok = false;
                return;
            }
            walk_read_source(self, source);
        }
        fn visit_items(&mut self, items: &Items) {
            if matches!(items, Items::List { .. }) {
                self.ok = false;
                return;
            }
            walk_items(self, items);
        }
        fn visit_pred(&mut self, pred: &Pred) {
            if matches!(pred, Pred::InList { .. } | Pred::InTuple { .. }) {
                self.ok = false;
                return;
            }
            walk_pred(self, pred);
        }
        fn visit_val(&mut self, val: &Val) {
            match val {
                Val::InList { .. } | Val::ListFold { .. } | Val::Carries { .. } => {
                    self.ok = false;
                    return;
                }
                Val::OpaqueRead { inputs, list, .. } if !inputs.is_empty() || list.is_some() => {
                    self.ok = false;
                    return;
                }
                _ => {}
            }
            walk_val(self, val);
        }
        fn visit_read_id(&mut self, read: ReadId) {
            if read >= self.r {
                self.ok = false;
            }
        }
    }
    let mut c = Clean { r, ok: true };
    c.visit_val(x);
    c.ok
}

/// `x` as a carried value of an earlier read (Lean's `dependentValue`).
fn carried_value(x: &Val, r: u64) -> Option<Val> {
    match x {
        Val::Atom { a: a @ Atom::Fact { read, .. } }
        | Val::Holds { a: a @ Atom::Fact { read, .. } }
            if *read < r =>
        {
            Some(Val::Atom { a: *a })
        }
        Val::OrderStatistic {
            source: ReadSource::Top { read },
            op: OrderStatisticOp::Nth { index },
            field: Some(f),
        } if *read < r && *f >= 0 && matches!(**index, Val::Const { .. }) => Some(x.clone()),
        Val::Aggregate {
            source: ReadSource::Top { read },
            op,
            field: Some(f),
        } if *read < r && *f >= 0 && !matches!(op, AggregateOp::SumJoined { .. }) => {
            Some(x.clone())
        }
        _ => None,
    }
}

fn parts(c: &Val) -> (u64, FieldId, Option<PickOp>) {
    match c {
        Val::Atom { a: Atom::Fact { read, field } } => (*read, *field, None),
        Val::OrderStatistic { source: ReadSource::Top { read }, op, field: Some(f) } => {
            (*read, *f, Some(PickOp::Order(op.clone())))
        }
        Val::Aggregate { source: ReadSource::Top { read }, op, field: Some(f) } => {
            (*read, *f, Some(PickOp::Aggregate(op.clone())))
        }
        _ => unreachable!("parts called on non-field-form Val: {c:?}"),
    }
}

/// Lean's `keyReadsAFact` on read `r`'s spec: a by-key key not of the call alone, or a query
/// naming a read.
fn names_a_read(spec: &ReadKind) -> bool {
    match spec {
        ReadKind::ByKey { key } => !mithaq_ir::call_only_val(key),
        ReadKind::Select { q } => reads_any_query(q),
    }
}

struct HasAnyRead(bool);
impl Visit for HasAnyRead {
    fn visit_read_id(&mut self, _read: ReadId) {
        self.0 = true;
    }
}

fn reads_any_val(v: &Val) -> bool {
    let mut h = HasAnyRead(false);
    h.visit_val(v);
    h.0
}

fn reads_any_query(q: &Query) -> bool {
    let mut h = HasAnyRead(false);
    h.visit_query(q);
    h.0
}

struct ShapeCollector(Vec<String>);
impl Visit for ShapeCollector {
    fn visit_atom(&mut self, atom: &Atom) {
        match atom {
            Atom::Fact { .. } => self.0.push("fact".into()),
            Atom::KeyOf { .. } => self.0.push("keyOf".into()),
            _ => {}
        }
        walk_atom(self, atom);
    }
    fn visit_val(&mut self, val: &Val) {
        match val {
            Val::Carries { .. } => {
                self.0.push("carries".into());
                return;
            }
            Val::OpaqueRead { .. } => {
                self.0.push("opaqueRead".into());
                return;
            }
            Val::OrderStatistic { op, .. } if reads_any_val(val) => {
                let op_tag = match op {
                    OrderStatisticOp::Nth { .. } => "nth",
                };
                self.0.push(format!("orderStatistic({op_tag})"));
                return;
            }
            Val::Aggregate { op, .. } if reads_any_val(val) => {
                let op_tag = match op {
                    AggregateOp::Count => "count",
                    AggregateOp::Sum { .. } => "sum",
                    AggregateOp::Max { .. } => "max",
                    AggregateOp::Min { .. } => "min",
                    AggregateOp::SumJoined { .. } => "sumJoined",
                };
                self.0.push(format!("aggregate({op_tag})"));
                return;
            }
            Val::OpaqueFold { .. } if reads_any_val(val) => {
                self.0.push("opaqueFold()".into());
                return;
            }
            Val::Among { .. } if reads_any_val(val) => {
                self.0.push("among()".into());
                return;
            }
            Val::ListFold { .. } if reads_any_val(val) => {
                self.0.push("listFold()".into());
                return;
            }
            _ => {}
        }
        walk_val(self, val);
    }
}

fn finish_shape(mut out: Vec<String>) -> String {
    out.sort();
    out.dedup();
    out.join(",")
}

fn shape_val(v: &Val) -> String {
    let mut s = ShapeCollector(Vec::new());
    s.visit_val(v);
    finish_shape(s.0)
}

fn shape_read_kind(spec: &ReadKind) -> String {
    let mut s = ShapeCollector(Vec::new());
    s.visit_read_kind(spec);
    finish_shape(s.0)
}

fn shape_query(q: &Query) -> String {
    let mut s = ShapeCollector(Vec::new());
    s.visit_query(q);
    finish_shape(s.0)
}

fn row_guard(p: &Pred) -> bool {
    match p {
        Pred::Found { source: ReadSource::Top { .. } } => true,
        Pred::CountAtLeast { source: ReadSource::Top { .. }, n } => {
            matches!(**n, Val::Const { n } if n >= 1)
        }
        Pred::Not { .. } => p_guard(p).is_some(),
        _ => false,
    }
}

/// `or [and [g, a..], and [g, b..],..]` where `g` is a (P)/(R) guard or a `holds` in every disjunct
/// becomes `and [g, or [and [a..], and [b..],..]]`: the same predicate (a common conjunct
/// distributes over `or`), so a `when`'s body, an `ite`'s branches and a case's body see `g` among
/// their condition's conjuncts (Lean `heldBy` and `guard::held_conjuncts` read through `and`
/// only).
struct FactorRowGuards(usize);

impl VisitMut for FactorRowGuards {
    fn visit_write_mut(&mut self, write: &mut Write) {
        if let Write::When { cond, .. } = write {
            if factor_or(cond) {
                self.0 += 1;
            }
        }
        walk_write_mut(self, write);
    }
    fn visit_val_mut(&mut self, val: &mut Val) {
        if let Val::Ite { cond, .. } = val {
            if factor_or(cond) {
                self.0 += 1;
            }
        }
        walk_val_mut(self, val);
    }
    fn visit_deed_case_mut(&mut self, kase: &mut DeedCase) {
        if factor_or(&mut kase.when) {
            self.0 += 1;
        }
        walk_deed_case_mut(self, kase);
    }
}

fn factor_or(c: &mut Pred) -> bool {
    let Pred::Or { ps: ds } = c else { return false };
    if ds.len() < 2 || !ds.iter().all(|d| matches!(d, Pred::And { .. })) {
        return false;
    }
    let Pred::And { ps: first } = &ds[0] else { return false };
    let common: Vec<Pred> = first
        .iter()
        .filter(|g| {
            (row_guard(g) || matches!(g, Pred::Holds { .. }))
                && ds.iter().all(|d| matches!(d, Pred::And { ps } if ps.contains(g)))
        })
        .cloned()
        .collect();
    if common.is_empty() {
        return false;
    }
    let rest: Vec<Pred> = ds
        .iter()
        .map(|d| match d {
            Pred::And { ps } => Pred::And {
                ps: ps.iter().filter(|p| !common.contains(p)).cloned().collect(),
            },
            _ => unreachable!(),
        })
        .collect();
    let mut ps = common;
    ps.push(Pred::Or { ps: rest });
    *c = Pred::And { ps };
    true
}

/// (Lean) Some `asWritten` in `deed` has another `asWritten` inside its query.
pub fn as_written_nested(deed: &Deed) -> bool {
    as_written_nested_in(|v| v.visit_deed(deed))
}

fn as_written_nested_in(run: impl FnOnce(&mut NestedAsWritten)) -> bool {
    let mut v = NestedAsWritten { inside: false, nested: false };
    run(&mut v);
    v.nested
}

struct NestedAsWritten {
    inside: bool,
    nested: bool,
}

impl Visit for NestedAsWritten {
    fn visit_query(&mut self, query: &Query) {
        if let Query::AsWritten { inner, .. } = query {
            if self.inside {
                self.nested = true;
                return;
            }
            self.inside = true;
            self.visit_query(inner);
            self.inside = false;
            return;
        }
        walk_query(self, query);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_as_written_is_found() {
        let scan = Query::scan(1, None);
        let one = Query::AsWritten { inner: Box::new(scan.clone()), up_to: 1 };
        assert!(!as_written_nested_in(|v| v.visit_query(&one)));
        let inner_filter = Query::Filter {
            inner: Box::new(scan),
            when: Box::new(Pred::Found { source: ReadSource::Query { q: Box::new(one.clone()) } }),
        };
        let outer = Query::AsWritten { inner: Box::new(inner_filter), up_to: 2 };
        assert!(as_written_nested_in(|v| v.visit_query(&outer)));
        let direct = Query::AsWritten { inner: Box::new(one), up_to: 1 };
        assert!(as_written_nested_in(|v| v.visit_query(&direct)));
    }

    #[test]
    fn a_negated_condition_gives_what_its_disjuncts_deny() {
        let held = |read, field| Pred::Holds { a: Atom::Fact { read, field } };
        let got = |p: &Pred| {
            let mut out = Default::default();
            negated_held_conjuncts(p, &mut out);
            out.into_iter().collect::<Vec<_>>()
        };
        // not(not(?r0.1)) is ?r0.1; through `or`, every disjunct is denied
        assert_eq!(got(&Pred::negate(held(0, 1))), [(0, 1)]);
        assert_eq!(
            got(&Pred::or(vec![
                Pred::negate(held(0, 1)),
                Pred::negate(Pred::And { ps: vec![held(2, 3), held(2, 4)] })
            ])),
            [(0, 1), (2, 3), (2, 4)]
        );
        // a field the condition holds is absent in the fallback, and not(and [..]) denies no one conjunct
        assert_eq!(got(&held(0, 1)), []);
        assert_eq!(
            got(&Pred::And { ps: vec![Pred::negate(held(0, 1)), Pred::negate(held(0, 2))] }),
            []
        );
    }

    #[test]
    fn the_cases_together_give_the_fallback_its_guard() {
        let h = Pred::Holds { a: Atom::Fact { read: 0, field: 3 } };
        let found = |read| Pred::Found { source: ReadSource::Top { read } };
        let (a, b) = (found(1), found(2));
        let not = |p: &Pred| Pred::negate(p.clone());
        let and = |ps: Vec<Pred>| Pred::And { ps };
        // the three cases of a deed with two optional reads; none holds only at h, b, not(a)
        let cases = [
            and(vec![a.clone(), Pred::or(vec![not(&h), not(&b)])]),
            and(vec![h.clone(), a.clone(), b.clone()]),
            Pred::or(vec![and(vec![not(&h), not(&a)]), and(vec![not(&a), not(&b)])]),
        ];
        let got = |whens: &[&Pred]| {
            let mut out = Default::default();
            held_where_none(whens, &mut out);
            out.into_iter().collect::<Vec<_>>()
        };
        assert_eq!(got(&cases.iter().collect::<Vec<_>>()), [(0, 3)]);
        // the first and third alone already give h (and b): the second only rules `a` out
        assert_eq!(got(&[&cases[0], &cases[2]]), [(0, 3)]);
        assert_eq!(got(&[&cases[2]]), []);
        // conditions that cover every assignment leave no fallback: nothing
        assert_eq!(got(&[&h, &not(&h)]), []);
    }

    #[test]
    fn a_common_holds_is_factored() {
        let h = Pred::Holds { a: Atom::Fact { read: 0, field: 3 } };
        let a = Pred::Holds { a: Atom::Input { field: 1 } };
        let b = Pred::Found { source: ReadSource::Query { q: Box::new(Query::scan(1, None)) } };
        let mut w = Write::When {
            cond: Pred::Or {
                ps: vec![
                    Pred::And { ps: vec![h.clone(), a.clone()] },
                    Pred::And { ps: vec![b.clone(), h.clone()] },
                ],
            },
            body: vec![],
        };
        let mut f = FactorRowGuards(0);
        f.visit_write_mut(&mut w);
        assert_eq!(f.0, 1);
        let Write::When { cond, .. } = w else { panic!() };
        assert_eq!(
            cond,
            Pred::And {
                ps: vec![
                    h,
                    Pred::Or {
                        ps: vec![Pred::And { ps: vec![a] }, Pred::And { ps: vec![b] }]
                    }
                ]
            }
        );
    }

    #[test]
    fn a_common_row_guard_is_factored() {
        let p = p_pred(2, 6);
        let a = Pred::Holds { a: Atom::Input { field: 1 } };
        let b = Pred::Holds { a: Atom::Input { field: 2 } };
        let mut w = Write::When {
            cond: Pred::Or {
                ps: vec![
                    Pred::And { ps: vec![a.clone(), p.clone()] },
                    Pred::And { ps: vec![p.clone(), b.clone()] },
                ],
            },
            body: vec![],
        };
        let mut f = FactorRowGuards(0);
        f.visit_write_mut(&mut w);
        assert_eq!(f.0, 1);
        let Write::When { cond, .. } = w else { panic!() };
        assert_eq!(
            cond,
            Pred::And {
                ps: vec![
                    p,
                    Pred::Or {
                        ps: vec![Pred::And { ps: vec![a] }, Pred::And { ps: vec![b] }]
                    }
                ]
            }
        );
    }

    #[test]
    fn a_bound_reading_max_gets_its_row_guard() {
        let max = Val::Aggregate {
            source: ReadSource::Top { read: 2 },
            op: AggregateOp::Max { field: 6 },
            field: None,
        };
        let mut x = Pred::CountAtLeast {
            source: ReadSource::Top { read: 4 },
            n: Box::new(Val::bin(BinOp::Add, max, Val::constant(1))),
        };
        let orig = x.clone();
        let mut g = GuardAggregates { held: BTreeSet::new(), n: 0 };
        g.visit_pred_mut(&mut x);
        assert_eq!(g.n, 1);
        assert_eq!(x, Pred::And { ps: vec![p_pred(2, 6), orig.clone()] });
        // already guarded by a sibling conjunct: unchanged
        let mut y = Pred::And { ps: vec![p_pred(2, 6), orig] };
        let mut g2 = GuardAggregates { held: BTreeSet::new(), n: 0 };
        g2.visit_pred_mut(&mut y);
        assert_eq!(g2.n, 0);
    }
}
