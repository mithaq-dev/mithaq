// `if cond` on a `Cond` outside `#[deed]` / `#[deed_fn]`: a `Cond` is not a `bool`.
use mithaq::Cond;

fn pick(c: Cond) -> i64 {
    if c {
        1
    } else {
        2
    }
}

fn main() {}
