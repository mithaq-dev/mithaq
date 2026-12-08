//! Cross-deed write index, question extraction, and compiled path plans.

use crate::*;

// ---------------------------------------------------------------- the index

#[derive(Clone, Debug)]
pub enum WKind {
    Insert { sets: Vec<(String, Expr)> },
    /// `field = value`, or `field = field + value` (`add`).
    Update { field: String, add: bool, value: Expr },
    Delete,
    DeleteWhere { sel: SelRef },
    /// An unreached site: may write these fields (or `*`) with any value, by this write form.
    Any { op: String, fields: Vec<String> },
}

/// Does this write MOVE a record among the groups of a grouping over `field`? An insert sets the
/// field at the record's birth (its first group) and a delete takes the record out; neither moves a
/// record that a later scan selects. A set (or an unreached `set`/`upsert`/`?` site) can.
pub fn writes_field(w: &WKind, field: &str) -> bool {
    match w {
        WKind::Update { field: c, .. } => c == field,
        WKind::Any { op, fields } => (op == "set" || op == "upsert" || op == "?") && fields.iter().any(|c| c == field || c == "*"),
        WKind::Insert { .. } | WKind::Delete | WKind::DeleteWhere { .. } => false,
    }
}

/// One write some deed can make, with its site.
#[derive(Clone, Debug)]
pub struct WriteFact {
    pub deed: String,
    pub kind: String,
    pub arena: String,
    pub what: WKind,
    pub site: Option<String>,
    pub at: String,
    pub step: Step,
    pub reached: bool,
}

#[derive(Default, Debug)]
pub struct Index {
    pub writes: BTreeMap<String, Vec<WriteFact>>,
    /// kind -> the key shapes writers take a key lock on: the equality fields, then `@site` for
    /// each write that can change a guarded answer (its breakers): only those take it. A shape with
    /// no `@` entry is held against every write of the kind. The writers take the key shared, the
    /// guarded reader exclusively (`mithaq_pg::sql::writers_share`).
    pub watched: BTreeMap<String, BTreeSet<Vec<String>>>,
    pub uniques: BTreeMap<String, Vec<Vec<String>>>,
    /// The keys of `uniques` that keep one record per key only for values present
    /// (`Offer::nullable`).
    pub nullable: BTreeMap<String, Vec<Vec<String>>>,
    /// Each deed's accepted gaps: questions under them are not guarded.
    pub gaps: BTreeMap<String, &'static [ToleratedAnomaly]>,
    /// For each guarded fold, whether a claim could hold it instead of its re-check
    /// (`claim_checks`): the check and its result.
    pub claim_checks: Vec<ClaimCheck>,
    /// Kinds some guarded question holds a record of by its key (a field of it read, or its
    /// presence): a landing holds that record with a shared key lock (`Kind#row`), and every
    /// landing that sets or deletes a record of the kind takes that record's lock exclusively.
    pub row_held: BTreeSet<String>,
    /// Kinds some deed locks whole, shared (`world.lock_shared(K::all())`): a shared lock excludes
    /// only an exclusive one, so every write of the kind takes the kind's name exclusively.
    pub whole_shared: BTreeSet<String>,
    /// Each question's verdict, once (by its text and answer): the paths of a deed ask the same
    /// questions again and again, and a verdict scans every write of the catalog.
    pub memo: std::sync::Mutex<std::collections::HashMap<String, Verdict>>,
    /// `unique_honest`'s answer per atom and answer (its breakers and key fields are `verdict`'s,
    /// memoized above).
    pub honest_memo: std::sync::Mutex<std::collections::HashMap<String, bool>>,
    /// The writes of an accepted gap's kinds, as `deed@at`, per set of kinds.
    pub gap_tags: std::sync::Mutex<std::collections::HashMap<String, std::sync::Arc<BTreeSet<String>>>>,
    /// Optional fields that some write of the catalog may still write as 0 rather than absent (i.e.
    /// not via `WriteData::Unset`, and not proven present on every writing path).
    pub nothing_written_as_zero: BTreeSet<(String, String)>,
    /// Each deed's selection keys some **writing** path takes exclusively: `(selection kind, lock
    /// fields)` of every question whose store verdict is `Guard` on `Set { by_constraint: false }`
    /// (a selection lock, not a unique key). A fresh-insert path of the same deed asking that
    /// selection takes it exclusively too (`verdict_store_for`).
    pub deed_exclusive_sels: BTreeMap<String, BTreeSet<(String, Vec<String>)>>,
    /// The records a lock on their owner's record keeps (`regions`): the export declares each,
    /// and the store takes no lock of the kept kind's own.
    pub regions: Vec<regions::Region>,
    /// The deployment this index was built for (used by `contention::predict` to build
    /// `CatalogLockPlan`).
    pub(crate) deployment: Deployment,
}

/// Can a claim hold a fold from its read to the landing instead of the landing's re-check of its
/// rows? Only if the reader claims the record its selection is pinned to (the same value), and
/// every write that can change the fold (each breaker, reached, on every path that makes it)
/// claims, exclusively, the same record for the record it writes. The reader then takes its claim
/// before its reads and holds it to its landing: no breaker can land between. `holds: None` is a
/// choice the check proves; `Some(why)` says why not.
#[derive(Clone, Debug)]
pub struct ClaimCheck {
    pub deed: String,
    pub question: String,
    pub kind: String,
    pub claim: Option<String>,
    pub holds: Option<String>,
}

/// The value a pool's take adds to its part's `used` (one, where the part has room).
pub const TAKE: &str = "(a pool's take)";

/// Does a pool's take keep this guarantee by its own clause? Yes where one alternative of it is
/// exactly `used <= share` on the part: the take raises `used` by one only where `used < share`,
/// and changes nothing else (kernel `features/pool`, `within_bounds`).
pub fn kept_by_take(alts: &[Vec<Lit>], used: &str, share: &str) -> bool {
    let is = |e: &Expr, f: &str| matches!(e, Expr::Field { field, .. } if field == f);
    alts.iter().any(|alt| {
        !alt.is_empty()
            && alt.iter().all(|l| {
                matches!(&l.atom, Atom::Cmp { l: a, op: CmpOp::Le, r: b } if l.answer == 0 && is(a, used) && is(b, share))
                    || matches!(&l.atom, Atom::Cmp { l: a, op: CmpOp::Ge, r: b } if l.answer == 0 && is(a, share) && is(b, used))
            })
    })
}

/// An add of a negative constant to `field` (a pool's give-back, `used - 1`) under a guarantee
/// every literal of which bounds `field` from above by another field (`field <= share`, `share >=
/// field`, asked yes): lowering it keeps every such bound, so it cannot break the guarantee.
pub fn lowered_under_bound(alts: &[Vec<Lit>], field: &str, add: bool, value: &Expr) -> bool {
    let other = |e: &Expr| matches!(e, Expr::Field { field: f, .. } if f != field);
    let is = |e: &Expr| matches!(e, Expr::Field { field: f, .. } if f == field);
    add && value.val().and_then(|v| v.as_int()).is_some_and(|d| d < 0)
        && !alts.is_empty()
        && alts.iter().all(|alt| {
            !alt.is_empty()
                && alt.iter().all(|l| {
                    l.answer == 0
                        && (matches!(&l.atom, Atom::Cmp { l: a, op: CmpOp::Le | CmpOp::Lt, r: b } if is(a) && other(b))
                            || matches!(&l.atom, Atom::Cmp { l: a, op: CmpOp::Ge | CmpOp::Gt, r: b } if other(a) && is(b)))
                })
        })
}

/// A set whose every field is lowered under its bound (`lowered_under_bound`): a give-back.
pub fn lowers_only(alts: &[Vec<Lit>], sets: &[(String, Expr)]) -> bool {
    !sets.is_empty()
        && sets.iter().all(|(f, e)| {
            let (add, v) = as_change(e);
            lowered_under_bound(alts, f, add, &v)
        })
}

/// `Old + x` is an add of `x`; anything else an assignment.
fn as_change(e: &Expr) -> (bool, Expr) {
    match e {
        Expr::Bin { op: BinOp::Add, l, r } if **l == Expr::Old => (true, (**r).clone()),
        Expr::Bin { op: BinOp::Add, l, r } if **r == Expr::Old => (true, (**l).clone()),
        _ => (false, e.clone()),
    }
}

pub fn facts_of(deed: &str, ws: &[W], out: &mut Vec<WriteFact>) {
    for w in ws {
        let mk = |kind: &str, what: WKind| WriteFact {
            deed: deed.into(),
            kind: kind.into(),
            arena: kind_info(kind).map(|i| i.arena.to_string()).unwrap_or_default(),
            what,
            site: w.site.clone(),
            at: w.at.clone(),
            step: w.step.clone(),
            reached: true,
        };
        match &w.write {
            Write::Insert { kind, fields, .. } | Write::InsertAll { kind, fields, .. } => out.push(mk(kind, WKind::Insert { sets: fields.clone() })),
            Write::ReplaceAll { sel, kind, fields, .. } => {
                out.push(mk(kind, WKind::DeleteWhere { sel: sel.clone() }));
                out.push(mk(kind, WKind::Insert { sets: fields.clone() }));
            }
            Write::Set { kind, sets, if_absent, .. } => {
                for (f, e) in sets {
                    let (add, value) = as_change(e);
                    out.push(mk(kind, WKind::Update { field: f.clone(), add, value }));
                }
                if let Some(rec) = if_absent {
                    out.push(mk(kind, WKind::Insert { sets: rec.clone() }));
                }
            }
            Write::Delete { kind, .. } => out.push(mk(kind, WKind::Delete)),
            Write::DeleteWhere { sel } => out.push(mk(&sel.kind, WKind::DeleteWhere { sel: sel.clone() })),
            // a take: one use more on some part (which, the store picks), and the taken record the
            // taken record's fields copied from the part picked: given, their value the take's
            Write::Take { kind, used, taken, fields, part, .. } => {
                out.push(mk(kind, WKind::Update { field: used.clone(), add: true, value: Expr::Input(TAKE.into()) }));
                let sets = fields.iter().cloned().chain(part.iter().map(|(tf, _)| (tf.clone(), Expr::Input(TAKE.into())))).collect();
                out.push(mk(taken, WKind::Insert { sets }));
            }
            // a message to an outside reader changes no record: no question's answer
            Write::Message { .. } => {}
            Write::Each { branches, .. } => {
                for b in branches {
                    facts_of(deed, &b.writes, out)
                }
            }
        }
    }
}

impl Index {
    /// `traces` are every-path traces (`trace_paths`): a truncated one counts its sites as "any value".
    pub fn build(traces: &[DeedTrace], dep: &Deployment) -> Index {
        let mut ix = Index::default();
        ix.deployment = dep.clone();
        for t in traces {
            ix.gaps.insert(t.name.to_string(), t.anomalies);
        }
        for k in dep.keepers.values() {
            for (kind, us) in &k.offer.uniques {
                ix.uniques.insert(kind.to_string(), us.iter().map(|u| u.iter().map(|s| s.to_string()).collect()).collect());
            }
            for (kind, us) in &k.offer.nullable {
                ix.nullable.insert(kind.to_string(), us.iter().map(|u| u.iter().map(|s| s.to_string()).collect()).collect());
            }
        }
        for t in traces {
            let mut facts = Vec::new();
            for p in &t.paths {
                if let Outcome::Done { writes } = &p.outcome {
                    facts_of(t.name, writes, &mut facts);
                }
            }
            // Unreached sites, and every site of a deed whose paths were not all traced: may write
            // their fields with any value.
            for s in &t.sites {
                if t.reached.contains(s.id) && !t.truncated {
                    continue;
                }
                for sw in s.writes {
                    facts.push(WriteFact {
                        deed: t.name.into(),
                        kind: sw.kind.into(),
                        arena: kind_info(sw.kind).map(|i| i.arena.to_string()).unwrap_or_else(|| "?".into()),
                        what: WKind::Any { op: sw.op.into(), fields: sw.fields.iter().map(|f| f.to_string()).collect() },
                        site: Some(s.id.into()),
                        at: s.at(),
                        step: Step::Deciding,
                        reached: false,
                    });
                }
            }
            for f in facts {
                ix.writes.entry(f.kind.clone()).or_default().push(f);
            }
        }
        canon::collect_nothing_written(traces, &mut ix.nothing_written_as_zero);
        ix.regions = regions::regions(traces, &ix);
        // Watched shapes: every guarded selection's equality fields and every guarded keyed read's
        // key (a unique key decides a race only between inserts of the same key, so a writer of any
        // other shape takes the key lock too); premises inside `each` included.
        let mut watch = Vec::new();
        let mut held = BTreeSet::new();
        let mut pick_watch: Vec<(String, Vec<String>, BTreeSet<String>)> = Vec::new();
        for t in traces {
            for p in &t.paths {
                if let Outcome::Done { writes } = &p.outcome {
                    // (K1, B4) a set or delete keyed at the record a selection picked (`.first()`,
                    // a unique lookup, a top-N pick): the export writes it at a carried key under
                    // the record's `Kind#row` lock, so every setter or deleter of the kind takes
                    // that lock too (the landing's `row_held`)
                    for w in writes {
                        if let mithaq::inspect::Write::Set { kind, key, .. } | mithaq::inspect::Write::Delete { kind, key, .. } = &w.write {
                            for (_, e) in key {
                                let Expr::Field { src: Src::Aggregate { sel, order }, .. } = e else { continue };
                                held.insert(kind.clone());
                                // which record an ordered pick names changes with any write of
                                // its group, an insert too: every writer takes the group's lock
                                let fields = ix.lock_fields(sel);
                                if (order.is_some() || sel.is_ordered_or_limited()) && !fields.is_empty() {
                                    watch.push((sel.kind.clone(), fields));
                                }
                            }
                        }
                    }
                    // the reads written values come from are held like a premise's
                    for a in &path_questions(&p.asked, writes) {
                        // a fold's selections are held like a selection's: writers of their shape
                        // take the same key lock; only the writes that can change the answer (its
                        // breakers) take it an accepted gap takes no key lock
                        let v = ix.gapped(t.name, a, ix.verdict(&a.atom, a.answer));
                        let Verdict::Guard { scope, breakers } = &v else { continue };
                        let let_go: Vec<&str> = anomaly_for(t.anomalies, a).map(|(_, k)| k).unwrap_or_default();
                        if let Atom::Exists { kind, .. } = &a.atom {
                            if !let_go.contains(&kind.as_str()) {
                                held.insert(kind.clone());
                            }
                        }
                        let mut leaves = Vec::new();
                        for x in a.atom.exprs() {
                            deep_leaves(x, &mut leaves);
                            x.leaves(&mut leaves);
                        }
                        for l in leaves {
                            if let Expr::Field { src: Src::Rec { kind, .. }, .. } = l {
                                if !let_go.contains(&kind.as_str()) {
                                    held.insert(kind.clone());
                                }
                            }
                        }
                        let sites: Vec<String> = breakers.iter().filter_map(|b| b.split_once('@').map(|(_, at)| format!("@{at}"))).collect();
                        let shape = |sel: &SelRef, mut eq: Vec<String>| {
                            // a selection read through a lock the deed took on a group
                            // (`K::all_of(&owner)`) holds every record of the group: every write of
                            // the kind takes the group's name, not only the answer's breakers
                            if !dependent_lock(&ix, sel) && sel.base().lock_by.is_empty() {
                                eq.extend(sites.iter().cloned());
                            }
                            eq
                        };
                        // A selection whose membership no write changes is held by its records'
                        // row locks; one pinned by equality (`K::by_<unique>(v)`, `field == v`) is
                        // locked by its group even so (`protect::emit_claims`), so every writer of
                        // the kind among its breakers takes that group's name too, as the whole
                        // design gives it (`whole_held_groups`). Else a single design's writer
                        // owes a lock it never lists (`writerNotLocked`).
                        let watch_or_hold = |sel: &SelRef, watch: &mut Vec<(String, Vec<String>)>, held: &mut BTreeSet<String>| {
                            let fixed = ix.fixed_membership(sel);
                            let fields = ix.lock_fields(sel);
                            if fixed {
                                held.insert(sel.kind.clone());
                            }
                            if !fixed || !fields.is_empty() {
                                watch.push((sel.kind.clone(), shape(sel, fields)));
                            }
                        };
                        // Followed mutable kinds inside `sel.pred` / `sel.within`: watch `(fkind,
                        // [])` scoped strictly to the exact breaker `@at` sites of `fkind`
                        // (immutable followed fields like `User.trial_of` have zero breakers and
                        // gain zero locks).
                        let watch_followed = |sel: &SelRef, watch: &mut Vec<(String, Vec<String>)>| {
                            let mut by_kind: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
                            for (fk, tag) in ix.followed_breakers(sel) {
                                if breakers.contains(&tag) {
                                    if let Some((_, at)) = tag.split_once('@') {
                                        by_kind.entry(fk).or_default().insert(format!("@{at}"));
                                    }
                                }
                            }
                            for (fk, fsites) in by_kind {
                                watch.push((fk, fsites.into_iter().collect()));
                            }
                        };
                        if *scope == Scope::Opaque {
                            for sel in opaque_sels(&a.atom) {
                                if let_go.contains(&sel.kind.as_str()) {
                                    continue;
                                }
                                watch_or_hold(sel, &mut watch, &mut held);
                                watch_followed(sel, &mut watch);
                            }
                            // a field copied from a plain `.one` pick (checkout's PassSent copies
                            // the recipient's `display_name`): its writers among the breakers take
                            // the pick's key lock too, where the selection is guarded as a set (its
                            // reader holds that key: `pick_watch` below);
                            {
                                for sel in plain_picks(&a.atom) {
                                    if let_go.contains(&sel.kind.as_str()) {
                                        continue;
                                    }
                                    let fields = ix.lock_fields(sel);
                                    let at: BTreeSet<String> = ix.of(&sel.kind).iter().filter(|f| breakers.contains(&format!("{}@{}", f.deed, f.at))).map(|f| format!("@{}", f.at)).collect();
                                    if !fields.is_empty() && !at.is_empty() {
                                        pick_watch.push((sel.kind.clone(), fields, at));
                                    }
                                }
                            }
                        }
                        // a record held by its key (`Scope::Row`: a record read by key, or its
                        // presence asked; the landing's row lock and key lock): a row lock cannot
                        // hold an absent key, so every insert of the kind takes the inserted key's
                        // lock too (an insert is no breaker of a found answer: not by `sites`)
                        if *scope == Scope::Row {
                            let mut recs: BTreeMap<String, Vec<String>> = BTreeMap::new();
                            if let Atom::Exists { kind, key } = &a.atom {
                                recs.insert(kind.clone(), key.iter().map(|(c, _)| c.clone()).collect());
                            }
                            let mut deep = Vec::new();
                            for x in a.atom.exprs() {
                                deep_leaves(x, &mut deep);
                            }
                            for l in deep {
                                if let Expr::Field { src: Src::Rec { kind, key }, .. } = l {
                                    recs.insert(kind.clone(), key.iter().map(|(c, _)| c.clone()).collect());
                                }
                            }
                            for (kind, mut eq) in recs {
                                if let_go.contains(&kind.as_str()) {
                                    continue;
                                }
                                let inserts: BTreeSet<String> = ix
                                    .writes
                                    .get(&kind)
                                    .into_iter()
                                    .flatten()
                                    .filter(|f| matches!(&f.what, WKind::Insert { .. }) || matches!(&f.what, WKind::Any { op, .. } if op.contains("insert")))
                                    .map(|f| format!("@{}", f.at))
                                    .collect();
                                if !inserts.is_empty() {
                                    eq.extend(inserts);
                                    watch.push((kind, eq));
                                }
                            }
                        }
                        if let Scope::Set { .. } = scope {
                            for sel in sels_of(&a.atom) {
                                if let_go.contains(&sel.kind.as_str()) {
                                    continue;
                                }
                                // a record found by an expression key is held by its `Kind#row`
                                // (`mithaq_pg::sql::found_by_expr_key`): every setter or deleter of
                                // the kind takes it exclusively
                                if ix.expr_lock_key(sel).is_some() {
                                    held.insert(sel.kind.clone());
                                }
                                watch_or_hold(sel, &mut watch, &mut held);
                                watch_followed(sel, &mut watch);
                            }
                            if let Atom::Exists { kind, key } = &a.atom {
                                if !let_go.contains(&kind.as_str()) {
                                    let mut eq: Vec<String> = key.iter().map(|(c, _)| c.clone()).collect();
                                    // a key's presence changes only by an insert or a delete (its
                                    // breakers): not widened to every writer
                                    eq.extend(sites.iter().cloned());
                                    watch.push((kind.clone(), eq));
                                }
                            }
                        }
                    }
                }
            }
        }
        // a pick's copied field: watched only where some reader guards the same key as a set
        for (k, fields, at) in pick_watch {
            if watch.iter().any(|(wk, s)| *wk == k && s.iter().filter(|c| !c.starts_with('@')).eq(fields.iter())) {
                watch.push((k, fields.into_iter().chain(at).collect()));
            }
        }
        // a kind some deed locks whole or by a non-PK group, exclusively (`world.lock(K::all())`
        // or `world.lock(K::group(v))`): every write of the kind takes that granule's name shared,
        // at every site, or the lock excludes nobody (even when the deed writes without reading).
        for t in traces {
            for c in t.paths.iter().flat_map(|p| &p.locks).filter(|c| !c.shared) {
                let sites: BTreeSet<String> = ix.of(&c.kind).iter().map(|f| format!("@{}", f.at)).collect();
                if sites.is_empty() {
                    continue;
                }
                if c.key.is_empty() {
                    watch.push((c.kind.to_string(), sites.into_iter().collect()));
                } else if c.group {
                    let mut shape: Vec<String> = c.key.iter().map(|(f, _)| f.clone()).collect();
                    shape.extend(sites);
                    watch.push((c.kind.to_string(), shape));
                }
            }
        }
        // a kind a region keeps: its writers and readers are ordered by the owner's lock, so no key
        // lock of its own, no `Kind#row` hold and no exclusive selection key (`regions`)
        let kept = |k: &str| ix.regions.iter().any(|r| r.child == k);
        ix.whole_shared = traces.iter().flat_map(|t| t.paths.iter().flat_map(|p| &p.locks)).filter(|c| c.key.is_empty() && c.shared && !kept(&c.kind)).map(|c| c.kind.to_string()).collect();
        watch.retain(|(k, _)| !kept(k));
        held.retain(|k| !kept(k));
        for (k, shape) in watch {
            // the byKey drop is the export's, not the store's: the index is the store's, whole
            ix.watched.entry(k).or_default().insert(shape);
        }
        // Each deed's selection keys some writing path takes exclusively (the rule
        // `verdict_store_for` applies to its fresh-insert paths): the store's own verdict on every
        // question of every writing path, as `sql.rs` reads it (no deed, kind or table name).
        {
            let mut exclusive: BTreeMap<String, BTreeSet<(String, Vec<String>)>> = BTreeMap::new();
            for t in traces {
                let mut sels: BTreeSet<(String, Vec<String>)> = BTreeSet::new();
                for p in &t.paths {
                    let Outcome::Done { writes } = &p.outcome else { continue };
                    if writes.is_empty() {
                        continue;
                    }
                    let inserted = inserted_kinds(writes);
                    for a in &path_questions(&p.asked, writes) {
                        let atom_sels = sels_of(&a.atom);
                        if atom_sels.iter().all(|sel| ix.fixed_membership(sel) || ix.expr_lock_key(sel).is_some() || sels.contains(&(sel.kind.clone(), ix.lock_fields(sel)))) {
                            continue;
                        }
                        let v = ix.gapped(t.name, a, ix.verdict_store(&a.atom, a.answer, writes, &inserted));
                        if !matches!(&v, Verdict::Guard { scope: Scope::Set { by_constraint: false, .. }, .. }) {
                            continue;
                        }
                        for sel in atom_sels {
                            if !ix.fixed_membership(sel) && ix.expr_lock_key(sel).is_none() {
                                sels.insert((sel.kind.clone(), ix.lock_fields(sel)));
                            }
                        }
                    }
                }
                if !sels.is_empty() {
                    exclusive.insert(t.name.to_string(), sels);
                }
            }
            for sels in exclusive.values_mut() {
                sels.retain(|(k, _)| !ix.regions.iter().any(|r| r.child == *k));
            }
            exclusive.retain(|_, sels| !sels.is_empty());
            ix.deed_exclusive_sels = exclusive;
        }
        ix.claim_checks = ix.claim_checks_of(traces);
        ix.row_held = held;
        ix
    }

    /// The claim check of every guarded fold of every deed (`ClaimCheck`).
    fn claim_checks_of(&self, traces: &[DeedTrace]) -> Vec<ClaimCheck> {
        fn all_writes(ws: &[W], out: &mut Vec<W>) {
            for w in ws {
                if let Write::Each { branches, .. } = &w.write {
                    for b in branches {
                        all_writes(&b.writes, out);
                    }
                } else {
                    out.push(w.clone());
                }
            }
        }
        // the value a write gives `field` of its record, where its own values show it
        let value_of = |w: &Write, field: &str| -> Option<Expr> {
            match w {
                Write::Insert { fields, .. } | Write::Set { if_absent: Some(fields), .. } => fields.iter().find(|(f, _)| f == field).map(|(_, e)| e.clone()),
                Write::Set { key, .. } | Write::Delete { key, .. } => key.iter().find(|(f, _)| f == field).map(|(_, e)| e.clone()),
                Write::DeleteWhere { sel } => checks::pinned(sel, field),
                _ => None,
            }
        };
        let mut out: Vec<ClaimCheck> = Vec::new();
        for t in traces {
            for p in &t.paths {
                let Outcome::Done { writes } = &p.outcome else { continue };
                for a in &path_questions(&p.asked, writes) {
                    let v = self.gapped(t.name, a, self.verdict(&a.atom, a.answer));
                    let Verdict::Guard { scope: Scope::Opaque, breakers } = &v else { continue };
                    for (sel, _) in folded_sels(&a.atom) {
                        let question = a.label.clone().unwrap_or_else(|| format!("q@{}", a.at));
                        if out.iter().any(|c| c.deed == t.name && c.question == question && c.kind == sel.kind) {
                            continue;
                        }
                        let mut check = ClaimCheck { deed: t.name.into(), question, kind: sel.kind.clone(), claim: None, holds: None };
                        let eq = eq_fields(sel);
                        // the reader's claim on a value its selection is pinned to
                        let pin = eq.iter().find_map(|f| checks::pinned(sel, f).map(|v| (f.clone(), v)));
                        let mine = pin.as_ref().and_then(|(f, v)| p.locks.iter().find(|c| matches!(c.key.as_slice(), [(_, k)] if k == v)).map(|c| (f.clone(), c.clone())));
                        let Some((field, claim)) = mine else {
                            check.holds = Some(format!("{} takes no claim on the value its selection of {} is pinned to", t.name, sel.kind));
                            out.push(check);
                            continue;
                        };
                        check.claim = Some(format!("{}({}){}", claim.kind, claim.key[0].0, if claim.shared { " shared" } else { "" }));
                        // every breaker claims the record its write names, exclusively
                        let mut why: Vec<String> = Vec::new();
                        for b in breakers {
                            let Some((deed, at)) = b.split_once('@') else { continue };
                            if self.of(&sel.kind).iter().any(|f| f.deed == deed && f.at == at && !f.reached) {
                                why.push(format!("{b} is not reached by the trace"));
                                continue;
                            }
                            let Some(wt) = traces.iter().find(|x| x.name == deed) else { continue };
                            for wp in &wt.paths {
                                let Outcome::Done { writes } = &wp.outcome else { continue };
                                let mut ws = Vec::new();
                                all_writes(writes, &mut ws);
                                for w in ws.iter().filter(|w| w.at == at && w.write.kind() == sel.kind) {
                                    let ok = value_of(&w.write, &field).is_some_and(|val| {
                                        wp.locks.iter().any(|c| c.kind == claim.kind && !c.shared && matches!(c.key.as_slice(), [(k, x)] if *k == claim.key[0].0 && *x == val))
                                    });
                                    if !ok && !why.iter().any(|x| x.starts_with(b.as_str())) {
                                        why.push(format!("{b} takes no exclusive claim on {}({}) for the {} it writes", claim.kind, claim.key[0].0, sel.kind));
                                    }
                                }
                            }
                        }
                        if !why.is_empty() {
                            check.holds = Some(why.join("; "));
                        }
                        out.push(check);
                    }
                }
            }
        }
        out
    }

    /// `Narrow`'s read locks for one deed, decided from its traced paths: for each premise the
    /// checker guards, the records it depends on are locked as they are read (by key, including
    /// records found through another read, or a selection's records and its key lock, the phantom
    /// case), in the mode the deed's own writes of that kind need.
    pub fn narrow_plan(&self, t: &DeedTrace) -> NarrowPlan {
        let mut plan = NarrowPlan::default();
        let mine: Vec<&WriteFact> = self.writes.values().flatten().filter(|f| f.deed == t.name).collect();
        let mode = |kind: &str| -> &'static str {
            if mine.iter().any(|f| f.kind == kind && matches!(f.what, WKind::Delete | WKind::DeleteWhere { .. })) {
                "UPDATE"
            } else if mine.iter().any(|f| f.kind == kind && matches!(f.what, WKind::Update { .. } | WKind::Any { .. })) {
                "NO KEY UPDATE"
            } else {
                "SHARE"
            }
        };
        for p in &t.paths {
            let asked = match &p.outcome {
                Outcome::Done { writes } => path_questions(&p.asked, writes),
                _ => p.asked.clone(),
            };
            for a in &asked {
                if a.real && !is_source(a) {
                    continue;
                }
                let Verdict::Guard { scope, .. } = self.gapped(t.name, a, self.verdict(&a.atom, a.answer)) else { continue };
                let label = format!("{} ({})", a.label.clone().unwrap_or_else(|| "unnamed".into()), a.at);
                let mut what = Vec::new();
                let mut leaves = Vec::new();
                for x in a.atom.exprs() {
                    deep_leaves(x, &mut leaves);
                }
                for l in leaves {
                    match l {
                        Expr::Field { src: Src::Rec { kind, .. }, .. } => {
                            plan.by_key.insert(kind.clone(), mode(kind));
                            what.push(format!("{kind} by key FOR {}", mode(kind)));
                        }
                        Expr::Field { src: Src::Aggregate { sel, .. }, .. } => {
                            plan.sels.insert(sel.site.clone(), mode(&sel.kind));
                            what.push(format!("{} picked at {} FOR {} + key lock on {}", sel.kind, sel.site, mode(&sel.kind), key_shape(sel)));
                        }
                        _ => {}
                    }
                }
                for sel in sels_of(&a.atom) {
                    if !matches!(a.atom, Atom::NonEmpty(_)) && what.iter().any(|w| w.contains(&sel.site)) {
                        continue;
                    }
                    plan.sels.insert(sel.site.clone(), mode(&sel.kind));
                    what.push(format!("{} selected at {} FOR {} + key lock on {}", sel.kind, sel.site, mode(&sel.kind), key_shape(sel)));
                }
                if let Atom::Exists { kind, key } = &a.atom {
                    plan.by_key.insert(kind.clone(), mode(kind));
                    if a.answer == 1 || matches!(scope, Scope::Set { .. }) {
                        // the store's key lock stays (`plan.key_locks`); the export's
                        // `Atom::Exists` claim is husked at its own site (`protect.rs`)
                        plan.key_locks.insert(kind.clone());
                        what.push(format!("{kind} by key: key lock on ({}) (it may be inserted)", key.iter().map(|(c, _)| c.clone()).collect::<Vec<_>>().join(", ")));
                    } else {
                        what.push(format!("{kind} by key FOR {}", mode(kind)));
                    }
                }
                let mut seen = BTreeSet::new();
                what.retain(|w| seen.insert(w.clone()));
                let line = format!("{label}: {}", if what.is_empty() { "nothing to lock (re-checked at the landing)".into() } else { what.join("; ") });
                if !plan.lines.contains(&line) {
                    plan.lines.push(line);
                }
            }
        }
        plan.lines.sort();
        plan
    }

    /// Writes to `kind`, and every write of an unreached site that names no kind (`?`).
    pub fn of(&self, kind: &str) -> Vec<&WriteFact> {
        self.writes.get(kind).into_iter().flatten().chain(self.writes.get("?").into_iter().flatten()).collect()
    }

    /// The store's unique key an `insert_or_nothing` of `kind` names: the one it declares (not a
    /// partial one), or, where it declares none, the kind's own key (the table's primary key).
    /// `None` where it declares more than one.
    pub fn unique_key(&self, kind: &str) -> Option<Vec<String>> {
        // nor one over an expression
        let us: Vec<&Vec<String>> = self.uniques.get(kind).into_iter().flatten().filter(|u| !u.iter().any(|c| c.starts_with("where ") || is_expr_key(c))).collect();
        match us.as_slice() {
            [u] => Some((*u).clone()),
            [] => mithaq::inspect::kind_info(kind).map(|i| i.key.iter().map(|c| c.to_string()).collect()),
            _ => None,
        }
    }

    /// A deed's fresh ids: the request values (by label) it inserts as a record's own key. The
    /// shell mints each anew: a request naming one already stored is outside the deed's contract,
    /// and the differential test's generator sends a new key there.
    pub fn fresh_ids(&self, deed: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for (kind, ws) in &self.writes {
            let Some(i) = mithaq::inspect::kind_info(kind) else { continue };
            let [key] = i.key else { continue };
            if i.refs.iter().any(|(f, to)| f == key && mithaq::inspect::kind_info(to).is_some_and(|t| t.key.len() == 1)) {
                continue;
            }
            for w in ws.iter().filter(|w| w.deed == deed) {
                if let WKind::Insert { sets } = &w.what {
                    out.extend(sets.iter().filter(|(f, _)| f == key).filter_map(|(_, e)| match e {
                        Expr::Input(l) => Some(l.clone()),
                        _ => None,
                    }));
                }
            }
        }
        out
    }
}

/// Every question a path's decision depends on: the questions it asked (in `each` bodies too), and
/// one per read a written value comes from (`value_questions`).
pub fn path_questions(asked: &[Asked], writes: &[W]) -> Vec<Asked> {
    // an answer field's read is merged last: a question asked or a written value keeps its label
    // and its place, and a read only an answer gives comes after them
    let (answers, asked): (Vec<&Asked>, Vec<&Asked>) = asked.iter().partition(|a| a.label.as_deref().is_some_and(|l| l.starts_with(mithaq::inspect::ANSWER)));
    let mut out: Vec<Asked> = asked.into_iter().cloned().collect();
    let mut ws = Vec::new();
    checks::flat(&[], writes, &mut ws);
    for (a, _) in ws {
        out.extend(a);
    }
    for v in value_questions(writes) {
        // a value asked by a premise too depends on both: guarded unless both let it go (kernel: a
        // written value is excused only where it is declared)
        match out.iter_mut().find(|a| a.atom == v.atom) {
            Some(a) => {
                for l in v.preconditions().map(|l| l.map(String::from)) {
                    if !a.preconditions().any(|x| x == l.as_deref()) {
                        a.also.push(l);
                    }
                }
            }
            None => out.push(v),
        }
    }
    for v in answers {
        match out.iter_mut().find(|a| a.atom == v.atom) {
            Some(a) => {
                for l in v.preconditions().map(|l| l.map(String::from)) {
                    if !a.preconditions().any(|x| x == l.as_deref()) {
                        a.also.push(l);
                    }
                }
            }
            None => out.push(v.clone()),
        }
    }
    out
}

/// Is this a source a write depends on (`mithaq`'s `note_source`: the records an `each` or
/// `insert_all` ranges over, a computed list written)?
pub fn is_source(a: &Asked) -> bool {
    a.label.as_deref().is_some_and(|l| l.starts_with(mithaq::inspect::SOURCE) || l.starts_with(mithaq::inspect::ANSWER))
}

/// A path's questions without its answer fields' reads (as the checker saw them before answers were
/// traced), and those reads one per answer field (each under its own label only).
pub fn split_answers(asked: &[Asked]) -> (Vec<Asked>, Vec<Asked>) {
    let ans = |l: &Option<String>| l.as_deref().is_some_and(|l| l.starts_with(mithaq::inspect::ANSWER));
    let mut plain = Vec::new();
    let mut answers = Vec::new();
    for a in asked {
        for l in a.preconditions().filter(|l| l.is_some_and(|l| l.starts_with(mithaq::inspect::ANSWER))) {
            answers.push(Asked { label: l.map(String::from), also: vec![], ..a.clone() });
        }
        if !ans(&a.label) {
            plain.push(Asked { also: a.also.iter().filter(|l| !ans(l)).cloned().collect(), ..a.clone() });
        }
    }
    (plain, answers)
}

/// Is this a read an answer field comes from (`mithaq::answer`)?
pub fn is_answer(a: &Asked) -> bool {
    a.preconditions().any(|l| l.is_some_and(|l| l.starts_with(mithaq::inspect::ANSWER)))
}

/// A hatch is one unit with all its inputs (held as read: `Scope::Opaque`); a field or an aggregate
/// outside a hatch is its own unit. `Old` (`set_with`) reads nothing: the landing computes it.
pub fn value_questions(writes: &[W]) -> Vec<Asked> {
    fn walk(ws: &[W], out: &mut Vec<Asked>) {
        for w in ws {
            let (kind, vals): (&str, Vec<&(String, Expr)>) = match &w.write {
                Write::Insert { kind, fields, .. } | Write::InsertAll { kind, fields, .. } | Write::ReplaceAll { kind, fields, .. } | Write::Message { kind, fields } => (kind, fields.iter().collect()),
                Write::Take { taken, fields, among, .. } => (taken, fields.iter().chain(among).collect()),
                Write::Set { kind, sets, if_absent, .. } => (kind, sets.iter().chain(if_absent.iter().flatten()).collect()),
                Write::Each { branches, .. } => {
                    for b in branches {
                        walk(&b.writes, out);
                    }
                    continue;
                }
                Write::Delete { .. } | Write::DeleteWhere { .. } => continue,
            };
            for (field, e) in vals {
                for u in mithaq::inspect::value_units(e) {
                    let r = u.val().map(Expr::Lit).unwrap_or_else(|| Expr::Input("as read".into()));
                    let atom = Atom::Cmp { l: u.clone(), op: CmpOp::Eq, r };
                    let label = format!("value of {kind}.{field} ({})", w.at);
                    // one question per read, with every written value it gives
                    match out.iter_mut().find(|a| a.atom == atom) {
                        Some(a) => {
                            if !a.preconditions().any(|l| l == Some(label.as_str())) {
                                a.also.push(Some(label));
                            }
                        }
                        None => out.push(Asked { atom, answer: 0, label: Some(label), real: false, at: w.at.clone(), also: vec![] }),
                    }
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(writes, &mut out);
    out
}

/// The read locks `Narrow` takes for one deed.
#[derive(Default, Debug, Clone)]
pub struct NarrowPlan {
    /// kind -> row lock mode, for every read of a record of that kind by key.
    pub by_key: BTreeMap<String, &'static str>,
    /// kinds whose keyed reads take the key lock first (the record may be inserted).
    pub key_locks: BTreeSet<String>,
    /// selection site -> row lock mode (with its key lock).
    pub sels: BTreeMap<String, &'static str>,
    /// One line per precondition: what it locks.
    pub lines: Vec<String>,
    /// The deed's traced paths, and what the runtime compiles from them once (its read plan, its
    /// landings): kept with the checker's view of the deed.
    pub compiled: Option<std::sync::Arc<Compiled>>,
}

/// A deed as the checker traced it (every path), and the runtime's plan made from it.
pub struct Compiled {
    pub name: &'static str,
    pub truncated: bool,
    pub paths: Vec<PathModel>,
    pub inputs: Vec<(&'static str, Ty)>,
    pub plan: std::sync::OnceLock<std::sync::Arc<dyn std::any::Any + Send + Sync>>,
}

impl std::fmt::Debug for Compiled {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "Compiled({}, {} paths)", self.name, self.paths.len())
    }
}

impl Compiled {
    pub fn of(t: &DeedTrace) -> std::sync::Arc<Compiled> {
        std::sync::Arc::new(Compiled { name: t.name, truncated: t.truncated, paths: t.paths.clone(), inputs: t.inputs.clone(), plan: Default::default() })
    }
}

impl Index {
    /// `Compiled::of`, without the answer fields' reads the landing does not guard (safe, an input,
    /// or declared): the landing skips them (`gapped`), so a compiled landing need not fill them (a
    /// field of a loop's record cannot be, and would fall back to).
    pub fn compiled(&self, t: &DeedTrace) -> std::sync::Arc<Compiled> {
        let mut paths = t.paths.clone();
        for p in &mut paths {
            let Outcome::Done { writes } = &p.outcome else { continue };
            let inserted = inserted_kinds(writes);
            let keep: Vec<bool> = p
                .asked
                .iter()
                .map(|a| !a.preconditions().all(|l| l.is_some_and(|l| l.starts_with(mithaq::inspect::ANSWER))) || matches!(self.gapped(t.name, a, self.verdict_in(&a.atom, a.answer, writes, &inserted)), Verdict::Guard { .. }))
                .collect();
            let mut k = keep.into_iter();
            p.asked.retain(|_| k.next().unwrap_or(true));
        }
        std::sync::Arc::new(Compiled { name: t.name, truncated: t.truncated, paths, inputs: t.inputs.clone(), plan: Default::default() })
    }
}

fn key_shape(sel: &SelRef) -> String {
    let eq = eq_fields(sel);
    if eq.is_empty() { format!("the kind {}", sel.kind) } else { format!("{}({})", sel.kind, eq.join(", ")) }
}

