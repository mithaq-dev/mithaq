//! Kind, arena, unique-key, ID-source, and answers-store descriptor builders.

use std::collections::{BTreeMap, BTreeSet};

use mithaq::inspect::{kind_info, Value};
use mithaq_ir::{
    Arena, ArenaId, Clause, FieldId, GroupingSpec, IdSource, Kind, KindId,
};

use crate::export::env::{SharedIds, MARK_FIELD, OWED_FIELDS, OWED_KIND_NAME};
use crate::{Deployment, Index, WKind, TAKE};

/// Builds `Kind` descriptors and other-actor `Body` entries for all kinds referenced in `shared`
/// and written in `ix`.
pub fn build_kinds_and_others(
    shared: &mut SharedIds,
    ix: &Index,
    dep: &Deployment,
    exclude_deed: Option<&str>,
    owed_kind: Option<KindId>,
    decides_arena_name: &str,
) -> Vec<Kind> {
    let _ = (exclude_deed, decides_arena_name);
    // Ensure every kind in `ix.writes` (non-message) is registered.
    for k in ix.writes.keys() {
        if kind_info(k).is_some_and(|i| !i.message) {
            let _ = shared.kind_id(k);
        }
    }

    #[derive(Default)]
    struct Changes {
        arrive: bool,
        leave: bool,
        raise: BTreeSet<FieldId>,
        lower: BTreeSet<FieldId>,
        clear: BTreeSet<FieldId>,
        fill: BTreeSet<FieldId>,
    }

    let mut changes: BTreeMap<String, Changes> = BTreeMap::new();

    for (k, facts) in &ix.writes {
        let Some(info) = kind_info(k) else { continue };
        if info.message {
            continue;
        }
        let _ = shared.kind_id(k);
        let all_fields: Vec<FieldId> = (0..info.fields.len() as FieldId).collect();
        let e = changes.entry(k.clone()).or_default();
        for f in facts {
            let fid = |name: &str| info.fields.iter().position(|c| c.0 == name).map(|p| p as FieldId);
            match &f.what {
                WKind::Insert { .. } => e.arrive = true,
                WKind::Delete | WKind::DeleteWhere { .. } => e.leave = true,
                WKind::Update { field, add: plus, value } => {
                    let Some(fl) = fid(field) else { continue };
                    let is_opt = info.optional.contains(&field.as_str());
                    match (plus, value) {
                        (true, mithaq::inspect::Expr::Lit(Value::Int(n))) if *n >= 0 => {
                            e.raise.insert(fl);
                        }
                        (true, mithaq::inspect::Expr::Lit(Value::Int(_))) => {
                            e.lower.insert(fl);
                        }
                        (true, mithaq::inspect::Expr::Input(t)) if t == TAKE => {
                            e.raise.insert(fl);
                        }
                        _ => {
                            e.raise.insert(fl);
                            e.lower.insert(fl);
                            if is_opt && !*plus {
                                if matches!(value, mithaq::inspect::Expr::Lit(Value::Null)) {
                                    e.clear.insert(fl);
                                } else if crate::never_null(value) {
                                    e.fill.insert(fl);
                                } else {
                                    e.clear.insert(fl);
                                    e.fill.insert(fl);
                                }
                            }
                        }
                    }
                }
                WKind::Any { op, fields } => {
                    if op.contains("insert") || op.contains("upsert") || op.contains("replace") || op == "take" {
                        e.arrive = true;
                    }
                    if op.contains("delete") || op.contains("replace") {
                        e.leave = true;
                    }
                    let fls: Vec<FieldId> = if fields.iter().any(|c| c == "*") { all_fields.clone() } else { fields.iter().filter_map(|c| fid(c)).collect() };
                    if !op.contains("insert") && !op.contains("delete") {
                        for fl in fls {
                            e.raise.insert(fl);
                            e.lower.insert(fl);
                            if info.optional.contains(&info.fields[fl as usize].0) {
                                e.clear.insert(fl);
                                e.fill.insert(fl);
                            }
                        }
                    }
                }
            }
        }
    }

    if owed_kind.is_some() {
        changes.entry(OWED_KIND_NAME.to_string()).or_default().arrive = true;
    }

    let mut kind_entries: Vec<(KindId, String)> = shared
        .kinds
        .iter()
        .map(|(name, &id)| (id, name.clone()))
        .collect();
    kind_entries.sort_by_key(|(id, _)| *id);

    let mut kinds = Vec::with_capacity(kind_entries.len());
    for (kid, kname) in kind_entries {
        if Some(kid) == owed_kind && kname == OWED_KIND_NAME {
            let aid = shared.arena_id(decides_arena_name);
            let ch = changes.get(&kname);
            let groupings = shared
                .kind_groupings
                .get(&kname)
                .cloned()
                .unwrap_or_else(|| vec![GroupingSpec::ByKey]);
            kinds.push(Kind {
                kind: kid,
                arena: aid,
                fields: (0..OWED_FIELDS as FieldId).collect(),
                arrive: ch.is_some_and(|c| c.arrive),
                leave: ch.is_some_and(|c| c.leave),
                raise: Vec::new(),
                lower: Vec::new(),
                optional: Vec::new(),
                clear: Vec::new(),
                fill: Vec::new(),
                groupings,
                message: false,
                ids: None,
                uniques: Vec::new(),
            });
            continue;
        }
        let Some(info) = kind_info(&kname) else {
            continue;
        };
        let aid = shared.arena_id(info.arena);
        let mut fields: Vec<FieldId> = (0..info.fields.len() as FieldId).collect();
        if mithaq::inspect::is_marked(&kname) {
            fields.push(MARK_FIELD);
        }
        let optional: Vec<FieldId> = info
            .fields
            .iter()
            .enumerate()
            .filter(|(_, (f, _))| info.optional.contains(f))
            .map(|(i, _)| i as FieldId)
            .collect();
        let ch = changes.get(&kname);
        let groupings = shared
            .kind_groupings
            .get(&kname)
            .cloned()
            .unwrap_or_else(|| vec![GroupingSpec::ByKey]);
        // a kind some write inserts or deletes declares where its ids come from
        let ids = ch.filter(|c| c.arrive || c.leave).map(|_| id_source(ix, &kname, &shared.kinds));
        if let (Some((declared, inferred, sites)), true) = (&ids, false) {
            note!("IDS {kname}\t{declared:?}\t{inferred:?}\t{}", sites.join("; "));
        }
        let ids = ids.map(|x| x.0);
        kinds.push(Kind {
            ids,
            kind: kid,
            arena: aid,
            fields,
            arrive: ch.is_some_and(|c| c.arrive),
            leave: ch.is_some_and(|c| c.leave),
            raise: ch.map(|c| c.raise.iter().copied().collect()).unwrap_or_default(),
            lower: ch.map(|c| c.lower.iter().copied().collect()).unwrap_or_default(),
            optional,
            clear: ch.map(|c| c.clear.iter().copied().collect()).unwrap_or_default(),
            fill: ch.map(|c| c.fill.iter().copied().collect()).unwrap_or_default(),
            groupings,
            message: false,
            uniques: unique_keys(ix, &kname, shared),
        });
    }
    // the message kinds the outbox sends: no key, their fields the payload, numbered after every
    // stored kind (`SharedIds::message_kind_id`)
    for name in shared.message_kinds.clone().iter() {
        let Some(info) = kind_info(name) else { continue };
        let aid = shared.arena_id(info.arena);
        kinds.push(Kind {
            kind: shared.message_kind_id(name),
            arena: aid,
            fields: (0..info.fields.len() as FieldId).collect(),
            arrive: false,
            leave: false,
            raise: Vec::new(),
            lower: Vec::new(),
            optional: Vec::new(),
            clear: Vec::new(),
            fill: Vec::new(),
            groupings: Vec::new(),
            message: true,
            ids: None,
            uniques: Vec::new(),
        });
    }

    let _ = dep;
    kinds
}

/// A kind's declared composite uniques as field ids (`table!`'s `uniques`, through the index), in
/// declaration order. Inert in the kernel (enforcement parked). A unique that is partial
/// (`where...`) or an expression key holds only for some records or on a computed value, so it is
/// not a plain field-set unique and is left out.
fn unique_keys(ix: &Index, kname: &str, shared: &SharedIds) -> Vec<Vec<FieldId>> {
    let mut out = Vec::new();
    for u in ix.uniques.get(kname).into_iter().flatten() {
        if u.iter().any(|c| c.starts_with("where ") || crate::is_expr_key(c)) {
            continue;
        }
        let ids: Option<Vec<FieldId>> = u.iter().map(|c| shared.field_id(kname, c)).collect();
        match ids {
            Some(v) if !v.is_empty() => out.push(v),
            _ => {}
        }
    }
    out
}

/// (IR) Where `kind`'s record ids come from: what the kind declares (`#[kind(.., ids =..)]`),
/// checked against every insert of it in the catalog (`Index::writes`). A kind some deed inserts
/// must declare one; a kind declaring `caller_supplied` or `generated` must take every key field of
/// every insert from the call, never computed or copied (`apply`, an opaque call, a value read).
/// Either is an export error naming the kind and the insert. A kind no deed inserts and declaring
/// none is `derived` (Lean credits no fresh id for it).
pub fn id_source(ix: &Index, kind: &str, kinds: &BTreeMap<String, KindId>) -> (IdSource, IdSource, Vec<String>) {
    let key: Vec<&str> = kind_info(kind).map(|i| i.key.to_vec()).unwrap_or_default();
    let mut sites = Vec::new();
    let mut computed = Vec::new();
    for f in ix.writes.get(kind).into_iter().flatten() {
        let site = format!("{}@{}", f.deed, f.at);
        match &f.what {
            WKind::Insert { sets } => {
                let from_call = |k: &str| {
                    matches!(
                        sets.iter().find(|(c, _)| c == k).map(|(_, e)| e),
                        Some(mithaq::inspect::Expr::Input(_) | mithaq::inspect::Expr::Field { src: mithaq::inspect::Src::Elem { .. }, .. })
                    )
                };
                let call = !key.is_empty() && key.iter().all(|k| from_call(k));
                if !call {
                    computed.push(site.clone());
                }
                sites.push(format!("{site} {}", if call { "call" } else { "computed" }));
            }
            WKind::Any { op, .. } if op.contains("insert") || op.contains("upsert") || op.contains("replace") => {
                computed.push(site.clone());
                sites.push(format!("{site} unreached {op}"));
            }
            _ => {}
        }
    }
    let inferred = if key == ["id"] && !sites.is_empty() && computed.is_empty() { IdSource::CallerSupplied } else { IdSource::Derived };
    let declared = match mithaq::inspect::declared_ids(kind) {
        Some(mithaq::inspect::Ids::CallerSupplied) => IdSource::CallerSupplied,
        Some(mithaq::inspect::Ids::Generated) => IdSource::Generated,
        Some(mithaq::inspect::Ids::Derived) => IdSource::Derived,
        Some(mithaq::inspect::Ids::Counter { kind: ck, field: cf }) => {
            let (k, f) = counter_ids(ix, kind, ck, cf, kinds);
            IdSource::Counter { kind: k, field: f }
        }
        None if sites.is_empty() => IdSource::Derived,
        None => panic!("export: kind {kind} is inserted ({}) but declares no id source: add `ids = fresh | natural | store | counter(Kind::field)` to its #[kind(..)]", sites.join("; ")),
    };
    if declared != IdSource::Derived && !matches!(declared, IdSource::Counter { .. }) {
        if let Some(bad) = computed.first() {
            panic!("export: kind {kind} declares ids = {declared:?}, but its insert {bad} computes or copies its key {key:?} instead of taking a fresh value from the call");
        }
    }
    (declared, inferred, sites)
}

/// `counter(ck, cf)` is honest only where every insert of `kind` is in a deed that also raises
/// `ck.cf` by a positive constant, and the inserted record takes one of its key fields from the
/// value the deed read at `ck.cf` (the design's promise: the number rises, so the key never comes
/// back). Otherwise an export error naming the kind and the insert; returns the design's own kind
/// and field numbers for the wire.
fn counter_ids(ix: &Index, kind: &str, ck: &str, cf: &str, kinds: &BTreeMap<String, KindId>) -> (KindId, FieldId) {
    let Some(&kid) = kinds.get(ck) else {
        panic!("export: kind {kind} declares ids = counter({ck}, {cf}), but {ck} is not a listed kind of the design");
    };
    let info = kind_info(ck).unwrap_or_else(|| panic!("export: kind {kind} declares ids = counter({ck}, {cf}), but mithaq knows no kind {ck}"));
    let Some(fid) = info.fields.iter().position(|(f, _)| *f == cf) else {
        panic!("export: kind {kind} declares ids = counter({ck}, {cf}), but {ck} has no field {cf}");
    };
    let key = kind_info(kind).map(|i| i.key).unwrap_or(&[]);
    for f in ix.writes.get(kind).into_iter().flatten() {
        let site = format!("{}@{}", f.deed, f.at);
        match &f.what {
            WKind::Insert { sets } => {
                let read = sets.iter().find_map(|(fname, e)| match e {
                    mithaq::inspect::Expr::Field { src: mithaq::inspect::Src::Rec { kind: k, .. }, field: f, .. } if k.as_str() == ck && f.as_str() == cf => Some(fname),
                    _ => None,
                });
                let Some(field) = read else {
                    panic!("export: kind {kind} declares ids = counter({ck}, {cf}), but its insert {site} does not take a key field from {ck}.{cf}");
                };
                if !key.contains(&field.as_str()) {
                    panic!("export: kind {kind} declares ids = counter({ck}, {cf}), but its insert {site} puts {ck}.{cf} in {field:?}, not a key field {key:?}");
                }
                let raised = ix.writes.get(ck).into_iter().flatten().any(|b| {
                    b.deed == f.deed
                        && matches!(&b.what, WKind::Update { field, add: true, value } if field.as_str() == cf
                            && value.val().and_then(|v| v.as_int()).is_some_and(|n| n > 0))
                });
                if !raised {
                    panic!("export: kind {kind} declares ids = counter({ck}, {cf}), but its insert {site} is not in a deed that raises {ck}.{cf} by a positive constant");
                }
            }
            WKind::Any { op, .. } if op.contains("insert") || op.contains("upsert") || op.contains("replace") => {
                panic!("export: kind {kind} declares ids = counter({ck}, {cf}), but its insert {site} (unreached {op}) cannot be checked");
            }
            _ => {}
        }
    }
    (kid, fid as FieldId)
}


/// Where some deed of the design is keyed: the answers kind listed (registered before the kinds are
/// built).
pub fn register_answers(shared: &mut SharedIds, keyed: bool) {
    if keyed {
        shared.kind_id(mithaq::inspect::ANSWERS_KIND);
    }
}

/// Where some deed of the design is keyed: its keeper's answers store declared (`Arena.answers
/// {kind, lifetime}`), and the kind arriving.
pub fn declare_answers(shared: &SharedIds, kinds: &mut [Kind], arenas: &mut [Arena], keyed: bool) {
    let Some(&kid) = shared.kinds.get(mithaq::inspect::ANSWERS_KIND).filter(|_| keyed) else { return };
    let Some(k) = kinds.iter_mut().find(|k| k.kind == kid) else { return };
    k.arrive = true;
    let aid = k.arena;
    if let Some(a) = arenas.iter_mut().find(|a| a.arena == aid) {
        a.answers = Some(mithaq_ir::Answers { kind: kid, lifetime: mithaq::inspect::ANSWERS_LIFETIME_SECONDS });
    }
}

/// Builds deterministic `Arena` descriptors from `shared` and collected clauses.
pub fn build_arenas(
    shared: &SharedIds,
    dep: &Deployment,
    required: &BTreeMap<ArenaId, Vec<Clause>>,
    runs: &BTreeMap<ArenaId, Vec<Clause>>,
    owed_by_arena: &BTreeMap<ArenaId, KindId>,
) -> Vec<Arena> {
    let mut entries: Vec<(ArenaId, &String)> = shared.arenas.iter().map(|(n, &id)| (id, n)).collect();
    entries.sort_by_key(|(id, _)| *id);
    entries
        .into_iter()
        .map(|(aid, name)| {
            let readable = dep
                .keeper(name.as_str())
                .map(|k| k.offer.readable)
                .unwrap_or(true);
            let mut req = required.get(&aid).cloned().unwrap_or_default();
            req.sort();
            req.dedup();
            let mut run = runs.get(&aid).cloned().unwrap_or_default();
            run.sort();
            run.dedup();
            Arena {
                arena: aid,
                readable,
                required: req,
                runs: run,
                owed: owed_by_arena.get(&aid).copied(),
                answers: None,
            }
        })
        .collect()
}

