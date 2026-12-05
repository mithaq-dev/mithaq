//! Scenario `hot-cap`: one promotion of a fixed number of uses, and every buyer wants one.
//!
//! The hand-written reference (`venue_ref_sql::promo`) keeps the cap and its uses on one row, in
//! its three modes. The Mithaq port (`venue_desk::promo`) is run twice: `mithaq-planned` is the
//! same design, one record; `mithaq-pool` splits the cap over the parts of a `hooks::Pool`.
//!
//! A run has two parts. Until the promotion sells out, every request is a take: the time to sell
//! out is what the table reports as takes per second. Then, for [`TAIL`], one request in
//! [`BACK_ONE_IN`] gives a use back and the others ask for one, so the promotion stays at its cap
//! and every freed use is raced for. A sampler counts the uses every [`SAMPLE`] throughout, and
//! the audit reports the most it saw beyond the cap, with the state left at the end.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use mithaq_pg::pg::{Conn, Cx, Pg, Strategy};
use venue_desk::promo;
use venue_ref_sql::uuid_text::Id;
use venue_ref_sql::{Mode, Outcome, Refusal};

use crate::{percentile, plain, Opts, Rng, RETRY_BUDGET};

pub const MODES: &[&str] = &["ref-naive", "ref-for-update", "ref-serializable", "mithaq-planned", "mithaq-pool", "mithaq-unprotected"];

const PROMO: i64 = 1;
/// After the promotion sells out, the buyers go on this long, refunding and redeeming at the cap.
const TAIL: Duration = Duration::from_secs(3);
/// How often the sampler counts the uses there are.
const SAMPLE: Duration = Duration::from_millis(20);
/// At the cap, one request in this many gives one of the buyer's uses back.
const BACK_ONE_IN: i64 = 8;
/// A mode that has not sold out by then is stopped.
const LIMIT: Duration = Duration::from_secs(180);

#[derive(Clone, Copy)]
enum How {
    Ref(Mode),
    Mithaq { strategy: Strategy, pooled: bool },
}

fn how(name: &str) -> How {
    match name {
        "ref-naive" => How::Ref(Mode::Naive),
        "ref-for-update" => How::Ref(Mode::ForUpdate),
        "ref-serializable" => How::Ref(Mode::Serializable),
        "mithaq-planned" => How::Mithaq { strategy: Strategy::Planned, pooled: false },
        "mithaq-pool" => How::Mithaq { strategy: Strategy::Planned, pooled: true },
        "mithaq-unprotected" => How::Mithaq { strategy: Strategy::Unprotected, pooled: false },
        other => unreachable!("{other} is not a mode of hot-cap"),
    }
}

#[derive(Default)]
struct Tally {
    /// Takes that landed before the promotion sold out, and how long each took.
    takes: u64,
    micros: Vec<u32>,
    /// Requests answered after it sold out (takes, refusals at the cap, refunds).
    at_cap: u64,
    retries: u64,
    failed: u64,
}

/// One request: a take, or the refund of `back`. Answers its outcome (`None`: a database error or
/// a spent retry budget) and the transactions run again.
async fn request(how: How, db: &mut Option<tokio_postgres::Client>, conn: &mut Option<Conn>, cxs: &(Cx, Cx), id: &Id, back: bool) -> (Option<Outcome<()>>, u64) {
    match how {
        How::Ref(mode) => {
            let db = db.as_mut().expect("a client");
            let mut retries = 0;
            loop {
                let r = if back { venue_ref_sql::promo::refund(db, mode, id.clone()).await } else { venue_ref_sql::promo::redeem(db, mode, id.clone(), PROMO).await };
                match r {
                    Ok(out) => break (Some(out), retries),
                    Err(e) if venue_ref_sql::retryable(&e) && retries < RETRY_BUDGET => retries += 1,
                    Err(_) => break (None, retries),
                }
            }
        }
        How::Mithaq { strategy, pooled } => {
            let (conn, cx) = (conn.as_mut().expect("a connection"), if pooled { &cxs.1 } else { &cxs.0 });
            let (st, out) = if back { promo::refund_use(cx, conn, strategy, pooled, id).await } else { promo::redeem_use(cx, conn, strategy, pooled, id, PROMO).await };
            (out, st.retries)
        }
    }
}

/// One mode's run: the tally, the seconds the promotion took to sell out (`None`: it did not),
/// and the most uses the sampler saw at once.
fn load(url: &str, how: How, workers: usize, rtt: Duration, cxs: &Arc<(Cx, Cx)>) -> (Tally, Option<f64>, i64) {
    let start = Instant::now();
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let sampler = {
        let (url, done) = (url.to_string(), done.clone());
        let count = if matches!(how, How::Mithaq { pooled: true, .. }) { "SELECT count(*) FROM pool_uses" } else { "SELECT count(*) FROM promo_uses" };
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("a runtime");
            tokio::task::LocalSet::new().block_on(&rt, async move {
                let (db, mut peak) = (plain(&url).await, 0i64);
                while !done.load(Ordering::Relaxed) {
                    peak = peak.max(db.query_one(count, &[]).await.expect("the uses").get(0));
                    tokio::time::sleep(SAMPLE).await;
                }
                peak
            })
        })
    };
    // the microsecond of the first refusal at the cap: 0 until then
    let sold_out = Arc::new(AtomicU64::new(0));
    let threads: Vec<_> = (0..workers)
        .map(|w| {
            let (url, cxs, sold_out) = (url.to_string(), cxs.clone(), sold_out.clone());
            std::thread::spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("a runtime");
                tokio::task::LocalSet::new().block_on(&rt, async move {
                    let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ ((w as u64 + 1) << 32));
                    let (mut tally, mut mine, mut n) = (Tally::default(), Vec::<Id>::new(), 0u128);
                    let mut db = match how {
                        How::Ref(_) => Some(plain(&url).await),
                        How::Mithaq { .. } => None,
                    };
                    let mut conn = match how {
                        How::Mithaq { .. } => Some(Conn::connect(&url, rtt).await),
                        How::Ref(_) => None,
                    };
                    loop {
                        let (now, at) = (start.elapsed(), sold_out.load(Ordering::Relaxed));
                        if (at == 0 && now > LIMIT) || (at != 0 && now > Duration::from_micros(at) + TAIL) {
                            break;
                        }
                        // at the cap: some requests give one of the buyer's uses back
                        let back = at != 0 && !mine.is_empty() && rng.below(BACK_ONE_IN) == 0;
                        let id = if back {
                            mine.swap_remove(rng.below(mine.len() as i64) as usize)
                        } else {
                            n += 1;
                            Id::from_u128(((w as u128 + 1) << 64) | n)
                        };
                        let t0 = Instant::now();
                        let (out, retries) = request(how, &mut db, &mut conn, &cxs, &id, back).await;
                        tally.retries += retries;
                        match out {
                            None => tally.failed += 1,
                            Some(out) => {
                                if at != 0 {
                                    tally.at_cap += 1;
                                }
                                match out {
                                    Ok(()) if !back => {
                                        mine.push(id);
                                        if at == 0 {
                                            tally.takes += 1;
                                            tally.micros.push(t0.elapsed().as_micros().min(u32::MAX as u128) as u32);
                                        }
                                    }
                                    Err(Refusal::CouponSpent) => {
                                        let _ = sold_out.compare_exchange(0, start.elapsed().as_micros() as u64, Ordering::Relaxed, Ordering::Relaxed);
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                    tally
                })
            })
        })
        .collect();
    let mut all = Tally::default();
    for t in threads {
        let t = t.join().expect("a worker panicked");
        all.takes += t.takes;
        all.at_cap += t.at_cap;
        all.retries += t.retries;
        all.failed += t.failed;
        all.micros.extend(t.micros);
    }
    all.micros.sort_unstable();
    done.store(true, Ordering::Relaxed);
    let peak = sampler.join().expect("the sampler panicked");
    let at = sold_out.load(Ordering::Relaxed);
    (all, (at != 0).then(|| at as f64 / 1e6), peak)
}

fn schema(cap: i64, parts: usize) -> String {
    format!(
        "{}{}
         INSERT INTO promos VALUES ({PROMO}, {cap}, 0);
         INSERT INTO pool_parts SELECT {PROMO}, g, 0, ({cap} + g) / {parts} FROM generate_series(0, {parts} - 1) g;",
        venue_ref_sql::promo::SCHEMA,
        promo::POOL_SCHEMA
    )
}

/// Runs the scenario's modes and prints its table.
pub fn run(o: &Opts, pg: Option<&Pg>, external: Option<&str>) {
    let (cap, parts) = (o.scenario.first_coupon_cap, o.parts);
    let cxs = Arc::new(promo::contexts());
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("a runtime");
    println!("scenario hot-cap: {} buyers, one promotion of {cap} uses, simulated round trip {} µs, fsync on", o.workers, o.rtt.as_micros());
    println!("every request takes a use until the promotion sells out; then for {} s one request in {BACK_ONE_IN} gives a use back and the others race for it; mithaq-pool splits the cap over {parts} parts\n", TAIL.as_secs());
    println!("| mode | sold out in | takes/s | take p50 ms | take p99 ms | slowest take ms | at the cap: req/s | retries | failed | most uses seen | P1 uses past the cap | P2 counter off |");
    println!("|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|");
    // a new cluster creates its first log segments as it goes: one unmeasured pass takes that cost
    if let Some(pg) = pg {
        pg.fresh_db("bench", &schema(cap.min(2000), parts));
        venue_ref_sql::set_round_trip(Duration::ZERO);
        load(&pg.url("bench"), How::Ref(Mode::ForUpdate), o.workers, Duration::ZERO, &cxs);
    }
    venue_ref_sql::set_round_trip(o.rtt);
    for name in &o.modes {
        let how = how(name);
        let url = match (pg, external) {
            (Some(pg), _) => {
                pg.fresh_db("bench", &schema(cap, parts));
                pg.url("bench")
            }
            (None, Some(url)) => {
                tokio::task::LocalSet::new().block_on(&rt, async {
                    let reset = format!("DROP TABLE IF EXISTS promos, promo_uses, pool_parts, pool_uses, mithaq_outbox, mithaq_removals CASCADE;\n{}\n{}", schema(cap, parts), mithaq_pg::engine::RUNTIME_TABLES);
                    plain(url).await.batch_execute(&reset).await.expect("reset the promotion's tables");
                });
                url.to_string()
            }
            (None, None) => unreachable!(),
        };
        let (t, sold, peak) = load(&url, how, o.workers, o.rtt, &cxs);
        let pooled = matches!(how, How::Mithaq { pooled: true, .. });
        let (uses, broken): (i64, Vec<i64>) = tokio::task::LocalSet::new().block_on(&rt, async {
            let db = plain(&url).await;
            let uses = db.query_one(if pooled { "SELECT count(*) FROM pool_uses" } else { "SELECT count(*) FROM promo_uses" }, &[]).await.expect("the uses").get(0);
            let mut out = vec![];
            for (_, sql) in if pooled { promo::POOL_INVARIANTS } else { venue_ref_sql::promo::INVARIANTS } {
                let row = if sql.contains("$1") { db.query_one(*sql, &[&cap]).await } else { db.query_one(*sql, &[]).await };
                out.push(row.expect("an invariant query").get::<_, i64>(0));
            }
            (uses, out)
        });
        let (sold_in, rate) = match sold {
            Some(s) => (format!("{s:.2} s"), format!("{:.0}", t.takes as f64 / s)),
            None => (format!("not in {} s", LIMIT.as_secs()), format!("{:.0}", t.takes as f64 / LIMIT.as_secs_f64())),
        };
        println!(
            "| {name} | {sold_in} | {rate} | {:.2} | {:.2} | {:.0} | {:.0} | {} | {} | {} | {} | {} |",
            percentile(&t.micros, 0.50),
            percentile(&t.micros, 0.99),
            percentile(&t.micros, 1.0),
            t.at_cap as f64 / TAIL.as_secs_f64(),
            t.retries,
            t.failed,
            peak.max(uses),
            // beyond the cap at the end, or at any sample before
            broken[0].max(peak - cap).max(0),
            broken[1]
        );
    }
}
