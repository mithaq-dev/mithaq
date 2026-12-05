//! The feature case `nullable_lock`: a lock taken through a reference that may be absent.
//!
//! 1. The export: `delete_part` carries the part's parent at an input, pins it with the guarded
//!    re-check, locks the parent by it and writes the parent by it. The checker passes every deed
//!    and the whole design.
//! 2. Three controls, each one change to the exported text, each still refused.
//! 3. The run on Postgres, one request at a time: a part that names a parent, and one that names
//!    none.
//!
//! The checker part is skipped with a note where `mithaq-check` is not built; the Postgres part
//! where `initdb` is not on `PATH`.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use mithaq_features::nullable_lock::api::{add_part, set_cap, Delete};
use mithaq_features::nullable_lock::{catalog, Refuse, INVARIANTS};
use mithaq_features::{SCHEMA, TABLES};
use mithaq_pg::pg::{Conn, Pg, Strategy};

/// The guarded re-check of the key `delete_part` guessed: part field 1 (`parent_id`) of read 0,
/// carried at input 1.
const GUARDED_PIN: &str = "require any [not(?r0.1), r0.1 == in1] else c8";
/// The lock on the parent (kind 1), by the carried input.
const DEPENDENT_LOCK: &str = "lock a0 k1 g0 [in1]";
/// The case that lowers the parent's count: taken only where the part names a parent.
const GUARDED_CASE: &str = "when: all [?r0.1, found r0, found r1]";
/// The write of the parent's count (field 2), by the carried input.
const WRITE_BY_INPUT: &str = "set k1[in1].2 -= 1";

fn exported() -> mithaq_cli::Exported {
    mithaq_cli::export(&catalog(), &mithaq_pg::deployment(TABLES, &[])).unwrap_or_else(|e| panic!("the case must export: {e:?}"))
}

/// Each item's verdict: its id, and the `(rule, lack)` pairs of its refusals (none: it passes).
fn verdicts(text: &str) -> Option<Vec<(String, Vec<(String, String)>)>> {
    let Some(checker) = mithaq_cli::checker_path() else {
        eprintln!("skipped: mithaq-check is not built (see docs/CHECKER.md)");
        return None;
    };
    let answers = mithaq_cli::check_batch(&checker, text).expect("mithaq-check answers");
    Some(
        answers
            .iter()
            .map(|a| {
                let refusals = a["refusals"].as_array().cloned().unwrap_or_default();
                let pairs = refusals.iter().map(|r| (r["rule"].as_str().unwrap_or("?").to_string(), r["lack"]["name"].as_str().unwrap_or("?").to_string())).collect();
                (a["id"].as_str().unwrap_or("?").to_string(), pairs)
            })
            .collect(),
    )
}

fn pair(rule: &str, lack: &str) -> (String, String) {
    (rule.to_string(), lack.to_string())
}

#[test]
fn the_export_guards_the_pin_and_the_checker_passes_it() {
    let e = exported();
    for needle in [GUARDED_PIN, DEPENDENT_LOCK, GUARDED_CASE, WRITE_BY_INPUT] {
        assert!(e.whole.contains(needle), "the export must hold `{needle}`:\n{}", e.whole);
    }
    // the bare re-check is what the checker refuses for a field that may be absent
    assert!(!e.whole.contains("require r0.1 == in1 else c8"), "the bare pin must not be exported:\n{}", e.whole);
    assert_eq!(e.deeds, ["add_part", "delete_part", "cancel_part", "release_part", "set_cap"]);
    let Some(whole) = verdicts(&e.whole) else { return };
    assert_eq!(whole, vec![("whole".to_string(), vec![])]);
}

/// `cancel_part` and `release_part` have a precondition, so the path where the part names a parent
/// is their fallback writes, and the only case is the other path. The fallback's write of the
/// parent is keyed by the carried input all the same: with `set_cap` reading the count under the
/// parent's lock, the whole design passes only so.
#[test]
fn a_fallback_write_is_keyed_by_the_carried_input() {
    let e = exported();
    let Some(checker) = mithaq_cli::checker_path() else {
        eprintln!("skipped: mithaq-check is not built (see docs/CHECKER.md)");
        return;
    };
    // deeds 2 and 3 of the whole design (after `add_part` and `delete_part`)
    for (deed, case) in [(2, "when: any [not(?r0.1), not(found r1)]"), (3, "when: not(?r0.1)")] {
        let out = mithaq_cli::checker_output(&checker, &["text-ir", "--deed", &deed.to_string()], &e.whole).expect("mithaq-check text-ir");
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        // the fallback writes come before the cases
        let fallback = text.split(" cases: [").next().unwrap();
        for needle in [GUARDED_PIN, DEPENDENT_LOCK, WRITE_BY_INPUT] {
            assert!(fallback.contains(needle), "deed {deed}: the fallback must hold `{needle}`:\n{text}");
        }
        assert!(text.contains(case), "deed {deed}: the one case must be `{case}`:\n{text}");
    }
    // in no deed is the parent written by the nullable field itself
    assert!(!e.whole.contains("k1[r0.1]"));
}

#[test]
fn each_control_is_still_refused() {
    let whole = exported().whole;
    assert!(whole.contains(GUARDED_PIN) && whole.contains(GUARDED_CASE) && whole.contains(WRITE_BY_INPUT), "the controls edit these lines:\n{whole}");
    if verdicts(&whole).is_none() {
        return;
    }
    let refused = |text: String| verdicts(&text).unwrap().remove(0).1;

    // 1. the bare pin: it compares the default an absent parent reads as, at the precondition and
    //    at the dependent entry
    let bare = refused(whole.replace(GUARDED_PIN, "require r0.1 == in1 else c8"));
    //    (in each of `delete_part`, `cancel_part` and `release_part`)
    assert_eq!(bare, vec![pair("WellFormedness", "unguardedRead"); 6]);

    // 2. the guarded pin, but the parent written by the part's own field in a case that does not
    //    hold it (the `if let Some(..)` guard removed): for a part with no parent it would write
    //    parent 0
    let unguarded = refused(whole.replace(GUARDED_CASE, "when: all [found r0, found r1]").replace(WRITE_BY_INPUT, "set k1[r0.1].2 -= 1"));
    assert!(unguarded.contains(&pair("WellFormedness", "unguardedRead")), "{unguarded:?}");

    // 3. no pin: the carried input is tied to nothing, so the lock may be on any parent
    let unpinned = refused(whole.replace(GUARDED_PIN, "require found r0 else c8"));
    assert!(unpinned.contains(&pair("LockingDiscipline", "notPinned")), "{unpinned:?}");

    // 4. the guard with nothing pinned behind it
    let hollow = refused(whole.replace(GUARDED_PIN, "require any [not(?r0.1), found r0] else c8"));
    assert!(hollow.contains(&pair("LockingDiscipline", "notPinned")), "{hollow:?}");
}

fn cluster() -> Option<Pg> {
    if std::process::Command::new("initdb").arg("--version").output().is_err() {
        eprintln!("skipped: initdb is not on PATH");
        return None;
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/features-pg");
    std::fs::create_dir_all(&root).unwrap();
    Some(Pg::start(&root.canonicalize().unwrap(), 55444, false))
}

async fn numbers(db: &tokio_postgres::Client, sql: &str) -> Vec<i64> {
    let row = db.query_one(sql, &[]).await.expect("the query");
    (0..row.len()).map(|i| row.get(i)).collect()
}

/// `answer` must be `Some(expected)`: a fault shows its cause.
macro_rules! is {
    ($call:expr, $want:expr) => {{
        let (stats, out) = $call.await;
        assert_eq!(out, Some($want), "fault: {:?}", stats.fault);
    }};
}

#[test]
fn a_part_with_and_without_a_parent_runs_on_postgres() {
    let Some(pg) = cluster() else { return };
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // each of the three deeds that delete a part, under each strategy
        for (delete, strategy) in Delete::ALL.into_iter().flat_map(|d| [Strategy::Planned, Strategy::Locking, Strategy::Serializable].map(|s| (d, s))) {
            // parent 7 has room for two parts and holds none
            pg.fresh_db("nullable", &format!("{SCHEMA}\nINSERT INTO parents VALUES (7, 2, 0);"));
            let cx = Arc::new(mithaq_pg::context(&catalog(), mithaq_pg::deployment(TABLES, &[])));
            tokio::task::LocalSet::new().block_on(&rt, async {
                let url = pg.url("nullable");
                let mut conn = Conn::connect(&url, Duration::ZERO).await;
                let (cx, conn, s) = (&*cx, &mut conn, strategy);
                let (db, driver) = tokio_postgres::connect(&url, tokio_postgres::NoTls).await.expect("connect");
                tokio::spawn(driver);
                let parent7 = "SELECT cap, count FROM parents WHERE id = 7";
                let parts = "SELECT count(*), count(parent_id) FROM parts";

                // parts 1 and 2 name parent 7; part 3 names none; a fourth under parent 7 is refused
                is!(add_part(cx, conn, s, 1, Some(7)), Ok(()));
                is!(add_part(cx, conn, s, 2, Some(7)), Ok(()));
                is!(add_part(cx, conn, s, 3, None), Ok(()));
                is!(add_part(cx, conn, s, 4, Some(7)), Err(Refuse::Full));
                is!(add_part(cx, conn, s, 4, Some(8)), Err(Refuse::NoParent));
                assert_eq!(numbers(&db, parent7).await, [2, 2], "{delete:?} {strategy:?}");
                assert_eq!(numbers(&db, parts).await, [3, 2], "{delete:?} {strategy:?}");
                is!(set_cap(cx, conn, s, 7, 1), Err(Refuse::CapUnderCount));

                // the part with a parent: the parent's count goes down with it
                is!(delete.run(cx, conn, s, 1), Ok(()));
                assert_eq!(numbers(&db, parent7).await, [2, 1], "{delete:?} {strategy:?}: deleting part 1 lowers parent 7's count");
                is!(set_cap(cx, conn, s, 7, 1), Ok(()));

                // the part with no parent: only the part goes; parent 7 is untouched
                is!(delete.run(cx, conn, s, 3), Ok(()));
                assert_eq!(numbers(&db, parent7).await, [1, 1], "{delete:?} {strategy:?}: deleting part 3 touches no parent");
                assert_eq!(numbers(&db, parts).await, [1, 1], "{delete:?} {strategy:?}");

                // a part deleted once
                is!(delete.run(cx, conn, s, 3), Err(Refuse::NoPart));
                is!(delete.run(cx, conn, s, 1), Err(Refuse::NoPart));
                is!(delete.run(cx, conn, s, 2), Ok(()));
                assert_eq!(numbers(&db, parent7).await, [1, 0], "{delete:?} {strategy:?}");
                for (name, sql) in INVARIANTS {
                    assert_eq!(numbers(&db, sql).await, [0], "{delete:?} {strategy:?}: {name}");
                }
            });
        }
    }));
    pg.stop();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}
