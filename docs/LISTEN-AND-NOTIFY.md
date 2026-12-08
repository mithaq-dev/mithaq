# PostgreSQL `LISTEN` / `NOTIFY` in `mithaq-pg`

`mithaq_pg::listen` ([`crates/mithaq-pg/src/listen.rs`](../crates/mithaq-pg/src/listen.rs)) provides a SQL-injection-proof, auto-reconnecting PostgreSQL `LISTEN` / `NOTIFY` client built directly on `tokio-postgres`—designed for real-time fan-out (SSE, WebSockets, cache invalidation, worker wakeups) without pulling in a second Postgres driver.

---

## 1. The Golden Rule: Direct URL for `LISTEN`, Pooled URL for `NOTIFY`

PostgreSQL `LISTEN` subscriptions are **session-scoped**: they live on one specific backend connection.

| Operation | Connection Type | Why |
|---|---|---|
| **`Listener::connect` / `connect_with_tls`** | **Direct, unpooled Postgres URL** (`DATABASE_DIRECT_URL`) | PgBouncer **transaction pooling** rotates backends between transactions and does **not** support `LISTEN`. Always point `Listener` at a direct Postgres endpoint (e.g., Neon's direct non-`-pooler` URL, RDS primary endpoint). |
| **`notify(&pool, channel, payload)`** | **Pooled URL** (`DATABASE_URL`, PgBouncer transaction mode OK!) | `notify` runs a single parameterized `SELECT pg_notify($1, $2)` statement—100% compatible with PgBouncer transaction pooling. |

One `Listener` per application process opens **exactly 1 direct connection** and fans out locally in memory to hundreds or thousands of connected SSE/WebSocket clients via `tokio::sync::broadcast`.

---

## 2. SQL-Injection Safety by Construction

PostgreSQL's `LISTEN <channel>` syntax does not accept bind parameters (`$1`) for the channel identifier, which is a common SQL-injection footgun in hand-rolled listeners. `mithaq_pg::listen` closes both ends:

1. **Strict identifier validation (`validate_channel`, [`listen.rs`](../crates/mithaq-pg/src/listen.rs#L34-L54)):**
   - Must be `1..=63` ASCII bytes (PostgreSQL's `NAMEDATALEN - 1`).
   - First byte must be `[a-zA-Z_]`; remaining bytes must be `[a-zA-Z0-9_]`.
   - Quotes (`"`/`'`), semicolons (`;`), spaces, dashes (`--`), SQL comments (`/*`), empty strings, non-ASCII bytes, and >63-byte strings are all rejected immediately with `PgError::InvalidIdentifier` **before any SQL is built or sent to Postgres**.
   - Validated names are quoted as `LISTEN "<channel>"` to preserve exact case matching `pg_notify($1, $2)`.
2. **Strictly parameterized payloads (`notify`, [`listen.rs`](../crates/mithaq-pg/src/listen.rs#L60-L66)):**
   - Never builds `NOTIFY ch, '...'` strings.
   - Always validates `channel` via `validate_channel` and executes cached parameterized `SELECT pg_notify($1, $2)` with `&[&channel, &payload]`. Payloads containing quotes, semicolons, or arbitrary UTF-8 are delivered verbatim.

---

## 3. Core API

```rust,ignore
use mithaq_pg::{
    notify, validate_channel, ListenEvent, Listener, Notification, Pool,
};

// 1. Validate a channel name explicitly (optional; connect/notify call this automatically):
validate_channel("notices")?;

// 2. Open a dedicated direct connection and subscribe (TLS in production):
let mut listener = Listener::connect_with_tls(
    &database_direct_url,
    tls,
    &["notices", "cache_bust"],
).await?;
// Note: `connect*` confirms the TCP/TLS handshake AND initial `LISTEN` statements
// have succeeded BEFORE returning—no startup race window where early notifications are lost.

// 3. Send a notification from any pooled connection:
notify(&write_pool, "notices", &student_id.to_string()).await?;

// 4. Receive notifications AND reconnect signals:
while let Some(event) = listener.recv_event().await {
    match event {
        ListenEvent::Notification(Notification { channel, payload, process_id }) => {
            // Wake targeted subscriber(s) for `payload`
        }
        ListenEvent::Reconnected => {
            // Re-sync state / broadcast catch-up to all connected clients (Section 4)
        }
    }
}

// 5. Graceful shutdown (also triggered automatically on Drop):
listener.shutdown().await;
```

### `recv_event()` vs. `recv()`
- **`listener.recv_event().await -> Option<ListenEvent>` (Recommended):** Yields both `ListenEvent::Notification(Notification)` and `ListenEvent::Reconnected`. Always prefer this for SSE/WebSocket hubs and caches so you can recover from disconnect gaps.
- **`listener.recv().await -> Option<Notification>`:** Convenience wrapper that skips `ListenEvent::Reconnected` markers. Suitable only when you already have an independent short-interval poll loop and treat notifications purely as latency hints.

---

## 4. Handling Disconnects & Missed Notifications (`ListenEvent::Reconnected`)

PostgreSQL does **not** buffer `NOTIFY` messages for disconnected clients. Consider this timeline during a network blip or Neon compute restart:

1. **T1:** `Listener` is subscribed to `notices`; 150 users have open SSE streams.
2. **T2:** The direct Postgres socket drops (`EOF` / network blip).
3. **T3:** While `Listener` is reconnecting (exponential backoff: `100ms → 200ms → … → 5s`), a deed commits a new notice for User 42 and fires `pg_notify('notices', '42')`. **Postgres drops that notification because nobody was listening on that closed session.**
4. **T4:** `Listener` reconnects, re-issues `LISTEN "notices"`, and immediately emits **`ListenEvent::Reconnected`** on its channel.
5. **T5:** Your hub receives `ListenEvent::Reconnected` and broadcasts a catch-up signal (`Wake::Everyone`) to all connected SSE streams so every client re-queries its unread notices once—guaranteeing **zero missed notices** even across disconnects.

### Complete Production `axum` SSE Hub Recipe

```rust,ignore
use tokio::sync::{broadcast, watch};
use tokio_postgres::tls::{MakeTlsConnect, TlsConnect};
use tokio_postgres::Socket;
use mithaq_pg::{ListenEvent, Listener, PgError};

#[derive(Clone, Debug)]
pub enum Wake {
    /// Wake only the SSE stream(s) belonging to this user ID.
    One(String),
    /// Listener reconnected after a gap: every connected stream should re-query once.
    Everyone,
}

pub async fn start_notice_hub<T>(
    direct_url: &str,
    tls: T,
    mut stop: watch::Receiver<bool>,
) -> Result<(broadcast::Sender<Wake>, tokio::task::JoinHandle<()>), PgError>
where
    T: MakeTlsConnect<Socket> + Clone + Send + Sync + 'static,
    T::Stream: Send + Sync + 'static,
    T::TlsConnect: Send + Sync,
    <T::TlsConnect as TlsConnect<Socket>>::Future: Send,
{
    let mut listener = Listener::connect_with_tls(direct_url, tls, &["notices"]).await?;
    let (hub, _) = broadcast::channel::<Wake>(1024);
    let hub_tx = hub.clone();

    let handle = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = stop.changed() => {
                    if *stop.borrow() {
                        break;
                    }
                }
                ev = listener.recv_event() => match ev {
                    Some(ListenEvent::Notification(n)) => {
                        let _ = hub_tx.send(Wake::One(n.payload));
                    }
                    Some(ListenEvent::Reconnected) => {
                        let _ = hub_tx.send(Wake::Everyone);
                    }
                    None => break,
                }
            }
        }
        listener.shutdown().await;
    });

    Ok((hub, handle))
}
```

Each SSE handler subscribes via `let mut rx = hub.subscribe();`:
- On `Ok(Wake::One(id)) if id == current_user_id` → run a fast `ReadPool` query for the user's latest notices and stream the SSE event.
- On `Ok(Wake::Everyone)` or `Err(broadcast::error::RecvError::Lagged(_))` → run the same catch-up `ReadPool` query so lagged or post-reconnect clients stay 100% consistent.

---

## 5. Operational Limits, Backpressure & Atomicity

| Property | Exact Behavior in `mithaq-pg` | Production Guidance |
|---|---|---|
| **Payload size limit** | PostgreSQL enforces an **8,000-byte** hard limit on `NOTIFY` payloads. | Send only a compact identifier (`student_id`, `event_id`, `notice_id`)—never full JSON rows. Fetch the latest data via `ReadPool` on wakeup. |
| **Bounded internal channel** | `Listener` uses a bounded `mpsc` channel (`CHANNEL_CAPACITY = 256`, [`listen.rs`](../crates/mithaq-pg/src/listen.rs#L22)). | Keep your `recv_event()` loop non-blocking (just fan out to `broadcast::Sender`—never await slow DB/HTTP calls inside the listener loop!). Under extreme burst backpressure during reconnect, `Listener` avoids deadlocking the socket; pair with `ListenEvent::Reconnected` and a periodic catch-up poll (e.g., every 30–60 s) for zero missed wakeups. |
| **Reconnect backoff** | Capped exponential backoff: `100ms` → `200ms` → `400ms` → … → `5s` ([`listen.rs`](../crates/mithaq-pg/src/listen.rs#L23-L24)). | Safe against reconnect storms during Postgres restarts or failovers. |
| **Graceful shutdown** | `listener.shutdown().await` signals the background task via `watch` and awaits clean termination; `Drop` also signals shutdown automatically. | Wire into your `SIGTERM` handler alongside `axum::serve(...).with_graceful_shutdown(...)`. |
| **Durability & commit contention (0.2.0-alpha.5)** | Declarative `#[message(in = Store, channel = "...")]` + `world.notify(..)` collects `(channel, payload)` inside `land_<hash>` and rings `SELECT pg_notify(...)` **after `COMMIT`** in its own `synchronous_commit = off` transaction (never holding PostgreSQL's global `NotifyQueueLock` during the business commit); standalone `notify(&pool, ch, payload)` is also available. | **Always persist the durable state (e.g., an `alerts` row) inside your `#[deed]`, and treat `NOTIFY` strictly as a best-effort wakeup bell.** Refused deeds never notify; if the pod crashes between commit and `ring`, the row is safely in Postgres and clients catch up on next poll/reconnect. |
