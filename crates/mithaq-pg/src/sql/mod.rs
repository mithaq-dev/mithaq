//! The Postgres keeper's SQL: fetches for a request's reads, and one landing statement (a `DO`
//! block: one round trip, one transaction) with the claims, the re-checks and locks the verdicts
//! chose, the deciding message's writes, the guarantees' `After` clauses, and the owed steps
//! recorded as owed work. Kinds map to tables by the deployment.

use mithaq_planner::*;
use std::collections::{BTreeMap, BTreeSet};
use mithaq::*; use mithaq::inspect::*;
use mithaq_runtime::landing::{is_each, EACH_LEN};

mod landing;
mod writes;

pub use landing::*;
pub use writes::*;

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
        Ty::Text | Ty::Enum | Ty::Raw if cast_of(kind, field).is_some() => format!("({col})::text"),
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

/// A field in its own type, as a condition compares it: when `cast_of(kind, field)` is known
/// (e.g. a Postgres custom `ENUM` column), compares directly in the column's own type (no `::text`
/// wrap, so indexes serve and `col = ('x')::enum_ty` matches cleanly); otherwise delegates to
/// [`native_col`].
pub fn native_field_col(kind: &str, field: &str, col: &str) -> String {
    let ty = ty_of(kind, field);
    if ty == Ty::Enum && cast_of(kind, field).is_some() {
        col.to_string()
    } else {
        native_col(ty, col)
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
                        Some(n) => {
                            let rhs = match cast_of(kind, c) {
                                Some(ct) if !matches!(e, Expr::Field { .. } | Expr::Agg { .. }) => format!("({n})::{ct}"),
                                _ => n,
                            };
                            Some(format!("{} = {rhs}", native_field_col(kind, c, &q(c))))
                        }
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
                    Some((_, alias)) => Some(native_field_col(kind, field, &format!("{alias}.{}", q(field)))),
                    None => val.as_ref().map(|v| col_lit(kind, field, v)),
                },
                Src::Rec { kind, key } => {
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
                        return Some(native_field_col(kind, field, &format!("{r}.{}", q(field))));
                    }
                    Some(format!("(SELECT {} FROM {} WHERE {})", native_field_col(kind, field, &q(field)), self.table(kind), self.key_match(kind, key, ctx)?))
                }
                Src::Aggregate { sel, order } => {
                    if !ctx.current {
                        if let Some(v) = val {
                            return Some(col_lit(&sel.kind, field, v));
                        }
                    }
                    let alias = format!("p{}", sel.depth);
                    let (t, pred) = self.records_of(sel, &alias, ctx)?;
                    Some(pick_sql(&sel.kind, &alias, order, &native_field_col(&sel.kind, field, &format!("{alias}.{}", q(field))), &t, &pred))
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
                                return Some(format!("{of} IN (SELECT {} FROM {} WHERE {} = {v})", q(k), self.table(kind), native_field_col(kind, field, &q(field))));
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
        // Parameterize key lists via `unnest(...)` so 1, 2, ..., N rows share one constant-shape
        // `land_<hash>` function (zero runtime DDL under `no_ddl`, zero O(N) `pg_proc` bloat).
        let key_arrs: Option<Vec<String>> = info
            .key
            .iter()
            .enumerate()
            .map(|(j, f)| {
                let col_vals: Option<Vec<Value>> = keys
                    .iter()
                    .map(|k| match k {
                        Value::List(vs) => vs.get(j).cloned(),
                        _ => None,
                    })
                    .collect();
                arr_lit(&sel.kind, f, &Value::List(col_vals?))
            })
            .collect();
        if !fields.is_empty() {
            let ty = |f: &str| ty_of(&sel.kind, f);
            let mut cols: Vec<String> = info.key.iter().chain(&fields).map(|f| cell_col(ty(f), &format!("{alias}.{}", q(f)))).collect();
            cols.push("true".into());
            if let Some(arrs) = key_arrs {
                let u_names: Vec<String> = info.key.iter().map(|f| q(f)).collect();
                let u_cols: Vec<String> = info.key.iter().map(|f| format!("u.{}", q(f))).collect();
                let text: Vec<String> = info.key.iter().zip(&u_cols).map(|(f, c)| key_text_sql(ty(f), c)).collect();
                let rec = format!("{AS_READ_VAR} -> {} -> {}", quote(info.name), if text.len() == 1 { text[0].clone() } else { format!("concat_ws({}, {})", quote("\u{1e}"), text.join(", ")) });
                let mut cells: Vec<String> = info.key.iter().zip(&u_cols).map(|(f, c)| cell_col(ty(f), c)).collect();
                cells.extend(fields.iter().map(|f| as_read_cell(ty(f), &format!("({rec} ->> {})", quote(f)))));
                cells.push(format!("({rec}) IS NOT NULL"));
                return Some(format!(
                    "{count} AND NOT EXISTS (SELECT {} FROM {t} {alias} WHERE {pred} EXCEPT SELECT {} FROM unnest({}) u({}))",
                    cols.join(", "),
                    cells.join(", "),
                    arrs.join(", "),
                    u_names.join(", "),
                ));
            }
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
        // the keys in their own types; a key holds no null, so `= ANY` / `NOT IN` is exact
        let cols: Vec<String> = info.key.iter().map(|f| native_field_col(info.name, f, &format!("{alias}.{}", q(f)))).collect();
        if let Some(arrs) = key_arrs {
            if cols.len() == 1 {
                return Some(format!("{count} AND NOT EXISTS (SELECT 1 FROM {t} {alias} WHERE {pred} AND NOT ({} = ANY({})))", cols[0], arrs[0]));
            }
            return Some(format!("{count} AND NOT EXISTS (SELECT 1 FROM {t} {alias} WHERE {pred} AND ({}) NOT IN (SELECT * FROM unnest({})))", cols.join(", "), arrs.join(", ")));
        }
        let one = |k: &Value| -> Option<String> {
            let Value::List(vals) = k else { return None };
            let vs: Vec<String> = info.key.iter().zip(vals).map(|(f, v)| col_lit(info.name, f, v)).collect();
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
                let typed = if ty == Ty::Duration {
                    format!("(interval '1 microsecond' * {cell}::int8)")
                } else if let Some(c) = cast_of(&sel.kind, f) {
                    format!("({cell})::{c}")
                } else {
                    as_read_cell(ty, &cell)
                };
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
                let col = |c: &str| if native { native_field_col(kind, c, &format!("t.{}", q(c))) } else { cmp_col(info.ty(c), &format!("t.{}", q(c))) };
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

