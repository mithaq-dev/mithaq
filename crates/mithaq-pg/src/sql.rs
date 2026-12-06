//! The Postgres keeper's SQL: fetches for a request's reads, and one landing statement (a `DO`
//! block: one round trip, one transaction) with the claims, the re-checks and locks the verdicts
//! chose, the deciding message's writes, the guarantees' `After` clauses, and the owed steps
//! recorded as owed work. Kinds map to tables by the deployment.

use mithaq_planner::*;
use std::collections::{BTreeMap, BTreeSet};
use mithaq::*; use mithaq::inspect::*;
use mithaq_runtime::landing::{is_each, EACH_LEN};

/// The landing's bells, its function's answer: `[channel, payload,..]`.
pub const BELLS: &str = "_bells";

pub fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

pub(crate) fn q(c: &str) -> String {
    format!("\"{c}\"")
}

pub struct Pg<'a> {
    pub keeper: &'a Keeper,
    /// In a landing: each record read by its key (table, key condition), read once into a `DO`
    /// block variable (`r1`, `r2`,..) instead of re-selected per use. `None` elsewhere (a fetch, a
    /// statement of its own).
    pub vars: Option<std::cell::RefCell<Vec<(String, String)>>>,
    /// The checker's index, where the caller has it: a selection's key lock is then on a stable
    /// join pin when it has no equality field (`Index::lock_fields`), as its writers' are.
    pub ix: Option<&'a Index>,
}

impl<'a> Pg<'a> {
    pub fn new(keeper: &'a Keeper) -> Self {
        Pg { keeper, vars: None, ix: None }
    }

    pub fn with_ix(keeper: &'a Keeper, ix: &'a Index) -> Self {
        Pg { keeper, vars: None, ix: Some(ix) }
    }

    pub fn table(&self, kind: &str) -> String {
        self.keeper.tables.get(kind).map(|t| t.to_string()).unwrap_or_else(|| format!("{}s", kind.to_lowercase()))
    }

    /// The landing's variable holding the record of `kind` under a known key.
    pub(crate) fn row_var(&self, kind: &str, key: &[(String, Expr)]) -> Option<String> {
        let vars = self.vars.as_ref()?;
        let k = self.key_where(kind, key, "")?;
        let t = self.table(kind);
        let mut v = vars.borrow_mut();
        let i = match v.iter().position(|(tt, kk)| *tt == t && *kk == k) {
            Some(i) => i,
            None => {
                v.push((t, k));
                v.len() - 1
            }
        };
        Some(format!("r{}", i + 1))
    }
}

/// Fields the model types as text whose columns are `uuid` (the deployment's knowledge of its
/// schema, set once by it): compared and written as keys.
pub static UUID_COLUMNS: std::sync::OnceLock<Vec<(&'static str, &'static str)>> = std::sync::OnceLock::new();

/// Columns a text value does not assign to (an enum, `jsonb`, `bytea`, an array): the deployment's
/// knowledge of its schema, set once by it. A value written into one, or compared as its key, is
/// cast to the column's type. Answers before the casts `Store::connect` detects.
pub static CAST_COLUMNS: std::sync::OnceLock<Vec<(&'static str, &'static str, &'static str)>> = std::sync::OnceLock::new();

/// The same casts, read from the live schema at `Store::connect` (`crate::schema::record_column_casts`)
/// for every declared table's text-modelled column: `(kind, field, the column's `format_type`)`.
/// Kinds are process-wide, so each connect keeps its own tables' columns and several test databases
/// in one process each get theirs; a kind and field seen twice take the type last detected.
static DETECTED_CASTS: std::sync::RwLock<Vec<(String, String, String)>> = std::sync::RwLock::new(Vec::new());

/// Record the casts a connect detected, replacing what an earlier connect recorded for the same
/// kind and field.
pub fn record_casts(casts: Vec<(String, String, String)>) {
    let mut known = DETECTED_CASTS.write().unwrap_or_else(|e| e.into_inner());
    for (kind, field, ty) in casts {
        match known.iter_mut().find(|(k, f, _)| *k == kind && *f == field) {
            Some(slot) => slot.2 = ty,
            None => known.push((kind, field, ty)),
        }
    }
}

/// The foreign key that keeps "this record exists" (`Atom::Exists`, answered so) where the landing
/// itself inserts a row naming it under that key (a plain insert: one that may do nothing on a
/// conflict, or update instead, is not checked when it does). The named row is then checked by
/// Postgres at the insert and held `FOR KEY SHARE` to the commit; a vanished one fails the landing
/// (`23503`), which retries as a failed re-check does.
pub fn fk_keeps(fks: &[ForeignKey], atom: &Atom, answer: usize, landed: &[&W]) -> Option<String> {
    let Atom::Exists { kind, key } = atom else { return None };
    if answer != 0 {
        return None;
    }
    for w in landed {
        let Write::Insert { kind: c, fields, same: false, .. } = &w.write else { continue };
        for (fk, cols, target, tcols, _) in fks {
            if fk != c || target != kind {
                continue;
            }
            // every field of the record's key is named by the foreign key, with the value read
            let all = key.iter().all(|(kc, ke)| {
                let Some(i) = tcols.iter().position(|t| t == kc) else { return false };
                let v = fields.iter().find(|(f, _)| f == cols[i]).and_then(|(_, e)| wval(e));
                // a group of one-field keys: one of its records names it
                if let (Some(Value::List(items)), 1) = (&v, key.len()) {
                    return ke.val().is_some_and(|k| k != Value::Null && items.contains(&k));
                }
                v.is_some() && v != Some(Value::Null) && v == ke.val()
            });
            if all && !key.is_empty() {
                return Some(format!("{}({}) -> {target}", c, cols.join(", ")));
            }
        }
    }
    None
}

/// The type a value of a field is cast to, where its column takes no text as it is (`date`,
/// `jsonb`, `numeric`, an enum, ..): `CAST_COLUMNS` where the deployment set it, else what
/// `Store::connect` detected from the live schema.
pub(crate) fn cast_of(kind: &str, field: &str) -> Option<String> {
    if let Some(c) = CAST_COLUMNS.get().and_then(|v| v.iter().find(|(k, f, _)| *k == kind && *f == field)).map(|x| x.2) {
        return Some(c.to_string());
    }
    DETECTED_CASTS.read().unwrap_or_else(|e| e.into_inner()).iter().find(|(k, f, _)| k == kind && f == field).map(|(_, _, t)| t.clone())
}

/// The cast of a field value's array, as a group write or a list read writes it (`::date[]`).
/// Nothing where the whole type is already an array (one the caller writes as it is).
pub(crate) fn arr_cast(kind: &str, field: &str) -> String {
    match cast_of(kind, field) {
        Some(t) if !t.ends_with("[]") => format!("::{t}[]"),
        _ => String::new(),
    }
}

/// The cast of an expression's column, where it is a field the model holds as text over a column a
/// text does not assign to (`date`, `jsonb`, ..).
fn cast_of_expr(e: &Expr) -> Option<String> {
    match e {
        Expr::Field { src: Src::Elem { kind, .. } | Src::Rec { kind, .. }, field, .. } => cast_of(kind, field),
        _ => None,
    }
}

/// A record's column as the runtime reads it: a field the model holds as text over a column a text
/// does not assign to reads the column's text (`"on_date"::text`), so the value is the string the
/// model stores; every other column is read in its own type (decoded in its own binary form).
pub fn read_col(kind: &str, field: &str, col: &str) -> String {
    match ty_of(kind, field) {
        Ty::Text if cast_of(kind, field).is_some() => format!("({col})::text"),
        _ => col.to_string(),
    }
}

/// A value as a column of `kind` takes it: typed (`'..'::uuid`, `NULL::timestamptz`), and cast to
/// the column's own type where a text does not assign to it (`'..'::text::jsonb`). Every value a
/// statement holds then has a stated type: the runtime sends each as a typed parameter.
pub fn col_lit(kind: &str, field: &str, v: &Value) -> String {
    let ty = ty_of(kind, field);
    let base = match (v, ty) {
        (Value::Null, _) => typed_cell(ty, v),
        (Value::Bool(_), _) => lit(v),
        (_, Ty::Text | Ty::Raw | Ty::Enum) => format!("{}::text", lit(v)),
        _ => typed_lit(ty, v),
    };
    match cast_of(kind, field) {
        Some(c) if !matches!(v, Value::Bool(_)) => format!("{base}::{c}"),
        _ => base,
    }
}

/// A value's text in an array literal of its field's type (`{..}`), or `None` for a type an array
/// of which is not written so (a duration).
pub fn array_elem(ty: Ty, v: &Value) -> Option<String> {
    Some(match (ty, v) {
        (_, Value::Null) => "NULL".into(),
        (Ty::Instant, Value::Int(us)) => format!("\"{}\"", ts_text(*us)),
        (Ty::Date, Value::Int(us)) => date_lit(*us).trim_end_matches("::date").trim_matches('\'').to_string(),
        (Ty::Duration, _) => return None,
        (_, Value::List(_)) => return None,
        (_, Value::Bool(b)) => b.to_string(),
        (_, other) => array_item(other),
    })
}

/// The SQL type of an array of a field's values.
pub fn array_ty(ty: Ty) -> &'static str {
    match ty {
        Ty::Key => "uuid[]",
        Ty::Instant => "timestamptz[]",
        Ty::Date => "date[]",
        Ty::Int => "int8[]",
        Ty::Bool => "boolean[]",
        _ => "text[]",
    }
}

pub fn ty_of(kind: &str, field: &str) -> Ty {
    if UUID_COLUMNS.get().is_some_and(|u| u.iter().any(|(k, f)| *k == kind && *f == field)) {
        return Ty::Key;
    }
    kind_info(kind).map(|i| i.ty(field)).unwrap_or(Ty::Raw)
}

/// A pick's value as SQL over `alias`, as the kernel's pick and `mithaq::inspect::aggregate_of`:
/// `first_by`/`last_by` ordered by the field, then by the key, smallest first (a text key `COLLATE
/// "C"`, its bytes, as Mithaq compares); `one` the one record's, NULL where the selection holds
/// more than one (`count(*) OVER` counts them before the limit).
fn pick_sql(kind: &str, alias: &str, order: &Option<(String, bool)>, col: &str, t: &str, pred: &str) -> String {
    match order {
        Some((c, d)) => {
            let key: String = kind_info(kind)
                .map(|i| i.key)
                .unwrap_or(&[])
                .iter()
                .map(|k| {
                    let x = format!("{alias}.{}", q(k));
                    match ty_of(kind, k) {
                        Ty::Text | Ty::Raw => format!(", {x} COLLATE \"C\""),
                        Ty::Enum => format!(", ({x})::text COLLATE \"C\""),
                        _ => format!(", {x}"),
                    }
                })
                .collect();
            format!("(SELECT {col} FROM {t} {alias} WHERE {pred} ORDER BY {alias}.{} {}{key} LIMIT 1)", q(c), if *d { "DESC" } else { "ASC" })
        }
        None => format!("(SELECT CASE WHEN count(*) OVER () = 1 THEN {col} END FROM {t} {alias} WHERE {pred} LIMIT 1)"),
    }
}

pub fn typed_lit(ty: Ty, v: &Value) -> String {
    match (ty, v) {
        (_, Value::Null) => "NULL".into(),
        // exact literals: an instant to the microsecond, a day, a duration
        (Ty::Instant, Value::Int(us)) => ts_lit(*us),
        (Ty::Date, Value::Int(us)) => date_lit(*us),
        (Ty::Duration, Value::Int(us)) => format!("(interval '1 microsecond' * {us})"),
        (Ty::Key, Value::Text(t)) => format!("{}::uuid", quote(t)),
        (_, other) => lit(other),
    }
}

/// A literal whose type is stated even when it holds nothing (a `VALUES` list's column takes its
/// type from it).
fn typed_cell(ty: Ty, v: &Value) -> String {
    match (ty, v) {
        (Ty::Key, Value::Null) => "NULL::uuid".into(),
        (Ty::Instant, Value::Null) => "NULL::timestamptz".into(),
        (Ty::Date, Value::Null) => "NULL::date".into(),
        (Ty::Int | Ty::Duration, Value::Null) => "NULL::int8".into(),
        (Ty::Bool, Value::Null) => "NULL::boolean".into(),
        (Ty::Text | Ty::Raw | Ty::Enum, v) => format!("{}::text", lit(v)),
        (Ty::Duration, v) => lit(v),
        (ty, v) => typed_lit(ty, v),
    }
}

/// A record's field as a `VALUES` row compares it (with `typed_cell`).
fn cell_col(ty: Ty, col: &str) -> String {
    match ty {
        Ty::Duration => format!("(extract(epoch from {col}) * 1000000)::int8"),
        Ty::Text | Ty::Raw | Ty::Enum => format!("{col}::text"),
        _ => col.to_string(),
    }
}

fn civil(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

const DAY_US: i64 = 86_400_000_000;

/// An instant as an exact `timestamptz` literal (UTC, to the microsecond).
pub fn ts_lit(us: i64) -> String {
    format!("'{}'::timestamptz", ts_text(us))
}

/// An instant's text: `YYYY-MM-DD HH:MM:SS.ffffff+00`.
pub fn ts_text(us: i64) -> String {
    let (y, m, d) = civil(us.div_euclid(DAY_US));
    let r = us.rem_euclid(DAY_US);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}.{:06}+00", r / 3_600_000_000, r / 60_000_000 % 60, r / 1_000_000 % 60, r % 1_000_000)
}

/// A day (the microseconds of its midnight, UTC) as a `date` literal.
pub fn date_lit(us: i64) -> String {
    let (y, m, d) = civil(us.div_euclid(DAY_US));
    format!("'{y:04}-{m:02}-{d:02}'::date")
}

fn is_time(t: Option<Ty>) -> bool {
    matches!(t, Some(Ty::Instant | Ty::Date | Ty::Duration))
}

/// A field in its own type, as a condition compares it: a key as a `uuid`, an instant as a
/// `timestamptz`, a day as a `date`, a text as it is (so an index on it serves); an enum as its
/// text.
pub fn native_col(ty: Ty, col: &str) -> String {
    match ty {
        Ty::Raw | Ty::Enum => format!("{col}::text"),
        _ => col.to_string(),
    }
}

/// The type of an expression's value where it names one (a field, an aggregate, integer
/// arithmetic). `None`: a literal (it takes the other side's), or arithmetic over instants and
/// durations, which conditions still compare as epoch microseconds.
pub fn ty_of_expr(e: &Expr) -> Option<Ty> {
    match e {
        Expr::Field { src: Src::Elem { kind, .. } | Src::Rec { kind, .. }, field, .. } => Some(ty_of(kind, field)),
        Expr::Field { src: Src::Aggregate { sel, .. }, field, .. } => Some(ty_of(&sel.kind, field)),
        Expr::Agg { op: AggOp::Count, .. } => Some(Ty::Int),
        Expr::Agg { op: AggOp::Sum, field: Some(f), .. } if mithaq::inspect::fig(f).is_some() => Some(Ty::Int),
        Expr::Agg { op: AggOp::Sum | AggOp::Max | AggOp::Min, sel, field: Some(f), .. } => Some(ty_of(&sel.kind, f)),
        Expr::Bin { l, r, .. } => {
            let (a, b) = (ty_of_expr(l), ty_of_expr(r));
            if is_time(a) || is_time(b) {
                None
            } else {
                a.or(b)
            }
        }
        Expr::If { then, els, .. } => ty_of_expr(then).or(ty_of_expr(els)),
        _ => None,
    }
}

/// Can the expression hold nothing? A field declared `Option`, a largest or least of none, a value
/// not known.
fn nullable(e: &Expr) -> bool {
    match e {
        Expr::Lit(v) => *v == Value::Null,
        Expr::Field { src: Src::Elem { kind, .. } | Src::Rec { kind, .. }, field, .. } => kind_info(kind).is_none_or(|i| i.optional.contains(&field.as_str())),
        Expr::Field { src: Src::Aggregate { sel, .. }, field, .. } => kind_info(&sel.kind).is_none_or(|i| i.optional.contains(&field.as_str())),
        Expr::Agg { op: AggOp::Count | AggOp::Sum, .. } => false,
        Expr::Bin { l, r, .. } => nullable(l) || nullable(r),
        Expr::If { then, els, .. } => nullable(then) || nullable(els),
        Expr::Call { val, .. } => val.as_ref().is_none_or(|v| *v == Value::Null),
        _ => true,
    }
}

pub fn lit(v: &Value) -> String {
    match v {
        Value::Null => "NULL".into(),
        Value::Bool(b) => b.to_string(),
        Value::Int(i) => i.to_string(),
        Value::Text(t) => quote(t),
        // a flat list is an array literal ('{a,b}'): it takes the type its place needs (a `uuid[]`
        // column, `= ANY(..)` over text or numbers), and an empty one is `'{}'`, where `ARRAY[..]`
        // is `text[]` (refused by a `uuid[]` column) and `ARRAY[]` has no type at all
        Value::List(items) if items.iter().all(|i| !matches!(i, Value::List(_))) => quote(&format!("{{{}}}", items.iter().map(array_item).collect::<Vec<_>>().join(","))),
        Value::List(items) => format!("ARRAY[{}]", items.iter().map(lit).collect::<Vec<_>>().join(", ")),
    }
}

/// An element of an array literal, as Postgres writes it back (`array_out`): quoted only where it
/// must be, so a column compared as text reads the same.
fn array_item(v: &Value) -> String {
    let t = match v {
        Value::Null => return "NULL".into(),
        Value::Bool(b) => b.to_string(),
        Value::Int(i) => i.to_string(),
        Value::Text(t) => t.clone(),
        Value::List(_) => unreachable!("a flat list"),
    };
    let plain = !t.is_empty() && !t.eq_ignore_ascii_case("null") && !t.chars().any(|c| c.is_whitespace() || matches!(c, '{' | '}' | ',' | '"' | '\\'));
    if plain {
        t
    } else {
        format!("\"{}\"", t.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

/// A field in the form its values compare in.
pub fn cmp_col(ty: Ty, col: &str) -> String {
    match ty {
        Ty::Instant | Ty::Duration => format!("(extract(epoch from {col}) * 1000000)::int8"),
        Ty::Date => format!("(extract(epoch from ({col})::timestamp) * 1000000)::int8"),
        Ty::Int | Ty::Bool => col.to_string(),
        _ => format!("{col}::text"),
    }
}

#[derive(Clone, Default)]
pub struct Ctx {
    pub elems: Vec<(u32, String)>,
    pub current: bool,
}

impl Ctx {
    pub(crate) fn with(&self, depth: u32, alias: &str) -> Ctx {
        let mut c = self.clone();
        c.elems.push((depth, alias.to_string()));
        c
    }
}

impl Pg<'_> {
    pub fn key_where(&self, kind: &str, key: &[(String, Expr)], alias: &str) -> Option<String> {
        // a group's keys: every record of the group
        if key.iter().any(|(_, e)| is_each(e)) {
            return group_key(kind, key, alias);
        }
        let parts: Option<Vec<String>> = key.iter().map(|(c, e)| e.val().map(|v| format!("{alias}{} = {}", q(c), col_lit(kind, c, &v)))).collect();
        Some(parts?.join(" AND "))
    }

    pub fn key_match(&self, kind: &str, key: &[(String, Expr)], ctx: &Ctx) -> Option<String> {
        let parts: Option<Vec<String>> = key
            .iter()
            .map(|(c, e)| match e.val() {
                Some(v) => Some(format!("{} = {}", q(c), col_lit(kind, c, &v))),
                // compared in the field's own type
                None => {
                    let ty = ty_of(kind, c);
                    match self.nexpr(e, Some(ty), ctx) {
                        Some(n) => Some(format!("{} = {n}", native_col(ty, &q(c)))),
                        None => Some(format!("{} = {}", cmp_col(ty, &q(c)), self.expr(e, ctx)?)),
                    }
                }
            })
            .collect();
        Some(parts?.join(" AND "))
    }

    pub fn expr(&self, e: &Expr, ctx: &Ctx) -> Option<String> {
        match e {
            Expr::Lit(v) => Some(lit(v)),
            Expr::Input(_) | Expr::Old => None,
            Expr::Field { src, field, val } => match src {
                Src::Elem { depth, kind } => match ctx.elems.iter().rev().find(|(d, _)| d == depth) {
                    Some((_, alias)) => Some(cmp_col(ty_of(kind, field), &format!("{alias}.{}", q(field)))),
                    None => val.as_ref().map(lit),
                },
                Src::Rec { kind, key } => {
                    if !self.keeper.tables.contains_key(kind.as_str()) {
                        return val.as_ref().map(lit);
                    }
                    if !ctx.current {
                        if let Some(v) = val {
                            return Some(lit(v));
                        }
                    }
                    // a key field of a record read by a known key is that key's value; another
                    // field, the landing's variable holding the record (read once)
                    if let Some(v) = key.iter().find(|(c, _)| c == field).and_then(|(_, k)| k.val()) {
                        return Some(lit(&v));
                    }
                    if let Some(r) = self.row_var(kind, key) {
                        return Some(cmp_col(ty_of(kind, field), &format!("{r}.{}", q(field))));
                    }
                    Some(format!("(SELECT {} FROM {} WHERE {})", cmp_col(ty_of(kind, field), &q(field)), self.table(kind), self.key_match(kind, key, ctx)?))
                }
                Src::Aggregate { sel, order } => {
                    if !ctx.current {
                        if let Some(v) = val {
                            return Some(lit(v));
                        }
                    }
                    let alias = format!("p{}", sel.depth);
                    // over the selection's records: its own limit too (`records_of`)
                    let (t, pred) = self.records_of(sel, &alias, ctx)?;
                    Some(pick_sql(&sel.kind, &alias, order, &cmp_col(ty_of(&sel.kind, field), &format!("{alias}.{}", q(field))), &t, &pred))
                }
            },
            Expr::Agg { sel, op, field, val } => {
                if !ctx.current {
                    if let Some(v) = val {
                        return Some(lit(v));
                    }
                }
                let alias = format!("a{}", sel.depth);
                // a figure over an expression
                if let Some(n) = field.as_deref().filter(|n| mithaq::inspect::fig(n).is_some()) {
                    let (t, pred) = self.records_of(sel, &alias, ctx)?;
                    return Some(format!("(SELECT {} FROM {t} {alias} WHERE {pred})", self.fig_col(n, &alias, ctx)?));
                }
                let c = field.as_ref().map(|c| cmp_col(ty_of(&sel.kind, c), &format!("{alias}.{}", q(c))));
                let f = match (op, c) {
                    (AggOp::Count, _) => "count(*)".to_string(),
                    (AggOp::Sum, Some(c)) => format!("COALESCE(sum({c}), 0)::int8"),
                    (AggOp::Max, Some(c)) => format!("max({c})"),
                    (AggOp::Min, Some(c)) => format!("min({c})"),
                    _ => return None,
                };
                // over the selection's records: its own limit too (`records_of`)
                let (t, pred) = self.records_of(sel, &alias, ctx)?;
                Some(format!("(SELECT {f} FROM {t} {alias} WHERE {pred})"))
            }
            Expr::Bin { op, l, r } => {
                let (l, r) = (self.expr(l, ctx)?, self.expr(r, ctx)?);
                Some(match op {
                    BinOp::Add => format!("({l} + {r})"),
                    BinOp::Sub => format!("({l} - {r})"),
                    BinOp::Mul => format!("({l} * {r})"),
                    BinOp::Div => format!("({l} / {r})"),
                    BinOp::Min => format!("LEAST({l}, {r})"),
                    BinOp::Max => format!("GREATEST({l}, {r})"),
                })
            }
            Expr::If { test, then, els } => Some(format!("(CASE WHEN {} THEN {} ELSE {} END)", self.atom(test, 0, ctx)?, self.expr(then, ctx)?, self.expr(els, ctx)?)),
            // A function Postgres has too stays SQL over a field (`fold_name`); else its value.
            Expr::Call { name, args, val, .. } => match (name.as_str(), val) {
                ("fold_name", _) => Some(format!("public.fold_name({})", self.expr(&args[0], ctx)?)),
                // a key after another (a page by key): uuids compare as the keeper orders them
                ("key_after", _) => Some(format!("(({})::uuid > ({})::uuid)", self.expr(&args[0], ctx)?, self.expr(&args[1], ctx)?)),
                (EACH_LEN, _) => Some(format!("cardinality({}::text[])", lit(&args[0].val()?))),
                (_, Some(v)) => Some(lit(v)),
                _ => None,
            },
        }
    }

    /// An expression in its own type (`native_col`), a literal typed as `want`: what a condition
    /// compares. `None` where the expression is arithmetic over instants or durations (the caller
    /// writes the whole comparison as epoch microseconds, `expr`).
    pub fn nexpr(&self, e: &Expr, want: Option<Ty>, ctx: &Ctx) -> Option<String> {
        let lit_as = |v: &Value| match want {
            Some(t) => typed_lit(t, v),
            None => lit(v),
        };
        match e {
            Expr::Lit(v) => Some(lit_as(v)),
            Expr::Input(_) | Expr::Old => None,
            Expr::Field { src, field, val } => match src {
                Src::Elem { depth, kind } => match ctx.elems.iter().rev().find(|(d, _)| d == depth) {
                    Some((_, alias)) => Some(native_col(ty_of(kind, field), &format!("{alias}.{}", q(field)))),
                    None => val.as_ref().map(|v| col_lit(kind, field, v)),
                },
                Src::Rec { kind, key } => {
                    let ty = ty_of(kind, field);
                    if !self.keeper.tables.contains_key(kind.as_str()) || !ctx.current {
                        if let Some(v) = val {
                            return Some(col_lit(kind, field, v));
                        }
                        if !self.keeper.tables.contains_key(kind.as_str()) {
                            return None;
                        }
                    }
                    if let Some(v) = key.iter().find(|(c, _)| c == field).and_then(|(_, k)| k.val()) {
                        return Some(col_lit(kind, field, &v));
                    }
                    if let Some(r) = self.row_var(kind, key) {
                        return Some(native_col(ty, &format!("{r}.{}", q(field))));
                    }
                    Some(format!("(SELECT {} FROM {} WHERE {})", native_col(ty, &q(field)), self.table(kind), self.key_match(kind, key, ctx)?))
                }
                Src::Aggregate { sel, order } => {
                    let ty = ty_of(&sel.kind, field);
                    if !ctx.current {
                        if let Some(v) = val {
                            return Some(col_lit(&sel.kind, field, v));
                        }
                    }
                    let alias = format!("p{}", sel.depth);
                    let (t, pred) = self.records_of(sel, &alias, ctx)?;
                    Some(pick_sql(&sel.kind, &alias, order, &native_col(ty, &format!("{alias}.{}", q(field))), &t, &pred))
                }
            },
            Expr::Agg { sel, op, field, val } => {
                let ty = field.as_ref().filter(|c| mithaq::inspect::fig(c).is_none()).map(|c| ty_of(&sel.kind, c)).unwrap_or(Ty::Int);
                if !ctx.current {
                    if let Some(v) = val {
                        return Some(typed_lit(if *op == AggOp::Count { Ty::Int } else { ty }, v));
                    }
                }
                let alias = format!("a{}", sel.depth);
                if let Some(n) = field.as_deref().filter(|n| mithaq::inspect::fig(n).is_some()) {
                    let (t, pred) = self.records_of(sel, &alias, ctx)?;
                    return Some(format!("(SELECT {} FROM {t} {alias} WHERE {pred})", self.fig_col(n, &alias, ctx)?));
                }
                let c = field.as_ref().map(|c| native_col(ty, &format!("{alias}.{}", q(c))));
                let f = match (op, c) {
                    (AggOp::Count, _) => "count(*)".to_string(),
                    (AggOp::Sum, Some(c)) => format!("COALESCE(sum({c}), 0)::int8"),
                    (AggOp::Max, Some(c)) => format!("max({c})"),
                    (AggOp::Min, Some(c)) => format!("min({c})"),
                    _ => return None,
                };
                // over the selection's records: its own limit too (`records_of`)
                let (t, pred) = self.records_of(sel, &alias, ctx)?;
                Some(format!("(SELECT {f} FROM {t} {alias} WHERE {pred})"))
            }
            Expr::Bin { op, l, r } => {
                if is_time(want) || is_time(ty_of_expr(l)) || is_time(ty_of_expr(r)) {
                    return None;
                }
                let t = ty_of_expr(e).or(want);
                let (l, r) = (self.nexpr(l, t, ctx)?, self.nexpr(r, t, ctx)?);
                Some(match op {
                    BinOp::Add => format!("({l} + {r})"),
                    BinOp::Sub => format!("({l} - {r})"),
                    BinOp::Mul => format!("({l} * {r})"),
                    BinOp::Div => format!("({l} / {r})"),
                    BinOp::Min => format!("LEAST({l}, {r})"),
                    BinOp::Max => format!("GREATEST({l}, {r})"),
                })
            }
            Expr::If { test, then, els } => {
                let t = ty_of_expr(e).or(want);
                Some(format!("(CASE WHEN {} THEN {} ELSE {} END)", self.atom(test, 0, ctx)?, self.nexpr(then, t, ctx)?, self.nexpr(els, t, ctx)?))
            }
            Expr::Call { name, args, val, .. } => match (name.as_str(), val) {
                ("fold_name", _) => Some(format!("public.fold_name({})", self.nexpr(&args[0], Some(Ty::Text), ctx)?)),
                ("key_after", _) => Some(format!("(({})::uuid > ({})::uuid)", self.nexpr(&args[0], Some(Ty::Key), ctx)?, self.nexpr(&args[1], Some(Ty::Key), ctx)?)),
                (EACH_LEN, _) => Some(format!("cardinality({}::text[])::int8", lit(&args[0].val()?))),
                (_, Some(v)) => Some(lit_as(v)),
                _ => None,
            },
        }
    }

    /// A comparison in the values' own types; `None` where one side is arithmetic over instants
    /// (the caller compares epoch microseconds). Positive (`answer` 0) and with a side that never
    /// holds nothing, a plain operator (an index serves `"guest_id" = '..'::uuid`); else
    /// two-valued (`IS NOT DISTINCT FROM`, `IS NOT TRUE`).
    fn native_cmp(&self, l: &Expr, op: CmpOp, r: &Expr, answer: usize, ctx: &Ctx) -> Option<String> {
        // a field of the record a selection's record names, equal to a value: the selection's field
        // among the keys of the records holding that value (an index on the named kind's field,
        // then one on the selection's), where `(SELECT f FROM t WHERE id = s.ref) = v` is evaluated
        // for every record. The same where it is true; false where the record is gone or its field
        // is nothing (the other: not true), so asked positively only.
        if let (CmpOp::Eq, 0) = (op, answer) {
            for (a, b) in [(l, r), (r, l)] {
                if let Expr::Field { src: Src::Rec { kind, key }, field, val } = a {
                    // where the field is read as stored
                    let stored = self.keeper.tables.contains_key(kind.as_str()) && (ctx.current || val.is_none());
                    if let ([(k, ke)], true, true) = (key.as_slice(), stored, !nullable(b)) {
                        if ke.val().is_none() && !ctx.elems.is_empty() {
                            let ty = ty_of(kind, field);
                            if let (Some(of), Some(v)) = (self.nexpr(ke, Some(ty_of(kind, k)), ctx), self.nexpr(b, Some(ty), &Ctx { elems: vec![], current: ctx.current })) {
                                let v = match cast_of(kind, field) {
                                    Some(c) => format!("({v})::{c}"),
                                    None => v,
                                };
                                return Some(format!("{of} IN (SELECT {} FROM {} WHERE {} = {v})", q(k), self.table(kind), native_col(ty, &q(field))));
                            }
                        }
                    }
                }
            }
        }
        let t = ty_of_expr(l).or(ty_of_expr(r));
        let (ls, rs) = (self.nexpr(l, t, ctx)?, self.nexpr(r, t, ctx)?);
        // a value beside a column a text is cast to takes the column's type (`('2026-01-01')::date`)
        let column = |e: &Expr| matches!(e, Expr::Field { .. } | Expr::Agg { .. });
        let (ls, rs) = match (cast_of_expr(l), cast_of_expr(r)) {
            (Some(c), None) if !column(r) => (ls, format!("({rs})::{c}")),
            (None, Some(c)) if !column(l) => (format!("({ls})::{c}"), rs),
            _ => (ls, rs),
        };
        let (ln, rn) = (nullable(l), nullable(r));
        let null_side = match (l, r) {
            (Expr::Lit(Value::Null), _) => Some(&rs),
            (_, Expr::Lit(Value::Null)) => Some(&ls),
            _ => None,
        };
        let yes = answer == 0;
        Some(match (op, null_side) {
            (CmpOp::Eq, Some(x)) => format!("({x}) IS {}NULL", if yes { "" } else { "NOT " }),
            (CmpOp::Ne, Some(x)) => format!("({x}) IS {}NULL", if yes { "NOT " } else { "" }),
            (CmpOp::Eq, None) if yes && (!ln || !rn) => format!("{ls} = {rs}"),
            (CmpOp::Eq, None) if yes => format!("{ls} IS NOT DISTINCT FROM {rs}"),
            (CmpOp::Eq, None) => format!("{ls} IS DISTINCT FROM {rs}"),
            (CmpOp::Ne, None) if yes && !ln && !rn => format!("{ls} <> {rs}"),
            (CmpOp::Ne, None) if yes => format!("{ls} IS DISTINCT FROM {rs}"),
            (CmpOp::Ne, None) => format!("{ls} IS NOT DISTINCT FROM {rs}"),
            (o, _) => {
                let s = match o {
                    CmpOp::Lt => "<",
                    CmpOp::Le => "<=",
                    CmpOp::Gt => ">",
                    _ => ">=",
                };
                if yes { format!("{ls} {s} {rs}") } else { format!("({ls} {s} {rs}) IS NOT TRUE") }
            }
        })
    }

    pub fn value_now(&self, e: &Expr, v: &Value, ctx: &Ctx) -> Option<String> {
        let ty = ty_of_expr(e);
        let lit_of = |v: &Value| {
            let s = ty.map(|t| typed_lit(t, v)).unwrap_or_else(|| lit(v));
            match cast_of_expr(e) {
                Some(c) => format!("({s})::{c}"),
                None => s,
            }
        };
        match self.nexpr(e, ty, ctx) {
            Some(cur) => Some(format!("({cur}) IS DISTINCT FROM {}", lit_of(v))),
            None => Some(format!("({}) IS DISTINCT FROM {}", self.expr(e, ctx)?, lit(v))),
        }
    }

    pub fn atom(&self, a: &Atom, answer: usize, ctx: &Ctx) -> Option<String> {
        let yes = answer == 0;
        // the records a write ranges over are the ones read: the keys, compared
        if let Atom::Cmp { l: Expr::Agg { sel, op: AggOp::Keys, .. }, op: CmpOp::Eq, r } = a {
            let same = self.keys_as_read(sel, &r.val()?, ctx)?;
            return Some(if yes { same } else { format!("NOT ({same})") });
        }
        let truth = |s: String| if yes { format!("({s}) IS TRUE") } else { format!("({s}) IS NOT TRUE") };
        // native where the values' types allow it
        match a {
            Atom::Cmp { l, op, r } => {
                if let Some(s) = self.native_cmp(l, *op, r, answer, ctx) {
                    return Some(s);
                }
            }
            Atom::Truth(e) => {
                if let Some(s) = self.nexpr(e, Some(Ty::Bool), ctx) {
                    return Some(if yes { s } else { format!("({s}) IS NOT TRUE") });
                }
            }
            Atom::Variant { e, of } => {
                if let Some(s) = self.nexpr(e, None, ctx) {
                    return Some(format!("({s}) = {}", quote(&of[answer])));
                }
            }
            Atom::Null(e) => {
                if let Some(s) = self.nexpr(e, None, ctx) {
                    return Some(format!("({s}) IS {}NULL", if yes { "" } else { "NOT " }));
                }
            }
            Atom::In { e, list } if matches!(list, Expr::Lit(_)) || is_each(list) => {
                // the list typed as an array of the value's own type (`'{..}'::uuid[]`)
                let typed = match (list.val(), ty_of_expr(e)) {
                    (Some(l @ Value::List(_)), Some(t @ (Ty::Key | Ty::Int | Ty::Text | Ty::Enum | Ty::Raw))) => {
                        let base = format!("{}::{}", lit(&l), array_ty(t));
                        Some(match cast_of_expr(e) {
                            Some(c) => format!("{base}::{c}[]"),
                            None => base,
                        })
                    }
                    // instants and days, each written in its own type
                    (Some(Value::List(items)), Some(t @ (Ty::Instant | Ty::Date))) => {
                        let elems: Option<Vec<String>> = items.iter().map(|x| array_elem(t, x)).collect();
                        elems.map(|e| format!("{}::{}", quote(&format!("{{{}}}", e.join(","))), array_ty(t)))
                    }
                    _ => self.nexpr(list, None, ctx),
                };
                if let (Some(x), Some(l)) = (self.nexpr(e, None, ctx), typed) {
                    return Some(if yes { format!("{x} = ANY({l})") } else { format!("({x} = ANY({l})) IS NOT TRUE") });
                }
            }
            _ => {}
        }
        Some(match a {
            Atom::Cmp { l, op, r } => {
                let (ls, rs) = (self.expr(l, ctx)?, self.expr(r, ctx)?);
                truth(match op {
                    CmpOp::Eq => format!("{ls} IS NOT DISTINCT FROM {rs}"),
                    CmpOp::Ne => format!("{ls} IS DISTINCT FROM {rs}"),
                    CmpOp::Lt => format!("{ls} < {rs}"),
                    CmpOp::Le => format!("{ls} <= {rs}"),
                    CmpOp::Gt => format!("{ls} > {rs}"),
                    CmpOp::Ge => format!("{ls} >= {rs}"),
                })
            }
            Atom::Truth(e) => truth(self.expr(e, ctx)?),
            Atom::Variant { e, of } => format!("({}) = {}", self.expr(e, ctx)?, quote(&of[answer])),
            Atom::Null(e) => format!("({}) IS {}NULL", self.expr(e, ctx)?, if yes { "" } else { "NOT " }),
            Atom::Exists { kind, key } => format!("{}EXISTS (SELECT 1 FROM {} WHERE {})", if yes { "" } else { "NOT " }, self.table(kind), self.key_match(kind, key, ctx)?),
            Atom::NonEmpty(sel) => {
                let alias = format!("n{}", sel.depth);
                format!("{}EXISTS (SELECT 1 FROM {} {alias} WHERE {})", if yes { "" } else { "NOT " }, self.source(sel, &alias, ctx)?, self.pred_in(sel, &alias, ctx)?)
            }
            Atom::In { e, list } => truth(format!("{} = ANY({})", self.expr(e, ctx)?, self.expr(list, ctx)?)),
        })
    }

    /// `read`: the fields the fold reads (`None`: every field). In one of two native forms, chosen
    /// by what the kind's writers can do (`how`, from the checker's index):
    /// - `Ledger { stamp }`: every writer of the kind only inserts, and the selection tests its own
    ///   fields only (no join, no limit): `count(*)` and the latest stamp, one aggregate;
    pub fn rows_as_read(&self, sel: &SelRef, rows: &Value, read: Option<&str>, how: &RowCheck, outer: &Ctx) -> Option<String> {
        let Value::List(rows) = rows else { return None };
        let alias = format!("f{}", sel.depth);
        let info = kind_info(&sel.kind)?;
        let (t, pred) = self.records_of(sel, &alias, outer)?;
        let read_by = |f: &str| read.is_none_or(|r| r.split(',').any(|x| x == f));
        let pos = |f: &str| info.fields.iter().position(|(c, _)| *c == f);
        if let RowCheck::Ledger { stamp } = how {
            let latest = stamp.as_ref().map(|st| {
                let i = pos(st).unwrap_or(0);
                let m = rows.iter().filter_map(|r| if let Value::List(v) = r { v.get(i).and_then(|x| x.as_int()) } else { None }).max();
                format!(" AND max({alias}.{}) IS NOT DISTINCT FROM {}", q(st), m.map(ts_lit).unwrap_or("NULL".into()))
            });
            return Some(format!("(SELECT count(*) = {}{} FROM {t} {alias} WHERE {pred})", rows.len(), latest.unwrap_or_default()));
        }
        let count = format!("(SELECT count(*) FROM {t} {alias} WHERE {pred}) = {}", rows.len());
        if rows.is_empty() {
            return Some(count);
        }
        let changed = match how {
            RowCheck::Changed { fields } => fields.clone(),
            RowCheck::Ledger { .. } => unreachable!(),
        };
        // every field some writer can change, read by the fold or not (Lean's `set`)
        let _ = read_by;
        let held: Vec<usize> = info.fields.iter().enumerate().filter(|(_, (f, _))| info.key.contains(f) || changed.as_ref().is_none_or(|c| c.iter().any(|x| x == f))).map(|(i, _)| i).collect();
        let cols: Vec<String> = held.iter().map(|i| cell_col(ty_of(&sel.kind, info.fields[*i].0), &format!("{alias}.{}", q(info.fields[*i].0)))).collect();
        let vals: Option<Vec<String>> = rows
            .iter()
            .map(|row| {
                let Value::List(v) = row else { return None };
                Some(format!("({})", held.iter().map(|i| typed_cell(ty_of(&sel.kind, info.fields[*i].0), v.get(*i).unwrap_or(&Value::Null))).collect::<Vec<_>>().join(", ")))
            })
            .collect();
        Some(format!("{count} AND NOT EXISTS (SELECT {} FROM {t} {alias} WHERE {pred} EXCEPT VALUES {})", cols.join(", "), vals?.join(", ")))
    }

    /// The selection's records as a relation over `alias`: the table and the predicate, or, for an
    /// ordered and limited selection, its first records (a derived table, `true`).
    fn records_of(&self, sel: &SelRef, alias: &str, outer: &Ctx) -> Option<(String, String)> {
        let pred = self.pred_in(sel, alias, outer)?;
        let t = self.source(sel, alias, outer)?;
        match &sel.limit {
            None => Some((t, pred)),
            Some(l) => {
                let ord: Vec<String> = sel.order.iter().map(|(c, d)| format!("{alias}.{} {}", q(c), if *d { "DESC" } else { "ASC" })).collect();
                let ord = if ord.is_empty() { String::new() } else { format!(" ORDER BY {}", ord.join(", ")) };
                Some((format!("(SELECT * FROM {t} {alias} WHERE {pred}{ord} LIMIT {})", lit(&l.val()?)), "true".into()))
            }
        }
    }

    /// Lean's `set`: the same keys and the same field values): `EXCEPT VALUES` over the key and
    /// those fields, each value as read taken from the records this request read.
    pub fn keys_as_read(&self, sel: &SelRef, keys: &Value, outer: &Ctx) -> Option<String> {
        let Value::List(keys) = keys else { return None };
        let alias = format!("k{}", sel.depth);
        let info = kind_info(&sel.kind)?;
        let (t, pred) = self.records_of(sel, &alias, outer)?;
        let count = format!("(SELECT count(*) FROM {t} {alias} WHERE {pred}) = {}", keys.len());
        if keys.is_empty() {
            return Some(count);
        }
        let fields = self.ix.map(|ix| changeable(ix, sel)).unwrap_or_default();
        if !fields.is_empty() {
            let ty = |f: &str| ty_of(&sel.kind, f);
            let mut cols: Vec<String> = info.key.iter().chain(&fields).map(|f| cell_col(ty(f), &format!("{alias}.{}", q(f)))).collect();
            cols.push("true".into());
            let rows: Option<Vec<String>> = keys
                .iter()
                .map(|k| {
                    let Value::List(vals) = k else { return None };
                    let keyed: Vec<String> = info.key.iter().zip(vals).map(|(f, v)| typed_cell(ty(f), v)).collect();
                    let text: Vec<String> = info.key.iter().zip(&keyed).map(|(f, c)| key_text_sql(ty(f), c)).collect();
                    let rec = format!("{AS_READ_VAR} -> {} -> {}", quote(info.name), if text.len() == 1 { text[0].clone() } else { format!("concat_ws({}, {})", quote("\u{1e}"), text.join(", ")) });
                    let mut cells = keyed.clone();
                    cells.extend(fields.iter().map(|f| as_read_cell(ty(f), &format!("({rec} ->> {})", quote(f)))));
                    // the record as read is known
                    cells.push(format!("({rec}) IS NOT NULL"));
                    Some(format!("({})", cells.join(", ")))
                })
                .collect();
            return Some(format!("{count} AND NOT EXISTS (SELECT {} FROM {t} {alias} WHERE {pred} EXCEPT VALUES {})", cols.join(", "), rows?.join(", ")));
        }
        // the keys in their own types; a key holds no null, so `NOT IN` is exact
        let cols: Vec<String> = info.key.iter().map(|f| native_col(info.ty(f), &format!("{alias}.{}", q(f)))).collect();
        let one = |k: &Value| -> Option<String> {
            let Value::List(vals) = k else { return None };
            let vs: Vec<String> = info.key.iter().zip(vals).map(|(f, v)| typed_lit(info.ty(f), v)).collect();
            Some(if vs.len() == 1 { vs[0].clone() } else { format!("({})", vs.join(", ")) })
        };
        let any: Option<Vec<String>> = keys.iter().map(one).collect();
        let lhs = if cols.len() == 1 { cols[0].clone() } else { format!("({})", cols.join(", ")) };
        Some(format!("{count} AND NOT EXISTS (SELECT 1 FROM {t} {alias} WHERE {pred} AND {lhs} NOT IN ({}))", any?.join(", ")))
    }

    /// Where `keys_as_read` takes the keys from the IR (a fold's rows carry them), the rows as read
    /// here are found by the same predicate over the records the request read, so a scan whose rows
    /// the IR does not carry is compared too. The same shape (`count(*) = n AND NOT EXISTS (..
    /// EXCEPT..)`), both sides the same predicate, one over the table, one over the records as
    /// read. A bare scan only (`None` for a selection with a limit or within another).
    pub fn set_as_read(&self, sel: &SelRef, outer: &Ctx) -> Option<String> {
        let info = kind_info(&sel.kind)?;
        if sel.within.is_some() || sel.limit.is_some() {
            return None;
        }
        let (now_alias, ar_alias) = (format!("s{}", sel.depth), format!("a{}", sel.depth));
        let t = self.table(&sel.kind);
        let now = self.pred_in(sel, &now_alias, outer)?;
        // the records as read, as the kind's columns in the types `cell_col` compares them in
        let cols: Vec<String> = info
            .fields
            .iter()
            .map(|(f, _)| {
                let ty = ty_of(&sel.kind, f);
                let cell = format!("({ar_alias}.j ->> {})", quote(f));
                // a duration's as-read text is its microseconds (`as_read_text`), not an interval
                let typed = if ty == Ty::Duration { format!("(interval '1 microsecond' * {cell}::int8)") } else { as_read_cell(ty, &cell) };
                format!("{typed} AS {}", q(f))
            })
            .collect();
        let as_read = format!("(SELECT {} FROM jsonb_each({AS_READ_VAR} -> {}) AS {ar_alias}(k, j))", cols.join(", "), quote(info.name));
        let read = self.pred_in(sel, &ar_alias, outer)?;
        // the count, and the records compared on the key and every field a writer can change
        let count_now = format!("(SELECT count(*) FROM {t} {now_alias} WHERE {now})");
        let count_read = format!("(SELECT count(*) FROM {as_read} {ar_alias} WHERE {read})");
        let changed = self.ix.map(|ix| changeable(ix, sel)).unwrap_or_default();
        let held: Vec<&str> = info.fields.iter().map(|(f, _)| *f).filter(|f| info.key.contains(f) || changed.contains(f)).collect();
        let cells = |alias: &str| held.iter().map(|f| cell_col(ty_of(&sel.kind, f), &format!("{alias}.{}", q(f)))).collect::<Vec<_>>().join(", ");
        Some(format!("{count_now} = {count_read} AND NOT EXISTS (SELECT {now_cols} FROM {t} {now_alias} WHERE {now} EXCEPT SELECT {read_cols} FROM {as_read} {ar_alias} WHERE {read})", now_cols = cells(&now_alias), read_cols = cells(&ar_alias)))
    }

    /// No selection with a limit or drawn from another (`None`), and no compound aggregate: trip 1
    /// can always substitute the request's values into such a selection, so the landing states it
    /// whatever the decision read.
    pub fn value_as_read(&self, sel: &SelRef, op: mithaq::inspect::AggOp, field: Option<&str>, outer: &Ctx) -> Option<String> {
        let info = kind_info(&sel.kind)?;
        if sel.within.is_some() || sel.limit.is_some() {
            return None;
        }
        let (now_alias, ar_alias) = (format!("v{}", sel.depth), format!("w{}", sel.depth));
        let t = self.table(&sel.kind);
        let now = self.pred_in(sel, &now_alias, outer)?;
        // the kind's columns, each in the type the aggregate compares it in (a duration's as-read
        // text is its microseconds, as `as_read_text` writes them)
        let col = |ty: Ty, raw: &str| if ty == Ty::Duration { format!("({raw})::int8") } else { as_read_cell(ty, raw) };
        let cols: Vec<String> = info
            .fields
            .iter()
            .map(|(f, _)| format!("{} AS {}", col(ty_of(&sel.kind, f), &format!("({ar_alias}.j ->> {})", quote(f))), q(f)))
            .collect();
        // a kind with 0 rows read: `COALESCE` so `jsonb_each` never sees NULL
        let as_read = format!("(SELECT {} FROM jsonb_each(COALESCE({AS_READ_VAR} -> {}, '{{}}'::jsonb)) AS {ar_alias}(k, j))", cols.join(", "), quote(info.name));
        let read = self.pred_in(sel, &ar_alias, outer)?;
        let agg = |alias: &str| -> Option<String> {
            let f = field.map(|f| col(ty_of(&sel.kind, f), &format!("{alias}.{}", q(f))));
            Some(match op {
                mithaq::inspect::AggOp::Count => "count(*)".into(),
                mithaq::inspect::AggOp::Sum => format!("COALESCE(sum({}), 0)", f?),
                mithaq::inspect::AggOp::Max => format!("max({})", f?),
                mithaq::inspect::AggOp::Min => format!("min({})", f?),
                mithaq::inspect::AggOp::Records | mithaq::inspect::AggOp::Keys => return None,
            })
        };
        let (now_agg, read_agg) = (agg(&now_alias)?, agg(&ar_alias)?);
        Some(format!("(SELECT {now_agg} FROM {t} {now_alias} WHERE {now}) IS NOT DISTINCT FROM (SELECT {read_agg} FROM {as_read} {ar_alias} WHERE {read})"))
    }

    /// What a selection's records are drawn from: its kind's table, or for a selection within a
    /// limited one, that one's records (a derived table: its predicate, order and limit).
    fn source(&self, sel: &SelRef, alias: &str, outer: &Ctx) -> Option<String> {
        match &sel.within {
            None => Some(self.table(&sel.kind)),
            Some(w) => {
                let a = format!("{alias}w");
                let (t, pred) = self.records_of(w, &a, outer)?;
                Some(format!("(SELECT * FROM {t} {a} WHERE {pred})"))
            }
        }
    }

    /// A figure over an expression (`sum_of`, `count_where`), as one aggregated column over the
    /// selection's records named `alias`, inside the records `outer` is filtering.
    pub fn fig_col(&self, name: &str, alias: &str, outer: &Ctx) -> Option<String> {
        match mithaq::inspect::fig(name)? {
            mithaq::inspect::Fig::SumOf { depth, expr } => Some(format!("COALESCE(sum({}), 0)::int8", self.expr(&expr, &outer.with(depth, alias))?)),
            mithaq::inspect::Fig::CountWhere { depth, alts } => {
                let ctx = outer.with(depth, alias);
                let a: Option<Vec<Vec<String>>> = alts.iter().map(|alt| alt.iter().map(|l| self.atom(&l.atom, l.answer, &ctx)).collect()).collect();
                Some(format!("(count(*) FILTER (WHERE {}))::int8", or_alts(&a?)))
            }
        }
    }

    pub fn pred(&self, sel: &SelRef, alias: &str) -> Option<String> {
        self.pred_in(sel, alias, &Ctx::default())
    }

    /// A selection's predicate with every literal Postgres cannot state (a hatch over a field) left
    /// out: a superset, the caller filters the rows; `false` in `.1` says so.
    pub fn pred_loose(&self, sel: &SelRef, alias: &str, outer: &Ctx) -> (String, bool) {
        if sel.pred.is_empty() {
            return ("false".into(), true);
        }
        let ctx = &outer.with(sel.depth, alias);
        let mut exact = true;
        let alts: Vec<Vec<String>> = sel
            .pred
            .iter()
            .map(|alt| {
                alt.iter()
                    .map(|l| {
                        self.atom(&l.atom, l.answer, ctx).unwrap_or_else(|| {
                            exact = false;
                            "true".into()
                        })
                    })
                    .collect()
            })
            .collect();
        (or_alts(&alts), exact)
    }

    /// A selection's predicate over `alias`, inside the records `outer` is filtering.
    pub fn pred_in(&self, sel: &SelRef, alias: &str, outer: &Ctx) -> Option<String> {
        if sel.pred.is_empty() {
            return Some("false".into());
        }
        let ctx = &outer.with(sel.depth, alias);
        let alts: Option<Vec<Vec<String>>> = sel.pred.iter().map(|alt| alt.iter().map(|l| self.atom(&l.atom, l.answer, ctx)).collect()).collect();
        Some(or_alts(&alts?))
    }

    /// The kind's fields as stored: each column in its own type, decoded by the runtime (`read_col`:
    /// a column a text model holds reads as its text).
    fn cols(&self, kind: &str, alias: &str) -> Option<String> {
        kind_info(kind).map(|i| i.fields.iter().map(|(c, _)| read_col(kind, c, &format!("{alias}{}", q(c)))).collect::<Vec<_>>().join(", "))
    }

    /// The advisory key lock on a selection's equality fields (the values it pins them to), or on
    /// the kind when it pins none: what a writer that could add a record to it takes too.
    pub fn sel_key_lock(&self, sel: &SelRef, ctx: &Ctx) -> Option<String> {
        let sel = sel.base();
        let eq = crate::eq_fields(sel);
        if eq.is_empty() {
            if let (Some(ix), Some(j)) = (self.ix, crate::join_pin(sel)) {
                if ix.stable_join(&sel.kind, &j) {
                    return Some(key_lock(&format!("{}@{}", sel.kind, j.path()), &[format!("({})::text", self.expr(&j.value, ctx)?)]));
                }
            }
        }
        if eq.is_empty() {
            if let Some(k) = self.ix.and_then(|ix| ix.expr_lock_key(sel)) {
                let o = sel.pred.first()?.iter().find_map(|l| match (&l.atom, l.answer) {
                    (Atom::Cmp { l: x, op: CmpOp::Eq, r: y }, 0) => [(x, y), (y, x)].into_iter().find(|(f, o)| crate::call_of_fields(f, sel.depth).as_ref() == Some(&k) && !o.mentions_elem(sel.depth)).map(|(_, o)| o.clone()),
                    _ => None,
                })?;
                return Some(key_lock(&format!("{}@{k}", sel.kind), &[format!("({})::text", self.expr(&o, ctx)?)]));
            }
        }
        let mut vals = Vec::new();
        for c in &eq {
            // pinned by an equality, or a few-valued field by its variant
            let e = crate::checks_pinned(sel, c).or_else(|| {
                sel.pred.first()?.iter().find_map(|l| match &l.atom {
                    Atom::Variant { e: Expr::Field { src: Src::Elem { depth, .. }, field, .. }, of } if field == c && *depth == sel.depth => Some(Expr::Lit(Value::Text(of[l.answer].clone()))),
                    _ => None,
                })
            })?;
            // For a `Src::Aggregate` equality pin, lock the value as read rather than running
            // nested pick subqueries inside `lock_pass`; the pick itself is re-checked under its
            // own lock right after.
            let lock_ctx = if matches!(e, Expr::Field { src: Src::Aggregate { .. }, .. }) {
                Ctx { elems: ctx.elems.clone(), current: false }
            } else {
                ctx.clone()
            };
            vals.push(format!("({})::text", self.expr(&e, &lock_ctx)?));
        }
        Some(key_lock(&sel.kind, &vals))
    }

    /// The statements of one fetch, in one round trip: optional key locks, the rows, and for a
    /// derived selection first the outside values it names. `row_lock` (`SHARE`, `NO KEY UPDATE`,
    /// `UPDATE`) locks the rows read; `key_lock` takes the advisory key lock first (the phantom
    /// case: a record that could be inserted).
    pub fn fetch_parts(&self, m: &Miss, row_lock: Option<&str>, key_lock: bool) -> Option<Vec<(Part, String)>> {
        let cur = Ctx { elems: vec![], current: true };
        let lock = |of: Option<&str>| match (row_lock, of) {
            (Some(l), Some(t)) => format!(" FOR {l} OF {t}"),
            (Some(l), None) => format!(" FOR {l}"),
            _ => String::new(),
        };
        let mut out = Vec::new();
        match m {
            Miss::Rec { kind, key } => {
                let key: Vec<(String, Expr)> = key.iter().map(|(c, v)| (c.clone(), Expr::Lit(v.clone()))).collect();
                if key_lock {
                    let vals: Vec<String> = key.iter().filter_map(|(_, e)| e.val()).map(|v| format!("({})::text", lit(&v))).collect();
                    out.push((Part::Lock, format!("SELECT pg_advisory_xact_lock({})", key_lock_sql(kind, &vals))));
                }
                out.push((Part::Rows { kind: kind.clone(), exact: true }, format!("SELECT {} FROM {} WHERE {}{}", self.cols(kind, "")?, self.table(kind), self.key_where(kind, &key, "")?, lock(None))));
            }
            Miss::Derived { kind, key, via } => {
                let info = kind_info(kind)?;
                // the key in its own type: a native comparison where every value of it has one,
                // else (arithmetic over instants) epoch microseconds
                let native = key.iter().all(|(c, e)| self.nexpr(e, Some(info.ty(c)), &cur.with(via.as_ref().map(|s| s.depth).unwrap_or(0), "s")).is_some());
                let col = |c: &str| if native { native_col(info.ty(c), &format!("t.{}", q(c))) } else { cmp_col(info.ty(c), &format!("t.{}", q(c))) };
                let rhs_of = |e: &Expr, c: &str, ctx: &Ctx| match (native, e) {
                    (true, Expr::Lit(v)) => Some(col_lit(kind, c, v)),
                    (true, _) => self.nexpr(e, Some(info.ty(c)), ctx),
                    (false, _) => self.expr(e, ctx),
                };
                let lhs: Vec<String> = key.iter().map(|(c, _)| col(c)).collect();
                if key_lock {
                    let vals: Option<Vec<String>> = key.iter().map(|(_, e)| self.expr(e, &cur).map(|s| format!("({s})::text"))).collect();
                    if via.is_none() {
                        out.push((Part::Lock, format!("SELECT pg_advisory_xact_lock({})", key_lock_sql(kind, &vals?))));
                    }
                }
                let wh = match via {
                    Some(sel) => {
                        let ctx = cur.with(sel.depth, "s");
                        let rhs: Option<Vec<String>> = key.iter().map(|(c, e)| rhs_of(e, c, &ctx)).collect();
                        let (p, _) = self.pred_loose(sel, "s", &cur);
                        format!("({}) IN (SELECT {} FROM {} s WHERE {p})", lhs.join(", "), rhs?.join(", "), self.table(&sel.kind))
                    }
                    None => {
                        let parts: Option<Vec<String>> = key.iter().zip(&lhs).map(|((c, e), l)| rhs_of(e, c, &cur).map(|r| format!("{l} = {r}"))).collect();
                        parts?.join(" AND ")
                    }
                };
                out.push((Part::Rows { kind: kind.clone(), exact: true }, format!("SELECT {} FROM {} t WHERE {wh}{}", self.cols(kind, "t.")?, self.table(kind), lock(Some("t")))));
            }
            Miss::Sel { sel } | Miss::SelDerived { sel } => {
                if let Miss::SelDerived { .. } = m {
                    // each in its own type where it has one (an instant as a `timestamptz`)
                    let outer: Option<Vec<String>> = outer_unknown(sel).iter().map(|e| self.nexpr(e, ty_of_expr(e), &cur).or_else(|| self.expr(e, &cur))).collect();
                    let outer = outer?;
                    out.push((Part::Outer, if outer.is_empty() { "SELECT 1".into() } else { format!("SELECT {}", outer.join(", ")) }));
                }
                if key_lock {
                    out.push((Part::Lock, format!("SELECT pg_advisory_xact_lock({})", self.sel_key_lock(sel, &Ctx::default())?)));
                }
                let (p, exact) = self.pred_loose(sel, "s", &Ctx::default());
                let ord: Vec<String> = sel.order.iter().map(|(c, d)| format!("s.{} {}", q(c), if *d { "DESC" } else { "ASC" })).collect();
                let ord = if ord.is_empty() { String::new() } else { format!(" ORDER BY {}", ord.join(", ")) };
                let lim = if exact { sel.limit.as_ref().and_then(|l| self.expr(l, &Ctx::default())).map(|v| format!(" LIMIT {v}")).unwrap_or_default() } else { String::new() };
                out.push((Part::Rows { kind: sel.kind.clone(), exact }, format!("SELECT {} FROM {} s WHERE {p}{ord}{lim}{}", self.cols(&sel.kind, "s.")?, self.source(sel, "s", &Ctx::default())?, lock(None))));
            }
        }
        Some(out)
    }
}

/// How a landing compares a fold's rows as read (`rows_as_read`).
#[derive(Clone, Debug)]
pub enum RowCheck {
    /// Every writer of the kind only inserts; the selection tests its own fields: the count and
    /// the latest of `stamp` (the kind's first instant field, if it has one).
    Ledger { stamp: Option<String> },
    /// The key and the fields read that some writer can change (`None`: every field read).
    Changed { fields: Option<Vec<String>> },
}

/// The fold re-check form for a selection of `kind`, from every writer of the kind in the catalog
/// (reached sites and unreached ones alike).
pub fn row_check(ix: &Index, sel: &SelRef) -> RowCheck {
    let kind = sel.kind.as_str();
    let ws = ix.writes.get(kind).map(|v| v.as_slice()).unwrap_or(&[]);
    let inserts = |w: &WriteFact| match &w.what {
        WKind::Insert { .. } => true,
        WKind::Any { op, .. } => matches!(op.as_str(), "insert" | "insert_or_same" | "insert_or_nothing" | "insert_all"),
        _ => false,
    };
    let deletes = |w: &WriteFact| match &w.what {
        WKind::Delete | WKind::DeleteWhere { .. } => true,
        WKind::Any { op, .. } => op.starts_with("delete") || op == "replace_all",
        _ => false,
    };
    // the predicate tests only the record's own fields (no join, no nested read)
    let own = sel.limit.is_none() && sel.within.is_none() && sel.all_lits().iter().all(|l| crate::world_free(&l.atom, sel.depth));
    if own && ws.iter().all(inserts) {
        let stamp = kind_info(kind).and_then(|i| i.fields.iter().find(|(_, t)| *t == Ty::Instant).map(|(f, _)| f.to_string()));
        return RowCheck::Ledger { stamp };
    }
    // a record deleted and another inserted under its key can differ in any field
    if ws.iter().any(inserts) && ws.iter().any(deletes) {
        return RowCheck::Changed { fields: None };
    }
    let mut fields = Vec::new();
    for w in ws {
        match &w.what {
            WKind::Update { field, .. } => fields.push(field.clone()),
            WKind::Any { fields: fs, .. } if fs.iter().any(|f| f == "*") => return RowCheck::Changed { fields: None },
            WKind::Any { fields: fs, .. } => fields.extend(fs.iter().cloned()),
            _ => {}
        }
    }
    RowCheck::Changed { fields: Some(fields) }
}

/// The fields of a selection's kind that some writer in the catalog can change (its key left out):
/// what a set re-check compares besides the key. None where every writer only inserts; every field
/// where a record can be deleted and inserted again under its key.
pub fn changeable(ix: &Index, sel: &SelRef) -> Vec<&'static str> {
    let Some(info) = kind_info(&sel.kind) else { return vec![] };
    let rest = info.fields.iter().map(|(f, _)| *f).filter(|f| !info.key.contains(f));
    match row_check(ix, sel) {
        RowCheck::Ledger { .. } => vec![],
        RowCheck::Changed { fields: None } => rest.collect(),
        RowCheck::Changed { fields: Some(fs) } => rest.filter(|f| fs.iter().any(|x| x == f)).collect(),
    }
}

/// The records a request read, as the landing sees them: a `jsonb` variable, set from the last item
/// of the text array the connection appends when it sends the landing (`conn::AsRead`): `{"<Kind>":
/// {"<key as text>": {"<field>": "<value as text>" | null}}}`, each key's values as text joined by
/// U+001E (`as_read_key`, `key_text_sql`).
pub const AS_READ_VAR: &str = "_ar";
pub const AS_READ_ARG: &str = "_t[cardinality(_t)]";

/// A key's values as text, as `key_text_sql` writes them in the landing.
pub fn as_read_key(kind: &str, vals: &[Value]) -> String {
    let info = kind_info(kind);
    let ty = |i: usize| info.and_then(|x| x.key.get(i)).map(|f| ty_of(kind, f)).unwrap_or(Ty::Raw);
    vals.iter().enumerate().map(|(i, v)| as_read_text(ty(i), v).unwrap_or_default()).collect::<Vec<_>>().join("\u{1e}")
}

/// A key cell's text in SQL, the text `as_read_text` gives its value.
fn key_text_sql(ty: Ty, cell: &str) -> String {
    match ty {
        Ty::Instant => format!("(to_char(({cell}) AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS.US') || '+00')"),
        Ty::Date => format!("to_char({cell}, 'YYYY-MM-DD')"),
        _ => format!("({cell})::text"),
    }
}

/// A value as read (a text) as a `VALUES` cell, in the type `cell_col` compares the column in.
fn as_read_cell(ty: Ty, t: &str) -> String {
    match ty {
        Ty::Key => format!("{t}::uuid"),
        Ty::Instant => format!("{t}::timestamptz"),
        Ty::Date => format!("{t}::date"),
        Ty::Int | Ty::Duration => format!("{t}::int8"),
        Ty::Bool => format!("{t}::boolean"),
        Ty::Text | Ty::Raw | Ty::Enum => t.to_string(),
    }
}

/// A value as read, as the text `as_read_cell` casts (`None`: absent, a NULL).
pub fn as_read_text(ty: Ty, v: &Value) -> Option<String> {
    Some(match (ty, v) {
        (_, Value::Null) => return None,
        (Ty::Instant, Value::Int(us)) => ts_text(*us),
        (Ty::Date, Value::Int(us)) => date_lit(*us).trim_end_matches("::date").trim_matches('\'').to_string(),
        (_, Value::Text(t)) => t.clone(),
        (_, other) => {
            let l = lit(other);
            match l.strip_prefix('\'').and_then(|x| x.strip_suffix('\'')) {
                Some(inner) => inner.replace("''", "'"),
                None => l,
            }
        }
    })
}

/// What a fetch statement's result is.
#[derive(Clone, Debug, PartialEq)]
pub enum Part {
    /// A lock taken (its rows ignored).
    Lock,
    /// The outside values a derived selection names, in `outer_unknown` order.
    Outer,
    /// Records of a kind (`exact: false`: a superset, filter with the predicate).
    Rows { kind: String, exact: bool },
}

/// The values of other reads a derived selection's predicate names, not known yet.
pub fn outer_unknown(sel: &SelRef) -> Vec<Expr> {
    let mut out: Vec<Expr> = Vec::new();
    fn walk(e: &Expr, depth: u32, out: &mut Vec<Expr>) {
        if e.val().is_some() || e.mentions_elem(depth) && !matches!(e, Expr::Bin { .. } | Expr::Call { .. } | Expr::If { .. }) {
            return;
        }
        match e {
            Expr::Field { .. } | Expr::Agg { .. } => {
                if !out.contains(e) {
                    out.push(e.clone())
                }
            }
            Expr::Bin { l, r, .. } => {
                walk(l, depth, out);
                walk(r, depth, out)
            }
            Expr::Call { args, .. } => args.iter().for_each(|a| walk(a, depth, out)),
            Expr::If { test, then, els } => {
                test.exprs().into_iter().for_each(|a| walk(a, depth, out));
                walk(then, depth, out);
                walk(els, depth, out)
            }
            _ => {}
        }
    }
    for l in sel.all_lits() {
        for e in l.atom.exprs() {
            walk(e, sel.depth, &mut out);
        }
    }
    out
}

/// The type an outside value is fetched as.
pub fn expr_ty(e: &Expr) -> Ty {
    match e {
        Expr::Field { src: Src::Rec { kind, .. } | Src::Elem { kind, .. }, field, .. } => ty_of(kind, field),
        Expr::Field { src: Src::Aggregate { sel, .. }, field, .. } => ty_of(&sel.kind, field),
        Expr::Agg { op: AggOp::Count, .. } => Ty::Int,
        Expr::Agg { sel, field: Some(f), .. } => ty_of(&sel.kind, f),
        _ => Ty::Int,
    }
}

/// A fetched text as the value the decision reads.
pub fn parse(ty: Ty, t: Option<&str>) -> Value {
    match t {
        None => Value::Null,
        Some(t) => match ty {
            Ty::Int | Ty::Instant | Ty::Date | Ty::Duration => t.parse::<i64>().map(Value::Int).unwrap_or_else(|_| Value::Int(t.parse::<f64>().map(|f| f as i64).unwrap_or(0))),
            Ty::Bool => Value::Bool(t == "t" || t == "true"),
            _ => Value::Text(t.to_string()),
        },
    }
}

/// A fetched record: its columns decoded in their own types by the runtime.
pub fn record(kind: &str, cells: &[Value]) -> Option<std::collections::HashMap<String, Value>> {
    let info = kind_info(kind)?;
    Some(info.fields.iter().zip(cells).map(|((c, _), v)| (c.to_string(), v.clone())).collect())
}

/// The selection with the outside values filled in.
pub fn subst_sel(sel: &SelRef, vals: &[(Expr, Value)]) -> SelRef {
    let f = |e: &Expr| vals.iter().find(|(x, _)| x == e).map(|(_, v)| Expr::Lit(v.clone()));
    let mut s = sel.clone();
    for l in s.pred.iter_mut().flatten() {
        l.atom = l.atom.map(&f);
    }
    if let Some(w) = &sel.within {
        s.within = Some(Box::new(subst_sel(w, vals)));
    }
    s
}

/// Does the selection read a request value (`Expr::Input`)? A declared scan's predicate may name
/// one: the landing fills it in from the request (`subst_sel`), but a compiled landing's stand-in
/// model cannot, so a deed with such a scan is built per request (`template`).
pub fn sel_reads_input(sel: &SelRef) -> bool {
    fn input_in(e: &Expr) -> bool {
        match e {
            Expr::Input(_) => true,
            Expr::Bin { l, r, .. } => input_in(l) || input_in(r),
            Expr::Call { args, .. } => args.iter().any(input_in),
            Expr::Field { src: Src::Rec { key, .. }, .. } => key.iter().any(|(_, k)| input_in(k)),
            Expr::If { test, then, els } => test.exprs().iter().any(|x| input_in(x)) || input_in(then) || input_in(els),
            _ => false,
        }
    }
    sel.all_lits().iter().any(|l| match &l.atom {
        Atom::NonEmpty(s) => sel_reads_input(s),
        a => a.exprs().iter().any(|e| input_in(e)),
    })
}

pub fn key_lock_sql(kind: &str, vals: &[String]) -> String {
    key_lock(kind, vals)
}

/// What a `NULL` part of an advisory key is named by (`\N`, Postgres's own text mark for a `NULL`).
/// `concat_ws` skips a `NULL`, so without it the groups `(a, NULL)`, `(NULL, a)` and `(a)` of one
/// label would be one key (owner decision D3): each part is `coalesce(part, '\N')`, the same for
/// every holder and writer, and a part that is not `NULL` names the key it named before. A stored
/// text that is `\N` itself shares its key with `NULL`: more waiting, never less.
pub const NULL_PART: &str = "'\\N'";

/// An advisory key: `hashtext(concat_ws('|', label, coalesce(part, NULL_PART)..))`, or the label's
/// alone.
pub(crate) fn key_lock(kind: &str, vals: &[String]) -> String {
    if vals.is_empty() {
        format!("hashtext({})", quote(kind))
    } else {
        format!("hashtext(concat_ws('|', {}, {}))", quote(kind), vals.iter().map(|v| format!("coalesce({v}, {NULL_PART})")).collect::<Vec<_>>().join(", "))
    }
}

/// How a landing protects its premises (one landing generator for the five strategies).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protect {
    /// Every premise the checker guards: locks taken in the landing, re-checked there.
    Planned,
    /// As `Planned`, but premises whose records the reads already locked are not re-checked.
    Narrow,
    /// No premise re-checked (the transaction protects them); the guarantees' clauses tested.
    Clauses,
    /// The writes only.
    Bare,
}

/// One owed step, as recorded with the mark (structured, for the delivery loop).
#[derive(Clone, Debug)]
pub struct Owed {
    pub kind: String,
    pub op: String,
    pub key: Vec<(String, Value)>,
    pub fields: Vec<(String, Value)>,
    pub endings: String,
    /// The effect's declaration (`OutboxEntry`'s type name): the relay's key to its plan.
    pub saga: String,
    /// The mark's kind and key, where the step has one.
    pub mark: Option<(String, Vec<(String, Value)>)>,
}

/// An owed write's key and fields, as the outbox records them (`landing::owed_texts` the same).
fn owed_vals(w: &Write) -> (Vec<(String, Value)>, Vec<(String, Value)>) {
    match w {
        Write::Insert { kind, fields, .. } => {
            let fs: Vec<(String, Value)> = fields.iter().filter_map(|(f, e)| wval(e).map(|v| (f.clone(), v))).collect();
            let key = kind_info(kind).map(|i| fs.iter().filter(|(f, _)| i.key.contains(&f.as_str())).cloned().collect()).unwrap_or_default();
            (key, fs)
        }
        Write::Set { key, sets, .. } => (key_vals_of(key), sets.iter().filter_map(|(f, e)| wval(e).map(|v| (f.clone(), v))).collect()),
        Write::Delete { key, .. } => (key_vals_of(key), vec![]),
        _ => (vec![], vec![]),
    }
}

/// The landing of one decided request.
pub struct Landing {
    pub sql: String,
    pub owed: Vec<Owed>,
    /// The landing's locks (to take before reading on a retry): one `DO` block, the landing's
    /// sorted pass.
    pub locks_sql: Vec<String>,
    /// The premises it re-checks (labels).
    pub rechecks: Vec<String>,
    /// The premises it left to the read locks (`Narrow`).
    pub covered: Vec<String>,
    /// The landing's parts, for the runtime's landing function: the variables (`r1
    /// users%ROWTYPE;..`) and the statements, values in them.
    pub declare: String,
    pub body: String,
    /// The same landing for a retry that holds the locks it took before reading: every key lock
    /// tried, never waited for (`lockplan_sql::Take::Try`).
    pub try_sql: String,
    pub try_body: String,
    /// The landing's locks, before they are written as statements (`crate::lockplan_sql`).
    pub lock_sets: crate::lockplan_sql::LockSets,
    /// The path's lock plan those locks render.
    pub plan: lockplan::PathLockPlan,
}

/// (`lockplan::obligations`) A question resting on the record a key over a call found.
pub use mithaq_planner::lockplan::obligations::found_by_expr_key;

fn key_vals_of(key: &[(String, Expr)]) -> Vec<(String, Value)> {
    key.iter().filter_map(|(c, e)| e.val().map(|v| (c.clone(), v))).collect()
}

/// The landing of one decided request: its path's lock plan (`mithaq_planner::lockplan`, rendered
/// by `crate::lockplan_sql`), its re-checks, its writes, its guarantees' clauses, its owed steps.
#[allow(clippy::too_many_arguments)]
pub fn landing(
    ix: &Index,
    dep: &Deployment,
    deed: &str,
    decides_in: &str,
    guarantees: &[(Guarantee, Vec<Vec<Lit>>, u32)],
    asked: &[Asked],
    sets: &[(SelRef, Option<mithaq_runtime::cx::SetGuard>)],
    // the reads the landing re-reads as one aggregate (`mithaq_planner::export::value_reads`),
    // each re-checked after the locks as `value_as_read` (from `Cx::value_reads`)
    value_reads: &[(SelRef, mithaq::inspect::AggOp, Option<String>)],
    // the request's inputs by the names their stand-ins have: a declared scan's predicate may name
    // one, and the store renders its value (`subst_sel`)
    vals: &[(Expr, Value)],
    claims: &[LockRef],
    writes: &[W],
    mode: Protect,
    covered: &dyn Fn(&Atom, usize) -> bool,
) -> Result<Landing, String> {
    use crate::lockplan_sql::{self as lp, Take};
    let keeper = dep.keeper(decides_in).ok_or("no keeper")?;
    // every record read by its key, read once into a variable
    let pg = Pg { keeper, vars: Some(Default::default()), ix: Some(ix) };
    let ctx = &Ctx { elems: vec![], current: true };
    let mut checks: Vec<String> = Vec::new();
    let mut stmts: Vec<(Write, String)> = Vec::new();
    let mut rechecks = Vec::new();
    let mut left = Vec::new();
    let guarding = matches!(mode, Protect::Planned | Protect::Narrow);
    let narrow = |a: &Atom, n: usize| mode == Protect::Narrow && covered(a, n);
    // a kind a region keeps (`mithaq_planner::regions`): where this landing holds the owner's
    // record exclusively, the owner's lock orders every writer of the kind (the plan takes no lock
    // of the kind's own), and the landing writes a record of it only where it is still the owner's
    let region_owner = |kind: &str| -> Option<(String, Expr)> {
        let r = ix.regions.iter().find(|r| r.child == kind)?;
        claims.iter().filter(|_| guarding).find(|c| c.kind == r.parent && !c.shared).and_then(|c| match c.key.as_slice() {
            [(_, v)] => Some((r.field.clone(), v.clone())),
            _ => None,
        })
    };
    let landed: Vec<&W> = lockplan::obligations::landed(dep, decides_in, writes);
    let inserted = inserted_kinds(writes);
    // every question the decision asked, named or not: an unnamed question picks the path as much
    // as a named one (re-checked named ones only at request time). and every read a written value
    // comes from
    let questions = path_questions(asked, writes);
    // the conditional write as a guard: a question asking only the state (a declared machine's
    // fields, or the existence) of the very record this landing sets, where no other guarded
    // question reads that record, is held by the write's own condition (`UPDATE.. WHERE <key> AND
    // <the from state>`, zero rows: `recheck:`) instead of a row lock and a re-check
    let by_write = if mode == Protect::Planned { write_guards(ix, dep, deed, decides_in, &questions, writes, &landed, &inserted, claims) } else { BTreeMap::new() };
    let mut moved: Vec<(usize, String, String, Vec<String>)> = Vec::new();
    // the re-checks; their locks are the plan's (below)
    for (qi, a) in questions.iter().enumerate().filter(|_| guarding) {
        let checks_before = checks.len();
        let label = a.label.clone().unwrap_or_else(|| format!("q@{}", a.at));
        // (a race test's switch) one named re-check dropped, to show it alone
        let skipping = skipped_recheck(deed, &label);
        if kinds_read(&a.atom).iter().any(|k| dep.arena_of(k) != decides_in) {
            continue; // across arenas: this keeper cannot hold it (reported by the checker)
        }
        // a kind of this keeper with no table named: `Pg::expr` would take its fields as read in
        // trip 1 (a value of another arena) and the re-check would compare trip 1 with itself
        if let Some(k) = kinds_read(&a.atom).into_iter().find(|k| !keeper.tables.contains_key(k.as_str())) {
            return Err(format!("no table for {k}, read by the premise {label} ({}): its re-check would compare trip-1 values", a.at));
        }
        // a unique key decides only a race to insert the same key (`verdict_for`) an accepted gap:
        // no re-check, no lock
        let v = ix.gapped(deed, a, replaced(ix, &a.atom, ix.verdict_store_for(deed, &a.atom, a.answer, writes, &inserted)));
        let Verdict::Guard { scope, .. } = v else { continue };
        // the kinds a gap of some kinds lets go: a held input of those kinds is neither locked nor
        // compared (only writers of the other kinds are guarded against)
        let let_go: Vec<&str> = ix.gaps.get(deed).and_then(|g| mithaq::inspect::anomaly_for(g, a)).map(|(_, k)| k).unwrap_or_default();
        let gone = |l: &Expr| match l {
            Expr::Field { src: Src::Rec { kind, .. }, .. } => let_go.contains(&kind.as_str()),
            Expr::Field { src: Src::Aggregate { sel, .. }, .. } | Expr::Agg { sel, .. } => let_go.contains(&sel.kind.as_str()),
            _ => false,
        };
        // the database's own guard: a foreign key the landing's insert is checked by
        if let Some(fk) = fk_keeps(&keeper.offer.foreign_keys, &a.atom, a.answer, &landed) {
            left.push(format!("{label} (by the foreign key {fk})"));
            continue;
        }
        if narrow(&a.atom, a.answer) {
            left.push(label);
            continue;
        }
        // A read keyed by another read: the key's fields compared as read, too.
        let mut deep = Vec::new();
        let mut outer = Vec::new();
        for e in a.atom.exprs() {
            deep_leaves(e, &mut deep);
            e.leaves(&mut outer);
        }
        for l in deep {
            if outer.iter().any(|o| std::ptr::eq(*o, l)) || gone(l) {
                continue;
            }
            if let (Expr::Field { src: Src::Rec { kind, key }, .. }, Some(v)) = (l, l.val()) {
                if let (Some(cur), Some(_)) = (pg.value_now(l, &v, ctx), pg.key_where(kind, key, "")) {
                    checks.push(check(&cur, &label));
                }
            }
        }
        if scope == Scope::Opaque || !let_go.is_empty() {
            let mut leaves = Vec::new();
            for e in a.atom.exprs() {
                e.leaves(&mut leaves);
            }
            for l in leaves {
                if gone(l) {
                    continue;
                }
                if let Expr::Agg { sel, op: AggOp::Records, val, field } = l {
                    let same = pg.rows_as_read(sel, val.as_ref().ok_or("a fold's rows unread")?, field.as_deref(), &row_check(ix, sel), ctx).ok_or("no SQL for a fold's rows")?;
                    // one comparison per selection, however many premises fold it
                    checks.push(check(&format!("({same}) IS NOT TRUE"), &label));
                    continue;
                }
                if let Some(cur) = l.val().and_then(|v| pg.value_now(l, &v, ctx)) {
                    checks.push(check(&cur, &label));
                }
            }
        } else if let Some(s) = pg.atom(&a.atom, a.answer, ctx) {
            checks.push(check(&format!("({s}) IS NOT TRUE"), &label));
        } else if matches!(scope, Scope::Set { by_constraint: true, .. }) {
            // a hatch Postgres cannot run is in the question; the unique key decides the race
            left.push(format!("{label} (by the unique key)"));
            continue;
        } else {
            return Err(format!("no SQL for the premise {label} ({})", a.at));
        }
        if skipping {
            // (a race test's switch) the re-check dropped: its locks stay, its comparison goes
            checks.truncate(checks_before);
        } else if let Some((rk, cond)) = by_write.get(&qi) {
            moved.push((qi, rk.clone(), cond.clone(), checks[checks_before..].to_vec()));
        }
        if !skipping {
            rechecks.push(label);
        }
    }
    if guarding {
        let mut seen: BTreeSet<String> = BTreeSet::new();
        for (sel, guard) in sets {
            // the request's value in each place the scan names one (`Input`)
            let sel = &subst_sel(sel, vals);
            // only the branch this request is on: the entry's own choice (`vals`) decides
            if !guard_holds(guard, vals) {
                continue;
            }
            let label = format!("set:{} at {}", sel.kind, sel.site);
            let sig = format!("{label} {}", mithaq::inspect::sel_sig(sel));
            if !seen.insert(sig) {
                continue;
            }
            let same = pg.set_as_read(sel, ctx).ok_or_else(|| format!("no SQL for the re-check of {label}"))?;
            // and the branch's kind arm, which names the deciding record's field (a row value, not
            // a request one): `r1."kind" = 'editions'`, the same record the scan keys
            let kind = match guard.as_ref().and_then(|g| g.kind.as_ref()) {
                Some((e, _, want)) => {
                    let f = |x: &Expr| vals.iter().find(|(y, _)| y == x).map(|(_, v)| Expr::Lit(v.clone()));
                    match pg.expr(&e.map(&f), ctx) {
                        Some(s) => format!("({s}) = {}", quote(want)),
                        None => String::new(),
                    }
                }
                None => String::new(),
            };
            let failed = if kind.is_empty() { format!("({same}) IS NOT TRUE") } else { format!("({kind}) AND (({same}) IS NOT TRUE)") };
            checks.push(check(&failed, &label));
            rechecks.push(label);
        }
    }
    if guarding {
        let mut seen: BTreeSet<String> = BTreeSet::new();
        for (sel, op, field) in value_reads {
            // the request's value in each place the selection names one (`Input`)
            let sel = &subst_sel(sel, vals);
            if !seen.insert(format!("{}|{}|{field:?}", sel.kind, mithaq::inspect::sel_sig(sel))) {
                continue;
            }
            let label = format!("value:{}", sel.kind);
            let same = pg.value_as_read(sel, *op, field.as_deref(), ctx).ok_or_else(|| format!("no SQL for the value re-check of {label} at {}", sel.site))?;
            checks.push(check(&format!("({same}) IS NOT TRUE"), &label));
            rechecks.push(label);
        }
    }
    let mut owed = Vec::new();
    for w in writes {
        if dep.arena_of(w.write.kind()) != decides_in || matches!(w.step, Step::Outbox { .. } | Step::Before) {
            let ends = match &w.step {
                Step::Outbox { endings, .. } => endings.iter().map(|e| format!("{}:{}", e.deed, e.within_us)).collect::<Vec<_>>().join(","),
                _ => String::new(),
            };
            let (key, fields) = owed_vals(&w.write);
            // the mark written with it: its kind and key, for the relay to name the instance
            let (saga, mark) = match &w.step {
                Step::Outbox { mark: Some(i), party, .. } => (party.saga, writes.get(*i).filter(|m| m.mark_of.is_some()).map(|m| (m.write.kind().to_string(), owed_vals(&m.write).0))),
                Step::Outbox { party, .. } => (party.saga, None),
                _ => ("", None),
            };
            let o = Owed { kind: w.write.kind().into(), op: w.write.op().into(), key, fields, endings: ends, saga: saga.into(), mark };
            let (mark_kind, mark_key) = match &o.mark {
                Some((k, key)) => (quote(k), quote(&vals_text(key))),
                None => ("NULL".into(), "NULL".into()),
            };
            stmts.push((Write::Message { kind: "mithaq_outbox".into(), fields: vec![] }, format!(
                "INSERT INTO mithaq_outbox (saga, kind, op, key, fields, endings, mark_kind, mark_key) VALUES ({}, {}, {}, {}, {}, {}, {mark_kind}, {mark_key});",
                quote(&o.saga),
                quote(&o.kind),
                quote(&o.op),
                quote(&vals_text(&o.key)),
                quote(&vals_text(&o.fields)),
                quote(&o.endings)
            )));
            owed.push(o);
            continue;
        }
        // a region's record: written only where it is still the owner's (`WHERE id = .. AND owner = ..`)
        let pinned = match (&w.write, region_owner(w.write.kind())) {
            (Write::Set { kind, key, sets, if_absent: None }, Some(o)) if !is_group(&w.write) => Some(Write::Set { kind: kind.clone(), key: key.iter().cloned().chain([o]).collect(), sets: sets.clone(), if_absent: None }),
            (Write::Delete { kind, key, if_present }, Some(o)) if !is_group(&w.write) => Some(Write::Delete { kind: kind.clone(), key: key.iter().cloned().chain([o]).collect(), if_present: *if_present }),
            _ => None,
        };
        stmts.push((w.write.clone(), if is_group(&w.write) { group_sql(&pg, &w.write)? } else { write_sql(&pg, pinned.as_ref().unwrap_or(&w.write))? }));
    }
    // one statement per record: sets of one record that follow each other with no other write of
    // its kind between them are one `UPDATE`. A share raised or lowered by
    // a computed amount (`share = share + d`, a rebalance) under a pool's bound (`used <= share`,
    // `kept_by_take`) lands only where the new share still covers the uses (`share + d >= used`,
    // read at the landing, under the row lock the `UPDATE` takes); else a re-check failure, a retry
    // (which takes the landing's locks, the parts' row locks among them, before reading): the
    // table's CHECK never fires
    let stmts: Vec<(Write, String)> = stmts
        .into_iter()
        .map(|(w, sql)| {
            let Write::Set { kind, sets, if_absent: None, .. } = &w else { return (w, sql) };
            let tail = format!("; IF NOT FOUND THEN RAISE EXCEPTION 'unappliable:{kind}'; END IF;");
            for (g, alts, _) in guarantees.iter().filter(|(g, _, _)| g.on.name == kind.as_str()) {
                let Some(info) = kind_info(kind) else { continue };
                for (used, _) in info.fields.iter() {
                    for (share, _) in info.fields.iter() {
                        if used == share || !kept_by_take(alts, used, share) {
                            continue;
                        }
                        let lhs = format!("{} = {} + ", q(share), q(share));
                        let (Some(at), true) = (sql.find(&lhs), sets.iter().any(|(f, e)| f == share && matches!(e, Expr::Bin { op: BinOp::Add, .. }))) else { continue };
                        let rest = &sql[at + lhs.len()..];
                        let end = rest.find(|c| c == ',' || c == ' ').unwrap_or(rest.len());
                        let d = &rest[..end];
                        if let Some(head) = sql.strip_suffix(&tail) {
                            return (w.clone(), format!("{head} AND {} + {d} >= {}; IF NOT FOUND THEN RAISE EXCEPTION 'recheck:{}: a share under its uses'; END IF;", q(share), q(used), g.name));
                        }
                    }
                }
            }
            (w, sql)
        })
        .collect();
    let (mut stmts, stmt_rows) = merge_sets(&pg, stmts)?;
    // a delete of a selection deletes exactly the records its lock pass locked: their keys are read
    // once into `_dwN`, before the locks; every lock of that selection takes the records named there
    // (`lockplan_sql::Captured`), and the `DELETE` deletes only those (of them, the ones that still
    // match). (Lean `SelectedValuedAtLanding`) the selection as it is once the locks are held: a
    // record that came to match between the capture and the lock pass means `_dwN` is not the
    // selection the writes apply to: a retry.
    let captured = lp::captured(&pg, &landed);
    let mut dw_checks: Vec<String> = Vec::new();
    for c in &captured {
        let del = format!("DELETE {};", c.from());
        for st in stmts.iter_mut() {
            if *st == del {
                // the locked set, and the records this landing wrote itself
                *st = format!("DELETE FROM {} d WHERE ({} = ANY({}) OR d.xmin::text::int8 = txid_current() % 4294967296) AND ({});", c.table, c.ktext, c.var, c.pred);
            }
        }
        dw_checks.push(format!("IF ARRAY(SELECT {} AS x {} ORDER BY x) IS DISTINCT FROM ARRAY(SELECT x FROM unnest({}) x ORDER BY x) THEN RAISE EXCEPTION 'recheck:selection:{}'; END IF;", c.ktext, c.from(), c.var, c.kind));
    }
    // one write replacing a child kind's whole selection by rows that carry a parent key (the
    // delete and the re-inserts of one `replace_all`, at one trace site), with the parent's version
    // bumped by exactly those parent values: run the three per parent, in this one landing (no
    // extra round trip), the delete pinned on the parent: the exported body names one parent per
    // item, so the store must delete per parent (an unpinned delete over every parent's rows would
    // make that body an over-claim). The rule is stated from the write shape, so every deed with it
    // gets it.
    let folded = per_parent_loop(&pg, &landed, &stmt_rows, &mut stmts)?;
    // each record held by its write's condition: the condition joins the `UPDATE`'s `WHERE`, its
    // re-checks go, and the plan takes no row lock of its own on it (`StoreView::held_by_write`);
    // kept as they were where the statement is not found
    let mut write_held: Vec<(String, String)> = Vec::new();
    let mut recs: BTreeMap<String, Vec<&(usize, String, String, Vec<String>)>> = BTreeMap::new();
    for m in &moved {
        recs.entry(m.1.clone()).or_default().push(m);
    }
    for (rk, ms) in recs {
        let (kind, table, kw) = {
            let mut p = rk.splitn(3, '\u{1}');
            (p.next().unwrap_or_default().to_string(), p.next().unwrap_or_default().to_string(), p.next().unwrap_or_default().to_string())
        };
        let tail = format!(" WHERE {kw}; IF NOT FOUND THEN RAISE EXCEPTION 'unappliable:{kind}'; END IF;");
        let hits: Vec<usize> = stmts.iter().enumerate().filter(|(_, x)| x.starts_with(&format!("UPDATE {table} SET ")) && x.ends_with(&tail)).map(|(i, _)| i).collect();
        let [i] = hits.as_slice() else { continue };
        let conds: Vec<&str> = ms.iter().map(|m| m.2.as_str()).filter(|c| !c.is_empty()).collect();
        let label = questions[ms[0].0].label.clone().unwrap_or_else(|| format!("q@{}", questions[ms[0].0].at));
        let head = &stmts[*i][..stmts[*i].len() - tail.len()];
        let more = if conds.is_empty() { String::new() } else { format!(" AND {}", conds.join(" AND ")) };
        stmts[*i] = format!("{head} WHERE {kw}{more}; IF NOT FOUND THEN RAISE EXCEPTION 'recheck:{}'; END IF;", label.replace('\'', "''"));
        let gone: Vec<&String> = ms.iter().flat_map(|m| m.3.iter()).collect();
        checks.retain(|c| !gone.contains(&c));
        write_held.push((table, kw));
    }

    // the locks: the path's plan, rendered for this landing
    let input = lockplan::PathIn { deed, path: 0, decides_in, asked, locks: claims, writes, concrete: true, guarding, covered: &narrow };
    let store = lp::PgStore { keeper, held: write_held.clone() };
    let plan = lockplan::path_plan(ix, dep, &store, &input)?;
    let mut lock_sets = lp::render_landing(&pg, writes, &landed, &captured, &plan)?;
    lock_sets.write_held = write_held;

    // The guarantees' clauses, tested after the writes (`Clause { test: After(..), code }`), on the
    // records the writes can change (scoped by the written record's link to them), each locked.
    // (select of the keys, the test after them)
    let mut clauses: Vec<(String, String)> = Vec::new();
    if mode != Protect::Bare {
        for (g, alts, depth) in guarantees {
            for w in &landed {
                if !alts.iter().flatten().any(|l| crate::checks_touches(ix, &l.atom, l.answer, w)) {
                    continue;
                }
                // a pool's take keeps its pool's bound by its own clause
                if matches!(&w.write, Write::Take { used, share, .. } if kept_by_take(alts, used, share)) {
                    continue;
                }
                // a pool's give-back lowers `used` only: it keeps `used <= share`
                if matches!(&w.write, Write::Set { kind, sets, if_absent: None, .. } if kind == g.on.name && mithaq_planner::lowers_only(alts, sets)) {
                    continue;
                }
                let alias = "g";
                let sel = SelRef { kind: g.on.name.into(), depth: *depth, site: g.name.into(), pred: alts.clone(), order: vec![], limit: None, within: None, lock_by: vec![] };
                let holds = pg.pred(&sel, alias).ok_or("guarantee sql")?;
                let scope = clause_scope(&pg, g, alts, *depth, &w.write).unwrap_or_else(|| "true".into());
                let t = pg.table(g.on.name);
                // the clause's records are held by a key lock every writer that can change them
                // takes (not a row lock: a reader's shared row lock on them would deadlock it); the
                // keys selected and sorted first, then locked in that order
                let keys = format!(
                    "SELECT DISTINCT hashtext(concat_ws('|', 'clause', {}, {})) AS ck FROM {t} {alias} WHERE {scope} ORDER BY ck",
                    quote(g.name),
                    clause_group(g, alts, *depth).iter().map(|k| format!("{alias}.{}::text", q(k))).collect::<Vec<_>>().join(", ")
                );
                let test = format!("IF EXISTS (SELECT 1 FROM {t} {alias} WHERE {scope} AND ({holds}) IS NOT TRUE) THEN RAISE EXCEPTION 'clause:{}'; END IF;", g.refuses);
                if !clauses.contains(&(keys.clone(), test.clone())) {
                    clauses.push((keys, test));
                }
            }
        }
    }
    let clause_lines = |take: Take| -> Vec<String> { clauses.iter().map(|(keys, test)| format!("{}\n  {test}", lp::take_keys_of(keys, take))).collect() };
    let mut body = Vec::new();
    // The key is checked at the landing's commit instead: a real duplicate still refuses.
    let mut updated: BTreeMap<&str, usize> = BTreeMap::new();
    for w in &landed {
        if let Write::Set { kind, if_absent: None, .. } = &w.write {
            // a group: any number of records, as two
            *updated.entry(kind.as_str()).or_default() += if is_group(&w.write) { 2 } else { 1 };
        }
    }
    if updated.values().any(|n| *n > 1) {
        body.push("SET CONSTRAINTS ALL DEFERRED;".to_string());
    }
    // the records read by their keys, each into its variable: before the key locks that name their
    // stored values, and again once the row locks are held (what the re-checks compare), each
    // record once per point
    let vars = pg.vars.as_ref().map(|v| v.borrow().clone()).unwrap_or_default();
    let uses = |n: usize, lines: &[String]| lines.iter().any(|l| l.contains(&format!("r{n}.\"")));
    let read_into = |n: usize| format!("SELECT * INTO r{n} FROM {} WHERE {};", vars[n - 1].0, vars[n - 1].1);
    // every key lock in one pass, in one order of their ids: the per-record keys of a selection
    // are parts of that pass (`scans`), the shared keys with the exclusive (a lock taken out of that
    // order waits while holding a later one: a deadlock, which Postgres finds after a second)
    let (adv_lines, one_pass) = lp::lock_pass(&lock_sets.adv, &lock_sets.shared, &lock_sets.scans, Take::Wait);
    let (try_lines, _) = lp::lock_pass(&lock_sets.adv, &lock_sets.shared, &lock_sets.scans, Take::Try);
    let looped = one_pass || lock_sets.adv.len() > 1 || lock_sets.shared.len() > 1 || !clauses.is_empty();
    let dw_lines: Vec<String> = captured.iter().map(|c| format!("{} := ARRAY(SELECT {} {});", c.var, c.ktext, c.from())).collect();
    let pre_n: Vec<usize> = (1..=vars.len()).filter(|n| uses(*n, &adv_lines) || uses(*n, &dw_lines)).collect();
    let mut pre: Vec<String> = pre_n.iter().map(|n| read_into(*n)).collect();
    pre.extend(dw_lines.iter().cloned());
    // a hold between the early reads and the locks they key
    let held_after_pre = HOLD_AFTER_PRE.with(|h| h.borrow_mut().take_if(|(d, _)| d == deed).map(|x| x.1));
    let pre_of = |take: Take| -> Vec<String> { pre.iter().cloned().chain(held_after_pre.map(|k| lp::take_key(&format!("{k}::int8"), true, take))).collect() };
    let mut seen = std::collections::BTreeSet::new();
    let checks: Vec<String> = checks.into_iter().filter(|c| seen.insert(c.split(" THEN RAISE").next().unwrap_or(c).to_string())).map(|c| record_present(&c, &vars)).collect();
    let later: Vec<String> = checks.iter().chain(stmts.iter()).chain(clause_lines(Take::Wait).iter()).cloned().collect();
    let mut post: Vec<String> = Vec::new();
    let mut same_keys: Vec<String> = Vec::new();
    for n in 1..=vars.len() {
        if pre_n.contains(&n) {
            let mut fs: BTreeSet<String> = BTreeSet::new();
            let tag = format!("r{n}.\"");
            for l in &adv_lines {
                for (i, _) in l.match_indices(&tag) {
                    let rest = &l[i + tag.len()..];
                    if i > 0 && l.as_bytes()[i - 1].is_ascii_alphanumeric() {
                        continue;
                    }
                    if let Some(e) = rest.find('"') {
                        fs.insert(rest[..e].to_string());
                    }
                }
            }
            if let Some(k0) = key_order(&pg, &vars[n - 1].0, "") {
                fs.extend(k0.split(", ").map(|c| c.trim_matches('"').to_string()));
            }
            let side = |v: &str| fs.iter().map(|f| format!("{v}.{}", q(f))).collect::<Vec<_>>().join(", ");
            post.push(format!("_p{n} := r{n};"));
            post.push(read_into(n));
            same_keys.push(format!("IF ROW({}) IS DISTINCT FROM ROW({}) THEN RAISE EXCEPTION 'recheck:lock_key'; END IF;", side(&format!("r{n}")), side(&format!("_p{n}"))));
        } else if uses(n, &later) {
            post.push(read_into(n));
        }
    }
    // a per-record key lock whose value is read through another record (a join pin: `(SELECT..`)
    for sc in lock_sets.scans.iter().filter(|sc| sc.contains("(SELECT ")) {
        same_keys.push(format!("IF EXISTS (SELECT 1 FROM ({sc}) z(x, s) WHERE x IS NOT NULL AND NOT EXISTS (SELECT 1 FROM pg_locks l WHERE l.locktype = 'advisory' AND l.pid = pg_backend_pid() AND l.granted AND l.objid::int8 = (x::int8 & 4294967295) AND (l.classid::int8 = 0) = (x >= 0))) THEN RAISE EXCEPTION 'recheck:lock_key'; END IF;"));
    }
    post.extend(same_keys);
    post.extend(dw_checks);
    let mut row_lines: Vec<String> = lp::sorted_row_locks(&pg, &lock_sets.rows);
    row_lines.extend(lock_sets.extra.iter().cloned());

    let mut decls: Vec<String> = (1..=vars.len()).map(|n| format!("r{n} {}%ROWTYPE;", vars[n - 1].0)).collect();
    decls.extend(pre_n.iter().map(|n| format!("_p{n} {}%ROWTYPE;", vars[n - 1].0)));
    if looped {
        decls.push("_k int4;".into());
    }
    // the per-parent loop's variable, in the parent key's type
    if let Some(ty) = &folded {
        decls.push(format!("_pe {ty};"));
    }
    decls.extend(captured.iter().map(|c| format!("{} text[];", c.var)));
    if one_pass {
        decls.push("_s bool;".into());
    }
    // a pool's take: the part the store picked
    if stmts.iter().any(|s| s.contains("INTO _pick;")) {
        decls.push("_pick record;".into());
    }
    // the bells the landing rings once committed: (channel, payload) pairs
    let bells = stmts.iter().any(|s| s.starts_with(&format!("{BELLS} := ")));
    if bells {
        decls.push(format!("{BELLS} text[] := '{{}}';"));
    }
    if checks.iter().any(|c| c.contains(&format!("{AS_READ_VAR} -> "))) {
        decls.push(format!("{AS_READ_VAR} jsonb;"));
    }
    let declare = if decls.is_empty() { String::new() } else { format!("DECLARE {} ", decls.join(" ")) };
    // the records as read, for the set re-checks that compare their fields
    let as_read = format!("{AS_READ_VAR} -> ");
    let read_arg = checks.iter().any(|c| c.contains(&as_read)).then(|| format!("{AS_READ_VAR} := ({AS_READ_ARG})::jsonb;"));
    // the body, its key locks taken as `take` says
    let body_of = |take: Take| -> Vec<String> {
        let mut b = body.clone();
        b.extend(pre_of(take));
        b.extend(match take {
            Take::Wait => adv_lines.iter(),
            Take::Try => try_lines.iter(),
        }.cloned());
        b.extend(row_lines.iter().cloned());
        b.extend(post.iter().cloned());
        b.extend(read_arg.iter().cloned());
        b.extend(checks.iter().cloned());
        b.extend(stmts.iter().cloned());
        b.extend(clause_lines(take));
        b
    };
    let (body, try_body) = (body_of(Take::Wait), body_of(Take::Try));
    // the locks alone (taken before reading on a retry): one `DO` block, the same sorted pass as
    // the landing's
    let lock_lines: Vec<String> = pre_of(Take::Wait).into_iter().chain(adv_lines.iter().cloned()).chain(row_lines.iter().cloned()).collect();
    let locks_sql: Vec<String> = if lock_lines.is_empty() { vec![] } else { vec![format!("DO $$ {declare}BEGIN\n  {}\nEND $$", lock_lines.join("\n  "))] };
    let ring_inside = if bells { format!("\n  FOR _b IN 1 .. coalesce(array_length({BELLS}, 1), 0) BY 2 LOOP PERFORM pg_notify({BELLS}[_b], {BELLS}[_b + 1]); END LOOP;") } else { String::new() };
    let do_declare = if bells { format!("{declare}_b int4; ") } else { declare.clone() };
    let do_block = |b: &[String]| if b.is_empty() { String::new() } else { format!("DO $$ {do_declare}BEGIN\n  {}{ring_inside}\nEND $$;", b.join("\n  ")) };
    Ok(Landing {
        sql: do_block(&body),
        try_sql: do_block(&try_body),
        owed,
        locks_sql,
        rechecks,
        covered: left,
        declare: decls.join(" "),
        body: body.join("\n  "),
        try_body: try_body.join("\n  "),
        lock_sets,
        plan,
    })
}

/// Fold the per-parent statements of one landing into a `FOR` loop over the distinct parent keys of
/// the rows re-inserted, the shape stated from the writes and never from a deed, kind or table
/// name:
/// - a delete by scan of a child kind `c` (one `replace_all`'s whole selection),
/// - the rows the same write re-inserts, at the delete's trace site: one group insert (each field a
///   list, one value per row) or a run of one-row inserts, rendered as one `unnest` statement whose
///   first column is the row's parent key (`c`'s field 0), or, for a single row (or a row with an
///   array column, which `unnest` cannot carry), the `VALUES` statement itself: one row goes inside
///   the loop (which then has one iteration), many such rows stay after it,
/// - the parent's bump, of a kind other than `c`: one group `set` of `v = v + u.v` on one key
///   field, or a run of per-record `set v = v + 1` on one key field, whose key values, as a set,
///   are exactly the distinct parent values of those rows (the same fold's parent list). "Keyed by
///   the same values" is that set equality, both sides read from the writes themselves (`wval` of
///   each row's field-0 value and of each bump key). The loop pins the delete to one parent (`d."p"
///   = _pe`) and the re-insert to that parent's rows; the group bump is folded into the same
///   iteration (`u."k" = _pe`), the per-record bumps already name one parent each and stay where
///   they are. A `replace_all` whose closure can drop a parent's last row would leave that row
///   undeleted: the one case this leaves to the deed (here the landing re-checks that no parent's
///   whole list is removed). `Ok(None)`: the landing does not have the shape, nothing folded —
///   never an error for a shape this does not recognise. Returns the loop variable's SQL type.
fn per_parent_loop(pg: &Pg, landed: &[&W], sources: &[Vec<Write>], stmts: &mut Vec<String>) -> Result<Option<String>, String> {
    let Some(del) = landed.iter().find(|w| matches!(w.write, Write::DeleteWhere { .. })) else { return Ok(None) };
    let Write::DeleteWhere { sel } = &del.write else { unreachable!() };
    let c = sel.kind.clone();
    let t = pg.table(&c);
    let Some(info) = kind_info(&c) else { return Ok(None) };
    // the rows the same write re-inserts: one group insert, or a run of one-row inserts
    let ins: Vec<&Write> = landed.iter().filter(|w| w.at == del.at && matches!(&w.write, Write::Insert { kind, .. } if *kind == c)).map(|w| &w.write).collect();
    let Some(first) = ins.first() else { return Ok(None) };
    let Write::Insert { fields, .. } = first else { unreachable!() };
    let Some((p, pe)) = fields.first() else { return Ok(None) };
    if !info.fields.iter().any(|(f, _)| *f == p.as_str()) || ins.iter().any(|w| !matches!(w, Write::Insert { fields, .. } if fields.first().is_some_and(|(f, _)| f == p))) {
        return Ok(None);
    }
    let group = ins.len() == 1 && is_group(first);
    // the rows' parent values: the group's list, or each row's value
    let row_vals: Vec<Value> = if group {
        let Some(Value::List(vs)) = wval(pe) else { return Ok(None) };
        vs
    } else {
        let mut vs = Vec::with_capacity(ins.len());
        for w in ins.iter().copied() {
            let Write::Insert { fields, .. } = w else { unreachable!() };
            let Some(v) = fields.first().and_then(|(_, e)| wval(e)) else { return Ok(None) };
            vs.push(v);
        }
        vs
    };
    if row_vals.is_empty() || row_vals.iter().any(|v| matches!(v, Value::Null | Value::List(_))) {
        return Ok(None);
    }
    // the distinct parent values, as a set
    let distinct = |vs: &[Value]| -> Vec<Value> {
        let mut out: Vec<Value> = Vec::new();
        for v in vs {
            if !out.iter().any(|x| x == v) {
                out.push(v.clone());
            }
        }
        out
    };
    let same_set = |vs: &[Value]| -> bool {
        let (da, db) = (distinct(&row_vals), distinct(vs));
        da.len() == db.len() && da.iter().all(|v| db.contains(v))
    };
    // the bump: one group set, or a run of per-record ones, keyed by exactly those parents
    fn bump_set<'a>(w: &'a Write, c: &str) -> Option<(String, String, &'a Expr)> {
        match w {
            Write::Set { kind: pk, key, sets, if_absent: None } if pk != c && key.len() == 1 && sets.len() == 1 => match &sets[0].1 {
                Expr::Bin { op: BinOp::Add, l, .. } if **l == Expr::Old => Some((pk.clone(), key[0].0.clone(), &key[0].1)),
                _ => None,
            },
            _ => None,
        }
    }
    let mut group_bump: Option<(&W, usize, String, String)> = None;
    let mut per_bumps: Vec<(String, String, Value)> = Vec::new();
    for w in landed {
        let Some((pk, kcol, ke)) = bump_set(&w.write, &c) else { continue };
        if is_group(&w.write) {
            let Some(Value::List(vs)) = wval(ke) else { continue };
            if vs.iter().any(|v| matches!(v, Value::Null | Value::List(_))) || !same_set(&vs) {
                continue;
            }
            let Some(at) = sources.iter().position(|rs| rs.len() == 1 && rs[0] == w.write) else { continue };
            group_bump = Some((*w, at, pk.clone(), kcol));
            break;
        }
        let Some(v) = wval(ke) else { continue };
        if matches!(v, Value::Null | Value::List(_)) {
            continue;
        }
        per_bumps.push((pk.clone(), kcol, v));
    }
    // the group bump is the one the loop folds; without it the per-record bumps must name the parents
    let (pk, kcol) = match &group_bump {
        Some((bw, _, pk, kcol)) => {
            let Write::Set { kind: k, .. } = &bw.write else { unreachable!() };
            if *k != *pk {
                return Ok(None);
            }
            (pk.clone(), kcol.clone())
        }
        None => {
            let Some((pk, kcol, _)) = per_bumps.first() else { return Ok(None) };
            if per_bumps.iter().any(|(p2, k2, _)| p2 != pk || k2 != kcol) || !same_set(&per_bumps.iter().map(|(_, _, v)| v.clone()).collect::<Vec<_>>()) {
                return Ok(None);
            }
            (pk.clone(), kcol.clone())
        }
    };
    // the statements, each decoded from the one the landing rendered for it
    let Some(del_at) = del_at_of(sources, del) else { return Ok(None) };
    let prefix = format!("DELETE FROM {t} d WHERE ");
    let Some(rest) = stmts[del_at].strip_prefix(&prefix) else { return Ok(None) };
    let Some(ins_at) = sources.iter().position(|rs| rs.len() == ins.len() && rs.iter().zip(&ins).all(|(a, b)| a == *b)) else { return Ok(None) };
    // the re-insert as one `unnest` of its rows (a group insert, or a run of one-row inserts that
    // `merge_sets` unnested). One row has no `unnest` (`VALUES (..)`), nor has a row with an array
    // column: one row runs in the loop's one iteration, many rows stay after the loop (they carry
    // their own values; the delete and the bump are what name the parent they are pinned by).
    let parts = unnest_insert_parts(&stmts[ins_at], &t).filter(|(cols, arrays)| cols.first() == Some(&q(p)) && cols.len() == info.fields.len() && arrays.len() == cols.len());
    let (ins_sql, src) = match (&parts, ins.len()) {
        (Some((cols, arrays)), _) => {
            let aliased = format!("unnest({}) AS z({})", arrays.join(", "), cols.join(", "));
            (Some(format!("INSERT INTO {t} ({}) SELECT * FROM {aliased} WHERE z.{} = _pe;", cols.join(", "), q(p))), format!("SELECT DISTINCT z.{} FROM {aliased} WHERE z.{} IS NOT NULL", q(p), q(p)))
        }
        (None, 1) => (Some(stmts[ins_at].clone()), format!("SELECT {} AS x", col_lit(&pk, &kcol, &row_vals[0]))),
        (None, _) => (None, format!("SELECT DISTINCT x FROM (VALUES {}) z(x)", distinct(&row_vals).iter().map(|v| format!("({})", col_lit(&pk, &kcol, v))).collect::<Vec<_>>().join(", "))),
    };
    let inside = ins_sql.is_some();
    let ins_line = ins_sql.as_ref().map(|x| format!("  {x}\n")).unwrap_or_default();
    let del_sql = format!("{prefix}d.{} = _pe AND {rest}", q(p));
    let folded = match &group_bump {
        Some((_, upd_at, _, _)) => {
            let pt = pg.table(&pk);
            let Some((guard, set)) = stmts[*upd_at].split_once(&format!("UPDATE {pt} SET ")) else { return Ok(None) };
            let Some(set) = set.strip_suffix(';') else { return Ok(None) };
            if !set.contains(&format!(" WHERE {pt}.{} = u.{}", q(&kcol), q(&kcol))) {
                return Ok(None);
            }
            let f = format!("{guard}FOR _pe IN {src} LOOP\n  {del_sql}\n{ins_line}  UPDATE {pt} SET {set} AND u.{} = _pe;\nEND LOOP;", q(&kcol));
            stmts[*upd_at].clear();
            f
        }
        None => format!("FOR _pe IN {src} LOOP\n  {del_sql}\n{ins_line}END LOOP;"),
    };
    stmts[del_at] = folded;
    if inside {
        stmts[ins_at].clear();
    }
    stmts.retain(|s| !s.is_empty());
    let ty = array_ty(ty_of(&pk, &kcol));
    Ok(Some(ty.trim_end_matches("[]").to_string()))
}

/// An `INSERT INTO t (cols) SELECT * FROM unnest(arrays);` statement's columns and value arrays
/// (`None`: another form, not the one record-per-parent rows render as).
fn unnest_insert_parts(sql: &str, t: &str) -> Option<(Vec<String>, Vec<String>)> {
    let (cols, arrays) = sql.strip_prefix(&format!("INSERT INTO {t} ("))?.split_once(") SELECT * FROM unnest(")?;
    let arrays = arrays.strip_suffix(");")?;
    let cols: Vec<String> = cols.split(", ").map(String::from).collect();
    let arrays: Vec<String> = arrays.split(", ").map(String::from).collect();
    (cols.len() == arrays.len()).then_some((cols, arrays))
}

/// The landing statement of a `DeleteWhere` write (its one row in `sources`).
fn del_at_of(sources: &[Vec<Write>], del: &W) -> Option<usize> {
    sources.iter().position(|rs| rs.len() == 1 && rs[0] == del.write)
}

/// A re-check that tests a field of a record read by its key (`rN."f"`)
/// also requires the record: `SELECT.. INTO rN` on a missing row leaves every field NULL, so
/// `rN."submitted_at" IS NULL` would pass on a deleted record. OR rN."<key>" IS NULL` raises.
fn record_present(check: &str, vars: &[(String, String)]) -> String {
    let Some(at) = check.find(" THEN RAISE") else { return check.to_string() };
    let Some(cond) = check[..at].strip_prefix("IF ") else { return check.to_string() };
    let mut absent: Vec<String> = Vec::new();
    for (n, (_, kw)) in vars.iter().enumerate() {
        let tag = format!("r{}.\"", n + 1);
        let used = cond.match_indices(&tag).any(|(i, _)| i == 0 || !cond.as_bytes()[i - 1].is_ascii_alphanumeric());
        // the key's first column, as the read's own condition names it
        let k0 = kw.strip_prefix('"').and_then(|r| r.find('"').map(|e| &r[..e]));
        if let (true, Some(k0)) = (used, k0) {
            absent.push(format!("r{}.{} IS NULL", n + 1, q(k0)));
        }
    }
    if absent.is_empty() {
        return check.to_string();
    }
    format!("IF ({cond}) OR {}{}", absent.join(" OR "), &check[at..])
}

/// The key columns of the table `t` (`alias."id"`), for an `ORDER BY` that takes its
/// rows' locks in key order.
pub(crate) fn key_order(pg: &Pg, t: &str, alias: &str) -> Option<String> {
    let kind = pg.keeper.tables.iter().find(|(_, tt)| **tt == t).map(|(k, _)| *k)?;
    let info = kind_info(kind)?;
    let a = if alias.is_empty() { String::new() } else { format!("{alias}.") };
    Some(info.key.iter().map(|c| format!("{a}{}", q(c))).collect::<Vec<_>>().join(", "))
}

thread_local! {
    /// The next landing of a deed built on this thread holds, after its early reads and before its
    /// locks, on a shared advisory key a race test holds: (deed, key).
    static HOLD_AFTER_PRE: std::cell::RefCell<Option<(String, i64)>> = const { std::cell::RefCell::new(None) };
}


pub fn hold_after_pre(deed: &str, key: i64) {
    HOLD_AFTER_PRE.with(|h| *h.borrow_mut() = Some((deed.to_string(), key)));
}

thread_local! {
    /// (a race test's switch) The next landings of a deed built on this thread drop one named
    /// re-check (`recheck:<label>`): (deed, label). A race its other re-checks would hide is shown
    /// on the one the test means to watch.
    static SKIP_RECHECK: std::cell::RefCell<Option<(String, String)>> = const { std::cell::RefCell::new(None) };
}

pub fn skip_recheck(deed: &str, label: &str) {
    SKIP_RECHECK.with(|h| *h.borrow_mut() = Some((deed.to_string(), label.to_string())));
}

pub fn skip_recheck_off() {
    SKIP_RECHECK.with(|h| *h.borrow_mut() = None);
}

fn skipped_recheck(deed: &str, label: &str) -> bool {
    SKIP_RECHECK.with(|h| h.borrow().as_ref().is_some_and(|(d, l)| d == deed && l == label))
}

thread_local! {
    /// Written values given apart from their expressions (by the expression's address): a landing
    /// rendered with stand-in values for the runtime's compiled landing.
    static WVALS: std::cell::RefCell<std::collections::HashMap<usize, Value>> = Default::default();
}



/// Render with these written values (by the address of each written expression).
pub fn with_written_values<R>(m: std::collections::HashMap<usize, Value>, f: impl FnOnce() -> R) -> R {
    WVALS.with(|w| *w.borrow_mut() = m);
    let r = f();
    WVALS.with(|w| w.borrow_mut().clear());
    r
}

/// A written value: given apart, else its expression's.
pub(crate) fn wval(e: &Expr) -> Option<Value> {
    WVALS.with(|w| w.borrow().get(&(e as *const Expr as usize)).cloned()).or_else(|| e.val())
}

/// (Lean `ReadsAfterLocks`) A question that reads a field of a record found by its key is `Safe`
/// (or kept by the difference way) when no write sets that field; but where some write deletes a
/// record of the kind and some write inserts one, the record can be replaced under the same key
/// between the read and the landing: the field changes with no write setting it, and a re-check of
/// the record's existence alone misses it. Such a question is guarded at the landing (held, and its
/// condition re-checked), as every other read is: the deletes and inserts of the kind are its
/// breakers.
pub(crate) fn replaced(ix: &Index, atom: &Atom, v: Verdict) -> Verdict {
    if !matches!(v, Verdict::Safe | Verdict::Difference { .. }) {
        return v;
    }
    let mut leaves = Vec::new();
    for e in atom.exprs() {
        deep_leaves(e, &mut leaves);
    }
    let mut breakers = BTreeSet::new();
    for l in leaves {
        // a key field of the record read by that key: the key's value, whatever record holds it
        let Expr::Field { src: Src::Rec { kind, key }, field, .. } = l else { continue };
        if key.iter().any(|(c, _)| c == field) {
            continue;
        }
        let of = ix.of(kind);
        let removes = |w: &WKind| matches!(w, WKind::Delete | WKind::DeleteWhere { .. }) || matches!(w, WKind::Any { op, .. } if op.contains("delete") || op == "replace_all" || op == "?");
        let inserts = |w: &WKind| matches!(w, WKind::Insert { .. }) || matches!(w, WKind::Any { op, .. } if !op.contains("delete") && op != "set");
        if of.iter().any(|f| removes(&f.what)) && of.iter().any(|f| inserts(&f.what)) {
            breakers.extend(of.iter().filter(|f| removes(&f.what) || inserts(&f.what)).map(|f| format!("{}@{}", f.deed, f.at)));
        }
    }
    if breakers.is_empty() {
        return v;
    }
    let scope = if atom.exprs().iter().any(|x| has_opaque(x)) { Scope::Opaque } else { Scope::Row };
    Verdict::Guard { scope, breakers }
}

/// A re-check: `failed` raises the premise's label. The label is the exception's text (the runtime
/// reads `recheck:` to retry); one condition is sent once, whatever its label. The questions a
/// landing can hold by its own conditional write: by question index, the record (`kind \u{1} table
/// \u{1} key`) and the condition on its row (empty: existence only). A question qualifies where the
/// checker guards it by the row (`Scope::Row`), it reads only the fields of a declared state
/// machine of one record read by its key (or asks that record exists), and the landing sets that
/// record's machine fields (a transition); the record qualifies where no other guarded question or
/// claim reads it.
#[allow(clippy::too_many_arguments)]
fn write_guards(ix: &Index, dep: &Deployment, deed: &str, decides_in: &str, questions: &[Asked], writes: &[W], landed: &[&W], inserted: &BTreeSet<String>, claims: &[LockRef]) -> BTreeMap<usize, (String, String)> {
    let keeper = match dep.keeper(decides_in) {
        Some(k) => k,
        None => return BTreeMap::new(),
    };
    let pg = Pg { keeper, vars: None, ix: Some(ix) };
    let machines = mithaq::inspect::machines();
    let state_fields = |kind: &str| -> Vec<&'static str> { machines.iter().filter(|m| m.kind == kind).flat_map(|m| m.field_names()).collect() };
    let rk = |kind: &str, key: &[(String, Expr)]| pg.key_where(kind, key, "").map(|k| format!("{kind}\u{1}{}\u{1}{k}", pg.table(kind)));
    // the records the landing sets a state field of, by their key
    let mut set: BTreeSet<String> = BTreeSet::new();
    for w in landed {
        if let Write::Set { kind, key, sets, if_absent: None } = &w.write {
            let sf = state_fields(kind);
            if !is_group(&w.write) && sets.iter().any(|(f, _)| sf.contains(&f.as_str())) {
                set.extend(rk(kind, key));
            }
        }
    }
    if set.is_empty() {
        return BTreeMap::new();
    }
    let mut ok: BTreeMap<usize, (String, String)> = BTreeMap::new();
    let mut blocked: BTreeSet<String> = BTreeSet::new();
    for c in claims {
        blocked.extend(rk(&c.kind, &c.key));
    }
    for (qi, a) in questions.iter().enumerate() {
        let v = ix.gapped(deed, a, replaced(ix, &a.atom, ix.verdict_store_for(deed, &a.atom, a.answer, writes, inserted)));
        let Verdict::Guard { scope, .. } = v else { continue };
        let mut deep = Vec::new();
        for e in a.atom.exprs() {
            deep_leaves(e, &mut deep);
        }
        let mut reads: BTreeSet<String> = BTreeSet::new();
        let mut only_state = true;
        for l in &deep {
            match l {
                Expr::Field { src: Src::Rec { kind, key }, field, .. } => {
                    reads.extend(rk(kind, key));
                    only_state &= state_fields(kind).contains(&field.as_str());
                }
                _ => only_state = false,
            }
        }
        for sel in sels_of(&a.atom) {
            only_state = false;
            reads.insert(format!("sel {}", sel.kind));
        }
        let cand = match &a.atom {
            Atom::Exists { kind, key } => {
                let r = rk(kind, key);
                reads.extend(r.clone());
                (a.answer == 0 && deep.is_empty() && scope == Scope::Row).then_some(r).flatten().map(|r| (r, String::new()))
            }
            atom if only_state && reads.len() == 1 && scope == Scope::Row => {
                let r = reads.iter().next().cloned().unwrap_or_default();
                let table = r.split('\u{1}').nth(1).unwrap_or_default().to_string();
                let mapped = atom.map(&|e| match e {
                    Expr::Field { src: Src::Rec { kind, .. }, field, val } => Some(Expr::Field { src: Src::Elem { kind: kind.clone(), depth: 9_999 }, field: field.clone(), val: val.clone() }),
                    _ => None,
                });
                pg.atom(&mapped, a.answer, &Ctx { elems: vec![(9_999, table)], current: true }).map(|c| (r, format!("({c}) IS TRUE")))
            }
            _ => None,
        };
        match cand {
            Some((r, c)) if set.contains(&r) => {
                ok.insert(qi, (r, c));
            }
            _ => blocked.extend(reads),
        }
    }
    ok.retain(|_, (r, _)| !blocked.contains(r));
    ok
}

fn check(failed: &str, label: &str) -> String {
    format!("IF {failed} THEN RAISE EXCEPTION 'recheck:{}'; END IF;", label.replace('\'', "''"))
}

/// Whether a declared scan entry's branch holds for this request: its own choice among an enum
/// input, read off `vals` (the request's value there). `true` where the guard names no input or
/// `vals` does not have it: the check is then kept (over-checking, never a claim the store does not
/// keep).
fn guard_holds(guard: &Option<mithaq_runtime::cx::SetGuard>, vals: &[(Expr, Value)]) -> bool {
    let Some((name, want)) = guard.as_ref().and_then(|g| g.input.as_ref()) else { return true };
    match vals.iter().find(|(e, _)| matches!(e, Expr::Input(n) if n == name)).map(|(_, v)| lit(v)) {
        Some(got) => got == quote(want),
        None => true,
    }
}

pub fn vals_text(v: &[(String, Value)]) -> String {
    serde_json::to_string(v).unwrap_or_default()
}

/// The guarantee's records a write can change: those its written record links to (a field of the
/// written kind equal to a field of the guarantee's record in the guarantee's predicate), or the
/// written record itself. The fields a guarantee's clause key is over: its group, the fields of its
/// record every selection the clause counts links by equality (`one_open_seat`: guest_id,
/// show_id), common to all of them; none: the record's key (one group per record). Two inserters
/// into an empty group then lock one key and their clause tests are serialized (keyed per record,
/// each locked only its own new record and missed the other's).
fn clause_group(g: &Guarantee, alts: &[Vec<Lit>], depth: u32) -> Vec<String> {
    fn find(e: &Expr, depth: u32, out: &mut Vec<BTreeSet<String>>) {
        match e {
            Expr::Agg { sel, .. } | Expr::Field { src: Src::Aggregate { sel, .. }, .. } => {
                let mut common: Option<BTreeSet<String>> = None;
                for alt in &sel.pred {
                    let mut mine = BTreeSet::new();
                    for l in alt {
                        if let (Atom::Cmp { l: a, op: CmpOp::Eq, r: b }, 0) = (&l.atom, l.answer) {
                            for (x, y) in [(a, b), (b, a)] {
                                if let (Expr::Field { src: Src::Elem { depth: dx, .. }, .. }, Expr::Field { src: Src::Elem { depth: dy, .. }, field: fy, .. }) = (x, y) {
                                    if *dx == sel.depth && *dy == depth {
                                        mine.insert(fy.clone());
                                    }
                                }
                            }
                        }
                    }
                    common = Some(match common {
                        None => mine,
                        Some(c) => c.intersection(&mine).cloned().collect(),
                    });
                }
                out.push(common.unwrap_or_default());
            }
            Expr::Bin { l, r, .. } => {
                find(l, depth, out);
                find(r, depth, out)
            }
            _ => {}
        }
    }
    let mut found = Vec::new();
    for l in alts.iter().flatten() {
        for e in l.atom.exprs() {
            find(e, depth, &mut found);
        }
    }
    let mut group: Option<BTreeSet<String>> = None;
    for f in found {
        group = Some(match group {
            None => f,
            Some(c) => c.intersection(&f).cloned().collect(),
        });
    }
    match group {
        Some(c) if !c.is_empty() && true => c.into_iter().collect(),
        _ => g.on.key.iter().map(|k| k.to_string()).collect(),
    }
}

fn clause_scope(pg: &Pg, g: &Guarantee, alts: &[Vec<Lit>], depth: u32, w: &Write) -> Option<String> {
    let kind = w.kind();
    if kind == g.on.name {
        if let Write::Set { key, .. } | Write::Delete { key, .. } = w {
            return pg.key_where(kind, key, "g.");
        }
    }
    // links: (field of the written kind, field of the guarantee's record), per selection over the
    // written kind: the links every alternative of the selection has (a record of it matches one
    // alternative, so it holds them all); where each such selection has the same nonempty set, the
    // scope ANDs them (`g.guest_id =.. AND g.show_id =..`); otherwise the last link found, as
    // previously
    type Links = std::collections::BTreeSet<(String, String)>;
    fn find(e: &Expr, depth: u32, kind: &str, out: &mut Vec<(Links, Vec<(String, String)>)>) {
        match e {
            Expr::Agg { sel, .. } | Expr::Field { src: Src::Aggregate { sel, .. }, .. } => {
                let mut all = Vec::new();
                let mut common: Option<Links> = None;
                for alt in &sel.pred {
                    let mut mine = Links::new();
                    for l in alt {
                        if let Atom::Cmp { l: a, op: CmpOp::Eq, r: b } = &l.atom {
                            for (x, y) in [(a, b), (b, a)] {
                                if let (Expr::Field { src: Src::Elem { depth: dx, kind: kx }, field: fx, .. }, Expr::Field { src: Src::Elem { depth: dy, .. }, field: fy, .. }) = (x, y) {
                                    if *dx == sel.depth && *dy != sel.depth && *dy == depth && kx == kind {
                                        mine.insert((fx.clone(), fy.clone()));
                                        all.push((fx.clone(), fy.clone()));
                                    }
                                }
                            }
                        }
                    }
                    common = Some(match common {
                        None => mine,
                        Some(c) => c.intersection(&mine).cloned().collect(),
                    });
                }
                if sel.kind == kind {
                    out.push((common.unwrap_or_default(), all));
                }
            }
            Expr::Bin { l, r, .. } => {
                find(l, depth, kind, out);
                find(r, depth, kind, out)
            }
            _ => {}
        }
    }
    let mut found = Vec::new();
    for l in alts.iter().flatten() {
        for e in l.atom.exprs() {
            find(e, depth, kind, &mut found);
        }
    }
    let same = found.first().map(|f| f.0.clone()).filter(|c| !c.is_empty() && found.iter().all(|f| f.0 == *c));
    let links: Vec<(String, String)> = match same {
        Some(c) => c.into_iter().collect(),
        None => found.iter().flat_map(|f| f.1.iter()).last().cloned().into_iter().collect(),
    };
    let one = |(wf, gf): &(String, String)| -> Option<String> {
        // compared in the fields' own types
        let gty = ty_of(g.on.name, gf);
        let gcol = native_col(gty, &format!("g.{}", q(gf)));
        match w {
            Write::Insert { fields, .. } => {
                let e = &fields.iter().find(|(f, _)| f == wf)?.1;
                let v = e.val()?;
                // a group: the records any of its records links to (no record links to nothing)
                if let (true, Value::List(items)) = (is_each(e), &v) {
                    if items.contains(&Value::Null) {
                        return None;
                    }
                    return Some(format!("{gcol} = ANY({})", arr_lit(kind, wf, &v)?));
                }
                Some(if v == Value::Null { format!("{gcol} IS NULL") } else { format!("{gcol} = {}", col_lit(g.on.name, gf, &v)) })
            }
            Write::Set { key, .. } | Write::Delete { key, .. } => {
                let wcol = native_col(ty_of(kind, wf), &q(wf));
                Some(format!("{gcol} IN (SELECT {wcol} FROM {} WHERE {})", pg.table(kind), pg.key_where(kind, key, "")?))
            }
            _ => None,
        }
    };
    // each link narrows the records (a link with no SQL is left out: a wider scope)
    let parts: Vec<String> = links.iter().filter_map(one).collect();
    (!parts.is_empty()).then(|| parts.join(" AND "))
}

/// Sets of one record (same kind and key, no field set twice) with no other write of its kind
/// between them, as one `UPDATE`; inserts of one kind with the same fields, one after the other, as
/// one `INSERT.. VALUES (..), (..)`. The writes behind each statement come back beside it (a
/// record's merged sets as one, an `unnest` insert's rows in order), so a shape rule finds its
/// statements by structure, not text.
fn merge_sets(pg: &Pg, stmts: Vec<(Write, String)>) -> Result<(Vec<String>, Vec<Vec<Write>>), String> {
    let mut out: Vec<(Write, String)> = Vec::new();
    // the records each statement inserts, for `unnest`
    let mut rows: Vec<Vec<Write>> = Vec::new();
    // the keys an upsert merged so far holds (one statement may not update a record twice)
    let mut merged_keys: Vec<Vec<String>> = Vec::new();
    'next: for (w, s) in stmts {
        let rows_of = |w: &Write| match w {
            Write::Insert { kind, same: false, .. } => Some((kind.clone(), None)),
            // the owed work recorded with the landing
            Write::Message { kind, fields } if kind == "mithaq_outbox" && fields.is_empty() => Some((kind.clone(), None)),
            Write::Set { kind, key, if_absent: Some(_), .. } => Some((kind.clone(), Some(format!("{:?}", key.iter().map(|(_, e)| e.val()).collect::<Vec<_>>())))),
            _ => None,
        };
        if let (Some((kind, key)), Some((pw, prev))) = (rows_of(&w), out.last_mut()) {
            if let (Some((k2, _)), Some((head, vals, tail)), Some((h2, _, t2))) = (rows_of(pw), split_values(&s), split_values(prev)) {
                let keys = merged_keys.last_mut().expect("a key list per statement");
                let fresh = key.as_ref().is_none_or(|k| !keys.contains(k));
                if kind == k2 && head == h2 && tail == t2 && fresh {
                    let (h, v, t) = split_values(prev).map(|(h, v, t)| (h.to_string(), v.to_string(), t.to_string())).expect("split above");
                    *prev = format!("{h}{v}, {vals}{t}");
                    keys.extend(key);
                    rows.last_mut().expect("a row list per statement").push(w);
                    continue 'next;
                }
            }
        }
        if let Write::Set { kind, key, sets, if_absent: None } = &w {
            for i in (0..out.len()).rev() {
                match &out[i].0 {
                    Write::Set { kind: k2, key: key2, sets: s2, if_absent: None } if k2 == kind && key2 == key => {
                        if sets.iter().any(|(f, _)| s2.iter().any(|(g, _)| g == f)) {
                            break;
                        }
                        let merged = Write::Set { kind: kind.clone(), key: key.clone(), sets: s2.iter().chain(sets).cloned().collect(), if_absent: None };
                        out[i] = (merged.clone(), write_sql(pg, &merged)?);
                        rows[i] = vec![merged];
                        continue 'next;
                    }
                    other if other.kind() == kind => break,
                    _ => {}
                }
            }
        }
        merged_keys.push(rows_of(&w).and_then(|(_, k)| k).into_iter().collect());
        rows.push(vec![w.clone()]);
        out.push((w, s));
    }
    Ok(out.into_iter().zip(rows).map(|((_, s), rs)| (unnest(pg, &s, &rs).unwrap_or(s), rs)).unzip())
}

/// Several records inserted by one statement as `INSERT.. SELECT * FROM unnest(..)`: one array per
/// column, so the statement is the same whatever the number of records. `None` (the `VALUES` form
/// kept) for one record, the owed work, or a column whose values are arrays or durations.
fn unnest(pg: &Pg, sql: &str, rows: &[Write]) -> Option<String> {
    if rows.len() < 2 {
        return None;
    }
    let fields_of = |w: &Write| match w {
        Write::Insert { kind, fields, same: false, .. } => Some((kind.clone(), fields.clone())),
        Write::Set { kind, if_absent: Some(rec), .. } => Some((kind.clone(), rec.clone())),
        _ => None,
    };
    let (kind, first) = fields_of(&rows[0])?;
    let cols: Vec<&String> = first.iter().map(|(c, _)| c).collect();
    let mut arrays = Vec::new();
    for c in &cols {
        let ty = ty_of(&kind, c);
        let mut items = Vec::new();
        for w in rows {
            let (k, fs) = fields_of(w)?;
            if k != kind {
                return None;
            }
            let v = wval(&fs.iter().find(|(f, _)| f == *c)?.1)?;
            items.push(array_elem(ty, &v)?);
        }
        let cast = match cast_of(&kind, c) {
            Some(t) if t.ends_with("[]") => return None,
            Some(t) => format!("::text[]::{t}[]"),
            None => String::new(),
        };
        arrays.push(format!("{}::{}{cast}", quote(&format!("{{{}}}", items.join(","))), array_ty(ty)));
    }
    let (_, _, tail) = split_values(sql)?;
    let names: Vec<String> = cols.iter().map(|c| q(c)).collect();
    Some(format!("INSERT INTO {} ({}) SELECT * FROM unnest({}){tail}", pg.table(&kind), names.join(", "), arrays.join(", ")))
}

/// An insert's statement as its head (`INSERT INTO t (..) VALUES `), its rows (`(..), (..)`) and
/// its tail (`ON CONFLICT..;` or `;`).
fn split_values(s: &str) -> Option<(&str, &str, &str)> {
    let i = s.find(" VALUES (")? + " VALUES ".len();
    let mut depth = 0i32;
    let mut in_str = false;
    let mut end = None;
    let b = s.as_bytes();
    let mut j = i;
    while j < b.len() {
        match b[j] {
            b'\'' => in_str = !in_str,
            b'(' if !in_str => depth += 1,
            b')' if !in_str => {
                depth -= 1;
                if depth == 0 {
                    end = Some(j + 1);
                    // more rows follow: `, (`
                    if s[j + 1..].starts_with(", (") {
                        j += 3;
                        continue;
                    }
                    break;
                }
            }
            _ => {}
        }
        j += 1;
    }
    let end = end?;
    Some((&s[..i], &s[i..end], &s[end..]))
}

/// (public for `tests/f8/phase_f8h.rs`, which lands an insert or same on its three cases)
pub fn write_sql(pg: &Pg, w: &Write) -> Result<String, String> {
    let vals = |kind: &str, fs: &[(String, Expr)]| -> Result<(String, String), String> {
        let cols: Vec<String> = fs.iter().map(|(c, _)| q(c)).collect();
        let v: Result<Vec<String>, String> = fs.iter().map(|(c, e)| wval(e).map(|v| col_lit(kind, c, &v)).ok_or(format!("{kind}.{c}: no value"))).collect();
        Ok((cols.join(", "), v?.join(", ")))
    };
    let set_part = |kind: &str, c: &str, e: &Expr, target: &str| -> Result<String, String> {
        let ty = ty_of(kind, c);
        Ok(match e {
            // the operand through the written values (its own slot)
            Expr::Bin { op: BinOp::Add, l, r } if **l == Expr::Old => format!("{} = {target}{} + {}", q(c), q(c), lit(&wval(r).ok_or("add value")?)),
            // `GREATEST(col, v)`: `set_with(f, |old| old.max(v))`
            Expr::Bin { op: BinOp::Max, l, r } if **l == Expr::Old => format!("{} = GREATEST({target}{}, {})", q(c), q(c), typed_lit(ty, &wval(r).ok_or("max value")?)),
            // `set_with(f, |old| old.min(v))`
            Expr::Bin { op: BinOp::Min, l, r } if **l == Expr::Old => format!("{} = LEAST({target}{}, {})", q(c), q(c), typed_lit(ty, &wval(r).ok_or("min value")?)),
            other if other.mentions_old() => return Err(format!("{kind}.{c}: a relative write no store lands (the checker names its line)")),
            other => format!("{} = {}", q(c), col_lit(kind, c, &wval(other).ok_or(format!("{kind}.{c}: no value"))?)),
        })
    };
    Ok(match w {
        Write::Insert { kind, fields, same, on } => {
            let (c, v) = vals(kind, fields)?;
            let info = kind_info(kind).ok_or("a kind with no fields")?;
            let key = info.key.iter().map(|k| q(k)).collect::<Vec<_>>().join(", ");
            let t = pg.table(kind);
            if *same && !on.is_empty() {
                // `InsertOrNothing`: the store's unique key decides (its index)
                let on = unique_key(&pg, kind)?;
                format!("INSERT INTO {t} ({c}) VALUES ({v}) ON CONFLICT ({}) DO NOTHING;", on.iter().map(|f| q(f)).collect::<Vec<_>>().join(", "))
            } else if *same {
                // insert or same: `ON CONFLICT (key) DO NOTHING`, then, only where it did nothing,
                // the record under the key holds the other fields' values (a different record is
                // refused). A kind that is all key needs no check.
                let rest: Vec<String> = fields
                    .iter()
                    .filter(|(f, _)| !info.key.contains(&f.as_str()))
                    .filter_map(|(f, e)| wval(e).map(|v| if v == Value::Null { format!("{} IS NULL", q(f)) } else { format!("{} = {}", q(f), col_lit(kind, f, &v)) }))
                    .collect();
                let keyed: Option<Vec<String>> = info.key.iter().map(|k| fields.iter().find(|(f, _)| f == k).and_then(|(_, e)| wval(e)).map(|v| format!("{} = {}", q(k), col_lit(kind, k, &v)))).collect();
                let ins = format!("INSERT INTO {t} ({c}) VALUES ({v}) ON CONFLICT ({key}) DO NOTHING;");
                if rest.is_empty() {
                    ins
                } else {
                    format!("{ins} IF NOT FOUND AND NOT EXISTS (SELECT 1 FROM {t} WHERE {} AND {}) THEN RAISE EXCEPTION 'unappliable:{kind}'; END IF;", keyed.ok_or("insert key")?.join(" AND "), rest.join(" AND "))
                }
            } else {
                format!("INSERT INTO {} ({c}) VALUES ({v});", pg.table(kind))
            }
        }
        Write::Set { kind, key, sets, if_absent } => {
            let t = pg.table(kind);
            match if_absent {
                None => {
                    let parts: Result<Vec<String>, String> = sets.iter().map(|(c, e)| set_part(kind, c, e, "")).collect();
                    format!("UPDATE {t} SET {} WHERE {}; IF NOT FOUND THEN RAISE EXCEPTION 'unappliable:{kind}'; END IF;", parts?.join(", "), pg.key_where(kind, key, "").ok_or("set key")?)
                }
                Some(rec) => {
                    let (c, v) = vals(kind, rec)?;
                    let keys = key.iter().map(|(k, _)| q(k)).collect::<Vec<_>>().join(", ");
                    // a value the record inserts too is that column's `EXCLUDED` value (`points =
                    // t.points + EXCLUDED.points`): the statement is then the same for every record
                    // but its `VALUES`, and records one after another are one statement
                    let inserted = |c: &str, v: &Value| rec.iter().any(|(f, e)| f == c && wval(e).as_ref() == Some(v));
                    let parts: Result<Vec<String>, String> = sets
                        .iter()
                        .map(|(c, e)| {
                            let x = format!("EXCLUDED.{}", q(c));
                            Ok(match e {
                                Expr::Bin { op: BinOp::Add, l, r } if **l == Expr::Old && wval(r).is_some_and(|v| inserted(c, &v)) => format!("{} = {t}.{} + {x}", q(c), q(c)),
                                Expr::Bin { op: BinOp::Max, l, r } if **l == Expr::Old && wval(r).is_some_and(|v| inserted(c, &v)) => format!("{} = GREATEST({t}.{}, {x})", q(c), q(c)),
                                Expr::Bin { op: BinOp::Min, l, r } if **l == Expr::Old && wval(r).is_some_and(|v| inserted(c, &v)) => format!("{} = LEAST({t}.{}, {x})", q(c), q(c)),
                                other if wval(other).is_some_and(|v| inserted(c, &v)) => format!("{} = {x}", q(c)),
                                _ => set_part(kind, c, e, &format!("{t}."))?,
                            })
                        })
                        .collect();
                    format!("INSERT INTO {t} ({c}) VALUES ({v}) ON CONFLICT ({keys}) DO UPDATE SET {};", parts?.join(", "))
                }
            }
        }
        Write::Delete { kind, key, if_present } => {
            let s = format!("DELETE FROM {} WHERE {};", pg.table(kind), pg.key_where(kind, key, "").ok_or("delete key")?);
            if *if_present { s } else { format!("{s} IF NOT FOUND THEN RAISE EXCEPTION 'unappliable:{kind}'; END IF;") }
        }
        Write::DeleteWhere { sel } => format!("DELETE FROM {} d WHERE {};", pg.table(&sel.kind), pg.pred(sel, "d").ok_or("delete_all")?),
        // the pool's take (kernel `SetOneOf`): the store picks a part with room, one it need not
        // wait for (`SKIP LOCKED`), else, once, one it waits for; none: the pool's refusal. no part
        // with room at all: the refusal first, waiting for nothing. The taken record carries the
        // part picked.
        Write::Take { kind, among, used, share, refuses, taken, fields, part } => {
            let t = pg.table(kind);
            let info = kind_info(kind).ok_or("a pool kind with no fields")?;
            let key: Vec<String> = info.key.iter().map(|k| q(k)).collect();
            let eq: Vec<String> = among.iter().map(|(c, e)| wval(e).map(|v| format!("p.{} = {}", q(c), col_lit(kind, c, &v))).ok_or(format!("{kind}.{c}: no value"))).collect::<Result<_, String>>()?;
            // each take starts at a part chosen from the taker's key (the taken record's key): the
            // parts in an order of their own per taker, so concurrent takes start on different
            // parts (with no order every take went to the same first part, then `SKIP LOCKED` moved
            // on: K = 4 served 2.5 to 2.9 times one part, deed-bench f7b-parts-durable). The
            // waiting pass takes the parts in their key order (below).
            let tkey = kind_info(taken).ok_or("a taken kind with no fields")?.key;
            let taker: Vec<String> = tkey.iter().map(|k| fields.iter().find(|(f, _)| f == k).and_then(|(_, e)| wval(e)).map(|v| format!("({})::text", col_lit(taken, k, &v))).ok_or(format!("{taken}.{k}: the taker's key has no value"))).collect::<Result<_, String>>()?;
            let spread = format!(
                "hashtext(concat_ws('|', {}, {}))",
                part.iter().map(|(_, pf)| format!("p.{}::text", q(pf))).collect::<Vec<_>>().join(", "),
                taker.join(", ")
            );
            // (LEDGER) the waiting pass in one order for every taker, the parts' key: a part it
            // locks and then finds full (another take filled it while it waited) stays locked to
            // its commit, so two waiting passes in their own orders met in opposite ones and
            // deadlocked (Postgres's report: each held one part row and waited on another, both in
            // this statement). The first pass waits for nothing and keeps the taker's order.
            let global = key.iter().map(|k| format!("p.{k}")).collect::<Vec<_>>().join(", ");
            let pick = |skip: &str| format!(
                "UPDATE {t} SET {u} = {u} + 1 WHERE ({k}) = (SELECT {pk} FROM {t} p WHERE {eq} AND p.{u} < p.{s} ORDER BY {o} LIMIT 1 FOR UPDATE{skip}) RETURNING {r} INTO {into};",
                o = if skip.is_empty() { &global } else { &spread },
                u = q(used), s = q(share), k = key.join(", "), pk = key.iter().map(|k| format!("p.{k}")).collect::<Vec<_>>().join(", "),
                eq = eq.join(" AND "),
                r = part.iter().map(|(_, pf)| q(pf)).collect::<Vec<_>>().join(", "),
                into = "_pick",
            );
            let (c, v) = vals(taken, fields)?;
            let pc: Vec<String> = part.iter().map(|(tf, _)| q(tf)).collect();
            let pv: Vec<String> = part.iter().map(|(_, pf)| format!("_pick.{}", q(pf))).collect();
            // (LEDGER) no part with room, read without locks: the pool's refusal at once, before
            // any pass that waits. With every part full, the waiting pass waited on part rows only
            // to refuse, holding its connection (deed-bench checkpoints/n1: 379 to 1,119 webhooks
            // lost at 600/s). The two passes stay for parts with room that are locked.
            let room = format!("IF NOT EXISTS (SELECT 1 FROM {t} p WHERE {} AND p.{u} < p.{s}) THEN RAISE EXCEPTION 'clause:{refuses}'; END IF;", eq.join(" AND "), u = q(used), s = q(share));
            format!(
                "{room} {} IF NOT FOUND THEN {} END IF; IF NOT FOUND THEN RAISE EXCEPTION 'clause:{refuses}'; END IF; INSERT INTO {} ({c}, {}) VALUES ({v}, {});",
                pick(" SKIP LOCKED"), pick(""), pg.table(taken), pc.join(", "), pv.join(", ")
            )
        }
        // a message to an outside reader, after the landing and only if it lands: the landing
        // collects it (`_bells`, its function's answer) and the connection sends it once the
        // landing's commit succeeded, in its own transaction (`conn::ring`).
        Write::Message { kind, fields } => {
            let vals: Result<Vec<String>, String> = fields.iter().map(|(c, e)| wval(e).map(|v| format!("({})::text", typed_lit(ty_of(kind, c), &v))).ok_or(format!("{kind}.{c}: no value"))).collect();
            let vals = vals?;
            let payload = if vals.len() == 1 { vals[0].clone() } else { format!("concat_ws('|', {})", vals.join(", ")) };
            format!("{BELLS} := {BELLS} || ARRAY[{}, {payload}];", quote(&pg.table(kind)))
        }
        other => return Err(format!("{} at request time", other.op())),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_split_over_several_rows_and_quotes() {
        let s = "INSERT INTO t (a, b) VALUES (1, 'x)'), (2, 'it''s') ON CONFLICT (a) DO NOTHING;";
        assert_eq!(split_values(s), Some(("INSERT INTO t (a, b) VALUES ", "(1, 'x)'), (2, 'it''s')", " ON CONFLICT (a) DO NOTHING;")));
        assert_eq!(split_values("INSERT INTO t (a) VALUES (1);"), Some(("INSERT INTO t (a) VALUES ", "(1)", ";")));
    }

    #[test]
    fn instants_are_exact() {
        assert_eq!(ts_lit(1_800_000_000_000_001), "'2027-01-15 08:00:00.000001+00'::timestamptz");
        assert_eq!(ts_lit(0), "'1970-01-01 00:00:00.000000+00'::timestamptz");
        assert_eq!(ts_lit(-1), "'1969-12-31 23:59:59.999999+00'::timestamptz");
        assert_eq!(date_lit(951_782_400_000_000), "'2000-02-29'::date");
    }
}


// ---------------------------------------------------------------- Disjunctions

/// A selection's alternatives (each a conjunction of conditions; none: `true`) as one condition.
/// The conditions every alternative has are said once, outside the disjunction; where what is left
/// of each alternative is one `x = <literal>` on the same `x`, the disjunction is `x =
/// ANY(ARRAY[..])` (an index serves it, where `x = a OR x = b` beside other conditions makes
/// Postgres scan). Both rewrites hold in SQL's three-valued logic: `(c AND a) OR (c AND b)` is `c
/// AND (a OR b)`, and `x = a OR x = b` is `x = ANY(ARRAY[a, b])`.
pub fn or_alts(alts: &[Vec<String>]) -> String {
    let plain = |a: &Vec<String>| if a.is_empty() { "true".to_string() } else { format!("({})", a.join(" AND ")) };
    let off = false;
    if alts.len() < 2 || off {
        return alts.iter().map(plain).collect::<Vec<_>>().join(" OR ");
    }
    let common: Vec<String> = alts[0].iter().filter(|c| alts.iter().all(|a| a.contains(c))).cloned().collect();
    let rest: Vec<Vec<String>> = alts.iter().map(|a| a.iter().filter(|c| !common.contains(c)).cloned().collect()).collect();
    // an alternative with nothing left: the disjunction holds wherever the common part does
    if !common.is_empty() && rest.iter().any(|r| r.is_empty()) {
        return format!("({})", common.join(" AND "));
    }
    // what is left: one `x = literal` each, on the same `x`
    let eq: Option<Vec<(&str, &str)>> = rest.iter().map(|r| if r.len() == 1 { eq_literal(&r[0]) } else { None }).collect();
    let any = eq.filter(|e| e.iter().all(|(x, _)| *x == e[0].0)).map(|e| {
        let mut lits: Vec<&str> = Vec::new();
        for (_, l) in &e {
            if !lits.contains(l) {
                lits.push(l);
            }
        }
        format!("{} = ANY(ARRAY[{}])", e[0].0, lits.join(", "))
    });
    match (common.is_empty(), any) {
        (true, None) => alts.iter().map(plain).collect::<Vec<_>>().join(" OR "),
        (true, Some(a)) => format!("({a})"),
        (false, Some(a)) => format!("({} AND {a})", common.join(" AND ")),
        (false, None) => format!("({} AND ({}))", common.join(" AND "), rest.iter().map(plain).collect::<Vec<_>>().join(" OR ")),
    }
}

/// `x = <literal>` (a quoted text, typed or not, a number, `true`/`false`): `x` and the literal.
fn eq_literal(c: &str) -> Option<(&str, &str)> {
    let i = c.rfind(" = ")?;
    let (x, lit) = (&c[..i], &c[i + 3..]);
    let lit_ok = if let Some(r) = lit.strip_prefix('\'') {
        // a quoted text, then an optional `::type`
        let mut end = None;
        let b = r.as_bytes();
        let mut k = 0;
        while k < b.len() {
            if b[k] == b'\'' {
                if b.get(k + 1) == Some(&b'\'') {
                    k += 2;
                    continue;
                }
                end = Some(k);
                break;
            }
            k += 1;
        }
        end.is_some_and(|e| {
            let tail = &r[e + 1..];
            tail.is_empty() || (tail.starts_with("::") && tail[2..].chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '[' || ch == ']'))
        })
    } else {
        lit.parse::<i64>().is_ok() || lit == "true" || lit == "false"
    };
    // `x` one operand: no top-level ` OR `, ` AND `, `=`
    (lit_ok && !x.contains(" OR ") && !x.contains(" AND ") && !x.is_empty()).then_some((x, lit))
}

#[cfg(test)]
mod tests_2 {
    use super::*;

    #[test]
    fn common_parts_factored_and_values_as_any() {
        let a = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let alts = vec![a(&["a1.\"c\" = (SELECT 1)", "(a1.\"s\"::text) = 'paid'"]), a(&["a1.\"c\" = (SELECT 1)", "(a1.\"s\"::text) = 'free'"])];
        assert_eq!(or_alts(&alts), "(a1.\"c\" = (SELECT 1) AND (a1.\"s\"::text) = ANY(ARRAY['paid', 'free']))");
        let alts = vec![a(&["x = 1", "y < 2"]), a(&["x = 1", "z > 3"])];
        assert_eq!(or_alts(&alts), "(x = 1 AND ((y < 2) OR (z > 3)))");
        let alts = vec![a(&["y < 2"]), a(&["z > 3"])];
        assert_eq!(or_alts(&alts), "(y < 2) OR (z > 3)");
        let alts = vec![a(&["x = 1"]), a(&["x = 1", "z > 3"])];
        assert_eq!(or_alts(&alts), "(x = 1)");
        assert_eq!(or_alts(&[vec![]]), "true");
    }
}


// ---------------------------------------------------------------- groups

/// A write over a group (a loop's records, `mithaq_runtime::landing::group_model`).
pub fn is_group(w: &Write) -> bool {
    let any = |fs: &[(String, Expr)]| fs.iter().any(|(_, e)| is_each(e) || mithaq_runtime::landing::old_operand(e).is_some_and(is_each));
    match w {
        Write::Insert { fields, .. } => any(fields),
        Write::Set { key, .. } | Write::Delete { key, .. } => any(key),
        _ => false,
    }
}

/// A group's values as an array of its column's type (`'{..}'::uuid[]`, an enum's through text);
/// `None` for a column an array of which is not written so (an array, a duration).
pub(crate) fn arr_lit(kind: &str, c: &str, v: &Value) -> Option<String> {
    let Value::List(items) = v else { return None };
    let ty = ty_of(kind, c);
    let elems: Option<Vec<String>> = items.iter().map(|x| array_elem(ty, x)).collect();
    let cast = match cast_of(kind, c) {
        Some(t) if t.ends_with("[]") => return None,
        Some(t) => format!("::text[]::{t}[]"),
        None => String::new(),
    };
    Some(format!("{}::{}{cast}", quote(&format!("{{{}}}", elems?.join(","))), array_ty(ty)))
}

/// A group's values as the texts a key lock names (`(lit)::text`, as `key_lock`'s single values).
pub(crate) fn lock_arr(v: &Value) -> Option<String> {
    let Value::List(items) = v else { return None };
    if items.iter().any(|x| matches!(x, Value::List(_))) {
        return None;
    }
    Some(format!("{}::text[]", lit(v)))
}

/// Every record of a group by its key: `"c" = ANY(..)`, or `("a", "b") IN (SELECT * FROM unnest(..))`.
pub(crate) fn group_key(kind: &str, key: &[(String, Expr)], alias: &str) -> Option<String> {
    let cols: Vec<String> = key.iter().map(|(c, _)| format!("{alias}{}", q(c))).collect();
    let arrs: Option<Vec<String>> = key.iter().map(|(c, e)| arr_lit(kind, c, &wval(e)?)).collect();
    let arrs = arrs?;
    Some(if cols.len() == 1 { format!("{} = ANY({})", cols[0], arrs[0]) } else { format!("({}) IN (SELECT * FROM unnest({}))", cols.join(", "), arrs.join(", ")) })
}

/// A group's statement: its records' values as arrays, one statement for any number of records.
fn group_sql(pg: &Pg, w: &Write) -> Result<String, String> {
    let kind = w.kind();
    let t = pg.table(kind);
    let arr = |c: &str, e: &Expr| -> Result<String, String> { arr_lit(kind, c, &wval(e).ok_or(format!("{kind}.{c}: no value"))?).ok_or(format!("{kind}.{c}: no array of its values")) };
    let arrs = |fs: &[(String, Expr)]| -> Result<Vec<String>, String> { fs.iter().map(|(c, e)| arr(c, e)).collect() };
    let names = |fs: &[(String, Expr)]| fs.iter().map(|(c, _)| q(c)).collect::<Vec<_>>();
    let missing = |key: &[(String, Expr)]| -> Result<String, String> {
        let m: Vec<String> = key.iter().map(|(c, _)| format!("x.{} = u.{}", q(c), q(c))).collect();
        Ok(format!("IF EXISTS (SELECT 1 FROM unnest({}) u({}) WHERE NOT EXISTS (SELECT 1 FROM {t} x WHERE {})) THEN RAISE EXCEPTION 'unappliable:{kind}'; END IF;", arrs(key)?.join(", "), names(key).join(", "), m.join(" AND ")))
    };
    Ok(match w {
        Write::Insert { fields, same, on, .. } => {
            let ins = format!("INSERT INTO {t} ({}) SELECT * FROM unnest({})", names(fields).join(", "), arrs(fields)?.join(", "));
            let info = kind_info(kind).ok_or("a kind with no fields")?;
            if !*same {
                format!("{ins};")
            } else if !on.is_empty() {
                let on = unique_key(&pg, kind)?;
                format!("{ins} ON CONFLICT ({}) DO NOTHING;", on.iter().map(|f| q(f)).collect::<Vec<_>>().join(", "))
            } else {
                let key = info.key.iter().map(|k| q(k)).collect::<Vec<_>>().join(", ");
                let same: Vec<String> = fields.iter().map(|(c, _)| if info.key.contains(&c.as_str()) { format!("x.{} = u.{}", q(c), q(c)) } else { format!("x.{} IS NOT DISTINCT FROM u.{}", q(c), q(c)) }).collect();
                let rest = fields.iter().any(|(f, _)| !info.key.contains(&f.as_str()));
                let check = format!(" IF EXISTS (SELECT 1 FROM unnest({}) u({}) WHERE NOT EXISTS (SELECT 1 FROM {t} x WHERE {})) THEN RAISE EXCEPTION 'unappliable:{kind}'; END IF;", arrs(fields)?.join(", "), names(fields).join(", "), same.join(" AND "));
                format!("{ins} ON CONFLICT ({key}) DO NOTHING;{}", if rest { check } else { String::new() })
            }
        }
        Write::Set { key, sets, if_absent: None, .. } => {
            let mut cols: Vec<(String, Expr)> = key.to_vec();
            let mut parts = Vec::new();
            for (c, e) in sets {
                if key.iter().any(|(k, _)| k == c) {
                    return Err("a group setting its key".into());
                }
                let (r, form) = match e {
                    Expr::Bin { op: BinOp::Add, l, r } if **l == Expr::Old => (&**r, format!("{} = {t}.{} + u.{}", q(c), q(c), q(c))),
                    Expr::Bin { op: BinOp::Max, l, r } if **l == Expr::Old => (&**r, format!("{} = GREATEST({t}.{}, u.{})", q(c), q(c), q(c))),
                    Expr::Bin { op: BinOp::Min, l, r } if **l == Expr::Old => (&**r, format!("{} = LEAST({t}.{}, u.{})", q(c), q(c), q(c))),
                    other => (other, format!("{} = u.{}", q(c), q(c))),
                };
                cols.push((c.clone(), r.clone()));
                parts.push(form);
            }
            let on: Vec<String> = key.iter().map(|(c, _)| format!("{t}.{} = u.{}", q(c), q(c))).collect();
            format!("{} UPDATE {t} SET {} FROM unnest({}) u({}) WHERE {};", missing(key)?, parts.join(", "), arrs(&cols)?.join(", "), names(&cols).join(", "), on.join(" AND "))
        }
        Write::Set { key, sets, if_absent: Some(rec), .. } => {
            let keys = key.iter().map(|(k, _)| q(k)).collect::<Vec<_>>().join(", ");
            let inserted = |c: &str, e: &Expr| rec.iter().any(|(f, x)| f == c && wval(x).is_some() && wval(x) == wval(e));
            let parts: Result<Vec<String>, String> = sets
                .iter()
                .map(|(c, e)| {
                    let x = format!("EXCLUDED.{}", q(c));
                    match e {
                        Expr::Bin { op: BinOp::Add, l, r } if **l == Expr::Old && inserted(c, r) => Ok(format!("{} = {t}.{} + {x}", q(c), q(c))),
                        Expr::Bin { op: BinOp::Max, l, r } if **l == Expr::Old && inserted(c, r) => Ok(format!("{} = GREATEST({t}.{}, {x})", q(c), q(c))),
                        Expr::Bin { op: BinOp::Min, l, r } if **l == Expr::Old && inserted(c, r) => Ok(format!("{} = LEAST({t}.{}, {x})", q(c), q(c))),
                        other if inserted(c, other) => Ok(format!("{} = {x}", q(c))),
                        _ => Err("a group's upsert setting a value it does not insert".to_string()),
                    }
                })
                .collect();
            format!("INSERT INTO {t} ({}) SELECT * FROM unnest({}) ON CONFLICT ({keys}) DO UPDATE SET {};", names(rec).join(", "), arrs(rec)?.join(", "), parts?.join(", "))
        }
        Write::Delete { key, if_present, .. } => {
            let d = format!("DELETE FROM {t} WHERE {};", group_key(kind, key, "").ok_or("delete key")?);
            if *if_present { d } else { format!("{} {d}", missing(key)?) }
        }
        other => return Err(format!("a group of {}", other.op())),
    })
}

/// The unique key an `insert_or_nothing` of this kind is nothing on: the one the store's offer
/// declares beside the primary key (none, or more than one, is refused: the write names no key).
fn unique_key(pg: &Pg, kind: &str) -> Result<Vec<String>, String> {
    // a key over an expression is not a conflict target the write names
    let us: Vec<&Vec<&str>> = pg.keeper.offer.uniques.get(kind).into_iter().flatten().filter(|u| !u.iter().any(|c| c.starts_with("where ") || mithaq_planner::is_expr_key(c))).collect();
    match us.as_slice() {
        [u] => Ok(u.iter().map(|c| c.to_string()).collect()),
        // none declared: the table's primary key, the kind's key
        [] => kind_info(kind).map(|i| i.key.iter().map(|c| c.to_string()).collect()).ok_or(format!("{kind}: insert_or_nothing of a kind with no fields")),
        _ => Err(format!("{kind}: insert_or_nothing, but the store declares {} unique keys", us.len())),
    }
}
