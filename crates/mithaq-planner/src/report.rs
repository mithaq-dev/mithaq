//! The checker's report for a catalog under a deployment: per deed its paths and multipliers, its
//! sites (reached or why not), its effect, its premises' protection, its refusals and lints; then
//! the guarantees; then every refused design with its line.

use crate::checks::*;
use crate::*;

pub struct Printed {
    pub findings: Vec<Finding>,
    pub traces: Vec<DeedTrace>,
}

pub fn print(cat: &Catalog, dep: &Deployment, before: &dyn Fn(&str) -> Option<String>) -> Printed {
    quiet_panics();
    let traces: Vec<DeedTrace> = cat.deeds.iter().map(|d| (d.trace)()).collect();
    // The index: every path of every deed (a deed over the budget enters as "any value" per site).
    let every: Vec<DeedTrace> = cat.deeds.iter().map(|d| (d.trace_paths)(20_000)).collect();
    let ix = Index::build(&every, dep);
    for t in every.iter().filter(|t| t.truncated) {
        println!("index: {} has more than 20000 paths: each of its sites enters as \"may write these fields with any value\"", t.name);
    }
    // The checks read every path where there are few enough, else the default trace.
    let checked: Vec<&DeedTrace> = traces.iter().zip(&every).map(|(c, e)| if e.truncated { c } else { e }).collect();
    let g = guarantees(&ix, dep, cat, &checked);
    let mut all: Vec<Finding> = g.findings.clone();
    for ((e, t), every_path) in cat.deeds.iter().zip(&traces).zip(&checked) {
        let ps = paths(e, 50_000);
        println!("\n== {} (decides in {}; {})", t.name, t.decides_in, t.file.rsplit_once("src/").map(|(_, r)| r).unwrap_or(t.file));
        let mult: Vec<String> = ps.multipliers.iter().map(|(at, m)| format!("x{m:.1} ({at})")).collect();
        println!(
            "paths: {}{} [first kit: {}]; largest multipliers: {}",
            ps.count,
            if ps.capped { "+ (capped)" } else { "" },
            before(t.name).unwrap_or_else(|| "-".into()),
            if mult.is_empty() { "none".into() } else { mult.join(", ") }
        );
        let mut per: std::collections::BTreeMap<String, usize> = Default::default();
        for p in &every_path.paths {
            if let Outcome::Done { writes } = &p.outcome {
                for w in writes {
                    if let Write::Each { branches, .. } = &w.write {
                        if !branches.is_empty() {
                            per.insert(w.at.clone(), branches.len());
                        }
                    }
                }
            }
        }
        if !per.is_empty() {
            println!("per record (each loop: every path of its body, traced once as a summary; it does not multiply the paths): {}", per.iter().map(|(at, n)| format!("{n} branches ({at})")).collect::<Vec<_>>().join(", "));
        }
        println!(
            "trace: {:?}, {} runs{}, {} ms (every path counted: {} ms)",
            t.tracing,
            t.paths.len(),
            if t.truncated { " TRUNCATED" } else { "" },
            t.millis,
            ps.millis
        );
        // records the trace cannot tell apart: none expected
        let bound: std::collections::BTreeSet<&String> = t.binding.iter().chain(&every_path.binding).collect();
        if !bound.is_empty() {
            println!("ambiguous records ({}):", bound.len());
            for b in bound {
                println!("  {b}");
            }
        }
        let mut fs = Vec::new();
        let (sl, sf) = soundness(t);
        println!("sites ({}):", t.sites.len());
        for l in sl {
            println!("  {l}");
        }
        fs.extend(sf);
        let (el, ef) = effects(dep, every_path);
        println!("effect:");
        for l in el {
            println!("  {l}");
        }
        fs.extend(ef);
        let (pl, pf) = premises_among(&ix, dep, every_path, &checked);
        println!("premises:");
        for l in pl {
            println!("  {l}");
        }
        fs.extend(pf);
        // the accepted gaps, never as a guard
        let (al, af) = accepted(&ix, dep, every_path);
        if !al.is_empty() {
            println!("accepted gaps (the reference tolerates them; not guarded):");
            for l in al {
                println!("  {l}");
            }
        }
        fs.extend(af);
        // the premises reading a kind that can carry a mark, and their policies
        let (ml, mf) = marks(every_path);
        if !ml.is_empty() {
            println!("mark policies (kernel policy, scope, wait):");
            for l in ml {
                println!("  {l}");
            }
        }
        fs.extend(mf);
        // the staged claims this deed reads through or writes under
        let (sl2, sf2) = staged_claims(every_path);
        if !sl2.is_empty() {
            println!("staged claims (kernel through):");
            for l in sl2 {
                println!("  {l}");
            }
        }
        fs.extend(sf2);
        // the token relays this deed queues or delivers
        let (tl, tf) = token_relays(every_path);
        if !tl.is_empty() {
            println!("token relays (kernel token_relay):");
            for l in tl {
                println!("  {l}");
            }
        }
        fs.extend(tf);
        // the fencing relays this deed queues or delivers
        let (fl, ff) = fence_relays(every_path);
        if !fl.is_empty() {
            println!("fencing relays (kernel fence_relay):");
            for l in fl {
                println!("  {l}");
            }
        }
        fs.extend(ff);
        // the reads written values come from: guarded ones one per line, the rest named and the
        // reads answer fields come from (kernel), under their own heading
        let (vl, vf) = values_among(&ix, dep, every_path, &checked);
        let (al, vl): (Vec<String>, Vec<String>) = vl.into_iter().partition(|l| l.starts_with(mithaq::inspect::ANSWER));
        for (head, vl) in [("written values (the reads each comes from, held to the landing):", vl), ("answer fields (the reads each comes from, held to the landing):", al)] {
            let (safe, kept): (Vec<String>, Vec<String>) = vl.into_iter().partition(|l| l.ends_with(": safe") || l.ends_with(": input"));
            if !kept.is_empty() || !safe.is_empty() {
                println!("{head}");
                for l in kept {
                    println!("  {l}");
                }
                if !safe.is_empty() {
                    let names: Vec<&str> = safe.iter().map(|l| l.rsplit_once(": ").map_or(l.as_str(), |x| x.0)).collect();
                    println!("  safe (no write can change what they read): {}", names.join("; "));
                }
            }
        }
        fs.extend(vf);
        // the defects the deed names: a fault, never a refusal path
        if !t.defects.is_empty() {
            println!("defects (a fault at request time; never a refusal): {}", t.defects.iter().map(|(at, why)| format!("{why} ({at})")).collect::<Vec<_>>().join("; "));
        }
        let (rl, rf) = refusals(t, g.codes.get(t.name));
        println!("refusals: {}", rl.join("; "));
        fs.extend(rf);
        for c in g.codes.get(t.name).into_iter().flatten() {
            println!("  {} can come from the landing ({})", c.0, c.1);
        }
        let lf = lints(every_path);
        fs.extend(lf);
        let mine: Vec<&Finding> = fs.iter().chain(g.findings.iter().filter(|f| f.deed == t.name)).collect();
        if mine.is_empty() {
            println!("findings: none");
        } else {
            println!("findings:");
            for f in mine {
                println!("  [{}] {}: {}", f.what, f.at, f.text);
            }
        }
        all.extend(fs);
    }
    println!("\n== guarantees");
    for l in &g.lines {
        println!("{l}");
    }
    Printed { findings: all, traces }
}
