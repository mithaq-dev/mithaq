//! The feature cases `one_marked`, `unique_name`, `whole_lock`, `count_own_writes`, `copied_value`,
//! `list_compare_delete`, `name_per_owner` and `insert_from_selection`: each deed holds the writer
//! locks its whole design asks of it.
//!
//! 1. Every deed of the eight cases passes in its whole design.
//! 2. One control per case: one change to the exported text that removes the protection the case
//!    is about, refused.
//! 3. On Postgres, the order that breaks check-then-act is forced with `Conn::pause` (the first
//!    request reads and decides, then waits before its commit while the second runs whole): the
//!    invariant holds under `Planned` and breaks under `Unprotected`, which shows the order is the
//!    dangerous one. Where a second test holds the first request *inside* its commit, with its
//!    locks taken, a writer under that lock is seen waiting (`whole_lock`, `count_own_writes`,
//!    `name_per_owner`, `insert_from_selection`). Two cases keep their rule under both strategies,
//!    and say why: `list_compare_delete` (the comparison is the statement's own condition) and the
//!    tolerated copies of `copied_value` (the order keeps the price it read, as declared).
//!
//! The checker part is skipped with a note where `mithaq-check` is not built; the Postgres part
//! where `initdb` is not on `PATH`.

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use mithaq::inspect::Catalog;
use mithaq::{Out, Req};
use mithaq_features::nullable_lock::api::part_id as id;
use mithaq_features::{copied_value, count_own_writes, insert_from_selection, list_compare_delete, name_per_owner, one_marked, unique_name, whole_lock, SCHEMA, TABLES};
use mithaq_pg::pg::{execute, Conn, Cx, Pg, Strategy};

fn exported(cat: &Catalog) -> mithaq_cli::Exported {
    mithaq_cli::export(cat, &mithaq_pg::deployment(TABLES, &[])).unwrap_or_else(|e| panic!("the case must export: {e:?}"))
}

/// Each item's verdict: its id, and the lacks of its refusals (none: it passes).
fn verdicts(text: &str) -> Option<Vec<(String, Vec<String>)>> {
    let Some(checker) = mithaq_cli::checker_path() else {
        eprintln!("skipped: mithaq-check is not built (see docs/CHECKER.md)");
        return None;
    };
    let answers = mithaq_cli::check_batch(&checker, text).expect("mithaq-check answers");
    Some(
        answers
            .iter()
            .map(|a| {
                let lacks = a["refusals"].as_array().into_iter().flatten().map(|r| r["lack"]["name"].as_str().or(r["lack"]["tag"].as_str()).unwrap_or("?").to_string()).collect();
                (a["id"].as_str().unwrap_or("?").to_string(), lacks)
            })
            .collect(),
    )
}

/// The case passes: its whole design, of exactly these deeds.
fn passes(cat: &Catalog, deeds: &[&str]) {
    let e = exported(cat);
    assert_eq!(e.deeds, deeds);
    let Some(whole) = verdicts(&e.whole) else { return };
    assert_eq!(whole, vec![("whole".to_string(), vec![])]);
}

/// `text` with no shared block: every design whole (`mithaq-check text-ir --flat`).
fn flat(text: &str) -> Option<String> {
    use std::io::Write as _;
    let checker = mithaq_cli::checker_path()?;
    let mut child = std::process::Command::new(checker).args(["text-ir", "--flat"]).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().expect("mithaq-check runs");
    child.stdin.take()?.write_all(text.as_bytes()).expect("the text is written");
    Some(String::from_utf8(child.wait_with_output().expect("mithaq-check answers").stdout).expect("utf-8"))
}

/// Design `item` of `text` with the one lock of its deeds (not of its other actors) that ends with
/// `end` made `to(line)`: refused with `lack` (by the design's own verdict).
fn refused_in(text: &str, item: &str, end: &str, to: impl Fn(&str) -> String, lack: &str) {
    let Some(text) = flat(text) else { return };
    let (head, rest) = text.split_once(&format!("item \"{item}\"")).expect("the design");
    let deeds = rest.split_once("others:").map_or(rest.split_once("\nitem ").map_or(rest, |(a, _)| a), |(a, _)| a);
    let found: Vec<&str> = deeds.lines().filter(|l| l.ends_with(end)).collect();
    assert_eq!(found.len(), 1, "one lock of {item}'s deeds ends with {end:?}: {found:?}");
    let edited = rest.replacen(&format!("{}\n", found[0]), &to(found[0]), 1);
    let Some(v) = verdicts(&format!("{head}item \"{item}\"{edited}")) else { return };
    let lacks = &v.iter().find(|(id, _)| id == item).expect("the design's verdict").1;
    assert!(lacks.iter().any(|l| l == lack), "{item} without {:?}: {lacks:?}", found[0]);
}

/// The one line of `text` that ends with `end` (kind numbers differ from run to run), whole.
fn line(text: &str, end: &str) -> String {
    let found: Vec<&str> = text.lines().filter(|l| l.ends_with(end)).collect();
    assert_eq!(found.len(), 1, "one line ends with {end:?}: {found:?}");
    format!("{}\n", found[0])
}

/// The whole design `text` with its one `from` made `to`: refused with `lack`.
fn refused(text: &str, from: &str, to: &str, lack: &str) {
    assert_eq!(text.matches(from).count(), 1, "the control edits one line, {from:?}, of:\n{}", text.lines().filter(|l| l.contains("lock a")).collect::<Vec<_>>().join("\n"));
    let Some(v) = verdicts(&text.replacen(from, to, 1)) else { return };
    assert!(v[0].1.iter().any(|l| l == lack), "expected {lack}: {v:?}");
}

#[test]
fn the_eight_cases_pass_whole() {
    passes(&one_marked::catalog(), &["move_room", "pick_room"]);
    passes(&unique_name::catalog(), &["take_name"]);
    passes(&whole_lock::catalog(), &["raise", "move_guest"]);
    passes(&count_own_writes::catalog(), &["take_lines", "add_seat"]);
    passes(&copied_value::catalog(), &["take_venue", "set_price", "hold_price", "hold_by_name", "hold_locked"]);
    passes(&list_compare_delete::catalog(), &["clear_lines", "clear_in_loop", "mark_notice"]);
    passes(&name_per_owner::catalog(), &["add_label", "replace_label", "delete_label"]);
    passes(&insert_from_selection::catalog(), &["open_schedule", "set_count", "add_slot"]);
}

/// `one_marked`: `move_room` takes the kind's name as writers do (shared intent), not a shared lock
/// on the field it writes. `pick_room` without its lock on every room is refused: its scan over the
/// other rooms is kept by nothing.
#[test]
fn one_marked_without_the_lock_on_every_room_is_refused() {
    let e = exported(&one_marked::catalog());
    assert!(e.whole.contains(" g1 [] shared intent") && !e.whole.contains("shared fields"), "a writer holds the kind's name:\n{}", e.whole);
    // the scan over every other room (read 1) is then neither locked nor validated
    refused_in(&e.whole, "whole", " g1 []", |_| String::new(), "notByKey");
}

/// `unique_name`: the check rests on the deed's exclusive lock on the name's holders; with that
/// lock shared, two requests for one name both read "no holder".
#[test]
fn unique_name_with_the_lock_on_the_name_shared_is_refused() {
    let e = exported(&unique_name::catalog());
    // the deed holds the writer lock on the group it leaves; the group it joins is the name it
    // holds exclusively (one key, held once in its strongest mode)
    assert!(e.whole.contains(", in0, 1) shared intent"), "{}", e.whole);
    refused_in(&e.whole, "whole", " g1 [in1]", |l| format!("{l} shared\n"), "writerNotLocked");
}

/// `whole_lock`: the by-key writer takes the kind's name shared; without it the raise's lock on
/// every guest excludes nobody.
#[test]
fn whole_lock_without_the_writers_share_of_the_name_is_refused() {
    let e = exported(&whole_lock::catalog());
    refused(&e.whole, &line(&e.whole, " g1 [] shared intent"), "", "writerNotLocked");
}

/// `count_own_writes`: the lock is on every seat of the course, not on the high ones only; narrowed
/// to them, the deed's own inserts with the flag unset are outside it.
#[test]
fn count_own_writes_with_the_lock_narrowed_to_the_filter_is_refused() {
    let e = exported(&count_own_writes::catalog());
    assert!(e.whole.contains(" g1 [in0]\n") && e.whole.contains("granularities: [byKey, byFields([1])]"), "{}", e.whole);
    let narrowed = |t: &str| t.replacen("granularities: [byKey, byFields([1])]", "granularities: [byKey, byFields([1, 3])]", 1).replacen(" g1 [in0]\n", " g1 [in0, 1]\n", 1);
    let Some(v) = verdicts(&narrowed(&e.whole)) else { return };
    // by the deed's own inserts with the flag unset, and by `add_seat`'s
    assert!(v[0].0 == "whole" && !v[0].1.is_empty() && v[0].1.iter().all(|l| l == "writerNotLocked"), "{v:?}");
}

/// `copied_value`: the copy rests on the venue the deed holds shared (the store's hold of the
/// record it read, which the design claims) and on the store's re-check of it at the commit:
/// either keeps the copied value; with both gone the write reads a fact nothing keeps.
#[test]
fn copied_value_without_the_validation_is_refused() {
    let controls = exported(&copied_value::catalog()).controls;
    let Some(v) = verdicts(&controls) else { return };
    let lacks = |id: &str| v.iter().find(|(x, _)| x == id).unwrap_or_else(|| panic!("the control {id:?}: {v:?}")).1.clone();
    assert_eq!(lacks("take_venue: without its validation"), Vec::<String>::new(), "{v:?}");
    assert_eq!(lacks("take_venue: without its locks"), Vec::<String>::new(), "{v:?}");
    assert_eq!(lacks("take_venue: without its locks and its validation"), ["readsFact".to_string()], "{v:?}");
}

/// One generated control of the catalog (`controls.miq`), by its name: its lacks.
fn control(cat: &Catalog, name: &str) -> Option<Vec<String>> {
    let v = verdicts(&exported(cat).controls)?;
    Some(v.iter().find(|(id, _)| id == name).unwrap_or_else(|| panic!("the control {name:?}: {v:?}")).1.clone())
}

/// `copied_value`, the tolerated copies: `hold_price` (the venue by key) and `hold_by_name` (the
/// venue found by a selection) pass beside `set_price` because the order's `amount` is a declared
/// written field. With the declaration gone, each is refused at its write.
#[test]
fn copied_value_without_the_declared_written_field_is_refused() {
    let e = exported(&copied_value::catalog());
    for end in ["[r0.2])", "field=2)])"] {
        let decl = line(&e.whole, end);
        assert!(decl.trim_start().starts_with("writtenDecl("), "{decl}");
        refused(&e.whole, &decl, "", "readsFact");
    }
}

/// `copied_value`, the tolerated copy in a deed that holds a lock: `hold_locked` passes with no
/// windows declared because the order's `amount` is a declared written field. With the declaration
/// gone, the insert reads a venue no lock keeps and is refused.
#[test]
fn copied_value_locked_without_the_declared_written_field_is_refused() {
    let e = exported(&copied_value::catalog());
    let decl = line(&e.whole, "[r1.2])");
    assert!(decl.trim_start().starts_with("writtenDecl("), "{decl}");
    refused(&e.whole, &decl, "", "readNotLocked");
}

/// `list_compare_delete`: the store takes no lock on a notice by its key (no deed holds one), so
/// `mark_notice`'s read of the notice it marks rests on the store's re-check of it at the commit,
/// and the delete owes it no lock; without that re-check the delete could remove the notice whose
/// mark the request is changing.
#[test]
fn list_compare_delete_without_the_deletes_writer_lock_is_refused() {
    let e = exported(&list_compare_delete::catalog());
    // the delete is one write whose condition is "a line's key and mark", for the list and the loop
    assert_eq!(e.whole.matches("inTuple([(s0.0, 0), (s0.1, 1)]").count(), 1, "one shared write:\n{}", e.whole);
    assert!(!e.whole.contains("perItem"), "the delete lists no lock of its own");
    assert!(!e.whole.contains("selected(") && !e.whole.contains("lock a0"), "no deed claims a lock the store does not take:\n{}", e.whole);
    let check = "protections: deedProtections(optimistic=[\n     readSetValidation()\n   ])";
    refused(&e.whole, check, "protections: deedProtections()", "recordsLeave");
}

/// `name_per_owner`: `replace_label` sets a label by key, so it takes the owner's group as writers
/// do; without that share the lock `add_label` holds on the owner's labels excludes nobody. Without
/// every lock and its validation, its name check reads a fact nothing keeps.
#[test]
fn name_per_owner_without_the_writers_share_of_the_group_is_refused() {
    let cat = name_per_owner::catalog();
    let Some(lacks) = control(&cat, "replace_label: without its shared lock") else { return };
    // in the whole design, neither `add_label`'s lock nor `replace_label`'s own lock 0 excludes it
    assert_eq!(lacks, ["writerNotLocked", "writerNotLocked"]);
    let lacks = control(&cat, "replace_label: without its locks and its validation").unwrap();
    assert!(lacks.contains(&"readsFact".to_string()), "{lacks:?}");
    // `replace_label` and `delete_label` both hold the explicit group lock and the same `groupOf`
    // share (hoisted into one shared `%hash: DeedProtections` binding when identical).
    let e = exported(&cat);
    let shared_group_of = e
        .whole
        .split("\n%")
        .skip(1)
        .find(|b| b.contains(": DeedProtections =") && b.contains("groupOf("))
        .and_then(|b| b.split_once(':').map(|(h, _)| format!("%{h}")));
    let count = match shared_group_of {
        Some(ref h) => e.whole.matches(&format!("protections: {h}")).count(),
        None => e.whole.matches("groupOf(").count(),
    };
    assert_eq!(count, 2, "one share for `replace_label`, one for `delete_label`:\n{}", e.whole);
}

/// `insert_from_selection`: the count copied into every receipt is read under the deed's shared
/// lock on the schedule and re-checked at the commit; with both gone the read is held by nothing.
#[test]
fn insert_from_selection_without_the_lock_and_the_validation_is_refused() {
    let Some(lacks) = control(&insert_from_selection::catalog(), "open_schedule: without its shared lock and its validation") else { return };
    assert_eq!(lacks, ["readNotLocked"]);
}

// ---------------------------------------------------------------- Postgres

const KEY: i64 = 4_242_424_243;
/// The connections waiting for a lock: an advisory name (the test's key, a group's or a kind's
/// name) or a row another transaction holds.
const WAITING: &str = "SELECT count(DISTINCT pid) FROM pg_locks WHERE NOT granted";

/// `first` reads and decides, then waits after statement `at` of its commit (0: before the first;
/// `usize::MAX`: after the last, its locks held) while `second` runs. With `blocked`, `second`
/// must be seen waiting on a lock before `first` is let go. Answers both.
async fn held<A: 'static, B: 'static, FA, FB>(url: &str, at: usize, blocked: bool, first: impl FnOnce(Conn) -> FA + 'static, second: impl FnOnce(Conn) -> FB + 'static) -> (A, B)
where
    FA: Future<Output = A> + 'static,
    FB: Future<Output = B> + 'static,
{
    let (mut a, b) = (Conn::connect(url, Duration::ZERO).await, Conn::connect(url, Duration::ZERO).await);
    let (test, driver) = tokio_postgres::connect(url, tokio_postgres::NoTls).await.expect("connect");
    tokio::spawn(driver);
    test.execute("SELECT pg_advisory_lock($1)", &[&KEY]).await.expect("the test holds the key");
    a.pause = Some((at, KEY));
    let first = tokio::task::spawn_local(first(a));
    let waiting = |n: i64| {
        let test = &test;
        async move {
            while test.query_one(WAITING, &[]).await.expect("pg_locks").get::<_, i64>(0) < n {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        }
    };
    // T1: the first request has decided and waits in its commit
    tokio::time::timeout(Duration::from_secs(10), waiting(1)).await.expect("the first request never reached its commit");
    // T2: the second request runs
    let second = tokio::task::spawn_local(second(b));
    if blocked {
        tokio::time::timeout(Duration::from_secs(10), waiting(2)).await.expect("the second request did not wait for the first's lock");
        assert!(!second.is_finished(), "the second request committed under the first's lock");
    } else {
        tokio::time::timeout(Duration::from_secs(10), async { while !second.is_finished() { tokio::time::sleep(Duration::from_millis(2)).await } }).await.expect("the second request never finished");
    }
    // T3: the first request commits
    test.execute("SELECT pg_advisory_unlock($1)", &[&KEY]).await.expect("the test lets the key go");
    (first.await.expect("the first request panicked"), second.await.expect("the second request panicked"))
}

fn count(rt: &tokio::runtime::Runtime, url: &str, sql: &str) -> i64 {
    rt.block_on(async {
        let (db, conn) = tokio_postgres::connect(url, tokio_postgres::NoTls).await.expect("connect");
        tokio::spawn(conn);
        db.query_one(sql, &[]).await.expect("the query").get(0)
    })
}

/// A request's outcome; a fault (`None`) fails the test with its cause.
macro_rules! run {
    ($d:ty, $cx:expr, $conn:expr, $req:expr, $s:expr) => {{
        let (stats, out): (_, Option<Result<Out<()>, _>>) = execute::<$d>(&$cx, &mut $conn, &Req::new($req), $s).await;
        out.map(|r| r.map(|o| o.plain())).unwrap_or_else(|| panic!("{}: a fault, not an answer: {:?}", stringify!($d), stats.fault))
    }};
}

fn cx(cat: &Catalog) -> Arc<Cx> {
    Arc::new(mithaq_pg::context(cat, mithaq_pg::deployment(TABLES, &[])))
}

#[test]
fn the_forced_orders_keep_each_invariant_on_postgres() {
    if std::process::Command::new("initdb").arg("--version").output().is_err() {
        eprintln!("skipped: initdb is not on PATH");
        return;
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/features-locks-pg");
    std::fs::create_dir_all(&root).unwrap();
    let pg = Pg::start(&root.canonicalize().unwrap(), 55447, false);
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let on = |db: &str, seed: &str| {
        pg.fresh_db(db, &format!("{SCHEMA}\n{seed}"));
        pg.url(db)
    };
    let (p, u) = (Strategy::Planned, Strategy::Unprotected);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // one_marked: two requests mark two rooms at once; one of them is refused
        for s in [p, u] {
            let url = on("marked", &format!("INSERT INTO rooms VALUES ('{}', true, false), ('{}', true, false);", id(1), id(2)));
            let c = cx(&one_marked::catalog());
            let pick = |n: u128| one_marked::PickRoom { room: one_marked::RoomId(id(n)) };
            let (c1, c2) = (c.clone(), c.clone());
            let (a, b) = tokio::task::LocalSet::new().block_on(&rt, held(&url, 0, false, move |mut k| async move { run!(one_marked::pick_room, c1, k, pick(1), s) }, move |mut k| async move { run!(one_marked::pick_room, c2, k, pick(2), s) }));
            let marked = count(&rt, &url, "SELECT count(*) FROM rooms WHERE marked");
            match s {
                Strategy::Planned => assert_eq!((a, b, marked), (Err(one_marked::Refuse::Taken), Ok(()), 1), "planned: the held request must see the other room marked"),
                _ => assert_eq!((a, b, marked), (Ok(()), Ok(()), 2), "unprotected: the order must break M1"),
            }
            // switching the marked room off clears its mark
            let off = one_marked::MoveRoom { room: one_marked::RoomId(id(if s == p { 2 } else { 1 })), active: false };
            let c3 = c.clone();
            tokio::task::LocalSet::new().block_on(&rt, async move {
                let mut k = Conn::connect(&url, Duration::ZERO).await;
                assert_eq!(run!(one_marked::move_room, c3, k, off, s), Ok(()));
            });
            assert_eq!(count(&rt, &pg.url("marked"), "SELECT count(*) FROM rooms WHERE marked"), marked - 1, "{s:?}");
        }

        // unique_name: two members take one name at once; the second to commit answers `Taken`.
        // The table has no unique constraint: what keeps U1 is the deed's lock on the name.
        for s in [p, u] {
            let url = on("names", &format!("INSERT INTO members VALUES ('{}', NULL), ('{}', NULL);", id(1), id(2)));
            let c = cx(&unique_name::catalog());
            let take = |n: u128| unique_name::TakeName { member: unique_name::MemberId(id(n)), name: "bob".into() };
            let (c1, c2) = (c.clone(), c.clone());
            let (a, b) = tokio::task::LocalSet::new().block_on(&rt, held(&url, 0, false, move |mut k| async move { run!(unique_name::take_name, c1, k, take(1), s) }, move |mut k| async move { run!(unique_name::take_name, c2, k, take(2), s) }));
            let holders = count(&rt, &url, "SELECT count(*) FROM members WHERE name = 'bob'");
            match s {
                Strategy::Planned => assert_eq!((a, b, holders), (Err(unique_name::Refuse::Taken), Ok(()), 1), "planned: the held request must see the name taken"),
                _ => assert_eq!((a, b, holders), (Ok(()), Ok(()), 2), "unprotected: the order must break U1"),
            }
        }

        // whole_lock, order 1: the raise reads guest 1 at count 3 and is held before its commit;
        // `move_guest` makes it 4; the entry then holds 4, the count at the raise's commit
        let guests = format!("INSERT INTO guests VALUES ('{}', 'x', 3), ('{}', 'x', 5);", id(1), id(2));
        let entry = "SELECT e.count FROM entries e WHERE e.guest = '00000000-0000-0000-0000-000000000001'";
        for s in [p, u] {
            let url = on("raise", &guests);
            let c = cx(&whole_lock::catalog());
            let (c1, c2) = (c.clone(), c.clone());
            let raise = move |mut k: Conn| async move { run!(whole_lock::raise, c1, k, whole_lock::Raise { code: "x".into() }, s) };
            let mv = move |mut k: Conn| async move { run!(whole_lock::move_guest, c2, k, whole_lock::MoveGuest { guest: whole_lock::Id(id(1)), count: 4 }, s) };
            let (a, b) = tokio::task::LocalSet::new().block_on(&rt, held(&url, 0, false, raise, mv));
            assert_eq!((a, b), (Ok(()), Ok(())), "{s:?}");
            assert_eq!((count(&rt, &url, "SELECT count(*) FROM entries"), count(&rt, &url, entry)), (2, if s == p { 4 } else { 3 }), "{s:?}: W1 holds under planned and breaks unprotected");
        }
        // whole_lock, order 2: the raise is held inside its commit, its lock on every guest taken;
        // `move_guest` waits for it (seen waiting in `pg_locks`), then commits after it
        {
            let url = on("raise", &guests);
            let c = cx(&whole_lock::catalog());
            let (c1, c2) = (c.clone(), c.clone());
            let raise = move |mut k: Conn| async move { run!(whole_lock::raise, c1, k, whole_lock::Raise { code: "x".into() }, p) };
            let mv = move |mut k: Conn| async move { run!(whole_lock::move_guest, c2, k, whole_lock::MoveGuest { guest: whole_lock::Id(id(1)), count: 4 }, p) };
            let (a, b) = tokio::task::LocalSet::new().block_on(&rt, held(&url, usize::MAX, true, raise, mv));
            assert_eq!((a, b), (Ok(()), Ok(())));
            assert_eq!((count(&rt, &url, entry), count(&rt, &url, "SELECT count FROM guests WHERE id = '00000000-0000-0000-0000-000000000001'")), (3, 4), "the raise committed first, at count 3; the writer after it");
        }

        // count_own_writes: lines 2, 5 and 7 with limit 4 store three seats, two of them high; a
        // second request of the same course, held before its commit while another stores a high
        // seat, counts that seat
        for s in [p, u] {
            let url = on("lines", &format!("INSERT INTO courses VALUES ('{}', NULL);", id(9)));
            let c = cx(&count_own_writes::catalog());
            let take = |lines: &[(u128, i64)]| count_own_writes::TakeLines { course: count_own_writes::CourseId(id(9)), lines: lines.iter().map(|(n, x)| count_own_writes::Line { seat: count_own_writes::SeatId(id(*n)), number: *x }).collect(), limit: 4 };
            let (first, c0) = (take(&[(1, 2), (2, 5), (3, 7)]), c.clone());
            let url0 = url.clone();
            tokio::task::LocalSet::new().block_on(&rt, async move {
                let mut k = Conn::connect(&url0, Duration::ZERO).await;
                assert_eq!(run!(count_own_writes::take_lines, c0, k, first, s), Ok(()));
            });
            assert_eq!((count(&rt, &url, "SELECT count(*) FROM seats"), count(&rt, &url, "SELECT count(*) FROM seats WHERE high"), count(&rt, &url, "SELECT count(*) FROM seats WHERE high IS FALSE")), (3, 2, 1), "{s:?}");
            let (c1, c2, r1, r2) = (c.clone(), c.clone(), take(&[(4, 1)]), take(&[(5, 8)]));
            let (a, b) = tokio::task::LocalSet::new().block_on(&rt, held(&url, 0, false, move |mut k| async move { run!(count_own_writes::take_lines, c1, k, r1, s) }, move |mut k| async move { run!(count_own_writes::take_lines, c2, k, r2, s) }));
            assert_eq!((a, b), (Ok(()), Ok(())), "{s:?}");
            // the last to commit read the high seats 2, 3 and (planned) 5
            assert_eq!(count(&rt, &url, "SELECT count FROM courses"), if s == p { 3 } else { 2 }, "{s:?}: C1 holds under planned and breaks unprotected");
        }

        // count_own_writes, in the store: `take_lines` of course 9 is held inside its commit, its
        // lock on the course's seats taken. A seat added to course 9 waits for it (seen waiting in
        // `pg_locks`); a seat added to course 8 does not
        for (course, waits) in [(9, true), (8, false)] {
            let url = on("lines", &format!("INSERT INTO courses VALUES ('{}', NULL), ('{}', NULL);", id(9), id(8)));
            let c = cx(&count_own_writes::catalog());
            let (c1, c2) = (c.clone(), c.clone());
            let take = count_own_writes::TakeLines { course: count_own_writes::CourseId(id(9)), lines: vec![count_own_writes::Line { seat: count_own_writes::SeatId(id(1)), number: 5 }], limit: 4 };
            let add = count_own_writes::AddSeat { seat: count_own_writes::SeatId(id(2)), course: count_own_writes::CourseId(id(course)), number: 9, high: true };
            let (a, b) = tokio::task::LocalSet::new().block_on(&rt, held(&url, usize::MAX, waits, move |mut k| async move { run!(count_own_writes::take_lines, c1, k, take, p) }, move |mut k| async move { run!(count_own_writes::add_seat, c2, k, add, p) }));
            assert_eq!((a, b), (Ok(()), Ok(())), "course {course}");
            // the request counted the high seats it read: none, the added one came after it or elsewhere
            assert_eq!((count(&rt, &url, "SELECT count(*) FROM seats"), count(&rt, &url, "SELECT count FROM courses WHERE count IS NOT NULL")), (2, 0), "course {course}");
        }

        // copied_value: the order is held before its commit while the price moves from 10 to 12
        for s in [p, u] {
            let url = on("price", &format!("INSERT INTO venues VALUES ('{}', 'a', 10);", id(1)));
            let c = cx(&copied_value::catalog());
            let (c1, c2) = (c.clone(), c.clone());
            let take = move |mut k: Conn| async move { run!(copied_value::take_venue, c1, k, copied_value::TakeVenue { id: copied_value::OrderId(id(7)), venue: copied_value::VenueId(id(1)) }, s) };
            let set = move |mut k: Conn| async move { run!(copied_value::set_price, c2, k, copied_value::SetPrice { venue: copied_value::VenueId(id(1)), price: 12 }, s) };
            let (a, b) = tokio::task::LocalSet::new().block_on(&rt, held(&url, 0, false, take, set));
            assert_eq!((a, b), (Ok(()), Ok(())), "{s:?}");
            assert_eq!(count(&rt, &url, "SELECT amount FROM orders"), if s == p { 1200 } else { 1000 }, "{s:?}: V1 holds under planned and breaks unprotected");
        }

        // copied_value, the tolerated copies: the order is held before its commit while the price
        // moves from 10 to 12, and keeps the price it read (1000), as its deed declares. Nothing
        // is re-checked, so the two strategies agree
        for s in [p, u] {
            for by_name in [false, true] {
                let url = on("price", &format!("INSERT INTO venues VALUES ('{}', 'a', 10);", id(1)));
                let c = cx(&copied_value::catalog());
                let (c1, c2) = (c.clone(), c.clone());
                let hold = move |mut k: Conn| async move {
                    if by_name {
                        run!(copied_value::hold_by_name, c1, k, copied_value::HoldByName { id: copied_value::OrderId(id(7)), name: "a".into() }, s)
                    } else {
                        run!(copied_value::hold_price, c1, k, copied_value::HoldPrice { id: copied_value::OrderId(id(7)), venue: copied_value::VenueId(id(1)) }, s)
                    }
                };
                let set = move |mut k: Conn| async move { run!(copied_value::set_price, c2, k, copied_value::SetPrice { venue: copied_value::VenueId(id(1)), price: 12 }, s) };
                let (a, b) = tokio::task::LocalSet::new().block_on(&rt, held(&url, 0, false, hold, set));
                assert_eq!((a, b), (Ok(()), Ok(())), "{s:?}, by name: {by_name}");
                assert_eq!((count(&rt, &url, "SELECT amount FROM orders"), count(&rt, &url, "SELECT price FROM venues")), (1000, 12), "{s:?}, by name: {by_name}: the order keeps the price it read");
            }
        }

        // copied_value, the tolerated copy under a lock. T1: `hold_locked` reads customer 2 (0
        // orders) and venue 1 (price 10) and is held before its commit; T2: the price moves to 12;
        // T3: it commits. The order keeps the price it read (1000), as its deed declares, under
        // both strategies: the venue is not re-checked
        let held_seed = format!("INSERT INTO venues VALUES ('{}', 'a', 10); INSERT INTO customers VALUES ('{}', 0);", id(1), id(2));
        let hold = |order: u128| copied_value::HoldLocked { id: copied_value::OrderId(id(order)), customer: copied_value::CustomerId(id(2)), venue: copied_value::VenueId(id(1)) };
        for s in [p, u] {
            let url = on("held", &held_seed);
            let c = cx(&copied_value::catalog());
            let (c1, c2) = (c.clone(), c.clone());
            let first = move |mut k: Conn| async move { run!(copied_value::hold_locked, c1, k, hold(7), s) };
            let set = move |mut k: Conn| async move { run!(copied_value::set_price, c2, k, copied_value::SetPrice { venue: copied_value::VenueId(id(1)), price: 12 }, s) };
            let (a, b) = tokio::task::LocalSet::new().block_on(&rt, held(&url, 0, false, first, set));
            assert_eq!((a, b), (Ok(()), Ok(())), "{s:?}");
            assert_eq!((count(&rt, &url, "SELECT amount FROM orders"), count(&rt, &url, "SELECT price FROM venues"), count(&rt, &url, "SELECT orders FROM customers")), (1000, 12, 1), "{s:?}: the order keeps the price it read");
        }
        // the customer's count is not tolerated. T1: the first `hold_locked` reads 0 orders and is
        // held before its commit; T2: a second one of the same customer commits (1 order); T3: the
        // first takes the customer's lock, finds the count moved and decides again: 2 orders.
        // Unprotected, it writes the 1 it computed: V2 breaks. Both orders hold 1000
        for s in [p, u] {
            let url = on("held", &held_seed);
            let c = cx(&copied_value::catalog());
            let (c1, c2) = (c.clone(), c.clone());
            let first = move |mut k: Conn| async move { run!(copied_value::hold_locked, c1, k, hold(7), s) };
            let second = move |mut k: Conn| async move { run!(copied_value::hold_locked, c2, k, hold(8), s) };
            let (a, b) = tokio::task::LocalSet::new().block_on(&rt, held(&url, 0, false, first, second));
            assert_eq!((a, b), (Ok(()), Ok(())), "{s:?}");
            assert_eq!((count(&rt, &url, "SELECT count(*) FROM orders WHERE amount = 1000"), count(&rt, &url, "SELECT orders FROM customers")), (2, if s == p { 2 } else { 1 }), "{s:?}: V2 holds under planned and breaks unprotected");
        }
        // and the lock is held to the commit: the first `hold_locked` has landed and holds the
        // customer; the second of the same customer waits for it, then counts after it
        {
            let url = on("held", &held_seed);
            let c = cx(&copied_value::catalog());
            let (c1, c2) = (c.clone(), c.clone());
            let first = move |mut k: Conn| async move { run!(copied_value::hold_locked, c1, k, hold(7), p) };
            let second = move |mut k: Conn| async move { run!(copied_value::hold_locked, c2, k, hold(8), p) };
            let (a, b) = tokio::task::LocalSet::new().block_on(&rt, held(&url, usize::MAX, true, first, second));
            assert_eq!((a, b), (Ok(()), Ok(())));
            assert_eq!((count(&rt, &url, "SELECT count(*) FROM orders WHERE amount = 1000"), count(&rt, &url, "SELECT orders FROM customers")), (2, 2), "the second request counts after the first");
        }

        // list_compare_delete: notices 1 (mark 5) and 2 (mark 7) are listed; the round is held
        // before its commit while notice 2 is marked 9; the round then deletes notice 1 and leaves
        // notice 2. The comparison is the delete's own condition, evaluated by the store on the row
        // at the commit, so L1 holds under both strategies, for the list form and the loop form
        for s in [p, u] {
            for in_loop in [false, true] {
                let url = on("notices", &format!("INSERT INTO notices VALUES ('{}', 5), ('{}', 7);", id(1), id(2)));
                let c = cx(&list_compare_delete::catalog());
                let (c1, c2) = (c.clone(), c.clone());
                let lines = || vec![list_compare_delete::Line { notice: list_compare_delete::NoticeId(id(1)), mark: 5 }, list_compare_delete::Line { notice: list_compare_delete::NoticeId(id(2)), mark: 7 }];
                let clear = move |mut k: Conn| async move {
                    if in_loop {
                        run!(list_compare_delete::clear_in_loop, c1, k, list_compare_delete::ClearInLoop { lines: lines() }, s)
                    } else {
                        run!(list_compare_delete::clear_lines, c1, k, list_compare_delete::ClearLines { lines: lines() }, s)
                    }
                };
                let mark = move |mut k: Conn| async move { run!(list_compare_delete::mark_notice, c2, k, list_compare_delete::MarkNotice { notice: list_compare_delete::NoticeId(id(2)), mark: 9 }, s) };
                let (a, b) = tokio::task::LocalSet::new().block_on(&rt, held(&url, 0, false, clear, mark));
                assert_eq!((a, b), (Ok(()), Ok(())), "{s:?}, loop: {in_loop}");
                let left = format!("SELECT count(*) FROM notices WHERE id = '{}' AND mark = 9", id(2));
                assert_eq!((count(&rt, &url, "SELECT count(*) FROM notices"), count(&rt, &url, &left)), (1, 1), "{s:?}, loop: {in_loop}: notice 1 is deleted, notice 2 stays with its new mark");
            }
        }

        // name_per_owner: account 9 has label 1, "a". `add_label` of "b" reads "b" free and is held
        // before its commit; `replace_label` of label 1 to "b" commits; the held request then reads
        // "b" taken. The table has no unique constraint: what keeps O1 is the lock on the owner's
        // labels
        let labels = format!("INSERT INTO accounts VALUES ('{}'), ('{}'); INSERT INTO labels VALUES ('{}', '{}', 'a'), ('{}', '{}', 'x');", id(9), id(8), id(1), id(9), id(3), id(8));
        for s in [p, u] {
            let url = on("labels", &labels);
            let c = cx(&name_per_owner::catalog());
            let (c1, c2) = (c.clone(), c.clone());
            let add = move |mut k: Conn| async move { run!(name_per_owner::add_label, c1, k, name_per_owner::AddLabel { owner: name_per_owner::AccountId(id(9)), label: name_per_owner::LabelId(id(2)), name: "b".into() }, s) };
            let replace = move |mut k: Conn| async move { run!(name_per_owner::replace_label, c2, k, name_per_owner::ReplaceLabel { owner: name_per_owner::AccountId(id(9)), label: name_per_owner::LabelId(id(1)), name: "b".into() }, s) };
            let (a, b) = tokio::task::LocalSet::new().block_on(&rt, held(&url, 0, false, add, replace));
            let named = count(&rt, &url, "SELECT count(*) FROM labels WHERE name = 'b'");
            match s {
                Strategy::Planned => assert_eq!((a, b, named), (Err(name_per_owner::Refuse::Taken), Ok(()), 1), "planned: the held request must see the name taken"),
                _ => assert_eq!((a, b, named), (Ok(()), Ok(()), 2), "unprotected: the order must break O1"),
            }
        }
        // name_per_owner, in the store: `add_label` of account 9 is held inside its commit, its
        // lock on the account's labels taken. `delete_label` of a label of account 9 waits for it
        // (seen waiting in `pg_locks`); one of account 8 does not
        for (owner, label, waits) in [(9, 1, true), (8, 3, false)] {
            let url = on("labels", &labels);
            let c = cx(&name_per_owner::catalog());
            let (c1, c2) = (c.clone(), c.clone());
            let add = move |mut k: Conn| async move { run!(name_per_owner::add_label, c1, k, name_per_owner::AddLabel { owner: name_per_owner::AccountId(id(9)), label: name_per_owner::LabelId(id(2)), name: "b".into() }, p) };
            let delete = move |mut k: Conn| async move { run!(name_per_owner::delete_label, c2, k, name_per_owner::DeleteLabel { owner: name_per_owner::AccountId(id(owner)), label: name_per_owner::LabelId(id(label)) }, p) };
            let (a, b) = tokio::task::LocalSet::new().block_on(&rt, held(&url, usize::MAX, waits, add, delete));
            assert_eq!((a, b), (Ok(()), Ok(())), "account {owner}");
            assert_eq!(count(&rt, &url, "SELECT count(*) FROM labels"), 2, "account {owner}: one label added, one deleted");
        }

        // insert_from_selection, order 1: `open_schedule` reads count 7 and is held before its
        // commit; `set_count` makes it 9; the receipts then hold 9, the count at the copy's commit
        let slots = format!("INSERT INTO schedules VALUES ('{}', 7); INSERT INTO slots VALUES ('{}', '{}', 1), ('{}', '{}', 2);", id(9), id(1), id(9), id(2), id(9));
        let open = |c: Arc<Cx>, s: Strategy| move |mut k: Conn| async move { run!(insert_from_selection::open_schedule, c, k, insert_from_selection::OpenSchedule { schedule: insert_from_selection::ScheduleId(id(9)) }, s) };
        let set = |c: Arc<Cx>, s: Strategy| move |mut k: Conn| async move { run!(insert_from_selection::set_count, c, k, insert_from_selection::SetCount { schedule: insert_from_selection::ScheduleId(id(9)), count: 9 }, s) };
        for s in [p, u] {
            let url = on("slots", &slots);
            let c = cx(&insert_from_selection::catalog());
            let (a, b) = tokio::task::LocalSet::new().block_on(&rt, held(&url, 0, false, open(c.clone(), s), set(c.clone(), s)));
            assert_eq!((a, b), (Ok(()), Ok(())), "{s:?}");
            assert_eq!((count(&rt, &url, "SELECT count(*) FROM receipts"), count(&rt, &url, "SELECT count(DISTINCT count) FROM receipts"), count(&rt, &url, "SELECT max(count) FROM receipts")), (2, 1, if s == p { 9 } else { 7 }), "{s:?}: S1 holds under planned and breaks unprotected");
        }
        // insert_from_selection, order 2: `open_schedule` is held inside its commit, its shared
        // lock on the schedule taken; `set_count` waits for it, then commits after it
        {
            let url = on("slots", &slots);
            let c = cx(&insert_from_selection::catalog());
            let (a, b) = tokio::task::LocalSet::new().block_on(&rt, held(&url, usize::MAX, true, open(c.clone(), p), set(c.clone(), p)));
            assert_eq!((a, b), (Ok(()), Ok(())));
            assert_eq!((count(&rt, &url, "SELECT max(count) FROM receipts"), count(&rt, &url, "SELECT min(count) FROM receipts"), count(&rt, &url, "SELECT count FROM schedules")), (7, 7, 9), "the copy committed first, at count 7; the edit after it");
        }
    }));
    pg.stop();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}
