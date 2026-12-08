//! Commit-time landing SQL builder: locks, re-checks, writes, clauses, and owed work.

use super::*;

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
        // Span-independent SQL label so formatting/moving lines never drifts `land_<hash>`
        // (even when `world.ensure`/`world.require` sets `a.label` to `file.rs:line:col`).
        let sql_label = format!("q#{qi}");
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
                    checks.push(check(&cur, &sql_label));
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
                    checks.push(check(&format!("({same}) IS NOT TRUE"), &sql_label));
                    continue;
                }
                if let Some(cur) = l.val().and_then(|v| pg.value_now(l, &v, ctx)) {
                    checks.push(check(&cur, &sql_label));
                }
            }
        } else if let Some(s) = pg.atom(&a.atom, a.answer, ctx) {
            checks.push(check(&format!("({s}) IS NOT TRUE"), &sql_label));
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
            // Span-independent SQL label so formatting/moving lines never drifts `land_<hash>`.
            let sql_label = format!("set:{}#{}", sel.kind, seen.len() - 1);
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
            checks.push(check(&failed, &sql_label));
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
        let sql_label = format!("q#{}", ms[0].0);
        let head = &stmts[*i][..stmts[*i].len() - tail.len()];
        let more = if conds.is_empty() { String::new() } else { format!(" AND {}", conds.join(" AND ")) };
        stmts[*i] = format!("{head} WHERE {kw}{more}; IF NOT FOUND THEN RAISE EXCEPTION 'recheck:{}'; END IF;", sql_label.replace('\'', "''"));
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
    #[cfg(any(test, feature = "test-hooks"))]
    let held_after_pre = HOLD_AFTER_PRE.with(|h| h.borrow_mut().take_if(|(d, _)| d == deed).map(|x| x.1));
    #[cfg(not(any(test, feature = "test-hooks")))]
    let held_after_pre: Option<i64> = None;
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

#[cfg(any(test, feature = "test-hooks"))]
thread_local! {
    /// The next landing of a deed built on this thread holds, after its early reads and before its
    /// locks, on a shared advisory key a race test holds: (deed, key).
    static HOLD_AFTER_PRE: std::cell::RefCell<Option<(String, i64)>> = const { std::cell::RefCell::new(None) };
}

#[cfg(any(test, feature = "test-hooks"))]
pub fn hold_after_pre(deed: &str, key: i64) {
    HOLD_AFTER_PRE.with(|h| *h.borrow_mut() = Some((deed.to_string(), key)));
}

#[cfg(any(test, feature = "test-hooks"))]
thread_local! {
    /// (a race test's switch) The next landings of a deed built on this thread drop one named
    /// re-check (`recheck:<label>`): (deed, label). A race its other re-checks would hide is shown
    /// on the one the test means to watch.
    static SKIP_RECHECK: std::cell::RefCell<Option<(String, String)>> = const { std::cell::RefCell::new(None) };
}

#[cfg(any(test, feature = "test-hooks"))]
pub fn skip_recheck(deed: &str, label: &str) {
    SKIP_RECHECK.with(|h| *h.borrow_mut() = Some((deed.to_string(), label.to_string())));
}

#[cfg(any(test, feature = "test-hooks"))]
pub fn skip_recheck_off() {
    SKIP_RECHECK.with(|h| *h.borrow_mut() = None);
}

#[cfg(any(test, feature = "test-hooks"))]
fn skipped_recheck(deed: &str, label: &str) -> bool {
    SKIP_RECHECK.with(|h| h.borrow().as_ref().is_some_and(|(d, l)| d == deed && l == label))
}

#[cfg(not(any(test, feature = "test-hooks")))]
#[inline(always)]
fn skipped_recheck(_deed: &str, _label: &str) -> bool {
    false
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
        let gcol = native_field_col(g.on.name, gf, &format!("g.{}", q(gf)));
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
                let wcol = native_field_col(kind, wf, &q(wf));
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
pub(super) fn split_values(s: &str) -> Option<(&str, &str, &str)> {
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

