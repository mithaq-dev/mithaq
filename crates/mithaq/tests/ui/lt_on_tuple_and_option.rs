// `<` on a tuple or an `Option` of values, even inside `#[deed_fn]`: neither has an ordering
// that asks one question, so neither compiles.
use mithaq::prelude::*;

#[deed_fn]
fn tuple_order(a: Val<i64>, b: Val<i64>) -> bool {
    (a, b) < (b, a)
}

#[deed_fn]
fn option_order(a: Val<i64>, b: Val<i64>) -> bool {
    Some(a) < Some(b)
}

fn main() {}
