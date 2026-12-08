//! Per-write SQL emission, disjunction normalization, and grouped-write helpers.

use super::*;

/// Emits the SQL statement for a single write.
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
        Some(t) if t.ends_with("[]") => String::new(),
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
pub(super) fn group_sql(pg: &Pg, w: &Write) -> Result<String, String> {
    let kind = w.kind();
    let t = pg.table(kind);
    let arr = |c: &str, e: &Expr| -> Result<String, String> { arr_lit(kind, c, &wval(e).ok_or(format!("{kind}.{c}: no value"))?).ok_or(format!("{kind}.{c}: no array of its values")) };
    let arrs = |fs: &[(String, Expr)]| -> Result<Vec<String>, String> { fs.iter().map(|(c, e)| arr(c, e)).collect() };
    let names = |fs: &[(String, Expr)]| fs.iter().map(|(c, _)| q(c)).collect::<Vec<_>>();
    let u_col = |c: &str| match cast_of(kind, c) {
        Some(t) if t.ends_with("[]") => format!("u.{}::{t}", q(c)),
        _ => format!("u.{}", q(c)),
    };
    let select_unnest = |fs: &[(String, Expr)]| -> Result<String, String> {
        let has_arr_cast = fs.iter().any(|(c, _)| cast_of(kind, c).is_some_and(|t| t.ends_with("[]")));
        if has_arr_cast {
            let proj: Vec<String> = fs.iter().map(|(c, _)| u_col(c)).collect();
            Ok(format!("SELECT {} FROM unnest({}) u({})", proj.join(", "), arrs(fs)?.join(", "), names(fs).join(", ")))
        } else {
            Ok(format!("SELECT * FROM unnest({})", arrs(fs)?.join(", ")))
        }
    };
    let missing = |key: &[(String, Expr)]| -> Result<String, String> {
        let m: Vec<String> = key.iter().map(|(c, _)| format!("x.{} = {}", q(c), u_col(c))).collect();
        Ok(format!("IF EXISTS (SELECT 1 FROM unnest({}) u({}) WHERE NOT EXISTS (SELECT 1 FROM {t} x WHERE {})) THEN RAISE EXCEPTION 'unappliable:{kind}'; END IF;", arrs(key)?.join(", "), names(key).join(", "), m.join(" AND ")))
    };
    Ok(match w {
        Write::Insert { fields, same, on, .. } => {
            let ins = format!("INSERT INTO {t} ({}) {}", names(fields).join(", "), select_unnest(fields)?);
            let info = kind_info(kind).ok_or("a kind with no fields")?;
            if !*same {
                format!("{ins};")
            } else if !on.is_empty() {
                let on = unique_key(&pg, kind)?;
                format!("{ins} ON CONFLICT ({}) DO NOTHING;", on.iter().map(|f| q(f)).collect::<Vec<_>>().join(", "))
            } else {
                let key = info.key.iter().map(|k| q(k)).collect::<Vec<_>>().join(", ");
                let same: Vec<String> = fields.iter().map(|(c, _)| if info.key.contains(&c.as_str()) { format!("x.{} = {}", q(c), u_col(c)) } else { format!("x.{} IS NOT DISTINCT FROM {}", q(c), u_col(c)) }).collect();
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
                    Expr::Bin { op: BinOp::Add, l, r } if **l == Expr::Old => (&**r, format!("{} = {t}.{} + {}", q(c), q(c), u_col(c))),
                    Expr::Bin { op: BinOp::Max, l, r } if **l == Expr::Old => (&**r, format!("{} = GREATEST({t}.{}, {})", q(c), q(c), u_col(c))),
                    Expr::Bin { op: BinOp::Min, l, r } if **l == Expr::Old => (&**r, format!("{} = LEAST({t}.{}, {})", q(c), q(c), u_col(c))),
                    other => (other, format!("{} = {}", q(c), u_col(c))),
                };
                cols.push((c.clone(), r.clone()));
                parts.push(form);
            }
            let on: Vec<String> = key.iter().map(|(c, _)| format!("{t}.{} = {}", q(c), u_col(c))).collect();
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
            format!("INSERT INTO {t} ({}) {} ON CONFLICT ({keys}) DO UPDATE SET {};", names(rec).join(", "), select_unnest(rec)?, parts?.join(", "))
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
