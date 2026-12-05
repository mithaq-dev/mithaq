//! The feature case `parent_lock_children`: a lock on the holder's record orders the holder's notes.
//!
//! 1. `add_note`, `replace_note` and `delete_note` pass in the whole design; the export
//!    declares the region (`regions=`), writes a note only where it is the holder's, and takes no
//!    lock on `Note`.
//! 2. Controls, each refused: the exported design with a writer's holder lock taken away or made
//!    shared; and, written as deeds, a writer without the holder's lock, a writer holding it
//!    shared, and a deed that moves a note to another holder (the planner then declares no
//!    region).
//! 3. On Postgres, with `Conn::pause`: `add_note` of "b" decides, then waits before its commit
//!    while `replace_note` of "a" to "b" commits; under `Planned` the held request then reads "b"
//!    taken (one "b"), under `Unprotected` both commit (two). Held inside its commit, the holder's
//!    lock taken, `add_note` makes `replace_note` and `delete_note` of the same holder wait (seen in
//!    `pg_locks`), and not one of another holder; the lock is on the holder's key, so it orders
//!    the notes of a holder with no record too.
//!
//! The checker part is skipped with a note where `mithaq-check` is not built; the Postgres part
//! where `initdb` is not on `PATH`.

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use mithaq::inspect::Catalog;
use mithaq::prelude::*;
use mithaq_features::nullable_lock::api::part_id as id;
use mithaq_features::parent_lock_children::{self as plc, add_note, delete_note, replace_note, AddNote, DeleteNote, HolderId, NoteId, ReplaceNote};
use mithaq_features::{SCHEMA, TABLES};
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
                let lacks = a["refusals"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|r| r["lack"]["name"].as_str().or(r["lack"]["tag"].as_str()).unwrap_or("?").to_string())
                    .collect();
                (a["id"].as_str().unwrap_or("?").to_string(), lacks)
            })
            .collect(),
    )
}

/// The kind number of `name` in an export's `names.txt` section `section`.
fn kind_no(names: &str, section: &str, name: &str) -> String {
    let body = names.split(&format!("# {section}\n")).nth(1).expect("the section").split("\n# ").next().unwrap();
    let l = body.lines().find(|l| l.contains(&format!(" = {name}:"))).unwrap_or_else(|| panic!("{name} in {section}: {body}"));
    l.split(' ').next().unwrap().to_string()
}

const DEEDS: [&str; 3] = ["add_note", "replace_note", "delete_note"];

#[test]
fn the_holders_lock_keeps_the_notes() {
    let e = exported(&plc::catalog());
    // the region is declared, and no deed locks a note
    {
        let text = &e.whole;
        let (holder, note) = (kind_no(&e.names, "whole", "Holder"), kind_no(&e.names, "whole", "Note"));
        let decl = format!(
            "regionDecl {{\n   lockKind: {}\n   lockGranularity: 0\n   targetKind: {}\n   targetKeyField: 1\n",
            &holder[1..],
            &note[1..]
        );
        assert!(text.replace("\n    ", "\n   ").contains(&decl), "the region {decl}:\n{text}");
        assert!(!text.contains(&format!("lock a0 {note} ")), "no lock on a note:\n{text}");
        // a note is set and deleted only where it is the holder's
        assert!(!text.contains(&format!("set {note}[")) && !text.contains(&format!("delete {note}[")), "no write by key alone:\n{text}");
        assert!(text.contains(&format!("where scan {note} where all [s0.0 == in1, s0.1 == in0] delete")), "{text}");
    }
    assert_eq!(e.deeds, DEEDS);
    let Some(whole) = verdicts(&e.whole) else { return };
    assert_eq!(whole, vec![("whole".to_string(), vec![])]);
}

/// The whole design with the one text `from` made `to`: refused with `lack`.
fn refused(text: &str, from: &str, to: &str, lack: &str) {
    assert_eq!(text.matches(from).count(), 1, "{from:?} in:\n{text}");
    let Some(v) = verdicts(&text.replacen(from, to, 1)) else { return };
    assert!(v[0].1.iter().any(|l| l == lack), "expected {lack}: {v:?}");
}

/// The exported design, region declared, with the holder's lock taken from `replace_note` and
/// `delete_note` (one protection list, shared by both), or made shared: `add_note`'s title check
/// is no longer kept.
#[test]
fn the_region_without_the_writers_exclusive_lock_is_refused() {
    let e = exported(&plc::catalog());
    let holder = kind_no(&e.names, "whole", "Holder");
    let lock = format!("  lock a0 {holder} g0 [in0]\n ], optimistic");
    refused(&e.whole, &lock, " ], optimistic", "readNotLocked");
    refused(&e.whole, &lock, &format!("  lock a0 {holder} g0 [in0] shared\n ], optimistic"), "readNotLocked");
}

mod region_controls {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Records;

    #[kind(in = Records, stored_as = "holders")]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Holder {
        #[key]
        pub id: HolderId,
    }

    /// Plain `Note` without `#[owner]`, so the negative-control deeds below can compile without
    /// the owner's lock or while moving `holder` to test the planner's region fallback.
    #[kind(in = Records, stored_as = "notes", ids = fresh)]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Note {
        #[key]
        pub id: NoteId,
        #[reference(to = Holder)]
        pub holder: HolderId,
        pub title: String,
    }

    #[deed]
    pub fn add_note(world: &World<Records>, req: AddNote) -> Result<(), plc::Refuse> {
        let _ = world.hold(Holder::key(req.holder));
        let same = world.get(Note::filter(|n| n.holder == req.holder && n.title == req.title));
        world.ensure(same.is_empty(), plc::Refuse::Taken)?;
        world.insert(Note::new().id(req.note).holder(req.holder).title(req.title));
        Ok(())
    }

    #[deed]
    pub fn replace_note(world: &World<Records>, req: ReplaceNote) -> Result<(), plc::Refuse> {
        let _ = world.hold(Holder::key(req.holder));
        let found = world.get(Note::key(req.note));
        world.ensure(found.as_ref().is_some_and(|n| (n.holder == req.holder).decide()), plc::Refuse::Gone)?;
        let same = world.get(Note::filter(|n| n.holder == req.holder && n.title == req.title && n.id != req.note));
        world.ensure(same.is_empty(), plc::Refuse::Taken)?;
        if let Some(n) = found {
            world.update(n, |n| n.title.set(req.title));
        }
        Ok(())
    }

    #[deed]
    pub fn delete_note(world: &World<Records>, req: DeleteNote) -> Result<(), plc::Refuse> {
        let _ = world.hold(Holder::key(req.holder));
        let found = world.get(Note::key(req.note));
        world.ensure(found.as_ref().is_some_and(|n| (n.holder == req.holder).decide()), plc::Refuse::Gone)?;
        if let Some(n) = found {
            world.delete(n);
        }
        Ok(())
    }

    /// `replace_note` without the holder's lock.
    #[derive(Request)]
    pub struct ReplaceUnlocked {
        pub holder: HolderId,
        pub note: NoteId,
        pub title: String,
    }

    #[deed]
    pub fn replace_unlocked(world: &World<Records>, req: ReplaceUnlocked) -> Result<(), plc::Refuse> {
        let found = world.get(Note::key(req.note));
        world.ensure(found.as_ref().is_some_and(|n| (n.holder == req.holder).decide()), plc::Refuse::Gone)?;
        if let Some(n) = found {
            world.update(n, |n| n.title.set(req.title));
        }
        Ok(())
    }

    /// `delete_note` holding the holder shared.
    #[derive(Request)]
    pub struct DeleteShared {
        pub holder: HolderId,
        pub note: NoteId,
    }

    #[deed]
    pub fn delete_shared(world: &World<Records>, req: DeleteShared) -> Result<(), plc::Refuse> {
        let _ = world.lock_shared(Holder::key(req.holder));
        let found = world.get(Note::key(req.note));
        world.ensure(found.as_ref().is_some_and(|n| (n.holder == req.holder).decide()), plc::Refuse::Gone)?;
        if let Some(n) = found {
            world.delete(n);
        }
        Ok(())
    }

    /// A deed that moves a note to another holder: it writes `Note::holder`.
    #[derive(Request)]
    pub struct MoveNote {
        pub holder: HolderId,
        pub note: NoteId,
        pub to: HolderId,
    }

    #[deed]
    pub fn move_note(world: &World<Records>, req: MoveNote) -> Result<(), plc::Refuse> {
        let _ = world.hold(Holder::key(req.holder));
        let found = world.get(Note::key(req.note));
        world.ensure(found.as_ref().is_some_and(|n| (n.holder == req.holder).decide()), plc::Refuse::Gone)?;
        if let Some(n) = found {
            world.update(n, |n| n.holder.set(req.to));
        }
        Ok(())
    }

    pub fn unlocked_catalog() -> Catalog {
        Catalog::builder()
            .kind::<Holder>()
            .kind::<Note>()
            .deed::<add_note>()
            .deed::<replace_unlocked>()
            .deed::<delete_note>()
            .build()
    }

    pub fn shared_catalog() -> Catalog {
        Catalog::builder()
            .kind::<Holder>()
            .kind::<Note>()
            .deed::<add_note>()
            .deed::<replace_note>()
            .deed::<delete_shared>()
            .build()
    }

    pub fn moved_catalog() -> Catalog {
        Catalog::builder()
            .kind::<Holder>()
            .kind::<Note>()
            .deed::<add_note>()
            .deed::<replace_note>()
            .deed::<delete_note>()
            .deed::<move_note>()
            .build()
    }
}

/// Where one writer of a note holds no lock on the holder, holds it shared, or moves a note to
/// another holder, the planner declares no region and falls back to locks on the notes
/// themselves. A writer that holds nothing on the holder takes its own locks on the notes it
/// writes, and the design passes on those; a shared holder lock or a moved note leaves
/// `replace_note`'s write unordered against the others, refused as before this credit.
#[test]
fn a_writer_outside_the_holders_lock_declares_no_region() {
    for (cat, writer, whole) in [
        (region_controls::unlocked_catalog(), "replace_unlocked", vec![]),
        (region_controls::shared_catalog(), "delete_shared", vec!["writerNotLocked"]),
        (region_controls::moved_catalog(), "move_note", vec!["writerNotLocked"]),
    ] {
        let e = exported(&cat);
        let note = kind_no(&e.names, "whole", "Note");
        assert!(!e.whole.contains("regionDecl"), "{writer}: no region:\n{}", e.whole);
        assert!(e.whole.contains(&format!("lock a0 {note} ")), "{writer}: the notes' own locks:\n{}", e.whole);
        let Some(v) = verdicts(&e.whole) else { return };
        assert_eq!(v, vec![("whole".to_string(), whole.iter().map(|l| l.to_string()).collect::<Vec<_>>())], "{writer}");
    }
}

// ---------------------------------------------------------------- Postgres

const KEY: i64 = 4_242_424_247;
const WAITING: &str = "SELECT count(DISTINCT pid) FROM pg_locks WHERE NOT granted";

/// `first` decides, then waits after statement `at` of its commit (0: before the first;
/// `usize::MAX`: after the last, its locks held) while `second` runs. With `blocked`, `second`
/// must be seen waiting on a lock before `first` is let go.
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
    tokio::time::timeout(Duration::from_secs(10), waiting(1)).await.expect("the first request never reached its commit");
    let second = tokio::task::spawn_local(second(b));
    if blocked {
        tokio::time::timeout(Duration::from_secs(10), waiting(2))
            .await
            .expect("the second request did not wait for the first's lock");
        assert!(!second.is_finished(), "the second request committed under the first's lock");
    } else {
        tokio::time::timeout(Duration::from_secs(10), async {
            while !second.is_finished() {
                tokio::time::sleep(Duration::from_millis(2)).await
            }
        })
        .await
        .expect("the second request never finished");
    }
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

macro_rules! run {
    ($d:ty, $cx:expr, $conn:expr, $req:expr, $s:expr) => {{
        let (stats, out): (_, Option<Result<Out<()>, _>>) = execute::<$d>(&$cx, &mut $conn, &Req::new($req), $s).await;
        out.map(|r| r.map(|o| o.plain())).unwrap_or_else(|| panic!("{}: a fault, not an answer: {:?}", stringify!($d), stats.fault))
    }};
}

#[test]
fn the_holders_lock_orders_the_notes_on_postgres() {
    if std::process::Command::new("initdb").arg("--version").output().is_err() {
        eprintln!("skipped: initdb is not on PATH");
        return;
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/features-parent-lock-pg");
    std::fs::create_dir_all(&root).unwrap();
    let pg = Pg::start(&root.canonicalize().unwrap(), 55449, false);
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    // holder 9 has note 1, "a"; holder 8 has note 3, "x"
    let seed = format!(
        "INSERT INTO holders VALUES ('{}'), ('{}'); INSERT INTO notes VALUES ('{}', '{}', 'a'), ('{}', '{}', 'x');",
        id(9),
        id(8),
        id(1),
        id(9),
        id(3),
        id(8)
    );
    let on = |db: &str| {
        pg.fresh_db(db, &format!("{SCHEMA}\n{seed}"));
        pg.url(db)
    };
    let c = Arc::new(mithaq_pg::context(&plc::catalog(), mithaq_pg::deployment(TABLES, &[])));
    let add_as = |c: Arc<Cx>, holder: u128, note: u128, s: Strategy| {
        move |mut k: Conn| async move {
            run!(
                add_note,
                c,
                k,
                AddNote {
                    holder: HolderId(id(holder)),
                    note: NoteId(id(note)),
                    title: "b".into()
                },
                s
            )
        }
    };
    let add = |c: Arc<Cx>, holder: u128, s: Strategy| add_as(c, holder, 2, s);
    let (p, u) = (Strategy::Planned, Strategy::Unprotected);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // order 1: `add_note` of "b" decides and is held before its commit; `replace_note` of note 1
        // to "b" commits; the held request then reads "b" taken
        for s in [p, u] {
            let url = on("notes");
            let c2 = c.clone();
            let replace = move |mut k: Conn| async move {
                run!(
                    replace_note,
                    c2,
                    k,
                    ReplaceNote {
                        holder: HolderId(id(9)),
                        note: NoteId(id(1)),
                        title: "b".into()
                    },
                    s
                )
            };
            let (a, b) = tokio::task::LocalSet::new().block_on(&rt, held(&url, 0, false, add(c.clone(), 9, s), replace));
            let named = count(&rt, &url, "SELECT count(*) FROM notes WHERE title = 'b'");
            match s {
                Strategy::Planned => assert_eq!((a, b, named), (Err(plc::Refuse::Taken), Ok(()), 1), "planned: the held request must see the title taken"),
                _ => assert_eq!((a, b, named), (Ok(()), Ok(()), 2), "unprotected: the order must break P1"),
            }
        }
        // order 2: `add_note` of holder 9 is held inside its commit, the holder's lock taken;
        // `replace_note` of holder 9 waits and then reads "b" taken; `delete_note` of holder 9 waits;
        // `delete_note` of holder 8 does not
        {
            let url = on("notes");
            let c2 = c.clone();
            let replace = move |mut k: Conn| async move {
                run!(
                    replace_note,
                    c2,
                    k,
                    ReplaceNote {
                        holder: HolderId(id(9)),
                        note: NoteId(id(1)),
                        title: "b".into()
                    },
                    p
                )
            };
            let (a, b) = tokio::task::LocalSet::new().block_on(&rt, held(&url, usize::MAX, true, add(c.clone(), 9, p), replace));
            assert_eq!((a, b), (Ok(()), Err(plc::Refuse::Taken)), "the replace waits for the holder and reads \"b\" taken");
            assert_eq!(count(&rt, &url, "SELECT count(*) FROM notes WHERE title = 'b'"), 1);
        }
        for (holder, note, waits) in [(9, 1, true), (8, 3, false)] {
            let url = on("notes");
            let c2 = c.clone();
            let delete = move |mut k: Conn| async move {
                run!(
                    delete_note,
                    c2,
                    k,
                    DeleteNote {
                        holder: HolderId(id(holder)),
                        note: NoteId(id(note))
                    },
                    p
                )
            };
            let (a, b) = tokio::task::LocalSet::new().block_on(&rt, held(&url, usize::MAX, waits, add(c.clone(), 9, p), delete));
            assert_eq!((a, b), (Ok(()), Ok(())), "holder {holder}");
            assert_eq!(count(&rt, &url, "SELECT count(*) FROM notes"), 2, "holder {holder}: one note added, one deleted");
        }
        // holder 7 has no record: two `add_note` of "b" for it still wait for each other (the
        // holder's key is locked, not only its row), and the second reads "b" taken
        {
            let url = on("notes");
            let (a, b) = tokio::task::LocalSet::new().block_on(&rt, held(&url, usize::MAX, true, add_as(c.clone(), 7, 2, p), add_as(c.clone(), 7, 4, p)));
            assert_eq!((a, b), (Ok(()), Err(plc::Refuse::Taken)), "an absent holder's key orders its notes");
            assert_eq!(count(&rt, &url, &format!("SELECT count(*) FROM notes WHERE holder = '{}'", id(7))), 1);
        }
        // a note of another holder is not deleted through this one
        {
            let url = on("notes");
            let c2 = c.clone();
            let out = rt.block_on(tokio::task::LocalSet::new().run_until(async move {
                let mut k = Conn::connect(&url, Duration::ZERO).await;
                run!(
                    delete_note,
                    c2,
                    k,
                    DeleteNote {
                        holder: HolderId(id(9)),
                        note: NoteId(id(3))
                    },
                    p
                )
            }));
            assert_eq!(out, Err(plc::Refuse::Gone));
        }
    }));
    pg.stop();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}
