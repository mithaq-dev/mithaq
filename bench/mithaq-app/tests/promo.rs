//! The hot promotion of `bench/` (`venue_desk::promo`): both catalogs pass `mithaq-check` with
//! every deed, and in memory each keeps its cap exactly.
//!
//! The check is skipped, with a line saying so, where `mithaq-check` is not built.

use mithaq::inspect::Catalog;
use mithaq_pg::{InMemoryStore as _, PostgresStore as _};
use mithaq_planner::Deployment;
use venue_desk::promo::*;

/// Every deed of `cat` passes in its whole design, and the control without its locks is refused
/// for `guarded` (the protection is needed).
fn passes(name: &str, cat: &Catalog, dep: &Deployment, guarded: &str) {
    let x = mithaq_cli::export(cat, dep).unwrap_or_else(|e| panic!("{name} exports: {e:?}"));
    assert!(x.left_out.is_empty(), "{name}: nothing is left out: {:?}", x.left_out);
    let Some(checker) = mithaq_cli::checker_path() else {
        eprintln!("skipped: mithaq-check is not built (see docs/CHECKER.md)");
        return;
    };
    let whole = mithaq_cli::check_batch(&checker, &x.whole).expect("mithaq-check runs");
    assert_eq!(whole.len(), 1, "{name}: one whole design");
    assert_eq!(whole[0]["ok"], true, "{name}: the design passes: {}", whole[0]);
    let controls = mithaq_cli::check_batch(&checker, &x.controls).expect("mithaq-check runs");
    let unlocked = controls.iter().find(|a| a["id"].as_str() == Some(guarded)).unwrap_or_else(|| panic!("{name}: a control `{guarded}` among {:?}", controls.iter().map(|a| a["id"].to_string()).collect::<Vec<_>>()));
    assert_eq!(unlocked["ok"], false, "{name}: `{guarded}` is refused");
}

#[test]
fn both_promotions_pass_the_checker() {
    passes("promo", &PromoDesk::catalog(), &PromoDesk::deployment(), "redeem: without its locks and its validation");
    passes("pool", &PoolDesk::catalog(), &PoolDesk::deployment(), "refund_pooled: without its validation");
}

fn id(n: usize) -> UseId {
    UseId(format!("00000000-0000-0000-0000-{n:012}"))
}

#[tokio::test]
async fn a_cap_on_one_record_is_exact_in_memory() {
    let app = PromoDesk::in_memory().put(Promo { id: PromoId(1), cap: 3, used: 0 });
    let mut taken = 0;
    for n in 0..5 {
        match app.run(redeem, Redeem { id: id(n), promo: PromoId(1) }).await.unwrap() {
            Ok(()) => taken += 1,
            Err(r) => assert_eq!(r, Refuse::Spent),
        }
    }
    assert_eq!(taken, 3);
    assert_eq!(app.run(refund, Refund { id: id(0) }).await.unwrap(), Ok(()));
    assert_eq!(app.run(redeem, Redeem { id: id(10), promo: PromoId(1) }).await.unwrap(), Ok(()), "the refunded use is taken again");
    assert_eq!(app.run(redeem, Redeem { id: id(11), promo: PromoId(1) }).await.unwrap(), Err(Refuse::Spent));
}

#[tokio::test]
async fn a_pooled_cap_is_exact_in_memory() {
    // a cap of 3 over 2 parts: shares 1 and 2
    let app = PoolDesk::in_memory().put(PoolPart { promo_id: PromoId(1), part: 0, used: 0, share: 1 }).put(PoolPart { promo_id: PromoId(1), part: 1, used: 0, share: 2 });
    let mut taken = 0;
    for n in 0..5 {
        match app.run(redeem_pooled, Redeem { id: id(n), promo: PromoId(1) }).await.unwrap() {
            Ok(()) => taken += 1,
            Err(r) => assert_eq!(r, Refuse::Spent),
        }
    }
    assert_eq!(taken, 3);
    assert_eq!(app.run(refund_pooled, Refund { id: id(0) }).await.unwrap(), Ok(()));
    assert_eq!(app.run(redeem_pooled, Redeem { id: id(10), promo: PromoId(1) }).await.unwrap(), Ok(()), "the refunded use is taken again");
    assert_eq!(app.run(redeem_pooled, Redeem { id: id(11), promo: PromoId(1) }).await.unwrap(), Err(Refuse::Spent));
}
