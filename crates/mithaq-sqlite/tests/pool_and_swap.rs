//! Tests for `mithaq-sqlite` P1 fixes:
//! 1. Condvar-based pool wakeup under multi-thread contention on an in-memory database (no CPU busy-spin).
//! 2. Multi-row unique-column swaps, 3-way rotations, foreign-key preservation during swaps, and
//!    enforcement of genuine unique conflicts.

use std::collections::BTreeMap;
use std::sync::{Arc, Barrier};

use mithaq::inspect::Value;
use mithaq::prelude::*;
use mithaq_runtime::Fault;
use mithaq_sqlite::SqliteStore as _;

#[store(keeper = sqlite)]
pub struct Directory;

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct MemberId(pub i64);

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct NoteId(pub i64);

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct CounterId(pub i64);

#[derive(Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    NoMember,
    NoCounter,
}

#[kind(in = Directory, stored_as = "members", ids = natural)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    #[key]
    pub id: MemberId,
    #[unique]
    pub email: String,
    pub label: String,
}

#[kind(in = Directory, stored_as = "member_notes", ids = natural)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberNote {
    #[key]
    pub id: NoteId,
    #[reference(to = Member, enforced)]
    pub member_id: MemberId,
    pub body: String,
}

#[kind(in = Directory, stored_as = "counters", ids = natural)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Counter {
    #[key]
    pub id: CounterId,
    pub value: i64,
}

#[derive(Request)]
pub struct SwapEmails {
    pub a: MemberId,
    pub b: MemberId,
}

#[deed]
pub fn swap_emails(world: &World<Directory>, req: SwapEmails) -> Result<(), Refuse> {
    let ma = world.require(Member::key(req.a), Refuse::NoMember)?;
    let mb = world.require(Member::key(req.b), Refuse::NoMember)?;
    let ea = ma.email.clone();
    let eb = mb.email.clone();
    world.update(ma, |m| m.email.set(eb));
    world.update(mb, |m| m.email.set(ea));
    Ok(())
}

#[derive(Request)]
pub struct RotateEmails {
    pub a: MemberId,
    pub b: MemberId,
    pub c: MemberId,
}

#[deed]
pub fn rotate_emails(world: &World<Directory>, req: RotateEmails) -> Result<(), Refuse> {
    let ma = world.require(Member::key(req.a), Refuse::NoMember)?;
    let mb = world.require(Member::key(req.b), Refuse::NoMember)?;
    let mc = world.require(Member::key(req.c), Refuse::NoMember)?;
    let ea = ma.email.clone();
    let eb = mb.email.clone();
    let ec = mc.email.clone();
    world.update(ma, |m| m.email.set(eb));
    world.update(mb, |m| m.email.set(ec));
    world.update(mc, |m| m.email.set(ea));
    Ok(())
}

#[derive(Request)]
pub struct SetEmail {
    pub id: MemberId,
    pub email: String,
}

#[deed]
pub fn set_email(world: &World<Directory>, req: SetEmail) -> Result<(), Refuse> {
    let m = world.require(Member::key(req.id), Refuse::NoMember)?;
    world.update(m, |m| m.email.set(req.email));
    Ok(())
}

#[derive(Request)]
pub struct BumpCounter {
    pub id: CounterId,
}

#[deed]
pub fn bump_counter(world: &World<Directory>, req: BumpCounter) -> Result<(), Refuse> {
    let c = world.require(Counter::key(req.id), Refuse::NoCounter)?;
    world.update(c, |c| c.value += 1);
    Ok(())
}

app! {
    pub Directory {
        kinds: [Member, MemberNote, Counter],
        deeds: [swap_emails, rotate_emails, set_email, bump_counter],
    }
}

fn emails_by_id(app: &mithaq_sqlite::SqliteApp<Directory>) -> BTreeMap<i64, String> {
    app.records::<Member>()
        .unwrap()
        .into_iter()
        .map(|r| {
            let Value::Int(id) = r["id"] else { panic!("int id") };
            let Value::Text(email) = &r["email"] else { panic!("text email") };
            (id, email.clone())
        })
        .collect()
}

#[test]
fn in_memory_pool_condvar_wakeup_under_contention() {
    let app = Directory::sqlite_in_memory().expect("in-memory sqlite");
    app.put(Counter { id: CounterId(1), value: 0 }).unwrap();

    const THREADS: usize = 8;
    const ITERS_PER_THREAD: usize = 25;
    let barrier = Arc::new(Barrier::new(THREADS));

    std::thread::scope(|s| {
        for _ in 0..THREADS {
            let app = app.clone();
            let barrier = barrier.clone();
            s.spawn(move || {
                barrier.wait();
                for _ in 0..ITERS_PER_THREAD {
                    let res = app
                        .run_sync(bump_counter, BumpCounter { id: CounterId(1) })
                        .expect("condvar-parked checkout must succeed without fault");
                    assert_eq!(res, Ok(()));
                }
            });
        }
    });

    let rows = app.records::<Counter>().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["value"], Value::Int((THREADS * ITERS_PER_THREAD) as i64));
}

#[test]
fn unique_column_swap_rotation_and_fk_preservation() {
    let app = Directory::sqlite_in_memory().expect("in-memory sqlite");
    app.put_all([
        Member { id: MemberId(1), email: "alice@example.com".into(), label: "Alice".into() },
        Member { id: MemberId(2), email: "bob@example.com".into(), label: "Bob".into() },
        Member { id: MemberId(3), email: "carol@example.com".into(), label: "Carol".into() },
    ])
    .unwrap();
    // Attach an enforced foreign key referencing Member(1) to verify PRAGMA defer_foreign_keys = ON
    // preserves referencing rows across the delete+reinsert swap inside the transaction.
    app.put(MemberNote { id: NoteId(10), member_id: MemberId(1), body: "vip".into() })
        .unwrap();

    // 1. Two-row unique swap (Alice <-> Bob)
    let res = app
        .run_sync(swap_emails, SwapEmails { a: MemberId(1), b: MemberId(2) })
        .expect("two-row unique swap must succeed");
    assert_eq!(res, Ok(()));
    assert_eq!(
        emails_by_id(&app),
        BTreeMap::from([
            (1, "bob@example.com".into()),
            (2, "alice@example.com".into()),
            (3, "carol@example.com".into()),
        ])
    );
    // Foreign-key child note is still intact!
    assert_eq!(app.records::<MemberNote>().unwrap().len(), 1);

    // 2. Three-row unique rotation (1 <- 2, 2 <- 3, 3 <- 1)
    let res = app
        .run_sync(rotate_emails, RotateEmails { a: MemberId(1), b: MemberId(2), c: MemberId(3) })
        .expect("three-row unique rotation must succeed");
    assert_eq!(res, Ok(()));
    assert_eq!(
        emails_by_id(&app),
        BTreeMap::from([
            (1, "alice@example.com".into()),
            (2, "carol@example.com".into()),
            (3, "bob@example.com".into()),
        ])
    );

    // 3. Genuine conflict against an untouched row still fails with UNIQUE constraint violation
    let err = app
        .run_sync(set_email, SetEmail { id: MemberId(1), email: "bob@example.com".into() })
        .expect_err("duplicate unique email must still fail");
    assert!(
        matches!(&err, Fault::Runtime(msg) if msg.contains("UNIQUE")),
        "expected UNIQUE constraint error, got: {err:?}"
    );
    // And state rolled back cleanly!
    assert_eq!(
        emails_by_id(&app),
        BTreeMap::from([
            (1, "alice@example.com".into()),
            (2, "carol@example.com".into()),
            (3, "bob@example.com".into()),
        ])
    );
}

#[test]
fn single_row_unique_update_preserves_cascade_children_unmapped_columns_and_rowid() {
    let dir = std::env::temp_dir().join(format!(
        "mithaq-sqlite-safe-unique-{}.db",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&dir);

    // Pre-create the SQLite schema with an extra unmapped column (`legacy_tag`) on `members` and
    // an `ON DELETE CASCADE` child table (`member_badges`) referencing `members(id)`.
    {
        let raw = rusqlite::Connection::open(&dir).expect("open raw sqlite");
        raw.execute_batch(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE members (
                 id INTEGER PRIMARY KEY,
                 email TEXT NOT NULL UNIQUE,
                 label TEXT NOT NULL,
                 legacy_tag TEXT NOT NULL DEFAULT 'keep-me'
             );
             CREATE TABLE member_badges (
                 badge_id INTEGER PRIMARY KEY,
                 member_id INTEGER NOT NULL REFERENCES members(id) ON DELETE CASCADE,
                 title TEXT NOT NULL
             );
             CREATE TABLE member_notes (
                 id INTEGER PRIMARY KEY,
                 member_id INTEGER NOT NULL REFERENCES members(id),
                 body TEXT NOT NULL
             );
             CREATE TABLE counters (
                 id INTEGER PRIMARY KEY,
                 value INTEGER NOT NULL
             );
             INSERT INTO members (id, email, label, legacy_tag)
               VALUES (1, 'alice@example.com', 'Alice', 'custom-unmapped-tag'),
                      (2, 'bob@example.com', 'Bob', 'bob-tag');
             INSERT INTO member_badges (badge_id, member_id, title)
               VALUES (100, 1, 'founder'), (101, 1, 'reviewer');",
        )
        .expect("seed pre-existing schema");
    }

    let app = Directory::sqlite(&dir).expect("open sqlite app on pre-existing db");

    // 1. Update the UNIQUE `email` column on Member(1) to a fresh value: must run in-place
    //    `UPDATE`, preserving both ON DELETE CASCADE child rows and the unmapped `legacy_tag`!
    let res = app
        .run_sync(
            set_email,
            SetEmail {
                id: MemberId(1),
                email: "alice.new@example.com".into(),
            },
        )
        .expect("single-row unique update must succeed");
    assert_eq!(res, Ok(()));

    {
        let raw = rusqlite::Connection::open(&dir).expect("reopen raw sqlite");
        let (email, legacy_tag): (String, String) = raw
            .query_row(
                "SELECT email, legacy_tag FROM members WHERE id = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .expect("query updated member");
        assert_eq!(email, "alice.new@example.com");
        assert_eq!(
            legacy_tag, "custom-unmapped-tag",
            "in-place UPDATE must preserve unmapped columns on pre-existing DBs"
        );
        let badge_count: i64 = raw
            .query_row(
                "SELECT count(*) FROM member_badges WHERE member_id = 1",
                [],
                |r| r.get(0),
            )
            .expect("count cascade children");
        assert_eq!(
            badge_count, 2,
            "in-place UPDATE must NOT trigger ON DELETE CASCADE on child rows"
        );
    }

    // 2. Two-row unique swap still works on the same database!
    let res = app
        .run_sync(
            swap_emails,
            SwapEmails {
                a: MemberId(1),
                b: MemberId(2),
            },
        )
        .expect("two-row unique swap must still succeed");
    assert_eq!(res, Ok(()));
    assert_eq!(
        emails_by_id(&app),
        BTreeMap::from([
            (1, "bob@example.com".into()),
            (2, "alice.new@example.com".into()),
        ])
    );

    let _ = std::fs::remove_file(&dir);
}
