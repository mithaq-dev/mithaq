//! The source map of an export (`spans.json`): where in the Rust source each item of a design
//! comes from, and each deed's traced paths in Rust names.
//!
//! The file lies beside `whole.miq` and `controls.miq` and is **not** part of a design: the checker
//! never reads it, so it carries no trust. A wrong span is a wrong picture, never a wrong verdict.
//!
//! The positions are the ones the trace records (`Asked.at`, `LockRef.at`, `W.at`, a selection's
//! site, a `Site`'s file and line). The exporter renumbers reads, locks and writes in its passes,
//! so an item of the finished design is matched back to the trace by what it is (its kind, whether
//! it is read by key or selected, its order among the like), not by a number carried through.

use std::collections::BTreeMap;
use std::path::PathBuf;

use mithaq::inspect::{brief_atom, Atom, DeedTrace, Expr, Outcome, SelRef, Src, Write as TraceWrite, W};
use serde::{Deserialize, Serialize};

use crate::export::env::SharedIds;
use crate::{Index, WKind};

/// One position in a Rust source file, with the line found there.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Span {
    /// As the compiler names the file (`file!()`): relative to the workspace it was built in.
    pub file: String,
    /// 1-based.
    pub line: u32,
    /// 1-based: the trace's column where it records one (a write), else the line's first token.
    pub col: u32,
    /// The source line, without its line end; empty where the file could not be read.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
}

/// One read, lock, precondition or write of a deed: what it is, in Rust names, and where.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    /// The kind's name (`Coupon`); empty for a precondition.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub kind: String,
    /// `read by key`, `selection`, `lock`, `shared lock`, a write's form (`set`, `insert`, ..),
    /// or a precondition's name.
    pub what: String,
    /// The fields a read decides on, or a write writes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<String>,
    /// A lock no `world.lock` asked for: derived from the read at this span.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub derived: bool,
    /// A lock of a kind no decision of the deed reads: no precondition, case, payload or written
    /// value uses a read of it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub idle: bool,
    /// What a lock of a design is on: `key`, `whole kind`, `group (owner_id, day)`; `, per item`
    /// after it where the lock is one per item of a request list. Empty for what is no lock.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub on: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<Span>,
}

/// A lock the store takes that the IR omits: its kind, what lock it is, and why the IR cannot
/// name it (`Wallet`, `exclusive key lock (writer)`, `a writer's lock its deed's other writes of
/// the kind would not respect ..`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnnamedLock {
    pub kind: String,
    pub what: String,
    pub why: String,
}

/// One deed of one design: its items by the numbers a refusal names them with.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeedSpans {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<Span>,
    /// `read N`.
    pub reads: Vec<Item>,
    /// `lock N` (`dependentLock D.N` of deed `D`).
    pub locks: Vec<Item>,
    /// `precondition N`; `what` is empty for one the exporter added.
    pub preconditions: Vec<Item>,
    /// `write N`.
    pub writes: Vec<Item>,
    /// `write N of case C`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cases: Vec<Vec<Item>>,
    /// Locks the store takes for this deed that its IR omits, with why (`lockplan::ir::Rendered::unnamed`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unnamed_locks: Vec<UnnamedLock>,
    /// Steps the deed sends conditioned on the version of a record it read (`ifVersion`): each
    /// checked where it lands, not at the deed's commit, one line each.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub versioned_steps: Vec<String>,
}

/// One step of a traced path.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    /// `lock`, `ask` (a read or a guard the decision depends on) or `write`.
    pub op: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<Span>,
}

/// One traced path of a deed: its locks, then its questions, then its writes, each in the order
/// the trace recorded them, and how it ends.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathSpans {
    pub outcome: String,
    pub steps: Vec<Step>,
}

/// A deed as traced, whatever design it is exported into.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeedPaths {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<Span>,
    /// Every write the deed makes on some path, once: who writes what, for a refusal about
    /// another deed's write.
    pub writes: Vec<Item>,
    pub paths: Vec<PathSpans>,
    /// The paths left out of `paths` (`MAX_PATHS`).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub more: usize,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// A deed that could not be exported, as a diagnostic: a stable code, the deed, and where.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportError {
    /// `M0007` (a write no path reaches), `M0008` (no path commits), `M0009` (anything else),
    /// `M0010` (a write of an outside kind whose `#[check]` its keeper cannot keep).
    pub code: String,
    pub deed: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<Span>,
    /// What to say under the span.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
}

/// `spans.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceMap {
    pub version: u32,
    /// By whole design id (`whole`, `whole_<catalog>`): the design's deeds, by index.
    pub designs: BTreeMap<String, Vec<DeedSpans>>,
    /// By deed name.
    pub deeds: BTreeMap<String, DeedPaths>,
    /// The deeds left out of the export.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<ExportError>,
    /// Every tolerance a deed declares (`world.snapshot`): `miq check` lists
    /// them and `--deny-anomalies` refuses those of the kinds named.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub anomalies: Vec<Anomaly>,
}

/// One tolerance a deed declares: a read it accepts stale, or a value written or answered from one.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Anomaly {
    pub deed: String,
    /// The precondition or value it covers (`snapshot of Plan at src/order.rs:12:9`,
    /// `value of Order.amount`).
    pub what: String,
    /// The kinds whose stale records it accepts (`Plan`).
    pub kinds: Vec<String>,
    pub because: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<Span>,
}

/// A deed's tolerances, each with the kinds the questions it covers read, and where the first is.
pub fn anomalies(t: &DeedTrace, src: &mut Sources) -> Vec<Anomaly> {
    let mut out: Vec<Anomaly> = Vec::new();
    for g in t.anomalies {
        let asked: Vec<&mithaq::inspect::Asked> = t.paths.iter().flat_map(|p| &p.asked).filter(|a| a.preconditions().any(|p| g.covers_precondition(p))).collect();
        // a written value's (`value of Order.amount`): the writes of that field, and what they read
        let written: Vec<(&str, &mithaq::inspect::Expr)> = match g.written().and_then(|kf| kf.split_once('.')) {
            Some((k, f)) => t
                .paths
                .iter()
                .filter_map(|p| match &p.outcome {
                    Outcome::Done { writes } => Some(writes),
                    _ => None,
                })
                .flatten()
                .filter_map(|w| match &w.write {
                    mithaq::inspect::Write::Insert { kind, fields, .. } | mithaq::inspect::Write::Set { kind, sets: fields, .. } if kind == k => fields.iter().find(|(n, _)| n == f).map(|(_, e)| (w.at.as_str(), e)),
                    _ => None,
                })
                .collect(),
            None => vec![],
        };
        let mut kinds: Vec<String> = if !g.kinds.is_empty() {
            g.kinds.iter().map(|k| k.to_string()).collect()
        } else {
            let of_values = written.iter().flat_map(|(_, e)| crate::kinds_read(&mithaq::inspect::Atom::Cmp { l: (*e).clone(), op: mithaq::inspect::CmpOp::Eq, r: (*e).clone() }));
            asked.iter().flat_map(|a| crate::kinds_read(&a.atom)).chain(of_values).collect()
        };
        kinds.sort();
        kinds.dedup();
        let span = asked.first().map(|a| a.at.as_str()).or_else(|| written.first().map(|(at, _)| *at)).and_then(|at| src.span(t.file, at));
        out.push(Anomaly { deed: t.name.to_string(), what: g.precondition.to_string(), kinds, because: g.because.to_string(), span });
    }
    out
}

impl SourceMap {
    pub fn new() -> SourceMap {
        SourceMap { version: 1, ..Default::default() }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("a source map is plain data") + "\n"
    }

    pub fn from_json(text: &str) -> Result<SourceMap, String> {
        serde_json::from_str(text).map_err(|e| e.to_string())
    }
}

/// The paths of a deed kept in `spans.json`.
// Note: fixed cap (remaining paths are counted in `more`); expose as a `miq show` flag if later
// paths are ever needed.
const MAX_PATHS: usize = 64;

/// The source files of the deeds, each read once.
pub struct Sources {
    roots: Vec<PathBuf>,
    files: BTreeMap<String, Option<Vec<String>>>,
}

impl Default for Sources {
    fn default() -> Self {
        Sources::new()
    }
}

impl Sources {
    /// `file!()` is relative to the workspace the deeds were compiled in: looked for under the
    /// current directory and under each ancestor of `$CARGO_MANIFEST_DIR` (set by `cargo run`).
    pub fn new() -> Sources {
        let mut roots: Vec<PathBuf> = std::env::current_dir().into_iter().collect();
        if let Some(m) = std::env::var_os("CARGO_MANIFEST_DIR") {
            roots.extend(PathBuf::from(m).ancestors().map(PathBuf::from));
        }
        Sources { roots, files: BTreeMap::new() }
    }

    /// Sources under `root` only.
    pub fn under(root: impl Into<PathBuf>) -> Sources {
        Sources { roots: vec![root.into()], files: BTreeMap::new() }
    }

    fn lines(&mut self, file: &str) -> Option<&Vec<String>> {
        let roots = &self.roots;
        self.files
            .entry(file.to_string())
            .or_insert_with(|| {
                let text = roots.iter().find_map(|r| std::fs::read_to_string(r.join(file)).ok()).or_else(|| std::fs::read_to_string(file).ok())?;
                Some(text.lines().map(str::to_string).collect())
            })
            .as_ref()
    }

    /// The span of line `line` of `file`, at `col` or at the line's first token.
    pub fn at(&mut self, file: &str, line: u32, col: Option<u32>) -> Span {
        let text = self.lines(file).and_then(|l| l.get(line as usize - 1)).cloned().unwrap_or_default();
        let first = (text.len() - text.trim_start().len()) as u32 + 1;
        Span { file: file.to_string(), line, col: col.unwrap_or(first), text }
    }

    /// The span of a position the trace recorded for a deed declared in `deed_file`.
    pub fn span(&mut self, deed_file: &str, at: &str) -> Option<Span> {
        let (rel, line, col) = parse_at(at)?;
        Some(self.at(&in_crate_of(deed_file, &rel), line, col))
    }

    /// The first line of `file` that `is` holds of.
    pub fn find(&mut self, file: &str, is: impl Fn(&str) -> bool) -> Option<Span> {
        let line = self.lines(file)?.iter().position(|l| is(l))? as u32 + 1;
        Some(self.at(file, line, None))
    }
}

/// A recorded position: `lib.rs:191` (a question, a lock), `lib.rs:205:15` (a write), a
/// selection's site (`lib.rs:193+lib.rs:200`, `lib.rs:193#all`: its first part). The file is
/// relative to its crate's `src/`.
pub fn parse_at(at: &str) -> Option<(String, u32, Option<u32>)> {
    let mut parts = at.split(['+', '#']).next()?.split(':');
    let file = parts.next().filter(|f| !f.is_empty())?;
    let line = parts.next()?.parse().ok().filter(|l| *l > 0)?;
    Some((file.to_string(), line, parts.next().and_then(|c| c.parse().ok())))
}

/// `rel` (relative to a crate's `src/`) as a path beside `deed_file`, a file of that crate.
// Note: assumes a deed's positions live in the deed's own crate; a helper defined in another crate
// will look up lines in the wrong `src/`. Record full `Location::file()` in the trace if needed.
fn in_crate_of(deed_file: &str, rel: &str) -> String {
    match deed_file.rfind("src/") {
        Some(i) => format!("{}{rel}", &deed_file[..i + 4]),
        None => rel.to_string(),
    }
}

/// Where `#[deed]` declares the deed.
fn deed_at(t: &DeedTrace, src: &mut Sources) -> Option<Span> {
    if t.line > 0 {
        return Some(src.at(t.file, t.line, None));
    }
    let fn_sig = format!("fn {}(", t.name);
    src.find(t.file, |l| l.contains(&fn_sig))
}

/// What a traced question reads: the records by key and the selections it names.
#[derive(Default)]
struct Mentions {
    /// (kind, key identity, a field read of it).
    keyed: Vec<(String, String, Option<String>)>,
    /// (kind, site).
    selected: Vec<(String, String)>,
}

fn key_identity(key: &[(String, Expr)]) -> String {
    format!("{key:?}")
}

fn mentions_src(src: &Src, out: &mut Mentions) {
    match src {
        Src::Rec { kind, key } => {
            out.keyed.push((kind.clone(), key_identity(key), None));
            for (_, e) in key {
                mentions_expr(e, out);
            }
        }
        Src::Aggregate { sel, .. } => mentions_sel(sel, out),
        Src::Elem { .. } => {}
    }
}

fn mentions_sel(sel: &SelRef, out: &mut Mentions) {
    out.selected.push((sel.kind.clone(), sel.site.clone()));
    for disj in &sel.pred {
        for lit in disj {
            mentions_atom(&lit.atom, out);
        }
    }
    if let Some(w) = &sel.within {
        mentions_sel(w, out);
    }
    if let Some(lim) = &sel.limit {
        mentions_expr(lim, out);
    }
}

fn mentions_expr(e: &Expr, out: &mut Mentions) {
    match e {
        Expr::Field { src, field, .. } => {
            if let Src::Rec { kind, key } = src {
                out.keyed.push((kind.clone(), key_identity(key), Some(field.clone())));
            }
            mentions_src(src, out);
        }
        Expr::Agg { sel, .. } => mentions_sel(sel, out),
        Expr::Bin { l, r, .. } => {
            mentions_expr(l, out);
            mentions_expr(r, out);
        }
        Expr::If { test, then, els } => {
            mentions_atom(test, out);
            mentions_expr(then, out);
            mentions_expr(els, out);
        }
        Expr::Call { args, .. } => {
            for a in args {
                mentions_expr(a, out);
            }
        }
        Expr::Input(_) | Expr::Lit(_) | Expr::Old => {}
    }
}

fn mentions_atom(a: &Atom, out: &mut Mentions) {
    match a {
        Atom::Exists { kind, key } => {
            out.keyed.push((kind.clone(), key_identity(key), None));
            for (_, e) in key {
                mentions_expr(e, out);
            }
        }
        Atom::NonEmpty(sel) => mentions_sel(sel, out),
        Atom::Cmp { l, r, .. } => {
            mentions_expr(l, out);
            mentions_expr(r, out);
        }
        Atom::Truth(e) | Atom::Null(e) | Atom::Variant { e, .. } => mentions_expr(e, out),
        Atom::In { e, list } => {
            mentions_expr(e, out);
            mentions_expr(list, out);
        }
    }
}

fn mentions_over(over: &mithaq::inspect::Over, out: &mut Mentions) {
    match over {
        mithaq::inspect::Over::List(e) => mentions_expr(e, out),
        mithaq::inspect::Over::Sel(sel) => mentions_sel(sel, out),
    }
}

fn mentions_write(w: &TraceWrite, out: &mut Mentions) {
    match w {
        TraceWrite::Insert { fields, .. } | TraceWrite::Message { fields, .. } => {
            for (_, e) in fields {
                mentions_expr(e, out);
            }
        }
        TraceWrite::InsertAll { over, fields, .. } => {
            mentions_over(over, out);
            for (_, e) in fields {
                mentions_expr(e, out);
            }
        }
        TraceWrite::ReplaceAll { sel, over, fields, .. } => {
            mentions_sel(sel, out);
            mentions_over(over, out);
            for (_, e) in fields {
                mentions_expr(e, out);
            }
        }
        TraceWrite::Set { key, sets, if_absent, .. } => {
            for (_, e) in key.iter().chain(sets.iter()).chain(if_absent.iter().flatten()) {
                mentions_expr(e, out);
            }
        }
        TraceWrite::Delete { key, .. } => {
            for (_, e) in key {
                mentions_expr(e, out);
            }
        }
        TraceWrite::DeleteWhere { sel } => mentions_sel(sel, out),
        TraceWrite::Take { among, fields, .. } => {
            for (_, e) in among.iter().chain(fields.iter()) {
                mentions_expr(e, out);
            }
        }
        TraceWrite::Each { sel, branches } => {
            mentions_sel(sel, out);
            for b in branches {
                for a in &b.asked {
                    mentions_atom(&a.atom, out);
                }
                for w in &b.writes {
                    mentions_write(&w.write, out);
                }
            }
        }
    }
}

/// What the trace of one deed records, with positions: the pool an item of a design is matched in.
struct Traced {
    /// `by_key`, the item; in order of first use.
    reads: Vec<(bool, Item)>,
    locks: Vec<Item>,
    /// A precondition's name and where it is first asked.
    labels: Vec<(String, Option<Span>)>,
    writes: Vec<Item>,
}

fn write_item(t: &DeedTrace, w: &W, src: &mut Sources) -> Item {
    let fields: Vec<String> = match &w.write {
        TraceWrite::Insert { fields, .. }
        | TraceWrite::InsertAll { fields, .. }
        | TraceWrite::ReplaceAll { fields, .. }
        | TraceWrite::Take { fields, .. }
        | TraceWrite::Message { fields, .. } => fields.iter().map(|(f, _)| f.clone()).collect(),
        TraceWrite::Set { sets, .. } => sets.iter().map(|(f, _)| f.clone()).collect(),
        TraceWrite::Delete { .. } | TraceWrite::DeleteWhere { .. } | TraceWrite::Each { .. } => Vec::new(),
    };
    Item { kind: w.write.kind().to_string(), what: w.write.op().to_string(), fields, derived: false, idle: false, on: String::new(), span: src.span(t.file, &w.at) }
}

impl Traced {
    fn of(t: &DeedTrace, src: &mut Sources) -> Traced {
        let mut out = Traced { reads: Vec::new(), locks: Vec::new(), labels: Vec::new(), writes: Vec::new() };
        // a read is known by its kind and key (or its site): the paths ask about it again and again
        let mut seen: BTreeMap<(String, String), usize> = BTreeMap::new();
        let mut asked_seen = std::collections::BTreeSet::new();
        for p in &t.paths {
            for a in p.asked.iter().chain(&p.answered) {
                for label in a.preconditions().flatten() {
                    if !out.labels.iter().any(|(l, _)| l == label) {
                        out.labels.push((label.to_string(), src.span(t.file, &a.at)));
                    }
                }
                if !asked_seen.insert(format!("{:?}", a.atom)) {
                    continue;
                }
                let mut m = Mentions::default();
                mentions_atom(&a.atom, &mut m);
                out.record_mentions(t, m, &a.at, &mut seen, src);
            }
            // a selection the decision asks nothing about (its records only written from)
            for r in &p.reads {
                if let mithaq::inspect::ReadRef::Sel(sel) = r {
                    let mut m = Mentions::default();
                    mentions_sel(sel, &mut m);
                    out.record_mentions(t, m, &sel.site, &mut seen, src);
                }
            }
            for l in &p.locks {
                let item = Item { kind: l.kind.clone(), what: if l.shared { "shared lock" } else { "lock" }.into(), span: src.span(t.file, &l.at), ..Default::default() };
                if !out.locks.contains(&item) {
                    out.locks.push(item);
                }
            }
            if let Outcome::Done { writes } = &p.outcome {
                for w in writes {
                    let item = write_item(t, w, src);
                    if !out.writes.contains(&item) {
                        out.writes.push(item);
                        // a record read only for the value a write stores: found at that write
                        let mut m = Mentions::default();
                        mentions_write(&w.write, &mut m);
                        out.record_mentions(t, m, &w.at, &mut seen, src);
                    }
                }
            }
        }
        out
    }

    /// Adds the reads `m` (from a question, a selection, or a write) names that are not known yet, at `at`.
    fn record_mentions(&mut self, t: &DeedTrace, m: Mentions, at: &str, seen: &mut BTreeMap<(String, String), usize>, src: &mut Sources) {
        for (kind, key, field) in m.keyed {
            let i = *seen.entry((kind.clone(), key)).or_insert_with(|| {
                self.reads.push((true, Item { kind, what: "read by key".into(), span: src.span(t.file, at), ..Default::default() }));
                self.reads.len() - 1
            });
            let fields = &mut self.reads[i].1.fields;
            fields.extend(field.filter(|f| !fields.contains(f)));
        }
        for (kind, site) in m.selected {
            seen.entry((kind.clone(), site.clone())).or_insert_with(|| {
                self.reads.push((false, Item { kind, what: "selection".into(), span: src.span(t.file, &site).or_else(|| src.span(t.file, at)), ..Default::default() }));
                self.reads.len() - 1
            });
        }
    }

    /// The `nth` read of `kind` read the same way; else its last one; else any read of the kind.
    fn read(&self, kind: &str, by_key: bool, nth: usize) -> Option<&Item> {
        let like: Vec<&Item> = self.reads.iter().filter(|(k, i)| *k == by_key && i.kind == kind).map(|(_, i)| i).collect();
        like.get(nth).or(like.last()).copied().or_else(|| self.reads.iter().map(|(_, i)| i).find(|i| i.kind == kind))
    }
}

/// The first `KindId` inside a write.
fn write_first_kind(w: &mithaq_ir::Write) -> Option<mithaq_ir::KindId> {
    use mithaq_ir::{KindId, Visit};
    struct FirstKind(Option<KindId>);
    impl Visit for FirstKind {
        fn visit_kind_id(&mut self, kind: KindId) {
            if self.0.is_none() {
                self.0 = Some(kind);
            }
        }
    }
    let mut f = FirstKind(None);
    f.visit_write(w);
    f.0
}

fn write_tag(w: &mithaq_ir::Write) -> &'static str {
    match w {
        mithaq_ir::Write::Insert { .. } => "insert",
        mithaq_ir::Write::Set { .. } => "set",
        mithaq_ir::Write::Delete { .. } => "delete",
        mithaq_ir::Write::Unset { .. } => "unset",
        mithaq_ir::Write::Fill { .. } => "fill",
        mithaq_ir::Write::WhereOp { .. } => "whereOp",
        mithaq_ir::Write::When { .. } => "when",
        mithaq_ir::Write::Each { .. } => "each",
        mithaq_ir::Write::Message { .. } => "message",
        mithaq_ir::Write::SetOneOf { .. } => "setOneOf",
    }
}

/// What the lock `l` of `kind` is on ([`Item::on`]): its grouping in the kind's fields' names.
fn lock_on(kind: &str, l: &mithaq_ir::Claim, shared: &SharedIds) -> String {
    use mithaq_ir::GroupingSpec as G;
    let field = |f: &mithaq_ir::FieldId| mithaq::inspect::kind_info(kind).and_then(|i| i.fields.get(*f as usize).map(|(n, _)| n.to_string())).unwrap_or_else(|| format!("field {f}"));
    let spec = shared.kind_groupings.get(kind).and_then(|gs| gs.get(l.grouping as usize));
    let on = match spec {
        Some(G::ByKey) => "key".to_string(),
        Some(G::WholeKind) => "whole kind".to_string(),
        Some(G::ByFields { fields, .. }) => format!("group ({})", fields.iter().map(field).collect::<Vec<_>>().join(", ")),
        Some(G::ByJoin { field: f, .. }) => format!("group joined by {}", field(f)),
        None => return String::new(),
    };
    if matches!(l.owner, mithaq_ir::ClaimOwner::PerItem { .. }) { format!("{on}, per item") } else { on }
}

/// The spans of one deed of a finished design: `deed` as exported, `t` its trace, `shared` the
/// numbering the design was exported with.
pub fn deed_spans(deed: &mithaq_ir::Deed, shared: &SharedIds, t: &DeedTrace, src: &mut Sources) -> DeedSpans {
    let traced = Traced::of(t, src);
    let kind_name_id = |k: mithaq_ir::KindId| shared.kinds.iter().find(|(_, id)| **id == k).map(|(n, _)| n.clone()).unwrap_or_default();
    // the `n`th item of its kind (and form) in the design is the `n`th of them in the trace
    let mut nth: BTreeMap<(String, String), usize> = BTreeMap::new();
    let mut next = |kind: &str, form: &str| {
        let n = nth.entry((kind.to_string(), form.to_string())).or_default();
        *n += 1;
        *n - 1
    };
    let reads = deed
        .reads
        .iter()
        .map(|r| {
            let (kind, by_key) = (kind_name_id(r.kind), matches!(r.spec, mithaq_ir::ReadKind::ByKey { .. }));
            let n = next(&kind, if by_key { "key" } else { "select" });
            traced.read(&kind, by_key, n).cloned().unwrap_or(Item { kind, what: if by_key { "read by key" } else { "selection" }.into(), ..Default::default() })
        })
        .collect();
    // the reads a decision uses: preconditions, cases, payloads, written values
    let used: std::collections::BTreeSet<mithaq_ir::ReadId> = {
        use mithaq_ir::analyze::{reads_of_pred, reads_of_val, reads_of_write};
        let mut u: std::collections::BTreeSet<mithaq_ir::ReadId> = deed.premises.iter().flat_map(|p| reads_of_pred(&p.holds)).collect();
        u.extend(deed.writes.iter().flat_map(reads_of_write));
        u.extend(deed.payload.iter().flat_map(reads_of_val));
        for c in &deed.cases {
            u.extend(reads_of_pred(&c.when));
            u.extend(c.writes.iter().flat_map(reads_of_write));
            u.extend(c.payload.iter().flat_map(reads_of_val));
        }
        u
    };
    let read_kinds: Vec<mithaq_ir::KindId> = deed.reads.iter().enumerate().filter(|(z, _)| used.contains(&(*z as mithaq_ir::ReadId))).map(|(_, r)| r.kind).collect();
    let locks = deed
        .protections
        .pessimistic
        .iter()
        .map(|l| {
            let idle = !read_kinds.contains(&l.kind);
            let kind = kind_name_id(l.kind);
            let what = if l.shared { "shared lock" } else { "lock" };
            let on = lock_on(&kind, l, shared);
            let n = next(&kind, "lock");
            let own: Vec<&Item> = traced.locks.iter().filter(|i| i.kind == kind).collect();
            match own.get(n).or(own.last()) {
                Some(i) => Item { what: what.into(), idle, on, ..(*i).clone() },
                // no `world.lock` of the kind: the lock is derived from the deed's read of it
                // or, for a record written and never read, from its write
                None => {
                    let from = traced.read(&kind, true, 0).or_else(|| traced.writes.iter().find(|i| i.kind == kind));
                    Item { what: what.into(), derived: true, idle: false, fields: Vec::new(), on, span: from.and_then(|i| i.span.clone()), kind }
                }
            }
        })
        .collect();
    let preconditions = deed
        .premises
        .iter()
        .map(|p| {
            let label = shared.texts.iter().find(|(_, id)| **id == p.code).map(|(l, _)| l.as_str());
            match label.and_then(|l| traced.labels.iter().find(|(name, _)| name == l)) {
                Some((name, span)) => Item { what: name.clone(), span: span.clone(), ..Default::default() },
                None => Item::default(),
            }
        })
        .collect();
    let writes_of = |ws: &[mithaq_ir::Write]| -> Vec<Item> {
        // each list of writes (the deed's own, a case's) counts its kinds from the first
        let mut nth: BTreeMap<String, usize> = BTreeMap::new();
        ws.iter()
            .map(|w| {
                let kind = write_first_kind(w).map(&kind_name_id).unwrap_or_default();
                let n = nth.entry(kind.clone()).or_default();
                *n += 1;
                let of_kind: Vec<&Item> = traced.writes.iter().filter(|i| i.kind == kind).collect();
                of_kind.get(*n - 1).or(of_kind.last()).map(|i| (*i).clone()).unwrap_or(Item { kind, what: write_tag(w).to_string(), ..Default::default() })
            })
            .collect()
    };
    let writes = writes_of(&deed.writes);
    let cases = deed.cases.iter().map(|c| writes_of(&c.writes)).collect();
    // a step conditioned on a read's version: the eventual part of the deed, named
    let versioned_steps = deed
        .sagas
        .iter()
        .filter_map(|s| {
            let v = s.if_version?;
            let kind = usize::try_from(v.read).ok().and_then(|z| deed.reads.get(z)).and_then(|r| shared.kinds.iter().find(|(_, id)| **id == r.kind)).map(|(n, _)| n.as_str()).unwrap_or("?");
            Some(format!("the replace of {kind} it read (read {}) is kept at its landing: the store refuses it there if {kind} changed since the read, and the effect's rejection ending undoes the deed", v.read))
        })
        .collect();
    DeedSpans { name: t.name.to_string(), at: deed_at(t, src), reads, locks, preconditions, writes, cases, unnamed_locks: vec![], versioned_steps }
}

/// A value's short text (`brief_atom` of a yes/no value is the value's own).
fn brief(e: &mithaq::inspect::Expr) -> String {
    brief_atom(&mithaq::inspect::Atom::Truth(e.clone()))
}

/// A deed as traced: its writes, and each path's steps in Rust names.
pub fn deed_paths(t: &DeedTrace, src: &mut Sources) -> DeedPaths {
    let traced = Traced::of(t, src);
    let mut paths = Vec::new();
    for p in t.paths.iter().take(MAX_PATHS) {
        let mut steps = Vec::new();
        for l in &p.locks {
            let key: Vec<String> = l.key.iter().map(|(f, e)| format!("{f} = {}", brief(e))).collect();
            steps.push(Step { op: "lock".into(), text: format!("{}{} ({})", l.kind, if l.shared { " shared" } else { "" }, key.join(", ")), span: src.span(t.file, &l.at) });
        }
        for a in &p.asked {
            // the preconditions it is asked under; a value of the answer is no precondition
            let under: Vec<&str> = a.preconditions().flatten().map(|l| if l.starts_with(mithaq::inspect::ANSWER) { "the answer" } else { l }).collect();
            let label = if under.is_empty() { String::new() } else { format!("  [{}]", under.join(", ")) };
            // answer 0 is "yes"; a value of several variants answers with the one it is
            let answer = match &a.atom {
                mithaq::inspect::Atom::Variant { of, .. } => of.get(a.answer).cloned().unwrap_or_else(|| a.answer.to_string()),
                _ => if a.answer == 0 { "yes" } else { "no" }.to_string(),
            };
            let question = match &a.atom {
                mithaq::inspect::Atom::Exists { kind, key } => format!("{kind}({}) exists", key.iter().map(|(_, e)| brief(e)).collect::<Vec<_>>().join(", ")),
                atom => brief_atom(atom),
            };
            steps.push(Step { op: "ask".into(), text: format!("{question} ? {answer}{label}"), span: src.span(t.file, &a.at) });
        }
        let outcome = match &p.outcome {
            Outcome::Done { writes } => {
                for w in writes {
                    let i = write_item(t, w, src);
                    let fields = if i.fields.is_empty() { String::new() } else { format!(" {{{}}}", i.fields.join(", ")) };
                    steps.push(Step { op: "write".into(), text: format!("{} {}{fields}", i.what, i.kind), span: i.span });
                }
                "commits".to_string()
            }
            Outcome::Refused { code } => format!("refuses {code}"),
            Outcome::Broken { message } => format!("broken: {message}"),
        };
        paths.push(PathSpans { outcome, steps });
    }
    DeedPaths { at: deed_at(t, src), writes: traced.writes, paths, more: t.paths.len().saturating_sub(MAX_PATHS) }
}

/// The deeds that cannot be exported, found before the export runs so that the rest of the catalog
/// still is: a deed no path of which commits (`M0008`), and an insert no path reaches of a kind
/// whose ids come from the call (`M0007`: the exporter cannot see where that insert's key comes
/// from).
pub fn export_errors(traces: &[DeedTrace], ix: &Index, src: &mut Sources) -> Vec<ExportError> {
    let mut out = Vec::new();
    for t in traces {
        if !t.paths.iter().any(|p| matches!(p.outcome, Outcome::Done { .. })) {
            let refused = t.paths.iter().filter(|p| matches!(p.outcome, Outcome::Refused { .. })).count();
            out.push(ExportError {
                code: "M0008".into(),
                deed: t.name.to_string(),
                message: format!("`{}` has no path that commits", t.name),
                span: deed_at(t, src),
                label: format!("{} path(s) traced: {refused} refuse, {} break", t.paths.len(), t.paths.len() - refused),
            });
        }
    }
    // a selection nested too deep in selection closures: the trace was cut short
    for t in traces {
        let Some((at, why)) = t.defects.iter().find(|(_, why)| why.starts_with(mithaq::inspect::NESTED_SELECTIONS)) else { continue };
        out.retain(|e| e.deed != t.name);
        out.push(ExportError {
            code: "M0009".into(),
            deed: t.name.to_string(),
            message: format!("`{}` nests a query inside a selection's closure {} deep", t.name, mithaq::inspect::MAX_NESTED_SELECTIONS),
            // the closure's line (a selection's site is `made+narrowed`)
            span: src.span(t.file, at.rsplit('+').next().unwrap_or(at)).or_else(|| deed_at(t, src)),
            label: format!("{why}: a query inside a selection's closure (`filter`, `any`, `all`, `insert_each`) is traced once per record of the selection around it, so nested queries inside a selection closure are not supported this deep; read each selection once, before the closure, and use it inside: `let books = world.get(Book::filter(..)); shelves.any(|s| books.any(|b| b.shelf == s.id))`"),
        });
    }
    for (kind, facts) in &ix.writes {
        if !matches!(mithaq::inspect::declared_ids(kind), Some(mithaq::inspect::Ids::CallerSupplied | mithaq::inspect::Ids::Generated)) {
            continue;
        }
        for f in facts {
            let WKind::Any { op, .. } = &f.what else { continue };
            let Some(t) = traces.iter().find(|t| t.name == f.deed).filter(|_| op.contains("insert") || op.contains("upsert") || op.contains("replace")) else { continue };
            if out.iter().any(|e| e.deed == f.deed) {
                continue;
            }
            let site = t.sites.iter().find(|s| Some(s.id) == f.site.as_deref());
            out.push(ExportError {
                code: "M0007".into(),
                deed: f.deed.clone(),
                message: format!("this {op} of `{kind}` is never reached"),
                span: site.map(|s| src.at(s.file, s.line, None)).or_else(|| src.span(t.file, &f.at)),
                label: if t.truncated { "the trace ran out of budget before a path reached this write".into() } else { "no explored path reaches this write".into() },
            });
        }
    }
    out
}

/// The deeds that write a kind of an outside store whose `#[check]` reads other records than the
/// one written (`M0010`): the store's keeper tests a check only on the record about to land
/// (`mithaq_runtime::cx::outside_check`), so that check is not kept. One error per deed, at its
/// first such write.
pub fn unkept_checks(constraints: &[mithaq::inspect::Constraint], traces: &[DeedTrace], ix: &Index, src: &mut Sources) -> Vec<ExportError> {
    let mut out: Vec<ExportError> = Vec::new();
    for g in constraints {
        let Some(keeper) = crate::checks::outside_keeper(g.on.name) else { continue };
        let (depth, alts) = mithaq::inspect::trace_constraint(g);
        if crate::checks::record_local(&alts, depth) {
            continue;
        }
        for f in ix.of(g.on.name) {
            let Some(t) = traces.iter().find(|t| t.name == f.deed) else { continue };
            if out.iter().any(|e| e.deed == f.deed) {
                continue;
            }
            out.push(ExportError {
                code: "M0010".into(),
                deed: f.deed.clone(),
                message: format!("the keeper of `{}` cannot check `{}` when the record is written", g.on.arena, g.name),
                span: src.span(t.file, &f.at).or_else(|| deed_at(t, src)),
                label: format!("this write of `{}` lands in the outside store `{}` (keeper `{keeper}`), which tests a check only on the record it writes; `{}` ({}) reads other records", g.on.name, g.on.arena, g.name, g.at),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recorded_position_is_read_in_each_of_its_forms() {
        assert_eq!(parse_at("lib.rs:191"), Some(("lib.rs".into(), 191, None)));
        assert_eq!(parse_at("deeds/booking.rs:205:15"), Some(("deeds/booking.rs".into(), 205, Some(15))));
        // a selection's site: where it was made, whatever narrowed it later
        assert_eq!(parse_at("lib.rs:193+lib.rs:200"), Some(("lib.rs".into(), 193, None)));
        assert_eq!(parse_at("lib.rs:193#all"), Some(("lib.rs".into(), 193, None)));
        assert_eq!(parse_at(""), None);
        assert_eq!(parse_at("lib.rs"), None);
        assert_eq!(parse_at("lib.rs:0"), None);
        assert_eq!(in_crate_of("bench/app/src/lib.rs", "deeds/a.rs"), "bench/app/src/deeds/a.rs");
        assert_eq!(in_crate_of("lib.rs", "a.rs"), "a.rs");
    }

    #[test]
    fn a_span_carries_its_line_and_the_column_of_its_first_token() {
        let dir = std::env::temp_dir().join(format!("mithaq-spans-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("app/src")).unwrap();
        std::fs::write(dir.join("app/src/lib.rs"), "fn a() {\n    #[deed(name = pay)]\n        world.write(x);\n}\n").unwrap();
        let mut src = Sources::under(&dir);
        let s = src.span("app/src/lib.rs", "lib.rs:3").unwrap();
        assert_eq!((s.file.as_str(), s.line, s.col, s.text.as_str()), ("app/src/lib.rs", 3, 9, "        world.write(x);"));
        // a write records its column
        assert_eq!(src.span("app/src/lib.rs", "lib.rs:3:15").unwrap().col, 15);
        assert_eq!(src.find("app/src/lib.rs", |l| l.contains("name = pay)")).map(|s| s.line), Some(2));
        // a file that is not there: the position without its line
        let gone = src.span("app/src/lib.rs", "other.rs:7").unwrap();
        assert_eq!((gone.file.as_str(), gone.line, gone.col, gone.text.as_str()), ("app/src/other.rs", 7, 1, ""));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_question_names_the_records_and_selections_it_reads() {
        let key = vec![("id".into(), Expr::Input("room".into()))];
        let atom = Atom::Cmp {
            l: Expr::Field { src: Src::Rec { kind: "Room".into(), key: key.clone() }, field: "open".into(), val: None },
            op: mithaq::inspect::CmpOp::Eq,
            r: Expr::Agg {
                sel: Box::new(SelRef { kind: "Booking".into(), depth: 1, site: "lib.rs:193".into(), pred: vec![], order: vec![], limit: None, within: None, lock_by: vec![] }),
                op: mithaq::inspect::AggOp::Count,
                field: None,
                val: None,
            },
        };
        let mut m = Mentions::default();
        mentions_atom(&atom, &mut m);
        assert!(m.keyed.contains(&("Room".into(), key_identity(&key), Some("open".into()))), "{:?}", m.keyed);
        assert_eq!(m.selected, [("Booking".to_string(), "lib.rs:193".to_string())]);
    }

    #[test]
    fn a_source_map_is_read_back_as_written() {
        let span = Some(Span { file: "app/src/lib.rs".into(), line: 3, col: 9, text: "        world.write(x);".into() });
        let mut map = SourceMap::new();
        map.designs.insert("whole".into(), vec![DeedSpans { name: "pay".into(), at: span.clone(), reads: vec![Item { kind: "Wallet".into(), what: "read by key".into(), fields: vec!["balance".into()], derived: false, idle: false, on: String::new(), span: span.clone() }], locks: vec![Item { kind: "Wallet".into(), what: "lock".into(), derived: true, ..Default::default() }], ..Default::default() }]);
        map.deeds.insert("pay".into(), DeedPaths { at: None, writes: vec![], paths: vec![PathSpans { outcome: "commits".into(), steps: vec![Step { op: "write".into(), text: "set Wallet {balance}".into(), span: span.clone() }] }], more: 2 });
        map.errors.push(ExportError { code: "M0008".into(), deed: "close".into(), message: "`close` has no path that commits".into(), span, label: "1 path(s) traced".into() });
        assert_eq!(SourceMap::from_json(&map.to_json()).unwrap(), map);
        // an older or a hand-written file with less in it still reads
        assert_eq!(SourceMap::from_json("{\"version\":1,\"designs\":{},\"deeds\":{}}").unwrap(), SourceMap::new());
    }
}
