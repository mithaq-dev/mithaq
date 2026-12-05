// Tuple branch type mismatch and `#[deed_fn]` argument type mismatch both produce crisp
// diagnostics with zero `__` identifiers.
use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct Accounts;

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccountId(pub i64);

#[derive(Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    NoAccount,
}

#[kind(in = Accounts, stored_as = "accounts")]
pub struct Account {
    #[key]
    pub id: AccountId,
    pub limit: i64,
    pub label: String,
}

#[derive(Request)]
pub struct CheckReq {
    pub account: AccountId,
    pub flag: bool,
}

#[deed_fn]
pub fn rename_account(world: &World<Accounts>, id: Val<AccountId>, label: Val<String>) -> Result<(), Refuse> {
    let a = world.require(Account::key(id), Refuse::NoAccount)?;
    world.update(a, |r| r.label.set(label));
    Ok(())
}

#[deed]
pub fn bad_tuple_branch(world: &World<Accounts>, req: CheckReq) -> Result<i64, Refuse> {
    let acct = world.require(Account::key(req.account), Refuse::NoAccount)?;
    let (_x, _y) = if req.flag { (acct.limit, acct.label) } else { ("wrong", "ok") };
    Ok(acct.limit)
}

#[deed]
pub fn bad_deed_fn_arg(world: &World<Accounts>, req: CheckReq) -> Result<(), Refuse> {
    rename_account(world, req.account, 123i64)?;
    Ok(())
}

fn main() {}
