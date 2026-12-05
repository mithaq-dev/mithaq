// A `#[deed_fn]` helper making a typestate guard, and a `#[deed_fn]` method consuming it, called
// from a `#[deed]`: compiles with no generic `World<D>` written by hand.
use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct Venue;

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct UserId(pub i64);

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[stored(arithmetic)]
pub struct Cents(pub i64);

#[kind(in = Venue, stored_as = "wallets", ids = natural)]
pub struct Wallet {
    #[key]
    pub owner: UserId,
    pub balance: Cents,
}

#[derive(Debug, Rejection)]
pub enum Refuse {
    NoWallet,
    Spent,
}

/// A wallet checked to hold at least `amount`.
pub struct Funded {
    wallet: Rec<Wallet>,
    amount: Val<Cents>,
}

#[deed_fn]
pub fn funded(world: &World<Venue>, owner: Val<UserId>, amount: Val<Cents>) -> Result<Funded, Refuse> {
    let wallet = world.require(Wallet::key(owner), Refuse::NoWallet)?;
    world.ensure(wallet.balance >= amount, Refuse::Spent)?;
    Ok(Funded { wallet, amount })
}

impl Funded {
    #[deed_fn]
    pub fn charge(self, world: &World<Venue>) {
        world.update(self.wallet, |w| w.balance -= self.amount);
    }
}

#[derive(Request)]
pub struct Pay {
    pub owner: UserId,
    pub amount: Cents,
}

#[derive(Answer, Debug, PartialEq)]
pub struct Paid {
    pub amount: Cents,
}

#[deed]
pub fn pay(world: &World<Venue>, req: Pay) -> Result<Paid, Refuse> {
    if req.amount <= Cents(0) || !(req.amount < Cents(1_000)) {
        return Ok(rec!(Paid { amount: Cents(0) }));
    }
    let f = funded(world, req.owner, req.amount)?;
    f.charge(world);
    Ok(rec!(Paid { amount: req.amount }))
}

app! {
    pub Venue {
        kinds: [Wallet],
        deeds: [pay],
    }
}

fn main() {
    let _ = Venue::catalog();
}
