//! The relay's decisions, whatever the store: what to do with an owed step now, and after the other
//! store's answer. A store's relay (`mithaq_pg::relay`) claims the rows, sends, runs the ending
//! deeds and records what these functions decide; nothing here names a store.
//!
//! An owed step is a row its opener's commit wrote (the outbox). Its plan is the effect's
//! declaration as the catalog's traces show it ([`SagaDecl`]): the absent form, the lease, the
//! endings and their bounds. *Example*, `PayForBooking`: forward recovery with a 30 s lease, ended by
//! `confirm_payment` on landing, undone by `cancel_unpaid_booking` on a decline, flagged by
//! `flag_stuck` a day after it opened.
//!
//! | Answer | `keep_asking` | `give_up_after(d)` | `cancel_first` | `nothing_to_undo` |
//! |---|---|---|---|---|
//! | `Landed` | run the first completion | the same | the same | the same; none: the instance ends as the step lands |
//! | `Rejected` | run the compensation | the same | the same | the same; none: recorded, left to the endings' bounds |
//! | `Silence` | send again after the lease, under the same key | wait for the deadline; from it, ask once more under the same key (or read the record by key), again after each silence | send a cancel by the key (next pass), again after each silence | left to the endings' bounds |
//!
//! Silence is never an answer: under the first three forms an ending at a bound does not run on a
//! row still unanswered ([`asks_before_ending`]); the row is asked again and ends on the answer.
//! A cancel's answer is the step's: the cancel stood, the step is refused; the cancel was refused,
//! the step landed first ([`answered`]).
//!
//! Before sending, a bound that came first wins ([`due`]): the undetermined ending at its bound
//! while the instance is open, a bounded completion at its bound, a bounded compensation at its
//! bound unless the step landed; the last two not on an unanswered row of a form that asks.

use mithaq::inspect::Value;
use mithaq::hooks::EndedAs;
pub use mithaq_planner::export::sagas::SagaDecl;

use crate::outside::{Answer, Fields, Landing};

/// What the relay keeps between its send timeout and its row hold (`Relay::holding`): the send
/// timeout is the hold minus this. It covers what a send's answer still needs before the row is
/// released (recording it, one round trip) and the drift between the clocks of two relays (a claim's
/// end is one relay's clock, read by another's): neither grows with the hold, so the margin is a
/// fixed time, not a fraction.
pub const SEND_MARGIN_US: i64 = 5_000_000;

/// The relay's send timeout under the row hold `hold_us`: every send to an outside store is cut
/// (taken as silence) after it.
pub fn send_timeout_us(hold_us: i64) -> i64 {
    hold_us - SEND_MARGIN_US
}

/// Do the bounds of `plan` leave room for the relay holding rows `hold_us`? Every bound `B` (a
/// `done_within`, `undone_within`, `give_up_after` or `stuck_after`) is at least the hold plus the
/// lease where the plan asks again (`keep_asking(lease)`: `B >= H + lease`), else longer than the
/// hold (`B > H`): a send started before the bound is answered, or taken as silence, while its row
/// is held. Checked as the relay starts; the message names both values.
pub fn bounds_fit(plan: &SagaDecl, hold_us: i64) -> Result<(), String> {
    let mut named: Vec<(String, i64)> = plan.endings.iter().filter(|e| !e.observed && e.within_us > 0).map(|e| (format!("{} `{}`", if e.completion { "done_within" } else { "undone_within" }, e.deed), e.within_us)).collect();
    named.extend(plan.undetermined.map(|(d, s)| (format!("stuck_after `{d}`"), s * 1_000_000)));
    named.extend(plan.deadline_us.map(|d| ("give_up_after".to_string(), d)));
    let s = |us: i64| format!("{} s", us as f64 / 1e6);
    // an ending at a bound waits for an answer the relay asks for only from the deadline
    // (`give_up_after`), or after the step's silence (`cancel_first`, the cancel): its bound leaves
    // room for that ask
    let asked_from = plan.deadline_us.map(|d| (d, "the deadline of `give_up_after`")).or(plan.cancel.then_some((hold_us, "the step's own send (`cancel_first`)")));
    if let Some((from, after_what)) = asked_from {
        if let Some((what, b)) = named.iter().find(|(w, b)| w.contains("done_within") && *b < from + hold_us) {
            return Err(format!("the effect `{}` bounds {what} at {}, under {after_what} at {} plus the relay's row hold of {}: the store is asked from then, and its answer could come after the bound; lengthen the bound or hold rows for less (`Relay::holding`)", plan.name, s(*b), s(from), s(hold_us)));
        }
    }
    for (what, b) in named {
        let lease = plan.lease_us.filter(|_| plan.forward);
        let fits = match lease {
            Some(l) => b >= hold_us + l,
            None => b > hold_us,
        };
        if !fits {
            return Err(match lease {
                Some(l) => format!("the effect `{}` bounds {what} at {}, under the relay's row hold of {} plus its lease of {} (`keep_asking`): a bound must be at least the hold plus the lease, so a send and its retry are answered before it; lengthen the bound or hold rows for less (`Relay::holding`)", plan.name, s(b), s(hold_us), s(l)),
                None => format!("the effect `{}` bounds {what} at {}, not longer than the relay's row hold of {}: a send started before the bound could still be unanswered at it; lengthen the bound or hold rows for less (`Relay::holding`)", plan.name, s(b), s(hold_us)),
            });
        }
    }
    Ok(())
}

/// Where an owed row stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// To send (again).
    Owed,
    /// The step landed; its ending is the application's or a bound's.
    Landed,
    /// The other store refused the step; its ending is the application's or a bound's.
    Rejected,
    /// No answer, and the plan sends no more: its ending is the application's or a bound's.
    Silent,
    /// The relay's part is over: an ending deed ran (accepted or refused), or the step landed with
    /// no ending to run.
    Ended,
}

impl State {
    /// The state as the outbox row stores it.
    pub fn as_str(self) -> &'static str {
        match self {
            State::Owed => "owed",
            State::Landed => "landed",
            State::Rejected => "rejected",
            State::Silent => "silent",
            State::Ended => "ended",
        }
    }

    /// The state a row stores.
    pub fn parse(s: &str) -> Option<State> {
        [State::Owed, State::Landed, State::Rejected, State::Silent, State::Ended].into_iter().find(|x| x.as_str() == s)
    }
}

/// One owed row as the relay reads it.
#[derive(Clone, Debug)]
pub struct Row {
    pub id: i64,
    /// The effect's declaration (its type's name): the key of its plan.
    pub saga: String,
    pub kind: String,
    pub op: String,
    pub key: Vec<(String, Value)>,
    pub fields: Vec<(String, Value)>,
    /// The mark's key, empty where the step has no mark.
    pub mark: Vec<(String, Value)>,
    pub state: State,
    pub attempts: i32,
    /// When its opener committed (µs).
    pub opened_at: i64,
}

/// What a claimed row's relay does next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Act {
    /// Send the step to the other store.
    Send,
    /// Run this ending deed with this outcome.
    End(String, EndedAs),
    /// Nothing now: the row is in this state until `next` (µs; `None`: until the application ends it).
    Wait(State, Option<i64>),
}

/// The bounds of `plan` from `opened`, each with its deed, its outcome, and whether a landed step
/// still takes it.
fn bounds(plan: &SagaDecl, opened: i64) -> Vec<(i64, &str, EndedAs, bool)> {
    let mut out: Vec<(i64, &str, EndedAs, bool)> = plan.endings.iter().filter(|e| !e.observed && e.within_us > 0).map(|e| (opened + e.within_us, e.deed.as_str(), EndedAs::AtBound, e.completion)).collect();
    if let Some((d, s)) = plan.undetermined {
        out.push((opened + s * 1_000_000, d, EndedAs::Stuck, true));
    }
    out.sort_by_key(|b| b.0);
    out
}

/// Does `plan` ask the store before an ending at a bound? Every answer to silence but
/// `nothing_to_undo` does: `keep_asking` sends again, `give_up_after` asks once more from its
/// deadline, `cancel_first` sends the cancel. A row of such a plan still unanswered (`Owed`,
/// `Silent`) runs no ending at a bound but the stuck one: it ends on the store's answer.
pub fn asks_before_ending(plan: &SagaDecl) -> bool {
    plan.forward || plan.deadline_us.is_some() || plan.cancel
}

/// Does a row in `state` take the ending of outcome `o` at its bound? A compensation's bound is
/// skipped once the step landed; an ending at a bound, on a row still unanswered where the plan
/// asks first ([`asks_before_ending`]).
fn takes(plan: &SagaDecl, state: State, o: &EndedAs, after_landing: bool) -> bool {
    (after_landing || state != State::Landed) && !(*o == EndedAs::AtBound && matches!(state, State::Owed | State::Silent) && asks_before_ending(plan))
}

/// The ending whose bound came by `now`, the earliest first, that the row takes: a compensation's
/// bound is skipped once the step landed, and an ending at a bound on a row still unanswered where
/// the plan asks first ([`asks_before_ending`]).
pub fn due(plan: &SagaDecl, row: &Row, now: i64) -> Option<(String, EndedAs)> {
    bounds(plan, row.opened_at).into_iter().find(|(at, _, o, after_landing)| *at <= now && takes(plan, row.state, o, *after_landing)).map(|(_, d, o, _)| (d.to_string(), o))
}

/// The earliest bound after `now` that could still run (for a row waiting in `state`).
pub fn next_bound(plan: &SagaDecl, opened: i64, state: State, now: i64) -> Option<i64> {
    bounds(plan, opened).into_iter().find(|(at, _, o, after_landing)| *at > now && takes(plan, state, o, *after_landing)).map(|b| b.0)
}

/// The first completion (`true`) or compensation (`false`) of `plan`.
fn ending(plan: &SagaDecl, completion: bool) -> Option<String> {
    plan.endings.iter().find(|e| e.completion == completion).map(|e| e.deed.clone())
}

/// The instant from which the store makes no first commit of the row's step (µs): `opened_at + d`
/// for an effect planned `give_up_after(d)`, else none.
pub fn deadline(plan: &SagaDecl, row: &Row) -> Option<i64> {
    plan.deadline_us.map(|d| row.opened_at + d)
}

/// What a claimed row's relay does at `now`: a due bound (with the store's answer where the row
/// has one); else send a row still owed (from a
/// `give_up_after` deadline on, the same landing again: the store answers what it made and makes
/// nothing new); ask a silent row again where its plan says (`cancel_first`: the cancel;
/// `give_up_after`: from the deadline); else run the ending its state calls for (a completion once
/// landed, a compensation once refused, with the reason recorded in `why`); else wait for the next
/// bound, or the deadline.
pub fn act(plan: &SagaDecl, row: &Row, why: &str, now: i64) -> Act {
    if let Some((d, o)) = due(plan, row, now) {
        // a bound on a row the store answered: the deed is given the answer, not the bound
        let o = match (o, row.state) {
            (EndedAs::AtBound, State::Landed) => EndedAs::Landed,
            (EndedAs::AtBound, State::Rejected) => EndedAs::Rejected(why.to_string()),
            (o, _) => o,
        };
        return Act::End(d, o);
    }
    let wait = |s: State| Act::Wait(s, next_bound(plan, row.opened_at, s, now));
    match row.state {
        State::Owed => Act::Send,
        State::Silent if plan.cancel || deadline(plan, row).is_some_and(|d| now >= d) => Act::Send,
        // before the deadline: wait for it (or an earlier bound that runs on silence, `stuck_after`)
        State::Silent => match deadline(plan, row) {
            Some(d) => Act::Wait(State::Silent, Some(next_bound(plan, row.opened_at, State::Silent, now).map_or(d, |b| b.min(d)))),
            None => wait(State::Silent),
        },
        State::Landed => ending(plan, true).map_or(wait(State::Landed), |d| Act::End(d, EndedAs::Landed)),
        State::Rejected => ending(plan, false).map_or(wait(State::Rejected), |d| Act::End(d, EndedAs::Rejected(why.to_string()))),
        s => wait(s),
    }
}

/// The row's step as its store's [`Landing`]: its own `op` of its `kind` at its `key`, naming the
/// plan's deadline ([`deadline`]). A replace (`set`, `upsert`) names a version only where the
/// step's field `version` holds one. A silent row of a `cancel_first` plan: the cancel by its key.
/// `Err`: an op no outside store makes.
pub fn landing(plan: &SagaDecl, row: &Row) -> Result<Landing, String> {
    let (kind, key, deadline) = (row.kind.clone(), row.key.clone(), deadline(plan, row));
    if plan.cancel && row.state == State::Silent {
        return Ok(Landing::Cancel { kind, key });
    }
    Ok(match row.op.as_str() {
        "insert" | "insert_or_nothing" | "insert_or_same" => Landing::Insert { kind, key, values: row.fields.clone(), deadline },
        "delete" | "delete_if_present" => Landing::Delete { kind, key, deadline },
        // a replace (`File::put(..)`, `File::at(k).set(..)`): whatever is there, or only at the
        // version the step names in its field `version`; a step naming that field without a
        // version (the record read had none) is a fault, never a blind replace: the checker may
        // have credited the step as kept where it lands (`ifVersion`)
        "set" | "upsert" => {
            let version = match row.fields.iter().find(|(f, _)| f == "version") {
                None => None,
                Some((_, Value::Text(t))) => Some(t.clone()),
                Some(_) => return Err(format!("replace of {} names its field `version` without a version, so it cannot be made conditional", row.kind)),
            };
            let values = row.key.iter().chain(&row.fields).cloned().collect();
            Landing::Replace { kind, key, values, version, deadline }
        }
        op => return Err(format!("a step `{op}` of `{}` is no landing an outside store makes", row.kind)),
    })
}

/// The state a row is in after the other store's `answer` at `now` (the step's answer: a cancel's
/// is translated by [`answered`]), and when it is looked at again where that is not now;
/// `lease_us` is the wait before asking again where the plan declares no lease. A landing with no
/// completion to run ends the instance. Silence is recorded and asked about again: under
/// `cancel_first` the cancel goes on the next pass (again a lease later after its own silence);
/// under `give_up_after` the row is asked at the deadline (again a lease later from it on).
pub fn after(plan: &SagaDecl, row: &Row, answer: &Answer, now: i64, lease_us: i64) -> (State, Option<i64>) {
    let bound = next_bound(plan, row.opened_at, State::Silent, now);
    match answer {
        Answer::Landed if ending(plan, true).is_none() => (State::Ended, None),
        Answer::Landed => (State::Landed, None),
        Answer::Rejected(_) => (State::Rejected, None),
        Answer::Silence if plan.forward => (State::Owed, Some(now + plan.lease_us.unwrap_or(lease_us))),
        Answer::Silence if plan.cancel => (State::Silent, Some(if row.state == State::Owed { now } else { now + lease_us })),
        Answer::Silence => match deadline(plan, row) {
            Some(d) if now < d => (State::Silent, Some(bound.map_or(d, |b| b.min(d)))),
            Some(_) => (State::Silent, Some(now + lease_us)),
            None => (State::Silent, bound),
        },
    }
}

/// The step's answer, from the store's answer to `landing`: a cancel that stood refuses the step
/// (`Rejected("Cancelled: ..")`); a cancel refused means the step landed first; any other landing's
/// answer is the step's own.
pub fn answered(landing: &Landing, answer: Answer) -> Answer {
    match (landing, answer) {
        (Landing::Cancel { .. }, Answer::Landed) => Answer::Rejected("Cancelled: a cancel by the key stood, the step is not made".into()),
        (Landing::Cancel { .. }, Answer::Rejected(_)) => Answer::Landed,
        (_, a) => a,
    }
}

/// Does the relay read the step's record instead of sending it? From a `give_up_after` deadline
/// on, at a store not declared `once_per_key` (then declared `readable`: `TellsAfterDeadline`): a
/// resend there could act twice, a read cannot.
pub fn reads_instead(plan: &SagaDecl, row: &Row, now: i64) -> bool {
    deadline(plan, row).is_some_and(|d| now >= d) && !mithaq::inspect::kind_info(&row.kind).and_then(|k| k.outside).is_some_and(|o| o.promises.once_per_key)
}

/// The step's answer from a read by key of its record after its deadline ([`reads_instead`]): the
/// store made no first commit from the deadline on, so what the read shows is final. An insert
/// landed where the record is there, a delete where it is gone, a replace where the record holds
/// its values; else `PastDeadline`. A read with no answer is silence.
pub fn read_answer(landing: &Landing, read: Result<Option<Fields>, String>) -> Answer {
    let made = match (landing, read) {
        (_, Err(_)) | (Landing::Cancel { .. }, _) => return Answer::Silence,
        (Landing::Insert { .. }, Ok(found)) => found.is_some(),
        (Landing::Delete { .. }, Ok(found)) => found.is_none(),
        (Landing::Replace { values, .. }, Ok(found)) => found.is_some_and(|f| values.iter().all(|v| f.contains(v))),
    };
    if made {
        Answer::Landed
    } else {
        Answer::Rejected("PastDeadline: not made by its deadline (read by key)".into())
    }
}

/// The state a row is left in when its ending `outcome` cannot be run by the relay (no request is
/// built for its deed): the application's to end, or a later bound's.
pub fn left(row: &Row, outcome: &EndedAs) -> State {
    match outcome {
        EndedAs::Landed => State::Landed,
        EndedAs::Rejected(_) => State::Rejected,
        EndedAs::AtBound | EndedAs::Stuck if row.state == State::Owed => State::Silent,
        EndedAs::AtBound | EndedAs::Stuck => row.state,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mithaq::inspect::Ending;

    fn pay_for_booking() -> SagaDecl {
        SagaDecl {
            name: "PayForBooking",
            step_kind: "Charge".into(),
            mark_kind: Some("Payment".into()),
            lease_us: Some(30_000_000),
            forward: true,
            deadline_us: None,
            cancel: false,
            endings: vec![Ending { completion: true, deed: "confirm_payment".into(), within_us: 0, observed: true }, Ending { completion: false, deed: "cancel_unpaid_booking".into(), within_us: 0, observed: true }],
            open: &[],
            undetermined: Some(("flag_stuck", 86_400)),
            openers: Default::default(),
        }
    }

    fn row(state: State) -> Row {
        Row { id: 1, saga: "PayForBooking".into(), kind: "Charge".into(), op: "insert".into(), key: vec![], fields: vec![], mark: vec![], state, attempts: 0, opened_at: 1_000 }
    }

    #[test]
    fn each_answer_does_what_the_plan_says() {
        let p = pay_for_booking();
        let r = row(State::Owed);
        assert_eq!(act(&p, &r, "", 2_000), Act::Send);
        assert_eq!(after(&p, &r, &Answer::Landed, 2_000, 5), (State::Landed, None));
        assert_eq!(act(&p, &row(State::Landed), "", 2_000), Act::End("confirm_payment".into(), EndedAs::Landed));
        assert_eq!(after(&p, &r, &Answer::Rejected("declined".into()), 2_000, 5), (State::Rejected, None));
        assert_eq!(act(&p, &row(State::Rejected), "declined", 2_000), Act::End("cancel_unpaid_booking".into(), EndedAs::Rejected("declined".into())));
        // keep asking: again after the declared lease, not the relay's default
        assert_eq!(after(&p, &r, &Answer::Silence, 2_000, 5), (State::Owed, Some(30_002_000)));
        // a day after it opened, the stuck ending comes before any send, landed or not
        let day = 1_000 + 86_400_000_000;
        assert_eq!(act(&p, &r, "", day), Act::End("flag_stuck".into(), EndedAs::Stuck));
        assert_eq!(act(&p, &row(State::Landed), "", day), Act::End("flag_stuck".into(), EndedAs::Stuck));
        // left to the application: it waits for the next bound
        assert_eq!(left(&row(State::Landed), &EndedAs::Landed), State::Landed);
        assert_eq!(next_bound(&p, 1_000, State::Landed, 2_000), Some(day));
        // not driven forward: silence sends no more and waits for the bound
        let q = SagaDecl { forward: false, ..p };
        assert_eq!(after(&q, &r, &Answer::Silence, 2_000, 5), (State::Silent, Some(day)));
    }

    #[test]
    fn a_bound_leaves_room_for_the_hold() {
        let hold = 30_000_000;
        // a day, against 30 s held plus a 30 s lease
        assert_eq!(bounds_fit(&pay_for_booking(), hold), Ok(()));
        let p = SagaDecl { undetermined: Some(("flag_stuck", 50)), ..pay_for_booking() };
        let e = bounds_fit(&p, hold).unwrap_err();
        assert!(e.contains("bounds stuck_after `flag_stuck` at 50 s, under the relay's row hold of 30 s plus its lease of 30 s"), "{e}");
        assert_eq!(bounds_fit(&SagaDecl { undetermined: Some(("flag_stuck", 60)), ..pay_for_booking() }, hold), Ok(()));
        // no lease: longer than the hold
        let done = |s: i64| SagaDecl { forward: false, lease_us: None, undetermined: None, endings: vec![Ending { completion: true, deed: "sweep".into(), within_us: s * 1_000_000, observed: false }], ..pay_for_booking() };
        let e = bounds_fit(&done(20), hold).unwrap_err();
        assert!(e.contains("bounds done_within `sweep` at 20 s, not longer than the relay's row hold of 30 s"), "{e}");
        assert!(bounds_fit(&done(30), hold).is_err());
        assert_eq!(bounds_fit(&done(31), hold), Ok(()));
        let give_up = SagaDecl { deadline_us: Some(10_000_000), ..done(3600) };
        assert!(bounds_fit(&give_up, hold).unwrap_err().contains("bounds give_up_after at 10 s"));
        assert_eq!(send_timeout_us(hold), 25_000_000);
    }

    #[test]
    fn a_bounded_compensation_is_skipped_once_landed() {
        let p = SagaDecl { forward: false, undetermined: None, endings: vec![Ending { completion: false, deed: "undo".into(), within_us: 10, observed: false }], ..pay_for_booking() };
        assert_eq!(act(&p, &row(State::Silent), "", 1_010), Act::End("undo".into(), EndedAs::AtBound));
        assert_eq!(act(&p, &row(State::Ended), "", 1_005), Act::Wait(State::Ended, Some(1_010)));
        assert_eq!(due(&p, &row(State::Landed), 1_010), None);
        // no completion: the instance ends as the step lands
        assert_eq!(after(&p, &row(State::Owed), &Answer::Landed, 1_000, 5), (State::Ended, None));
    }

    #[mithaq::store(keeper = gateway, once_per_key, readable, honours_deadline)]
    pub struct Payments;

    const SEC: i64 = 1_000_000;

    /// A charge `give_up_after(60 s)`, closed by `close_booking` within `done` seconds (paid on
    /// `Landed`, else the seat released), undone by `release_booking` on a rejection.
    fn give_up(done: i64) -> SagaDecl {
        let endings = vec![
            Ending { completion: true, deed: "close_booking".into(), within_us: done * SEC, observed: false },
            Ending { completion: false, deed: "release_booking".into(), within_us: 0, observed: true },
        ];
        SagaDecl { forward: false, lease_us: None, deadline_us: Some(60 * SEC), undetermined: None, endings, ..pay_for_booking() }
    }

    fn charge(opened_at: i64) -> Row {
        Row { op: "insert".into(), key: vec![("payment".into(), Value::Text("p1".into()))], fields: vec![("amount".into(), Value::Int(80))], opened_at, ..row(State::Owed) }
    }

    fn block_on<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(f)
    }

    const NO_FAULTS: crate::fakes::GatewayFaults = crate::fakes::GatewayFaults { lose_response: 0.0, dup_callback: 0.0, late_callback: 0.0, pending: 0.0, decline: 0.0, lose_refund_response: 0.0 };

    /// A gateway fake that receives a charge, loses its answer, and commits it `hold` seconds
    /// later (refusing it then if its deadline came).
    fn slow_gateway(hold: i64) -> crate::fakes::Fake<Payments, crate::fakes::Gateway> {
        let gw = crate::fakes::Fake::new(crate::fakes::Gateway::new(7, NO_FAULTS));
        gw.store.lock().unwrap().hold_us = Some(hold * SEC);
        gw
    }

    /// One relay pass on `r` at `now`, as `mithaq_pg::relay` makes it: what it acts, and, where it
    /// sends, the answer recorded and what it acts next.
    fn pass(gw: &crate::fakes::Fake<Payments, crate::fakes::Gateway>, plan: &SagaDecl, r: &mut Row, now: i64) -> Act {
        use crate::outside::OutsideStore;
        let todo = act(plan, r, "", now);
        if todo != Act::Send {
            return todo;
        }
        let l = landing(plan, r).unwrap();
        let a = answered(&l, block_on(gw.land(l.clone(), now)));
        let why = match &a {
            Answer::Rejected(w) => w.clone(),
            _ => String::new(),
        };
        let (s, next) = after(plan, r, &a, now, 30 * SEC);
        r.state = s;
        match s {
            State::Owed | State::Silent | State::Ended => Act::Wait(s, next),
            _ => act(plan, r, &why, now),
        }
    }

    /// 0 s: the decision commits, owing a charge `give_up_after(60 s)`; 55 s: the relay sends it,
    /// the gateway receives it and the answer is lost; 56 s: the gateway charges; 60 s: the
    /// deadline: the relay asks once more under the same key, the gateway answers `Landed`, and
    /// the completion runs as paid. The seat is kept. (Before fx/14 the relay sent nothing more and
    /// ran `close_booking` at 120 s on silence: charged, and the seat released.)
    #[test]
    fn a_charge_made_before_the_deadline_is_found_and_kept() {
        let (gw, plan, mut r) = (slow_gateway(1), give_up(120), charge(0));
        assert_eq!(pass(&gw, &plan, &mut r, 55 * SEC), Act::Wait(State::Silent, Some(60 * SEC)), "silence: looked at again at the deadline");
        assert_eq!(pass(&gw, &plan, &mut r, 59 * SEC), Act::Wait(State::Silent, Some(60 * SEC)), "nothing sent before the deadline");
        assert_eq!(pass(&gw, &plan, &mut r, 60 * SEC), Act::End("close_booking".into(), EndedAs::Landed), "the ending runs on `Landed`");
        assert_eq!(gw.store.lock().unwrap().n.charges, 1, "charged once");
    }

    /// The same, the gateway slower: it would commit at 61 s. At 60 s the ask once more is a first
    /// commit from the deadline: `PastDeadline`, and the seat is released on that answer; at 61 s
    /// the gateway refuses the held request. Charged 0 times.
    #[test]
    fn a_charge_not_made_by_the_deadline_is_never_made_and_the_seat_released() {
        let (gw, plan, mut r) = (slow_gateway(6), give_up(120), charge(0));
        assert_eq!(pass(&gw, &plan, &mut r, 55 * SEC), Act::Wait(State::Silent, Some(60 * SEC)));
        let Act::End(deed, EndedAs::Rejected(why)) = pass(&gw, &plan, &mut r, 60 * SEC) else { panic!("an ending on the store's refusal") };
        assert!(deed == "release_booking" && why.starts_with("PastDeadline: "), "{deed}: {why}");
        let mut g = gw.store.lock().unwrap();
        g.ripen(61 * SEC);
        assert_eq!((g.n.charges, g.n.past_deadline, g.held.len()), (0, 2, 0));
    }

    /// Silence again at the deadline: no ending at the bound (120 s) on a row still unanswered;
    /// asked again a lease later, until the store answers. A step owed past its deadline, never
    /// sent, is asked too (the store refuses it as new).
    #[test]
    fn no_ending_runs_on_silence_after_a_deadline() {
        let plan = give_up(120);
        let mut r = charge(0);
        assert_eq!(after(&plan, &r, &Answer::Silence, 55 * SEC, 30 * SEC), (State::Silent, Some(60 * SEC)));
        r.state = State::Silent;
        assert_eq!(act(&plan, &r, "", 60 * SEC), Act::Send, "asked once more from the deadline");
        assert_eq!(after(&plan, &r, &Answer::Silence, 60 * SEC, 30 * SEC), (State::Silent, Some(90 * SEC)), "again a lease later");
        assert_eq!(act(&plan, &r, "", 120 * SEC), Act::Send, "at the bound: asked, not ended");
        assert_eq!(act(&plan, &charge(0), "", 61 * SEC), Act::Send, "owed, never answered");
        assert_eq!(landing(&plan, &r).unwrap().deadline(), Some(60 * SEC), "the same landing, its deadline named");
        // refused, with no undo to run: the completion at its bound, given the refusal
        assert_eq!(act(&SagaDecl { endings: plan.endings[..1].to_vec(), ..plan.clone() }, &row(State::Rejected), "PastDeadline", 1_000 + 120 * SEC), Act::End("close_booking".into(), EndedAs::Rejected("PastDeadline".into())));
        // other forms name no deadline
        assert_eq!(landing(&pay_for_booking(), &r).unwrap().deadline(), None);
    }

    /// `keep_asking`: a completion at a bound runs on the store's answer, not on silence; the
    /// stuck ending still runs at its bound.
    #[test]
    fn keep_asking_ends_at_a_bound_only_on_an_answer() {
        let p = SagaDecl { undetermined: Some(("flag_stuck", 86_400)), endings: vec![Ending { completion: true, deed: "confirm_payment".into(), within_us: 3600 * SEC, observed: false }], ..pay_for_booking() };
        let hour = 1_000 + 3600 * SEC;
        assert_eq!(act(&p, &row(State::Owed), "", hour), Act::Send, "asked again, not ended on silence");
        assert_eq!(act(&p, &row(State::Landed), "", hour), Act::End("confirm_payment".into(), EndedAs::Landed));
        assert_eq!(act(&p, &row(State::Owed), "", 1_000 + 86_400 * SEC), Act::End("flag_stuck".into(), EndedAs::Stuck));
    }

    /// The reads of a store not `once_per_key` after a deadline: what the record shows is final.
    #[test]
    fn a_read_after_the_deadline_is_the_steps_answer() {
        let l = landing(&give_up(120), &charge(0)).unwrap();
        let rec = vec![("payment".to_string(), Value::Text("p1".into())), ("amount".to_string(), Value::Int(80))];
        assert_eq!(read_answer(&l, Ok(Some(rec.clone()))), Answer::Landed);
        assert!(matches!(read_answer(&l, Ok(None)), Answer::Rejected(w) if w.starts_with("PastDeadline")));
        assert_eq!(read_answer(&l, Err("timeout".into())), Answer::Silence);
        let del = Landing::Delete { kind: "Charge".into(), key: vec![], deadline: Some(1) };
        assert_eq!(read_answer(&del, Ok(None)), Answer::Landed);
        assert!(matches!(read_answer(&del, Ok(Some(rec))), Answer::Rejected(_)));
    }

    /// An order `cancel_first`, completed by `order_placed` within an hour, undone by
    /// `order_refused` on a rejection.
    fn cancel_first() -> SagaDecl {
        let endings = vec![
            Ending { completion: true, deed: "order_placed".into(), within_us: 3600 * SEC, observed: false },
            Ending { completion: false, deed: "order_refused".into(), within_us: 0, observed: true },
        ];
        SagaDecl { forward: false, lease_us: None, cancel: true, undetermined: None, endings, ..pay_for_booking() }
    }

    /// 10 s: the relay sends the create; the answer is lost (the provider holds it for 30 s).
    /// 11 s: the next pass sends the cancel by the key; it stands; `order_refused` runs on that
    /// answer. 40 s: the late create reaches the provider, which refuses it. Never made.
    #[test]
    fn cancel_first_sends_the_cancel_and_ends_on_its_answer() {
        use crate::outside::OutsideStore;
        let (gw, plan, mut r) = (slow_gateway(30), cancel_first(), charge(0));
        assert_eq!(pass(&gw, &plan, &mut r, 10 * SEC), Act::Wait(State::Silent, Some(10 * SEC)), "the cancel on the next pass");
        assert!(matches!(landing(&plan, &r).unwrap(), Landing::Cancel { .. }));
        assert_eq!(act(&plan, &r, "", 3600 * SEC), Act::Send, "no ending at the bound before the cancel is answered");
        let Act::End(deed, EndedAs::Rejected(why)) = pass(&gw, &plan, &mut r, 11 * SEC) else { panic!("an ending on the cancel's answer") };
        assert!(deed == "order_refused" && why.starts_with("Cancelled"), "{deed}: {why}");
        let late = landing(&plan, &charge(0)).unwrap();
        assert!(matches!(block_on(gw.land(late, 50 * SEC)), Answer::Rejected(w) if w.starts_with("Cancelled")), "a late create is refused");
        let g = gw.store.lock().unwrap();
        assert_eq!((g.n.charges, g.n.cancels, g.n.refused_cancelled), (0, 1, 2), "the held create and the late one refused");
    }

    /// The create made first (the provider commits it at 11 s): the cancel at 12 s is refused, so
    /// the step landed, and `order_placed` runs as landed. A cancel's silence: asked again.
    #[test]
    fn a_cancel_refused_means_the_create_landed() {
        let (gw, plan, mut r) = (slow_gateway(1), cancel_first(), charge(0));
        assert_eq!(pass(&gw, &plan, &mut r, 10 * SEC), Act::Wait(State::Silent, Some(10 * SEC)));
        assert_eq!(pass(&gw, &plan, &mut r, 12 * SEC), Act::End("order_placed".into(), EndedAs::Landed));
        assert_eq!(gw.store.lock().unwrap().n.charges, 1);
        assert_eq!(after(&plan, &row(State::Silent), &Answer::Silence, 12 * SEC, 30 * SEC), (State::Silent, Some(42 * SEC)));
    }

    #[test]
    fn an_answer_to_silence_leaves_room_for_its_ask() {
        let hold = 30 * SEC;
        assert_eq!(bounds_fit(&give_up(90), hold), Ok(()));
        let e = bounds_fit(&give_up(80), hold).unwrap_err();
        assert!(e.contains("bounds done_within `close_booking` at 80 s, under the deadline of `give_up_after` at 60 s plus the relay's row hold of 30 s"), "{e}");
        assert_eq!(bounds_fit(&SagaDecl { endings: vec![Ending { completion: true, deed: "order_placed".into(), within_us: 60 * SEC, observed: false }], ..cancel_first() }, hold), Ok(()));
        assert!(bounds_fit(&SagaDecl { endings: vec![Ending { completion: true, deed: "order_placed".into(), within_us: 59 * SEC, observed: false }], ..cancel_first() }, hold).is_err());
    }

    #[test]
    fn the_gateway_refuses_a_first_commit_from_the_deadline_and_answers_a_resend() {
        use crate::fakes::{Fake, Gateway};
        use crate::outside::OutsideStore;
        let gw: Fake<Payments, Gateway> = Fake::new(Gateway::new(7, NO_FAULTS));
        let plan = give_up(120);
        let first = landing(&plan, &charge(0)).unwrap();
        let Answer::Rejected(why) = block_on(gw.land(first.clone(), 60 * SEC)) else { panic!("a first commit at the deadline") };
        assert!(why.starts_with("PastDeadline: "), "{why}");
        // committed before its deadline, a resend after it still lands, charged once
        let other = landing(&plan, &Row { key: vec![("payment".into(), Value::Text("p2".into()))], ..charge(0) }).unwrap();
        assert_eq!(block_on(gw.land(other.clone(), 10 * SEC)), Answer::Landed);
        assert_eq!(block_on(gw.land(other, 70 * SEC)), Answer::Landed);
        assert_eq!(gw.store.lock().unwrap().n.charges, 1);
    }

    #[test]
    fn a_replace_naming_its_version_field_without_a_version_is_a_fault() {
        let file = |version: Value| Row {
            op: "set".into(),
            kind: "File".into(),
            key: vec![("key".into(), Value::Text("f1".into()))],
            fields: vec![("size".into(), Value::Int(100)), ("version".into(), version)],
            ..row(State::Owed)
        };
        let plan = pay_for_booking();
        let Landing::Replace { version, .. } = landing(&plan, &file(Value::Text("v1".into()))).unwrap() else { panic!("a replace") };
        assert_eq!(version.as_deref(), Some("v1"), "sent at the version read");
        assert!(landing(&plan, &file(Value::Null)).is_err(), "never a blind replace");
        let blind = Row { fields: vec![("size".into(), Value::Int(100))], ..file(Value::Null) };
        assert!(matches!(landing(&plan, &blind).unwrap(), Landing::Replace { version: None, .. }), "a step naming no version replaces whatever is there");
    }
}
