//! Interop with the 0.1 record surface, until 0.2's handles replace it (Phase 3): a [`Val<T>`]
//! is a key (`Room::by_key(req.room)`), a field value (`rec!`, `.set(..)`), and compares and
//! computes with a record's field (`b.room_id() == req.room`, `b - paid`).

use std::ops::{Add, Div, Mul, Sub};

use crate::model::{BinOp, CmpOp, Expr};
use crate::values::{FieldValue, Few, Int, Key, Text};
use crate::world::{IntoKey, Kind};

use crate::ops::{CaseOp, DecideOp, EqOp, OrdOp};
use crate::stored::{Ordered, Stored};
use crate::val::{bin_expr, cmp_cond, Cond, IntoVal, Val};

/// A value as a one-field key of any kind (`Room::by_key(req.room)`).
impl<K: Kind, T> IntoKey<K> for Val<T> {
    fn key(self) -> Vec<(String, Expr)> {
        let key = K::INFO.key;
        assert!(key.len() == 1, "mithaq: `{}` has a composite key; pass a tuple of its parts", K::INFO.name);
        vec![(key[0].to_string(), self.to_expr())]
    }
}

macro_rules! field_bridge {
    ($($f:ty $(, $g:ident)*);* $(;)?) => {$(
        impl<T $(, $g)*> From<Val<T>> for $f {
            fn from(v: Val<T>) -> $f {
                <$f as FieldValue>::read(v.to_expr())
            }
        }
        impl<T: Stored<Owned = T> + 'static $(, $g)*> IntoVal<T> for $f {
            fn into_val(self) -> Val<T> {
                Val::from_expr(self.expr())
            }
        }
        impl<T: Stored<Owned = T> + 'static $(, $g)*> IntoVal<T> for &$f {
            fn into_val(self) -> Val<T> {
                Val::from_expr(self.expr())
            }
        }
    )*};
}

field_bridge!(Int; Text; Key<K, P>, K, P);

impl<T, X: FieldValue> From<Val<T>> for Few<X> {
    fn from(v: Val<T>) -> Few<X> {
        Few::read(v.to_expr())
    }
}

impl<T: Stored<Owned = T> + 'static, X: FieldValue> IntoVal<T> for Few<X> {
    fn into_val(self) -> Val<T> {
        Val::from_expr(self.expr())
    }
}

impl<T: Stored<Owned = T> + 'static, X: FieldValue> IntoVal<T> for &Few<X> {
    fn into_val(self) -> Val<T> {
        Val::from_expr(self.expr())
    }
}

macro_rules! cmp_bridge {
    ($($f:ty $(, $g:ident)*);* $(;)?) => {$(
        impl<T: Stored<Owned = T> + 'static $(, $g)*> EqOp<Val<T>> for $f {
            type Output = Cond;
            fn op_eq(&self, rhs: &Val<T>) -> Cond { cmp_cond(self.expr(), CmpOp::Eq, rhs.to_expr()) }
            fn op_ne(&self, rhs: &Val<T>) -> Cond { self.op_eq(rhs).not() }
        }
        impl<T: Stored<Owned = T> + 'static $(, $g)*> EqOp<$f> for Val<T> {
            type Output = Cond;
            fn op_eq(&self, rhs: &$f) -> Cond { cmp_cond(self.to_expr(), CmpOp::Eq, rhs.expr()) }
            fn op_ne(&self, rhs: &$f) -> Cond { self.op_eq(rhs).not() }
        }
    )*};
}

cmp_bridge!(Int; Text; Key<K, P>, K, P);

impl<T: Ordered> OrdOp<Val<T>> for Int {
    type Output = Cond;
    fn op_lt(&self, rhs: &Val<T>) -> Cond {
        cmp_cond(self.expr(), CmpOp::Lt, rhs.to_expr())
    }
    fn op_le(&self, rhs: &Val<T>) -> Cond {
        cmp_cond(self.expr(), CmpOp::Le, rhs.to_expr())
    }
    fn op_gt(&self, rhs: &Val<T>) -> Cond {
        cmp_cond(self.expr(), CmpOp::Gt, rhs.to_expr())
    }
    fn op_ge(&self, rhs: &Val<T>) -> Cond {
        cmp_cond(self.expr(), CmpOp::Ge, rhs.to_expr())
    }
}

impl<T: Ordered> OrdOp<Int> for Val<T> {
    type Output = Cond;
    fn op_lt(&self, rhs: &Int) -> Cond {
        cmp_cond(self.to_expr(), CmpOp::Lt, rhs.expr())
    }
    fn op_le(&self, rhs: &Int) -> Cond {
        cmp_cond(self.to_expr(), CmpOp::Le, rhs.expr())
    }
    fn op_gt(&self, rhs: &Int) -> Cond {
        cmp_cond(self.to_expr(), CmpOp::Gt, rhs.expr())
    }
    fn op_ge(&self, rhs: &Int) -> Cond {
        cmp_cond(self.to_expr(), CmpOp::Ge, rhs.expr())
    }
}

macro_rules! arith_bridge {
    ($($tr:ident $f:ident $op:ident),*) => {$(
        /// A record's number computed with a value: a 0.1 `Int`, for a `set_with` closure.
        impl<T> $tr<Val<T>> for Int {
            type Output = Int;
            fn $f(self, rhs: Val<T>) -> Int {
                Int::read(bin_expr(BinOp::$op, self.expr(), rhs.to_expr()))
            }
        }
        impl<T> $tr<Val<T>> for &Int {
            type Output = Int;
            fn $f(self, rhs: Val<T>) -> Int {
                Int::read(bin_expr(BinOp::$op, self.expr(), rhs.to_expr()))
            }
        }
    )*};
}

arith_bridge!(Add add Add, Sub sub Sub, Mul mul Mul, Div div Div);

/// `if room.open() { .. }`: a stored flag, asked where it is branched on.
impl DecideOp for Few<bool> {
    #[track_caller]
    fn op_decide(self) -> bool {
        self.get()
    }
}

/// `match b.coupon_id() { Some(id) => .. }`, `match item.status() { .. }`: a few-valued field,
/// asked once where it is matched.
impl<X: FieldValue> CaseOp for Few<X> {
    type Output = X;
    #[track_caller]
    fn op_case(self) -> X {
        self.get()
    }
}
