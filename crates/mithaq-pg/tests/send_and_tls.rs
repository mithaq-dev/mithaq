//! Compile-time and runtime regression tests for P0-1 (`Send` futures and handles) and P0-2
//! (generic TLS connectors and non-panicking pool/connection error handling).

use std::future::{Future, IntoFuture};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use mithaq::prelude::*;
use mithaq_pg::conn::Conn;
use mithaq_pg::{Connect, Fault, FaultKind, PgApp, PgError, Pool, PostgresStore as _, Strategy};
use tokio_postgres::tls::{ChannelBinding, MakeTlsConnect, TlsConnect, TlsStream};
use tokio_postgres::{NoTls, Socket};

#[store(keeper = postgres)]
pub struct Shop;

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct CouponId(pub i64);

#[kind(in = Shop, stored_as = "coupons")]
pub struct Coupon {
    #[key]
    pub id: CouponId,
    pub cap: i64,
    pub used: i64,
}

#[derive(Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    NoCoupon,
    CouponSpent,
}

#[derive(Request)]
pub struct UseCoupon {
    pub coupon: CouponId,
}

#[deed]
pub fn use_coupon(world: &World<Shop>, req: UseCoupon) -> Result<(), Refuse> {
    let c = world.require(Coupon::key(req.coupon), Refuse::NoCoupon)?;
    world.ensure(c.used < c.cap, Refuse::CouponSpent)?;
    world.update(c, |c| c.used += 1);
    Ok(())
}

app! {
    pub Shop {
        kinds: [Coupon],
        deeds: [use_coupon],
    }
}

fn assert_send<T: Send>(_: &T) {}
fn assert_send_sync<T: Send + Sync>(_: &T) {}

#[test]
fn handles_and_futures_are_send() {
    fn check_types(pool: Pool, conn: Conn, app: PgApp<Shop>, connect: Connect<Shop>) {
        assert_send_sync(&pool);
        assert_send(&conn);
        assert_send_sync(&app);
        assert_send(&connect);

        let connect_fut = connect.into_future();
        assert_send(&connect_fut);

        let run_fut = app.run(use_coupon, UseCoupon { coupon: CouponId(1) });
        assert_send(&run_fut);

        let stats_fut = app.run_with_stats(use_coupon, UseCoupon { coupon: CouponId(1) });
        assert_send(&stats_fut);

        let take_fut = pool.take();
        assert_send(&take_fut);
    }

    // Exercise the compile-time checks without needing a live Postgres server.
    let _ = check_types;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pg_app_run_works_inside_tokio_spawn_and_returns_err_when_unreachable() {
    let pool = Pool::connect("postgres://nobody@127.0.0.1:1/nothing?connect_timeout=1")
        .expect("syntactically valid Postgres URL");
    let app = Arc::new(Shop::for_test(pool, Strategy::Planned));

    let handle = tokio::spawn({
        let app = Arc::clone(&app);
        async move { app.run(use_coupon, UseCoupon { coupon: CouponId(7) }).await }
    });

    let res = handle.await.expect("spawned task must not panic");
    match res {
        Err(Fault::Store(d)) => {
            assert_eq!(d.kind, FaultKind::Dependency);
            assert!(!d.message.is_empty(), "expected non-empty fault message");
        }
        other => panic!("expected Err(Fault::Store(_)) on unreachable server, got {other:?}"),
    }
}

#[tokio::test]
async fn invalid_postgres_url_returns_err_without_panicking() {
    let err = Pool::connect("not a postgres url ://???")
        .err()
        .expect("invalid URL must fail");
    assert!(matches!(err, PgError::Config(_)), "expected PgError::Config, got {err:?}");

    let err_tls = Pool::connect_with_tls("not a postgres url ://???", NoTls)
        .err()
        .expect("invalid URL with TLS must fail");
    assert!(matches!(err_tls, PgError::Config(_)), "expected PgError::Config, got {err_tls:?}");

    // Legacy `Pool::new` must also not panic on an invalid URL; checkout/connect returns Err.
    let bad_pool = Pool::new("not a postgres url ://???", Duration::ZERO);
    let take_err = bad_pool.take().await.err().expect("take on invalid Pool::new must return Err");
    assert!(matches!(take_err, PgError::InvalidPool(_)), "expected PgError::InvalidPool, got {take_err:?}");

    let connect_err = Shop::connect(bad_pool).await.err().expect("Shop::connect on invalid Pool::new must return Err");
    assert!(matches!(connect_err, Fault::Schema(_)), "expected Fault::Schema, got {connect_err:?}");

    let conn_err = Conn::try_connect("not a postgres url ://???", Duration::ZERO)
        .await
        .err()
        .expect("Conn::try_connect on invalid URL must return Err");
    assert!(matches!(conn_err, PgError::Config(_)), "expected PgError::Config, got {conn_err:?}");
}

#[tokio::test]
async fn unreachable_postgres_server_returns_err_without_panicking() {
    let url = "postgres://nobody@127.0.0.1:1/nothing?connect_timeout=1";

    let pool = Pool::connect(url).expect("valid URL");
    let take_err = pool.take().await.err().expect("unreachable server must fail checkout");
    assert!(matches!(take_err, PgError::Pool(_)), "expected PgError::Pool, got {take_err:?}");

    let connect_err = Shop::connect(pool)
        .await
        .err()
        .expect("unreachable server must fail Shop::connect");
    assert!(matches!(connect_err, Fault::Schema(_)), "expected Fault::Schema, got {connect_err:?}");

    let conn_err = Conn::try_connect(url, Duration::ZERO)
        .await
        .err()
        .expect("unreachable server must fail Conn::try_connect");
    assert!(matches!(conn_err, PgError::Pool(_)), "expected PgError::Pool, got {conn_err:?}");
}

/// Custom `MakeTlsConnect<Socket>` proving `Pool::connect_with_tls` / `Pool::with_tls` accept
/// arbitrary TLS connectors (e.g. `tokio-postgres-rustls`, `postgres-native-tls`) without
/// hardcoding `NoTls`.
#[derive(Clone)]
struct MockTls {
    calls: Arc<AtomicUsize>,
}

#[derive(Debug)]
struct MockTlsError;

impl std::fmt::Display for MockTlsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("mock TLS rejected handshake")
    }
}

impl std::error::Error for MockTlsError {}

struct MockTlsStream;

impl tokio::io::AsyncRead for MockTlsStream {
    fn poll_read(
        self: Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
        _buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

impl tokio::io::AsyncWrite for MockTlsStream {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::task::Poll::Ready(Ok(buf.len()))
    }
    fn poll_flush(
        self: Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
    fn poll_shutdown(
        self: Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

impl TlsStream for MockTlsStream {
    fn channel_binding(&self) -> ChannelBinding {
        ChannelBinding::none()
    }
}

struct MockTlsConnect;

impl TlsConnect<Socket> for MockTlsConnect {
    type Stream = MockTlsStream;
    type Error = MockTlsError;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Stream, Self::Error>> + Send>>;

    fn connect(self, _stream: Socket) -> Self::Future {
        Box::pin(async { Err(MockTlsError) })
    }
}

impl MakeTlsConnect<Socket> for MockTls {
    type Stream = MockTlsStream;
    type TlsConnect = MockTlsConnect;
    type Error = MockTlsError;

    fn make_tls_connect(&mut self, _domain: &str) -> Result<Self::TlsConnect, Self::Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(MockTlsConnect)
    }
}

#[tokio::test]
async fn generic_tls_connector_works_with_pool_and_conn() {
    let calls = Arc::new(AtomicUsize::new(0));
    let tls = MockTls { calls: Arc::clone(&calls) };

    // Bind a local listener that accepts and immediately closes TCP so tokio-postgres starts the
    // TLS negotiation path when `sslmode=require` is set.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind local listener");
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        if let Ok((mut sock, _)) = listener.accept().await {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut buf = [0u8; 8];
            let _ = sock.read_exact(&mut buf).await;
            // Reply 'S' to the Postgres SSLRequest so tokio-postgres invokes `MakeTlsConnect`.
            let _ = sock.write_all(b"S").await;
        }
    });

    let url = format!("postgres://nobody@127.0.0.1:{}/nothing?sslmode=require", addr.port());
    let pool = Pool::connect_with_tls(&url, tls).expect("valid TLS pool URL");
    assert_send_sync(&pool);

    let err = pool.take().await.err().expect("mock TLS handshake must fail cleanly");
    assert!(matches!(err, PgError::Pool(_)), "expected PgError::Pool, got {err:?}");
    assert!(calls.load(Ordering::SeqCst) >= 1, "expected MakeTlsConnect::make_tls_connect to be called");
    let _ = server.await;
}
