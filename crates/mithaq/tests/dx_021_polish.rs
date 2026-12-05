//! Integration tests for Mithaq 0.2.1 Track 2 DX polish:
//! 1. Heterogeneous tuple branch unification (2- through 6-tuples)
//! 2. `OwnedSel::first()` parity (+ `order_by`/`desc`/`limit`/`first_by`/`last_by`)
//! 3. `#[deed_fn]` `Val<T>` -> `impl IntoVal<T>` argument ergonomics
//! 4. `#[derive(Request)]` / `#[derive(Item)]` structural completeness (enum-variant `Vec`,
//!    `Option<Vec<I>>`, nested structs with `Vec`, `#[derive(Item)]` with nested structs/enums)

use mithaq::inspect::{run_once, set_mode, Mode};
use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct Hub;

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemberId(pub i64);

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct VaultId(pub i64);

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct EntryId(pub i64);

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct CouponId(pub i64);

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct ItemId(pub i64);

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct UploadId(pub i64);

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[stored(arithmetic)]
pub struct Cents(pub i64);

#[derive(Finite, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Active,
    Paused,
    Closed,
}

#[derive(Finite, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tier {
    Vip,
    Member,
    Trial,
    Guest,
}

#[derive(Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    NoMember,
    NoCoupon,
    NoVault,
    NoEntry,
    BadInput,
}

#[kind(in = Hub, stored_as = "members", ids = natural)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    #[key]
    pub id: MemberId,
    pub label: String,
    pub score: i64,
    pub balance: Cents,
    pub active: bool,
    pub status: Status,
}

#[kind(in = Hub, stored_as = "coupons", ids = natural)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Coupon {
    #[key]
    pub id: CouponId,
    #[unique]
    pub code: String,
    pub percent_off: i64,
}

#[kind(in = Hub, stored_as = "vaults", ids = natural)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Vault {
    #[key]
    pub id: VaultId,
    pub name: String,
}

#[kind(in = Hub, stored_as = "entries", ids = natural)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    #[key]
    pub id: EntryId,
    #[owner]
    #[reference(to = Vault, enforced)]
    pub vault_id: VaultId,
    pub score: i64,
    pub active: bool,
}

// ===========================================================================
// Deliverable 1: Tuple Unify (2- through 6-tuples, both orders, nested, plain)
// ===========================================================================

#[derive(Request)]
pub struct TupleReq {
    pub member: MemberId,
    pub coupon: Option<String>,
    pub flag: bool,
    pub flag2: bool,
    pub tier: Tier,
    pub raw_kind: i64,
}

#[derive(Answer, Debug, PartialEq, Eq)]
pub struct TupleAns {
    pub coupon_id: Option<CouponId>,
    pub coupon_code: Option<String>,
    pub applied: bool,
    pub pct: i64,
    pub score: i64,
    pub label: String,
    pub wide_sum: i64,
}

#[deed]
pub fn tuple_branches(world: &World<Hub>, req: TupleReq) -> Result<TupleAns, Refuse> {
    let m = world.require(Member::key(req.member), Refuse::NoMember)?;

    // 4-tuple: Some arm first, None arm second (exact shape from prompt).
    let (opt_id, opt_code, applied, pct) = match req.coupon {
        Some(code) => {
            let c = world.require(Coupon::by_code(code), Refuse::NoCoupon)?;
            (Some(c.id), Some(c.code), true, c.percent_off)
        }
        None => (None, None, false, 0),
    };

    // Reversed order: None arm first, Some arm second (3-tuple).
    let (_rev_id, _rev_flag, rev_pct) = match req.coupon {
        None => (None, false, 0),
        Some(code) => {
            let c = world.require(Coupon::by_code(code), Refuse::NoCoupon)?;
            (Some(c.id), true, c.percent_off)
        }
    };

    // 2-tuple: (Val<i64>, Val<String>) vs (0, "anon") — both orders.
    let (s1, l1) = if req.flag { (m.score, m.label) } else { (0, "anon") };
    let (s2, _l2) = if req.flag { (0, "anon") } else { (m.score, m.label) };

    // Nested if/else returning 2-tuples.
    let (ns, _nl) = if req.flag {
        if req.flag2 {
            (m.score, m.label)
        } else {
            (10, "mid")
        }
    } else {
        (0, "none")
    };

    // Plain Rust tuple match must still produce plain Rust types `(usize, &str)`.
    let plain_pick: (usize, &str) = match req.flag {
        true => (1usize, "a"),
        false => (2usize, "b"),
    };
    let _plain_len: usize = plain_pick.0 + plain_pick.1.len();

    // 5-tuple across 3+ arms (`coalesce_tuple`).
    let (a5, b5, c5, d5, e5) = match req.tier {
        Tier::Vip => (m.score, m.label, true, Cents(100), Status::Active),
        Tier::Member => (50, "member", true, m.balance, Status::Active),
        Tier::Trial => (10, "trial", false, Cents(0), m.status),
        Tier::Guest => (0, "guest", false, Cents(0), Status::Closed),
    };
    let _ = (b5, c5, d5, e5);

    // 6-tuple across 2 arms (`branch_tuple`).
    let (k1, k2, k3, k4, k5, k6) = if req.flag2 {
        (m.score, 1, m.label, true, m.balance, Status::Active)
    } else {
        (0, m.score, "fallback", m.active, Cents(5), m.status)
    };
    let _ = (k3, k4, k5, k6);

    Ok(TupleAns::new()
        .coupon_id(opt_id)
        .coupon_code(opt_code)
        .applied(applied)
        .pct(pct + rev_pct)
        .score(s1 + s2 + ns)
        .label(l1)
        .wide_sum(a5 + k1 + k2)
        .build())
}

// ===========================================================================
// Deliverable 2: OwnedSel::first() parity with Query::first()
// ===========================================================================

#[derive(Request)]
pub struct VaultPickReq {
    pub vault: VaultId,
    pub min_score: i64,
}

#[deed]
pub fn owned_sel_first_ops(world: &World<Hub>, req: VaultPickReq) -> Result<i64, Refuse> {
    let entries = world.hold(Vault::key(req.vault)).owned::<Entry>();

    // 0-argument `OwnedSel::first()` on filtered owned selection.
    let active = entries.filter(|e| e.active && e.score >= req.min_score);
    let any_first = active.first();

    // Ordered `OwnedSel::order_by(..).desc().first()` + `first_by` + `last_by` + `limit`.
    let best = active.order_by(Entry::score).desc().first();
    let lowest = active.first_by(Entry::score);
    let highest = active.last_by(Entry::score);
    let _top_two = active.order_by(Entry::score).desc().limit(2);

    if let Some(e) = any_first {
        // Pinned handle can be updated directly even though Entry is `#[owner]`.
        world.update(e, |r| r.score += 1);
    }

    let b = best.map(|r| r.score).unwrap_or(0);
    let l = lowest.map(|r| r.score).unwrap_or(0);
    let h = highest.map(|r| r.score).unwrap_or(0);
    Ok(b + h - l)
}

// ===========================================================================
// Deliverable 3: #[deed_fn] Val<T> argument ergonomics
// ===========================================================================

#[deed_fn]
pub fn award_period(
    world: &World<Hub>,
    member: Val<MemberId>,
    period_key: Val<String>,
    score: Val<i64>,
    flag: Val<bool>,
    status: Val<Status>,
    bonus: Val<Cents>,
) -> Result<Val<i64>, Refuse> {
    let m = world.require(Member::key(member), Refuse::NoMember)?;
    world.ensure(m.status == status, Refuse::BadInput)?;
    let add = if flag { score + 1 } else { score };
    world.update(m, |r| {
        r.label.set(period_key);
        r.score += add;
        r.balance += bonus;
    });
    Ok(add)
}

#[deed_fn]
pub fn bump_mut(mut acc: Val<i64>, delta: Val<i64>) -> Val<i64> {
    acc += delta;
    acc
}

/// Generic `#[deed_fn]` with an unrelated generic parameter `E`: concrete `Val<String>` still
/// gets `IntoVal<String>` ergonomics, while `Val<T>` over a generic `T` stays `Val<T>`.
#[deed_fn]
pub fn require_label_with_err<E>(
    world: &World<Hub>,
    member: Val<MemberId>,
    expected_label: Val<String>,
    err: E,
) -> Result<Rec<Member>, E> {
    let m = world.require(Member::key(member), err)?;
    let _ = expected_label;
    Ok(m)
}

#[deed_fn]
pub fn clamp_ordered<T: Ordered>(v: Val<T>, hi: Val<T>) -> Val<T> {
    if v > hi { hi } else { v }
}

#[deed_fn]
pub fn check_with_lifetime<'a>(
    world: &'a World<Hub>,
    member: Val<MemberId>,
    expected_label: Val<String>,
) -> Result<Rec<Member>, Refuse> {
    let m = world.require(Member::key(member), Refuse::NoMember)?;
    world.ensure(m.label == expected_label, Refuse::BadInput)?;
    Ok(m)
}

/// Unbounded generic `Val<T>` must continue to compile without requiring `IntoVal<T>`.
#[deed_fn]
pub fn passthrough_unbounded<T>(x: Val<T>) -> Val<T> {
    x
}

pub struct MemberGuard {
    rec: Rec<Member>,
}

impl MemberGuard {
    #[deed_fn]
    pub fn settle(self, world: &World<Hub>, tag: Val<String>, delta: Val<Cents>) {
        world.update(self.rec, |m| {
            m.label.set(tag);
            m.balance += delta;
        });
    }
}

#[derive(Request)]
pub struct AwardReq {
    pub member: MemberId,
    pub period: String,
    pub bonus: Cents,
}

#[deed]
pub fn deed_fn_ergonomics(world: &World<Hub>, req: AwardReq) -> Result<i64, Refuse> {
    // Call with plain Rust literals (&str, i64, bool, Finite enum, Stored newtype).
    let a = award_period(world, req.member, "alltime", 10, false, Status::Active, Cents(5))?;
    // Call with Val<T> values directly.
    let b = award_period(world, req.member, req.period, a, true, Status::Active, req.bonus)?;
    // Call pure helper with `mut` parameter using literals and Vals.
    let c = bump_mut(0, 5);
    let d = bump_mut(c, b);
    // Generic `#[deed_fn]` with an unrelated generic `E` still accepts plain `"alltime"`!
    let _m_checked = require_label_with_err(world, req.member, "alltime", Refuse::NoMember)?;
    // Generic `Val<T>` helper keeps unambiguous type inference.
    let _clamped = clamp_ordered(req.bonus, Val::from(Cents(100)));
    // Unbounded generic helper.
    let d2 = passthrough_unbounded(d);
    // Lifetime helper with plain &str literal.
    let rec = check_with_lifetime(world, req.member, "alltime")?;
    // Method #[deed_fn] called with plain &str and Cents literals.
    let guard = MemberGuard { rec };
    guard.settle(world, "settled", Cents(1));
    Ok(d2)
}

// ===========================================================================
// Deliverable 4: #[derive(Request)] & #[derive(Item)] structural completeness
// ===========================================================================

#[derive(Request)]
pub struct LineMeta {
    pub note: Option<String>,
    pub status: Status,
    pub price: Cents,
}

#[derive(Item)]
pub struct RichLine {
    pub item_id: ItemId,
    pub qty: i64,
    pub meta: LineMeta,
}

#[derive(Item)]
pub enum LineAction {
    Add { item: ItemId, qty: i64 },
    Remove(ItemId),
    Clear,
}

#[derive(Request)]
pub struct UploadSpec {
    pub upload: UploadId,
    pub title: String,
    pub tags: Vec<String>,
}

#[derive(Request)]
pub enum Source {
    Bank(Vec<ItemId>),
    Uploaded(UploadSpec),
    Empty,
}

#[derive(Request)]
pub struct BundleReq {
    pub member: MemberId,
    pub source: Source,
    pub extra: Option<Vec<RichLine>>,
    pub actions: Vec<LineAction>,
    pub opt_ids: Vec<Option<ItemId>>,
}

#[deed]
pub fn process_bundle(world: &World<Hub>, req: BundleReq) -> Result<i64, Refuse> {
    let m = world.require(Member::key(req.member), Refuse::NoMember)?;
    let mut total = Val::zero();

    // `req.source` is Copy even though `Source` contains `Vec<ItemId>` and `UploadSpec` with `Vec<String>`!
    let _copy_check = req.source;
    match req.source {
        SourceCase::Bank(ids) => {
            total += ids.len();
            for _id in ids {
                total += 1;
            }
        }
        SourceCase::Uploaded(spec) => {
            world.ensure(spec.title != "", Refuse::BadInput)?;
            total += spec.tags.len();
            for _tag in spec.tags {
                total += 1;
            }
        }
        SourceCase::Empty => {}
    }

    if let Some(lines) = req.extra {
        for line in lines {
            if line.meta.status == Status::Active {
                total += line.qty;
            }
        }
    }

    for action in req.actions {
        match action {
            LineActionCase::Add { item: _, qty } => total += qty,
            LineActionCase::Remove(_) => total -= 1,
            LineActionCase::Clear => {}
        }
    }

    for opt in req.opt_ids {
        if let Some(_id) = opt {
            total += 1;
        }
    }

    world.update(m, |r| r.score += total);
    Ok(total)
}

app! {
    pub Hub {
        kinds: [Member, Coupon, Vault, Entry],
        deeds: [tuple_branches, owned_sel_first_ops, deed_fn_ergonomics, process_bundle],
    }
}

// ===========================================================================
// Tests
// ===========================================================================

#[test]
fn catalog_traces_all_four_deliverables() {
    let cat = Hub::catalog();
    assert_eq!(cat.deeds.len(), 4);
    for d in &cat.deeds {
        let trace = (d.trace)();
        assert!(
            !trace.paths.is_empty(),
            "deed `{}` should trace at least one path",
            d.name
        );
    }
}

#[test]
fn tuple_unify_concrete_evaluation_all_arities() {
    #[deed_fn]
    fn eval_tuples(
        flag: bool,
        tier: Tier,
        v_i: Val<i64>,
        v_s: Val<String>,
        v_id: Val<CouponId>,
        v_c: Val<Cents>,
        v_st: Val<Status>,
    ) {
        // 2-tuple both orders
        let (a2, b2) = if flag { (v_i, v_s) } else { (0, "anon") };
        assert_eq!(a2.concrete_value(), Some(if flag { 42 } else { 0 }));
        assert_eq!(b2.concrete_value().as_deref(), Some(if flag { "hello" } else { "anon" }));

        let (a2r, b2r) = if flag { (0, "anon") } else { (v_i, v_s) };
        assert_eq!(a2r.concrete_value(), Some(if flag { 0 } else { 42 }));
        assert_eq!(b2r.concrete_value().as_deref(), Some(if flag { "anon" } else { "hello" }));

        // 3-tuple: (Some(Val<Id>), bool, Val<i64>) vs (None, bool, i64) — both orders!
        let (id3, f3, n3) = if flag { (Some(v_id), true, v_i) } else { (None, false, 0) };
        assert_eq!(id3.and_then(|x| x.concrete_value()), if flag { Some(CouponId(7)) } else { None });
        assert_eq!(f3, flag);
        assert_eq!(n3.concrete_value(), Some(if flag { 42 } else { 0 }));

        let (id3r, f3r, n3r) = if flag { (None, false, 0) } else { (Some(v_id), true, v_i) };
        assert_eq!(id3r.and_then(|x| x.concrete_value()), if flag { None } else { Some(CouponId(7)) });
        assert_eq!(f3r, !flag);
        assert_eq!(n3r.concrete_value(), Some(if flag { 0 } else { 42 }));

        // 4-tuple: (Some(id), Some(code), true, pct) vs (None, None, false, 0) — both orders!
        let (id4, code4, ok4, pct4) = if flag {
            (Some(v_id), Some(v_s), true, v_i)
        } else {
            (None, None, false, 0)
        };
        assert_eq!(id4.and_then(|x| x.concrete_value()), if flag { Some(CouponId(7)) } else { None });
        assert_eq!(code4.and_then(|x| x.concrete_value()).as_deref(), if flag { Some("hello") } else { None });
        assert_eq!(ok4, flag);
        assert_eq!(pct4.concrete_value(), Some(if flag { 42 } else { 0 }));

        // Plain Rust tuple match stays plain `(usize, &str)`.
        let plain: (usize, &str) = match flag {
            true => (1usize, "a"),
            false => (2usize, "b"),
        };
        assert_eq!(plain, if flag { (1usize, "a") } else { (2usize, "b") });

        // 5-tuple across 4 arms (`coalesce_tuple`).
        let (a5, b5, c5, d5, e5) = match tier {
            Tier::Vip => (v_i, v_s, true, v_c, v_st),
            Tier::Member => (50, "member", true, Cents(10), Status::Active),
            Tier::Trial => (10, "trial", false, Cents(0), Status::Paused),
            Tier::Guest => (0, "guest", false, Cents(0), Status::Closed),
        };
        match tier {
            Tier::Vip => {
                assert_eq!(a5.concrete_value(), Some(42));
                assert_eq!(b5.concrete_value().as_deref(), Some("hello"));
                assert!(c5);
                assert_eq!(d5.concrete_value(), Some(Cents(25)));
                assert_eq!(e5.concrete_value(), Some(Status::Active));
            }
            Tier::Guest => {
                assert_eq!(a5.concrete_value(), Some(0));
                assert_eq!(b5.concrete_value().as_deref(), Some("guest"));
                assert!(!c5);
                assert_eq!(d5.concrete_value(), Some(Cents(0)));
                assert_eq!(e5.concrete_value(), Some(Status::Closed));
            }
            _ => {}
        }

        // 6-tuple with interleaved Val and plain elements across both arms.
        let (k1, k2, k3, k4, k5, k6) = if flag {
            (v_i, 9, v_s, true, v_c, Status::Paused)
        } else {
            (0, v_i, "fallback", mithaq::lit(false), Cents(5), v_st)
        };
        assert_eq!(k1.concrete_value(), Some(if flag { 42 } else { 0 }));
        assert_eq!(k2.concrete_value(), Some(if flag { 9 } else { 42 }));
        assert_eq!(k3.concrete_value().as_deref(), Some(if flag { "hello" } else { "fallback" }));
        assert_eq!(k4.concrete_value(), Some(flag));
        assert_eq!(k5.concrete_value(), Some(if flag { Cents(25) } else { Cents(5) }));
        assert_eq!(k6.concrete_value(), Some(if flag { Status::Paused } else { Status::Active }));
    }

    set_mode(Mode::Concrete);
    let r = run_once(|| {
        eval_tuples(true, Tier::Vip, 42, "hello", CouponId(7), Cents(25), Status::Active);
        eval_tuples(false, Tier::Guest, 42, "hello", CouponId(7), Cents(25), Status::Active);
    });
    set_mode(Mode::Trace);
    assert!(r.out.is_ok());
}

#[test]
fn deed_fn_helpers_evaluate_concretely() {
    set_mode(Mode::Concrete);
    let r = run_once(|| {
        assert_eq!(bump_mut(10, 5).concrete_value(), Some(15));
        assert_eq!(bump_mut(mithaq::lit(10), 5).concrete_value(), Some(15));
        assert_eq!(
            clamp_ordered(mithaq::lit(Cents(120)), mithaq::lit(Cents(100))).concrete_value(),
            Some(Cents(100))
        );
        assert_eq!(
            clamp_ordered(mithaq::lit(Cents(40)), mithaq::lit(Cents(100))).concrete_value(),
            Some(Cents(40))
        );
        assert_eq!(passthrough_unbounded(mithaq::lit(99i64)).concrete_value(), Some(99));
    });
    set_mode(Mode::Trace);
    assert!(r.out.is_ok());
}

#[test]
fn request_and_item_structural_slots_and_concrete_roundtrip() {
    // 1. Verify slot names: Ty::Raw list slots inside enum variants and Option<Vec<I>> have NO `?` suffix!
    let names = Req::<BundleReq>::input_names();
    assert!(names.contains(&"source.case"), "missing enum case slot: {names:?}");
    assert!(names.contains(&"source.bank.0"), "list slot in enum variant must not have `?`: {names:?}");
    assert!(
        names.contains(&"source.uploaded.0.tags"),
        "nested struct list slot in enum variant must not have `?`: {names:?}"
    );
    assert!(names.contains(&"source.uploaded.0.title?"), "scalar slot in enum variant keeps `?`: {names:?}");
    assert!(names.contains(&"extra.present"), "Option<Vec<I>> has presence slot: {names:?}");
    assert!(names.contains(&"extra.value"), "Option<Vec<I>> list slot must not have `?`: {names:?}");
    assert!(names.contains(&"actions"), "Vec<DataEnum> slot: {names:?}");
    assert!(names.contains(&"opt_ids"), "Vec<Option<Id>> slot: {names:?}");

    // 2. Verify concrete round-trip for Bank(Vec<ItemId>) + Some(Vec<RichLine>) + Vec<LineAction> + Vec<Option<ItemId>>.
    let req1 = Req::new(BundleReq {
        member: MemberId(1),
        source: Source::Bank(vec![ItemId(10), ItemId(20), ItemId(30)]),
        extra: Some(vec![
            RichLine {
                item_id: ItemId(100),
                qty: 3,
                meta: LineMeta { note: Some("first".into()), status: Status::Active, price: Cents(50) },
            },
            RichLine {
                item_id: ItemId(200),
                qty: 7,
                meta: LineMeta { note: None, status: Status::Paused, price: Cents(80) },
            },
        ]),
        actions: vec![
            LineAction::Add { item: ItemId(1), qty: 4 },
            LineAction::Remove(ItemId(2)),
            LineAction::Clear,
        ],
        opt_ids: vec![Some(ItemId(5)), None, Some(ItemId(6))],
    });

    set_mode(Mode::Concrete);
    let r1 = run_once(|| {
        let sym = req1.sym();
        // Copy works on BundleReqSym!
        let sym_copy = sym;
        match sym_copy.source.case_for_test() {
            SourceCase::Bank(ids) => {
                assert_eq!(ids.len().concrete_value(), Some(3));
                let collected: Vec<ItemId> = ids.into_iter().map(|v| v.concrete_value().unwrap()).collect();
                assert_eq!(collected, vec![ItemId(10), ItemId(20), ItemId(30)]);
            }
            _ => panic!("expected SourceCase::Bank"),
        }
        let extra_list = mithaq::ops::CaseOp::op_case(sym.extra).expect("extra should be Some");
        assert_eq!(extra_list.len().concrete_value(), Some(2));
        let lines: Vec<_> = extra_list.into_iter().collect();
        assert_eq!(lines[0].item_id.concrete_value(), Some(ItemId(100)));
        assert_eq!(lines[0].qty.concrete_value(), Some(3));
        assert_eq!(lines[0].meta.note.concrete_value(), Some(Some("first".to_string())));
        assert_eq!(lines[0].meta.status.concrete_value(), Some(Status::Active));
        assert_eq!(lines[0].meta.price.concrete_value(), Some(Cents(50)));
        assert_eq!(lines[1].item_id.concrete_value(), Some(ItemId(200)));
        assert_eq!(lines[1].meta.note.concrete_value(), Some(None));
        assert_eq!(lines[1].meta.status.concrete_value(), Some(Status::Paused));

        let actions: Vec<_> = sym.actions.into_iter().collect();
        assert_eq!(actions.len(), 3);
        match mithaq::ops::CaseOp::op_case(actions[0]) {
            LineActionCase::Add { item, qty } => {
                assert_eq!(item.concrete_value(), Some(ItemId(1)));
                assert_eq!(qty.concrete_value(), Some(4));
            }
            _ => panic!("expected Add"),
        }
        match mithaq::ops::CaseOp::op_case(actions[1]) {
            LineActionCase::Remove(item) => assert_eq!(item.concrete_value(), Some(ItemId(2))),
            _ => panic!("expected Remove"),
        }
        assert!(matches!(mithaq::ops::CaseOp::op_case(actions[2]), LineActionCase::Clear));

        let opt_ids: Vec<_> = sym.opt_ids.into_iter().map(|v| v.concrete_value().unwrap()).collect();
        assert_eq!(opt_ids, vec![Some(ItemId(5)), None, Some(ItemId(6))]);
    });
    assert!(r1.out.is_ok());

    // 3. Verify concrete round-trip for Uploaded(UploadSpec { tags: Vec<String> }) + extra: None.
    let req2 = Req::new(BundleReq {
        member: MemberId(2),
        source: Source::Uploaded(UploadSpec {
            upload: UploadId(99),
            title: "deck".into(),
            tags: vec!["alpha".into(), "beta".into()],
        }),
        extra: None,
        actions: vec![],
        opt_ids: vec![],
    });
    let r2 = run_once(|| {
        let sym = req2.sym();
        match sym.source.case_for_test() {
            SourceCase::Uploaded(spec) => {
                assert_eq!(spec.upload.concrete_value(), Some(UploadId(99)));
                assert_eq!(spec.title.concrete_value().as_deref(), Some("deck"));
                assert_eq!(spec.tags.len().concrete_value(), Some(2));
                let tags: Vec<String> = spec.tags.into_iter().map(|v| v.concrete_value().unwrap()).collect();
                assert_eq!(tags, vec!["alpha".to_string(), "beta".to_string()]);
            }
            _ => panic!("expected SourceCase::Uploaded"),
        }
        assert!(mithaq::ops::CaseOp::op_case(sym.extra).is_none());
        assert_eq!(sym.actions.len().concrete_value(), Some(0));
        assert_eq!(sym.opt_ids.len().concrete_value(), Some(0));
    });
    set_mode(Mode::Trace);
    assert!(r2.out.is_ok());

    // 4. Verify deed tracing of `process_bundle` explores enum-variant lists and optional lists cleanly.
    let traced = mithaq::inspect::trace_paths::<process_bundle>(64);
    assert!(!traced.paths.is_empty(), "process_bundle should produce traced paths");
    let rendered = format!("{:?}", traced.paths);
    assert!(rendered.contains("source.case"), "trace should ask source.case");
    assert!(rendered.contains("source.bank.0"), "trace should reference Bank variant list");
    assert!(
        rendered.contains("source.uploaded.0.tags"),
        "trace should reference nested Uploaded tags list"
    );
    assert!(rendered.contains("extra.present"), "trace should ask extra.present");
    assert!(rendered.contains("extra.value[*]"), "trace should reference optional list items");
    assert!(rendered.contains("actions[*].case"), "trace should reference Vec<DataEnum> case");
    assert!(rendered.contains("opt_ids[*]?"), "trace should reference Vec<Option<ItemId>> items");
}

trait CaseTestExt: mithaq::ops::CaseOp + Sized {
    fn case_for_test(self) -> Self::Output {
        self.op_case()
    }
}
impl<T: mithaq::ops::CaseOp> CaseTestExt for T {}

#[test]
fn owned_sel_first_concrete_empty_and_multi_row() {
    use mithaq::inspect::{run_concrete, CSnap, RecVals, Value};
    use std::collections::HashMap;
    use std::rc::Rc;

    // Discover the site key that `owned_sel_first_ops` reads for `entries.filter(...)`.
    let traced = mithaq::inspect::trace_paths::<owned_sel_first_ops>(32);
    let site_keys: Vec<String> = traced
        .paths
        .iter()
        .flat_map(|p| p.asked.iter())
        .filter_map(|a| match &a.atom {
            mithaq::inspect::Atom::NonEmpty(sel) if sel.kind == "Entry" => Some(sel.site.clone()),
            _ => None,
        })
        .collect();
    assert!(!site_keys.is_empty(), "expected Entry selection sites in trace");

    let make_row = |id: i64, vault: i64, score: i64, active: bool| -> RecVals {
        let mut m = HashMap::new();
        m.insert("id".to_string(), Value::Int(id));
        m.insert("vault_id".to_string(), Value::Int(vault));
        m.insert("score".to_string(), Value::Int(score));
        m.insert("active".to_string(), Value::Bool(active));
        Rc::new(m)
    };

    // Case 1: 0 matching entries -> returns 0 + 0 - 0 = 0, no writes.
    let mut snap_empty = CSnap::default();
    for sk in &site_keys {
        snap_empty.sites.insert(sk.clone(), (Rc::new(vec![]), vec![]));
    }
    let req = Req::new(VaultPickReq { vault: VaultId(1), min_score: 10 });
    let r_empty = run_concrete::<owned_sel_first_ops>(&req, Rc::new(snap_empty));
    let ans_empty = r_empty.out.expect("concrete empty run ok").expect("deed ok");
    assert_eq!(ans_empty.plain(), 0);
    assert!(r_empty.writes.is_empty());

    // Case 2: 3 matching entries (scores 20, 50, 35) -> `OwnedSel::first()` does NOT panic on >1 rows;
    // `order_by(Entry::score).desc().first()` = 50, `last_by` = 50, `first_by` = 20 => 50 + 50 - 20 = 80.
    let rows = Rc::new(vec![
        make_row(1, 1, 20, true),
        make_row(2, 1, 50, true),
        make_row(3, 1, 35, true),
    ]);
    let mut snap_multi = CSnap::default();
    for sk in &site_keys {
        snap_multi.sites.insert(sk.clone(), (rows.clone(), vec![]));
    }
    let r_multi = run_concrete::<owned_sel_first_ops>(&req, Rc::new(snap_multi));
    let ans_multi = r_multi.out.expect("concrete multi-row run ok").expect("deed ok");
    assert_eq!(ans_multi.plain(), 80);
    assert_eq!(r_multi.writes.len(), 1, "pinned handle from OwnedSel::first() wrote one update");
}
