// `.unwrap()` and `.expect(..)` inside `#[deed]` panic on the traced path where the value is
// absent: refused at compile time, pointing at `world.require(..)`.
use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct Venue;

#[kind(in = Venue)]
pub struct Stock {
    #[key]
    pub id: i64,
    pub count: i64,
}

#[derive(Debug, Rejection)]
pub enum Refuse {
    NoStock,
}

#[derive(Request)]
pub struct TopUp {
    pub stock: i64,
}

#[deed]
pub fn top_up(world: &World<Venue>, req: TopUp) -> Result<(), Refuse> {
    let stock = world.get(Stock::key(req.stock)).unwrap();
    let other = world.get(Stock::key(req.stock)).expect("a stock");
    world.update(stock, |s| s.count += 1);
    let _ = other;
    Ok(())
}

fn main() {}
