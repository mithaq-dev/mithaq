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

use std::collections::BTreeMap;

use mithaq_ir::{Deed, FieldId, Premise, Pred, Staged, Val};
use serde_json::{json, Value as J};

use super::env::{DeedEnv, STAGED_CODE};

/// What the pass did to one deed.
#[derive(Clone, Debug, Default)]
pub struct Staging {
    /// `read r: input i = <carried>` per dependent entry made.
    pub made: Vec<String>,
    /// Reads (and lock granules) still naming an earlier read, with why.
    pub left: Vec<String>,
    /// `lock x: input i = <carried>` per staged lock granule value.
    pub locks: Vec<String>,
    /// Carried values written as their input inside inline queries.
    pub inline: usize,
}

pub fn apply(deed: &mut Deed, env: &mut DeedEnv) -> Staging {
    let mut out = Staging::default();
    // one input per carried value (a read and its field, and the op over a selection; a source)
    let mut carried_input: BTreeMap<String, FieldId> = BTreeMap::new();
    for r in 0..deed.reads.len() {
        let spec = serde_json::to_value(&deed.reads[r].spec).expect("read spec");
        let mut found: Vec<J> = Vec::new();
        let mut rewritten = spec.clone();
        let mut alloc = |c: &J| {
            let k = c.to_string();
            *carried_input.entry(k.clone()).or_insert_with(|| env.input_id(&format!("dependent {k}")))
        };
        carry(&mut rewritten, r as u64, &mut found, false, &mut alloc);
        if names_a_read(&rewritten, r) {
            if !names_a_read(&spec, r) {
                continue;
            }
            // Carry again from the spec, the largest values over earlier reads as sources
            let mut again = spec.clone();
            let mut found2 = Vec::new();
            carry(&mut again, r as u64, &mut found2, true, &mut alloc);
            if names_a_read(&again, r) {
                out.left.push(format!("read {r}: {} (after carrying {} values)", shape(&again), found2.len()));
                continue;
            }
            rewritten = again;
            found = found2;
        }
        if found.is_empty() {
            continue;
        }
        deed.reads[r].spec = serde_json::from_value(rewritten).expect("rewritten spec");
        for c in found {
            let i = carried_input[&c.to_string()];
            if deed.staged.iter().any(|s| s.input == i) {
                continue;
            }
            let carried: Val = serde_json::from_value(c.clone()).expect("carried value");
            match field_form(&c, r as u64) {
                true => {
                    let (read, field, op) = parts(&c);
                    deed.staged.push(Staged { input: i, read, field, pick: op, source: None });
                    deed.premises.push(Premise { holds: Pred::cmp(carried, mithaq_ir::CmpOp::Eq, Val::input(i)), code: STAGED_CODE });
                }
                false => {
                    deed.staged.push(Staged { input: i, read: 0, field: 0, pick: None, source: Some(carried.clone()) });
                    deed.premises.push(Premise { holds: Pred::cmp(Val::input(i), mithaq_ir::CmpOp::Eq, carried), code: STAGED_CODE });
                }
            }
            out.made.push(format!("read {r}: input {i} = {}", shape(&c)));
        }
    }
    // (dependent locks, Lean) a lock granule keyed by a read takes the carried input of a dependent
    // entry (the read's own entry where it carries the same value); dependent locks are listed
    // after every call-named one (Lean `dependentBeforeCallNamed`, `stagedBeforeCallNamed`
    // previously), each group in its own order
    let nreads = deed.reads.len() as u64;
    let mut staged = vec![false; deed.protections.pessimistic.len()];
    for (x, l) in deed.protections.pessimistic.iter_mut().enumerate() {
        let g = serde_json::to_value(&l.owner).expect("granule");
        if g["tag"] != "values" || g["vals"].as_array().is_some_and(|vs| vs.iter().all(call_only)) {
            continue;
        }
        let mut rewritten = g.clone();
        let mut found = Vec::new();
        carry(&mut rewritten, nreads, &mut found, true, &mut |c: &J| {
            let k = c.to_string();
            *carried_input.entry(k.clone()).or_insert_with(|| env.input_id(&format!("dependent {k}")))
        });
        if !rewritten["vals"].as_array().is_some_and(|vs| vs.iter().all(call_only)) {
            out.left.push(format!("lock {x}: {}", shape(&rewritten)));
            continue;
        }
        l.owner = serde_json::from_value(rewritten).expect("rewritten granule");
        staged[x] = true;
        for c in found {
            let i = carried_input[&c.to_string()];
            if !deed.staged.iter().any(|s| s.input == i) {
                let carried: Val = serde_json::from_value(c.clone()).expect("carried value");
                if field_form(&c, nreads) {
                    let (read, field, op) = parts(&c);
                    deed.staged.push(Staged { input: i, read, field, pick: op, source: None });
                    deed.premises.push(Premise { holds: Pred::cmp(carried, mithaq_ir::CmpOp::Eq, Val::input(i)), code: STAGED_CODE });
                } else {
                    deed.staged.push(Staged { input: i, read: 0, field: 0, pick: None, source: Some(carried.clone()) });
                    deed.premises.push(Premise { holds: Pred::cmp(Val::input(i), mithaq_ir::CmpOp::Eq, carried), code: STAGED_CODE });
                }
            }
            out.locks.push(format!("lock {x}: input {i} = {}", shape(&c)));
        }
    }
    // the carried values inside the inline queries of writes, cases, payloads, outboxes and
    // compensatables
    out.inline = carry_inline(deed, &super::optional_atoms(env));
    let locks = std::mem::take(&mut deed.protections.pessimistic);
    let (call, st): (Vec<_>, Vec<_>) = locks.into_iter().zip(staged).partition(|(_, s)| !s);
    deed.protections.pessimistic = call.into_iter().chain(st).map(|(l, _)| l).collect();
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
    let mut m: BTreeMap<String, FieldId> = BTreeMap::new();
    for p in deed.premises.iter().filter(|p| p.code == STAGED_CODE) {
        let h = serde_json::to_value(&p.holds).expect("pin");
        if h["tag"] != "cmp" || h["op"]["tag"] != "eq" {
            continue;
        }
        let input = |v: &J| (v["tag"] == "atom" && v["a"]["tag"] == "input").then(|| v["a"]["field"].as_i64()).flatten();
        let (c, i) = match (input(&h["l"]), input(&h["r"])) {
            (Some(i), None) => (&h["r"], i),
            (None, Some(i)) => (&h["l"], i),
            _ => continue,
        };
        let absent = c["a"]["tag"] == "fact"
            && c["a"]["read"].as_u64().zip(c["a"]["field"].as_i64()).is_some_and(|a| optional.contains(&a));
        if !absent && deed.staged.iter().any(|s| s.input as i64 == i) {
            m.insert(c.to_string(), i as FieldId);
        }
    }
    if m.is_empty() {
        return 0;
    }
    fn subst(x: &mut J, m: &BTreeMap<String, FieldId>, n: &mut usize) {
        let key = if x["tag"] == "holds" { json!({"tag": "atom", "a": x["a"]}).to_string() } else { x.to_string() };
        if let Some(&i) = m.get(&key) {
            let tag = if x["tag"] == "holds" { "holds" } else { "atom" };
            *x = json!({"tag": tag, "a": {"tag": "input", "field": i}});
            *n += 1;
            return;
        }
        match x {
            J::Array(xs) => xs.iter_mut().for_each(|y| subst(y, m, n)),
            J::Object(o) => o.values_mut().for_each(|y| subst(y, m, n)),
            _ => {}
        }
    }
    fn queries(x: &mut J, m: &BTreeMap<String, FieldId>, n: &mut usize) {
        match x {
            J::Array(xs) => xs.iter_mut().for_each(|y| queries(y, m, n)),
            J::Object(o) => {
                let tag = o.get("tag").and_then(|t| t.as_str()).unwrap_or("").to_string();
                if tag == "query" && o.contains_key("q") {
                    subst(o.get_mut("q").unwrap(), m, n);
                    return;
                }
                if tag == "whereOp" {
                    subst(o.get_mut("query").unwrap(), m, n);
                    if let Some(a) = o.get_mut("action") {
                        queries(a, m, n);
                    }
                    return;
                }
                o.values_mut().for_each(|y| queries(y, m, n));
            }
            _ => {}
        }
    }
    let mut n = 0;
    macro_rules! pass {
        ($f:expr) => {{
            let mut j = serde_json::to_value(&$f).expect("deed part");
            let before = n;
            queries(&mut j, &m, &mut n);
            if n != before {
                $f = serde_json::from_value(j).expect("deed part");
            }
        }};
    }
    pass!(deed.writes);
    pass!(deed.payload);
    pass!(deed.cases);
    pass!(deed.before);
    pass!(deed.owed);
    n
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
fn source_kind(src: &J, reads: &[J]) -> Option<i64> {
    match src["tag"].as_str()? {
        "top" => reads.get(src["read"].as_u64()? as usize)?["kind"].as_i64(),
        "query" => {
            let mut q = &src["q"];
            loop {
                match q["tag"].as_str()? {
                    "scan" => return q["kind"].as_i64(),
                    "limit" | "filter" => q = &q["inner"],
                    _ => return None,
                }
            }
        }
        _ => None,
    }
}

/// (4c /) See the call in `design_pass`.
pub(crate) fn each_store_keys(v: &mut J, reads: &[J], key_fields: &dyn Fn(i64) -> Option<Vec<i64>>, kept: &mut std::collections::BTreeSet<i64>) -> usize {
    fn is_slot0(k: &J) -> Option<i64> {
        (k["tag"] == "atom" && k["a"]["tag"] == "slot" && k["a"]["depth"] == 0).then(|| k["a"]["field"].as_i64()).flatten()
    }
    // the writes directly in an `each`'s body (through `when`s, no new binder)
    fn body_keys(ws: &mut J, item: i64, kf: &dyn Fn(i64) -> Option<Vec<i64>>, kept: &mut std::collections::BTreeSet<i64>) -> usize {
        let mut n = 0;
        for w in ws.as_array_mut().into_iter().flatten() {
            match w["tag"].as_str() {
                Some("when") => n += body_keys(&mut w["body"], item, kf, kept),
                Some("set" | "fill" | "unset" | "delete" | "insert") => {
                    if let Some(f) = is_slot0(&w["key"]) {
                        if f >= 0 && kf(item).as_deref() == Some(&[f][..]) {
                            w["key"]["a"]["field"] = J::from(-1);
                            n += 1;
                        } else if f >= 0 {
                            kept.insert(item);
                        }
                    }
                }
                _ => {}
            }
        }
        n
    }
    let mut n = 0;
    match v {
        J::Object(m) => {
            if m.get("tag").and_then(|t| t.as_str()) == Some("each") {
                let last_join = m.get("joins").and_then(|j| j.as_array()).and_then(|j| j.last());
                let row = match last_join {
                    Some(j) => source_kind(&j["source"], reads),
                    _ => m.get("items").filter(|i| i["tag"] == "source").and_then(|i| source_kind(&i["s"], reads)),
                };
                if let Some(item) = row {
                    if let Some(body) = m.get_mut("body") {
                        n += body_keys(body, item, key_fields, kept);
                    }
                }
            }
            if m.get("tag").and_then(|t| t.as_str()) == Some("query") {
                // the base scan's top-level pins
                let mut q = m.get_mut("q");
                while let Some(x) = q {
                    match x["tag"].as_str() {
                        Some("scan") => {
                            let kind = x["kind"].as_i64().unwrap_or(-1);
                            let key = key_fields(kind);
                            let w = &mut x["when"];
                            n += packed_key_pin(w, key.as_deref());
                            let mut cs: Vec<&mut J> = if w["tag"] == "and" { w["ps"].as_array_mut().map(|a| a.iter_mut().collect()).unwrap_or_default() } else { vec![w] };
                            for c in cs.iter_mut() {
                                if c["tag"] == "cmp" && c["op"]["tag"] == "eq" {
                                    for side in ["l", "r"] {
                                        if let Some(f) = is_slot0(&c[side]) {
                                            if f >= 0 && key.as_deref() == Some(&[f][..]) {
                                                c[side]["a"]["field"] = J::from(-1);
                                                n += 1;
                                            }
                                        }
                                    }
                                }
                            }
                            break;
                        }
                        Some("limit" | "filter" | "asWritten") => q = x.get_mut("inner"),
                        _ => break,
                    }
                }
            }
            for (_, x) in m.iter_mut() {
                n += each_store_keys(x, reads, key_fields, kept);
            }
        }
        J::Array(a) => a.iter_mut().for_each(|x| n += each_store_keys(x, reads, key_fields, kept)),
        _ => {}
    }
    n
}

/// A scan's condition `all [s0.a == s1.x, s0.b == s1.y, ..]` pinning every field of its kind's
/// composite `#[key]` (`key`, in key order) to columns of one outer item compares the record's store key instead: `s0.-1 == (x pair y)`,
/// packed as a lookup's key is (`follow k[(x pair y)]`), the other conjuncts kept. The same record,
/// named by key, so a per-item lock by key covers it as it covers a single-field key's pin.
/// Returns 1 where it rewrote `w`.
fn packed_key_pin(w: &mut J, key: Option<&[i64]>) -> usize {
    let Some(key) = key.filter(|k| k.len() > 1) else { return 0 };
    if w["tag"] != "and" {
        return 0;
    }
    let slot0 = |v: &J| (v["tag"] == "atom" && v["a"]["tag"] == "slot" && v["a"]["depth"] == 0).then(|| v["a"]["field"].as_i64()).flatten();
    let ps = w["ps"].as_array().cloned().unwrap_or_default();
    // per key field, the conjunct pinning it and the value it is pinned to
    let mut pinned: Vec<(usize, J)> = Vec::new();
    for f in key {
        let hit = ps.iter().enumerate().find_map(|(i, c)| {
            if c["tag"] != "cmp" || c["op"]["tag"] != "eq" {
                return None;
            }
            match (slot0(&c["l"]), slot0(&c["r"])) {
                (Some(g), None) if g == *f => Some((i, c["r"].clone())),
                (None, Some(g)) if g == *f => Some((i, c["l"].clone())),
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
    let outer = |v: &J| (v["tag"] == "atom" && v["a"]["tag"] == "slot").then(|| v["a"]["depth"].as_u64()).flatten().filter(|d| *d > 0);
    let depths: Vec<Option<u64>> = pinned.iter().map(|(_, v)| outer(v)).collect();
    if depths[0].is_none() || depths.iter().any(|d| *d != depths[0]) {
        return 0;
    }
    let Ok(vals) = pinned.iter().map(|(_, v)| serde_json::from_value::<Val>(v.clone())).collect::<Result<Vec<_>, _>>() else { return 0 };
    let packed = vals.into_iter().reduce(|a, b| Val::bin(mithaq_ir::BinOp::Pair, a, b)).expect("two parts or more");
    let pin = serde_json::to_value(Pred::cmp(Val::slot(0, -1), mithaq_ir::CmpOp::Eq, packed)).expect("pred");
    let mut rest: Vec<J> = vec![pin];
    rest.extend(ps.into_iter().enumerate().filter(|(i, _)| !pinned.iter().any(|(j, _)| j == i)).map(|(_, c)| c));
    *w = if rest.len() == 1 { rest.pop().expect("one") } else { json!({ "tag": "and", "ps": rest }) };
    1
}

/// In a write's key (`in_key`: inside one already) or a lock's value: every `orderStatistic` whose
/// field is its kind's single `#[key]` field reads the row's store key instead (`field: null`).
/// Returns the sites changed.
fn store_keys(v: &mut J, reads: &[J], key_fields: &dyn Fn(i64) -> Option<Vec<i64>>, in_key: bool) -> usize {
    let mut n = 0;
    match v {
        J::Object(m) => {
            if in_key && m.get("tag").and_then(|t| t.as_str()) == Some("orderStatistic") {
                if let (Some(f), Some(k)) = (m.get("field").and_then(|f| f.as_i64()), m.get("source").and_then(|s| source_kind(s, reads))) {
                    if key_fields(k).as_deref() == Some(&[f][..]) {
                        m.insert("field".into(), J::Null);
                        n += 1;
                    }
                }
            }
            let is_write = matches!(m.get("tag").and_then(|t| t.as_str()), Some("set" | "fill" | "unset" | "delete" | "insert"));
            for (key, x) in m.iter_mut() {
                n += store_keys(x, reads, key_fields, in_key || (is_write && key == "key"));
            }
        }
        J::Array(a) => a.iter_mut().for_each(|x| n += store_keys(x, reads, key_fields, in_key)),
        _ => {}
    }
    n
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
    use mithaq_ir::{Atom, CmpOp, ReadId, Write};
    type Held = std::collections::BTreeSet<(ReadId, FieldId)>;
    fn keys(ws: &mut [Write], held: &Held, carried: &BTreeMap<(ReadId, FieldId), FieldId>) {
        for w in ws {
            match w {
                Write::Insert { key, .. } | Write::Set { key, .. } | Write::Delete { key, .. } | Write::Unset { key, .. } | Write::Fill { key, .. } => {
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
    let optional: BTreeMap<mithaq_ir::KindId, Vec<FieldId>> = design.kinds.iter().map(|k| (k.kind, k.optional.clone())).collect();
    let mut guarded = 0;
    for deed in design.deeds.iter_mut() {
        // the field-form entries whose field may be absent, each with its carried input
        let carried: BTreeMap<(ReadId, FieldId), FieldId> = deed
            .staged
            .iter()
            .filter(|s| s.source.is_none() && s.pick.is_none())
            .filter(|s| deed.reads.get(s.read as usize).and_then(|r| optional.get(&r.kind)).is_some_and(|o| o.contains(&s.field)))
            .map(|s| ((s.read, s.field), s.input))
            .collect();
        if carried.is_empty() {
            continue;
        }
        for p in deed.premises.iter_mut().filter(|p| p.code == STAGED_CODE) {
            let Pred::Cmp { l, op: CmpOp::Eq, r } = &p.holds else { continue };
            let (Val::Atom { a: a @ Atom::Fact { read, field } }, Val::Atom { a: Atom::Input { field: i } }) = (&**l, &**r) else { continue };
            if carried.get(&(*read, *field)) != Some(i) {
                continue;
            }
            p.holds = Pred::or(vec![Pred::negate(Pred::Holds { a: a.clone() }), p.holds.clone()]);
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
fn negated_held_conjuncts(p: &Pred, out: &mut std::collections::BTreeSet<(mithaq_ir::ReadId, FieldId)>) {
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
fn held_where_none(whens: &[&Pred], out: &mut std::collections::BTreeSet<(mithaq_ir::ReadId, FieldId)>) {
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
    let always = (0..1u32 << vs.len()).filter(|bits| whens.iter().all(|w| !eval(w, &vs, *bits))).reduce(|a, b| a & b);
    for (i, v) in vs.iter().enumerate() {
        if always.is_some_and(|a| a >> i & 1 == 1) {
            super::guard::held_conjuncts(v, out);
        }
    }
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
    let changed: BTreeMap<i64, std::collections::BTreeSet<i64>> = design
        .kinds
        .iter()
        .map(|k| {
            let f = k.raise.iter().chain(&k.lower).chain(&k.clear).chain(&k.fill).map(|f| *f as i64).collect();
            (k.kind as i64, f)
        })
        .collect();
    let key_fields = |kind: i64| -> Option<Vec<i64>> {
        let (name, _) = shared.kinds.iter().find(|(_, id)| **id as i64 == kind)?;
        let info = mithaq::inspect::kind_info(name)?;
        info.key.iter().map(|f| shared.field_id(name, f).map(|x| x as i64)).collect()
    };
    for (di, deed) in design.deeds.iter_mut().enumerate() {
        let mut d = serde_json::to_value(&*deed).expect("deed");
        let reads: Vec<J> = d["reads"].as_array().cloned().unwrap_or_default();
        let mut pinned = Vec::new();
        for part in ["writes", "payload", "cases", "compensatable", "outbox"] {
            pin_scans(&mut d[part], &reads, &changed, &key_fields, &mut pinned);
        }
        // the hoist
        let mut new_reads: Vec<J> = Vec::new();
        let mut hoisted = Vec::new();
        let mut not_hoisted = Vec::new();
        for part in ["preconditions", "writes", "payload", "cases", "compensatable", "outbox"] {
            hoist(&mut d[part], &reads, &mut new_reads, &mut hoisted, &mut not_hoisted);
        }
        let mut factored = 0usize;
        for part in ["preconditions", "writes", "payload", "cases", "compensatable", "outbox"] {
            factored += factor_row_guards(&mut d[part]);
        }
        if factored > 0 {
            out.factored.push(format!("deed {di}: {factored} conditions"));
        }
        let mut bounded = 0;
        for part in ["preconditions", "writes", "payload", "cases", "compensatable", "outbox"] {
            bounded += guard_aggregates(&mut d[part], &Default::default());
        }
        if bounded > 0 {
            out.factored.push(format!("deed {di}: {bounded} max/min comparisons guarded"));
            factored += bounded;
        }
        // a write's or a lock's key that is a selected row's `#[key]` field is that row's store key
        // (`orderStatistic … (some k)` → `… none`, `k` the kind's one key field)
        let mut w1 = 0usize;
        for part in ["writes", "cases", "compensatable", "outbox"] {
            w1 += store_keys(&mut d[part], &reads, &key_fields, false);
        }
        for fam in ["pessimistic", "optimistic"] {
            for c in d["protections"][fam].as_array_mut().into_iter().flatten() {
                for v in c["granule"]["vals"].as_array_mut().into_iter().flatten() {
                    w1 += store_keys(v, &reads, &key_fields, true);
                }
            }
        }
        if w1 > 0 {
            out.store_keys.push(format!("deed {di}: {w1}"));
            factored += w1;
        }
        // (Lean) an `each` write keyed by its item's field that is the item kind's one `#[key]`
        // field keys by the item's store key (`slot 0 -1`); (Lean) an inline scan pinning its
        // kind's one key field compares the record's store key (`slot0.-1 = v`): the same record,
        // named by key. A field that is not the store key stays, its kind listed.
        let mut sk = 0usize;
        let mut kept: std::collections::BTreeSet<i64> = Default::default();
        for part in ["preconditions", "writes", "payload", "cases", "compensatable", "outbox"] {
            {
                sk += each_store_keys(&mut d[part], &reads, &key_fields, &mut kept);
            }
        }
        if sk > 0 {
            out.store_keys.push(format!("deed {di}: {sk} each items / inline pins by store key"));
            factored += sk;
        }
        for k in kept {
            let n = shared.kinds.iter().find(|(_, x)| **x as i64 == k).map(|(n, _)| n.clone()).unwrap_or_default();
            out.store_keys.push(format!("deed {di}: an each item keyed by a field of {n}, not its store key: kept"));
        }
        if pinned.is_empty() && hoisted.is_empty() && factored == 0 {
            out.not_hoisted.extend(not_hoisted.into_iter().map(|s| format!("deed {di}: {s}")));
            continue;
        }
        d["reads"].as_array_mut().expect("reads").extend(new_reads);
        *deed = serde_json::from_value(d).expect("deed after the pass");
        out.pinned.extend(pinned.into_iter().map(|s| format!("deed {di}: {s}")));
        out.hoisted.extend(hoisted.into_iter().map(|s| format!("deed {di}: {s}")));
        out.not_hoisted.extend(not_hoisted.into_iter().map(|s| format!("deed {di}: {s}")));
    }
    for deed in design.deeds.iter_mut() {
        let targets: Vec<usize> = design
            .arenas
            .iter()
            .filter(|a| a.arena == deed.decides_in)
            .flat_map(|a| a.runs.iter())
            .filter_map(|c| match c {
                mithaq_ir::Clause::Optimistic { mech: mithaq_ir::OptimisticClause::PredicateCas { perm, target: mithaq_ir::RetestTarget::Premise { idx }, .. } } if *perm == deed.permission => Some(*idx as usize),
                _ => None,
            })
            .collect();
        let follow = |p: &Pred| match p {
            Pred::Every { items: mithaq_ir::Items::List { l }, joins, body } if joins.is_empty() => match &**body {
                Pred::Follow { kind, key, when } => Some((l.clone(), *kind, key.clone(), when.clone())),
                _ => None,
            },
            _ => None,
        };
        let mut entries: Vec<mithaq_ir::ScanEntry> = Vec::new();
        for (i, p) in deed.premises.iter().enumerate() {
            let Some((l, k, key, when)) = follow(&p.holds) else { continue };
            let backed = targets.contains(&i)
                || (matches!(&*when, Pred::And { ps } if ps.is_empty())
                    && targets.iter().any(|t| deed.premises.get(*t).and_then(|q| follow(&q.holds)).is_some_and(|(l2, k2, key2, _)| l2 == l && k2 == k && key2 == key)));
            if backed {
                entries.push(mithaq_ir::ScanEntry { at: format!("/preconditions/{i}/holds/body"), as_: mithaq_ir::ScanAs::Found, when: None });
            }
        }
        if entries.is_empty() {
            continue;
        }
        for c in deed.protections.optimistic.iter_mut() {
            if let mithaq_ir::OptimisticCheck::ReadsSnapshot { scans } = c {
                out.scans.extend(entries.iter().map(|e| e.at.clone()));
                scans.extend(entries.clone());
            }
        }
    }
    // (Lean `asWrittenNested`) the export never writes an `asWritten` inside another's query (Lean
    // would apply the prefix twice)
    for (di, deed) in design.deeds.iter().enumerate() {
        let d = serde_json::to_value(deed).expect("deed");
        assert!(!as_written_nested(&d), "export: deed {di} has an asWritten nested in another's query");
    }
    // the arenas' constraints (re-test targets copy the deeds' conditions)
    let mut a = serde_json::to_value(&design.arenas).expect("arenas");
    let n = factor_row_guards(&mut a) + guard_aggregates(&mut a, &Default::default());
    if n > 0 {
        design.arenas = serde_json::from_value(a).expect("arenas after the pass");
        out.factored.push(format!("arenas: {n}"));
    }
    // the pins over fields that may be absent, guarded
    guard_pins(design);
    out
}

/// (z, f) of a (P) guard.
fn p_guard(p: &J) -> Option<(u64, i64)> {
    (row_guard(p) && p["tag"] == "not").then(|| (p["p"]["items"]["s"]["read"].as_u64(), p["p"]["body"]["p"]["a"]["field"].as_i64())).and_then(|(z, f)| Some((z?, f?)))
}

/// The (P) guards a predicate's truth gives (its `and` conjuncts, nested).
fn p_held(p: &J, g: &mut std::collections::BTreeSet<(u64, i64)>) {
    if let Some(x) = p_guard(p) {
        g.insert(x);
    }
    if p["tag"] == "and" {
        p["ps"].as_array().into_iter().flatten().for_each(|q| p_held(q, g));
    }
}

/// `max`/`min` of a field over a top read, reached through arithmetic only (not inside a call, an
/// `ite`, a fold or a query): absent where no row holds the field, and then the arithmetic is absent.
fn direct_aggs(v: &J, out: &mut Vec<(u64, i64)>) {
    match v["tag"].as_str() {
        Some("aggregate") => {
            let op = &v["op"];
            if v["source"]["tag"] == "top" && matches!(op["tag"].as_str(), Some("max" | "min")) {
                if let (Some(z), Some(f)) = (v["source"]["read"].as_u64(), op["field"].as_i64()) {
                    if f >= 0 && !out.contains(&(z, f)) {
                        out.push((z, f));
                    }
                }
            }
        }
        Some("bin") => {
            direct_aggs(&v["l"], out);
            direct_aggs(&v["r"], out);
        }
        _ => {}
    }
}

fn p_pred(z: u64, f: i64) -> J {
    json!({"tag": "not", "p": {"tag": "every", "items": {"tag": "source", "s": {"tag": "top", "read": z}}, "joins": [],
        "body": {"tag": "not", "p": {"tag": "holds", "a": {"tag": "slot", "depth": 0, "field": f}}}}})
}

/// Returns the sites guarded.
fn guard_aggregates(x: &mut J, g: &std::collections::BTreeSet<(u64, i64)>) -> usize {
    let mut n = 0;
    match x {
        J::Array(xs) => xs.iter_mut().for_each(|y| n += guard_aggregates(y, g)),
        J::Object(o) => {
            let tag = o.get("tag").and_then(|t| t.as_str()).unwrap_or("").to_string();
            match tag.as_str() {
                "and" => {
                    let mut g2 = g.clone();
                    if let Some(ps) = o.get("ps").and_then(|p| p.as_array()) {
                        ps.iter().for_each(|q| p_held(q, &mut g2));
                    }
                    if let Some(ps) = o.get_mut("ps") {
                        n += guard_aggregates(ps, &g2);
                    }
                    return n;
                }
                "when" if o.contains_key("cond") => {
                    let mut g2 = g.clone();
                    p_held(&o["cond"], &mut g2);
                    n += guard_aggregates(o.get_mut("cond").unwrap(), g);
                    if let Some(b) = o.get_mut("body") {
                        n += guard_aggregates(b, &g2);
                    }
                    return n;
                }
                "ite" => {
                    let mut g2 = g.clone();
                    p_held(&o["cond"], &mut g2);
                    n += guard_aggregates(o.get_mut("cond").unwrap(), g);
                    n += guard_aggregates(o.get_mut("t").unwrap(), &g2);
                    n += guard_aggregates(o.get_mut("f").unwrap(), g);
                    return n;
                }
                "countAtLeast" | "cmp" => {
                    let mut aggs = Vec::new();
                    if tag == "countAtLeast" {
                        direct_aggs(&o["n"], &mut aggs);
                    } else {
                        direct_aggs(&o["l"], &mut aggs);
                        direct_aggs(&o["r"], &mut aggs);
                    }
                    aggs.retain(|a| !g.contains(a));
                    if !aggs.is_empty() {
                        let me = J::Object(o.clone());
                        let ne = tag == "cmp" && me["op"]["tag"] == "ne";
                        *x = if ne {
                            json!({"tag": "or", "ps": aggs.iter().map(|(z, f)| p_pred(*z, *f)["p"].clone()).chain([me]).collect::<Vec<_>>()})
                        } else {
                            json!({"tag": "and", "ps": aggs.iter().map(|(z, f)| p_pred(*z, *f)).chain([me]).collect::<Vec<_>>()})
                        };
                        return 1;
                    }
                    return 0;
                }
                _ => {}
            }
            // a case: its body under its own condition
            if o.contains_key("when") && o.contains_key("writes") && !o.contains_key("tag") {
                let mut g2 = g.clone();
                p_held(&o["when"], &mut g2);
                for (k, v) in o.iter_mut() {
                    n += guard_aggregates(v, if k == "when" { g } else { &g2 });
                }
                return n;
            }
            o.values_mut().for_each(|y| n += guard_aggregates(y, g));
        }
        _ => {}
    }
    n
}

/// The top-level conjuncts of a scan's `when`.
fn conjuncts(p: &J) -> Vec<J> {
    match p["tag"].as_str() {
        Some("and") => p["ps"].as_array().cloned().unwrap_or_default(),
        Some(_) => vec![p.clone()],
        None => Vec::new(),
    }
}

/// `cmp (slot 0 f) eq v` (either side) as `(f, v)`.
fn slot_eq(c: &J) -> Option<(i64, J)> {
    if c["tag"] != "cmp" || c["op"]["tag"] != "eq" {
        return None;
    }
    let slot = |v: &J| (v["tag"] == "atom" && v["a"]["tag"] == "slot" && v["a"]["depth"] == 0).then(|| v["a"]["field"].as_i64()).flatten();
    match (slot(&c["l"]), slot(&c["r"])) {
        (Some(f), None) => Some((f, c["r"].clone())),
        (None, Some(f)) => Some((f, c["l"].clone())),
        _ => None,
    }
}

fn pin_scans(
    x: &mut J,
    reads: &[J],
    changed: &BTreeMap<i64, std::collections::BTreeSet<i64>>,
    key_fields: &dyn Fn(i64) -> Option<Vec<i64>>,
    out: &mut Vec<String>,
) {
    match x {
        J::Array(xs) => xs.iter_mut().for_each(|y| pin_scans(y, reads, changed, key_fields, out)),
        J::Object(o) => {
            if o.get("tag").and_then(|t| t.as_str()) == Some("scan") {
                let kind = o.get("kind").and_then(|k| k.as_i64()).unwrap_or(-1);
                let when = o.get("when").cloned().unwrap_or(J::Null);
                if let Some(add) = scan_pins(kind, &when, reads, changed, key_fields) {
                    let mut ps = conjuncts(&when);
                    let n = add.len();
                    ps.extend(add);
                    o.insert("when".into(), json!({"tag": "and", "ps": ps}));
                    out.push(format!("scan of kind {kind}: {n} pin(s) of its read added"));
                }
            }
            o.values_mut().for_each(|y| pin_scans(y, reads, changed, key_fields, out));
        }
        _ => {}
    }
}

/// ′'s pins for one scan, if it names a declared read's first record by its whole key.
fn scan_pins(
    kind: i64,
    when: &J,
    reads: &[J],
    changed: &BTreeMap<i64, std::collections::BTreeSet<i64>>,
    key_fields: &dyn Fn(i64) -> Option<Vec<i64>>,
) -> Option<Vec<J>> {
    let keys = key_fields(kind)?;
    if keys.is_empty() {
        return None;
    }
    let cs = conjuncts(when);
    let eqs: Vec<(i64, J)> = cs.iter().filter_map(slot_eq).collect();
    // the one read whose first record every key field is pinned to
    let mut read = None;
    for k in &keys {
        let v = eqs.iter().find(|(f, v)| f == k && v["tag"] == "orderStatistic" && v["field"].as_i64() == Some(*k)).map(|(_, v)| v)?;
        let op = &v["op"];
        if v["source"]["tag"] != "top" || op["tag"] != "nth" || op["index"] != json!({"tag": "const", "n": 0}) {
            return None;
        }
        let r = v["source"]["read"].as_u64()?;
        if read.is_some_and(|x| x != r) {
            return None;
        }
        read = Some(r);
    }
    let r = reads.get(read? as usize)?;
    if r["kind"].as_i64() != Some(kind) || r["spec"]["tag"] != "select" || r["spec"]["q"]["tag"] != "scan" || r["spec"]["q"]["kind"].as_i64() != Some(kind) {
        return None;
    }
    let ch = changed.get(&kind)?;
    let add: Vec<J> = conjuncts(&r["spec"]["q"]["when"])
        .into_iter()
        .filter(|c| slot_eq(c).is_some_and(|(f, v)| !ch.contains(&f) && call_only(&v)))
        .filter(|c| !cs.contains(c))
        .collect();
    (!add.is_empty()).then_some(add)
}

fn hoist(x: &mut J, reads: &[J], new_reads: &mut Vec<J>, done: &mut Vec<String>, left: &mut Vec<String>) {
    match x {
        J::Array(xs) => xs.iter_mut().for_each(|y| hoist(y, reads, new_reads, done, left)),
        J::Object(o) => {
            let tag = o.get("tag").and_then(|t| t.as_str()).unwrap_or("").to_string();
            // not under `asWritten`, not a `whereOp`'s scan
            if tag == "asWritten" {
                return;
            }
            if tag == "whereOp" {
                if let Some(a) = o.get_mut("action") {
                    hoist(a, reads, new_reads, done, left);
                }
                return;
            }
            if tag == "found" {
                if let Some(q) = presence(&o["source"]) {
                    let inner = &q["inner"]["inner"];
                    match reads.iter().position(|r| r["spec"]["tag"] == "select" && r["spec"]["q"] == *inner) {
                        Some(r) => {
                            let read = json!({"kind": reads[r]["kind"], "spec": {"tag": "select", "q": q}});
                            let id = match reads.iter().chain(new_reads.iter()).position(|x| *x == read) {
                                Some(i) => i,
                                None => {
                                    new_reads.push(read);
                                    reads.len() + new_reads.len() - 1
                                }
                            };
                            o.insert("source".into(), json!({"tag": "top", "read": id}));
                            done.push(format!("read {r}'s first row: read {id}"));
                        }
                        None => left.push(format!("presence test over a query that is no declared read: {}", shape(inner))),
                    }
                    return;
                }
            }
            o.values_mut().for_each(|y| hoist(y, reads, new_reads, done, left));
        }
        _ => {}
    }
}

/// `query (filter (limit q [] (const 1)) (holds (slot 0 f)))`: its query.
fn presence(src: &J) -> Option<J> {
    if src["tag"] != "query" {
        return None;
    }
    let q = &src["q"];
    let l = &q["inner"];
    let h = &q["when"];
    (q["tag"] == "filter"
        && l["tag"] == "limit"
        && l["order"].as_array().is_some_and(|o| o.is_empty())
        && l["n"] == json!({"tag": "const", "n": 1})
        && h["tag"] == "holds"
        && h["a"]["tag"] == "slot"
        && h["a"]["depth"] == 0)
        .then(|| q.clone())
}

/// Replace, inside read `r`'s spec, every value carried from an earlier read by `input i`; `found`
/// gets each carried value (new or not, in order). With `sources`, a value over earlier reads that
/// is no field form is carried whole, its largest such value.
fn carry(x: &mut J, r: u64, found: &mut Vec<J>, sources: bool, alloc: &mut dyn FnMut(&J) -> FieldId) {
    let c = carried_value(x, r).or_else(|| (sources && source_value(x, r)).then(|| x.clone()));
    if let Some(c) = c {
        let i = alloc(&c);
        if !found.contains(&c) {
            found.push(c);
        }
        // `holds (fact ..)` tests the carried input
        let tag = if x["tag"] == "holds" { "holds" } else { "atom" };
        *x = json!({"tag": tag, "a": {"tag": "input", "field": i}});
        return;
    }
    match x {
        J::Array(xs) => xs.iter_mut().for_each(|y| carry(y, r, found, sources, alloc)),
        J::Object(m) => m.values_mut().for_each(|y| carry(y, r, found, sources, alloc)),
        _ => {}
    }
}

/// `c` (a carried value) is one of the field forms (`carried_value`'s shapes).
fn field_form(c: &J, r: u64) -> bool {
    carried_value(c, r).is_some()
}

/// `x` is a `Val` over earlier reads alone (Lean's `sourceReadsTheCall` / `sourceReadsLater`): it
/// names a read, every read it names is before `r`, and it reads no call input, list, slot, stored
/// value, inline query or `asWritten`.
fn source_value(x: &J, r: u64) -> bool {
    const VALS: [&str; 9] = ["atom", "bin", "ite", "apply", "opaqueFold", "orderStatistic", "aggregate", "among", "opaqueRead"];
    fn clean(x: &J, r: u64) -> bool {
        match x {
            J::Array(xs) => xs.iter().all(|y| clean(y, r)),
            J::Object(m) => {
                let tag = m.get("tag").and_then(|t| t.as_str()).unwrap_or("");
                if matches!(tag, "input" | "slot" | "old" | "asWritten" | "query" | "list" | "inList" | "listFold" | "carries" | "inTuple") {
                    return false;
                }
                if tag == "opaqueRead" && (m.get("inputs").and_then(|i| i.as_array()).is_some_and(|i| !i.is_empty()) || m.get("list").is_some_and(|l| !l.is_null())) {
                    return false;
                }
                let earlier = |v: &J| v.as_u64().is_some_and(|z| z < r);
                if let Some(z) = m.get("read") {
                    if !earlier(z) {
                        return false;
                    }
                }
                if let Some(J::Array(zs)) = m.get("reads") {
                    if !zs.iter().all(earlier) {
                        return false;
                    }
                }
                m.values().all(|y| clean(y, r))
            }
            _ => true,
        }
    }
    x.get("tag").and_then(|t| t.as_str()).is_some_and(|t| VALS.contains(&t)) && reads_any(x) && clean(x, r)
}

/// `x` as a carried value of an earlier read (Lean's `dependentValue`), as a `Val`'s JSON.
fn carried_value(x: &J, r: u64) -> Option<J> {
    let tag = x.get("tag")?.as_str()?;
    let earlier = |v: &J| v.as_u64().filter(|z| *z < r);
    match tag {
        "atom" | "holds" => {
            let a = x.get("a")?;
            (a.get("tag")?.as_str()? == "fact").then_some(())?;
            earlier(a.get("read")?)?;
            Some(json!({"tag": "atom", "a": a}))
        }
        "orderStatistic" | "aggregate" => {
            let src = x.get("source")?;
            (src.get("tag")?.as_str()? == "top").then_some(())?;
            earlier(src.get("read")?)?;
            x.get("field")?.as_u64()?;
            let op = x.get("op")?;
            match op.get("tag")?.as_str()? {
                // Lean recognises a pin of `nth` only at a constant index
                "nth" => (op.get("index")?.get("tag")?.as_str()? == "const").then_some(())?,
                "sumJoined" => return None,
                _ => {}
            }
            Some(x.clone())
        }
        _ => None,
    }
}

fn parts(c: &J) -> (u64, FieldId, Option<mithaq_ir::PickOp>) {
    if c["tag"] == "atom" {
        let a = &c["a"];
        return (a["read"].as_u64().unwrap(), a["field"].as_i64().unwrap() as FieldId, None);
    }
    let op = serde_json::from_value(c["op"].clone()).expect("op");
    (c["source"]["read"].as_u64().unwrap(), c["field"].as_i64().unwrap() as FieldId, Some(op))
}

/// Lean's `keyReadsAFact` on read `r`'s spec: a by-key key not of the call alone, or a query
/// naming a read.
fn names_a_read(spec: &J, _r: usize) -> bool {
    match spec["tag"].as_str() {
        Some("byKey") => !call_only(&spec["key"]),
        _ => reads_any(&spec["q"]),
    }
}

fn call_only(v: &J) -> bool {
    match v["tag"].as_str().unwrap_or("") {
        "const" => true,
        "atom" | "holds" => v["a"]["tag"] == "input",
        "bin" => call_only(&v["l"]) && call_only(&v["r"]),
        "ite" => call_only_pred(&v["cond"]) && call_only(&v["t"]) && call_only(&v["f"]),
        "apply" => v["args"].as_array().is_some_and(|a| a.iter().all(call_only)),
        "inList" => call_only(&v["v"]),
        _ => false,
    }
}

fn call_only_pred(p: &J) -> bool {
    match p["tag"].as_str().unwrap_or("") {
        "cmp" => call_only(&p["l"]) && call_only(&p["r"]),
        "holds" => p["a"]["tag"] == "input",
        "inList" => call_only(&p["v"]),
        "not" => call_only_pred(&p["p"]),
        "and" | "or" => p["ps"].as_array().is_some_and(|a| a.iter().all(call_only_pred)),
        _ => false,
    }
}

/// Lean's `readsOfQueryRaw q != []`.
fn reads_any(x: &J) -> bool {
    match x {
        J::Array(xs) => xs.iter().any(reads_any),
        J::Object(m) => {
            let tag = m.get("tag").and_then(|t| t.as_str()).unwrap_or("");
            matches!(tag, "fact" | "keyOf" | "top" | "carries")
                || (tag == "opaqueRead" && m.get("reads").and_then(|r| r.as_array()).is_some_and(|r| !r.is_empty()))
                || m.values().any(reads_any)
        }
        _ => false,
    }
}

/// A short name of what names a read in `x` (for the counts).
fn shape(x: &J) -> String {
    fn go(x: &J, out: &mut Vec<String>) {
        match x {
            J::Array(xs) => xs.iter().for_each(|y| go(y, out)),
            J::Object(m) => {
                let tag = m.get("tag").and_then(|t| t.as_str()).unwrap_or("");
                let s = match tag {
                    "fact" | "keyOf" | "carries" | "opaqueRead" => Some(tag.to_string()),
                    "orderStatistic" | "aggregate" | "opaqueFold" | "among" | "listFold" if reads_any(x) => {
                        Some(format!("{tag}({})", m.get("op").and_then(|o| o.get("tag")).and_then(|t| t.as_str()).unwrap_or("")))
                    }
                    _ => None,
                };
                match s {
                    Some(s) => out.push(s),
                    None => m.values().for_each(|y| go(y, out)),
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    go(x, &mut out);
    out.sort();
    out.dedup();
    out.join(",")
}

/// The lock granules of `deed` keyed by a read.
pub fn fact_keyed_granules(deed: &Deed) -> usize {
    deed.protections
        .pessimistic
        .iter()
        .filter(|l| {
            let g = serde_json::to_value(&l.owner).expect("granule");
            g["tag"] == "values" && !g["vals"].as_array().is_some_and(|vs| vs.iter().all(call_only))
        })
        .count()
}

fn row_guard(p: &J) -> bool {
    let top = |s: &J| s["tag"] == "top" && s["read"].is_u64();
    match p["tag"].as_str() {
        Some("found") => top(&p["source"]),
        Some("countAtLeast") => top(&p["source"]) && p["n"]["tag"] == "const" && p["n"]["n"].as_i64().is_some_and(|n| n >= 1),
        Some("not") => {
            let e = &p["p"];
            e["tag"] == "every"
                && e["items"]["tag"] == "source"
                && top(&e["items"]["s"])
                && e["joins"].as_array().is_some_and(|j| j.is_empty())
                && e["body"]["tag"] == "not"
                && e["body"]["p"]["tag"] == "holds"
                && e["body"]["p"]["a"]["tag"] == "slot"
                && e["body"]["p"]["a"]["depth"] == 0
                && e["body"]["p"]["a"]["field"].as_i64().is_some_and(|f| f >= 0)
        }
        _ => false,
    }
}

/// `or [and [g, a..], and [g, b..],..]` where `g` is a (P)/(R) guard or a `holds` in every disjunct
/// becomes `and [g, or [and [a..], and [b..],..]]`: the same predicate (a common conjunct
/// distributes over `or`), so a `when`'s body, an `ite`'s branches and a case's body see `g` among
/// their condition's conjuncts (Lean `heldBy` and `guard::held_conjuncts` read through `and`
/// only). Returns the conditions changed.
///
/// *Example.* `when: any [all [?r0.3, found r2, in4 == 1], all [?r0.3, found r2, in4 == 2]]`
/// becomes `all [?r0.3, found r2, any [all [in4 == 1], all [in4 == 2]]]`, so a write keyed by
/// `r0.3` in the body is guarded.
fn factor_row_guards(x: &mut J) -> usize {
    let mut n = 0;
    match x {
        J::Array(xs) => xs.iter_mut().for_each(|y| n += factor_row_guards(y)),
        J::Object(o) => {
            let key = match o.get("tag").and_then(|t| t.as_str()) {
                Some("when") if o.contains_key("cond") => Some("cond"),
                Some("ite") => Some("cond"),
                None if o.contains_key("when") && o.contains_key("writes") => Some("when"),
                _ => None,
            };
            if let Some(k) = key {
                if let Some(c) = o.get_mut(k) {
                    if factor_or(c) {
                        n += 1;
                    }
                }
            }
            o.values_mut().for_each(|y| n += factor_row_guards(y));
        }
        _ => {}
    }
    n
}

fn factor_or(c: &mut J) -> bool {
    if c["tag"] != "or" {
        return false;
    }
    let Some(ds) = c["ps"].as_array() else { return false };
    if ds.len() < 2 || !ds.iter().all(|d| d["tag"] == "and") {
        return false;
    }
    let first: Vec<J> = ds[0]["ps"].as_array().cloned().unwrap_or_default();
    let common: Vec<J> = first
        .into_iter()
        .filter(|g| (row_guard(g) || g["tag"] == "holds") && ds.iter().all(|d| d["ps"].as_array().is_some_and(|ps| ps.contains(g))))
        .collect();
    if common.is_empty() {
        return false;
    }
    let rest: Vec<J> = ds
        .iter()
        .map(|d| json!({"tag": "and", "ps": d["ps"].as_array().unwrap().iter().filter(|p| !common.contains(p)).cloned().collect::<Vec<_>>()}))
        .collect();
    let mut ps = common;
    ps.push(json!({"tag": "or", "ps": rest}));
    *c = json!({"tag": "and", "ps": ps});
    true
}

/// (Lean) Some `asWritten` in `x` has another `asWritten` inside its query.
pub fn as_written_nested(x: &J) -> bool {
    fn has(x: &J) -> bool {
        match x {
            J::Array(xs) => xs.iter().any(has),
            J::Object(o) => o.get("tag").and_then(|t| t.as_str()) == Some("asWritten") || o.values().any(has),
            _ => false,
        }
    }
    match x {
        J::Array(xs) => xs.iter().any(as_written_nested),
        J::Object(o) => {
            (o.get("tag").and_then(|t| t.as_str()) == Some("asWritten") && o.get("inner").is_some_and(has))
                || o.values().any(as_written_nested)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_as_written_is_found() {
        let scan = json!({"tag": "scan", "kind": 1, "when": null});
        let one = json!({"tag": "asWritten", "inner": scan, "upTo": 1});
        assert!(!as_written_nested(&json!({"tag": "query", "q": one})));
        let inner_filter = json!({"tag": "filter", "inner": scan, "when": {"tag": "found", "source": {"tag": "query", "q": one}}});
        assert!(as_written_nested(&json!({"tag": "asWritten", "inner": inner_filter, "upTo": 2})));
        assert!(as_written_nested(&json!([{"x": {"tag": "asWritten", "inner": one, "upTo": 1}}])));
    }

    #[test]
    fn a_negated_condition_gives_what_its_disjuncts_deny() {
        use mithaq_ir::Atom;
        let held = |read, field| Pred::Holds { a: Atom::Fact { read, field } };
        let got = |p: &Pred| {
            let mut out = Default::default();
            negated_held_conjuncts(p, &mut out);
            out.into_iter().collect::<Vec<_>>()
        };
        // not(not(?r0.1)) is ?r0.1; through `or`, every disjunct is denied
        assert_eq!(got(&Pred::negate(held(0, 1))), [(0, 1)]);
        assert_eq!(got(&Pred::or(vec![Pred::negate(held(0, 1)), Pred::negate(Pred::And { ps: vec![held(2, 3), held(2, 4)] })])), [(0, 1), (2, 3), (2, 4)]);
        // a field the condition holds is absent in the fallback, and not(and [..]) denies no one conjunct
        assert_eq!(got(&held(0, 1)), []);
        assert_eq!(got(&Pred::And { ps: vec![Pred::negate(held(0, 1)), Pred::negate(held(0, 2))] }), []);
    }

    #[test]
    fn the_cases_together_give_the_fallback_its_guard() {
        use mithaq_ir::{Atom, ReadSource};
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
        let h = json!({"tag": "holds", "a": {"tag": "fact", "read": 0, "field": 3}});
        let a = json!({"tag": "holds", "a": {"tag": "input", "field": 1}});
        let b = json!({"tag": "found", "source": {"tag": "query", "q": {}}});
        let mut w = json!({"tag": "when", "cond": {"tag": "or", "ps": [{"tag": "and", "ps": [h, a]}, {"tag": "and", "ps": [b, h]}]}, "body": []});
        assert_eq!(factor_row_guards(&mut w), 1);
        assert_eq!(w["cond"], json!({"tag": "and", "ps": [h, {"tag": "or", "ps": [{"tag": "and", "ps": [a]}, {"tag": "and", "ps": [b]}]}]}));
    }

    #[test]
    fn a_common_row_guard_is_factored() {
        let p = json!({"tag": "not", "p": {"tag": "every", "items": {"tag": "source", "s": {"tag": "top", "read": 2}}, "joins": [],
            "body": {"tag": "not", "p": {"tag": "holds", "a": {"tag": "slot", "depth": 0, "field": 6}}}}});
        let a = json!({"tag": "holds", "a": {"tag": "input", "field": 1}});
        let b = json!({"tag": "holds", "a": {"tag": "input", "field": 2}});
        let mut w = json!({"tag": "when", "cond": {"tag": "or", "ps": [{"tag": "and", "ps": [a, p]}, {"tag": "and", "ps": [p, b]}]}, "body": []});
        assert_eq!(factor_row_guards(&mut w), 1);
        assert_eq!(w["cond"], json!({"tag": "and", "ps": [p, {"tag": "or", "ps": [{"tag": "and", "ps": [a]}, {"tag": "and", "ps": [b]}]}]}));
    }

    #[test]
    fn a_bound_reading_max_gets_its_row_guard() {
        let max = json!({"tag": "aggregate", "source": {"tag": "top", "read": 2}, "op": {"tag": "max", "field": 6}, "field": null});
        let mut x = json!({"tag": "countAtLeast", "source": {"tag": "top", "read": 4}, "n": {"tag": "bin", "op": {"tag": "add"}, "l": max, "r": {"tag": "const", "n": 1}}});
        let orig = x.clone();
        assert_eq!(guard_aggregates(&mut x, &Default::default()), 1);
        assert_eq!(x, json!({"tag": "and", "ps": [p_pred(2, 6), orig]}));
        // already guarded by a sibling conjunct: unchanged
        let mut y = json!({"tag": "and", "ps": [p_pred(2, 6), orig]});
        assert_eq!(guard_aggregates(&mut y, &Default::default()), 0);
    }
}
