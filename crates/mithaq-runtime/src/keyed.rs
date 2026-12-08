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
//! The request fingerprint is a 32-byte SHA-256 digest over length-prefixed permission and
//! canonical call text, satisfying `fingerprintExact` under standard cryptographic collision
//! resistance.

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

/// Caller-supplied idempotency metadata for keyed execution (`PgApp::run_keyed`).
#[derive(Clone, Debug)]
pub struct KeyedRequest {
    /// The signed-in caller (`idempotency_keys.caller_id`, a UUID string).
    pub caller_id: String,
    /// The client's `Idempotency-Key` (1 to 255 characters).
    pub key: String,
    /// Optional pre-computed request hash (e.g. an HTTP shell's 16-byte
    /// `[route_hash || body_hash]`). When `None`, defaults to the 32-byte SHA-256 fingerprint
    /// of `(deed, caller_id, req)`.
    pub request_hash: Option<Vec<u8>>,
    /// How long the stored response stays active before the key may be replaced.
    pub ttl: std::time::Duration,
}

/// An HTTP (or application-level) response stored atomically in `idempotency_keys`.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredResponse {
    /// Status code (`idempotency_keys.response_status`, `smallint`).
    pub status: i16,
    /// Optional structured JSON payload (`idempotency_keys.response_body`, nullable `jsonb`).
    pub body_json: Option<serde_json::Value>,
    /// Optional exact rendered HTTP response bytes (`idempotency_keys.response_bytes`, nullable
    /// `bytea`), e.g. localized RFC 9457 `problem+json` or serialized JSON.
    pub body_bytes: Option<Vec<u8>>,
}

/// Outcome of a keyed deed execution (`PgApp::run_keyed`).
#[derive(Debug, PartialEq)]
pub enum KeyedOutcome<A, R> {
    /// The deed ran and decided `outcome`. `stored` is `Some` when the encoder returned a
    /// response and it was committed into `idempotency_keys`, or `None` when the encoder returned
    /// `None` to skip caching (e.g. `401`/`402`/`403`/`429`/`5xx`).
    Decided {
        outcome: Result<A, R>,
        stored: Option<StoredResponse>,
    },
    /// An active stored response existed for `(caller_id, key)` with a matching `request_hash`.
    /// The deed was not re-applied; serve the stored response with `Idempotency-Replayed: true`.
    Replayed(StoredResponse),
    /// An active stored response existed for `(caller_id, key)` with a different `request_hash`.
    KeyReused,
}

/// An answer as stored and sent: its status, JSON body, and optional exact rendered bytes.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredAnswer {
    pub status: i16,
    pub body: serde_json::Value,
    /// Exact rendered response bytes (`idempotency_keys.response_bytes`), if stored.
    pub bytes: Option<Vec<u8>>,
    /// When `true`, `response_body` is stored as SQL `NULL` (e.g. HTTP `204 No Content`).
    pub body_is_null: bool,
}

impl From<StoredResponse> for StoredAnswer {
    fn from(r: StoredResponse) -> Self {
        let body_is_null = r.body_json.is_none();
        StoredAnswer {
            status: r.status,
            body: r.body_json.unwrap_or(serde_json::Value::Null),
            bytes: r.body_bytes,
            body_is_null,
        }
    }
}

impl From<StoredAnswer> for StoredResponse {
    fn from(a: StoredAnswer) -> Self {
        StoredResponse {
            status: a.status,
            body_json: if a.body_is_null { None } else { Some(a.body) },
            body_bytes: a.bytes,
        }
    }
}

/// A keyed request's context on its store handle: its key, fingerprint, instant, and expiry.
#[derive(Clone, Debug)]
pub struct KeyCtx {
    pub caller: String,
    pub key: String,
    pub fingerprint: Vec<u8>,
    pub now: i64,
    pub expires_at: i64,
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
            Keyed::KeyReused => Some(StoredAnswer {
                status: 422,
                body: serde_json::json!({ "refused": "keyReused" }),
                bytes: None,
                body_is_null: false,
            }),
        }
    }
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

/// Cryptographic SHA-256 digest (32 bytes) over length-prefixed `(permission, call_text)`.
pub fn fingerprint<R: RawRequest>(permission: &str, caller: &str, req: &R) -> Vec<u8> {
    use sha2::{Digest, Sha256};
    let text = call_text(permission, caller, req);
    let mut h = Sha256::new();
    h.update((permission.len() as u64).to_be_bytes());
    h.update(permission.as_bytes());
    h.update((text.len() as u64).to_be_bytes());
    h.update(text.as_bytes());
    h.finalize().to_vec()
}

/// An answer or refusal as stored: `{"case", "values": [[name, value], ..]}` or `{"refused": code}`.
pub fn stored<A: AnswerValue, R: Rejection>(r: Result<&A, &R>) -> StoredAnswer {
    match r {
        Ok(a) => {
            let mut v = Vec::new();
            a.answer_values("answer", "", &mut v);
            let values: Vec<serde_json::Value> = v.iter().map(|(n, _, e)| serde_json::json!([n, e.val().unwrap_or(Value::Null)])).collect();
            StoredAnswer {
                status: ANSWERED,
                body: serde_json::json!({ "case": a.case(), "values": values }),
                bytes: None,
                body_is_null: false,
            }
        }
        Err(rej) => StoredAnswer {
            status: REFUSED,
            body: serde_json::json!({ "refused": rej.code() }),
            bytes: None,
            body_is_null: false,
        },
    }
}

/// The row a keyed request's decision is stored as.
pub fn row_of<A: AnswerValue, R: Rejection>(k: &KeyCtx, r: Result<&A, &R>) -> AnswerRow {
    row_with(k, stored(r))
}

pub fn row_with(k: &KeyCtx, answer: StoredAnswer) -> AnswerRow {
    AnswerRow {
        caller: k.caller.clone(),
        key: k.key.clone(),
        fingerprint: k.fingerprint.clone(),
        answer,
        created_at: k.now,
        expires_at: k.expires_at,
    }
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
    let now = cx.now();
    // the stored answer, before deciding
    match conn.answer_of(&rk.caller, &rk.key, now).await {
        Err(e) => return (Stats { fault: Some(format!("answers store: {e}")), ..Default::default() }, Keyed::Decided(None, None)),
        Ok(Some((f, a))) => {
            let st = Stats { outcome: if f == fp { "replayed".into() } else { "refused keyReused".into() }, ..Default::default() };
            return (st, if f == fp { Keyed::Replayed(a) } else { Keyed::KeyReused });
        }
        Ok(None) => {}
    }
    let ctx = KeyCtx {
        caller: rk.caller.clone(),
        key: rk.key.clone(),
        fingerprint: fp.clone(),
        now,
        expires_at: now.saturating_add(LIFETIME_SECONDS * 1_000_000),
    };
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
    match conn.answer_of(&rk.caller, &rk.key, now).await {
        Ok(Some((f, s))) => {
            st.fault = None;
            st.fault_detail = None;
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

#[cfg(test)]
mod tests {
    use super::*;

    struct TestReq {
        a: i64,
        b: String,
    }

    impl RawRequest for TestReq {
        fn stand_in() -> Self {
            Self { a: 0, b: String::new() }
        }
        fn inputs(&self) -> Vec<(&'static str, Expr)> {
            vec![
                ("a", Expr::Lit(Value::Int(self.a))),
                ("b", Expr::Lit(Value::Text(self.b.clone()))),
            ]
        }
        fn remap(&self, _: &mut (dyn for<'a, 'b> FnMut(&'a str, Ty, &'b Value) -> Value + '_)) -> Self {
            Self { a: self.a, b: self.b.clone() }
        }
    }

    #[test]
    fn fingerprint_is_32_byte_sha256_and_domain_separated() {
        let r1 = TestReq { a: 7, b: "hello".into() };
        let r2 = TestReq { a: 7, b: "hello".into() };
        let r3 = TestReq { a: 8, b: "hello".into() };
        let f1 = fingerprint("buy", "caller-1", &r1);
        let f2 = fingerprint("buy", "caller-1", &r2);
        let f3 = fingerprint("buy", "caller-1", &r3);
        let f_diff_perm = fingerprint("refund", "caller-1", &r1);
        let f_diff_caller = fingerprint("buy", "caller-2", &r1);
        assert_eq!(f1.len(), 32);
        assert_eq!(f1, f2);
        assert_ne!(f1, f3);
        assert_ne!(f1, f_diff_perm);
        assert_ne!(f1, f_diff_caller);
    }
}
