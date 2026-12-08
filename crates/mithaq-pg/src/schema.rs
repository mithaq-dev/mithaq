//! Startup PostgreSQL constraint verification via `pg_catalog`.
//!
//! Checks that every unique constraint (plain, composite, expression, partial, nullable) and
//! every enforced foreign key declared in a [`Deployment`] actually exists and is valid/enforced
//! in the connected PostgreSQL database, and that no column a kind does not declare must be
//! given on insert (`NOT NULL`, no default, not identity, not generated): such a column fails every
//! insert of the kind (`23502`), so `connect` refuses it at startup.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;

use mithaq::inspect::{kind_info, AggOp, Asked, Atom, Catalog, CmpOp, Expr, LockRef, Outcome, Src, Step, Ty, Value, Write, W};
use mithaq_planner::{is_expr_key, Deployment};
use mithaq_runtime::fast::{map_atom, map_deep, map_sel, map_src};
use mithaq_runtime::landing::{group_model, loop_sites};

use crate::conn::{LandingFn, PgError, Pool};
use crate::sql::{self, Protect};

/// The verified `pg_catalog` query (`p6-constraints.sql`) inspecting all unique indexes/constraints
/// and foreign keys on the deployment's mapped tables visible on `search_path`.
pub const CONSTRAINTS_SQL: &str = "\
SELECT 'unique'::text AS what, c.relname::text AS tbl, \
       ARRAY(SELECT a.attname::text FROM unnest(i.indkey) WITH ORDINALITY k(attnum, ord) \
             JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = k.attnum \
             WHERE k.attnum > 0 ORDER BY k.ord)::text[] AS cols, \
       pg_get_expr(i.indexprs, i.indrelid) AS exprs, \
       pg_get_expr(i.indpred, i.indrelid) AS pred, \
       i.indnullsnotdistinct AS nulls_not_distinct, \
       (i.indisvalid AND i.indisready AND i.indislive) AS enforced, \
       NULL::text AS ref_tbl, NULL::text[] AS ref_cols, NULL::bool AS deferred \
FROM pg_index i \
JOIN pg_class c ON c.oid = i.indrelid \
WHERE i.indisunique \
  AND pg_table_is_visible(c.oid) AND c.relname = ANY($1::text[]) \
UNION ALL \
SELECT 'reference'::text, c.relname::text, \
       ARRAY(SELECT a.attname::text FROM unnest(con.conkey) WITH ORDINALITY k(attnum, ord) \
             JOIN pg_attribute a ON a.attrelid = con.conrelid AND a.attnum = k.attnum ORDER BY k.ord)::text[], \
       NULL::text, NULL::text, NULL::bool, con.convalidated, \
       rc.relname::text, \
       ARRAY(SELECT a.attname::text FROM unnest(con.confkey) WITH ORDINALITY k(attnum, ord) \
             JOIN pg_attribute a ON a.attrelid = con.confrelid AND a.attnum = k.attnum ORDER BY k.ord)::text[], \
       con.condeferred \
FROM pg_constraint con \
JOIN pg_class c ON c.oid = con.conrelid \
JOIN pg_class rc ON rc.oid = con.confrelid \
WHERE con.contype = 'f' AND pg_table_is_visible(c.oid) AND c.relname = ANY($1::text[]) \
ORDER BY 1, 2, 3";

/// The declared tables' columns an insert must give: `NOT NULL`, no default, not an identity and not
/// generated.
pub const REQUIRED_COLUMNS_SQL: &str = "\
SELECT c.relname::text AS tbl, a.attname::text AS col \
FROM pg_attribute a \
JOIN pg_class c ON c.oid = a.attrelid \
WHERE pg_table_is_visible(c.oid) AND c.relname = ANY($1::text[]) AND a.attnum > 0 AND NOT a.attisdropped \
  AND a.attnotnull AND NOT a.atthasdef AND a.attidentity = '' AND a.attgenerated = '' \
ORDER BY 1, 2";

/// The declared tables' columns and the type each takes (`format_type`, a domain's base type).
/// Read at `Store::connect` so a text field over a column a text does not assign to (`date`,
/// `jsonb`, `numeric`, an enum, ..) is cast to it (`crate::sql::record_casts`).
pub const COLUMN_TYPES_SQL: &str = "\
SELECT c.relname::text AS tbl, \
       a.attname::text AS col, \
       format_type(CASE WHEN t.typtype = 'd' THEN t.typbasetype ELSE a.atttypid END, NULL)::text AS ty, \
       bt.typname::text AS name, \
       (bt.typelem <> 0) AS is_array \
FROM pg_attribute a \
JOIN pg_class c ON c.oid = a.attrelid \
JOIN pg_type t ON t.oid = a.atttypid \
LEFT JOIN pg_type bt ON bt.oid = CASE WHEN t.typtype = 'd' THEN t.typbasetype ELSE a.atttypid END \
WHERE pg_table_is_visible(c.oid) AND c.relname = ANY($1::text[]) AND a.attnum > 0 AND NOT a.attisdropped \
ORDER BY 1, 2";

/// The Postgres types a text assigns to as it is (`text`'s family, the numbers, `bool`, an
/// instant's `timestamptz`): a field those hold is written and compared as it is, and every other
/// type's column (including custom `ENUM`s and `uuid` columns mapped to `Ty::Text` fields) takes a
/// cast. `Ty::Key` and `Ty::Instant` fields are skipped below because their types are written
/// natively (`UUID_COLUMNS`, `typed_lit`).
const NATIVE_COLUMN_TYPES: &[&str] = &["text", "varchar", "bpchar", "name", "bool", "int2", "int4", "int8", "oid", "timestamptz"];

/// Reads every declared table's columns and records the casts a text-modelled field takes
/// (`crate::sql::record_casts`): `date`, `jsonb`, `numeric`, `inet`, `citext`, an enum, .. — the
/// columns a text literal does not assign to, which a `String` field otherwise fails on (`42804`).
/// Arrays are left as they are (their element type is the group write's own cast). Called by
/// [`crate::PgApp::connect`] once the kinds are registered.
pub async fn record_column_casts(dep: &Deployment, client: &tokio_postgres::Client) -> Result<(), SchemaError> {
    let mut by_table: std::collections::BTreeMap<&'static str, &'static str> = Default::default();
    for keeper in dep.keepers.values().filter(|k| k.name == "postgres") {
        for (kind, table) in &keeper.tables {
            if kind_info(kind).is_some_and(|i| i.message) {
                continue;
            }
            by_table.entry(*table).or_insert(*kind);
        }
    }
    if by_table.is_empty() {
        return Ok(());
    }
    let tables: Vec<String> = by_table.keys().map(|t| (*t).to_string()).collect();
    let rows = client.query(COLUMN_TYPES_SQL, &[&tables]).await.map_err(|e| SchemaError {
        mismatches: vec![],
        query_error: Some(e.to_string()),
    })?;
    let mut casts = Vec::new();
    for row in rows {
        let (tbl, col, ty, name, is_array): (String, String, String, String, bool) = (row.get(0), row.get(1), row.get(2), row.get(3), row.get(4));
        if !is_array && NATIVE_COLUMN_TYPES.contains(&name.as_str()) {
            continue;
        }
        let Some(&kind) = by_table.get(tbl.as_str()) else { continue };
        // only a field the model holds as text, raw, or a finite enum: a `Ty::Key`, `Ty::Date`, or
        // `Ty::Instant` field's own type is written already (`UUID_COLUMNS`, `typed_lit`)
        if kind_info(kind).is_none_or(|i| !matches!(i.ty(&col), mithaq::inspect::Ty::Text | mithaq::inspect::Ty::Enum | mithaq::inspect::Ty::Raw)) {
            continue;
        }
        casts.push((kind.to_string(), col, ty));
    }
    crate::sql::record_casts(casts);
    Ok(())
}

/// [`record_column_casts`] on a connection checked out from `pool`.
pub async fn record_column_casts_pool(dep: &Deployment, pool: &Pool) -> Result<(), SchemaError> {
    let obj = pool.get_client().await.map_err(|e| SchemaError {
        mismatches: vec![],
        query_error: Some(e),
    })?;
    record_column_casts(dep, &obj).await
}

/// One unique index or constraint observed in PostgreSQL's `pg_index`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObservedUnique {
    pub table: String,
    pub cols: Vec<String>,
    pub exprs: Option<String>,
    pub pred: Option<String>,
    pub nulls_not_distinct: bool,
    pub enforced: bool,
}

/// One foreign key constraint observed in PostgreSQL's `pg_constraint`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObservedReference {
    pub table: String,
    pub cols: Vec<String>,
    pub ref_table: String,
    pub ref_cols: Vec<String>,
    pub enforced: bool,
    pub deferred: bool,
}

/// All unique indexes and foreign keys observed in PostgreSQL for a deployment's tables.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ObservedSchema {
    pub uniques: Vec<ObservedUnique>,
    pub references: Vec<ObservedReference>,
    /// `(table, column)`: the columns an insert must give ([`REQUIRED_COLUMNS_SQL`]).
    pub required: Vec<(String, String)>,
}

/// One mismatch between the Rust deployment's declared constraints and PostgreSQL's live schema.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchemaMismatch {
    pub kind: String,
    pub table: String,
    pub constraint: String,
    pub detail: String,
}

impl fmt::Display for SchemaMismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (table `{}`): {} — {}", self.kind, self.table, self.constraint, self.detail)
    }
}

/// Error returned by [`verify_schema`] or [`match_schema`] when PostgreSQL is missing or has
/// unvalidated declared constraints.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchemaError {
    pub mismatches: Vec<SchemaMismatch>,
    pub query_error: Option<String>,
}

impl fmt::Display for SchemaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(q) = &self.query_error {
            return write!(f, "failed to inspect PostgreSQL schema: {q}");
        }
        writeln!(f, "PostgreSQL schema does not satisfy declared Mithaq constraints:")?;
        for m in &self.mismatches {
            writeln!(f, "  - {m}")?;
        }
        Ok(())
    }
}

impl std::error::Error for SchemaError {}

/// Normalizes a SQL expression/predicate for comparison against `pg_get_expr` output:
/// strips Postgres type casts (`::text`, `::character varying`, `::enum_type`), trims redundant
/// parentheses around simple clauses/atoms, collapses whitespace, converts Rust `==`/`!=` to SQL
/// `=`/`<>`, and lowercases ASCII identifiers/keywords (preserving string literal case).
fn normalize_expr(s: &str) -> String {
    let t = s.replace("==", "=").replace("!=", "<>");
    let t = strip_sql_casts(&t);
    let t = strip_redundant_parens(t.trim());
    let mut out = String::with_capacity(t.len());
    let mut prev_space = false;
    let mut in_str = false;
    let chars: Vec<char> = t.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '\'' {
            in_str = !in_str;
            out.push(ch);
            prev_space = false;
            i += 1;
            continue;
        }
        if in_str {
            out.push(ch);
            prev_space = false;
            i += 1;
            continue;
        }
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch.to_ascii_lowercase());
            prev_space = false;
        }
        i += 1;
    }
    out.replace(" (", "(")
        .replace("( ", "(")
        .replace(" )", ")")
        .replace(" ,", ",")
        .replace(" =", "=")
        .replace("= ", "=")
        .replace(" <>", "<>")
        .replace("<> ", "<>")
        .trim()
        .to_string()
}

/// Strips Postgres `::type` casts outside string literals (including `::character varying` and
/// schema-qualified / array casts like `::public.status` or `::text[]`).
fn strip_sql_casts(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    let mut in_str = false;
    while i < b.len() {
        if b[i] == b'\'' {
            in_str = !in_str;
            out.push('\'');
            i += 1;
            continue;
        }
        if !in_str && i + 1 < b.len() && b[i] == b':' && b[i + 1] == b':' {
            i += 2;
            while i < b.len() && b[i].is_ascii_whitespace() {
                i += 1;
            }
            // Type identifier (possibly schema-qualified or quoted)
            while i < b.len()
                && (b[i].is_ascii_alphanumeric() || matches!(b[i], b'_' | b'.' | b'"' | b'[' | b']'))
            {
                i += 1;
            }
            // Handle two-word SQL types like `character varying` / `double precision`
            let rest = &s[i..];
            for extra in [" varying", " precision", " without time zone", " with time zone"] {
                if rest.len() >= extra.len() && rest[..extra.len()].eq_ignore_ascii_case(extra) {
                    i += extra.len();
                    if s[i..].starts_with("[]") {
                        i += 2;
                    }
                    break;
                }
            }
            continue;
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Strips outer balanced parentheses AND inner redundant parentheses around single atoms/comparisons
/// (preserving parentheses around `OR` sub-expressions when inside a wider expression).
fn strip_redundant_parens(s: &str) -> String {
    let mut t = s.trim().to_string();
    while t.starts_with('(') && t.ends_with(')') && balanced_outer(&t) {
        t = t[1..t.len() - 1].trim().to_string();
    }
    let b = t.as_bytes();
    let mut out = String::with_capacity(t.len());
    let mut i = 0;
    let mut in_str = false;
    while i < b.len() {
        if b[i] == b'\'' {
            in_str = !in_str;
            out.push('\'');
            i += 1;
            continue;
        }
        if !in_str && b[i] == b'(' {
            // Do not strip function-call parens (`lower(...)`), but do unwrap after SQL keywords
            // like `AND (...)`, `OR (...)`, `NOT (...)`.
            let trimmed_out = out.trim_end();
            let prev_word = trimmed_out
                .rsplit(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '"'))
                .next()
                .unwrap_or("");
            let prev_is_fn = !prev_word.is_empty()
                && !matches!(
                    prev_word.to_ascii_lowercase().as_str(),
                    "and" | "or" | "not" | "where" | "in" | "is" | "when" | "then" | "else"
                );
            if let Some(close) = find_matching_paren(&t, i) {
                let inner = strip_redundant_parens(&t[i + 1..close]);
                if prev_is_fn {
                    out.push('(');
                    out.push_str(&inner);
                    out.push(')');
                } else if !contains_top_level_kw(&inner, "or") && !contains_top_level_kw(&inner, "and") {
                    out.push_str(&inner);
                } else if !contains_top_level_kw(&inner, "or") {
                    // `(a AND b)` inside `AND` is associative; safe to unwrap when no `OR`.
                    out.push_str(&inner);
                } else {
                    out.push('(');
                    out.push_str(&inner);
                    out.push(')');
                }
                i = close + 1;
                continue;
            }
        }
        let ch = t[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn find_matching_paren(s: &str, open: usize) -> Option<usize> {
    let b = s.as_bytes();
    let mut depth = 0i32;
    let mut in_str = false;
    for i in open..b.len() {
        if b[i] == b'\'' {
            in_str = !in_str;
            continue;
        }
        if in_str {
            continue;
        }
        match b[i] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

fn contains_top_level_kw(s: &str, kw: &str) -> bool {
    let b = s.as_bytes();
    let mut depth = 0i32;
    let mut in_str = false;
    let kw_len = kw.len();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\'' {
            in_str = !in_str;
            i += 1;
            continue;
        }
        if !in_str {
            if b[i] == b'(' {
                depth += 1;
            } else if b[i] == b')' {
                depth -= 1;
            } else if depth == 0 && i + kw_len <= b.len() && s[i..i + kw_len].eq_ignore_ascii_case(kw) {
                let left_ok = i == 0 || !b[i - 1].is_ascii_alphanumeric() && b[i - 1] != b'_';
                let right_ok =
                    i + kw_len == b.len() || !b[i + kw_len].is_ascii_alphanumeric() && b[i + kw_len] != b'_';
                if left_ok && right_ok {
                    return true;
                }
            }
        }
        i += 1;
    }
    false
}

/// True for a Postgres constant singleton index expression such as `((true))`, `(1)`, or `('x')`
/// used to enforce at-most-one matching row via a partial unique index (`WHERE <pred>`).
fn is_singleton_expr(expr: &str) -> bool {
    let n = normalize_expr(expr);
    n == "true" || n == "1" || (n.starts_with('\'') && n.ends_with('\'') && n.len() >= 2)
}

fn balanced_outer(s: &str) -> bool {
    let mut depth = 0i32;
    for (i, ch) in s.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 && i + 1 < s.len() {
                    return false;
                }
            }
            _ => {}
        }
    }
    depth == 0
}

/// Checks every declared unique constraint and enforced foreign key in `dep` against `observed`.
pub fn match_schema(dep: &Deployment, observed: &ObservedSchema) -> Result<(), SchemaError> {
    let mut mismatches = Vec::new();

    for keeper in dep.keepers.values().filter(|k| k.name == "postgres") {
        // 1. Declared unique constraints.
        for (kind, unique_list) in &keeper.offer.uniques {
            let Some(&table) = keeper.tables.get(kind) else {
                mismatches.push(SchemaMismatch {
                    kind: (*kind).to_string(),
                    table: "<unmapped>".into(),
                    constraint: "unique".into(),
                    detail: "kind declares a unique constraint but has no Postgres table mapping".into(),
                });
                continue;
            };
            let nullable_entries = keeper.offer.nullable.get(kind);
            let optional_fields: &[&str] = kind_info(kind).map(|i| i.optional).unwrap_or(&[]);

            for decl in unique_list {
                let is_nullable_decl = nullable_entries.is_some_and(|ns| ns.iter().any(|n| n == decl));
                let mut plain_cols: Vec<String> = Vec::new();
                let mut expr_decl: Option<String> = None;
                let mut pred_decl: Option<String> = None;

                for part in decl {
                    if let Some(rest) = part.strip_prefix("where ") {
                        pred_decl = Some(rest.trim().to_string());
                    } else if is_expr_key(part) {
                        expr_decl = Some((*part).to_string());
                    } else {
                        plain_cols.push((*part).to_string());
                    }
                }

                let any_col_optional = plain_cols.iter().any(|c| optional_fields.contains(&c.as_str()));
                let desc = format!("unique({})", decl.join(", "));

                let candidates: Vec<&ObservedUnique> = observed
                    .uniques
                    .iter()
                    .filter(|u| {
                        if u.table != table {
                            return false;
                        }
                        let cols_match = u.cols == plain_cols;
                        let expr_match = match (&expr_decl, &u.exprs) {
                            (None, None) => true,
                            (None, Some(o)) if plain_cols.is_empty() && pred_decl.is_some() => {
                                is_singleton_expr(o)
                            }
                            (Some(d), Some(o)) => normalize_expr(d) == normalize_expr(o),
                            _ => false,
                        };
                        let pred_match = match (&pred_decl, &u.pred) {
                            (None, None) => true,
                            (Some(d), Some(o)) => normalize_expr(d) == normalize_expr(o),
                            _ => false,
                        };
                        cols_match && expr_match && pred_match
                    })
                    .collect();

                if candidates.is_empty() {
                    mismatches.push(SchemaMismatch {
                        kind: (*kind).to_string(),
                        table: table.to_string(),
                        constraint: desc,
                        detail: "no matching unique constraint or unique index found in Postgres".into(),
                    });
                    continue;
                }

                let valid: Vec<&ObservedUnique> = candidates.iter().copied().filter(|u| u.enforced).collect();
                if valid.is_empty() {
                    mismatches.push(SchemaMismatch {
                        kind: (*kind).to_string(),
                        table: table.to_string(),
                        constraint: desc,
                        detail: "matching unique index exists in Postgres but is not valid/enforced (`indisvalid AND indisready AND indislive` is false)".into(),
                    });
                    continue;
                }

                let null_ok = valid.iter().any(|u| {
                    if is_nullable_decl {
                        !u.nulls_not_distinct
                    } else if any_col_optional {
                        u.nulls_not_distinct
                    } else {
                        true
                    }
                });
                if !null_ok {
                    let expected = if is_nullable_decl {
                        "NULLS DISTINCT (`indnullsnotdistinct = false`, `whereHeld`)"
                    } else {
                        "NULLS NOT DISTINCT (`indnullsnotdistinct = true`, `all` over nullable column)"
                    };
                    mismatches.push(SchemaMismatch {
                        kind: (*kind).to_string(),
                        table: table.to_string(),
                        constraint: desc,
                        detail: format!("matching unique index has wrong NULL semantics: expected {expected}"),
                    });
                }
            }
        }

        // 2. Declared enforced foreign keys.
        for &(src_kind, src_cols, dst_kind, dst_cols, expected_deferred) in &keeper.offer.foreign_keys {
            let Some(&src_tbl) = keeper.tables.get(src_kind) else {
                mismatches.push(SchemaMismatch {
                    kind: src_kind.to_string(),
                    table: "<unmapped>".into(),
                    constraint: format!("reference({} -> {})", src_cols.join(", "), dst_kind),
                    detail: "source kind has no Postgres table mapping".into(),
                });
                continue;
            };
            let Some(&dst_tbl) = keeper.tables.get(dst_kind) else {
                mismatches.push(SchemaMismatch {
                    kind: src_kind.to_string(),
                    table: src_tbl.to_string(),
                    constraint: format!("reference({} -> {})", src_cols.join(", "), dst_kind),
                    detail: format!("target kind `{dst_kind}` has no Postgres table mapping"),
                });
                continue;
            };
            let desc = format!(
                "reference {}({}) -> {}({})",
                src_tbl,
                src_cols.join(", "),
                dst_tbl,
                dst_cols.join(", ")
            );
            let src_vec: Vec<String> = src_cols.iter().map(|s| (*s).to_string()).collect();
            let dst_vec: Vec<String> = dst_cols.iter().map(|s| (*s).to_string()).collect();

            let candidates: Vec<&ObservedReference> = observed
                .references
                .iter()
                .filter(|r| {
                    r.table == src_tbl
                        && r.cols == src_vec
                        && r.ref_table == dst_tbl
                        && r.ref_cols == dst_vec
                })
                .collect();

            if candidates.is_empty() {
                mismatches.push(SchemaMismatch {
                    kind: src_kind.to_string(),
                    table: src_tbl.to_string(),
                    constraint: desc,
                    detail: "no matching foreign key constraint found in Postgres".into(),
                });
                continue;
            }

            let validated: Vec<&ObservedReference> = candidates.iter().copied().filter(|r| r.enforced).collect();
            if validated.is_empty() {
                mismatches.push(SchemaMismatch {
                    kind: src_kind.to_string(),
                    table: src_tbl.to_string(),
                    constraint: desc,
                    detail: "foreign key exists in Postgres as `NOT VALID` (`convalidated = false`); run `ALTER TABLE ... VALIDATE CONSTRAINT ...`".into(),
                });
                continue;
            }

            if !validated.iter().any(|r| r.deferred == expected_deferred) {
                mismatches.push(SchemaMismatch {
                    kind: src_kind.to_string(),
                    table: src_tbl.to_string(),
                    constraint: desc,
                    detail: format!(
                        "foreign key deferral mismatch: declared deferred={expected_deferred}, Postgres has deferred={}",
                        !expected_deferred
                    ),
                });
            }
        }
    }

    // 3. A column an insert must give that the kind does not declare: every insert fails (23502).
    for keeper in dep.keepers.values().filter(|k| k.name == "postgres") {
        for (kind, table) in &keeper.tables {
            let Some(info) = kind_info(kind).filter(|i| !i.message) else { continue };
            for (_, col) in observed.required.iter().filter(|(t, _)| t == table) {
                if !info.fields.iter().any(|(f, _)| f == col) {
                    mismatches.push(SchemaMismatch {
                        kind: (*kind).to_string(),
                        table: (*table).to_string(),
                        constraint: format!("NOT NULL `{col}`"),
                        detail: format!("the column has no default and `{kind}` declares no field for it, so every insert of `{kind}` would fail (23502): declare the field, give the column a default, or drop its NOT NULL"),
                    });
                }
            }
        }
    }

    if mismatches.is_empty() {
        Ok(())
    } else {
        Err(SchemaError {
            mismatches,
            query_error: None,
        })
    }
}

/// Queries PostgreSQL's `pg_catalog` for the deployment's mapped tables.
pub async fn fetch_observed_schema(
    dep: &Deployment,
    client: &tokio_postgres::Client,
) -> Result<ObservedSchema, SchemaError> {
    let tables: Vec<String> = dep
        .keepers
        .values()
        .filter(|k| k.name == "postgres")
        .flat_map(|k| k.tables.values().copied())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(String::from)
        .collect();
    if tables.is_empty() {
        return Ok(ObservedSchema::default());
    }
    let rows = client
        .query(CONSTRAINTS_SQL, &[&tables])
        .await
        .map_err(|e| SchemaError {
            mismatches: vec![],
            query_error: Some(e.to_string()),
        })?;
    let mut observed = ObservedSchema::default();
    let required = client.query(REQUIRED_COLUMNS_SQL, &[&tables]).await.map_err(|e| SchemaError { mismatches: vec![], query_error: Some(e.to_string()) })?;
    observed.required = required.iter().map(|r| (r.get(0), r.get(1))).collect();
    for row in rows {
        let what: String = row.get(0);
        let tbl: String = row.get(1);
        let cols: Vec<String> = row.get(2);
        let exprs: Option<String> = row.get(3);
        let pred: Option<String> = row.get(4);
        let nulls_not_distinct: Option<bool> = row.get(5);
        let enforced: bool = row.get(6);
        let ref_tbl: Option<String> = row.get(7);
        let ref_cols: Option<Vec<String>> = row.get(8);
        let deferred: Option<bool> = row.get(9);
        match what.as_str() {
            "unique" => observed.uniques.push(ObservedUnique {
                table: tbl,
                cols,
                exprs,
                pred,
                nulls_not_distinct: nulls_not_distinct.unwrap_or(false),
                enforced,
            }),
            "reference" => observed.references.push(ObservedReference {
                table: tbl,
                cols,
                ref_table: ref_tbl.unwrap_or_default(),
                ref_cols: ref_cols.unwrap_or_default(),
                enforced,
                deferred: deferred.unwrap_or(false),
            }),
            _ => {}
        }
    }
    Ok(observed)
}

/// Verifies at startup that PostgreSQL enforces every unique constraint and enforced foreign key
/// declared in `dep`.
pub async fn verify_schema(
    dep: &Deployment,
    client: &mut tokio_postgres::Client,
) -> Result<(), SchemaError> {
    verify_schema_client(dep, client).await
}

/// Same as [`verify_schema`], taking a shared `&tokio_postgres::Client`.
pub async fn verify_schema_client(
    dep: &Deployment,
    client: &tokio_postgres::Client,
) -> Result<(), SchemaError> {
    let observed = fetch_observed_schema(dep, client).await?;
    match_schema(dep, &observed)
}

/// Verifies schema constraints using a connection checked out from `pool`.
pub async fn verify_schema_pool(dep: &Deployment, pool: &Pool) -> Result<(), SchemaError> {
    let obj = pool.get_client().await.map_err(|e| SchemaError {
        mismatches: vec![],
        query_error: Some(e),
    })?;
    verify_schema_client(dep, &obj).await
}

/// Queries which of the named tables exist on the active `search_path`.
pub const RUNTIME_TABLES_SQL: &str = "\
SELECT c.relname::text \
FROM pg_class c \
WHERE pg_table_is_visible(c.oid) AND c.relkind IN ('r', 'p') AND c.relname = ANY($1::text[])";

/// Queries which of the named PL/pgSQL landing functions exist on the active `search_path`.
pub const LANDING_FUNCTIONS_SQL: &str = "\
SELECT p.proname::text \
FROM pg_proc p \
WHERE pg_function_is_visible(p.oid) AND p.proname = ANY($1::text[])";

/// Verifies that required Mithaq runtime tables (`mithaq_outbox` and/or `idempotency_keys`) exist
/// on the active `search_path` (`pg_table_is_visible`).
pub async fn verify_runtime_tables(
    client: &tokio_postgres::Client,
    need_outbox: bool,
    need_idempotency: bool,
) -> Result<(), SchemaError> {
    let mut wanted: Vec<String> = Vec::new();
    if need_outbox {
        wanted.push("mithaq_outbox".into());
    }
    if need_idempotency {
        wanted.push("idempotency_keys".into());
    }
    if wanted.is_empty() {
        return Ok(());
    }
    let rows = client
        .query(RUNTIME_TABLES_SQL, &[&wanted])
        .await
        .map_err(|e| SchemaError {
            mismatches: vec![],
            query_error: Some(e.to_string()),
        })?;
    let present: BTreeSet<String> = rows.into_iter().map(|r| r.get(0)).collect();
    let mut mismatches = Vec::new();
    for tbl in wanted {
        if !present.contains(&tbl) {
            mismatches.push(SchemaMismatch {
                kind: "<runtime>".into(),
                table: tbl.clone(),
                constraint: format!("table `{tbl}`"),
                detail: format!(
                    "required Mithaq runtime table `{tbl}` is missing in Postgres; apply `mithaq_pg::engine::RUNTIME_TABLES` or `mithaq_pg::emit_sql`"
                ),
            });
        }
    }
    if mismatches.is_empty() {
        Ok(())
    } else {
        Err(SchemaError { mismatches, query_error: None })
    }
}

/// [`verify_runtime_tables`] on a connection checked out from `pool`.
pub async fn verify_runtime_tables_pool(
    pool: &Pool,
    need_outbox: bool,
    need_idempotency: bool,
) -> Result<(), SchemaError> {
    if !need_outbox && !need_idempotency {
        return Ok(());
    }
    let obj = pool.get_client().await.map_err(|e| SchemaError {
        mismatches: vec![],
        query_error: Some(e),
    })?;
    verify_runtime_tables(&obj, need_outbox, need_idempotency).await
}

/// Verifies that every pre-compiled landing function in `fn_names` exists in `pg_proc` on the
/// active `search_path` (`pg_function_is_visible`; used at startup in
/// [`Connect::no_ddl`](crate::Connect::no_ddl) mode).
pub async fn verify_landing_functions(
    client: &tokio_postgres::Client,
    fn_names: &[String],
) -> Result<(), SchemaError> {
    if fn_names.is_empty() {
        return Ok(());
    }
    let wanted: Vec<String> = fn_names.to_vec();
    let rows = client
        .query(LANDING_FUNCTIONS_SQL, &[&wanted])
        .await
        .map_err(|e| SchemaError {
            mismatches: vec![],
            query_error: Some(e.to_string()),
        })?;
    let present: BTreeSet<String> = rows.into_iter().map(|r| r.get(0)).collect();
    let mut mismatches = Vec::new();
    for name in fn_names {
        if !present.contains(name) {
            mismatches.push(SchemaMismatch {
                kind: "<landing>".into(),
                table: "<pg_proc>".into(),
                constraint: format!("function `{name}`"),
                detail: format!(
                    "pre-compiled landing function `{name}` is missing in Postgres (`no_ddl` mode); deploy DDL from `mithaq_pg::emit_sql`"
                ),
            });
        }
    }
    if mismatches.is_empty() {
        Ok(())
    } else {
        Err(SchemaError { mismatches, query_error: None })
    }
}

/// [`verify_landing_functions`] on a connection checked out from `pool`.
pub async fn verify_landing_functions_pool(
    pool: &Pool,
    fn_names: &[String],
) -> Result<(), SchemaError> {
    if fn_names.is_empty() {
        return Ok(());
    }
    let obj = pool.get_client().await.map_err(|e| SchemaError {
        mismatches: vec![],
        query_error: Some(e),
    })?;
    verify_landing_functions(&obj, fn_names).await
}

struct StandInGen<'a> {
    input_tys: &'a HashMap<String, Ty>,
    bool_vals: &'a HashMap<String, bool>,
    null_opts: &'a HashSet<String>,
    given: HashMap<String, Value>,
    item_given: HashMap<(usize, String), Value>,
    elem_given: HashMap<(usize, u32, String), Value>,
    iter: Option<usize>,
    /// When expanding a `Write::Each` or `Over::Sel` loop body, the active element depth whose
    /// `Src::Elem` references should be substituted with stand-in records. `None` elsewhere (e.g.
    /// inside `SelRef` predicates) so selection column references stay intact.
    elem_depth: Option<u32>,
    /// Fallback type hint for list item inputs (`items[*].field`) not present in `trace.inputs`.
    ty_hint: Option<Ty>,
    ins: Vec<(Expr, Value)>,
    next: usize,
}

impl<'a> StandInGen<'a> {
    fn val_for(&mut self, ty: Ty, bool_hint: Option<bool>) -> Value {
        self.next += 1;
        let i = self.next;
        match ty {
            Ty::Key => Value::Text(format!("00000000-0000-4000-8000-{i:012x}")),
            Ty::Int | Ty::Duration => Value::Int(100_000 + i as i64),
            Ty::Instant => Value::Int(1_800_000_000_000_000 + i as i64),
            Ty::Date => Value::Int(1_800_000_000_000_000 + i as i64 * 86_400_000_000),
            Ty::Bool => Value::Bool(bool_hint.unwrap_or(true)),
            Ty::Text | Ty::Enum | Ty::Raw => Value::Text(format!("__mithaq_emit_{i}")),
        }
    }

    fn input_val(&mut self, n: &str) -> Value {
        if self.null_opts.contains(n) {
            return Value::Null;
        }
        let base = n.trim_end_matches('?');
        let ty = self
            .input_tys
            .get(n)
            .or_else(|| self.input_tys.get(base))
            .copied()
            .or(self.ty_hint)
            .unwrap_or(Ty::Text);
        let bh = self
            .bool_vals
            .get(n)
            .or_else(|| self.bool_vals.get(base))
            .copied();
        self.val_for(ty, bh)
    }

    fn elem_val(&mut self, iter: usize, depth: u32, kind: &str, field: &str) -> Value {
        let key = (iter, depth, field.to_string());
        if let Some(v) = self.elem_given.get(&key) {
            return v.clone();
        }
        let ty = sql::ty_of(kind, field);
        let v = self.val_for(ty, None);
        self.elem_given.insert(key, v.clone());
        v
    }

    fn elem_rec(&mut self, iter: usize, depth: u32, kind: &str) -> Src {
        let key = kind_info(kind)
            .map(|info| {
                info.key
                    .iter()
                    .map(|pk| {
                        let v = self.elem_val(iter, depth, kind, pk);
                        ((*pk).to_string(), Expr::Lit(v))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Src::Rec { kind: kind.to_string(), key }
    }

    fn elem_key_list(&mut self, iter: usize, depth: u32, kind: &str) -> Value {
        let vals = kind_info(kind)
            .map(|info| {
                info.key
                    .iter()
                    .map(|pk| self.elem_val(iter, depth, kind, pk))
                    .collect()
            })
            .unwrap_or_default();
        Value::List(vals)
    }

    fn stand_in(&mut self, e: &Expr) -> Option<Expr> {
        match e {
            Expr::Input(n) if n == "as read" => None,
            Expr::Input(n) if n.contains("[*]") && self.iter.is_some() => {
                let iter = self.iter.unwrap();
                let key = (iter, n.clone());
                let v = if let Some(v) = self.item_given.get(&key) {
                    v.clone()
                } else {
                    let v = self.input_val(n);
                    self.item_given.insert(key, v.clone());
                    v
                };
                Some(Expr::Lit(v))
            }
            Expr::Input(n) => {
                let v = if let Some(v) = self.given.get(n) {
                    v.clone()
                } else {
                    let v = self.input_val(n);
                    self.given.insert(n.clone(), v.clone());
                    v
                };
                if !self.ins.iter().any(|(x, _)| x == e) {
                    self.ins.push((e.clone(), v.clone()));
                }
                Some(Expr::Lit(v))
            }
            Expr::Field { src: Src::Elem { kind, depth }, field, val: None }
                if self.iter.is_some() && self.elem_depth == Some(*depth) =>
            {
                let iter = self.iter.unwrap();
                let v = self.elem_val(iter, *depth, kind, field);
                let src = self.elem_rec(iter, *depth, kind);
                Some(Expr::Field { src, field: field.clone(), val: Some(v) })
            }
            Expr::Field { src: src @ Src::Rec { kind, .. }, field, val: None } => {
                let mapped_src = map_src(src, &mut |x| self.stand_in(x));
                let v = match &mapped_src {
                    Src::Rec { key, .. } => key
                        .iter()
                        .find(|(k, _)| k == field)
                        .and_then(|(_, e)| e.val())
                        .unwrap_or_else(|| {
                            let ty = sql::ty_of(kind, field);
                            self.val_for(ty, None)
                        }),
                    _ => {
                        let ty = sql::ty_of(kind, field);
                        self.val_for(ty, None)
                    }
                };
                Some(Expr::Field {
                    src: mapped_src,
                    field: field.clone(),
                    val: Some(v),
                })
            }
            Expr::Field { src: src @ Src::Aggregate { sel, .. }, field, val: None } => {
                let ty = sql::ty_of(&sel.kind, field);
                let v = self.val_for(ty, None);
                Some(Expr::Field {
                    src: map_src(src, &mut |x| self.stand_in(x)),
                    field: field.clone(),
                    val: Some(v),
                })
            }
            Expr::Agg { sel, op, field, val: None } => {
                let v = match op {
                    AggOp::Records | AggOp::Keys => Value::List(vec![]),
                    _ => self.val_for(Ty::Int, None),
                };
                let prev_depth = self.elem_depth.take();
                let mapped_sel = map_sel(sel, &mut |x| self.stand_in(x));
                self.elem_depth = prev_depth;
                Some(Expr::Agg {
                    sel: Box::new(mapped_sel),
                    op: *op,
                    field: field.clone(),
                    val: Some(v),
                })
            }
            Expr::Call { name, args, val: None, f } => {
                let mapped_args: Vec<Expr> = args.iter().map(|a| map_deep(a, &mut |x| self.stand_in(x))).collect();
                let v = if name == "len" {
                    self.val_for(Ty::Int, None)
                } else {
                    self.val_for(self.ty_hint.unwrap_or(Ty::Text), None)
                };
                Some(Expr::Call { name: name.clone(), args: mapped_args, val: Some(v), f: f.clone() })
            }
            _ => None,
        }
    }

    fn stand_in_fields(&mut self, kind: &str, fs: &[(String, Expr)]) -> Vec<(String, Expr)> {
        fs.iter()
            .map(|(c, x)| {
                let prev = self.ty_hint;
                self.ty_hint = Some(sql::ty_of(kind, c));
                let mapped = map_deep(x, &mut |e| self.stand_in(e));
                self.ty_hint = prev;
                (c.clone(), mapped)
            })
            .collect()
    }

    fn stand_in_write(&mut self, w: &Write) -> Write {
        match w {
            Write::Insert { kind, fields, same, on } => Write::Insert {
                kind: kind.clone(),
                fields: self.stand_in_fields(kind, fields),
                same: *same,
                on: on.clone(),
            },
            Write::Set { kind, key, sets, if_absent } => Write::Set {
                kind: kind.clone(),
                key: self.stand_in_fields(kind, key),
                sets: self.stand_in_fields(kind, sets),
                if_absent: if_absent.as_ref().map(|r| self.stand_in_fields(kind, r)),
            },
            Write::Delete { kind, key, if_present } => Write::Delete {
                kind: kind.clone(),
                key: self.stand_in_fields(kind, key),
                if_present: *if_present,
            },
            Write::DeleteWhere { sel } => {
                let prev_depth = self.elem_depth.take();
                let mapped = map_sel(sel, &mut |e| self.stand_in(e));
                self.elem_depth = prev_depth;
                Write::DeleteWhere { sel: mapped }
            }
            Write::Take { kind, among, used, share, refuses, taken, fields, part } => Write::Take {
                kind: kind.clone(),
                among: self.stand_in_fields(kind, among),
                used: used.clone(),
                share: share.clone(),
                refuses: refuses.clone(),
                taken: taken.clone(),
                fields: self.stand_in_fields(taken, fields),
                part: part.clone(),
            },
            Write::Message { kind, fields } => Write::Message {
                kind: kind.clone(),
                fields: self.stand_in_fields(kind, fields),
            },
            other => other.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DynMode {
    Zero,
    Branch(usize),
}

fn dyn_modes(w: &W, loops: &BTreeSet<String>) -> Option<Vec<DynMode>> {
    match &w.write {
        Write::InsertAll { .. } | Write::ReplaceAll { .. } => {
            Some(vec![DynMode::Zero, DynMode::Branch(0)])
        }
        Write::Each { branches, .. } => {
            let mut modes = vec![DynMode::Zero];
            for (b_idx, b) in branches.iter().enumerate() {
                if !b.writes.is_empty() {
                    modes.push(DynMode::Branch(b_idx));
                }
            }
            Some(modes)
        }
        Write::Insert { .. } | Write::Set { .. } | Write::Delete { .. }
            if loops.contains(&w.at) =>
        {
            Some(vec![DynMode::Zero, DynMode::Branch(0)])
        }
        _ => None,
    }
}

fn mode_combos(per_site: &[Vec<DynMode>]) -> Vec<Vec<DynMode>> {
    if per_site.is_empty() {
        return vec![vec![]];
    }
    let total = per_site.iter().try_fold(1usize, |acc, v| acc.checked_mul(v.len()));
    if total.is_some_and(|t| t <= 16) {
        let mut out = vec![vec![]];
        for site_modes in per_site {
            let mut next = Vec::with_capacity(out.len() * site_modes.len());
            for prefix in &out {
                for &m in site_modes {
                    let mut p = prefix.clone();
                    p.push(m);
                    next.push(p);
                }
            }
            out = next;
        }
        out
    } else {
        // Fallback for paths with many independent dynamic sites: cover all-zero, all-first-branch,
        // and each site active individually.
        let mut out = vec![vec![DynMode::Zero; per_site.len()]];
        let all_first: Vec<DynMode> = per_site
            .iter()
            .map(|ms| ms.get(1).copied().unwrap_or(DynMode::Zero))
            .collect();
        if all_first != out[0] {
            out.push(all_first);
        }
        for (i, ms) in per_site.iter().enumerate() {
            for &m in ms.iter().skip(1) {
                let mut v = vec![DynMode::Zero; per_site.len()];
                v[i] = m;
                if !out.contains(&v) {
                    out.push(v);
                }
            }
        }
        out
    }
}

/// Compiles every pre-deployable PostgreSQL landing function (`land_<hash>` and its timed twin
/// `land_<hash>_t` for lock-wait observers) for every writing traced path of every Postgres deed
/// across all Postgres arenas in `dep`, deduplicated and sorted by function name.
///
/// Dynamic writes (`Write::Each`, `Write::InsertAll`, `Write::ReplaceAll`, and per-item request
/// list loops) are lowered for both `0`-row and grouped (`unnest`, `>=1`-row) cardinalities so
/// they execute under [`Connect::no_ddl`](crate::Connect::no_ddl) with zero runtime DDL.
pub fn compiled_landing_fns(cat: &Catalog, dep: &Deployment) -> Vec<LandingFn> {
    let mut out = Vec::new();
    cat.with_registry(|| {
        let cx = crate::context(cat, dep.clone());
        out = analyze_catalog_for_ddl(cat, &cx).0;
    });
    out
}

/// Analyzes a catalog's traced paths against `cx`: returns
/// `(landing_fns_with_timed, has_outbox, has_idempotency, dynamic_skipped)`.
pub(crate) fn analyze_catalog_for_ddl(
    cat: &Catalog,
    cx: &mithaq_runtime::cx::Cx,
) -> (Vec<LandingFn>, bool, bool, Vec<String>) {
    let mut fns: BTreeMap<String, LandingFn> = BTreeMap::new();
    let mut has_outbox = cat.kinds.iter().any(|k| k.outside.is_some());
    let mut has_idempotency = false;
    let mut dynamic_skipped: BTreeSet<String> = BTreeSet::new();
    let pg_arenas: BTreeSet<&'static str> = crate::pg_arenas(&cx.dep).into_iter().collect();
    let insert_with_timed = |fns: &mut BTreeMap<String, LandingFn>, f: LandingFn| {
        let timed = crate::conn::timed(&f);
        fns.entry(f.name.clone()).or_insert(f);
        fns.entry(timed.name.clone()).or_insert(timed);
    };
    for d in &cat.deeds {
        let trace = (d.trace_paths)(20_000);
        if trace.idempotency_key {
            has_idempotency = true;
        }
        if !pg_arenas.contains(trace.decides_in) {
            continue;
        }
        let decides_in = trace.decides_in;
        let input_tys: HashMap<String, Ty> = trace
            .inputs
            .iter()
            .map(|(n, ty)| ((*n).to_string(), *ty))
            .chain(
                trace
                    .inputs
                    .iter()
                    .map(|(n, ty)| (n.trim_end_matches('?').to_string(), *ty)),
            )
            .collect();
        let bool_names: Vec<String> = trace
            .inputs
            .iter()
            .filter(|(_, ty)| *ty == Ty::Bool)
            .map(|(n, _)| n.trim_end_matches('?').to_string())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let opt_names: Vec<String> = trace
            .inputs
            .iter()
            .filter(|(n, _)| n.ends_with('?'))
            .map(|(n, _)| (*n).to_string())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let bool_assignments: Vec<HashMap<String, bool>> = if bool_names.is_empty() {
            vec![HashMap::new()]
        } else if bool_names.len() <= 4 {
            (0..(1usize << bool_names.len()))
                .map(|mask| {
                    bool_names
                        .iter()
                        .enumerate()
                        .map(|(i, n)| (n.clone(), (mask & (1 << i)) != 0))
                        .collect()
                })
                .collect()
        } else {
            vec![
                bool_names.iter().map(|n| (n.clone(), true)).collect(),
                bool_names.iter().map(|n| (n.clone(), false)).collect(),
            ]
        };
        let null_assignments: Vec<HashSet<String>> = if opt_names.is_empty() {
            vec![HashSet::new()]
        } else if bool_names.len() + opt_names.len() <= 4 {
            (0..(1usize << opt_names.len()))
                .map(|mask| {
                    opt_names
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| (mask & (1 << i)) != 0)
                        .map(|(_, n)| n.clone())
                        .collect()
                })
                .collect()
        } else {
            let mut v = vec![HashSet::new(), opt_names.iter().cloned().collect()];
            if opt_names.len() <= 8 {
                for n in &opt_names {
                    v.push(HashSet::from([n.clone()]));
                }
            }
            v
        };
        let sets = cx.sets.get(trace.name).map(|v| v.as_slice()).unwrap_or(&[]);
        let value_reads = cx.value_reads.get(trace.name).map(|v| v.as_slice()).unwrap_or(&[]);
        let loops = loop_sites(&trace.paths);
        for p in &trace.paths {
            let Outcome::Done { writes } = &p.outcome else { continue };
            let writes_has_outbox = |ws: &[W]| {
                ws.iter().any(|w| {
                    matches!(w.step, Step::Outbox { .. } | Step::Before)
                        || cx.dep.arena_of(w.write.kind()) != decides_in
                })
            };
            if writes_has_outbox(writes)
                || writes.iter().any(|w| match &w.write {
                    Write::Each { branches, .. } => {
                        branches.iter().any(|b| writes_has_outbox(&b.writes))
                    }
                    _ => false,
                })
            {
                has_outbox = true;
            }
            if writes.is_empty() {
                continue;
            }
            let dyn_sites: Vec<(usize, Vec<DynMode>)> = writes
                .iter()
                .enumerate()
                .filter_map(|(idx, w)| dyn_modes(w, &loops).map(|ms| (idx, ms)))
                .collect();
            let dyn_pos: HashMap<usize, usize> = dyn_sites
                .iter()
                .enumerate()
                .map(|(pos, (w_idx, _))| (*w_idx, pos))
                .collect();
            let per_site: Vec<Vec<DynMode>> =
                dyn_sites.iter().map(|(_, ms)| ms.clone()).collect();
            let combos = mode_combos(&per_site);
            for bool_vals in &bool_assignments {
                for null_opts in &null_assignments {
                    for combo in &combos {
                        let has_active_dyn = combo.iter().any(|m| matches!(m, DynMode::Branch(_)));
                        let compile_at = |n_rows: usize| -> Option<(LandingFn, Option<LandingFn>)> {
                            let mut gen = StandInGen {
                                input_tys: &input_tys,
                                bool_vals,
                                null_opts,
                                given: HashMap::new(),
                                item_given: HashMap::new(),
                                elem_given: HashMap::new(),
                                iter: None,
                                elem_depth: None,
                                ty_hint: None,
                                ins: Vec::new(),
                                next: 0,
                            };
                            // Record active `Write::Each` selections so matching `AggOp::Keys`
                            // source questions reflect `n_rows` stand-in keys.
                            let mut each_rows: HashMap<(String, String), (u32, usize)> =
                                HashMap::new();
                            for (w_idx, w) in writes.iter().enumerate() {
                                if let Write::Each { sel, .. } = &w.write {
                                    let count = match dyn_pos.get(&w_idx).map(|&pos| combo[pos]) {
                                        Some(DynMode::Branch(_)) => n_rows,
                                        _ => 0,
                                    };
                                    each_rows.insert(
                                        (sel.kind.clone(), sel.site.clone()),
                                        (sel.depth, count),
                                    );
                                }
                            }
                            let mut asked: Vec<Asked> = p
                                .asked
                                .iter()
                                .map(|a| {
                                    let mut a = a.clone();
                                    a.atom = match &a.atom {
                                        Atom::Cmp {
                                            l: Expr::Agg { sel, op: AggOp::Keys, field, .. },
                                            op: CmpOp::Eq,
                                            r: Expr::Input(rn),
                                        } if rn == "as read" => {
                                            let count = each_rows
                                                .get(&(sel.kind.clone(), sel.site.clone()))
                                                .map(|&(_, c)| c)
                                                .unwrap_or(0);
                                            let keys: Vec<Value> = (0..count)
                                                .map(|k| gen.elem_key_list(k, sel.depth, &sel.kind))
                                                .collect();
                                            let mapped_sel =
                                                map_sel(sel, &mut |e| gen.stand_in(e));
                                            Atom::Cmp {
                                                l: Expr::Agg {
                                                    sel: Box::new(mapped_sel),
                                                    op: AggOp::Keys,
                                                    field: field.clone(),
                                                    val: Some(Value::List(keys.clone())),
                                                },
                                                op: CmpOp::Eq,
                                                r: Expr::Lit(Value::List(keys)),
                                            }
                                        }
                                        atom => map_atom(atom, &mut |e| gen.stand_in(e)),
                                    };
                                    a
                                })
                                .collect();
                            let locks: Vec<LockRef> = p
                                .locks
                                .iter()
                                .map(|l| LockRef {
                                    key: l
                                        .key
                                        .iter()
                                        .map(|(c, e)| {
                                            (c.clone(), map_deep(e, &mut |x| gen.stand_in(x)))
                                        })
                                        .collect(),
                                    ..l.clone()
                                })
                                .collect();
                            let mut expanded: Vec<W> = Vec::with_capacity(writes.len());
                            for (w_idx, w) in writes.iter().enumerate() {
                                let mode = dyn_pos.get(&w_idx).map(|&pos| combo[pos]);
                                match (&w.write, mode) {
                                    (Write::InsertAll { kind, fields, .. }, Some(DynMode::Zero)) => {
                                        let _ = (kind, fields);
                                    }
                                    (
                                        Write::InsertAll { kind, over, fields },
                                        Some(DynMode::Branch(_)),
                                    ) => {
                                        let src_depth = match over {
                                            mithaq::inspect::Over::Sel(s) => Some(s.depth),
                                            mithaq::inspect::Over::List(_) => None,
                                        };
                                        for iter in 0..n_rows {
                                            gen.iter = Some(iter);
                                            gen.elem_depth = src_depth;
                                            expanded.push(W {
                                                write: Write::Insert {
                                                    kind: kind.clone(),
                                                    fields: gen.stand_in_fields(kind, fields),
                                                    same: false,
                                                    on: vec![],
                                                },
                                                ..w.clone()
                                            });
                                        }
                                        gen.iter = None;
                                        gen.elem_depth = None;
                                    }
                                    (Write::ReplaceAll { sel, kind, over, fields }, Some(m)) => {
                                        gen.iter = None;
                                        gen.elem_depth = None;
                                        expanded.push(W {
                                            write: Write::DeleteWhere {
                                                sel: map_sel(sel, &mut |e| gen.stand_in(e)),
                                            },
                                            ..w.clone()
                                        });
                                        if matches!(m, DynMode::Branch(_)) {
                                            let src_depth = match over {
                                                mithaq::inspect::Over::Sel(s) => Some(s.depth),
                                                mithaq::inspect::Over::List(_) => None,
                                            };
                                            for iter in 0..n_rows {
                                                gen.iter = Some(iter);
                                                gen.elem_depth = src_depth;
                                                expanded.push(W {
                                                    write: Write::Insert {
                                                        kind: kind.clone(),
                                                        fields: gen.stand_in_fields(kind, fields),
                                                        same: false,
                                                        on: vec![],
                                                    },
                                                    ..w.clone()
                                                });
                                            }
                                            gen.iter = None;
                                            gen.elem_depth = None;
                                        }
                                    }
                                    (Write::Each { .. }, Some(DynMode::Zero)) => {}
                                    (
                                        Write::Each { sel, branches },
                                        Some(DynMode::Branch(b_idx)),
                                    ) => {
                                        let br = &branches[b_idx];
                                        for iter in 0..n_rows {
                                            gen.iter = Some(iter);
                                            gen.elem_depth = Some(sel.depth);
                                            for q in &br.asked {
                                                let mut q = q.clone();
                                                q.atom = map_atom(&q.atom, &mut |e| gen.stand_in(e));
                                                if !asked.iter().any(|x| x.atom == q.atom) {
                                                    asked.push(q);
                                                }
                                            }
                                            for bw in &br.writes {
                                                expanded.push(W {
                                                    write: gen.stand_in_write(&bw.write),
                                                    site: bw.site.clone(),
                                                    at: bw.at.clone(),
                                                    step: bw.step.clone(),
                                                    mark_of: None,
                                                });
                                            }
                                        }
                                        gen.iter = None;
                                        gen.elem_depth = None;
                                    }
                                    (_, Some(DynMode::Zero)) => {}
                                    (_, Some(DynMode::Branch(_))) => {
                                        for iter in 0..n_rows {
                                            gen.iter = Some(iter);
                                            expanded.push(W {
                                                write: gen.stand_in_write(&w.write),
                                                ..w.clone()
                                            });
                                        }
                                        gen.iter = None;
                                    }
                                    (_, None) => {
                                        gen.iter = None;
                                        expanded.push(W {
                                            write: gen.stand_in_write(&w.write),
                                            ..w.clone()
                                        });
                                    }
                                }
                            }
                            if expanded.is_empty() {
                                return None;
                            }
                            // Populate `gen.ins` for any `Expr::Input` appearing only in `sets` or `value_reads`.
                            for (sel, guard) in sets {
                                let _ = map_sel(sel, &mut |e| gen.stand_in(e));
                                if let Some(g) = guard {
                                    if let Some((name, _)) = &g.input {
                                        let _ = gen.stand_in(&Expr::Input(name.clone()));
                                    }
                                    if let Some((expr, _, _)) = &g.kind {
                                        let _ = map_deep(expr, &mut |e| gen.stand_in(e));
                                    }
                                }
                            }
                            for (sel, _, _) in value_reads {
                                let _ = map_sel(sel, &mut |e| gen.stand_in(e));
                            }
                            let grouped = if loops.is_empty() {
                                None
                            } else {
                                group_model(&(asked.clone(), locks.clone(), expanded.clone()), &loops)
                            };
                            let landing = grouped
                                .as_ref()
                                .and_then(|g| {
                                    sql::landing(
                                        &cx.ix,
                                        &cx.dep,
                                        trace.name,
                                        decides_in,
                                        &cx.guarantees,
                                        &g.0,
                                        sets,
                                        value_reads,
                                        &gen.ins,
                                        &g.1,
                                        &g.2,
                                        Protect::Planned,
                                        &|_, _| false,
                                    )
                                    .ok()
                                })
                                .or_else(|| {
                                    sql::landing(
                                        &cx.ix,
                                        &cx.dep,
                                        trace.name,
                                        decides_in,
                                        &cx.guarantees,
                                        &asked,
                                        sets,
                                        value_reads,
                                        &gen.ins,
                                        &locks,
                                        &expanded,
                                        Protect::Planned,
                                        &|_, _| false,
                                    )
                                    .ok()
                                })?;
                            if landing.sql.is_empty() {
                                return None;
                            }
                            let primary = LandingFn::new(&landing.declare, &landing.body).ok()?;
                            let retry_fn = if landing.try_body != landing.body {
                                LandingFn::new(&landing.declare, &landing.try_body).ok()
                            } else {
                                None
                            };
                            Some((primary, retry_fn))
                        };

                        if !has_active_dyn {
                            if let Some((f, tf)) = compile_at(0) {
                                insert_with_timed(&mut fns, f);
                                if let Some(tf) = tf {
                                    insert_with_timed(&mut fns, tf);
                                }
                            }
                        } else {
                            let r1 = compile_at(1);
                            let r2 = compile_at(2);
                            let stable = match (&r1, &r2) {
                                (Some((f1, _)), Some((f2, _))) => f1.name == f2.name,
                                _ => false,
                            };
                            if let Some((f1, tf1)) = r1 {
                                insert_with_timed(&mut fns, f1);
                                if let Some(tf) = tf1 {
                                    insert_with_timed(&mut fns, tf);
                                }
                            }
                            if let Some((f2, tf2)) = r2 {
                                insert_with_timed(&mut fns, f2);
                                if let Some(tf) = tf2 {
                                    insert_with_timed(&mut fns, tf);
                                }
                            }
                            if !stable {
                                dynamic_skipped.insert(format!(
                                    "{} (dynamic write SQL shape depends on runtime row count beyond 0 vs >=1)",
                                    trace.name
                                ));
                            }
                        }
                    }
                }
            }
        }
    }
    (
        fns.into_values().collect(),
        has_outbox,
        has_idempotency,
        dynamic_skipped.into_iter().collect(),
    )
}

/// Emits all pre-deployable PostgreSQL DDL for `cat` and `dep`:
/// 1. [`RUNTIME_TABLES`](crate::engine::RUNTIME_TABLES) (`mithaq_outbox` and `idempotency_keys`),
/// 2. `CREATE OR REPLACE FUNCTION land_<hash>(...)` AND its timed twin `land_<hash>_t(...)`
///    (used when a lock-wait [`Observer`](mithaq_runtime::observe::Observer) such as
///    [`Log`](mithaq_runtime::observe::Log) is attached) for every statically compilable landing
///    template across all Postgres arenas in `dep`.
///
/// If your database uses custom non-native column types (`date`, `jsonb`, `numeric`, `inet`,
/// enums, …) mapped to `String` fields, use [`emit_ddl_pool`] (or
/// [`PgApp::emit_sql_for_pool`](crate::PgApp::emit_sql_for_pool)) so the emitted column casts and
/// function hashes match live [`PgApp::connect`](crate::PgApp::connect) 100%.
///
/// Dynamic loop and bulk writes (`Write::Each`, `Write::InsertAll`, `Write::ReplaceAll`, and
/// per-item request list loops) are lowered for both `0`-row and array-parameterized `unnest(...)`
/// (`>=1`-row) cardinalities so they execute under [`Connect::no_ddl`](crate::Connect::no_ddl)
/// with zero runtime DDL. Only paths whose SQL shape genuinely varies with runtime row count
/// beyond `0` vs `>=1` (e.g., interleaved writes or unguarded per-row re-checks) are noted in a
/// trailing SQL comment.
///
/// Apply the returned SQL with a privileged migration role so the application runtime can connect
/// with [`Connect::no_ddl`](crate::Connect::no_ddl) under a least-privilege Postgres role with no
/// `CREATE` privilege.
pub fn emit_ddl(cat: &Catalog, dep: &Deployment) -> String {
    let mut fns = Vec::new();
    let mut dynamic_skipped = Vec::new();
    cat.with_registry(|| {
        let cx = crate::context(cat, dep.clone());
        let (compiled, _, _, skipped) = analyze_catalog_for_ddl(cat, &cx);
        fns = compiled;
        dynamic_skipped = skipped;
    });
    let mut out = String::new();
    out.push_str("-- Mithaq runtime tables\n");
    out.push_str(crate::engine::RUNTIME_TABLES);
    out.push_str("\n\n-- Mithaq landing functions (untimed + timed `_t` twins)\n");
    for f in fns {
        out.push_str(&f.create_or_replace_sql());
        out.push('\n');
    }
    if !dynamic_skipped.is_empty() {
        out.push_str("\n-- Note: the following dynamic loop/bulk paths cannot be statically pre-compiled for no_ddl:\n");
        for note in dynamic_skipped {
            out.push_str(&format!("--   {note}\n"));
        }
    }
    out
}

/// Online, cast-aware [`emit_ddl`]: inspects the connected database's column types via
/// [`record_column_casts`] first so PostgreSQL `date`, `jsonb`, `numeric`, `inet`, enum, and
/// domain column casts match live [`PgApp::connect`](crate::PgApp::connect) function hashes 100%.
pub async fn emit_ddl_pool(pool: &Pool, cat: &Catalog, dep: &Deployment) -> Result<String, PgError> {
    for k in &cat.kinds {
        mithaq::inspect::register(k);
    }
    let client = pool.checkout_client().await?;
    let mut by_table: BTreeMap<&'static str, &'static str> = BTreeMap::new();
    for keeper in dep.keepers.values().filter(|k| k.name == "postgres") {
        for (kind, table) in &keeper.tables {
            if kind_info(kind).is_some_and(|i| i.message) {
                continue;
            }
            by_table.entry(*table).or_insert(*kind);
        }
    }
    if !by_table.is_empty() {
        let tables: Vec<String> = by_table.keys().map(|t| (*t).to_string()).collect();
        let rows = client.query(COLUMN_TYPES_SQL, &[&tables]).await?;
        let mut casts = Vec::new();
        for row in rows {
            let (tbl, col, ty, name, is_array): (String, String, String, String, bool) =
                (row.get(0), row.get(1), row.get(2), row.get(3), row.get(4));
            if !is_array && NATIVE_COLUMN_TYPES.contains(&name.as_str()) {
                continue;
            }
            let Some(&kind) = by_table.get(tbl.as_str()) else { continue };
            if kind_info(kind).is_none_or(|i| !matches!(i.ty(&col), Ty::Text | Ty::Enum | Ty::Raw)) {
                continue;
            }
            casts.push((kind.to_string(), col, ty));
        }
        crate::sql::record_casts(casts);
    }
    Ok(emit_ddl(cat, dep))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deployment;

    fn sample_dep() -> Deployment {
        let mut dep = deployment(
            &[
                ("Account", "accounts"),
                ("Coupon", "coupons"),
                ("Grant", "grants"),
                ("Note", "notes"),
            ],
            &[
                ("Account", &["handle"]),
                ("Coupon", &["lower(code)"]),
                ("Grant", &["owner", "where active = 1"]),
                ("Note", &["holder", "title"]),
            ],
        );
        let offer = &mut dep.keepers.get_mut("Records").unwrap().offer;
        offer.nullable.insert("Account", vec![vec!["handle"]]);
        offer.foreign_keys.push(("Grant", &["owner"], "Account", &["id"], true));
        offer.foreign_keys.push(("Note", &["holder"], "Account", &["id"], false));
        dep
    }

    fn valid_observed() -> ObservedSchema {
        ObservedSchema {
            uniques: vec![
                ObservedUnique {
                    table: "accounts".into(),
                    cols: vec!["handle".into()],
                    exprs: None,
                    pred: None,
                    nulls_not_distinct: false,
                    enforced: true,
                },
                ObservedUnique {
                    table: "coupons".into(),
                    cols: vec![],
                    exprs: Some("lower(code)".into()),
                    pred: None,
                    nulls_not_distinct: false,
                    enforced: true,
                },
                ObservedUnique {
                    table: "grants".into(),
                    cols: vec!["owner".into()],
                    exprs: None,
                    pred: Some("(active = 1)".into()),
                    nulls_not_distinct: false,
                    enforced: true,
                },
                ObservedUnique {
                    table: "notes".into(),
                    cols: vec!["holder".into(), "title".into()],
                    exprs: None,
                    pred: None,
                    nulls_not_distinct: true,
                    enforced: true,
                },
            ],
            references: vec![
                ObservedReference {
                    table: "grants".into(),
                    cols: vec!["owner".into()],
                    ref_table: "accounts".into(),
                    ref_cols: vec!["id".into()],
                    enforced: true,
                    deferred: true,
                },
                ObservedReference {
                    table: "notes".into(),
                    cols: vec!["holder".into()],
                    ref_table: "accounts".into(),
                    ref_cols: vec!["id".into()],
                    enforced: true,
                    deferred: false,
                },
            ],
            required: vec![],
        }
    }

    #[test]
    fn matching_schema_passes() {
        let dep = sample_dep();
        let obs = valid_observed();
        assert_eq!(match_schema(&dep, &obs), Ok(()));
    }

    #[test]
    fn rejects_not_valid_foreign_key() {
        let dep = sample_dep();
        let mut obs = valid_observed();
        obs.references[1].enforced = false;
        let err = match_schema(&dep, &obs).unwrap_err();
        assert_eq!(err.mismatches.len(), 1);
        assert!(err.mismatches[0].detail.contains("NOT VALID"), "{err}");
        assert_eq!(err.mismatches[0].table, "notes");
    }

    #[test]
    fn rejects_invalid_unique_index() {
        let dep = sample_dep();
        let mut obs = valid_observed();
        obs.uniques[0].enforced = false;
        let err = match_schema(&dep, &obs).unwrap_err();
        assert_eq!(err.mismatches.len(), 1);
        assert!(err.mismatches[0].detail.contains("not valid/enforced"), "{err}");
    }

    #[test]
    fn rejects_missing_expression_or_partial_unique_and_deferred_mismatch() {
        let dep = sample_dep();
        let mut obs = valid_observed();
        obs.uniques[1].exprs = Some("upper(code)".into());
        obs.uniques[2].pred = Some("(active = 2)".into());
        obs.references[0].deferred = false;
        let err = match_schema(&dep, &obs).unwrap_err();
        assert_eq!(err.mismatches.len(), 3, "{err}");
    }
}
