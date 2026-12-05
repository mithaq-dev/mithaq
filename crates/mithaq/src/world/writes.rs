use super::*;
// ---------------------------------------------------------------- writes

/// One or more writes, ready for `world.write(..)`.
pub struct Spec {
    pub ws: Vec<Write>,
}

#[allow(missing_docs)]
pub fn insert<K: Kind>(rec: K, same: bool) -> Spec {
    register(K::INFO);
    Spec { ws: vec![Write::Insert { kind: K::INFO.name.into(), fields: rec.values(), same, on: vec![] }] }
}

/// Insert `rec`, or change nothing where a record already holds its values of the kind's unique
/// key, whatever its other fields. The unique key is the store's: its offer declares it.
pub fn insert_or_nothing<K: Kind>(rec: K) -> Spec {
    register(K::INFO);
    Spec { ws: vec![Write::Insert { kind: K::INFO.name.into(), fields: rec.values(), same: true, on: vec![UNIQUE_KEY.into()] }] }
}

/// A capped count split into parts, with the store picking a part with room.
///
/// `Pool::take(&[Shard::parent_id.eq(parent.id())], Shard::used, Shard::share, taken, &[(Use::shard, Shard::shard)], MyRejection::Exhausted)`
/// (the rejection code is a value of the deed's [`Rejection`] type, never text).
/// `Pool::give_back` is a `set_with` of `used` (minus one) on the part the taken record carries
/// (the deed deletes the taken record beside it); `Pool::set_total_cap` upserts every part's
/// share, with the shares summing to the pool's `total_cap`.
pub struct Pool;

impl Pool {
    /// Takes one unit from a sharded pool part matching `among`, returning a write spec or rejecting with `refuses`.
    pub fn take<K: Kind, T: Kind, B, C, R: Rejection>(among: &[FieldEq<K>], used: Field<K, Int>, share: Field<K, Int>, taken: T, part: &[(Field<T, B>, Field<K, C>)], refuses: R) -> Take<K, T, R> {
        register(K::INFO);
        register(T::INFO);
        let parts: Vec<(String, String)> = part.iter().map(|(t, k)| (t.name.to_string(), k.name.to_string())).collect();
        let fields = taken.values().into_iter().filter(|(f, _)| !parts.iter().any(|(t, _)| t == f)).collect();
        Take(Spec {
            ws: vec![Write::Take {
                kind: K::INFO.name.into(),
                among: among.iter().map(|eq| (eq.name.to_string(), eq.expr.clone())).collect(),
                used: used.name.into(),
                share: share.name.into(),
                refuses: refuses.code().into(),
                taken: T::INFO.name.into(),
                fields,
                part: parts,
            }],
        }, PhantomData)
    }

    /// One use given back to the part `part` names (the part the taken record carries):
    /// its `used` lowered by one where the write commits. Lowering `used` keeps `used <= share`.
    pub fn give_back<K: Kind>(part: impl IntoKey<K>, used: Field<K, Int>) -> SetSpec<K> {
        set_on::<K>(part).set_with(used, |n| n - Int::lit(1))
    }

    /// The pool's bound: `total_cap` split over the `parts` parts in one landing, part `i`'s
    /// share `total_cap / parts`, one more for the first `total_cap % parts` (the shares sum to
    /// `total_cap`). `part(i, share)` is part `i`'s record where it is absent (its `used` 0); a part
    /// present keeps its `used` and takes the new share. A share under its part's `used` is the
    /// pool's guarantee's to refuse at the landing.
    pub fn set_total_cap<K: Kind>(total_cap: &Int, parts: i64, share: Field<K, Int>, part: impl Fn(i64, Int) -> K) -> Vec<SetSpec<K>> {
        let q = total_cap.clone() / Int::lit(parts);
        let rest = total_cap.clone() - q.clone() * Int::lit(parts);
        (0..parts)
            .map(|i| {
                let s: Int = Int::lit(i).is_lt(rest.clone()).select(q.clone() + Int::lit(1), q.clone());
                set_or_insert(part(i, s.clone())).set(share, s)
            })
            .collect()
    }
}

impl Pool {
    /// The 0.2 pool: the parts of kind `K`, each with its `used` count and its `share` of the
    /// bound, built from the field tokens `#[kind]` generates. Narrow it to one pool with
    /// [`PoolParts::among`], then write [`PoolParts::take`], [`PoolParts::give_back`] or
    /// [`PoolParts::set_total_cap`] with `world.write(..)`.
    ///
    /// ```rust,ignore
    /// let pool = Pool::parts(Shard::used, Shard::share).among(Shard::coupon_id, coupon.id);
    /// world.write(pool.take(Shard::shard, Refuse::Exhausted, |shard| {
    ///     Redemption::new().id(req.id).coupon_id(coupon.id).shard(shard)
    /// }));
    /// ```
    pub fn parts<K: Kind>(used: crate::schema::Field<K, i64>, share: crate::schema::Field<K, i64>) -> PoolParts<K> {
        register(K::INFO);
        PoolParts { among: vec![], used, share }
    }
}

/// A sharded pool of 0.2 kind `K` ([`Pool::parts`]): the parts its `among` fields select, each
/// keeping `used <= share` (declare `#[check(used <= share, refuses = ..)]` on `K`).
pub struct PoolParts<K> {
    among: Vec<(String, Expr)>,
    used: crate::schema::Field<K, i64>,
    share: crate::schema::Field<K, i64>,
}

impl<K: Kind> PoolParts<K> {
    /// Only the parts whose field `f` is `v` (repeat for several fields).
    pub fn among<T: crate::stored::Stored<Owned = T> + 'static>(mut self, f: crate::schema::Field<K, T>, v: impl crate::val::IntoVal<T>) -> Self {
        self.among.push((f.name.into(), v.into_val().to_expr()));
        self
    }

    /// Takes one unit from a part with room (`used < share`; the store picks it) and inserts the
    /// taken record `taken(p)` builds, `p` being the picked part's field `part`. No part with
    /// room: the deed is refused `refuses`.
    pub fn take<T: Kind, P: crate::stored::Stored<Owned = P> + 'static, N: crate::schema::IntoRecord<T>, R: Rejection>(&self, part: crate::schema::Field<K, P>, refuses: R, taken: impl FnOnce(crate::val::Val<P>) -> N) -> Take<K, T, R> {
        register(T::INFO);
        let mark = Expr::Lit(Value::Text(format!("\u{0}the picked part's {}", part.name)));
        let values = taken(crate::val::Val::from_expr(mark.clone())).into_values();
        let parts: Vec<(String, String)> = values.iter().filter(|(_, e)| *e == mark).map(|(f, _)| (f.clone(), part.name.to_string())).collect();
        assert!(!parts.is_empty(), "Pool::take: the taken {} must carry the picked part (`.{}(p)`)", T::INFO.name, part.name);
        let fields = values.into_iter().filter(|(_, e)| *e != mark).collect();
        Take(
            Spec {
                ws: vec![Write::Take {
                    kind: K::INFO.name.into(),
                    among: self.among.clone(),
                    used: self.used.name.into(),
                    share: self.share.name.into(),
                    refuses: refuses.code().into(),
                    taken: T::INFO.name.into(),
                    fields,
                    part: parts,
                }],
            },
            PhantomData,
        )
    }

    /// One unit given back to the part at `part` (the part the taken record carries): its
    /// `used` lowered by one at the commit. The deed deletes or closes the taken record beside it.
    pub fn give_back(&self, part: impl IntoKey<K>) -> crate::schema::SetSpec<K> {
        crate::schema::set_on::<K>(part).set_with(self.used, |n| n - 1)
    }

    /// The pool's bound `cap` split over `parts` parts in one commit: part `i` gets
    /// `(cap + i) / parts`, so the shares differ by at most one and sum to `cap` (for `cap >= 0`).
    /// `part(i, share)` is part `i`'s record where it is absent (its `used` 0); a part present
    /// keeps its `used` and takes the new share. A share under its part's `used` is refused by
    /// the kind's `#[check(used <= share, ..)]`.
    pub fn set_total_cap<N: crate::schema::IntoRecord<K>>(&self, cap: impl crate::val::IntoVal<i64>, parts: i64, part: impl Fn(i64, crate::val::Val<i64>) -> N) -> SpecOf<K> {
        let cap = cap.into_val();
        let ws = (0..parts)
            .flat_map(|i| {
                let share = (cap + i) / parts;
                Spec::from(crate::schema::set_or_insert_record::<K>(part(i, share)).set(self.share, share)).ws
            })
            .collect();
        SpecOf::new(Spec { ws })
    }
}

/// `on` of an `insert_or_nothing`: the kind's unique key, as the store declares it.
pub const UNIQUE_KEY: &str = "(the store's unique key)";

/// A message to an outside reader, sent by the arena's keeper after the commit.
pub fn send<K: Kind>(msg: K) -> Spec {
    register(K::INFO);
    Spec { ws: vec![Write::Message { kind: K::INFO.name.into(), fields: msg.values() }] }
}

/// Delete every record of a selection.
pub fn delete_all<K: Kind>(sel: &Sel<K>) -> Spec {
    Spec { ws: vec![Write::DeleteWhere { sel: sel.sel.clone() }] }
}

#[allow(missing_docs)]
pub fn delete<K: Kind>(k: impl IntoKey<K>, if_present: bool) -> Spec {
    register(K::INFO);
    Spec { ws: vec![Write::Delete { kind: K::INFO.name.into(), key: k.key(), if_present }] }
}

/// Delete the records `pred` selects (`K::delete_where(|x| ..)`): the kernel's
/// `DeleteWhere`, reading nothing; the same write as `K::delete_all(&world.read(K::select(..)))`.
#[track_caller]
pub fn delete_where<K: Kind>(pred: impl Fn(&K::Rec) -> bool) -> Spec {
    here(Location::caller());
    delete_all(&select::<K>(pred).run())
}

/// For each item of a request list, delete the records of its selection (`K::delete_each(&req.sent,
/// |r| tried(r))`): the repeat said, one write per item. The selection is the deed's (one read
/// site, shared with its other uses, so the read plan keeps one batched read for every item: a
/// selection of its own here costs a round trip, ``).
pub fn delete_each<K: Kind, T: Item>(list: &List<T>, each: impl Fn(&T) -> Sel<K>) -> Spec {
    let mut ws = Vec::new();
    for item in list.iter() {
        ws.extend(delete_all(&each(item)).ws);
    }
    Spec { ws }
}

/// For each item of a request list, the upsert `f` builds (`K::set_or_insert_all(&req.answers,
/// |a| K::set_or_insert(..).set(..))`): the repeat said, one write per item.
pub fn set_or_insert_all<K: Kind, T: Item>(list: &List<T>, f: impl Fn(&T) -> SetSpec<K>) -> Spec {
    let mut ws = Vec::new();
    for item in list.iter() {
        ws.extend(Spec::from(f(item)).ws);
    }
    Spec { ws }
}

/// This record at its key, whatever was there (`K::put(rec)`): every field but the key is set
/// where the record is present, and the record is inserted where it is absent.
pub fn put<K: Kind>(rec: K) -> SetSpec<K> {
    let mut s = set_or_insert(rec);
    let fields = s.if_absent.clone().unwrap_or_default();
    s.sets = fields.into_iter().filter(|(f, _)| !K::INFO.key.contains(&f.as_str())).collect();
    s
}

/// A `Set` being built: one or more fields of one record.
pub struct SetSpec<K: Kind> {
    pub(super) key: Vec<(String, Expr)>,
    pub(super) sets: Vec<(String, Expr)>,
    pub(super) if_absent: Option<Vec<(String, Expr)>>,
    pub(super) _p: PhantomData<K>,
}

/// Set fields of the record `k` names (refused if it is absent).
pub fn set_on<K: Kind>(k: impl IntoKey<K>) -> SetSpec<K> {
    register(K::INFO);
    SetSpec { key: k.key(), sets: vec![], if_absent: None, _p: PhantomData }
}

/// Set fields of the record `rec` is keyed by, inserting `rec` where it is absent.
pub fn set_or_insert<K: Kind>(rec: K) -> SetSpec<K> {
    register(K::INFO);
    let values = rec.values();
    let key = K::INFO.key.iter().map(|c| (c.to_string(), values.iter().find(|(f, _)| f == c).map(|(_, e)| e.clone()).unwrap_or(Expr::Lit(Value::Null)))).collect();
    SetSpec { key, sets: vec![], if_absent: Some(values), _p: PhantomData }
}

impl<K: Kind> SetSpec<K> {
    /// A field set by name (a state machine's move: the fields its target fixes).
    #[doc(hidden)]
    pub fn set_named(mut self, f: &str, e: Expr) -> Self {
        self.sets.push((f.into(), e));
        self
    }
    /// Sets field `f` to `v`.
    pub fn set<T: Stored>(mut self, f: Field<K, T>, v: impl Into<Val<T>>) -> Self {
        self.sets.push((f.name.into(), v.into().expr()));
        self
    }
    /// A patch field written: nothing on keep, nothing stored (the null) on clear, the
    /// value on set. Lazy: while tracing it is one set whose value is "the value it holds, the
    /// null or the patch's value, by the patch's state", asking nothing.
    pub fn patch<T: FieldValue + Stored>(mut self, f: Field<K, Option<T>>, p: &Patch<T>) -> Self {
        let state = p.state.0.clone();
        let value = p.value.expr();
        match (mode(), state.val()) {
            (Mode::Real | Mode::Concrete, Some(Value::Text(s))) => match s.as_str() {
                "keep" => {}
                "clear" => self.sets.push((f.name.into(), Expr::Lit(Value::Null))),
                _ => self.sets.push((f.name.into(), value)),
            },
            _ => {
                let is = |s: &str| Box::new(Atom::Cmp { l: state.clone(), op: CmpOp::Eq, r: Expr::Lit(Value::Text(s.into())) });
                let cleared = Expr::If { test: is("clear"), then: Box::new(Expr::Lit(Value::Null)), els: Box::new(value) };
                self.sets.push((f.name.into(), Expr::If { test: is("keep"), then: Box::new(Expr::Old), els: Box::new(cleared) }));
            }
        }
        self
    }
    /// The field becomes a function of the value it holds when the write commits.
    pub fn set_with<T: Stored>(mut self, f: Field<K, T>, g: impl FnOnce(Val<T>) -> Val<T>) -> Self {
        self.sets.push((f.name.into(), g(<Val<T> as FieldValue>::read(Expr::Old)).expr().canon_old()));
        self
    }
}

impl<K: Kind> From<SetSpec<K>> for Spec {
    fn from(s: SetSpec<K>) -> Spec {
        // every field a patch that keeps: nothing is written
        if s.sets.is_empty() && s.if_absent.is_none() && mode() != Mode::Trace {
            return Spec { ws: vec![] };
        }
        Spec { ws: vec![Write::Set { kind: K::INFO.name.into(), key: s.key, sets: s.sets, if_absent: s.if_absent }] }
    }
}

/// What an `insert_all` ranges over: a list or a selection.
#[allow(missing_docs)]
pub trait Source {
    type Elem;
    fn over(&self) -> Over;
    fn elems(&self) -> Vec<Self::Elem>;
    /// Name what the written records come from, where it is a read (a selection's
    /// records, a list computed from reads).
    fn note(&self, at: &str);
}
#[allow(missing_docs)]
impl<T: Item> Source for List<T> {
    type Elem = T;
    fn over(&self) -> Over {
        Over::List(self.expr.clone())
    }
    fn elems(&self) -> Vec<T> {
        self.items.clone()
    }
    fn note(&self, at: &str) {
        if let Expr::Call { name, .. } = &self.expr {
            let r = self.expr.val().map(Expr::Lit).unwrap_or_else(|| Expr::Input("as read".into()));
            note_source(Atom::Cmp { l: self.expr.clone(), op: CmpOp::Eq, r }, format!("{SOURCE}the list {name} written"), at.to_string());
        }
    }
}
#[allow(missing_docs)]
impl<K: Kind> Source for Sel<K> {
    type Elem = K::Rec;
    fn over(&self) -> Over {
        Over::Sel(self.sel.clone())
    }
    fn elems(&self) -> Vec<K::Rec> {
        self.records()
    }
    fn note(&self, at: &str) {
        self.note_ranged(at)
    }
}

/// A computed number of inserts: one record per element of `src`.
#[track_caller]
pub fn insert_all<K: Kind, S: Source>(src: &S, f: impl Fn(&S::Elem) -> K) -> Spec {
    register(K::INFO);
    if !cc::concrete() {
        src.note(&loc_text(Location::caller()));
    }
    match mode() {
        Mode::Real | Mode::Concrete => Spec { ws: src.elems().iter().map(|e| Write::Insert { kind: K::INFO.name.into(), fields: f(e).values(), same: false, on: vec![] }).collect() },
        Mode::Trace => {
            let e = src.elems().into_iter().next().expect("a stand-in element");
            let fields = closure_values(&src.over(), &site_text(Location::caller()), || f(&e).values());
            Spec { ws: vec![Write::InsertAll { kind: K::INFO.name.into(), over: src.over(), fields }] }
        }
    }
}

/// The values an `insert_all`/`replace_all` closure gives, traced on the source's
/// stand-in record (live while it runs).
#[doc(hidden)]
pub fn closure_values(over: &Over, at: &str, f: impl FnOnce() -> Vec<(String, Expr)>) -> Vec<(String, Expr)> {
    match over {
        Over::Sel(s) => binder(&s.kind, s.depth, at, || with_depth(s.depth, f), |fs| fs.iter().map(|(c, e)| format!("{c} = {}", brief(e))).collect::<Vec<_>>().join(", ")),
        Over::List(_) => f(),
    }
}

/// The records of `sel` are replaced by the computed ones, as one write.
#[track_caller]
pub fn replace_all<K: Kind, S: Source>(sel: &Sel<K>, src: &S, f: impl Fn(&S::Elem) -> K) -> Spec {
    register(K::INFO);
    if !cc::concrete() {
        src.note(&loc_text(Location::caller()));
    }
    match mode() {
        Mode::Real | Mode::Concrete => {
            let mut ws = vec![Write::DeleteWhere { sel: sel.sel.clone() }];
            ws.extend(src.elems().iter().map(|e| Write::Insert { kind: K::INFO.name.into(), fields: f(e).values(), same: false, on: vec![] }));
            Spec { ws }
        }
        Mode::Trace => {
            let e = src.elems().into_iter().next().expect("a stand-in element");
            let fields = closure_values(&src.over(), &site_text(Location::caller()), || f(&e).values());
            Spec { ws: vec![Write::ReplaceAll { sel: sel.sel.clone(), kind: K::INFO.name.into(), over: src.over(), fields }] }
        }
    }
}

