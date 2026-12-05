//! A frozen record of every lock the exporter claims and every lock the store takes, over the
//! conformance suites (`mithaq-classics`, `venue-desk`, `mithaq-features`), so a change to either
//! side shows as a diff.
//!
//! - `snapshots/<suite>.claims.txt`: per whole design, each deed's `protections.pessimistic`, as
//!   whole.miq holds them.
//! - `snapshots/<suite>.landings.txt`: per traced path that ends in writes, the lock statements of
//!   its landing (`sql::landing` under `Protect::Planned`): the sorted advisory pass (`locks_sql`)
//!   and every advisory or row-lock statement of the landing body, then its key-lock statements as
//!   a retry's landing tries them (`Landing::try_body`). A traced path holds no values,
//!   so each one is given a stand-in (`stand_in`): an input its name, a field `1`, `true` or its
//!   `Kind.field` by its type. A path whose landing still cannot be built is recorded as `ERROR`.
//!
//! Re-bless with `MITHAQ_BLESS=1 cargo test -p mithaq-pg --test lockplan_snapshots`, only when the
//! new locks are the intended ones.

use std::fmt::Write as _;
use std::path::PathBuf;

use mithaq::inspect::{kind_info, AggOp, Catalog, Expr, LockRef, Outcome, Src, Ty, Value, Write, W};
use mithaq_runtime::fast::{map_atom, map_deep, map_sel, map_src};
use mithaq_pg::sql::{self, Protect};
use mithaq_planner::export::{export_whole, trace_and_index};
use mithaq_planner::spans::{export_errors, Sources};
use mithaq_planner::Deployment;

/// A landing body line that takes a lock.
fn is_lock_line(l: &str) -> bool {
    ["pg_advisory", "pg_try_advisory", "FOR UPDATE", "FOR NO KEY UPDATE", "FOR SHARE", "FOR KEY SHARE"].iter().any(|t| l.contains(t))
}

fn claims(out: &mut String, id: &str, cat: &Catalog, dep: &Deployment) {
    cat.with_registry(|| {
        let (mut traces, mut ix) = trace_and_index(cat, dep);
        let bad = export_errors(&traces, &ix, &mut Sources::new());
        if !bad.is_empty() {
            traces.retain(|t| !bad.iter().any(|e| e.deed == t.name));
            ix = mithaq_planner::Index::build(&traces, dep);
        }
        let wid = if id.is_empty() { "whole".to_string() } else { format!("whole_{id}") };
        let _ = writeln!(out, "## {wid}");
        match export_whole(&ix, dep, &traces) {
            Ok((design, _)) => {
                for (d, t) in design.deeds.iter().zip(&traces) {
                    let _ = writeln!(out, "deed {}", t.name);
                    for c in &d.protections.pessimistic {
                        let _ = writeln!(out, "  {c:?}");
                    }
                }
            }
            Err(es) => {
                let _ = writeln!(out, "ERROR {es:?}");
            }
        }
    });
}

fn by_ty(ty: Ty, label: String) -> Value {
    match ty {
        Ty::Int | Ty::Instant | Ty::Date | Ty::Duration => Value::Int(1),
        Ty::Bool => Value::Bool(true),
        _ => Value::Text(label),
    }
}

/// Every value a traced path leaves open, given a stand-in; the inputs met, for `sql::landing`'s
/// `vals`.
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

fn landings(out: &mut String, id: &str, cat: &Catalog, dep: &Deployment) {
    let cx = mithaq_pg::context(cat, dep.clone());
    cat.with_registry(|| {
        for d in &cat.deeds {
            let t = (d.trace_paths)(20_000);
            for (i, p) in t.paths.iter().enumerate() {
                let Outcome::Done { writes } = &p.outcome else { continue };
                let _ = writeln!(out, "## {id}/{} path {i}", t.name);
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
                match sql::landing(&cx.ix, &cx.dep, t.name, "Records", &cx.guarantees, &asked, sets, value_reads, &ins, &locks, &writes, Protect::Planned, &|_, _| false) {
                    Ok(l) => {
                        for s in &l.locks_sql {
                            for line in s.lines().filter(|l| is_lock_line(l)) {
                                let _ = writeln!(out, "pass {}", line.trim());
                            }
                        }
                        for line in l.body.lines().filter(|l| is_lock_line(l)) {
                            let _ = writeln!(out, "body {}", line.trim());
                        }
                        // a retry's landing: the same keys, tried (`lockplan_sql::Take::Try`)
                        for line in l.try_body.lines().filter(|l| is_lock_line(l) && !l.contains("PERFORM 1 FROM")) {
                            let _ = writeln!(out, "try {}", line.trim());
                        }
                    }
                    Err(e) => {
                        let _ = writeln!(out, "ERROR {e}");
                    }
                }
            }
        }
    });
}

fn snapshot(name: &str, got: &str) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/snapshots").join(name);
    if std::env::var_os("MITHAQ_BLESS").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, got).unwrap();
        return;
    }
    let want = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e} (bless with MITHAQ_BLESS=1)", path.display()));
    if want != got {
        let first = want.lines().zip(got.lines()).position(|(a, b)| a != b).unwrap_or(want.lines().count().min(got.lines().count()));
        let show = |t: &str| t.lines().skip(first.saturating_sub(3)).take(8).collect::<Vec<_>>().join("\n");
        panic!("{name} differs from its snapshot at line {}:\n--- snapshot\n{}\n--- now\n{}", first + 1, show(&want), show(got));
    }
}

fn suite(name: &str, cats: &[(&str, Catalog)], dep: &Deployment) {
    let (mut c, mut l) = (String::new(), String::new());
    for (id, cat) in cats {
        claims(&mut c, id, cat, dep);
        landings(&mut l, id, cat, dep);
    }
    snapshot(&format!("{name}.claims.txt"), &c);
    snapshot(&format!("{name}.landings.txt"), &l);
}

/// One test: the exporter keeps caches across a catalog's deeds (as `miq export` runs them, in one
/// thread, in order).
#[test]
fn locks_claimed_and_taken_are_as_frozen() {
    use mithaq_classics as c;
    use mithaq_features as f;
    suite("mithaq-classics", &[("smallbank", c::smallbank::catalog()), ("courseware", c::courseware::catalog()), ("tpcc", c::tpcc::catalog())], &c::deployment());
    suite("venue-desk", &[("", venue_desk::catalog())], &venue_desk::deployment());
    suite(
        "mithaq-features",
        &[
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
        ],
        &mithaq_pg::deployment(f::TABLES, &[]),
    );
}
