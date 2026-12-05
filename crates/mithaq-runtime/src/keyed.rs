//! (Lean) Retries under a client's idempotency key.
//!
//! Before deciding, the arena's answers store is read at (caller, key): a stored row with the same
//! fingerprint is the answer (or refusal) returned without deciding; one with another fingerprint
//! is refused `keyReused`; none: the request is decided, and its answer or refusal is stored under
//! (caller, key) in the landing's transaction (a refusal, or an answer that lands nothing, in a
//! transaction of its own: its only commit). Two requests under one key: the second's insert of the
//! row meets the first's (the store's primary key), its landing rolls back whole, and it returns
//! the first's stored answer.
//!
//! The runtime's promises (Lean `Meaning.keyedAsDeclared`, `fingerprintExact`; the start-up
//! report's `keyFromTheKeyField`, `permissionFieldFilled`, `answersStoredByCallerAndKey`,
//! `fingerprintExact`): the key is the call's value at the key field
//! (`mithaq::inspect::IDEMPOTENCY_KEY_FIELD`); the call carries the request's permission (the
//! reserved field −19, here the deed's name) and its caller; the answer is stored under (caller,
//! key); the fingerprint is equal exactly when the deed and the call are.
//!
//! FNV-1a is no cryptographic hash: equal hashes of different calls are possible in principle;
//! `fingerprintExact` is assumed of it, as Lean names it.

use crate::cx::{Cx, Stats, Strategy};
use crate::store::Store;
use mithaq::*; use mithaq::inspect::*;

/// How long a key's answer is kept: `expires_at = created_at + 24 h`;
pub const LIFETIME_SECONDS: i64 = mithaq::inspect::ANSWERS_LIFETIME_SECONDS;
/// The status an answer is stored with, and a refusal's (`idempotency_keys.response_status`; the HTTP
/// status a shell maps them to is its own).
pub const ANSWERED: i16 = 200;
pub const REFUSED: i16 = 409;
/// The reserved permission field (Lean `Meaning.permissionField`), and the caller's, in the call.
pub const PERMISSION_FIELD: &str = "#permission(-19)";
pub const CALLER_FIELD: &str = "#caller";

/// The client's key and its caller.
#[derive(Clone, Debug)]
pub struct RequestKey {
    /// The signed-in user (`idempotency_keys.caller_id`, a uuid).
    pub caller: String,
    /// The `Idempotency-Key` (1 to 255 characters).
    pub key: String,
}

/// An answer as stored and sent: its status and body.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredAnswer {
    pub status: i16,
    pub body: serde_json::Value,
}

/// A keyed request's context on its store handle: its key, fingerprint and instant.
#[derive(Clone, Debug)]
pub struct KeyCtx {
    pub caller: String,
    pub key: String,
    pub fingerprint: Vec<u8>,
    pub now: i64,
}

/// The answers row a keyed request stores.
#[derive(Clone, Debug)]
pub struct AnswerRow {
    pub caller: String,
    pub key: String,
    pub fingerprint: Vec<u8>,
    pub answer: StoredAnswer,
    /// Epoch microseconds.
    pub created_at: i64,
    pub expires_at: i64,
}

/// What a keyed request gives.
pub enum Keyed<A, R> {
    Decided(Option<Result<A, R>>, Option<StoredAnswer>),
    /// The key's stored answer, the call the same: returned without deciding.
    Replayed(StoredAnswer),
    /// The key's stored answer is another call's: refused `keyReused`.
    KeyReused,
}

impl<A, R> Keyed<A, R> {
    /// The answer as sent: the stored body (a replay or a decision stored), `keyReused`.
    pub fn sent(&self) -> Option<StoredAnswer> {
        match self {
            Keyed::Decided(_, s) => s.clone(),
            Keyed::Replayed(s) => Some(s.clone()),
            Keyed::KeyReused => Some(StoredAnswer { status: 422, body: serde_json::json!({ "refused": "keyReused" }) }),
        }
    }
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// The call as the fingerprint reads it: every request value by name, its lists per item, the
/// permission (−19) and the caller, sorted by name.
pub fn call_text<R: RawRequest>(permission: &str, caller: &str, req: &R) -> String {
    let mut v: Vec<String> = req.inputs().into_iter().map(|(n, e)| format!("{n}={:?}", e.val().unwrap_or(Value::Null))).collect();
    v.extend(req.items().into_iter().map(|(n, x)| format!("{n}[*]={x:?}")));
    v.push(format!("{PERMISSION_FIELD}={permission:?}"));
    v.push(format!("{CALLER_FIELD}={caller:?}"));
    v.sort();
    v.join("\n")
}

/// `fnv1a64(permission) ++ fnv1a64(call)`, 16 bytes.
pub fn fingerprint<R: RawRequest>(permission: &str, caller: &str, req: &R) -> Vec<u8> {
    let mut f = fnv1a64(permission.as_bytes()).to_be_bytes().to_vec();
    f.extend(fnv1a64(call_text(permission, caller, req).as_bytes()).to_be_bytes());
    f
}

/// An answer or refusal as stored: `{"case", "values": [[name, value], ..]}` or `{"refused": code}`.
pub fn stored<A: AnswerValue, R: Rejection>(r: Result<&A, &R>) -> StoredAnswer {
    match r {
        Ok(a) => {
            let mut v = Vec::new();
            a.answer_values("answer", "", &mut v);
            let values: Vec<serde_json::Value> = v.iter().map(|(n, _, e)| serde_json::json!([n, e.val().unwrap_or(Value::Null)])).collect();
            StoredAnswer { status: ANSWERED, body: serde_json::json!({ "case": a.case(), "values": values }) }
        }
        Err(rej) => StoredAnswer { status: REFUSED, body: serde_json::json!({ "refused": rej.code() }) },
    }
}

/// The row a keyed request's decision is stored as.
pub fn row_of<A: AnswerValue, R: Rejection>(k: &KeyCtx, r: Result<&A, &R>) -> AnswerRow {
    row_with(k, stored(r))
}

pub fn row_with(k: &KeyCtx, answer: StoredAnswer) -> AnswerRow {
    AnswerRow { caller: k.caller.clone(), key: k.key.clone(), fingerprint: k.fingerprint.clone(), answer, created_at: k.now, expires_at: k.now + LIFETIME_SECONDS * 1_000_000 }
}

/// The landing's failure text when its answers row met another's under the same key.
pub const ANSWERED_ELSEWHERE: &str = "answered: another request stored this key's answer first";

/// Run one request of `D`, under its key where it has one and the deed declares one (else as
/// `cx::execute`).
pub async fn execute_keyed<D: Deed, S: Store>(cx: &Cx, conn: &mut S, req: &D::Req, key: Option<&RequestKey>, strat: Strategy) -> (Stats, Keyed<D::Answer, D::Rejection>) {
    let Some(rk) = key.filter(|_| D::IDEMPOTENCY_KEY) else {
        let (st, a) = crate::cx::execute::<D, S>(cx, conn, req, strat).await;
        return (st, Keyed::Decided(a, None));
    };
    if rk.key.is_empty() || rk.key.chars().count() > 255 {
        let st = Stats { outcome: "outside its type".into(), outside_type: Some("Idempotency-Key: 1 to 255 characters".into()), ..Default::default() };
        return (st, Keyed::Decided(None, None));
    }
    let fp = fingerprint(D::NAME, &rk.caller, req);
    // the stored answer, before deciding
    match conn.answer_of(&rk.caller, &rk.key).await {
        Err(e) => return (Stats { fault: Some(format!("answers store: {e}")), ..Default::default() }, Keyed::Decided(None, None)),
        Ok(Some((f, a))) => {
            let st = Stats { outcome: if f == fp { "replayed".into() } else { "refused keyReused".into() }, ..Default::default() };
            return (st, if f == fp { Keyed::Replayed(a) } else { Keyed::KeyReused });
        }
        Ok(None) => {}
    }
    let ctx = KeyCtx { caller: rk.caller.clone(), key: rk.key.clone(), fingerprint: fp.clone(), now: cx.now() };
    conn.set_key(Some(ctx.clone()));
    let (mut st, a) = crate::cx::execute::<D, S>(cx, conn, req, strat).await;
    conn.set_key(None);
    let carried = conn.answer_carried();
    conn.carry_answer(None);
    let answered_elsewhere = st.fault.as_deref().is_some_and(|f| f.contains(ANSWERED_ELSEWHERE));
    let decision = match &a {
        Some(Ok(x)) => Some(stored::<D::Answer, D::Rejection>(Ok(x))),
        Some(Err(r)) => Some(stored::<D::Answer, D::Rejection>(Err(r))),
        None => None,
    };
    if carried {
        return (st, Keyed::Decided(a, decision));
    }
    if let (Some(d), false) = (&decision, answered_elsewhere) {
        // a refusal, or an answer that landed nothing: stored on its own (its only commit)
        let row = row_with(&ctx, d.clone());
        match conn.keep_answer(&row).await {
            Ok(true) => return (st, Keyed::Decided(a, decision)),
            Ok(false) => {}
            Err(e) => {
                st.fault = Some(format!("answers store: {e}"));
                return (st, Keyed::Decided(None, None));
            }
        }
    }
    match conn.answer_of(&rk.caller, &rk.key).await {
        Ok(Some((f, s))) => {
            st.fault = None;
            st.outcome = if f == fp { "replayed".into() } else { "refused keyReused".into() };
            (st, if f == fp { Keyed::Replayed(s) } else { Keyed::KeyReused })
        }
        // nothing stored under the key: this request's own fault (nothing landed), as it is
        Ok(None) if decision.is_none() && !answered_elsewhere => (st, Keyed::Decided(a, None)),
        Ok(None) => {
            st.fault = Some("answers store: the key's answer vanished (purged)".into());
            (st, Keyed::Decided(None, None))
        }
        Err(e) => {
            st.fault = Some(format!("answers store: {e}"));
            (st, Keyed::Decided(None, None))
        }
    }
}
