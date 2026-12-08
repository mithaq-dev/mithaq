//! A comparison already guarded by its context (an enclosing `and` or `or`, a precondition, its
//! case's own `when`) is left as it is. Only read atoms (`fact`) of a field the kind declares
//! `Option` are guarded; a comparison of two such fields, a field under `min`/`max`, and values
//! written (an insert's field, a set's value) are not rewritten: they are counted and reported
//! (`left`).

use std::collections::BTreeSet;

use mithaq_ir::{Atom, BinOp, CmpOp, Deed, FieldId, Pred, ReadId, Val, Write};

/// The (read, field) atoms whose field may be absent.
pub type Optional = BTreeSet<(ReadId, FieldId)>;
type G = BTreeSet<(ReadId, FieldId)>;

/// The optional field ids of each kind: the `optional` an atom of a `slot` bound to that kind's
/// record may be absent in (the kind side of `Optional`).
pub type KindOpt = std::collections::BTreeMap<mithaq_ir::KindId, BTreeSet<FieldId>>;


/// (Lean `firstRowAtom`) The first row's field of a top read, `orderStatistic (top z) (nth (const
/// 0)) (some f)`, reads exactly what `fact z f` reads: it is guarded by `holds(fact z f)` as that
/// atom is.
pub fn first_row(v: &Val) -> Option<(ReadId, FieldId)> {
    match v {
        Val::OrderStatistic { source: mithaq_ir::ReadSource::Top { read }, op: mithaq_ir::OrderStatisticOp::Nth { index }, field: Some(f) }
            if matches!(**index, Val::Const { n: 0 }) =>
        {
            Some((*read, *f))
        }
        _ => None,
    }
}

/// The optional `fact` atoms a value reads where an absent one makes it absent (not under `min`
/// or `max`, `holds`, an `ite`'s condition or a hatch); `under_minmax` set where one is under them.
fn value_atoms(v: &Val, opt: &Optional, out: &mut Vec<(ReadId, FieldId)>, under_minmax: &mut bool) {
    match v {
        Val::Atom { a: Atom::Fact { read, field } } if opt.contains(&(*read, *field)) => out.push((*read, *field)),
        v if first_row(v).is_some_and(|a| opt.contains(&a)) => out.push(first_row(v).unwrap()),
        Val::Bin { op, l, r } => {
            let mut inner = Vec::new();
            value_atoms(l, opt, &mut inner, under_minmax);
            value_atoms(r, opt, &mut inner, under_minmax);
            if matches!(op, BinOp::Min | BinOp::Max) && !inner.is_empty() {
                *under_minmax = true;
                // still an atom the comparison reads: guarded, in the `and` form only (below)
                {
                    out.extend(inner);
                }
            } else {
                out.extend(inner);
            }
        }
        _ => {}
    }
}

fn mentions_input(v: &Val) -> bool {
    match v {
        Val::Atom { a: Atom::Input { .. } } => true,
        Val::Bin { l, r, .. } => mentions_input(l) || mentions_input(r),
        _ => false,
    }
}

fn holds(a: (ReadId, FieldId)) -> Pred {
    Pred::Holds { a: Atom::Fact { read: a.0, field: a.1 } }
}

/// The atoms `p` asserts held among its conjuncts (through nested `and`).
pub(super) fn held_conjuncts(p: &Pred, out: &mut G) {
    match p {
        Pred::Holds { a: Atom::Fact { read, field } } => {
            out.insert((*read, *field));
        }
        Pred::And { ps } => ps.iter().for_each(|q| held_conjuncts(q, out)),
        _ => {}
    }
}

/// The atoms `p` asserts absent among its disjuncts (through nested `or`).
fn absent_disjuncts(p: &Pred, out: &mut G) {
    match p {
        Pred::Not { p } => {
            if let Pred::Holds { a: Atom::Fact { read, field } } = &**p {
                out.insert((*read, *field));
            }
        }
        Pred::Or { ps } => ps.iter().for_each(|q| absent_disjuncts(q, out)),
        _ => {}
    }
}

pub struct Guard<'a> {
    pub opt: &'a Optional,
    /// the optional fields of each kind, for the `slot` atoms a read's own scan names
    pub kinds: &'a KindOpt,
    /// comparisons guarded here
    pub guarded: usize,
    /// sites not rewritten, named
    pub left: Vec<String>,
}

impl Guard<'_> {
    pub fn pred(&mut self, p: &mut Pred, g: &G) {
        match p {
            Pred::Cmp { l, op, r } => {
                self.val(l, g);
                self.val(r, g);
                let mut la = Vec::new();
                let mut ra = Vec::new();
                let mut mm = false;
                value_atoms(l, self.opt, &mut la, &mut mm);
                value_atoms(r, self.opt, &mut ra, &mut mm);
                la.retain(|a| !g.contains(a));
                ra.retain(|a| !g.contains(a));
                if la.is_empty() && ra.is_empty() {
                    return;
                }
                if !la.is_empty() && !ra.is_empty() {
                    self.left.push("a comparison of two fields that may be absent".into());
                    return;
                }
                // the other side: an input may be absent too (both absent are equal, the kit's `cmp_v`):
                // a bare input gets the exact form; an input inside arithmetic is not rewritten
                let other = if la.is_empty() { &**l } else { &**r };
                let input_atom = match other {
                    Val::Atom { a: a @ Atom::Input { .. } } => Some(a.clone()),
                    _ => None,
                };
                // `lt`/`gt` is false wherever the field is absent, whatever the other side
                // (`cmp_v`: absent vs anything, absent vs absent alike), so `and(holds(x.f), x.f op
                // v)` is exact even with an input inside arithmetic
                let strict = matches!(op, CmpOp::Lt | CmpOp::Gt);
                if input_atom.is_none() && mentions_input(other) && !strict {
                    self.left.push("a field that may be absent compared with an input inside arithmetic".into());
                    return;
                }
                let mut atoms: Vec<_> = la.into_iter().chain(ra).collect();
                atoms.sort();
                atoms.dedup();
                let opv = *op;
                let ne = opv == CmpOp::Ne;
                let cmp = p.clone();
                self.guarded += 1;
                if let (Some(i), [a]) = (input_atom, atoms.as_slice()) {
                    let not_held = |x: Pred| Pred::Not { p: Box::new(x) };
                    let ih = Pred::Holds { a: i };
                    // eq-like: both absent holds (for `eq`, `le`, `ge`: absent = absent), else held and
                    // compared; `ne`: exactly one absent, or held and compared
                    let both_absent_holds = matches!(opv, CmpOp::Eq | CmpOp::Le | CmpOp::Ge);
                    let absent_case = if ne {
                        Some(Pred::And { ps: vec![not_held(holds(*a)), ih] })
                    } else if both_absent_holds {
                        Some(Pred::And { ps: vec![not_held(holds(*a)), not_held(ih)] })
                    } else {
                        None
                    };
                    let held = Pred::And { ps: vec![holds(*a), cmp] };
                    *p = match absent_case {
                        Some(x) => Pred::Or { ps: vec![x, held] },
                        None => held,
                    };
                    return;
                }
                *p = if ne && !mm {
                    Pred::Or { ps: atoms.into_iter().map(|a| Pred::Not { p: Box::new(holds(a)) }).chain([cmp]).collect() }
                } else {
                    Pred::And { ps: atoms.into_iter().map(holds).chain([cmp]).collect() }
                };
            }
            Pred::InList { v, .. } => {
                self.val(v, g);
                let (mut a, mut mm) = (Vec::new(), false);
                value_atoms(v, self.opt, &mut a, &mut mm);
                a.retain(|x| !g.contains(x));
                if !a.is_empty() {
                    self.guarded += 1;
                    let inner = p.clone();
                    *p = Pred::And { ps: a.into_iter().map(holds).chain([inner]).collect() };
                }
            }
            Pred::Not { p } => self.pred(p, g),
            Pred::And { ps } => {
                for i in 0..ps.len() {
                    let mut g2 = g.clone();
                    for (j, q) in ps.iter().enumerate() {
                        if j != i {
                            held_conjuncts(q, &mut g2);
                        }
                    }
                    self.pred(&mut ps[i], &g2);
                }
            }
            Pred::Or { ps } => {
                for i in 0..ps.len() {
                    let mut g2 = g.clone();
                    for (j, q) in ps.iter().enumerate() {
                        if j != i {
                            absent_disjuncts(q, &mut g2);
                        }
                    }
                    self.pred(&mut ps[i], &g2);
                }
            }
            // (3J) an absent bound counts nothing at least (the kit: `ir-eval` holds it false)
            Pred::CountAtLeast { n, .. } => {
                self.val(n, g);
                let (mut a, mut mm) = (Vec::new(), false);
                value_atoms(n, self.opt, &mut a, &mut mm);
                a.retain(|x| !g.contains(x));
                if !a.is_empty() && !mm {
                    self.guarded += 1;
                    let inner = p.clone();
                    *p = Pred::And { ps: a.into_iter().map(holds).chain([inner]).collect() };
                }
            }
            Pred::Every { body, .. } => self.pred(body, g),
            // selection filters, keys and `follow`'s condition (over its record): not checked yet
            _ => {}
        }
    }

    /// The conditions inside a value (an `ite`'s, a fold's body).
    pub fn val(&mut self, v: &mut Val, g: &G) {
        match v {
            Val::Ite { cond, t, f } => {
                self.pred(cond, g);
                let mut gt = g.clone();
                held_conjuncts(cond, &mut gt);
                let mut gf = g.clone();
                absent_disjuncts(cond, &mut gf);
                self.val(t, &gt);
                self.val(f, &gf);
            }
            Val::Bin { l, r, .. } => {
                self.val(l, g);
                self.val(r, g);
            }
            Val::Apply { args, .. } | Val::OpaqueFold { args, .. } => args.iter_mut().for_each(|a| self.val(a, g)),
            Val::ListFold { body, extra, .. } => {
                self.val(body, g);
                extra.iter_mut().for_each(|v| self.val(v, g));
            }
            _ => {}
        }
    }

    /// A value written or answered: its conditions guarded; an optional field it reads unguarded
    /// is counted (`left`).
    fn written(&mut self, v: &mut Val, g: &G, what: &str) {
        self.val(v, g);
        let (mut a, mut mm) = (Vec::new(), false);
        value_atoms(v, self.opt, &mut a, &mut mm);
        if a.iter().any(|x| !g.contains(x)) || mm {
            self.left.push(format!("a field that may be absent read unguarded in {what}"));
        }
    }

    pub fn writes(&mut self, ws: &mut [Write], g: &G) {
        for w in ws {
            match w {
                Write::Insert { key, fields, .. } => {
                    self.val(key, g);
                    fields.iter_mut().for_each(|(_, v)| self.written(v, g, "an insert's field"));
                }
                Write::Set { key, mode, if_absent, .. } => {
                    self.val(key, g);
                    match mode {
                        mithaq_ir::UpdateMode::Fixed { val, .. } | mithaq_ir::UpdateMode::Live { val } | mithaq_ir::UpdateMode::ValueCas { val, .. } => self.written(val, g, "a set's value"),
                    }
                    if let Some(fs) = if_absent {
                        fs.iter_mut().for_each(|(_, v)| self.written(v, g, "an insert's field"));
                    }
                }
                Write::Fill { key, val, .. } => {
                    self.val(key, g);
                    self.written(val, g, "a set's value");
                }
                Write::Delete { key, .. } | Write::Unset { key, .. } => self.val(key, g),
                Write::WhereOp { .. } => {}
                Write::When { cond, body } => {
                    self.pred(cond, g);
                    let mut g2 = g.clone();
                    held_conjuncts(cond, &mut g2);
                    self.writes(body, &g2);
                }
                Write::Each { cond, body, .. } => {
                    let mut g2 = g.clone();
                    if let Some(c) = cond {
                        self.pred(c, g);
                        held_conjuncts(c, &mut g2);
                    }
                    self.writes(body, &g2);
                }
                Write::Message { payload, .. } => payload.iter_mut().for_each(|(_, v)| self.written(v, g, "a message's payload")),
                Write::SetOneOf { .. } => unreachable!("the exporter writes a pool take as a set and an insert"),
            }
        }
    }

    /// The whole deed: preconditions (each guarding the rest, form 6), cases in order (each
    /// guarding its body by its own `when`, a later one by an earlier one's absent disjuncts,
    /// form 5), the deed's own branch after every case.
    pub fn deed(&mut self, d: &mut Deed) {
        let mut g6 = G::new();
        for p in &d.premises {
            held_conjuncts(&p.holds, &mut g6);
        }
        for i in 0..d.premises.len() {
            // a dependent pin keeps the form Lean's pin rule reads (`cmp carried eq (input i)`)
            if d.premises[i].code == crate::export::env::STAGED_CODE {
                if let Pred::Cmp { l, r, .. } = &d.premises[i].holds {
                    let (mut a, mut mm) = (Vec::new(), false);
                    value_atoms(l, self.opt, &mut a, &mut mm);
                    value_atoms(r, self.opt, &mut a, &mut mm);
                    if !a.is_empty() {
                        self.left.push("a dependent pin over a field that may be absent (its form is the pin rule's)".into());
                    }
                }
                continue;
            }
            // The guard keeps Mithaq's meaning of an absent value.
            let mut g = G::new();
            for p in &d.premises[..i] {
                held_conjuncts(&p.holds, &mut g);
            }
            self.pred(&mut d.premises[i].holds, &g);
        }
        let mut g5 = g6.clone();
        for c in d.cases.iter_mut() {
            self.pred(&mut c.when, &g5);
            let mut gc = g5.clone();
            held_conjuncts(&c.when, &mut gc);
            self.writes(&mut c.writes, &gc);
            if let Some(o) = &mut c.owed {
                self.writes(o, &gc);
            }
            c.payload.iter_mut().for_each(|v| self.val(v, &gc));
            absent_disjuncts(&c.when, &mut g5);
        }
        self.writes(&mut d.writes, &g5);
        self.writes(&mut d.owed, &g5);
        d.payload.iter_mut().for_each(|v| self.val(v, &g5));
        // the optional slots a read's own scan or filter names (`unguardedReadKind`: a read is made
        // before any decision, so it is guarded inside it alone)
        {
            let mut sg = SlotGuard { kinds: self.kinds, added: 0, left: Vec::new() };
            for r in &mut d.reads {
                if let mithaq_ir::ReadKind::Select { q } = &mut r.spec {
                    sg.query(q);
                }
            }
            self.guarded += sg.added;
            if sg.added > 0 {
                note!("slot guards: {}", sg.added);
            }
            self.left.extend(sg.left);
        }
    }
}

/// The optional `slot` fields a read's own scan or filter names, guarded by `holds` of the same
/// atom, in the `and` the comparison sits in. The source reads absent as the comparison false:
/// `p.status_reason.is_in(&[..])` is false where the field holds nothing, so `and(holds(slot 0 f),
/// cmp)` says what the deed decides. A shape this pass cannot place a guard in is named (`left`),
/// never silently skipped.
pub struct SlotGuard<'a> {
    pub kinds: &'a KindOpt,
    pub added: usize,
    pub left: Vec<String>,
}

impl SlotGuard<'_> {
    fn optional(&self, k: mithaq_ir::KindId, f: FieldId) -> bool {
        self.kinds.get(&k).is_some_and(|s| s.contains(&f))
    }

    /// The optional `slot 0` fields `v` reads.
    fn atoms(&mut self, v: &Val, k: mithaq_ir::KindId, out: &mut BTreeSet<FieldId>) {
        match v {
            Val::Atom { a: Atom::Slot { depth: 0, field } } => {
                if self.optional(k, *field) {
                    out.insert(*field);
                }
            }
            Val::Bin { l, r, .. } => {
                self.atoms(l, k, out);
                self.atoms(r, k, out);
            }
            Val::Apply { args, .. } | Val::OpaqueFold { args, .. } => args.iter().for_each(|a| self.atoms(a, k, out)),
            Val::InList { v, .. } | Val::Among { v, .. } => self.atoms(v, k, out),
            Val::Ite { .. } => self.left.push("an optional slot inside an `ite` in a scan".into()),
            _ => {}
        }
    }

    /// The `slot 0` fields the conjuncts of `p` say are held.
    fn held(p: &Pred, out: &mut BTreeSet<FieldId>) {
        match p {
            Pred::Holds { a: Atom::Slot { depth: 0, field } } => {
                out.insert(*field);
            }
            Pred::And { ps } => ps.iter().for_each(|q| Self::held(q, out)),
            _ => {}
        }
    }

    /// The fields `p` reads without a guard in `g`.
    fn wants(&mut self, p: &Pred, k: mithaq_ir::KindId, g: &BTreeSet<FieldId>, want: &mut BTreeSet<FieldId>) {
        match p {
            Pred::Cmp { l, r, .. } => {
                let mut a = BTreeSet::new();
                self.atoms(l, k, &mut a);
                self.atoms(r, k, &mut a);
                want.extend(a.into_iter().filter(|f| !g.contains(f)));
            }
            Pred::InList { v, .. } => {
                let mut a = BTreeSet::new();
                self.atoms(v, k, &mut a);
                want.extend(a.into_iter().filter(|f| !g.contains(f)));
            }
            Pred::Not { p } => self.wants(p, k, g, want),
            Pred::And { ps } | Pred::Or { ps } => ps.iter().for_each(|q| self.wants(q, k, g, want)),
            _ => {}
        }
    }

    fn holds(f: FieldId) -> Pred {
        Pred::Holds { a: Atom::Slot { depth: 0, field: f } }
    }

    /// One `holds` per field in `want`, beside `inner`.
    fn guard(inner: Pred, want: &BTreeSet<FieldId>) -> Pred {
        let ps: Vec<Pred> = want.iter().map(|f| Self::holds(*f)).chain([inner]).collect();
        if ps.len() == 1 {
            ps.into_iter().next().unwrap()
        } else {
            Pred::And { ps }
        }
    }

    /// A comparison's own `holds`, in the `and` the comparison sits in. Not hoisted to the
    /// enclosing `and`: checkouts read `not (p.status_reason.is_in(&[..]))`, where absence makes
    /// the comparison false and the `not` true, so the guard must stay inside the `not`.
    fn pred(&mut self, p: &mut Pred, k: mithaq_ir::KindId, g: &BTreeSet<FieldId>) {
        match p {
            Pred::Cmp { .. } | Pred::InList { .. } => {
                let mut want = BTreeSet::new();
                self.wants(&p.clone(), k, g, &mut want);
                if !want.is_empty() {
                    let inner = p.clone();
                    *p = Self::guard(inner, &want);
                    self.added += want.len();
                }
            }
            Pred::Not { p } => self.pred(p, k, g),
            Pred::And { ps } => {
                let mut held = g.clone();
                ps.iter().for_each(|q| Self::held(q, &mut held));
                ps.iter_mut().for_each(|q| self.pred(q, k, &held));
            }
            Pred::Or { ps } => ps.iter_mut().for_each(|q| self.pred(q, k, g)),
            _ => {}
        }
    }

    /// A read's selection: each scan's condition under its own kind (a `filter`'s under its inner
    /// selection's), guarded inside it alone.
    fn query(&mut self, q: &mut mithaq_ir::Query) {
        match q {
            mithaq_ir::Query::Scan { kind, when } => {
                if let Some(w) = when {
                    let k = *kind;
                    self.pred(w, k, &BTreeSet::new());
                }
            }
            mithaq_ir::Query::Filter { inner, when } => {
                self.query(inner);
                if let Some(k) = query_kind(inner) {
                    self.pred(when, k, &BTreeSet::new());
                }
            }
            mithaq_ir::Query::Limit { inner, .. } | mithaq_ir::Query::AsWritten { inner, .. } => self.query(inner),
        }
    }
}

/// The kind of the rows a query gives.
fn query_kind(q: &mithaq_ir::Query) -> Option<mithaq_ir::KindId> {
    match q {
        mithaq_ir::Query::Scan { kind, .. } => Some(*kind),
        mithaq_ir::Query::Filter { inner, .. } | mithaq_ir::Query::Limit { inner, .. } | mithaq_ir::Query::AsWritten { inner, .. } => query_kind(inner),
    }
}

pub fn target_guards(design: &mut mithaq_ir::Design) -> usize {
    use mithaq_ir::RetestTarget;
    let kinds: KindOpt = design.kinds.iter().map(|k| (k.kind, k.optional.iter().copied().collect())).collect();
    // (perm, target)
    let mut targets: Vec<(mithaq_ir::PermId, RetestTarget)> = Vec::new();
    for a in design.arenas.iter() {
        for c in a.required.iter().chain(a.runs.iter()) {
            if let Some((perm, t, _)) = c.as_predicate_cas() {
                if !targets.contains(&(perm, t.clone())) {
                    targets.push((perm, t.clone()));
                }
            }
        }
    }
    let mut n = 0;
    for (perm, t) in targets {
        let Some(d) = design.deeds.iter_mut().find(|d| d.permission == perm) else { continue };
        let opt: Optional = d
            .reads
            .iter()
            .enumerate()
            .flat_map(|(r, rd)| kinds.get(&rd.kind).map(|k| k.iter().map(move |f| (r as ReadId, *f)).collect::<Vec<_>>()).unwrap_or_default())
            .collect();
        let pred: Option<&mut Pred> = match t {
            RetestTarget::Premise { idx } => d.premises.get_mut(idx as usize).map(|p| &mut p.holds),
            RetestTarget::Kase { idx } => d.cases.get_mut(idx as usize).map(|c| &mut c.when),
            _ => None,
        };
        if let Some(pred) = pred {
            let mut g = Guard { opt: &opt, kinds: &kinds, guarded: 0, left: Vec::new() };
            g.pred(pred, &G::new());
            n += g.guarded;
            continue;
        }
        // a write/outbox target: the write at the path, judged alone (`unguardedTarget`)
        let (ws, write_path) = match &t {
            RetestTarget::Write { kase: None, write_path } => (&mut d.writes, write_path),
            RetestTarget::Write { kase: Some(c), write_path } => match d.cases.get_mut(*c as usize) {
                Some(k) => (&mut k.writes, write_path),
                None => continue,
            },
            RetestTarget::Outbox { kase: None, write_path } => (&mut d.owed, write_path),
            RetestTarget::Outbox { kase: Some(c), write_path } => match d.cases.get_mut(*c as usize) {
                Some(k) => (k.owed.as_mut().unwrap_or(&mut d.owed), write_path),
                None => continue,
            },
            _ => continue,
        };
        let Some(w) = write_at(ws, write_path) else { continue };
        let mut g = Guard { opt: &opt, kinds: &kinds, guarded: 0, left: Vec::new() };
        g.writes(std::slice::from_mut(w), &G::new());
        n += g.guarded;
    }
    if n > 0 {
        note!("re-test guards: {n}");
    }
    n
}

/// The write at `path` (`Meaning.Design.writeAtPath`: down a `when`'s or an `each`'s body).
fn write_at<'a>(ws: &'a mut [Write], path: &[u64]) -> Option<&'a mut Write> {
    let (n, rest) = match path {
        [] => return None,
        [n] => (*n as usize, &[][..]),
        [n, rest @ ..] => (*n as usize, rest),
    };
    let w = ws.get_mut(n)?;
    if rest.is_empty() {
        return Some(w);
    }
    match w {
        Write::When { body, .. } | Write::Each { body, .. } => write_at(body, rest),
        _ => None,
    }
}

/// Is `v` a field that may be absent, or an `ite` with one among its leaves?
fn val_opt_leaf(v: &Val, opt: &Optional) -> bool {
    match v {
        Val::Atom { a: Atom::Fact { read, field } } => opt.contains(&(*read, *field)),
        Val::Ite { t, f, .. } => val_opt_leaf(t, opt) || val_opt_leaf(f, opt),
        Val::OrderStatistic { .. } => first_row(v).is_some_and(|a| opt.contains(&a)),
        _ => false,
    }
}

/// Is `v` a field of slot 0, a row of read `z`, that may be absent, or an `ite` with one
/// among its leaves?
fn slot_opt_leaf(v: &Val, opt: &Optional, z: u64) -> bool {
    match v {
        Val::Atom { a: Atom::Slot { depth: 0, field } } => opt.contains(&(z as ReadId, *field)),
        Val::Ite { t, f, .. } => slot_opt_leaf(t, opt, z) || slot_opt_leaf(f, opt, z),
        _ => false,
    }
}

/// A position is paired at every call of the function once one call passes a field that may be
/// absent there, so each function keeps one arity. Gives, per function, the positions paired (in
/// the call's arguments as `ir-eval` passes them, before pairing).
pub fn pair_hatch_args(deed: &mut Deed, opt: &Optional) -> std::collections::BTreeMap<mithaq_ir::FnId, Vec<usize>> {
    use mithaq_ir::{
        visit::{walk_aggregate_op, walk_pred, walk_val},
        AggregateOp, ReadSource, Visit, VisitMut,
    };

    struct HatchFinder<'a> {
        opt: &'a Optional,
        row: Option<u64>,
        pos: std::collections::BTreeMap<mithaq_ir::FnId, BTreeSet<usize>>,
    }
    impl Visit for HatchFinder<'_> {
        fn visit_val(&mut self, v: &Val) {
            match v {
                Val::Apply { fn_id, args } => {
                    for (i, a) in args.iter().enumerate() {
                        if val_opt_leaf(a, self.opt) || self.row.is_some_and(|z| slot_opt_leaf(a, self.opt, z)) {
                            self.pos.entry(*fn_id).or_default().insert(i);
                        }
                    }
                    walk_val(self, v);
                }
                Val::OpaqueFold { fn_id, sources, args, .. } => {
                    let base = sources.len();
                    for (i, a) in args.iter().enumerate() {
                        if val_opt_leaf(a, self.opt) || self.row.is_some_and(|z| slot_opt_leaf(a, self.opt, z)) {
                            self.pos.entry(*fn_id).or_default().insert(base + i);
                        }
                    }
                    let saved = self.row;
                    self.row = None;
                    walk_val(self, v);
                    self.row = saved;
                }
                Val::Aggregate { source, op, field: _ } => {
                    let sum = match (source, op) {
                        (ReadSource::Top { read }, AggregateOp::SumJoined { joins, .. }) if joins.is_empty() => Some(*read),
                        _ => None,
                    };
                    let saved = self.row;
                    self.row = None;
                    self.visit_read_source(source);
                    self.row = sum;
                    self.visit_aggregate_op(op);
                    self.row = saved;
                }
                Val::Ite { .. } | Val::Bin { .. } | Val::Holds { .. } => {
                    walk_val(self, v);
                }
                _ => {
                    let saved = self.row;
                    self.row = None;
                    walk_val(self, v);
                    self.row = saved;
                }
            }
        }
        fn visit_pred(&mut self, p: &Pred) {
            match p {
                Pred::Cmp { .. } | Pred::And { .. } | Pred::Or { .. } | Pred::Not { .. } | Pred::Holds { .. } => {
                    walk_pred(self, p);
                }
                _ => {
                    let saved = self.row;
                    self.row = None;
                    walk_pred(self, p);
                    self.row = saved;
                }
            }
        }
        fn visit_aggregate_op(&mut self, op: &AggregateOp) {
            match op {
                AggregateOp::SumJoined { .. } => walk_aggregate_op(self, op),
                _ => {
                    let saved = self.row;
                    self.row = None;
                    walk_aggregate_op(self, op);
                    self.row = saved;
                }
            }
        }
        fn visit_join(&mut self, join: &mithaq_ir::Join) {
            let saved = self.row;
            self.row = None;
            mithaq_ir::visit::walk_join(self, join);
            self.row = saved;
        }
        fn visit_query(&mut self, query: &mithaq_ir::Query) {
            let saved = self.row;
            self.row = None;
            mithaq_ir::visit::walk_query(self, query);
            self.row = saved;
        }
    }

    let mut finder = HatchFinder { opt, row: None, pos: Default::default() };
    finder.visit_deed(deed);
    if finder.pos.is_empty() {
        return Default::default();
    }
    let mut rewriter = HatchRewriter { pos: &finder.pos };
    rewriter.visit_deed_mut(deed);
    finder.pos.into_iter().map(|(f, s)| (f, s.into_iter().collect())).collect()
}

/// Targets whose IR values can have hatch-function arguments paired by [`pair_side`].
pub trait PairSideTarget {
    fn visit_hatch_mut(&mut self, rewriter: &mut HatchRewriter<'_>);
}

impl PairSideTarget for Vec<mithaq_ir::PayloadDecl> {
    fn visit_hatch_mut(&mut self, rewriter: &mut HatchRewriter<'_>) {
        use mithaq_ir::VisitMut;
        for p in self {
            rewriter.visit_val_mut(&mut p.value);
        }
    }
}

impl PairSideTarget for Vec<mithaq_ir::WrittenDecl> {
    fn visit_hatch_mut(&mut self, rewriter: &mut HatchRewriter<'_>) {
        use mithaq_ir::VisitMut;
        for w in self {
            rewriter.visit_val_mut(&mut w.value);
        }
    }
}

impl PairSideTarget for Vec<mithaq_ir::ReferenceDecl> {
    fn visit_hatch_mut(&mut self, rewriter: &mut HatchRewriter<'_>) {
        use mithaq_ir::VisitMut;
        for r in self {
            rewriter.visit_val_mut(&mut r.value);
        }
    }
}

impl PairSideTarget for std::collections::BTreeMap<mithaq_ir::ArenaId, Vec<mithaq_ir::Clause>> {
    fn visit_hatch_mut(&mut self, rewriter: &mut HatchRewriter<'_>) {
        use mithaq_ir::VisitMut;
        for cs in self.values_mut() {
            for c in cs {
                rewriter.visit_clause_mut(c);
            }
        }
    }
}

impl PairSideTarget for Vec<mithaq_ir::Window> {
    fn visit_hatch_mut(&mut self, _rewriter: &mut HatchRewriter<'_>) {}
}

/// The same pairing in a deed's own declarations (a `PayloadDecl`'s value, clauses), so the single
/// and the whole export both carry it.
pub fn pair_side<T: PairSideTarget>(x: &mut T, pairs: &std::collections::BTreeMap<mithaq_ir::FnId, Vec<usize>>) {
    if pairs.is_empty() {
        return;
    }
    let pos: std::collections::BTreeMap<mithaq_ir::FnId, BTreeSet<usize>> =
        pairs.iter().map(|(f, v)| (*f, v.iter().copied().collect())).collect();
    let mut rewriter = HatchRewriter { pos: &pos };
    x.visit_hatch_mut(&mut rewriter);
}

pub struct HatchRewriter<'a> {
    pos: &'a std::collections::BTreeMap<mithaq_ir::FnId, BTreeSet<usize>>,
}

impl mithaq_ir::VisitMut for HatchRewriter<'_> {
    fn visit_val_mut(&mut self, val: &mut Val) {
        fn holds_of(v: &Val) -> Val {
            match v {
                Val::Ite { cond, t, f } => {
                    let (t, f) = (holds_of(t), holds_of(f));
                    if t == f { t } else { Val::Ite { cond: cond.clone(), t: Box::new(t), f: Box::new(f) } }
                }
                Val::Atom { a } => Val::Holds { a: a.clone() },
                v if first_row(v).is_some() => {
                    let (read, field) = first_row(v).unwrap();
                    Val::Holds { a: Atom::Fact { read, field } }
                }
                _ => Val::constant(1),
            }
        }
        fn guarded(v: &Val) -> Val {
            match v {
                Val::Atom { a } => Val::Ite { cond: Box::new(Pred::Holds { a: a.clone() }), t: Box::new(v.clone()), f: Box::new(Val::constant(0)) },
                v if first_row(v).is_some() => {
                    let (read, field) = first_row(v).unwrap();
                    Val::Ite { cond: Box::new(Pred::Holds { a: Atom::Fact { read, field } }), t: Box::new(v.clone()), f: Box::new(Val::constant(0)) }
                }
                Val::Ite { cond, t, f } => Val::Ite { cond: cond.clone(), t: Box::new(guarded(t)), f: Box::new(guarded(f)) },
                o => o.clone(),
            }
        }
        mithaq_ir::visit::walk_val_mut(self, val);
        let (fn_id, base, args) = match val {
            Val::Apply { fn_id, args } => (*fn_id, 0usize, args),
            Val::OpaqueFold { fn_id, sources, args, .. } => (*fn_id, sources.len(), args),
            _ => return,
        };
        let Some(ps) = self.pos.get(&fn_id) else { return };
        let mut out = Vec::with_capacity(args.len());
        for (i, a) in std::mem::take(args).into_iter().enumerate() {
            if ps.contains(&(base + i)) {
                out.push(guarded(&a));
                out.push(holds_of(&a));
            } else {
                out.push(a);
            }
        }
        *args = out;
    }
}

/// The ids a request makes present: its own value names that do not end in the `?` the `#[request]`
/// macro gives an optional one (`mithaq-macros/src/lib.rs`, `is_option`), by their `FieldId`s in
/// the call's input map. `holds(input)` for such a value is true by the signature: the caller
/// cannot leave it absent.
pub fn present_inputs<'a>(inputs: &std::collections::BTreeMap<String, FieldId>, names: impl IntoIterator<Item = &'a str>) -> BTreeSet<FieldId> {
    names.into_iter().filter(|n| !n.ends_with('?')).filter_map(|n| inputs.get(n).copied()).collect()
}

/// (addendum; 3I's evaluator disagreements) Absent is absent in written values too, under the
/// kernel's meaning: an insert field of a field the kind declares `Option`, from a value that may
/// be absent (an input, a read field the kind declares `Option`, a first row's such field), is
/// written `when holds(v) {insert with f}` / `when not holds(v) {insert without f}`; an assign of
/// such a field is `fill` (the kernel's `set` needs the field held), and from a value that may be
/// absent `when holds(v) {fill f v}` / `when not holds(v) {unset f}` where the kind may clear it.
/// The branches sit in one `when and []`, so no write index moves. Returns the counts (`split`,
/// `fill`, `left`).
///
/// A **non-optional request value** is present: an input whose request value has no `?` never
/// splits (`present`, one set per deed), so a handler-minted value that the request always carries
/// is written unconditionally, not with a phantom absent branch that writes the record without the
/// field.
pub fn split_absent_writes(design: &mut mithaq_ir::Design, present: &[BTreeSet<FieldId>]) -> (usize, usize, usize) {
    use std::collections::BTreeMap;
    let kinds: BTreeMap<mithaq_ir::KindId, (BTreeSet<FieldId>, BTreeSet<FieldId>, BTreeSet<FieldId>)> = design
        .kinds
        .iter()
        .map(|k| (k.kind, (k.optional.iter().copied().collect(), k.fill.iter().copied().collect(), k.clear.iter().copied().collect())))
        .collect();
    let mut n = (0, 0, 0);
    let on = true;
    let none = BTreeSet::new();
    let mut declared: Vec<(mithaq_ir::KindId, FieldId, bool)> = Vec::new();
    for (i, d) in design.deeds.iter_mut().enumerate() {
        let present = if on { present.get(i).unwrap_or(&none) } else { &none };
        let opt: Optional = d
            .reads
            .iter()
            .enumerate()
            .flat_map(|(r, rd)| kinds.get(&rd.kind).map(|k| k.0.iter().map(move |f| (r as ReadId, *f)).collect::<Vec<_>>()).unwrap_or_default())
            .collect();
        {
            hoist_writes(&mut d.writes);
            hoist_writes(&mut d.owed);
            d.cases.iter_mut().for_each(|c| hoist_writes(&mut c.writes));
        }
        let cx = Absent { kinds: &kinds, opt: &opt, present, declare: Default::default() };
        cx.writes(&mut d.writes, &mut n);
        cx.writes(&mut d.owed, &mut n);
        cx.outbox_deletes(&mut d.owed, &mut n);
        d.before.iter_mut().for_each(|m| cx.writes(&mut m.writes, &mut n));
        for c in &mut d.cases {
            cx.writes(&mut c.writes, &mut n);
            if let Some(o) = &mut c.owed {
                cx.writes(o, &mut n);
                cx.outbox_deletes(o, &mut n);
            }
            if let Some(b) = &mut c.before {
                b.iter_mut().for_each(|m| cx.writes(&mut m.writes, &mut n));
            }
        }
        declared.extend(cx.declare.into_inner());
    }
    // (K3) a guarded copy fills where present and clears where absent: the kind declares both
    for (k, f, clear) in declared {
        if let Some(kd) = design.kinds.iter_mut().find(|x| x.kind == k) {
            let list = if clear { &mut kd.clear } else { &mut kd.fill };
            if !list.contains(&f) {
                list.push(f);
                list.sort();
            }
        }
    }
    n
}

/// A `holds(x.f)` every disjunct of an `or` asserts is a conjunct of it: `or(and(.., holds
/// a,..),..)` becomes `and(holds a, or(..))`, and an `and` holding such an `or` gains `holds a`
/// beside it. Exact (the `or` implies `holds a`); Only an atom the `when`'s body reads is hoisted
/// (`want`): every other condition keeps its shape (the saga rules compare guards).
fn hoist(p: &mut Pred, want: &G) {
    fn common(ps: &[Pred], want: &G) -> G {
        let mut it = ps.iter().map(|q| {
            let mut g = G::new();
            held_conjuncts(q, &mut g);
            g
        });
        let first = it.next().unwrap_or_default();
        it.fold(first, |acc, g| acc.intersection(&g).copied().collect()).intersection(want).copied().collect()
    }
    match p {
        Pred::And { ps } => {
            ps.iter_mut().for_each(|q| hoist(q, want));
            let mut have = G::new();
            held_conjuncts(&Pred::And { ps: ps.clone() }, &mut have);
            let add: Vec<_> = ps.iter().filter_map(|q| if let Pred::Or { ps } = q { Some(common(ps, want)) } else { None }).flatten().collect::<G>().difference(&have).copied().collect();
            ps.extend(add.into_iter().map(holds));
        }
        Pred::Or { ps } => {
            ps.iter_mut().for_each(|q| hoist(q, want));
            let c = common(ps, want);
            if !c.is_empty() {
                let or = p.clone();
                *p = Pred::And { ps: c.into_iter().map(holds).chain([or]).collect() };
            }
        }
        _ => {}
    }
}

/// The (read, field) atoms the writes read (a `fact`, a first row's field).
fn read_atoms(ws: &[Write]) -> G {
    use mithaq_ir::{visit::walk_val, Visit};
    struct AtomCollector(G);
    impl Visit for AtomCollector {
        fn visit_val(&mut self, val: &Val) {
            match val {
                Val::Atom { a: Atom::Fact { read, field } } => {
                    self.0.insert((*read, *field));
                }
                v => {
                    if let Some(rf) = first_row(v) {
                        self.0.insert(rf);
                    }
                }
            }
            walk_val(self, val);
        }
    }
    let mut c = AtomCollector(G::new());
    for w in ws {
        c.visit_write(w);
    }
    c.0
}

fn hoist_writes(ws: &mut [Write]) {
    for w in ws {
        match w {
            Write::When { cond, body } => {
                hoist(cond, &read_atoms(body));
                hoist_writes(body);
            }
            Write::Each { cond, body, .. } => {
                if let Some(c) = cond {
                    hoist(c, &read_atoms(body));
                }
                hoist_writes(body);
            }
            _ => {}
        }
    }
}

const MAX_SPLIT: usize = 4;

type KindSets<'a> = &'a std::collections::BTreeMap<mithaq_ir::KindId, (BTreeSet<FieldId>, BTreeSet<FieldId>, BTreeSet<FieldId>)>;

struct Absent<'a> {
    kinds: KindSets<'a>,
    opt: &'a Optional,
    present: &'a BTreeSet<FieldId>,
    /// (K3) The fields a guarded write fills or clears that the kind did not declare so: declared.
    declare: std::cell::RefCell<Vec<(mithaq_ir::KindId, FieldId, bool)>>,
}

impl Absent<'_> {
    /// The atom whose `holds` says `v` is present, where `v` may be absent. A non-optional request
    /// value is never absent, so its input is no atom to split on.
    fn atom(&self, v: &Val) -> Option<Atom> {
        match v {
            Val::Atom { a: Atom::Input { field } } if self.present.contains(field) => None,
            Val::Atom { a: a @ Atom::Input { .. } } => Some(a.clone()),
            Val::Atom { a: a @ Atom::Fact { read, field } } if self.opt.contains(&(*read, *field)) => Some(a.clone()),
            v => first_row(v).filter(|a| self.opt.contains(a)).map(|(read, field)| Atom::Fact { read, field }),
        }
    }

    /// (4; census) An outbox delete keyed by a read field the kind declares `Option` is written
    /// `when holds(f) {delete}`: a delete at an absent key deletes nothing, so the guard changes no
    /// meaning and states the presence Lean asks. On by default: a saga's outbox step may sit under
    /// one `when`, every one-record write of the saga's instance kind under the same guard; in both
    /// deeds the outbox delete is that kind's only write. No meaning changes: a landed run has the
    /// key, and a `delete_if_present` at an absent key deletes nothing.
    fn outbox_deletes(&self, ws: &mut [Write], n: &mut (usize, usize, usize)) {
        for w in ws {
            match w {
                Write::When { body, .. } | Write::Each { body, .. } => self.outbox_deletes(body, n),
                Write::Delete { key, .. } => {
                    if let Some(a @ Atom::Fact { .. }) = self.atom(key) {
                        let d = w.clone();
                        *w = Write::When { cond: Pred::Holds { a }, body: vec![d] };
                        n.0 += 1;
                    }
                }
                _ => {}
            }
        }
    }

    fn writes(&self, ws: &mut [Write], n: &mut (usize, usize, usize)) {
        for w in ws {
            self.write(w, n);
        }
    }

    fn write(&self, w: &mut Write, n: &mut (usize, usize, usize)) {
        let lit = |a: &Atom, held: bool| {
            let h = Pred::Holds { a: a.clone() };
            if held { h } else { Pred::Not { p: Box::new(h) } }
        };
        let wrap = |body: Vec<Write>| Write::When { cond: Pred::And { ps: vec![] }, body };
        match w {
            Write::When { body, .. } | Write::Each { body, .. } => self.writes(body, n),
            Write::Insert { kind, fields, .. } => {
                let Some((optional, _, _)) = self.kinds.get(kind) else { return };
                let mut by_field: Vec<Option<Atom>> = fields.iter().map(|(f, v)| if optional.contains(f) { self.atom(v) } else { None }).collect();
                // a read field that may be absent copied into a field the kind does not declare
                // `Option`: the store refuses NULL there (NOT NULL), so the insert exists only
                // where the copy is held
                let required: Vec<Atom> = fields.iter().filter(|(f, _)| !optional.contains(f)).filter_map(|(_, v)| self.atom(v)).filter(|a| matches!(a, Atom::Fact { .. })).collect();
                let mut atoms: Vec<Atom> = by_field.iter().flatten().chain(&required).cloned().collect();
                atoms.sort();
                atoms.dedup();
                if atoms.len() > MAX_SPLIT {
                    by_field.iter_mut().for_each(|a| {
                        if matches!(a, Some(Atom::Input { .. })) {
                            *a = None;
                        }
                    });
                    atoms.retain(|a| matches!(a, Atom::Fact { .. }));
                    n.2 += 1;
                }
                if atoms.is_empty() {
                    return;
                }
                if atoms.len() > MAX_SPLIT {
                    // (K3) too many to split: the insert without the optional copies, then each
                    // filled where present (linear, not 2^n branches); a required copy still
                    // guards the insert itself
                    let Write::Insert { kind: k, key, fields, .. } = w.clone() else { return };
                    let mut ins = w.clone();
                    if let Write::Insert { fields: fs, .. } = &mut ins {
                        let mut i = 0;
                        fs.retain(|_| {
                            let keep = by_field[i].is_none();
                            i += 1;
                            keep
                        });
                    }
                    let mut body = vec![ins];
                    for ((f, v), a) in fields.iter().zip(&by_field) {
                        if let Some(a) = a {
                            self.declare.borrow_mut().push((k, *f, false));
                            body.push(Write::When { cond: lit(a, true), body: vec![Write::Fill { kind: k, key: key.clone(), field: *f, val: v.clone() }] });
                        }
                    }
                    *w = match required.is_empty() {
                        true => wrap(body),
                        false => Write::When { cond: Pred::And { ps: required.iter().map(|a| lit(a, true)).collect() }, body },
                    };
                    n.0 += 1;
                    return;
                }
                let mut branches = Vec::new();
                for m in 0..(1usize << atoms.len()) {
                    let held = |a: &Atom| m >> atoms.iter().position(|x| x == a).unwrap() & 1 == 1;
                    if !required.iter().all(held) {
                        continue;
                    }
                    let mut ins = w.clone();
                    if let Write::Insert { fields, .. } = &mut ins {
                        let mut i = 0;
                        fields.retain(|_| {
                            let keep = by_field[i].as_ref().is_none_or(held);
                            i += 1;
                            keep
                        });
                    }
                    let cond = Pred::And { ps: atoms.iter().map(|a| lit(a, held(a))).collect() };
                    branches.push(Write::When { cond, body: vec![ins] });
                }
                *w = wrap(branches);
                n.0 += 1;
            }
            Write::Set { kind, key, field, mode: mithaq_ir::UpdateMode::Fixed { op: mithaq_ir::SetOp::Assign, val }, if_absent: None } => {
                let Some((optional, fill, clear)) = self.kinds.get(kind) else { return };
                if !optional.contains(field) {
                    return;
                }
                let atom = self.atom(val);
                // (K3) a copy that may be absent, into a field the kind did not declare filled or
                // cleared: declared, so the copy is split, never written raw
                if !fill.contains(field) {
                    if !matches!(atom, Some(Atom::Fact { .. })) {
                        return;
                    }
                    self.declare.borrow_mut().push((*kind, *field, false));
                }
                if matches!(atom, Some(Atom::Fact { .. })) && !clear.contains(field) {
                    self.declare.borrow_mut().push((*kind, *field, true));
                }
                let clears = clear.contains(field) || matches!(atom, Some(Atom::Fact { .. }));
                let filled = Write::Fill { kind: *kind, key: key.clone(), field: *field, val: val.clone() };
                *w = match atom {
                    Some(a) if clears => {
                        n.0 += 1;
                        let unset = Write::Unset { kind: *kind, key: key.clone(), field: *field };
                        wrap(vec![Write::When { cond: lit(&a, true), body: vec![filled] }, Write::When { cond: lit(&a, false), body: vec![unset] }])
                    }
                    _ => {
                        n.1 += 1;
                        filled
                    }
                };
            }
            // (K3) an upsert copying a read value that may be absent (`world.put(..)` from a read
            // record): split on presence as an insert is; an absent value is written as the
            // exporter writes a put's absent field (`0`), and the insert half leaves it out
            Write::Set { kind, field, mode: mithaq_ir::UpdateMode::Fixed { op: mithaq_ir::SetOp::Assign, val }, if_absent: Some(ins), .. } => {
                let Some((optional, _, _)) = self.kinds.get(kind) else { return };
                let fact = |f: &FieldId, v: &Val| if optional.contains(f) { self.atom(v).filter(|a| matches!(a, Atom::Fact { .. })) } else { None };
                let val_atom = fact(field, val);
                let ins_atoms: Vec<Option<Atom>> = ins.iter().map(|(f, v)| fact(f, v)).collect();
                let mut atoms: Vec<Atom> = val_atom.iter().chain(ins_atoms.iter().flatten()).cloned().collect();
                atoms.sort();
                atoms.dedup();
                if atoms.is_empty() || atoms.len() > MAX_SPLIT {
                    if !atoms.is_empty() {
                        n.2 += 1;
                    }
                    return;
                }
                let mut branches = Vec::new();
                for m in 0..(1usize << atoms.len()) {
                    let held = |a: &Atom| m >> atoms.iter().position(|x| x == a).unwrap() & 1 == 1;
                    let mut up = w.clone();
                    if let Write::Set { mode: mithaq_ir::UpdateMode::Fixed { val, .. }, if_absent: Some(fs), .. } = &mut up {
                        if val_atom.as_ref().is_some_and(|a| !held(a)) {
                            *val = Val::constant(0);
                        }
                        let mut i = 0;
                        fs.retain(|_| {
                            let keep = ins_atoms[i].as_ref().is_none_or(held);
                            i += 1;
                            keep
                        });
                    }
                    let cond = Pred::And { ps: atoms.iter().map(|a| lit(a, held(a))).collect() };
                    branches.push(Write::When { cond, body: vec![up] });
                }
                *w = wrap(branches);
                n.0 += 1;
            }
            _ => {}
        }
    }
}

/// Where no precondition asks it, the deed's own list states it: the write is wrapped in `when
/// found r`. On by default; Returns how many were wrapped.
pub fn guard_pick_deletes(deed: &mut Deed) -> usize {
    let mut n = 0;
    for w in deed.writes.iter_mut() {
        let pick = match w {
            Write::Delete { key: Val::OrderStatistic { source: mithaq_ir::ReadSource::Top { read }, op: mithaq_ir::OrderStatisticOp::Nth { index }, .. }, if_present: false, .. }
                if matches!(**index, Val::Const { n: 0 }) => Some(*read),
            _ => None,
        };
        let Some(r) = pick else { continue };
        let found = Pred::Found { source: mithaq_ir::ReadSource::Top { read: r } };
        if deed.premises.iter().any(|p| p.holds == found) {
            continue;
        }
        let inner = std::mem::replace(w, Write::When { cond: found.clone(), body: Vec::new() });
        *w = Write::When { cond: found, body: vec![inner] };
        n += 1;
    }
    n
}

/// A record read by its key with no question on its presence (`world.expect(K::by_key(..), why)`: a
/// declared defect, so no `found` of it is tested anywhere) and written at that key by a store
/// statement that raises when the record is gone lands only where the record is found: the landing
/// is one function, so the raise rolls the whole landing back. The list holding that write states
/// it: a `when` gains `found(read)` in its condition; in any other list (the deed's, a case's, an
/// `each`'s body) each write is wrapped in `when found(read)`. Returns the reads guarded.
pub fn expected_found(deed: &mut Deed) -> Vec<ReadId> {
    use mithaq_ir::{visit::walk_pred, ReadSource, Visit};
    struct FoundReads(BTreeSet<u64>);
    impl Visit for FoundReads {
        fn visit_pred(&mut self, pred: &Pred) {
            if let Pred::Found { source: ReadSource::Top { read } } = pred {
                self.0.insert(*read);
            }
            walk_pred(self, pred);
        }
    }
    let mut asked = FoundReads(BTreeSet::new());
    asked.visit_deed(deed);
    let asked = asked.0;
    // each dependent input as the value it stands for
    let subs: Vec<(Val, Val)> = deed.staged.iter().map(|s| (Val::Atom { a: Atom::Input { field: s.input } }, mithaq_ir::dependent_value(s))).collect();
    fn norm(v: &Val, subs: &[(Val, Val)]) -> Val {
        if let Some((_, to)) = subs.iter().find(|(from, _)| from == v) {
            return to.clone();
        }
        match v {
            Val::Bin { op, l, r } => Val::Bin { op: op.clone(), l: Box::new(norm(l, subs)), r: Box::new(norm(r, subs)) },
            v => v.clone(),
        }
    }
    // the records the deed itself inserts or upserts (an `as_written` read of one is found by the
    // landing's own insert: its set raises nothing)
    fn created(ws: &[Write], subs: &[(Val, Val)], out: &mut Vec<(mithaq_ir::KindId, Val)>) {
        for w in ws {
            match w {
                Write::Insert { kind, key, .. } | Write::Set { kind, key, if_absent: Some(_), .. } => out.push((*kind, norm(key, subs))),
                Write::When { body, .. } | Write::Each { body, .. } => created(body, subs, out),
                _ => {}
            }
        }
    }
    let mut made = Vec::new();
    created(&deed.writes, &subs, &mut made);
    deed.cases.iter().for_each(|c| created(&c.writes, &subs, &mut made));
    let keyed: Vec<(ReadId, mithaq_ir::KindId, Val)> = deed
        .reads
        .iter()
        .enumerate()
        .filter_map(|(i, r)| match &r.spec {
            mithaq_ir::ReadKind::ByKey { key } if !asked.contains(&(i as u64)) => Some((i as u64, r.kind, norm(key, &subs))),
            _ => None,
        })
        .filter(|(_, k, key)| !made.contains(&(*k, key.clone())))
        .collect();
    if keyed.is_empty() {
        return Vec::new();
    }
    // the reads a list's own writes (not nested ones) raise on
    let raised = |ws: &[Write]| -> Vec<ReadId> {
        let mut out: Vec<ReadId> = Vec::new();
        for w in ws {
            let (kind, key) = match w {
                Write::Set { kind, key, if_absent: None, .. } | Write::Fill { kind, key, .. } | Write::Unset { kind, key, .. } | Write::Delete { kind, key, if_present: false } => (*kind, key),
                _ => continue,
            };
            let k = norm(key, &subs);
            for (r, rk, rkey) in &keyed {
                if *rk == kind && *rkey == k && !out.contains(r) {
                    out.push(*r);
                }
            }
        }
        out
    };
    fn found(r: ReadId) -> Pred {
        Pred::Found { source: mithaq_ir::ReadSource::Top { read: r } }
    }
    fn walk(ws: &mut Vec<Write>, top: bool, raised: &dyn Fn(&[Write]) -> Vec<ReadId>, done: &mut BTreeSet<ReadId>) {
        for w in ws.iter_mut() {
            match w {
                Write::When { cond, body } => {
                    walk(body, false, raised, done);
                    let rs = raised(body);
                    if !rs.is_empty() {
                        let mut ps = vec![cond.clone()];
                        ps.extend(rs.iter().map(|r| found(*r)));
                        *cond = Pred::And { ps };
                        done.extend(rs);
                    }
                }
                Write::Each { body, .. } => walk(body, true, raised, done),
                _ => {}
            }
        }
        if top {
            let rs = raised(ws);
            if !rs.is_empty() {
                // each write wrapped on its own: a branch's `asWritten` reads count its top-level
                // writes, so the list keeps its length
                let cond = if rs.len() == 1 { found(rs[0]) } else { Pred::And { ps: rs.iter().map(|r| found(*r)).collect() } };
                for w in ws.iter_mut() {
                    let inner = std::mem::replace(w, Write::When { cond: cond.clone(), body: Vec::new() });
                    if let Write::When { body, .. } = w {
                        body.push(inner);
                    }
                }
                done.extend(rs);
            }
        }
    }
    let mut done = BTreeSet::new();
    walk(&mut deed.writes, true, &raised, &mut done);
    for c in &mut deed.cases {
        walk(&mut c.writes, true, &raised, &mut done);
    }
    done.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only a request value without the macro's `?` is present; the input map's synthetic entries
    /// (a carried value, a list's length) are not the request's to declare, and the request's value
    /// list never names them.
    #[test]
    fn a_non_optional_request_value_is_present() {
        let inputs: std::collections::BTreeMap<String, FieldId> = [
            ("standing?".to_string(), 0),
            ("pass_days".to_string(), 1),
            ("dependent {\"tag\":\"fact\"}".to_string(), 2),
        ]
        .into_iter()
        .collect();
        assert_eq!(present_inputs(&inputs, ["standing?", "pass_days"]), [1].into_iter().collect());
        assert!(present_inputs(&inputs, ["standing?", "role?"]).is_empty());
    }

    /// A `holds` every disjunct asserts is hoisted beside the `or`, only where the body reads it.
    #[test]
    fn hoist_common_holds() {
        let h = |r, f| holds((r, f));
        let x = Pred::Cmp { l: Box::new(Val::input(1)), op: CmpOp::Eq, r: Box::new(Val::constant(1)) };
        let or = Pred::Or { ps: vec![Pred::And { ps: vec![h(1, 16), x.clone()] }, Pred::And { ps: vec![x.clone(), h(1, 16), h(2, 3)] }] };
        let mut p = or.clone();
        hoist(&mut p, &G::new());
        assert_eq!(p, or, "nothing the body reads: unchanged");
        let mut p = or.clone();
        hoist(&mut p, &[(1, 16), (2, 3)].into_iter().collect());
        assert_eq!(p, Pred::And { ps: vec![h(1, 16), or.clone()] }, "only the atom common to both disjuncts");
        let mut p = Pred::And { ps: vec![x.clone(), or.clone()] };
        hoist(&mut p, &[(1, 16)].into_iter().collect());
        assert_eq!(p, Pred::And { ps: vec![x, Pred::And { ps: vec![h(1, 16), or] }] });
    }
}
