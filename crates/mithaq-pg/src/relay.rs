//! The relay on Postgres: it sends the steps a committed opener owes (the rows of
//! `mithaq_outbox`) to their outside stores and runs the deeds that end them. What to do with each
//! row is decided by `mithaq_runtime::relay`, which knows no store; this module claims the rows,
//! calls the adapters, runs the ending deeds and records the answers.
//!
//! ```ignore
//! let app = Records::connect(pool).with(gateway).await?;
//! let relay = app.relay();      // runs each ending deed whose request implements `FromEnded`
//! let stop = relay.stopper();
//! let thread = relay.spawn();    // its own thread, in the application's process
//! // ..
//! stop.stop();                   // the loop ends after its current pass
//! thread.join().unwrap()?;      // Err: the relay may not start ([`Relay::check`])
//! ```
//!
//! A deed's run is not `Send` (its records are shared by `Rc`), so neither is [`Relay::run`]: on a
//! runtime of the application's own, run it with `tokio::task::spawn_local(relay.run())` inside a
//! `LocalSet`, as `app.run(..)` is. A worker binary is the same call: connect, `relay()`, `run()`.
//!
//! The relay finds the ending deeds itself: an effect's plan names them, and of the deeds in
//! `app!` it runs those whose request implements [`FromEnded`]. Any other ending
//! is the application's (a webhook handler calls `app.run(confirm_payment, req)`), and
//! [`Relay::left_to_app`] lists them. A row so left waits for its next bound (`flag_stuck` a day on,
//! which the deed's own precondition refuses once the application ended it).
//!
//! # How the relay meets the assumptions of `docs/ASSUMPTIONS.md`
//!
//! - `relayRunsOnlyOwed`: the relay sends only rows of `mithaq_outbox`, and a row is written only
//!   by the landing of its opener, in the same transaction as its decision and mark: a request
//!   that rolls back leaves no row. Each row is sent as its own `op` of its own `kind` at its own
//!   `key`, as recorded: an insert, a delete, or a replace (`set`, `upsert`), the last naming a
//!   version only where the step's field `version` holds one. For an effect planned
//!   `give_up_after(d)` each landing names its deadline (`opened_at + d`), which a store declared
//!   `honours_deadline` keeps: from the deadline on, a landing sent is a resend the store makes
//!   nothing new of (or the record is read by key instead, at a store not `once_per_key`). Under
//!   `cancel_first()`, a cancel by the key (`Landing::Cancel`) is sent after the step's silence.
//! - `sagaStepLands`: an owed row is claimed again until it is answered: after silence under forward
//!   recovery at `next_at` (the declared lease later), and after a relay died holding it once its
//!   claim's lease (`claimed_until`, [`Relay::holding`]) passed. Two relays never hold one row at
//!   once: the claim is `FOR UPDATE SKIP LOCKED`, and a claimed row is skipped until its lease ends.
//! - `providerAnswersOnceInBound` (the store's half): a resend is the same step under the same key,
//!   so a store declared `once_per_key` acts at most once per instance (checked at startup against
//!   the adapter's offer). A resend happens only after silence, or after a claim's lease ran out
//!   with no answer recorded (a relay that died). A live relay's send always ends inside its
//!   row's hold: it is cut at the send timeout ([`Relay::send_timeout`], the hold minus 5 s, from
//!   the moment the pass claimed its rows) and taken as silence; a send is not started when less
//!   of that time is left than the adapter's own bound (`OutsideStore::answers_within`); and
//!   [`Relay::check`] refuses to start where an adapter declares a bound not under the send timeout.
//!   Silence is recorded and never taken as an answer: under `keep_asking`, `give_up_after` and
//!   `cancel_first` an ending at a bound does not run on an unanswered row
//!   (`mithaq_runtime::relay::asks_before_ending`); the row is asked again (the resend, the ask
//!   from the deadline, the cancel) and ends on the store's answer, late where it stays silent.
//! - `sagaEndingRequested` and `sagaHelpersTimely`: on each answer the relay requests the ending
//!   the plan names (a completion on landing, a compensation on rejection), and on each pass the
//!   ending whose bound came (`flag_stuck` after its 86 400 s). Bounds are measured from the
//!   opener's commit (`opened_at`), so an ending runs at most one pass interval
//!   ([`Relay::every`]), plus a send in flight on its row (at most the send timeout), after its
//!   bound. These hold for the endings the relay can run; the others are the application's to
//!   request.
//! - A bound's ending never runs while its row's step is in flight: both run only in a pass that
//!   holds the row's claim (`CLAIM` skips a row whose `claimed_until` is still ahead), the pass
//!   decides a due bound before a send (`mithaq_runtime::relay::act`), and a send ends inside the
//!   hold (above). So when an ending runs, the answer of every send of its row is recorded:
//!   landed, rejected, or silence. [`Relay::check`] also refuses an effect whose bound leaves no
//!   room for the hold (`B >= hold + lease` under `keep_asking`, else `B > hold`).
//! - `ActsForAfterDecided` and `NoActsForWhileHeld`: the relay reads only committed rows, so it
//!   acts for a request only after that request's commit, which released every lock it held. An
//!   ending deed is an ordinary request with its own locks.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use mithaq::hooks::Ended;
#[cfg(doc)]
use mithaq::hooks::FromEnded;
use mithaq::inspect::{kind_info, Isolation, Value};
use mithaq::{AppSpec, Deed, EachDeed, Rejection as _};
use mithaq_runtime::outside::Answer;
use mithaq_runtime::relay::{act, after, answered, bounds_fit, landing, left, next_bound, read_answer, reads_instead, send_timeout_us, Act, Row, SagaDecl, State, SEND_MARGIN_US};

use crate::app::PgApp;
use crate::conn::Pool;
use crate::pg::{Cx, Strategy};

/// One claim: the rows due at `$3` (µs since the Unix epoch), not held by a live claim, taken for
/// `$1` until `$2`. `SKIP LOCKED`: a row another relay is claiming at this moment is left to it.
const CLAIM: &str = "UPDATE mithaq_outbox o SET claimed_by = $1, claimed_until = 'epoch'::timestamptz + $2::int8 * interval '1 microsecond'
FROM (SELECT id FROM mithaq_outbox
      WHERE state <> 'ended' AND next_at <= 'epoch'::timestamptz + $3::int8 * interval '1 microsecond'
        AND (claimed_until IS NULL OR claimed_until <= 'epoch'::timestamptz + $3::int8 * interval '1 microsecond')
      ORDER BY next_at, id LIMIT $4 FOR UPDATE SKIP LOCKED) due
WHERE o.id = due.id
RETURNING o.id, o.saga, o.kind, o.op, o.key, o.fields, o.mark_key, o.state, o.attempts, (extract(epoch FROM o.opened_at) * 1000000)::int8, o.last";

/// What a pass decided for one row (`$4`: µs, or `NULL`), written only while the claim is still
/// this relay's.
const RECORD: &str = "UPDATE mithaq_outbox SET state = $3, next_at = 'epoch'::timestamptz + $4::int8 * interval '1 microsecond', attempts = attempts + $5, last = $6, claimed_by = NULL, claimed_until = NULL
WHERE id = $1 AND claimed_by = $2";

/// An ending deed as the relay runs it: its request built from what the relay knows, or `None`.
type Runner = Box<dyn for<'a> Fn(&'a Cx, &'a Pool, &'a Ended) -> Pin<Box<dyn Future<Output = Option<Result<String, String>>> + 'a>> + Send + Sync>;

/// What one pass ([`Relay::step`]) did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Stepped {
    /// Rows claimed.
    pub claimed: usize,
    /// Steps sent to an outside store.
    pub sent: usize,
    /// Ending deeds run (accepted or refused).
    pub ran: usize,
    /// Rows whose relay part is over.
    pub ended: usize,
    /// What went wrong, one line per row (a missing adapter, a deed's fault); those rows are
    /// looked at again a lease later.
    pub faults: Vec<String>,
}

/// Stops a running [`Relay::run`] after its current pass.
#[derive(Clone)]
pub struct Stop(Arc<(AtomicBool, tokio::sync::Notify)>);

impl Stop {
    /// Asks the loop to stop; it ends after the pass it is in.
    pub fn stop(&self) {
        self.0 .0.store(true, Ordering::SeqCst);
        self.0 .1.notify_one();
    }
}

/// The relay of one application: [`PgApp::relay`].
pub struct Relay {
    pool: Pool,
    cx: Arc<Cx>,
    plans: BTreeMap<&'static str, SagaDecl>,
    runners: BTreeMap<&'static str, Runner>,
    me: String,
    hold_us: i64,
    batch: i64,
    every: std::time::Duration,
    stop: Stop,
}

static RELAYS: AtomicU64 = AtomicU64::new(0);

impl<S: AppSpec> PgApp<S> {
    /// The application's relay: it runs every ending deed of `app!` whose request implements
    /// [`FromEnded`]. Each call makes a relay with its own name: several may run at once, in one
    /// process or several.
    pub fn relay(&self) -> Relay {
        let traces: Vec<mithaq::inspect::DeedTrace> = S::catalog().deeds.iter().map(|d| (d.trace_paths)(20_000)).collect();
        let plans = mithaq_planner::export::sagas::declarations(&traces).into_iter().map(|d| (d.name, d)).collect();
        let me = format!("relay-{}-{}", std::process::id(), RELAYS.fetch_add(1, Ordering::SeqCst));
        let mut runners = Runners(BTreeMap::new());
        S::each_deed(&mut runners);
        Relay { pool: self.pool().clone(), cx: self.cx().clone(), plans, runners: runners.0, me, hold_us: 30_000_000, batch: 64, every: std::time::Duration::from_secs(1), stop: Stop(Default::default()) }
    }
}

/// The deeds whose request the relay can build ([`Deed::from_ended`]), each as a [`Runner`].
struct Runners(BTreeMap<&'static str, Runner>);

impl EachDeed for Runners {
    fn deed<D: Deed>(&mut self) {
        let Some(build) = D::from_ended() else { return };
        let run: Runner = Box::new(move |cx, pool, e| {
            Box::pin(async move {
                let r = build(e)?;
                let strat = match D::ISOLATION {
                    Isolation::Planned => Strategy::Planned,
                    Isolation::Serializable => Strategy::Serializable,
                };
                let mut conn = pool.take().await;
                let (stats, out) = crate::pg::execute::<D>(cx, &mut conn, &r, strat).await;
                Some(match out {
                    Some(Ok(_)) => Ok(format!("{} ran", D::NAME)),
                    Some(Err(rej)) => Ok(format!("{} refused {}", D::NAME, rej.code())),
                    None => Err(format!("{}: {}", D::NAME, stats.fault.unwrap_or_else(|| "no answer".into()))),
                })
            })
        });
        self.0.insert(D::NAME, run);
    }
}

impl Relay {
    /// How long a claim holds a row (default 30 s): a relay that dies while sending leaves the row
    /// to another after this. Every send is cut at the send timeout, the hold minus 5 s
    /// ([`Relay::send_timeout`]), so it is answered or taken as silence while its row is held.
    pub fn holding(mut self, d: std::time::Duration) -> Self {
        self.hold_us = d.as_micros() as i64;
        self
    }

    /// How many rows one pass claims at most (default 64).
    pub fn claiming(mut self, rows: i64) -> Self {
        self.batch = rows;
        self
    }

    /// The wait between two passes of [`Relay::run`] (default 1 s).
    pub fn every(mut self, d: std::time::Duration) -> Self {
        self.every = d;
        self
    }

    /// The ending deeds the effects' plans name that this relay does not run (their request does
    /// not implement [`FromEnded`]): the application requests them.
    pub fn left_to_app(&self) -> Vec<&str> {
        let mut out: Vec<&str> = self.plans.values().flat_map(|p| p.endings.iter().map(|e| e.deed.as_str()).chain(p.undetermined.map(|u| u.0))).filter(|d| !self.runners.contains_key(d)).collect();
        out.sort();
        out.dedup();
        out
    }

    /// The send timeout: the hold ([`Relay::holding`]) minus a fixed margin of 5 s
    /// (`mithaq_runtime::relay::SEND_MARGIN_US`). A send not answered by then is silence. The
    /// sends of one pass share it: their rows were claimed together, so a send starts only while
    /// the time left of it covers the adapter's own bound (`OutsideStore::answers_within`).
    pub fn send_timeout(&self) -> std::time::Duration {
        std::time::Duration::from_micros(send_timeout_us(self.hold_us).max(0) as u64)
    }

    /// Whether this relay may start, as [`Relay::run`] and [`Relay::step`] check: a send timeout
    /// above zero (a hold above 5 s), no adapter declaring it may answer only after the send
    /// timeout, every `give_up_after` effect's adapter offering `once_per_key` or `readable` (it is
    /// asked from the deadline), and every effect's bound leaving room for the hold
    /// (`mithaq_runtime::relay::bounds_fit`: `B >= hold + lease` under `keep_asking(lease)`, else
    /// `B > hold`). `Err`: why, naming the values.
    pub fn check(&self) -> Result<(), String> {
        if self.hold_us <= SEND_MARGIN_US {
            return Err(format!("the relay holds rows for {:?}, not more than its 5 s margin: no time is left for a send (`Relay::holding`)", std::time::Duration::from_micros(self.hold_us.max(0) as u64)));
        }
        self.cx.outside.check_send_timeout(self.send_timeout())?;
        for p in self.plans.values().filter(|p| p.deadline_us.is_some()) {
            let arena = kind_info(&p.step_kind).map(|k| k.arena).ok_or_else(|| format!("no kind `{}`", p.step_kind))?;
            let offer = self.cx.outside.get(arena)?.offer();
            let gives = |one: mithaq::Promises| mithaq_planner::lacks(one, &offer).is_empty();
            if !gives(mithaq::Promises { once_per_key: true, ..Default::default() }) && !gives(mithaq::Promises { readable: true, ..Default::default() }) {
                return Err(format!("the effect `{}` gives up after a deadline at `{arena}`, whose adapter offers neither `once_per_key` nor `readable`: after the deadline the relay could not ask whether the step was made", p.name));
            }
        }
        self.plans.values().try_for_each(|p| bounds_fit(p, self.hold_us))
    }

    /// A handle that stops [`Relay::run`].
    pub fn stopper(&self) -> Stop {
        self.stop.clone()
    }

    /// Passes until stopped, each at the wall clock's time, [`Relay::every`] apart. A pass that
    /// fails (the database is away) is tried again at the next. `Err` without a pass where the
    /// relay may not start ([`Relay::check`]).
    pub async fn run(self) -> Result<(), String> {
        self.check()?;
        while !self.stop.0 .0.load(Ordering::SeqCst) {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_micros() as i64).unwrap_or(0);
            let _ = self.step(now).await;
            tokio::select! {
                _ = tokio::time::sleep(self.every) => {}
                _ = self.stop.0 .1.notified() => {}
            }
        }
        Ok(())
    }

    /// Runs [`Relay::run`] on a thread of its own, with a single-threaded runtime: the default way
    /// to run it beside the application. It ends when stopped ([`Relay::stopper`]), or at once
    /// with [`Relay::run`]'s `Err` where the relay may not start.
    pub fn spawn(self) -> std::thread::JoinHandle<Result<(), String>> {
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("the relay's runtime");
            tokio::task::LocalSet::new().block_on(&rt, self.run())
        })
    }

    /// One pass at `now` (µs since the Unix epoch; a test gives its own clock): claims the rows due,
    /// and for each sends its step or runs its ending, and records what it did. `Err` without a
    /// claim where the relay may not start ([`Relay::check`]).
    pub async fn step(&self, now: i64) -> Result<Stepped, String> {
        self.check()?;
        let db = self.pool.get_client().await?;
        let rows = db.query(CLAIM, &[&self.me, &(now + self.hold_us), &now, &self.batch]).await.map_err(|e| format!("claim: {e}"))?;
        // the rows' claims began here: every send of this pass ends by `claimed + send_timeout`
        let claimed = std::time::Instant::now();
        let mut st = Stepped { claimed: rows.len(), ..Default::default() };
        for r in rows {
            let text = |i: usize| -> String { r.get::<_, Option<String>>(i).unwrap_or_default() };
            let vals = |i: usize| -> Vec<(String, Value)> { serde_json::from_str(&text(i)).unwrap_or_default() };
            let mut row = Row { id: r.get(0), saga: text(1), kind: text(2), op: text(3), key: vals(4), fields: vals(5), mark: vals(6), state: State::parse(&text(7)).unwrap_or(State::Owed), attempts: r.get(8), opened_at: r.get(9) };
            let mut last = text(10);
            let (state, next, sent) = match self.plans.get(row.saga.as_str()) {
                // a step written without a declaration: nothing says how it ends
                None => {
                    st.faults.push(format!("row {}: no effect declares `{}`", row.id, row.saga));
                    (row.state, None, 0)
                }
                Some(plan) => {
                    let mut sent = 0;
                    let mut todo = act(plan, &row, last.strip_prefix("rejected: ").unwrap_or(""), now);
                    if todo == Act::Send {
                        let answer = match self.send(plan, &row, now, claimed).await {
                            Ok(Some(a)) => Ok(a),
                            Err(e) => Err(e),
                            // the pass's time ran out before this send: the row goes back as it
                            // was, to the next pass
                            Ok(None) => {
                                db.execute(RECORD, &[&row.id, &self.me, &row.state.as_str(), &Some(now), &0i32, &last]).await.map_err(|e| format!("record row {}: {e}", row.id))?;
                                continue;
                            }
                        };
                        sent = 1;
                        last = match &answer {
                            Ok(Answer::Landed) => "landed".into(),
                            Ok(Answer::Rejected(why)) => format!("rejected: {why}"),
                            Ok(Answer::Silence) => "silence".into(),
                            Err(e) => e.clone(),
                        };
                        let (s, next) = match &answer {
                            Ok(a) => after(plan, &row, a, now, self.hold_us),
                            Err(e) => {
                                st.faults.push(format!("row {}: {e}", row.id));
                                (State::Owed, Some(now + self.hold_us))
                            }
                        };
                        row.state = s;
                        todo = match s {
                            State::Owed | State::Ended | State::Silent => Act::Wait(s, next),
                            _ => act(plan, &row, last.strip_prefix("rejected: ").unwrap_or(""), now),
                        };
                    }
                    let (s, next) = match todo {
                        Act::Send => unreachable!("sent above"),
                        Act::Wait(s, next) => (s, next),
                        Act::End(deed, outcome) => {
                            let e = Ended { outcome: outcome.clone(), mark: row.mark.clone(), at_us: now };
                            let ran = match self.runners.get(deed.as_str()) {
                                Some(run) => run(&self.cx, &self.pool, &e).await,
                                None => None,
                            };
                            match ran {
                                Some(Ok(what)) => {
                                    st.ran += 1;
                                    last = what;
                                    (State::Ended, None)
                                }
                                // the database or the deed failed: the same ending, a lease later
                                Some(Err(fault)) => {
                                    st.faults.push(format!("row {}: {fault}", row.id));
                                    (left(&row, &outcome), Some(now + self.hold_us))
                                }
                                // the application's to end; the next bound still runs
                                None => {
                                    let s = left(&row, &outcome);
                                    (s, next_bound(plan, row.opened_at, s, now))
                                }
                            }
                        }
                    };
                    (s, next, sent)
                }
            };
            st.sent += sent as usize;
            st.ended += (state == State::Ended) as usize;
            db.execute(RECORD, &[&row.id, &self.me, &state.as_str(), &next, &sent, &last]).await.map_err(|e| format!("record row {}: {e}", row.id))?;
        }
        Ok(st)
    }

    /// The row's step, as its adapter's landing (`mithaq_runtime::relay::landing`, naming the
    /// plan's deadline where it has one; a silent `cancel_first` row's cancel), sent and waited for
    /// until `claimed` plus the send timeout: no answer by then is silence. From a `give_up_after`
    /// deadline on, at a store not `once_per_key`, the record is read by key instead
    /// (`reads_instead`). The answer is the step's (`answered`: a cancel's translated). `None`:
    /// not sent, too little of that time is left (less than the adapter's own bound, or none).
    async fn send(&self, plan: &SagaDecl, row: &Row, now: i64, claimed: std::time::Instant) -> Result<Option<Answer>, String> {
        let arena = kind_info(&row.kind).map(|k| k.arena).ok_or_else(|| format!("no kind `{}`", row.kind))?;
        let adapter = self.cx.outside.get(arena)?;
        let landing = landing(plan, row)?;
        // the kind's checks, kept by its own keeper: a record that fails one is refused here, and
        // the adapter is not called
        if let Some(code) = mithaq_runtime::cx::outside_check(&self.cx, &landing) {
            return Ok(Some(Answer::Rejected(code.into())));
        }
        let left = self.send_timeout().saturating_sub(claimed.elapsed());
        if left.is_zero() || adapter.answers_within().is_some_and(|b| left < b) {
            return Ok(None);
        }
        if reads_instead(plan, row, now) {
            let read = tokio::time::timeout(left, adapter.read(&row.kind, &row.key, now)).await.unwrap_or_else(|_| Err("no answer".into()));
            return Ok(Some(read_answer(&landing, read)));
        }
        let answer = tokio::time::timeout(left, adapter.land(landing.clone(), now)).await.unwrap_or(Answer::Silence);
        Ok(Some(answered(&landing, answer)))
    }
}
