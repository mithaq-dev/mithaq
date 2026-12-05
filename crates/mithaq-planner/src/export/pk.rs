//! `mithaq::inspect::KindInfo::key`) is read and locked by key where the deed pins that whole key:
//! 2. A body's lock on the group of the record stored at a key, under that grouping, is the lock on
//!    that key (the record's key columns are its key);
//! 3. (`BodyMap::key`) a writer body's packed key keeps its pack of the parts as the body writes
//!    them (an insert's: the pack of its own key fields).
//!
//! Not for a kind also locked by a grouping of other fields (see `apply`). Only for a kind whose
//! every insert in the design (deeds, cases, outboxes, bodies; an upsert's insert too) is keyed by
//! the pack of its own key-column values and no write or declaration changes a key column: then a
//! record's key and its key columns agree in every state, so the scan and the by-key read select
//! the same record. The store is unchanged (no SQL moves): its locks were already named by the key
//! columns (`key_lock(kind, <values>)`).

use std::collections::{BTreeMap, BTreeSet};

use mithaq_ir::Design;
use serde_json::{json, Value as J};

use crate::export::env::SharedIds;


/// `pack_key_exprs` over wire values: `((k1 pair k2) pair k3)`, one part as itself.
pub fn pack(parts: &[J]) -> Option<J> {
    let mut it = parts.iter();
    let mut acc = it.next()?.clone();
    for p in it {
        acc = json!({"tag": "bin", "op": {"tag": "pair"}, "l": acc, "r": p});
    }
    Some(acc)
}

fn tag(v: &J) -> &str {
    v.get("tag").and_then(|t| t.as_str()).unwrap_or("")
}

/// A call value or a constant.
fn plain(v: &J) -> bool {
    tag(v) == "const" || (tag(v) == "atom" && v.pointer("/a/tag").and_then(|t| t.as_str()) == Some("input"))
}

/// The design's kinds keyed by columns: kind id → key field ids in key order.
fn keyed_kinds(shared: &SharedIds) -> BTreeMap<i64, Vec<i64>> {
    shared
        .kinds
        .iter()
        .filter_map(|(name, id)| {
            let info = mithaq::inspect::kind_info(name)?;
            if info.key.is_empty() {
                return None;
            }
            let fids: Option<Vec<i64>> = info.key.iter().map(|k| info.fields.iter().position(|(f, _)| f == k).map(|p| p as i64)).collect();
            Some((*id as i64, fids?))
        })
        .collect()
}

/// A write list's fields as `(field, value)` pairs.
fn pairs(v: &J) -> Vec<(i64, J)> {
    v.as_array().into_iter().flatten().filter_map(|p| Some((p.get(0)?.as_i64()?, p.get(1)?.clone()))).collect()
}

/// `key` is the pack of `fields`' values at `pk`, in key order.
fn keyed_by_fields(key: &J, fields: &[(i64, J)], pk: &[i64]) -> bool {
    let parts: Option<Vec<J>> = pk.iter().map(|f| fields.iter().find(|(x, _)| x == f).map(|(_, v)| v.clone())).collect();
    parts.and_then(|p| pack(&p)).is_some_and(|p| &p == key)
}

/// Kinds (of `pk`) some write or declaration of the design breaks the invariant for, with why.
fn broken(j: &J, pk: &BTreeMap<i64, Vec<i64>>) -> BTreeMap<i64, String> {
    let mut out = BTreeMap::new();
    for k in j["kinds"].as_array().into_iter().flatten() {
        let Some(id) = k["kind"].as_i64() else { continue };
        let Some(fs) = pk.get(&id) else { continue };
        for list in ["raise", "lower", "clear", "fill"] {
            if k[list].as_array().into_iter().flatten().any(|f| f.as_i64().is_some_and(|f| fs.contains(&f))) {
                out.insert(id, format!("kind declares a key column in `{list}`"));
            }
        }
    }
    fn walk(v: &J, pk: &BTreeMap<i64, Vec<i64>>, out: &mut BTreeMap<i64, String>) {
        match v {
            J::Object(m) => {
                let kind = m.get("kind").and_then(|k| k.as_i64());
                match (tag(v), kind.and_then(|k| pk.get(&k).map(|f| (k, f)))) {
                    ("insert", Some((k, fs))) => {
                        if !keyed_by_fields(&m["key"], &pairs(&m["fields"]), fs) {
                            out.entry(k).or_insert_with(|| format!("an insert keyed otherwise: {}", m["key"]));
                        }
                    }
                    ("set" | "unset" | "fill", Some((k, fs))) => {
                        if m["field"].as_i64().is_some_and(|f| fs.contains(&f)) {
                            out.entry(k).or_insert_with(|| "a write of a key column".into());
                        }
                        if let Some(ia) = m.get("ifAbsent").filter(|x| !x.is_null()) {
                            if !keyed_by_fields(&m["key"], &pairs(ia), fs) {
                                out.entry(k).or_insert_with(|| format!("an upsert keyed otherwise: {}", m["key"]));
                            }
                        }
                    }
                    ("whereOp", _) => {
                        let k = v.pointer("/query/kind").and_then(|k| k.as_i64()).or_else(|| scan_kind(&m["query"]));
                        if let (Some(k), Some(f)) = (k, v.pointer("/action/field").and_then(|f| f.as_i64())) {
                            if pk.get(&k).is_some_and(|fs| fs.contains(&f)) {
                                out.entry(k).or_insert_with(|| "a whereOp set of a key column".into());
                            }
                        }
                    }
                    _ => {}
                }
                m.values().for_each(|x| walk(x, pk, out));
            }
            J::Array(a) => a.iter().for_each(|x| walk(x, pk, out)),
            _ => {}
        }
    }
    for part in ["deeds", "others"] {
        walk(&j[part], pk, &mut out);
    }
    out
}

fn scan_kind(q: &J) -> Option<i64> {
    match tag(q) {
        "scan" => q["kind"].as_i64(),
        _ => scan_kind(q.get("inner")?),
    }
}

/// The `slot0.f = v` conjuncts of a scan's condition (either side, `v` no slot), and how many
/// conjuncts are of another form (a condition not a conjunction counts as one).
fn pins(when: &J) -> (Vec<(i64, J)>, usize) {
    let conj: Vec<&J> = match tag(when) {
        "and" => when["ps"].as_array().map(|a| a.iter().collect()).unwrap_or_default(),
        _ => vec![when],
    };
    let slot = |x: &J| (tag(x) == "atom" && x.pointer("/a/tag").and_then(|t| t.as_str()) == Some("slot") && x.pointer("/a/depth").and_then(|d| d.as_u64()) == Some(0)).then(|| x.pointer("/a/field").and_then(|f| f.as_i64())).flatten();
    let mut out = (Vec::new(), 0);
    for c in conj {
        let eq = tag(c) == "cmp" && c.pointer("/op/tag").and_then(|t| t.as_str()) == Some("eq");
        match (eq, slot(&c["l"]), slot(&c["r"])) {
            (true, Some(f), None) if !c["r"].to_string().contains("\"slot\"") => out.0.push((f, c["r"].clone())),
            (true, None, Some(f)) if !c["l"].to_string().contains("\"slot\"") => out.0.push((f, c["l"].clone())),
            _ => out.1 += 1,
        }
    }
    out
}

/// What the pass did, per design.
#[derive(Default, Debug)]
pub struct Done {
    pub reads: Vec<String>,
    pub locks: Vec<String>,
    pub left: Vec<String>,
}

/// Items 1 and 2 on `design` (after `marks::apply`, whose list names the locks
/// as they were).
pub fn apply(design: &mut Design, shared: &SharedIds) -> Done {
    let mut done = Done::default();
    let pk = keyed_kinds(shared);
    let Ok(mut j) = serde_json::to_value(&*design) else { return done };
    let bad = broken(&j, &pk);
    let read_kinds: BTreeSet<i64> = j["deeds"].as_array().into_iter().flatten().flat_map(|d| d["reads"].as_array().into_iter().flatten().filter_map(|r| r["kind"].as_i64())).collect();
    for (k, why) in bad.iter().filter(|(k, _)| read_kinds.contains(k)) {
        done.left.push(format!("kind {k} not by key: {why}"));
    }
    // a kind also locked by a grouping of other fields keeps its scans: Lean credits a write at a
    // read's key into that group only where the read's scan pins the group's fields (a by-key read
    // names no field: Lean), so its key-column locks stay too
    let mut mixed: BTreeMap<i64, String> = BTreeMap::new();
    fn other_groupings(v: &J, kinds: &J, pk: &BTreeMap<i64, Vec<i64>>, out: &mut BTreeMap<i64, String>) {
        match v {
            J::Object(m) => {
                if let (Some(k), Some(g), true) = (m.get("kind").and_then(|k| k.as_i64()), m.get("granularity").and_then(|g| g.as_u64()), m.contains_key("granule")) {
                    let gr = kinds.as_array().and_then(|a| a.iter().find(|x| x["kind"].as_i64() == Some(k))).and_then(|x| x["granularities"].get(g as usize));
                    if let (Some(gr), Some(fs)) = (gr, pk.get(&k)) {
                        let gfs: BTreeSet<i64> = gr["fields"].as_array().into_iter().flatten().filter_map(|f| f.as_i64()).collect();
                        if tag(gr) == "byFields" && (gfs != fs.iter().copied().collect() || !gr["byFn"].is_null()) {
                            out.entry(k).or_insert_with(|| format!("also locked by fields {gfs:?}"));
                        }
                    }
                    return;
                }
                m.values().for_each(|x| other_groupings(x, kinds, pk, out));
            }
            J::Array(a) => a.iter().for_each(|x| other_groupings(x, kinds, pk, out)),
            _ => {}
        }
    }
    other_groupings(&j["deeds"], &j["kinds"], &pk, &mut mixed);
    other_groupings(&j["others"], &j["kinds"], &pk, &mut mixed);
    for (k, why) in mixed.iter().filter(|(k, _)| read_kinds.contains(k) && !bad.contains_key(k)) {
        done.left.push(format!("kind {k} not by key: {why}"));
    }
    // a mixed kind's lock on its key columns is still its key lock (one grouping, not two the
    // checker tells apart: a writer at a key holds `byKey`, never the stored `byFields(key)`
    // group), unless a scan of it pins every key column: Lean covers that scan by a lock on
    // those fields only
    let scans_key = |k: i64, fs: &[i64]| {
        j["deeds"].as_array().into_iter().flatten().flat_map(|d| d["reads"].as_array().into_iter().flatten()).any(|r| {
            let q = &r["spec"]["q"];
            r["kind"].as_i64() == Some(k) && tag(&r["spec"]) == "select" && tag(q) == "scan" && !q["when"].is_null() && {
                let pinned: BTreeSet<i64> = pins(&q["when"]).0.iter().map(|(f, _)| *f).collect();
                fs.iter().all(|f| pinned.contains(f))
            }
        })
    };
    let pk_locks: BTreeMap<i64, Vec<i64>> = pk.iter().filter(|(k, fs)| !bad.contains_key(k) && (!mixed.contains_key(k) || !scans_key(**k, fs))).map(|(k, fs)| (*k, fs.clone())).collect();
    let pk: BTreeMap<i64, Vec<i64>> = pk.into_iter().filter(|(k, _)| !bad.contains_key(k) && !mixed.contains_key(k)).collect();
    let by_key_of = |kinds: &J, k: i64| -> Option<u64> {
        let ks = kinds.as_array()?.iter().find(|x| x["kind"].as_i64() == Some(k))?;
        ks["granularities"].as_array()?.iter().position(|g| tag(g) == "byKey").map(|p| p as u64)
    };
    let grouping_of = |kinds: &J, k: i64, g: u64| -> Option<Vec<i64>> {
        let ks = kinds.as_array()?.iter().find(|x| x["kind"].as_i64() == Some(k))?;
        let gr = ks["granularities"].as_array()?.get(g as usize)?;
        (tag(gr) == "byFields" && gr["byFn"].is_null()).then_some(())?;
        gr["fields"].as_array()?.iter().map(|f| f.as_i64()).collect()
    };
    let kinds = j["kinds"].clone();

    // 1. reads
    let deeds = j["deeds"].as_array().map(|a| a.len()).unwrap_or(0);
    for di in 0..deeds {
        let text = j["deeds"][di].to_string();
        let Some(reads) = j["deeds"][di]["reads"].as_array_mut() else { continue };
        for (ri, r) in reads.iter_mut().enumerate() {
            let Some(k) = r["kind"].as_i64() else { continue };
            let Some(fs) = pk.get(&k) else { continue };
            let q = &r["spec"]["q"];
            if tag(&r["spec"]) != "select" || tag(q) != "scan" || q["when"].is_null() {
                continue;
            }
            let (ps, other) = pins(&q["when"]);
            let pinned: BTreeSet<i64> = ps.iter().map(|(f, _)| *f).collect();
            if !fs.iter().all(|f| pinned.contains(f)) {
                continue;
            }
            let at = format!("deed {di} read {ri} (kind {k})");
            if other > 0 || ps.len() != fs.len() || pinned.len() != fs.len() {
                done.left.push(format!("{at}: pins every key column and more (left a scan)"));
                continue;
            }
            if !ps.iter().all(|(_, v)| plain(v)) {
                done.left.push(format!("{at}: a key column pinned to a value of another read (left a scan)"));
                continue;
            }
            if text.contains(&format!("/reads/{ri}/")) {
                done.left.push(format!("{at}: named by a set validation's path (left a scan)"));
                continue;
            }
            let parts: Vec<J> = fs.iter().map(|f| ps.iter().find(|(x, _)| x == f).map(|(_, v)| v.clone()).unwrap_or(J::Null)).collect();
            if let Some(key) = pack(&parts) {
                r["spec"] = json!({"tag": "byKey", "key": key});
                done.reads.push(at);
            }
        }
    }

    // 2. locks, wherever a claim sits (deeds, cases, bodies)
    fn claims(v: &mut J, f: &mut dyn FnMut(&mut J)) {
        match v {
            J::Object(m) => {
                if m.contains_key("granularity") && m.contains_key("granule") && m.contains_key("kind") {
                    f(v);
                    return;
                }
                m.values_mut().for_each(|x| claims(x, f));
            }
            J::Array(a) => a.iter_mut().for_each(|x| claims(x, f)),
            _ => {}
        }
    }
    let mut locks = Vec::new();
    let mut convert = |c: &mut J| {
        let (Some(k), Some(g)) = (c["kind"].as_i64(), c["granularity"].as_u64()) else { return };
        let Some(fs) = pk_locks.get(&k) else { return };
        let Some(gfs) = grouping_of(&kinds, k, g) else { return };
        if gfs.len() != fs.len() || gfs.iter().collect::<BTreeSet<_>>() != fs.iter().collect::<BTreeSet<_>>() || !c["fields"].is_null() {
            return;
        }
        let Some(bk) = by_key_of(&kinds, k) else { return };
        match tag(&c["granule"]) {
            "values" => {
                let Some(vals) = c["granule"]["vals"].as_array().filter(|v| v.len() == gfs.len()).cloned() else { return };
                let parts: Vec<J> = fs.iter().map(|f| vals[gfs.iter().position(|x| x == f).unwrap_or(0)].clone()).collect();
                let Some(key) = pack(&parts) else { return };
                c["granule"]["vals"] = json!([key]);
            }
            "selected" => {}
            // the group of the record stored at `key`: that record's key columns, so its key
            "groupOf" if c["granule"]["grouping"].as_u64() == Some(g) => {
                let key = c["granule"]["key"].clone();
                c["granule"] = json!({"tag": "values", "vals": [key]});
            }
            _ => return,
        }
        c["granularity"] = json!(bk);
        locks.push(format!("kind {k} grouping {g} -> by key ({})", tag(&c["granule"])));
    };
    claims(&mut j["deeds"], &mut convert);
    claims(&mut j["others"], &mut convert);
    done.locks = locks;
    fn dedup(v: &mut J) {
        match v {
            J::Object(m) => {
                if let Some(J::Array(ps)) = m.get_mut("pessimistic") {
                    let mut seen = BTreeSet::new();
                    ps.retain(|c| seen.insert(c.to_string()));
                }
                m.values_mut().for_each(dedup);
            }
            J::Array(a) => a.iter_mut().for_each(dedup),
            _ => {}
        }
    }
    if !done.locks.is_empty() {
        dedup(&mut j["deeds"]);
        dedup(&mut j["others"]);
    }
    if done.reads.is_empty() && done.locks.is_empty() {
        return done;
    }
    match serde_json::from_value(j) {
        Ok(d) => *design = d,
        Err(e) => done.left.push(format!("not applied: {e}")),
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_and_pack() {
        let s = |f: i64| json!({"tag": "atom", "a": {"tag": "slot", "depth": 0, "field": f}});
        let i = |f: i64| json!({"tag": "atom", "a": {"tag": "input", "field": f}});
        let c = |n: i64| json!({"tag": "const", "n": n});
        let eq = |l: J, r: J| json!({"tag": "cmp", "l": l, "op": {"tag": "eq"}, "r": r});
        let w = json!({"tag": "and", "ps": [eq(s(0), i(0)), eq(c(7), s(2)), eq(s(1), c(5))]});
        let (ps, other) = pins(&w);
        assert_eq!((ps.iter().map(|p| p.0).collect::<Vec<_>>(), other), (vec![0, 2, 1], 0));
        assert_eq!(pins(&json!({"tag": "and", "ps": [eq(s(0), i(0)), {"tag": "not", "p": eq(s(1), c(1))}]})).1, 1);
        assert_eq!(pack(&[i(0)]), Some(i(0)));
        let k = pack(&[i(0), c(5), c(7)]).unwrap();
        assert!(keyed_by_fields(&k, &[(2, c(7)), (0, i(0)), (1, c(5)), (3, i(1))], &[0, 1, 2]));
        assert!(!keyed_by_fields(&i(9), &[(0, i(0)), (1, c(5)), (2, c(7))], &[0, 1, 2]));
    }
}
