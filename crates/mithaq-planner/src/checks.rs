//! The checks over the traces, the index and the deployment. Each check returns plain lines; a
//! refused design is a `Finding` naming the line and the kernel concept.

use crate::*;
use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Clone, Debug)]
pub struct Finding {
    pub deed: String,
    pub what: &'static str,
    pub at: String,
    pub text: String,
}

/// Every write of a path with the questions asked on its way (a branch of an `each` adds its own).
pub fn flat<'a>(asked: &[Asked], ws: &'a [W], out: &mut Vec<(Vec<Asked>, &'a W)>) {
    for w in ws {
        if let Write::Each { branches, .. } = &w.write {
            for b in branches {
                let mut a = asked.to_vec();
                a.extend(b.asked.iter().cloned());
                flat(&a, &b.writes, out);
            }
        } else {
            out.push((asked.to_vec(), w));
        }
    }
}

/// The write lists of a path: its own and each `each` branch's (a mark is found by its index in its list).
pub fn lists(ws: &[W]) -> Vec<&[W]> {
    let mut out = vec![ws];
    for w in ws {
        if let Write::Each { branches, .. } = &w.write {
            for b in branches {
                out.extend(lists(&b.writes));
            }
        }
    }
    out
}

fn arena_of(kind: &str) -> String {
    kind_info(kind).map(|i| i.arena.to_string()).unwrap_or_else(|| "?".into())
}

fn width_of(w: &Write) -> usize {
    match w {
        Write::Set { sets, .. } => sets.len().max(1),
        Write::InsertAll { .. } | Write::ReplaceAll { .. } | Write::DeleteWhere { .. } => usize::MAX,
        _ => 1,
    }
}

// ---------------------------------------------------------------- premises

/// Each named precondition: its protection, the need it takes, and which keeper realizes it how.
pub fn premises(ix: &Index, dep: &Deployment, t: &DeedTrace) -> (Vec<String>, Vec<Finding>) {
    premises_among(ix, dep, t, &[t])
}

/// `premises`, with every deed's trace at hand (`all`), so that an answer read in another arena can
/// be shown held by a mark (`held_by_mark`).
pub fn premises_among(ix: &Index, dep: &Deployment, t: &DeedTrace, all: &[&DeedTrace]) -> (Vec<String>, Vec<Finding>) {
    protections(ix, dep, t, all, false)
}

/// What keeps each read a written value comes from (the values' questions, and the records and
/// lists the writes range over), as `premises` gives it for a premise.
pub fn values_among(ix: &Index, dep: &Deployment, t: &DeedTrace, all: &[&DeedTrace]) -> (Vec<String>, Vec<Finding>) {
    protections(ix, dep, t, all, true)
}

fn protections(ix: &Index, dep: &Deployment, t: &DeedTrace, all: &[&DeedTrace], values: bool) -> (Vec<String>, Vec<Finding>) {
    let mut by: BTreeMap<String, (Verdict, BTreeSet<String>, BTreeSet<String>)> = BTreeMap::new();
    let mut findings = Vec::new();
    for p in &t.paths {
        let Outcome::Done { writes } = &p.outcome else { continue };
        let inserted = inserted_kinds(writes);
        // the answer fields' reads, each on a line of its own (the landing holds the merged
        // question: guarded unless every label lets it go)
        let (plain, answers) = split_answers(&p.asked);
        let asked: Vec<Asked> = path_questions(&plain, writes);
        let valued: Vec<Asked> = value_questions(writes);
        let mine = |a: &&Asked| if values { is_source(a) || valued.iter().any(|v| v.atom == a.atom && v.label == a.label) } else { !a.real && !valued.iter().any(|v| v.atom == a.atom && v.label == a.label) };
        let answers: Vec<Asked> = if values { answers } else { vec![] };
        for a in asked.iter().filter(mine).chain(answers.iter()) {
            let v = ix.gapped(t.name, a, ix.verdict_in(&a.atom, a.answer, writes, &inserted));
            let label = a.label.clone().unwrap_or_else(|| format!("(unnamed, {})", a.at));
            let label = label.strip_prefix(mithaq::inspect::SOURCE).map(String::from).unwrap_or(label);
            let e = by.entry(label).or_insert((Verdict::Input, BTreeSet::new(), BTreeSet::new()));
            let arenas: BTreeSet<String> = kinds_read(&a.atom).iter().map(|k| arena_of(k)).collect();
            if matches!(v, Verdict::Guard { .. }) && arenas.iter().any(|x| x != t.decides_in) {
                if let Some(held) = held_by_mark(ix, dep, t, all, &asked, a) {
                    e.2.insert(held);
                    continue;
                }
                // kernel: an answer field that can change before the landing and that no keeper
                // holds is refused, unless declared (no default)
                if is_answer(a) && values {
                    findings.push(Finding {
                        deed: t.name.into(),
                        what: "stale answer field",
                        at: a.at.clone(),
                        text: format!("`{}` is read in another arena and can change before the landing: read it where the deed lands", a.label.clone().unwrap_or_default()),
                    });
                }
            }
            // the same protection on several paths or answers: its breakers are every one's
            match (&mut e.0, v) {
                (Verdict::Guard { scope: s0, breakers: b0 }, Verdict::Guard { scope: s1, breakers: b1 }) if *s0 == s1 => b0.extend(b1),
                (Verdict::Accepted { breakers: b0 }, Verdict::Accepted { breakers: b1 }) => b0.extend(b1),
                (e0, v) if v > *e0 => *e0 = v,
                _ => {}
            }
            e.1.extend(arenas);
        }
    }
    let mut lines = Vec::new();
    for (label, (v, arenas, held)) in by {
        // an accepted gap is printed under its own heading (`accepted`), never as a guard: a
        // question let go, and a premise the deed accepts whole (unless a question of it stays
        // guarded through another premise)
        let whole = t.anomalies.iter().any(|g| g.kinds.is_empty() && g.covers(&label));
        if matches!(v, Verdict::Accepted { .. }) || (whole && !matches!(v, Verdict::Guard { .. })) {
            continue;
        }
        // a premise by its variant (`PayerIsActive`), an unnamed one as "unnamed question
        // (file:line)" (`diagram::shown`); a value by its label
        let shown = if values { label.clone() } else { crate::diagram::shown_line(&label) };
        let mut line = format!("{shown}: {}{}", verdict_tag(&v), if held.is_empty() { String::new() } else { format!(" in {}", t.decides_in) });
        if let Verdict::Guard { scope, .. } = &v {
            let need = scope.need();
            let other: Vec<&String> = arenas.iter().filter(|a| **a != t.decides_in).collect();
            if !other.is_empty() {
                let names: Vec<String> = other.iter().map(|a| format!("{a} ({})", dep.keeper(a).map(|k| k.name).unwrap_or("no keeper"))).collect();
                line += &format!(" — ACROSS ARENAS: read in {}, landed in {}: no keeper holds it from the read to the landing (a named gap, kernel protect/across)", names.join(", "), t.decides_in);
            } else {
                match dep.keeper(t.decides_in).and_then(|k| k.offer.realizes.get(&need).map(|how| (k.name, how))) {
                    Some((k, how)) => line += &format!(" — {need:?} by {k}: {how}"),
                    None => findings.push(Finding {
                        deed: t.name.into(),
                        what: if label.starts_with(mithaq::inspect::ANSWER) { "stale answer field" } else if values { "unprotectable written value" } else { "unprotectable premise" },
                        at: t.file.into(),
                        text: format!("{} `{label}` needs {need:?}, which the keeper of {} does not offer", if values { "the read of" } else { "premise" }, t.decides_in),
                    }),
                }
            }
        }
        for h in held {
            line += &format!("; {h}");
        }
        lines.push(line);
    }
    (lines, findings)
}

/// The deed's accepted gaps, under their own heading: each premise let go, the rule, the reason,
/// and what the checker would have guarded it against. A gap naming a premise the deed never asks
/// is a finding.
pub fn accepted(ix: &Index, dep: &Deployment, t: &DeedTrace) -> (Vec<String>, Vec<Finding>) {
    let mut lines = Vec::new();
    let mut findings = Vec::new();
    for g in t.anomalies {
        let mut asked_by = false;
        let mut read: BTreeSet<String> = BTreeSet::new();
        let mut let_go: BTreeSet<String> = BTreeSet::new();
        let mut still: BTreeSet<String> = BTreeSet::new();
        for p in &t.paths {
            // a written value's gap covers the value questions of its field
            let mut qs = p.asked.clone();
            if let (Some(_), Outcome::Done { writes }) = (g.written(), &p.outcome) {
                qs.extend(value_questions(writes));
            }
            for a in qs.iter().filter(|a| a.preconditions().any(|l| g.covers_precondition(l))) {
                asked_by = true;
                read.extend(kinds_read(&a.atom));
                for sel in sels_of(&a.atom) {
                    for l in sel.all_lits() {
                        read.extend(kinds_read(&l.atom));
                    }
                }
                let Outcome::Done { writes } = &p.outcome else { continue };
                match ix.gapped(t.name, a, ix.verdict_in(&a.atom, a.answer, writes, &inserted_kinds(writes))) {
                    Verdict::Accepted { breakers } => let_go.extend(breakers),
                    Verdict::Guard { breakers, .. } => still.extend(breakers),
                    _ => {}
                }
            }
        }
        if !asked_by {
            findings.push(Finding {
                deed: t.name.into(),
                what: "accepted gap names no premise",
                at: t.file.into(),
                text: match g.written() {
                    _ if g.answer().is_some() => format!("an accepted answer gap: no path that lands answers {} with a value read from a record", g.answer().unwrap_or_default()),
                    Some(f) => format!("#[tolerate(written = ..)]: the deed writes no value of {f} read from a record on any path"),
                    None => format!("#[tolerate(premise = {})]: the deed asks no premise of that name on any path", g.precondition),
                },
            });
            continue;
        }
        // kernel: a declared field is inserted or set absolutely; references and a message's fields
        // (its payload) cannot be declared
        let mut kept = None;
        if let Some((kind, field)) = g.written().and_then(|w| w.split_once('.')) {
            let info = kind_info(kind);
            let key_copy = info.is_some_and(|i| i.refs.iter().any(|(f, _)| *f == field) || (i.ty(field) == Ty::Key && !i.key.contains(&field)));
            let why = if let Some(r) = g.reference {
                let arena = info.map(|i| i.arena).unwrap_or("?");
                match r.keep {
                    StoredBy::MayBeGone => {
                        kept = Some(format!("target {}: may be gone (nothing is promised of it at the landing)", r.to));
                        None
                    }
                    StoredBy::Store => match dep.keeper(arena).and_then(|k| k.offer.foreign_keys.iter().find(|fk| fk.0 == kind && fk.1 == [field] && fk.2 == r.to).map(|fk| (k.name, fk))) {
                        Some((k, fk)) => {
                            kept = Some(format!("target {}: kept by the store, {k}'s rule {}({}) -> {}({})", r.to, fk.0, fk.1.join(", "), fk.2, fk.3.join(", ")));
                            None
                        }
                        None => Some(format!("declared kept by the store, but the keeper of {arena} has no rule refusing a {kind} whose {field} names no {} (a kept reference kept by nothing is refused)", r.to)),
                    },
                }
            } else if key_copy {
                Some(format!("{field} holds a key, a reference: declare it on {kind}.{field} with `#[reference(to = ..)]`, adding `enforced` where the store enforces the foreign key or `may_be_gone` where a dangling key is accepted"))
            } else if info.is_some_and(|i| i.message) {
                Some("a message's field is its payload, which cannot be declared".to_string())
            } else {
                let mut relative = None;
                for p in &t.paths {
                    let Outcome::Done { writes } = &p.outcome else { continue };
                    let mut ws = Vec::new();
                    flat(&[], writes, &mut ws);
                    for (_, w) in ws {
                        if let Write::Set { kind: k, sets, .. } = &w.write {
                            if k == kind && sets.iter().any(|(f, e)| f == field && e.has_old()) {
                                relative = Some(format!("set relatively at {} (a declared field is inserted or set absolutely)", w.at));
                            }
                        }
                    }
                }
                relative
            };
            if let Some(why) = why {
                findings.push(Finding { deed: t.name.into(), what: "written gap not declarable", at: t.file.into(), text: format!("{}: {why}", g.precondition) });
            }
        }
        let deeds = |b: &BTreeSet<String>| {
            let mut d: Vec<&str> = b.iter().map(|x| x.split('@').next().unwrap_or("")).collect();
            d.dedup();
            d.join(",")
        };
        let mut line = format!(
            "{}{}: {}",
            crate::diagram::shown_line(g.precondition),
            g.rule.map(|r| format!(" [rule {r}]")).unwrap_or_default(),
            if g.kinds.is_empty() { "not guarded".to_string() } else { format!("not guarded against writes of {}", g.kinds.join(", ")) }
        );
        line += &if let_go.is_empty() { " — nothing in this catalog writes what it reads".to_string() } else { format!(" — lets go writes by {}", deeds(&let_go)) };
        let unread: Vec<&&str> = g.kinds.iter().filter(|k| !read.contains(**k)).collect();
        if !unread.is_empty() && g.written().is_none() {
            line += &format!("; the premise reads no {} here (the port leaves out what the reference reads of it)", unread.iter().map(|k| k.to_string()).collect::<Vec<_>>().join(", "));
        }
        if !still.is_empty() {
            line += &format!("; still guarded against {} (its questions are asked outside the gap too)", deeds(&still));
        }
        if let Some(k) = kept {
            line += &format!("; {k}");
        }
        line += &format!("; because: {}", g.because);
        lines.push(line);
    }
    (lines, findings)
}

/// The values a question pins the records it reads to: a keyed read's key, a selection's
/// equalities (`file_key == x` pins `x`).
fn pinned_values(atom: &Atom) -> Vec<Expr> {
    let mut out = Vec::new();
    if let Atom::Exists { key, .. } = atom {
        out.extend(key.iter().map(|(_, e)| e.clone()));
    }
    for sel in sels_of(atom) {
        for l in sel.pred.iter().flatten() {
            if let (Atom::Cmp { l: x, op: CmpOp::Eq, r: y }, 0) = (&l.atom, l.answer) {
                for (f, o) in [(x, y), (y, x)] {
                    if matches!(f, Expr::Field { src: Src::Elem { depth, .. }, .. } if *depth == sel.depth) && !o.mentions_elem(sel.depth) {
                        out.push(o.clone());
                    }
                }
            }
        }
    }
    out
}

/// The values a write names: its key, the values it sets, the record it inserts.
fn named_values(w: &Write) -> Vec<Expr> {
    match w {
        Write::Insert { fields, .. } | Write::InsertAll { fields, .. } | Write::ReplaceAll { fields, .. } => fields.iter().map(|(_, e)| e.clone()).collect(),
        Write::Set { key, sets, .. } => key.iter().chain(sets).map(|(_, e)| e.clone()).collect(),
        Write::Delete { key, .. } => key.iter().map(|(_, e)| e.clone()).collect(),
        _ => vec![],
    }
}

/// An answer read in another arena than the deed decides in is held from the read to the landing by
/// a mark, the kernel's way, when:
/// - the deed's path reads a mark `M` by a key the answer is pinned to (`Removal` of the file), and
///   no write in the index ever deletes an `M` (a mark, once written, stays: a tombstone); read
///   absent, in the arena the deed decides in (so the landing protects that read);
/// - every write that can change the answer lands only on the other side of that mark: if the deed
///   read `M` absent, the write is owed after an `M` of the key it names (the mark lands first, and
///   the deed's landing then refuses), or its deed read that `M` present before writing; if the
///   deed read `M` present, the write's deed read that `M` absent, protected where it decides.
///
/// `None` when any write fails: the gap stays named.
pub fn held_by_mark(ix: &Index, _dep: &Deployment, t: &DeedTrace, all: &[&DeedTrace], asked: &[Asked], a: &Asked) -> Option<String> {
    let pins = pinned_values(&a.atom);
    let breakers = ix.breakers(&a.atom, a.answer);
    for m in asked {
        let Atom::Exists { kind: mk, key: mkey } = &m.atom else { continue };
        let [(_, mval)] = mkey.as_slice() else { continue };
        // read absent, it must stay absent to the landing: the deed's own keeper protects it; read
        // present, it stays present (a mark is never deleted, checked below)
        if !pins.contains(mval) || (m.answer == 1 && arena_of(mk) != t.decides_in) {
            continue;
        }
        let tombstone = ix.of(mk).iter().all(|f| match &f.what {
            WKind::Delete | WKind::DeleteWhere { .. } => false,
            WKind::Any { op, .. } => !(op.contains("delete") || op == "replace_all" || op == "?"),
            _ => true,
        });
        if !tombstone {
            continue;
        }
        let absent = m.answer == 1;
        let asks = |asked: &[Asked], named: &[Expr], present: bool| {
            asked.iter().find(|x| matches!(&x.atom, Atom::Exists { kind, key } if kind == mk && x.answer == if present { 0 } else { 1 } && key.len() == 1 && named.contains(&key[0].1))).map(|x| x.at.clone())
        };
        let mut how = Vec::new();
        let mut ok = true;
        'facts: for f in ix.writes.values().flatten().filter(|f| breakers.contains(&format!("{}@{}", f.deed, f.at))) {
            let Some(bt) = all.iter().find(|x| x.name == f.deed) else {
                ok = false;
                break;
            };
            if !f.reached || bt.truncated {
                ok = false;
                break;
            }
            let mut seen = false;
            for p in &bt.paths {
                let Outcome::Done { writes } = &p.outcome else { continue };
                let mut fl = Vec::new();
                flat(&p.asked, writes, &mut fl);
                for list in lists(writes) {
                    for w in list.iter().filter(|w| w.at == f.at && w.write.kind() == f.kind) {
                        seen = true;
                        let path_asked = fl.iter().find(|(_, x)| std::ptr::eq(*x, w)).map(|(a, _)| a.as_slice()).unwrap_or(&p.asked);
                        let named = named_values(&w.write);
                        let by_mark = match (&w.step, absent) {
                            (Step::Outbox { mark: Some(i), .. }, true) => list.get(*i).filter(|mw| mw.write.kind() == mk && matches!(&mw.write, Write::Insert { fields, .. } if fields.iter().any(|(_, e)| named.contains(e)))).map(|mw| format!("{} owed after it ({})", f.at, mw.at)),
                            _ => None,
                        };
                        let by_ask = asks(path_asked, &named, absent).filter(|_| absent || bt.decides_in == arena_of(mk)).map(|at| format!("{} of {} asks it {} ({at})", f.at, f.deed, if absent { "present" } else { "absent" }));
                        match by_mark.or(by_ask) {
                            Some(h) => {
                                if !how.contains(&h) {
                                    how.push(h)
                                }
                            }
                            None => {
                                ok = false;
                                break 'facts;
                            }
                        }
                    }
                }
            }
            if !seen {
                ok = false;
                break;
            }
        }
        if ok {
            how.sort();
            let read: BTreeSet<String> = kinds_read(&a.atom).iter().map(|k| arena_of(k)).filter(|x| x != t.decides_in).collect();
            return Some(format!(
                "read in {} ({}), held by the mark {mk} (asked {} at {}{}; a mark is never deleted): every write that can change it lands on the other side of the mark: {}",
                read.into_iter().collect::<Vec<_>>().join(", "),
                a.at,
                if absent { "absent" } else { "present" },
                m.at,
                if absent { format!(", kept absent in {}", t.decides_in) } else { String::new() },
                if how.is_empty() { "none".into() } else { how.join("; ") }
            ));
        }
    }
    None
}

// ---------------------------------------------------------------- mark policies

fn marked_reads(asked: &[Asked], out: &mut BTreeMap<String, (BTreeSet<String>, String)>) {
    for a in asked {
        let ks: Vec<String> = kinds_read(&a.atom).into_iter().filter(|k| mithaq::inspect::is_marked(k)).collect();
        if ks.is_empty() {
            continue;
        }
        // an answer field's read decides nothing: no policy, as a written value's
        for l in a.preconditions().filter(|l| !l.is_some_and(|l| l.starts_with(mithaq::inspect::ANSWER))) {
            let e = out.entry(l.unwrap_or("cases").to_string()).or_insert_with(|| (BTreeSet::new(), a.at.clone()));
            e.0.extend(ks.iter().cloned());
        }
    }
}

/// Every premise reading a kind that can carry a mark declares its policy over the reads it names,
/// with no default (kernel `policy::policies_declared`, `scope::policies_declared_scoped`,
/// `wait::bounds_declared`); the questions outside every named premise are the premise `cases`.
pub fn marks(t: &DeedTrace) -> (Vec<String>, Vec<Finding>) {
    let mut reads: BTreeMap<String, (BTreeSet<String>, String)> = BTreeMap::new();
    let mut quiet: BTreeSet<String> = BTreeSet::new();
    for p in &t.paths {
        marked_reads(&p.asked, &mut reads);
        if let Outcome::Done { writes } = &p.outcome {
            for w in writes {
                if let Write::Each { branches, .. } = &w.write {
                    for b in branches {
                        marked_reads(&b.asked, &mut reads);
                    }
                }
            }
            // premises on a path that writes nothing (a refusal told as an answer)
            if writes.iter().all(|w| matches!(w.write, Write::Message { .. })) {
                let mut r = BTreeMap::new();
                marked_reads(&p.asked, &mut r);
                quiet.extend(r.into_keys());
            }
        }
    }
    let mut lines = Vec::new();
    let mut fs = Vec::new();
    let mut find = |at: &str, what: &'static str, text: String| fs.push(Finding { deed: t.name.into(), what, at: at.into(), text });
    for (premise, (kinds, at)) in &reads {
        let ks = kinds.iter().cloned().collect::<Vec<_>>().join(", ");
        let mine: Vec<&MarkPolicy> = t.policies.iter().filter(|p| p.precondition == premise).collect();
        let Some(p) = mine.first() else {
            find(at, "undeclared mark policy", format!("the precondition `{premise}` reads {ks}, a kind that can carry a mark, and declares no policy on one: `#[mark_policy(precondition = {premise}, reads = [{ks}], reject = Code | wait = Code, within = .. | proceed)]` (kernel policy::an_undeclared_premise_is_refused; no default)"));
            continue;
        };
        if mine.len() > 1 {
            find(at, "two mark policies", format!("the premise `{premise}` declares {} policies: one, over its reads", mine.len()));
        }
        let outside: Vec<&String> = kinds.iter().filter(|k| !p.reads.contains(&k.as_str())).collect();
        if !outside.is_empty() {
            find(at, "reads outside its scope", format!("the premise `{premise}` reads {}, outside the reads its policy names ({}): its verdict depends on a mark it does not look at (kernel scope::a_premise_reading_outside_its_scope_is_refused)", outside.iter().map(|k| k.as_str()).collect::<Vec<_>>().join(", "), p.reads.join(", ")));
        }
        let code = match &p.on {
            OnMark::Refuse(c) | OnMark::Wait { code: c, .. } => Some(*c),
            OnMark::Proceed => None,
        };
        if let Some(c) = code {
            if p.as_answer {
                if !quiet.contains(premise) {
                    find(at, "a refusal told as an answer writes", format!("the premise `{premise}` refuses as the answer `{c}`, but no path through it lands nothing: an answer telling a refusal writes nothing"));
                }
            } else if !t.variants.contains(&c) {
                find(at, "policy code is no refusal", format!("the premise `{premise}` refuses with `{c}` on a mark, which is no variant of the deed's refusals ({}); name one, or say it is told as an answer (`as_answer`)", t.variants.join(", ")));
            }
        }
        if let OnMark::Wait { within_us, .. } = &p.on {
            if *within_us <= 0 {
                find(at, "a wait without a bound", format!("the premise `{premise}` waits on a mark with no constant bound (kernel wait::an_unbounded_wait_is_refused)"));
            }
        }
        let what = match &p.on {
            OnMark::Refuse(c) => format!("refuse with {c}{}", if p.as_answer { " (told as an answer)" } else { "" }),
            OnMark::Wait { code, within_us } => format!("wait up to {}, then refuse with {code}", human(*within_us)),
            OnMark::Proceed => "proceed (what it reads is the effect it continues, ends or names)".into(),
        };
        lines.push(format!("{}: {what} — over {}; reads {ks} ({at})", crate::diagram::shown_line(premise), p.reads.join(", ")));
    }
    for p in &t.policies {
        if !reads.contains_key(p.precondition) {
            find(t.file, "policy over no mark", format!("the policy of `{}` names a premise that reads no kind that can carry a mark", p.precondition));
        }
    }
    (lines, fs)
}

// ---------------------------------------------------------------- staged claims

fn writes_flat<'a>(ws: &'a [W], out: &mut Vec<&'a W>) {
    for w in ws {
        out.push(w);
        if let Write::Each { branches, .. } = &w.write {
            for b in branches {
                writes_flat(&b.writes, out);
            }
        }
    }
}

pub fn staged_claims(t: &DeedTrace) -> (Vec<String>, Vec<Finding>) {
    let decl = mithaq::inspect::dependent();
    let mut lines = BTreeSet::new();
    let mut fs: BTreeMap<String, Finding> = BTreeMap::new();
    let mut find = |at: &str, what: &'static str, text: String| {
        fs.entry(format!("{at}{text}")).or_insert(Finding { deed: t.name.into(), what, at: at.into(), text });
    };
    for p in &t.paths {
        for a in &p.asked {
            for sel in sels_of(&a.atom).into_iter().chain(folded_sels(&a.atom).into_iter().map(|(s, _)| s)) {
                if let Some(j) = join_pin(sel) {
                    if let Some(d) = decl.iter().find(|d| d.kind == sel.kind && d.path() == j.path()) {
                        lines.insert(format!("reads {} through {} ({}): the claim on {} keyed by what its own read of the reference shows (pinned)", d.kind, d.path(), a.at, d.target));
                    }
                }
            }
        }
        let Outcome::Done { writes } = &p.outcome else { continue };
        let mut all = Vec::new();
        writes_flat(writes, &mut all);
        for w in all {
            for d in &decl {
                if let Write::Set { kind, sets, .. } = &w.write {
                    for (k, f) in [(d.kind, d.field), (d.target, d.tfield)] {
                        if kind == k && sets.iter().any(|(c, _)| c == f) {
                            find(&w.at, "a rewritten reference", format!("sets {k}.{f}: the staged claim on {}.{} through {} is keyed by a reference no deed may write (kernel through::a_rewritten_reference_is_refused)", d.target, d.tfield, d.path()));
                        }
                    }
                }
                if w.write.kind() != d.kind || matches!(w.write, Write::Each { .. }) {
                    continue;
                }
                if matches!(w.step, Step::Deciding) {
                    lines.insert(format!("writes {} ({}): the claim taken at the landing, keyed by the {} the record names", d.kind, w.at, d.target));
                } else {
                    find(&w.at, "a writer skipping the claim", format!("{} of {} lands outside the deciding message, where the staged claim through {} is taken: it writes a guarded record without the claim (kernel through::a_writer_skipping_the_claim_is_refused)", w.write.op(), d.kind, d.path()));
                }
            }
        }
    }
    for s in t.sites.iter().filter(|s| !t.reached.contains(s.id)) {
        for sw in s.writes {
            if let Some(d) = decl.iter().find(|d| d.kind == sw.kind) {
                find(&s.at(), "a writer skipping the claim", format!("an unreached site ({} of {}) writes a guarded record with no key the landing can claim through {} (kernel through::a_writer_skipping_the_claim_is_refused)", sw.op, d.kind, d.path()));
            }
            if let Some(d) = decl.iter().find(|d| (d.kind == sw.kind && sw.op == "set" && sw.fields.iter().any(|f| *f == d.field)) || (d.target == sw.kind && sw.op == "set" && sw.fields.iter().any(|f| *f == d.tfield))) {
                find(&s.at(), "a rewritten reference", format!("an unreached site ({} of {}) may set the reference {} (kernel through::a_rewritten_reference_is_refused)", sw.op, sw.kind, d.path()));
            }
        }
    }
    (lines.into_iter().collect(), fs.into_values().collect())
}

// ---------------------------------------------------------------- token relays

/// The token's value a selection pins (every alternative: `token == <a value from outside>`).
fn pins_token(sel: &SelRef, token: &str) -> bool {
    !sel.pred.is_empty() && checks_pinned_any(sel, token)
}

fn checks_pinned_any(sel: &SelRef, field: &str) -> bool {
    crate::checks_pinned(sel, field).is_some()
}

/// The token relays the model declares (kernel `token_relay`), over this deed: a queuing write
/// stamps the queuing request's token (`token_relay::queues_its_fresh_id`; a re-queue stamps it
/// anew); a delivery's clear or put-off of a queued record is keyed by the token it delivered
/// (`token_relay::token_settling`), so a late older delivery lands nothing
/// (`token_relay::a_late_delivery_lands_nothing`).
pub fn token_relays(t: &DeedTrace) -> (Vec<String>, Vec<Finding>) {
    let decl = mithaq::inspect::relays();
    let mut lines = BTreeSet::new();
    let mut fs: BTreeMap<String, Finding> = BTreeMap::new();
    let mut find = |at: &str, what: &'static str, text: String| {
        fs.entry(format!("{at}{text}")).or_insert(Finding { deed: t.name.into(), what, at: at.into(), text });
    };
    for p in &t.paths {
        let Outcome::Done { writes } = &p.outcome else { continue };
        let mut eaches: Vec<(&SelRef, &Branch)> = Vec::new();
        for w in writes {
            if let Write::Each { sel, branches } = &w.write {
                for b in branches {
                    eaches.push((sel, b));
                }
            }
        }
        let mut all = Vec::new();
        writes_flat(writes, &mut all);
        for w in all {
            for r in decl.iter().filter(|r| r.queue == w.write.kind()) {
                match &w.write {
                    Write::Insert { .. } | Write::InsertAll { .. } => {
                        lines.insert(format!("queues {} ({}): stamps its own token in {}", r.queue, w.at, r.token));
                    }
                    Write::Set { if_absent: Some(_), sets, .. } => {
                        if sets.iter().any(|(c, _)| c == r.token) {
                            lines.insert(format!("queues {} ({}): stamps its own token in {}, a re-queue anew", r.queue, w.at, r.token));
                        } else {
                            find(&w.at, "a queue keeping an old token", format!("upsert of {}: a re-queue keeps the token {} of the record it finds, so an older delivery could clear the newer owing (kernel token_relay::queues_its_fresh_id): `.set({}::{}, ..)`", r.queue, r.token, r.queue, r.token));
                        }
                    }
                    Write::DeleteWhere { sel } => {
                        if pins_token(sel, r.token) {
                            lines.insert(format!("clears {} ({}) only while the token it delivered stands", r.queue, w.at));
                        } else {
                            find(&w.at, "a clear without its token", format!("delete of {} not keyed by its token {}: a late older delivery would clear a newer owing (kernel token_relay::token_settling, a_late_delivery_lands_nothing)", r.queue, r.token));
                        }
                    }
                    Write::Set { if_absent: None, .. } => {
                        let keyed = eaches.iter().any(|(sel, b)| sel.kind == r.queue && pins_token(sel, r.token) && b.writes.iter().any(|x| x == w));
                        if keyed {
                            lines.insert(format!("puts off {} ({}) only while the token it delivered stands", r.queue, w.at));
                        } else {
                            find(&w.at, "a clear without its token", format!("set of {} not keyed by its token {}: a late older delivery would change a newer owing (kernel token_relay::token_settling)", r.queue, r.token));
                        }
                    }
                    Write::Delete { .. } => find(&w.at, "a clear without its token", format!("delete of {} by its key alone, not its token {}: a late older delivery would clear a newer owing (kernel token_relay::a_late_delivery_lands_nothing)", r.queue, r.token)),
                    _ => {}
                }
            }
        }
    }
    (lines.into_iter().collect(), fs.into_values().collect())
}

// ---------------------------------------------------------------- fencing relays

/// The fencing relays the model declares (kernel `owed::fence_relay`), over this deed: the counter
/// and the fence only rise (`fence_relay::only_raised`: the counter to its own value plus one, or 1
/// where absent; the fence only to a number above it, the premise held to the landing); a record is
/// queued under the counter's new number (`numbers_its_queued`); a queued record is removed only
/// delivered (the fence lifted to its number) or overtaken (the fence at or above it:
/// `only_fence_runs_remove`); the fence record is never deleted (`fence_settling`).
pub fn fence_relays(t: &DeedTrace) -> (Vec<String>, Vec<Finding>) {
    let decl = mithaq::inspect::fences();
    let mut lines = BTreeSet::new();
    let mut fs: BTreeMap<String, Finding> = BTreeMap::new();
    let mut find = |at: &str, what: &'static str, text: String| {
        fs.entry(format!("{at}{text}")).or_insert(Finding { deed: t.name.into(), what, at: at.into(), text });
    };
    for p in &t.paths {
        let Outcome::Done { writes } = &p.outcome else { continue };
        let mut all = Vec::new();
        writes_flat(writes, &mut all);
        // the path asked `fence < v` and got `answer` (0: yes)
        let below = |fence: &str, v: &Expr, answer: usize| p.asked.iter().any(|a| a.answer == answer && matches!(&a.atom, Atom::Cmp { l: Expr::Field { field, .. }, op: CmpOp::Lt, r } if field == fence && r == v));
        let absent = |kind: &str| p.asked.iter().any(|a| a.answer != 0 && matches!(&a.atom, Atom::Exists { kind: k, .. } if k == kind));
        for r in &decl {
            let counter_set: Vec<&Expr> = all.iter().filter_map(|w| match &w.write {
                Write::Set { kind, sets, if_absent: Some(_), .. } if kind == r.kind => sets.iter().find(|(c, _)| c == r.counter).map(|(_, e)| e),
                _ => None,
            }).collect();
            let fence_set: Vec<&Expr> = all.iter().filter_map(|w| match &w.write {
                Write::Set { kind, sets, .. } if kind == r.kind => sets.iter().find(|(c, _)| c == r.fence).map(|(_, e)| e),
                _ => None,
            }).collect();
            for w in &all {
                let at = &w.at;
                match &w.write {
                    Write::Set { kind, sets, if_absent, .. } if kind == r.kind => {
                        for (c, v) in sets {
                            if c == r.counter {
                                let own_plus_one = matches!(v, Expr::Bin { op: BinOp::Add, l, r: one } if matches!(&**l, Expr::Field { field, .. } if field == r.counter) && **one == Expr::Lit(Value::Int(1)));
                                let first = *v == Expr::Lit(Value::Int(1)) && absent(r.kind);
                                if if_absent.is_some() && (own_plus_one || first) {
                                    lines.insert(format!("lifts {}.{} ({at}): only rises (its value plus one, 1 where absent)", r.kind, r.counter));
                                } else {
                                    find(at, "a counter that may fall", format!("set of {}.{} not lifted by the relay's queuing: write `world.queue::<{}>(..)` (kernel fence_relay::only_raised, numbers_its_queued)", r.kind, r.counter, r.kind));
                                }
                            } else if c == r.fence {
                                if if_absent.is_none() && below(r.fence, v, 0) {
                                    lines.insert(format!("lifts {}.{} ({at}): only above it (`{} < number` held to the landing)", r.kind, r.fence, r.fence));
                                } else {
                                    find(at, "a fence that may fall", format!("set of {}.{} to a number not known above it: write `world.lift::<{}>(..)` (kernel fence_relay::only_raised, stamps_above)", r.kind, r.fence, r.kind));
                                }
                            }
                        }
                    }
                    Write::Insert { kind, .. } if kind == r.kind => find(at, "a fence written outside its relay", format!("insert of {}: its record is the queuing's, `world.queue::<{}>(..)` (kernel fence_relay::numbers_its_queued)", r.kind, r.kind)),
                    Write::Delete { kind, .. } if kind == r.kind => find(at, "a fence deleted", format!("delete of {}: the fence record is kept, so a late copy stays refused (kernel fence_relay::fence_settling, a_late_copy_never_lands)", r.kind)),
                    Write::DeleteWhere { sel } if sel.kind == r.kind => find(at, "a fence deleted", format!("delete of {}: the fence record is kept, so a late copy stays refused (kernel fence_relay::fence_settling, a_late_copy_never_lands)", r.kind)),
                    Write::Insert { kind, fields, .. } if kind == r.queued => {
                        let number = fields.iter().find(|(f, _)| f != r.target && counter_set.iter().any(|c| *c == e_of(fields, f)));
                        if number.is_some() {
                            lines.insert(format!("queues {} ({at}) under the counter's new number", r.queued));
                        } else {
                            find(at, "a queued record off the counter", format!("insert of {} not under the number its queuing lifted the counter to: write `world.queue::<{}>(..)` (kernel fence_relay::numbers_its_queued)", r.queued, r.kind));
                        }
                    }
                    Write::Delete { kind, key, .. } if kind == r.queued => {
                        let n = key.iter().find(|(c, _)| c != r.target).map(|(_, e)| e);
                        match n {
                            Some(n) if fence_set.iter().any(|f| *f == n) => {
                                lines.insert(format!("removes {} ({at}): delivered, the fence lifted to its number", r.queued));
                            }
                            Some(n) if below(r.fence, n, 1) => {
                                lines.insert(format!("removes {} ({at}): overtaken, the fence at or above its number", r.queued));
                            }
                            _ => find(at, "a removal neither delivered nor overtaken", format!("delete of {}: neither its delivery (the fence lifted to its number) nor a run that found it overtaken (kernel fence_relay::only_fence_runs_remove)", r.queued)),
                        }
                    }
                    Write::DeleteWhere { sel } if sel.kind == r.queued => find(at, "a removal neither delivered nor overtaken", format!("delete of {} by a selection: a queued record goes only by its own run (kernel fence_relay::only_fence_runs_remove)", r.queued)),
                    _ => {}
                }
            }
        }
    }
    (lines.into_iter().collect(), fs.into_values().collect())
}

fn e_of<'a>(fields: &'a [(String, Expr)], f: &str) -> &'a Expr {
    &fields.iter().find(|(c, _)| c == f).unwrap().1
}

// ---------------------------------------------------------------- effects

/// Atomic, or compensated with a mark and endings; anything else refused with the line.
pub fn effects(dep: &Deployment, t: &DeedTrace) -> (Vec<String>, Vec<Finding>) {
    let d = t.decides_in;
    let width = dep.keeper(d).map(|k| k.offer.width).unwrap_or(0);
    let mut findings: BTreeMap<String, Finding> = BTreeMap::new();
    let mut steps: BTreeSet<String> = BTreeSet::new();
    let mut sent: BTreeSet<String> = BTreeSet::new();
    let mut most = 0usize;
    let mut refuse = |at: &str, what: &'static str, text: String| {
        findings.entry(format!("{at}{text}")).or_insert(Finding { deed: t.name.into(), what, at: at.into(), text });
    };
    for p in &t.paths {
        let Outcome::Done { writes } = &p.outcome else { continue };
        let mut deciding = 0usize;
        for list in lists(writes) {
        for w in list.iter().filter(|w| !matches!(w.write, Write::Each { .. })) {
            let kind = w.write.kind().to_string();
            let a = arena_of(&kind);
            match &w.step {
                Step::Deciding => {
                    if a != d {
                        refuse(&w.at, "compensated effect without mark", format!(
                            "{} of {kind} lands in arena {a}, not in {d} where the deed decides: the effect is compensated (kernel effect/mark, effect/ending). Declare it as an effect (`impl Effect`, its endings in `plan`) and send it with its mark: `world.send(Effect, <this write>, <a write in {d}>)`",
                            w.write.op()
                        ));
                    } else if let Write::Message { kind, .. } = &w.write {
                        sent.insert(format!("{kind} ({})", w.at));
                    } else {
                        deciding = deciding.saturating_add(width_of(&w.write));
                    }
                }
                Step::Before => refuse(&w.at, "before-message", format!(
                    "{} of {kind} goes in a message before the deciding one: it lands in {a} first, so the effect is begun there, where no mark of it is written (kernel effect/mark: the mark is written with the first landing). Decide in {a}, or move the write after a mark in {d}",
                    w.write.op()
                )),
                Step::Outbox { mark, endings, party } => {
                    let the_mark = mark.and_then(|i| list.get(i));
                    let ok_mark = match the_mark {
                        Some(m) => {
                            let ma = arena_of(m.write.kind());
                            if ma != d {
                                refuse(&w.at, "mark outside the deciding arena", format!("the mark ({} of {}) is in {ma}: a mark is written with the deciding message, in {d}", m.write.op(), m.write.kind()));
                                false
                            } else if !mithaq::inspect::is_marked(m.write.kind()) {
                                refuse(&w.at, "mark on a kind not declared", format!("the mark ({} of {}) stands on a kind the model does not declare as carrying a mark: every premise reading it must declare its policy (kernel mark::marked_kind, policy::policies_declared); add it to the model's marked kinds", m.write.op(), m.write.kind()));
                                true
                            } else if matches!(m.write, Write::Delete { .. } | Write::DeleteWhere { .. }) {
                                refuse(&w.at, "a delete carries no mark", format!("the mark is a delete of {}: a delete moves no record forward, so it carries no mark (kernel effect/mark)", m.write.kind()));
                                false
                            } else {
                                true
                            }
                        }
                        None => {
                            refuse(&w.at, "owed write without a mark", format!("{} of {kind} is ended but has no mark: give the effect one, `type Mark = <a kind in {d}>`, written with `world.send(Effect, step, mark)`", w.write.op()));
                            false
                        }
                    };
                    if !endings.iter().any(|e| e.completion) && !endings.iter().any(|e| !e.completion) {
                        refuse(&w.at, "mark without an ending", format!("{} of {kind} is owed after its mark but names no ending: a mark with no named ending is a free piece (kernel checklist::marks_carried)", w.write.op()));
                    }
                    // an ending by observation has no bound of its own: the record waits, driven
                    // forward, until one observes (kernel observed::absent_is_only_asked_again)
                    let forward = party.absent == Some(Absent::DriveForward);
                    if let Some(e) = endings.iter().find(|e| e.within_us <= 0 && !(e.observed && forward)) {
                        if e.observed {
                            refuse(&w.at, "ending without a bound", format!("the ending by {} is by observation, with no bound: only an effect that drives forward on absent waits for its observer unbounded (start the effect's plan with `.keep_asking(lease)`, or name a bound: `.done_within(bound, deed)`)", e.deed));
                        } else {
                            refuse(&w.at, "ending without a bound", format!("the ending by {} has no constant bound: an eventual ending without a window is not an ending", e.deed));
                        }
                    }
                    // kernel observed::absent_forms_declared: an effect compensated at an outside
                    // party declares its absent form, with no default
                    let compensated = endings.iter().any(|e| !e.completion);
                    if a != d && compensated && party.absent.is_none() {
                        refuse(&w.at, "undeclared absent form", format!("{} of {kind} calls the party of {a} and can be compensated, but declares no absent form: start the effect's plan with `.keep_asking(lease)`, `.give_up_after(deadline)` or `.cancel_first()` (kernel observed::an_undeclared_absent_form_is_refused)", w.write.op()));
                    }
                    if forward {
                        if let Some(e) = endings.iter().find(|e| !e.completion && !e.observed) {
                            refuse(&w.at, "compensating absent while driving forward", format!("the compensation by {} is taken on a bound, so also where the party was found absent; driving forward compensates only on a definite rejection: `.undone_on_rejection_by(deed)` (kernel observed::compensating_absent_while_driving_forward_is_refused)", e.deed));
                        }
                        if !party.at_most_once {
                            refuse(&w.at, "driving forward without at most once", format!("{} of {kind} is asked again on absent: that converges on one act only where the party acts at most once per key; declare its store so, `#[store(.., once_per_key)]` (kernel observed::driving_forward_converges, Assumption::AtMostOncePerKey)", w.write.op()));
                        }
                    }
                    let kw = dep.keeper(&a).map(|k| k.offer.width).unwrap_or(0);
                    if width_of(&w.write) > kw {
                        refuse(&w.at, "wider than the keeper", format!("{} of {kind} is {} writes in one message; the keeper of {a} takes {kw}", w.write.op(), width_of(&w.write)));
                    }
                    if ok_mark {
                        let ends: Vec<String> = endings.iter().map(|e| format!("{} by {} {}", if e.completion { "completed" } else { "compensated" }, e.deed, match (e.observed, e.completion) {
                            (false, _) => format!("within {}", human(e.within_us)),
                            (true, true) => "observing the party".into(),
                            (true, false) => "on the party's definite refusal".into(),
                        })).collect();
                        let m = the_mark.map(|m| format!("{} of {} ({})", m.write.op(), m.write.kind(), m.at)).unwrap_or_default();
                        let mut more = String::new();
                        if let Some(l) = party.lease_us {
                            more += &format!("; the mark is a lease of {} (only its holder writes the record while it holds)", human(l));
                        }
                        match &party.absent {
                            Some(Absent::DriveForward) => more += "; absent: driven forward (asked again after the lease, never compensated)",
                            Some(Absent::Tombstone) => more += "; absent: a tombstone",
                            Some(Absent::Deadline(us)) => more += &format!("; absent: a deadline of {}", human(*us)),
                            None => {}
                        }
                        if party.at_most_once {
                            more += &format!("; assumes the party of {a} acts at most once per key (Assumption::AtMostOncePerKey)");
                        }
                        steps.insert(format!("{} of {kind} in {a} (line {}), owed after the mark {m} in {d}; {}{more}", w.write.op(), w.at, ends.join(", ")));
                    }
                }
            }
        }
        }
        most = most.max(deciding);
    }
    if most > width {
        refuse(t.file, "wider than the keeper", format!("a deciding message carries {} writes; the keeper of {d} takes {width}", if most == usize::MAX { "a computed number of".into() } else { most.to_string() }));
    }
    let mut lines = vec![format!(
        "deciding message in {d} ({}), at most {} writes",
        dep.keeper(d).map(|k| k.name).unwrap_or("no keeper"),
        if most == usize::MAX { "a computed number of".into() } else { most.to_string() }
    )];
    if !sent.is_empty() {
        lines.push(format!(
            "after the landing, the keeper of {d} sends to an outside reader (only if it lands): {}",
            sent.into_iter().collect::<Vec<_>>().join(", ")
        ));
    }
    if steps.is_empty() {
        lines.push("atomic: every write lands in the deciding message".into());
    } else {
        lines.push("compensated:".into());
        lines.extend(steps.into_iter().map(|s| format!("  {s}")));
    }
    (lines, findings.into_values().collect())
}

fn human(us: i64) -> String {
    let s = us / 1_000_000;
    if s % 86_400 == 0 {
        format!("{}d", s / 86_400)
    } else if s % 3600 == 0 {
        format!("{}h", s / 3600)
    } else {
        format!("{s}s")
    }
}

// ---------------------------------------------------------------- guarantees

#[derive(Default)]
pub struct GuaranteeCheck {
    pub lines: Vec<String>,
    pub findings: Vec<Finding>,
    pub codes: BTreeMap<String, BTreeSet<(String, String)>>,
}

/// The writes that can make the guarantee false, and the kinds it reads.
fn fn_breakers<'a>(ix: &'a Index, on: &str, alts: &[Vec<Lit>]) -> (Vec<&'a WriteFact>, BTreeSet<String>) {
    let mut tags = BTreeSet::new();
    let mut kinds = BTreeSet::from([on.to_string()]);
    for l in alts.iter().flatten() {
        tags.extend(ix.breakers(&l.atom, l.answer));
        kinds.extend(kinds_read(&l.atom));
    }
    let mut facts: Vec<&WriteFact> = ix.writes.values().flatten().filter(|f| tags.contains(&format!("{}@{}", f.deed, f.at))).collect();
    facts.extend(ix.of(on).into_iter().filter(|f| matches!(f.what, WKind::Insert { .. } | WKind::Any { .. })));
    facts.sort_by_key(|f| (f.deed.clone(), f.at.clone()));
    facts.dedup_by_key(|f| (f.deed.clone(), f.at.clone()));
    (facts, kinds)
}

pub fn guarantees(ix: &Index, dep: &Deployment, cat: &Catalog, traces: &[&DeedTrace]) -> GuaranteeCheck {
    let mut out = GuaranteeCheck::default();
    let landing_checks = |arena: &str, kinds: &BTreeSet<String>| {
        dep.keeper(arena).is_some_and(|k| k.offer.realizes.contains_key(&Need::ConditionalLanding)) && kinds.iter().all(|k| arena_of(k) == arena)
    };
    // Functions over records: the kernel's `Clause { test: After(..), code }`.
    for g in &cat.constraints {
        let (depth, alts) = trace_constraint(g);
        let (facts, kinds) = fn_breakers(ix, g.on.name, &alts);
        let facts: Vec<&WriteFact> = facts.into_iter().filter(|f| !cannot_break(ix, g.on.name, depth, &alts, f)).collect();
        // a guarantee that holds only through an accepted gap is not claimed: tolerated
        if let Some((deed, gap)) = tolerated(g, traces) {
            out.lines.push(format!(
                "guarantee {} on {} ({}) [rule {}]: TOLERATED, not kept: it holds only through the accepted gap `{}` of {}, because: {}",
                g.name, g.on.name, g.at, g.rule.unwrap_or("?"), gap.precondition, deed, gap.because
            ));
            for f in facts {
                out.lines.push(format!("  {} {} of {} ({}): may break it; not checked at the landing (tolerated)", f.deed, op_of(f), f.kind, f.at));
            }
            continue;
        }
        out.lines.push(format!("guarantee {} on {} ({}), refuses {}: reads {}", g.name, g.on.name, g.at, g.refuses, kinds.iter().cloned().collect::<Vec<_>>().join(", ")));
        for f in facts {
            // a pool's take keeps its pool's bound by its own clause
            if matches!(&f.what, WKind::Update { value: Expr::Input(t), field, .. } if t == TAKE && traces.iter().flat_map(|t| &t.paths).any(|p| matches!(&p.outcome, Outcome::Done { writes } if writes.iter().any(|w| w.at == f.at && matches!(&w.write, Write::Take { used, share, .. } if used == field && kept_by_take(&alts, used, share)))))) {
                out.lines.push(format!("  {} take of {} ({}): kept by the take's own clause (a part with room, `used < share`; kernel features/pool)", f.deed, f.kind, f.at));
                continue;
            }
            // a pool's give-back lowers `used`: every `used <= share` still holds
            if f.kind == g.on.name && matches!(&f.what, WKind::Update { field, add, value } if lowered_under_bound(&alts, field, *add, value)) {
                out.lines.push(format!("  {} give-back of {} ({}): cannot break it (it lowers the bounded field)", f.deed, f.kind, f.at));
                continue;
            }
            // an outside kind's check is its own keeper's: tested by the runtime on the record about
            // to land, before the adapter is called (`mithaq_runtime::cx::outside_check`), where it
            // reads that record alone
            let how = if let Some(keeper) = outside_keeper(g.on.name) {
                if record_local(&alts, depth) {
                    let refusal = match &f.step {
                        Step::Outbox { party, .. } if !party.saga.is_empty() => format!("a refusal reaches {}'s rejection ending", party.saga),
                        Step::Outbox { .. } => "a refusal is the step's rejection".to_string(),
                        _ => {
                            out.codes.entry(f.deed.clone()).or_default().insert((g.refuses.to_string(), format!("guarantee {} at {}", g.name, f.at)));
                            format!("a refusal refuses {} (code {})", f.deed, g.refuses)
                        }
                    };
                    format!("kept by the keeper of {} ({keeper}) when the {} is written; {refusal}", g.on.arena, g.on.name)
                } else {
                    out.findings.push(Finding {
                        deed: f.deed.clone(),
                        what: "guarantee not kept",
                        at: f.at.clone(),
                        text: format!("{} of {} can make guarantee {} false: it reads other records than the {} written, and the keeper of `{}` cannot check it when the record is written", op_of(f), f.kind, g.name, g.on.name, g.on.arena),
                    });
                    "REFUSED".into()
                }
            } else if landing_checks(&f.arena, &kinds) && f.step == Step::Deciding {
                out.codes.entry(f.deed.clone()).or_default().insert((g.refuses.to_string(), format!("guarantee {} at {}", g.name, f.at)));
                format!("checked at the landing by {} (clause After, code {})", dep.keeper(&f.arena).map(|k| k.name).unwrap_or("?"), g.refuses)
            } else {
                out.findings.push(Finding {
                    deed: f.deed.clone(),
                    what: "guarantee not kept",
                    at: f.at.clone(),
                    text: format!("{} of {} can make guarantee {} false; no premise of the deed implies it, and the keeper of {} cannot check it at the landing", op_of(f), f.kind, g.name, f.arena),
                });
                "REFUSED".into()
            };
            out.lines.push(format!("  {} {} of {} ({}): {how}", f.deed, op_of(f), f.kind, f.at));
        }
    }
    // References: the named record exists.
    for k in &cat.kinds {
        for (field, target) in k.refs {
            let mut lines = Vec::new();
            for t in traces {
                for p in &t.paths {
                    let Outcome::Done { writes } = &p.outcome else { continue };
                    let mut ws = Vec::new();
                    flat(&p.asked, writes, &mut ws);
                    for (i, (asked, w)) in ws.iter().enumerate() {
                        let verdict = reference_kept(k.name, field, target, &ws, i, asked, w, dep, t.decides_in);
                        if let Some((ok, how)) = verdict {
                            let line = format!("  {} {} of {} ({}): {how}", t.name, w.write.op(), w.write.kind(), w.at);
                            if !ok {
                                out.findings.push(Finding {
                                    deed: t.name.into(),
                                    what: "reference may dangle",
                                    at: w.at.clone(),
                                    text: format!("{} of {} can leave {}.{field} naming no {target}: {how}", w.write.op(), w.write.kind(), k.name),
                                });
                            }
                            if !lines.contains(&line) {
                                lines.push(line);
                            }
                        }
                    }
                }
                // an unreached site writing the target or the field: any value
                for s in &t.sites {
                    if t.reached.contains(s.id) {
                        continue;
                    }
                    for sw in s.writes {
                        let deletes_target = sw.kind == *target && sw.op.contains("delete");
                        let sets_field = sw.kind == k.name && (sw.fields.contains(field) || sw.fields.contains(&"*"));
                        if deletes_target || sets_field || sw.kind == "?" {
                            out.findings.push(Finding {
                                deed: t.name.into(),
                                what: "reference may dangle",
                                at: s.at(),
                                text: format!("an unreached site ({} of {}) may write {}.{field} or delete {target} with any value", sw.op, sw.kind, k.name),
                            });
                        }
                    }
                }
            }
            if !lines.is_empty() {
                out.lines.push(format!("reference {}.{field} -> {target} (the named record exists):", k.name));
                out.lines.extend(lines);
            }
        }
    }
    out
}

/// The keeper named for an outside store's kind (`#[store(keeper = gateway)]`): `None` for a kind
/// of a database store.
pub fn outside_keeper(kind: &str) -> Option<&'static str> {
    kind_info(kind).and_then(|k| k.outside).map(|o| o.keeper)
}

/// Does a traced guarantee read only fields of the record it is on (traced at `depth`)? No
/// selection, no existence, no other record, keyed or the same kind's. Only such a check is kept by
/// an outside store's keeper: the runtime tests it on the record about to land, with nothing else
/// to read.
pub fn record_local(alts: &[Vec<Lit>], depth: u32) -> bool {
    alts.iter().flatten().all(|l| {
        !matches!(l.atom, Atom::NonEmpty(_) | Atom::Exists { .. })
            && sels_of(&l.atom).is_empty()
            && l.atom.exprs().into_iter().all(|x| {
                let mut leaves = Vec::new();
                deep_leaves(x, &mut leaves);
                leaves.iter().all(|e| match e {
                    Expr::Field { src: Src::Elem { depth: d, .. }, .. } => *d == depth,
                    Expr::Field { .. } | Expr::Agg { .. } => false,
                    _ => true,
                })
            })
    })
}

/// The deed and accepted gap a guarantee is tolerated through: a gap of the same world rule (`rule
/// = ""` on both) declared by a deed of the catalog.
pub fn tolerated<'t>(g: &Constraint, traces: &[&'t DeedTrace]) -> Option<(&'t str, &'t ToleratedAnomaly)> {
    let rule = g.rule?;
    traces.iter().find_map(|t| t.anomalies.iter().find(|x| x.rule == Some(rule)).map(|x| (t.name, x)))
}

/// A value that never holds nothing: a known value, a request value not declared `Option` (its
/// stand-in is not named `name?`), a field not declared `Option`, a count, or an arithmetic of
/// such.
pub fn never_null(e: &Expr) -> bool {
    match e {
        Expr::Lit(v) => *v != Value::Null,
        Expr::Input(n) => !n.ends_with('?') && !n.contains("[*]"),
        Expr::Field { src, field, .. } => {
            let kind = match src {
                Src::Rec { kind, .. } | Src::Elem { kind, .. } => kind.clone(),
                Src::Aggregate { sel, .. } => sel.kind.clone(),
            };
            kind_info(&kind).is_some_and(|i| i.fields.iter().any(|(f, _)| f == field) && !i.optional.contains(&field.as_str()))
        }
        Expr::Agg { op: AggOp::Count, .. } => true,
        Expr::Bin { l, r, .. } => never_null(l) && never_null(r),
        Expr::If { then, els, .. } => never_null(then) && never_null(els),
        _ => false,
    }
}

/// A question's answer once the written record's fields are put in (`None`: still unknown).
fn answer_after(atom: &Atom, depth: u32, kind: &str, vals: &BTreeMap<String, Expr>) -> Option<usize> {
    let a = atom.map(&|e| match e {
        Expr::Field { src: Src::Elem { depth: d, kind: k }, field, .. } if *d == depth && k == kind => vals.get(field).cloned(),
        _ => None,
    });
    a.eval().or(match &a {
        Atom::Null(e) if never_null(e) => Some(1),
        _ => None,
    })
}

fn about_sels(atom: &Atom) -> bool {
    !sels_of(atom).is_empty() || matches!(atom, Atom::NonEmpty(_) | Atom::Exists { .. })
}

/// Taking records out of `sel` cannot turn this answer false: a count held at most a bound, a
/// count held not at least one, an absence.
fn removal_harmless(atom: &Atom, answer: usize, sel: &SelRef) -> bool {
    let count_of = |e: &Expr| matches!(e, Expr::Agg { sel: s, op: AggOp::Count, .. } if **s == *sel);
    // the bound reads nothing of the selection's kind: the write leaves it as it is
    let fixed = |e: &Expr| e.val().is_some() || !kinds_read(&Atom::Truth(e.clone())).contains(&sel.kind);
    match atom {
        Atom::NonEmpty(s) if s == sel => answer == 1,
        Atom::Cmp { l, op, r } if count_of(l) && fixed(r) => matches!((op, answer), (CmpOp::Le | CmpOp::Lt, 0) | (CmpOp::Ge | CmpOp::Gt, 1)),
        Atom::Cmp { l, op, r } if count_of(r) && fixed(l) => matches!((op, answer), (CmpOp::Ge | CmpOp::Gt, 0) | (CmpOp::Le | CmpOp::Lt, 1)),
        _ => false,
    }
}

/// A write that provably cannot make the guarantee false, though a question the guarantee asks
/// reads what it writes. A set of fields (every value the site writes on any path), or a delete, of
/// a record `r` cannot break it when:
/// - `r`'s own guarantee holds after the write whatever its unwritten fields hold (the alternatives
///   with `r`'s new values put in cover every answer of the questions left; `r` is of the kind the
///   guarantee is on), and
/// - for every other record, the write only takes `r` out of the selections the guarantee counts
///   (their predicate is false on `r`'s new values), and taking out cannot falsify that count's
///   question (`count <= max` held). Inserts and unreached sites are always kept.
pub fn cannot_break(ix: &Index, on: &str, depth: u32, alts: &[Vec<Lit>], f: &WriteFact) -> bool {
    let kind = f.kind.as_str();
    // a `delete_all` is deletes of records, each judged as one `delete` is (removing several
    // records is removing them one at a time); held it to every guarantee on its kind
    let deleting = matches!(f.what, WKind::Delete | WKind::DeleteWhere { .. });
    if !matches!(f.what, WKind::Update { .. } | WKind::Delete | WKind::DeleteWhere { .. }) {
        return false;
    }
    // every value this site writes, field by field (paths may write different values)
    let mut by_field: BTreeMap<String, Vec<Expr>> = BTreeMap::new();
    for g in ix.writes.get(kind).into_iter().flatten().filter(|g| g.deed == f.deed && g.at == f.at) {
        match &g.what {
            WKind::Update { field, add: false, value } => {
                let v = by_field.entry(field.clone()).or_default();
                if !v.contains(value) {
                    v.push(value.clone())
                }
            }
            WKind::Update { .. } => return false,
            WKind::Delete | WKind::DeleteWhere { .. } => {}
            _ => return false,
        }
    }
    let fields: Vec<String> = by_field.keys().cloned().collect();
    let mut combos: Vec<BTreeMap<String, Expr>> = vec![BTreeMap::new()];
    for fl in &fields {
        let mut next = Vec::new();
        for c in &combos {
            for v in &by_field[fl] {
                let mut c = c.clone();
                c.insert(fl.clone(), v.clone());
                next.push(c);
            }
        }
        combos = next;
        if combos.len() > 64 {
            return false;
        }
    }
    let lits = || alts.iter().flatten();
    for vals in &combos {
        // 1. the written record's own guarantee, after the write
        if kind == on && !deleting {
            let own: Vec<Vec<(Option<usize>, usize, &Atom)>> = alts
                .iter()
                .map(|alt| alt.iter().map(|l| (if about_sels(&l.atom) { None } else { answer_after(&l.atom, depth, kind, vals) }, l.answer, &l.atom)).collect())
                .collect();
            // the questions still open, and every combination of their answers
            let mut open: Vec<&Atom> = Vec::new();
            for alt in &own {
                for (known, _, a) in alt {
                    if known.is_none() && !about_sels(a) && !open.contains(a) {
                        open.push(a);
                    }
                }
            }
            let total: usize = open.iter().map(|a| a.arity()).product();
            if total > 256 {
                return false;
            }
            for n in 0..total {
                let mut rest = n;
                let pick: Vec<usize> = open
                    .iter()
                    .map(|a| {
                        let x = rest % a.arity();
                        rest /= a.arity();
                        x
                    })
                    .collect();
                let covered = own.iter().any(|alt| {
                    alt.iter().all(|(known, want, a)| {
                        if about_sels(a) {
                            return false;
                        }
                        match known {
                            Some(k) => k == want,
                            None => open.iter().position(|o| o == a).map(|i| pick[i] == *want).unwrap_or(false),
                        }
                    })
                });
                if !covered {
                    return false;
                }
            }
        }
        // 2. every other record: the write only takes `r` out of what the guarantee counts
        for l in lits() {
            for sel in sels_of(&l.atom) {
                if sel.kind != kind {
                    continue;
                }
                let leaves = deleting
                    || sel.pred.iter().all(|alt| alt.iter().any(|pl| answer_after(&pl.atom, sel.depth, kind, vals).is_some_and(|a| a != pl.answer)));
                if !leaves || !removal_harmless(&l.atom, l.answer, sel) {
                    return false;
                }
            }
            if let Atom::Exists { kind: k, .. } = &l.atom {
                if k == kind {
                    return false;
                }
            }
        }
    }
    true
}

fn op_of(f: &WriteFact) -> String {
    match &f.what {
        WKind::Insert { .. } => "insert".into(),
        WKind::Update { field, .. } => format!("set {field}"),
        WKind::Delete => "delete".into(),
        WKind::DeleteWhere { .. } => "delete_all".into(),
        WKind::Any { op, .. } => format!("{op} (unreached site)"),
    }
}

/// The landing order of a write: before-messages, the deciding message, owed steps.
fn order(w: &W) -> u8 {
    match w.step {
        Step::Before => 0,
        Step::Deciding => 1,
        Step::Outbox { .. } => 2,
    }
}

/// The value a key or a field is pinned to by a selection's equality on `field`.
pub fn pinned(sel: &SelRef, field: &str) -> Option<Expr> {
    let sel = sel.base();
    let alt = sel.pred.first()?;
    alt.iter().find_map(|l| match (&l.atom, l.answer) {
        (Atom::Cmp { l: Expr::Field { src: Src::Elem { depth, .. }, field: f, .. }, op: CmpOp::Eq, r }, 0) if f == field && *depth == sel.depth => Some(r.clone()),
        (Atom::Cmp { r: Expr::Field { src: Src::Elem { depth, .. }, field: f, .. }, op: CmpOp::Eq, l }, 0) if f == field && *depth == sel.depth => Some(l.clone()),
        _ => None,
    })
}

fn key_value(key: &[(String, Expr)]) -> Option<Expr> {
    key.first().map(|(_, e)| e.clone())
}

#[allow(clippy::too_many_arguments)]
fn reference_kept(src: &str, field: &str, target: &str, ws: &[(Vec<Asked>, &W)], i: usize, asked: &[Asked], w: &W, dep: &Deployment, decides_in: &str) -> Option<(bool, String)> {
    let same_arena_check = arena_of(src) == arena_of(target) && w.step == Step::Deciding && dep.keeper(&arena_of(target)).is_some_and(|k| k.offer.realizes.contains_key(&Need::ConditionalLanding));
    let lands_by = |j: usize| order(ws[j].1) <= order(w) && (order(ws[j].1) < order(w) || j < i || w.step == Step::Deciding);
    match &w.write {
        // A delete of the target: kept when nothing names it any more by the time it lands.
        Write::Delete { kind, key, .. } if kind == target => {
            let k = key_value(key)?;
            // a precondition: no record of `src` names it (asked, answered empty)
            if let Some(a) = asked.iter().find(|a| matches!(&a.atom, Atom::NonEmpty(s) if s.kind == src && a.answer == 1 && pinned(s, field).as_ref() == Some(&k))) {
                // a premise is held to the landing, not past it: a delete that lands after the
                // landing with no mark relies on it where nothing holds it
                if matches!(w.step, Step::Outbox { mark: None, .. }) {
                    return Some((false, format!(
                        "the premise `{}` (no {src} names it; {}) is held to the landing only, and this delete lands after it with no mark: a {src} that names it between the two (a write the premise was guarded against, landing after this deed) is left naming nothing",
                        a.label.clone().unwrap_or_default(),
                        a.at
                    )));
                }
                return Some((true, format!("kept by the premise `{}` (no {src} names it; {})", a.label.clone().unwrap_or_default(), a.at)));
            }
            // its own unlink, landing first or with it
            for (j, (_, u)) in ws.iter().enumerate() {
                if !lands_by(j) {
                    continue;
                }
                match &u.write {
                    Write::DeleteWhere { sel } if sel.kind == src && pinned(sel, field).as_ref() == Some(&k) => {
                        return Some((true, format!("kept by its own delete of the {src} records naming it ({}), landing with it", u.at)));
                    }
                    Write::Set { kind, key: uk, sets, .. } => {
                        if let Expr::Field { src: Src::Rec { kind: rkind, key: rk, .. }, field: rf, .. } = &k {
                            let is_ref = kind_info(rkind).is_some_and(|i| i.refs.iter().any(|(f, t)| f == rf && *t == target));
                            if is_ref && rkind == kind && rk == uk && sets.iter().any(|(f, _)| f == rf) {
                                return Some((true, format!("kept by its own unlink of {kind}.{rf} ({}), landing first; assumes no other record names the same {target} (one record per file: an upload is attached once)", u.at)));
                            }
                        }
                    }
                    _ => {}
                }
            }
            let later = ws.iter().find(|(_, u)| order(u) > order(w) && matches!(&u.write, Write::Set { kind, sets, .. } if kind == src && sets.iter().any(|(f, _)| f == field)));
            if same_arena_check {
                return Some((true, "checked at the landing (a trip is a defect)".into()));
            }
            let why = match later {
                Some((_, u)) => format!("its unlink of {src}.{field} ({}) lands after this delete; no premise rules out a {src} naming it; the keeper of {} cannot check a reference kept in {}. Unlink first: decide in {}, delete after the mark", u.at, arena_of(target), arena_of(src), arena_of(src)),
                None => format!("no premise rules out a {src} naming it, and the keeper of {} cannot check a reference kept in {} (decided in {decides_in})", arena_of(target), arena_of(src)),
            };
            Some((false, why))
        }
        Write::DeleteWhere { sel } if sel.kind == target => {
            if same_arena_check {
                Some((true, "checked at the landing (a trip is a defect)".into()))
            } else {
                Some((false, "deletes a computed set of the target, which no premise covers".into()))
            }
        }
        // Naming a target: kept when it exists.
        Write::Set { kind, sets, .. } if kind == src && sets.iter().any(|(f, _)| f == field) => {
            let v = sets.iter().find(|(f, _)| f == field).map(|(_, e)| e.clone())?;
            Some(names_existing(target, &v, asked, ws, i, same_arena_check))
        }
        Write::Insert { kind, fields, .. } | Write::InsertAll { kind, fields, .. } | Write::ReplaceAll { kind, fields, .. } | Write::Set { kind, if_absent: Some(fields), .. } if kind == src => {
            // an upsert inserts its record where it is absent: that record names too
            let v = fields.iter().find(|(f, _)| f == field).map(|(_, e)| e.clone())?;
            Some(names_existing(target, &v, asked, ws, i, same_arena_check))
        }
        _ => None,
    }
}

fn names_existing(target: &str, v: &Expr, asked: &[Asked], ws: &[(Vec<Asked>, &W)], i: usize, same_arena_check: bool) -> (bool, String) {
    if v.val() == Some(Value::Null) {
        return (true, "names nothing".into());
    }
    if let Some(a) = asked.iter().find(|a| matches!(&a.atom, Atom::Exists { kind, key } if kind == target && a.answer == 0 && key.first().map(|(_, e)| e) == Some(v))) {
        return (true, format!("kept by the premise `{}` ({target} exists; {})", a.label.clone().unwrap_or_default(), a.at));
    }
    for (j, (_, u)) in ws.iter().enumerate() {
        if let Write::Insert { kind, fields, .. } = &u.write {
            let key0 = kind_info(kind).and_then(|k| k.key.first().copied()).unwrap_or("");
            if kind == target && fields.iter().any(|(f, e)| f == key0 && e == v) && (j < i || order(u) <= order(ws[i].1)) {
                return (true, format!("kept by its own insert of the {target} ({}), landing with it", u.at));
            }
        }
    }
    if let Expr::Field { src: Src::Elem { kind, .. } | Src::Rec { kind, .. }, field, .. } = v {
        if kind_info(kind).is_some_and(|k| k.refs.iter().any(|(f, t)| f == field && *t == target)) {
            return (true, format!("copied from {kind}.{field}, itself a reference to {target}"));
        }
    }
    if same_arena_check {
        return (true, "checked at the landing (a trip is a defect)".into());
    }
    (false, format!("no premise shows the {target} exists"))
}

// ---------------------------------------------------------------- refusals

/// Every variant reachable; every refusal that can happen has a variant.
pub fn refusals(t: &DeedTrace, extra: Option<&BTreeSet<(String, String)>>) -> (Vec<String>, Vec<Finding>) {
    let mut reached: BTreeSet<String> = t.paths.iter().filter_map(|p| if let Outcome::Refused { code } = &p.outcome { Some(code.clone()) } else { None }).collect();
    // a pool's take refuses at the landing with its code (no part with room)
    for p in &t.paths {
        if let Outcome::Done { writes } = &p.outcome {
            reached.extend(writes.iter().filter_map(|w| if let Write::Take { refuses, .. } = &w.write { Some(refuses.clone()) } else { None }));
        }
    }
    let mut findings = Vec::new();
    for (code, why) in extra.into_iter().flatten() {
        if !t.variants.contains(&code.as_str()) {
            findings.push(Finding {
                deed: t.name.into(),
                what: "missing variant",
                at: t.file.into(),
                text: format!("the landing can refuse with {code} ({why}), and the refusal enum has no variant {code}"),
            });
        }
        reached.insert(code.clone());
    }
    for v in t.variants {
        if !reached.contains(*v) {
            findings.push(Finding {
                deed: t.name.into(),
                what: "dead variant",
                at: t.file.into(),
                text: format!("variant {v} is returned on no path{}", if t.truncated { " (tracing was truncated)" } else { "" }),
            });
        }
    }
    (vec![format!("{} variants, {} reachable", t.variants.len(), reached.len())], findings)
}

// ---------------------------------------------------------------- soundness

/// Each site: reached, or why not; and every write made outside the listed sites.
pub fn soundness(t: &DeedTrace) -> (Vec<String>, Vec<Finding>) {
    let broken = t.paths.iter().any(|p| matches!(p.outcome, Outcome::Broken { .. }));
    let mut lines = Vec::new();
    let mut findings = Vec::new();
    for s in &t.sites {
        let ws: Vec<String> = s.writes.iter().map(|w| format!("{}{} {}{}", if w.mark { "mark " } else { "" }, w.op, w.kind, if w.fields.is_empty() || w.fields == ["*"] { String::new() } else { format!(".{}", w.fields.join(",")) })).collect();
        let state = if t.reached.contains(s.id) {
            "reached".to_string()
        } else {
            let why = if t.truncated {
                "budget"
            } else if !t.entered.contains(s.part) {
                "dead code (its part is never entered)"
            } else if broken {
                "an earlier broken path"
            } else {
                "a constant the tracer can't flip"
            };
            format!("UNREACHED ({why}): indexed as \"may write these fields with any value\"")
        };
        lines.push(format!("{:<28} {:<22} {} — {state}", s.id, s.at(), ws.join("; ")));
    }
    for (at, why) in &t.unindexed {
        findings.push(Finding { deed: t.name.into(), what: "write outside the index", at: at.clone(), text: format!("{why}: the runtime refuses it as a fault") });
    }
    findings.extend(relative_writes(t));
    findings.extend(stale_sets(t));
    (lines, findings)
}

/// A `set` of a record whose value is computed from that record as read, where an earlier set of
/// the same record in the same landing may have changed it: the same write in a loop over a
/// request's items (two items can name one record) or an earlier set of the kind under a key that
/// may be the same. The landing applies both in order, so the later is computed from a value the
/// earlier one replaced, and the earlier is lost: two sets of one field of one record that are not
/// chained. Chained: the value is `old + v` (`set_with`), or the record is read as written
/// (`K::by_key(..).as_written`).
pub fn stale_sets(t: &DeedTrace) -> Vec<Finding> {
    let per_item = |e: &Expr| {
        let hit = std::cell::Cell::new(false);
        e.map(&|x| {
            if let Expr::Input(n) = x {
                hit.set(hit.get() || n.contains("[*]"));
            }
            None
        });
        hit.get()
    };
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for p in &t.paths {
        let Outcome::Done { writes } = &p.outcome else { continue };
        let mut fl = Vec::new();
        flat(&p.asked, writes, &mut fl);
        for (i, (_, w)) in fl.iter().enumerate() {
            let Write::Set { kind, key, sets, .. } = &w.write else { continue };
            if p.reads.iter().any(|r| matches!(r, ReadRef::Written { kind: k, key: y } if k == kind && y == key)) {
                continue;
            }
            let looped = key.iter().any(|(_, e)| per_item(e));
            let before = fl[..i].iter().any(|(_, x)| matches!(&x.write, Write::Set { kind: k, key: y, .. } if k == kind && (y == key || y.iter().zip(key).any(|((_, a), (_, b))| a.val().is_none() || b.val().is_none()))));
            if !(looped || before) {
                continue;
            }
            for (f, e) in sets {
                let mut ls = Vec::new();
                e.leaves(&mut ls);
                let own = ls.iter().any(|l| matches!(l, Expr::Field { src: Src::Rec { kind: k, key: y }, .. } if k == kind && y == key));
                if own && seen.insert((w.at.clone(), f.clone())) {
                    out.push(Finding { deed: t.name.into(), what: "set from a stale read", at: w.at.clone(), text: format!("{kind}.{f}: set from the record as read, which {} of the same record in this landing changes first; read it as written (`{kind}::by_key(..).as_written()`) or write `set_with(|old| ..)`", if looped { "the same write for an earlier item" } else { "an earlier set" }) });
                }
            }
        }
    }
    out
}

/// A `set_with` whose function of the value held is not one every store lands
/// (`Expr::commits_relative`: `old + v`, `old - v`, sums of them, `max`/`min` of old and a value, a
/// test choosing among those): refused here, naming the line, never a fault at the landing.
pub fn relative_writes(t: &DeedTrace) -> Vec<Finding> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for p in &t.paths {
        let Outcome::Done { writes } = &p.outcome else { continue };
        let mut fl = Vec::new();
        flat(&p.asked, writes, &mut fl);
        for (_, w) in fl {
            let Write::Set { kind, sets, .. } = &w.write else { continue };
            for (f, e) in sets {
                if !e.commits_relative() && seen.insert((w.at.clone(), f.clone())) {
                    out.push(Finding { deed: t.name.into(), what: "relative write no store lands", at: w.at.clone(), text: format!("{kind}.{f}: `set_with` as a function of the value held other than `old + v`, `old - v`, `old.max(v)`, `old.min(v)` (or a sum of values added to `old`)") });
                }
            }
        }
    }
    out
}

// ---------------------------------------------------------------- paths

pub struct PathStats {
    pub count: usize,
    pub capped: bool,
    pub multipliers: Vec<(String, f64)>,
    pub millis: u128,
}

/// Every path counted, and the largest multipliers: for each place a question is asked, how many
/// times more paths there are than if that place took one answer (its largest subtree) each time.
pub fn paths(e: &DeedEntry, budget: usize) -> PathStats {
    let start = std::time::Instant::now();
    let (runs, capped) = (e.count)(budget);
    struct Node {
        site: Option<String>,
        kids: Vec<(usize, usize)>,
    }
    let mut nodes = vec![Node { site: None, kids: vec![] }];
    for r in &runs {
        let mut cur = 0;
        for (ans, at) in r {
            nodes[cur].site.get_or_insert_with(|| at.clone());
            let next = match nodes[cur].kids.iter().find(|(a, _)| a == ans) {
                Some((_, n)) => *n,
                None => {
                    nodes.push(Node { site: None, kids: vec![] });
                    let n = nodes.len() - 1;
                    nodes[cur].kids.push((*ans, n));
                    n
                }
            };
            cur = next;
        }
    }
    fn leaves(nodes: &[Node], n: usize, collapse: Option<&str>, memo: &mut HashMap<usize, f64>) -> f64 {
        if let Some(v) = memo.get(&n) {
            return *v;
        }
        let node = &nodes[n];
        let v = if node.kids.is_empty() {
            1.0
        } else {
            let ks: Vec<f64> = node.kids.iter().map(|(_, k)| leaves(nodes, *k, collapse, memo)).collect();
            if collapse.is_some() && node.site.as_deref() == collapse {
                ks.into_iter().fold(0.0, f64::max)
            } else {
                ks.into_iter().sum()
            }
        };
        memo.insert(n, v);
        v
    }
    let total = leaves(&nodes, 0, None, &mut HashMap::new());
    let sites: BTreeSet<String> = nodes.iter().filter_map(|n| n.site.clone()).collect();
    let mut mult: Vec<(String, f64)> = sites.into_iter().map(|s| {
        let c = leaves(&nodes, 0, Some(&s), &mut HashMap::new());
        (s, total / c.max(1.0))
    }).filter(|(_, m)| *m > 1.0).collect();
    mult.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap());
    mult.truncate(4);
    PathStats { count: runs.len(), capped, multipliers: mult, millis: start.elapsed().as_millis() }
}

// ---------------------------------------------------------------- lints

fn answer_value(a: &Atom, ans: usize) -> Option<Value> {
    match a {
        Atom::Variant { of, .. } => of.get(ans).map(|s| Value::Text(s.clone())),
        Atom::Truth(_) => Some(Value::Bool(ans == 0)),
        _ => None,
    }
}

fn norm(ws: &[W], subject: &Expr, v: &Value) -> String {
    let f = |e: &Expr| -> Option<Expr> {
        if e == subject || matches!(e, Expr::Lit(x) if x == v) {
            Some(Expr::Input("<copied>".into()))
        } else {
            None
        }
    };
    let mut out = String::new();
    for w in ws {
        let w2 = match &w.write {
            Write::Insert { kind, fields, same, on } => Write::Insert { kind: kind.clone(), fields: fields.iter().map(|(c, e)| (c.clone(), e.map(&f))).collect(), same: *same, on: on.clone() },
            Write::Set { kind, key, sets, if_absent } => Write::Set {
                kind: kind.clone(),
                key: key.iter().map(|(c, e)| (c.clone(), e.map(&f))).collect(),
                sets: sets.iter().map(|(c, e)| (c.clone(), e.map(&f))).collect(),
                if_absent: if_absent.as_ref().map(|r| r.iter().map(|(c, e)| (c.clone(), e.map(&f))).collect()),
            },
            other => other.clone(),
        };
        out += &format!("{w2:?}|{}|", w.at);
    }
    out
}

/// Lints over one list of runs (a deed's paths, or an `each`'s branches): pairs of runs that differ
/// in one answer only.
fn lint_runs(deed: &str, runs: &[(&[Asked], &[W])], out: &mut BTreeMap<String, Finding>) {
    let syms: Vec<Vec<&Asked>> = runs.iter().map(|(a, _)| a.iter().filter(|x| !x.real).collect()).collect();
    for i in 0..runs.len().min(1500) {
        for j in i + 1..runs.len().min(1500) {
            let (a, b) = (&syms[i], &syms[j]);
            if a.len() != b.len() {
                continue;
            }
            let diff: Vec<usize> = (0..a.len()).filter(|&k| a[k].answer != b[k].answer || a[k].atom != b[k].atom).collect();
            if diff.len() != 1 || a[diff[0]].atom != b[diff[0]].atom {
                continue;
            }
            let k = diff[0];
            let atom = &a[k].atom;
            let (wa, wb) = (runs[i].1, runs[j].1);
            match atom {
                Atom::Variant { e, .. } | Atom::Truth(e) => {
                    let (va, vb) = (answer_value(atom, a[k].answer).unwrap(), answer_value(atom, b[k].answer).unwrap());
                    if !wa.is_empty() && norm(wa, e, &va) == norm(wb, e, &vb) && format!("{wa:?}") != format!("{wb:?}") {
                        out.entry(format!("copy{}", a[k].at)).or_insert(Finding {
                            deed: deed.into(),
                            what: "lint: branched only to copy",
                            at: a[k].at.clone(),
                            text: "a few-valued value is asked (`.get()`, `match`, `if`) and each answer writes that same value: copy the `Few` into the write instead, and the paths do not multiply".into(),
                        });
                    }
                }
                Atom::Exists { kind, key } => {
                    let set = |ws: &[W]| ws.iter().any(|w| matches!(&w.write, Write::Set { kind: k2, key: k3, if_absent: None, .. } if k2 == kind && k3 == key));
                    let ins = |ws: &[W]| {
                        ws.iter().any(|w| match &w.write {
                            Write::Insert { kind: k2, fields, .. } => k2 == kind && key.iter().all(|(c, e)| fields.iter().any(|(f, v)| f == c && v == e)),
                            _ => false,
                        })
                    };
                    if (set(wa) && ins(wb)) || (set(wb) && ins(wa)) {
                        out.entry(format!("upsert{}", a[k].at)).or_insert(Finding {
                            deed: deed.into(),
                            what: "lint: hand-written upsert",
                            at: a[k].at.clone(),
                            text: format!("a read of {kind} by key decides between a set and an insert of the same record: write `{kind}::set_or_insert(record).set(..)` (the kernel's Set with IfAbsent::Insert), one write and no question"),
                        });
                    }
                }
                _ => {}
            }
        }
    }
    for (_, ws) in runs {
        for (i, w) in ws.iter().enumerate() {
            if let Write::DeleteWhere { sel } = &w.write {
                // inserts into the same selection: its equality fields pinned to the same values
                let into_sel = |fields: &[(String, Expr)]| {
                    let eq = eq_fields(sel);
                    !eq.is_empty() && eq.iter().all(|f| fields.iter().any(|(c, e)| c == f && Some(e) == pinned(sel, f).as_ref()))
                };
                let again = ws[i + 1..].iter().find(|x| match &x.write {
                    Write::Insert { kind, fields, .. } | Write::InsertAll { kind, fields, .. } => *kind == sel.kind && into_sel(fields),
                    Write::Each { branches, .. } => branches.iter().any(|b| b.writes.iter().any(|y| matches!(&y.write, Write::Insert { kind, fields, .. } if *kind == sel.kind && into_sel(fields)))),
                    _ => false,
                });
                if let Some(x) = again {
                    out.entry(format!("replace{}", w.at)).or_insert(Finding {
                        deed: deed.into(),
                        what: "lint: hand-written replace",
                        at: w.at.clone(),
                        text: format!("every {} of a selection is deleted, then {} are inserted ({}): write `{}::replace_all(&sel, &rows, |r| ..)`, one write of a computed number of records", sel.kind, sel.kind, x.at, sel.kind),
                    });
                }
            }
        }
    }
}

pub fn lints(t: &DeedTrace) -> Vec<Finding> {
    let mut out = BTreeMap::new();
    let runs: Vec<(&[Asked], &[W])> = t.paths.iter().filter_map(|p| if let Outcome::Done { writes } = &p.outcome { Some((p.asked.as_slice(), writes.as_slice())) } else { None }).collect();
    lint_runs(t.name, &runs, &mut out);
    for p in &t.paths {
        if let Outcome::Done { writes } = &p.outcome {
            for w in writes {
                if let Write::Each { branches, .. } = &w.write {
                    let rs: Vec<(&[Asked], &[W])> = branches.iter().map(|b| (b.asked.as_slice(), b.writes.as_slice())).collect();
                    lint_runs(t.name, &rs, &mut out);
                }
            }
        }
    }
    out.into_values().collect()
}
