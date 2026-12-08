//! `miq`: Mithaq's command line. `miq --help` prints [`HELP`].

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use mithaq_planner::spans::SourceMap;
use serde_json::{json, Value};

mod diag;

const HELP: &str = "\
miq: export Rust deeds as text, check them with mithaq-check, read what was checked

usage: miq <command> [arguments]

  check [TARGET...] [--all] [--only-refused] [--compact] [--deed NAME[,NAME..]] [--controls]
        [--raw] [--since FILE] [--write-verdicts FILE] [--deny-anomalies KIND,..]
        [--incremental] [--no-locks] [--json]
      Checks each TARGET; with none, the package of ./Cargo.toml. A TARGET is
        FILE.miq   a design or a batch of designs
        DIR        its whole.miq: every deed of the catalog in one design
        PACKAGE    a Cargo package with a `PACKAGE-export` binary: exported to
                   target/miq/PACKAGE, then checked as a DIR. A directory that holds a
                   Cargo.toml and no .miq export is its package (`miq check my-app`
                   works where ./my-app/ is the package's directory)
      A design is checked once, every refusal found (the checker's `checkAll`). Where a
      names.txt lies beside the file, it prints one line per deed (`ok` or `REFUSED`, by
      the deed each refusal is placed at), then the design's own line; else one line per
      design. Under a refused deed or design: a code (`M0401`), the Rust lines it is about
      (from the spans.json an export writes beside its files), a schematic timeline of the
      race and what to try. A file with no spans.json beside it gets the refusal's own
      line, with its code.
        --raw          the refusal as the checker gave it, in the design's numbers, one line
                       each; `deed N` and `kind N` carry their names where a names.txt lies
                       beside the file
        --since FILE   compare with the verdicts FILE holds: a design that passed then and is
                       refused now is said so, with the writes other deeds make now and did
                       not make then
        --write-verdicts FILE
                       keep this run's verdicts in FILE, for a later --since
        --deny-anomalies KIND,..
                       fail (exit 1) where a deed accepts a stale read of one of these kinds
                       (`world.snapshot`). Every accepted anomaly is listed
                       under `accepted anomalies:`, with its reason and line, on every run
        --all          every refusal of a deed or design, not only the first
        --only-refused no `ok` line: the refused deeds and designs, the table, the counts
        --compact      one line per refusal, every one: code, file:line, deed, what it is
                       (`M0301  src/pay.rs:64  refund  ..; writer holds: no lock on `Wallet``)
        --deed NAME[,NAME..]
                       only these deeds: every refusal of each, drawn in full; the whole
                       design is still checked, so what other deeds do to them counts
        --controls     also a DIR's controls.miq: each deed with a protection taken away,
                       inside the whole design (the other deeds as they are). A PACKAGE
                       is exported with its controls only with this flag (they are most of
                       an export's time); `miq export` always writes them.
                       They are counted apart (`controls: 8 broken variants refused, 7 ok`):
                       a refused control is the protection doing its work, and a control
                       that passes says the whole design did not need it there
        --incremental  answer from a cache (.miq-cache beside the file) where a design is
                       unchanged, or one deed of it changed
        --no-locks     leave the lock reliance fields out of the answers (seen with --json)
        --json         mithaq-check's answers as they are, one JSON object per design
      A deed that cannot be exported (a write no path reaches, no path that commits) is
      shown at its line, and the rest of the catalog is checked without it.
      Exit code 0: every design passes; 1: a deed or design is refused or a deed was left
      out (a control of --controls never counts); 2: usage or a failed tool.

  explain [CODE]
      A code's page: what it means in plain words, the schematic timeline of its race and
      what to try, in order. With no CODE, every code.

  show [DIR | PACKAGE] DEED [DEED..]
      Each deed's traced paths: per path its locks, its questions (reads and guards) and its
      writes in Rust names, each with its source line, and the locks its design takes.
      Several deeds (`a b` or `a,b`) are shown from one export; a DIR that holds an export
      (target/miq/PACKAGE) is read as it is, with no export. With no DIR or PACKAGE, its
      deeds are of the package of ./Cargo.toml.

  contention [DIR | PACKAGE]
      The contention the planner predicts for the catalog, before any load test (the
      export's contention.txt): each lock key with the deeds that take it, how and from
      which values; the deeds that can wait on each other (a key both take, one
      exclusively); HOT keys (taken exclusively with no request value: every request of
      the deed queues on it); SAME keys (taken exclusively from a request value: requests
      naming the same value queue on it). With no argument, the package of ./Cargo.toml.

  repro CODE | repro <DIR | PACKAGE> DEED
      Prints a test to adapt that forces a code's timeline on Postgres (`Conn::pause`),
      to see the order break under `Strategy::Unprotected`. For a DEED: the test of its
      first refusal, or of the first refused control of it, with the other deed named.

  export PACKAGE [--out DIR]
      Runs the package's `PACKAGE-export` binary: whole.miq, controls.miq, names.txt,
      spans.json and contention.txt in DIR (default target/miq/PACKAGE).

  emit [--keeper NAME] [DIR | PACKAGE] [--out FILE]
      Emits pre-deployable store setup artifacts for a keeper, writing to stdout unless
      --out FILE is given. With no DIR or PACKAGE, uses the package of ./Cargo.toml.
        --keeper NAME  target keeper (`--adapter NAME` is an alias). Supported: `postgres`
                       (alias `pg`: `mithaq_outbox`, `idempotency_keys`, and `CREATE OR
                       REPLACE FUNCTION land_<hash>` for `Connect::no_ddl`). When omitted,
                       auto-detects the keeper from the package's deployment.

  inspect <FILE.miq | DIR> [--deed NAME|N] [--item ID] [--flat]
      Prints the text IR as mithaq-check reads it. A DIR means its whole.miq.
        --deed NAME|N  one deed written out in full, by its name (names.txt) or by its
                       index
        --item ID      one design of a batch file
        --flat         without shared definitions (`%hash` references written out)

  test [--bless] [SUITE...]
      Exports and checks the conformance suites (mithaq-classics, venue-desk,
      mithaq-features) and compares the answers with each suite's expect.json.
      --bless rewrites expect.json from the current answers.

  scrub DIR | scrub --words
      The identifier check a gap report must pass (docs/neutral-vocabulary.txt);
      --words prints the allowed words.

  bench [ARGUMENTS...]
      Runs bench/run.sh with the arguments, e.g. miq bench --scenario flash-sale
      (scenarios: cloud, flash-sale, hot-cap; options: --modes, --workers, --seconds, --rtt-us).

  -h, --help       this text
  -V, --version    the version

mithaq-check is the first found of: $MITHAQ_CHECK, beside miq, on PATH (install with
scripts/get-mithaq-check.sh; see docs/CHECKER.md).
";

const BENCH_HELP: &str = "\
usage: miq bench [ARGUMENTS...]

Runs bench/run.sh (mithaq-bench) with the given arguments:
  --scenario cloud|flash-sale|hot-cap   benchmark scenario (default: cloud)
  --seconds N                           measured duration in seconds (default: 10)
  --warmup N                            warm-up duration in seconds (default: 2)
  --workers N                           concurrent worker count (default: 64)
  --rtt-us N                            simulated DB round trip in microseconds
  --modes a,b,..                        comma-separated modes to run
  --port N                              private Postgres port (default: free ephemeral port)
  --cap N                               promotion cap for hot-cap (default: 5000)
  --parts N                             pool shard count for hot-cap (default: 16)

With DATABASE_URL set, runs in that database (dropping the venue desk's tables first).
Otherwise starts a private durable Postgres in a temporary directory and deletes it afterwards.
";

/// Every top-level subcommand `miq` recognizes.
const COMMANDS: &[&str] = &["check", "explain", "show", "contention", "repro", "export", "emit", "inspect", "test", "scrub", "bench"];

/// The suites `test` covers when none is named: a package and the directory of its `expect.json`.
const SUITES: &[(&str, &str)] = &[("mithaq-classics", "tests/bench"), ("venue-desk", "bench/mithaq-app"), ("mithaq-features", "tests/features")];

fn main() -> ExitCode {
    // a reader that stops early (`miq check DIR | head`) closes the pipe: every `print!` then
    // panics; stop quietly instead, as a pipe's writer does (exit 141, a SIGPIPE's code)
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let p = info.payload();
        let msg = p.downcast_ref::<String>().map(String::as_str).or_else(|| p.downcast_ref::<&str>().copied()).unwrap_or("");
        if msg.starts_with("failed printing to stdout") && msg.contains("Broken pipe") {
            std::process::exit(141);
        }
        hook(info)
    }));
    let args: Vec<String> = std::env::args().skip(1).collect();
    let strs: Vec<&str> = args.iter().map(String::as_str).collect();
    let r = match strs.as_slice() {
        ["-V" | "--version"] => {
            println!("miq {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        [] => {
            eprint!("{HELP}");
            return ExitCode::from(2);
        }
        ["-h" | "--help", ..] => {
            print!("{HELP}");
            return ExitCode::SUCCESS;
        }
        ["bench", rest @ ..] if rest.iter().any(|a| matches!(*a, "-h" | "--help")) => {
            print!("{BENCH_HELP}");
            return ExitCode::SUCCESS;
        }
        [cmd, rest @ ..] if COMMANDS.contains(cmd) && rest.iter().any(|a| matches!(*a, "-h" | "--help")) => {
            print!("{HELP}");
            return ExitCode::SUCCESS;
        }
        ["bench", rest @ ..] => bench(rest),
        ["check", rest @ ..] => check(rest),
        ["explain"] => diag::explain(None).map(|t| print!("{t}")).map(|_| true),
        ["explain", code] => diag::explain(Some(code)).map(|t| print!("{t}")).map(|_| true),
        ["show", rest @ ..] => show(rest),
        ["contention"] => package_here("contention").and_then(|p| contention(&p)),
        ["contention", target] => contention(target),
        ["repro", rest @ ..] => repro(rest),
        ["export", package, rest @ ..] => export_to(package, rest),
        ["emit", rest @ ..] => emit(rest),
        ["inspect", rest @ ..] => inspect(rest),
        ["test", rest @ ..] => test(rest),
        ["scrub", "--words"] => scrub_words(),
        ["scrub", dir] => scrub(Path::new(dir)),
        _ => Err(match strs.first() {
            Some(c) if !COMMANDS.contains(c) => format!("unknown command `{c}`; the commands: {} (`miq --help` says what each does)", COMMANDS.join(", ")),
            _ => format!("`{}` is missing an argument, or has one too many (`miq --help` shows its form)", strs[0]),
        }),
    };
    match r {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("miq: {e}");
            ExitCode::from(2)
        }
    }
}

/// The directory of the workspace's `Cargo.toml`: where `target/`, the suites and `bench/` are.
/// The workspace is the current directory's, or that of the package `manifest` names.
fn workspace_root(manifest: Option<&Path>) -> Result<PathBuf, String> {
    let mut cmd = Command::new("cargo");
    cmd.args(["locate-project", "--workspace", "--message-format", "plain"]);
    if let Some(m) = manifest {
        cmd.arg("--manifest-path").arg(m);
    }
    let out = cmd.output().map_err(|e| format!("cargo: {e}"))?;
    let manifest = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
    match manifest.parent() {
        Some(root) if out.status.success() => Ok(root.to_path_buf()),
        _ => Err("this command needs a Cargo workspace: run it inside one (a FILE.miq or a DIR can be checked and inspected from anywhere)".into()),
    }
}

/// How an export ended.
#[derive(PartialEq)]
enum Exported {
    All,
    /// The files hold the catalog without the deeds that cannot be exported (spans.json says
    /// which, and where).
    LeftOut,
    /// Nothing to check; the binary has said why.
    Failed,
}

/// Runs `<package>-export -- --out <out>`. The package is one of the current directory's
/// workspace, or the one `manifest` is the `Cargo.toml` of. Without `controls`, the binary is
/// asked to leave `controls.miq` out (`mithaq_cli::NO_CONTROLS`).
fn export(package: &str, manifest: Option<&Path>, out: &Path, controls: bool) -> Result<Exported, String> {
    let mut cmd = Command::new("cargo");
    cmd.args(["run", "-q"]);
    match controls {
        true => cmd.env_remove(mithaq_cli::NO_CONTROLS),
        false => cmd.env(mithaq_cli::NO_CONTROLS, "1"),
    };
    match manifest {
        Some(m) => cmd.arg("--manifest-path").arg(m),
        None => cmd.args(["-p", package]),
    };
    let mut child = cmd.args(["--bin", &format!("{package}-export"), "--", "--out"]).arg(out).spawn().map_err(|e| format!("cargo: {e}"))?;
    // `cargo run -q` is silent while it compiles: say so when it takes long (a first build does).
    let start = std::time::Instant::now();
    let mut said = false;
    let st = loop {
        if let Some(st) = child.try_wait().map_err(|e| format!("cargo: {e}"))? {
            break st;
        }
        if !said && start.elapsed() >= std::time::Duration::from_secs(1) {
            eprintln!("miq: building {package}'s export (a first build takes a minute or so)...");
            said = true;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    if said {
        eprintln!("miq: built and exported in {:.0} s", start.elapsed().as_secs_f64());
    }
    Ok(match st.code() {
        Some(0) => Exported::All,
        Some(c) if c == mithaq_cli::LEFT_OUT as i32 => Exported::LeftOut,
        _ => Exported::Failed,
    })
}

fn export_dir(package: &str, manifest: Option<&Path>) -> Result<PathBuf, String> {
    Ok(workspace_root(manifest)?.join("target/miq").join(package))
}

/// The value of a `name = "value"` line of a `Cargo.toml`, whatever follows it (a comment).
fn name_value(line: &str) -> Option<&str> {
    let quoted = line.trim().strip_prefix("name")?.trim_start().strip_prefix('=')?.trim_start().strip_prefix('"')?;
    quoted.split_once('"').map(|(name, _)| name)
}

/// The `name` of the `[package]` table of a `Cargo.toml`.
fn package_name(manifest: &str) -> Option<String> {
    let table = manifest.split("\n[").find_map(|t| t.strip_prefix("package]").or_else(|| t.strip_prefix("[package]")))?;
    table.lines().find_map(name_value).map(str::to_string)
}

fn export_to(package: &str, rest: &[&str]) -> Result<bool, String> {
    match rest {
        [] => Ok(export(package, None, &export_dir(package, None)?, true)? == Exported::All),
        ["--out", dir] => Ok(export(package, None, Path::new(dir), true)? == Exported::All),
        _ => Err("usage: miq export PACKAGE [--out DIR]".into()),
    }
}

/// `miq emit [--keeper NAME | --adapter NAME] [DIR | PACKAGE] [--out FILE]`:
/// runs `<package>-export -- --emit [--keeper NAME] [--out FILE]`.
fn emit(rest: &[&str]) -> Result<bool, String> {
    let usage = "usage: miq emit [--keeper NAME] [DIR | PACKAGE] [--out FILE]";
    let (mut target, mut keeper, mut out_file) = (None, None, None);
    let mut it = rest.iter().copied();
    while let Some(a) = it.next() {
        match a {
            "--keeper" | "--adapter" => {
                let k = it.next().ok_or(usage)?;
                keeper = Some(mithaq_cli::normalize_emit_keeper(k)?);
            }
            "--out" => out_file = Some(it.next().ok_or(usage)?),
            a if a.starts_with('-') => return Err(format!("emit: unknown flag `{a}` ({usage})")),
            a if target.is_none() => target = Some(a),
            _ => return Err(usage.into()),
        }
    }
    let (name, manifest) = match target {
        None => (package_here("emit")?, None),
        Some(t) => {
            let p = Path::new(t);
            if t.ends_with(".miq") || p.is_file() {
                return Err(format!("emit: `{t}` is a file, not a package (pass a Cargo package name or package directory, e.g. `miq emit venue-desk`)"));
            }
            let m = p.join("Cargo.toml");
            if p.is_dir() && m.is_file() {
                let text = std::fs::read_to_string(&m).map_err(|e| format!("{}: {e}", m.display()))?;
                let name = package_name(&text).ok_or_else(|| format!("emit: {} declares no [package] name", m.display()))?;
                (name, Some(m))
            } else if p.is_dir() {
                return Err(format!("emit: {} holds no Cargo.toml (pass a package name or package directory)", p.display()));
            } else {
                (t.trim_end_matches('/').to_string(), None)
            }
        }
    };
    let mut cmd = Command::new("cargo");
    cmd.args(["run", "-q"]);
    match &manifest {
        Some(m) => cmd.arg("--manifest-path").arg(m),
        None => cmd.args(["-p", &name]),
    };
    cmd.args(["--bin", &format!("{name}-export"), "--", "--emit"]);
    if let Some(k) = keeper {
        cmd.args(["--keeper", k]);
    }
    if let Some(file) = out_file {
        cmd.args(["--out", file]);
    }
    let mut child = cmd.spawn().map_err(|e| format!("cargo: {e}"))?;
    let start = std::time::Instant::now();
    let mut said = false;
    let st = loop {
        if let Some(st) = child.try_wait().map_err(|e| format!("cargo: {e}"))? {
            break st;
        }
        if !said && start.elapsed() >= std::time::Duration::from_secs(1) {
            eprintln!("miq: building {name}'s export...");
            said = true;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    if !st.success() {
        return Err(format!("emit: `{name}` failed to emit (above: what cargo or `{name}-export` said)"));
    }
    Ok(true)
}

fn checker() -> Result<PathBuf, String> {
    mithaq_cli::checker_path().ok_or_else(|| "mithaq-check not found: install it with scripts/get-mithaq-check.sh (see docs/CHECKER.md), put it on PATH, or set MITHAQ_CHECK to its path (the script installs into ~/.local/bin unless given --dir: if you ran it, that folder is not on PATH)".to_string())
}

/// `mithaq-check <args>` on `input`: its standard output, where it exited 0.
fn checker_stdout(checker: &Path, args: &[&str], input: &str) -> Result<String, String> {
    let out = mithaq_cli::checker_output(checker, args, input)?;
    if !out.status.success() {
        return Err(format!("mithaq-check {}: {}\n{}", args[0], out.status, String::from_utf8_lossy(&out.stderr).trim_end()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The names behind one design's numbers.
#[derive(Default)]
struct Section {
    id: String,
    /// The deeds, by index.
    deeds: Vec<String>,
    /// The kinds, by number.
    kinds: BTreeMap<u64, String>,
    /// Each kind's fields, by the kind's number, then the field's.
    fields: BTreeMap<u64, Vec<String>>,
}

/// The names of each design, from the `names.txt` an export writes beside its files: per whole
/// design a line `# whole`, then `deed 2 = book_room` and `k3 = Booking: ..` lines. Empty where
/// there is no such file.
struct Names(Vec<Section>);

impl Names {
    fn beside(file: &Path) -> Names {
        Names::read(&std::fs::read_to_string(file.with_file_name("names.txt")).unwrap_or_default())
    }

    fn read(text: &str) -> Names {
        let mut out: Vec<Section> = Vec::new();
        for line in text.lines() {
            if let Some(id) = line.strip_prefix("# ") {
                out.push(Section { id: id.to_string(), ..Default::default() });
            } else if let (Some((_, name)), Some(s)) = (line.strip_prefix("deed ").and_then(|l| l.split_once(" = ")), out.last_mut()) {
                s.deeds.push(name.to_string());
            } else if let (Some((k, name)), Some(s)) = (line.strip_prefix('k').and_then(|l| l.split_once(" = ")), out.last_mut()) {
                if let Ok(k) = k.parse() {
                    s.kinds.insert(k, name.split(':').next().unwrap_or(name).to_string());
                    // `.0 id, .1 room_id`
                    let fields = name.split_once(": ").map(|(_, f)| f.split(", ").map(|f| f.split_once(' ').map_or(f, |(_, n)| n).to_string()).collect());
                    s.fields.insert(k, fields.unwrap_or_default());
                }
            }
        }
        Names(out)
    }

    /// The design an item's numbers are those of: its own, or for a control (`book_room: without
    /// its locks`) the whole design its deed is one of.
    fn section(&self, id: &str) -> Option<&Section> {
        let own = id.split(':').next().unwrap_or(id);
        self.0.iter().find(|s| s.id == id).or_else(|| self.0.iter().find(|s| s.deeds.iter().any(|d| d == own)))
    }

    /// The name of deed `idx` of the item `id`.
    fn deed(&self, id: &str, idx: usize) -> Option<String> {
        self.section(id)?.deeds.get(idx).cloned()
    }

    /// The name of kind `k` in the item `id`.
    fn kind(&self, id: &str, k: u64) -> Option<String> {
        self.section(id)?.kinds.get(&k).cloned()
    }

    /// The number of the kind named `kind` in the item `id`.
    fn kind_id(&self, id: &str, kind: &str) -> Option<u64> {
        self.section(id)?.kinds.iter().find(|(_, n)| *n == kind).map(|(k, _)| *k)
    }

    /// The name of field `f` of the kind named `kind` in the item `id`.
    fn field(&self, id: &str, kind: &str, f: u64) -> Option<String> {
        let s = self.section(id)?;
        let k = s.kinds.iter().find(|(_, n)| *n == kind)?.0;
        s.fields.get(k)?.get(f as usize).cloned()
    }
}

/// Keeper display names extracted from a `.miq` file's `kinds` and `offers` (`arenaOffer`) blocks,
/// supporting both inline blocks and hoisted shared `%hash` definitions.
#[derive(Default)]
struct Keepers {
    /// item id (empty for bare designs) -> (kind_id -> arena_id, arena_id -> keeper display name)
    items: BTreeMap<String, (BTreeMap<u64, u64>, BTreeMap<u64, String>)>,
    /// Unambiguous arena_id -> keeper display name across shared `ArenaOffer` definitions.
    shared_arenas: BTreeMap<u64, String>,
}

fn format_keeper_name(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    Some(match raw {
        "postgres" => "Postgres".to_string(),
        "sqlite" => "SQLite".to_string(),
        other => other.to_string(),
    })
}

/// Extracts the keeper name from an `arenaOffer` `name` string such as `"Records (postgres)"`.
fn keeper_from_offer_name(offer_name: &str) -> Option<String> {
    let inner = offer_name.strip_suffix(')')?.rsplit_once(" (")?.1;
    format_keeper_name(inner)
}

fn brace_delta(line: &str) -> (usize, usize) {
    let (mut open, mut close) = (0usize, 0usize);
    let mut in_str = false;
    let mut esc = false;
    for c in line.chars() {
        if in_str {
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                in_str = false;
            }
        } else {
            match c {
                '"' => in_str = true,
                '{' => open += 1,
                '}' => close += 1,
                _ => {}
            }
        }
    }
    (open, close)
}

impl Keepers {
    fn from_file(file: &Path) -> Keepers {
        std::fs::read_to_string(file).map(|t| Keepers::from_miq(&t)).unwrap_or_default()
    }

    fn from_miq(text: &str) -> Keepers {
        let mut items: BTreeMap<String, (BTreeMap<u64, u64>, BTreeMap<u64, String>)> = BTreeMap::new();
        let mut shared_kind: BTreeMap<String, (u64, u64)> = BTreeMap::new();
        let mut shared_kinds: BTreeMap<String, BTreeMap<u64, u64>> = BTreeMap::new();
        let mut shared_offer: BTreeMap<String, (u64, String)> = BTreeMap::new();
        let mut shared_offers: BTreeMap<String, BTreeMap<u64, String>> = BTreeMap::new();
        let mut shared_arena_candidates: BTreeMap<u64, std::collections::BTreeSet<String>> = BTreeMap::new();

        enum Container {
            None,
            SharedKind(String),
            SharedKindList(String),
            SharedOffer(String),
            SharedOfferList(String),
            ItemKindList,
            ItemOfferList,
        }
        enum Block {
            None,
            Kind { depth: usize, kind: Option<u64>, arena: Option<u64> },
            Offer { depth: usize, arena: Option<u64>, keeper: Option<String> },
        }

        let mut container = Container::None;
        let mut block = Block::None;
        let mut in_item = false;
        let mut cur_id = String::new();

        for raw in text.lines() {
            let line = raw.trim();
            match &mut block {
                Block::Kind { depth, kind, arena } => {
                    if *depth == 1 {
                        if let Some(k) = line.strip_prefix("kind: ").and_then(|s| s.parse::<u64>().ok()) {
                            *kind = Some(k);
                        } else if let Some(a) = line.strip_prefix("arena: ").and_then(|s| s.parse::<u64>().ok()) {
                            *arena = Some(a);
                        }
                    }
                    let (open, close) = brace_delta(line);
                    *depth = depth.saturating_add(open).saturating_sub(close);
                    if *depth == 0 {
                        let pair = kind.zip(*arena);
                        block = Block::None;
                        match &container {
                            Container::SharedKind(h) => {
                                if let Some(ka) = pair {
                                    shared_kind.insert(h.clone(), ka);
                                }
                                container = Container::None;
                            }
                            Container::SharedKindList(h) => {
                                if let Some((k, a)) = pair {
                                    shared_kinds.entry(h.clone()).or_default().insert(k, a);
                                }
                            }
                            Container::ItemKindList | Container::None if in_item => {
                                if let Some((k, a)) = pair {
                                    items.entry(cur_id.clone()).or_default().0.insert(k, a);
                                }
                            }
                            _ => {}
                        }
                    }
                    continue;
                }
                Block::Offer { depth, arena, keeper } => {
                    if *depth == 1 {
                        if let Some(a) = line.strip_prefix("arena: ").and_then(|s| s.parse::<u64>().ok()) {
                            *arena = Some(a);
                        } else if let Some(quoted) = line.strip_prefix("name: \"").and_then(|s| s.strip_suffix('"')) {
                            *keeper = keeper_from_offer_name(quoted);
                        }
                    }
                    let (open, close) = brace_delta(line);
                    *depth = depth.saturating_add(open).saturating_sub(close);
                    if *depth == 0 {
                        let pair = arena.zip(keeper.take());
                        block = Block::None;
                        match &container {
                            Container::SharedOffer(h) => {
                                if let Some((a, name)) = pair {
                                    shared_arena_candidates.entry(a).or_default().insert(name.clone());
                                    shared_offer.insert(h.clone(), (a, name));
                                }
                                container = Container::None;
                            }
                            Container::SharedOfferList(h) => {
                                if let Some((a, name)) = pair {
                                    shared_arena_candidates.entry(a).or_default().insert(name.clone());
                                    shared_offers.entry(h.clone()).or_default().insert(a, name);
                                }
                            }
                            Container::ItemOfferList | Container::None if in_item => {
                                if let Some((a, name)) = pair {
                                    items.entry(cur_id.clone()).or_default().1.insert(a, name);
                                }
                            }
                            _ => {}
                        }
                    }
                    continue;
                }
                Block::None => {}
            }

            // Top-level hoisted shared definitions: `%hash: Kind = kind {`, `%hash: [Kind] = [`,
            // `%hash: ArenaOffer = arenaOffer {`, `%hash: [ArenaOffer] = [`.
            if raw.starts_with('%') {
                if let Some((hash, rhs)) = line.split_once(": ") {
                    match rhs {
                        "Kind = kind {" => {
                            container = Container::SharedKind(hash.to_string());
                            block = Block::Kind { depth: 1, kind: None, arena: None };
                        }
                        "[Kind] = [" => {
                            container = Container::SharedKindList(hash.to_string());
                        }
                        "ArenaOffer = arenaOffer {" => {
                            container = Container::SharedOffer(hash.to_string());
                            block = Block::Offer { depth: 1, arena: None, keeper: None };
                        }
                        "[ArenaOffer] = [" => {
                            container = Container::SharedOfferList(hash.to_string());
                        }
                        other => {
                            if let Some(inner) = other.strip_prefix("[Kind] = [").and_then(|s| s.strip_suffix(']')) {
                                for tok in inner.split(',').map(str::trim) {
                                    if let Some(&(k, a)) = shared_kind.get(tok) {
                                        shared_kinds.entry(hash.to_string()).or_default().insert(k, a);
                                    }
                                }
                            } else if let Some(inner) = other.strip_prefix("[ArenaOffer] = [").and_then(|s| s.strip_suffix(']')) {
                                for tok in inner.split(',').map(str::trim) {
                                    if let Some((a, name)) = shared_offer.get(tok) {
                                        shared_arena_candidates.entry(*a).or_default().insert(name.clone());
                                        shared_offers.entry(hash.to_string()).or_default().insert(*a, name.clone());
                                    }
                                }
                            }
                            container = Container::None;
                        }
                    }
                    continue;
                }
            }

            if let Some(rest) = raw.strip_prefix("item \"") {
                if let Some((id, _)) = rest.split_once('"') {
                    cur_id = id.to_string();
                }
                in_item = true;
                items.entry(cur_id.clone()).or_default();
                container = Container::None;
                continue;
            }
            if raw.starts_with("design {") || raw.starts_with("envelope design {") {
                cur_id.clear();
                in_item = true;
                items.entry(String::new()).or_default();
                container = Container::None;
                continue;
            }

            if line == "]" {
                container = Container::None;
                continue;
            }

            match &container {
                Container::SharedKindList(h) => {
                    if line == "kind {" {
                        block = Block::Kind { depth: 1, kind: None, arena: None };
                    } else if let Some(&(k, a)) = shared_kind.get(line) {
                        shared_kinds.entry(h.clone()).or_default().insert(k, a);
                    }
                    continue;
                }
                Container::SharedOfferList(h) => {
                    if line == "arenaOffer {" {
                        block = Block::Offer { depth: 1, arena: None, keeper: None };
                    } else if let Some((a, name)) = shared_offer.get(line) {
                        shared_arena_candidates.entry(*a).or_default().insert(name.clone());
                        shared_offers.entry(h.clone()).or_default().insert(*a, name.clone());
                    }
                    continue;
                }
                Container::ItemKindList => {
                    if line == "kind {" {
                        block = Block::Kind { depth: 1, kind: None, arena: None };
                    } else if let Some(&(k, a)) = shared_kind.get(line) {
                        items.entry(cur_id.clone()).or_default().0.insert(k, a);
                    }
                    continue;
                }
                Container::ItemOfferList => {
                    if line == "arenaOffer {" {
                        block = Block::Offer { depth: 1, arena: None, keeper: None };
                    } else if let Some((a, name)) = shared_offer.get(line) {
                        items.entry(cur_id.clone()).or_default().1.insert(*a, name.clone());
                    }
                    continue;
                }
                Container::None | Container::SharedKind(_) | Container::SharedOffer(_) => {}
            }

            if !in_item {
                continue;
            }

            if let Some(rest) = line.strip_prefix("kinds: ") {
                if rest == "[" {
                    container = Container::ItemKindList;
                } else if let Some(inner) = rest.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                    for tok in inner.split(',').map(str::trim) {
                        if let Some(&(k, a)) = shared_kind.get(tok) {
                            items.entry(cur_id.clone()).or_default().0.insert(k, a);
                        }
                    }
                } else if let Some(map) = shared_kinds.get(rest) {
                    items.entry(cur_id.clone()).or_default().0.extend(map.iter().map(|(&k, &a)| (k, a)));
                } else if let Some(&(k, a)) = shared_kind.get(rest) {
                    items.entry(cur_id.clone()).or_default().0.insert(k, a);
                }
                continue;
            }
            if let Some(rest) = line.strip_prefix("} offers ").or_else(|| line.strip_prefix("offers ")) {
                let rest = rest.split(" debugNames").next().unwrap_or(rest).trim();
                if rest == "[" {
                    container = Container::ItemOfferList;
                } else if let Some(inner) = rest.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                    for tok in inner.split(',').map(str::trim) {
                        if let Some((a, name)) = shared_offer.get(tok) {
                            items.entry(cur_id.clone()).or_default().1.insert(*a, name.clone());
                        }
                    }
                } else if let Some(map) = shared_offers.get(rest) {
                    items.entry(cur_id.clone()).or_default().1.extend(map.iter().map(|(&a, n)| (a, n.clone())));
                } else if let Some((a, name)) = shared_offer.get(rest) {
                    items.entry(cur_id.clone()).or_default().1.insert(*a, name.clone());
                }
                continue;
            }
            if line == "kind {" {
                block = Block::Kind { depth: 1, kind: None, arena: None };
            } else if line == "arenaOffer {" {
                block = Block::Offer { depth: 1, arena: None, keeper: None };
            }
        }

        let shared_arenas = shared_arena_candidates
            .into_iter()
            .filter_map(|(a, names)| (names.len() == 1).then(|| (a, names.into_iter().next().unwrap())))
            .collect();
        Keepers { items, shared_arenas }
    }

    fn keeper_for(&self, id: &str, kind_id: Option<u64>) -> Option<String> {
        let (kind_arenas, arena_keepers) = self.items.get(id).or_else(|| self.items.get(""))?;
        let effective_arenas = if arena_keepers.is_empty() { &self.shared_arenas } else { arena_keepers };
        if let Some(k) = kind_id {
            if let Some(arena) = kind_arenas.get(&k) {
                if let Some(name) = effective_arenas.get(arena) {
                    return Some(name.clone());
                }
            }
        }
        // Fallback when kind_id is unavailable: only if all arenas share one keeper name.
        let mut unique = effective_arenas.values();
        let first = unique.next()?;
        if unique.all(|v| v == first) {
            Some(first.clone())
        } else {
            None
        }
    }
}

/// The names of one item's numbers, as a refusal's words ask them.
struct Named<'a> {
    names: &'a Names,
    id: &'a str,
}

impl Named<'_> {
    fn deed(&self, idx: u64) -> String {
        match self.names.deed(self.id, idx as usize) {
            Some(name) => format!("deed {idx} ({name})"),
            None => format!("deed {idx}"),
        }
    }

    fn kind(&self, k: u64) -> String {
        match self.names.kind(self.id, k) {
            Some(name) => format!("kind {k} ({name})"),
            None => format!("kind {k}"),
        }
    }
}

/// With this many refused deeds and designs drawn in full, `check` names its shorter outputs.
const MANY_REFUSED: usize = 5;

/// A deed with this many refusals gets the command that shows its paths.
const MANY: usize = 10;

/// The lacks whose detail is a kind's number and nothing else.
const KIND_DETAILS: [&str; 5] = ["writerNotLocked", "idSource", "notAtItsKeeper", "lockNotOffered", "kindNotListed"];

/// An `other` place, item or lack in words. `dependentLock 2.0` is lock 0 of deed 2: the lock that
/// was not honoured (the refusal's place is who did not honour it). A kind's number gets its name.
fn other_words(name: &str, detail: &str, named: &Named) -> String {
    let number = |s: &str| s.parse::<u64>().ok();
    if name == "dependentLock" {
        if let Some((d, x)) = detail.split_once('.').and_then(|(d, x)| Some((number(d)?, number(x)?))) {
            return format!("lock {x} of {}", named.deed(d));
        }
    }
    let kind = match detail.strip_prefix("kind ") {
        Some(k) => number(k),
        None => number(detail).filter(|_| KIND_DETAILS.contains(&name)),
    };
    match kind {
        Some(k) => format!("{name} ({})", named.kind(k)),
        None if detail.is_empty() => name.to_string(),
        None => format!("{name} ({detail})"),
    }
}

/// A place or an item of a refusal in words: `deed 2 (book_room)`, `kind 4 (Coupon)`,
/// `precondition 6`, `write 1 of case 0`, `other actor (body 2)`.
fn where_of(v: &Value, named: &Named) -> String {
    let n = |k: &str| v[k].as_u64();
    match v["tag"].as_str() {
        Some("write") => {
            let path: Vec<String> = v["writePath"].as_array().map(|p| p.iter().map(|x| x.to_string()).collect()).unwrap_or_default();
            format!("write {}{}", path.join("."), n("case").map(|c| format!(" of case {c}")).unwrap_or_default())
        }
        Some("other") => other_words(v["name"].as_str().unwrap_or("?"), v["detail"].as_str().unwrap_or(""), named),
        Some("deed") => n("idx").map_or("deed".to_string(), |i| named.deed(i)),
        Some("kind") => n("kind").map_or("kind".to_string(), |k| named.kind(k)),
        // a body is one of the design's other actors: another deed as it writes, with its locks
        Some("body") => n("idx").map_or("other actor".to_string(), |i| format!("other actor (body {i})")),
        Some(tag) => match n("idx").or(n("read")).or(n("arena")) {
            Some(i) => format!("{tag} {i}"),
            None => tag.to_string(),
        },
        None => v.to_string(),
    }
}

/// One refusal as one line: `rule / lack (detail) at place, item; closest strategy: s`.
fn refusal_line(r: &Value, named: &Named) -> String {
    let lack = &r["lack"];
    let lack_name = lack["name"].as_str().or(lack["tag"].as_str()).unwrap_or("?");
    let lack_words = match lack["detail"].as_str() {
        Some(detail) => other_words(lack_name, detail, named),
        None => {
            let detail: Vec<String> = lack.as_object().map(|o| o.iter().filter(|(k, _)| *k != "tag" && *k != "name").map(|(k, v)| format!("{k} {v}")).collect()).unwrap_or_default();
            if detail.is_empty() { lack_name.to_string() } else { format!("{lack_name} ({})", detail.join(", ")) }
        }
    };
    format!("{} / {lack_words} at {}, {}; closest strategy: {}", r["rule"].as_str().unwrap_or("?"), where_of(&r["place"], named), where_of(&r["item"], named), r["closestStrategy"].as_str().unwrap_or("none"))
}

/// What to try for a refusal whose words alone do not say it (the porting guide has the table).
fn hint(r: &Value) -> Option<&'static str> {
    match (r["item"]["name"].as_str(), r["lack"]["name"].as_str()) {
        (Some("reference"), Some("notNamed")) => Some(
            "the deed copies a key into a reference field without finding the record it names. Read the target by key before writing its key (`world.require(Target::key(k), Refuse::NoTarget)?`), or declare the field on its kind: `#[reference(to = Target, enforced)]` where the store enforces the foreign key, `#[reference(to = Target, may_be_gone)]` where a dangling key is accepted (docs/ONBOARDING.md §2, The authoring surface)",
        ),
        _ => None,
    }
}

fn refusals(a: &Value) -> Vec<Value> {
    match (&a["refusals"], &a["refusal"]) {
        (Value::Array(rs), _) => rs.clone(),
        (_, r @ Value::Object(_)) => vec![r.clone()],
        _ => Vec::new(),
    }
}

/// The items of a batch file: each id with the byte where its `item "id" ...` line starts.
// Note: relies on the printer's layout (an item opens at column 0, everything inside it is
// indented, and shared definitions precede the first item) instead of parsing the grammar;
// `mithaq-check text-ir` reprints any file into that layout.
fn items_of(text: &str) -> Vec<(String, usize)> {
    let mut at = 0;
    let mut out = Vec::new();
    for line in text.split_inclusive('\n') {
        if let Some(id) = line.strip_prefix("item \"").and_then(|l| l.split('"').next()) {
            out.push((id.to_string(), at));
        }
        at += line.len();
    }
    out
}

/// The file of one item alone: the header and the shared definitions, then item `i`.
fn item_alone(text: &str, items: &[(String, usize)], i: usize) -> String {
    let end = items.get(i + 1).map_or(text.len(), |(_, at)| *at);
    format!("{}{}", &text[..items[0].1], &text[items[i].1..end])
}

struct CheckFlags {
    all: bool,
    controls: bool,
    incremental: bool,
    no_locks: bool,
    json: bool,
    raw: bool,
    only_refused: bool,
    compact: bool,
    /// `--deed`: the only deeds to show; empty for every deed.
    deeds: Vec<String>,
}

impl CheckFlags {
    /// Whether deed `name` is one to show.
    fn wants(&self, name: &str) -> bool {
        self.deeds.is_empty() || self.deeds.iter().any(|d| d == name)
    }
}

/// The source map an export wrote beside `file`, where there is one.
fn spans_beside(file: &Path) -> Option<SourceMap> {
    SourceMap::from_json(&std::fs::read_to_string(file.with_file_name("spans.json")).ok()?).ok()
}

/// The export of a `DIR | PACKAGE` argument: the directory itself where it holds an export, else
/// the package of that name (or of that directory), exported now.
fn exported_dir(command: &str, target: &str) -> Result<PathBuf, String> {
    let p = Path::new(target);
    let manifest = p.join("Cargo.toml");
    if p.is_dir() && (p.join("spans.json").exists() || p.join("whole.miq").exists() || !manifest.is_file()) {
        return Ok(p.to_path_buf());
    }
    let manifest = p.is_dir().then_some(manifest);
    let name = manifest.as_ref().and_then(|m| package_name(&std::fs::read_to_string(m).ok()?)).unwrap_or_else(|| target.trim_end_matches('/').to_string());
    let out = export_dir(&name, manifest.as_deref())?;
    match export(&name, manifest.as_deref(), &out, command == "repro")? {
        Exported::Failed => Err(format!("{command}: `{target}` is no directory of an export, and it did not export as a package (above: what cargo or its `{name}-export` binary said)")),
        _ => Ok(out),
    }
}

/// `DIR | PACKAGE` (default: the package of ./Cargo.toml) and a deed's name.
fn dir_and_deed<'a>(command: &str, rest: &[&'a str]) -> Result<(PathBuf, &'a str), String> {
    match rest {
        [deed] => Ok((exported_dir(command, &package_here(command)?)?, deed)),
        [target, deed] => Ok((exported_dir(command, target)?, deed)),
        _ => Err(format!("usage: miq {command} [DIR | PACKAGE] DEED")),
    }
}

/// Splits `miq show [DIR | PACKAGE] DEED [DEED..]` into `(optional target, deeds)`.
/// `is_target` decides whether the first argument of a multi-argument invocation names a
/// directory or package rather than a deed of the current package.
fn split_show_args<'a>(rest: &[&'a str], is_target: impl Fn(&str) -> bool) -> Result<(Option<&'a str>, Vec<&'a str>), String> {
    let (target, raw_deeds) = match rest {
        [] => return Err("usage: miq show [DIR | PACKAGE] DEED [DEED..]".into()),
        [deeds] => (None, std::slice::from_ref(deeds)),
        [first, more @ ..] if is_target(first) => (Some(*first), more),
        all => (None, all),
    };
    let deeds: Vec<&str> = raw_deeds.iter().flat_map(|d| d.split(',')).map(str::trim).filter(|d| !d.is_empty()).collect();
    if deeds.is_empty() {
        return Err("usage: miq show [DIR | PACKAGE] DEED [DEED..]".into());
    }
    Ok((target, deeds))
}

/// Whether `name` is a package in the current Cargo workspace declaring a `<name>-export` binary.
fn has_export_package(name: &str) -> bool {
    let Ok(out) = Command::new("cargo").args(["metadata", "--no-deps", "--format-version", "1"]).output() else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let Ok(meta) = serde_json::from_slice::<Value>(&out.stdout) else {
        return false;
    };
    let bin_name = format!("{name}-export");
    meta["packages"].as_array().into_iter().flatten().any(|pkg| {
        pkg["name"].as_str() == Some(name)
            && pkg["targets"].as_array().into_iter().flatten().any(|t| {
                t["name"].as_str() == Some(bin_name.as_str())
                    && t["kind"].as_array().into_iter().flatten().any(|k| k.as_str() == Some("bin"))
            })
    })
}

/// `miq show [DIR | PACKAGE] DEED [DEED..]`: one export (none for a DIR that holds one), every
/// deed named shown from its spans.json. A deed is a word or a comma-separated list of them.
fn show(rest: &[&str]) -> Result<bool, String> {
    let here = package_here("show").ok();
    let (target, deeds) = split_show_args(rest, |first| {
        if first.contains(',') {
            return false;
        }
        if Path::new(first).is_dir() || first.contains('/') || first == "." || first == ".." {
            return true;
        }
        match here.as_deref() {
            // Not inside a package dir: first arg of 2+ must be a package name.
            None => true,
            // Inside a package dir: treat `first` as a target only if it names this package
            // or another workspace package with an export binary; otherwise all args are deeds.
            Some(pkg) => first == pkg || has_export_package(first),
        }
    })?;
    let dir = exported_dir("show", &match target {
        Some(t) => t.to_string(),
        None => match here {
            Some(p) => p,
            None => package_here("show")?,
        },
    })?;
    let map = spans_beside(&dir.join("whole.miq")).ok_or_else(|| format!("show: {} holds no spans.json: export it again (`miq export PACKAGE --out DIR`)", dir.display()))?;
    // every deed is found before any is printed
    let shown = deeds.iter().map(|d| diag::show(&map, d)).collect::<Result<Vec<_>, _>>()?;
    print!("{}", shown.join("\n"));
    Ok(true)
}

/// `miq contention [DIR | PACKAGE]`: the export's contention.txt.
fn contention(target: &str) -> Result<bool, String> {
    let dir = exported_dir("contention", target)?;
    let text = std::fs::read_to_string(dir.join("contention.txt")).map_err(|e| format!("contention: {}: {e}: export it again (`miq export PACKAGE --out DIR`)", dir.join("contention.txt").display()))?;
    print!("{text}");
    Ok(true)
}

fn repro(rest: &[&str]) -> Result<bool, String> {
    if let [code] = rest {
        if code.len() == 5 && code.starts_with(['M', 'm']) && code[1..].bytes().all(|b| b.is_ascii_digit()) {
            print!("{}", diag::repro(code, None, None)?);
            return Ok(true);
        }
    }
    let (dir, deed) = dir_and_deed("repro", rest).map_err(|e| e.replace("[DIR | PACKAGE] DEED", "CODE | miq repro [DIR | PACKAGE] DEED"))?;
    let checker = checker()?;
    let flags = CheckFlags { all: false, controls: true, incremental: false, no_locks: true, json: false, raw: false, only_refused: false, compact: false, deeds: Vec::new() };
    // a refusal placed at the deed in the whole design, else its first refused control: the race
    // its protection closes
    for part in ["whole.miq", "controls.miq"] {
        let file = dir.join(part);
        if !file.exists() {
            continue;
        }
        let (names, map, keepers) = (Names::beside(&file), spans_beside(&file), Keepers::from_file(&file));
        for (_, a) in answers(&checker, &file, part == "whole.miq", &flags)? {
            let id = a["id"].as_str().unwrap_or("?");
            let ctx = diag::Ctx { map: map.as_ref(), id, kind: &|k| names.kind(id, k), field: &|k, f| names.field(id, k, f), keeper: &|k| keepers.keeper_for(id, names.kind_id(id, k)), since: None, raw: &|r| refusal_line(r, &Named { names: &names, id }), compact: false };
            for r in refusals(&a) {
                let (a_deed, b_deed) = diag::parties(&r, &ctx);
                let of_deed = id.starts_with(&format!("{deed}: ")) || (part == "whole.miq" && a_deed.as_deref() == Some(deed));
                let page = diag::page_of(r["rule"].as_str().unwrap_or("?"), r["lack"]["name"].as_str().or(r["lack"]["tag"].as_str()).unwrap_or("?"));
                if let (true, Some(p)) = (of_deed, page.filter(|p| !p.timeline.is_empty())) {
                    println!("// from `{id}` of {}: {}", file.display(), refusal_line(&r, &Named { names: &names, id }));
                    print!("{}", diag::repro(p.code, Some(a_deed.as_deref().unwrap_or(deed)), b_deed.as_deref())?);
                    return Ok(true);
                }
            }
        }
    }
    Err(format!("repro: nothing to reproduce for `{deed}` in {}: it passes, and so does each of its controls (`miq repro CODE` prints a code's test)", dir.display()))
}

/// The package whose export `./Cargo.toml` declares: the `X` of a binary named `X-export`.
fn package_here(command: &str) -> Result<String, String> {
    let manifest = std::fs::read_to_string("Cargo.toml").unwrap_or_default();
    manifest.lines().filter_map(|l| name_value(l)?.strip_suffix("-export")).next().map(str::to_string).ok_or_else(|| match command {
        "check" => "check: nothing to check: no TARGET was given and ./Cargo.toml declares no `<package>-export` binary.\n  miq check FILE.miq    one file\n  miq check DIR         an export's whole.miq\n  miq check PACKAGE     export the package, then check it (e.g. `miq check venue-desk`)".to_string(),
        other => format!("{other}: no TARGET was given and ./Cargo.toml declares no `<package>-export` binary (pass a package name or package directory; see `miq --help`)"),
    })
}

fn check(rest: &[&str]) -> Result<bool, String> {
    // the flags that take a value, then the others
    let (mut since, mut write_verdicts, mut plain) = (None, None, Vec::new());
    let mut deny: Vec<&str> = Vec::new();
    let mut only: Vec<String> = Vec::new();
    let mut it = rest.iter().copied();
    while let Some(a) = it.next() {
        match a {
            "--since" => since = Some(it.next().ok_or("check: --since takes a file (`--since miq.verdicts`)")?),
            "--write-verdicts" => write_verdicts = Some(it.next().ok_or("check: --write-verdicts takes a file (`--write-verdicts miq.verdicts`)")?),
            "--deny-anomalies" => deny = it.next().ok_or("check: --deny-anomalies takes kinds (`--deny-anomalies Wallet,Coupon`)")?.split(',').map(str::trim).filter(|k| !k.is_empty()).collect(),
            "--deed" => only.extend(it.next().ok_or("check: --deed takes a deed's name, or several (`--deed book_room,cancel_booking`)")?.split(',').map(str::trim).filter(|d| !d.is_empty()).map(str::to_string)),
            a => plain.push(a),
        }
    }
    let (flags, mut targets): (Vec<&str>, Vec<&str>) = plain.into_iter().partition(|a| a.starts_with("--"));
    if let Some(f) = flags.iter().find(|f| !["--all", "--controls", "--incremental", "--no-locks", "--json", "--raw", "--only-refused", "--compact"].contains(f)) {
        return Err(format!("check: unknown flag {f}"));
    }
    let has = |f: &str| flags.contains(&f);
    // a compact line is one of every refusal, and a named deed is shown whole
    let flags = CheckFlags { all: has("--all") || has("--compact") || !only.is_empty(), controls: has("--controls"), incremental: has("--incremental"), no_locks: has("--no-locks"), json: has("--json"), raw: has("--raw"), only_refused: has("--only-refused") || has("--compact"), compact: has("--compact"), deeds: only };
    let since = since.map(diag::Since::read).transpose()?;
    let here;
    if targets.is_empty() {
        here = package_here("check")?;
        targets.push(&here);
    }
    let checker = checker()?;
    // each file to check, and whether it holds controls: breaks, counted apart
    let mut files: Vec<(PathBuf, bool)> = Vec::new();
    // the deeds an export left out, each drawn: (deed, drawing)
    let mut left_out: Vec<(String, String)> = Vec::new();
    // every deed's name the files to check know, for `--deed`
    let mut known: Vec<String> = Vec::new();
    // the refused deeds and designs, for the summary table: name, where drawn, each refusal's code
    let mut refused_rows: Vec<(String, String, Option<String>, Vec<String>)> = Vec::new();
    const PARTS: [&str; 2] = ["whole.miq", "controls.miq"];
    for t in targets {
        let p = Path::new(t);
        let manifest = p.join("Cargo.toml");
        let exported = |dir: &Path| PARTS.iter().any(|f| dir.join(f).exists());
        let dir = if p.is_file() {
            files.push((p.to_path_buf(), false));
            continue;
        } else if p.is_dir() && (exported(p) || !manifest.is_file()) {
            p.to_path_buf()
        } else if !p.is_dir() && (t.contains('/') || t.ends_with(".miq")) {
            return Err(format!("check: {t}: no such file or directory (a TARGET is a package's name, a directory an export was written to, or a FILE.miq; `miq export PACKAGE --out DIR` writes an export)"));
        } else {
            // a package: by its name, or by its directory (one that holds no export)
            let manifest = p.is_dir().then_some(manifest);
            let name = manifest.as_ref().and_then(|m| package_name(&std::fs::read_to_string(m).ok()?)).unwrap_or_else(|| t.trim_end_matches('/').to_string());
            let out = export_dir(&name, manifest.as_deref())?;
            if export(&name, manifest.as_deref(), &out, flags.controls)? == Exported::Failed {
                return Err(match manifest {
                    Some(m) => format!("check: {t} is a directory with no whole.miq, so its package `{name}` ({}) was exported, and that failed (above: what cargo or its `{name}-export` binary said)", m.display()),
                    None => format!("check: `{t}` is not a file or a directory, and it did not export as a package (above: what cargo or its `{t}-export` binary said)"),
                });
            }
            out
        };
        // controls are breaks: without --controls, `check` is for what must pass
        // a catalog with no protection to take away has a `controls.miq` of no item: 0 controls
        let no_items = |f: &Path| std::fs::read_to_string(f).is_ok_and(|t| !t.lines().any(|l| l.starts_with("item ")));
        let parts: Vec<(PathBuf, bool)> = PARTS.iter().take(if flags.controls { 2 } else { 1 }).map(|f| (dir.join(f), *f == "controls.miq")).filter(|(f, control)| f.exists() && !(*control && no_items(f))).collect();
        if parts.is_empty() {
            return Err(format!("check: {}: no whole.miq in this directory", dir.display()));
        }
        if flags.controls && !dir.join("controls.miq").exists() {
            return Err(format!("check: --controls: {} holds no controls.miq (a check without --controls exports none): `miq check PACKAGE --controls` or `miq export PACKAGE` writes it", dir.display()));
        }
        for m in spans_beside(&parts[0].0).iter() {
            for e in &m.errors {
                let drawn = match flags.compact {
                    true => format!("{}  {}  {}  {} ({}); left out of the export", e.code, e.span.as_ref().map_or("-".to_string(), |s| format!("{}:{}", s.file, s.line)), e.deed, e.message, e.label),
                    false => diag::render_export_error_with_map(e, Some(m)),
                };
                left_out.push((e.deed.clone(), drawn));
                if !flags.wants(&e.deed) {
                    continue;
                }
                refused_rows.push((e.deed.clone(), e.deed.clone(), e.span.as_ref().map(|s| format!("{}:{}", s.file, s.line)), vec![e.code.clone()]));
            }
        }
        files.extend(parts);
    }
    if !flags.deeds.is_empty() {
        known.extend(left_out.iter().map(|(d, _)| d.clone()));
        known.extend(files.iter().filter(|(_, control)| !control).flat_map(|(f, _)| Names::beside(f).0).flat_map(|s| s.deeds));
        if let Some(d) = flags.deeds.iter().find(|d| !known.contains(d)) {
            return Err(if known.is_empty() { format!("check: --deed {d}: no names.txt beside the file says which deed is which (an export writes one)") } else { format!("check: --deed: no deed named `{d}` (the deeds: {})", known.join(", ")) });
        }
    }
    // a deed left out is no JSON answer of the checker: it is said on standard error there
    for (_, e) in left_out.iter().filter(|(d, _)| flags.wants(d)) {
        if flags.json { eprintln!("{e}") } else { println!("{e}") }
    }
    // [designs, controls] x [ok, refused]
    let mut count = [[0usize; 2]; 2];
    // the deeds of the designs answered per deed, and the designs answered whole: [ok, refused]
    let mut deed_count: Option<[usize; 2]> = None;
    let mut plain = [0usize; 2];
    let mut controls_title = flags.controls && !flags.json;
    let mut verdicts = diag::Verdicts::default();
    // the codes whose fixes this run has listed
    let mut said = diag::Said::default();
    // what changed since the verdicts of --since: [newly refused, newly passing]
    let mut changed: [Vec<String>; 2] = Default::default();
    // the tolerances the deeds declare, once each
    let mut anomalies: Vec<mithaq_planner::spans::Anomaly> = Vec::new();
    // per source map, the designs answered (for the locks nothing relies on)
    let mut answered: Vec<(SourceMap, Vec<(String, Value)>)> = Vec::new();
    // whether a design, deed or control shows only its first refusal
    let mut cut_short = false;
    for (f, control) in &files {
        let names = Names::beside(f);
        let map = spans_beside(f);
        let keepers = Keepers::from_file(f);
        if let Some(m) = map.as_ref().filter(|_| !*control) {
            if !answered.iter().any(|(x, _)| x == m) {
                answered.push((m.clone(), Vec::new()));
            }
        }
        for a in map.iter().flat_map(|m| &m.anomalies) {
            if !anomalies.iter().any(|x| x.deed == a.deed && x.what == a.what) {
                anomalies.push(a.clone());
            }
        }
        verdicts.note_writes(map.as_ref().unwrap_or(&SourceMap::default()));
        // a design's every refusal, so each deed's verdict is whole; a control needs its verdict
        for (raw, a) in answers(&checker, f, !*control, &flags)? {
            let passes = a["ok"] == Value::Bool(true);
            count[*control as usize][!passes as usize] += 1;
            let id = a["id"].as_str().unwrap_or("?");
            let mut noted = |id: &str, passes: bool| {
                verdicts.note(id, passes);
                if let Some(before) = since.as_ref().and_then(|s| s.passed(id)).filter(|before| *before != passes) {
                    changed[before as usize ^ 1].push(id.to_string());
                }
            };
            // a whole design whose deeds names.txt lists: a verdict per deed, by the deed each
            // refusal is placed at; any other refusal is the design's own
            let deeds = names.0.iter().find(|s| s.id == id && !*control).map(|s| s.deeds.as_slice()).filter(|d| !d.is_empty());
            let (by_deed, own) = match deeds {
                Some(d) => mithaq_cli::refusals_by_deed(&a, d.len()),
                None => (Vec::new(), refusals(&a)),
            };
            if deeds.is_none() && !*control {
                plain[!passes as usize] += 1;
            }
            if let Some(deeds) = deeds {
                let dc = deed_count.get_or_insert([0, 0]);
                for (i, name) in deeds.iter().enumerate() {
                    let ok = by_deed[i].is_empty();
                    dc[!ok as usize] += 1;
                    noted(name, ok);
                }
            }
            noted(id, passes);
            // a control is checked for its verdict: its first refusal only
            cut_short |= *control && !passes && !flags.all;
            if let (Some(m), false) = (map.as_ref(), *control) {
                if let Some((_, v)) = answered.iter_mut().find(|(x, _)| x == m) {
                    v.push((id.to_string(), a.clone()));
                }
            }
            if flags.json {
                println!("{raw}");
                continue;
            }
            if *control && std::mem::take(&mut controls_title) {
                println!("controls (each a deed with one protection taken away, inside its whole design; a refusal is that protection doing its work):");
            }
            let named = Named { names: &names, id };
            // the refusals under one line: every one with --all or --raw, else the first
            let mut show = |rs: Vec<Value>| {
                let rs = if flags.all || rs.len() <= 1 { rs } else {
                    cut_short = true;
                    rs[..1].to_vec()
                };
                if flags.raw {
                    for r in &rs {
                        println!("           {}", refusal_line(r, &named));
                        if let Some(h) = hint(r) {
                            println!("             hint: {h}");
                        }
                    }
                } else if !rs.is_empty() {
                    let ctx = diag::Ctx { map: map.as_ref(), id, kind: &|k| names.kind(id, k), field: &|k, f| names.field(id, k, f), keeper: &|k| keepers.keeper_for(id, names.kind_id(id, k)), since: since.as_ref(), raw: &|r| refusal_line(r, &named), compact: flags.compact };
                    let drawn = diag::render(&rs, &ctx, &mut said);
                    // a drawing is set apart by an empty line; a compact line is one of a list
                    if flags.compact { print!("{drawn}") } else { println!("{drawn}") }
                }
            };
            // a control is its deed's (`book_room: without its locks`)
            let wanted = flags.wants(id.split(": ").next().unwrap_or(id));
            let dir = f.parent().map(|d| d.display().to_string()).filter(|d| !d.is_empty()).unwrap_or_else(|| ".".into());
            for (j, (name, rs)) in deeds.into_iter().flatten().zip(by_deed).enumerate() {
                let n = rs.len();
                if !flags.wants(name) || (flags.only_refused && n == 0) {
                    continue;
                }
                // a compact line names its deed
                if !flags.compact {
                    println!("{}  {name}", if rs.is_empty() { "ok     " } else { "REFUSED" });
                    // a step kept at its landing: the eventual part of the pass, named
                    for k in a["keptAtLanding"].as_array().into_iter().flatten().filter(|k| k["deed"].as_u64() == Some(j as u64)) {
                        println!("           kept at landing: outbox {}, the replace at the version read {} found: the store refuses it if that record changed since the snapshot, and the effect's rejection ending undoes it (stepLandsOnlyAtItsVersion)", k["outbox"], k["read"]);
                    }
                }
                let locks = rs.iter().any(|r| r["closestStrategy"] == "locked" || r["rule"] == "LockingDiscipline");
                if n > 0 && !*control {
                    refused_rows.push((name.clone(), name.clone(), None, rs.iter().map(diag::code).collect()));
                }
                show(rs);
                // many refusals of one deed: the command that shows the paths behind them
                if n >= MANY && !flags.raw && !flags.compact {
                    let inspect = if locks { format!(", and `miq inspect {dir} --deed {name}` its locks") } else { String::new() };
                    println!("   = next: {n} refusals: `miq show {dir} {name}` lists the traced paths behind them{inspect}\n");
                }
            }
            // the design's own line: a control's where its deed is wanted; a design's unless it
            // passes with --only-refused, or --deed asked for deeds of it
            let per_deed = deeds.is_some() && !flags.deeds.is_empty();
            if if *control { !wanted } else { per_deed || (flags.only_refused && passes) || (flags.compact && own.is_empty()) } {
                continue;
            }
            let mode = a["mode"].as_str().filter(|m| *m != "full").map(|m| format!("  ({m})")).unwrap_or_default();
            // a control is expected to be refused: `refused`, not the `REFUSED` of a design
            println!("{}  {id}{mode}", if passes { "ok     " } else if *control { "refused" } else { "REFUSED" });
            // without the deeds' names (a bare file), the steps kept at their landing, by deed number
            if deeds.is_none() {
                for k in a["keptAtLanding"].as_array().into_iter().flatten() {
                    println!("           kept at landing: deed {}, outbox {}, the replace at the version read {} found: the store refuses it if that record changed since the snapshot, and the effect's rejection ending undoes it (stepLandsOnlyAtItsVersion)", k["deed"], k["outbox"], k["read"]);
                }
            }
            if !own.is_empty() && !*control {
                let arenas: std::collections::BTreeSet<String> = own.iter().filter_map(|r| Some(format!("{} {}", r["place"]["tag"].as_str()?, r["place"]["idx"].as_u64()?))).collect();
                let name = if arenas.is_empty() { id.to_string() } else { format!("{id} ({})", arenas.into_iter().collect::<Vec<_>>().join(", ")) };
                refused_rows.push((name, id.to_string(), None, own.iter().map(diag::code).collect()));
            }
            show(own);
        }
    }
    for (m, v) in &answered {
        for l in mithaq_cli::idle_lock_lines(m, v).iter().filter(|l| flags.deeds.is_empty() || flags.deeds.iter().any(|d| l.starts_with(&format!("warning: {d}: ")))) {
            if flags.json { eprintln!("{l}") } else { println!("{l}") }
        }
        // what the IR leaves out, and the hot locks a deed asked for: one line each, never a failure
        if flags.deeds.is_empty() {
            for l in [mithaq_cli::unnamed_lock_line(m), mithaq_cli::whole_kind_lock_line(m)].into_iter().flatten() {
                if flags.json { eprintln!("{l}") } else { println!("{l}") }
            }
        }
    }
    // with --deny-anomalies the list is whole: it is what the exit code is of
    if deny.is_empty() {
        anomalies.retain(|a| flags.wants(&a.deed));
    }
    let denied = accepted_anomalies(&anomalies, &deny, flags.json);
    if !flags.json {
        let rows: Vec<mithaq_cli::Refused> = refused_rows.into_iter().map(|(name, key, at, codes)| mithaq_cli::Refused { at: at.or_else(|| said.at.get(&key).cloned()), name, codes }).collect();
        for l in mithaq_cli::summary_lines(&rows) {
            println!("{l}");
        }
        // many refusals drawn in full: the shorter ways to read them
        if rows.len() >= MANY_REFUSED && !flags.compact && !flags.raw && flags.deeds.is_empty() {
            println!("hint: re-run with --compact (1 line per refusal), --only-refused, or --deed <name>");
        }
    }
    let [[ok, refused], [control_ok, control_refused]] = count;
    let refused = refused + left_out.len();
    let left_out: Vec<&String> = left_out.iter().map(|(_, e)| e).collect();
    if !flags.json {
        let first_only = if cut_short { " (the first refusal of each deed or design is shown; --all lists every one)" } else { "" };
        let left = if left_out.is_empty() { String::new() } else { format!(" ({} of them left out of the export)", left_out.len()) };
        let first = if flags.controls { "" } else { first_only };
        if let Some([deeds_ok, deeds_refused]) = deed_count {
            println!("deeds: {deeds_ok} ok, {} refused{left}{first}", deeds_refused + left_out.len());
        }
        if deed_count.is_none() || plain != [0, 0] {
            let [ok, refused] = if deed_count.is_none() { [ok, refused] } else { plain };
            println!("designs: {ok} ok, {refused} refused{}", if deed_count.is_none() { format!("{left}{first}") } else { String::new() });
        }
        if flags.controls {
            println!("controls: {control_refused} broken variants refused, {control_ok} ok{first_only}");
        }
        if let Some(s) = &since {
            let list = |ids: &[String]| if ids.is_empty() { String::new() } else { format!(" ({})", ids.join(", ")) };
            println!("since {}: {} newly refused{}, {} newly passing{}", s.file, changed[0].len(), list(&changed[0]), changed[1].len(), list(&changed[1]));
        }
    }
    if let Some(file) = write_verdicts {
        std::fs::write(file, verdicts.to_json()).map_err(|e| format!("{file}: {e}"))?;
    }
    Ok(refused == 0 && denied == 0)
}

/// Lists every accepted anomaly (on standard error with `--json`), and those of a kind `deny`
/// names as denied: how many were.
fn accepted_anomalies(all: &[mithaq_planner::spans::Anomaly], deny: &[&str], json: bool) -> usize {
    let (lines, denied) = mithaq_cli::anomaly_lines(all, deny);
    for l in lines {
        if json { eprintln!("{l}") } else { println!("{l}") }
    }
    denied
}

/// The checker's answers for one file, one per design: each as the line to print and as JSON.
/// `every`: every refusal of each design (`--all`), whatever `flags.all` says.
fn answers(checker: &Path, file: &Path, every: bool, flags: &CheckFlags) -> Result<Vec<(String, Value)>, String> {
    let text = std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let parse = |l: &str| serde_json::from_str::<Value>(l).map_err(|e| format!("mithaq-check's answer: {e}: {l}"));
    // a person reads no lock reliance, so it is not computed for one
    let mut common = vec!["--json"];
    common.extend((every || flags.all).then_some("--all"));
    // the reliance says which explicit locks nothing relies on (a warning); --no-locks skips it
    common.extend(flags.no_locks.then_some("--no-locks"));
    let items = items_of(&text);
    let stem = file.file_stem().and_then(|s| s.to_str()).unwrap_or("design");
    // `batch` reads items only; a file with one bare design or envelope is `check`'s, as is each
    // design the incremental check answers from its own cache
    let singles: Vec<(String, String)> = if items.is_empty() {
        vec![(stem.to_string(), text.clone())]
    } else if flags.incremental {
        (0..items.len()).map(|i| (items[i].0.clone(), item_alone(&text, &items, i))).collect()
    } else {
        let out = checker_stdout(checker, &[&["batch"][..], &common[1..]].concat(), &text)?;
        return out.lines().filter(|l| !l.trim().is_empty()).map(|l| Ok((l.to_string(), parse(l)?))).collect();
    };
    let cache_dir = file.with_file_name(".miq-cache").join(stem);
    if flags.incremental {
        std::fs::create_dir_all(&cache_dir).map_err(|e| format!("{}: {e}", cache_dir.display()))?;
    }
    singles.iter().map(|(id, one)| {
        let cache = cache_dir.join(id.replace(|c: char| !c.is_ascii_alphanumeric(), "_"));
        let cache = cache.to_string_lossy();
        let mut args = if flags.incremental { vec!["incremental", "--cache", &cache] } else { vec!["check"] };
        args.extend(&common);
        let mut a = parse(checker_stdout(checker, &args, one)?.trim())?;
        a["id"] = json!(id);
        Ok((a.to_string(), a))
    }).collect()
}

fn inspect(rest: &[&str]) -> Result<bool, String> {
    let usage = "usage: miq inspect <FILE.miq | DIR> [--deed NAME|N] [--item ID] [--flat]";
    let (mut path, mut deed, mut item, mut flat) = (None, None, None, false);
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        match *a {
            "--deed" => deed = Some(*it.next().ok_or(usage)?),
            "--item" => item = Some(*it.next().ok_or(usage)?),
            "--flat" => flat = true,
            a if !a.starts_with("--") && path.is_none() => path = Some(a),
            _ => return Err(usage.into()),
        }
    }
    let path = Path::new(path.ok_or(usage)?);
    let file = if path.is_dir() { path.join("whole.miq") } else { path.to_path_buf() };
    let text = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    let items = items_of(&text);
    let ids = || items.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>().join(", ");
    if let Some(id) = item.filter(|id| !items.iter().any(|(i, _)| i == id)) {
        return Err(format!("inspect: {} has no item `{id}` (its items: {})", file.display(), ids()));
    }
    let names = Names::beside(&file);
    let mut deed_idx = None;
    if let Some(d) = deed {
        if let Ok(n) = d.parse::<usize>() {
            if item.is_none() && items.len() > 1 {
                return Err(format!("inspect: --deed {n} needs one design, and {} has {}: name one with --item ID (its items: {})", file.display(), items.len(), ids()));
            }
            deed_idx = Some(n);
        } else {
            // a whole design lists its deeds in names.txt
            let in_item = |id: &str| item.is_none_or(|i| i == id) && items.iter().any(|(i, _)| i == id);
            let found: Vec<(&str, usize)> = names.0.iter().filter(|s| in_item(&s.id)).filter_map(|s| Some((s.id.as_str(), s.deeds.iter().position(|n| n == d)?))).collect();
            match found.as_slice() {
                [(id, n)] => (item, deed_idx) = (Some(*id), Some(*n)),
                [] => {
                    let known: Vec<&str> = names.0.iter().filter(|s| in_item(&s.id)).flat_map(|s| s.deeds.iter().map(String::as_str)).collect();
                    return Err(format!("inspect: no deed named `{d}` in {}{} (its deeds: {})", file.display(), item.map(|i| format!(", item `{i}`")).unwrap_or_default(), if known.is_empty() { ids() } else { known.join(", ") }));
                }
                many => return Err(format!("inspect: `{d}` is a deed of {} items: name one with --item ID ({})", many.len(), many.iter().map(|(id, _)| *id).collect::<Vec<_>>().join(", "))),
            }
        }
    }
    let input = match item.and_then(|id| items.iter().position(|(i, _)| i == id)) {
        Some(i) => item_alone(&text, &items, i),
        None => text,
    };
    let n = deed_idx.map(|n| n.to_string());
    let mut args = vec!["text-ir"];
    args.extend(flat.then_some("--flat"));
    args.extend(n.iter().flat_map(|n| ["--deed", n.as_str()]));
    print!("{}", checker_stdout(&checker()?, &args, &input)?);
    // a deed as the checker read it is in numbers: the same deed in Rust names is `miq show`
    if let (Some(d), true) = (deed.filter(|d| d.parse::<usize>().is_err()), path.is_dir() && spans_beside(&file).is_some()) {
        eprintln!("miq: this is `{d}` as the checker read it, in the design's numbers (names.txt beside it says which is which); `miq show {} {d}` prints it on your source lines", path.display());
    }
    Ok(true)
}

fn bench(rest: &[&str]) -> Result<bool, String> {
    let script = workspace_root(None)?.join("bench/run.sh");
    let st = Command::new(&script).args(rest).status().map_err(|e| format!("{}: {e}", script.display()))?;
    Ok(st.success())
}

/// What an expectation keeps of one answer: the verdict, the exact assumptions of a pass, and the
/// exact `(rule, lack)` pairs of a refusal.
fn summary(a: &Value) -> Value {
    if a["ok"] == Value::Bool(true) {
        json!({"ok": true, "assumptions": a["assumptions"]})
    } else {
        let mut pairs: Vec<(String, String)> = refusals(a).iter().map(|r| (r["rule"].as_str().unwrap_or("?").to_string(), r["lack"]["name"].as_str().or(r["lack"]["tag"].as_str()).unwrap_or("?").to_string())).collect();
        pairs.sort();
        pairs.dedup();
        json!({"ok": false, "refusals": pairs})
    }
}

/// Every design or control refused by `WellFormedness` (`M0100`): the export wrote a design the
/// checker cannot read as meant, never a verdict a suite records (an expected refusal is a
/// concurrency or isolation rule), so it fails the run whatever `expect.json` says.
fn ill_formed(got: &BTreeMap<String, BTreeMap<String, Value>>) -> Vec<String> {
    let mut out = Vec::new();
    for (part, answers) in got {
        for (id, a) in answers {
            let lacks: Vec<&str> = a["refusals"].as_array().into_iter().flatten().filter(|p| p[0] == "WellFormedness").filter_map(|p| p[1].as_str()).collect();
            if !lacks.is_empty() {
                out.push(format!("{part}.miq `{id}` is not well formed (M0100: {}): an export defect, never an expected refusal", lacks.join(", ")));
            }
        }
    }
    out
}

fn test(rest: &[&str]) -> Result<bool, String> {
    let bless = rest.contains(&"--bless");
    let named: Vec<&str> = rest.iter().copied().filter(|a| *a != "--bless").collect();
    if let Some(unknown) = named.iter().copied().find(|n| !SUITES.iter().any(|(p, _)| p == n)) {
        return Err(format!("test: no suite `{unknown}` (the suites: {})", SUITES.iter().map(|(p, _)| *p).collect::<Vec<_>>().join(", ")));
    }
    let checker = checker()?;
    let root = workspace_root(None)?;
    let mut all_good = true;
    for (package, dir) in SUITES.iter().filter(|(p, _)| named.is_empty() || named.contains(p)) {
        let dir = root.join(dir);
        if !dir.join("Cargo.toml").exists() {
            println!("{package}: SKIPPED ({} is not in this checkout)", dir.display());
            continue;
        }
        let out = root.join("target/miq").join(package);
        if export(package, None, &out, true)? != Exported::All {
            println!("{package}: FAILED to export");
            all_good = false;
            continue;
        }
        let mut got: BTreeMap<String, BTreeMap<String, Value>> = BTreeMap::new();
        let (mut ok, mut refused) = (0, 0);
        for part in ["whole", "controls"] {
            let file = out.join(format!("{part}.miq"));
            let text = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
            // the wire round trip: the checker reprints the Rust printer's file byte for byte
            if checker_stdout(&checker, &["text-ir"], &text)? != text {
                println!("{package}: {part}.miq is not reprinted byte for byte by `mithaq-check text-ir`");
                all_good = false;
            }
            for a in mithaq_cli::check_batch(&checker, &text)? {
                if a["ok"] == Value::Bool(true) { ok += 1 } else { refused += 1 }
                got.entry(part.to_string()).or_default().insert(a["id"].as_str().unwrap_or("?").to_string(), summary(&a));
            }
        }
        // no design or control is ill formed: never blessed away
        let broken = ill_formed(&got);
        if !broken.is_empty() {
            all_good = false;
            for b in &broken {
                println!("{package}: {b}");
            }
            continue;
        }
        let got = serde_json::to_value(&got).map_err(|e| e.to_string())?;
        let expect_path = dir.join("expect.json");
        if bless {
            std::fs::write(&expect_path, serde_json::to_string_pretty(&got).map_err(|e| e.to_string())? + "\n").map_err(|e| e.to_string())?;
            println!("{package}: blessed {} ({ok} ok, {refused} refused)", expect_path.display());
            continue;
        }
        let want: Value = std::fs::read_to_string(&expect_path).map_err(|e| format!("{}: {e} (run with --bless to create it)", expect_path.display())).and_then(|t| serde_json::from_str(&t).map_err(|e| e.to_string()))?;
        if got == want {
            println!("{package}: ok ({ok} designs pass, {refused} breaks refused or recorded, all as expected)");
        } else {
            all_good = false;
            println!("{package}: DIFFERS from {}", expect_path.display());
            for part in ["whole", "controls"] {
                let (g, w) = (got[part].as_object().cloned().unwrap_or_default(), want[part].as_object().cloned().unwrap_or_default());
                for id in g.keys().chain(w.keys()).collect::<std::collections::BTreeSet<_>>() {
                    if g.get(id) != w.get(id) {
                        println!("  {part} / {id}:\n    expected {}\n    got      {}", w.get(id).unwrap_or(&Value::Null), g.get(id).unwrap_or(&Value::Null));
                    }
                }
            }
        }
    }
    Ok(all_good)
}

/// Words every Rust file may use: the language's and the authoring crate's own.
const BUILT_IN: &str = include_str!("../words.txt");

/// The copy of `docs/neutral-vocabulary.txt` this crate is built with. It lies inside the crate,
/// so the crate builds where it is vendored or packaged alone; `tests/miq.rs` keeps the two alike.
const VOCABULARY: &str = include_str!("../neutral-vocabulary.txt");

/// The neutral vocabulary: the file of the checkout around the current directory, else the copy
/// this binary was built with (a gap report is scrubbed in its own project, outside a checkout).
fn vocabulary() -> String {
    find_up("docs/neutral-vocabulary.txt").and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_else(|| VOCABULARY.to_string())
}

fn find_up(name: &str) -> Option<PathBuf> {
    let mut dir = std::env::current_dir().ok()?;
    loop {
        if dir.join(name).exists() {
            return Some(dir.join(name));
        }
        if !dir.pop() {
            return None;
        }
    }
}

fn words_of(text: &str) -> impl Iterator<Item = &str> + '_ {
    text.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty())
}

/// An identifier split at `_` and at lower-to-upper boundaries, lower-cased, digits dropped.
fn parts(ident: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut prev_lower = false;
    for c in ident.chars() {
        if c == '_' || c.is_ascii_digit() {
            out.push(String::new());
            prev_lower = false;
        } else {
            if c.is_ascii_uppercase() && prev_lower {
                out.push(String::new());
            }
            out.last_mut().unwrap().push(c.to_ascii_lowercase());
            prev_lower = c.is_ascii_lowercase();
        }
    }
    out.into_iter().filter(|w| w.len() > 1).collect()
}

/// The allow-list, one word per line: what an identifier of a gap report may be made of.
fn scrub_words() -> Result<bool, String> {
    let mut words: Vec<String> = vocabulary().lines().chain(BUILT_IN.lines()).flat_map(|l| l.split('#').next().unwrap_or("").split_whitespace().map(str::to_ascii_lowercase).collect::<Vec<_>>()).collect();
    words.sort();
    words.dedup();
    println!("{}", words.join("\n"));
    Ok(true)
}

fn collect_scrub_files(dir: &Path, out: &mut Vec<PathBuf>, findings: &mut Vec<String>) {
    let entries = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) => {
            findings.push(format!("{}: unreadable directory: {e}", dir.display()));
            return;
        }
    };
    for e in entries {
        let e = match e {
            Ok(e) => e,
            Err(e) => {
                findings.push(format!("{}: unreadable directory entry: {e}", dir.display()));
                continue;
            }
        };
        let p = e.path();
        let ft = match e.file_type() {
            Ok(ft) => ft,
            Err(e) => {
                findings.push(format!("{}: unreadable file type: {e}", p.display()));
                continue;
            }
        };
        if ft.is_dir() {
            if matches!(p.file_name().and_then(|n| n.to_str()), Some(".git" | "target")) {
                continue;
            }
            collect_scrub_files(&p, out, findings);
        } else if ft.is_file()
            && matches!(
                p.extension().and_then(|x| x.to_str()),
                Some("rs" | "miq" | "md" | "json" | "stderr" | "txt" | "toml" | "sql" | "log" | "yml")
            )
        {
            out.push(p);
        }
    }
}

/// Strips a built-in keeper tag suffix (such as `" (postgres)"`) from an `arenaOffer` `name`
/// string so neutral-vocabulary checks inspect the user's arena name without flagging standard
/// keeper names.
fn strip_builtin_keeper_suffix(s: &str) -> &str {
    for suffix in [" (postgres)", " (sqlite)", " (gateway)", " (objects)"] {
        if let Some(prefix) = s.strip_suffix(suffix) {
            return prefix;
        }
    }
    s
}

fn scrub(dir: &Path) -> Result<bool, String> {
    let read_words = |t: &str| t.lines().flat_map(|l| l.split('#').next().unwrap_or("").split_whitespace().map(str::to_ascii_lowercase).collect::<Vec<_>>()).collect::<std::collections::BTreeSet<String>>();
    let private = find_up(".mithaq-private-words")
        .or_else(|| {
            let p = dir.join(".mithaq-private-words");
            p.is_file().then_some(p)
        })
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|t| read_words(&t))
        .unwrap_or_default();
    let (file_count, findings) = scrub_with_private(dir, &private);
    for f in &findings {
        println!("{f}");
    }
    println!("scrub: {file_count} file(s), {} finding(s): {}", findings.len(), if findings.is_empty() { "passed" } else { "FAILED" });
    Ok(findings.is_empty())
}

fn scrub_with_private(dir: &Path, private: &std::collections::BTreeSet<String>) -> (usize, Vec<String>) {
    let read_words = |t: &str| t.lines().flat_map(|l| l.split('#').next().unwrap_or("").split_whitespace().map(str::to_ascii_lowercase).collect::<Vec<_>>()).collect::<std::collections::BTreeSet<String>>();
    let mut allowed = read_words(&vocabulary());
    allowed.extend(read_words(BUILT_IN));
    let mut findings = Vec::new();
    let mut files = Vec::new();
    collect_scrub_files(dir, &mut files, &mut findings);
    files.sort();
    for f in &files {
        // a source map holds the project's own source lines, which no word list here reads
        if f.file_name().is_some_and(|n| n == "spans.json") {
            findings.push(format!("{}: a source map holds lines of the project's source: leave it out of a report", f.display()));
            continue;
        }
        let text = match std::fs::read_to_string(f) {
            Ok(t) => t,
            Err(e) => {
                findings.push(format!("{}: unreadable file: {e}", f.display()));
                continue;
            }
        };
        let is_miq = f.extension().is_some_and(|x| x == "miq");
        let is_rs = f.extension().is_some_and(|x| x == "rs");
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum MiqBlock {
            None,
            DebugNames(usize),
            ArenaOffer(usize),
            ArenaPredicate(usize),
        }
        let mut miq_block = MiqBlock::None;
        for (n, line) in text.lines().enumerate() {
            let at = format!("{}:{}", f.display(), n + 1);
            if !line.is_ascii() {
                findings.push(format!("{at}: non-ASCII text"));
            }
            let personal = ["/home/", "/Users/", "/run/media/", "/root/"].iter().any(|p| line.contains(p));
            if personal || line.contains("://") || line.contains(":\\") {
                findings.push(format!("{at}: a URL or an absolute path"));
            }
            if line.split(|c: char| c.is_whitespace() || c == '"' || c == '<' || c == '>').any(|w| w.contains('@') && w.contains('.') && !w.starts_with('@')) {
                findings.push(format!("{at}: an e-mail address"));
            }
            if is_miq {
                let trimmed = line.trim();
                let (open, close) = brace_delta(line);
                if miq_block == MiqBlock::None {
                    if trimmed.contains("debugNames") && open > close {
                        miq_block = MiqBlock::DebugNames(open - close);
                    } else if trimmed.contains("arenaOffer") && open > close {
                        miq_block = MiqBlock::ArenaOffer(open - close);
                    } else if trimmed.contains("arenaPredicate") && open > close {
                        miq_block = MiqBlock::ArenaPredicate(open - close);
                    }
                } else {
                    match &mut miq_block {
                        MiqBlock::DebugNames(d) | MiqBlock::ArenaOffer(d) | MiqBlock::ArenaPredicate(d) => {
                            *d = d.saturating_add(open).saturating_sub(close);
                            if *d == 0 {
                                miq_block = MiqBlock::None;
                            }
                        }
                        MiqBlock::None => {}
                    }
                }
                let in_offer = matches!(miq_block, MiqBlock::ArenaOffer(_)) || trimmed.contains("arenaOffer");
                let in_pred = matches!(miq_block, MiqBlock::ArenaPredicate(_)) || trimmed.contains("arenaPredicate");
                let in_debug = matches!(miq_block, MiqBlock::DebugNames(_)) || trimmed.contains("debugNames");
                let is_clause = trimmed.contains("clause");
                let is_item = line.starts_with("item ");
                let check_vocab_all = is_item || in_debug || in_pred || is_clause;
                let check_offer_name = in_offer && trimmed.contains("name:");
                let check_private_line = check_vocab_all || in_offer;
                if check_private_line {
                    let quoted: Vec<&str> = line.split('"').skip(1).step_by(2).collect();
                    for q in quoted {
                        for w in words_of(q) {
                            for part in parts(w) {
                                if private.contains(&part) {
                                    findings.push(format!("{at}: `{w}` is in .mithaq-private-words"));
                                }
                            }
                        }
                        if check_vocab_all || check_offer_name {
                            let vocab_str = if check_offer_name { strip_builtin_keeper_suffix(q) } else { q };
                            for w in words_of(vocab_str) {
                                for part in parts(w) {
                                    if !private.contains(&part) && !allowed.contains(&part) && !part.chars().all(|c| c.is_ascii_hexdigit()) {
                                        findings.push(format!("{at}: `{part}` (in `{w}`) is not in docs/neutral-vocabulary.txt"));
                                    }
                                }
                            }
                        }
                    }
                }
            } else {
                for w in words_of(line) {
                    for part in parts(w) {
                        if private.contains(&part) {
                            findings.push(format!("{at}: `{w}` is in .mithaq-private-words"));
                        } else if is_rs && !allowed.contains(&part) && !part.chars().all(|c| c.is_ascii_hexdigit()) {
                            findings.push(format!("{at}: `{part}` (in `{w}`) is not in docs/neutral-vocabulary.txt"));
                        }
                    }
                }
            }
        }
    }
    findings.dedup();
    (files.len(), findings)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `WellFormedness` refusal fails the run in any part, a control included; another refusal
    /// is the suite's to record.
    #[test]
    fn an_ill_formed_design_or_control_is_reported() {
        let a = |pairs: &[(&str, &str)]| json!({"ok": pairs.is_empty(), "refusals": pairs});
        let got = BTreeMap::from([
            ("whole".to_string(), BTreeMap::from([("whole".to_string(), a(&[("Isolation", "readNotLocked")]))])),
            ("controls".to_string(), BTreeMap::from([("pay without its locks".to_string(), a(&[("LockingDiscipline", "writerNotLocked"), ("WellFormedness", "lockModesOverlap")]))])),
        ]);
        let bad = ill_formed(&got);
        assert_eq!(bad.len(), 1, "{bad:?}");
        assert!(bad[0].contains("controls.miq `pay without its locks`") && bad[0].contains("lockModesOverlap"), "{bad:?}");
    }

    const NAMES: &str = "# whole\ndeed 0 = open_wallet\ndeed 1 = book_room\nk1 = Wallet: .0 user_id, .1 balance\nk4 = Coupon: .0 id, .1 cap\n# whole_b\ndeed 0 = move\nk1 = Shelf: .0 id\n";

    #[test]
    fn a_deed_number_gets_its_name() {
        let names = Names::read(NAMES);
        // a whole design: by its list
        assert_eq!(names.deed("whole", 1).as_deref(), Some("book_room"));
        assert_eq!(names.deed("whole", 2), None);
        // a control of a deed is numbered as the whole design its deed is one of
        assert_eq!(names.deed("book_room: without its locks", 0).as_deref(), Some("open_wallet"));
        assert_eq!(names.deed("move: without its locks", 0).as_deref(), Some("move"));
        assert_eq!(names.kind("move: without its locks", 1).as_deref(), Some("Shelf"));
        assert_eq!(names.deed("unknown", 0), None);
        let place = json!({"tag": "deed", "idx": 1});
        assert_eq!(where_of(&place, &Named { names: &names, id: "whole" }), "deed 1 (book_room)");
        assert_eq!(where_of(&place, &Named { names: &Names::read(""), id: "whole" }), "deed 1");
        assert_eq!(where_of(&json!({"tag": "precondition", "idx": 1}), &Named { names: &names, id: "whole" }), "precondition 1");
    }

    #[test]
    fn a_refusal_reads_in_names() {
        let names = Names::read(NAMES);
        let whole = Named { names: &names, id: "whole" };
        let r = json!({"rule": "LockingDiscipline", "closestStrategy": null, "place": {"tag": "deed", "idx": 0},
            "item": {"tag": "other", "name": "dependentLock", "detail": "1.0"}, "lack": {"tag": "other", "name": "writerNotLocked", "detail": "4"}});
        assert_eq!(refusal_line(&r, &whole), "LockingDiscipline / writerNotLocked (kind 4 (Coupon)) at deed 0 (open_wallet), lock 0 of deed 1 (book_room); closest strategy: none");
        // a control reads the names of its deed's whole design
        let control = Named { names: &names, id: "book_room: without its locks" };
        assert_eq!(other_words("writerNotLocked", "4", &control), "writerNotLocked (kind 4 (Coupon))");
        let copied = serde_json::json!({"rule": "DeclarationConformance", "place": {"tag": "deed", "idx": 0}, "item": {"tag": "other", "name": "reference", "detail": "0"}, "lack": {"tag": "other", "name": "notNamed", "detail": ""}});
        assert!(hint(&copied).is_some_and(|h| h.contains("may_be_gone")) && hint(&r).is_none());
        assert_eq!(other_words("readsFact", "kind 1", &control), "readsFact (kind 1 (Wallet))");
        assert_eq!(where_of(&json!({"tag": "kind", "kind": 1}), &whole), "kind 1 (Wallet)");
        // no name known: the number alone, never another design's name
        assert_eq!(other_words("writerNotLocked", "4", &Named { names: &names, id: "set_cap" }), "writerNotLocked (kind 4)");
        // an other actor, and what is no kind's number stays as it is
        assert_eq!(where_of(&json!({"tag": "body", "idx": 2}), &whole), "other actor (body 2)");
        assert_eq!(other_words("notByKey", "read 1", &whole), "notByKey (read 1)");
        assert_eq!(other_words("saga", "", &whole), "saga");
        assert_eq!(where_of(&json!({"tag": "read", "read": 3}), &whole), "read 3");
    }

    #[test]
    fn a_package_is_named_by_its_manifest() {
        assert_eq!(package_name("[package]\nname = \"my-app\"\nversion = \"0.1.0\"\n\n[[bin]]\nname = \"my-app-export\"\n").as_deref(), Some("my-app"));
        assert_eq!(package_name("[workspace]\nmembers = []\n\n[package]\nedition = \"2021\"\nname=\"app\"\n").as_deref(), Some("app"));
        assert_eq!(package_name("[workspace]\nmembers = []\n[[bin]]\nname = \"x\"\n"), None);
        // a comment after the name is no part of it
        assert_eq!(name_value("name = \"my-shop-export\"      # always <package>-export"), Some("my-shop-export"));
        assert_eq!(package_name("[package]\nname = \"app\" # the shop\n").as_deref(), Some("app"));
    }

    #[test]
    fn one_item_is_cut_out_with_the_shared_definitions() {
        let text = "mithaq-ir 1.0\n%ab: T = t\nitem \"a\" design {\n x\n}\nitem \"b: c\" design {\n y\n} offers [\n]\n";
        let items = items_of(text);
        assert_eq!(items.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(), ["a", "b: c"]);
        assert_eq!(item_alone(text, &items, 0), "mithaq-ir 1.0\n%ab: T = t\nitem \"a\" design {\n x\n}\n");
        assert_eq!(item_alone(text, &items, 1), "mithaq-ir 1.0\n%ab: T = t\nitem \"b: c\" design {\n y\n} offers [\n]\n");
    }

    #[test]
    fn show_arg_splitting_handles_deeds_without_greedy_target() {
        // inside a package dir: `miq show a b` treats both as deeds, not `a` as a package
        assert_eq!(split_show_args(&["book_room", "cancel_booking"], |s| s == "venue-desk").unwrap(), (None, vec!["book_room", "cancel_booking"]));
        // explicit package name or dir path is kept as target
        assert_eq!(split_show_args(&["venue-desk", "book_room", "cancel_booking"], |s| s == "venue-desk").unwrap(), (Some("venue-desk"), vec!["book_room", "cancel_booking"]));
        assert_eq!(split_show_args(&["target/miq/venue-desk", "book_room"], |s| s.contains('/')).unwrap(), (Some("target/miq/venue-desk"), vec!["book_room"]));
        // comma-separated list of deeds
        assert_eq!(split_show_args(&["book_room,cancel_booking"], |_| true).unwrap(), (None, vec!["book_room", "cancel_booking"]));
        assert!(split_show_args(&[], |_| false).is_err());
    }

    #[test]
    fn keepers_are_parsed_from_miq_arena_offers() {
        let miq = "\
mithaq-ir 1.0
item \"whole\" design {
 kinds: [
  kind {
   kind: 0
   arena: 0
  }
  kind {
   kind: 1
   arena: 1
  }
 ]
} offers [
 arenaOffer {
  arena: 0
  name: \"Records (postgres)\"
 }
 arenaOffer {
  arena: 1
  name: \"Local (sqlite)\"
 }
]
";
        let keepers = Keepers::from_miq(miq);
        assert_eq!(keepers.keeper_for("whole", Some(0)).as_deref(), Some("Postgres"));
        assert_eq!(keepers.keeper_for("whole", Some(1)).as_deref(), Some("SQLite"));
        assert_eq!(keepers.keeper_for("whole", None), None);
        assert_eq!(keepers.keeper_for("missing", Some(0)), None);
    }

    #[test]
    fn keepers_resolve_hoisted_shared_hash_blocks_in_multi_item_miq() {
        let miq = "\
mithaq-ir 1.0
%abcdef0123: Kind = kind {
 kind: 0
 arena: 0
}
%1111222233: [Kind] = [
 %abcdef0123
 kind {
  kind: 1
  arena: 1
 }
]
%0123456789: ArenaOffer = arenaOffer {
 arena: 0
 name: \"Records (postgres)\"
 costDefaults: costDefaults {
  confluence: 0
 }
}
%9876543210: [ArenaOffer] = [
 %0123456789
 arenaOffer {
  arena: 1
  name: \"Local (sqlite)\"
 }
]
item \"whole\" design {
 kinds: %1111222233
} offers %9876543210
item \"book_room: without its locks\" design {
 kinds: [
  %abcdef0123
 ]
} offers [
 %0123456789
]
";
        let keepers = Keepers::from_miq(miq);
        assert_eq!(keepers.keeper_for("whole", Some(0)).as_deref(), Some("Postgres"));
        assert_eq!(keepers.keeper_for("whole", Some(1)).as_deref(), Some("SQLite"));
        assert_eq!(keepers.keeper_for("whole", None), None);
        assert_eq!(keepers.keeper_for("book_room: without its locks", Some(0)).as_deref(), Some("Postgres"));
        assert_eq!(keepers.keeper_for("book_room: without its locks", None).as_deref(), Some("Postgres"));
        assert_eq!(keepers.keeper_for("missing", Some(0)), None);
    }

    #[test]
    fn scrub_recurses_and_catches_run_media_and_root_paths() {
        let root = std::env::temp_dir().join(format!("miq-scrub-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let sub = root.join("nested").join("deep");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("notes.md"), "path /run/media/alice/disk/repo\n").unwrap();
        assert_eq!(scrub(&root).unwrap(), false, "nested /run/media/ path must fail scrub");

        std::fs::write(sub.join("notes.md"), "path /root/private/app\n").unwrap();
        assert_eq!(scrub(&root).unwrap(), false, "nested /root/ path must fail scrub");

        std::fs::write(sub.join("notes.md"), "clean relative path src/lib.rs\n").unwrap();
        assert_eq!(scrub(&root).unwrap(), true, "clean nested file should pass scrub");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn scrub_scans_miq_arena_offer_predicate_clause_txt_and_unreadable_files() {
        let root = std::env::temp_dir().join(format!("miq-scrub-extra-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        // 1. Clean .miq with standard Records (postgres) offer passes
        std::fs::write(
            root.join("clean.miq"),
            "mithaq-ir 1.0\nitem \"whole\" design {\n} offers [\n arenaOffer {\n  arena: 0\n  name: \"Records (postgres)\"\n  optimistic: [\"readValidation\"]\n }\n]\n",
        )
        .unwrap();
        let private = std::collections::BTreeSet::from(["acmecorp".to_string()]);
        let (n, findings) = scrub_with_private(&root, &private);
        assert_eq!((n, findings.len()), (1, 0), "clean miq should pass: {findings:?}");

        // 2. Private / non-neutral words inside arenaOffer, arenaPredicate, clause, and .txt files
        std::fs::write(
            root.join("leak.miq"),
            "mithaq-ir 1.0\nitem \"whole\" design {\n arenaPredicates: [\n  arenaPredicate {\n   id: \"p1\"\n   label: \"acmecorp_rule\"\n  }\n ]\n clause(\"zorblax_clause\")\n} offers [\n arenaOffer {\n  arena: 0\n  name: \"AcmecorpVault (postgres)\"\n }\n]\n",
        )
        .unwrap();
        std::fs::write(root.join("names.txt"), "# whole\ndeed 0 = acmecorp_checkout\n").unwrap();
        std::fs::write(root.join("bad.txt"), [0xff, 0xfe, 0xfd]).unwrap();
        let (n, findings) = scrub_with_private(&root, &private);
        assert_eq!(n, 4, "clean.miq, leak.miq, names.txt, bad.txt: {findings:?}");
        assert!(findings.iter().any(|f| f.contains("leak.miq:6:") && f.contains("acmecorp")), "{findings:?}");
        assert!(findings.iter().any(|f| f.contains("leak.miq:9:") && f.contains("zorblax")), "{findings:?}");
        assert!(findings.iter().any(|f| f.contains("leak.miq:13:") && f.contains("AcmecorpVault")), "{findings:?}");
        assert!(findings.iter().any(|f| f.contains("names.txt:2:") && f.contains("acmecorp")), "{findings:?}");
        assert!(findings.iter().any(|f| f.contains("bad.txt") && f.contains("unreadable file")), "{findings:?}");

        let _ = std::fs::remove_dir_all(&root);
    }
}
