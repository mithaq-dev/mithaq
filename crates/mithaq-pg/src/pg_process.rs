//! A private Postgres cluster for tests and benchmarks: `initdb` once under a directory, listen on
//! a unix socket only, one database per test.
//!
//! It needs `initdb`, `pg_ctl` and `psql` on `PATH`. Nothing here is used by a service: a service
//! connects to its own database through [`crate::conn::Pool`].

use std::net::TcpListener;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// The role every private cluster is created with (trust authentication on the socket).
pub const USER: &str = "mithaq";

/// Allocates an ephemeral free local TCP port so concurrent private Postgres clusters get
/// non-colliding unix socket names (`.s.PGSQL.<port>`).
pub fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("allocate free local port")
        .local_addr()
        .expect("local addr")
        .port()
}

/// Single-quotes `s` for `pg_ctl -o` (POSIX shell word splitting), escaping embedded `'`.
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Formats a libpq keyword/value `host=` value, quoting it when it contains whitespace or quotes.
fn libpq_host(path: &Path) -> String {
    let raw = path.display().to_string();
    if raw.chars().any(|c| c.is_whitespace() || c == '\'' || c == '\\') {
        format!("'{}'", raw.replace('\\', "\\\\").replace('\'', "\\'"))
    } else {
        raw
    }
}

/// RAII cleanup guard for a directory before [`TempPg`] takes ownership, so a panic during
/// `initdb` or `pg_ctl start` leaves no orphaned temp directory behind.
struct DirGuard(Option<PathBuf>);

impl Drop for DirGuard {
    fn drop(&mut self) {
        if let Some(dir) = self.0.take() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// A temporary private Postgres cluster rooted in a unique per-process/per-call directory under
/// [`std::env::temp_dir`] on a dynamically chosen free port.
///
/// Stops the server and removes its temporary directory when dropped (including on panic).
pub struct TempPg {
    pg: Pg,
    root: PathBuf,
}

impl TempPg {
    /// Starts a temporary cluster for `tag` in a unique directory under [`std::env::temp_dir`] on
    /// a dynamically allocated free port. Cleans up the directory even if [`Pg::start`] panics.
    pub fn start(tag: &str, durable: bool) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let port = free_port();
        let root = std::env::temp_dir().join(format!("miq-pg-{tag}-{}-{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create isolated cluster directory");
        let canonical = root.canonicalize().expect("canonicalize isolated cluster directory");
        let mut guard = DirGuard(Some(canonical.clone()));
        let pg = Pg::start(&canonical, port, durable);
        guard.0 = None;
        Self { pg, root: canonical }
    }

    /// Returns `None` (with a skip note on stderr) if `initdb` is not on `PATH`; otherwise starts
    /// an isolated non-durable temporary cluster for `tag`.
    pub fn try_start(tag: &str) -> Option<Self> {
        if Command::new("initdb").arg("--version").output().is_err() {
            eprintln!("skipped: initdb is not on PATH");
            return None;
        }
        Some(Self::start(tag, false))
    }

    /// The temporary root directory of this cluster (removed on drop).
    pub fn root(&self) -> &Path {
        &self.root
    }
}

impl Deref for TempPg {
    type Target = Pg;
    fn deref(&self) -> &Pg {
        &self.pg
    }
}

impl Drop for TempPg {
    fn drop(&mut self) {
        self.pg.stop();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// A running private cluster. It is stopped when dropped (a test that panics before
/// [`Pg::stop`] leaves no server behind), and [`Pg::start`] stops one an earlier run left.
pub struct Pg {
    /// The cluster's data directory.
    pub data: PathBuf,
    /// The directory of its unix socket.
    pub sock: PathBuf,
    /// Its port (the socket's file name carries it; nothing listens on TCP).
    pub port: u16,
    /// Whether [`Pg::stop`] has run: it stops the cluster once.
    stopped: AtomicBool,
}

fn run(cmd: &mut Command) {
    let out = cmd.output().unwrap_or_else(|e| panic!("{cmd:?}: {e}"));
    if !out.status.success() {
        panic!("{:?}: {}{}", cmd, String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    }
}

impl Pg {
    /// Starts a cluster under `root`, initializing it on first use. `durable` keeps Postgres's
    /// defaults (`fsync = on`, synchronous commit): what a benchmark must measure. Without it the
    /// cluster trades durability for speed, which is right for tests that only compare results.
    /// A relative `root` is taken from the current directory (Postgres's `-k` needs an absolute
    /// socket directory).
    pub fn start(root: &Path, port: u16, durable: bool) -> Pg {
        std::fs::create_dir_all(root).expect("create the cluster's root directory");
        let root = &root.canonicalize().expect("the cluster's root as an absolute path");
        let data = root.join("data");
        let sock = root.join("sock");
        std::fs::create_dir_all(&sock).expect("create the socket directory");
        // a server an earlier run left (killed, or a test that panicked before `stop`): stop it, and
        // remove its lock file if it is dead already
        let pid = data.join("postmaster.pid");
        if pid.exists() {
            let _ = Command::new("pg_ctl").arg("-D").arg(&data).args(["-m", "immediate", "-w", "stop"]).output();
            let _ = std::fs::remove_file(&pid);
        }
        if !data.join("PG_VERSION").exists() {
            let mut init = Command::new("initdb");
            init.arg("-D").arg(&data).args(["-A", "trust", "-U", USER]);
            if !durable {
                init.arg("--no-sync");
            }
            run(&mut init);
        }
        let sock_q = shell_quote(&sock.display().to_string());
        let mut opts = format!("-p {port} -k {sock_q} -c listen_addresses='' -c max_connections=300 -c shared_buffers=256MB");
        if !durable {
            opts.push_str(" -c fsync=off -c synchronous_commit=off -c full_page_writes=off");
        }
        run(Command::new("pg_ctl").arg("-D").arg(&data).arg("-l").arg(root.join("log")).arg("-o").arg(opts).args(["-w", "start"]));
        Pg { data, sock, port, stopped: AtomicBool::new(false) }
    }

    /// Convenience wrapper for [`TempPg::start`]: starts an isolated temporary cluster for `tag`
    /// under [`std::env::temp_dir`] on a free port, cleaned up on drop.
    pub fn start_temp(tag: &str, durable: bool) -> TempPg {
        TempPg::start(tag, durable)
    }

    /// Stops the cluster; its data directory stays. A second call (or the drop after it) does
    /// nothing.
    pub fn stop(&self) {
        if !self.stopped.swap(true, Ordering::SeqCst) {
            let _ = Command::new("pg_ctl").arg("-D").arg(&self.data).args(["-m", "fast", "-w", "stop"]).output();
        }
    }

    /// The connection string of database `db`.
    pub fn url(&self, db: &str) -> String {
        format!("host={} port={} user={USER} dbname={db}", libpq_host(&self.sock), self.port)
    }

    /// Runs `sql` in `db` and panics, with Postgres's message, if any statement fails.
    pub fn psql(&self, db: &str, sql: &str) {
        use std::io::Write;
        let mut child = Command::new("psql")
            .args(["-X", "-q", "-v", "ON_ERROR_STOP=1", "-h"])
            .arg(&self.sock)
            .args(["-p", &self.port.to_string(), "-U", USER, "-d", db])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("start psql");
        child.stdin.take().expect("psql's stdin").write_all(sql.as_bytes()).expect("write to psql");
        let out = child.wait_with_output().expect("wait for psql");
        if !out.status.success() {
            panic!("psql: {}", String::from_utf8_lossy(&out.stderr));
        }
    }

    /// A fresh database `db` holding `schema` (SQL text) and the runtime's own tables
    /// ([`crate::engine::RUNTIME_TABLES`]). An existing database of that name is dropped first.
    pub fn fresh_db(&self, db: &str, schema: &str) {
        self.psql("postgres", &format!("DROP DATABASE IF EXISTS {db} WITH (FORCE)"));
        self.psql("postgres", &format!("CREATE DATABASE {db}"));
        self.psql(db, schema);
        self.psql(db, crate::engine::RUNTIME_TABLES);
    }

    /// A fresh database `db` copied from `template` (made once with [`Pg::fresh_db`]): the cheap
    /// way to give every test its own database. No session may be connected to `template`.
    pub fn db_from_template(&self, db: &str, template: &str) {
        self.psql("postgres", &format!("DROP DATABASE IF EXISTS {db} WITH (FORCE)"));
        self.psql("postgres", &format!("CREATE DATABASE {db} TEMPLATE {template}"));
    }
}

impl Drop for Pg {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_quote_handles_spaces_and_single_quotes() {
        assert_eq!(shell_quote("/tmp/a dir/sock"), "'/tmp/a dir/sock'");
        assert_eq!(shell_quote("/tmp/o'reilly/sock"), "'/tmp/o'\\''reilly/sock'");
        assert_eq!(libpq_host(Path::new("/tmp/plain/sock")), "/tmp/plain/sock");
        assert_eq!(libpq_host(Path::new("/tmp/with space/sock")), "'/tmp/with space/sock'");
    }

    #[test]
    fn pg_start_handles_directory_with_spaces() {
        if Command::new("initdb").arg("--version").output().is_err() {
            eprintln!("skipped: initdb is not on PATH");
            return;
        }
        let pg = TempPg::start("with spaces", false);
        pg.fresh_db("space_test", "CREATE TABLE t (id int PRIMARY KEY);");
        let root = pg.root().to_path_buf();
        assert!(root.exists());
        drop(pg);
        assert!(!root.exists(), "TempPg must remove its temp dir on drop");
    }
}
