// `==` on a value outside `#[deed]` / `#[deed_fn]`: `Val` has no `PartialEq`, so rustc refuses it.
use mithaq::Val;

fn same(a: Val<i64>, b: Val<i64>) -> bool {
    a == b
}

fn main() {}
