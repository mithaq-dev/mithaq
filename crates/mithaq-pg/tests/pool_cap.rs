//! A sharded hard cap (`hooks::Pool`) run for real: the coupon catalog of `lock_grid.rs` Cell 12,
//! in memory and on a live Postgres. A cap of 5 split over 4 parts; 24 concurrent takes on
//! Postgres land exactly 5 (no oversell); a refund frees a use another take gets; a cap under the
//! uses taken is refused and changes nothing.
//!
//! The Postgres half is skipped with a note where `initdb` is not on `PATH`.

#[path = "../../mithaq-cli/tests/sharded_pool/mod.rs"]
mod sharded_pool;

use std::path::{Path, PathBuf};
use std::time::Duration;

use mithaq_pg::pg::Pg;
use mithaq_pg::{InMemoryStore, PostgresStore};
use sharded_pool::*;

const C1: &str = "00000000-0000-0000-0000-0000000000c1";

fn c1() -> CouponId {
    CouponId(C1.into())
}

fn rid(n: usize) -> CouponUseId {
    CouponUseId(format!("00000000-0000-0000-0000-{n:012}"))
}

/// `p` relative to the current directory (`Pg::start` resolves it back).
fn relative(p: &Path) -> PathBuf {
    let cwd = std::env::current_dir().unwrap();
    let mut up = PathBuf::new();
    for a in cwd.ancestors() {
        if let Ok(rest) = p.strip_prefix(a) {
            return up.join(rest);
        }
        up.push("..");
    }
    p.to_path_buf()
}

#[tokio::test]
async fn a_sharded_cap_in_memory() {
    let app = Desk::in_memory().put(Coupon { id: c1(), active: true });
    assert_eq!(app.run(set_cap, SetCap { coupon: c1(), cap: 5 }).await.unwrap(), Ok(()));
    let mut taken = 0;
    for n in 0..8 {
        match app.run(use_coupon, UseCoupon { id: rid(n), coupon: c1() }).await.unwrap() {
            Ok(()) => taken += 1,
            Err(r) => assert_eq!(r, Refuse::Exhausted),
        }
    }
    assert_eq!(taken, 5, "a cap of 5: five takes");
    assert_eq!(app.run(refund, Refund { id: rid(0) }).await.unwrap(), Ok(()));
    assert_eq!(app.run(use_coupon, UseCoupon { id: rid(100), coupon: c1() }).await.unwrap(), Ok(()), "the refund's use is taken again");
    assert_eq!(app.run(use_coupon, UseCoupon { id: rid(101), coupon: c1() }).await.unwrap(), Err(Refuse::Exhausted));
    assert_eq!(app.run(set_cap, SetCap { coupon: c1(), cap: 3 }).await.unwrap(), Err(Refuse::BelowUsed), "a cap under the 5 uses taken");
    assert_eq!(app.run(set_cap, SetCap { coupon: c1(), cap: 9 }).await.unwrap(), Ok(()));
    assert_eq!(app.run(use_coupon, UseCoupon { id: rid(102), coupon: c1() }).await.unwrap(), Ok(()), "a raised cap has room");
}

#[test]
fn a_sharded_cap_holds_under_concurrent_takes_on_postgres() {
    if std::process::Command::new("initdb").arg("--version").output().is_err() {
        eprintln!("skipped: initdb is not on PATH");
        return;
    }
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let abs = std::env::temp_dir().join(format!("miq-pg-pool-cap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&abs);
    // RAII cleanup guard created BEFORE `Pg::start` (drops after `pg` stops on unwind or return)
    let _cleanup = Cleanup(abs.clone());
    // a relative root: `Pg::start` resolves it against the current directory
    let root = relative(&abs);
    assert!(root.is_relative(), "{root:?}");
    let pg = Pg::start(&root, mithaq_pg::pg_process::free_port(), false);
    pg.fresh_db("pool_cap", &format!("{SCHEMA}\nINSERT INTO coupons VALUES ('{C1}', true);"));
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(scenario(&pg.url("pool_cap")));
}

async fn scenario(url: &str) {
    let (db, conn) = tokio_postgres::connect(url, tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(conn);
    let count = |sql: &'static str| {
        let db = &db;
        async move { db.query_one(sql, &[]).await.unwrap().get::<_, i64>(0) }
    };
    let app = Desk::connect(mithaq_pg::Pool::new(url, Duration::ZERO)).await.expect("the schema matches");

    assert_eq!(app.run(set_cap, SetCap { coupon: c1(), cap: 5 }).await.unwrap(), Ok(()));
    let shares: Vec<i64> = db.query("SELECT share FROM parts ORDER BY part", &[]).await.unwrap().iter().map(|r| r.get(0)).collect();
    assert_eq!(shares, vec![1, 1, 1, 2], "5 over 4 parts");

    // 24 takes at once against 5 uses, each on its own connection (the runs interleave at every
    // round trip)
    let takes = futures_util::future::join_all((0..24).map(|n| app.run(use_coupon, UseCoupon { id: rid(n), coupon: c1() }))).await;
    let mut taken = 0;
    for t in takes {
        match t.expect("no fault") {
            Ok(()) => taken += 1,
            Err(r) => assert_eq!(r, Refuse::Exhausted),
        }
    }
    assert_eq!(taken, 5, "exactly the cap is taken");
    assert_eq!(count("SELECT count(*) FROM coupon_uses").await, 5, "no oversell");
    assert_eq!(count("SELECT sum(used)::bigint FROM parts").await, 5);
    assert_eq!(count("SELECT count(*) FROM parts WHERE used > share").await, 0, "every part within its share");
    assert_eq!(count("SELECT count(*) FROM coupon_uses r JOIN parts s ON s.coupon_id = r.coupon_id AND s.part = r.part").await, 5, "each redemption names its part");

    // a refund frees its part's use for the next take
    let first: String = db.query_one("SELECT id::text FROM coupon_uses ORDER BY id LIMIT 1", &[]).await.unwrap().get(0);
    assert_eq!(app.run(refund, Refund { id: CouponUseId(first) }).await.unwrap(), Ok(()));
    assert_eq!(count("SELECT sum(used)::bigint FROM parts").await, 4);
    assert_eq!(app.run(use_coupon, UseCoupon { id: rid(100), coupon: c1() }).await.unwrap(), Ok(()), "the freed use is taken again");
    assert_eq!(app.run(use_coupon, UseCoupon { id: rid(101), coupon: c1() }).await.unwrap(), Err(Refuse::Exhausted));

    // a cap under the uses taken: refused, nothing changes
    assert_eq!(app.run(set_cap, SetCap { coupon: c1(), cap: 3 }).await.unwrap(), Err(Refuse::BelowUsed));
    assert_eq!(count("SELECT sum(share)::bigint FROM parts").await, 5, "the shares stand");
    // a raised cap has room again
    assert_eq!(app.run(set_cap, SetCap { coupon: c1(), cap: 9 }).await.unwrap(), Ok(()));
    assert_eq!(app.run(use_coupon, UseCoupon { id: rid(102), coupon: c1() }).await.unwrap(), Ok(()));
    assert_eq!(count("SELECT count(*) FROM coupon_uses").await, 6);
}
