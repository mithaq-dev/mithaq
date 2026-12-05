use super::*;

/// See the call in `export_deed_into`.
pub(super) fn guard_plan_by_its_pick(deed: &mut Deed) {
    if deed.writes.is_empty() {
        return;
    }
    let picks = |w: &Write| -> BTreeSet<mithaq_ir::ReadId> {
        let j = serde_json::to_value(w).unwrap_or_default();
        let mut out = BTreeSet::new();
        fn rec(j: &serde_json::Value, out: &mut BTreeSet<mithaq_ir::ReadId>) {
            match j {
                serde_json::Value::Object(m) => {
                    if m.get("tag").and_then(|t| t.as_str()) == Some("orderStatistic") {
                        if let Some(r) = m.get("source").and_then(|s| (s.get("tag").and_then(|t| t.as_str()) == Some("top")).then(|| s.get("read")).flatten()).and_then(|r| r.as_u64()) {
                            out.insert(r);
                        }
                    }
                    m.values().for_each(|x| rec(x, out));
                }
                serde_json::Value::Array(a) => a.iter().for_each(|x| rec(x, out)),
                _ => {}
            }
        }
        rec(&j, &mut out);
        out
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

/// Every read id `v` mentions (a `"read"` key's number).
pub(super) fn collect_reads(v: &serde_json::Value, out: &mut BTreeSet<u64>) {
    match v {
        serde_json::Value::Object(m) => {
            if let Some(n) = m.get("read").and_then(|n| n.as_u64()) {
                out.insert(n);
            }
            m.values().for_each(|x| collect_reads(x, out));
        }
        serde_json::Value::Array(a) => a.iter().for_each(|x| collect_reads(x, out)),
        _ => {}
    }
}

/// The `(slot field, constant)` equality pins of a read's spec (`scan.. where slot 0.f == c`), in
/// any operand order.
fn spec_pins(v: &serde_json::Value, out: &mut Vec<(FieldId, i64)>) {
    match v {
        serde_json::Value::Object(m) => {
            if m.get("tag").and_then(|t| t.as_str()) == Some("cmp") && m.get("op").and_then(|o| o.get("tag")).and_then(|t| t.as_str()) == Some("eq") {
                let slot = |x: &serde_json::Value| {
                    let a = x.get("a").filter(|_| x.get("tag").and_then(|t| t.as_str()) == Some("atom"))?;
                    a.get("field").and_then(|f| f.as_i64()).filter(|_| a.get("tag").and_then(|t| t.as_str()) == Some("slot"))
                };
                let konst = |x: &serde_json::Value| x.get("n").and_then(|n| n.as_i64()).filter(|_| x.get("tag").and_then(|t| t.as_str()) == Some("const"));
                let (l, r) = (m.get("l").unwrap_or(&serde_json::Value::Null), m.get("r").unwrap_or(&serde_json::Value::Null));
                for (sl, c) in [(slot(l), konst(r)), (slot(r), konst(l))] {
                    if let (Some(sl), Some(c)) = (sl, c) {
                        out.push((sl as FieldId, c));
                    }
                }
            }
            m.values().for_each(|x| spec_pins(x, out));
        }
        serde_json::Value::Array(a) => a.iter().for_each(|x| spec_pins(x, out)),
        _ => {}
    }
}

/// Read `r`, used on the current path: its pins, each tied by this path's questions to one request
/// input (`(slot field, the constant's code, the input)`) — or `None`, where it has a pin no
/// resolved variant answers, or two uses disagree. A read a premise names is never rewritten (its
/// predicate is then asserted deed-wide, where no path's tie holds); `pins_as_inputs` drops it.
pub(super) fn note_pin(env: &mut DeedEnv, r: ReadId) {
    let Some(read) = env.reads.get(r as usize) else { return };
    let spec = serde_json::to_value(&read.spec).unwrap_or_default();
    let mut pins = Vec::new();
    spec_pins(&spec, &mut pins);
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
/// (`input f`), and the lock pins of the same kind, grouping field and value; then the reads that
/// are equal become one (the first, its references kept; the others stay as unused copies, so no
/// index moves). Sound on every path using the read: its guard says `input f == <that constant>`
/// (`note_pin`), so both predicates select the same records.
pub(super) fn pins_as_inputs(deed: &mut Deed, env: &mut DeedEnv) -> Vec<String> {
    let mut out = Vec::new();
    let pinned = std::mem::take(&mut env.pinned_reads);
    // a read a premise, a validation or a dependent entry names is used where no path's tie holds
    let mut wide = BTreeSet::new();
    collect_reads(&serde_json::to_value((&deed.premises, &deed.notes, &deed.payload, &deed.staged, &deed.before, &deed.owed)).unwrap_or_default(), &mut wide);
    let mut rewrite: Vec<(ReadId, Vec<(FieldId, i64, FieldId)>)> = Vec::new();
    for (r, ties) in pinned {
        let Some(ties) = ties.filter(|t| !t.is_empty() && !wide.contains(&r)) else { continue };
        if deed.reads.get(r as usize).is_some() {
            rewrite.push((r, ties));
        }
    }
    if rewrite.is_empty() {
        return out;
    }
    // 1. the pins themselves, and the locks on the same kind, grouping field and value
    for (r, ties) in &rewrite {
        let kind = deed.reads[*r as usize].kind;
        let name = env.shared.kinds.iter().find(|(_, id)| **id == kind).map(|(n, _)| n.clone());
        let groupings = name.as_ref().and_then(|n| env.shared.kind_groupings.get(n).cloned());
        let mut js = serde_json::to_value(&deed.reads[*r as usize].spec).unwrap_or_default();
        for (field, code, input) in ties {
            repin(&mut js, *field, *code, *input);
            for c in deed.protections.pessimistic.iter_mut() {
                if c.kind != kind {
                    continue;
                }
                let spec = groupings.as_ref().and_then(|g| g.get(c.grouping as usize)).cloned();
                if !matches!(spec, Some(GroupingSpec::ByFields { ref fields, by_fn: None }) if fields[..] == [*field]) {
                    continue;
                }
                if let ClaimOwner::Values { vals } = &mut c.owner {
                    for v in vals.iter_mut() {
                        if *v == Val::constant(*code) {
                            *v = Val::input(*input);
                            out.push(format!("lock kind {kind} grouping {}: const {code} -> input {input}", c.grouping));
                        }
                    }
                }
            }
        }
        if let Ok(spec) = serde_json::from_value(js) {
            deed.reads[*r as usize].spec = spec;
            out.push(format!("read {r}: pins to input"));
        }
    }
    // a lock the rewrite made equal to another is one claim (the store takes one name)
    let mut seen = Vec::new();
    deed.protections.pessimistic.retain(|c| {
        let k = serde_json::to_string(c).unwrap_or_default();
        let new = !seen.contains(&k);
        if new {
            seen.push(k);
        }
        new
    });
    let mut first: Vec<(String, ReadId)> = Vec::new();
    let mut map: BTreeMap<u64, u64> = BTreeMap::new();
    for i in 0..deed.reads.len() {
        let key = format!("{}|{}", deed.reads[i].kind, serde_json::to_string(&deed.reads[i].spec).unwrap_or_default());
        match first.iter().find(|(k, _)| *k == key) {
            Some((_, r0)) => {
                map.insert(i as u64, *r0 as u64);
                out.push(format!("read {i} is read {r0} now"));
            }
            None => first.push((key, i as ReadId)),
        }
    }
    if !map.is_empty() {
        let mut js = serde_json::to_value(&*deed).unwrap_or_default();
        renumber_reads(&mut js, &map);
        if let Ok(d) = serde_json::from_value(js) {
            *deed = d;
        }
    }
    out
}

/// `Cmp { slot depth 0 field, Eq, const code }` -> `Cmp { slot depth 0 field, Eq, input }`.
fn repin(v: &mut serde_json::Value, field: FieldId, code: i64, input: FieldId) {
    match v {
        serde_json::Value::Object(m) => {
            let is = |x: &serde_json::Value, tag: &str, sub: Option<(&str, i64)>| {
                x.get("tag").and_then(|t| t.as_str()) == Some(tag)
                    && sub.is_none_or(|(k, n)| x.get(k).and_then(|k| k.as_i64()) == Some(n))
            };
            if m.get("tag").and_then(|t| t.as_str()) == Some("cmp") && m.get("op").and_then(|o| o.get("tag")).and_then(|t| t.as_str()) == Some("eq") {
                let is_slot = |x: &serde_json::Value| {
                    is(x, "atom", None)
                        && x.get("a").is_some_and(|a| is(a, "slot", Some(("depth", 0))) && a.get("field").and_then(|f| f.as_i64()) == Some(field as i64))
                };
                let is_const = |x: &serde_json::Value| is(x, "const", Some(("n", code)));
                let atom = serde_json::json!({"tag": "atom", "a": {"tag": "input", "field": input}});
                if m.get("r").is_some_and(is_const) && m.get("l").is_some_and(is_slot) {
                    m.insert("r".into(), atom);
                    return;
                }
                if m.get("l").is_some_and(is_const) && m.get("r").is_some_and(is_slot) {
                    m.insert("l".into(), atom);
                    return;
                }
            }
            m.values_mut().for_each(|x| repin(x, field, code, input));
        }
        serde_json::Value::Array(a) => a.iter_mut().for_each(|x| repin(x, field, code, input)),
        _ => {}
    }
}

/// Every `"read": n` in `v` becomes `map[n]`.
fn renumber_reads(v: &mut serde_json::Value, map: &BTreeMap<u64, u64>) {
    match v {
        serde_json::Value::Object(m) => {
            if let Some(n) = m.get("read").and_then(|n| n.as_u64()) {
                if let Some(&to) = map.get(&n) {
                    m.insert("read".into(), serde_json::json!(to));
                }
            }
            m.values_mut().for_each(|x| renumber_reads(x, map));
        }
        serde_json::Value::Array(a) => a.iter_mut().for_each(|x| renumber_reads(x, map)),
        _ => {}
    }
}

pub(super) fn pins_as_equal_inputs(deed: &mut Deed) {
    let js = |v: &Val| serde_json::to_string(v).unwrap_or_default();
    // fact -> input
    let mut fact_is: Vec<(String, String)> = Vec::new();
    for p in &deed.premises {
        if let Pred::Cmp { l, op: mithaq_ir::CmpOp::Eq, r } = &p.holds {
            for (a, b) in [(&**l, &**r), (&**r, &**l)] {
                if matches!(a, Val::Atom { a: mithaq_ir::Atom::Fact { .. } }) && matches!(b, Val::Atom { a: mithaq_ir::Atom::Input { .. } }) {
                    fact_is.push((js(a), js(b)));
                }
            }
        }
    }
    let norm = |v: &Val| -> String {
        let mut t = js(v);
        for (f, i) in &fact_is {
            t = t.replace(f.as_str(), i.as_str());
        }
        t
    };
    // normalized expression -> input
    let mut subst: Vec<(String, String)> = Vec::new();
    for p in &deed.premises {
        if let Pred::Cmp { l, op: mithaq_ir::CmpOp::Eq, r } = &p.holds {
            for (a, b) in [(&**l, &**r), (&**r, &**l)] {
                if matches!(a, Val::Atom { a: mithaq_ir::Atom::Input { .. } }) && !matches!(b, Val::Atom { .. } | Val::Const { .. }) {
                    subst.push((norm(b), js(a)));
                }
            }
        }
    }
    if subst.is_empty() {
        return;
    }
    for r in deed.reads.iter_mut() {
        let mithaq_ir::ReadKind::Select { .. } = &r.spec else { continue };
        let mut t = serde_json::to_string(&r.spec).unwrap_or_default();
        let before = t.clone();
        for (e, i) in &subst {
            t = t.replace(e.as_str(), i.as_str());
        }
        if t != before {
            if let Ok(spec) = serde_json::from_str(&t) {
                r.spec = spec;
            }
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
    if serde_json::to_string(&*deed).unwrap_or_default().contains("\"asWritten\"") {
        return;
    }
    use mithaq_ir::{Clause, OptimisticClause, RetestTarget};
    let perm = deed.permission;
    // the top writes a precondition validation names (`RetestTarget::Write`, deed-level): kept as `when`s
    let targeted = |side: &DeedSide, i: usize| {
        side.arena_required.values().chain(side.arena_runs.values()).flatten().any(|c| {
            matches!(c, Clause::Optimistic { mech: OptimisticClause::PredicateCas { perm: p, target: RetestTarget::Write { kase: None, write_path }, .. } } if *p == perm && write_path.first() == Some(&(i as u64)))
        })
    };
    let slotless = |c: &Pred| !serde_json::to_string(c).unwrap_or_default().contains("\"slot\"");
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
        // later top writes move by n - 1: their validations' paths follow
        for c in side.arena_required.values_mut().chain(side.arena_runs.values_mut()).flatten() {
            if let Clause::Optimistic { mech: OptimisticClause::PredicateCas { perm: p, target: RetestTarget::Write { kase: None, write_path }, .. } } = c {
                if *p == perm && write_path.first().is_some_and(|f| *f as usize > i) {
                    write_path[0] += n as u64 - 1;
                }
            }
        }
        for c in deed.protections.pessimistic.iter_mut() {
            if let ClaimOwner::Selected { write } = &mut c.owner {
                if *write as usize > i {
                    *write += n as u64 - 1;
                }
            }
        }
        i += n;
    }
}

/// A read some `readSetValidation` entry names is left as it is (an entry names a bare scan).
pub(super) fn opaque_tests_as_filters(deed: &mut Deed) {
    let call_apply = true;
    let named: BTreeSet<String> = deed.protections.optimistic.iter().flat_map(|o| match o {
        OptimisticCheck::ReadsSnapshot { scans } => scans.iter().map(|e| e.at.clone()).collect::<Vec<_>>(),
        _ => vec![],
    }).collect();
    for (z, r) in deed.reads.iter_mut().enumerate() {
        if named.iter().any(|a| a.starts_with(&format!("/reads/{z}/"))) {
            continue;
        }
        if let mithaq_ir::ReadKind::Select { q } = &mut r.spec {
            split_opaque(call_apply, q);
        }
    }
}

/// (Lean diag-checkout-last6) A value read from the call's input and constants alone: no slot, read
/// or stored value (`Meaning/Read.lean:47-60`, `onInputVal`).
fn call_only(v: &Val) -> bool {
    match v {
        Val::Const { .. } | Val::Atom { a: mithaq_ir::Atom::Input { .. } } => true,
        Val::Bin { l, r, .. } => call_only(l) && call_only(r),
        Val::Apply { args, .. } => args.iter().all(call_only),
        Val::InList { v, .. } => call_only(v),
        _ => false,
    }
}

/// Whether a value is an opaque test: a call. A call of a slot is.
fn opaque_v(call_apply: bool, v: &Val) -> bool {
    match v {
        Val::Apply { args, .. } => !call_apply || !args.iter().all(call_only),
        Val::Bin { l, r, .. } => opaque_v(call_apply, l) || opaque_v(call_apply, r),
        _ => false,
    }
}

fn opaque_test(call_apply: bool, p: &Pred) -> bool {
    matches!(p, Pred::Cmp { l, r, .. } if opaque_v(call_apply, l) || opaque_v(call_apply, r))
}

/// The arms of a condition (an `or` of `and`s, or one `and`), each a list of conjuncts.
fn test_arms(p: &Pred) -> Vec<&Vec<Pred>> {
    match p {
        Pred::Or { ps } => ps.iter().map(|a| match a { Pred::And { ps } => Some(ps), _ => None }).collect::<Option<Vec<_>>>().unwrap_or_default(),
        Pred::And { ps } => vec![ps],
        _ => vec![],
    }
}

pub(super) fn split_opaque(call_apply: bool, q: &mut Query) {
    match q {
        Query::Limit { inner, .. } | Query::Filter { inner, .. } | Query::AsWritten { inner, .. } => split_opaque(call_apply, inner),
        Query::Scan { kind, when: Some(w) } => {
            let a = test_arms(w);
            let Some(first) = a.first() else { return };
            let common: Vec<Pred> = first.iter().filter(|c| opaque_test(call_apply, c) && a.iter().all(|arm| arm.contains(c))).cloned().collect();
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
    use serde_json::{json, Value as J};
    fn parts(v: &J) -> Vec<J> {
        if v.get("tag").and_then(|t| t.as_str()) == Some("bin") && v.pointer("/op/tag").and_then(|t| t.as_str()) == Some("pair") {
            let mut p = parts(&v["l"]);
            p.push(v["r"].clone());
            return p;
        }
        vec![v.clone()]
    }
    let key_fields = |r: u64| -> Option<Vec<i64>> {
        let read = env.reads.get(r as usize)?;
        let (name, _) = env.shared.kinds.iter().find(|(_, k)| **k == read.kind)?;
        let info = mithaq::inspect::kind_info(name)?;
        info.key.iter().map(|k| info.fields.iter().position(|(f, _)| f == k).map(|p| p as i64)).collect()
    };
    fn walk(v: &mut J, key_fields: &dyn Fn(u64) -> Option<Vec<i64>>, n: &mut usize) {
        let ps = parts(v);
        if ps.len() >= 2 && ps.iter().all(|p| p.get("tag").and_then(|t| t.as_str()) == Some("orderStatistic")) {
            let src = ps[0]["source"].clone();
            let op = ps[0]["op"].clone();
            let same = ps.iter().all(|p| p["source"] == src && p["op"] == op);
            let fields: Option<Vec<i64>> = ps.iter().map(|p| p["field"].as_i64()).collect();
            let r = src.get("read").and_then(|x| x.as_u64()).filter(|_| src.get("tag").and_then(|t| t.as_str()) == Some("top"));
            if let (true, Some(fs), Some(r)) = (same, fields, r) {
                if key_fields(r).is_some_and(|k| k == fs) {
                    *v = json!({"tag": "orderStatistic", "source": src, "op": op, "field": J::Null});
                    *n += 1;
                    return;
                }
            }
        }
        match v {
            J::Object(m) => m.values_mut().for_each(|x| walk(x, key_fields, n)),
            J::Array(a) => a.iter_mut().for_each(|x| walk(x, key_fields, n)),
            _ => {}
        }
    }
    let mut n = 0usize;
    for ws in std::iter::once(&mut deed.writes).chain(deed.cases.iter_mut().map(|c| &mut c.writes)) {
        let Ok(mut j) = serde_json::to_value(&*ws) else { continue };
        let before = n;
        walk(&mut j, &key_fields, &mut n);
        if n != before {
            if let Ok(x) = serde_json::from_value(j) {
                *ws = x;
            }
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

/// (census-5) A deed's upsert (`set.. ifAbsent`) at the store key of a record it reads by that
/// whole key (a scan pinning each key field to the insert's value) under an exclusive lock of its
/// own on that group: the landing's `INSERT.. ON CONFLICT (<key>) DO UPDATE` sets the record the
/// read found, else inserts it, and the lock keeps the read's finding to the landing.
pub(super) fn split_upserts(env: &DeedEnv, deed: &mut Deed) {
    let name_of = |k: KindId| env.shared.kinds.iter().find(|(_, &id)| id == k).map(|(n, _)| n.clone());
    let reads = deed.reads.clone();
    let locks = deed.protections.pessimistic.clone();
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
        let groups = env.shared.kind_groupings.get(&kname)?;
        let locked = locks.iter().any(|c| c.kind == *kind && !c.shared && match (groups.get(c.grouping as usize), &c.owner) {
            (Some(GroupingSpec::ByFields { fields, by_fn: None }), ClaimOwner::Values { vals }) => {
                fields.iter().copied().collect::<BTreeSet<_>>() == kf && fields.len() == vals.len() && fields.iter().zip(vals).all(|(f, v)| val_of(*f) == Some(v))
            }
            _ => false,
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
