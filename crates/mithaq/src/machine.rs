//! Declared state machines, as data in the model (as staged locks and token relays are): per kind,
//! the fields its state is read from (each with the values that matter), its states as conditions
//! over those fields, the record's absence as a state or the diagram's `[*]`, its edges, its final
//! states, the dead ends it has by design (and why), its groups. The checker
//! (`mithaq_planner::machines`) reads every traced write of those fields against it.

use crate::model::Value;

/// A value of a state field, as the declaration names it.
#[allow(missing_docs)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum V {
    /// Absent (`NULL`).
    Null,
    /// An enum or a text, as stored (`"initiated"`).
    Text(&'static str),
    Bool(bool),
    Int(i64),
    /// Some value whose content does not matter here (a nullable instant that is set).
    Some,
}

#[allow(missing_docs)]
impl V {
    pub fn value(&self) -> Value {
        match self {
            V::Null => Value::Null,
            V::Text(t) => Value::Text(t.to_string()),
            V::Bool(b) => Value::Bool(*b),
            V::Int(i) => Value::Int(*i),
            // an instant in microseconds; only its presence is read
            V::Some => Value::Int(1_000_000_000_000_000),
        }
    }
}

/// A condition on one field, in a state's definition.
#[allow(missing_docs)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Is {
    Null,
    Some,
    Eq(V),
    In(&'static [V]),
    NotIn(&'static [V]),
    Lt(i64),
    Ge(i64),
}

#[allow(missing_docs)]
impl Is {
    pub fn holds(&self, v: &V) -> bool {
        match self {
            Is::Null => *v == V::Null,
            Is::Some => *v != V::Null,
            Is::Eq(x) => v == x,
            Is::In(xs) => xs.contains(v),
            Is::NotIn(xs) => !xs.contains(v),
            Is::Lt(n) => matches!(v, V::Int(i) if i < n),
            Is::Ge(n) => matches!(v, V::Int(i) if i >= n),
        }
    }
}

/// A state: its name and the conditions on the machine's fields that make it (a field not named
/// may hold any of its values).
#[allow(missing_docs)]
#[derive(Debug, Clone, Copy)]
pub struct State {
    pub name: &'static str,
    pub when: &'static [(&'static str, Is)],
}

/// The record's absence (no record): `[*]` in the diagram, the source of a creation and the target
/// of a deletion. A machine may name it as one of its states (`absent: Some("Released")`).
pub const ABSENT: &str = "[*]";

/// Declaration of a record's state machine.
#[derive(Debug, Clone, Copy)]
pub struct Machine {
    /// The machine's name.
    pub name: &'static str,
    /// The kind name this machine governs.
    pub kind: &'static str,
    /// How the state is read, in words (one enum field; a nullable instant; whether a record exists;
    /// several fields).
    pub read: &'static str,
    /// The fields the state is read from, each with its values that matter (a text field's known
    /// values, a nullable instant as `Null` and `Some`, a number by representatives).
    pub fields: &'static [(&'static str, &'static [V])],
    /// Named states and their field predicates.
    pub states: &'static [State],
    /// The state that a missing record is, when it is one (`None`: `[*]`).
    pub absent: Option<&'static str>,
    /// The edges, `[*]` (or the `absent` state) for creation and deletion. A state's own edge
    /// (`(S, S)`) is a change of its fields that keeps it in `S`.
    pub edges: &'static [(&'static str, &'static str)],
    /// Terminal states with no outgoing edges.
    pub finals: &'static [&'static str],
    /// States nothing leaves, by design, with why.
    pub dead_ends: &'static [(&'static str, &'static str)],
    /// Named sets of states the deeds test as one (`counts as a use`).
    pub groups: &'static [(&'static str, &'static [&'static str])],
    /// The values a named opaque function can give a state field (`failure_reason`: the failure's kind),
    /// where the deeds write an opaque function's result: the checker cannot look into it.
    pub opaques: &'static [(&'static str, &'static [V])],
    /// Per-state deadlines: `(state, then, when, field)`: a record in `state`
    /// is in `then` once the request's instant reaches `when` (`30 s after asked_at`, `at
    /// attach_by`), an instant of its `field`. Read at the request's time, no write; `then` is no
    /// stored state. `then` is a state of the machine (its condition: `state`'s and
    /// the time past `when`), with the edge `state → then` (the deadline's) among `edges`, and its
    /// own edges declared on it.
    pub deadlines: &'static [(&'static str, &'static str, &'static str, &'static str)],
}

impl Machine {
    /// Returns the name of the absent state (`absent` or `"[*]"`).
    pub fn absent_name(&self) -> &'static str {
        self.absent.unwrap_or(ABSENT)
    }
    /// Returns the field names this machine reads.
    pub fn field_names(&self) -> Vec<&'static str> {
        self.fields.iter().map(|(f, _)| *f).collect()
    }
    /// The state the field values make (`vals` in the order of `fields`); `None` when no state
    /// holds, or more than one (both are declaration faults the checker reports).
    pub fn state_of(&self, vals: &[V]) -> Result<&'static str, usize> {
        let hits: Vec<&State> = self
            .states
            .iter()
            .filter(|s| s.when.iter().all(|(f, is)| self.fields.iter().position(|(g, _)| g == f).is_some_and(|i| is.holds(&vals[i]))))
            .collect();
        match hits.as_slice() {
            [one] => Ok(one.name),
            _ => Err(hits.len()),
        }
    }
    /// Every combination of the fields' values (small: a handful of fields of a few values each).
    pub fn tuples(&self) -> Vec<Vec<V>> {
        let mut out: Vec<Vec<V>> = vec![vec![]];
        for (_, vs) in self.fields {
            out = out.into_iter().flat_map(|t| vs.iter().map(move |v| [t.clone(), vec![*v]].concat())).collect();
        }
        out
    }
    /// The states a deadline moves a record to (no stored state), with their source.
    pub fn timed(&self) -> impl Iterator<Item = (&'static str, &'static str)> + '_ {
        self.deadlines.iter().map(|(s, t, _, _)| (*t, *s))
    }
    /// Is `(f, t)` a deadline's own edge (the clock's, no write)?
    pub fn deadline_edge(&self, f: &str, t: &str) -> Option<&'static str> {
        self.deadlines.iter().find(|(s, x, _, _)| *s == f && *x == t).map(|(_, _, w, _)| *w)
    }
    /// Returns the initial states reachable from the absent state.
    pub fn initial(&self) -> Vec<&'static str> {
        self.edges.iter().filter(|(f, _)| *f == self.absent_name()).map(|(_, t)| *t).collect()
    }
}

/// A state enum declared by `#[state_machine]`, linking it to its [`Kind`](crate::Kind) and state names.
///
/// Implemented automatically by `#[state_machine]` for both full [`StateMachine`] enums and
/// projection machines, enabling [`Joint::between`].
pub trait MachineState: 'static {
    /// The record kind whose state this enum represents.
    type Kind: crate::Kind;
    /// The state's name in the machine declaration.
    fn state_name(&self) -> &'static str;
}

/// A field type that links a record of kind `A` to a record of kind `B` in [`Joint::between`].
///
/// Implemented for `Key<B>` and `Option<Key<B>>`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a key linking to `{B}`",
    label = "expected `Key<{B}>` or `Option<Key<{B}>>`",
    note = "a joint rule links a record to its target via `Key<B>` or `Option<Key<B>>`"
)]
pub trait JointLink<B> {}
impl<B> JointLink<B> for crate::values::Key<B> {}
impl<B> JointLink<B> for Option<crate::values::Key<B>> {}

/// A rule across two records: the record of `a` is in `a_states` exactly when the record of `b`
/// that its `link` field names is in `b_states`. Checked on every path that writes either.
#[derive(Debug, Clone, Copy)]
pub struct Joint {
    /// Name of the joint invariant.
    pub name: &'static str,
    /// First record kind name.
    pub a: &'static str,
    /// States of `a` participating in the invariant.
    pub a_states: &'static [&'static str],
    /// Foreign-key field on `a` linking to `b`.
    pub link: &'static str,
    /// Second record kind name.
    pub b: &'static str,
    /// States of `b` participating in the invariant.
    pub b_states: &'static [&'static str],
}

fn intern_state_names(states: Vec<&'static str>) -> &'static [&'static str] {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    if states.is_empty() {
        return &[];
    }
    static STATES: OnceLock<Mutex<HashMap<Vec<&'static str>, &'static [&'static str]>>> = OnceLock::new();
    let mut map = STATES.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap();
    if let Some(&existing) = map.get(&states) {
        return existing;
    }
    let leaked: &'static [&'static str] = Box::leak(states.clone().into_boxed_slice());
    map.insert(states, leaked);
    leaked
}

impl Joint {
    /// Declares a typed joint invariant between two `#[state_machine]` enums `A` and `B`.
    ///
    /// Every kind name, state name, and foreign-key link field is checked at compile time.
    pub fn between<A: MachineState, B: MachineState>(
        name: &'static str,
        a_states: &[A],
        link: crate::Field<A::Kind, impl JointLink<B::Kind>>,
        b_states: &[B],
    ) -> Self {
        let a_states = intern_state_names(a_states.iter().map(|s| s.state_name()).collect());
        let b_states = intern_state_names(b_states.iter().map(|s| s.state_name()).collect());
        Joint {
            name,
            a: <A::Kind as crate::Kind>::INFO.name,
            a_states,
            link: link.name,
            b: <B::Kind as crate::Kind>::INFO.name,
            b_states,
        }
    }
}

#[allow(missing_docs)]
pub fn declare_machines(ms: &[Machine]) {
    crate::registry::active_registry().declare_machines(ms);
}

#[allow(missing_docs)]
pub fn machines() -> Vec<Machine> {
    crate::registry::active_registry().machines()
}

#[allow(missing_docs)]
pub fn declare_joints(js: &[Joint]) {
    crate::registry::active_registry().declare_joints(js);
}

#[allow(missing_docs)]
pub fn joints() -> Vec<Joint> {
    crate::registry::active_registry().joints()
}

// ---------------------------------------------------------------- typestate

/// What a typed move writes, for the write site's listing (`#[deed]` reads the marker
/// or the machine from the tokens `.to::<M>(..)` and `.try_to::<M>(..)`): the kind and the field.
#[allow(missing_docs)]
pub trait Moved {
    const KIND: &'static str;
    /// The fields a move may set: the one enum field, or a state function's fields.
    const FIELDS: &'static [&'static str];
}

/// A machine declared by `#[state_machine]` on the enum stored in one field: the
/// declaration (`MACHINE`), the state a record is in, and the write that moves it.
pub trait StateMachine: Moved + Copy + 'static {
    /// The record kind this machine governs.
    type Kind: crate::Kind;
    /// The record struct type for `Self::Kind`.
    type Rec;
    /// The declaration (a constant; derived from the state function on first use).
    fn machine() -> Machine;
    /// The state's name in the declaration.
    fn name(self) -> &'static str;
    /// The record's state: asks the field (none: the field is absent, the machine's `[*]`).
    #[track_caller]
    fn of(rec: &Self::Rec) -> Option<Self>;
    /// The write that sets the field to `to`.
    fn write(rec: &Self::Rec, to: Self) -> crate::SetSpec<Self::Kind>;
}

/// A move the machine does not declare.
#[derive(Debug, Clone, PartialEq)]
pub struct Illegal {
    /// Name of the state machine.
    pub machine: &'static str,
    /// Current state name.
    pub from: &'static str,
    /// Attempted target state name.
    pub to: &'static str,
    /// Transitions allowed from `from`.
    pub allowed: Vec<&'static str>,
}

impl std::fmt::Display for Illegal {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "`{} → {}` is not a transition of `{}`; from `{}` it can go to: {}", self.from, self.to, self.machine, self.from, self.allowed.join(", "))
    }
}

/// A move to a target known only at request time (a verdict's): checked against the
/// declared edges, asking only the state (the field's question, asked once per path).
pub trait Moves: Sized {
    /// Attempts a state transition to `to`, returning an `Illegal` error if undeclared.
    #[track_caller]
    fn try_to<M: StateMachine<Rec = Self>>(&self, to: M) -> Result<crate::SetSpec<M::Kind>, Illegal> {
        let m = M::machine();
        let from = M::of(self).map(|s| s.name()).unwrap_or(m.absent_name());
        if m.edges.contains(&(from, to.name())) {
            return Ok(M::write(self, to));
        }
        let allowed = m.edges.iter().filter(|(f, _)| *f == from).map(|(_, t)| *t).collect();
        Err(Illegal { machine: m.name, from, to: to.name(), allowed })
    }
}

impl<R: crate::world::FromRef> Moves for R {}

// ---------------------------------------------------------------- the state as a function

/// The declaration's parts a state enum says itself (its variants' attributes); the
/// states' conditions are derived from its state function (`#[state_of(Kind)]`).
#[allow(missing_docs)]
#[derive(Debug, Clone, Copy)]
pub struct Shape {
    pub name: &'static str,
    pub kind: &'static str,
    pub read: &'static str,
    /// The fields the state is read from, in the declaration's order (the function must read
    /// each, and no other).
    pub fields: &'static [&'static str],
    /// The present states, in the enum's order.
    pub states: &'static [&'static str],
    pub absent: Option<&'static str>,
    pub edges: &'static [(&'static str, &'static str)],
    pub finals: &'static [&'static str],
    pub dead_ends: &'static [(&'static str, &'static str)],
    pub groups: &'static [(&'static str, &'static [&'static str])],
    pub opaques: &'static [(&'static str, &'static [V])],
    /// Each state's move data (`#[data(..)]`): the fields a move to it takes.
    pub data: &'static [(&'static str, &'static [&'static str])],
}

/// A state's name (its marker type's).
#[allow(missing_docs)]
pub trait Named {
    const NAME: &'static str;
}

/// The data a move to a state takes (`#[data(f, ..)]`), typed by the kind's fields:
/// the fields its condition does not fix to one value (a nullable instant set, a reason among
/// several), so a move cannot forget them.
#[allow(missing_docs)]
pub trait MoveData<K: crate::Kind> {
    type Args;
    const FIELDS: &'static [&'static str];
    fn apply(s: crate::SetSpec<K>, data: Self::Args) -> crate::SetSpec<K>;
}

/// A selection whose records are known to be in one state (`Kind::select_in::<S>`).
pub struct SelectIn<K: crate::Kind, T> {
    sel: crate::world::Select<K>,
    wrap: fn(K::Rec) -> T,
}
#[allow(missing_docs)]
impl<K: crate::Kind, T> SelectIn<K, T> {
    pub fn new(sel: crate::world::Select<K>, wrap: fn(K::Rec) -> T) -> Self {
        SelectIn { sel, wrap }
    }
}
/// Its records, read.
pub struct SelIn<K: crate::Kind, T> {
    pub sel: crate::world::Sel<K>,
    wrap: fn(K::Rec) -> T,
}
impl<K: crate::Kind, T> crate::world::Query for SelectIn<K, T> {
    type Out = SelIn<K, T>;
    fn run(self) -> SelIn<K, T> {
        SelIn { sel: crate::world::Query::run(self.sel), wrap: self.wrap }
    }
}
impl<K: crate::Kind, T> SelIn<K, T> {
    /// The one record, typed (none: none).
    #[track_caller]
    pub fn one(&self) -> Option<T> {
        self.sel.one().map(self.wrap)
    }
}

/// The record is in the state `name`, as a lazy yes/no on its fields.
pub fn in_state(m: &Machine, rec: &crate::world::RecRef, name: &str) -> crate::values::Few<bool> {
    let st = m.states.iter().find(|s| s.name == name).unwrap_or_else(|| panic!("`{name}` is not a state of `{}`", m.name));
    all_lazily(rec, st.when)
}

/// A state enum whose state is a plain Rust function of the record (`#[state_of]`).
#[allow(missing_docs)]
pub trait StateOf: StateMachine {
    const SHAPE: Shape;
    /// The user's function (its questions at the caller's line).
    #[track_caller]
    fn state_of(rec: &Self::Rec) -> Self;
    /// The same, its questions at its own lines (the derivation's).
    fn state_of_at_own_lines(rec: &Self::Rec) -> Self;
}

struct NoState;

thread_local! { static DERIVING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }

/// The field values make no state (the store's rules exclude them: a payment
/// initiated with a reason that is no flag). While a declaration is derived, those values make no
/// state; anywhere else, a fault (a defect).
#[track_caller]
pub fn no_state(why: &str) -> ! {
    if DERIVING.with(|d| d.get()) {
        std::panic::resume_unwind(Box::new(NoState));
    }
    panic!("fault: a defect: {why}")
}

fn leak<T>(v: Vec<T>) -> &'static [T] {
    Box::leak(v.into_boxed_slice())
}

fn to_v(v: &Value) -> V {
    match v {
        Value::Null => V::Null,
        Value::Text(t) => V::Text(Box::leak(t.clone().into_boxed_str())),
        Value::Bool(b) => V::Bool(*b),
        Value::Int(i) => V::Int(*i),
        other => panic!("a state field's value {other:?} is not few-valued"),
    }
}

/// One field's condition in a state, from the values it holds there (`set`) among all it can
/// hold (`dom`, in the tracer's order): none where it may hold any; else the plainest form.
fn condition(dom: &[V], set: &[V], int: bool) -> Option<Is> {
    if set.len() == dom.len() {
        return None;
    }
    if int {
        // a number by representatives: below or from a bound
        let k = set.len();
        if dom[..k] == *set {
            if let V::Int(n) = dom[k] {
                return Some(Is::Lt(n));
            }
        }
        if dom[dom.len() - k..] == *set {
            if let V::Int(n) = set[0] {
                return Some(Is::Ge(n));
            }
        }
    }
    Some(match set {
        [V::Null] => Is::Null,
        [V::Some] => Is::Some,
        [v] => Is::Eq(*v),
        s if s.contains(&V::Null) => Is::NotIn(leak(dom.iter().filter(|v| !s.contains(v)).copied().collect())),
        s => Is::In(leak(s.to_vec())),
    })
}

/// The declaration of a state enum whose state is a function (`StateOf`): the function
/// traced once over stand-ins (the fields it reads, the bounds a number is compared with, and no
/// opaque function: a state is a condition on fields), then run on every combination of its fields' values
/// (an enum's variants, absent or present, a number's representatives); each state's condition is
/// the values that give it, field by field (refused where they are no such product).
pub fn derive<M: StateOf>() -> Machine
where
    M::Rec: crate::world::FromRef,
{
    use crate::model::{Atom, Expr, Src};
    use crate::trace::{aside, explore, run_once, Tracing};
    use crate::world::{FromRef, RecRef};
    let sh = M::SHAPE;
    let who = format!("#[state_of({})] ({})", sh.kind, sh.name);
    // 1. over stand-ins: what it reads
    let stand_in = || M::Rec::from_ref(RecRef { src: Src::Rec { kind: sh.kind.into(), key: vec![] }, vals: None, over: None });
    DERIVING.with(|d| d.set(true));
    let ex = aside(|| explore(Tracing::Paths, crate::trace::MAX_RUNS, &|_| true, || M::state_of_at_own_lines(&stand_in())));
    let read = std::cell::RefCell::new(Vec::<String>::new());
    let mut bounds: Vec<(String, i64)> = vec![];
    for r in &ex.runs {
        if let Err(e) = &r.out {
            if !e.is_empty() && e != "panic" {
                panic!("{who}: the state function fails: {e}");
            }
        }
        for a in &r.asked {
            let call = std::cell::Cell::new(false);
            a.atom.map(&|e: &Expr| {
                match e {
                    Expr::Field { field, .. } if !read.borrow().contains(field) => read.borrow_mut().push(field.clone()),
                    Expr::Call { .. } => call.set(true),
                    _ => {}
                }
                None
            });
            if call.get() {
                let at = crate::values::HATCH_AT.with(|h| h.get()).map(crate::trace::loc_text).unwrap_or_else(|| a.at.clone());
                panic!("{who}: the state function calls opaque Rust (a hatch) at {at}: a state is a condition on the record's fields");
            }
            if let Atom::Cmp { l: Expr::Field { field, .. }, r: Expr::Lit(Value::Int(n)), .. } = &a.atom {
                bounds.push((field.clone(), *n));
            }
        }
    }
    let read = read.into_inner();
    for f in &read {
        if !sh.fields.contains(&f.as_str()) {
            panic!("{who}: the state function reads `{f}`, which is not one of the machine's fields {:?}", sh.fields);
        }
    }
    // 2. each field's values
    let info = <M::Kind as crate::Kind>::INFO;
    let fields: Vec<(&'static str, &'static [V])> = sh
        .fields
        .iter()
        .map(|f| {
            if !read.iter().any(|r| r == f) {
                panic!("{who}: the state function never reads `{f}`");
            }
            let mut dom: Vec<V> = <M::Kind as crate::Kind>::domain(f).iter().map(to_v).collect();
            if info.ty(f) == crate::values::Ty::Int {
                let mut reps = vec![0];
                for (g, n) in &bounds {
                    if g == f {
                        reps.extend([n - 1, *n, n + 1]);
                    }
                }
                reps.sort();
                reps.dedup();
                dom.extend(reps.into_iter().map(V::Int));
            } else if dom == [V::Null] {
                dom.push(V::Some);
            } else if dom.is_empty() {
                panic!("{who}: `{f}` is not few-valued (an enum, a flag, absent or present, or a number compared with bounds)");
            }
            (*f, leak(dom))
        })
        .collect();
    // 3. every combination, run
    let skel = Machine { name: sh.name, kind: sh.kind, read: sh.read, fields: leak(fields.clone()), states: &[], absent: sh.absent, edges: sh.edges, finals: sh.finals, dead_ends: sh.dead_ends, groups: sh.groups, opaques: sh.opaques, deadlines: &[] };
    let mut by_state: Vec<(&'static str, Vec<Vec<V>>)> = sh.states.iter().map(|s| (*s, vec![])).collect();
    for t in skel.tuples() {
        let vals: std::collections::HashMap<String, Value> = fields.iter().zip(&t).map(|((f, _), v)| (f.to_string(), v.value())).collect();
        let rec = M::Rec::from_ref(RecRef { src: Src::Elem { kind: sh.kind.into(), depth: u32::MAX }, vals: Some(std::rc::Rc::new(vals)), over: None });
        if let Ok(st) = aside(|| run_once(|| M::state_of_at_own_lines(&rec))).out {
            let n = st.name();
            by_state.iter_mut().find(|(s, _)| *s == n).unwrap_or_else(|| panic!("{who}: `{n}` is not a present state")).1.push(t);
        }
    }
    DERIVING.with(|d| d.set(false));
    // 4. each state's condition, field by field
    let states: Vec<State> = by_state
        .into_iter()
        .map(|(name, ts)| {
            if ts.is_empty() {
                panic!("{who}: the state function never gives `{name}`");
            }
            let sets: Vec<Vec<V>> = fields.iter().enumerate().map(|(i, (_, dom))| dom.iter().filter(|v| ts.iter().any(|t| t[i] == **v)).copied().collect()).collect();
            if sets.iter().map(|s| s.len()).product::<usize>() != ts.len() {
                panic!("{who}: `{name}` is no condition field by field (its values: {ts:?})");
            }
            let when: Vec<(&'static str, Is)> = fields.iter().zip(&sets).filter_map(|((f, dom), set)| condition(dom, set, info.ty(f) == crate::values::Ty::Int).map(|c| (*f, c))).collect();
            State { name, when: leak(when) }
        })
        .collect();
    // 5. a move's data: every field its target's condition leaves open among several values
    for st in &states {
        let data = sh.data.iter().find(|(n, _)| *n == st.name).map(|(_, d)| *d).unwrap_or(&[]);
        for (f, is) in st.when {
            let one = matches!(is, Is::Null) || matches!(is, Is::Eq(v) if *v != V::Some);
            if !one && !data.contains(f) {
                panic!("{who}: a move to `{}` sets `{f}` to one of several values: `#[data({f}, ..)]` on `{}`", st.name, st.name);
            }
        }
    }
    Machine { states: leak(states), ..skel }
}

/// The fields a move to `to` sets: those its condition fixes to one value (the rest
/// is the move's data, set by the caller).
#[allow(missing_docs)]
pub fn fixed(m: &Machine, to: &str) -> Vec<(&'static str, crate::model::Expr)> {
    let st = m.states.iter().find(|s| s.name == to).unwrap_or_else(|| panic!("`{to}` is not a state of `{}`", m.name));
    st.when
        .iter()
        .filter_map(|(f, is)| match is {
            Is::Null => Some((*f, crate::model::Expr::Lit(Value::Null))),
            Is::Eq(v) if *v != V::Some => Some((*f, crate::model::Expr::Lit(v.value()))),
            _ => None,
        })
        .collect()
}

/// One field's condition, as a lazy yes/no on the record's field.
fn holds_lazily(rec: &crate::world::RecRef, f: &str, is: &Is) -> crate::values::Few<bool> {
    use crate::model::{Atom, CmpOp, Expr};
    use crate::values::{lazy, test};
    let e = rec.field(f);
    let list = |vs: &[V]| Expr::Lit(Value::List(vs.iter().map(|v| v.value()).collect()));
    let null = || lazy(Atom::Null(e.clone()));
    match is {
        Is::Null => null(),
        Is::Some => !null(),
        // one value: an equality (a selection keyed by it locks by that field, as `==` did)
        Is::Eq(v) => test(e.clone(), CmpOp::Eq, Expr::Lit(v.value())),
        Is::In(vs) => lazy(Atom::In { e: e.clone(), list: list(vs) }),
        // absent is none of them
        Is::NotIn(vs) => null() | !lazy(Atom::In { e: e.clone(), list: list(vs) }),
        Is::Lt(n) => test(e.clone(), CmpOp::Lt, Expr::Lit(Value::Int(*n))),
        Is::Ge(n) => test(e.clone(), CmpOp::Ge, Expr::Lit(Value::Int(*n))),
    }
}

fn all_lazily(rec: &crate::world::RecRef, when: &[(&str, Is)]) -> crate::values::Few<bool> {
    when.iter().fold(crate::values::Few::from(true), |acc, (f, is)| if acc.0 == crate::model::Expr::Lit(Value::Bool(true)) { holds_lazily(rec, f, is) } else { acc & holds_lazily(rec, f, is) })
}

/// The record is in one of the group's states, as a lazy yes/no on its fields (asked
/// nothing; `.get()` asks it, test by test): one condition field by field where the group's
/// values are one (`CountsAsUse`: the status paid, free or refunded, whatever the reason), else
/// its states' conditions, one after another.
pub fn in_group(m: &Machine, rec: &crate::world::RecRef, group: &str) -> crate::values::Few<bool> {
    let members = m.groups.iter().find(|(g, _)| *g == group).unwrap_or_else(|| panic!("`{group}` is no group of `{}`", m.name)).1;
    let ts: Vec<Vec<V>> = m.tuples().into_iter().filter(|t| m.state_of(t).is_ok_and(|s| members.contains(&s))).collect();
    let sets: Vec<Vec<V>> = m.fields.iter().enumerate().map(|(i, (_, dom))| dom.iter().filter(|v| ts.iter().any(|t| t[i] == **v)).copied().collect()).collect();
    if sets.iter().map(|s| s.len()).product::<usize>() == ts.len() {
        let when: Vec<(&str, Is)> = m.fields.iter().zip(&sets).filter_map(|((f, dom), set)| condition(dom, set, matches!(dom.first(), Some(V::Int(_)))).map(|c| (*f, c))).collect();
        return all_lazily(rec, &when);
    }
    let mut out: Option<crate::values::Few<bool>> = None;
    for s in m.states.iter().filter(|s| members.contains(&s.name)) {
        let one = all_lazily(rec, s.when);
        out = Some(match out {
            None => one,
            Some(o) => o | one,
        });
    }
    out.unwrap_or_else(|| crate::values::Few::from(false))
}
