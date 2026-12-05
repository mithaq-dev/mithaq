//! Integration tests for Mithaq Round 5 DX Polish:
//! 1. `Cond` + `bool` unification in `Unify` / `UnifyTuple` + `#[deed_fn]` `Cond`/`Val<bool>` returns & params
//! 2. Bare `None` in `#[opaque]` calls (with plain Rust regression guards)
//! 3. `#[deed_fn]` `Sym<Req>` / `Sym<Item>` / `Result<Sym<Ans>, E>` ergonomics
//! 4. Panic payload + location capture on traced `Outcome::Broken` paths
//! 5. Handle API symmetry (`Whole::insert`/`insert_or_skip`, `Group::get(K::key(..))`, `&Sel` reuse)

use mithaq::inspect::{quiet_panics, run_once, set_mode, trace_paths, Mode, Outcome};
use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct Shop;

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccountId(pub i64);

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct OrderId(pub i64);

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct BadgeId(pub i64);

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct MediaId(pub i64);

#[derive(Finite, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Waiting,
    Uploading,
    Ready,
    Archived,
}

#[derive(Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    NoAccount,
    NoOrder,
    NoMedia,
    InvalidTransition,
    BadInput,
}

#[kind(in = Shop, stored_as = "accounts", ids = natural)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    #[key]
    pub id: AccountId,
    pub active: bool,
    pub balance: i64,
}

#[kind(in = Shop, stored_as = "media", ids = natural)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Media {
    #[key]
    pub id: MediaId,
    #[group]
    pub account_id: AccountId,
    pub status: Status,
    pub active: bool,
    pub score: i64,
}

#[kind(in = Shop, stored_as = "orders", ids = natural)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Order {
    #[key]
    pub id: OrderId,
    #[owner]
    #[reference(to = Account, enforced)]
    pub account_id: AccountId,
    pub price: i64,
    pub note: Option<String>,
}

#[kind(in = Shop, stored_as = "badges", ids = natural)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Badge {
    #[key]
    pub account_id: AccountId,
    #[key]
    pub badge_id: BadgeId,
    pub label: String,
}

// ===========================================================================
// Deliverable 1: Cond + bool unification + #[deed_fn] Cond/Val<bool> returns
// ===========================================================================

#[opaque]
pub fn status_rank(s: Status) -> i64 {
    match s {
        Status::Waiting => 0,
        Status::Uploading => 1,
        Status::Ready => 2,
        Status::Archived => 3,
    }
}

#[derive(Request)]
pub enum TransitionWord {
    Waiting,
    Ready,
    Archived,
}

#[derive(Request)]
pub struct TransitionReq {
    pub media: MediaId,
    pub word: TransitionWord,
    pub recoverable: bool,
}

#[derive(Answer, Debug, PartialEq, Eq)]
pub struct TransitionAns {
    pub allowed: bool,
    pub score: i64,
}

#[deed_fn]
pub fn can_advance_cond(
    word: Sym<TransitionWord>,
    is_recoverable: Cond,
    cur_status: Val<Status>,
) -> Cond {
    if cur_status == Status::Archived {
        return false;
    }
    match word {
        TransitionWordCase::Waiting => false,
        TransitionWordCase::Ready => {
            if is_recoverable {
                true
            } else {
                status_rank(Status::Ready) > status_rank(cur_status)
            }
        }
        TransitionWordCase::Archived => cur_status != Status::Waiting,
    }
}

#[deed_fn]
pub fn can_advance_val_bool(is_ready: Cond, allow_all: bool) -> Val<bool> {
    if allow_all {
        return true;
    }
    match allow_all {
        true => true,
        false => is_ready,
    }
}

#[deed_fn]
pub fn check_and_return_result(cur_status: Val<Status>, force: Cond) -> Result<Cond, Refuse> {
    if force {
        return Ok(true);
    }
    Ok(cur_status == Status::Ready)
}

#[deed]
pub fn advance_media(world: &World<Shop>, req: TransitionReq) -> Result<TransitionAns, Refuse> {
    let m = world.require(Media::key(req.media), Refuse::NoMedia)?;

    // Mix plain `false`, `true`, and `Cond` across nested `match` + `if` (prompt pattern).
    let can_transition = match req.word {
        TransitionWordCase::Waiting => false,
        TransitionWordCase::Ready => {
            if req.recoverable {
                true
            } else {
                status_rank(Status::Ready) > status_rank(m.status)
            }
        }
        TransitionWordCase::Archived => m.active,
    };

    // Reverse order (`Cond` first, plain `bool` second) in 2-arm `if`.
    let rev_flag = if req.recoverable { m.status == Status::Ready } else { false };

    // Tuple mixing `(Cond, i64)` with `(false, 0)` in both orders.
    let (tup_ok, tup_score) = if req.recoverable {
        (status_rank(m.status) > 0, m.score)
    } else {
        (false, 0)
    };
    let (tup_ok_rev, _) = if req.recoverable {
        (false, 0)
    } else {
        (m.active, m.score)
    };

    // Call #[deed_fn] taking `Cond` with plain `true`/`false` AND with `Cond`.
    let helper_plain = can_advance_cond(req.word, true, m.status);
    let helper_cond = can_advance_val_bool(can_transition, false);
    let helper_res = check_and_return_result(m.status, rev_flag)?;

    // Use unified `Cond` in `if`, `world.ensure`, and builder `.allowed(..)`.
    if can_transition && tup_ok && tup_ok_rev && helper_plain {
        world.ensure(helper_cond || helper_res, Refuse::InvalidTransition)?;
    }

    Ok(TransitionAns::new()
        .allowed(can_transition)
        .score(tup_score)
        .build())
}

// ===========================================================================
// Deliverable 2: Bare `None` in `#[opaque]` calls + plain Rust regressions
// ===========================================================================

#[opaque]
pub fn price_after(price: i64, pct_off: Option<i64>) -> i64 {
    match pct_off {
        Some(pct) => price - (price * pct / 100),
        None => price,
    }
}

#[opaque]
pub fn label_pair(base: &str, suffix: Option<String>, cap: Option<i64>) -> (String, i64) {
    let label = match suffix {
        Some(s) => format!("{base}-{s}"),
        None => base.to_string(),
    };
    (label, cap.unwrap_or(0))
}

fn plain_opt_fn(base: i64, extra: Option<i64>) -> i64 {
    base + extra.unwrap_or(0)
}

#[derive(Request)]
pub struct QuoteReq {
    pub account: AccountId,
    pub pct: i64,
    pub opt_pct: Option<i64>,
}

#[derive(Answer, Debug, PartialEq, Eq)]
pub struct QuoteAns {
    pub total: i64,
    pub label: String,
}

#[deed]
pub fn quote_order(world: &World<Shop>, req: QuoteReq) -> Result<QuoteAns, Refuse> {
    let acct = world.require(Account::key(req.account), Refuse::NoAccount)?;

    // Bare `None` in #[opaque] call (Val + literal first arg, single + tuple return, multiple Nones).
    let p_none = price_after(acct.balance, None);
    let p_lit_none = price_after(100, None);
    let p_some_val = price_after(acct.balance, Some(req.pct));
    let p_some_plain = price_after(acct.balance, Some(10));
    let p_opt_val = price_after(acct.balance, req.opt_pct);

    let (lbl_none, cap_none) = label_pair("plan", None, None);
    let (_lbl_some, cap_some) = label_pair("plan", Some("pro"), Some(50));

    // Plain Rust calls with bare `None` MUST keep working identically!
    let mut scratch: Option<i64> = Some(7);
    let prev = std::mem::replace(&mut scratch, None);
    let or_val = prev.or(None);
    let plain_sum = plain_opt_fn(3, None);
    let nested_some: Option<Option<i64>> = Some(None);
    let _ = (or_val, plain_sum, nested_some);

    Ok(QuoteAns::new()
        .total(p_none + p_lit_none + p_some_val + p_some_plain + p_opt_val + cap_none + cap_some)
        .label(lbl_none)
        .build())
}

// ===========================================================================
// Deliverable 3: `#[deed_fn]` `Sym<Req>` / `Sym<Item>` / `Result<Sym<Ans>, E>`
// ===========================================================================

#[derive(Item)]
pub struct OrderItem {
    pub order_id: OrderId,
    pub price: i64,
}

#[derive(Request)]
pub struct BatchOrderReq {
    pub account: AccountId,
    pub items: Vec<OrderItem>,
    pub default_note: Option<String>,
}

#[derive(Answer, Debug, PartialEq, Eq)]
pub struct BatchOrderAns {
    pub total: i64,
    pub first_status: Status,
}

#[deed_fn]
pub fn record_single_item(
    world: &World<Shop>,
    req: Sym<BatchOrderReq>,
    item: Sym<OrderItem>,
) -> Result<Sym<i64>, Refuse> {
    let orders = world.hold(Account::key(req.account)).owned::<Order>();
    orders.insert(
        Order::new()
            .id(item.order_id)
            .price(item.price)
            .note(req.default_note),
    );
    Ok(item.price)
}

#[deed_fn]
pub fn pick_status(_world: &World<Shop>, _req: Sym<BatchOrderReq>) -> Result<Sym<Status>, Refuse> {
    Ok(Status::Ready)
}

#[deed_fn]
pub fn build_batch_ans(
    world: &World<Shop>,
    req: Sym<BatchOrderReq>,
) -> Result<Sym<BatchOrderAns>, Refuse> {
    let mut total = Val::zero();
    for item in req.items {
        total += record_single_item(world, req, item)?;
    }
    let st = pick_status(world, req)?;
    Ok(rec!(BatchOrderAns { total, first_status: st }))
}

#[deed]
pub fn place_batch_order(world: &World<Shop>, req: BatchOrderReq) -> Result<BatchOrderAns, Refuse> {
    build_batch_ans(world, req)
}

// ===========================================================================
// Deliverable 4: Panicking deed path captures payload + location
// ===========================================================================

#[derive(Request)]
pub struct PanicReq {
    pub flag: bool,
}

#[deed]
pub fn always_panics(_world: &World<Shop>, req: PanicReq) -> Result<(), Refuse> {
    if req.flag {
        panic!("rank table missing entry");
    } else {
        panic!("dynamic failure code {}", 42);
    }
}

// ===========================================================================
// Deliverable 5: Handle API symmetry (`Whole`, `Group::get`, `&Sel` reuse)
// ===========================================================================

#[derive(Request)]
pub struct SymmetryReq {
    pub account: AccountId,
    pub media: MediaId,
    pub new_media: MediaId,
    pub order: OrderId,
    pub badge: BadgeId,
}

#[deed]
pub fn handle_symmetry(world: &World<Shop>, req: SymmetryReq) -> Result<i64, Refuse> {
    // 1. Whole<K>: insert, insert_or_skip, insert_or_same, all_match, Copy/Clone, &Whole Target.
    let whole_media = world.lock(Media::all());
    let _copy_whole = whole_media;
    let _all_ok = whole_media.all_match(|m| m.score >= 0);
    // `Whole<K>::get` reads one record by key, as `Group::get` does (bare id or `K::key(..)`)
    let _whole_by_query = whole_media.get(Media::key(req.media));
    let _whole_by_id = whole_media.get(req.media);
    whole_media.insert(
        Media::new()
            .id(req.new_media)
            .account_id(req.account)
            .status(Status::Waiting)
            .active(true)
            .score(1),
    );
    whole_media.insert_or_skip(
        Media::new()
            .id(req.media)
            .account_id(req.account)
            .status(Status::Ready)
            .active(true)
            .score(2),
    );
    whole_media.insert_or_same(
        Media::new()
            .id(req.media)
            .account_id(req.account)
            .status(Status::Ready)
            .active(true)
            .score(2),
    );

    // 2. Group<K>::get accepts BOTH bare id (`req.order`) AND `K::key(req.order)`!
    let orders = world.hold(Account::key(req.account)).owned::<Order>();
    let _by_id = orders.get(req.order);
    let _by_query = orders.get(Order::key(req.order));

    let media_grp = world.lock(Media::group(req.account));
    let _grp_by_id = media_grp.get(req.media);
    let _grp_by_query = media_grp.get(Media::key(req.media));

    // Composite key via `Badge::key(account, badge)` in `Group::get` (via `IntoKey` on `Query<K, One>`).
    let _ = Badge::key(req.account, req.badge);

    // 3. `Sel<K>::for_each` + `&Sel<K>` Target/Items reuse without moving `sel`!
    let sel = world.get(Media::filter(|m| m.account_id == req.account));
    sel.for_each(|m| {
        world.update(m, |r| r.score += 1);
    });
    // `sel` is still usable after `for_each` AND after `world.update(&sel, ..)`!
    world.update(&sel, |r| r.score += 2);
    let count = sel.len();

    // `world.lock_shared` works on key, group, and whole kind + `.filter(..)`.
    let shared_whole = world.lock_shared(Media::all());
    let shared_filtered = shared_whole.filter(|m| m.active);
    let active_count = shared_filtered.len();

    Ok(count + active_count)
}

app! {
    pub Shop {
        kinds: [Account, Media, Order, Badge],
        deeds: [advance_media, quote_order, place_batch_order, handle_symmetry],
    }
}

// ===========================================================================
// Tests
// ===========================================================================

#[test]
fn deliverable_1_cond_bool_unify_concrete_and_trace() {
    #[deed_fn]
    fn eval_cond_mix(flag: bool, recov: bool, cur: Val<Status>, word: Sym<TransitionWord>) -> (Cond, Cond, Cond, i64) {
        let can = match word {
            TransitionWordCase::Waiting => false,
            TransitionWordCase::Ready => {
                if recov {
                    true
                } else {
                    status_rank(Status::Ready) > status_rank(cur)
                }
            }
            TransitionWordCase::Archived => cur != Status::Waiting,
        };
        let rev = if flag { cur == Status::Ready } else { false };
        let (t_ok, t_n) = if flag {
            (status_rank(cur) > 0, 10i64)
        } else {
            (false, 0i64)
        };
        (can, rev, t_ok, t_n)
    }

    set_mode(Mode::Concrete);
    let r = run_once(|| {
        let req_wait = Req::new(TransitionWord::Waiting).sym();
        let req_ready = Req::new(TransitionWord::Ready).sym();
        let req_arch = Req::new(TransitionWord::Archived).sym();

        let (c1, r1, t1, n1) = eval_cond_mix(true, false, Status::Waiting, req_wait);
        assert_eq!(c1.concrete_value(), Some(false));
        assert_eq!(r1.concrete_value(), Some(false));
        assert_eq!(t1.concrete_value(), Some(false));
        assert_eq!(n1, 10);

        let (c2, _, _, _) = eval_cond_mix(true, false, Status::Uploading, req_ready);
        assert_eq!(c2.concrete_value(), Some(true));

        let (c3, _, _, _) = eval_cond_mix(true, false, Status::Ready, req_ready);
        assert_eq!(c3.concrete_value(), Some(false));

        let (c4, _, _, _) = eval_cond_mix(true, true, Status::Ready, req_ready);
        assert_eq!(c4.concrete_value(), Some(true));

        let (c5, r5, t5, n5) = eval_cond_mix(false, false, Status::Ready, req_arch);
        assert_eq!(c5.concrete_value(), Some(true));
        assert_eq!(r5.concrete_value(), Some(false));
        assert_eq!(t5.concrete_value(), Some(false));
        assert_eq!(n5, 0);

        // #[deed_fn] -> Cond and -> Val<bool> and -> Result<Cond, Refuse>
        assert_eq!(can_advance_cond(req_ready, false, Status::Archived).concrete_value(), Some(false));
        assert_eq!(can_advance_cond(req_ready, true, Status::Ready).concrete_value(), Some(true));
        assert_eq!(can_advance_cond(req_ready, false, Status::Uploading).concrete_value(), Some(true));
        assert_eq!(can_advance_val_bool(false, true).concrete_value(), Some(true));
        assert_eq!(can_advance_val_bool(true, false).concrete_value(), Some(true));
        assert_eq!(can_advance_val_bool(false, false).concrete_value(), Some(false));
        assert_eq!(
            check_and_return_result(Status::Waiting, true).unwrap().concrete_value(),
            Some(true)
        );
        assert_eq!(
            check_and_return_result(Status::Ready, false).unwrap().concrete_value(),
            Some(true)
        );
        assert_eq!(
            check_and_return_result(Status::Waiting, false).unwrap().concrete_value(),
            Some(false)
        );
    });
    set_mode(Mode::Trace);
    assert!(r.out.is_ok(), "concrete run failed: {:?}", r.out);

    let traced = trace_paths::<advance_media>(64);
    assert!(
        traced.paths.iter().any(|p| matches!(p.outcome, Outcome::Done { .. })),
        "advance_media should have committing paths"
    );
}

#[test]
fn deliverable_2_bare_none_in_opaque_concrete_and_trace() {
    #[deed_fn]
    fn eval_opaque_none(price: Val<i64>, pct: Val<i64>, opt_pct: Val<Option<i64>>) {
        let r1 = price_after(price, None);
        let r2 = price_after(100, None);
        let r3 = price_after(price, Some(pct));
        let r4 = price_after(price, Some(10));
        let r5 = price_after(price, opt_pct);
        assert_eq!(r1.concrete_value(), Some(200));
        assert_eq!(r2.concrete_value(), Some(100));
        assert_eq!(r3.concrete_value(), Some(150));
        assert_eq!(r4.concrete_value(), Some(180));
        assert_eq!(r5.concrete_value(), Some(160));

        let (l1, c1) = label_pair("plan", None, None);
        assert_eq!(l1.concrete_value().as_deref(), Some("plan"));
        assert_eq!(c1.concrete_value(), Some(0));

        let (l2, c2) = label_pair("plan", Some("pro"), Some(50));
        assert_eq!(l2.concrete_value().as_deref(), Some("plan-pro"));
        assert_eq!(c2.concrete_value(), Some(50));

        // Plain Rust calls with bare None work side by side.
        let mut x: Option<i64> = Some(9);
        let prev = std::mem::replace(&mut x, None);
        assert_eq!(prev, Some(9));
        assert_eq!(x, None);
        let or_v = x.or(None);
        assert_eq!(or_v, None);
        let plain_v = plain_opt_fn(5, None);
        assert_eq!(plain_v, 5);
        let nested: Option<Option<i64>> = Some(None);
        assert_eq!(nested, Some(None));
    }

    set_mode(Mode::Concrete);
    let r = run_once(|| {
        eval_opaque_none(200, 25, Some(20i64));
    });
    set_mode(Mode::Trace);
    assert!(r.out.is_ok(), "opaque bare None concrete run failed: {:?}", r.out);

    let traced = trace_paths::<quote_order>(32);
    assert!(
        traced.paths.iter().any(|p| matches!(p.outcome, Outcome::Done { .. })),
        "quote_order should trace cleanly"
    );
}

#[test]
fn deliverable_3_deed_fn_sym_ergonomics_traces() {
    let traced = trace_paths::<place_batch_order>(32);
    assert!(
        traced.paths.iter().any(|p| matches!(p.outcome, Outcome::Done { .. })),
        "place_batch_order should trace cleanly via Sym<Req>/Sym<Item>/Result<Sym<Ans>, E>"
    );
}

#[test]
fn deliverable_4_panic_payload_and_location_captured() {
    quiet_panics();
    let traced = trace_paths::<always_panics>(16);
    let _ = std::panic::take_hook();

    assert_eq!(traced.paths.len(), 2);
    let msgs: Vec<&str> = traced
        .paths
        .iter()
        .filter_map(|p| match &p.outcome {
            Outcome::Broken { message } => Some(message.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(msgs.len(), 2, "expected 2 broken paths: {msgs:?}");
    assert!(
        msgs.iter().any(|m| m.contains("rank table missing entry") && m.contains("dx_r5_polish.rs:")),
        "expected &str panic payload + location: {msgs:?}"
    );
    assert!(
        msgs.iter().any(|m| m.contains("dynamic failure code 42") && m.contains("dx_r5_polish.rs:")),
        "expected String panic payload + location: {msgs:?}"
    );
}

#[test]
fn deliverable_5_handle_symmetry_traces() {
    let traced = trace_paths::<handle_symmetry>(64);
    assert!(
        traced.paths.iter().any(|p| matches!(p.outcome, Outcome::Done { .. })),
        "handle_symmetry should trace cleanly"
    );
}
