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
//! | Answer | forward recovery (`keep_asking`) | any other form |
//! |---|---|---|
//! | `Landed` | run the first completion | the same; no completion: the instance ends as the step lands |
//! | `Rejected` | run the compensation | the same; none: recorded, left to the endings' bounds |
//! | `Silence` | send again after the lease, under the same key | no resend: left to the endings' bounds (an undo at its bound) |
//!
//! Before sending, a bound that came first wins ([`due`]): the undetermined ending at its bound
//! while the instance is open, a bounded completion at its bound, a bounded compensation at its
//! bound unless the step landed.

use mithaq::inspect::Value;
use mithaq::hooks::EndedAs;
pub use mithaq_planner::export::sagas::SagaDecl;

use crate::outside::Answer;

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

/// The ending whose bound came by `now`, the earliest first; a compensation's bound is skipped
/// once the step landed.
pub fn due(plan: &SagaDecl, row: &Row, now: i64) -> Option<(String, EndedAs)> {
    bounds(plan, row.opened_at).into_iter().find(|(at, _, _, after_landing)| *at <= now && (*after_landing || row.state != State::Landed)).map(|(_, d, o, _)| (d.to_string(), o))
}

/// The earliest bound after `now` that could still run (for a row waiting in `state`).
pub fn next_bound(plan: &SagaDecl, opened: i64, state: State, now: i64) -> Option<i64> {
    bounds(plan, opened).into_iter().find(|(at, _, _, after_landing)| *at > now && (*after_landing || state != State::Landed)).map(|b| b.0)
}

/// The first completion (`true`) or compensation (`false`) of `plan`.
fn ending(plan: &SagaDecl, completion: bool) -> Option<String> {
    plan.endings.iter().find(|e| e.completion == completion).map(|e| e.deed.clone())
}

/// What a claimed row's relay does at `now`: a due bound; else send a row still owed; else run the
/// ending its state calls for (a completion once landed, a compensation once refused, with the
/// reason recorded in `why`); else wait for the next bound.
pub fn act(plan: &SagaDecl, row: &Row, why: &str, now: i64) -> Act {
    if let Some((d, o)) = due(plan, row, now) {
        return Act::End(d, o);
    }
    let wait = |s: State| Act::Wait(s, next_bound(plan, row.opened_at, s, now));
    match row.state {
        State::Owed => Act::Send,
        State::Landed => ending(plan, true).map_or(wait(State::Landed), |d| Act::End(d, EndedAs::Landed)),
        State::Rejected => ending(plan, false).map_or(wait(State::Rejected), |d| Act::End(d, EndedAs::Rejected(why.to_string()))),
        s => wait(s),
    }
}

/// The state a row is in after the other store's `answer` at `now`, and when it is looked at again
/// where that is not now; `lease_us` is the wait before asking again where the plan declares no
/// lease. A landing with no completion to run ends the instance.
pub fn after(plan: &SagaDecl, row: &Row, answer: &Answer, now: i64, lease_us: i64) -> (State, Option<i64>) {
    match answer {
        Answer::Landed if ending(plan, true).is_none() => (State::Ended, None),
        Answer::Landed => (State::Landed, None),
        Answer::Rejected(_) => (State::Rejected, None),
        Answer::Silence if plan.forward => (State::Owed, Some(now + plan.lease_us.unwrap_or(lease_us))),
        Answer::Silence => (State::Silent, next_bound(plan, row.opened_at, State::Silent, now)),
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
    fn a_bounded_compensation_is_skipped_once_landed() {
        let p = SagaDecl { forward: false, undetermined: None, endings: vec![Ending { completion: false, deed: "undo".into(), within_us: 10, observed: false }], ..pay_for_booking() };
        assert_eq!(act(&p, &row(State::Silent), "", 1_010), Act::End("undo".into(), EndedAs::AtBound));
        assert_eq!(act(&p, &row(State::Ended), "", 1_005), Act::Wait(State::Ended, Some(1_010)));
        assert_eq!(due(&p, &row(State::Landed), 1_010), None);
        // no completion: the instance ends as the step lands
        assert_eq!(after(&p, &row(State::Owed), &Answer::Landed, 1_000, 5), (State::Ended, None));
    }
}
