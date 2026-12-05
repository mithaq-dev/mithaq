//! The unified lock plan against the store and the export, over the conformance suites
//! (`mithaq-classics`, `venue-desk`, `mithaq-features`, the lock matrix among them). The landing
//! (`sql::landing`) takes its path's plan, rendered by `lockplan_sql`; the export's claims are the
//! plan's, rendered by `lockplan::ir` (whole.miq's deeds).
//!
//! - **Store parity.** Per traced path that ends in writes, given stand-in values (as
//!   `lockplan_snapshots.rs` gives them): the plan built apart (`lockplan_sql::plan_path`) and
//!   rendered by `lockplan_sql::render`, against the landing's own lock sets. They differ only where
//!   the landing's conditional write holds a record (a store guard the plan learns from the landing,
//!   `StoreView::held_by_write`).
//! - **Union.** A deed's plan is the union of its paths' plans, and the union of its branches'.
//! - **S3 / D4.** A holder lock a deed's other paths take: each path without it is shown not to read
//!   through it (the question is not asked there, needs no guard on that path's writes, or is held
//!   there by another form of the same read). A path that does read through it fails the test.
//! - **The exported designs.** `wf_check` on each whole design (0 violations) and, where
//!   `mithaq-check` is found, its verdicts: every whole design accepted.
//! - **Locks left out.** Every lock the store takes and the IR does not claim (a store-only lock
//!   of a path's plan, a lock the whole design's renderer could not name): its reason is one
//!   `LEFT_OUT_ALLOWED` lists and documents, so a new silent drop fails the test.
//!
//! The report is written to `$CARGO_TARGET_TMPDIR/lockplan_shadow.txt`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use mithaq::inspect::{kind_info, AggOp, Catalog, Expr, LockRef, Outcome, Src, Ty, Value, Write, W};
use mithaq_ir::Design;
use mithaq_pg::lockplan_sql::{self, LockSets};
use mithaq_pg::sql::{self, Protect};
use mithaq_planner::export::{export_whole, trace_and_index, whole_call_names, whole_shared};
use mithaq_planner::lockplan::ir::{to_claims, DesignNames};
use mithaq_planner::lockplan::{reconcile, CatalogLockPlan, DeedLockPlan, PathIn, PathLockPlan};
use mithaq_planner::spans::{export_errors, Sources};
use mithaq_planner::Deployment;
use mithaq_runtime::fast::{map_atom, map_deep, map_sel, map_src};

fn by_ty(ty: Ty, label: String) -> Value {
    match ty {
        Ty::Int | Ty::Instant | Ty::Date | Ty::Duration => Value::Int(1),
        Ty::Bool => Value::Bool(true),
        _ => Value::Text(label),
    }
}

/// Every value a traced path leaves open, given a stand-in (`lockplan_snapshots.rs`'s).
fn stand_in(e: &Expr, ins: &mut Vec<(Expr, Value)>) -> Option<Expr> {
    match e {
        Expr::Input(n) if n == "as read" => None,
        Expr::Input(n) => {
            let v = Value::Text(format!("in:{n}"));
            if !ins.iter().any(|(x, _)| x == e) {
                ins.push((e.clone(), v.clone()));
            }
            Some(Expr::Lit(v))
        }
        Expr::Field { src: src @ Src::Rec { kind, .. }, field, val: None } => {
            let ty = kind_info(kind).map(|i| i.ty(field)).unwrap_or(Ty::Raw);
            Some(Expr::Field { src: map_src(src, &mut |x| stand_in(x, ins)), field: field.clone(), val: Some(by_ty(ty, format!("{kind}.{field}"))) })
        }
        Expr::Field { src: src @ Src::Aggregate { sel, .. }, field, val: None } => {
            let ty = kind_info(&sel.kind).map(|i| i.ty(field)).unwrap_or(Ty::Raw);
            Some(Expr::Field { src: map_src(src, &mut |x| stand_in(x, ins)), field: field.clone(), val: Some(by_ty(ty, format!("{}.{field}", sel.kind))) })
        }
        Expr::Agg { sel, op, field, val: None } => {
            let v = match op {
                AggOp::Records | AggOp::Keys => Value::List(vec![]),
                _ => Value::Int(1),
            };
            Some(Expr::Agg { sel: Box::new(map_sel(sel, &mut |x| stand_in(x, ins))), op: *op, field: field.clone(), val: Some(v) })
        }
        _ => None,
    }
}

fn stand_in_write(w: &Write, ins: &mut Vec<(Expr, Value)>) -> Write {
    let mut f = |x: &Expr| stand_in(x, ins);
    let fs = |v: &[(String, Expr)], f: &mut dyn FnMut(&Expr) -> Option<Expr>| -> Vec<(String, Expr)> { v.iter().map(|(c, x)| (c.clone(), map_deep(x, f))).collect() };
    match w {
        Write::Insert { kind, fields, same, on } => Write::Insert { kind: kind.clone(), fields: fs(fields, &mut f), same: *same, on: on.clone() },
        Write::Set { kind, key, sets, if_absent } => Write::Set { kind: kind.clone(), key: fs(key, &mut f), sets: fs(sets, &mut f), if_absent: if_absent.as_ref().map(|r| fs(r, &mut f)) },
        Write::Delete { kind, key, if_present } => Write::Delete { kind: kind.clone(), key: fs(key, &mut f), if_present: *if_present },
        Write::DeleteWhere { sel } => Write::DeleteWhere { sel: map_sel(sel, &mut f) },
        o => o.clone(),
    }
}

/// The differences of two lock sets, one line each (`- adv ..` today only, `+ adv ..` plan only).
fn set_diff(today: &LockSets, plan: &LockSets) -> Vec<String> {
    let mut out = Vec::new();
    let mut side = |name: &str, a: Vec<String>, b: Vec<String>| {
        let (a, b): (BTreeSet<String>, BTreeSet<String>) = (a.into_iter().collect(), b.into_iter().collect());
        out.extend(a.difference(&b).map(|x| format!("- {name} {x}")));
        out.extend(b.difference(&a).map(|x| format!("+ {name} {x}")));
    };
    let rows = |s: &LockSets| s.rows.iter().map(|(t, k, m)| format!("{t} WHERE {k} FOR {m}")).collect::<Vec<_>>();
    side("adv", today.adv.iter().cloned().collect(), plan.adv.iter().cloned().collect());
    side("shared", today.shared.iter().cloned().collect(), plan.shared.iter().cloned().collect());
    side("scan", today.scans.iter().cloned().collect(), plan.scans.iter().cloned().collect());
    side("row", rows(today), rows(plan));
    side("extra", today.extra.iter().cloned().collect(), plan.extra.iter().cloned().collect());
    out
}

#[derive(Default)]
struct Totals {
    paths: usize,
    renderable: usize,
    equal: usize,
    explained: usize,
    unexplained: Vec<String>,
    plan_errors: Vec<String>,
    d1_pairs: usize,
    store_only: BTreeMap<String, usize>,
    union_ok: usize,
    wf_violations: Vec<String>,
    verdicts: Vec<(String, String)>,
    /// (S3 / D4) Holder claims the store takes on some of a deed's writing paths only.
    s3: Vec<String>,
    /// Every lock the store takes and the IR leaves out, with why: `deed kind what: why`.
    left_out: Vec<(String, String)>,
}

/// Why the store may take a lock the IR does not claim, each a documented loss (the reason's
/// start, and why it is sound): a reason outside these fails the test, so a new silent drop of a
/// lock is seen at once. Both kinds of loss leave the IR claiming less than the store takes.
const LEFT_OUT_ALLOWED: &[(&str, &str)] = &[
    // store-only locks (`StoreOnlyWhy`), decided by the plan
    ("RecheckHold", "a row lock holding a re-checked record to the landing: the IR's re-check is the claim"),
    ("UnheldBulkOrder", "a multi-row write's rows locked in key order against deadlocks: no holder relies on them"),
    ("RegionOwnerKey", "a region owner's key while its record is absent: the IR's region claim covers it"),
    ("Unnameable(\"an intent lock beside a non-intent lock of its grouping", "Lean's `lockModesOverlap`: the non-intent lock of the grouping stands for it"),
    ("Unnameable(\"the records a key over a call found", "no claim form names the records a key over a call found"),
    // unnamed locks (`lockplan::ir::Rendered::unnamed`), decided by the renderer
    ("a writer's lock no holder claims", "no holder claims the granule: claiming it would only make the writer a holder of its own write (`Demand`)"),
    ("a write lock some writer of the kind cannot claim on this granule", "`without_write_locks_on`: a non-intent write lock binds every writer of its kind, so where one writer cannot name its own (tpcc's `Customer` key locks), none claims one"),
    ("a writer's lock its deed's other writes of the kind would not respect", "a values claim binds the deed's every write of its kind (Lean's `writerSkips` on its own writes): tpcc `new_order`'s per-line group lock beside its other `OrderLine` inserts"),
    ("a value the deed read (", "the lock's value is one the deed read through a selection (an aggregate's field) no read of the deed carries: tpcc `delivery`'s and `order_status`'s `OrderLine` and `Order` group locks (open: a carried input per aggregate)"),
    ("write at ", "the lock's write is one the renderer cannot place among the deed's IR writes: tpcc `delivery`'s per-line intent lock on `OrderLine` (open: an `each` body's write)"),
];

/// Store parity over one catalog's traced paths.
fn store(out: &mut String, tot: &mut Totals, id: &str, cat: &Catalog, dep: &Deployment) {
    let cx = mithaq_pg::context(cat, dep.clone());
    cat.with_registry(|| {
        for d in &cat.deeds {
            let t = (d.trace_paths)(20_000);
            for (i, p) in t.paths.iter().enumerate() {
                let Outcome::Done { writes } = &p.outcome else { continue };
                tot.paths += 1;
                let sets = cx.sets.get(t.name).map(|v| v.as_slice()).unwrap_or(&[]);
                let value_reads = cx.value_reads.get(t.name).map(|v| v.as_slice()).unwrap_or(&[]);
                let mut ins = Vec::new();
                let asked: Vec<_> = p.asked.iter().map(|a| {
                    let mut a = a.clone();
                    a.atom = map_atom(&a.atom, &mut |x| stand_in(x, &mut ins));
                    a
                }).collect();
                let locks: Vec<LockRef> = p.locks.iter().map(|l| LockRef { key: l.key.iter().map(|(c, e)| (c.clone(), map_deep(e, &mut |x| stand_in(x, &mut ins)))).collect(), ..l.clone() }).collect();
                let writes: Vec<W> = writes.iter().map(|w| W { write: stand_in_write(&w.write, &mut ins), ..w.clone() }).collect();
                let Ok(landing) = sql::landing(&cx.ix, &cx.dep, t.name, "Records", &cx.guarantees, &asked, sets, value_reads, &ins, &locks, &writes, Protect::Planned, &|_, _| false) else { continue };
                tot.renderable += 1;
                let input = PathIn { deed: t.name, path: i, decides_in: "Records", asked: &asked, locks: &locks, writes: &writes, concrete: true, guarding: true, covered: &mithaq_planner::lockplan::none_covered };
                let plan = match lockplan_sql::plan_path(&cx.ix, &cx.dep, &input) {
                    Ok(p) => p,
                    Err(e) => {
                        tot.plan_errors.push(format!("{id}/{} path {i}: plan: {e}", t.name));
                        continue;
                    }
                };
                for s in lockplan_sql::store_only(&plan) {
                    *tot.store_only.entry(s).or_default() += 1;
                }
                for l in &plan.locks {
                    if let mithaq_planner::lockplan::Exported::StoreOnly(why) = &l.exported {
                        tot.left_out.push((format!("{id}/{} path {i}: store-only {}", t.name, l.kind), format!("{why:?}")));
                    }
                }
                tot.d1_pairs += lockplan_sql::unordered_pairs(&cx.ix, &cx.dep, "Records", &writes, &plan).len();
                let shadow = match lockplan_sql::render(&cx.ix, &cx.dep, "Records", &writes, &plan) {
                    Ok(s) => s,
                    Err(e) => {
                        tot.plan_errors.push(format!("{id}/{} path {i}: render: {e}", t.name));
                        continue;
                    }
                };
                let today = landing.lock_sets.normalized();
                let mut shadow = shadow.normalized();
                // the store's conditional write holds those records instead of a row lock: a store
                // elision the plan does not make (Stage 2 keeps it in the store)
                let held: Vec<(String, String)> = today.write_held.to_vec();
                let elided = shadow.rows.iter().filter(|r| held.iter().any(|h| h.0 == r.0 && h.1 == r.1)).count();
                shadow.rows.retain(|r| !held.iter().any(|h| h.0 == r.0 && h.1 == r.1));
                let diff = set_diff(&today, &shadow);
                if diff.is_empty() {
                    tot.equal += 1;
                    if elided > 0 {
                        tot.explained += 1;
                        let _ = writeln!(out, "explained {id}/{} path {i}: {elided} row lock(s) the landing's conditional write holds", t.name);
                    }
                } else {
                    let _ = writeln!(out, "DIFF {id}/{} path {i}:", t.name);
                    for l in &diff {
                        let _ = writeln!(out, "  {l}");
                    }
                    tot.unexplained.push(format!("{id}/{} path {i}", t.name));
                }
            }
        }
    });
}

/// (S3 / D4) Why the path `i` of a deed does not take the holder lock `l` the deed's other paths
/// take: it never reads through it (the question is not asked there, or asked and needing no
/// guard on that path's writes, or kept by the store's own guard), or it does (`GAP`).
fn s3_why(ix: &mithaq_planner::Index, dep: &Deployment, store: &dyn mithaq_planner::lockplan::StoreView, t: &mithaq::inspect::DeedTrace, i: usize, l: &mithaq_planner::lockplan::PlannedLock) -> String {
    use mithaq_planner::lockplan::Origin;
    use mithaq_planner::Verdict;
    let p = &t.paths[i];
    let Outcome::Done { writes } = &p.outcome else { return "not a writing path".into() };
    let label = match &l.origin {
        Origin::Explicit(at) => {
            return if p.locks.iter().any(|c| c.at == *at && c.kind == l.kind) { "GAP: the path declares the lock, its plan has none".into() } else { "no world.lock at that site on this path".into() };
        }
        Origin::Guard(label) | Origin::Hold(label) => label,
        Origin::Write(_) | Origin::Region => return "not a holder's lock".into(),
    };
    let questions = mithaq_planner::path_questions(&p.asked, writes);
    let Some(a) = questions.iter().find(|a| a.label.clone().unwrap_or_else(|| format!("q@{}", a.at)) == *label) else { return "the question is not asked on this path".into() };
    let inserted = mithaq_planner::inserted_kinds(writes);
    let v = ix.gapped(t.name, a, store.refine(ix, &a.atom, ix.verdict_store_for(t.name, &a.atom, a.answer, writes, &inserted)));
    let landed = mithaq_planner::lockplan::obligations::landed(dep, t.decides_in, writes);
    match v {
        Verdict::Guard { .. } if store.kept_by_store(a, &landed) => "asked, kept by the store's foreign key on this path".into(),
        Verdict::Guard { scope, .. } => {
            // the same question guarded on this path: its lock is another form of the same read
            // (another record of a key, another value), or missing
            let input = PathIn { deed: t.name, path: i, decides_in: t.decides_in, asked: &p.asked, locks: &p.locks, writes, concrete: false, guarding: true, covered: &mithaq_planner::lockplan::none_covered };
            let plan = mithaq_planner::lockplan::path_plan(ix, dep, store, &input).map(|pl| pl.locks).unwrap_or_default();
            let same_read = |x: &&mithaq_planner::lockplan::PlannedLock| x.kind == l.kind && matches!(&x.origin, Origin::Guard(q) | Origin::Hold(q) if q == label);
            let forms: BTreeSet<String> = plan.iter().filter(same_read).map(|x| {
                let target = match &x.target {
                    mithaq_planner::lockplan::LockTarget::Record { .. } => "the record by its key",
                    mithaq_planner::lockplan::LockTarget::SelectionKey(_) => "the selection's key",
                    mithaq_planner::lockplan::LockTarget::Values(_) => "the values",
                    _ => "the records",
                };
                format!("{:?} {target} as {:?}", x.mode, x.store)
            }).collect();
            let scope = format!("{scope:?}");
            let scope = scope.split([' ', '{']).next().unwrap_or("");
            if plan.iter().any(|x| x.kind == l.kind && x.origin == l.origin) {
                format!("asked, guarded ({scope}): the same lock for this path's values")
            } else if forms.is_empty() {
                format!("GAP: asked, guarded ({scope}), no lock of {} for it", l.kind)
            } else {
                format!("asked, guarded ({scope}) by another form of the same read: {}", forms.into_iter().collect::<Vec<_>>().join(", "))
            }
        }
        other => {
            let v = format!("{other:?}");
            match landed.len() {
                0 => format!("asked, the path writes nothing (one read snapshot answers it): {}", v.split([' ', '{', '(']).next().unwrap_or("")),
                n => format!("asked, no guard on this path's {n} write(s): {}", v.split([' ', '{', '(']).next().unwrap_or("")),
            }
        }
    }
}

fn checker() -> Option<std::path::PathBuf> {
    std::env::var_os("MITHAQ_CHECK").map(std::path::PathBuf::from).filter(|p| p.is_file()).or_else(|| {
        let p = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../lean/.lake/build/bin/mithaq-check");
        p.is_file().then_some(p)
    })
}

/// `mithaq-check batch --all` on items; each item's verdict line.
fn verdicts(items: &[mithaq_ir::BatchItem]) -> Option<Vec<String>> {
    use std::io::Write as _;
    let bin = checker()?;
    let text = mithaq_ir::text_ir::print_text_batch(items, false);
    let mut child = std::process::Command::new(bin).args(["batch", "--all"]).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().ok()?;
    let mut stdin = child.stdin.take()?;
    let w = std::thread::spawn(move || stdin.write_all(text.as_bytes()));
    let out = child.wait_with_output().ok()?;
    let _ = w.join();
    Some(String::from_utf8_lossy(&out.stdout).lines().filter(|l| !l.trim().is_empty()).map(String::from).collect())
}

/// The IR side over one catalog: the plan, its union property, its claims against today's, and
/// the projected designs' `wf_check` and checker verdicts.
fn ir(out: &mut String, tot: &mut Totals, id: &str, cat: &Catalog, dep: &Deployment) {
    let cx_keeper = dep.keeper("Records").cloned();
    cat.with_registry(|| {
        let (mut traces, mut ix) = trace_and_index(cat, dep);
        let bad = export_errors(&traces, &ix, &mut Sources::new());
        if !bad.is_empty() {
            traces.retain(|t| !bad.iter().any(|e| e.deed == t.name));
            ix = mithaq_planner::Index::build(&traces, dep);
        }
        let Some(keeper) = cx_keeper.as_ref() else { return };
        let store = lockplan_sql::PgStore::new(keeper);
        let (plan, errors) = CatalogLockPlan::build(&traces, &ix, dep, &store);
        for e in errors {
            tot.plan_errors.push(format!("{id}: trace plan: {e}"));
        }
        // union: a deed's plan is the union of its paths' plans
        for t in &traces {
            let paths: Vec<PathLockPlan> = mithaq_planner::lockplan::trace_plans(&ix, dep, &store, t).into_iter().filter_map(Result::ok).collect();
            let whole = plan.deed(t.name).cloned().unwrap_or_default();
            let union = reconcile::union(t.name, &paths);
            assert_eq!(whole, union, "{id}/{}: the deed's plan is not the union of its paths' plans", t.name);
            let bodies: DeedLockPlan = reconcile::union(t.name, &whole.paths().iter().map(|p| { let b = whole.branch(*p); PathLockPlan { deed: b.deed, path: *p, locks: b.locks, regions: b.regions, refusals: vec![] } }).collect::<Vec<_>>());
            assert_eq!(whole.locks, bodies.locks, "{id}/{}: whole's plan differs from the union of its branches", t.name);
            tot.union_ok += 1;
            // S3: a holder's claim is per deed, the store's lock per path
            for l in whole.locks.iter().filter(|l| l.role == mithaq_planner::lockplan::Role::Holder && l.exported == mithaq_planner::lockplan::Exported::Claim) {
                if l.branches.len() < paths.len() {
                    let mut why: BTreeMap<String, Vec<usize>> = BTreeMap::new();
                    for p in paths.iter().filter(|p| !l.branches.contains(&p.path)) {
                        why.entry(s3_why(&ix, dep, &store, t, p.path, l)).or_default().push(p.path);
                    }
                    let gap = why.keys().any(|w| w.starts_with("GAP"));
                    tot.s3.push(format!("{} {id}/{}: {} {:?} {:?} taken on {} of {} paths; elsewhere: {}", if gap { "GAP" } else { "benign" }, t.name, l.kind, l.mode, l.origin, l.branches.len(), paths.len(), why.iter().map(|(w, ps)| format!("{w} ({} paths, e.g. {})", ps.len(), ps[0])).collect::<Vec<_>>().join("; ")));
                }
            }
        }
        // whole.miq: every deed, one numbering
        let mut items = Vec::new();
        let wid = if id.is_empty() { "whole".to_string() } else { format!("whole_{id}") };
        if let Ok((design, offers)) = export_whole(&ix, dep, &traces) {
            for v in mithaq_planner::export::wf_check::violations(&design) {
                tot.wf_violations.push(format!("{wid}: {v}"));
            }
            for (t, us) in traces.iter().zip(mithaq_planner::export::whole_unnamed(&traces).unwrap_or_default()) {
                tot.left_out.extend(us.into_iter().map(|u| (format!("{wid}/{}: unnamed {} {}", t.name, u.kind, u.what), u.why)));
            }
            items.push(mithaq_ir::BatchItem { id: wid, design, offers });
        }
        match verdicts(&items) {
            Some(vs) => tot.verdicts.extend(items.iter().zip(vs).map(|(item, v)| (format!("{id}:{}", item.id), v))),
            None => {
                let _ = writeln!(out, "mithaq-check not found: no verdicts for {id}");
            }
        }
    });
}

fn verdict_word(line: &str) -> String {
    let v: serde_json::Value = serde_json::from_str(line).unwrap_or(serde_json::Value::Null);
    match v.get("ok").and_then(|x| x.as_bool()) {
        Some(true) => "accepted".into(),
        Some(false) => {
            let r = &v["refusal"];
            format!("refused {} ({} {} {})", r["lack"]["name"].as_str().unwrap_or("?"), r["place"]["tag"].as_str().unwrap_or(""), r["place"]["idx"], r["item"]["tag"].as_str().unwrap_or(""))
        }
        None => line.chars().take(120).collect(),
    }
}

#[test]
fn the_lock_plan_shadows_the_store_and_the_export() {
    use mithaq_classics as c;
    use mithaq_features as f;
    let suites: Vec<(&str, Vec<(&str, Catalog)>, Deployment)> = vec![
        ("mithaq-classics", vec![("smallbank", c::smallbank::catalog()), ("courseware", c::courseware::catalog()), ("tpcc", c::tpcc::catalog())], c::deployment()),
        ("venue-desk", vec![("", venue_desk::catalog())], venue_desk::deployment()),
        (
            "mithaq-features",
            vec![
                ("nullable_lock", f::nullable_lock::catalog()),
                ("booking_refund", f::booking_refund::catalog()),
                ("one_marked", f::one_marked::catalog()),
                ("unique_name", f::unique_name::catalog()),
                ("whole_lock", f::whole_lock::catalog()),
                ("count_own_writes", f::count_own_writes::catalog()),
                ("copied_value", f::copied_value::catalog()),
                ("list_compare_delete", f::list_compare_delete::catalog()),
                ("name_per_owner", f::name_per_owner::catalog()),
                ("insert_from_selection", f::insert_from_selection::catalog()),
                ("parent_lock_children", f::parent_lock_children::catalog()),
                ("lock_matrix", f::lock_matrix::catalog()),
            ],
            mithaq_pg::deployment(f::TABLES, &[]),
        ),
    ];
    let mut out = String::new();
    let mut tot = Totals::default();
    for (suite, cats, dep) in &suites {
        let _ = writeln!(out, "# {suite}");
        for (id, cat) in cats {
            // `LOCKPLAN_ONLY=tpcc,venue` runs those catalogs only (`venue` is venue-desk's)
            if let Ok(only) = std::env::var("LOCKPLAN_ONLY") {
                let name = if id.is_empty() { "venue" } else { id };
                if !only.split(',').any(|o| o == name) {
                    continue;
                }
            }
            store(&mut out, &mut tot, id, cat, dep);
            ir(&mut out, &mut tot, id, cat, dep);
        }
    }
    let mut head = String::new();
    let _ = writeln!(head, "## store parity");
    let _ = writeln!(head, "paths ending in writes: {}; landing built: {}; equal: {} ({} with a store-only elision); different: {}", tot.paths, tot.renderable, tot.equal, tot.explained, tot.unexplained.len());
    let _ = writeln!(head, "plan or render errors: {}", tot.plan_errors.len());
    for e in &tot.plan_errors {
        let _ = writeln!(head, "  {e}");
    }
    let _ = writeln!(head, "store-only locks (not claimed): {:?}", tot.store_only);
    let _ = writeln!(head, "D1 unordered lock pairs (statement order), over every built landing: {}", tot.d1_pairs);
    let _ = writeln!(head, "## union property: {} deeds, whole == union of paths == union of branches", tot.union_ok);
    let _ = writeln!(head, "## S3 / D4: holder claims the store takes on some of a deed's writing paths only: {}", tot.s3.len());
    for l in &tot.s3 {
        let _ = writeln!(head, "  {l}");
    }
    let _ = writeln!(head, "## wf_check on the exported designs: {} violations", tot.wf_violations.len());
    let mut by_rule: BTreeMap<String, usize> = BTreeMap::new();
    for v in &tot.wf_violations {
        *by_rule.entry(v.rsplit(": ").next().unwrap_or(v).split(' ').next().unwrap_or("").to_string()).or_default() += 1;
    }
    let _ = writeln!(head, "  by rule: {by_rule:?}");
    let refused: Vec<String> = tot.verdicts.iter().filter(|(_, v)| verdict_word(v) != "accepted").map(|(item, v)| format!("{item}: {}", verdict_word(v))).collect();
    let _ = writeln!(head, "## mithaq-check: {} items; accepted {}", tot.verdicts.len(), tot.verdicts.len() - refused.len());
    for r in &refused {
        let _ = writeln!(head, "  {r}");
    }
    let odd: Vec<String> = tot.left_out.iter().filter(|(_, why)| !LEFT_OUT_ALLOWED.iter().any(|(ok, _)| why.starts_with(ok))).map(|(at, why)| format!("{at}: {why}")).collect();
    let mut reasons: BTreeMap<&str, usize> = BTreeMap::new();
    for (_, why) in &tot.left_out {
        *reasons.entry(LEFT_OUT_ALLOWED.iter().find(|(ok, _)| why.starts_with(ok)).map_or("(not allowed)", |(ok, _)| *ok)).or_default() += 1;
    }
    let _ = writeln!(head, "## locks the store takes and the IR leaves out: {} ({} for a reason not allowed)", tot.left_out.len(), odd.len());
    for (r, n) in &reasons {
        let _ = writeln!(head, "  {n:4}  {r}");
    }
    for o in &odd {
        let _ = writeln!(head, "  NOT ALLOWED {o}");
    }
    let mut detail = String::new();
    for v in &tot.wf_violations {
        let _ = writeln!(detail, "wf {v}");
    }
    let report = format!("{head}\n{out}\n{detail}");
    let path = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("lockplan_shadow.txt");
    std::fs::write(&path, &report).unwrap();
    println!("{head}\nreport: {}", path.display());
    assert!(tot.plan_errors.is_empty(), "the plan could not be built or rendered: {:?}", tot.plan_errors);
    // (D4) a holder lock a deed's other paths take, missing on a path that reads through it
    let gaps: Vec<&String> = tot.s3.iter().filter(|l| l.starts_with("GAP")).collect();
    assert!(gaps.is_empty(), "S3: a path reads through a holder lock its landing does not take: {gaps:?}");
    assert!(tot.wf_violations.is_empty(), "the plan's claims break the checker's well-formedness: {:?}", tot.wf_violations);
    assert!(odd.is_empty(), "locks left out of the IR for a reason `LEFT_OUT_ALLOWED` does not list: {odd:#?}");
    // every whole design is accepted
    assert!(refused.is_empty(), "designs the checker refuses: {refused:?}");
    assert!(tot.unexplained.is_empty(), "store parity: {} path(s) differ from today's landing: {:?} (see {})", tot.unexplained.len(), tot.unexplained, path.display());
}

/// Round 5, pattern 1: `world.lock(K::by_key(item.f).exclusive())` inside `for item in req.items`.
mod per_item {
    use mithaq::prelude::*;

    #[store(keeper = postgres)]
    pub struct Shop;

    #[kind(in = Shop, stored_as = "stocks")]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Stock {
        #[key]
        pub sku: i64,
        pub count: i64,
    }

    #[derive(Item, Clone)]
    pub struct Line {
        pub sku: i64,
        pub count: i64,
    }

    #[derive(Request)]
    pub struct Restock {
        pub lines: Vec<Line>,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        Gone,
    }

    #[deed]
    pub fn restock(world: &World<Shop>, req: Restock) -> Result<(), Refuse> {
        for l in req.lines.iter() {
            world.lock(Stock::by_key(l.sku).exclusive());
            world.update(Stock::key(l.sku), |s| s.count += l.count);
        }
        Ok(())
    }

    app! {
        pub Shop {
            kinds: [Stock],
            deeds: [restock],
        }
    }
}

/// Round 5, pattern 2: a composite natural key locked, then inserted.
mod natural_key {
    use mithaq::prelude::*;

    #[store(keeper = postgres)]
    pub struct Hall;

    #[kind(in = Hall, stored_as = "seats", ids = natural)]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Seat {
        #[key]
        pub row: i64,
        #[key]
        pub col: i64,
        pub holder: String,
    }

    #[derive(Request)]
    pub struct TakeSeat {
        pub row: i64,
        pub col: i64,
        pub holder: String,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        Taken,
    }

    #[deed]
    pub fn take_seat(world: &World<Hall>, req: TakeSeat) -> Result<(), Refuse> {
        world.lock(Seat::by_key((req.row, req.col)).exclusive());
        world.insert(Seat::new().row(req.row).col(req.col).holder(req.holder));
        Ok(())
    }

    app! {
        pub Hall {
            kinds: [Seat],
            deeds: [take_seat],
        }
    }
}

/// The deed's plan, its claims as whole.miq's design renders them, and that design.
fn plan_and_claims(cat: &Catalog, dep: &Deployment, deed: &str) -> (DeedLockPlan, mithaq_planner::lockplan::ir::Rendered, Design) {
    cat.with_registry(|| {
        let (traces, ix) = trace_and_index(cat, dep);
        let (plan, errors) = CatalogLockPlan::of_deployment(&traces, &ix, dep);
        assert!(errors.is_empty(), "{errors:?}");
        let j = traces.iter().position(|t| t.name == deed).expect("the deed");
        let (design, _) = export_whole(&ix, dep, &traces).expect("the export");
        let (shared, calls) = (whole_shared(&traces).expect("its numbering"), whole_call_names(&traces).expect("its call names"));
        let p = plan.deed(deed).cloned().expect("its plan");
        let r = to_claims(&DesignNames::for_deed(&design, j, &traces[j], &shared, &calls[j].0, &calls[j].1), &p, Some(&plan.demand()));
        (p, r, design)
    })
}

/// Pattern 1: the lock's key is an item of the request list, so the IR names it `perItem` over
/// `lines` (a values lock on an item's field is no key of the call: `M0303`).
#[test]
fn an_explicit_lock_per_item_of_a_list_is_per_item() {
    use mithaq_pg::prelude::PostgresStore;
    use per_item::*;
    let (plan, r, design) = plan_and_claims(&Shop::catalog(), &Shop::deployment(), "restock");
    assert!(plan.locks.iter().any(|l| l.kind == "Stock" && matches!(&l.origin, mithaq_planner::lockplan::Origin::Explicit(_))), "{plan:#?}");
    assert!(r.unnamed.is_empty(), "{:?}", r.unnamed);
    assert!(r.claims.iter().any(|c| matches!(c.owner, mithaq_ir::ClaimOwner::PerItem { .. }) && !c.shared), "{:?}", r.claims);
    assert!(!r.claims.iter().any(|c| matches!(&c.owner, mithaq_ir::ClaimOwner::Values { vals } if !vals.is_empty())), "a values lock on an item: {:?}", r.claims);
    assert_eq!(mithaq_planner::export::wf_check::violations(&design), Vec::<String>::new());
    if let Some(v) = verdicts(&[mithaq_ir::BatchItem { id: "restock".into(), design, offers: vec![] }]) {
        assert!(!v.concat().contains("keyReadsAFact"), "{v:?}");
    }
}

/// Pattern 2: `world.lock(Seat::by_key((row, col)).exclusive())` then the insert of that key: one
/// exclusive key lock covers the insert's own `Seat#row` and its group, so no intent lock stands
/// beside a non-intent lock of its grouping (`lockModesOverlap`).
#[test]
fn a_composite_natural_key_locked_then_inserted_has_no_mode_overlap() {
    use mithaq_pg::prelude::PostgresStore;
    use natural_key::*;
    let (plan, r, design) = plan_and_claims(&Hall::catalog(), &Hall::deployment(), "take_seat");
    assert!(plan.locks.iter().any(|l| l.kind == "Seat" && l.mode == mithaq_planner::lockplan::LockMode::Exclusive), "{plan:#?}");
    assert!(r.unnamed.is_empty(), "{:?}", r.unnamed);
    assert_eq!(mithaq_planner::export::wf_check::violations(&design), Vec::<String>::new(), "{:?}", r.claims);
    if let Some(v) = verdicts(&[mithaq_ir::BatchItem { id: "take_seat".into(), design, offers: vec![] }]) {
        assert!(!v.concat().contains("lockModesOverlap"), "{v:?}");
    }
}
