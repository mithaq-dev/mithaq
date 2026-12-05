//! Unit tests for the Mithaq 0.2 explicit `Val<T>` / `Cond` / `ops` core.

use crate::model::{Atom, BinOp, CmpOp, Expr, Value};
use crate::trace::{explore, run_once, set_mode, Mode, Tracing};
use crate::{ops, Cond, Finite, IntoVal, Stored, Val};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RoomId(pub i64);
crate::stored_newtype!(RoomId(i64));

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Cents(pub i64);
crate::stored_newtype!(Cents(i64), arithmetic);

#[derive(Clone, Debug, PartialEq, Eq)]
struct BookingId(pub String);
crate::stored_newtype!(BookingId(String));

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    Open,
    Closed,
    Archived,
}

impl Finite for Status {
    const VARIANTS: &'static [(Self, &'static str)] = &[
        (Status::Open, "open"),
        (Status::Closed, "closed"),
        (Status::Archived, "archived"),
    ];
}

impl Stored for Status {
    type Owned = Status;
    const TY: crate::values::Ty = crate::values::Ty::Enum;

    fn to_value(&self) -> Value {
        Value::Text(self.stored().to_string())
    }

    fn from_value(v: &Value) -> Option<Status> {
        let Value::Text(s) = v else { return None };
        Self::VARIANTS.iter().find(|(_, name)| *name == s).map(|(var, _)| *var)
    }

    fn domain() -> Vec<Value> {
        Self::VARIANTS.iter().map(|(_, s)| Value::Text((*s).to_string())).collect()
    }
}

fn assert_copy<T: Copy>() {}

#[test]
fn val_is_copy_even_for_non_copy_inner_types() {
    assert_copy::<Val<i64>>();
    assert_copy::<Val<bool>>();
    assert_copy::<Cond>();
    assert_copy::<Val<String>>();
    assert_copy::<Val<Option<String>>>();
    assert_copy::<Val<BookingId>>();
    assert_copy::<Val<Option<RoomId>>>();
}

#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "used outside the run that created it")]
fn escaping_val_panics_after_run_ends() {
    let leaked: Val<i64> = crate::with_run(|| crate::lit(42));
    let _ = leaked.to_expr();
}

#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "used outside the run that created it")]
fn escaping_val_panics_in_subsequent_run() {
    let leaked: Val<i64> = crate::with_run(|| crate::lit(42));
    crate::with_run(|| {
        let _other = crate::lit(99);
        let _ = leaked.to_expr();
    });
}

#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "used outside the run that created it")]
fn escaping_val_from_nested_scope_panics_in_outer_scope() {
    crate::with_run(|| {
        let outer = crate::lit(1);
        let leaked = crate::with_run(|| crate::lit(2));
        // Outer slot is still valid.
        assert_eq!(outer.concrete_value(), Some(1));
        // Inner slot must panic.
        let _ = leaked.to_expr();
    });
}

#[test]
fn nested_scope_can_read_outer_vals() {
    crate::with_run(|| {
        let outer = Val::<i64>::input("room");
        let eq_expr = crate::with_run(|| {
            let inner = Val::<i64>::input("elem");
            ops::eq(&inner, &outer).to_expr()
        });
        assert_eq!(
            eq_expr,
            Expr::If {
                test: Box::new(Atom::Cmp {
                    l: Expr::Input("elem".into()),
                    op: CmpOp::Eq,
                    r: Expr::Input("room".into()),
                }),
                then: Box::new(Expr::Lit(Value::Bool(true))),
                els: Box::new(Expr::Lit(Value::Bool(false))),
            }
        );
    });
}

#[test]
fn into_val_covers_all_required_shapes() {
    fn take_i64(v: impl IntoVal<i64>) -> Option<i64> {
        v.into_val().concrete_value()
    }
    fn take_str(v: impl IntoVal<String>) -> Option<String> {
        v.into_val().concrete_value()
    }
    fn take_opt_room(v: impl IntoVal<Option<RoomId>>) -> Option<Option<RoomId>> {
        v.into_val().concrete_value()
    }
    fn take_opt_str(v: impl IntoVal<Option<String>>) -> Option<Option<String>> {
        v.into_val().concrete_value()
    }

    crate::with_run(|| {
        // Plain T and Val<T> -> Val<T>
        assert_eq!(take_i64(7), Some(7));
        assert_eq!(take_i64(crate::lit(8)), Some(8));
        assert_eq!(take_str("hall"), Some("hall".to_string()));
        assert_eq!(take_str(String::from("studio")), Some("studio".to_string()));
        assert_eq!(take_str(crate::lit("loft")), Some("loft".to_string()));

        // All 5 Option<T> shapes -> Val<Option<T>>
        let r = RoomId(10);
        let vr: Val<RoomId> = crate::lit(r);
        let vor: Val<Option<RoomId>> = vr.some();
        assert_eq!(take_opt_room(r), Some(Some(r)));
        assert_eq!(take_opt_room(vr), Some(Some(r)));
        assert_eq!(take_opt_room(Some(r)), Some(Some(r)));
        assert_eq!(take_opt_room(None::<RoomId>), Some(None));
        assert_eq!(take_opt_room(Some(vr)), Some(Some(r)));
        assert_eq!(take_opt_room(None::<Val<RoomId>>), Some(None));
        assert_eq!(take_opt_room(vor), Some(Some(r)));
        assert_eq!(take_opt_room(Val::<Option<RoomId>>::none()), Some(None));

        // &str / Option<&str> -> Val<Option<String>>
        assert_eq!(take_opt_str("note"), Some(Some("note".to_string())));
        assert_eq!(take_opt_str(Some("note")), Some(Some("note".to_string())));
        assert_eq!(take_opt_str(None::<&str>), Some(None));
    });
}

#[test]
fn ops_plain_rust_operands_preserve_bool_and_short_circuit() {
    assert!(ops::eq(&3i64, &3i64));
    assert!(ops::ne(&3i64, &4i64));
    assert!(ops::lt(&3i64, &4i64));
    assert!(ops::le(&3i64, &3i64));
    assert!(ops::gt(&5i64, &4i64));
    assert!(ops::ge(&5i64, &5i64));
    assert!(!ops::not(true));
    assert!(ops::decide(true));
    assert_eq!(ops::case(Some(42)), Some(42));
    assert_eq!(ops::case(Status::Open), Status::Open);

    // Short-circuit verification on plain bool:
    let mut called = false;
    let res = ops::and(false, || {
        called = true;
        true
    });
    assert!(!res);
    assert!(!called, "ops::and must short-circuit on plain false");

    let res = ops::or(true, || {
        called = true;
        false
    });
    assert!(res);
    assert!(!called, "ops::or must short-circuit on plain true");
}

#[test]
fn cond_trees_do_not_ask_until_decide_is_called() {
    set_mode(Mode::Trace);
    let run = run_once(|| {
        let a = Val::<i64>::input("a");
        let b = Val::<i64>::input("b");
        let c = Val::<i64>::input("c");
        let flag = Val::<bool>::input("flag");

        // Composing comparisons, &&, ||, !, is_some, is_none must ask ZERO questions.
        let _c1: Cond = ops::eq(&a, &b);
        let _c2: Cond = ops::ne(&a, &0);
        let _c3: Cond = ops::lt(&a, &b);
        let _c4: Cond = ops::le(&0, &b);
        let _c5: Cond = ops::gt(&b, &c);
        let _c6: Cond = ops::ge(&c, &10);
        let _c7: Cond = ops::and(ops::eq(&a, &b), || ops::lt(&b, &c));
        let _c8: Cond = ops::or(ops::not(flag), || ops::ge(&a, &c));
        let opt = Val::<Option<i64>>::input("opt");
        let _c9: Cond = opt.is_some();
        let _c10: Cond = opt.is_none();
        let _picked: Val<i64> = _c7.then_else(a + 1, b - 1);
    });
    assert!(run.out.is_ok());
    assert_eq!(run.asked.len(), 0, "building Cond trees must never ask the tracer");
    assert_eq!(run.tape.len(), 0);
}

#[test]
fn ops_decide_explores_compound_and_short_circuits_cleanly() {
    set_mode(Mode::Trace);
    let ex = explore(Tracing::Paths, 64, &|_| true, || {
        let a = Val::<i64>::input("a");
        let b = Val::<i64>::input("b");
        let cond = ops::and(ops::eq(&a, &1), || ops::lt(&b, &10));
        ops::decide(cond)
    });
    // 3 paths: (a==1 true, b<10 true) => true; (a==1 true, b<10 false) => false; (a==1 false) => false
    assert_eq!(ex.runs.len(), 3);
    let trues: Vec<_> = ex.runs.iter().filter(|r| r.out == Ok(true)).collect();
    assert_eq!(trues.len(), 1);
    assert_eq!(trues[0].asked.len(), 2);
    assert_eq!(trues[0].asked[0].atom, Atom::Cmp { l: Expr::Input("a".into()), op: CmpOp::Eq, r: Expr::Lit(Value::Int(1)) });
    assert_eq!(trues[0].asked[1].atom, Atom::Cmp { l: Expr::Input("b".into()), op: CmpOp::Lt, r: Expr::Lit(Value::Int(10)) });
}

#[test]
fn ops_case_explores_option_bool_and_finite_enum() {
    set_mode(Mode::Trace);

    // Val<Option<RoomId>> -> Option<Val<RoomId>>
    let opt_ex = explore(Tracing::Paths, 16, &|_| true, || {
        let opt = Val::<Option<RoomId>>::input("room");
        match ops::case(opt) {
            Some(id) => Some(id.to_expr()),
            None => None,
        }
    });
    assert_eq!(opt_ex.runs.len(), 2);
    assert_eq!(opt_ex.runs[0].asked.len(), 1);
    assert_eq!(opt_ex.runs[0].asked[0].atom, Atom::Null(Expr::Input("room?".into())));

    // Val<bool> -> bool
    let bool_ex = explore(Tracing::Paths, 16, &|_| true, || {
        let flag = Val::<bool>::input("open");
        ops::case(flag)
    });
    assert_eq!(bool_ex.runs.len(), 2);

    // Val<Status> -> Status (3 variants, 1 ask)
    let enum_ex = explore(Tracing::Paths, 16, &|_| true, || {
        let s = Val::<Status>::input("status");
        ops::case(s)
    });
    assert_eq!(enum_ex.runs.len(), 3);
    let variants: Vec<Status> = enum_ex.runs.iter().map(|r| r.out.clone().unwrap()).collect();
    assert!(variants.contains(&Status::Open));
    assert!(variants.contains(&Status::Closed));
    assert!(variants.contains(&Status::Archived));
    assert_eq!(enum_ex.runs[0].asked.len(), 1);
}

#[test]
fn arithmetic_option_helpers_and_concrete_evaluation() {
    // Trace mode: builds Expr trees.
    set_mode(Mode::Trace);
    let r = run_once(|| {
        let price = Val::<Cents>::input("price");
        let off = Val::<Cents>::input("off");
        let paid = (price - off).max(Cents(0));
        let opt = Val::<Option<i64>>::input("n");
        let fallback = opt.unwrap_or(5);
        let bumped = opt.map(|x| x + 1);
        (paid.to_expr(), fallback.to_expr(), bumped.to_expr())
    });
    let (paid_e, fallback_e, bumped_e) = r.out.unwrap();
    assert!(matches!(paid_e, Expr::Bin { op: BinOp::Max, .. }));
    assert!(matches!(fallback_e, Expr::If { .. }));
    assert!(matches!(bumped_e, Expr::If { .. }));

    // Concrete mode: folds arithmetic directly to Expr::Lit and keeps tapes consistent.
    set_mode(Mode::Concrete);
    let r = run_once(|| {
        let price = crate::lit(Cents(40));
        let off = crate::lit(Cents(15));
        let paid = (price - off).max(Cents(0));
        assert_eq!(paid.to_expr(), Expr::Lit(Value::Int(25)));
        assert_eq!(paid.concrete_value(), Some(Cents(25)));

        let clamped = (crate::lit(Cents(10)) - crate::lit(Cents(30))).max(Cents(0));
        assert_eq!(clamped.concrete_value(), Some(Cents(0)));

        let some_n: Val<Option<i64>> = Some(10i64).into_val();
        let none_n: Val<Option<i64>> = None::<i64>.into_val();
        assert_eq!(some_n.unwrap_or(99).concrete_value(), Some(10));
        assert_eq!(none_n.unwrap_or(99).concrete_value(), Some(99));
        assert_eq!(some_n.map(|x| x * 2).concrete_value(), Some(Some(20)));
        assert_eq!(none_n.map(|x| x * 2).concrete_value(), Some(None));

        // Tape parity check for compound boolean in concrete mode:
        let open = crate::lit(true);
        let cond = ops::and(open, || ops::ge(&paid, &Cents(20)));
        assert!(ops::decide(cond));
    });
    set_mode(Mode::Trace);
    assert!(r.out.is_ok());
    // Both atoms (`open` and `paid >= 20`) were recorded on the concrete tape.
    assert_eq!(r.tape, vec![0, 0]);
}

#[test]
fn explicit_methods_and_compound_negation_and_string_ops() {
    set_mode(Mode::Trace);
    // !(a == 1 && b < 10) short-circuits when a != 1 (returns true immediately with 1 ask).
    let ex = explore(Tracing::Paths, 64, &|_| true, || {
        let a = Val::<i64>::input("a");
        let b = Val::<i64>::input("b");
        a.equals(1).and(b.less(10)).not().decide()
    });
    assert_eq!(ex.runs.len(), 3);
    let false_runs: Vec<_> = ex.runs.iter().filter(|r| r.out == Ok(false)).collect();
    assert_eq!(false_runs.len(), 1);
    assert_eq!(false_runs[0].asked.len(), 2);

    // (a == 1 || b == 2) short-circuits when a == 1 (returns true immediately with 1 ask).
    let ex_or = explore(Tracing::Paths, 64, &|_| true, || {
        let a = Val::<i64>::input("a");
        let b = Val::<i64>::input("b");
        ops::decide(ops::or(ops::eq(&a, &1), || ops::eq(&b, &2)))
    });
    assert_eq!(ex_or.runs.len(), 3);
    let short_true = ex_or.runs.iter().find(|r| r.out == Ok(true) && r.asked.len() == 1);
    assert!(short_true.is_some());

    // String, RoomId, Cents comparisons on both left and right sides + min/max/then_else.
    set_mode(Mode::Concrete);
    let r = run_once(|| {
        let name: Val<String> = crate::lit("hall");
        assert!(ops::decide(ops::eq(&name, &"hall")));
        assert!(ops::decide(ops::eq(&"hall", &name)));
        assert!(ops::decide(ops::ne(&name, &"studio")));

        let room: Val<RoomId> = crate::lit(RoomId(10));
        assert!(ops::decide(ops::eq(&room, &RoomId(10))));
        assert!(ops::decide(ops::eq(&RoomId(10), &room)));
        assert!(ops::decide(room.not_equals(RoomId(11))));

        let price: Val<Cents> = crate::lit(Cents(40));
        assert!(ops::decide(ops::gt(&price, &Cents(30))));
        assert!(ops::decide(ops::lt(&Cents(30), &price)));
        assert_eq!(price.min(Cents(25)).concrete_value(), Some(Cents(25)));
        assert_eq!(price.max(Cents(55)).concrete_value(), Some(Cents(55)));
        assert_eq!(
            price.greater(Cents(30)).then_else(Cents(1), Cents(2)).concrete_value(),
            Some(Cents(1))
        );
    });
    set_mode(Mode::Trace);
    assert!(r.out.is_ok());
}

#[test]
fn val_add_assign_sub_assign_and_instant() {
    set_mode(Mode::Real);
    let r = run_once(|| {
        let mut total: Val<Cents> = crate::lit(Cents(10));
        total += Cents(25);
        let delta: Val<Cents> = crate::lit(Cents(5));
        total += delta;
        total -= Cents(8);
        total -= delta;
        assert_eq!(total.concrete_value(), Some(Cents(27)));

        let mut count: Val<i64> = crate::lit(1);
        count += 3;
        count -= 2;
        assert_eq!(count.concrete_value(), Some(2));

        let t1 = crate::Instant::from_secs(1_700_000_000);
        let t2 = crate::Instant::from_secs(1_700_000_060);
        let vt1: Val<crate::Instant> = crate::lit(t1);
        assert!(ops::decide(ops::lt(&vt1, &t2)));
        assert!(ops::decide(ops::gt(&t2, &vt1)));
        assert!(ops::decide(ops::eq(&vt1, &t1)));
        assert_eq!(vt1.max(t2).concrete_value(), Some(t2));
        assert_eq!(vt1.min(t2).concrete_value(), Some(t1));
        assert_eq!(vt1.as_micros().concrete_value(), Some(t1.as_micros()));
        assert_eq!(Val::<crate::Instant>::from_micros(vt1.as_micros()).concrete_value(), Some(t1));
        assert_eq!(vt1.add_secs(60).concrete_value(), Some(t2));
        assert_eq!(vt1.add_secs(crate::lit(60i64)).concrete_value(), Some(t2));
        assert_eq!(crate::lit(t2).sub_secs(60).concrete_value(), Some(t1));
        assert_eq!(crate::lit(t2).sub_secs(crate::lit(60i64)).concrete_value(), Some(t1));
        assert_eq!(Val::from(true).concrete_value(), Some(true));
        assert_eq!(Val::from(false).concrete_value(), Some(false));
        assert_eq!(<crate::Instant as crate::Stored>::TY, crate::inspect::Ty::Instant);
        assert_eq!(
            <crate::Instant as crate::Answer>::decode(&<crate::Instant as crate::Answer>::tree(&vt1)),
            Some(t1)
        );
    });
    set_mode(Mode::Trace);
    assert!(r.out.is_ok());
}

#[test]
fn val_option_guarded_eq_ne_and_into_opt_val() {
    // Trace mode: opt == Some(val) guards presence first (`Null`, then `Cmp`), and `opt == None` asks only `Null`.
    set_mode(Mode::Trace);
    let ex_some = explore(Tracing::Paths, 16, &|_| true, || {
        let opt = Val::<Option<RoomId>>::input("opt");
        let target = Val::<RoomId>::input("target");
        ops::decide(ops::eq(&opt, &Some(target)))
    });
    // 3 paths: Null -> false; NonNull && eq -> true; NonNull && ne -> false
    assert_eq!(ex_some.runs.len(), 3);
    assert_eq!(ex_some.runs.iter().filter(|r| r.out == Ok(true)).count(), 1);
    for run in &ex_some.runs {
        assert_eq!(run.asked[0].atom, Atom::Null(Expr::Input("opt?".into())));
    }

    let ex_none = explore(Tracing::Paths, 16, &|_| true, || {
        let opt = Val::<Option<RoomId>>::input("opt");
        ops::decide(ops::eq_none(&opt))
    });
    assert_eq!(ex_none.runs.len(), 2);
    assert_eq!(ex_none.runs[0].asked.len(), 1);
    assert_eq!(ex_none.runs[0].asked[0].atom, Atom::Null(Expr::Input("opt?".into())));

    // Trace mode: Val<Option<T>> == Val<Option<T>> guards both nulls before comparing inner values.
    let ex_opt_eq = explore(Tracing::Paths, 16, &|_| true, || {
        let a = Val::<Option<RoomId>>::input("a");
        let b = Val::<Option<RoomId>>::input("b");
        ops::decide(ops::eq(&a, &b))
    });
    // 5 paths: (Null, Null) -> true; (Null, Some) -> false; (Some, Null) -> false;
    // (Some, Some, eq) -> true; (Some, Some, ne) -> false.
    assert_eq!(ex_opt_eq.runs.len(), 5);
    assert_eq!(ex_opt_eq.runs.iter().filter(|r| r.out == Ok(true)).count(), 2);
    for run in &ex_opt_eq.runs {
        assert_eq!(run.asked[0].atom, Atom::Null(Expr::Input("a?".into())));
        assert_eq!(run.asked[1].atom, Atom::Null(Expr::Input("b?".into())));
    }

    // Concrete mode: test Some(val), Some(plain), NoneValue, Option<Val<T>>, Option<&str>, and null-guarded eq.
    set_mode(Mode::Concrete);
    let r = run_once(|| {
        fn take_opt_str(v: impl crate::IntoOptVal<String>) -> Option<Option<String>> {
            v.into_opt_val().concrete_value()
        }
        assert_eq!(take_opt_str(crate::ops::NoneValue), Some(None));
        assert_eq!(take_opt_str(None::<String>), Some(None));
        assert_eq!(take_opt_str(Some(String::from("ok"))), Some(Some("ok".into())));
        assert_eq!(take_opt_str(Some("hi")), Some(Some("hi".into())));
        assert_eq!(take_opt_str("hi"), Some(Some("hi".into())));
        assert_eq!(take_opt_str(crate::lit("sym")), Some(Some("sym".into())));
        assert_eq!(take_opt_str(Some(crate::lit("sym"))), Some(Some("sym".into())));
        assert_eq!(take_opt_str(Option::<Val<String>>::None), Some(None));

        let some_r: Val<Option<RoomId>> = crate::lit(RoomId(7)).some();
        let some_r2: Val<Option<RoomId>> = crate::lit(RoomId(7)).some();
        let some_other: Val<Option<RoomId>> = crate::lit(RoomId(8)).some();
        let none_r: Val<Option<RoomId>> = Val::none();
        let target = crate::lit(RoomId(7));
        let other = crate::lit(RoomId(8));
        assert!(ops::decide(ops::eq(&some_r, &some_r2)));
        assert!(!ops::decide(ops::eq(&some_r, &some_other)));
        assert!(ops::decide(ops::ne(&some_r, &some_other)));
        assert!(ops::decide(ops::eq(&none_r, &none_r)));
        assert!(!ops::decide(ops::eq(&some_r, &none_r)));
        assert!(!ops::decide(ops::eq(&none_r, &some_r)));
        assert!(ops::decide(ops::ne(&some_r, &none_r)));
        assert!(ops::decide(ops::eq(&some_r, &Some(target))));
        assert!(ops::decide(ops::eq(&Some(target), &some_r)));
        assert!(ops::decide(ops::eq(&some_r, &Some(RoomId(7)))));
        assert!(!ops::decide(ops::eq(&some_r, &Some(other))));
        assert!(ops::decide(ops::ne(&some_r, &Some(other))));
        assert!(!ops::decide(ops::eq(&none_r, &Some(target))));
        assert!(ops::decide(ops::ne(&none_r, &Some(target))));
        assert!(ops::decide(ops::eq_none(&none_r)));
        assert!(!ops::decide(ops::ne_none(&none_r)));
        assert!(!ops::decide(ops::eq_none(&some_r)));
        assert!(ops::decide(ops::ne_none(&some_r)));
    });
    set_mode(Mode::Trace);
    assert!(r.out.is_ok());
}
