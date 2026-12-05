use super::*;
// ---------------------------------------------------------------- tracing and running

/// A deed's trace.
#[allow(missing_docs)]
pub struct DeedTrace {
    pub name: &'static str,
    pub decides_in: &'static str,
    pub tracing: Tracing,
    pub paths: Vec<PathModel>,
    pub truncated: bool,
    pub sites: Vec<&'static Site>,
    pub reached: std::collections::HashSet<String>,
    pub entered: std::collections::HashSet<String>,
    pub unindexed: Vec<(String, String)>,
    pub variants: &'static [&'static str],
    pub file: &'static str,
    pub line: u32,
    pub millis: u128,
    /// The deed's accepted gaps.
    pub anomalies: &'static [ToleratedAnomaly],
    /// The defects it names: where, and why (a fault at request time, never a path).
    pub defects: Vec<(String, String)>,
    /// Stand-in records the trace cannot tell apart (`trace::binder`): none expected.
    pub binding: Vec<String>,
    /// The request's values by name, and their types (the read plan's parameters).
    pub inputs: Vec<(&'static str, Ty)>,
    /// Its preconditions' mark policies.
    pub policies: Vec<MarkPolicy>,
    /// Its few-valued request values' values, by the names their stand-ins
    /// have: an enum input is one of its type's variants, an optional one's null too. Empty for a
    /// request of no few-valued value.
    pub domains: Vec<(&'static str, Vec<Value>)>,
    /// The selections it reads as its own writes leave them (`Sel::as_written`), by
    /// site.
    pub written_sels: Vec<String>,
    /// Each fold by name, with how its parts were read while tracing: `true` where every
    /// part folds a selection read `as_written`, `false` where none does (a fold mixing them, or a
    /// name folded both ways, is `None`: the export refuses it).
    pub written_folds: Vec<(String, Option<bool>)>,
    /// `Deed::IDEMPOTENCY_KEY`.
    pub idempotency_key: bool,
    /// `Deed::ISOLATION`.
    pub isolation: Isolation,
}

/// The call field carrying the client's idempotency key: no request struct field, a call field the
/// runtime fills; the export's `Deed.key` names it.
pub const IDEMPOTENCY_KEY_FIELD: &str = "idempotency_key";

/// The kind keyed requests' answers are stored in, and how long a key lives.
pub const ANSWERS_KIND: &str = "IdempotencyKey";
#[allow(missing_docs)]
pub const ANSWERS_LIFETIME_SECONDS: i64 = 86_400;

fn outcome<A, R: Rejection>(r: Run<Result<A, R>>) -> PathModel {
    PathModel {
        tape: r.tape,
        reads: r.reads,
        asked: r.asked,
        answered: r.answered,
        locks: r.locks,
        outcome: match r.out {
            Ok(Ok(_)) => Outcome::Done { writes: r.writes },
            Ok(Err(e)) => Outcome::Refused { code: e.code().into() },
            Err(message) => Outcome::Broken { message },
        },
    }
}

#[allow(missing_docs)]
pub fn trace<D: Deed>() -> DeedTrace {
    trace_as::<D>(D::TRACING, MAX_RUNS)
}

/// Every path, up to `budget` (for the index: a write's values on every path, not a sample).
pub fn trace_paths<D: Deed>(budget: usize) -> DeedTrace {
    trace_as::<D>(Tracing::Paths, budget)
}

fn trace_as<D: Deed>(tracing: Tracing, budget: usize) -> DeedTrace {
    set_mode(Mode::Trace);
    TRACING.with(|t| t.set(tracing));
    reset_trace_state();
    let mut sites = D::sites();
    let ids: Vec<String> = sites.iter().map(|s| s.id.to_string()).collect();
    // Aim at every site and every rejection (a dead variant spends the budget: then it is reported).
    // A `#[deed_fn]` part's sites count once the part is entered (`crate::trace::discover`).
    let all_reached = move |runs: &[Run<Result<D::Answer, D::Rejection>>]| {
        let r = reached();
        let codes: std::collections::HashSet<&str> = runs.iter().filter_map(|x| x.out.as_ref().ok()?.as_ref().err().map(|e| e.code())).collect();
        ids.iter().all(|i| r.contains(i))
            && crate::trace::discovered().iter().all(|s| r.contains(s.id))
            && D::Rejection::VARIANTS.iter().all(|v| codes.contains(v))
    };
    let start = std::time::Instant::now();
    let ex = explore(tracing, budget, &all_reached, || {
        let req = D::Req::stand_in();
        D::decide_req(&req)
    });
    let paths = ex.runs.into_iter().map(outcome).collect();
    for s in crate::trace::discovered() {
        if !sites.iter().any(|x| x.id == s.id) {
            sites.push(s);
        }
    }
    sites.sort_by_key(|s| s.id);
    DeedTrace {
        name: D::NAME,
        decides_in: D::In::NAME,
        tracing,
        paths,
        truncated: ex.truncated,
        sites,
        reached: reached(),
        entered: entered(),
        unindexed: unindexed(),
        variants: D::Rejection::VARIANTS,
        file: D::FILE,
        line: D::LINE,
        millis: start.elapsed().as_millis(),
        anomalies: crate::snapshot::with_declared(D::NAME, D::all_anomalies(), crate::snapshot::take()),
        defects: crate::trace::defects(),
        binding: crate::trace::binding(),
        inputs: <D::Req as Request>::input_tys(),
        policies: D::all_policies(),
        domains: <D::Req as Request>::domains(),
        written_sels: crate::trace::written_sels(),
        written_folds: crate::trace::written_folds(),
        idempotency_key: D::IDEMPOTENCY_KEY,
        isolation: D::ISOLATION,
    }
}

/// Every path of a deed, counted, up to `budget`.
pub fn count<D: Deed>(budget: usize) -> (Vec<Vec<(usize, String)>>, bool) {
    set_mode(Mode::Trace);
    TRACING.with(|t| t.set(Tracing::Paths));
    reset_trace_state();
    count_paths(budget, || {
        let req = D::Req::stand_in();
        let _ = D::decide_req(&req);
    })
}

/// The alternatives under which a guarantee holds of a stand-in record (depth 900).
pub fn trace_constraint(g: &Constraint) -> (u32, Vec<Vec<Lit>>) {
    set_mode(Mode::Trace);
    let depth = 900;
    let ex = with_depth(depth, || {
        explore(Tracing::Paths, MAX_RUNS, &|_| true, || (g.test)(RecRef { src: Src::Elem { kind: g.on.name.into(), depth }, vals: None, over: None }, &World::new()))
    });
    let alts = ex.runs.into_iter().filter(|r| r.out == Ok(true)).map(|r| r.asked.into_iter().filter(|a| !a.real).map(|a| Lit { atom: a.atom, answer: a.answer }).collect()).collect();
    (depth, alts)
}

/// Evaluate a guarantee on one record at request time (a keeper's commit check).
pub fn check_constraint(g: &Constraint, rec: RecRef, snap: Snapshot) -> RealRun<Result<bool, ()>> {
    set_mode(Mode::Real);
    SNAP.with(|s| *s.borrow_mut() = snap);
    MISSES.with(|m| m.borrow_mut().clear());
    let r = run_once(|| (g.test)(rec, &World::new()));
    let misses = MISSES.with(|m| std::mem::take(&mut *m.borrow_mut()));
    set_mode(Mode::Trace);
    RealRun { out: r.out.map(Ok), tape: r.tape, asked: r.asked, answered: r.answered, writes: r.writes, locks: r.locks, misses }
}

#[allow(missing_docs)]
pub struct RealRun<T> {
    pub out: Result<T, String>,
    /// The answers in order (an `each` body's apart): the traced path's tape.
    pub tape: Vec<u8>,
    pub asked: Vec<Asked>,
    /// The answer's values only the export states (`trace::Run::answered`)
    pub answered: Vec<Asked>,
    pub writes: Vec<W>,
    pub locks: Vec<LockRef>,
    pub misses: Vec<Miss>,
}

/// The reads every path of the decision would miss over this snapshot: the deed run
/// with each question it cannot answer yet answered each way at least once (`Tracing::Cover`, at
/// most `budget` runs), or, given `replay`, along those planned answers only. What the runs decide
/// is dropped; only their misses are kept. Returns the misses, the planned answers of the runs
/// that found a read no earlier run had (worth replaying for a request like this one), and the
/// number of runs.
pub fn misses_ahead<D: Deed>(req: &D::Req, snap: Snapshot, budget: usize, replay: Option<&[Vec<usize>]>) -> (Vec<Miss>, Vec<Vec<usize>>, usize) {
    set_mode(Mode::Real);
    SNAP.with(|s| *s.borrow_mut() = snap);
    MISSES.with(|m| m.borrow_mut().clear());
    let mut counts: Vec<usize> = Vec::new();
    let run = || {
        PENDING.with(|p| p.borrow_mut().clear());
        let _ = D::decide_req(req);
    };
    let (useful, runs) = match replay {
        Some(plans) => (vec![], crate::trace::replay(plans, run)),
        None => {
            let ex = explore(Tracing::Cover, budget, &|_| true, || {
                run();
                counts.push(MISSES.with(|m| m.borrow().len()));
            });
            let mut useful = Vec::new();
            let mut before = 0;
            for (p, n) in ex.plans.iter().zip(&counts) {
                if *n > before {
                    useful.push(p.clone());
                }
                before = *n;
            }
            (useful, ex.runs.len())
        }
    };
    let misses = MISSES.with(|m| std::mem::take(&mut *m.borrow_mut()));
    set_mode(Mode::Trace);
    (misses, useful, runs)
}

/// Run a deed at request time over a snapshot; `misses` says what it needed and lacked.
pub fn run_real<D: Deed>(req: &D::Req, snap: Snapshot) -> RealRun<Result<D::Answer, D::Rejection>> {
    set_mode(Mode::Real);
    SNAP.with(|s| *s.borrow_mut() = snap);
    MISSES.with(|m| m.borrow_mut().clear());
    PENDING.with(|p| p.borrow_mut().clear());
    let r = run_once(|| D::decide_req(req));
    let misses = MISSES.with(|m| std::mem::take(&mut *m.borrow_mut()));
    set_mode(Mode::Trace);
    RealRun { out: r.out, tape: r.tape, asked: r.asked, answered: r.answered, writes: r.writes, locks: r.locks, misses }
}

/// What the caller of a deed sees. A conflict at the commit is retried inside, never shown.
#[derive(Debug)]
pub enum Answer<A, R> {
    /// Decided and committed: every write of the effect committed.
    Done(A),
    /// Decided and its deciding message committed with the mark; outbox entries remain for their endings.
    Pending(A, Mark),
    /// A precondition refused, or a keeper's clause refused at the commit.
    Refused(R),
    /// A defect or a dependency's failure: nothing of the decision committed.
    Fault(String),
    /// Refused at the boundary: the request is outside its type (why, by name;
    /// `Request::outside_type`). No decision ran.
    OutsideType(String),
}

/// The mark of a pending effect: the record it stands on and the steps still owed.
#[derive(Debug, Clone)]
pub struct Mark {
    /// The mark record's kind name.
    pub kind: String,
    /// Stringified key values identifying the mark record.
    pub key: Vec<String>,
    /// Outbox step names still owed under this mark.
    pub outbox: Vec<String>,
}

/// A deed, for the checker: its name, arena, sites, rejections and how to trace it.
#[allow(missing_docs)]
pub struct DeedEntry {
    pub name: &'static str,
    pub at: (&'static str, u32),
    pub trace: fn() -> DeedTrace,
    pub trace_paths: fn(usize) -> DeedTrace,
    pub count: fn(usize) -> (Vec<Vec<(usize, String)>>, bool),
    pub rejections: &'static [&'static str],
    pub policies: fn() -> Vec<MarkPolicy>,
    pub isolation: Isolation,
}

#[allow(missing_docs)]
impl DeedEntry {
    pub fn of<D: Deed>() -> Self {
        DeedEntry {
            name: D::NAME,
            at: (D::FILE, D::LINE),
            trace: trace::<D>,
            trace_paths: trace_paths::<D>,
            count: count::<D>,
            rejections: D::Rejection::VARIANTS,
            policies: D::all_policies,
            isolation: D::ISOLATION,
        }
    }
}

/// One unsafe isolation mix: a `serializable` deed reads a kind that a non-`serializable`
/// (`planned`) deed writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IsolationViolation {
    /// The deed declared `#[deed(isolation = serializable)]`.
    pub serializable_deed: &'static str,
    /// The kind read by `serializable_deed` and written by `offending_writer`.
    pub kind: String,
    /// The deed writing `kind` without `isolation = serializable`.
    pub offending_writer: &'static str,
}

impl std::fmt::Display for IsolationViolation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "serializable deed `{}` reads `{}`, but writer `{}` runs under `planned` isolation \
             (Postgres SSI only detects anomalies among transactions that all run SERIALIZABLE; \
             mark `{}` with `#[deed(isolation = serializable)]` as well)",
            self.serializable_deed, self.kind, self.offending_writer, self.offending_writer
        )
    }
}

/// Error returned when a catalog mixes `isolation = serializable` deeds with `planned` writers
/// of any kind those deeds read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IsolationError {
    /// All detected unsafe mixes in deterministic order.
    pub violations: Vec<IsolationViolation>,
}

impl std::fmt::Display for IsolationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(f, "unsafe isolation mix in catalog:")?;
        for v in &self.violations {
            writeln!(f, "  - {v}")?;
        }
        Ok(())
    }
}

impl std::error::Error for IsolationError {}

fn collect_expr_read_kinds(e: &Expr, out: &mut std::collections::BTreeSet<String>) {
    match e {
        Expr::Field { src, .. } => match src {
            Src::Rec { kind, key } => {
                out.insert(kind.clone());
                for (_, k) in key {
                    collect_expr_read_kinds(k, out);
                }
            }
            Src::Elem { kind, .. } => {
                out.insert(kind.clone());
            }
            Src::Aggregate { sel, .. } => {
                collect_sel_read_kinds(sel, out);
            }
        },
        Expr::Agg { sel, .. } => collect_sel_read_kinds(sel, out),
        Expr::Bin { l, r, .. } => {
            collect_expr_read_kinds(l, out);
            collect_expr_read_kinds(r, out);
        }
        Expr::Call { args, .. } => {
            for a in args {
                collect_expr_read_kinds(a, out);
            }
        }
        Expr::If { test, then, els } => {
            collect_atom_read_kinds(test, out);
            collect_expr_read_kinds(then, out);
            collect_expr_read_kinds(els, out);
        }
        Expr::Lit(_) | Expr::Input(_) | Expr::Old => {}
    }
}

fn collect_atom_read_kinds(atom: &Atom, out: &mut std::collections::BTreeSet<String>) {
    match atom {
        Atom::Exists { kind, key } => {
            out.insert(kind.clone());
            for (_, k) in key {
                collect_expr_read_kinds(k, out);
            }
        }
        Atom::NonEmpty(sel) => collect_sel_read_kinds(sel, out),
        Atom::Cmp { l, r, .. } => {
            collect_expr_read_kinds(l, out);
            collect_expr_read_kinds(r, out);
        }
        Atom::Null(e) | Atom::Truth(e) | Atom::Variant { e, .. } => collect_expr_read_kinds(e, out),
        Atom::In { e, list } => {
            collect_expr_read_kinds(e, out);
            collect_expr_read_kinds(list, out);
        }
    }
}

fn collect_sel_read_kinds(sel: &SelRef, out: &mut std::collections::BTreeSet<String>) {
    out.insert(sel.kind.clone());
    if let Some(w) = &sel.within {
        collect_sel_read_kinds(w, out);
    }
    for alt in &sel.pred {
        for lit in alt {
            collect_atom_read_kinds(&lit.atom, out);
        }
    }
}

fn collect_write_kinds(ws: &[W], out: &mut std::collections::BTreeSet<String>) {
    for w in ws {
        match &w.write {
            Write::Insert { kind, .. }
            | Write::InsertAll { kind, .. }
            | Write::ReplaceAll { kind, .. }
            | Write::Set { kind, .. }
            | Write::Delete { kind, .. }
            | Write::Message { kind, .. } => {
                out.insert(kind.clone());
            }
            Write::DeleteWhere { sel } => {
                out.insert(sel.kind.clone());
            }
            Write::Take { kind, taken, .. } => {
                out.insert(kind.clone());
                out.insert(taken.clone());
            }
            Write::Each { branches, .. } => {
                for b in branches {
                    collect_write_kinds(&b.writes, out);
                }
            }
        }
    }
}

/// What a crate of deeds declares: its deeds, its constraints, its kinds.
#[allow(missing_docs)]
pub struct Catalog {
    pub deeds: Vec<DeedEntry>,
    pub constraints: Vec<Constraint>,
    pub arena_predicates: Vec<crate::arena_predicate::ArenaPredicate>,
    pub kinds: Vec<&'static KindInfo>,
    pub registry: crate::registry::Registry,
}

#[allow(missing_docs)]
impl Catalog {
    /// Starts building an isolated [`Catalog`] with its own fresh [`Registry`](crate::registry::Registry).
    pub fn builder() -> CatalogBuilder {
        CatalogBuilder::new()
    }

    /// Runs `f` with this catalog's [`Registry`](crate::registry::Registry) installed as the
    /// active thread-local registry.
    pub fn with_registry<R>(&self, f: impl FnOnce() -> R) -> R {
        crate::registry::with_registry(&self.registry, f)
    }

    /// Validates `#[on_mark]` `reject = Code` / `wait = Code` policies on every deed in this
    /// catalog (`answer = Code` names an answer state and is not checked against `Rejection`).
    pub fn validate_deed_policies(&self) {
        for d in &self.deeds {
            for p in (d.policies)() {
                match p.on {
                    OnMark::Refuse(code) if !p.as_answer => {
                        assert!(
                            d.rejections.contains(&code),
                            "catalog!: deed `{}` precondition `{}` has #[on_mark(..., reject = {})], which is not a variant of its Rejection type",
                            d.name,
                            p.precondition,
                            code,
                        );
                    }
                    OnMark::Wait { code, .. } => {
                        assert!(
                            d.rejections.contains(&code),
                            "catalog!: deed `{}` precondition `{}` has #[on_mark(..., wait = {})], which is not a variant of its Rejection type",
                            d.name,
                            p.precondition,
                            code,
                        );
                    }
                    OnMark::Refuse(_) | OnMark::Proceed => {}
                }
            }
        }
    }

    /// Validates that every constraint `code` and every store-assumed schema predicate `code` is
    /// declared by at least one deed's `Rejection`, and every `#[on_mark]` `reject = Code` /
    /// `wait = Code` matches a `Rejection` variant on its own deed (`answer = Code` names an
    /// answer state and is not checked against `Rejection`).
    pub fn validate(&self) {
        for c in &self.constraints {
            assert!(
                self.deeds.iter().any(|d| d.rejections.contains(&c.refuses)),
                "catalog!: constraint `{}` on `{}` names rejection code `{}` which is not declared by any deed in the catalog",
                c.name,
                c.on.name,
                c.refuses,
            );
        }
        for sp in &self.arena_predicates {
            if let Some(code) = sp.code {
                assert!(
                    self.deeds.iter().any(|d| d.rejections.contains(&code)),
                    "catalog!: arena predicate `{}` on `{}` names rejection code `{}` which is not declared by any deed in the catalog",
                    sp.id,
                    sp.arena,
                    code,
                );
            }
        }
        self.validate_deed_policies();
    }

    /// Validates the SSI isolation mix guard: for every deed marked `isolation = serializable`,
    /// every deed in this catalog that writes any kind that deed reads must also be
    /// `isolation = serializable`.
    pub fn check_isolation(&self) -> Result<(), IsolationError> {
        if !self.deeds.iter().any(|d| d.isolation == Isolation::Serializable) {
            return Ok(());
        }
        let traces: Vec<DeedTrace> = self.with_registry(|| {
            self.deeds.iter().map(|d| (d.trace_paths)(20_000)).collect()
        });
        let mut reads_by_serializable: Vec<(&'static str, std::collections::BTreeSet<String>)> = Vec::new();
        let mut writes_by_non_serializable: Vec<(&'static str, std::collections::BTreeSet<String>)> = Vec::new();
        for t in &traces {
            if t.isolation == Isolation::Serializable {
                let mut reads = std::collections::BTreeSet::new();
                for p in &t.paths {
                    for r in &p.reads {
                        match r {
                            ReadRef::Key { kind, key } | ReadRef::Written { kind, key } => {
                                reads.insert(kind.clone());
                                for (_, k) in key {
                                    collect_expr_read_kinds(k, &mut reads);
                                }
                            }
                            ReadRef::Sel(sel) => collect_sel_read_kinds(sel, &mut reads),
                            ReadRef::Elems(kind, _, _) => {
                                reads.insert(kind.clone());
                            }
                            ReadRef::Records(_) | ReadRef::Figure(_, _) => {}
                        }
                    }
                    for a in &p.asked {
                        collect_atom_read_kinds(&a.atom, &mut reads);
                    }
                }
                reads_by_serializable.push((t.name, reads));
            } else {
                let mut writes = std::collections::BTreeSet::new();
                for p in &t.paths {
                    if let Outcome::Done { writes: ws } = &p.outcome {
                        collect_write_kinds(ws, &mut writes);
                    }
                }
                for site in &t.sites {
                    for sw in site.writes {
                        if sw.kind != "?" {
                            writes.insert(sw.kind.to_string());
                        }
                    }
                }
                writes_by_non_serializable.push((t.name, writes));
            }
        }
        let mut violations = Vec::new();
        for (s_deed, read_kinds) in &reads_by_serializable {
            for kind in read_kinds {
                for (w_deed, written_kinds) in &writes_by_non_serializable {
                    if written_kinds.contains(kind) {
                        violations.push(IsolationViolation {
                            serializable_deed: s_deed,
                            kind: kind.clone(),
                            offending_writer: w_deed,
                        });
                    }
                }
            }
        }
        if violations.is_empty() {
            Ok(())
        } else {
            Err(IsolationError { violations })
        }
    }
}

/// Builder for constructing an isolated [`Catalog`] with its own [`Registry`](crate::registry::Registry).
///
/// Every registration method runs inside `with_registry(&self.registry, ...)` so multiple
/// independent catalogs can coexist in the same process without colliding on kind names or
/// metadata.
#[derive(Default)]
pub struct CatalogBuilder {
    registry: crate::registry::Registry,
    deeds: Vec<DeedEntry>,
    constraints: Vec<Constraint>,
    arena_predicates: Vec<crate::arena_predicate::ArenaPredicate>,
    kinds: Vec<&'static KindInfo>,
}

impl CatalogBuilder {
    /// Creates a new [`CatalogBuilder`] backed by a fresh, empty [`Registry`](crate::registry::Registry).
    pub fn new() -> Self {
        Self::default()
    }

    /// Runs `f` with this builder's [`Registry`](crate::registry::Registry) installed as the
    /// active thread-local registry.
    pub fn with_registry<R>(&self, f: impl FnOnce() -> R) -> R {
        crate::registry::with_registry(&self.registry, f)
    }

    /// Registers a [`KindSpec`](crate::schema::KindSpec) into this catalog: its [`KindInfo`],
    /// [`Ids`], schema-level reference policies (`enforced` / `may_be_gone`), and all
    /// `#[check(..)]` record constraints.
    pub fn kind<K: crate::schema::KindSpec>(mut self) -> Self {
        crate::registry::with_registry(&self.registry, || {
            register(K::INFO);
            declare_ids::<K>();
            for policy in K::ref_policies() {
                declare_ref_policy(policy);
            }
        });
        self.kinds.push(K::INFO);
        self.constraints.extend(K::constraints());
        self
    }

    /// Registers an iterator of [`KindInfo`] entries into this catalog's registry.
    pub fn kinds(mut self, kinds: impl IntoIterator<Item = &'static KindInfo>) -> Self {
        crate::registry::with_registry(&self.registry, || {
            for info in kinds {
                register(info);
                self.kinds.push(info);
            }
        });
        self
    }

    /// Marks kind `K` as carrying an outbox mark in this catalog's registry.
    pub fn marked<K: Marked>(self) -> Self {
        crate::registry::with_registry(&self.registry, || {
            marked::<K>();
        });
        self
    }

    /// Registers `K` as a token-relay queue in this catalog's registry.
    pub fn token_queue<K: TokenQueue>(self) -> Self {
        crate::registry::with_registry(&self.registry, || {
            token_queue::<K>();
        });
        self
    }

    /// Registers `K` as a dependent-through kind in this catalog's registry.
    pub fn dependent_through<K: LockedThrough>(self) -> Self {
        crate::registry::with_registry(&self.registry, || {
            dependent_through::<K>();
        });
        self
    }

    /// Registers state machines in this catalog's registry.
    pub fn machines(self, ms: &[crate::machine::Machine]) -> Self {
        crate::registry::with_registry(&self.registry, || {
            crate::machine::declare_machines(ms);
        });
        self
    }

    /// Registers state-machine joints in this catalog's registry.
    pub fn joints(self, js: &[crate::machine::Joint]) -> Self {
        crate::registry::with_registry(&self.registry, || {
            crate::machine::declare_joints(js);
        });
        self
    }

    /// Registers a single [`Deed`] type into this catalog.
    pub fn deed<D: Deed>(mut self) -> Self {
        self.deeds.push(DeedEntry::of::<D>());
        self
    }

    /// Appends [`DeedEntry`] items to this catalog.
    pub fn deeds(mut self, deeds: impl IntoIterator<Item = DeedEntry>) -> Self {
        self.deeds.extend(deeds);
        self
    }

    /// Appends [`Constraint`] items to this catalog.
    pub fn constraints(mut self, constraints: impl IntoIterator<Item = Constraint>) -> Self {
        self.constraints.extend(constraints);
        self
    }

    /// Appends [`ArenaPredicate`](crate::arena_predicate::ArenaPredicate) items to this catalog.
    pub fn arena_predicates(
        mut self,
        preds: impl IntoIterator<Item = crate::arena_predicate::ArenaPredicate>,
    ) -> Self {
        self.arena_predicates.extend(preds);
        self
    }

    /// Validates all constraints, arena predicates, and deed policies, then returns the [`Catalog`].
    pub fn build(self) -> Catalog {
        let cat = Catalog {
            deeds: self.deeds,
            constraints: self.constraints,
            arena_predicates: self.arena_predicates,
            kinds: self.kinds,
            registry: self.registry,
        };
        cat.validate();
        cat
    }

    /// Validates constraints, policies, and the SSI isolation mix guard, returning an error if
    /// any `serializable` deed reads a kind written by a `planned` deed.
    pub fn build_checked(self) -> Result<Catalog, IsolationError> {
        let cat = self.build();
        cat.check_isolation()?;
        Ok(cat)
    }

    /// Validates only deed policies (for partial catalogs) and returns the [`Catalog`].
    pub fn build_partial(self) -> Catalog {
        let cat = Catalog {
            deeds: self.deeds,
            constraints: self.constraints,
            arena_predicates: self.arena_predicates,
            kinds: self.kinds,
            registry: self.registry,
        };
        cat.validate_deed_policies();
        cat
    }
}
