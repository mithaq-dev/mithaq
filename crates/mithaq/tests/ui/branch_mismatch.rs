// Heterogeneous `if`/`else` with incompatible types (including `()` vs `Val<i64>`) fails with
// `Unify`'s crisp diagnostic and zero `__` identifiers.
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
}

#[derive(Request)]
pub struct CheckReq {
    pub account: AccountId,
    pub flag: bool,
}

#[deed]
pub fn bad_string_branch(world: &World<Accounts>, req: CheckReq) -> Result<i64, Refuse> {
    let acct = world.require(Account::key(req.account), Refuse::NoAccount)?;
    let _x = if req.flag { acct.limit } else { "wrong" };
    Ok(acct.limit)
}

#[deed]
pub fn bad_unit_branch(world: &World<Accounts>, req: CheckReq) -> Result<i64, Refuse> {
    let acct = world.require(Account::key(req.account), Refuse::NoAccount)?;
    let _x = if req.flag {
        world.update(acct, |a| a.limit += 1);
    } else {
        acct.limit
    };
    Ok(acct.limit)
}

fn main() {}
