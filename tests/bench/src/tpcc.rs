//! TPC-C on Mithaq 0.2. The nine tables with their composite keys; money in cents and rates in
//! hundredths of a percent (whole numbers: Mithaq has no decimal). `Article` is TPC-C's ITEM
//! (`Item` is Mithaq's word for a list's item).

use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct Tpcc;

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
#[stored(fresh)]
pub struct HistoryId(pub String);

#[derive(Debug, PartialEq, Eq, Rejection)]
pub enum NewOrderRefuse {
    /// "If I_ID has an unused value .. a 'not-found' condition is signaled, resulting in a rollback"
    ItemNotFound,
}

#[derive(Debug, PartialEq, Eq, Rejection)]
pub enum CustomerRefuse {
    /// no customer of the last name
    NoCustomer,
}

#[kind(in = Tpcc, stored_as = "tpcc_warehouse")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Warehouse {
    #[key]
    pub w_id: i64,
    pub w_name: String,
    /// hundredths of a percent (W_TAX 0.1000 is 1000)
    pub w_tax: i64,
    pub w_ytd: i64,
}

#[kind(in = Tpcc, stored_as = "tpcc_district")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct District {
    #[key]
    pub d_w_id: i64,
    #[key]
    pub d_id: i64,
    pub d_name: String,
    pub d_tax: i64,
    pub d_ytd: i64,
    pub d_next_o_id: i64,
}

#[kind(in = Tpcc, stored_as = "tpcc_customer")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Customer {
    #[key]
    pub c_w_id: i64,
    #[key]
    pub c_d_id: i64,
    #[key]
    pub c_id: i64,
    pub c_first: String,
    pub c_middle: String,
    pub c_last: String,
    /// "GC" or "BC"
    pub c_credit: String,
    pub c_discount: i64,
    pub c_balance: i64,
    pub c_ytd_payment: i64,
    pub c_payment_cnt: i64,
    pub c_delivery_cnt: i64,
    pub c_data: String,
}

/// HISTORY has no primary key in TPC-C; a record of the kit's has one: a new id per payment.
#[kind(in = Tpcc, stored_as = "tpcc_history", ids = fresh)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct History {
    #[key]
    pub h_id: HistoryId,
    pub h_c_id: i64,
    pub h_c_d_id: i64,
    pub h_c_w_id: i64,
    pub h_d_id: i64,
    pub h_w_id: i64,
    pub h_date: i64,
    pub h_amount: i64,
    pub h_data: String,
}

/// NEW-ORDER (`PendingOrder`: the deed `new_order` is the type `new_order`). Its number is the
/// district's counter, read and raised in the same deed.
#[kind(in = Tpcc, stored_as = "tpcc_new_order", ids = counter(District::d_next_o_id))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingOrder {
    #[key]
    pub no_w_id: i64,
    #[key]
    pub no_d_id: i64,
    #[key]
    pub no_o_id: i64,
}

#[kind(in = Tpcc, stored_as = "tpcc_order", ids = natural)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Order {
    #[key]
    pub o_w_id: i64,
    #[key]
    pub o_d_id: i64,
    #[key]
    pub o_id: i64,
    pub o_c_id: i64,
    pub o_entry_d: i64,
    pub o_carrier_id: Option<i64>,
    pub o_ol_cnt: i64,
    pub o_all_local: i64,
}

#[kind(in = Tpcc, stored_as = "tpcc_order_line", ids = natural)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderLine {
    #[key]
    pub ol_w_id: i64,
    #[key]
    pub ol_d_id: i64,
    #[key]
    pub ol_o_id: i64,
    #[key]
    pub ol_number: i64,
    pub ol_i_id: i64,
    pub ol_supply_w_id: i64,
    pub ol_delivery_d: Option<i64>,
    pub ol_quantity: i64,
    pub ol_amount: i64,
    pub ol_dist_info: String,
}

/// TPC-C's ITEM.
#[kind(in = Tpcc, stored_as = "tpcc_item")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Article {
    #[key]
    pub i_id: i64,
    pub i_name: String,
    pub i_price: i64,
    pub i_data: String,
}

#[kind(in = Tpcc, stored_as = "tpcc_stock")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stock {
    #[key]
    pub s_w_id: i64,
    #[key]
    pub s_i_id: i64,
    pub s_quantity: i64,
    pub s_dist_01: String,
    pub s_dist_02: String,
    pub s_dist_03: String,
    pub s_dist_04: String,
    pub s_dist_05: String,
    pub s_dist_06: String,
    pub s_dist_07: String,
    pub s_dist_08: String,
    pub s_dist_09: String,
    pub s_dist_10: String,
    pub s_ytd: i64,
    pub s_order_cnt: i64,
    pub s_remote_cnt: i64,
    pub s_data: String,
}

/// The population rules (clause 4.3): every warehouse has its ten districts, every district its
/// customers, every item a stock row in every warehouse, every order its lines.
const POPULATED: &str = "the population (TPC-C clause 4.3) has the row";

// ---------------------------------------------------------------- the customer, by number or by last name

#[derive(Request, Clone)]
pub enum CustomerBy {
    Number { c_id: i64 },
    LastName { c_last: String },
}

/// Case 1: the customer of the number. Case 2: "all rows .. with matching C_W_ID, C_D_ID and C_LAST
/// are selected sorted by C_FIRST in ascending order. Let n be the number of rows selected .. the
/// row at position (n/2 rounded up to the next integer)".
#[deed_fn]
fn customer_by(world: &World<Tpcc>, w: Val<i64>, d: Val<i64>, by: CustomerBySym) -> Option<Rec<Customer>> {
    match by {
        CustomerByCase::Number { c_id } => world.get(Customer::key(w, d, c_id)),
        CustomerByCase::LastName { c_last } => {
            let named = world.get(Customer::filter(|c| c.c_w_id == w && c.c_d_id == d && c.c_last == c_last));
            let n = named.len();
            world
                .get(
                    Customer::filter(|c| c.c_w_id == w && c.c_d_id == d && c.c_last == c_last)
                        .order_by(Customer::c_first)
                        .limit((n + 1) / 2),
                )
                .last(Customer::c_first)
        }
    }
}

// ---------------------------------------------------------------- New-Order (2.4.2.2)

/// One line of the order: the item, its supplying warehouse, the quantity; its number in the order.
#[derive(Item, Clone)]
pub struct Line {
    pub number: i64,
    pub i_id: i64,
    pub supply_w_id: i64,
    pub quantity: i64,
}

#[derive(Request)]
pub struct NewOrderTx {
    pub w_id: i64,
    pub d_id: i64,
    pub c_id: i64,
    pub lines: Vec<Line>,
    /// O_ENTRY_D: the request's time
    pub entry_d: i64,
}

#[derive(Answer, Debug, PartialEq, Eq)]
pub struct Placed {
    pub o_id: i64,
    /// `sum(OL_AMOUNT) * (1 - C_DISCOUNT) * (1 + W_TAX + D_TAX)`, in cents
    pub total: i64,
}

/// `S_DIST_xx`, where xx is the district number.
#[deed_fn]
fn dist_info(s: &StockRec, d: Val<i64>) -> Val<String> {
    let f = [
        s.s_dist_01,
        s.s_dist_02,
        s.s_dist_03,
        s.s_dist_04,
        s.s_dist_05,
        s.s_dist_06,
        s.s_dist_07,
        s.s_dist_08,
        s.s_dist_09,
        s.s_dist_10,
    ];
    let mut pick = f[9];
    for i in (0..9).rev() {
        pick = (d == (i as i64 + 1)).then_else(f[i], pick);
    }
    pick
}

#[deed]
pub fn new_order(world: &World<Tpcc>, req: NewOrderTx) -> Result<Placed, NewOrderRefuse> {
    let (w, d) = (req.w_id, req.d_id);
    let warehouse = world.expect(Warehouse::by_key(w), POPULATED);
    let district = world.expect(District::by_key((w, d)), POPULATED);
    let o_id = district.d_next_o_id;
    world.update(District::key(w, d), |dist| dist.d_next_o_id += 1);
    let customer = world.expect(Customer::by_key((w, d, req.c_id)), POPULATED);
    let mut all_local = lit(1i64);
    for l in req.lines.iter() {
        all_local = (l.supply_w_id == w).then_else(all_local, 0i64);
    }
    world.insert(PendingOrder::new().no_w_id(w).no_d_id(d).no_o_id(o_id));
    world.insert(
        Order::new()
            .o_w_id(w)
            .o_d_id(d)
            .o_id(o_id)
            .o_c_id(req.c_id)
            .o_entry_d(req.entry_d)
            .o_carrier_id(None::<i64>)
            .o_ol_cnt(req.lines.len())
            .o_all_local(all_local),
    );
    let mut sum = lit(0i64);
    for l in req.lines.iter() {
        let item = world.require(Article::key(l.i_id), NewOrderRefuse::ItemNotFound)?;
        let stock = world.expect(Stock::by_key((l.supply_w_id, l.i_id)).as_written(), POPULATED);
        let q = stock.s_quantity;
        let left = (q >= l.quantity + 10).then_else(q - l.quantity, q - l.quantity + 91);
        let remote = (l.supply_w_id == w).then_else(0i64, 1i64);
        let dist = dist_info(&stock, d);
        world.update(Stock::key(l.supply_w_id, l.i_id), |s| {
            s.s_quantity.set(left);
            s.s_ytd += l.quantity;
            s.s_order_cnt += 1;
            s.s_remote_cnt += remote;
        });
        let amount = l.quantity * item.i_price;
        sum = sum + amount;
        world.insert(
            OrderLine::new()
                .ol_w_id(w)
                .ol_d_id(d)
                .ol_o_id(o_id)
                .ol_number(l.number)
                .ol_i_id(l.i_id)
                .ol_supply_w_id(l.supply_w_id)
                .ol_delivery_d(None::<i64>)
                .ol_quantity(l.quantity)
                .ol_amount(amount)
                .ol_dist_info(dist),
        );
    }
    let total = sum * (10_000 - customer.c_discount) * (10_000 + warehouse.w_tax + district.d_tax) / 100_000_000;
    Ok(rec!(Placed { o_id, total }))
}

// ---------------------------------------------------------------- Payment (2.5.2.2)

#[derive(Request)]
pub struct PaymentTx {
    pub w_id: i64,
    pub d_id: i64,
    pub c_w_id: i64,
    pub c_d_id: i64,
    pub customer: CustomerBy,
    pub h_amount: i64,
    pub h_date: i64,
    /// the new HISTORY row's id
    pub h_id: HistoryId,
}

#[derive(Answer, Debug, PartialEq, Eq)]
pub struct Paid {
    pub c_id: i64,
    pub c_balance: i64,
}

/// The new C_DATA: "C_ID, C_D_ID, C_W_ID, D_ID, W_ID, and H_AMOUNT, are inserted at the left of the
/// C_DATA field .. discarding the bytes that are shifted out of the right side .. never exceeds 500
/// characters" (a hatch: text building).
#[opaque]
fn bc_data(c_id: i64, c_d_id: i64, c_w_id: i64, d_id: i64, w_id: i64, h_amount: i64, c_data: &str) -> String {
    let mut d = format!("{c_id} {c_d_id} {c_w_id} {d_id} {w_id} {h_amount}|{c_data}");
    d.truncate(500);
    d
}

/// "H_DATA is built by concatenating W_NAME and D_NAME separated by 4 spaces" (a hatch: text building).
#[opaque]
fn h_data(w_name: &str, d_name: &str) -> String {
    format!("{w_name}    {d_name}")
}

#[deed]
pub fn payment(world: &World<Tpcc>, req: PaymentTx) -> Result<Paid, CustomerRefuse> {
    let h = req.h_amount;
    let warehouse = world.expect(Warehouse::by_key(req.w_id), POPULATED);
    world.update(Warehouse::key(req.w_id), |w| w.w_ytd += h);
    let district = world.expect(District::by_key((req.w_id, req.d_id)), POPULATED);
    world.update(District::key(req.w_id, req.d_id), |d| d.d_ytd += h);
    let c = customer_by(world, req.c_w_id, req.c_d_id, req.customer).ok_or(CustomerRefuse::NoCustomer)?;
    let new_data = if c.c_credit == "BC" {
        Some(bc_data(c.c_id, c.c_d_id, c.c_w_id, req.d_id, req.w_id, h, c.c_data))
    } else {
        None
    };
    let (c_id, c_balance) = (c.c_id, c.c_balance - h);
    world.update(c, |cust| {
        cust.c_balance -= h;
        cust.c_ytd_payment += h;
        cust.c_payment_cnt += 1;
        if let Some(d) = new_data {
            cust.c_data.set(d);
        }
    });
    let hist_data = h_data(warehouse.w_name, district.d_name);
    world.insert(
        History::new()
            .h_id(req.h_id)
            .h_c_id(c_id)
            .h_c_d_id(req.c_d_id)
            .h_c_w_id(req.c_w_id)
            .h_d_id(req.d_id)
            .h_w_id(req.w_id)
            .h_date(req.h_date)
            .h_amount(h)
            .h_data(hist_data),
    );
    Ok(rec!(Paid { c_id, c_balance }))
}

// ---------------------------------------------------------------- Order-Status (2.6.2.2)

#[derive(Request)]
pub struct OrderStatusTx {
    pub w_id: i64,
    pub d_id: i64,
    pub customer: CustomerBy,
}

#[derive(Answer, Debug, PartialEq, Eq)]
pub struct Status {
    pub c_balance: i64,
    pub c_first: String,
    pub c_middle: String,
    pub c_last: String,
    pub o_id: Option<i64>,
    pub o_entry_d: Option<i64>,
    pub o_carrier_id: Option<i64>,
    pub line_count: i64,
}

#[deed]
pub fn order_status(world: &World<Tpcc>, req: OrderStatusTx) -> Result<Status, CustomerRefuse> {
    let (w, d) = (req.w_id, req.d_id);
    let c = customer_by(world, w, d, req.customer).ok_or(CustomerRefuse::NoCustomer)?;
    // "with the largest existing O_ID .. the most recent order placed by that customer"
    let latest = world.get(
        Order::filter(|o| o.o_w_id == w && o.o_d_id == d && o.o_c_id == c.c_id)
            .order_by(Order::o_id)
            .desc()
            .first(),
    );
    match latest {
        Some(o) => {
            let lines = world.get(OrderLine::filter(|l| l.ol_w_id == w && l.ol_d_id == d && l.ol_o_id == o.o_id));
            Ok(rec!(Status {
                c_balance: c.c_balance,
                c_first: c.c_first,
                c_middle: c.c_middle,
                c_last: c.c_last,
                o_id: o.o_id,
                o_entry_d: o.o_entry_d,
                o_carrier_id: o.o_carrier_id,
                line_count: lines.len(),
            }))
        }
        None => Ok(rec!(Status {
            c_balance: c.c_balance,
            c_first: c.c_first,
            c_middle: c.c_middle,
            c_last: c.c_last,
            o_id: None::<i64>,
            o_entry_d: None::<i64>,
            o_carrier_id: None::<i64>,
            line_count: 0i64,
        })),
    }
}

// ---------------------------------------------------------------- Delivery (2.7.4.2)

#[derive(Request)]
pub struct DeliveryTx {
    pub w_id: i64,
    pub o_carrier_id: i64,
    /// "the current system time": the request's time
    pub delivery_d: i64,
}

#[derive(Answer, Debug, PartialEq, Eq)]
pub struct Delivered {
    pub delivered: i64,
}

/// The districts of a warehouse (clause 4.3: ten).
pub const DISTRICTS: i64 = 10;

#[deed]
pub fn delivery(world: &World<Tpcc>, req: DeliveryTx) -> Result<Delivered, Never> {
    let w = req.w_id;
    let mut delivered = lit(0i64);
    for d in 1..=DISTRICTS { // TPC-C 2.7.4.2: 10 independent optional districts -> 2^10 = 1024 traced paths
        // "the row .. with the lowest NO_O_ID value is selected .. If no matching row is found, then
        // the delivery of an order for this district is skipped"
        if let Some(oldest) = world
            .get(PendingOrder::filter(|n| n.no_w_id == w && n.no_d_id == d))
            .first(PendingOrder::no_o_id)
        {
            let o_id = oldest.no_o_id;
            world.delete(oldest);
            let order = world.expect(Order::by_key((w, lit(d), o_id)), POPULATED);
            world.update(Order::key(w, d, o_id), |o| o.o_carrier_id.set(Some(req.o_carrier_id)));
            let lines = world.get(OrderLine::filter(|l| l.ol_w_id == w && l.ol_d_id == d && l.ol_o_id == o_id));
            let total = lines.sum(OrderLine::ol_amount);
            world.update(lines, |l| l.ol_delivery_d.set(Some(req.delivery_d)));
            world.update(Customer::key(w, d, order.o_c_id), |cust| {
                cust.c_balance += total;
                cust.c_delivery_cnt += 1;
            });
            delivered = delivered + 1;
        }
    }
    Ok(rec!(Delivered { delivered }))
}

// ---------------------------------------------------------------- Stock-Level (2.8.2.2)

#[derive(Request)]
pub struct StockLevelTx {
    pub w_id: i64,
    pub d_id: i64,
    pub threshold: i64,
}

#[derive(Answer, Debug, PartialEq, Eq)]
pub struct Low {
    pub low_stock: i64,
}

#[deed]
pub fn stock_level(world: &World<Tpcc>, req: StockLevelTx) -> Result<Low, Never> {
    let (w, d) = (req.w_id, req.d_id);
    let next = world.expect(District::by_key((w, d)), POPULATED).d_next_o_id;
    // "the items for 20 recent orders of the district"
    let recent = world.get(OrderLine::filter(|l| l.ol_w_id == w && l.ol_d_id == d && l.ol_o_id < next && l.ol_o_id >= next - 20));
    // The SQL reads the warehouse's stock under the threshold; the distinct items of both are
    // counted
    let low = world.get(Stock::filter(|s| s.s_w_id == w && s.s_quantity < req.threshold));
    let low_stock = low.filter(|s| recent.any(|l| l.ol_i_id == s.s_i_id)).len();
    Ok(rec!(Low { low_stock }))
}

app! {
    pub Tpcc {
        kinds: [Warehouse, District, Customer, History, PendingOrder, Order, OrderLine, Article, Stock],
        deeds: [new_order, payment, order_status, delivery, stock_level],
    }
}

/// The TPC-C catalog.
pub fn catalog() -> mithaq::inspect::Catalog {
    Tpcc::catalog()
}
