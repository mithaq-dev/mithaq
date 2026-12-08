//! Exact DNF simplification and `Write::When` branch factoring.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap};

use mithaq_ir::{canonicalize_pred, CmpOp, Pred, Val, Write};

use crate::export::expr::{is_tautology, negate_cmp};

// ---------------------------------------------------------------------------
// Exact Boolean Simplification & Combinatorial `Write::When` Collapse
// ---------------------------------------------------------------------------

/// Splits a `Pred` into flat top-level conjuncts (sorted, deduplicated, tautologies dropped).
pub fn split_conjuncts(ps: &[Pred]) -> Vec<Pred> {
    let mut set = BTreeSet::new();
    for p in ps {
        match canonicalize_pred(p.clone()) {
            Pred::And { ps: inner } => {
                for x in inner {
                    set.insert(x);
                }
            }
            other => {
                set.insert(other);
            }
        }
    }
    set.into_iter().collect()
}

/// Checks whether two canonical predicates are exact logical complements.
pub fn are_complementary_preds(a: &Pred, b: &Pred) -> bool {
    match (a, b) {
        (Pred::Not { p }, x) | (x, Pred::Not { p }) if p.as_ref() == x => true,
        (
            Pred::Cmp {
                l: l1,
                op: op1,
                r: r1,
            },
            Pred::Cmp {
                l: l2,
                op: op2,
                r: r2,
            },
        ) if l1 == l2 && r1 == r2 && *op2 == negate_cmp(*op1) => true,
        _ => false,
    }
}

/// Collects finite value domains seen across `all_branches` for `Cmp(v, Eq, Const(c))`.
pub fn collect_variant_domains(all_branches: &[Vec<Pred>]) -> BTreeMap<Val, BTreeSet<i64>> {
    let mut dom: BTreeMap<Val, BTreeSet<i64>> = BTreeMap::new();
    for conj in all_branches {
        for lit in conj {
            if let Pred::Cmp {
                l,
                op: CmpOp::Eq,
                r,
            } = lit
            {
                if let Val::Const { n } = r.as_ref() {
                    dom.entry((**l).clone()).or_default().insert(*n);
                }
            }
        }
    }
    // Only keep multi-valued finite domains (e.g. >= 2 distinct constants).
    dom.retain(|_, vs| vs.len() >= 2);
    dom
}

fn is_subset_sorted(a: &[u32], b: &[u32]) -> bool {
    if a.len() > b.len() {
        return false;
    }
    let mut j = 0;
    for &x in a {
        while j < b.len() && b[j] < x {
            j += 1;
        }
        if j == b.len() || b[j] != x {
            return false;
        }
        j += 1;
    }
    true
}

/// Exact DNF simplification via integer-interned literals, linear hash-indexed
/// complementary literal absorption, exhaustive finite-domain absorption, and subsumption.
pub fn simplify_dnf(
    terms: &[Vec<Pred>],
    domains: &BTreeMap<Val, BTreeSet<i64>>,
) -> Vec<Vec<Pred>> {
    if terms.is_empty() {
        return Vec::new();
    }
    if terms.iter().any(|t| t.is_empty()) {
        return vec![Vec::new()];
    }

    // Intern all unique atomic `Pred` literals to `u32` IDs for fast, low-memory simplification.
    let mut lit_to_id: BTreeMap<&Pred, u32> = BTreeMap::new();
    let mut id_to_lit: Vec<&Pred> = Vec::new();
    let mut cubes: Vec<Vec<u32>> = Vec::with_capacity(terms.len());
    for term in terms {
        let mut c: Vec<u32> = Vec::with_capacity(term.len());
        for lit in term {
            let id = if let Some(&existing) = lit_to_id.get(lit) {
                existing
            } else {
                let next = id_to_lit.len() as u32;
                lit_to_id.insert(lit, next);
                id_to_lit.push(lit);
                next
            };
            c.push(id);
        }
        c.sort_unstable();
        c.dedup();
        cubes.push(c);
    }
    cubes.sort_unstable();
    cubes.dedup();

    let n_lits = id_to_lit.len();
    let mut comp: Vec<Option<u32>> = vec![None; n_lits];
    for i in 0..n_lits {
        if comp[i].is_some() {
            continue;
        }
        for j in (i + 1)..n_lits {
            if comp[j].is_none() && are_complementary_preds(id_to_lit[i], id_to_lit[j]) {
                comp[i] = Some(j as u32);
                comp[j] = Some(i as u32);
                break;
            }
        }
    }

    // Precompute interned finite-domain literal groups (`v == d` for all `d ∈ D`).
    let mut dom_groups: Vec<Vec<u32>> = Vec::new();
    for (v, vals) in domains {
        let mut group = Vec::with_capacity(vals.len());
        for &d in vals {
            let probe = Pred::Cmp {
                l: Box::new(v.clone()),
                op: CmpOp::Eq,
                r: Box::new(Val::constant(d)),
            };
            if let Some(&id) = lit_to_id.get(&probe) {
                group.push(id);
            } else {
                group.clear();
                break;
            }
        }
        if group.len() == vals.len() && group.len() >= 2 {
            group.sort_unstable();
            dom_groups.push(group);
        }
    }

    // Converges in O(number of variables) iterations (e.g. ~8 iterations on 3^5 cubes).
    for _ in 0..64 {
        if cubes.iter().any(|c| c.is_empty()) {
            return vec![Vec::new()];
        }

        // 1. Subsumption: sort by length ascending so shorter cubes subsume longer ones.
        cubes.sort_unstable_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b)));
        cubes.dedup();
        let mut kept: Vec<Vec<u32>> = Vec::with_capacity(cubes.len());
        for c in cubes {
            if !kept.iter().any(|k| is_subset_sorted(k, &c)) {
                kept.push(c);
            }
        }
        cubes = kept;

        if cubes.iter().any(|c| c.is_empty()) {
            return vec![Vec::new()];
        }

        // 2. Linear hash-indexed complementary literal absorption: `(A ∧ L) ∨ (A ∧ ¬L) → A`.
        //    Do NOT skip already-absorbed cubes when forming consensus pairs across distinct
        //    dimensions (exact Quine-McCluskey prime-implicant generation).
        let mut buckets: HashMap<Vec<u32>, Vec<(usize, u32)>> = HashMap::new();
        for (ci, c) in cubes.iter().enumerate() {
            for (pos, &lit) in c.iter().enumerate() {
                if comp[lit as usize].is_some() {
                    let mut rest = Vec::with_capacity(c.len() - 1);
                    rest.extend_from_slice(&c[..pos]);
                    rest.extend_from_slice(&c[pos + 1..]);
                    buckets.entry(rest).or_default().push((ci, lit));
                }
            }
        }
        let mut absorbed = vec![false; cubes.len()];
        let mut merged_cubes: Vec<Vec<u32>> = Vec::new();
        for (rest, entries) in buckets {
            if entries.len() < 2 {
                continue;
            }
            let mut merged_this_rest = false;
            for a in 0..entries.len() {
                let (ci, li) = entries[a];
                let want = comp[li as usize].unwrap();
                for &(cj, lj) in &entries[a + 1..] {
                    if lj == want {
                        absorbed[ci] = true;
                        absorbed[cj] = true;
                        merged_this_rest = true;
                    }
                }
            }
            if merged_this_rest {
                merged_cubes.push(rest);
            }
        }
        if !merged_cubes.is_empty() {
            let mut next = Vec::with_capacity(cubes.len());
            for (c, abs) in cubes.into_iter().zip(absorbed) {
                if !abs {
                    next.push(c);
                }
            }
            next.extend(merged_cubes);
            cubes = next;
            continue;
        }

        // 3. Linear hash-indexed exhaustive finite-domain absorption.
        let mut dom_merged = false;
        for group in &dom_groups {
            let mut dbuckets: HashMap<Vec<u32>, Vec<(usize, u32)>> = HashMap::new();
            for (ci, c) in cubes.iter().enumerate() {
                for (pos, &lit) in c.iter().enumerate() {
                    if group.binary_search(&lit).is_ok() {
                        let mut rest = Vec::with_capacity(c.len() - 1);
                        rest.extend_from_slice(&c[..pos]);
                        rest.extend_from_slice(&c[pos + 1..]);
                        dbuckets.entry(rest).or_default().push((ci, lit));
                    }
                }
            }
            let mut d_abs = vec![false; cubes.len()];
            let mut d_new: Vec<Vec<u32>> = Vec::new();
            for (rest, entries) in dbuckets {
                if entries.len() < group.len() {
                    continue;
                }
                let mut seen: Vec<u32> = entries.iter().map(|&(_, l)| l).collect();
                seen.sort_unstable();
                seen.dedup();
                if seen == *group {
                    for &(ci, _) in &entries {
                        d_abs[ci] = true;
                    }
                    d_new.push(rest);
                }
            }
            if !d_new.is_empty() {
                let mut next = Vec::with_capacity(cubes.len());
                for (c, abs) in cubes.into_iter().zip(d_abs) {
                    if !abs {
                        next.push(c);
                    }
                }
                next.extend(d_new);
                cubes = next;
                dom_merged = true;
                break;
            }
        }
        if dom_merged {
            continue;
        }

        // 4. Batched asymmetric resolution: if `A ∧ L` and `B ∧ ¬L` with `A ⊆ B`, drop `¬L` from `B ∧ ¬L`.
        let mut asym_changed = false;
        let asym_cap = { 1024 };
        if cubes.len() <= asym_cap {
            let mut removals: Vec<(usize, u32)> = Vec::new();
            for i in 0..cubes.len() {
                let ci = &cubes[i];
                for j in (i + 1)..cubes.len() {
                    let cj = &cubes[j];
                    let mut missing_lit = None;
                    let mut too_many = false;
                    for &li in ci {
                        if cj.binary_search(&li).is_err() {
                            if missing_lit.is_some() {
                                too_many = true;
                                break;
                            }
                            missing_lit = Some(li);
                        }
                    }
                    if !too_many {
                        if let Some(li) = missing_lit {
                            if let Some(cli) = comp[li as usize] {
                                if cj.binary_search(&cli).is_ok() {
                                    removals.push((j, cli));
                                }
                            }
                        }
                    }
                }
            }
            if !removals.is_empty() {
                for (j, cli) in removals {
                    cubes[j].retain(|&x| x != cli);
                }
                asym_changed = true;
            }
        }

        if !asym_changed {
            break;
        }
    }

    cubes
        .into_iter()
        .map(|c| c.into_iter().map(|id| id_to_lit[id as usize].clone()).collect())
        .collect()
}

/// Converts a simplified DNF back into a canonical `Pred`.
pub fn dnf_to_pred(dnf: &[Vec<Pred>]) -> Pred {
    if dnf.is_empty() {
        return Pred::or(Vec::new());
    }
    if dnf.iter().any(|c| c.is_empty()) {
        return Pred::and(Vec::new());
    }
    let disj: Vec<Pred> = dnf.iter().map(|c| Pred::and(c.clone())).collect();
    canonicalize_pred(Pred::or(disj))
}

/// Collapses mutually exclusive branches `(conds, writes)` inside a `Write::Each`
/// into an optional outer `Each.cond` plus a compact `Vec<Write>` using `Write::When`.
pub fn collapse_branch_writes(branches: &[(Vec<Pred>, Vec<Write>)]) -> (Option<Pred>, Vec<Write>) {
    let active: Vec<(Vec<Pred>, Vec<Write>)> = branches
        .iter()
        .filter(|(_, ws)| !ws.is_empty())
        .map(|(cs, ws)| (split_conjuncts(cs), ws.clone()))
        .collect();
    if active.is_empty() {
        return (None, Vec::new());
    }
    if active.len() == 1 {
        let (cs, ws) = &active[0];
        let cond = if cs.is_empty() {
            None
        } else {
            Some(canonicalize_pred(Pred::and(cs.clone())))
        };
        return (cond, ws.clone());
    }
    let all_conds: Vec<Vec<Pred>> = branches.iter().map(|(cs, _)| split_conjuncts(cs)).collect();
    let domains = collect_variant_domains(&all_conds);

    // Check if there is a shared condition common to ALL writing branches (not all branches).
    let common_lits: Vec<Pred> = active[0]
        .0
        .iter()
        .filter(|lit| active[1..].iter().all(|(cs, _)| cs.contains(lit)))
        .cloned()
        .collect();

    let stripped: Vec<(Vec<Pred>, Vec<Write>)> = active
        .iter()
        .map(|(cs, ws)| {
            let rem: Vec<Pred> = cs
                .iter()
                .filter(|lit| !common_lits.contains(lit))
                .cloned()
                .collect();
            (rem, ws.clone())
        })
        .collect();

    let all_stripped: Vec<Vec<Pred>> = branches
        .iter()
        .filter(|(cs, _)| {
            let sc = split_conjuncts(cs);
            common_lits.iter().all(|cl| sc.contains(cl))
        })
        .map(|(cs, _)| {
            split_conjuncts(cs)
                .into_iter()
                .filter(|lit| !common_lits.contains(lit))
                .collect()
        })
        .collect();

    let body = collapse_write_set(&stripped, &all_stripped, &domains);
    let cond = if common_lits.is_empty() {
        None
    } else {
        Some(canonicalize_pred(Pred::and(common_lits)))
    };
    (cond, body)
}

/// Factors a set of mutually exclusive `(cond_conjuncts, writes)` paths into a compact
/// `Vec<Write>` using `Write::When`, grouping writes with identical simplified conditions
/// and nesting shared outer conjuncts.
/// (MEM) A path's writes are borrowed or owned, each a `Write` or shared (`Rc<Write>`): the
/// collapse copies only what it emits.
pub fn collapse_write_set<T: std::borrow::Borrow<Write> + PartialEq, S: std::ops::Deref<Target = [T]>>(
    writing_paths: &[(Vec<Pred>, S)],
    all_paths_in_group: &[Vec<Pred>],
    domains: &BTreeMap<Val, BTreeSet<i64>>,
) -> Vec<Write> {
    if writing_paths.is_empty() {
        return Vec::new();
    }
    // Fast-path: if every writing path produces the exact same write sequence, emit it once!
    if writing_paths.iter().all(|(_, ws)| **ws == *writing_paths[0].1) {
        let ws: Vec<Write> = writing_paths[0].1.iter().map(|w| w.borrow().clone()).collect();
        if (!all_paths_in_group.is_empty() && writing_paths.len() == all_paths_in_group.len())
            || writing_paths.iter().any(|(cs, _)| cs.is_empty())
        {
            return ws;
        }
        let raw_terms: Vec<Vec<Pred>> = writing_paths.iter().map(|(cs, _)| cs.clone()).collect();
        let simp = simplify_dnf(&raw_terms, domains);
        let cond = dnf_to_pred(&simp);
        if is_tautology(&cond) {
            return ws;
        }
        return vec![Write::When { cond, body: ws }];
    }

    // Attempt exact write-occurrence factoring: collect unique writes in first-seen topological
    // order. A write one path makes n times is n writes, the k-th copy kept under the paths
    // making at least k.
    let mut ordered_writes: Vec<Write> = Vec::new();
    let mut write_idx_map: HashMap<(&Write, usize), usize> = HashMap::new();
    let mut write_paths: Vec<Vec<usize>> = Vec::new();
    let mut path_ids: Vec<Vec<usize>> = Vec::with_capacity(writing_paths.len());

    for (p_idx, (_, ws)) in writing_paths.iter().enumerate() {
        let mut copies: HashMap<&Write, usize> = HashMap::new();
        let mut ids = Vec::with_capacity(ws.len());
        for w in ws.iter().map(|w| w.borrow()) {
            let n = copies.entry(w).or_insert(0);
            *n += 1;
            let key = (w, *n);
            let pos = *write_idx_map.entry(key).or_insert_with(|| {
                ordered_writes.push(w.clone());
                write_paths.push(Vec::new());
                ordered_writes.len() - 1
            });
            if write_paths[pos].last() != Some(&p_idx) {
                write_paths[pos].push(p_idx);
            }
            ids.push(pos);
        }
        path_ids.push(ids);
    }

    // Compute an exact topological order over all unique writes across writing paths
    // (Kahn's algorithm with deterministic first-seen tie-breaking).
    let n_writes = ordered_writes.len();
    let topo_order: Option<Vec<usize>> = {
        let mut edges: BTreeSet<(usize, usize)> = BTreeSet::new();
        let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n_writes];
        let mut in_deg: Vec<usize> = vec![0; n_writes];
        for ids in &path_ids {
            for pair in ids.windows(2) {
                let (u, v) = (pair[0], pair[1]);
                if u != v && edges.insert((u, v)) {
                    adj[u].push(v);
                    in_deg[v] += 1;
                }
            }
        }
        let mut ready: BinaryHeap<Reverse<usize>> = BinaryHeap::new();
        for (idx, &deg) in in_deg.iter().enumerate() {
            if deg == 0 {
                ready.push(Reverse(idx));
            }
        }
        let mut order = Vec::with_capacity(n_writes);
        while let Some(Reverse(u)) = ready.pop() {
            order.push(u);
            for &v in &adj[u] {
                in_deg[v] -= 1;
                if in_deg[v] == 0 {
                    ready.push(Reverse(v));
                }
            }
        }
        (order.len() == n_writes).then_some(order)
    };

    let Some(topo) = topo_order else {
        // Fallback: group by unique write sequence, simplify each sequence's DNF condition, and
        // factor prefixes.
        let mut by_seq: Vec<(&[T], Vec<Vec<Pred>>)> = Vec::new();
        for (cs, ws) in writing_paths {
            let ws: &[T] = ws;
            if let Some((_, terms)) = by_seq.iter_mut().find(|(prev, _)| *prev == ws) {
                terms.push(cs.clone());
            } else {
                by_seq.push((ws, vec![cs.clone()]));
            }
        }
        let mut out = Vec::with_capacity(by_seq.len());
        for (ws, terms) in by_seq {
            if !all_paths_in_group.is_empty() && terms.len() == all_paths_in_group.len() {
                out.extend(ws.iter().map(|w| w.borrow().clone()));
                continue;
            }
            let simp = simplify_dnf(&terms, domains);
            let cond = dnf_to_pred(&simp);
            if is_tautology(&cond) {
                out.extend(ws.iter().map(|w| w.borrow().clone()));
            } else {
                out.push(Write::When { cond, body: ws.iter().map(|w| w.borrow().clone()).collect() });
            }
        }
        return factor_common_when_prefixes(out);
    };

    // Build `(simplified_cond, write)` for every unique write in exact topological order,
    // simplifying with exact DNF minimization.
    // Note: a write occurring in ALL `all_paths_in_group` simplifies to tautology `Pred::And([])`.
    let mut items: Vec<(Pred, Write)> = Vec::with_capacity(n_writes);
    for idx in topo {
        let w = ordered_writes[idx].clone();
        let pidxs = &write_paths[idx];
        let cond = if !all_paths_in_group.is_empty() && pidxs.len() == all_paths_in_group.len() {
            Pred::and(Vec::new())
        } else {
            let raw_terms: Vec<Vec<Pred>> = pidxs
                .iter()
                .map(|&i| writing_paths[i].0.clone())
                .collect();
            let simp = simplify_dnf(&raw_terms, domains);
            dnf_to_pred(&simp)
        };
        items.push((cond, w));
    }

    // Group consecutive writes sharing the exact same condition into one `Write::When`.
    let mut grouped: Vec<Write> = Vec::new();
    for (cond, w) in items {
        if is_tautology(&cond) {
            grouped.push(w);
        } else if let Some(Write::When {
            cond: prev_cond,
            body,
        }) = grouped.last_mut()
        {
            if *prev_cond == cond {
                body.push(w);
            } else {
                grouped.push(Write::When {
                    cond,
                    body: vec![w],
                });
            }
        } else {
            grouped.push(Write::When {
                cond,
                body: vec![w],
            });
        }
    }

    // One pass of outer-conjunct nesting: if 2+ consecutive `Write::When` blocks share a top-level
    // conjunct, factor it outward.
    factor_common_when_prefixes(grouped)
}

fn factor_common_when_prefixes(writes: Vec<Write>) -> Vec<Write> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < writes.len() {
        let Some(first_conj) = when_conjuncts(&writes[i]) else {
            out.push(writes[i].clone());
            i += 1;
            continue;
        };
        if first_conj.len() < 2 {
            out.push(writes[i].clone());
            i += 1;
            continue;
        }
        // Look for the longest run starting at `i` sharing at least one conjunct.
        let mut best_end = i;
        let mut best_shared: Vec<Pred> = Vec::new();
        let mut cur_shared: Vec<Pred> = first_conj.clone();
        for (j, wj) in writes.iter().enumerate().skip(i + 1) {
            let Some(cj) = when_conjuncts(wj) else {
                break;
            };
            cur_shared.retain(|p| cj.contains(p));
            if cur_shared.is_empty() {
                break;
            }
            best_end = j;
            best_shared = cur_shared.clone();
        }
        if best_end > i && !best_shared.is_empty() {
            let mut inner_body = Vec::new();
            for w in &writes[i..=best_end] {
                if let Write::When { cond, body } = w {
                    let rem: Vec<Pred> = split_conjuncts(std::slice::from_ref(cond))
                        .into_iter()
                        .filter(|p| !best_shared.contains(p))
                        .collect();
                    if rem.is_empty() {
                        inner_body.extend(body.clone());
                    } else {
                        inner_body.push(Write::When {
                            cond: canonicalize_pred(Pred::and(rem)),
                            body: body.clone(),
                        });
                    }
                }
            }
            out.push(Write::When {
                cond: canonicalize_pred(Pred::and(best_shared)),
                body: inner_body,
            });
            i = best_end + 1;
        } else {
            out.push(writes[i].clone());
            i += 1;
        }
    }
    out
}

fn when_conjuncts(w: &Write) -> Option<Vec<Pred>> {
    match w {
        Write::When { cond, .. } => {
            let cs = split_conjuncts(std::slice::from_ref(cond));
            (!cs.is_empty()).then_some(cs)
        }
        _ => None,
    }
}

