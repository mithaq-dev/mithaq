//! SQL-injection-proof native PostgreSQL `LISTEN` / `NOTIFY`.
//!
//! - [`validate_channel`] enforces strict PostgreSQL identifier rules (`[a-zA-Z_][a-zA-Z0-9_]{0,62}`)
//!   before any string reaches PostgreSQL.
//! - [`notify`] validates the channel name and sends payloads exclusively via parameterized
//!   `SELECT pg_notify($1, $2)`.
//! - [`Listener`] opens a dedicated direct PostgreSQL connection, validates every channel up front,
//!   confirms the initial `LISTEN` subscription before returning, forwards notifications on a
//!   bounded channel, reconnects with capped exponential backoff (`100ms` → `5s`) on disconnect,
//!   and shuts down cleanly.

use std::time::Duration;

use futures_util::future::poll_fn;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio_postgres::tls::{MakeTlsConnect, TlsConnect};
use tokio_postgres::{AsyncMessage, Client, Config, Connection, NoTls, Socket};

use crate::conn::{PgError, Pool};

const CHANNEL_CAPACITY: usize = 256;
const INITIAL_BACKOFF: Duration = Duration::from_millis(100);
const MAX_BACKOFF: Duration = Duration::from_secs(5);

/// Validates a PostgreSQL `LISTEN`/`NOTIFY` channel name against strict identifier rules:
///
/// - `1..=63` ASCII bytes
/// - first byte in `[a-zA-Z_]`
/// - remaining bytes in `[a-zA-Z0-9_]`
///
/// Rejects empty strings, names longer than 63 bytes, quotes, semicolons, spaces, SQL comments,
/// and non-ASCII bytes with [`PgError::InvalidIdentifier`].
pub fn validate_channel(channel: &str) -> Result<&str, PgError> {
    let bytes = channel.as_bytes();
    if bytes.is_empty() || bytes.len() > 63 {
        return Err(PgError::InvalidIdentifier(format!(
            "channel name must be 1..=63 ASCII identifier bytes (got {} bytes)",
            bytes.len()
        )));
    }
    let first = bytes[0];
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return Err(PgError::InvalidIdentifier(
            "channel name must start with an ASCII letter or underscore".into(),
        ));
    }
    if !bytes[1..].iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_') {
        return Err(PgError::InvalidIdentifier(
            "channel name may contain only ASCII letters, digits, and underscores".into(),
        ));
    }
    Ok(channel)
}

/// Sends a notification on `channel` with `payload` through `pool` using strictly parameterized
/// `SELECT pg_notify($1, $2)`.
///
/// Fails immediately with [`PgError::InvalidIdentifier`] if `channel` fails [`validate_channel`].
pub async fn notify(pool: &Pool, channel: &str, payload: &str) -> Result<(), PgError> {
    let channel = validate_channel(channel)?;
    let client = pool.checkout_client().await?;
    let stmt = client.prepare_cached("SELECT pg_notify($1, $2)").await?;
    client.execute(&stmt, &[&channel, &payload]).await?;
    Ok(())
}

/// A PostgreSQL asynchronous notification received by a [`Listener`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notification {
    /// Channel name on which the notification was raised.
    pub channel: String,
    /// Payload delivered verbatim by PostgreSQL.
    pub payload: String,
    /// Backend process ID of the notifying session.
    pub process_id: i32,
}

impl From<tokio_postgres::Notification> for Notification {
    fn from(n: tokio_postgres::Notification) -> Self {
        Self {
            channel: n.channel().to_string(),
            payload: n.payload().to_string(),
            process_id: n.process_id(),
        }
    }
}

/// Event yielded by [`Listener::recv_event`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ListenEvent {
    /// An asynchronous PostgreSQL `NOTIFY` payload received on a subscribed channel.
    Notification(Notification),
    /// The listener lost its PostgreSQL connection and has re-established `LISTEN` on all
    /// subscribed channels. Callers should re-sync any state that may have changed during
    /// the disconnect window.
    Reconnected,
}

fn build_listen_sql(channels: &[&str]) -> Result<String, PgError> {
    let mut sql = String::new();
    for ch in channels {
        let valid = validate_channel(ch)?;
        if !sql.is_empty() {
            sql.push(' ');
        }
        sql.push_str("LISTEN \"");
        sql.push_str(valid);
        sql.push_str("\";");
    }
    Ok(sql)
}

/// Executes `listen_sql` on `client` while concurrently driving `conn` so PostgreSQL replies
/// are processed and any early notifications are captured.
async fn establish_listen<S>(
    client: &Client,
    conn: &mut Connection<Socket, S>,
    listen_sql: &str,
) -> Result<Vec<Notification>, tokio_postgres::Error>
where
    S: tokio_postgres::tls::TlsStream + Unpin,
{
    let mut early = Vec::new();
    if listen_sql.is_empty() {
        return Ok(early);
    }
    let listen_fut = client.batch_execute(listen_sql);
    tokio::pin!(listen_fut);
    loop {
        tokio::select! {
            res = &mut listen_fut => {
                res?;
                return Ok(early);
            }
            msg = poll_fn(|cx| conn.poll_message(cx)) => {
                match msg {
                    Some(Ok(AsyncMessage::Notification(n))) => {
                        early.push(Notification::from(n));
                    }
                    Some(Ok(_)) => {}
                    Some(Err(e)) => return Err(e),
                    None => {
                        listen_fut.await?;
                        return Ok(early);
                    }
                }
            }
        }
    }
}

/// Dedicated PostgreSQL `LISTEN` connection with automatic reconnect and clean shutdown.
pub struct Listener {
    rx: mpsc::Receiver<ListenEvent>,
    shutdown_tx: watch::Sender<bool>,
    task: Option<JoinHandle<()>>,
}

impl Listener {
    /// Connects directly to `direct_url` with [`NoTls`] and subscribes to every validated channel
    /// in `channels`.
    ///
    /// Validates all channel names up front and confirms the initial connection and `LISTEN`
    /// statements have succeeded before returning.
    pub async fn connect(direct_url: &str, channels: &[&str]) -> Result<Listener, PgError> {
        Self::connect_with_tls(direct_url, NoTls, channels).await
    }

    /// Connects directly to `direct_url` using the supplied TLS connector `tls` and subscribes to
    /// every validated channel in `channels`.
    ///
    /// Validates all channel names up front and confirms the initial connection and `LISTEN`
    /// statements have succeeded before returning.
    pub async fn connect_with_tls<T>(
        direct_url: &str,
        tls: T,
        channels: &[&str],
    ) -> Result<Listener, PgError>
    where
        T: MakeTlsConnect<Socket> + Clone + Send + Sync + 'static,
        T::Stream: Send + Sync + 'static,
        T::TlsConnect: Send + Sync,
        <T::TlsConnect as TlsConnect<Socket>>::Future: Send,
    {
        let listen_sql = build_listen_sql(channels)?;
        let cfg: Config = direct_url.parse().map_err(PgError::Config)?;
        let (client, mut conn) = cfg.connect(tls.clone()).await.map_err(PgError::Db)?;

        let (tx, rx) = mpsc::channel(CHANNEL_CAPACITY);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        let early = establish_listen(&client, &mut conn, &listen_sql)
            .await
            .map_err(PgError::Db)?;
        for note in early {
            let _ = tx.try_send(ListenEvent::Notification(note));
        }

        let task = tokio::spawn(run_listener(
            client,
            conn,
            cfg,
            tls,
            listen_sql,
            tx,
            shutdown_rx,
        ));

        Ok(Listener { rx, shutdown_tx, task: Some(task) })
    }

    /// Receives the next [`ListenEvent`] (either a [`ListenEvent::Notification`] or a
    /// [`ListenEvent::Reconnected`] marker after a disconnect/reconnect), or `None` after
    /// shutdown.
    pub async fn recv_event(&mut self) -> Option<ListenEvent> {
        self.rx.recv().await
    }

    /// Receives the next PostgreSQL notification, skipping [`ListenEvent::Reconnected`] markers,
    /// or `None` after shutdown.
    ///
    /// Prefer [`Listener::recv_event`] when your application needs to re-sync state after a
    /// disconnect/reconnect gap.
    pub async fn recv(&mut self) -> Option<Notification> {
        loop {
            match self.recv_event().await? {
                ListenEvent::Notification(n) => return Some(n),
                ListenEvent::Reconnected => continue,
            }
        }
    }

    /// Signals the background listener task to stop and awaits its termination cleanly.
    pub async fn shutdown(mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
    }
}

async fn send_event(
    tx: &mpsc::Sender<ListenEvent>,
    shutdown_rx: &mut watch::Receiver<bool>,
    event: ListenEvent,
) -> bool {
    tokio::select! {
        changed = shutdown_rx.changed() => {
            if changed.is_err() || *shutdown_rx.borrow() {
                return false;
            }
            false
        }
        sent = tx.send(event) => sent.is_ok(),
    }
}

async fn run_listener<T>(
    mut client: Client,
    mut conn: Connection<Socket, T::Stream>,
    cfg: Config,
    tls: T,
    listen_sql: String,
    tx: mpsc::Sender<ListenEvent>,
    mut shutdown_rx: watch::Receiver<bool>,
) where
    T: MakeTlsConnect<Socket> + Clone + Send + Sync + 'static,
    T::Stream: Send + Sync + 'static,
    T::TlsConnect: Send + Sync,
    <T::TlsConnect as TlsConnect<Socket>>::Future: Send,
{
    let mut backoff = INITIAL_BACKOFF;

    loop {
        if *shutdown_rx.borrow() || tx.is_closed() {
            return;
        }

        // Drive the active connection until shutdown or disconnect.
        let mut disconnected = false;
        while !disconnected {
            tokio::select! {
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        return;
                    }
                }
                msg = poll_fn(|cx| conn.poll_message(cx)) => {
                    match msg {
                        Some(Ok(AsyncMessage::Notification(n))) => {
                            if !send_event(
                                &tx,
                                &mut shutdown_rx,
                                ListenEvent::Notification(Notification::from(n)),
                            )
                            .await
                            {
                                return;
                            }
                        }
                        Some(Ok(_)) => {}
                        Some(Err(_)) | None => {
                            disconnected = true;
                        }
                    }
                }
            }
        }

        // Keep `client` alive only while its connection was active; drop before reconnecting.
        drop(client);
        drop(conn);

        // Reconnect loop with capped exponential backoff (100ms -> 5s).
        loop {
            if *shutdown_rx.borrow() || tx.is_closed() {
                return;
            }
            tokio::select! {
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        return;
                    }
                }
                _ = tokio::time::sleep(backoff) => {}
            }
            if *shutdown_rx.borrow() || tx.is_closed() {
                return;
            }

            let connect_res = tokio::select! {
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        return;
                    }
                    continue;
                }
                res = cfg.connect(tls.clone()) => res,
            };

            match connect_res {
                Ok((new_client, mut new_conn)) => {
                    let listen_res = tokio::select! {
                        changed = shutdown_rx.changed() => {
                            if changed.is_err() || *shutdown_rx.borrow() {
                                return;
                            }
                            continue;
                        }
                        res = establish_listen(&new_client, &mut new_conn, &listen_sql) => res,
                    };
                    if let Ok(early) = listen_res {
                        if !send_event(&tx, &mut shutdown_rx, ListenEvent::Reconnected).await {
                            return;
                        }
                        for note in early {
                            if !send_event(
                                &tx,
                                &mut shutdown_rx,
                                ListenEvent::Notification(note),
                            )
                            .await
                            {
                                return;
                            }
                        }
                        client = new_client;
                        conn = new_conn;
                        backoff = INITIAL_BACKOFF;
                        break;
                    }
                }
                Err(_) => {}
            }

            backoff = (backoff.saturating_mul(2)).min(MAX_BACKOFF);
        }
    }
}
