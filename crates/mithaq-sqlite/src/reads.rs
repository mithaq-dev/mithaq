//! The records a request reads, fetched from SQLite as it asks for them: a key by its key, a
//! selection by the equalities its predicate pins, a write's record by its key. The in-memory
//! runner then decides over these records alone.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use mithaq::inspect::{kind_info, key_text, Atom, CmpOp, Expr, Miss, SelRef, Src, Value, Write, UNIQUE_KEY};
use mithaq::{AppSchema, KindSchema};
use mithaq_planner::Index;
use mithaq_runtime::{key_of, Memory};
use rusqlite::{params_from_iter, Connection};

use crate::{of_sql, quote, to_sql};

/// The records read so far in one transaction.
pub(crate) struct Cache<'a> {
    c: &'a Connection,
    schema: &'a AppSchema,
    pub mem: Memory,
    /// Each record held, by kind and key.
    rows: HashSet<(String, String)>,
    /// Each statement sent (its text and values): one never sent twice.
    asked: HashSet<String>,
    /// The kinds read whole.
    whole: HashSet<String>,
    /// Each statement sent, with the rows it returned.
    pub log: Vec<String>,
}

impl<'a> Cache<'a> {
    pub fn new(c: &'a Connection, schema: &'a AppSchema) -> Self {
        Self { c, schema, mem: Memory::default(), rows: HashSet::new(), asked: HashSet::new(), whole: HashSet::new(), log: Vec::new() }
    }

    fn table(&self, kind: &str) -> Option<&'static KindSchema> {
        self.schema.kinds.iter().copied().find(|k| k.name == kind)
    }

    /// Sends `SELECT .. FROM kind's table [WHERE cond]` once; keeps the rows not held yet. `true`
    /// when it was sent now.
    fn fetch_where(&mut self, kind: &str, cond: Option<&str>, vals: Vec<Value>) -> rusqlite::Result<bool> {
        let (Some(k), Some(info)) = (self.table(kind), kind_info(kind)) else { return Ok(false) };
        if self.whole.contains(kind) {
            return Ok(false);
        }
        let cols: Vec<String> = info.fields.iter().map(|(f, _)| quote(f)).collect();
        let mut sql = format!("SELECT {} FROM {}", cols.join(", "), quote(k.stored_as));
        if let Some(c) = cond {
            sql += &format!(" WHERE {c}");
        }
        if !self.asked.insert(format!("{sql} {vals:?}")) {
            return Ok(false);
        }
        let params = vals.iter().map(to_sql).collect::<rusqlite::Result<Vec<_>>>()?;
        let mut st = self.c.prepare_cached(&sql)?;
        let mut q = st.query(params_from_iter(params))?;
        let mut n = 0;
        while let Some(row) = q.next()? {
            n += 1;
            let mut r = HashMap::new();
            for (i, (f, ty)) in info.fields.iter().enumerate() {
                r.insert(f.to_string(), of_sql(row.get(i)?, *ty));
            }
            let r = Rc::new(r);
            if self.rows.insert((kind.to_string(), key_text(&key_of(kind, &r)))) {
                self.mem.put(kind, r);
            }
        }
        self.log.push(format!("{sql} {vals:?} -> {n} rows"));
        if cond.is_none() {
            self.whole.insert(kind.to_string());
        }
        Ok(true)
    }

    /// Every record of `kind`.
    pub fn whole(&mut self, kind: &str) -> rusqlite::Result<bool> {
        self.fetch_where(kind, None, vec![])
    }

    /// The records of `kind` whose `fields` hold these values (`IS`: a NULL matches a NULL).
    fn by_fields(&mut self, kind: &str, fields: &[(String, Value)]) -> rusqlite::Result<bool> {
        if fields.is_empty() {
            return self.fetch_where(kind, None, vec![]);
        }
        let cond = fields.iter().map(|(f, _)| format!("{} IS ?", quote(f))).collect::<Vec<_>>().join(" AND ");
        self.fetch_where(kind, Some(&cond), fields.iter().map(|(_, v)| v.clone()).collect())
    }

    /// The record of `kind` under this key, by expressions: every kind's record where a part is
    /// not a value yet.
    fn by_key_exprs(&mut self, kind: &str, key: &[(String, Expr)]) -> rusqlite::Result<bool> {
        match key.iter().map(|(f, e)| e.val().map(|v| (f.clone(), v))).collect::<Option<Vec<_>>>() {
            Some(k) => self.by_fields(kind, &k),
            None => self.fetch_where(kind, None, vec![]),
        }
    }

    /// The records a selection may hold: those its predicate's equalities pin (every record of
    /// the kind where an alternative pins none), and every record of each kind a predicate follows
    /// into (`world.follow(..)`, a nested selection).
    // ponytail: a followed kind is read whole; read the followed records by the selected ones'
    // fields when such a filter meets a large kind.
    pub fn sel(&mut self, sel: &SelRef) -> rusqlite::Result<bool> {
        let mut sent = false;
        if let Some(w) = &sel.within {
            sent |= self.sel(w)?;
        } else {
            sent |= match pinned(sel) {
                Some((cond, vals)) => self.fetch_where(&sel.kind, Some(&cond), vals)?,
                None => self.fetch_where(&sel.kind, None, vec![])?,
            };
        }
        let mut kinds = Vec::new();
        for l in sel.all_lits() {
            kinds_in_atom(&l.atom, &mut kinds);
        }
        for k in kinds {
            sent |= self.fetch_where(&k, None, vec![])?;
        }
        Ok(sent)
    }

    /// What a run missed.
    pub fn miss(&mut self, m: &Miss) -> rusqlite::Result<bool> {
        match m {
            Miss::Rec { kind, key } => self.by_fields(kind, key),
            Miss::Sel { sel } | Miss::SelDerived { sel } => self.sel(sel),
            Miss::Derived { kind, key, via } => match via {
                Some(v) => self.sel(v),
                None => self.by_key_exprs(kind, key),
            },
        }
    }

    /// The records a write lands on: its key's record, the records its unique key or its pool
    /// names, a deleted selection's.
    pub fn write(&mut self, w: &Write, ix: &Index) -> rusqlite::Result<bool> {
        match w {
            Write::Insert { kind, fields, same, on } => {
                let key: Vec<(String, Expr)> = kind_info(kind).map(|i| i.key.iter().map(|k| (k.to_string(), fields.iter().find(|(f, _)| f == k).map(|(_, e)| e.clone()).unwrap_or(Expr::Lit(Value::Null)))).collect()).unwrap_or_default();
                let mut sent = self.by_key_exprs(kind, &key)?;
                if *same && !on.is_empty() {
                    let on = if on.iter().any(|f| f == UNIQUE_KEY) { ix.unique_key(kind).unwrap_or_default() } else { on.clone() };
                    let vals: Option<Vec<(String, Value)>> = on.iter().map(|f| fields.iter().find(|(g, _)| g == f).and_then(|(_, e)| e.val()).map(|v| (f.clone(), v))).collect();
                    sent |= match vals {
                        Some(v) if !v.is_empty() => self.by_fields(kind, &v)?,
                        _ => self.fetch_where(kind, None, vec![])?,
                    };
                }
                Ok(sent)
            }
            Write::Set { kind, key, .. } | Write::Delete { kind, key, .. } => self.by_key_exprs(kind, key),
            Write::DeleteWhere { sel } => self.sel(sel),
            Write::Take { kind, among, .. } => self.by_key_exprs(kind, among),
            _ => Ok(false),
        }
    }
}

/// `(a IS ? AND b IS ?) OR (..)`: each alternative's equalities of a field of the selected record
/// to a value. `None` where an alternative pins no field (every record may be selected).
fn pinned(sel: &SelRef) -> Option<(String, Vec<Value>)> {
    let d = sel.depth;
    let mut alts = Vec::new();
    let mut vals = Vec::new();
    for alt in &sel.pred {
        let mut conj = Vec::new();
        for l in alt {
            let Atom::Cmp { l: a, op: CmpOp::Eq, r: b } = &l.atom else { continue };
            if l.answer != 0 {
                continue;
            }
            for (x, y) in [(a, b), (b, a)] {
                if let Expr::Field { src: Src::Elem { depth, .. }, field, .. } = x {
                    if *depth == d && !y.mentions_elem(d) {
                        if let Some(v) = y.val().filter(|v| !matches!(v, Value::List(_))) {
                            conj.push(format!("{} IS ?", quote(field)));
                            vals.push(v);
                            break;
                        }
                    }
                }
            }
        }
        if conj.is_empty() {
            return None;
        }
        alts.push(format!("({})", conj.join(" AND ")));
    }
    (!alts.is_empty()).then(|| (alts.join(" OR "), vals))
}

/// The kinds an atom reads besides its selection's records: a followed record's, a nested
/// selection's, an aggregate's.
fn kinds_in_atom(a: &Atom, out: &mut Vec<String>) {
    match a {
        Atom::NonEmpty(s) => kinds_in_sel(s, out),
        Atom::Exists { kind, key } => {
            out.push(kind.clone());
            key.iter().for_each(|(_, e)| kinds_in_expr(e, out));
        }
        _ => a.exprs().into_iter().for_each(|e| kinds_in_expr(e, out)),
    }
}

fn kinds_in_sel(s: &SelRef, out: &mut Vec<String>) {
    out.push(s.kind.clone());
    s.all_lits().iter().for_each(|l| kinds_in_atom(&l.atom, out));
    if let Some(w) = &s.within {
        kinds_in_sel(w, out);
    }
}

fn kinds_in_expr(e: &Expr, out: &mut Vec<String>) {
    match e {
        Expr::Field { src, val: None, .. } => match src {
            Src::Rec { kind, key } => {
                out.push(kind.clone());
                key.iter().for_each(|(_, e)| kinds_in_expr(e, out));
            }
            Src::Aggregate { sel, .. } => kinds_in_sel(sel, out),
            Src::Elem { .. } => {}
        },
        Expr::Agg { sel, val: None, .. } => kinds_in_sel(sel, out),
        Expr::Bin { l, r, .. } => {
            kinds_in_expr(l, out);
            kinds_in_expr(r, out);
        }
        Expr::Call { args, val: None, .. } => args.iter().for_each(|a| kinds_in_expr(a, out)),
        Expr::If { test, then, els } => {
            kinds_in_atom(test, out);
            kinds_in_expr(then, out);
            kinds_in_expr(els, out);
        }
        _ => {}
    }
}
