//! Startup PostgreSQL constraint verification (`pg_catalog` query from Phase 0 Probe 6).
//!
//! Checks that every unique constraint (plain, composite, expression, partial, nullable) and
//! every enforced foreign key declared in a [`Deployment`] actually exists and is valid/enforced
//! in the connected PostgreSQL database, and that no column a kind does not declare must be
//! given on insert (`NOT NULL`, no default, not identity, not generated): such a column fails every
//! insert of the kind (`23502`), so `connect` refuses it at startup.

use std::collections::BTreeSet;
use std::fmt;

use mithaq::inspect::kind_info;
use mithaq_planner::{is_expr_key, Deployment};

use crate::conn::Pool;

/// The verified `pg_catalog` query (`p6-constraints.sql`) inspecting all unique indexes/constraints
/// and foreign keys on the deployment's mapped tables in `current_schema()`.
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
JOIN pg_namespace n ON n.oid = c.relnamespace \
WHERE i.indisunique \
  AND n.nspname = current_schema() AND c.relname = ANY($1::text[]) \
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
JOIN pg_namespace n ON n.oid = c.relnamespace \
WHERE con.contype = 'f' AND n.nspname = current_schema() AND c.relname = ANY($1::text[]) \
ORDER BY 1, 2, 3";

/// The declared tables' columns an insert must give: `NOT NULL`, no default, not an identity and not
/// generated.
pub const REQUIRED_COLUMNS_SQL: &str = "\
SELECT c.relname::text AS tbl, a.attname::text AS col \
FROM pg_attribute a \
JOIN pg_class c ON c.oid = a.attrelid \
JOIN pg_namespace n ON n.oid = c.relnamespace \
WHERE n.nspname = current_schema() AND c.relname = ANY($1::text[]) AND a.attnum > 0 AND NOT a.attisdropped \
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
JOIN pg_namespace n ON n.oid = c.relnamespace \
JOIN pg_type t ON t.oid = a.atttypid \
LEFT JOIN pg_type bt ON bt.oid = CASE WHEN t.typtype = 'd' THEN t.typbasetype ELSE a.atttypid END \
WHERE n.nspname = current_schema() AND c.relname = ANY($1::text[]) AND a.attnum > 0 AND NOT a.attisdropped \
ORDER BY 1, 2";

/// The Postgres types a text assigns to as it is (`text`'s family, the numbers, `bool`, a key's
/// `uuid`, an instant's `timestamptz`): a field those hold is written and compared as it is, and
/// every other type's column takes a cast.
const NATIVE_COLUMN_TYPES: &[&str] = &["text", "varchar", "bpchar", "name", "bool", "int2", "int4", "int8", "oid", "uuid", "timestamptz"];

/// Reads every declared table's columns and records the casts a text-modelled field takes
/// (`crate::sql::record_casts`): `date`, `jsonb`, `numeric`, `inet`, `citext`, an enum, .. — the
/// columns a text literal does not assign to, which a `String` field otherwise fails on (`42804`).
/// Arrays are left as they are (their element type is the group write's own cast). Called by
/// [`crate::PgApp::connect`] once the kinds are registered.
pub async fn record_column_casts(dep: &Deployment, client: &tokio_postgres::Client) -> Result<(), SchemaError> {
    let mut by_table: std::collections::BTreeMap<&'static str, &'static str> = Default::default();
    for keeper in dep.keepers.values().filter(|k| k.name == "postgres") {
        for (kind, table) in &keeper.tables {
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
        if is_array || NATIVE_COLUMN_TYPES.contains(&name.as_str()) {
            continue;
        }
        let Some(&kind) = by_table.get(tbl.as_str()) else { continue };
        // only a field the model holds as text: a `Ty::Key` or `Ty::Instant` field's own type is
        // written already (`UUID_COLUMNS`, `typed_lit`)
        if kind_info(kind).is_none_or(|i| i.ty(&col) != mithaq::inspect::Ty::Text) {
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
/// trims outer balanced parentheses, collapses whitespace, converts Rust `==` to SQL `=`,
/// and lowercases ASCII identifiers/keywords.
fn normalize_expr(s: &str) -> String {
    let mut t = s.replace("==", "=").trim().to_string();
    loop {
        if t.starts_with('(') && t.ends_with(')') && balanced_outer(&t) {
            t = t[1..t.len() - 1].trim().to_string();
        } else {
            break;
        }
    }
    let mut out = String::with_capacity(t.len());
    let mut prev_space = false;
    for ch in t.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch.to_ascii_lowercase());
            prev_space = false;
        }
    }
    out.replace(" (", "(")
        .replace("( ", "(")
        .replace(" )", ")")
        .replace(" ,", ",")
        .replace(" =", "=")
        .replace("= ", "=")
        .trim()
        .to_string()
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
