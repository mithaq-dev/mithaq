//! `mithaq-bench`: the same contended workload against the venue desk written two ways: the
//! hand-written SQL of `bench/ref-sql` in its three modes, and the Mithaq port of
//! `bench/mithaq-app` under each strategy. After every run the reference's invariant queries count
//! the violations left in the tables. See `bench/README.md`.
//!
//! Two scenarios ([`CLOUD`], [`FLASH_SALE`]) set the network, the data and the mix. A third,
//! [`HOT_CAP`], is another application (one promotion every buyer wants): see [`hot_cap`].

use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use mithaq_pg::pg::{Conn, Cx, Pg, Strategy};
use venue_ref_sql::uuid_text::Id;
use venue_ref_sql::{Mode, Outcome, Refusal, INVARIANTS, SCHEMA};

mod hot_cap;

const USAGE: &str = "usage: mithaq-bench [--scenario cloud|flash-sale|hot-cap] [--seconds N] [--warmup N] [--workers N] [--rtt-us N] [--modes a,b,..] [--port N] [--cap N] [--parts N]
  scenarios (the default is cloud; --workers and --rtt-us change a scenario's own):
    cloud       an application server 5 ms from its database, 64 workers, 20 rooms, 4 coupons that never run out
    flash-sale  64 buyers 1 ms from the database rushing 4 rooms and 2 promo coupons of 25 and 500 uses
    hot-cap     64 buyers 1 ms from the database taking one promotion of 5000 uses (--cap), kept on one row
                by the reference and by mithaq-planned, split over 16 parts (--parts) by mithaq-pool
  modes: ref-naive ref-for-update ref-serializable mithaq-planned mithaq-locking mithaq-serializable mithaq-unprotected
  modes of hot-cap: ref-naive ref-for-update ref-serializable mithaq-planned mithaq-pool mithaq-unprotected
  With DATABASE_URL set, runs in that database and DROPS the venue desk's tables there first.
  Otherwise starts a private durable Postgres in a temporary directory and deletes it afterwards.";

const ALL_MODES: &[&str] = &["ref-naive", "ref-for-update", "ref-serializable", "mithaq-planned", "mithaq-locking", "mithaq-serializable", "mithaq-unprotected"];

/// A scenario: the network between application and database, the data, and the mix of requests.
#[derive(Clone, Copy)]
struct Scenario {
    name: &'static str,
    workers: usize,
    /// The simulated round trip between application and database, in microseconds.
    rtt_us: u64,
    rooms: i64,
    /// The popular days: `rooms * hot_days` slots that `hot_share` of 100 bookings ask for.
    hot_days: i64,
    hot_share: i64,
    coupons: i64,
    /// The uses of coupon 1, and of every other coupon.
    first_coupon_cap: i64,
    coupon_cap: i64,
    /// Of 100 bookings, how many bring a coupon.
    coupon_share: i64,
    /// Of 100 requests: cancellations (of the worker's own bookings), top-ups and schedule reads.
    /// The rest book a room.
    cancel: i64,
    top_up: i64,
    schedule: i64,
    /// The hot wallets: `tight_share` of 100 requests come from one of `tight_users` users who
    /// start with the price of exactly one booking.
    tight_users: i64,
    tight_share: i64,
}

/// An application server in one region and its database in the next: every round trip costs 5 ms.
/// Rooms are plenty and the coupons never run out, so every coupon booking writes one of four
/// coupon rows for the whole run. What is measured is what a round trip costs each way of writing
/// the application, and what holding a row lock across round trips costs.
const CLOUD: Scenario = Scenario { name: "cloud", workers: 64, rtt_us: 5000, rooms: 20, hot_days: 4, hot_share: 50, coupons: 4, first_coupon_cap: 50_000, coupon_cap: 50_000, coupon_share: 40, cancel: 20, top_up: 15, schedule: 10, tight_users: 8, tight_share: 25 };

/// A promotion opens: 64 buyers at once, application and database in one data centre (1 ms). Four
/// rooms; two promo codes that 70 of 100 bookings bring, a doorbuster of 25 uses and a sale-wide
/// code of 500; half of the requests from sixteen buyers whose wallets hold one booking's price,
/// topped up as they go. The doorbuster is spent at once and stays at its cap: each cancellation
/// frees one use, and every buyer races for it. The sale-wide code's row is written by every
/// booking that brings it, for the whole run. What is measured is how wide each lock is, how long
/// a hot row is held, and whether the caps hold.
const FLASH_SALE: Scenario = Scenario { name: "flash-sale", workers: 64, rtt_us: 1000, rooms: 4, hot_days: 7, hot_share: 50, coupons: 2, first_coupon_cap: 25, coupon_cap: 500, coupon_share: 70, cancel: 20, top_up: 20, schedule: 5, tight_users: 16, tight_share: 50 };

/// One promotion of 5,000 uses and 64 buyers who all want one, 1 ms from the database. Only the
/// name, the workers, the round trip and the promotion's cap (`first_coupon_cap`) are read:
/// the rest of the run is [`hot_cap`]'s.
const HOT_CAP: Scenario = Scenario { name: "hot-cap", workers: 64, rtt_us: 1000, rooms: 0, hot_days: 0, hot_share: 0, coupons: 1, first_coupon_cap: 5000, coupon_cap: 0, coupon_share: 0, cancel: 0, top_up: 0, schedule: 0, tight_users: 0, tight_share: 0 };

const USERS: i64 = 1000;
const PRICE: i64 = 40;
/// Every tenth user starts with the price of one booking; the others never run out.
const POOR_EVERY: i64 = 10;
/// The days a booking outside the popular ones asks for.
const DAYS: i64 = 100_000;
/// A transaction Postgres aborts (serialization failure, deadlock) is run again up to this often.
const RETRY_BUDGET: u64 = 50;

#[derive(Clone, Copy)]
enum How {
    Ref(Mode),
    Mithaq(Strategy),
}

fn how(name: &str) -> Option<How> {
    Some(match name {
        "ref-naive" => How::Ref(Mode::Naive),
        "ref-for-update" => How::Ref(Mode::ForUpdate),
        "ref-serializable" => How::Ref(Mode::Serializable),
        "mithaq-planned" => How::Mithaq(Strategy::Planned),
        "mithaq-locking" => How::Mithaq(Strategy::Locking),
        "mithaq-serializable" => How::Mithaq(Strategy::Serializable),
        "mithaq-unprotected" => How::Mithaq(Strategy::Unprotected),
        _ => return None,
    })
}

struct Opts {
    scenario: Scenario,
    seconds: u64,
    warmup: u64,
    workers: usize,
    rtt: Duration,
    modes: Vec<String>,
    port: u16,
    /// `hot-cap`: the parts `mithaq-pool` splits the cap over.
    parts: usize,
}

enum ParsedOpts {
    Help,
    Run(Opts),
}

fn opts() -> Result<ParsedOpts, String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| matches!(a.as_str(), "-h" | "--help")) {
        return Ok(ParsedOpts::Help);
    }
    // the scenario first: its workers and round trip are the defaults the other flags change
    let scenario = match args.iter().position(|a| a == "--scenario").map(|i| args.get(i + 1).map(String::as_str)) {
        None | Some(Some("cloud")) => CLOUD,
        Some(Some("flash-sale")) => FLASH_SALE,
        Some(Some("hot-cap")) => HOT_CAP,
        Some(other) => return Err(format!("--scenario is cloud, flash-sale or hot-cap, not {}", other.unwrap_or("nothing"))),
    };
    let modes = if scenario.name == HOT_CAP.name { hot_cap::MODES } else { ALL_MODES };
    let mut explicit_port: Option<u16> = None;
    let mut o = Opts { scenario, seconds: 10, warmup: 2, workers: scenario.workers, rtt: Duration::from_micros(scenario.rtt_us), modes: modes.iter().map(|s| s.to_string()).collect(), port: 0, parts: 16 };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut num = || it.next().and_then(|v| v.parse::<u64>().ok()).ok_or(format!("{a} needs a number"));
        match a.as_str() {
            "--scenario" => {
                it.next();
            }
            "--seconds" => o.seconds = num()?,
            "--warmup" => o.warmup = num()?,
            "--workers" => o.workers = num()? as usize,
            "--rtt-us" => o.rtt = Duration::from_micros(num()?),
            "--port" => explicit_port = Some(num()? as u16),
            "--cap" => o.scenario.first_coupon_cap = num()?.max(1) as i64,
            "--parts" => o.parts = num()?.max(1) as usize,
            "--modes" => {
                o.modes = it.next().ok_or("--modes needs a list")?.split(',').map(str::to_string).collect();
                if let Some(bad) = o.modes.iter().find(|m| !modes.contains(&m.as_str())) {
                    return Err(format!("unknown mode {bad}"));
                }
            }
            _ => return Err(format!("unknown argument {a}")),
        }
    }
    o.port = explicit_port.unwrap_or_else(mithaq_pg::pg_process::free_port);
    Ok(ParsedOpts::Run(o))
}

/// xorshift64*: a load generator needs no better, and no dependency.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: i64) -> i64 {
        (self.next() % n as u64) as i64
    }
}

/// One request of the workload.
enum Op {
    Book { id: Id, room: i64, day: i64, user: i64, coupon: Option<i64> },
    Cancel(Id),
    TopUp { user: i64 },
    Schedule { room: i64, day: i64 },
}

#[derive(Default)]
struct Tally {
    /// Requests that got an answer or a business refusal, after the warm-up.
    done: u64,
    booked: u64,
    /// Bookings refused because their coupon had no use left: the cap was reached, and held.
    spent: u64,
    retries: u64,
    /// Requests that ended in a database error or spent the retry budget.
    failed: u64,
    micros: Vec<u32>,
}

struct Worker {
    rng: Rng,
    id: usize,
    n: u128,
    mine: Vec<Id>,
}

impl Worker {
    fn op(&mut self, sc: &Scenario) -> Op {
        let pick = self.rng.below(100);
        if pick < sc.cancel && !self.mine.is_empty() {
            let i = self.rng.below(self.mine.len() as i64) as usize;
            return Op::Cancel(self.mine.swap_remove(i));
        }
        let room = 1 + self.rng.below(sc.rooms);
        let day = if self.rng.below(100) < sc.hot_share { self.rng.below(sc.hot_days) } else { sc.hot_days + self.rng.below(DAYS) };
        // the hot wallets: users who can afford one booking
        let user = if self.rng.below(100) < sc.tight_share { POOR_EVERY * (1 + self.rng.below(sc.tight_users)) } else { 1 + self.rng.below(USERS) };
        if pick >= 100 - sc.schedule {
            Op::Schedule { room, day }
        } else if pick >= 100 - sc.schedule - sc.top_up {
            Op::TopUp { user }
        } else {
            // a booking, or a cancellation with nothing to cancel, which books instead
            self.n += 1;
            let id = Id::from_u128(((self.id as u128) << 64) | self.n);
            let coupon = (self.rng.below(100) < sc.coupon_share).then(|| 1 + self.rng.below(sc.coupons));
            Op::Book { id, room, day, user, coupon }
        }
    }
}

/// What one request came to.
struct Ran {
    /// It got an answer or a business refusal (not a database error).
    answered: bool,
    booked: bool,
    /// Refused: the coupon had no use left.
    spent: bool,
    retries: u64,
}

/// Runs a reference command again while Postgres aborts it (serialization failure or deadlock).
macro_rules! retrying {
    ($call:expr) => {{
        let mut retries = 0u64;
        loop {
            match $call.await {
                Ok(out) => break (Some(out), retries),
                Err(e) if venue_ref_sql::retryable(&e) && retries < RETRY_BUDGET => retries += 1,
                Err(_) => break (None, retries),
            }
        }
    }};
}

async fn run_ref(db: &mut tokio_postgres::Client, mode: Mode, op: &Op, paid_in: &AtomicI64) -> Ran {
    match op {
        Op::Book { id, room, day, user, coupon } => {
            let (out, retries): (Option<Outcome<i64>>, u64) = retrying!(venue_ref_sql::book_room(db, mode, id.clone(), *room, *day, *user, *coupon));
            Ran { answered: out.is_some(), booked: matches!(out, Some(Ok(_))), spent: matches!(out, Some(Err(Refusal::CouponSpent))), retries }
        }
        Op::Cancel(id) => {
            let (out, retries) = retrying!(venue_ref_sql::cancel_booking(db, mode, id.clone()));
            Ran { answered: out.is_some(), booked: false, spent: false, retries }
        }
        Op::TopUp { user } => {
            let (out, retries) = retrying!(venue_ref_sql::top_up_wallet(db, mode, *user, PRICE));
            if matches!(out, Some(Ok(_))) {
                paid_in.fetch_add(PRICE, Ordering::Relaxed);
            }
            Ran { answered: out.is_some(), booked: false, spent: false, retries }
        }
        Op::Schedule { room, day } => {
            let (out, retries) = retrying!(venue_ref_sql::room_schedule(db, mode, *room, *day));
            Ran { answered: out.is_some(), booked: false, spent: false, retries }
        }
    }
}

async fn run_mithaq(cx: &Cx, conn: &mut Conn, s: Strategy, op: &Op, paid_in: &AtomicI64) -> Ran {
    use venue_desk::api;
    match op {
        Op::Book { id, room, day, user, coupon } => {
            let (st, out) = api::book_room(cx, conn, s, id, *room, *day, *user, *coupon).await;
            Ran { answered: out.is_some(), booked: matches!(out, Some(Ok(_))), spent: matches!(out, Some(Err(Refusal::CouponSpent))), retries: st.retries }
        }
        Op::Cancel(id) => {
            let (st, out) = api::cancel_booking(cx, conn, s, id).await;
            Ran { answered: out.is_some(), booked: false, spent: false, retries: st.retries }
        }
        Op::TopUp { user } => {
            let (st, out) = api::top_up_wallet(cx, conn, s, *user, PRICE).await;
            if matches!(out, Some(Ok(_))) {
                paid_in.fetch_add(PRICE, Ordering::Relaxed);
            }
            Ran { answered: out.is_some(), booked: false, spent: false, retries: st.retries }
        }
        Op::Schedule { room, day } => {
            let (st, out) = api::room_schedule(cx, conn, s, *room, *day).await;
            Ran { answered: out.is_some(), booked: false, spent: false, retries: st.retries }
        }
    }
}

async fn plain(url: &str) -> tokio_postgres::Client {
    let (client, conn) = tokio_postgres::connect(url, tokio_postgres::NoTls).await.expect("connect to Postgres");
    tokio::task::spawn_local(conn);
    client
}

fn seed(sc: &Scenario) -> String {
    let (rooms, coupons, first, cap) = (sc.rooms, sc.coupons, sc.first_coupon_cap, sc.coupon_cap);
    format!(
        "INSERT INTO users SELECT g, 'user' || g FROM generate_series(1, {USERS}) g;
         INSERT INTO wallets SELECT g, CASE WHEN g % {POOR_EVERY} = 0 THEN {PRICE} ELSE 1000000000 END FROM generate_series(1, {USERS}) g;
         INSERT INTO rooms SELECT g, 'room' || g, {PRICE}, true FROM generate_series(1, {rooms}) g;
         INSERT INTO coupons SELECT g, CASE WHEN g = 1 THEN {first} ELSE {cap} END, 0, 15 FROM generate_series(1, {coupons}) g;"
    )
}

/// One mode's run: `workers` threads, each with its own connection, for the warm-up and then the
/// measured time.
fn load(url: &str, how: How, o: &Opts, cx: &Arc<Cx>, paid_in: &Arc<AtomicI64>) -> (Tally, f64) {
    let start = Instant::now();
    let from = start + Duration::from_secs(o.warmup);
    let until = from + Duration::from_secs(o.seconds);
    let threads: Vec<_> = (0..o.workers)
        .map(|w| {
            let (url, cx, paid_in, rtt, sc) = (url.to_string(), cx.clone(), paid_in.clone(), o.rtt, o.scenario);
            std::thread::spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("a runtime");
                tokio::task::LocalSet::new().block_on(&rt, async move {
                    let mut worker = Worker { rng: Rng(0x9E37_79B9_7F4A_7C15 ^ ((w as u64 + 1) << 32)), id: w + 1, n: 0, mine: vec![] };
                    let mut tally = Tally::default();
                    let mut db = match how {
                        How::Ref(_) => Some(plain(&url).await),
                        How::Mithaq(_) => None,
                    };
                    let mut conn = match how {
                        How::Mithaq(_) => Some(Conn::connect(&url, rtt).await),
                        How::Ref(_) => None,
                    };
                    while Instant::now() < until {
                        let op = worker.op(&sc);
                        let t0 = Instant::now();
                        let ran = match how {
                            How::Ref(mode) => run_ref(db.as_mut().expect("a client"), mode, &op, &paid_in).await,
                            How::Mithaq(s) => run_mithaq(&cx, conn.as_mut().expect("a connection"), s, &op, &paid_in).await,
                        };
                        if let (true, Op::Book { id, .. }) = (ran.booked, &op) {
                            worker.mine.push(id.clone());
                        }
                        if t0 >= from {
                            tally.retries += ran.retries;
                            if ran.answered {
                                tally.done += 1;
                                tally.booked += ran.booked as u64;
                                tally.spent += ran.spent as u64;
                                tally.micros.push(t0.elapsed().as_micros().min(u32::MAX as u128) as u32);
                            } else {
                                tally.failed += 1;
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
        all.done += t.done;
        all.booked += t.booked;
        all.spent += t.spent;
        all.retries += t.retries;
        all.failed += t.failed;
        all.micros.extend(t.micros);
    }
    all.micros.sort_unstable();
    (all, o.seconds as f64)
}

fn percentile(sorted: &[u32], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    sorted[((sorted.len() - 1) as f64 * p) as usize] as f64 / 1000.0
}

fn main() -> std::process::ExitCode {
    let o = match opts() {
        Ok(ParsedOpts::Help) => {
            println!("{USAGE}");
            return std::process::ExitCode::SUCCESS;
        }
        Ok(ParsedOpts::Run(o)) => o,
        Err(e) => {
            eprintln!("mithaq-bench: {e}\n{USAGE}");
            return std::process::ExitCode::from(2);
        }
    };
    struct DirCleanup(Option<PathBuf>);
    impl Drop for DirCleanup {
        fn drop(&mut self) {
            if let Some(dir) = self.0.take() {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    }
    let external = std::env::var("DATABASE_URL").ok();
    let root = std::env::temp_dir().join(format!("mithaq-bench-pg-{}", std::process::id()));
    let _cleanup = external.is_none().then(|| {
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create bench temporary data directory");
        DirCleanup(Some(root.clone()))
    });
    let pg = external.is_none().then(|| Pg::start(&root.canonicalize().expect("the data directory"), o.port, true));
    if o.scenario.name == HOT_CAP.name {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| hot_cap::run(&o, pg.as_ref(), external.as_deref())));
        if let Some(pg) = &pg {
            pg.stop();
            let _ = std::fs::remove_dir_all(&root);
        }
        return if result.is_err() { std::process::ExitCode::FAILURE } else { std::process::ExitCode::SUCCESS };
    }
    let cx = Arc::new(mithaq_pg::context(&venue_desk::catalog(), venue_desk::deployment()));
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("a runtime");

    // `set_round_trip` makes the reference wait once per statement, as `Conn` does per round trip
    venue_ref_sql::set_round_trip(o.rtt);
    let sc = o.scenario;
    println!("scenario {}: {} workers, {} s measured after {} s warm-up, simulated round trip {} µs, fsync on", sc.name, o.workers, o.seconds, o.warmup, o.rtt.as_micros());
    let caps = if sc.first_coupon_cap == sc.coupon_cap { format!("of {} uses each", sc.coupon_cap) } else { format!("(the first of {} uses, the others of {})", sc.first_coupon_cap, sc.coupon_cap) };
    println!("{} rooms, {} popular days, {} coupons {caps}; of 100 requests {} cancel, {} top up, {} read a schedule, the rest book ({}% with a coupon); {}% of requests from {} users who can afford one booking\n", sc.rooms, sc.hot_days, sc.coupons, sc.cancel, sc.top_up, sc.schedule, sc.coupon_share, sc.tight_share, sc.tight_users);
    println!("| mode | req/s | p50 ms | p99 ms | booked | coupon spent | retries | failed | I1 double bookings | I2 coupons off | I3 negative wallets | I4 money lost or made |");
    println!("|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|");
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // a new cluster creates its first log segments as it goes, which slows whoever runs first:
        // one unmeasured pass takes that cost
        if let Some(pg) = &pg {
            pg.fresh_db("bench", &format!("{SCHEMA}\n{}", seed(&sc)));
            let prime = Opts { scenario: sc, seconds: 5, warmup: 0, workers: o.workers, rtt: Duration::ZERO, modes: vec![], port: o.port, parts: o.parts };
            venue_ref_sql::set_round_trip(Duration::ZERO);
            load(&pg.url("bench"), How::Ref(Mode::ForUpdate), &prime, &cx, &Arc::new(AtomicI64::new(0)));
            venue_ref_sql::set_round_trip(o.rtt);
        }
        for name in &o.modes {
            let how = how(name).expect("a checked mode");
            let schema = format!("{SCHEMA}\n{}", seed(&sc));
            let url = match (&pg, &external) {
                (Some(pg), _) => {
                    pg.fresh_db("bench", &schema);
                    pg.url("bench")
                }
                (None, Some(url)) => {
                    tokio::task::LocalSet::new().block_on(&rt, async {
                        let db = plain(url).await;
                        let reset = format!("DROP TABLE IF EXISTS bookings, coupons, rooms, wallets, users, mithaq_outbox CASCADE;\n{schema}\n{}", mithaq_pg::engine::RUNTIME_TABLES);
                        db.batch_execute(&reset).await.expect("reset the venue desk's tables");
                    });
                    url.clone()
                }
                (None, None) => unreachable!(),
            };
            let paid_in = Arc::new(AtomicI64::new(0));
            // with no protection the tables break, and a deed that meets two bookings of one room
            // reports the defect by a panic the runtime turns into a fault: counted, not printed
            let quiet = matches!(how, How::Mithaq(Strategy::Unprotected));
            if quiet {
                std::panic::set_hook(Box::new(|_| {}));
            }
            let (t, secs) = load(&url, how, &o, &cx, &paid_in);
            if quiet {
                let _ = std::panic::take_hook();
            }
            // the audit: every invariant query counts its violations
            let broken: Vec<i64> = tokio::task::LocalSet::new().block_on(&rt, async {
                let db = plain(&url).await;
                let seeded: i64 = (USERS - USERS / POOR_EVERY) * 1_000_000_000 + (USERS / POOR_EVERY) * PRICE;
                let total = seeded + paid_in.load(Ordering::Relaxed);
                let mut out = vec![];
                for (_, sql) in INVARIANTS {
                    let row = if sql.contains("$1") { db.query_one(*sql, &[&total]).await } else { db.query_one(*sql, &[]).await };
                    out.push(row.expect("an invariant query").get::<_, i64>(0));
                }
                out
            });
            println!(
                "| {name} | {:.0} | {:.2} | {:.2} | {} | {} | {} | {} | {} | {} | {} | {} |",
                t.done as f64 / secs,
                percentile(&t.micros, 0.50),
                percentile(&t.micros, 0.99),
                t.booked,
                t.spent,
                t.retries,
                t.failed,
                broken[0],
                broken[1],
                broken[2],
                if broken[3] == 0 { "no" } else { "YES" }
            );
        }
    }));
    if let Some(pg) = &pg {
        pg.stop();
        let _ = std::fs::remove_dir_all(&root);
    }
    if result.is_err() {
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}
