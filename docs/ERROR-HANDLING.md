# Error Handling in Mithaq

Mithaq enforces a hard separation between **business refusals** (expected domain outcomes your `#[deed]` decides) and **infrastructure / store faults** (timeouts, disconnects, schema errors, or unmodeled database constraints). Every command, keyed idempotent call, and read query preserves that boundary in Rust's type system—without string-parsing error messages and without leaking Postgres `DETAIL` payloads into logs or HTTP responses.

---

## 1. The Two-Layer Return Type: `Result<Result<Ans, Refuse>, Fault>`

Every `app.run(deed, req)` call returns a nested `Result` ([`crates/mithaq-runtime/src/app.rs`](../crates/mithaq-runtime/src/app.rs#L61-L80)):

```rust,ignore
match app.run(book_room, req).await {
    Ok(Ok(ans))     => { /* committed cleanly with answer `ans` */ }
    Ok(Err(refuse)) => { /* clean business refusal from `#[deed]`; zero writes applied */ }
    Err(fault)      => { /* infrastructure, store, startup, or unmodeled-constraint fault */ }
}
```

| Layer | Type | Meaning | Writes applied? | Should it page? |
|---|---|---|---|---|
| **Success** | `Ok(Ok(Ans))` | Deed's preconditions held at commit; writes committed atomically | Yes | No |
| **Domain Refusal** | `Ok(Err(Refuse))` | Exhaustive business refusal (`#[derive(Rejection)]`) decided by your `#[deed]` | **No** (0 writes) | **No** (`DEBUG` only) |
| **Fault** | `Err(Fault)` | Store pressure/outage, request outside declared type, startup mismatch, or unmodeled DB constraint | **No** *(or uncertain if `during_commit == true`)* | `Capacity`/`Dependency`: `WARN`; `Defect`: `ERROR` |

---

## 2. Why Refusals Stay Exhaustive Inside `#[deed]` (Even on `#[unique]` Races)

A common question when people see `FaultKind::Constraint` is:
> *"Wait—shouldn't business refusals be exhaustive and come from my `#[deed]` function, not from runtime Postgres constraint errors?"*

**Yes—and they still do.** Every declared business refusal in Mithaq comes from your `#[deed]` function (`Ok(Err(Refuse))`), **never** by leaking raw `23505` errors to callers during normal concurrency races.

### Concrete timeline: two users race to book the same room (`#[unique(room_id, day)]`)

Suppose `book_room` checks whether `(room_id, day)` is already booked and relies on Postgres's `UNIQUE(room_id, day)` index:

```rust,ignore
#[deed]
pub fn book_room(world: &World<Hotel>, req: BookRoom) -> Result<BookingId, Refuse> {
    world.ensure(
        world.get(Booking::by_room_day(req.room, req.day)).is_none(),
        Refuse::AlreadyBooked,
    )?;
    let id = world.insert(Booking { room: req.room, day: req.day, .. });
    Ok(id)
}
```

Watch what happens when User A and User B submit `book_room(room = 7, day = 12)` at the exact same millisecond:

1. **T1:** Both User A and User B run Trip 1 (lock-free read); both observe `None` (room 7 is free) and decide to insert.
2. **T2:** User A's landing commits first; Postgres inserts `(7, 12)` into `bookings`.
3. **T3:** User B's landing hits Postgres `UNIQUE(room_id, day)` → Postgres raises SQLSTATE **`23505`** (`unique_violation`).
4. **T4:** `mithaq-pg` **catches `23505` and retries User B once** against the fresh database state.
5. **T5:** On retry, User B's `#[deed]` reads `(7, 12)` as present, evaluates `world.ensure(..., Refuse::AlreadyBooked)?`, and returns **`Ok(Err(Refuse::AlreadyBooked))`**—the exact, exhaustive Rust enum variant decided by your deed!

The exact same retry-then-re-decide flow applies to `recheck:*` validation failures, `clause:*` checks, `40001` SSI serialization conflicts, `40P01` deadlocks, and `23503` FK races.

---

## 3. When `Fault::Store(FaultDetail)` Fires (and What `FaultKind::Constraint` Means)

An `Err(Fault)` is returned **only** when the deed could not reach a clean committed or refused decision. `Fault` has six variants ([`crates/mithaq-runtime/src/app.rs`](../crates/mithaq-runtime/src/app.rs#L63-L125)):

| Variant | `fault.kind()` | When it occurs |
|---|---|---|
| `Fault::Store(FaultDetail)` | `detail.kind` (`Capacity` / `Dependency` / `Constraint` / `Defect`) | Structured backing-store failure from Postgres (`PgApp::run` / `run_keyed`) |
| `Fault::OutsideType(String)` | `Defect` | A request field held a value outside its declared domain; no decision ran |
| `Fault::Runtime(String)` | `Defect` | Non-store runtime defect or exhausted retry budget without a store error |
| `Fault::Isolation(IsolationError)` | `Defect` | Startup check: catalog mixed `isolation = serializable` with a `planned` writer of a kind it reads |
| `Fault::Schema(String)` | `Defect` | Startup schema check (or `no_ddl` missing `land_<hash>` function) failed |
| `Fault::Outside(String)` | `Dependency` | Missing/under-offering outside-store adapter at startup or runtime |

### Structured `FaultDetail` Accessors (Zero String Parsing)

Every `Fault` exposes uniform accessors ([`crates/mithaq-runtime/src/app.rs`](../crates/mithaq-runtime/src/app.rs#L82-L125)):

```rust,ignore
pub enum FaultKind {
    Capacity,   // transient contention/timeout: safe to return 503 + Retry-After
    Dependency, // network/TLS/pool-closed/Postgres shutdown: 503 Service Unavailable
    Constraint, // Postgres rejected an unmodeled or post-retry DB constraint
    Defect,     // schema/config/bug: 500 Internal Server Error
}

// Available directly on `Fault`:
fault.kind()             // -> FaultKind
fault.sqlstate()         // -> Option<&str>  (e.g. Some("55P03"), Some("23505"))
fault.constraint()       // -> Option<&str>  (e.g. Some("bookings_room_day_key"))
fault.is_during_commit() // -> bool          (true if error happened during landing/commit)
fault.retry_after_secs() // -> Option<u64>   (Some(1) for Capacity, None otherwise)
```

### Exact Postgres SQLSTATE Classification

`mithaq_pg::conn::classify_sqlstate` maps Postgres SQLSTATE codes and pool errors deterministically ([`crates/mithaq-pg/src/conn.rs`](../crates/mithaq-pg/src/conn.rs#L620-L645)):

| Postgres SQLSTATE / Pool Error | `FaultKind` | `retry_after_secs()` | Typical Meaning |
|---|---|---|---|
| `40001` (`serialization_failure`), `40P01` (`deadlock_detected`), `55P03` (`lock_not_available` / `lock_timeout`), `57014` (`query_canceled` / `statement_timeout`), class `53xxx` (insufficient resources), `PoolError::Timeout` | `Capacity` | `Some(1)` | Transient contention or server-side timeout |
| Class `08xxx` (connection exception), `57P01`–`57P05` (admin/crash shutdown), I/O / TLS / protocol error, `PoolError::Closed` | `Dependency` | `None` | Network, TLS, failover, or database unavailable |
| `23505` (`unique_violation`), `23514` (`check_violation`), `23503` (`foreign_key_violation`), `23P01` (`exclusion_violation`) | `Constraint` | `None` | Database constraint failed outside or after deed retry |
| All other SQLSTATEs (e.g. `42501`, `42804`, `42P01`), invalid config/identifier, row-count/decode mismatch | `Defect` | `None` | Privilege, schema, cast, or application defect |

### When Does `FaultKind::Constraint` Actually Fire?

Because normal `#[unique]` and FK races retry and turn into `Ok(Err(Refuse))` (Section 2), `FaultKind::Constraint` **only** surfaces in two situations:

1. **A Postgres-only constraint that your `#[deed]` did not model:** for example, a Postgres `DOMAIN` check (`23514`), a table `CHECK` constraint (`23514`), or a GiST `EXCLUDE` constraint (`23P01`, e.g., overlapping date ranges).
2. **A genuine gap in a deed:** Postgres raised `23505` or `23503`, `mithaq-pg` retried the deed on fresh state, and the deed *still* decided to issue the same conflicting write (meaning the deed forgot the corresponding `world.ensure(...)` precondition).

**How your application should handle `FaultKind::Constraint`:**
- **Pure Mithaq apps (recommended default):** Map `FaultKind::Constraint` to **`500 Internal Server Error` (`Defect`)** and alert with `fault.sqlstate()` + `fault.constraint()`—it tells you immediately which Postgres constraint your deed forgot to check, without grepping error text.
- **Incremental porting from an existing SQL schema:** If a legacy Postgres `EXCLUDE` or `CHECK` constraint still enforces a rule that isn't in `#[deed]` yet, match `fault.constraint()` cleanly to your HTTP problem response (`match fault.constraint() { Some("subscription_periods_disjoint") => ..., _ => internal_error() }`).

---

## 4. Pre-Commit vs. During-Commit Timeouts (`is_during_commit()`)

When a timeout or disconnect happens (`FaultKind::Capacity` or `FaultKind::Dependency`), `fault.is_during_commit()` tells the caller whether the deed failed **before** the commit statement or **while** the commit statement was in flight:

- **`is_during_commit() == false`:** The landing statement never ran. Zero writes were applied. **Safe to retry unconditionally**, even without an idempotency key.
- **`is_during_commit() == true`:** The commit statement reached Postgres, but the client timed out or lost the socket before receiving confirmation. The commit *may* have landed. **Safe to retry automatically only when the request carries an `Idempotency-Key`** (`PgApp::run_keyed`).

---

## 5. Error & Replay Semantics in `PgApp::run_keyed`

`PgApp::run_keyed` ([`crates/mithaq-pg/src/app.rs`](../crates/mithaq-pg/src/app.rs#L350-L435)) wraps `app.run` with atomic, same-transaction `idempotency_keys` storage:

```rust,ignore
use mithaq_pg::{KeyedOutcome, KeyedRequest, StoredResponse};

let keyed = KeyedRequest::new(caller_id, idempotency_key, Duration::from_secs(86_400))
    .with_request_hash(route_and_body_hash); // optional; defaults to SHA-256 of `req`

match app.run_keyed(book_room, req, keyed, |outcome| match outcome {
    Ok(ans) => Some(StoredResponse {
        status: 201,
        body_json: Some(serde_json::to_string(ans).unwrap()),
        body_bytes: Some(serde_json::to_vec(ans).unwrap()),
    }),
    Err(Refuse::AlreadyBooked) => Some(StoredResponse {
        status: 409,
        body_json: None,
        body_bytes: Some(render_problem_json(409, "already_booked")),
    }),
    // Return `None` to skip storing transient auth/rate-limit refusals (401/403/429):
    Err(Refuse::Forbidden) => None,
}).await {
    Ok(KeyedOutcome::Decided { outcome, stored }) => { /* fresh decision; serve 201/409/403 */ }
    Ok(KeyedOutcome::Replayed(saved)) => { /* stamp `Idempotency-Replayed: true`, serve saved.status + saved.body_bytes */ }
    Ok(KeyedOutcome::KeyReused) => { /* return 422 / 409: same Idempotency-Key reused with different request payload */ }
    Err(fault) => { /* map structured Fault (Capacity -> 503, Dependency -> 503, Defect -> 500) */ }
}
```

Key edge cases handled automatically by `run_keyed`:
- **Expired keys:** `answer_of` filters `expires_at > now`, and `answer_insert_atomic` atomically replaces expired rows (`ON CONFLICT (caller_id, key) DO UPDATE ... WHERE idempotency_keys.expires_at <= EXCLUDED.created_at`).
- **Concurrent duplicate hitting a business `23505`:** If two identical retries race and the loser hits a business unique constraint before `idempotency_keys_pkey`, `run_keyed` re-checks `answer_of` and returns `KeyedOutcome::Replayed` (or `KeyReused` if the payload hash differs) instead of surfacing a fault.
- **Unstored responses (`None`):** Returning `None` from the encoder commits/returns the deed's outcome without inserting into `idempotency_keys` (so `401`/`402`/`403`/`429`/`5xx` are never cached).
- **HTTP `204 No Content`:** `response_body` and `response_bytes` are both nullable (`Option<String>` / `Option<Vec<u8>>`).

---

## 6. End-to-End `axum` / RFC 9457 Mapping Example

```rust,ignore
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use mithaq_pg::{Fault, FaultKind};

fn fault_to_problem(fault: &Fault, request_id: &str) -> Response {
    let (status, code, retry_after) = match fault.kind() {
        FaultKind::Capacity => (
            StatusCode::SERVICE_UNAVAILABLE,
            if fault.is_during_commit() { "commit_timeout" } else { "service_busy" },
            fault.retry_after_secs(),
        ),
        FaultKind::Dependency => (StatusCode::SERVICE_UNAVAILABLE, "store_unavailable", None),
        FaultKind::Constraint => (StatusCode::INTERNAL_SERVER_ERROR, "unexpected_constraint", None),
        FaultKind::Defect => (StatusCode::INTERNAL_SERVER_ERROR, "internal_error", None),
    };

    let body = serde_json::json!({
        "type": format!("https://example.com/problems/{code}"),
        "title": status.canonical_reason().unwrap_or("Error"),
        "status": status.as_u16(),
        "code": code,
        "instance": request_id,
    });

    let mut resp = (status, axum::Json(body)).into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/problem+json"),
    );
    if let Some(secs) = retry_after {
        if let Ok(v) = HeaderValue::from_str(&secs.to_string()) {
            resp.headers_mut().insert(header::RETRY_AFTER, v);
        }
    }
    resp
}
```

---

## 7. Read-Path & Listener Errors (`PgError`)

`ReadPool`, `Pool::builder`/`connect*`, `Listener`, and `notify` return `Result<T, PgError>` ([`crates/mithaq-pg/src/conn.rs`](../crates/mithaq-pg/src/conn.rs#L653-L760)):

| `PgError` Variant | `fault_kind()` | Typical Cause |
|---|---|---|
| `PgError::Config(_)` | `Defect` | Malformed Postgres connection URL or config |
| `PgError::Build(_)` | `Defect` | Invalid pool configuration |
| `PgError::Pool(e)` | `Capacity` on `Timeout`, `Dependency` on `Closed`/`Backend`, else `Defect` | Pool checkout timeout or closed pool |
| `PgError::Db(e)` | Classified via `classify_sqlstate` | Postgres error (`e.as_db_error()` still accessible) |
| `PgError::InvalidPool(_)` / `MissingFunction { .. }` / `InvalidIdentifier(_)` / `UnexpectedRowCount { .. }` / `Decode(_)` | `Defect` | Missing pre-deployed `land_<hash>` (`no_ddl`), bad `LISTEN` channel name, `query_one` row count mismatch, or `FromRow` column decode failure |

`PgError` provides the exact same structured helpers (`sqlstate()`, `constraint()`, `fault_kind()`, `fault_detail(during_commit)`) and converts into `Fault::Store(FaultDetail)` via `Fault::from(pg_err)` (with `MissingFunction` mapping to `Fault::Schema`).

---

## 8. Zero PII / `DETAIL` Leakage Contract

Postgres `DETAIL` messages routinely include conflicting row values (`Key (email)=(alice@example.com) already exists.`). Mithaq enforces strict log/error hygiene:
- **`Fault::Display` and `PgError::Display`** format only the Postgres severity/SQLSTATE/message (or sanitized summary) and **never include Postgres `DETAIL`**.
- **`TelemetryObserver`** (`feature = "tracing"` / `"otel"` / `"metrics"`) emits only low-cardinality fields: `deed.name`, `deed.outcome`, `deed.refusal_code`, `fault.kind`, `fault.sqlstate`, `query.name`, `sqlstate`, counts, and timings—**never** SQL bind values, `#[logged]` payloads, or raw Postgres `DETAIL`.
- **Refusals log at `DEBUG`**, transient retries/faults at `WARN`, and `Defect`s at `ERROR`, so expected business rejections never trigger production pages.
