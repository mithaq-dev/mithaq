// `ids = fresh` requires the key type to implement `FreshId` (`#[stored(fresh)]`).
use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct Venue;

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct UserId(pub i64);

#[kind(in = Venue, stored_as = "wallets", ids = fresh)]
pub struct Wallet {
    #[key]
    pub user_id: UserId,
    pub balance: i64,
}

fn main() {}
