//! A private cluster is stopped when its `Pg` is dropped, a panic's unwinding included, and
//! `Pg::start` boots again at once on the same directory and port.
//!
//! Skipped with a note where `initdb` is not on `PATH`.

use std::path::Path;

use mithaq_pg::pg::Pg;

#[test]
fn a_dropped_cluster_is_stopped_and_starts_again() {
    if std::process::Command::new("initdb").arg("--version").output().is_err() {
        eprintln!("skipped: initdb is not on PATH");
        return;
    }
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("pg-process");
    let pid = root.join("data/postmaster.pid");
    // a test that panics before `stop`: the unwinding drops the cluster, which stops it
    let panicked = std::panic::catch_unwind(|| {
        let pg = Pg::start(&root, 55487, false);
        pg.psql("postgres", "SELECT 1");
        panic!("a test fails before pg.stop()");
    });
    assert!(panicked.is_err());
    assert!(!pid.exists(), "the server is stopped: no postmaster.pid left");
    // dropped without `stop`, then started again on the same directory and port
    drop(Pg::start(&root, 55487, false));
    assert!(!pid.exists());
    // `stop` then the drop: stopped once
    let pg = Pg::start(&root, 55487, false);
    pg.psql("postgres", "SELECT 1");
    pg.stop();
    pg.stop();
    drop(pg);
    // a lock file a killed server left: `start` stops what it names and boots
    std::fs::write(&pid, "999999\n").unwrap();
    let pg = Pg::start(&root, 55487, false);
    pg.psql("postgres", "SELECT 1");
}
