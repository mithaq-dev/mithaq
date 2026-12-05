//! SmallBank on Mithaq 0.2. Account(Name, CustomerID), Savings(CustomerID, Balance),
//! Checking(CustomerID, Balance); CustomerID is unique in Account and a foreign key into both
//! account tables. Balances are whole numbers (cents).

use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct SmallBank;

#[derive(Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    /// `SELECT CustomerId INTO :x FROM Account WHERE Name=:N` finds no row.
    NoCustomer,
}

/// A customer's name and number (`Account`).
#[kind(in = SmallBank, stored_as = "sb_account")]
#[unique(customer_id)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    #[key]
    pub name: String,
    pub customer_id: i64,
}

#[kind(in = SmallBank, stored_as = "sb_savings")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Savings {
    #[key]
    pub customer_id: i64,
    pub balance: i64,
}

#[kind(in = SmallBank, stored_as = "sb_checking")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checking {
    #[key]
    pub customer_id: i64,
    pub balance: i64,
}

/// The foreign key `Account (CustomerID)` into both account tables (E.1): a customer named has both
/// accounts.
const FK: &str = "Account (CustomerID) is a foreign key into Savings and Checking (R5, E.1)";

// ---------------------------------------------------------------- Balance(N)

#[derive(Request)]
pub struct Balance {
    pub name: String,
}

#[derive(Answer, Debug, PartialEq, Eq)]
pub struct Total {
    pub total: i64,
}

#[deed]
pub fn balance(world: &World<SmallBank>, req: Balance) -> Result<Total, Refuse> {
    let x = world.require(Account::key(req.name), Refuse::NoCustomer)?;
    let a = world.expect(Savings::by_key(x.customer_id), FK).balance;
    let b = world.expect(Checking::by_key(x.customer_id), FK).balance;
    Ok(rec!(Total { total: b + a }))
}

// ---------------------------------------------------------------- DepositChecking(N, V)

#[derive(Request)]
pub struct DepositChecking {
    pub name: String,
    pub amount: i64,
}

/// `UPDATE Checking SET Balance = Balance + :V WHERE CustomerId=:x`: no account of the name updates
/// no row and commits.
#[deed]
pub fn deposit_checking(world: &World<SmallBank>, req: DepositChecking) -> Result<(), Never> {
    if let Some(x) = world.get(Account::key(req.name)) {
        world.update(Checking::key(x.customer_id), |b| b.balance += req.amount);
    }
    Ok(())
}

// ---------------------------------------------------------------- TransactSavings(N, V)

#[derive(Request)]
pub struct TransactSavings {
    pub name: String,
    pub amount: i64,
}

#[deed]
pub fn transact_savings(world: &World<SmallBank>, req: TransactSavings) -> Result<(), Never> {
    if let Some(x) = world.get(Account::key(req.name)) {
        world.update(Savings::key(x.customer_id), |b| b.balance += req.amount);
    }
    Ok(())
}

// ---------------------------------------------------------------- Amalgamate

#[derive(Request)]
pub struct Amalgamate {
    pub from: String,
    pub to: String,
}

/// The two `UPDATE .. RETURNING old.Balance` zero the first customer's accounts and give back what
/// they held; the second's checking gains it.
#[deed]
pub fn amalgamate(world: &World<SmallBank>, req: Amalgamate) -> Result<(), Refuse> {
    let x1 = world.require(Account::key(req.from), Refuse::NoCustomer)?;
    let x2 = world.require(Account::key(req.to), Refuse::NoCustomer)?;
    let savings = world.expect(Savings::by_key(x1.customer_id), FK);
    let checking = world.expect(Checking::by_key(x1.customer_id), FK);
    let (a, b) = (savings.balance, checking.balance);
    world.update(Savings::key(x1.customer_id), |s| s.balance.set(0));
    world.update(Checking::key(x1.customer_id), |c| c.balance.set(0));
    world.update(Checking::key(x2.customer_id), |c| c.balance += a + b);
    Ok(())
}

// ---------------------------------------------------------------- WriteCheck(N, V)

#[derive(Request)]
pub struct WriteCheck {
    pub name: String,
    pub amount: i64,
}

#[derive(Answer, Debug, PartialEq, Eq)]
pub struct Written {
    pub penalized: bool,
}

#[deed]
pub fn write_check(world: &World<SmallBank>, req: WriteCheck) -> Result<Written, Refuse> {
    let x = world.require(Account::key(req.name), Refuse::NoCustomer)?;
    let a = world.expect(Savings::by_key(x.customer_id), FK).balance;
    let checking = world.expect(Checking::by_key(x.customer_id), FK);
    let b = checking.balance;
    if a + b < req.amount {
        world.update(Checking::key(x.customer_id), |c| c.balance -= req.amount + 1);
        Ok(rec!(Written { penalized: true }))
    } else {
        world.update(Checking::key(x.customer_id), |c| c.balance -= req.amount);
        Ok(rec!(Written { penalized: false }))
    }
}

app! {
    pub SmallBank {
        kinds: [Account, Savings, Checking],
        deeds: [balance, deposit_checking, transact_savings, amalgamate, write_check],
    }
}

/// The SmallBank catalog.
pub fn catalog() -> mithaq::inspect::Catalog {
    SmallBank::catalog()
}
