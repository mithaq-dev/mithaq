use super::*;

/// One record of a selection as read, for a fold: its stored values (an instant, a date or a
/// duration in microseconds; a key, a text or an enum as text; nothing as `Value::Null`).
pub struct Record<K> {
    vals: RecVals,
    _p: PhantomData<fn() -> K>,
}

thread_local! {
    /// The fields a fold's function reads, while it runs.
    static FOLD_READS: std::cell::RefCell<Option<std::collections::BTreeSet<String>>> = const { std::cell::RefCell::new(None) };
}

/// Per fold site (where `fold` is called), the fields its function reads, learnt while tracing (the
/// dry run on a record holding nothing), every path's together. The export writes them as the
/// fold's `fields`; at request time the function is handed its record's key and these fields only
/// (`fold_view`), so a field it did not declare reads as nothing: the duty is kept by the runtime,
/// not assumed.
fn declare_fold_fields(site: &str, read: &[String]) {
    crate::registry::active_registry().declare_fold_fields(site, read);
}

/// The fields declared at a fold site (`None`: never traced in this process).
pub fn declared_fold_fields(site: &str) -> Option<std::collections::BTreeSet<String>> {
    crate::registry::active_registry().declared_fold_fields(site)
}

/// Every fold site traced in this process with its declared fields (the start-up
/// report's row).
pub fn fold_sites() -> Vec<(String, Vec<String>)> {
    crate::registry::active_registry().fold_sites()
}

/// The record a fold's function is handed: the key's fields and the declared fields
/// only (Lean's `Meaning.foldView`); with nothing declared (a fold this process never traced),
/// the whole record.
pub fn fold_view<K: Kind>(vals: &RecVals, declared: Option<&std::collections::BTreeSet<String>>) -> Record<K> {
    let Some(d) = declared else { return Record { vals: vals.clone(), _p: PhantomData } };
    let kept: HashMap<String, Value> = vals.iter().filter(|(f, _)| d.contains(f.as_str()) || K::INFO.key.contains(&f.as_str())).map(|(f, v)| (f.clone(), v.clone())).collect();
    Record { vals: Rc::new(kept), _p: PhantomData }
}

/// Run a fold's function, and the fields of a record it read.
fn reading<R>(f: impl FnOnce() -> R) -> (R, Vec<String>) {
    let old = FOLD_READS.with(|r| r.replace(Some(Default::default())));
    let out = f();
    let read = FOLD_READS.with(|r| std::mem::replace(&mut *r.borrow_mut(), old)).unwrap_or_default();
    (out, read.into_iter().collect())
}

/// A stored field type's plain Rust representation inside a `.fold(..)` closure.
///
/// Non-optional fields return their plain value directly (defaulting to `""` / `0` / `false`
/// during `Mode::Trace`'s dry run on an empty record); `Option<T>` fields return `Option<...>`.
pub trait FoldPlain {
    type Plain<'a>
    where
        Self: 'a;
    fn fold_get(v: &Value) -> Self::Plain<'_>;
}

impl FoldPlain for Int {
    type Plain<'a> = i64;
    fn fold_get(v: &Value) -> i64 { v.as_int().unwrap_or(0) }
}
impl FoldPlain for Instant {
    type Plain<'a> = i64;
    fn fold_get(v: &Value) -> i64 { v.as_int().unwrap_or(0) }
}
impl FoldPlain for Date {
    type Plain<'a> = i64;
    fn fold_get(v: &Value) -> i64 { v.as_int().unwrap_or(0) }
}
impl FoldPlain for Duration {
    type Plain<'a> = i64;
    fn fold_get(v: &Value) -> i64 { v.as_int().unwrap_or(0) }
}
impl FoldPlain for Text {
    type Plain<'a> = &'a str;
    fn fold_get(v: &Value) -> &str {
        match v {
            Value::Text(t) => t.as_str(),
            _ => "",
        }
    }
}
impl<K: 'static, P: 'static> FoldPlain for Key<K, P> {
    type Plain<'a> = &'a str;
    fn fold_get(v: &Value) -> &str {
        match v {
            Value::Text(t) => t.as_str(),
            _ => "",
        }
    }
}
impl FoldPlain for Few<bool> {
    type Plain<'a> = bool;
    fn fold_get(v: &Value) -> bool { v.as_bool().unwrap_or(false) }
}
impl<E: Finite> FoldPlain for Few<E> {
    type Plain<'a> = E;
    fn fold_get(v: &Value) -> E {
        let s = match v {
            Value::Text(t) => t.as_str(),
            _ => "",
        };
        E::VARIANTS.iter().find(|(_, n)| *n == s).map(|(e, _)| *e).unwrap_or(E::VARIANTS[0].0)
    }
}
impl FoldPlain for Raw {
    type Plain<'a> = &'a Value;
    fn fold_get(v: &Value) -> &Value { v }
}
impl<T: FoldPlain + FieldValue> FoldPlain for Few<Option<T>> {
    type Plain<'a> = Option<T::Plain<'a>>
    where
        Self: 'a;
    fn fold_get(v: &Value) -> Option<T::Plain<'_>> {
        match v {
            Value::Null => None,
            _ => Some(T::fold_get(v)),
        }
    }
}

impl<K: Kind> Record<K> {
    /// Typed field accessor for `.fold(..)` closures: returns the field's plain Rust value matching
    /// its declared [`Field<K, T>`] type (e.g. `&str` for `Key`/`Text`, `i64` for `Int`/`Instant`,
    /// `Option<&str>` for `Option<Key<_>>`).
    ///
    /// ```rust,ignore
    /// # use mithaq::prelude::*;
    /// # pub struct Records; impl mithaq::Arena for Records { const NAME: &'static str = "Records"; }
    /// # #[kind(arena = Records, ids = caller_supplied)]
    /// # pub struct Grant { #[key] pub id: Key<Grant>, pub seconds: Int }
    /// # #[derive(Default)]
    /// # struct Rows { grants: Vec<(String, i64)> }
    /// # fn collect(grants: &Sel<Grant>) -> Folded<Rows> {
    /// grants.fold(Rows::default(), |mut r, g| {
    /// r.grants.push((g.get(Grant::id).to_string(), g.get(Grant::seconds)));
    /// r
    /// })
    /// # }
    /// # fn main() {}
    /// ```
    pub fn get<T: Stored>(&self, f: Field<K, T>) -> <T::Held as FoldPlain>::Plain<'_>
    where
        T::Held: FoldPlain,
    {
        <T::Held as FoldPlain>::fold_get(self.value(f))
    }

    /// Reads a Mithaq 0.2 `#[kind]` field's plain Rust value inside a `.fold(..)` closure,
    /// recording the field dependency while tracing and returning `T::Owned::default()` during
    /// trace dry runs.
    pub fn field<T: crate::stored::Stored>(&self, f: crate::schema::Field<K, T>) -> T::Owned
    where
        T::Owned: Default,
    {
        self.field_opt(f).unwrap_or_default()
    }

    /// Reads a Mithaq 0.2 `#[kind]` field's plain Rust value inside a `.fold(..)` closure,
    /// returning `None` if null or during `Mode::Trace`'s dry run (while recording the field read).
    pub fn field_opt<T: crate::stored::Stored>(&self, f: crate::schema::Field<K, T>) -> Option<T::Owned> {
        FOLD_READS.with(|r| {
            if let Some(s) = r.borrow_mut().as_mut() {
                s.insert(f.name.to_string());
            }
        });
        T::from_value(self.vals.get(f.name).unwrap_or(&Value::Null))
    }

    /// Reads the value of field `f` from the folded record.
    pub fn value<T>(&self, f: Field<K, T>) -> &Value {
        FOLD_READS.with(|r| {
            if let Some(s) = r.borrow_mut().as_mut() {
                s.insert(f.name.to_string());
            }
        });
        self.vals.get(f.name).unwrap_or(&Value::Null)
    }
    /// A number, an instant, a date or a duration; none when it holds nothing.
    pub fn int<T>(&self, f: Field<K, T>) -> Option<i64> {
        self.value(f).as_int()
    }
    /// A text, a key or an enum's stored name; none when it holds nothing.
    pub fn text<T>(&self, f: Field<K, T>) -> Option<&str> {
        match self.value(f) {
            Value::Text(t) => Some(t),
            _ => None,
        }
    }
    /// Reads the optional boolean flag `f` from the folded record.
    pub fn flag<T>(&self, f: Field<K, T>) -> Option<bool> {
        self.value(f).as_bool()
    }
}

/// The keys of a selection's records as one value: each the list of the key's fields, in order.
pub(super) fn keys_value(info: &KindInfo, rows: &[RecVals]) -> Value {
    Value::List(rows.iter().map(|r| Value::List(info.key.iter().map(|f| r.get(*f).cloned().unwrap_or(Value::Null)).collect())).collect())
}

/// The records of a selection as one value: each record the list of the kind's fields, in order.
pub(super) fn rows_value(info: &KindInfo, rows: &[RecVals]) -> Value {
    Value::List(rows.iter().map(|r| Value::List(info.fields.iter().map(|(f, _)| r.get(*f).cloned().unwrap_or(Value::Null)).collect())).collect())
}

/// A fold in progress over one or more selections (`Sel::fold`). While tracing it holds only
/// which selections it reads; at request time, the accumulated value.
pub struct Folded<A> {
    pub(super) parts: Vec<Expr>,
    /// While tracing: which parts fold a selection read `as_written`.
    pub(super) written: Vec<bool>,
    /// At request time: each part's records as read and as folded (`trace::take_fold_rows`).
    pub(super) rows: Vec<(Value, Value)>,
    pub(super) acc: Option<A>,
    /// While tracing: the function run once on a record holding nothing, to learn which
    /// fields it reads (the checker holds those, not every field).
    pub(super) dry: Option<A>,
}

impl<A> Folded<A> {
    /// Fold the records of another selection in (another kind of the same ledger, or a second
    /// selection of a union).
    #[track_caller]
    pub fn fold<K: Kind>(mut self, sel: &Sel<K>, f: impl Fn(A, &Record<K>) -> A) -> Folded<A> {
        sel.uses_rows();
        // (3) this fold's site, and the fields its function declared while tracing
        let site = Location::caller().to_string();
        let declared = declared_fold_fields(&site);
        let view = |r: &RecVals| fold_view::<K>(r, declared.as_ref());
        let (acc, dry) = (self.acc.take(), self.dry.take());
        // the fields the function reads: of the records (at request time), of a record holding nothing
        // (while tracing)
        if cc::concrete() {
            // the function over the records; no question it asks picks a path
            self.acc = cc::quietly(|| match (acc, &sel.rows) {
                (Some(a), Some(rows)) => Some(rows.iter().fold(a, |a, r| f(a, &view(r)))),
                _ => None,
            });
            return self;
        }
        let read = match mode() {
            Mode::Real | Mode::Concrete => {
                if let Some(rows) = &sel.rows {
                    self.rows.push((rows_value(K::INFO, sel.read.as_ref().unwrap_or(rows)), rows_value(K::INFO, rows)));
                }
                let (a, read) = reading(|| match (acc, &sel.rows) {
                    (Some(a), Some(rows)) => Some(rows.iter().fold(a, |a, r| f(a, &view(r)))),
                    _ => None,
                });
                self.acc = a;
                read
            }
            Mode::Trace => {
                let (d, read) = reading(|| dry.map(|a| f(a, &Record { vals: Rc::new(HashMap::new()), _p: PhantomData })));
                self.dry = d;
                declare_fold_fields(&site, &read);
                read
            }
        };
        let mut part = sel.agg(AggOp::Records, None);
        if let Expr::Agg { field, .. } = &mut part {
            *field = Some(read.join(","));
        }
        self.parts.push(part);
        self.written.push(sel.written);
        self
    }

    /// Chains another Mithaq 0.2 selection (`Sel`, `OwnedSel`, `Group`, or `Whole`) into this fold.
    #[track_caller]
    pub fn and_fold<K: Kind>(self, sel: impl crate::handles::AsSel<K>, f: impl Fn(A, &Record<K>) -> A) -> Folded<A> {
        sel.with_raw_sel(|raw| self.fold(raw, f))
    }

    /// Finishes this fold as a typed Mithaq 0.2 [`Val<T>`](crate::Val).
    pub fn into_val<T: crate::stored::Stored<Owned = T> + 'static>(
        self,
        name: &str,
        args: &[Expr],
        f: impl FnOnce(A, &[Value]) -> T,
    ) -> crate::val::Val<T> {
        if cc::concrete() {
            let vals: Vec<Value> = args.iter().map(cc::lit_of).collect();
            let v = cc::quietly(|| T::to_value(&f(self.acc.expect("a fold's value at request time"), &vals)));
            cc::named(name, &v);
            return crate::val::Val::from_expr(Expr::Lit(v));
        }
        let vals: Option<Vec<Value>> = args.iter().map(|a| a.val()).collect();
        let val = match (self.acc, vals) {
            (Some(a), Some(v)) => Some(T::to_value(&f(a, &v))),
            _ => None,
        };
        crate::trace::note_fold(name, &self.written);
        log_fold_rows(name, &self.rows, args, val.as_ref());
        let mut all = self.parts;
        all.extend(args.iter().cloned());
        crate::val::Val::from_expr(Expr::Call { name: name.into(), args: all, val, f: None })
    }

    /// Finishes this fold as a computed Mithaq 0.2 [`List<I>`](crate::List) ready for
    /// [`Group::replace_with`](crate::Group::replace_with) or [`World::insert_each`](crate::World::insert_each).
    pub fn into_list<I: crate::sym::Item>(
        self,
        name: &str,
        args: &[Expr],
        f: impl FnOnce(A, &[Value]) -> Vec<I>,
    ) -> crate::sym::List<I> {
        let encode = |items: Vec<I>| -> Vec<Value> {
            items
                .into_iter()
                .map(|item| {
                    let mut row = Vec::new();
                    item.flatten(&mut row);
                    Value::List(row)
                })
                .collect()
        };
        if cc::concrete() {
            let vals: Vec<Value> = args.iter().map(cc::lit_of).collect();
            let items = cc::quietly(|| encode(f(self.acc.expect("a fold's value at request time"), &vals)));
            let v = Value::List(items);
            cc::named(name, &v);
            return crate::sym::List::from_computed(name, Expr::Lit(v));
        }
        let vals: Option<Vec<Value>> = args.iter().map(|a| a.val()).collect();
        crate::trace::note_fold(name, &self.written);
        let mut all = self.parts;
        all.extend(args.iter().cloned());
        match (self.acc, vals) {
            (Some(a), Some(v)) if mode() == Mode::Real => {
                let items = encode(f(a, &v));
                let list_val = Value::List(items);
                log_fold_rows(name, &self.rows, args, Some(&list_val));
                let expr = Expr::Call { name: name.into(), args: all, val: Some(list_val), f: None };
                crate::sym::List::from_computed(name, expr)
            }
            _ => {
                let expr = Expr::Call { name: name.into(), args: all, val: None, f: None };
                crate::sym::List::from_computed(name, expr)
            }
        }
    }

    /// The fold's value, named: `f` maps the accumulated value and the values of `args` (request
    /// values, other reads) to it. A named stand-in while tracing, over the selections and `args`.
    pub fn value<T: FieldValue>(self, name: &str, args: &[Expr], f: impl FnOnce(A, &[Value]) -> Value) -> T {
        if cc::concrete() {
            let vals: Vec<Value> = args.iter().map(cc::lit_of).collect();
            let v = cc::quietly(|| f(self.acc.expect("a fold's value at request time"), &vals));
            cc::named(name, &v);
            return T::read(Expr::Lit(v));
        }
        let vals: Option<Vec<Value>> = args.iter().map(|a| a.val()).collect();
        let val = match (self.acc, vals) {
            (Some(a), Some(v)) => Some(f(a, &v)),
            _ => None,
        };
        crate::trace::note_fold(name, &self.written);
        log_fold_rows(name, &self.rows, args, val.as_ref());
        let mut all = self.parts;
        all.extend(args.iter().cloned());
        T::read(Expr::Call { name: name.into(), args: all, val, f: None })
    }

    /// The fold's value as a computed list (zero to many items: the calendar's periods).
    pub fn list<T: Item>(self, name: &str, args: &[Expr], f: impl FnOnce(A, &[Value]) -> Vec<Value>) -> List<T> {
        if cc::concrete() {
            let vals: Vec<Value> = args.iter().map(cc::lit_of).collect();
            let items = cc::quietly(|| f(self.acc.expect("a fold's value at request time"), &vals));
            let v = Value::List(items.clone());
            cc::named(name, &v);
            return List { expr: Expr::Lit(v), items: items.iter().map(T::from_value).collect() };
        }
        let vals: Option<Vec<Value>> = args.iter().map(|a| a.val()).collect();
        crate::trace::note_fold(name, &self.written);
        let mut all = self.parts;
        all.extend(args.iter().cloned());
        match (self.acc, vals) {
            (Some(a), Some(v)) if mode() == Mode::Real => {
                let items = f(a, &v);
                log_fold_rows(name, &self.rows, args, Some(&Value::List(items.clone())));
                // the list keeps where it came from (the records folded), with its value
                let expr = Expr::Call { name: name.into(), args: all, val: Some(Value::List(items.clone())), f: None };
                List { expr, items: items.iter().map(T::from_value).collect() }
            }
            _ => List { expr: Expr::Call { name: name.into(), args: all, val: None, f: None }, items: vec![T::stand_in(name)] },
        }
    }
}

/// A fold run at request time, logged for differentials (`trace::take_fold_rows`).
fn log_fold_rows(name: &str, rows: &[(Value, Value)], args: &[Expr], value: Option<&Value>) {
    let vals: Option<Vec<Value>> = args.iter().map(|a| a.val()).collect();
    if let (Mode::Real, false, Some(value), Some(args)) = (mode(), rows.is_empty(), value, vals) {
        let (read, folded) = rows.iter().cloned().unzip();
        crate::trace::FOLD_ROWS.with(|r| r.borrow_mut().push(crate::trace::FoldRun { name: name.to_string(), read, folded, args, value: value.clone() }));
    }
}

/// The values a write gives a field: known at request time (`Old` is the value it held).
fn written(e: &Expr, old: Option<&Value>) -> Value {
    let e = e.map(&|x| match (x, old) {
        (Expr::Old, Some(v)) => Some(Expr::Lit(v.clone())),
        _ => None,
    });
    e.val().unwrap_or_else(|| panic!("fault: a write's value is unknown at request time ({e:?})"))
}

/// The records a test over their own values accepts, where every literal of the test
/// can be evaluated on a record, and orders only numbers (a text's order is the keeper's
/// collation, not Rust's): else `None`, and the keeper reads the selection.
pub(super) fn narrowed(test: &SelRef, rows: &[RecVals]) -> Option<Vec<RecVals>> {
    for l in test.all_lits() {
        if matches!(l.atom, Atom::Exists { .. } | Atom::NonEmpty(_)) || !sel_ready(&l.atom, test.depth) {
            return None;
        }
    }
    let mut kept = Vec::new();
    for r in rows {
        let put = |e: &Expr| match e {
            Expr::Field { src: Src::Elem { depth, .. }, field, .. } if *depth == test.depth => Some(Expr::Lit(r.get(field).cloned().unwrap_or(Value::Null))),
            _ => None,
        };
        let mut any = false;
        for alt in &test.pred {
            let mut all = true;
            for l in alt {
                let a = l.atom.map(&put);
                if let Atom::Cmp { l: x, op, r: y } = &a {
                    if !matches!(op, CmpOp::Eq | CmpOp::Ne) && !matches!((x.val(), y.val()), (Some(Value::Int(_) | Value::Null), Some(Value::Int(_) | Value::Null))) {
                        return None;
                    }
                }
                match a.eval() {
                    Some(ans) => all &= ans == l.answer,
                    None => return None,
                }
            }
            any |= all;
        }
        if any {
            kept.push(r.clone());
        }
    }
    Some(kept)
}

/// The selection accepts this record (its predicate over the record's values).
fn accepts(sel: &SelRef, vals: &HashMap<String, Value>) -> bool {
    let put = |e: &Expr| match e {
        Expr::Field { src: Src::Elem { depth, .. }, field, .. } if *depth == sel.depth => Some(Expr::Lit(vals.get(field).cloned().unwrap_or(Value::Null))),
        _ => None,
    };
    sel.pred.iter().any(|alt| {
        alt.iter().all(|l| match l.atom.map(&put).eval() {
            Some(a) => a == l.answer,
            None => panic!("fault: a selection read as written has a test that cannot be evaluated on a written record ({:?})", l.atom),
        })
    })
}

/// The fields of the selection's record its predicate tests.
fn tested(sel: &SelRef) -> Vec<String> {
    let mut out = Vec::new();
    for l in sel.pred.iter().flatten() {
        let mut leaves = Vec::new();
        for e in l.atom.exprs() {
            e.leaves(&mut leaves);
        }
        for x in leaves {
            if let Expr::Field { src: Src::Elem { depth, .. }, field, .. } = x {
                if *depth == sel.depth {
                    out.push(field.clone());
                }
            }
        }
    }
    out
}

/// The records of `sel` after `writes` (this request's, so far) of its kind.
pub(super) fn overlay<K: Kind>(sel: &SelRef, mut rows: Vec<RecVals>, writes: &[W]) -> Vec<RecVals> {
    assert!(sel.limit.is_none() && sel.within.is_none(), "fault: a limited selection cannot be read as written");
    let info = K::INFO;
    let key_of = |v: &HashMap<String, Value>| info.key.iter().map(|c| v.get(*c).cloned().unwrap_or(Value::Null)).collect::<Vec<_>>();
    let key_vals = |key: &[(String, Expr)]| info.key.iter().map(|c| key.iter().find(|(f, _)| f == c).map(|(_, e)| written(e, None)).unwrap_or(Value::Null)).collect::<Vec<_>>();
    for w in writes.iter().filter(|w| w.write.kind() == info.name && !matches!(w.step, Step::Outbox { .. })) {
        match &w.write {
            Write::Insert { fields, on, .. } => {
                let vals: HashMap<String, Value> = fields.iter().map(|(f, e)| (f.clone(), written(e, None))).collect();
                if rows.iter().any(|r| key_of(r) == key_of(&vals) || !on.is_empty() && on.iter().all(|f| r.get(f) == vals.get(f))) {
                    continue; // an insert over a present key is refused, or the same (`insert_or_same`)
                }
                if accepts(sel, &vals) {
                    rows.push(Rc::new(vals));
                }
            }
            Write::Set { key, sets, if_absent, .. } => {
                let k = key_vals(key);
                match rows.iter().position(|r| key_of(r) == k) {
                    Some(i) => {
                        let mut vals: HashMap<String, Value> = (*rows[i]).clone();
                        for (f, e) in sets {
                            let v = written(e, vals.get(f));
                            vals.insert(f.clone(), v);
                        }
                        if accepts(sel, &vals) { rows[i] = Rc::new(vals) } else { rows.remove(i); }
                    }
                    None => match if_absent {
                        Some(fields) => {
                            let base: HashMap<String, Value> = fields.iter().map(|(f, e)| (f.clone(), written(e, None))).collect();
                            if accepts(sel, &base) {
                                rows.push(Rc::new(base));
                            }
                        }
                        // a record outside the selection stays outside unless the set changes a
                        // field the predicate tests, whose other values are not known here
                        None => assert!(
                            !sets.iter().any(|(f, _)| tested(sel).contains(f)),
                            "fault: a set of {}.{} may bring a record into a selection read as written",
                            info.name,
                            sets.iter().map(|(f, _)| f.as_str()).collect::<Vec<_>>().join(",")
                        ),
                    },
                }
            }
            Write::Delete { key, .. } => {
                let k = key_vals(key);
                rows.retain(|r| key_of(r) != k);
            }
            Write::DeleteWhere { sel: d } => rows.retain(|r| !accepts(d, &**r)),
            Write::Message { .. } => {}
            other => panic!("fault: a {} cannot be read as written", other.op()),
        }
    }
    rows
}

