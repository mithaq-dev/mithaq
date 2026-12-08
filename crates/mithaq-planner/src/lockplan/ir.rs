//! The IR renderer: a deed's plan as `mithaq_ir::Claim`s, one arm per term and per target, no
//! wildcard. The plan holds names; [`IrNames`] gives a design's numbering, so the plan serves
//! whole.miq (one shared numbering).
//!
//! Example: `world.lock(Stock::key(item.sku))` inside `for item in req.items` is a lock whose
//! key term is the input `items[*].sku`: it renders as `perItem` over the call list `items`,
//! part `sku` (`ClaimOwner::PerItem`), never as a values lock on an item's field, which no lock
//! can name (`M0303`).

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use mithaq::inspect::{kind_info, DeedTrace, Expr, Outcome, Src, Value};
use mithaq_ir::{ArenaId, Claim, ClaimOwner, FieldId, FnId, GroupingSpec, KindId, ListSpec, Premise, Read, ReadKind, Staged, Val};

use crate::export::env::SharedIds;

use super::reconcile::selection_key_terms;
use super::types::*;

/// A design's numbering, as the renderer needs it.
pub trait IrNames {
    fn kind(&self, name: &str) -> Option<KindId>;
    fn arena(&self, name: &str) -> Option<ArenaId>;
    /// The grouping's index among the kind's declared groupings.
    fn grouping(&self, kind: &str, g: &GroupingSpec) -> Option<u64>;
    fn input(&self, name: &str) -> Option<FieldId>;
    /// A call list: its spec and its parts' names in part order.
    fn list(&self, name: &str) -> Option<(ListSpec, Vec<String>)>;
    fn text(&self, s: &str) -> Option<i64>;
    fn func(&self, name: &str) -> Option<FnId>;
    /// The index of the deed's write at this trace write of path `path` (in its branch's write
    /// list).
    fn write(&self, w: &WriteRef, path: usize) -> Option<u64>;
    /// The key the deed's IR write at this trace write names its record by, made call-only by the
    /// carry service: what a lock on the written record names where the trace's own key is a value
    /// no read of the deed carries.
    fn write_key(&self, _w: &WriteRef, _path: usize) -> Option<Val> {
        None
    }
    /// A value the deed read (a field of a record it read by key), as a lock may name it: the
    /// carry service's input for it, with its `cmp carried eq <source>` premise.
    fn read(&self, _e: &Expr) -> Option<Val> {
        None
    }
    /// Every write of `kind` the deed makes (in every branch) writes a record these values name
    /// (a carried input standing for the value it carries), none of them once per item of a
    /// list: a values claim binds the deed's every write of its kind, not only the branch that
    /// took it (Lean's `writerSkips` on the deed's own writes).
    fn names_own_writes(&self, _kind: KindId, _vals: &[Val]) -> bool {
        true
    }
    /// The deed's carried inputs: a lock naming one is dependent, listed after every call-named
    /// lock (`dependentBeforeCallNamed`).
    fn carried(&self) -> BTreeSet<FieldId> {
        BTreeSet::new()
    }
    /// Some write of the deed updates or deletes the stored record `key` of `kind` (a carried input
    /// standing for the value it carries; an insert is none): where a `groupOf` lock may name it
    /// (`groupOfMisplaced`).
    fn writes_record(&self, _kind: KindId, _key: &Val) -> bool {
        true
    }
    /// Some branch's top-level write `w` is a `whereOp` scan of `kind`: where a `selected` or
    /// `groupOfWhere` lock may name it (`selectedMisplaced`).
    fn scans_at(&self, _kind: KindId, _w: u64) -> bool {
        true
    }
    /// Some branch's top-level write `w` is a keyed set, unset, fill or delete of `kind`: where a
    /// `groupOfTarget` lock may name it.
    fn targets_at(&self, _kind: KindId, _w: u64) -> bool {
        true
    }
    /// The top-level read of `kind` an `each` of the deed goes over (`each(source(rN), ..)`): the
    /// rows a `perRow` lock is per.
    fn row_read(&self, _kind: &str) -> Option<mithaq_ir::ReadId> {
        None
    }
}

/// A key every part of which is a field of the current row of a selection of `kind` (an `each`
/// over it): the fields, by id.
fn row_fields<'a>(es: &[&'a Expr]) -> Option<(&'a str, Vec<FieldId>)> {
    let mut kind = None;
    let mut out = Vec::new();
    for e in es {
        let Expr::Field { src: Src::Elem { kind: k, .. }, field, val: None } = e else { return None };
        if kind.is_some_and(|x: &str| x != k) {
            return None;
        }
        kind = Some(k.as_str());
        out.push(field_id(k, field)?);
    }
    Some((kind?, out))
}

/// Replaces every sub-`Val` equal to `from` with `to` (top-down).
struct ValSubst<'a> {
    from: &'a Val,
    to: &'a Val,
}

impl mithaq_ir::VisitMut for ValSubst<'_> {
    fn visit_val_mut(&mut self, val: &mut Val) {
        if val == self.from {
            *val = self.to.clone();
            return;
        }
        mithaq_ir::visit::walk_val_mut(self, val);
    }
}

fn replace_val(val: &mut Val, from: &Val, to: &Val) {
    use mithaq_ir::VisitMut;
    ValSubst { from, to }.visit_val_mut(val);
}

fn replace_val_in_writes(ws: &mut [mithaq_ir::Write], from: &Val, to: &Val) {
    use mithaq_ir::VisitMut;
    let mut sub = ValSubst { from, to };
    for w in ws {
        sub.visit_write_mut(w);
    }
}

/// A kind's key folded into one value, as the export folds it (`((k₁ pair k₂) pair k₃)`).
pub fn pack(vals: Vec<Val>) -> Val {
    let mut it = vals.into_iter();
    let first = it.next().unwrap_or(Val::Const { n: 0 });
    it.fold(first, |acc, v| Val::bin(mithaq_ir::BinOp::Pair, acc, v))
}

/// A record key's expressions in the kind's key order (the order the packed key folds them in).
fn key_order<'a>(kind: &str, key: &'a [(String, Expr)]) -> Vec<&'a Expr> {
    match kind_info(kind) {
        Some(info) if info.key.len() == key.len() => info.key.iter().filter_map(|k| key.iter().find(|(c, _)| c == k).map(|(_, e)| e)).collect(),
        _ => key.iter().map(|(_, e)| e).collect(),
    }
}

/// A field's id: its position among its kind's fields.
pub fn field_id(kind: &str, f: &str) -> Option<FieldId> {
    kind_info(kind)?.fields.iter().position(|(x, _)| *x == f).map(|i| i as FieldId)
}

/// A request list's item input (`items[*].sku`): the list and the part.
fn item(e: &Expr) -> Option<(&str, &str)> {
    let Expr::Input(n) = e else { return None };
    let (list, rest) = n.split_once("[*]")?;
    Some((list, rest.strip_prefix('.').unwrap_or(rest)))
}

fn value(names: &dyn IrNames, e: &Expr) -> Result<Val, String> {
    // a key field of the record read by that key is the key's value: no read needed
    if let Expr::Field { src: mithaq::inspect::Src::Rec { key, .. }, field, val: None } = e {
        if let Some((_, k)) = key.iter().find(|(c, _)| c == field) {
            return value(names, k);
        }
    }
    match (e, e.val()) {
        (Expr::Input(n), _) if item(e).is_none() => names.input(n).map(Val::input).ok_or_else(|| format!("input {n} not in the design")),
        (_, Some(Value::Int(n))) => Ok(Val::Const { n }),
        (_, Some(Value::Bool(b))) => Ok(Val::Const { n: b as i64 }),
        (_, Some(Value::Text(s))) => names.text(&s).map(|n| Val::Const { n }).ok_or_else(|| format!("text {s:?} not in the design")),
        // an absent value, as the design's writes write it
        (_, Some(Value::Null)) => Ok(Val::Const { n: 0 }),
        (Expr::Input(n), _) => Err(format!("an item of a list ({n}) outside a perItem lock")),
        (x, _) => names.read(x).map(Ok).unwrap_or_else(|| match x {
            // a call or a sum over values a lock may name (`next_ver(doc.ver)`, `doc.ver + 1`):
            // the same call or sum over them, as the export writes it
            Expr::Call { name, args, .. } => {
                let fn_id = names.func(name).ok_or_else(|| format!("function {name} not in the design"))?;
                Ok(Val::Apply { fn_id, args: args.iter().map(|a| value(names, a)).collect::<Result<_, _>>()? })
            }
            Expr::Bin { op, l, r } => Ok(Val::bin(crate::export::expr::map_bin_op(*op), value(names, l)?, value(names, r)?)),
            // Each value below names no lock in the IR: the store takes the lock, the checker does
            // not see it (`unnamed_locks` in spans.json says why, under the deed's `M0301`).
            //
            // a field of a record no read of the design's deed carries (`names.read` above)
            Expr::Field { .. } => Err(format!("a value the deed read ({x:?}): no read of the deed's carries it")),
            // a fold of a selection (`sel.len()`, a sum): a lock's value holds no aggregate
            Expr::Agg { .. } => Err(format!("a value the deed read ({x:?}): a fold of a selection, which a lock cannot name")),
            // one of two values by a question (`Few::select`, a `coalesce`): the lock is on either
            // group, and a lock's value holds no question; lock each value's group in its branch
            Expr::If { .. } => Err(format!("a value the deed read ({x:?}): one of two values by a question; lock each one's group")),
            // the value a field holds at the commit: a write's to read, never a lock's
            Expr::Old => Err(format!("a value the deed read ({x:?}): the stored value at the commit")),
            // a literal that is a list (the others are constants above): no one group
            Expr::Lit(_) => Err(format!("a value the deed read ({x:?}): a list, which names no one group")),
            // an input is named above, or refused as an item outside a per-item lock
            Expr::Input(n) => Err(format!("input {n} not in the design")),
        }),
    }
}

fn term(names: &dyn IrNames, t: &Term) -> Result<Val, String> {
    match t {
        Term::Given(e) => value(names, e),
        Term::Through(e) => Err(format!("a join pin's value through its target ({e:?}): no call value")),
        Term::Call { name, args } => {
            let fn_id = names.func(name).ok_or_else(|| format!("function {name} not in the design"))?;
            Ok(Val::Apply { fn_id, args: args.iter().map(|a| value(names, a)).collect::<Result<_, _>>()? })
        }
    }
}

/// The grouping spec of a lock's granularity, by field ids.
pub fn grouping_spec(names: &dyn IrNames, kind: &str, g: &Granularity) -> Result<GroupingSpec, String> {
    let f = |k: &str, c: &str| field_id(k, c).ok_or_else(|| format!("field {k}.{c}"));
    match g {
        Granularity::Key => Ok(GroupingSpec::ByKey),
        Granularity::WholeKind => Ok(GroupingSpec::WholeKind),
        Granularity::Fields { cols, call: None } => Ok(GroupingSpec::ByFields { fields: cols.iter().map(|c| f(kind, c)).collect::<Result<_, _>>()?, by_fn: None }),
        Granularity::Fields { cols, call: Some(k) } => {
            let name = k.split_once('(').map(|(n, _)| n).unwrap_or(k);
            let by_fn = names.func(name).ok_or_else(|| format!("function {name} not in the design"))?;
            Ok(GroupingSpec::ByFields { fields: cols.iter().map(|c| f(kind, c)).collect::<Result<_, _>>()?, by_fn: Some(by_fn) })
        }
        Granularity::Join { col, target, target_col } => Ok(GroupingSpec::ByJoin { field: f(kind, col)?, target: names.kind(target).ok_or_else(|| format!("kind {target}"))?, target_field: f(target, target_col)? }),
    }
}

/// A list-item lock: every term an item input of one list.
fn per_item(names: &dyn IrNames, es: &[&Expr]) -> Option<Result<ClaimOwner, String>> {
    let items: Option<Vec<(&str, &str)>> = es.iter().map(|e| item(e)).collect();
    let items = items.filter(|v| !v.is_empty())?;
    let list = items[0].0;
    if items.iter().any(|(l, _)| *l != list) {
        return Some(Err("items of two lists in one lock".into()));
    }
    Some((|| {
        let (spec, parts) = names.list(list).ok_or_else(|| format!("call list {list} not in the design"))?;
        let parts = items.iter().map(|(_, p)| parts.iter().position(|x| x == p).map(|i| i as FieldId).ok_or_else(|| format!("part {list}[*].{p}"))).collect::<Result<_, _>>()?;
        Ok(ClaimOwner::PerItem { list: spec, parts })
    })())
}

fn owner(names: &dyn IrNames, l: &PlannedLock, grouping: u64, kind: KindId) -> Result<ClaimOwner, String> {
    let path = l.branches.iter().next().copied().unwrap_or(0);
    let write = |w: &WriteRef| names.write(w, path).ok_or_else(|| format!("write at {} not mapped to the deed's writes", w.at));
    let given = |ts: &[Term]| -> Result<ClaimOwner, String> {
        let es: Vec<&Expr> = ts.iter().filter_map(|t| if let Term::Given(e) = t { Some(e) } else { None }).collect();
        if es.len() == ts.len() {
            if let Some(o) = per_item(names, &es) {
                return o;
            }
            // (I14) a key from each row of a selection an `each` goes over: one granule per row
            if let Some((kind, fields)) = row_fields(&es) {
                let read = names.row_read(kind).ok_or_else(|| format!("the rows of {kind}: no `each` over a read of them"))?;
                return Ok(ClaimOwner::PerRow { read, vals: fields.into_iter().map(|f| Val::slot(0, f)).collect() });
            }
        }
        let vals: Vec<Val> = ts.iter().map(|t| term(names, t)).collect::<Result<_, _>>()?;
        // a record's key is one value: a composite key folded as the export folds it
        Ok(ClaimOwner::Values { vals: if l.granularity == Granularity::Key && vals.len() > 1 { vec![pack(vals)] } else { vals } })
    };
    let set = |s: &[(String, Expr)]| -> Result<Vec<(FieldId, Val)>, String> { s.iter().map(|(c, e)| Ok((field_id(&l.kind, c).ok_or_else(|| format!("field {c}"))?, value(names, e)?))).collect() };
    // the whole kind's key, however the store finds the record: one granule, no value
    if l.granularity == Granularity::WholeKind {
        return Ok(ClaimOwner::Values { vals: vec![] });
    }
    match &l.target {
        LockTarget::Values(ts) => given(ts),
        LockTarget::Record { key } => {
            // A record found by a unique lookup / `.first()` carries its key as `orderStatistic(r, nth(0))`
            // (field -1) on its IR write; prefer `write_key` so the lock and write share that exact key.
            let from_agg = key.iter().any(|(_, e)| matches!(e, Expr::Field { src: Src::Aggregate { .. }, .. }));
            if from_agg {
                if let Origin::Write(w) = &l.origin {
                    if l.granularity == Granularity::Key {
                        if let Some(k) = names.write_key(w, path) {
                            return Ok(ClaimOwner::Values { vals: vec![k] });
                        }
                    }
                }
            }
            given(&key_order(&l.kind, key).into_iter().map(|e| Term::Given(e.clone())).collect::<Vec<_>>()).or_else(|why| match &l.origin {
                // the written record, as the deed's write names it
                Origin::Write(w) if l.granularity == Granularity::Key => names.write_key(w, path).map(|k| ClaimOwner::Values { vals: vec![k] }).ok_or(why),
                _ => Err(why),
            })
        }
        LockTarget::SelectionKey(sel) => given(&selection_key_terms(sel).ok_or_else(|| format!("selection {} at {}: its key is not pinned to values", sel.kind, sel.site))?),
        LockTarget::SelectionRows { write: Some(w), .. } => Ok(ClaimOwner::Selected { write: write(w)? }),
        LockTarget::SelectionRows { write: None, sel } => Err(format!("the records of {} at {}: no claim form", sel.kind, sel.site)),
        LockTarget::SelectionGroups { write: w, .. } => Ok(ClaimOwner::GroupOfWhere { write: write(w)?, grouping }),
        LockTarget::StoredGroup { write: w, key, set: s } => {
            // the record as the deed's write names it (its key's values, or the write's own key
            // carried), and the write's place where a keyed write of the kind is there
            let named = |k: &Val| names.writes_record(kind, k);
            let keyed = key_order(&l.kind, key).into_iter().map(|e| value(names, e)).collect::<Result<Vec<_>, _>>().ok().filter(|v| !v.is_empty()).map(pack).filter(named).or_else(|| names.write_key(w, path).filter(named));
            let at = names.write(w, path).filter(|i| names.targets_at(kind, *i));
            let carried = |k: &Val| matches!(k, Val::Atom { a: mithaq_ir::Atom::Input { field } } if names.carried().contains(field));
            match (keyed, at) {
                // a record a read found (its key carried): by the write's place
                (Some(k), Some(i)) if carried(&k) => Ok(ClaimOwner::GroupOfTarget { kind, write: i, grouping, set: set(s)? }),
                (Some(k), _) => Ok(ClaimOwner::GroupOf { kind, key: k, grouping, set: set(s)? }),
                (None, Some(i)) => Ok(ClaimOwner::GroupOfTarget { kind, write: i, grouping, set: set(s)? }),
                // a group every field of which is part of the record's key: the key's values name
                // it, however the deed writes the record
                (None, None) => match &l.granularity {
                    Granularity::Fields { cols, call: None } if s.is_empty() && cols.iter().all(|c| key.iter().any(|(k, _)| k == c)) => {
                        let ts: Vec<Term> = cols.iter().filter_map(|c| key.iter().find(|(k, _)| k == c).map(|(_, e)| Term::Given(e.clone()))).collect();
                        given(&ts)
                    }
                    _ => Err("the stored group of a record no keyed write of the deed's names (`groupOfTargetMisplaced`)".into()),
                },
            }
        }
        LockTarget::PerItem { cols, .. } => per_item(names, &cols.iter().map(|(_, e)| e).collect::<Vec<_>>()).unwrap_or_else(|| Err("the records of a group write: no list named".into())),
        // the IR writes a take as a set of one part of the pool (and the taken record's insert):
        // where the lock's values are the pool's own (`among`), every part the store may pick is
        // in the group that part is in, so the set's own target names it. A shape over the
        // picked part's fields names each part's group apart: no claim form.
        LockTarget::TakeParts { write: w, vals, .. } if vals.iter().all(|(_, part)| !part) => {
            let i = write(w)?;
            if names.targets_at(kind, i) {
                Ok(ClaimOwner::GroupOfTarget { kind, write: i, grouping, set: vec![] })
            } else {
                Err("the parts a pool's take may pick: no claim form".into())
            }
        }
        LockTarget::TakeParts { .. } => Err("the parts a pool's take may pick: no claim form".into()),
    }
}

/// One lock's claims (a moving write's stored group names two: the group as stored, and the group
/// with the moved fields at their new values, as the store takes both), or why the IR cannot name
/// it.
pub fn claims(names: &dyn IrNames, l: &PlannedLock) -> Result<Vec<Claim>, String> {
    match &l.target {
        LockTarget::StoredGroup { write, key, set } if !set.is_empty() && l.granularity != Granularity::WholeKind => {
            let old = PlannedLock { target: LockTarget::StoredGroup { write: write.clone(), key: key.clone(), set: vec![] }, ..l.clone() };
            let old = claim(names, &old)?;
            // a new group the design cannot name: the group as stored alone (fewer than the store)
            let Ok(mut new) = claim(names, l) else { return Ok(vec![old]) };
            // (Lean `setHeldAt`: a `groupOf` move is credited where it leaves some grouping field
            // as stored) the group entered with every field of its grouping set: those values
            if let (ClaimOwner::GroupOf { set, .. }, Granularity::Fields { cols, call: None }) = (&new.owner, &l.granularity) {
                let vals: Option<Vec<Val>> = cols.iter().map(|c| field_id(&l.kind, c).and_then(|f| set.iter().find(|(x, _)| *x == f)).map(|(_, v)| v.clone())).collect();
                if let Some(vals) = vals.filter(|_| set.len() == cols.len()) {
                    new.owner = ClaimOwner::Values { vals };
                }
            }
            Ok(vec![old, new])
        }
        LockTarget::StoredGroup { .. } | LockTarget::Values(_) | LockTarget::Record { .. } | LockTarget::SelectionKey(_) | LockTarget::SelectionRows { .. } | LockTarget::SelectionGroups { .. } | LockTarget::PerItem { .. } | LockTarget::TakeParts { .. } => Ok(vec![claim(names, l)?]),
    }
}

/// One claim of one lock, or why the IR cannot name it.
pub fn claim(names: &dyn IrNames, l: &PlannedLock) -> Result<Claim, String> {
    let kind = names.kind(&l.kind).ok_or_else(|| format!("kind {} not in the design", l.kind))?;
    let arena = names.arena(&l.arena).ok_or_else(|| format!("arena {}", l.arena))?;
    let spec = grouping_spec(names, &l.kind, &l.granularity)?;
    let grouping = names.grouping(&l.kind, &spec).ok_or_else(|| format!("grouping {spec:?} of {} undeclared", l.kind))?;
    let owner = owner(names, l, grouping, kind)?;
    let (shared, intent) = match l.mode {
        LockMode::Exclusive => (false, false),
        LockMode::Shared => (true, false),
        LockMode::Intent => (true, true),
    };
    Ok(Claim { arena, kind, grouping, owner, shared, fields: None, intent })
}

/// What the renderer made of a deed's plan.
#[derive(Clone, Debug, Default)]
pub struct Rendered {
    pub claims: Vec<Claim>,
    /// The lock each claim renders (the first one, where two render the same claim).
    pub sources: Vec<PlannedLock>,
    /// Exported locks the renderer could not name in this design, and why.
    pub unnamed: Vec<(PlannedLock, String)>,
    /// Locks the store takes and the IR does not claim.
    pub store_only: Vec<PlannedLock>,
}

/// A deed's claims in the whole design, in the plan's order, each once.
/// With `demand`, a writer's lock is claimed only where a holder's claim is owed it.
pub fn to_claims(names: &dyn IrNames, plan: &DeedLockPlan, demand: Option<&super::Demand>) -> Rendered {
    render(names, plan, demand)
}

fn render(names: &dyn IrNames, plan: &DeedLockPlan, demand: Option<&super::Demand>) -> Rendered {
    let mut out = Rendered::default();
    // (writer) the claims Lean makes every writer of their kind respect (not intent, or naming a
    // carried input): kept only where, together, they name every record the deed writes of the
    // kind (one branch's lock binds the deed's every branch)
    let mut owing: Vec<(PlannedLock, Vec<Claim>)> = Vec::new();
    for l in &plan.locks {
        match &l.exported {
            Exported::StoreOnly(_) => out.store_only.push(l.clone()),
            Exported::Claim => match claims(names, l).and_then(|cs| match demand {
                Some(d) if l.role == Role::Writer && !d.demanded(l) => Err("a writer's lock no holder claims".into()),
                _ => Ok(cs),
            }) {
                // a deed's lock on the records its write selects names a scan
                Ok(cs) if cs.iter().any(|c| matches!(c.owner, ClaimOwner::Selected { write } | ClaimOwner::GroupOfWhere { write, .. } if !names.scans_at(c.kind, write))) => {
                    out.unnamed.push((l.clone(), "the records a loop writes: no scan to name (`selectedMisplaced`)".into()));
                }
                Ok(cs) => {
                    let carried = names.carried();
                    let owes = |c: &Claim| matches!(&c.owner, ClaimOwner::Values { vals } if !c.intent || vals.iter().any(|v| matches!(v, Val::Atom { a: mithaq_ir::Atom::Input { field } } if carried.contains(field))));
                    // a write's lock, a holder's too where it keeps the path's read of the record (I17)
                    if matches!(l.origin, Origin::Write(_)) && cs.iter().any(owes) {
                        owing.push((l.clone(), cs));
                        continue;
                    }
                    for c in cs {
                        if !out.claims.contains(&c) {
                            out.claims.push(c);
                            out.sources.push(l.clone());
                        }
                    }
                }
                Err(why) => out.unnamed.push((l.clone(), why)),
            },
        }
    }
    let kinds: BTreeSet<KindId> = owing.iter().flat_map(|(_, cs)| cs.iter().map(|c| c.kind)).collect();
    for k in kinds {
        // the whole kind's lock names every record of it, each item's too (Lean's `wholeKindHeld`:
        // a deed's writes under it skip no lock): no write of the deed escapes it
        let (whole, of_kind): (Vec<&(PlannedLock, Vec<Claim>)>, Vec<_>) = owing.iter().filter(|(_, cs)| cs.iter().any(|c| c.kind == k)).partition(|(l, _)| l.granularity == Granularity::WholeKind);
        for (l, c) in whole.iter().flat_map(|(l, cs)| cs.iter().map(move |c| (l, c))) {
            if !out.claims.contains(c) {
                out.claims.push(c.clone());
                out.sources.push(l.clone());
            }
        }
        if of_kind.is_empty() {
            continue;
        }
        // key locks name records; a group's lock only asks that no write runs once per item
        let keys: Vec<Val> = of_kind.iter().filter(|(l, _)| l.granularity == Granularity::Key).flat_map(|(_, cs)| cs.iter()).filter_map(|c| match &c.owner {
            ClaimOwner::Values { vals } if vals.len() == 1 => Some(vals[0].clone()),
            _ => None,
        }).collect();
        let keyed = of_kind.iter().any(|(l, _)| l.granularity == Granularity::Key);
        if names.names_own_writes(k, if keyed { &keys } else { &[] }) && (!keyed || !keys.is_empty()) {
            for (l, c) in of_kind.iter().flat_map(|(l, cs)| cs.iter().map(move |c| (l, c))) {
                if !out.claims.contains(c) {
                    out.claims.push(c.clone());
                    out.sources.push(l.clone());
                }
            }
        } else {
            for (l, _) in of_kind {
                out.unnamed.push((l.clone(), "a writer's lock its deed's other writes of the kind would not respect (one branch's lock binds them all)".into()));
            }
        }
    }
    // (`dependentBeforeCallNamed`) every call-named lock before every lock naming a carried input
    let carried = names.carried();
    let dependent = |c: &Claim| matches!(&c.owner, ClaimOwner::Values { vals } if vals.iter().any(|v| matches!(v, Val::Atom { a: mithaq_ir::Atom::Input { field } } if carried.contains(field))));
    let mut both: Vec<(Claim, PlannedLock)> = std::mem::take(&mut out.claims).into_iter().zip(std::mem::take(&mut out.sources)).collect();
    // (I14) a `perRow` lock after the lock that keeps its rows
    both.sort_by_key(|(c, _)| (dependent(c), matches!(c.owner, ClaimOwner::PerRow { .. })));
    (out.claims, out.sources) = both.into_iter().unzip();
    out
}

/// (I8, I10) One lock list's modes resolved, as Postgres takes one key once in its strongest mode:
/// a shared claim beside an exclusive claim of the same granule is dropped, and so is an intent
/// claim Lean would pair with a non-intent claim of its grouping (`lockModesOverlap`,
/// `wf_check::would_overlap_lock_modes`). Both leave the IR claiming less than the store takes.
pub fn resolve_modes(claims: &mut Vec<Claim>) {
    let mut seen = Vec::new();
    claims.retain(|c| !seen.contains(c) && {
        seen.push(c.clone());
        true
    });
    let all = claims.clone();
    // a shared (or intent) claim on the very granule an exclusive claim holds adds nothing: the
    // store takes that key once, exclusive
    claims.retain(|c| !(c.shared && all.iter().any(|o| !o.shared && !o.intent && o.arena == c.arena && o.kind == c.kind && o.grouping == c.grouping && o.owner == c.owner && o.fields == c.fields)));
    let firm: Vec<Claim> = claims.iter().filter(|c| !c.intent).cloned().collect();
    claims.retain(|c| !c.intent || !crate::export::wf_check::would_overlap_lock_modes(&firm, c));
}

/// Top-down granularity rank for `coarseCredit`: `WholeKind` before coarser `ByFields` (fewer
/// pinned fields first), before function-keyed `ByFields`, `ByJoin`, and `ByKey`.
fn granularity_rank(groupings: &BTreeMap<KindId, Vec<GroupingSpec>>, c: &Claim) -> (u8, usize) {
    match groupings.get(&c.kind).and_then(|gs| gs.get(c.grouping as usize)) {
        Some(GroupingSpec::WholeKind) => (0, 0),
        Some(GroupingSpec::ByFields { fields, by_fn: None }) => (1, fields.len()),
        Some(GroupingSpec::ByFields { fields, by_fn: Some(_) }) => (2, fields.len()),
        Some(GroupingSpec::ByJoin { .. }) => (3, 0),
        Some(GroupingSpec::ByKey) | None => (4, 0),
    }
}

/// The claims of a design after the plan's are rendered into it: (I16) a lock on a kind's key
/// columns is a key lock where the kind is read by key (`export::pk`), then every lock list's
/// modes resolved.
pub fn canonicalize(design: &mut mithaq_ir::Design, shared: &SharedIds) {
    crate::export::pk::apply(design, shared);
    let groupings: BTreeMap<KindId, Vec<GroupingSpec>> = design.kinds.iter().map(|k| (k.kind, k.groupings.clone())).collect();
    for d in &mut design.deeds {
        resolve_modes(&mut d.protections.pessimistic);
        // `pk::apply` can rewrite a `groupOf` lock naming a carried key into a `Values` lock;
        // re-order so every call-named lock still precedes every dependent lock
        // (`dependentBeforeCallNamed`), `perRow` locks stay after their row-keeping locks (I14),
        // and coarser groupings (`wholeKind`, then narrower `byFields`) precede finer ones on the
        // same kind (`coarseCredit`).
        let carried: BTreeSet<FieldId> = d.staged.iter().map(|s| s.input).collect();
        // Preserve the existing cross-kind order while sorting coarser before finer within each
        // `(dependent, per_row, arena, kind)` group.
        let mut kind_slot: BTreeMap<(bool, bool, ArenaId, KindId), usize> = BTreeMap::new();
        for c in &d.protections.pessimistic {
            let k = (crate::export::wf_check::dependent_lock(&carried, c), matches!(c.owner, ClaimOwner::PerRow { .. }), c.arena, c.kind);
            let next = kind_slot.len();
            kind_slot.entry(k).or_insert(next);
        }
        d.protections.pessimistic.sort_by_key(|c| {
            let dep = crate::export::wf_check::dependent_lock(&carried, c);
            let per_row = matches!(c.owner, ClaimOwner::PerRow { .. });
            let slot = kind_slot[&(dep, per_row, c.arena, c.kind)];
            (dep, per_row, slot, granularity_rank(&groupings, c))
        });
    }
    for b in &mut design.others {
        resolve_modes(&mut b.protections.pessimistic);
    }
}

/// A design's numbering from what its export kept: the shared ids, the kinds' declared groupings,
/// one deed's inputs and call lists, its writes by trace site, and its reads for the carry service.
pub struct DesignNames<'a> {
    pub shared: &'a SharedIds,
    pub groupings: BTreeMap<KindId, Vec<GroupingSpec>>,
    pub inputs: &'a BTreeMap<String, FieldId>,
    pub lists: &'a BTreeMap<String, (ListSpec, Vec<String>)>,
    /// (trace site, occurrence among a branch's writes at that site) -> the write's index in its
    /// branch's write list.
    pub writes: BTreeMap<(String, usize), u64>,
    /// (trace site, position among its path's writes) -> occurrence at that site on the path.
    pub ranks: BTreeMap<(String, usize), usize>,
    pub carry: RefCell<Carry>,
    /// The deed's writes, every branch's (Lean's `deedWritesLocked`).
    pub own: Vec<mithaq_ir::Write>,
    /// (path, position among its writes) -> its IR write: (index in its branch's list where it is
    /// a top-level write, its key).
    pub aligned: BTreeMap<(usize, usize), (Option<u64>, Option<Val>)>,
    /// Each branch's top-level writes: the deed's own, then each case's.
    pub branch_writes: Vec<Vec<mithaq_ir::Write>>,
}

/// One IR write list flattened through its `when`s: (kind, key, top-level index where not nested,
/// an `each`, an insert or a keyed set/unset/fill/delete where it is one of those), an `each`
/// followed by its body's writes.
type Flat = (Option<KindId>, Option<Val>, Option<u64>, bool, Option<bool>);

fn flatten(ws: &[mithaq_ir::Write]) -> Vec<Flat> {
    use mithaq_ir::{Visit, Write as Wr};
    fn first_kind(w: &Wr) -> Option<KindId> {
        struct FirstKind(Option<KindId>);
        impl Visit for FirstKind {
            fn visit_kind_id(&mut self, kind: KindId) {
                if self.0.is_none() {
                    self.0 = Some(kind);
                }
            }
        }
        let mut f = FirstKind(None);
        f.visit_write(w);
        f.0
    }
    fn go(ws: &[mithaq_ir::Write], top: bool, out: &mut Vec<Flat>) {
        for (i, w) in ws.iter().enumerate() {
            let at = top.then_some(i as u64);
            match w {
                Wr::When { body, .. } => go(body, false, out),
                Wr::Insert { kind, key, .. } => out.push((Some(*kind), Some(key.clone()), at, false, Some(true))),
                Wr::Set { kind, key, .. } | Wr::Delete { kind, key, .. } | Wr::Unset { kind, key, .. } | Wr::Fill { kind, key, .. } => out.push((Some(*kind), Some(key.clone()), at, false, Some(false))),
                Wr::Each { body, .. } => {
                    out.push((first_kind(w), None, at, true, None));
                    go(body, false, out);
                }
                w => out.push((first_kind(w), None, at, false, None)),
            }
        }
    }
    let mut out = Vec::new();
    go(ws, true, &mut out);
    out
}

/// A trace write's key, part by part, where a part is a request value or a constant (`None`: a
/// value the deed read, which any IR key part may be).
type KeyParts = Option<Vec<Option<Val>>>;

/// An IR key matches a trace key's known parts: the parts folded as the export folds them.
fn key_fits(ir: &Val, parts: &[Option<Val>]) -> bool {
    fn fits(ir: &Val, want: &Option<Val>) -> bool {
        want.as_ref().is_none_or(|w| w == ir)
    }
    match parts {
        // a key the deed read whole (a record a selection found) fits a key read whole
        ps if ps.iter().all(Option::is_none) => true,
        [] => true,
        [one] => fits(ir, one),
        [rest @ .., last] => match ir {
            Val::Bin { op: mithaq_ir::BinOp::Pair, l, r } => fits(r, last) && key_fits(l, rest),
            _ => false,
        },
    }
}

/// A path's writes against one flattened IR list, in order: each trace write is the next IR write
/// of its kind and form (an insert an insert, a keyed set or delete never one) whose key fits the
/// write's known key parts, and the IR writes of its kind and key right after it are its other
/// fields' sets. The form matters where a key is a value the deed read (it fits any key): an
/// update of the record a lookup found is not the fallback's insert of a call-named key. A pool's
/// take is its part's set, then the taken record's insert (its fourth element, the taken kind).
fn align(ws: &[(Option<KindId>, KeyParts, Option<bool>, Option<KindId>)], flat: &[Flat]) -> Option<Vec<usize>> {
    let mut out = Vec::new();
    let mut at = 0;
    // a write the path skips is one under a `when` it did not enter, never an unconditional one
    let skippable = |from: usize, to: usize| flat[from..to].iter().all(|(k, _, top, _, _)| top.is_none() || k.is_none());
    for (k, parts, form, taken) in ws {
        let Some(i) = (at..flat.len()).find(|&i| flat[i].0 == *k && k.is_some() && form.zip(flat[i].4).is_none_or(|(a, b)| a == b) && match (&flat[i].1, parts) {
            (Some(key), Some(parts)) => key_fits(key, parts),
            _ => true,
        }) else {
            return None;
        };
        if !skippable(at, i) {
            return None;
        }
        // a keyed write of a loop's body (the trace writes it once, per item): the loop's own write
        let i = match (flat[i].3, parts) {
            (true, Some(parts)) => (i + 1..flat.len()).take_while(|&j| flat[j].2.is_none()).find(|&j| flat[j].0 == *k && form.zip(flat[j].4).is_none_or(|(a, b)| a == b) && flat[j].1.as_ref().is_some_and(|key| key_fits(key, parts))).unwrap_or(i),
            _ => i,
        };
        out.push(i);
        at = i + 1;
        while at < flat.len() && flat[at].0 == flat[i].0 && flat[at].1.is_some() && flat[at].1 == flat[i].1 {
            at += 1;
        }
        // a take's taken record: the insert right after its part's set
        if taken.is_some() && at < flat.len() && flat[at].0 == *taken {
            at += 1;
        }
        // a write of many records (a list replaced, a selection's records): every IR write of its
        // kind that follows is its own (a delete and an insert per item)
        if parts.is_none() {
            while at < flat.len() && flat[at].0 == *k {
                at += 1;
            }
        }
    }
    skippable(at, flat.len()).then_some(out)
}

/// The carry service's state for one deed: its reads, its dependent entries (those it had, then
/// the new ones) and their premises, and the next free input.
#[derive(Clone, Debug, Default)]
pub struct Carry {
    pub reads: Vec<Read>,
    pub staged: Vec<Staged>,
    pub had: usize,
    pub premises: Vec<Premise>,
    pub next: FieldId,
    pub made: Vec<String>,
}

impl Carry {
    /// The carry state of `deed`: its reads and dependent entries, inputs from the first free one.
    pub fn of(deed: &mithaq_ir::Deed) -> Carry {
        Carry { reads: deed.reads.clone(), staged: deed.staged.clone(), had: deed.staged.len(), premises: Vec::new(), next: crate::export::carry::next_input(deed), made: Vec::new() }
    }

    /// The dependent entries and premises made, written into `deed` (after its claims); each
    /// write that names the carried value of an entry a claim names names its input instead (Lean's `sameKey` is syntactic: the
    /// lock and the write must name the record alike, and the premise makes them equal).
    pub fn apply(&self, deed: &mut mithaq_ir::Deed) {
        deed.staged.extend(self.staged[self.had..].iter().cloned());
        for p in &self.premises {
            if !deed.premises.contains(p) {
                deed.premises.push(p.clone());
            }
        }
        // every entry a claim names, the deed's earlier ones too
        let claim_inputs: BTreeSet<FieldId> = {
            use mithaq_ir::{visit::walk_val, Atom, Visit};
            struct ClaimInputs(BTreeSet<FieldId>);
            impl Visit for ClaimInputs {
                fn visit_val(&mut self, val: &Val) {
                    if let Val::Atom { a: Atom::Input { field } } = val {
                        self.0.insert(*field);
                    }
                    walk_val(self, val);
                }
            }
            let mut ci = ClaimInputs(BTreeSet::new());
            for c in &deed.protections.pessimistic {
                ci.visit_claim(c);
            }
            ci.0
        };
        for s in self.staged.iter().filter(|s| claim_inputs.contains(&s.input)) {
            let (from, to) = (crate::export::carry::source_form(s), Val::input(s.input));
            replace_val_in_writes(&mut deed.writes, &from, &to);
            for c in &mut deed.cases {
                replace_val_in_writes(&mut c.writes, &from, &to);
            }
        }
    }
}

impl IrNames for DesignNames<'_> {
    fn kind(&self, name: &str) -> Option<KindId> {
        self.shared.kinds.get(name).copied()
    }
    fn arena(&self, name: &str) -> Option<ArenaId> {
        self.shared.arenas.get(name).copied()
    }
    fn grouping(&self, kind: &str, g: &GroupingSpec) -> Option<u64> {
        let gs = self.groupings.get(&self.kind(kind)?)?;
        // a kind that lists no grouping has one: by key
        if gs.is_empty() && *g == GroupingSpec::ByKey {
            return Some(0);
        }
        gs.iter().position(|x| x == g).map(|i| i as u64)
    }
    fn input(&self, name: &str) -> Option<FieldId> {
        self.inputs.get(name).copied()
    }
    fn list(&self, name: &str) -> Option<(ListSpec, Vec<String>)> {
        self.lists.get(name).cloned()
    }
    fn text(&self, s: &str) -> Option<i64> {
        self.shared.texts.get(s).copied()
    }
    fn func(&self, name: &str) -> Option<FnId> {
        self.shared.fns.get(name).copied()
    }
    fn write(&self, w: &WriteRef, path: usize) -> Option<u64> {
        if let Some((top, _)) = self.aligned.get(&(path, w.index)) {
            return *top;
        }
        let rank = self.ranks.get(&(w.at.clone(), w.index)).copied().unwrap_or(0);
        self.writes.get(&(w.at.clone(), rank)).or_else(|| self.writes.get(&(w.at.clone(), 0))).copied()
    }
    fn write_key(&self, w: &WriteRef, path: usize) -> Option<Val> {
        let mut v = self.aligned.get(&(path, w.index))?.1.clone()?;
        let mut c = self.carry.borrow_mut();
        let Carry { staged, premises, next, made, reads, .. } = &mut *c;
        crate::export::carry::rewrite(&mut v, staged, premises, reads.len(), next, made);
        crate::export::carry::call_only(&v).then_some(v)
    }
    fn read(&self, e: &Expr) -> Option<Val> {
        let (kind, field, mut v) = match e {
            Expr::Field { src: Src::Rec { kind, key }, field, .. } => {
                let k = self.kind(kind)?;
                let key = pack(key_order(kind, key).into_iter().map(|x| value(self, x)).collect::<Result<_, _>>().ok()?);
                let f = field_id(kind, field)?;
                let c = self.carry.borrow();
                let r = c.reads.iter().position(|r| r.kind == k && r.spec == ReadKind::ByKey { key: key.clone() })?;
                (kind.as_str(), field.as_str(), Val::Atom { a: mithaq_ir::Atom::Fact { read: r as u64, field: f } })
            }
            Expr::Field { src: Src::Aggregate { sel, order: None }, field, .. } => {
                let k = self.kind(&sel.kind)?;
                let f = field_id(&sel.kind, field)?;
                let c = self.carry.borrow();
                // Prefer an existing staged entry carrying this `.first()` lookup's field.
                let staged_matches: Vec<FieldId> = c
                    .staged
                    .iter()
                    .filter(|s| {
                        s.field == f
                            && matches!(s.pick, Some(mithaq_ir::PickOp::Order(_)))
                            && c.reads.get(s.read as usize).is_some_and(|r| r.kind == k)
                    })
                    .map(|s| s.input)
                    .collect();
                if staged_matches.len() == 1 {
                    return Some(Val::input(staged_matches[0]));
                }
                // Otherwise find the matching `.first()` (limit-1) query read of kind `k`.
                let is_limit_one = |r: &Read| {
                    matches!(
                        &r.spec,
                        ReadKind::Select { q: mithaq_ir::Query::Limit { n, .. } }
                            if matches!(n.as_ref(), Val::Const { n: 1 })
                    )
                };
                let query_reads: Vec<usize> = c
                    .reads
                    .iter()
                    .enumerate()
                    .filter(|(_, r)| r.kind == k && matches!(r.spec, ReadKind::Select { .. }))
                    .map(|(i, _)| i)
                    .collect();
                let r = query_reads
                    .iter()
                    .copied()
                    .find(|&i| is_limit_one(&c.reads[i]))
                    .or_else(|| (query_reads.len() == 1).then(|| query_reads[0]))?;
                let v = Val::OrderStatistic {
                    source: mithaq_ir::ReadSource::Top { read: r as u64 },
                    op: mithaq_ir::OrderStatisticOp::Nth { index: Box::new(Val::Const { n: 0 }) },
                    field: Some(f),
                };
                (sel.kind.as_str(), field.as_str(), v)
            }
            _ => return None,
        };
        let mut c = self.carry.borrow_mut();
        let fact = v.clone();
        let Carry { staged, premises, next, made, reads, .. } = &mut *c;
        let before = premises.len();
        crate::export::carry::rewrite(&mut v, staged, premises, reads.len(), next, made);
        // an optional field's pin holds where the field is absent too (`any [not(?r.f), r.f == in]`)
        if premises.len() > before && kind_info(kind).is_some_and(|i| i.optional.contains(&field)) {
            if let (Some(p), Val::Atom { a }) = (premises.last_mut(), &fact) {
                p.holds = mithaq_ir::Pred::Or { ps: vec![mithaq_ir::Pred::Not { p: Box::new(mithaq_ir::Pred::Holds { a: a.clone() }) }, p.holds.clone()] };
            }
        }
        matches!(v, Val::Atom { a: mithaq_ir::Atom::Input { .. } }).then_some(v)
    }
    fn carried(&self) -> BTreeSet<FieldId> {
        self.carry.borrow().staged.iter().map(|s| s.input).collect()
    }
    fn row_read(&self, kind: &str) -> Option<mithaq_ir::ReadId> {
        let k = self.kind(kind)?;
        fn each_source(ws: &[mithaq_ir::Write], out: &mut Vec<mithaq_ir::ReadId>) {
            for w in ws {
                match w {
                    mithaq_ir::Write::Each { items: mithaq_ir::Items::Source { s: mithaq_ir::ReadSource::Top { read } }, body, .. } => {
                        out.push(*read);
                        each_source(body, out);
                    }
                    mithaq_ir::Write::Each { body, .. } | mithaq_ir::Write::When { body, .. } => each_source(body, out),
                    _ => {}
                }
            }
        }
        let mut reads = Vec::new();
        self.branch_writes.iter().for_each(|ws| each_source(ws, &mut reads));
        let carry = self.carry.borrow();
        reads.into_iter().find(|r| carry.reads.get(*r as usize).is_some_and(|x| x.kind == k))
    }
    fn targets_at(&self, kind: KindId, w: u64) -> bool {
        self.branch_writes.iter().any(|ws| ws.get(w as usize).and_then(crate::export::wf_check::target_kind) == Some(kind))
    }
    fn scans_at(&self, kind: KindId, w: u64) -> bool {
        self.branch_writes.iter().any(|ws| matches!(ws.get(w as usize), Some(mithaq_ir::Write::WhereOp { query: mithaq_ir::Query::Scan { kind: k, .. }, .. }) if *k == kind))
    }
    fn writes_record(&self, kind: KindId, key: &Val) -> bool {
        // the key as the writes name it: a carried input is the value it carries
        let carry = self.carry.borrow();
        let mut uncarried = key.clone();
        for s in &carry.staged {
            replace_val(&mut uncarried, &Val::input(s.input), &crate::export::carry::source_form(s));
        }
        crate::export::wf_check::updates_record_by(&self.own, kind, &|x| x == key || x == &uncarried)
    }
    fn names_own_writes(&self, kind: KindId, vals: &[Val]) -> bool {
        // the values as the writes name them: a carried input is the value it carries
        let carry = self.carry.borrow();
        let uncarried: Vec<Val> = vals
            .iter()
            .map(|v| {
                let mut u = v.clone();
                for s in &carry.staged {
                    replace_val(&mut u, &Val::input(s.input), &crate::export::carry::source_form(s));
                }
                u
            })
            .collect();
        let named = |k: &Val| uncarried.contains(k) || vals.contains(k);
        fn walk(ws: &[mithaq_ir::Write], each: bool, out: &mut Vec<(bool, KindId, Option<Val>)>) {
            use mithaq_ir::Write as Wr;
            for w in ws {
                match w {
                    Wr::Insert { kind, key, .. } | Wr::Set { kind, key, .. } | Wr::Delete { kind, key, .. } | Wr::Unset { kind, key, .. } | Wr::Fill { kind, key, .. } => out.push((each, *kind, Some(key.clone()))),
                    Wr::WhereOp { query, .. } => out.push((each, mithaq_ir::analyze::query_root_kind(query), None)),
                    Wr::When { body, .. } => walk(body, each, out),
                    Wr::Each { body, .. } => walk(body, true, out),
                    Wr::Message { .. } | Wr::SetOneOf { .. } => {}
                }
            }
        }
        let mut ws = Vec::new();
        walk(&self.own, false, &mut ws);
        // no values: a group's lock, its writes only not once per item
        ws.iter().filter(|(_, k, _)| *k == kind).all(|(each, _, key)| !each && (vals.is_empty() || key.as_ref().is_some_and(named)))
    }
}

impl<'a> DesignNames<'a> {
    /// Deed `j` of `design` (traced as `t`): its trace write sites mapped to its writes by their
    /// source places (`spans::deed_spans`), the `n`th write at a site to the `n`th at that place.
    pub fn for_deed(design: &mithaq_ir::Design, j: usize, t: &DeedTrace, shared: &'a SharedIds, inputs: &'a BTreeMap<String, FieldId>, lists: &'a BTreeMap<String, (ListSpec, Vec<String>)>) -> DesignNames<'a> {
        let deed = &design.deeds[j];
        let spans = crate::spans::deed_spans(deed, shared, t, &mut crate::spans::Sources::new());
        let mut writes = BTreeMap::new();
        for ws in std::iter::once(&spans.writes).chain(spans.cases.iter()) {
            let mut seen: BTreeMap<String, usize> = BTreeMap::new();
            for (i, w) in ws.iter().enumerate() {
                if let Some(sp) = &w.span {
                    let base = sp.file.rsplit('/').next().unwrap_or(&sp.file);
                    let at = format!("{base}:{}:{}", sp.line, sp.col);
                    let n = seen.entry(at.clone()).or_default();
                    writes.entry((at, *n)).or_insert(i as u64);
                    *n += 1;
                }
            }
        }
        let mut ranks = BTreeMap::new();
        for p in &t.paths {
            let Outcome::Done { writes: ws } = &p.outcome else { continue };
            let mut seen: BTreeMap<&str, usize> = BTreeMap::new();
            for (k, w) in ws.iter().enumerate() {
                let n = seen.entry(w.at.as_str()).or_default();
                ranks.entry((w.at.clone(), k)).or_insert(*n);
                *n += 1;
            }
        }
        let own = deed.writes.iter().chain(deed.cases.iter().flat_map(|c| c.writes.iter())).cloned().collect();
        // each path's writes aligned with the first branch's list they fit (a case's writes after
        // the deed's own, where the deed has cases: its own writes run in every branch)
        let mut lists_ir: Vec<Vec<mithaq_ir::Write>> = vec![deed.writes.clone()];
        lists_ir.extend(deed.cases.iter().map(|c| deed.writes.iter().chain(c.writes.iter()).cloned().collect()));
        lists_ir.extend(deed.cases.iter().map(|c| c.writes.clone()));
        // a case's write is numbered in the case's own list
        let n = deed.writes.len() as u64;
        let flats: Vec<_> = lists_ir
            .iter()
            .enumerate()
            .map(|(i, l)| {
                let combined = i > 0 && i <= deed.cases.len();
                flatten(l).into_iter().map(|(k, key, top, each, form)| (k, key, top.map(|t| if combined && t >= n { t - n } else { t }), each, form)).collect::<Vec<_>>()
            })
            .collect();
        let mut aligned = BTreeMap::new();
        for (pi, p) in t.paths.iter().enumerate() {
            let Outcome::Done { writes: ws } = &p.outcome else { continue };
            // a key part known before the deed reads: a request value or a constant
            let plain = |e: &Expr| -> Option<Val> {
                match (e, e.val()) {
                    (Expr::Input(n), _) if item(e).is_none() => inputs.get(n.as_str()).map(|f| Val::input(*f)),
                    (_, Some(Value::Int(n))) => Some(Val::Const { n }),
                    (_, Some(Value::Bool(b))) => Some(Val::Const { n: b as i64 }),
                    (_, Some(Value::Text(t))) => shared.texts.get(&t).map(|n| Val::Const { n: *n }),
                    _ => None,
                }
            };
            let keyed: Vec<(Option<KindId>, KeyParts, Option<bool>, Option<KindId>)> = ws
                .iter()
                .map(|w| {
                    let kind = w.write.kind();
                    let key = match &w.write {
                        mithaq::inspect::Write::Set { key, .. } | mithaq::inspect::Write::Delete { key, .. } => Some(key.clone()),
                        mithaq::inspect::Write::Insert { fields, .. } => kind_info(kind).map(|i| i.key.iter().filter_map(|k| fields.iter().find(|(c, _)| c == k).cloned()).collect()),
                        _ => None,
                    };
                    let form = match &w.write {
                        mithaq::inspect::Write::Insert { .. } => Some(true),
                        mithaq::inspect::Write::Set { if_absent: None, .. } | mithaq::inspect::Write::Delete { .. } => Some(false),
                        _ => None,
                    };
                    let taken = match &w.write {
                        mithaq::inspect::Write::Take { taken, .. } => shared.kinds.get(taken.as_str()).copied(),
                        _ => None,
                    };
                    (shared.kinds.get(kind).copied(), key.map(|k| key_order(kind, &k).into_iter().map(plain).collect()), form, taken)
                })
                .collect();
            if let Some((flat, pos)) = flats.iter().find_map(|f| align(&keyed, f).map(|pos| (f, pos))) {
                for (k, i) in pos.into_iter().enumerate() {
                    aligned.insert((pi, k), (flat[i].2, flat[i].1.clone()));
                }
            }
        }
        DesignNames { shared, groupings: design.kinds.iter().map(|k| (k.kind, k.groupings.clone())).collect(), inputs, lists, writes, ranks, carry: RefCell::new(Carry::of(deed)), own, aligned, branch_writes: std::iter::once(deed.writes.clone()).chain(deed.cases.iter().map(|c| c.writes.clone())).collect() }
    }
}

impl DesignNames<'_> {
    /// Declares on `design`'s kinds (and in this numbering) every grouping the plan's claims use
    /// that the kind does not declare yet, as the export's `declare_late_groupings` does.
    pub fn declare(&mut self, design: &mut mithaq_ir::Design, plan: &DeedLockPlan) {
        // Declare groupings in canonical priority order:
        // 0: non-PK `Fields`/`Join` held by this deed (`Role::Holder`),
        // 1: non-PK `Fields`/`Join` owed by this deed's writes (`Role::Writer`),
        // 2: `WholeKind`,
        // 3: key-column `Fields` (which `pk::apply` folds back to `ByKey` / `g0`).
        // This preserves `g1` as the primary holder field/join grouping and keeps grouping indices
        // identical to the legacy registration order.
        let is_pk_fields = |kind: &str, g: &Granularity| match g {
            Granularity::Fields { cols, call: None } => kind_info(kind)
                .is_some_and(|i| i.key.len() == cols.len() && i.key.iter().zip(cols).all(|(a, b)| a == b)),
            _ => false,
        };
        let mut groupings: Vec<(usize, &(String, Granularity))> = plan.groupings.iter().enumerate().collect();
        groupings.sort_by_key(|&(orig_idx, (kind, g))| {
            let tier = if is_pk_fields(kind, g) {
                3u8
            } else if matches!(g, Granularity::WholeKind) {
                2u8
            } else if plan.locks.iter().any(|l| l.kind == *kind && l.granularity == *g && l.role == crate::lockplan::Role::Holder) {
                0u8
            } else {
                1u8
            };
            (tier, orig_idx)
        });
        for (_, (kind, g)) in groupings {
            let (Some(k), Ok(spec)) = (self.kind(kind), grouping_spec(self, kind, g)) else { continue };
            if self.grouping(kind, &spec).is_some() {
                continue;
            }
            let Some(decl) = design.kinds.iter_mut().find(|x| x.kind == k) else { continue };
            if decl.groupings.is_empty() {
                decl.groupings.push(GroupingSpec::ByKey);
            }
            decl.groupings.push(spec);
            self.groupings.insert(k, decl.groupings.clone());
        }
    }

    /// A claim by names, for a diff a reader can follow (`Booking byFields[day,room] values[in:day,
    /// in:room] exclusive`): numbers the design does not name stay numbers.
    pub fn describe(&self, c: &Claim) -> String {
        let kind = self.shared.kinds.iter().find(|(_, k)| **k == c.kind).map(|(n, _)| n.clone()).unwrap_or_else(|| format!("k{}", c.kind));
        let fname = |k: &str, f: FieldId| kind_info(k).and_then(|i| i.fields.get(f as usize).map(|(x, _)| x.to_string())).unwrap_or_else(|| format!("f{f}"));
        let fname_of = |k: KindId, f: FieldId| {
            let n = self.shared.kinds.iter().find(|(_, x)| **x == k).map(|(n, _)| n.clone()).unwrap_or_default();
            fname(&n, f)
        };
        let fns = |f: FnId| self.shared.fns.iter().find(|(_, x)| **x == f).map(|(n, _)| n.clone()).unwrap_or_else(|| format!("fn{f}"));
        let g = match self.groupings.get(&c.kind).and_then(|gs| gs.get(c.grouping as usize)) {
            Some(GroupingSpec::ByKey) => "byKey".to_string(),
            Some(GroupingSpec::WholeKind) => "wholeKind".to_string(),
            Some(GroupingSpec::ByFields { fields, by_fn }) => format!("byFields[{}]{}", fields.iter().map(|f| fname(&kind, *f)).collect::<Vec<_>>().join(","), by_fn.map(|f| format!(" by {}", fns(f))).unwrap_or_default()),
            Some(GroupingSpec::ByJoin { field, target, target_field }) => format!("byJoin[{}>{}]", fname(&kind, *field), fname_of(*target, *target_field)),
            None => format!("g{}", c.grouping),
        };
        let input = |f: FieldId| self.inputs.iter().find(|(_, x)| **x == f).map(|(n, _)| format!("in:{n}")).unwrap_or_else(|| format!("in#{f}"));
        let text = |n: i64| self.shared.texts.iter().find(|(_, x)| **x == n).map(|(t, _)| format!("{n}/{t:?}")).unwrap_or_else(|| n.to_string());
        let val = |v: &Val| match v {
            Val::Atom { a: mithaq_ir::Atom::Input { field } } => input(*field),
            Val::Const { n } => text(*n),
            v => format!("{v:?}"),
        };
        let owner = match &c.owner {
            ClaimOwner::Values { vals } => format!("values[{}]", vals.iter().map(val).collect::<Vec<_>>().join(",")),
            ClaimOwner::PerItem { list, parts } => {
                let name = self.lists.iter().find(|(_, (s, _))| s == list).map(|(n, (_, ps))| (n.clone(), ps.clone()));
                match name {
                    Some((n, ps)) => format!("perItem {n}[{}]", parts.iter().map(|p| ps.get(*p as usize).cloned().unwrap_or_else(|| p.to_string())).collect::<Vec<_>>().join(",")),
                    None => format!("perItem {list:?} {parts:?}"),
                }
            }
            ClaimOwner::GroupOf { key, set, .. } => format!("groupOf({}){}", val(key), if set.is_empty() { String::new() } else { format!(" set {}", set.iter().map(|(f, v)| format!("{}={}", fname(&kind, *f), val(v))).collect::<Vec<_>>().join(",")) }),
            ClaimOwner::GroupOfTarget { write, set, .. } => format!("groupOfTarget(w{write}){}", if set.is_empty() { String::new() } else { format!(" set {}", set.len()) }),
            o => format!("{o:?}"),
        };
        let mode = match (c.shared, c.intent) {
            (false, _) => "exclusive",
            (true, false) => "shared",
            (true, true) => "intent",
        };
        format!("{kind} {g} {owner} {mode}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// A numbering of one kind `K` (id 0, by key), one input `n` and one call list `items` with
    /// part `sku`.
    struct One;
    impl IrNames for One {
        fn kind(&self, name: &str) -> Option<KindId> {
            (name == "K").then_some(0)
        }
        fn arena(&self, _: &str) -> Option<ArenaId> {
            Some(0)
        }
        fn grouping(&self, _: &str, g: &GroupingSpec) -> Option<u64> {
            (*g == GroupingSpec::ByKey).then_some(0)
        }
        fn input(&self, name: &str) -> Option<FieldId> {
            (name == "n").then_some(0)
        }
        fn list(&self, name: &str) -> Option<(ListSpec, Vec<String>)> {
            (name == "items").then(|| (ListSpec { count: 1, base: 10_000, width: 8 }, vec!["sku".into()]))
        }
        fn text(&self, _: &str) -> Option<i64> {
            None
        }
        fn func(&self, name: &str) -> Option<FnId> {
            (name == "next").then_some(3)
        }
        fn write(&self, _: &WriteRef, _: usize) -> Option<u64> {
            None
        }
    }

    fn record(e: Expr) -> PlannedLock {
        PlannedLock {
            arena: "A".into(),
            kind: "K".into(),
            granularity: Granularity::Key,
            target: LockTarget::Record { key: vec![("sku".into(), e)] },
            mode: LockMode::Exclusive,
            phase: LockPhase::Rows,
            store: StoreForm::RowLock { strength: RowStrength::Update, ordered: false },
            exported: Exported::Claim,
            branches: BTreeSet::from([0]),
            role: Role::Holder,
            origin: Origin::Explicit("x.rs:1".into()),
        }
    }

    /// A lock keyed by an item of a request list is `perItem` over the list; keyed by a request
    /// value, a values lock; keyed by a value the deed read, not named (the carry service's).
    #[test]
    fn an_item_key_is_per_item_and_a_read_value_is_not_named() {
        let per = claim(&One, &record(Expr::Input("items[*].sku".into()))).unwrap();
        assert_eq!(per.owner, ClaimOwner::PerItem { list: ListSpec { count: 1, base: 10_000, width: 8 }, parts: vec![0] });
        let vals = claim(&One, &record(Expr::Input("n".into()))).unwrap();
        assert_eq!(vals.owner, ClaimOwner::Values { vals: vec![Val::input(0)] });
        let read = Expr::Field { src: mithaq::inspect::Src::Rec { kind: "J".into(), key: vec![("id".into(), Expr::Input("n".into()))] }, field: "k".into(), val: None };
        assert!(claim(&One, &record(read)).unwrap_err().contains("carries"));
    }

    /// A call or a sum over values a lock may name is that call or sum (`next(n)`, `n + 1`); a
    /// function the design does not hold is no value.
    #[test]
    fn a_call_or_sum_over_named_values_is_named() {
        let n = || Box::new(Expr::Input("n".into()));
        let call = |name: &str| Expr::Call { name: name.into(), args: vec![*n()], val: None, f: None };
        assert_eq!(value(&One, &call("next")), Ok(Val::Apply { fn_id: 3, args: vec![Val::input(0)] }));
        assert_eq!(value(&One, &Expr::Bin { op: mithaq::inspect::BinOp::Add, l: n(), r: Box::new(Expr::Lit(Value::Int(1))) }), Ok(Val::bin(mithaq_ir::BinOp::Add, Val::input(0), Val::Const { n: 1 })));
        assert!(value(&One, &call("gone")).is_err());
    }
}

#[cfg(test)]
mod align_tests {
    use super::*;

    /// A trace key's known parts fit a folded IR key part by part; a part the deed read fits any.
    #[test]
    fn a_key_fits_its_known_parts_and_aligns_in_order() {
        let key = |d: i64, c: Val| pack(vec![Val::input(0), Val::constant(d), c]);
        let read = Val::Atom { a: mithaq_ir::Atom::Fact { read: 3, field: 1 } };
        let parts = |d: i64| vec![Some(Val::input(0)), Some(Val::constant(d)), None];
        assert!(key_fits(&key(2, read.clone()), &parts(2)));
        assert!(!key_fits(&key(2, read.clone()), &parts(1)));
        assert!(key_fits(&read, &[None, None]));
        // two iterations, the second's write only (the first's `when` not entered)
        let set = Some(false);
        let flat = vec![(Some(9), Some(key(1, read.clone())), None, false, set), (Some(9), Some(key(1, read.clone())), None, false, set), (Some(9), Some(key(2, read.clone())), None, false, set)];
        assert_eq!(align(&[(Some(9), Some(parts(2)), set, None)], &flat), Some(vec![2]));
        assert_eq!(align(&[(Some(9), Some(parts(1)), set, None), (Some(9), Some(parts(2)), set, None)], &flat), Some(vec![0, 2]));
        // an unconditional write is never skipped
        let top = vec![(Some(9), Some(key(1, read.clone())), Some(0), false, set), (Some(9), Some(key(2, read.clone())), Some(1), false, set)];
        assert_eq!(align(&[(Some(9), Some(parts(2)), set, None)], &top), None);
        // an update at a key the deed read is never the fallback's insert of a call-named key
        let fallback = vec![(Some(9), Some(Val::input(0)), Some(0), false, Some(true))];
        assert_eq!(align(&[(Some(9), Some(vec![None]), set, None)], &fallback), None);
        assert_eq!(align(&[(Some(9), Some(vec![Some(Val::input(0))]), Some(true), None)], &fallback), Some(vec![0]));
    }
}
