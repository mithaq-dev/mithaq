//! A private Postgres cluster for tests and benchmarks: `initdb` once under a directory, listen on
//! a unix socket only, one database per test.
//!
//! It needs `initdb`, `pg_ctl` and `psql` on `PATH`. Nothing here is used by a service: a service
//! connects to its own database through [`crate::conn::Pool`].

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

/// The role every private cluster is created with (trust authentication on the socket).
pub const USER: &str = "mithaq";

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
        let root = &std::path::absolute(root).expect("the cluster's root as an absolute path");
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
        let mut opts = format!("-p {port} -k {} -c listen_addresses='' -c max_connections=300 -c shared_buffers=256MB", sock.display());
        if !durable {
            opts.push_str(" -c fsync=off -c synchronous_commit=off -c full_page_writes=off");
        }
        run(Command::new("pg_ctl").arg("-D").arg(&data).arg("-l").arg(root.join("log")).arg("-o").arg(opts).args(["-w", "start"]));
        Pg { data, sock, port, stopped: AtomicBool::new(false) }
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
        format!("host={} port={} user={USER} dbname={db}", self.sock.display(), self.port)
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
