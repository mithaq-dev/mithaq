//! Diagrams in mermaid: one deed's reads, premises (with their protection), claims and writes
//! (`deed`); and who waits for whom across deeds, from the contention report (`waits`).

use crate::contention::Contention;
use crate::*;
use std::collections::{BTreeMap, BTreeSet};

fn esc(s: &str) -> String {
    s.replace('"', "'").replace('<', "&lt;").replace('>', "&gt;")
}

/// How a question or a value is shown: a premise by its enum variant (its label is the variant in
/// snake case, `payer_is_active` → `PayerIsActive`), anything else by its name; the source position
/// split off as a hint.
pub fn shown(label: &str) -> (String, Option<String>) {
    if let Some(at) = label.strip_prefix("(unnamed, ").and_then(|r| r.strip_suffix(')')) {
        return ("unnamed question".into(), Some(at.into()));
    }
    if let Some((name, at)) = label.strip_suffix(')').and_then(|r| r.rsplit_once(" (")).filter(|(_, at)| at.contains(".rs:")) {
        return (name.into(), Some(at.into()));
    }
    if !label.is_empty() && label.chars().all(|c| c.is_ascii_lowercase() || c == '_') {
        let pascal = label.split('_').map(|w| w.get(..1).map(|f| f.to_ascii_uppercase() + &w[1..]).unwrap_or_default()).collect();
        return (pascal, None);
    }
    (label.into(), None)
}

/// A name with its hint, on one line: `name (file:line)`.
pub fn shown_line(label: &str) -> String {
    match shown(label) {
        (n, Some(at)) => format!("{n} ({at})"),
        (n, None) => n,
    }
}

/// A write by its site name (`part#n`), its position as the hint.
pub fn write_line(w: &W) -> String {
    match &w.site {
        Some(s) => format!("{s} ({})", w.at),
        None => w.at.clone(),
    }
}

pub fn deed(ix: &Index, dep: &Deployment, t: &DeedTrace, all: &[&DeedTrace]) -> String {
    // each question's kinds, by its label (as the report names it)
    let mut kinds_of: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut claims: BTreeSet<(String, bool)> = BTreeSet::new();
    let mut writes: BTreeSet<(String, String, String)> = BTreeSet::new();
    // each write's site name, by its position (a written value is labelled by its write's position)
    let mut site_at: BTreeMap<String, String> = BTreeMap::new();
    let mut refused: BTreeSet<String> = BTreeSet::new();
    for p in &t.paths {
        let ws: &[W] = match &p.outcome {
            Outcome::Done { writes } => writes,
            _ => &[],
        };
        if let Outcome::Refused { code, .. } = &p.outcome {
            refused.insert(code.to_string());
        }
        for a in path_questions(&p.asked, ws).iter().chain(value_questions(ws).iter()) {
            let label = a.label.clone().unwrap_or_else(|| format!("(unnamed, {})", a.at));
            let label = label.strip_prefix(mithaq::inspect::SOURCE).map(String::from).unwrap_or(label);
            kinds_of.entry(label).or_default().extend(kinds_read(&a.atom));
        }
        for c in &p.locks {
            claims.insert((c.kind.clone(), c.shared));
        }
        let mut flat = Vec::new();
        checks::flat(&[], ws, &mut flat);
        for (_, w) in flat {
            if !matches!(w.write, Write::Each { .. }) {
                writes.insert((format!("{} {}", w.write.op(), w.write.kind()), w.site.clone().unwrap_or_default(), w.at.clone()));
                if let Some(site) = &w.site {
                    site_at.insert(w.at.clone(), site.clone());
                }
            }
        }
    }
    let (pl, _) = checks::premises_among(ix, dep, t, all);
    let (vl, _) = checks::values_among(ix, dep, t, all);
    let mut out = vec![format!("flowchart LR"), format!("  req([\"{} request\"])", t.name)];
    let kinds: BTreeSet<&String> = kinds_of.values().flatten().collect();
    let kid = |k: &str| format!("k_{}", k.replace(['#', ' ', '.'], "_"));
    for k in &kinds {
        out.push(format!("  {}[(\"read {}\")]", kid(k), k));
        out.push(format!("  req --> {}", kid(k)));
    }
    out.push("  decide{\"decide\"}".to_string());
    // premises, then written values: each line `label: protection`
    let mut n = 0;
    for (head, lines) in [("premise", &pl), ("value", &vl)] {
        for l in lines {
            let Some((label, prot)) = l.split_once(": ") else { continue };
            if head == "value" && (prot == "safe" || prot == "input") {
                continue;
            }
            n += 1;
            let prot = prot.split(" — ").next().unwrap_or(prot);
            let (head, label) = match label.strip_prefix(mithaq::inspect::ANSWER) {
                Some(l) => ("answer field", l),
                None => (head, label),
            };
            let id = format!("p{n}");
            // the name first, the protection, then the source position as a hint; a written value
            // by its write's site name
            let (name, at) = shown(label);
            let (head, name) = match (head, name.strip_prefix("value of "), &at) {
                ("value", Some(v), Some(a)) => ("written value", match site_at.get(a.as_str()) {
                    Some(site) => format!("{v} by {site}"),
                    None => v.to_string(),
                }),
                _ => (head, name),
            };
            let hint = at.map(|a| format!("<br/>at {}", esc(&a))).unwrap_or_default();
            out.push(format!("  {id}{{{{\"{head} {}<br/>{}{hint}\"}}}}", esc(&name), esc(prot)));
            let full = if head == "answer field" { format!("{}{label}", mithaq::inspect::ANSWER) } else { label.to_string() };
            for k in kinds_of.get(&full).into_iter().flatten() {
                out.push(format!("  {} --> {id}", kid(k)));
            }
            if kinds_of.get(&full).is_none_or(|k| k.is_empty()) {
                out.push(format!("  req --> {id}"));
            }
            out.push(format!("  {id} --> decide"));
        }
    }
    for (i, (k, shared)) in claims.iter().enumerate() {
        out.push(format!("  c{i}[[\"claim {k} ({})\"]]", if *shared { "shared" } else { "exclusive" }));
        out.push(format!("  c{i} --> decide"));
    }
    if !refused.is_empty() {
        out.push(format!("  refused([\"refused: {}\"])", esc(&refused.into_iter().collect::<Vec<_>>().join(", "))));
        out.push("  decide -. refuses .-> refused".into());
    }
    for (i, (w, site, at)) in writes.iter().enumerate() {
        let site = if site.is_empty() { String::new() } else { format!(" by {site}") };
        out.push(format!("  w{i}[/\"{}{}<br/>at {}\"/]", esc(w), esc(&site), esc(at)));
        out.push(format!("  decide --> w{i}"));
    }
    out.join("\n")
}

/// Who waits for whom: an edge between two deeds for the keys they both take, one of them
/// exclusively. `only`: the deeds to keep (none: all).
pub fn waits(c: &Contention, only: &[&String]) -> String {
    let mut out = vec!["flowchart LR".to_string()];
    let keep = |d: &str| only.is_empty() || only.iter().any(|o| o.as_str() == d);
    for ((a, b), ks) in c.pairs() {
        if !(keep(a) || keep(b)) {
            continue;
        }
        let ks: Vec<String> = ks.into_iter().collect();
        let label = if ks.len() > 3 { format!("{}, +{}", ks[..3].join(", "), ks.len() - 3) } else { ks.join(", ") };
        if a == b {
            out.push(format!("  {a} <-- \"{}\" --> {a}", esc(&label)));
        } else {
            out.push(format!("  {a} <-- \"{}\" --> {b}", esc(&label)));
        }
    }
    let hot: BTreeSet<(String, &str)> = c.hot().into_iter().map(|(k, d, _)| (k, d)).filter(|(_, d)| keep(d)).collect();
    for (i, (k, d)) in hot.iter().enumerate() {
        out.push(format!("  hot{i}((\"HOT {}\")) -.- {d}", esc(k)));
    }
    out.join("\n")
}
