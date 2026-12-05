//! The lock plan's Postgres renderer: every lock `sql::landing` takes. One arm per (target, store
//! form): a planned lock becomes one advisory key of the sorted pass, one part of that pass per
//! record of a selection, or one row lock; then the statements that take them, waiting (a first
//! attempt) or trying (a retry that took them before reading). The renderer decides nothing; the
//! plan (`mithaq_planner::lockplan`) chose every lock and its form.
//!
//! Example: the plan's `Booking` lock of fields `[day, room]`, values `[in:day, in:room]`, mode
//! `Exclusive`, renders as the key `hashtext(concat_ws('|', 'Booking', ('…')::text, ('…')::text))`
//! in the pass's exclusive list; the same lock in mode `Intent` renders in its shared list.

use std::collections::BTreeSet;

use mithaq::inspect::{kind_info, Asked, Atom, Expr, Src, Value, Write, W};
use mithaq_planner::lockplan::{self, Granularity, Label, LockMode, LockPhase, LockTarget, PathIn, PathLockPlan, PlannedLock, RowStrength, StoreForm, StoreView, Term, UnorderedPair};
use mithaq_planner::lockplan::types::Exported;
use mithaq_planner::{Deployment, Index, Keeper, Verdict};

use crate::sql::{self, cmp_col, key_lock, lit, q, ty_of, Ctx, Pg};

/// A landing's locks, each once, in the plan's order (which names no value: a landing's shape
/// does not depend on its values, so the runtime compiles it once per path).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LockSets {
    /// Advisory keys taken exclusively in the sorted pass.
    pub adv: Vec<String>,
    /// Advisory keys taken shared in the sorted pass.
    pub shared: Vec<String>,
    /// Parts of the sorted pass, one key per record (`SELECT <id>, <shared> FROM ..`).
    pub scans: Vec<String>,
    /// Row locks of the row pass: (table, key condition, mode).
    pub rows: Vec<(String, String, String)>,
    /// Row-lock statements over several rows, in key order (after the row pass).
    pub extra: Vec<String>,
    /// The landing's record variables (`r1` = (table, key condition)), to compare keys that name
    /// one.
    pub vars: Vec<(String, String)>,
    /// The records the landing's conditional write holds instead of a row lock (`StoreView::
    /// held_by_write`): (table, key condition).
    pub write_held: Vec<(String, String)>,
}

/// Pushes `x` unless it is there already (the first place stays).
fn once<T: PartialEq>(v: &mut Vec<T>, x: T) {
    if !v.contains(&x) {
        v.push(x);
    }
}

impl LockSets {
    /// Every text with each record variable `rN` written as the record it holds, so two landings
    /// that numbered their variables apart compare equal.
    pub fn normalized(&self) -> LockSets {
        let vars = &self.vars;
        let n = |s: &String| -> String {
            let mut out = s.clone();
            for (i, (t, k)) in vars.iter().enumerate().rev() {
                out = out.replace(&format!("r{}.", i + 1), &format!("r[{t} WHERE {k}]."));
            }
            out
        };
        LockSets {
            adv: self.adv.iter().map(n).collect(),
            shared: self.shared.iter().map(n).collect(),
            scans: self.scans.iter().map(n).collect(),
            rows: self.rows.iter().map(|(t, k, m)| (t.clone(), n(k), m.clone())).collect(),
            extra: self.extra.iter().map(n).collect(),
            vars: vec![],
            write_held: self.write_held.clone(),
        }
    }

    /// The statements of the sorted pass (taken as `take` says) and of the row pass.
    pub fn lines(&self, pg: &Pg, take: Take) -> Vec<String> {
        let (mut lines, _) = lock_pass(&self.adv, &self.shared, &self.scans, take);
        lines.extend(sorted_row_locks(pg, &self.rows));
        lines.extend(self.extra.iter().cloned());
        lines
    }
}

/// How a landing takes its advisory keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Take {
    /// Waiting for each: a first attempt.
    Wait,
    /// Trying each, never waiting: a retry that holds the locks it took before reading (a key it
    /// lacks may sort before one it holds). A key held elsewhere is a failed re-check
    /// (`recheck:lock_order`), and the next attempt takes this landing's keys first, in one pass.
    Try,
}

const MISS: &str = "THEN RAISE EXCEPTION 'recheck:lock_order'; END IF;";

/// One key `x` taken exclusively, or shared: a statement.
pub fn take_key(x: &str, shared: bool, take: Take) -> String {
    let f = if shared { "advisory_xact_lock_shared" } else { "advisory_xact_lock" };
    match take {
        Take::Wait => format!("PERFORM pg_{f}({x});"),
        Take::Try => format!("IF pg_try_{f}({x}) IS FALSE {MISS}"),
    }
}

/// The body of a loop over keys `_k` (and `_s`, shared, where `both`).
fn take_loop(shared: bool, both: bool, take: Take) -> String {
    match (both, take) {
        (true, Take::Wait) => "IF _s THEN PERFORM pg_advisory_xact_lock_shared(_k); ELSE PERFORM pg_advisory_xact_lock(_k); END IF;".into(),
        (true, Take::Try) => format!("IF (CASE WHEN _s THEN pg_try_advisory_xact_lock_shared(_k) ELSE pg_try_advisory_xact_lock(_k) END) IS FALSE {MISS}"),
        (false, t) => take_key("_k", shared, t),
    }
}

/// A loop over the keys `select` names, taken exclusively in their order: `FOR _k IN <select>
/// LOOP .. END LOOP;` (a guarantee's clause keys).
pub fn take_keys_of(select: &str, take: Take) -> String {
    format!("FOR _k IN {select} LOOP {} END LOOP;", take_loop(false, false, take))
}

/// A landing's key locks in one pass: `adv` exclusive, `shared` shared, `scans` per record of a
/// selection (`SELECT <id>, <shared> FROM..`), all in one order of their ids (a lock taken out of
/// that order waits while holding a later one: a deadlock, which Postgres finds after a second); a
/// key taken both ways is taken exclusively first. The lines, and whether they are the one pass
/// (`_k`, `_s` declared).
pub fn lock_pass(adv: &[String], shared: &[String], scans: &[String], take: Take) -> (Vec<String>, bool) {
    // several key locks: taken in the order of their ids (one order for every landing, whatever
    // its values), each once
    let in_order = |locks: &[String], sh: bool| -> Vec<String> {
        match locks {
            [] => vec![],
            [one] => vec![take_key(one, sh, take)],
            many => vec![format!("FOR _k IN SELECT DISTINCT x FROM unnest(ARRAY[{}]) x ORDER BY x LOOP {} END LOOP;", many.join(", "), take_loop(sh, false, take))],
        }
    };
    let one_pass = !scans.is_empty() || (!adv.is_empty() && !shared.is_empty());
    let lines: Vec<String> = if one_pass {
        let mut parts: Vec<String> = Vec::new();
        if !adv.is_empty() {
            parts.push(format!("SELECT unnest(ARRAY[{}]), false", adv.join(", ")));
        }
        if !shared.is_empty() {
            parts.push(format!("SELECT unnest(ARRAY[{}]), true", shared.join(", ")));
        }
        parts.extend(scans.iter().cloned());
        vec![format!("FOR _k, _s IN SELECT DISTINCT x, s FROM ({}) z(x, s) ORDER BY x, s LOOP {} END LOOP;", parts.join(" UNION ALL "), take_loop(false, true, take))]
    } else {
        let mut l = in_order(adv, false);
        l.extend(in_order(shared, true));
        l
    };
    (lines, one_pass)
}

/// A landing's row locks, by table (in the tables' order), each table's rows in one statement
/// locked in key order (`ORDER BY` the key, applied before `FOR ..` locks): two landings over the
/// same rows lock them in one order, whatever order their paths named them in. Rows of one table
/// wanted in different modes are all taken in the strongest (no upgrade later).
pub fn sorted_row_locks(pg: &Pg, row_locks: &[(String, String, String)]) -> Vec<String> {
    let rank = |m: &str| ["SHARE", "NO KEY UPDATE", "UPDATE"].iter().position(|x| *x == m).unwrap_or(2);
    let mut by_table: std::collections::BTreeMap<&str, (Vec<&str>, &str)> = std::collections::BTreeMap::new();
    for (t, k, m) in row_locks {
        let e = by_table.entry(t.as_str()).or_insert((vec![], m));
        e.0.push(k.as_str());
        if rank(m) > rank(e.1) {
            e.1 = m;
        }
    }
    by_table
        .into_iter()
        .map(|(t, (ks, m))| match sql::key_order(pg, t, "") {
            _ if ks.len() == 1 => format!("PERFORM 1 FROM {t} WHERE {} FOR {m};", ks[0]),
            Some(o) => format!("PERFORM 1 FROM {t} WHERE {} ORDER BY {o} FOR {m};", ks.iter().map(|k| format!("({k})")).collect::<Vec<_>>().join(" OR ")),
            None => ks.iter().map(|k| format!("PERFORM 1 FROM {t} WHERE {k} FOR {m};")).collect::<Vec<_>>().join("\n  "),
        })
        .collect()
}

fn strength(s: RowStrength) -> &'static str {
    match s {
        RowStrength::Share => "SHARE",
        RowStrength::NoKeyUpdate => "NO KEY UPDATE",
        RowStrength::Update => "UPDATE",
    }
}

/// The Postgres store's view of a path: its group writes, its verdict refinement, the foreign keys
/// its offer checks, its tables, and the records its conditional writes hold.
pub struct PgStore<'a> {
    pub keeper: &'a Keeper,
    /// The records the landing's conditional write holds: (table, key condition).
    pub held: Vec<(String, String)>,
}

impl<'a> PgStore<'a> {
    pub fn new(keeper: &'a Keeper) -> Self {
        PgStore { keeper, held: Vec::new() }
    }
}

impl StoreView for PgStore<'_> {
    fn is_group(&self, w: &Write) -> bool {
        sql::is_group(w)
    }
    fn refine(&self, ix: &Index, atom: &Atom, v: Verdict) -> Verdict {
        sql::replaced(ix, atom, v)
    }
    fn kept_by_store(&self, a: &Asked, landed: &[&W]) -> bool {
        sql::fk_keeps(&self.keeper.offer.foreign_keys, &a.atom, a.answer, landed).is_some()
    }
    fn has_table(&self, kind: &str) -> bool {
        self.keeper.tables.contains_key(kind)
    }
    fn held_by_write(&self, kind: &str, key: &[(String, Expr)]) -> bool {
        let pg = Pg::new(self.keeper);
        let (t, k) = (pg.table(kind), pg.key_where(kind, key, ""));
        k.is_some_and(|k| self.held.iter().any(|(ht, hk)| *ht == t && *hk == k))
    }
}

/// The keeper's [`StoreView`]: the hook a Postgres deployment's keeper carries
/// ([`mithaq_planner::Keeper::view`]), so the export builds its lock plan as the landing does.
pub fn view(keeper: &Keeper) -> Box<dyn StoreView + '_> {
    Box::new(PgStore::new(keeper))
}

/// One path's plan, built from the same values the landing gets.
pub fn plan_path(ix: &Index, dep: &Deployment, p: &PathIn) -> Result<PathLockPlan, String> {
    let keeper = dep.keeper(p.decides_in).ok_or("no keeper")?;
    lockplan::path_plan(ix, dep, &PgStore::new(keeper), p)
}

/// A key's part: its SQL text, and whether it is a value known not to be `NULL` (a literal).
struct Part {
    sql: String,
    known: bool,
}

/// A join pin's key: none where its value is a stored one that is gone (`NULL`: an absent target
/// names no group).
fn pin_lock(label: &str, vals: &[String]) -> String {
    match vals {
        [v] => format!("CASE WHEN {v} IS NOT NULL THEN {} END", key_lock(label, vals)),
        _ => key_lock(label, vals),
    }
}

/// The label's text: `K`, `K#row`, `K@call(cols)`, `K@f>T.tf`.
fn label_text(kind: &str, l: &Label) -> String {
    match l {
        Label::Kind => kind.to_string(),
        Label::Row => format!("{kind}#row"),
        Label::Call(k) => format!("{kind}@{k}"),
        Label::Join { col, target, target_col } => format!("{kind}@{col}>{target}.{target_col}"),
    }
}

struct Render<'a> {
    pg: &'a Pg<'a>,
    writes: &'a [W],
    landed: &'a [&'a W],
    /// The selections a delete deletes, their keys captured before the locks (`captured`).
    captured: &'a [Captured],
    out: LockSets,
}

/// A selection a delete deletes, its keys captured before the locks: its kind, its table and its
/// predicate over `d`, the key set variable (`_dwN`), the key text (`ROW(d."id")::text`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Captured {
    pub kind: String,
    pub table: String,
    pub pred: String,
    pub var: String,
    pub ktext: String,
}

impl Captured {
    /// `FROM <t> d WHERE <pred>`.
    pub fn from(&self) -> String {
        format!("FROM {} d WHERE {}", self.table, self.pred)
    }
}

impl<'a> Render<'a> {
    /// `FROM <t> d WHERE <pred>`, or the captured keys where a delete captured this selection.
    fn from_d(&self, t: &str, pred: &str) -> String {
        match self.captured.iter().find(|c| c.table == t && c.pred == pred) {
            Some(c) => format!("FROM {t} d WHERE {} = ANY({})", c.ktext, c.var),
            None => format!("FROM {t} d WHERE {pred}"),
        }
    }

    fn val(&self, e: &Expr) -> Result<String, String> {
        self.part(e).map(|p| p.sql)
    }

    /// A known value as a key's part.
    fn part(&self, e: &Expr) -> Result<Part, String> {
        let v = e.val().ok_or_else(|| format!("no value: {e:?}"))?;
        Ok(Part { sql: format!("({})::text", lit(&v)), known: v != Value::Null })
    }

    /// A join pin's value for a record whose join field holds `v`: the target's field as this
    /// landing inserts the target, else as read into the landing's variable, else as stored.
    fn through(&self, target: &str, target_col: &str, e: &Expr) -> Result<Part, String> {
        let v = e.val().ok_or("a join pin's value")?;
        let tkey = kind_info(target).and_then(|i| i.key.first().map(|k| k.to_string())).unwrap_or_else(|| "id".into());
        let tt = self.pg.table(target);
        let inserted = self.landed.iter().find_map(|x| match &x.write {
            Write::Insert { kind: k, fields, .. } if k == target && fields.iter().any(|(f, e)| *f == tkey && e.val().as_ref() == Some(&v)) => fields.iter().find(|(f, _)| f == target_col).and_then(|(_, e)| e.val()),
            // the target as stored: no other write names its field's new value here
            Write::Insert { .. } | Write::Set { .. } | Write::Delete { .. } | Write::DeleteWhere { .. } | Write::InsertAll { .. } | Write::ReplaceAll { .. } | Write::Each { .. } | Write::Message { .. } | Write::Take { .. } => None,
        });
        let key = [(tkey.clone(), Expr::Lit(v.clone()))];
        Ok(match (inserted, self.pg.row_var(target, &key)) {
            (Some(x), _) => Part { sql: format!("({})::text", lit(&x)), known: x != Value::Null },
            (None, Some(r)) => Part { sql: format!("({})::text", cmp_col(ty_of(target, target_col), &format!("{r}.{}", q(target_col)))), known: false },
            (None, None) => Part { sql: format!("(SELECT ({})::text FROM {tt} WHERE {} = {})", cmp_col(ty_of(target, target_col), &q(target_col)), q(&tkey), sql::col_lit(target, &tkey, &v)), known: false },
        })
    }

    /// A call key's text over arguments (`(lower('a'))::text`), computed by Postgres.
    fn call(&self, name: &str, args: Vec<Expr>, ctx: &Ctx) -> Result<String, String> {
        self.pg.expr(&Expr::Call { name: name.into(), args, val: None, f: None }, ctx).map(|s| format!("({s})::text")).ok_or_else(|| format!("no SQL for the call {name}"))
    }

    fn call_of_fields(&self, kind: &str, k: &str, alias: &str) -> Result<String, String> {
        let name = k.split_once('(').map(|(n, _)| n).unwrap_or(k);
        let args = mithaq_planner::expr_key_fields(k).iter().map(|f| Expr::Field { src: Src::Elem { kind: kind.into(), depth: 0 }, field: f.clone(), val: None }).collect();
        self.call(name, args, &Ctx { elems: vec![(0, alias.to_string())], current: true })
    }

    fn term(&self, kind: &str, g: &Granularity, t: &Term) -> Result<Part, String> {
        match (t, g) {
            (Term::Given(e), _) => self.part(e),
            (Term::Through(e), Granularity::Join { target, target_col, .. }) => self.through(target, target_col, e),
            (Term::Through(_), Granularity::Key | Granularity::WholeKind | Granularity::Fields { .. }) => Err(format!("a join value on {kind} under no join grouping")),
            (Term::Call { name, args }, _) => Ok(Part { sql: self.call(name, args.iter().map(|a| a.val().map(Expr::Lit).ok_or("a call's argument")).collect::<Result<_, _>>()?, &Ctx::default())?, known: false }),
        }
    }

    fn key(&self, l: &PlannedLock, label: &Label, parts: &[Part]) -> String {
        let text = label_text(&l.kind, label);
        let vals: Vec<String> = parts.iter().map(|p| p.sql.clone()).collect();
        match label {
            Label::Join { .. } if parts.iter().all(|p| p.known) => key_lock(&text, &vals),
            Label::Join { .. } => pin_lock(&text, &vals),
            Label::Kind | Label::Row | Label::Call(_) => key_lock(&text, &vals),
        }
    }

    fn push_key(&mut self, mode: LockMode, k: String) {
        match mode {
            LockMode::Exclusive => once(&mut self.out.adv, k),
            LockMode::Shared | LockMode::Intent => once(&mut self.out.shared, k),
        }
    }

    fn push_scan(&mut self, mode: LockMode, id: String, from: String) {
        let shared = match mode {
            LockMode::Exclusive => false,
            LockMode::Shared | LockMode::Intent => true,
        };
        once(&mut self.out.scans, format!("SELECT {id}, {shared} {from}"));
    }

    /// The stored group of the record at `key` (none where it is gone), and with `set` the new one.
    fn stored(&mut self, l: &PlannedLock, label: &Label, key: &[(String, Expr)], set: &[(String, Expr)]) -> Result<(), String> {
        let kind = l.kind.as_str();
        let t = self.pg.table(kind);
        let kw = self.pg.key_where(kind, key, "").ok_or("a stored group's key")?;
        let var = self.pg.row_var(kind, key);
        let present = match (&var, kind_info(kind).and_then(|i| i.key.first().copied())) {
            (Some(r), Some(k0)) => format!("{r}.{} IS NOT NULL", q(k0)),
            _ => format!("EXISTS (SELECT 1 FROM {t} WHERE {kw})"),
        };
        let when = |lock: String| format!("CASE WHEN {present} THEN {lock} END");
        let none: Vec<String> = Vec::new();
        match (&l.granularity, label) {
            (g @ (Granularity::Fields { call: None, .. } | Granularity::WholeKind), _) => {
                let cols = match g {
                    Granularity::Fields { cols, .. } => cols,
                    Granularity::WholeKind | Granularity::Key | Granularity::Join { .. } => &none,
                };
                let stored_of = |c: &str| match (key.iter().find(|(f, _)| f == c).and_then(|(_, e)| e.val()), &var) {
                    (Some(v), _) => format!("({})::text", lit(&v)),
                    (None, Some(r)) => format!("({})::text", cmp_col(ty_of(kind, c), &format!("{r}.{}", q(c)))),
                    (None, None) => format!("(SELECT ({})::text FROM {t} WHERE {kw})", cmp_col(ty_of(kind, c), &q(c))),
                };
                let old: Vec<String> = cols.iter().map(|c| stored_of(c)).collect();
                once(&mut self.out.shared, when(key_lock(kind, &old)));
                if !set.is_empty() {
                    let new: Vec<String> = cols.iter().map(|c| match set.iter().find(|(f, _)| f == c) {
                        Some((_, e)) => self.val(e),
                        None => Ok(stored_of(c)),
                    }).collect::<Result<_, _>>()?;
                    once(&mut self.out.shared, when(key_lock(kind, &new)));
                }
            }
            (Granularity::Fields { call: Some(k), .. }, _) => {
                let text = label_text(kind, label);
                let field = |f: &str| Expr::Field { src: Src::Elem { kind: kind.into(), depth: 0 }, field: f.into(), val: None };
                let fs = mithaq_planner::expr_key_fields(k);
                let name = k.split_once('(').map(|(n, _)| n).unwrap_or(k);
                let over = |r: &str| Ctx { elems: vec![(0, r.to_string())], current: true };
                let render = |args: Vec<Expr>| -> Result<String, String> {
                    match &var {
                        Some(r) => self.call(name, args, &over(r)),
                        None => self.call(name, args, &over(&t)).map(|c| format!("(SELECT {c} FROM {t} WHERE {kw})")),
                    }
                };
                let old = render(fs.iter().map(|f| field(f)).collect())?;
                let new = if set.is_empty() { None } else { Some(render(fs.iter().map(|f| set.iter().find(|(c, _)| c == f).and_then(|(_, e)| e.val()).map(Expr::Lit).unwrap_or_else(|| field(f))).collect())?) };
                once(&mut self.out.shared, when(key_lock(&text, &[old])));
                if let Some(new) = new {
                    once(&mut self.out.shared, when(key_lock(&text, &[new])));
                }
            }
            (Granularity::Join { col, target, target_col }, _) => {
                let tkey = kind_info(target).and_then(|i| i.key.first().map(|k| k.to_string())).unwrap_or_else(|| "id".into());
                let v = format!("(SELECT ({})::text FROM {} WHERE {} = (SELECT {} FROM {t} WHERE {kw}))", cmp_col(ty_of(target, target_col), &q(target_col)), self.pg.table(target), q(&tkey), q(col));
                once(&mut self.out.shared, pin_lock(&label_text(kind, label), &[v]));
            }
            (Granularity::Key, _) => return Err(format!("a stored group of {kind} by its key")),
        }
        Ok(())
    }

    /// One planned lock. Every (target, store form) pair the plan builds has its arm.
    fn lock(&mut self, l: &PlannedLock) -> Result<(), String> {
        let kind = l.kind.as_str();
        match (&l.target, &l.store) {
            (LockTarget::Values(ts), StoreForm::Advisory { label }) => {
                let parts: Vec<Part> = ts.iter().map(|t| self.term(kind, &l.granularity, t)).collect::<Result<_, _>>()?;
                let k = self.key(l, label, &parts);
                self.push_key(l.mode, k);
            }
            (LockTarget::Values(_), StoreForm::RowLock { .. }) => return Err(format!("{kind}: a row lock of no record")),
            (LockTarget::Record { key }, StoreForm::Advisory { label }) => {
                let parts: Vec<Part> = key.iter().map(|(_, e)| self.part(e)).collect::<Result<_, _>>()?;
                let k = self.key(l, label, &parts);
                self.push_key(l.mode, k);
            }
            (LockTarget::Record { key }, StoreForm::RowLock { strength: s, .. }) => {
                let k = self.pg.key_where(kind, key, "").ok_or("claim key")?;
                once(&mut self.out.rows, (self.pg.table(kind), k, strength(*s).to_string()));
            }
            (LockTarget::Record { .. }, StoreForm::MemberHolds) => return Err(format!("{kind}: member holds of a record")),
            (LockTarget::Values(_), StoreForm::MemberHolds) => return Err(format!("{kind}: member holds of values")),
            (LockTarget::SelectionKey(sel), StoreForm::Advisory { .. }) => {
                let k = self.pg.sel_key_lock(sel, &Ctx { elems: vec![], current: true }).ok_or_else(|| format!("selection key lock: {} {}", sel.kind, sel.site))?;
                self.push_key(l.mode, k);
            }
            (LockTarget::SelectionKey(sel), StoreForm::MemberHolds) => {
                let alias = format!("h{}", sel.depth);
                let pred = self.pg.pred_in(sel, &alias, &Ctx { elems: vec![], current: true }).ok_or_else(|| format!("selection rows lock: {} {}", sel.kind, sel.site))?;
                let t = self.pg.table(&sel.kind);
                let info = kind_info(&sel.kind).ok_or("a kind with no fields")?;
                match l.phase {
                    LockPhase::Rows => {
                        let o: Vec<String> = info.key.iter().map(|c| format!("{alias}.{}", q(c))).collect();
                        once(&mut self.out.extra, format!("PERFORM 1 FROM {t} {alias} WHERE {pred} ORDER BY {} FOR NO KEY UPDATE;", o.join(", ")));
                    }
                    LockPhase::Sorted => {
                        let vals: Vec<String> = info.key.iter().map(|c| format!("({alias}.{})::text", q(c))).collect();
                        once(&mut self.out.scans, format!("SELECT {}, true FROM {t} {alias} WHERE {pred}", key_lock(&format!("{}#row", sel.kind), &vals)));
                    }
                }
            }
            (LockTarget::SelectionKey(sel), StoreForm::RowLock { .. }) => return Err(format!("{}: a selection key as a row lock", sel.kind)),
            (LockTarget::SelectionRows { sel, .. }, StoreForm::Advisory { label }) => {
                let pred = self.pg.pred(sel, "d").ok_or_else(|| format!("no SQL for the selection of {} at {}", sel.kind, sel.site))?;
                let info = kind_info(&sel.kind).ok_or("a kind with no fields")?;
                let vals: Vec<String> = info.key.iter().map(|c| format!("(d.{})::text", q(c))).collect();
                let from = self.from_d(&self.pg.table(&sel.kind), &pred);
                self.push_scan(l.mode, key_lock(&label_text(&sel.kind, label), &vals), from);
            }
            (LockTarget::SelectionRows { sel, .. }, StoreForm::RowLock { strength: s, .. }) => {
                let pred = self.pg.pred(sel, "d").ok_or_else(|| format!("no SQL for the selection of {} at {}", sel.kind, sel.site))?;
                let t = self.pg.table(&sel.kind);
                let o = sql::key_order(&self.pg, &t, "d").ok_or("a kind with no key order")?;
                let from = self.from_d(&t, &pred);
                once(&mut self.out.extra, format!("PERFORM 1 {from} ORDER BY {o} FOR {};", strength(*s)));
            }
            (LockTarget::SelectionRows { sel, .. }, StoreForm::MemberHolds) => return Err(format!("{}: member holds of a selection's rows", sel.kind)),
            (LockTarget::SelectionGroups { sel, .. }, StoreForm::Advisory { label }) => {
                let pred = self.pg.pred(sel, "d").ok_or_else(|| format!("no SQL for the selection of {} at {}", sel.kind, sel.site))?;
                let t = self.pg.table(kind);
                let from = self.from_d(&t, &pred);
                let id = match &l.granularity {
                    Granularity::Fields { cols, call: None } => key_lock(kind, &cols.iter().map(|c| format!("({})::text", cmp_col(ty_of(kind, c), &format!("d.{}", q(c))))).collect::<Vec<_>>()),
                    Granularity::Fields { call: Some(k), .. } => key_lock(&label_text(kind, label), &[self.call_of_fields(kind, k, "d")?]),
                    Granularity::Join { col, target, target_col } => {
                        let tkey = kind_info(target).and_then(|i| i.key.first().map(|k| k.to_string())).unwrap_or_else(|| "id".into());
                        key_lock(&label_text(kind, label), &[format!("(SELECT ({})::text FROM {} WHERE {} = d.{})", cmp_col(ty_of(target, target_col), &q(target_col)), self.pg.table(target), q(&tkey), q(col))])
                    }
                    Granularity::WholeKind => key_lock(kind, &[]),
                    Granularity::Key => return Err(format!("{kind}: the groups of a selection by key")),
                };
                self.push_scan(l.mode, id, from);
            }
            (LockTarget::SelectionGroups { sel, .. }, StoreForm::RowLock { .. } | StoreForm::MemberHolds) => return Err(format!("{}: a selection's groups as rows", sel.kind)),
            (LockTarget::StoredGroup { write, key, set }, StoreForm::Advisory { label }) => {
                let w = &self.landed_write(write.index)?.write;
                if sql::is_group(w) {
                    self.group_stored(l, label, key)?;
                } else {
                    self.stored(l, label, key, set)?;
                }
            }
            (LockTarget::StoredGroup { .. }, StoreForm::RowLock { .. } | StoreForm::MemberHolds) => return Err(format!("{kind}: a stored group as rows")),
            (LockTarget::PerItem { cols, .. }, StoreForm::Advisory { label }) => self.per_item(l, label, cols)?,
            (LockTarget::PerItem { cols, .. }, StoreForm::RowLock { strength: s, .. }) => {
                let t = self.pg.table(kind);
                let o = sql::key_order(&self.pg, &t, "d").ok_or("a kind with no key order")?;
                let k = self.pg.key_where(kind, cols, "d.").ok_or("a group's key")?;
                once(&mut self.out.extra, format!("PERFORM 1 FROM {t} d WHERE {k} ORDER BY {o} FOR {};", strength(*s)));
            }
            (LockTarget::PerItem { .. }, StoreForm::MemberHolds) => return Err(format!("{kind}: member holds of a group write")),
            (LockTarget::TakeParts { write, vals, .. }, StoreForm::Advisory { label }) => {
                let Write::Take { kind: pool, among, .. } = &self.landed_write(write.index)?.write else { return Err("a take's parts of no take".into()) };
                let pool = pool.as_str();
                let among_pred: Vec<String> = among.iter().map(|(c, e)| e.val().map(|v| format!("d.{} = {}", q(c), sql::col_lit(pool, c, &v))).ok_or("a take's pool")).collect::<Result<_, _>>()?;
                let ids: Vec<String> = vals.iter().map(|(t, part)| match (part, lockplan::synthesize::part_column(t)) {
                    (true, Some(c)) => Ok(format!("({})::text", cmp_col(ty_of(pool, c), &format!("d.{}", q(c))))),
                    (true, None) => Err("a part's column".to_string()),
                    (false, _) => self.term(kind, &l.granularity, t).map(|p| p.sql),
                }).collect::<Result<_, _>>()?;
                let from = format!("FROM {} d WHERE {}", self.pg.table(pool), if among_pred.is_empty() { "true".into() } else { among_pred.join(" AND ") });
                self.push_scan(l.mode, key_lock(&label_text(kind, label), &ids), from);
            }
            (LockTarget::TakeParts { .. }, StoreForm::RowLock { .. } | StoreForm::MemberHolds) => return Err(format!("{kind}: a take's parts as rows")),
        }
        Ok(())
    }

    fn landed_write(&self, index: usize) -> Result<&'a W, String> {
        let w = self.writes.get(index).ok_or_else(|| format!("write {index} not on the path"))?;
        if self.landed.iter().any(|x| std::ptr::eq(*x, w)) {
            Ok(w)
        } else {
            Err(format!("write {index} is not landed"))
        }
    }

    /// The stored group of each record of a group write (one write per record of a loop).
    fn group_stored(&mut self, l: &PlannedLock, label: &Label, key: &[(String, Expr)]) -> Result<(), String> {
        let kind = l.kind.as_str();
        let k = sql::group_key(kind, key, "d.").ok_or("a group's key")?;
        let from = format!("FROM {} d WHERE {k}", self.pg.table(kind));
        let id = match &l.granularity {
            Granularity::Fields { cols, call: None } => key_lock(kind, &cols.iter().map(|c| format!("({})::text", cmp_col(ty_of(kind, c), &format!("d.{}", q(c))))).collect::<Vec<_>>()),
            Granularity::WholeKind => key_lock(kind, &[]),
            Granularity::Join { col, target, target_col } => {
                let v = self.pin_through(target, target_col, &format!("d.{}", q(col)));
                format!("CASE WHEN {v} IS NOT NULL THEN {} END", key_lock(&label_text(kind, label), &[v.clone()]))
            }
            Granularity::Fields { call: Some(_), .. } | Granularity::Key => return Err(format!("{kind}: a group's stored group under {:?}", l.granularity)),
        };
        self.push_scan(l.mode, id, from);
        Ok(())
    }

    /// `(SELECT (<target_col>)::text FROM <target> WHERE <key> = <of>)`.
    fn pin_through(&self, target: &str, target_col: &str, of: &str) -> String {
        let tkey = kind_info(target).and_then(|i| i.key.first().map(|k| k.to_string())).unwrap_or_else(|| "id".into());
        format!("(SELECT ({})::text FROM {} WHERE {} = {of})", cmp_col(ty_of(target, target_col), &q(target_col)), self.pg.table(target), q(&tkey))
    }

    /// One key per record of a group write: its values unnested, one row per record.
    fn per_item(&mut self, l: &PlannedLock, label: &Label, cols: &[(String, Expr)]) -> Result<(), String> {
        let kind = l.kind.as_str();
        let arr = |e: &Expr| sql::wval(e).and_then(|v| sql::lock_arr(&v)).ok_or("a group's lock values");
        match (label, &l.granularity) {
            (Label::Join { .. }, Granularity::Join { target, target_col, .. }) => {
                let [(c, e)] = cols else { return Err("a join pin's group value".into()) };
                let a = sql::arr_lit(kind, c, &sql::wval(e).ok_or("a group's value")?).ok_or("a group's values")?;
                let v = self.pin_through(target, target_col, "u.v");
                self.push_scan(l.mode, format!("CASE WHEN {v} IS NOT NULL THEN {} END", key_lock(&label_text(kind, label), &[v.clone()])), format!("FROM unnest({a}) u(v)"));
            }
            (Label::Row, _) => {
                // in the kind's key order
                let info = kind_info(kind).ok_or("a kind with no fields")?;
                let mut arrs = Vec::new();
                let mut names = Vec::new();
                for (n, k) in info.key.iter().enumerate() {
                    let e = &cols.iter().find(|(f, _)| f == k).ok_or("a group's key")?.1;
                    arrs.push(arr(e)?);
                    names.push(format!("u{n}"));
                }
                let id = key_lock(&label_text(kind, label), &names.iter().map(|n| format!("u.{n}")).collect::<Vec<_>>());
                self.push_scan(l.mode, id, format!("FROM unnest({}) u({})", arrs.join(", "), names.join(", ")));
            }
            (Label::Kind, _) => {
                let arrs: Vec<String> = cols.iter().map(|(_, e)| arr(e)).collect::<Result<_, _>>()?;
                let names: Vec<String> = (0..arrs.len()).map(|n| format!("u{n}")).collect();
                if arrs.is_empty() {
                    self.push_scan(l.mode, key_lock(kind, &[]), "FROM (SELECT 1) u".into());
                } else {
                    self.push_scan(l.mode, key_lock(kind, &names.iter().map(|n| format!("u.{n}")).collect::<Vec<_>>()), format!("FROM unnest({}) u({})", arrs.join(", "), names.join(", ")));
                }
            }
            (Label::Join { .. } | Label::Call(_), _) => return Err(format!("{kind}: a group write under {label:?}")),
        }
        Ok(())
    }
}

/// The selections a path's deletes capture before the locks, numbered as the landing numbers
/// them (`_dw1`, ..).
pub fn captured(pg: &Pg, landed: &[&W]) -> Vec<Captured> {
    let mut dw: Vec<Captured> = Vec::new();
    for w in landed {
        let sel = match &w.write {
            Write::DeleteWhere { sel } => sel,
            Write::Insert { .. } | Write::Set { .. } | Write::Delete { .. } | Write::InsertAll { .. } | Write::ReplaceAll { .. } | Write::Each { .. } | Write::Message { .. } | Write::Take { .. } => continue,
        };
        let (Some(pred), Some(info)) = (pg.pred(sel, "d"), kind_info(&sel.kind)) else { continue };
        let table = pg.table(&sel.kind);
        if dw.iter().any(|x| x.table == table && x.pred == pred) {
            continue;
        }
        let ktext = format!("ROW({})::text", info.key.iter().map(|c| format!("d.{}", q(c))).collect::<Vec<_>>().join(", "));
        let var = format!("_dw{}", dw.len() + 1);
        dw.push(Captured { kind: sel.kind.clone(), table, pred, var, ktext });
    }
    dw
}

/// A path plan's locks, as its landing takes them: rendered with the landing's own `pg` (its
/// record variables), over its landed writes and its captured selections.
pub fn render_landing(pg: &Pg, writes: &[W], landed: &[&W], captured: &[Captured], plan: &PathLockPlan) -> Result<LockSets, String> {
    if !plan.refusals.is_empty() {
        return Err(plan.refusals.join("; "));
    }
    let mut r = Render { pg, writes, landed, captured, out: LockSets::default() };
    for l in &plan.locks {
        r.lock(l)?;
    }
    // a key taken exclusively is not also taken shared (no upgrade)
    let adv = r.out.adv.clone();
    r.out.shared.retain(|k| !adv.contains(k));
    r.out.vars = r.pg.vars.as_ref().map(|v| v.borrow().clone()).unwrap_or_default();
    Ok(r.out)
}

/// A path plan's locks, as a landing over `writes` takes them, with a `pg` of its own (for
/// reports and tests).
pub fn render(ix: &Index, dep: &Deployment, decides_in: &str, writes: &[W], plan: &PathLockPlan) -> Result<LockSets, String> {
    let keeper = dep.keeper(decides_in).ok_or("no keeper")?;
    let pg = Pg { keeper, vars: Some(Default::default()), ix: Some(ix) };
    let landed = lockplan::obligations::landed(dep, decides_in, writes);
    let captured = captured(&pg, &landed);
    render_landing(&pg, writes, &landed, &captured, plan)
}

/// (D1) The pairs of a landing's locks no total order places: its row-lock statements over
/// several rows (each in key order, but run in statement order), and the records its single-record
/// writes lock in statement order where no `K#row` key or planned row lock orders them first. Two
/// landings taking such a pair in opposite orders can deadlock; Postgres detects it (`40P01`) and
/// the landing is retried, taking its locks first.
pub fn unordered_pairs(ix: &Index, dep: &Deployment, decides_in: &str, writes: &[W], plan: &PathLockPlan) -> Vec<UnorderedPair> {
    let mut items: Vec<String> = Vec::new();
    for l in &plan.locks {
        // a statement over several rows, in key order, but after the row pass
        let several = match (&l.store, l.phase) {
            (StoreForm::RowLock { ordered: true, .. } | StoreForm::MemberHolds, LockPhase::Rows) => true,
            (StoreForm::RowLock { ordered: false, .. }, LockPhase::Rows) | (StoreForm::RowLock { .. } | StoreForm::MemberHolds | StoreForm::Advisory { .. }, LockPhase::Sorted) | (StoreForm::Advisory { .. }, LockPhase::Rows) => false,
        };
        if several {
            items.push(format!("rows of {} ({:?})", l.kind, l.origin));
        }
    }
    let row_locked: BTreeSet<&str> = plan.locks.iter().filter(|l| matches!(l.store, StoreForm::RowLock { .. })).map(|l| l.kind.as_str()).collect();
    for w in lockplan::obligations::landed(dep, decides_in, writes) {
        let kind = w.write.kind();
        if ix.row_held.contains(kind) || row_locked.contains(kind) || sql::is_group(&w.write) {
            continue;
        }
        match &w.write {
            Write::Set { .. } | Write::Delete { .. } => items.push(format!("{} {kind} at {}", w.write.op(), w.at)),
            Write::Insert { .. } | Write::DeleteWhere { .. } | Write::InsertAll { .. } | Write::ReplaceAll { .. } | Write::Each { .. } | Write::Message { .. } | Write::Take { .. } => {}
        }
    }
    let mut out = Vec::new();
    for (i, a) in items.iter().enumerate() {
        for b in &items[i + 1..] {
            out.push(UnorderedPair { deed: plan.deed.clone(), path: plan.path, first: a.clone(), second: b.clone(), why: "statement order".into() });
        }
    }
    out
}

/// The kinds of a plan's locks the IR does not claim, with why (for a report).
pub fn store_only(plan: &PathLockPlan) -> Vec<String> {
    plan.locks.iter().filter_map(|l| match &l.exported {
        Exported::StoreOnly(why) => Some(format!("{} {why:?}", l.kind)),
        Exported::Claim => None,
    }).collect()
}
