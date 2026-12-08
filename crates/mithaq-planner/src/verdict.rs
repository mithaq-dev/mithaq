//! Read protection verdicts, selection inspection, and linear-difference checks.

use crate::*;

// ---------------------------------------------------------------- verdicts

/// What protects a question's answer from its read to the landing.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Verdict {
    /// It asks only about the request.
    Input,
    /// No write in the index can change its answer.
    Safe,
    /// (kernel) Writes change the fields it reads, and every one keeps it: the difference way
    /// (`difference::decide_kept`); no re-check at the landing. The writes it saw.
    Difference { writers: BTreeSet<String> },
    /// Some write can, and the deed accepts it (`world.snapshot`): not guarded; the writes it lets go.
    Accepted { breakers: BTreeSet<String> },
    /// Some write can: the landing keeps it, by a need of the keeper's.
    Guard { scope: Scope, breakers: BTreeSet<String> },
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Scope {
    Row,
    Set { eq: Vec<String>, by_constraint: bool },
    Opaque,
}

impl Scope {
    pub fn need(&self) -> Need {
        match self {
            Scope::Row => Need::ConditionalLanding,
            Scope::Set { by_constraint: true, .. } => Need::Uniqueness,
            Scope::Set { .. } => Need::ExclusionByKey,
            Scope::Opaque => Need::HoldInputs,
        }
    }
}

/// Does this value come from a stored record (a record's field, a pick, a fold, or an item of an
/// enclosing selection shallower than `depth`)?
pub fn reads_a_record(e: &Expr, depth: u32) -> bool {
    let mut l = Vec::new();
    deep_leaves(e, &mut l);
    l.iter().any(|x| matches!(x, Expr::Field { src: Src::Rec { .. } | Src::Aggregate { .. }, .. } | Expr::Agg { .. }) || matches!(x, Expr::Field { src: Src::Elem { depth: d, .. }, .. } if *d < depth))
}

/// Is the key lock a landing takes for this selection a dependent lock (Lean): its value read from
/// a record (an earlier read, a pick, an outer `each` item), not given by the call? `enroll`'s
/// `Enrollment(student_id = input)`: no.
pub fn dependent_lock(ix: &Index, sel: &SelRef) -> bool {
    let base = sel.base();
    let read = |e: &Expr| reads_a_record(e, base.depth);
    let eq = eq_fields(base);
    if !eq.is_empty() {
        return eq.iter().any(|c| checks_pinned(base, c).is_some_and(|e| read(&e)));
    }
    if let Some(k) = ix.expr_lock_key(base) {
        return base.pred.first().into_iter().flatten().any(|l| match (&l.atom, l.answer) {
            (Atom::Cmp { l: x, op: CmpOp::Eq, r: y }, 0) => [(x, y), (y, x)].into_iter().any(|(f, o)| call_of_fields(f, base.depth).as_ref() == Some(&k) && !o.mentions_elem(base.depth) && read(o)),
            _ => false,
        });
    }
    join_pin(base).is_some_and(|j| ix.stable_join(&base.kind, &j) && read(&j.value))
}

pub fn deep_leaves<'a>(x: &'a Expr, out: &mut Vec<&'a Expr>) {
    let mut first = Vec::new();
    x.leaves(&mut first);
    for l in first {
        out.push(l);
        if let Expr::Field { src: Src::Rec { key, .. }, .. } = l {
            for (_, k) in key {
                deep_leaves(k, out);
            }
        }
    }
}

/// The kinds a path inserts records of (an insert, a computed insert, an upsert) where a unique key refuses a twin.
pub fn inserted_kinds(writes: &[W]) -> BTreeSet<String> {
    let mut ws = Vec::new();
    checks::flat(&[], writes, &mut ws);
    ws.iter()
        .filter_map(|(_, w)| match &w.write {
            // an insert or nothing on the unique key is never refused by it: a racing twin's insert
            // does nothing, so the key decides no race (the absence is held by its key lock,
            // exclusively)
            Write::Insert { same: true, on, .. } if on.len() == 1 && on[0] == mithaq::inspect::UNIQUE_KEY => None,
            Write::Insert { kind, .. } | Write::InsertAll { kind, .. } | Write::ReplaceAll { kind, .. } | Write::Set { kind, if_absent: Some(_), .. } => Some(kind.clone()),
            _ => None,
        })
        .collect()
}

/// Does the path insert a record of `kind` under this key? The key's values are compared as
/// expressions (the same request field, the same read) or, at request time, as values.
pub fn inserts_key(writes: &[W], kind: &str, key: &[(String, Expr)]) -> bool {
    writes.iter().any(|w| match &w.write {
        Write::Insert { kind: k, fields, .. } if k == kind => key.iter().all(|(c, v)| {
            fields.iter().any(|(f, e)| f == c && (e == v || (e.val().is_some() && e.val() == v.val())))
        }),
        Write::Each { branches, .. } => branches.iter().any(|b| inserts_key(&b.writes, kind, key)),
        _ => false,
    })
}

/// Selections an atom is about. (premise direction) Where `a` compares the count of `sel`
/// (unlimited) with a value that does not depend on it, which way a change of the count can turn
/// the answer: `(up, down)`, a rise and a fall. `None`: anything else.
pub fn count_dir(a: &Atom, answer: usize, sel: &SelRef) -> Option<(bool, bool)> {
    let Atom::Cmp { l, op, r } = a else { return None };
    let is_count = |e: &Expr| matches!(e, Expr::Agg { sel: s, op: AggOp::Count, .. } if **s == *sel && s.limit.is_none() && s.within.is_none());
    let names_sel = |e: &Expr| {
        let mut found = Vec::new();
        let at = Atom::Truth(e.clone());
        for s in sels_of(&at) {
            found.push(s.clone());
        }
        found.iter().any(|s| s.kind == sel.kind)
    };
    // `count op v`, the count on the left
    let op = if is_count(l) && !names_sel(r) {
        *op
    } else if is_count(r) && !names_sel(l) {
        match op {
            CmpOp::Lt => CmpOp::Gt,
            CmpOp::Le => CmpOp::Ge,
            CmpOp::Gt => CmpOp::Lt,
            CmpOp::Ge => CmpOp::Le,
            o => *o,
        }
    } else {
        return None;
    };
    let truth = answer == 0;
    Some(match (op, truth) {
        // held: `count < v` turns false only by a rise; `count > v` only by a fall
        (CmpOp::Lt | CmpOp::Le, true) | (CmpOp::Gt | CmpOp::Ge, false) => (true, false),
        (CmpOp::Gt | CmpOp::Ge, true) | (CmpOp::Lt | CmpOp::Le, false) => (false, true),
        (CmpOp::Eq | CmpOp::Ne, _) => (true, true),
    })
}

pub fn sels_of(a: &Atom) -> Vec<&SelRef> {
    fn e<'a>(x: &'a Expr, out: &mut Vec<&'a SelRef>) {
        match x {
            Expr::Agg { sel, .. } => out.push(sel),
            Expr::Field { src: Src::Aggregate { sel, .. }, .. } => out.push(sel),
            Expr::Bin { l, r, .. } => {
                e(l, out);
                e(r, out)
            }
            Expr::Call { args, .. } => args.iter().for_each(|a| e(a, out)),
            Expr::If { test, then, els } => {
                if let Atom::NonEmpty(s) = &**test {
                    out.push(s);
                }
                test.exprs().into_iter().for_each(|a| e(a, out));
                e(then, out);
                e(els, out)
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    if let Atom::NonEmpty(s) = a {
        out.push(s);
    }
    for x in a.exprs() {
        e(x, &mut out);
    }
    out
}

/// Selections a `Scope::Opaque` atom depends on at run time: every aggregate (`Rows`, `Count`,
/// `Sum`, `Max`, `Min`, `Keys`), every ordered or limited pick (`first_by`/`last_by`, or `.one`
/// over a selection carrying `order`/`limit`/`within`), and any `NonEmpty`. Excludes plain `.one`
/// picks, which resolve to `Src::Rec` at run time and are held by `Kind#row` rather than a
/// selection key lock. The plain picks (`.one`: no order, no limit) whose fields an atom reads.
pub(crate) fn plain_picks(a: &Atom) -> Vec<&SelRef> {
    let mut leaves = Vec::new();
    for x in a.exprs() {
        x.leaves(&mut leaves);
    }
    leaves
        .into_iter()
        .filter_map(|l| match l {
            Expr::Field { src: Src::Aggregate { sel, order: None }, .. } if !sel.is_ordered_or_limited() => Some(&**sel),
            _ => None,
        })
        .collect()
}

pub fn opaque_sels(a: &Atom) -> Vec<&SelRef> {
    fn e<'a>(x: &'a Expr, out: &mut Vec<&'a SelRef>) {
        match x {
            Expr::Agg { sel, .. } => out.push(sel),
            Expr::Field { src: Src::Aggregate { sel, order }, .. } if order.is_some() || sel.is_ordered_or_limited() => out.push(sel),
            Expr::Bin { l, r, .. } => {
                e(l, out);
                e(r, out)
            }
            Expr::Call { args, .. } => args.iter().for_each(|a| e(a, out)),
            Expr::If { test, then, els } => {
                if let Atom::NonEmpty(s) = &**test {
                    out.push(s);
                }
                test.exprs().into_iter().for_each(|a| e(a, out));
                e(then, out);
                e(els, out)
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    if let Atom::NonEmpty(s) = a {
        out.push(s);
    }
    for x in a.exprs() {
        e(x, &mut out);
    }
    out
}

/// The selections a fold in this atom reads (`AggOp::Records`), and the fields its function reads
/// of them (`None`: every field).
pub fn folded_sels(a: &Atom) -> Vec<(&SelRef, Option<Vec<String>>)> {
    let mut leaves = Vec::new();
    for x in a.exprs() {
        x.leaves(&mut leaves);
    }
    leaves.into_iter().filter_map(|l| match l {
        Expr::Agg { sel, op: AggOp::Records, field, .. } => Some((&**sel, field.as_ref().map(|f| f.split(',').filter(|x| !x.is_empty()).map(String::from).collect()))),
        _ => None,
    }).collect()
}

/// Kinds an atom reads (for the arena it is about).
pub fn kinds_read(a: &Atom) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut leaves = Vec::new();
    for x in a.exprs() {
        deep_leaves(x, &mut leaves);
    }
    for l in leaves {
        match l {
            Expr::Field { src: Src::Rec { kind, .. } | Src::Elem { kind, .. }, .. } => {
                out.insert(kind.clone());
            }
            Expr::Field { src: Src::Aggregate { sel, .. }, .. } | Expr::Agg { sel, .. } => {
                out.insert(sel.kind.clone());
            }
            _ => {}
        }
    }
    for s in sels_of(a) {
        out.insert(s.kind.clone());
    }
    if let Atom::Exists { kind, .. } = a {
        out.insert(kind.clone());
    }
    out
}

#[derive(Clone, Debug, PartialEq)]
pub struct Join {
    pub field: String,
    pub target: String,
    pub tkey: String,
    pub tfield: String,
    pub value: Expr,
}

impl Join {
    pub fn path(&self) -> String {
        format!("{}>{}.{}", self.field, self.target, self.tfield)
    }
}

pub fn join_pin(sel: &SelRef) -> Option<Join> {
    let sel = sel.base();
    let of_alt = |alt: &Vec<Lit>| -> Vec<Join> {
        let mut out = Vec::new();
        for l in alt {
            if let (Atom::Cmp { l: x, op: CmpOp::Eq, r: y }, 0) = (&l.atom, l.answer) {
                for (f, o) in [(x, y), (y, x)] {
                    if let Expr::Field { src: Src::Rec { kind, key }, field: tfield, .. } = f {
                        if let [(tkey, Expr::Field { src: Src::Elem { depth, .. }, field, .. })] = key.as_slice() {
                            if *depth == sel.depth && !o.mentions_elem(sel.depth) {
                                out.push(Join { field: field.clone(), target: kind.clone(), tkey: tkey.clone(), tfield: tfield.clone(), value: o.clone() });
                            }
                        }
                    }
                }
            }
        }
        out
    };
    let first = of_alt(sel.pred.first()?);
    first.into_iter().find(|j| sel.pred.iter().all(|alt| of_alt(alt).iter().any(|k| k.path() == j.path() && format!("{:?}", k.value) == format!("{:?}", j.value))))
}

impl Index {
    /// Can a write change this field of a record of `kind` that exists (an update, or an unreached
    /// site that may set it)?
    pub fn updates(&self, kind: &str, field: &str) -> bool {
        self.of(kind).iter().any(|f| match &f.what {
            WKind::Update { field: c, .. } => c == field,
            WKind::Any { op, fields } => (op == "set" || op == "upsert" || op == "?") && fields.iter().any(|c| c == field || c == "*"),
            _ => false,
        })
    }

    /// No write in the catalog can add a record to the selection or take one from it: none of its
    /// kind inserts, deletes or replaces (reached or not), and none sets a field its predicate or
    /// its order tests. Its records are then the same at the landing as at the read; a write can
    /// change only their values, and a row lock on them (`FOR SHARE`, taken where the landing
    /// compares them) holds those against every writer (each update locks its row).
    pub fn fixed_membership(&self, sel: &SelRef) -> bool {
        if sel.within.is_some() || !self.followed_breakers(sel).is_empty() {
            return false;
        }
        let fields = pred_fields(sel);
        self.of(&sel.kind).iter().all(|f| match &f.what {
            WKind::Update { field, .. } => !fields.contains(field),
            WKind::Any { op, fields: fs } => (op == "set") && !fs.iter().any(|c| c == "*" || fields.contains(c)),
            WKind::Insert { .. } | WKind::Delete | WKind::DeleteWhere { .. } => false,
        })
    }

    /// The rule's other parts are `checks::staged`.
    pub fn stable_join(&self, kind: &str, j: &Join) -> bool {
        mithaq::inspect::dependent().iter().any(|s| s.kind == kind && s.path() == j.path()) && !self.updates(kind, &j.field) && !self.updates(&j.target, &j.tfield)
    }

    /// The fields a writer of the selection's kind takes the selection's key lock on: its equality
    /// fields; else a stable join pin; else none (the kind).
    pub fn lock_fields(&self, sel: &SelRef) -> Vec<String> {
        let eq = eq_fields(sel);
        if !eq.is_empty() {
            return eq;
        }
        if let Some(k) = self.expr_lock_key(sel) {
            return vec![k];
        }
        match join_pin(sel) {
            Some(j) if self.stable_join(&sel.kind, &j) => vec![j.path()],
            _ => vec![],
        }
    }
}

/// The equality fields of a selection: those every alternative pins to one value from outside. Can
/// this value be absent (NULL)? A literal NULL, an optional request value (`name?`), a record's
/// field or anything computed from one: yes. A present literal, a request value that is never
/// absent, or arithmetic over those: no.
pub fn never_null(e: &Expr) -> bool {
    match e {
        Expr::Lit(v) => *v != Value::Null,
        Expr::Input(l) => !l.ends_with('?') && !l.starts_with(mithaq::inspect::UNSET),
        Expr::Bin { l, r, .. } => never_null(l) && never_null(r),
        _ => false,
    }
}

/// A value that never holds nothing in a record/state context: a known non-null literal, a
/// non-optional request input (neither `name?` nor a list element `[*]`), a non-optional field of
/// a known kind, a `Count` aggregate, or arithmetic / conditionals over such values.
pub fn never_null_in_state(e: &Expr) -> bool {
    match e {
        Expr::Lit(v) => *v != Value::Null,
        Expr::Input(n) => !n.ends_with('?') && !n.contains("[*]"),
        Expr::Field { src, field, .. } => {
            let kind = match src {
                Src::Rec { kind, .. } | Src::Elem { kind, .. } => kind.as_str(),
                Src::Aggregate { sel, .. } => sel.kind.as_str(),
            };
            kind_info(kind).is_some_and(|i| {
                i.fields.iter().any(|(f, _)| f == field) && !i.optional.contains(&field.as_str())
            })
        }
        Expr::Agg { op: AggOp::Count, .. } => true,
        Expr::Bin { l, r, .. } => never_null_in_state(l) && never_null_in_state(r),
        Expr::If { then, els, .. } => never_null_in_state(then) && never_null_in_state(els),
        _ => false,
    }
}

/// The fields every alternative of a selection compares by equality with a value that cannot be
/// absent (`never_null`).
pub fn present_eq_fields(sel: &SelRef) -> Vec<String> {
    let sel = sel.base();
    let mut out: Option<BTreeSet<String>> = None;
    for alt in &sel.pred {
        let mut m = BTreeSet::new();
        for l in alt {
            if let (Atom::Cmp { l: x, op: CmpOp::Eq, r: y }, 0) = (&l.atom, l.answer) {
                for (f, o) in [(x, y), (y, x)] {
                    if let Expr::Field { src: Src::Elem { depth, .. }, field, .. } = f {
                        if *depth == sel.depth && never_null(o) {
                            m.insert(field.clone());
                        }
                    }
                }
            }
        }
        out = Some(match out {
            None => m,
            Some(o) => o.intersection(&m).cloned().collect(),
        });
    }
    out.unwrap_or_default().into_iter().collect()
}

pub fn eq_fields(sel: &SelRef) -> Vec<String> {
    // a selection within a limited one: the records it is drawn from are pinned
    let sel = sel.base();
    // read through a lock the deed took on a group (`K::all_of`): locked by that group's field
    if !sel.lock_by.is_empty() {
        return sel.lock_by.clone();
    }
    let mut maps: Vec<BTreeMap<String, String>> = Vec::new();
    for alt in &sel.pred {
        let mut m = BTreeMap::new();
        for l in alt {
            match (&l.atom, l.answer) {
                (Atom::Cmp { l: x, op: CmpOp::Eq, r: y }, 0) => {
                    for (f, o) in [(x, y), (y, x)] {
                        if let Expr::Field { src: Src::Elem { depth, .. }, field, .. } = f {
                            if *depth == sel.depth && !o.mentions_elem(sel.depth) {
                                m.insert(field.clone(), format!("{o:?}"));
                            }
                        }
                    }
                }
                (Atom::Variant { e: Expr::Field { src: Src::Elem { depth, .. }, field, .. }, of }, ans) if *depth == sel.depth => {
                    m.insert(field.clone(), of[ans].clone());
                }
                _ => {}
            }
        }
        maps.push(m);
    }
    let Some(first) = maps.first().cloned() else { return vec![] };
    first.into_iter().filter(|(c, v)| maps.iter().all(|m| m.get(c) == Some(v))).map(|(c, _)| c).collect()
}

/// The calls of a selection's own fields (`fold_name(code)`) that every alternative compares by
/// equality with one value from outside, written as the offer names a unique key over an
/// expression, each with whether that value cannot be absent (`never_null`). Only a call whose
/// arguments are all the record's fields counts: the traced expression is matched to the index's by
/// its text, never assumed. A call of the record's own fields at `depth`, written as a key:
/// `fold_name(code)`.
pub fn call_of_fields(e: &Expr, depth: u32) -> Option<String> {
    let Expr::Call { name, args, .. } = e else { return None };
    let fs: Option<Vec<&str>> = args.iter().map(|a| match a {
        Expr::Field { src: Src::Elem { depth: d, .. }, field, .. } if *d == depth => Some(field.as_str()),
        _ => None,
    }).collect();
    Some(format!("{name}({})", fs?.join(", ")))
}

pub fn expr_eq_keys(sel: &SelRef) -> Vec<(String, bool)> {
    let sel = sel.base();
    let mut maps: Vec<BTreeMap<String, (String, bool)>> = Vec::new();
    for alt in &sel.pred {
        let mut m = BTreeMap::new();
        for l in alt {
            if let (Atom::Cmp { l: x, op: CmpOp::Eq, r: y }, 0) = (&l.atom, l.answer) {
                for (f, o) in [(x, y), (y, x)] {
                    if let Some(k) = call_of_fields(f, sel.depth).filter(|_| !o.mentions_elem(sel.depth)) {
                        m.insert(k, (format!("{o:?}"), never_null(o)));
                    }
                }
            }
        }
        maps.push(m);
    }
    let Some(first) = maps.first().cloned() else { return vec![] };
    first.into_iter().filter(|(c, v)| maps.iter().all(|m| m.get(c).map(|x| &x.0) == Some(&v.0))).map(|(c, (_, p))| (c, p)).collect()
}






/// Some deed takes `kind`'s whole name exclusively: the index watches the whole-kind shape
/// for it (`ix.watched`, no key field, only `@site` markers — the sites of the writes that can
/// change a guarded answer). Every writer of such a kind must take the name shared (an intent
/// lock), or the reader's exclusive lock excludes nobody.
pub fn whole_kind_held(watched: Option<&BTreeSet<Vec<String>>>) -> bool {
    watched.is_some_and(|shapes| shapes.iter().any(|full| full.iter().all(|c| c.starts_with('@'))))
}

/// Does writer `kind` take the whole-kind name? The store (`writer_locks`) and the export read
/// this one rule: the general fact above (on), or the hand-named `User`.
pub fn writer_kind(_kind: &str, watched: Option<&BTreeSet<Vec<String>>>) -> bool {
    whole_kind_held(watched)
}

/// A written value's question of an optional field (`value of Order.note (src/order.rs:12)`).
pub fn optional_value_label(label: &str) -> bool {
    label
        .strip_prefix("value of ")
        .and_then(|r| r.split(' ').next())
        .and_then(|kf| kf.split_once('.'))
        .is_some_and(|(k, f)| kind_info(k).is_some_and(|i| i.optional.contains(&f)))
}

/// Is this entry of a unique key an expression (`fold_name(code)`), not a field?
pub fn is_expr_key(c: &str) -> bool {
    !c.starts_with("where ") && c.contains('(')
}

/// The fields an expression key is a call of: `fold_name(code)` → `code`.
pub fn expr_key_fields(c: &str) -> Vec<String> {
    let inner = c.split_once('(').and_then(|(_, r)| r.strip_suffix(')')).unwrap_or("");
    inner.split(',').map(|f| f.trim().to_string()).filter(|f| !f.is_empty()).collect()
}

/// Does every alternative of `sel` lie inside a partial index's domain (its `where` text, `((status
/// = 'initiated') AND (status_reason IS NULL))`)? Each conjunct must be one of the alternative's
/// own literals: `f = 'v'` an equality of the record's `f` to that value, `f IS NULL` the record's
/// `f` absent. Anything else (another shape, an implication through a CHECK or a state machine) is
/// not read: outside, so the landing takes the exclusive key (never less safe).
pub fn inside_domain(sel: &SelRef, wher: &str) -> bool {
    let conj: Vec<String> = wher.split(" AND ").map(|c| c.trim_matches(|ch: char| ch == '(' || ch == ')' || ch == ' ').to_string()).collect();
    let field_of = |e: &Expr| match e {
        Expr::Field { src: Src::Elem { depth, .. }, field, .. } if *depth == sel.depth => Some(field.clone()),
        _ => None,
    };
    let holds = |alt: &[Lit], c: &str| -> bool {
        if let Some(f) = c.strip_suffix(" IS NULL") {
            return alt.iter().any(|l| match (&l.atom, l.answer) {
                (Atom::Null(e), 0) => field_of(e).as_deref() == Some(f),
                (Atom::Cmp { l: x, op: CmpOp::Eq, r: y }, 0) => [(x, y), (y, x)].iter().any(|(a, b)| field_of(a).as_deref() == Some(f) && matches!(b, Expr::Lit(Value::Null))),
                _ => false,
            });
        }
        let Some((f, v)) = c.split_once(" = ") else { return false };
        let v = v.trim_matches('\'');
        alt.iter().any(|l| match (&l.atom, l.answer) {
            (Atom::Cmp { l: x, op: CmpOp::Eq, r: y }, 0) => [(x, y), (y, x)].iter().any(|(a, b)| field_of(a).as_deref() == Some(f) && matches!(b, Expr::Lit(Value::Text(t)) if t.eq_ignore_ascii_case(v))),
            _ => false,
        })
    };
    !sel.pred.is_empty() && sel.pred.iter().all(|alt| conj.iter().all(|c| holds(alt, c)))
}

pub fn pred_fields(sel: &SelRef) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    // a selection within a limited one depends on that one's fields too
    if let Some(w) = &sel.within {
        out.extend(pred_fields(w));
    }
    for l in sel.pred.iter().flatten() {
        for x in l.atom.exprs() {
            let mut leaves = Vec::new();
            x.leaves(&mut leaves);
            for f in leaves {
                if let Expr::Field { src: Src::Elem { depth, .. }, field, .. } = f {
                    if *depth == sel.depth {
                        out.insert(field.clone());
                    }
                }
            }
        }
    }
    for (f, _) in &sel.order {
        out.insert(f.clone());
    }
    out
}

/// Correlated followed record fields (`world.follow(e.<fk>).<field>`) read inside `sel.pred` or its
/// `sel.within` chain: `(target_kind, field)` pairs where the followed key depends on `sel`'s own
/// element (`sel.depth`). Uses `deep_leaves` so chained follows are found.
pub fn followed_pred_fields(sel: &SelRef) -> BTreeSet<(String, String)> {
    let mut out = BTreeSet::new();
    if let Some(w) = &sel.within {
        out.extend(followed_pred_fields(w));
    }
    for l in sel.pred.iter().flatten() {
        for x in l.atom.exprs() {
            let mut leaves = Vec::new();
            deep_leaves(x, &mut leaves);
            for f in leaves {
                if let Expr::Field { src: Src::Rec { kind, key }, field, .. } = f {
                    if key.iter().any(|(_, k)| k.mentions_elem(sel.depth)) {
                        out.insert((kind.clone(), field.clone()));
                    }
                }
            }
        }
    }
    out
}

/// Can this insert land a record the selection accepts?
pub fn insert_may_match(sel: &SelRef, sets: &[(String, Expr)]) -> bool {
    // a record the limited selection may take can push another out of it
    let sel = sel.base();
    if sel.pred.is_empty() {
        return false;
    }
    sel.pred.iter().any(|alt| {
        alt.iter().all(|l| {
            let pinned = |f: &str| sets.iter().find(|(c, _)| c == f).and_then(|(_, v)| v.val());
            match (&l.atom, l.answer) {
                (Atom::Cmp { l: Expr::Field { src: Src::Elem { .. }, field, .. }, op: CmpOp::Eq, r }, 0) => match (pinned(field), r.val()) {
                    (Some(a), Some(b)) => a == b,
                    _ => true,
                },
                (Atom::Variant { e: Expr::Field { src: Src::Elem { .. }, field, .. }, of }, ans) => match pinned(field) {
                    Some(Value::Text(t)) => of.get(ans) == Some(&t),
                    _ => true,
                },
                (Atom::Null(Expr::Field { src: Src::Elem { .. }, field, .. }), ans) => match pinned(field) {
                    Some(Value::Null) => ans == 0,
                    Some(_) => ans == 1,
                    None => true,
                },
                (Atom::Truth(Expr::Field { src: Src::Elem { .. }, field, .. }), ans) => match pinned(field) {
                    Some(Value::Bool(b)) => b == (ans == 0),
                    _ => true,
                },
                _ => true,
            }
        })
    })
}

fn flip(c: CmpOp) -> CmpOp {
    match c {
        CmpOp::Lt => CmpOp::Gt,
        CmpOp::Le => CmpOp::Ge,
        CmpOp::Gt => CmpOp::Lt,
        CmpOp::Ge => CmpOp::Le,
        o => o,
    }
}

/// Can setting a field (by `add`) change this answer of a question about one field? Monotone moves
/// against comparisons with a constant, constants against constants; anything else, yes.
fn update_may_break(atom: &Atom, answer: usize, add: bool, value: &Expr) -> bool {
    let delta = value.val().and_then(|v| v.as_int());
    match atom {
        Atom::Cmp { l, op: cmp, r } => {
            let (field_left, k) = match (l, r) {
                (Expr::Field { .. }, k) if k.val().is_some() || matches!(k, Expr::Input(_)) => (true, k),
                (k, Expr::Field { .. }) if k.val().is_some() || matches!(k, Expr::Input(_)) => (false, k),
                _ => return true,
            };
            let holds = answer == 0;
            let cmp = if field_left { *cmp } else { flip(*cmp) };
            if add {
                match delta {
                    Some(0) => false,
                    Some(d) => {
                        let broken_by_up = match (cmp, holds) {
                            (CmpOp::Lt | CmpOp::Le, true) | (CmpOp::Gt | CmpOp::Ge, false) => true,
                            (CmpOp::Gt | CmpOp::Ge, true) | (CmpOp::Lt | CmpOp::Le, false) => false,
                            _ => return true,
                        };
                        broken_by_up == (d > 0)
                    }
                    None => true,
                }
            } else {
                match (value.val(), k.val()) {
                    (Some(v), Some(kv)) => Atom::Cmp { l: Expr::Lit(v), op: cmp, r: Expr::Lit(kv) }.eval().map(|a| (a == 0) != holds).unwrap_or(true),
                    _ => true,
                }
            }
        }
        Atom::Truth(_) => match (add, value.val()) {
            (false, Some(Value::Bool(b))) => b != (answer == 0),
            _ => true,
        },
        Atom::Variant { of, .. } => match (add, value.val()) {
            (false, Some(Value::Text(t))) => of.get(answer) != Some(&t),
            _ => true,
        },
        Atom::Null(_) => match (add, value.val()) {
            (false, Some(Value::Null)) => answer != 0,
            (false, Some(_)) => answer == 0,
            _ => true,
        },
        _ => true,
    }
}

pub fn has_opaque(x: &Expr) -> bool {
    match x {
        Expr::Call { .. } => true,
        Expr::Bin { l, r, .. } => has_opaque(l) || has_opaque(r),
        Expr::If { test, then, els } => test.exprs().into_iter().any(has_opaque) || has_opaque(then) || has_opaque(els),
        _ => false,
    }
}

fn single_field(a: &Atom) -> bool {
    match a {
        Atom::Cmp { l, r, .. } => matches!((l, r), (Expr::Field { .. }, o) | (o, Expr::Field { .. }) if o.val().is_some() || matches!(o, Expr::Input(_))),
        Atom::Truth(Expr::Field { .. }) | Atom::Variant { e: Expr::Field { .. }, .. } | Atom::Null(Expr::Field { .. }) => true,
        _ => false,
    }
}

/// A side of a comparison as a sum of terms (coefficient each) and a constant.
type Lin = (BTreeMap<String, i64>, i64);

impl Index {
    /// (kernel) The premise reads one record by a key the call gives, compares a difference of its
    /// fields, the call's values and constants (a product only of two factors constant for the
    /// request: values of the call, or fields no write changes), no record of its kind is deleted
    /// by any deed, and every allowed write keeps it (`difference::decide_kept`; each field's
    /// motion from every write of it in the index: `old + c` up or down by `c`'s sign, a pool's
    /// take up, anything else free).
    pub fn difference_kept(&self, atom: &Atom, answer: usize) -> bool {
        use difference::{decide_kept, Diff, Motion};
        let Atom::Cmp { l, op, r } = atom else { return false };
        let rec: std::cell::RefCell<Option<(String, Vec<(String, Expr)>)>> = Default::default();
        let field_ok = |src: &Src| -> bool {
            let Src::Rec { kind, key } = src else { return false };
            if key.iter().any(|(_, e)| { let mut ls = Vec::new(); e.leaves(&mut ls); !ls.is_empty() }) {
                return false;
            }
            let mut r = rec.borrow_mut();
            match &*r {
                Some((k, y)) => k == kind && y == key,
                None => {
                    *r = Some((kind.clone(), key.clone()));
                    true
                }
            }
        };
        let motion = |kind: &str, field: &str| -> Option<Motion> {
            let mut m = Motion::Fixed;
            for f in self.of(kind) {
                let step = match &f.what {
                    WKind::Delete | WKind::DeleteWhere { .. } => return None,
                    WKind::Any { op, fields } => {
                        if op.contains("delete") || op == "replace_all" || op == "?" {
                            return None;
                        }
                        if fields.iter().any(|x| x == field || x == "*") { Motion::Free } else { Motion::Fixed }
                    }
                    WKind::Update { field: c, .. } if c != field => Motion::Fixed,
                    WKind::Update { add: true, value, .. } => match (value, value.val().and_then(|v| v.as_int())) {
                        (_, Some(d)) if d > 0 => Motion::Up,
                        (_, Some(d)) if d < 0 => Motion::Down,
                        (_, Some(_)) => Motion::Fixed,
                        (Expr::Input(t), None) if t == TAKE => Motion::Up,
                        _ => Motion::Free,
                    },
                    WKind::Update { .. } => Motion::Free,
                    WKind::Insert { .. } => Motion::Fixed,
                };
                m = m.and(step);
            }
            Some(m)
        };
        // a term: a field of the record, a value of the call, or a product constant for the request
        fn lin(e: &Expr, term: &mut dyn FnMut(&Expr) -> Option<String>) -> Option<Lin> {
            match e {
                Expr::Lit(Value::Int(n)) => Some((BTreeMap::new(), *n)),
                Expr::Field { .. } | Expr::Input(_) => Some(([(term(e)?, 1)].into(), 0)),
                Expr::Bin { op: op @ (BinOp::Add | BinOp::Sub), l, r } => {
                    let (mut a, ka) = lin(l, term)?;
                    let (b, kb) = lin(r, term)?;
                    let sg = if *op == BinOp::Add { 1 } else { -1 };
                    for (t, c) in b {
                        *a.entry(t).or_default() += sg * c;
                    }
                    Some((a, ka.checked_add(kb.checked_mul(sg)?)?))
                }
                Expr::Bin { op: BinOp::Mul, l, r } => match (l.val().and_then(|v| v.as_int()), r.val().and_then(|v| v.as_int())) {
                    (Some(k), _) | (_, Some(k)) => {
                        let (a, c) = lin(if l.val().is_some() { r } else { l }, term)?;
                        Some((a.into_iter().map(|(t, x)| (t, x * k)).collect(), c.checked_mul(k)?))
                    }
                    _ => Some(([(term(e)?, 1)].into(), 0)),
                },
                _ => None,
            }
        }
        let mut terms: Vec<(String, Motion)> = Vec::new();
        let mut bad = false;
        let mut term = |e: &Expr| -> Option<String> {
            let (name, m) = match e {
                Expr::Input(n) => (format!("in:{n}"), Motion::Fixed),
                Expr::Field { src, field, .. } if field_ok(src) => {
                    let kind = rec.borrow().as_ref().map(|r| r.0.clone())?;
                    // integer-valued terms only (numbers, instants, days, durations)
                    if !kind_info(&kind).is_some_and(|i| matches!(i.ty(field), Ty::Int | Ty::Instant | Ty::Date | Ty::Duration)) {
                        bad = true;
                        return None;
                    }
                    (format!("f:{field}"), motion(&kind, field)?)
                }
                // a product of two factors constant for the request
                Expr::Bin { op: BinOp::Mul, l, r } => {
                    let fixed = |x: &Expr| match x {
                        Expr::Input(_) => true,
                        Expr::Field { src, field, .. } => field_ok(src) && rec.borrow().as_ref().and_then(|r| motion(&r.0, field)) == Some(Motion::Fixed),
                        _ => false,
                    };
                    if !(fixed(l) && fixed(r)) {
                        bad = true;
                        return None;
                    }
                    (format!("{e:?}"), Motion::Fixed)
                }
                _ => {
                    bad = true;
                    return None;
                }
            };
            if !terms.iter().any(|(t, _)| *t == name) {
                terms.push((name.clone(), m));
            }
            Some(name)
        };
        let (Some((a, ka)), Some((b, kb))) = (lin(l, &mut term), lin(r, &mut term)) else { return false };
        if bad || rec.borrow().is_none() {
            return false;
        }
        // l - r = sum + k, compared with 0
        let mut sum = a;
        for (t, c) in b {
            *sum.entry(t).or_default() -= c;
        }
        sum.retain(|_, c| *c != 0);
        let Some(k) = ka.checked_sub(kb) else { return false };
        let atom_of = |t: &str| 1 + terms.iter().position(|(x, _)| x == t).unwrap_or(0);
        let (mut pos, mut neg) = (0usize, 0usize);
        for (t, c) in &sum {
            match c {
                1 if pos == 0 => pos = atom_of(t),
                -1 if neg == 0 => neg = atom_of(t),
                _ => return false,
            }
        }
        // the answer as the comparison that holds
        let op = if answer == 0 { *op } else { match op { CmpOp::Eq => CmpOp::Ne, CmpOp::Ne => CmpOp::Eq, CmpOp::Lt => CmpOp::Ge, CmpOp::Le => CmpOp::Gt, CmpOp::Gt => CmpOp::Le, CmpOp::Ge => CmpOp::Lt } };
        // pos - neg + k (op) 0
        let le = |c: i64| Diff { x: pos, y: neg, c };
        let ge = |c: i64| Diff { x: neg, y: pos, c };
        let p: Vec<Diff> = match op {
            CmpOp::Le => vec![le(-k)],
            CmpOp::Lt => vec![le(-k - 1)],
            CmpOp::Ge => vec![ge(k)],
            CmpOp::Gt => vec![ge(k - 1)],
            CmpOp::Eq => vec![le(-k), ge(k)],
            CmpOp::Ne => return false,
        };
        let motions: Vec<Motion> = terms.iter().map(|(_, m)| *m).collect();
        let kept = !motions.is_empty() && motions.len() <= 30 && decide_kept(&motions, &p);
        kept
    }

    /// Writes (by deed@line) that can change this answer.
    pub fn breakers(&self, atom: &Atom, answer: usize) -> BTreeSet<String> {
        let mut leaves = Vec::new();
        for x in atom.exprs() {
            deep_leaves(x, &mut leaves);
        }
        let mut outer = Vec::new();
        for x in atom.exprs() {
            x.leaves(&mut outer);
        }
        let opaque = atom.exprs().iter().any(|x| has_opaque(x));
        let direct = single_field(atom);
        let mut out = BTreeSet::new();
        let tag = |f: &WriteFact| format!("{}@{}", f.deed, f.at);
        for l in &leaves {
            if let Expr::Field { src, field, .. } = l {
                let kind = match src {
                    Src::Rec { kind, .. } | Src::Elem { kind, .. } => kind.clone(),
                    Src::Aggregate { sel, .. } => sel.kind.clone(),
                };
                let is_key = !outer.iter().any(|o| std::ptr::eq(*o, *l));
                for f in self.of(&kind) {
                    match &f.what {
                        WKind::Update { field: c, add, value } if c == field && (is_key || opaque || !direct || update_may_break(atom, answer, *add, value)) => {
                            out.insert(tag(f));
                        }
                        WKind::Any { fields, op, .. } if (op == "set" || op == "upsert" || op == "?") && (fields.contains(field) || fields.iter().any(|x| x == "*")) => {
                            out.insert(tag(f));
                        }
                        _ => {}
                    }
                }
            }
        }
        for sel in sels_of(atom) {
            let ans = if matches!(atom, Atom::NonEmpty(_)) { Some(answer) } else { None };
            // a count compared with a value: only the writes that move the count the way that turns
            // the answer can break it
            match count_dir(atom, answer, sel) {
                Some((up, down)) => {
                    self.sel_breakers_dir(sel, up, down, &mut out)
                }
                None => self.sel_breakers(sel, ans, &mut out),
            }
        }
        // a fold reads the records of its selections: a change of a field its function reads (every
        // field where that is not known) can change it
        for (sel, read) in folded_sels(atom) {
            let reads = |c: &str| read.as_ref().is_none_or(|r| r.iter().any(|x| x == c));
            for f in self.of(&sel.kind) {
                let hit = match &f.what {
                    WKind::Update { field, .. } => reads(field),
                    WKind::Any { fields, .. } => fields.iter().any(|c| c == "*" || reads(c)),
                    _ => false,
                };
                if hit {
                    out.insert(tag(f));
                }
            }
        }
        if let Atom::Exists { kind, .. } = atom {
            for f in self.of(kind) {
                let breaks = match (&f.what, answer) {
                    (WKind::Delete | WKind::DeleteWhere { .. }, 0) => true,
                    (WKind::Insert { .. }, 1) => true,
                    (WKind::Any { op, .. }, 0) => op.contains("delete") || op == "replace_all" || op == "?",
                    (WKind::Any { op, .. }, 1) => !op.contains("delete"),
                    _ => false,
                };
                if breaks {
                    out.insert(tag(f));
                }
            }
        }
        out
    }

    /// Writes of followed kinds (`world.follow(e.<fk>).<field>`) inside `sel.pred` / `sel.within`
    /// that mutate the followed field. `User.trial_of`) yield empty and add zero locks.
    pub fn followed_breakers(&self, sel: &SelRef) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for (fkind, ffield) in followed_pred_fields(sel) {
            for f in self.of(&fkind) {
                let breaks = match &f.what {
                    WKind::Update { field, .. } => field == &ffield,
                    WKind::Any { op, fields } => (op == "set" || op == "upsert" || op == "?") && fields.iter().any(|c| c == &ffield || c == "*"),
                    _ => false,
                };
                if breaks {
                    out.push((fkind.clone(), format!("{}@{}", f.deed, f.at)));
                }
            }
        }
        out
    }

    /// `sel_breakers` for a count that only a rise (`up`) or only a fall (`down`) can turn: an
    /// insert only raises a count, a delete only lowers it; a change of a field the predicate tests
    /// can move a record in or out (either way).
    fn sel_breakers_dir(&self, sel: &SelRef, up: bool, down: bool, out: &mut BTreeSet<String>) {
        let fields = pred_fields(sel);
        for f in self.of(&sel.kind) {
            let breaks = match &f.what {
                WKind::Insert { sets } => up && insert_may_match(sel, sets),
                WKind::Delete | WKind::DeleteWhere { .. } => down,
                WKind::Update { field, .. } => fields.contains(field),
                WKind::Any { .. } => true,
            };
            if breaks {
                out.insert(format!("{}@{}", f.deed, f.at));
            }
        }
        for (_, tag) in self.followed_breakers(sel) {
            out.insert(tag);
        }
    }

    pub fn sel_breakers(&self, sel: &SelRef, nonempty: Option<usize>, out: &mut BTreeSet<String>) {
        let fields = pred_fields(sel);
        for f in self.of(&sel.kind) {
            let breaks = match &f.what {
                WKind::Insert { sets } => nonempty != Some(0) && insert_may_match(sel, sets),
                WKind::Delete | WKind::DeleteWhere { .. } => nonempty != Some(1),
                WKind::Update { field, .. } => fields.contains(field),
                WKind::Any { .. } => true,
            };
            if breaks {
                out.insert(format!("{}@{}", f.deed, f.at));
            }
        }
        for (_, tag) in self.followed_breakers(sel) {
            out.insert(tag);
        }
    }

    /// What protects this answer.
    pub fn verdict(&self, atom: &Atom, answer: usize) -> Verdict {
        let key = format!("{atom:?}#{answer}");
        if let Some(v) = self.memo.lock().unwrap().get(&key) {
            return v.clone();
        }
        let v = self.verdict_once(atom, answer);
        self.memo.lock().unwrap().insert(key, v.clone());
        v
    }

    fn verdict_once(&self, atom: &Atom, answer: usize) -> Verdict {
        let mut leaves = Vec::new();
        for x in atom.exprs() {
            deep_leaves(x, &mut leaves);
        }
        let sels = sels_of(atom);
        let is_set = !sels.is_empty() || matches!(atom, Atom::Exists { .. } | Atom::NonEmpty(_));
        if leaves.is_empty() && !is_set {
            return Verdict::Input;
        }
        let breakers = self.breakers(atom, answer);
        if breakers.is_empty() {
            // a selection read through a group the deed locked (`world.lock(K::group(v))`): the
            // lock is the deed's own, kept although no deed writes the kind (a scan is held only
            // by a lock, never by the kind holding still)
            if let Some(sel) = sels.iter().find(|s| !s.base().lock_by.is_empty()) {
                return Verdict::Guard { scope: Scope::Set { eq: sel.base().lock_by.clone(), by_constraint: false }, breakers };
            }
            return Verdict::Safe;
        }
        // (kernel) in the difference fragment and kept by every allowed write
        if self.difference_kept(atom, answer) {
            return Verdict::Difference { writers: breakers };
        }
        let opaque = atom.exprs().iter().any(|x| has_opaque(x));
        let scope = if opaque {
            Scope::Opaque
        } else if let Some(sel) = sels.first() {
            // else the call a unique key is over: an exclusion on its value
            let mut eq = eq_fields(sel);
            if eq.is_empty() {
                eq.extend(self.expr_lock_key(sel));
            }
            let by_constraint = self.constraint_covers(sel, &eq);
            Scope::Set { eq, by_constraint }
        } else if let Atom::Exists { key, .. } = atom {
            if answer == 1 {
                Scope::Set { eq: key.iter().map(|(c, _)| c.clone()).collect(), by_constraint: true }
            } else {
                Scope::Row
            }
        } else {
            Scope::Row
        };
        Verdict::Guard { scope, breakers }
    }

    /// The verdict on a path that makes these writes: a unique key decides a race only when the
    /// path itself inserts a record of the selection's kind (the keeper then refuses one of the
    /// two); otherwise writers of the key are excluded from each other.
    pub fn verdict_with(&self, atom: &Atom, answer: usize, inserted: &BTreeSet<String>) -> Verdict {
        let v = self.verdict(atom, answer);
        if let Verdict::Guard { scope: Scope::Set { eq, by_constraint: true }, breakers } = &v {
            let kind = sels_of(atom).first().map(|s| s.kind.clone()).or(match atom {
                Atom::Exists { kind, .. } => Some(kind.clone()),
                _ => None,
            });
            if !kind.is_some_and(|k| inserted.contains(&k)) {
                return Verdict::Guard { scope: Scope::Set { eq: eq.clone(), by_constraint: false }, breakers: breakers.clone() };
            }
        }
        v
    }

    /// The verdict on a path that makes these writes, as the landing realizes it: on top of
    /// `verdict_with`, a keyed absence (`Exists`, answered absent) is decided by the unique key
    /// only when the path inserts a record under that same key; any other path takes the key lock,
    /// and is labeled so (labeled it "uniqueness" while the landing took a key lock).
    pub fn verdict_for(&self, atom: &Atom, answer: usize, writes: &[W]) -> Verdict {
        self.verdict_in(atom, answer, writes, &inserted_kinds(writes))
    }

    /// `verdict_for` with the path's `inserted_kinds` computed once by the caller.
    pub fn verdict_in(&self, atom: &Atom, answer: usize, writes: &[W], inserted: &BTreeSet<String>) -> Verdict {
        let v = self.verdict_with(atom, answer, inserted);
        match (v, atom) {
            (Verdict::Guard { scope: Scope::Set { eq, by_constraint: true }, breakers }, Atom::Exists { kind, key }) if !inserts_key(writes, kind, key) => {
                Verdict::Guard { scope: Scope::Set { eq, by_constraint: false }, breakers }
            }
            (v, _) => v,
        }
    }

    /// `verdict_in` as the store keeps it: a uniqueness verdict (`by_constraint`, no lock) only
    /// where the unique index decides every race, i.e. every breaker is an insert of the
    /// selection's kind (a set, upsert or delete moves a record past the index) and every
    /// alternative of the selection lies inside the partial index's domain; else the exclusive key.
    /// (`verdict_in` itself is kept for the frozen oracle, `form.rs`.)
    pub fn verdict_store(&self, atom: &Atom, answer: usize, writes: &[W], inserted: &BTreeSet<String>) -> Verdict {
        self.honest(atom, answer, self.verdict_in(atom, answer, writes, inserted))
    }

    /// `verdict_store` under the deed-wide rule: a writing path that would be decided by a unique
    /// key alone (`Guard` on `Set { by_constraint: true }`) takes the selection's key lock
    /// **exclusively** where another writing path of the same deed takes it exclusively
    /// (`deed_exclusive_sels`) — a fresh insert is then serialized by the lock, not left to meet
    /// the second writer on the index (and to roll its landing back on `23505`).
    pub fn verdict_store_for(&self, deed: &str, atom: &Atom, answer: usize, writes: &[W], inserted: &BTreeSet<String>) -> Verdict {
        let v = self.verdict_store(atom, answer, writes, inserted);
        if writes.is_empty() {
            return v;
        }
        match v {
            Verdict::Guard { scope: Scope::Set { eq, by_constraint: true }, breakers } => {
                let taken = self.deed_exclusive_sels.get(deed).and_then(|sels| sels_of(atom).into_iter().find(|s| sels.contains(&(s.kind.clone(), self.lock_fields(s)))));
                match taken {
                    Some(_) => Verdict::Guard { scope: Scope::Set { eq, by_constraint: false }, breakers },
                    None => Verdict::Guard { scope: Scope::Set { eq, by_constraint: true }, breakers },
                }
            }
            v => v,
        }
    }

    /// `verdict_store` from `verdict_in`'s verdict `v` (for a caller that keeps both).
    pub fn honest(&self, atom: &Atom, answer: usize, v: Verdict) -> Verdict {
        match v {
            Verdict::Guard { scope: Scope::Set { eq, by_constraint: true }, breakers } => {
                let memo_key = format!("{atom:?}#{answer}");
                let known = self.honest_memo.lock().unwrap().get(&memo_key).copied();
                let honest = known.unwrap_or_else(|| {
                    let h = self.unique_honest(atom, &eq, &breakers);
                    self.honest_memo.lock().unwrap().insert(memo_key, h);
                    h
                });
                let honest = honest;
                // a unique key over an expression of a field (`fold_name(code)`): its value's
                // granule is locked exclusively, so a race to the same value is decided by the
                // premise (refused), not by a unique-key conflict
                let honest = honest && !sels_of(atom).first().is_some_and(|s| self.expr_lock_key(s).is_some());
                Verdict::Guard { scope: Scope::Set { eq, by_constraint: honest }, breakers }
            }
            v => v,
        }
    }

    fn unique_honest(&self, atom: &Atom, eq: &[String], breakers: &BTreeSet<String>) -> bool {
        let sel = sels_of(atom).first().copied();
        let kind = match (sel, atom) {
            (Some(s), _) => s.kind.clone(),
            (None, Atom::Exists { kind, .. }) => kind.clone(),
            _ => return false,
        };
        // every breaker one of the kind's writes, and an insert (a breaker of another kind: not)
        let facts: Vec<&WriteFact> = self.of(&kind).into_iter().filter(|f| breakers.contains(&format!("{}@{}", f.deed, f.at))).collect();
        let found: BTreeSet<String> = facts.iter().map(|f| format!("{}@{}", f.deed, f.at)).collect();
        if found.len() != breakers.len() || !facts.iter().all(|f| matches!(f.what, WKind::Insert { .. })) {
            return false;
        }
        let Some(sel) = sel else { return true }; // a keyed absence: the key's own unique index
        // the unique keys that cover the selection (as `constraint_covers`), one with its domain kept
        let mut eq = eq.to_vec();
        eq.extend(expr_eq_keys(sel).into_iter().map(|(k, _)| k));
        let key: Vec<String> = kind_info(&sel.kind).map(|i| i.key.iter().map(|s| s.to_string()).collect()).unwrap_or_default();
        let mut sets: Vec<Vec<String>> = vec![key];
        sets.extend(self.uniques.get(&sel.kind).cloned().unwrap_or_default());
        sets.iter().any(|u| {
            let cols: Vec<&String> = u.iter().filter(|c| !c.starts_with("where ")).collect();
            !cols.is_empty() && cols.iter().all(|c| eq.contains(c)) && u.iter().filter_map(|c| c.strip_prefix("where ")).all(|w| inside_domain(sel, w))
        })
    }

    /// A verdict under the deed's accepted gaps: a question every premise of which accepts a gap is
    /// not guarded (`Accepted`); a gap of some kinds lets go only the writes of those kinds, and
    /// the question stays guarded against the rest.
    pub fn gapped(&self, deed: &str, a: &Asked, v: Verdict) -> Verdict {
        // a question the deed reads stale (`world.snapshot`: its decision, `snapshot of ..`, or a
        // value written from it, `value of K.f`) that no write of this index can change is
        // declared let go all the same: the checker asks every read decided on for a protection
        // or its declaration, and does not share each reason this index has for `Safe` (an insert
        // never unfinds a record found; a kind no deed of the catalog writes). Any other declared
        // gap of a safe question stays undeclared, as it was.
        let stale = |l: &str| l.starts_with(mithaq::SNAPSHOT) || l.starts_with("value of ");
        if v == Verdict::Safe && a.preconditions().flatten().any(stale) && !a.preconditions().flatten().any(optional_value_label) && self.gaps.get(deed).and_then(|g| anomaly_for(g, a)).is_some() {
            return Verdict::Accepted { breakers: BTreeSet::new() };
        }
        let Verdict::Guard { scope, breakers } = v else { return v };
        // (K3) an optional field's written value is never let go: IR 1.0 has no tolerated
        // optional copy (probe P5), so it is protected as any read value
        if a.preconditions().flatten().any(optional_value_label) {
            return Verdict::Guard { scope, breakers };
        }
        let Some((_, kinds)) = self.gaps.get(deed).and_then(|g| anomaly_for(g, a)) else { return Verdict::Guard { scope, breakers } };
        if kinds.is_empty() {
            return Verdict::Accepted { breakers };
        }
        // the writes of the gap's kinds, once and once per set of kinds, not per question asked
        let tkey = kinds.join(",");
        let known = self.gap_tags.lock().unwrap().get(&tkey).cloned();
        let tags = match known {
            Some(t) => t,
            None => {
                let t: std::sync::Arc<BTreeSet<String>> = std::sync::Arc::new(kinds.iter().flat_map(|k| self.writes.get(*k).into_iter().flatten()).map(|f| format!("{}@{}", f.deed, f.at)).collect());
                self.gap_tags.lock().unwrap().insert(tkey, t.clone());
                t
            }
        };
        let of_kinds = |b: &String| tags.contains(b);
        let (gone, kept): (BTreeSet<String>, BTreeSet<String>) = breakers.into_iter().partition(of_kinds);
        if kept.is_empty() {
            Verdict::Accepted { breakers: gone }
        } else {
            Verdict::Guard { scope, breakers: kept }
        }
    }

    fn constraint_covers(&self, sel: &SelRef, eq: &[String]) -> bool {
        if !self.followed_breakers(sel).is_empty() {
            return false;
        }
        let key: Vec<String> = kind_info(&sel.kind).map(|i| i.key.iter().map(|s| s.to_string()).collect()).unwrap_or_default();
        let pf = pred_fields(sel);
        let mut sets: Vec<Vec<String>> = vec![key];
        sets.extend(self.uniques.get(&sel.kind).cloned().unwrap_or_default());
        let mut present = present_eq_fields(sel);
        // a unique key over an expression covers a selection comparing that same call
        let ex = expr_eq_keys(sel);
        let mut eq = eq.to_vec();
        eq.extend(ex.iter().map(|(k, _)| k.clone()));
        present.extend(ex.iter().filter(|(_, p)| *p).map(|(k, _)| k.clone()));
        sets.iter().any(|u| {
            let cols: Vec<&String> = u.iter().filter(|c| !c.starts_with("where ")).collect();
            let cond_ok = u.iter().filter(|c| c.starts_with("where ")).all(|w| pf.iter().any(|c| w.contains(c.as_str())));
            // a nullable key is at most one record per key only for values present
            let one = !self.is_nullable(&sel.kind, u) || cols.iter().all(|c| present.contains(c));
            !cols.is_empty() && cols.iter().all(|c| eq.contains(c)) && cond_ok && one
        })
    }

    /// A selection pinned by no field but by a call a unique key of its kind is over
    /// (`fold_name(code) == fold_name($code)`, `expr_eq_keys`): its lock key is that call's value,
    /// which every writer that can change it computes for the record it writes (`writer_locks`).
    pub fn expr_lock_key(&self, sel: &SelRef) -> Option<String> {
        let us = self.uniques.get(&sel.base().kind)?;
        expr_eq_keys(sel).into_iter().map(|(k, _)| k).find(|k| us.iter().any(|u| matches!(u.as_slice(), [c] if c == k)))
    }

    /// Is this unique key of `kind` one the offer names nullable (a conflict target, at most one
    /// record per key only where every column holds a value)?
    pub fn is_nullable(&self, kind: &str, key: &[String]) -> bool {
        self.nullable.get(kind).is_some_and(|ks| ks.iter().any(|k| k.as_slice() == key))
    }

    /// The nullable unique keys a selection is pinned on by equality: each key, and whether every
    /// column of it is compared with a value that cannot be absent (then "at most one record" holds
    /// for it; else only the conflict target does).
    pub fn nullable_reliance(&self, sel: &SelRef) -> Vec<(Vec<String>, bool)> {
        let eq = eq_fields(sel);
        let present = present_eq_fields(sel);
        self.nullable.get(&sel.kind).into_iter().flatten().filter(|u| u.iter().all(|c| eq.contains(c))).map(|u| (u.clone(), u.iter().all(|c| present.contains(c)))).collect()
    }
}

pub fn verdict_tag(v: &Verdict) -> String {
    let who = |b: &BTreeSet<String>| {
        let mut deeds: Vec<String> = b.iter().map(|x| x.split('@').next().unwrap_or("").to_string()).collect();
        deeds.dedup();
        deeds.join(",")
    };
    match v {
        Verdict::Input => "input".into(),
        Verdict::Safe => "safe".into(),
        Verdict::Difference { writers } => format!("kept by the difference way (vs {})", who(writers)),
        Verdict::Accepted { breakers } => format!("accepted gap (lets go {})", who(breakers)),
        Verdict::Guard { scope: Scope::Row, breakers } => format!("re-check (vs {})", who(breakers)),
        Verdict::Guard { scope: Scope::Set { by_constraint: true, .. }, breakers } => format!("uniqueness (vs {})", who(breakers)),
        Verdict::Guard { scope: Scope::Set { eq, .. }, breakers } => format!("exclusion on {} (vs {})", if eq.is_empty() { "the kind".into() } else { eq.join("+") }, who(breakers)),
        Verdict::Guard { scope: Scope::Opaque, breakers } => format!("hold inputs (vs {})", who(breakers)),
    }
}

/// The atom tests only the selection's own record (at `depth`) against known values: no other
/// record read (a key field of a record read by a known key is that key's value).
pub fn world_free(a: &Atom, depth: u32) -> bool {
    fn own(e: &Expr, depth: u32) -> bool {
        match e {
            Expr::Lit(_) | Expr::Input(_) => true,
            Expr::Field { src: Src::Elem { depth: d, .. }, .. } => *d == depth,
            Expr::Field { src: Src::Rec { key, .. }, field, .. } => key.iter().any(|(c, k)| c == field && k.val().is_some()),
            Expr::Bin { l, r, .. } => own(l, depth) && own(r, depth),
            Expr::Call { args, .. } => args.iter().all(|x| own(x, depth)),
            Expr::If { test, then, els } => world_free(test, depth) && own(then, depth) && own(els, depth),
            _ => false,
        }
    }
    match a {
        Atom::Exists { .. } | Atom::NonEmpty(_) => false,
        a => a.exprs().iter().all(|e| own(e, depth)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sel() -> SelRef {
        SelRef { kind: "Payment".into(), depth: 1, site: "s".into(), pred: vec![vec![]], order: vec![], limit: None, within: None, lock_by: vec![] }
    }

    fn count() -> Expr {
        Expr::Agg { sel: Box::new(sel()), op: AggOp::Count, field: None, val: None }
    }

    #[test]
    fn a_count_turns_one_way() {
        let cap = Expr::Input("cap".into());
        let lt = Atom::Cmp { l: count(), op: CmpOp::Lt, r: cap.clone() };
        // `count < cap` held: only a rise can make it false; answered false: only a fall
        assert_eq!(count_dir(&lt, 0, &sel()), Some((true, false)));
        assert_eq!(count_dir(&lt, 1, &sel()), Some((false, true)));
        // the count on the right: `cap > count` is `count < cap`
        let gt = Atom::Cmp { l: cap.clone(), op: CmpOp::Gt, r: count() };
        assert_eq!(count_dir(&gt, 0, &sel()), Some((true, false)));
        // equality: either way
        let eq = Atom::Cmp { l: count(), op: CmpOp::Eq, r: cap };
        assert_eq!(count_dir(&eq, 0, &sel()), Some((true, true)));
        // a limited selection's count is not monotone in its records: no direction
        let mut lim = sel();
        lim.limit = Some(Expr::Lit(Value::Int(3)));
        let l = Atom::Cmp { l: Expr::Agg { sel: Box::new(lim.clone()), op: AggOp::Count, field: None, val: None }, op: CmpOp::Lt, r: Expr::Lit(Value::Int(2)) };
        assert_eq!(count_dir(&l, 0, &lim), None);
    }
}
#[cfg(test)]
mod tests_2 {
    use super::*;

    fn by(v: Expr) -> SelRef {
        let f = Expr::Field { src: Src::Elem { kind: "U".into(), depth: 1 }, field: "ext".into(), val: None };
        SelRef { kind: "U".into(), depth: 1, site: "s".into(), pred: vec![vec![Lit { atom: Atom::Cmp { l: f, op: CmpOp::Eq, r: v }, answer: 0 }]], order: vec![], limit: None, within: None, lock_by: vec![] }
    }

    // a nullable unique key: a conflict target always, at most one record per key only for a value
    // that cannot be absent
    #[test]
    fn a_nullable_key_is_one_per_key_only_for_a_value_present() {
        let mut ix = Index::default();
        ix.uniques.insert("U".into(), vec![vec!["ext".into()]]);
        let present = by(Expr::Input("subject".into()));
        let absent = by(Expr::Input("subject?".into()));
        let null = by(Expr::Lit(Value::Null));
        // a key the offer does not name nullable: one per key for any value
        for s in [&present, &absent, &null] {
            assert!(ix.constraint_covers(s, &eq_fields(s)));
        }
        ix.nullable.insert("U".into(), vec![vec!["ext".into()]]);
        assert!(ix.constraint_covers(&present, &eq_fields(&present)));
        assert!(!ix.constraint_covers(&absent, &eq_fields(&absent)));
        assert!(!ix.constraint_covers(&null, &eq_fields(&null)));
        assert_eq!(ix.nullable_reliance(&present), vec![(vec!["ext".to_string()], true)]);
        assert_eq!(ix.nullable_reliance(&absent), vec![(vec!["ext".to_string()], false)]);
        // the conflict target stays: an insert-or-nothing names it
        assert_eq!(ix.unique_key("U"), Some(vec!["ext".to_string()]));
    }
}

#[cfg(test)]
mod tests_3 {
    use super::*;

    fn by(l: Expr, r: Expr) -> SelRef {
        SelRef { kind: "C".into(), depth: 1, site: "s".into(), pred: vec![vec![Lit { atom: Atom::Cmp { l, op: CmpOp::Eq, r }, answer: 0 }]], order: vec![], limit: None, within: None, lock_by: vec![] }
    }
    fn field(f: &str) -> Expr {
        Expr::Field { src: Src::Elem { kind: "C".into(), depth: 1 }, field: f.into(), val: None }
    }
    fn call(name: &str, args: Vec<Expr>) -> Expr {
        Expr::Call { name: name.into(), args, val: None, f: None }
    }

    // a unique key over an expression covers a selection comparing the same call of the same fields
    // with an outside value, and nothing else
    #[test]
    fn an_expression_key_covers_only_the_same_call() {
        let mut ix = Index::default();
        ix.uniques.insert("C".into(), vec![vec!["fold_name(code)".into()]]);
        let given = call("fold_name", vec![Expr::Input("code".into())]);
        let same = by(call("fold_name", vec![field("code")]), given.clone());
        let flipped = by(given.clone(), call("fold_name", vec![field("code")]));
        let other_fn = by(call("lower", vec![field("code")]), given.clone());
        let other_col = by(call("fold_name", vec![field("name")]), given.clone());
        let bare = by(field("code"), given.clone());
        let inside = by(call("fold_name", vec![field("code")]), call("fold_name", vec![field("name")]));
        assert_eq!(expr_eq_keys(&same), vec![("fold_name(code)".to_string(), false)]);
        assert!(ix.constraint_covers(&same, &eq_fields(&same)));
        assert!(ix.constraint_covers(&flipped, &eq_fields(&flipped)));
        for s in [&other_fn, &other_col, &bare, &inside] {
            assert!(!ix.constraint_covers(s, &eq_fields(s)), "{s:?}");
        }
        // the rule: a nullable expression key needs a value that cannot be absent
        ix.nullable.insert("C".into(), vec![vec!["fold_name(code)".into()]]);
        assert!(!ix.constraint_covers(&same, &eq_fields(&same)));
        let lit = by(call("fold_name", vec![field("code")]), Expr::Input("folded".into()));
        assert!(ix.constraint_covers(&lit, &eq_fields(&lit)));
        // never a conflict target: the kind's own key stays
        assert_eq!(ix.unique_key("C"), None.or(mithaq::inspect::kind_info("C").map(|i| i.key.iter().map(|c| c.to_string()).collect())));
    }
}
