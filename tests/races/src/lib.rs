//! Forced-order race tests for the Postgres adapter.
//!
//! A race test that starts two requests "at the same time" and hopes they interleave proves little
//! when it passes. These tests force the one order that breaks check-then-act code:
//!
//! - T1: request A reads and decides, and is held just before its commit;
//! - T2: request B runs from start to finish, changing what A decided on;
//! - T3: A is released and commits.
//!
//! Under [`Strategy::Planned`] A must then answer as if it had run after B (the checker's
//! guarantee: every committed decision is the one its deed makes on the state at its commit).
//! Under [`Strategy::Unprotected`] the same order must break the invariant, which shows that the
//! order really is the dangerous one and the test has teeth.
//!
//! The hold is [`mithaq_runtime::fast::pause_before_landing`]: no sleeps, no timing.

use std::future::Future;
use std::path::Path;
use std::time::Duration;

pub use mithaq_pg::pg::{Conn, Cx, Pg, Strategy};

/// A private cluster under `root`, or `None` (with a note) where `initdb` is not on `PATH`.
pub fn cluster(root: &Path, port: u16) -> Option<Pg> {
    if std::process::Command::new("initdb").arg("--version").output().is_err() {
        eprintln!("skipped: initdb is not on PATH");
        return None;
    }
    std::fs::create_dir_all(root).expect("create the cluster's directory");
    Some(Pg::start(&root.canonicalize().expect("the cluster's directory"), port, false))
}

/// Runs `first` (a request of deed `deed`) until it has read and decided, then all of `second`,
/// then lets `first` commit. Answers both results, `first`'s first. Each closure gets its own
/// connection. Panics if `first` does not reach its commit within ten seconds (a deed that writes
/// nothing never does).
pub fn forced<A, B, FA, FB>(url: &str, deed: &'static str, first: impl FnOnce(Conn) -> FA + 'static, second: impl FnOnce(Conn) -> FB) -> (A, B)
where
    A: 'static,
    FA: Future<Output = A> + 'static,
    FB: Future<Output = B>,
{
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("a runtime");
    tokio::task::LocalSet::new().block_on(&rt, async {
        let (a, b) = (Conn::connect(url, Duration::ZERO).await, Conn::connect(url, Duration::ZERO).await);
        let (reached, go) = mithaq_runtime::fast::pause_before_landing(deed);
        let held = tokio::task::spawn_local(first(a));
        // T1: the first request has read and decided
        tokio::time::timeout(Duration::from_secs(10), reached.notified()).await.expect("the first request never reached its commit");
        // T2: the second request runs whole
        let second = second(b).await;
        // T3: the first request commits
        go.notify_one();
        (held.await.expect("the first request panicked"), second)
    })
}

/// The value of a one-number query.
pub fn count(url: &str, sql: &str) -> i64 {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("a runtime");
    rt.block_on(async {
        let (db, conn) = tokio_postgres::connect(url, tokio_postgres::NoTls).await.expect("connect");
        tokio::spawn(conn);
        db.query_one(sql, &[]).await.expect("the query").get(0)
    })
}
