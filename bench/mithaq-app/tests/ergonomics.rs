//! Integration & `mithaq-check` tests for Mithaq 0.2 ergonomics:
//! 1. Nullable `#[unique]` `K::by_<field>` with guarded presence (`world.get(...).ok_or(...)?`).
//! 2. Richer `#[derive(Request)]`: `Option<NestedRequest>`, `Option<Option<T>>`, `[T; N]` for
//!    `#[derive(Stored)]` newtypes, and `Clone`/`Copy` data-enum `Sym`.
//! 3. `Val<Option<T>>` comparisons, builder `.field(None)` without turbofish, `Val::from(bool)`,
//!    plain `Finite` / scalar returns (`Ok(Status::Active)`), expressions inside `rec!(...)`,
//!    `Instant` arithmetic helpers, and `#[kind]` fields literally named `key`.
//! 4. `OwnedSel<C>` filtered bulk delete & update on `#[owner]` kinds.

use mithaq::prelude::*;
use mithaq_pg::prelude::*;

fn checker_accepts(what: &str, batch: &str) -> usize {
    let checker = mithaq_cli::checker_path().expect("mithaq-check (lean/.lake/build/bin)");
    let verdicts = mithaq_cli::check_batch(&checker, batch).expect("mithaq-check runs");
    let bad: Vec<_> = verdicts
        .iter()
        .filter(|v| v.get("ok").and_then(|b| b.as_bool()) != Some(true))
        .collect();
    let refusals: Vec<String> = bad
        .iter()
        .map(|v| {
            let id = v.get("id").and_then(|s| s.as_str()).unwrap_or("?");
            let rs: Vec<String> = v
                .get("refusals")
                .and_then(|r| r.as_array())
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(|r| r.to_string())
                .collect();
            format!("{id}:\n  {}", rs.join("\n  "))
        })
        .collect();
    assert!(
        bad.is_empty(),
        "{what}: mithaq-check refused {} of {}:\n{}\n--- MIQ ---\n{batch}",
        bad.len(),
        verdicts.len(),
        refusals.join("\n")
    );
    verdicts.len()
}

fn export_and_check(
    what: &str,
    cat: &mithaq::inspect::Catalog,
    dep: &mithaq_planner::Deployment,
) -> (usize, usize, mithaq_cli::Exported) {
    let ex = cat
        .with_registry(|| mithaq_cli::export(cat, dep))
        .unwrap_or_else(|e| panic!("{what}: export: {e:#?}"));
    let whole = checker_accepts(&format!("{what} whole"), &ex.whole);
    (ex.deeds.len(), whole, ex)
}

// ===========================================================================
// 1. Nullable #[unique] Account::by_handle with world.get(...).ok_or(...)?
// ===========================================================================

mod nullable_accounts {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Accounts;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct AccountId(pub String);

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct Handle(pub String);

    #[derive(Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        NoAccount,
        Taken,
        Short,
    }

    #[kind(in = Accounts, stored_as = "accounts", ids = fresh)]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Account {
        #[key]
        pub id: AccountId,
        #[unique]
        pub handle: Option<Handle>,
        pub days: i64,
    }

    #[derive(Request)]
    pub struct CreateAccount {
        pub account: AccountId,
        pub handle: Option<Handle>,
    }

    #[deed]
    pub fn create_account(world: &World<Accounts>, req: CreateAccount) -> Result<(), Refuse> {
        if let Some(h) = req.handle {
            world.ensure(world.get(Account::by_handle(h)).is_none(), Refuse::Taken)?;
        }
        world.insert(Account::new().id(req.account).handle(req.handle).days(0));
        Ok(())
    }

    #[derive(Request)]
    pub struct GrantDays {
        pub handle: Handle,
        pub days: i64,
    }

    #[deed]
    pub fn grant_days(world: &World<Accounts>, req: GrantDays) -> Result<(), Refuse> {
        let a = world.get(Account::by_handle(req.handle)).ok_or(Refuse::NoAccount)?;
        world.update(a, |a| a.days += req.days);
        Ok(())
    }

    #[derive(Request)]
    pub struct ChangeHandle {
        pub from: Handle,
        pub to: Handle,
    }

    #[deed]
    pub fn change_handle(world: &World<Accounts>, req: ChangeHandle) -> Result<(), Refuse> {
        let a = world.get(Account::by_handle(req.from)).ok_or(Refuse::NoAccount)?;
        world.ensure(world.get(Account::by_handle(req.to)).is_none(), Refuse::Taken)?;
        world.update(a, |a| a.handle.set(req.to));
        Ok(())
    }

    #[derive(Request)]
    pub struct ClearHandle {
        pub account: AccountId,
    }

    #[deed]
    pub fn clear_handle(world: &World<Accounts>, req: ClearHandle) -> Result<(), Refuse> {
        let a = world.require(Account::key(req.account), Refuse::NoAccount)?;
        world.update(a, |a| a.handle.clear());
        Ok(())
    }

    #[derive(Request)]
    pub struct SpendDays {
        pub account: AccountId,
        pub days: i64,
    }

    #[deed]
    pub fn spend_days(world: &World<Accounts>, req: SpendDays) -> Result<(), Refuse> {
        let a = world.require(Account::key(req.account), Refuse::NoAccount)?;
        world.ensure(a.days >= req.days, Refuse::Short)?;
        world.update(a, |a| a.days -= req.days);
        Ok(())
    }

    app! {
        pub Accounts {
            kinds: [Account],
            deeds: [create_account, grant_days, change_handle, clear_handle, spend_days],
        }
    }
}

#[test]
fn nullable_unique_by_handle_passes_checker() {
    let (deeds, whole, _) = export_and_check(
        "nullable unique by_handle",
        &nullable_accounts::Accounts::catalog(),
        &nullable_accounts::Accounts::deployment(),
    );
    assert_eq!((deeds, whole), (5, 1));
}

#[tokio::test]
async fn nullable_unique_by_handle_runs() -> Result<(), Fault> {
    use nullable_accounts::*;
    let app = Accounts::in_memory();
    let aid = |s: &str| AccountId(s.into());
    let h = |s: &str| Handle(s.into());

    assert_eq!(app.run(create_account, CreateAccount { account: aid("a1"), handle: Some(h("ada")) }).await?, Ok(()));
    assert_eq!(app.run(create_account, CreateAccount { account: aid("a2"), handle: None }).await?, Ok(()));
    assert_eq!(app.run(create_account, CreateAccount { account: aid("a3"), handle: None }).await?, Ok(()));
    assert_eq!(app.run(create_account, CreateAccount { account: aid("a4"), handle: Some(h("ada")) }).await?, Err(Refuse::Taken));

    assert_eq!(app.run(grant_days, GrantDays { handle: h("ada"), days: 10 }).await?, Ok(()));
    assert_eq!(app.run(grant_days, GrantDays { handle: h("missing"), days: 5 }).await?, Err(Refuse::NoAccount));
    assert_eq!(app.run(change_handle, ChangeHandle { from: h("ada"), to: h("grace") }).await?, Ok(()));
    assert_eq!(app.run(grant_days, GrantDays { handle: h("ada"), days: 1 }).await?, Err(Refuse::NoAccount));
    assert_eq!(app.run(grant_days, GrantDays { handle: h("grace"), days: 5 }).await?, Ok(()));
    assert_eq!(app.run(spend_days, SpendDays { account: aid("a1"), days: 15 }).await?, Ok(()));
    assert_eq!(app.run(spend_days, SpendDays { account: aid("a1"), days: 1 }).await?, Err(Refuse::Short));
    assert_eq!(app.run(clear_handle, ClearHandle { account: aid("a1") }).await?, Ok(()));
    assert_eq!(app.run(grant_days, GrantDays { handle: h("grace"), days: 1 }).await?, Err(Refuse::NoAccount));
    Ok(())
}

// ===========================================================================
// 2 & 3. Richer Request, Copy enum Sym, Val<Option> ops, builder None, Finite
//        return, rec! lowering, Instant helpers, and field literally named `key`
// ===========================================================================

mod ergonomics {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Bench;

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    pub struct AccountId(pub i64);

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct OrderId(pub String);

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct CacheKey(pub String);

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct NoticeId(pub String);

    #[derive(Finite, Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Status {
        Active,
        Paused,
        Closed,
    }

    #[derive(Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        NoAccount,
        NoCache,
        Denied,
        Expired,
    }

    #[kind(in = Bench, stored_as = "accounts")]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Account {
        #[key]
        pub id: AccountId,
        pub status: Status,
        pub expires_on: Option<i64>,
        pub limit: i64,
        pub note: Option<String>,
    }

    #[kind(in = Bench, stored_as = "orders", ids = fresh)]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Order {
        #[key]
        pub id: OrderId,
        pub amount: i64,
        pub note: Option<String>,
    }

    #[kind(in = Bench, stored_as = "cache_entries", ids = natural)]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct CacheEntry {
        #[key]
        pub key: CacheKey,
        pub value: String,
        pub expires_at: Instant,
    }

    #[kind(in = Bench, stored_as = "notices")]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Notice {
        #[key]
        pub id: NoticeId,
        pub rank: i64,
    }

    #[derive(Request)]
    pub struct FilterItem {
        pub min: i64,
        pub active: bool,
    }

    #[derive(Request)]
    pub enum Role {
        Guest,
        Member { account: AccountId, level: i64 },
    }

    #[derive(Request)]
    pub struct PatchAccount {
        pub account: AccountId,
        pub role: Role,
        pub filter: Option<FilterItem>,
        pub expires_on: Option<Option<i64>>,
        pub expected_note: Option<String>,
    }

    #[derive(Answer, Debug, PartialEq, Eq)]
    pub struct PatchReply {
        pub matched_note: bool,
        pub is_empty_note: bool,
        pub note: Option<String>,
    }

    /// Exercises: Copy data-enum Sym matched twice, Option<NestedRequest>, Option<Option<i64>>,
    /// Val<Option<T>> == Some(val) / == None / != None, and expressions + None inside rec!(...).
    #[deed]
    pub fn patch_account(world: &World<Bench>, req: PatchAccount) -> Result<PatchReply, Refuse> {
        // Match `req.role` TWICE (verifies Copy on data-enum Sym + heterogeneous arms without Val::from/lit!).
        let allowed = match req.role {
            RoleCase::Member { level, .. } => level >= 1,
            RoleCase::Guest => false,
        };
        world.ensure(allowed, Refuse::Denied)?;
        let bonus = match req.role {
            RoleCase::Member { level, .. } => level,
            RoleCase::Guest => 0,
        };

        let acct = world.require(Account::key(req.account), Refuse::NoAccount)?;
        if let Some(f) = req.filter {
            world.ensure(f.active && acct.limit >= f.min, Refuse::Denied)?;
        }
        // Match `req.filter` a second time (verifies Copy on OptSym<NestedSym>!).
        let has_filter = match req.filter {
            Some(_) => true,
            None => false,
        };
        if let Some(new_exp) = req.expires_on {
            world.update(acct, |a| a.expires_on.set(new_exp));
        }
        let target_note = match req.expected_note {
            Some(n) => acct.note == Some(n),
            None => acct.note == None,
        };
        Ok(rec!(PatchReply {
            matched_note: target_note && (bonus >= 1 || !has_filter),
            is_empty_note: acct.note == None,
            note: None,
        }))
    }

    #[derive(Request)]
    pub struct PlaceOrder {
        pub order: OrderId,
        pub amount: i64,
    }

    /// Exercises builder `.note(None)` without turbofish and returning plain `Finite` `Ok(Status::Active)`.
    #[deed]
    pub fn place_order(world: &World<Bench>, req: PlaceOrder) -> Result<Status, Refuse> {
        world.insert(Order::new().id(req.order).amount(req.amount).note(None));
        if req.amount > 0 {
            return Ok(Status::Active);
        }
        Ok(Status::Paused)
    }

    #[derive(Request)]
    pub struct PutCache {
        pub key: CacheKey,
        pub value: String,
        pub now: Instant,
        pub ttl_secs: i64,
    }

    /// Exercises `#[kind]` field named `key`, `Instant::add_secs`, `as_micros`, `from_micros`, `sub_secs`.
    #[deed]
    pub fn put_cache(world: &World<Bench>, req: PutCache) -> Result<Instant, Refuse> {
        let expires_at = req.now.add_secs(req.ttl_secs);
        let roundtrip = Val::<Instant>::from_micros(expires_at.as_micros());
        let check_back = roundtrip.sub_secs(req.ttl_secs);
        world.ensure(check_back == req.now, Refuse::Expired)?;
        world.put(
            CacheEntry::new()
                .key(req.key)
                .value(req.value)
                .expires_at(expires_at),
        );
        Ok(expires_at)
    }

    #[derive(Request)]
    pub struct ReadCache {
        pub key: CacheKey,
        pub now: Instant,
    }

    #[deed]
    pub fn read_cache(world: &World<Bench>, req: ReadCache) -> Result<String, Refuse> {
        let entry = world.require(CacheEntry::key(req.key), Refuse::NoCache)?;
        world.ensure(entry.expires_at > req.now, Refuse::Expired)?;
        let _token: Field<CacheEntry, CacheKey> = CacheEntry::KEY;
        Ok(entry.value)
    }

    #[derive(Request)]
    pub struct BumpPair {
        pub ids: [NoticeId; 2],
        pub weights: [i64; 3],
    }

    /// Exercises fixed arrays `[NoticeId; 2]` and `[i64; 3]` with `Copy` / indexing.
    #[deed]
    pub fn bump_pair(world: &World<Bench>, req: BumpPair) -> Result<i64, Refuse> {
        let a = req.ids[0];
        let b = req.ids[1];
        let total = req.weights[0] + req.weights[1] + req.weights[2];
        world.update(Notice::key(a), |n| n.rank += req.weights[0]);
        world.update(Notice::key(b), |n| n.rank += req.weights[1]);
        Ok(total)
    }

    #[derive(Request)]
    pub struct GateAccount {
        pub account: AccountId,
        pub role: Role,
    }

    /// Exercises `is_<variant>()` on a request enum's `Sym` and on a `Finite` field, `.is(..)`,
    /// and `Val::from` on several stored types.
    #[deed]
    pub fn gate_account(world: &World<Bench>, req: GateAccount) -> Result<i64, Refuse> {
        world.ensure(req.role.is_member() || !req.role.is_guest(), Refuse::Denied)?;
        let acct = world.require(Account::key(req.account), Refuse::NoAccount)?;
        world.ensure(acct.status.is_active() || acct.status.is(Status::Paused), Refuse::Denied)?;
        world.ensure(!acct.status.is_closed() && acct.status != Val::from(Status::Closed), Refuse::Denied)?;
        world.ensure(acct.note != Val::from(Some("banned".to_string())), Refuse::Denied)?;
        let floor = Val::from(0i64);
        world.ensure(acct.limit >= floor && Val::from(true), Refuse::Denied)?;
        Ok(acct.limit)
    }

    #[derive(Request)]
    pub struct SetAccountMeta {
        pub account: AccountId,
        pub limit: i64,
        pub note: Option<String>,
    }

    #[deed]
    pub fn set_account_meta(world: &World<Bench>, req: SetAccountMeta) -> Result<(), Refuse> {
        let acct = world.require(Account::key(req.account), Refuse::NoAccount)?;
        world.update(acct, |a| {
            a.limit.set(req.limit);
            a.note.set(req.note);
        });
        Ok(())
    }

    app! {
        pub Bench {
            kinds: [Account, Order, CacheEntry, Notice],
            deeds: [patch_account, gate_account, set_account_meta, place_order, put_cache, read_cache, bump_pair],
        }
    }
}

#[test]
fn ergonomics_pass_checker() {
    let (deeds, whole, _) = export_and_check(
        "0.2 ergonomics",
        &ergonomics::Bench::catalog(),
        &ergonomics::Bench::deployment(),
    );
    assert_eq!((deeds, whole), (7, 1));
}

#[tokio::test]
async fn ergonomics_run_in_memory() -> Result<(), Fault> {
    use ergonomics::*;
    let t0 = Instant::from_secs(1_700_000_000);
    let app = Bench::in_memory().with(
        Seed::new()
            .put(Account {
                id: AccountId(1),
                status: Status::Active,
                expires_on: Some(100),
                limit: 50,
                note: Some("vip".into()),
            })
            .put(Notice { id: NoticeId("n1".into()), rank: 1 })
            .put(Notice { id: NoticeId("n2".into()), rank: 2 }),
    );

    // Guest denied
    assert_eq!(
        app.run(
            patch_account,
            PatchAccount {
                account: AccountId(1),
                role: Role::Guest,
                filter: None,
                expires_on: None,
                expected_note: None,
            },
        )
        .await?,
        Err(Refuse::Denied)
    );

    // Member with matching note + Option<NestedRequest> + Option<Option<i64>> = None (keep 100)
    let r = app
        .run(
            patch_account,
            PatchAccount {
                account: AccountId(1),
                role: Role::Member { account: AccountId(1), level: 2 },
                filter: Some(FilterItem { min: 10, active: true }),
                expires_on: None,
                expected_note: Some("vip".into()),
            },
        )
        .await?
        .expect("patch committed");
    assert_eq!(r, PatchReply { matched_note: true, is_empty_note: false, note: None });

    // Option<Option<i64>> = Some(None) clears expires_on, Some(Some(250)) sets 250
    assert!(app
        .run(
            patch_account,
            PatchAccount {
                account: AccountId(1),
                role: Role::Member { account: AccountId(1), level: 1 },
                filter: None,
                expires_on: Some(None),
                expected_note: Some("other".into()),
            },
        )
        .await?
        .is_ok_and(|x| !x.matched_note && !x.is_empty_note));

    assert!(app
        .run(
            patch_account,
            PatchAccount {
                account: AccountId(1),
                role: Role::Member { account: AccountId(1), level: 1 },
                filter: None,
                expires_on: Some(Some(250)),
                expected_note: None,
            },
        )
        .await?
        .is_ok_and(|x| !x.matched_note));

    // `is_member()` / `is_active()` / `Val::from`
    assert_eq!(app.run(gate_account, GateAccount { account: AccountId(1), role: Role::Guest }).await?, Err(Refuse::Denied));
    assert_eq!(app.run(gate_account, GateAccount { account: AccountId(1), role: Role::Member { account: AccountId(1), level: 1 } }).await?, Ok(50));

    // Plain Finite return (`Ok(Status::Active)` / `Ok(Status::Paused)`) & `.note(None)`
    assert_eq!(
        app.run(place_order, PlaceOrder { order: OrderId("o1".into()), amount: 20 }).await?,
        Ok(Status::Active)
    );
    assert_eq!(
        app.run(place_order, PlaceOrder { order: OrderId("o2".into()), amount: 0 }).await?,
        Ok(Status::Paused)
    );

    // CacheEntry with field literally named `key` + Instant arithmetic
    let exp = app
        .run(
            put_cache,
            PutCache { key: CacheKey("k1".into()), value: "hello".into(), now: t0, ttl_secs: 60 },
        )
        .await?
        .expect("put_cache committed");
    assert_eq!(exp, t0.add_secs(60));
    assert_eq!(
        app.run(read_cache, ReadCache { key: CacheKey("k1".into()), now: t0.add_secs(30) }).await?,
        Ok("hello".into())
    );
    assert_eq!(
        app.run(read_cache, ReadCache { key: CacheKey("k1".into()), now: t0.add_secs(60) }).await?,
        Err(Refuse::Expired)
    );

    // Fixed arrays `[NoticeId; 2]` and `[i64; 3]`
    assert_eq!(
        app.run(
            bump_pair,
            BumpPair {
                ids: [NoticeId("n1".into()), NoticeId("n2".into())],
                weights: [10, 20, 30],
            },
        )
        .await?,
        Ok(60)
    );
    Ok(())
}

// ===========================================================================
// 4. OwnedSel<C>: filtered bulk delete & update on #[owner] kinds
// ===========================================================================

mod owned_bulk {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Desk;

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    pub struct HolderId(pub i64);

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct NoteId(pub String);

    #[derive(Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        Taken,
        Gone,
    }

    #[kind(in = Desk, stored_as = "holders")]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Holder {
        #[key]
        pub id: HolderId,
        pub name: String,
    }

    #[kind(in = Desk, stored_as = "notes", ids = fresh)]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Note {
        #[key]
        pub id: NoteId,
        #[owner]
        #[reference(to = Holder, enforced)]
        pub holder: HolderId,
        pub title: String,
        pub score: i64,
    }

    #[derive(Request)]
    pub struct CreateNote {
        pub holder: HolderId,
        pub note: NoteId,
        pub title: String,
        pub score: i64,
    }

    #[deed]
    pub fn create_note(world: &World<Desk>, req: CreateNote) -> Result<(), Refuse> {
        let notes = world.hold(Holder::key(req.holder)).owned::<Note>();
        notes.insert(Note::new().id(req.note).title(req.title).score(req.score));
        Ok(())
    }

    #[derive(Request)]
    pub struct DeleteMatchingNotes {
        pub holder: HolderId,
        pub title: String,
    }

    #[deed]
    pub fn delete_matching_notes(world: &World<Desk>, req: DeleteMatchingNotes) -> Result<(), Refuse> {
        let notes = world.hold(Holder::key(req.holder)).owned::<Note>();
        world.delete(notes.filter(|n| n.title == req.title));
        Ok(())
    }

    #[derive(Request)]
    pub struct RetitleMatchingNotes {
        pub holder: HolderId,
        pub from: String,
        pub to: String,
    }

    #[deed]
    pub fn retitle_matching_notes(world: &World<Desk>, req: RetitleMatchingNotes) -> Result<(), Refuse> {
        let notes = world.hold(Holder::key(req.holder)).owned::<Note>();
        world.update(notes.filter(|n| n.title == req.from), |n| n.title.set(req.to));
        Ok(())
    }

    #[derive(Request)]
    pub struct ScoreByTitle {
        pub holder: HolderId,
        pub title: String,
    }

    #[deed]
    pub fn score_by_title(world: &World<Desk>, req: ScoreByTitle) -> Result<i64, Refuse> {
        let notes = world.hold(Holder::key(req.holder)).owned::<Note>();
        let matching = notes.filter(|n| n.title == req.title);
        if matching.is_empty() {
            return Ok(0);
        }
        Ok(matching.sum(Note::score))
    }

    app! {
        pub Desk {
            kinds: [Holder, Note],
            deeds: [create_note, delete_matching_notes, retitle_matching_notes, score_by_title],
        }
    }
}

#[test]
fn owned_sel_filtered_delete_and_update_pass_checker() {
    let (deeds, whole, ex) = export_and_check(
        "OwnedSel bulk",
        &owned_bulk::Desk::catalog(),
        &owned_bulk::Desk::deployment(),
    );
    assert_eq!((deeds, whole), (4, 1));
    assert!(ex.whole.contains("region"), "owner region declared:\n{}", ex.whole);
}

#[tokio::test]
async fn owned_sel_filtered_delete_and_update_run() -> Result<(), Fault> {
    use owned_bulk::*;
    let app = Desk::in_memory().with(
        Seed::new()
            .put(Holder { id: HolderId(1), name: "ada".into() })
            .put(Holder { id: HolderId(2), name: "bo".into() }),
    );
    let add = |h, id: &str, t: &str, s| CreateNote {
        holder: HolderId(h),
        note: NoteId(id.into()),
        title: t.into(),
        score: s,
    };
    assert_eq!(app.run(create_note, add(1, "n1", "draft", 10)).await?, Ok(()));
    assert_eq!(app.run(create_note, add(1, "n2", "draft", 15)).await?, Ok(()));
    assert_eq!(app.run(create_note, add(1, "n3", "keep", 7)).await?, Ok(()));
    assert_eq!(app.run(create_note, add(2, "n4", "draft", 99)).await?, Ok(()));

    assert_eq!(app.run(score_by_title, ScoreByTitle { holder: HolderId(1), title: "draft".into() }).await?, Ok(25));
    // Retitle holder 1's "draft" -> "final" (holder 2's "draft" stays untouched!)
    assert_eq!(
        app.run(retitle_matching_notes, RetitleMatchingNotes { holder: HolderId(1), from: "draft".into(), to: "final".into() }).await?,
        Ok(())
    );
    assert_eq!(app.run(score_by_title, ScoreByTitle { holder: HolderId(1), title: "draft".into() }).await?, Ok(0));
    assert_eq!(app.run(score_by_title, ScoreByTitle { holder: HolderId(1), title: "final".into() }).await?, Ok(25));
    assert_eq!(app.run(score_by_title, ScoreByTitle { holder: HolderId(2), title: "draft".into() }).await?, Ok(99));

    // Delete holder 1's "final" notes (holder 1's "keep" and holder 2's "draft" stay untouched!)
    assert_eq!(
        app.run(delete_matching_notes, DeleteMatchingNotes { holder: HolderId(1), title: "final".into() }).await?,
        Ok(())
    );
    assert_eq!(app.run(score_by_title, ScoreByTitle { holder: HolderId(1), title: "final".into() }).await?, Ok(0));
    assert_eq!(app.run(score_by_title, ScoreByTitle { holder: HolderId(1), title: "keep".into() }).await?, Ok(7));
    assert_eq!(app.run(score_by_title, ScoreByTitle { holder: HolderId(2), title: "draft".into() }).await?, Ok(99));
    Ok(())
}

// ===========================================================================
// 5. Mithaq 0.2.1 DX Polish: all 8 compiler-verified ergonomics end-to-end
// ===========================================================================

mod dx_021 {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[store(keeper = postgres)]
    pub struct Hub;

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    pub struct AccountId(pub i64);

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
    #[stored(arithmetic)]
    pub struct Cents(pub i64);

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    pub struct CouponId(pub i64);

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct OrderId(pub String);

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    pub struct HolderId(pub i64);

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct NoteId(pub String);

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    pub struct RoomId(pub i64);

    #[derive(Finite, Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Status {
        Active,
        Paused,
        Closed,
    }

    #[derive(Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        NoAccount,
        NoBooking,
        NoCoupon,
        Denied,
        Empty,
    }

    #[kind(in = Hub, stored_as = "accounts")]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Account {
        #[key]
        pub id: AccountId,
        pub name: String,
        pub status: Status,
        pub limit: i64,
        pub bonus: Option<i64>,
        pub note: Option<String>,
    }

    #[kind(in = Hub, stored_as = "wallets")]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Wallet {
        #[key]
        pub id: AccountId,
        pub balance: Cents,
    }

    #[kind(in = Hub, stored_as = "orders", ids = fresh)]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Order {
        #[key]
        pub id: OrderId,
        pub account: AccountId,
        pub amount: i64,
        pub coupon_id: Option<CouponId>,
        pub note: Option<String>,
    }

    #[kind(in = Hub, stored_as = "bookings", ids = natural)]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Booking {
        #[key]
        pub room: RoomId,
        #[key]
        pub day: i64,
        pub coupon_id: Option<CouponId>,
        pub share_a: i64,
        pub share_b: i64,
    }

    #[kind(in = Hub, stored_as = "holders")]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Holder {
        #[key]
        pub id: HolderId,
    }

    #[kind(in = Hub, stored_as = "notes", ids = fresh)]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Note {
        #[key]
        pub id: NoteId,
        #[owner]
        #[reference(to = Holder, enforced)]
        pub holder: HolderId,
        pub tag: String,
        pub score: i64,
    }

    pub static SPLIT_CALLS: AtomicUsize = AtomicUsize::new(0);

    #[opaque]
    pub fn split_amount(total: i64) -> (i64, i64) {
        SPLIT_CALLS.fetch_add(1, Ordering::SeqCst);
        let first = total / 2;
        (first, total - first)
    }

    #[derive(Request)]
    pub enum Role {
        Guest,
        Member { level: i64 },
        Admin { level: i64 },
    }

    #[derive(Request)]
    pub struct BranchAndUnwrapReq {
        pub account: AccountId,
        pub role: Role,
        pub flag: bool,
        pub opt_a: Option<i64>,
        pub opt_b: Option<i64>,
        pub expected_note: Option<String>,
    }

    #[derive(Answer, Debug, PartialEq, Eq)]
    pub struct BranchReply {
        pub score: i64,
        pub cents: Cents,
        pub status: Status,
        pub label: String,
        pub opt_out: Option<i64>,
        pub notes_equal: bool,
        pub cleared: Option<String>,
    }

    /// Exercises:
    /// - 2-arm & 3-arm heterogeneous `if`/`else`/`match` (untyped `0`, `false`, `Cents(0)`,
    ///   `Status::Active`, `"anon"`, `Val<Option<T>>` + `None` / `Val<T>`, diverging `return Err`)
    /// - tuple `if let` & `match` lowering
    /// - `Option<Val<T>>::unwrap_or(0)` and `Option<Val<Cents>>::unwrap_or(Cents(0))`
    /// - `Val<Option<T>>::and_then`, `Val::zero()`, `From<&str>`, null-guarded `Val<Option<T>> == Val<Option<T>>`
    /// - plain Rust `Option<&str>::unwrap_or(&String)`, `usize` branches, `Vec::push(None)`
    #[deed]
    pub fn branch_and_unwrap(world: &World<Hub>, req: BranchAndUnwrapReq) -> Result<BranchReply, Refuse> {
        let acct = world.require(Account::key(req.account), Refuse::NoAccount)?;

        // 3-arm heterogeneous match with untyped integer literal + diverging arm in another match
        let role_points = match req.role {
            RoleCase::Admin { level } => level * 2,
            RoleCase::Member { level } => level,
            RoleCase::Guest => 0,
        };
        let gated_limit = match acct.status {
            Status::Active => acct.limit,
            Status::Paused => 10,
            Status::Closed => return Err(Refuse::Denied),
        };
        // Reversed order: untyped `0` first, `Val<i64>` second; chained `if / else if / else`.
        let rev = if req.flag { 0 } else { acct.limit };
        let tier = if req.flag {
            role_points
        } else if acct.limit > 20 {
            100
        } else {
            0
        };
        let label = if req.flag { acct.name } else { "anon" };
        let status = if req.flag { acct.status } else { Status::Active };
        let opt_from_none = if req.flag { acct.bonus } else { None };
        let opt_from_val = if req.flag { opt_from_none } else { role_points };

        // `Option<Val<T>>::unwrap_or` with plain `0` and `Cents(0)` + `&String` deref on `Option<&str>`
        let wallet_bal = world
            .get(Wallet::key(req.account))
            .map(|w| w.balance)
            .unwrap_or(Cents(0));
        let cents = if req.flag { wallet_bal } else { Cents(0) };
        let lim_default = world
            .get(Account::key(req.account))
            .map(|a| a.limit)
            .unwrap_or(0);
        let fallback_str = String::from("ok");
        let _plain_deref: &str = Some("a").unwrap_or(&fallback_str);
        let _plain_usize: usize = if true { 1 } else { 2 };

        // Tuple `if let` & tuple variable `if let`
        let mut tuple_sum = Val::zero();
        if let (Some(a), Some(b)) = (req.opt_a, req.opt_b) {
            tuple_sum += a + b;
        }
        let pair = (req.opt_a, req.opt_b);
        if let (Some(a), Some(_)) = pair {
            tuple_sum += a;
        }
        let mut zero_cents: Val<Cents> = Val::zero();
        zero_cents += cents;
        let _from_str: Val<String> = "anon".into();
        let _from_int: Val<i64> = 0.into();

        // `Val<Option<T>>::and_then`
        let opt_out = opt_from_val.and_then(|v| (v + 1).some());

        // Null-guarded `Val<Option<String>> == Val<Option<String>>` (no M0101!)
        let notes_equal = acct.note == req.expected_note;

        Ok(rec!(BranchReply {
            score: gated_limit + rev + tier + lim_default + tuple_sum,
            cents: zero_cents,
            status,
            label,
            opt_out,
            notes_equal,
            cleared: None,
        }))
    }

    #[derive(Request)]
    pub struct OrderAndSettersReq {
        pub order_a: OrderId,
        pub order_b: OrderId,
        pub account: AccountId,
        pub coupon: Option<CouponId>,
        pub clear_note: bool,
    }

    /// Exercises simultaneous `.note(None)`, `.coupon_id(opt_val)` (`Option<Val<CouponId>>`),
    /// `.coupon_id(Some(val))`, `.note(Some("hi"))`, `a.note.set(None)`, plus plain Rust
    /// `vec.push(None)` and `opt.or(None)` in the exact same `#[deed]`.
    #[deed]
    pub fn order_and_setters(world: &World<Hub>, req: OrderAndSettersReq) -> Result<(), Refuse> {
        let acct = world.require(Account::key(req.account), Refuse::NoAccount)?;
        // Plain Rust receivers with bare `None` stay unbroken!
        let mut plain_vec: Vec<Option<i64>> = Vec::new();
        plain_vec.push(None);
        let plain_opt: Option<i64> = None;
        let _ = plain_opt.or(None);

        // `Option<Val<CouponId>>` produced by `match` / `if let`
        let opt_coupon: Option<Val<CouponId>> = match req.coupon {
            Some(c) => Some(c),
            None => None,
        };
        world.insert(
            Order::new()
                .id(req.order_a)
                .account(req.account)
                .amount(10)
                .coupon_id(opt_coupon)
                .note(None),
        );
        world.insert(
            Order::new()
                .id(req.order_b)
                .account(req.account)
                .amount(20)
                .coupon_id(None)
                .note(Some("hi")),
        );
        if req.clear_note {
            world.update(acct, |a| a.note.set(None));
        }
        Ok(())
    }

    #[derive(Request)]
    pub struct BookSplitReq {
        pub room: RoomId,
        pub day: i64,
        pub total: i64,
        pub coupon: Option<CouponId>,
    }

    /// Exercises composite multi-arg `Booking::key(room, day)` and tuple-returning `#[opaque]`.
    #[deed]
    pub fn book_split(world: &World<Hub>, req: BookSplitReq) -> Result<i64, Refuse> {
        let (a, b) = split_amount(req.total);
        world.ensure(world.get(Booking::key(req.room, req.day)).is_none(), Refuse::Denied)?;
        world.insert(
            Booking::new()
                .room(req.room)
                .day(req.day)
                .coupon_id(req.coupon)
                .share_a(a)
                .share_b(b),
        );
        Ok(a + b)
    }

    #[derive(Request)]
    pub struct RedeemBookingReq {
        pub room: RoomId,
        pub day: i64,
    }

    /// Exercises `Booking::key(room, day)`, `Val<Option<T>>::ok_or`, and `ok_or_else`.
    #[deed]
    pub fn redeem_booking(world: &World<Hub>, req: RedeemBookingReq) -> Result<CouponId, Refuse> {
        let b = world.require(Booking::key(req.room, req.day), Refuse::NoBooking)?;
        let c1 = b.coupon_id.ok_or(Refuse::NoCoupon)?;
        let _c2 = b.coupon_id.ok_or_else(|| Refuse::NoCoupon)?;
        Ok(c1)
    }

    #[derive(Request)]
    pub struct SweepOrdersReq {
        pub account: AccountId,
        pub max_amount: i64,
    }

    /// Exercises `sel.for_each(|r| world.delete(r))` on a free kind.
    #[deed]
    pub fn sweep_orders(world: &World<Hub>, req: SweepOrdersReq) -> Result<(), Refuse> {
        let orders = world.get(Order::filter(|o| o.account == req.account && o.amount <= req.max_amount));
        orders.for_each(|o| world.delete(o));
        Ok(())
    }

    #[derive(Request)]
    pub struct PruneNotesReq {
        pub holder: HolderId,
        pub tag: String,
    }

    /// Exercises `OwnedSel::for_each(|n| world.delete(n))` and `Group::first`/`last`/`all_match`.
    #[deed]
    pub fn prune_notes(world: &World<Hub>, req: PruneNotesReq) -> Result<i64, Refuse> {
        let notes = world.hold(Holder::key(req.holder)).owned::<Note>();
        let all_nonneg = notes.all_match(|n| n.score >= 0);
        world.ensure(all_nonneg, Refuse::Denied)?;
        let low = notes.first(Note::score).map(|n| n.score).unwrap_or(0);
        let high = notes.last(Note::score).map(|n| n.score).unwrap_or(0);
        notes.filter(|n| n.tag == req.tag).for_each(|n| world.delete(n));
        Ok(high - low)
    }

    #[derive(Request)]
    pub struct BumpAccountsReq {
        pub ids: Vec<AccountId>,
        pub delta: i64,
    }

    /// Exercises scalar `Vec<AccountId>` directly in `#[derive(Request)]` and `List::is_empty()`.
    #[deed]
    pub fn bump_accounts(world: &World<Hub>, req: BumpAccountsReq) -> Result<i64, Refuse> {
        world.ensure(!req.ids.is_empty(), Refuse::Empty)?;
        let count = req.ids.len();
        for id in req.ids {
            world.update(Account::key(id), |a| a.limit += req.delta);
        }
        Ok(count)
    }

    app! {
        pub Hub {
            kinds: [Account, Wallet, Order, Booking, Holder, Note],
            deeds: [
                branch_and_unwrap,
                order_and_setters,
                book_split,
                redeem_booking,
                sweep_orders,
                prune_notes,
                bump_accounts,
            ],
        }
    }
}

#[test]
fn dx_021_passes_checker() {
    let (deeds, whole, _) = export_and_check(
        "0.2.1 DX polish",
        &dx_021::Hub::catalog(),
        &dx_021::Hub::deployment(),
    );
    assert_eq!((deeds, whole), (7, 1));
}

#[tokio::test]
async fn dx_021_runs_in_memory() -> Result<(), Fault> {
    use dx_021::*;
    use std::sync::atomic::Ordering;

    let app = Hub::in_memory().with(
        Seed::new()
            .put(Account {
                id: AccountId(1),
                name: "ada".into(),
                status: Status::Active,
                limit: 30,
                bonus: Some(5),
                note: Some("vip".into()),
            })
            .put(Account {
                id: AccountId(2),
                name: "bo".into(),
                status: Status::Closed,
                limit: 10,
                bonus: None,
                note: None,
            })
            .put(Wallet { id: AccountId(1), balance: Cents(500) })
            .put(Holder { id: HolderId(1) })
            .put(Note { id: NoteId("n1".into()), holder: HolderId(1), tag: "drop".into(), score: 10 })
            .put(Note { id: NoteId("n2".into()), holder: HolderId(1), tag: "keep".into(), score: 35 }),
    );

    // 1. Heterogeneous branches, tuple if-let, unwrap_or, and_then, null-guarded opt == opt
    let rep = app
        .run(
            branch_and_unwrap,
            BranchAndUnwrapReq {
                account: AccountId(1),
                role: Role::Admin { level: 7 },
                flag: true,
                opt_a: Some(3),
                opt_b: Some(4),
                expected_note: Some("vip".into()),
            },
        )
        .await?
        .expect("branch_and_unwrap committed");
    assert_eq!(
        rep,
        BranchReply {
            // gated_limit(30) + rev(0) + tier(14) + lim_default(30) + tuple_sum(3+4+3=10) = 84
            score: 84,
            cents: Cents(500),
            status: Status::Active,
            label: "ada".into(),
            opt_out: Some(6),
            notes_equal: true,
            cleared: None,
        }
    );

    // Flag = false exercises `"anon"`, `Cents(0)`, `Status::Active`, `None`, `Val<T>` into `Val<Option<T>>`,
    // and non-matching nullable comparison.
    let rep2 = app
        .run(
            branch_and_unwrap,
            BranchAndUnwrapReq {
                account: AccountId(1),
                role: Role::Guest,
                flag: false,
                opt_a: None,
                opt_b: Some(9),
                expected_note: None,
            },
        )
        .await?
        .expect("branch_and_unwrap flag=false committed");
    assert_eq!(
        rep2,
        BranchReply {
            // gated_limit(30) + rev(30) + tier(100) + lim_default(30) + tuple_sum(0) = 190
            score: 190,
            cents: Cents(0),
            status: Status::Active,
            label: "anon".into(),
            opt_out: Some(1), // Guest => 0, + 1 => Some(1)
            notes_equal: false,
            cleared: None,
        }
    );

    // Closed account hits the diverging `return Err(Refuse::Denied)` arm cleanly.
    assert_eq!(
        app.run(
            branch_and_unwrap,
            BranchAndUnwrapReq {
                account: AccountId(2),
                role: Role::Guest,
                flag: false,
                opt_a: None,
                opt_b: None,
                expected_note: None,
            },
        )
        .await?,
        Err(Refuse::Denied)
    );

    // 2. Simultaneous `.note(None)`, `.coupon_id(opt_val)`, `.note(Some("hi"))`, `a.note.set(None)`
    assert_eq!(
        app.run(
            order_and_setters,
            OrderAndSettersReq {
                order_a: OrderId("oa".into()),
                order_b: OrderId("ob".into()),
                account: AccountId(1),
                coupon: Some(CouponId(42)),
                clear_note: true,
            },
        )
        .await?,
        Ok(())
    );
    // Account 1's note is now None, so `acct.note == None` (expected_note: None) is true!
    let rep_after_clear = app
        .run(
            branch_and_unwrap,
            BranchAndUnwrapReq {
                account: AccountId(1),
                role: Role::Member { level: 5 },
                flag: true,
                opt_a: None,
                opt_b: None,
                expected_note: None,
            },
        )
        .await?
        .expect("after clear_note");
    assert!(rep_after_clear.notes_equal);

    // 3. Composite multi-arg `Booking::key(room, day)` + tuple-returning `#[opaque]`
    // Verify single-eval concrete fast path directly under `run_concrete`:
    SPLIT_CALLS.store(0, Ordering::SeqCst);
    let concrete_req = Req::new(BookSplitReq {
        room: RoomId(99),
        day: 1,
        total: 101,
        coupon: None,
    });
    let concrete_res = mithaq::inspect::run_concrete::<book_split>(
        &concrete_req,
        std::rc::Rc::new(mithaq::inspect::CSnap::default()),
    );
    assert_eq!(concrete_res.out.expect("concrete ran").expect("book_split ok").plain(), 101);
    assert_eq!(
        SPLIT_CALLS.load(Ordering::SeqCst),
        1,
        "tuple #[opaque] must evaluate plain body once in concrete mode"
    );

    assert_eq!(
        app.run(
            book_split,
            BookSplitReq { room: RoomId(10), day: 5, total: 101, coupon: Some(CouponId(77)) },
        )
        .await?,
        Ok(101)
    );
    assert_eq!(
        app.run(redeem_booking, RedeemBookingReq { room: RoomId(10), day: 5 }).await?,
        Ok(CouponId(77))
    );
    assert_eq!(
        app.run(
            book_split,
            BookSplitReq { room: RoomId(10), day: 6, total: 50, coupon: None },
        )
        .await?,
        Ok(50)
    );
    assert_eq!(
        app.run(redeem_booking, RedeemBookingReq { room: RoomId(10), day: 6 }).await?,
        Err(Refuse::NoCoupon)
    );

    // 4. `sel.for_each(|o| world.delete(o))` on free kind & `OwnedSel::for_each` + `Group::first/last/all_match`
    assert_eq!(
        app.run(sweep_orders, SweepOrdersReq { account: AccountId(1), max_amount: 15 }).await?,
        Ok(())
    );
    assert_eq!(
        app.run(prune_notes, PruneNotesReq { holder: HolderId(1), tag: "drop".into() }).await?,
        Ok(25) // 35 - 10
    );
    // After deleting "drop" (score 10), only "keep" (score 35) remains -> high - low == 0.
    assert_eq!(
        app.run(prune_notes, PruneNotesReq { holder: HolderId(1), tag: "drop".into() }).await?,
        Ok(0)
    );

    // 5. Scalar `Vec<AccountId>` in `#[derive(Request)]` + `List::is_empty()`
    assert_eq!(
        app.run(bump_accounts, BumpAccountsReq { ids: vec![], delta: 5 }).await?,
        Err(Refuse::Empty)
    );
    assert_eq!(
        app.run(
            bump_accounts,
            BumpAccountsReq { ids: vec![AccountId(1), AccountId(2)], delta: 5 },
        )
        .await?,
        Ok(2)
    );
    Ok(())
}
