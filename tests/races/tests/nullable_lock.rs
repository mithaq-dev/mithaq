//! The feature case `nullable_lock` (`tests/features`) under concurrency: `delete_part` takes the
//! lock on its part's parent through a reference that may be absent. So do `cancel_part` and
//! `release_part`, the same command with a precondition; every delete below runs as each of the
//! three.
//!
//! Forced orders (see the crate documentation): one request is held just before its commit while
//! another runs whole. Each pair runs for a part that names parent 7 and for a part that names
//! none. Then four workers run twelve rounds at once. After every run the case's two invariants
//! hold: a parent's count is within its cap (N1) and is the number of parts naming it (N2).
//!
//! Needs `initdb`, `pg_ctl` and `psql` on `PATH`; skipped with a note when `initdb` is missing.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Barrier};
use std::time::Duration;

use mithaq_features::nullable_lock::api::{add_part, set_cap, Answer, Delete};
use mithaq_features::nullable_lock::{catalog, Refuse, INVARIANTS};
use mithaq_features::{SCHEMA, TABLES};
use mithaq_races::{cluster, count, forced, Conn, Cx, Pg, Strategy};

/// Part 1 names parent 7 (cap 2, count 1); part 2 names no parent.
const SEED: &str = "
INSERT INTO parents VALUES (7, 2, 1);
INSERT INTO parts VALUES ('00000000-0000-0000-0000-000000000001', 7), ('00000000-0000-0000-0000-000000000002', NULL);
";

/// One request of the case.
#[derive(Clone, Copy, Debug)]
enum Ask {
    Add(u128, Option<i64>),
    Delete(Delete, u128),
    SetCap(i64, i64),
}

impl Ask {
    fn deed(self) -> &'static str {
        match self {
            Ask::Add(..) => "add_part",
            Ask::Delete(d, _) => d.deed(),
            Ask::SetCap(..) => "set_cap",
        }
    }

    async fn run(self, cx: &Cx, conn: &mut Conn, s: Strategy) -> Answer {
        match self {
            Ask::Add(part, parent) => add_part(cx, conn, s, part, parent).await,
            Ask::Delete(d, part) => d.run(cx, conn, s, part).await,
            Ask::SetCap(parent, cap) => set_cap(cx, conn, s, parent, cap).await,
        }
    }
}

type Out = Option<Result<(), Refuse>>;

/// `first` is held before its commit while `second` runs whole. Answers both outcomes; a fault
/// (`None`) fails the test with its cause.
fn race(pg: &Pg, db: &str, cx: &Arc<Cx>, s: Strategy, first: Ask, second: Ask) -> (Out, Out) {
    pg.fresh_db(db, &format!("{SCHEMA}\n{SEED}"));
    let (cx1, cx2) = (cx.clone(), cx.clone());
    let ((s1, a), (s2, b)) = forced(
        &pg.url(db),
        first.deed(),
        move |mut c| async move { first.run(&cx1, &mut c, s).await },
        move |mut c| async move { second.run(&cx2, &mut c, s).await },
    );
    assert!(a.is_some() && b.is_some(), "{s:?} {first:?} / {second:?}: a fault, not an answer: {:?} / {:?}", s1.fault, s2.fault);
    (a, b)
}

/// `set_cap(7, 1)` decides and is held before the first statement of its commit while `add_part(9,
/// parent 7)` runs whole, with `mithaq-pg` alone (the recipe of the porting guide, step 7): the
/// test holds an advisory key, and `Conn::pause` makes the request's commit wait on it.
fn paused(pg: &Pg, db: &str, cx: &Arc<Cx>, s: Strategy) -> (Out, Out) {
    const KEY: i64 = 4_242_424_242;
    pg.fresh_db(db, &format!("{SCHEMA}\n{SEED}"));
    let url = pg.url(db);
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    tokio::task::LocalSet::new().block_on(&rt, async {
        let (mut a, mut b) = (Conn::connect(&url, Duration::ZERO).await, Conn::connect(&url, Duration::ZERO).await);
        let (test, driver) = tokio_postgres::connect(&url, tokio_postgres::NoTls).await.expect("connect");
        tokio::spawn(driver);
        test.execute("SELECT pg_advisory_lock($1)", &[&KEY]).await.expect("the test holds the key");
        // T1: the first request reads and decides; its commit waits on the key
        a.pause = Some((0, KEY));
        let cx1 = cx.clone();
        let first = tokio::task::spawn_local(async move { set_cap(&cx1, &mut a, s, 7, 1).await });
        let waiting = "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted";
        let reached = async {
            while test.query_one(waiting, &[]).await.expect("pg_locks").get::<_, i64>(0) == 0 {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), reached).await.expect("the first request never reached its commit");
        // T2: the second request runs whole
        let second = add_part(cx, &mut b, s, 9, Some(7)).await;
        // T3: the first request commits
        test.execute("SELECT pg_advisory_unlock($1)", &[&KEY]).await.expect("the test lets the key go");
        let first = first.await.expect("the first request panicked");
        assert!(first.1.is_some() && second.1.is_some(), "{s:?}: a fault, not an answer: {:?} / {:?}", first.0.fault, second.0.fault);
        (first.1, second.1)
    })
}

/// Parent 7's `(cap, count)` and the number of parts left.
fn state(pg: &Pg, db: &str) -> (i64, i64, i64) {
    let url = pg.url(db);
    (count(&url, "SELECT cap FROM parents WHERE id = 7"), count(&url, "SELECT count FROM parents WHERE id = 7"), count(&url, "SELECT count(*) FROM parts"))
}

fn broken(pg: &Pg, db: &str) -> Vec<&'static str> {
    INVARIANTS.iter().filter(|(_, sql)| count(&pg.url(db), sql) != 0).map(|(name, _)| *name).collect()
}

#[test]
fn forced_orders_then_four_workers() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/races-pg");
    let Some(pg) = cluster(&root, 55443) else { return };
    let cx = Arc::new(mithaq_pg::context(&catalog(), mithaq_pg::deployment(TABLES, &[])));
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let p = Strategy::Planned;
        let none: Vec<&str> = Vec::new();

        // 1. The order that breaks N1: `set_cap(7, 1)` decides on count 1 and is held; a part is
        //    added under parent 7 (count 2, within the old cap 2); the cap then lands as 1.
        let (lower, add) = (Ask::SetCap(7, 1), Ask::Add(9, Some(7)));
        assert_eq!(race(&pg, "cap", &cx, p, lower, add), (Some(Err(Refuse::CapUnderCount)), Some(Ok(()))), "planned: the held request must see the part added meanwhile");
        assert_eq!((state(&pg, "cap"), broken(&pg, "cap")), ((2, 2, 3), none.clone()));
        assert_eq!(race(&pg, "cap", &cx, Strategy::Unprotected, lower, add), (Some(Ok(())), Some(Ok(()))), "unprotected: both are told yes");
        assert_eq!((state(&pg, "cap"), broken(&pg, "cap")), ((1, 2, 3), vec![INVARIANTS[0].0]), "unprotected: the count is over the cap");

        for d in Delete::ALL {
            // 2. `delete_part` against `set_cap`, a part that names parent 7. Held delete: the cap
            //    request still sees count 1 and is refused; the delete then lowers the count.
            assert_eq!(race(&pg, "with_parent", &cx, p, Ask::Delete(d, 1), Ask::SetCap(7, 0)), (Some(Ok(())), Some(Err(Refuse::CapUnderCount))));
            assert_eq!((state(&pg, "with_parent"), broken(&pg, "with_parent")), ((2, 0, 1), none.clone()), "{d:?}");
            //    Held cap request (decided on count 1): the delete lowers the count to 0 meanwhile; the
            //    cap request is decided again on count 0, which cap 1 still covers.
            assert_eq!(race(&pg, "with_parent", &cx, p, Ask::SetCap(7, 1), Ask::Delete(d, 1)), (Some(Ok(())), Some(Ok(()))));
            assert_eq!((state(&pg, "with_parent"), broken(&pg, "with_parent")), ((1, 0, 1), none.clone()), "{d:?}");

            // 3. The same pairs, a part that names no parent: parent 7 is not touched by the delete.
            assert_eq!(race(&pg, "no_parent", &cx, p, Ask::Delete(d, 2), Ask::SetCap(7, 0)), (Some(Ok(())), Some(Err(Refuse::CapUnderCount))));
            assert_eq!((state(&pg, "no_parent"), broken(&pg, "no_parent")), ((2, 1, 1), none.clone()), "{d:?}");
            assert_eq!(race(&pg, "no_parent", &cx, p, Ask::SetCap(7, 1), Ask::Delete(d, 2)), (Some(Ok(())), Some(Ok(()))));
            assert_eq!((state(&pg, "no_parent"), broken(&pg, "no_parent")), ((1, 1, 1), none.clone()), "{d:?}");

            // 4. One part deleted twice: the held request must find it gone, and the parent's count is
            //    lowered once (N2).
            assert_eq!(race(&pg, "twice", &cx, p, Ask::Delete(d, 1), Ask::Delete(d, 1)), (Some(Err(Refuse::NoPart)), Some(Ok(()))));
            assert_eq!((state(&pg, "twice"), broken(&pg, "twice")), ((2, 0, 1), none.clone()), "{d:?}");
            assert_eq!(race(&pg, "twice", &cx, p, Ask::Delete(d, 2), Ask::Delete(d, 2)), (Some(Err(Refuse::NoPart)), Some(Ok(()))));
            assert_eq!((state(&pg, "twice"), broken(&pg, "twice")), ((2, 1, 1), none.clone()), "{d:?}");
        }

        // 5. Order 1 again, held by the connection's own pause (`Conn::pause`), which is all a
        //    project outside this repository has: the same answers and the same state.
        assert_eq!(paused(&pg, "paused", &cx, p), (Some(Err(Refuse::CapUnderCount)), Some(Ok(()))));
        assert_eq!((state(&pg, "paused"), broken(&pg, "paused")), ((2, 2, 3), none.clone()));
        assert_eq!(paused(&pg, "paused", &cx, Strategy::Unprotected), (Some(Ok(())), Some(Ok(()))));
        assert_eq!((state(&pg, "paused"), broken(&pg, "paused")), ((1, 2, 3), vec![INVARIANTS[0].0]));

        rounds(&pg, &cx);
    }));
    pg.stop();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

const WORKERS: usize = 4;
const ROUNDS: usize = 12;

type Job = for<'a> fn(usize, usize, &'a Cx, &'a mut Conn) -> Pin<Box<dyn Future<Output = Answer> + 'a>>;

/// Round `r`: workers 0 and 1 delete the same part, which names parent 7 (by the round's turn of
/// the three deeds that delete); worker 2 sets parent 7's
/// cap to the count that round leaves; worker 3 deletes a part that names no parent.
fn job<'a>(r: usize, w: usize, cx: &'a Cx, conn: &'a mut Conn) -> Pin<Box<dyn Future<Output = Answer> + 'a>> {
    let ask = match w {
        0 | 1 => Ask::Delete(Delete::ALL[r % 3], 100 + r as u128),
        2 => Ask::SetCap(7, (ROUNDS - r - 1) as i64),
        _ => Ask::Delete(Delete::ALL[r % 3], 200 + r as u128),
    };
    Box::pin(ask.run(cx, conn, Strategy::Planned))
}

/// `WORKERS` threads; in each round every worker runs `job(round, worker)` at the same moment.
/// Answers are indexed `[worker][round]`.
fn contend(url: &str, cx: &Arc<Cx>, job: Job) -> Vec<Vec<Answer>> {
    let barrier = Arc::new(Barrier::new(WORKERS));
    let threads: Vec<_> = (0..WORKERS)
        .map(|w| {
            let (url, cx, barrier) = (url.to_string(), cx.clone(), barrier.clone());
            std::thread::spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
                tokio::task::LocalSet::new().block_on(&rt, async {
                    let mut conn = Conn::connect(&url, Duration::ZERO).await;
                    let mut mine = Vec::new();
                    for round in 0..ROUNDS {
                        barrier.wait();
                        mine.push(job(round, w, &cx, &mut conn).await);
                    }
                    mine
                })
            })
        })
        .collect();
    threads.into_iter().map(|t| t.join().expect("a worker panicked")).collect()
}

/// Four workers, twelve rounds, strategy `Planned`: no faults, every part deleted once, N1 and N2.
fn rounds(pg: &Pg, cx: &Arc<Cx>) {
    {
        // parent 7 holds twelve parts (ids 100..), under a cap of twelve; twelve more parts (ids
        // 200..) name no parent
        let id = mithaq_features::nullable_lock::api::part_id;
        let rows: Vec<String> = (0..ROUNDS as u128).flat_map(|r| [format!("('{}', 7)", id(100 + r)), format!("('{}', NULL)", id(200 + r))]).collect();
        pg.fresh_db("rounds", &format!("{SCHEMA}\nINSERT INTO parents VALUES (7, {ROUNDS}, {ROUNDS});\nINSERT INTO parts VALUES {};", rows.join(", ")));
        let got = contend(&pg.url("rounds"), cx, job);
        for (w, mine) in got.iter().enumerate() {
            for (r, (stats, out)) in mine.iter().enumerate() {
                assert!(out.is_some(), "round {r}, worker {w}: a fault, not an answer: {:?}", stats.fault);
            }
        }
        for r in 0..ROUNDS {
            // the part with a parent is deleted by exactly one of the two workers
            let mut pair = [got[0][r].1, got[1][r].1];
            pair.sort_by_key(|o| *o != Some(Ok(())));
            assert_eq!(pair, [Some(Ok(())), Some(Err(Refuse::NoPart))], "round {r}");
            // the part with no parent is deleted
            assert_eq!(got[3][r].1, Some(Ok(())), "round {r}");
            // the cap is set where the round's delete landed first, refused where it had not
            assert!(matches!(got[2][r].1, Some(Ok(())) | Some(Err(Refuse::CapUnderCount))), "round {r}: {:?}", got[2][r].1);
        }
        assert_eq!(broken(pg, "rounds"), Vec::<&str>::new());
        let (cap, left, parts) = state(pg, "rounds");
        assert_eq!((left, parts), (0, 0), "every part is gone and parent 7 counts none");
        assert!((0..=ROUNDS as i64).contains(&cap), "cap {cap}");
    }
}
