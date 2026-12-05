//! Each benchmark's catalog is accepted as written: every deed traced, no finding.

fn accepted(name: &str, cat: mithaq::inspect::Catalog, deeds: usize) {
    let dep = mithaq_classics::deployment();
    cat.with_registry(|| {
        let p = mithaq_planner::report::print(&cat, &dep, &|_| None);
        assert_eq!(p.traces.len(), deeds, "{name}: every deed traced");
        assert!(p.findings.is_empty(), "{name}: {} findings", p.findings.len());
        // every record the trace names is told apart from every other
        for d in &cat.deeds {
            for t in [(d.trace)(), (d.trace_paths)(20_000)] {
                assert!(t.binding.is_empty(), "{name}: {}: {:#?}", t.name, t.binding);
            }
        }
    });
}

mod sb {
    use mithaq::prelude::*;

    #[store(keeper = postgres)]
    pub struct Records;

    #[kind(in = Records, stored_as = "sb_account")]
    #[unique(customer_id)]
    pub struct Account {
        #[key]
        pub name: String,
        pub customer_id: i64,
    }

    #[kind(in = Records, stored_as = "sb_savings", ids = natural)]
    pub struct Savings {
        #[key]
        pub customer_id: i64,
        pub balance: i64,
    }

    #[kind(in = Records, stored_as = "sb_checking")]
    pub struct Checking {
        #[key]
        pub customer_id: i64,
        pub balance: i64,
    }

    pub fn deployment() -> mithaq_planner::Deployment {
        mithaq_pg::deployment(
            &[("Account", "sb_account"), ("Savings", "sb_savings"), ("Checking", "sb_checking")],
            &[("Account", &["customer_id"])],
        )
    }
}

// A record read inside a loop is told from the loop's record: a selection made in an `insert_each`
// closure takes a depth below the source's record, so a field of the source's record stays the
// source's.
mod binding {
    use crate::sb::{Account, Checking, Records, Savings};
    use mithaq::prelude::*;

    #[derive(Request)]
    pub struct Copy {
        pub id: i64,
    }

    #[deed]
    pub fn copy_counts(world: &World<Records>, req: Copy) -> Result<(), Never> {
        let all = world.get(Account::filter(|a| a.customer_id >= req.id));
        // an inner selection of the source's own kind, in the closure
        world.insert_each(all, |a| {
            let count = world.get(Account::filter(|x| x.customer_id == a.customer_id)).len();
            rec!(Savings { customer_id: a.customer_id, balance: count })
        });
        Ok(())
    }

    pub fn catalog() -> mithaq::inspect::Catalog {
        mithaq::inspect::Catalog::builder()
            .kind::<Account>()
            .kind::<Savings>()
            .kind::<Checking>()
            .deed::<copy_counts>()
            .build()
    }
}

#[test]
fn a_record_read_inside_a_loop_is_told_from_the_loop_s() {
    use mithaq::inspect::{Expr, Outcome, Write};
    let cat = binding::catalog();
    let entry = cat.deeds.iter().find(|d| d.name == "copy_counts").expect("copy_counts");
    let t = (entry.trace_paths)(1000);
    assert!(t.binding.is_empty(), "{:#?}", t.binding);
    let mut seen = false;
    for p in &t.paths {
        let Outcome::Done { writes } = &p.outcome else { continue };
        for w in writes {
            if let Write::InsertAll { over: mithaq::inspect::Over::Sel(src), fields, .. } = &w.write {
                let (_, bal) = fields.iter().find(|(c, _)| c == "balance").expect("balance");
                let Expr::Agg { sel, .. } = bal else { panic!("a count: {bal:?}") };
                // the inner selection one level below the source's record, its test naming both
                assert_eq!((sel.kind.as_str(), sel.depth), ("Account", src.depth + 1), "{sel:?}");
                let lits = format!("{:?}", sel.pred);
                assert!(
                    lits.contains(&format!("Elem {{ kind: \"Account\", depth: {} }}", src.depth))
                        && lits.contains(&format!("Elem {{ kind: \"Account\", depth: {} }}", src.depth + 1)),
                    "{lits}"
                );
                seen = true;
            }
        }
    }
    assert!(seen);
}

#[test]
fn smallbank_accepted() {
    accepted("smallbank", mithaq_classics::smallbank::catalog(), 5);
}

#[test]
fn courseware_accepted() {
    accepted("courseware", mithaq_classics::courseware::catalog(), 5);
}

#[test]
fn tpcc_accepted() {
    accepted("tpcc", mithaq_classics::tpcc::catalog(), 5);
}

// A relative write no store lands is refused by the checker, naming its line; the forms every store
// lands (`old - v`, `old + a + b`, `v + old`, `max`/`min` of old and a value) are accepted, each
// normalized to `old + r`, `max(old, r)` or `min(old, r)`.
mod relative {
    use crate::sb::{Checking, Records};
    use mithaq::prelude::*;

    #[derive(Request)]
    pub struct Odd {
        pub id: i64,
        pub v: i64,
    }

    #[deed]
    pub fn odd_writes(world: &World<Records>, req: Odd) -> Result<(), Never> {
        world.write(Checking::at(req.id).set_with(Checking::balance, |c| c * 2));
        world.write(Checking::at(req.id + 1).set_with(Checking::balance, |c| (c - req.v).max(0)));
        Ok(())
    }

    #[derive(Request)]
    pub struct Fine {
        pub id: i64,
        pub a: i64,
        pub b: i64,
    }

    #[deed]
    pub fn fine_writes(world: &World<Records>, req: Fine) -> Result<(), Never> {
        let k = |n: i64| req.id + n;
        world.write(Checking::at(k(0)).set_with(Checking::balance, |c| c - req.a));
        world.write(Checking::at(k(1)).set_with(Checking::balance, |c| c + req.a + req.b));
        world.write(Checking::at(k(2)).set_with(Checking::balance, |c| req.a + c));
        world.write(Checking::at(k(3)).set_with(Checking::balance, |c| c - req.a + req.b - 1));
        world.write(Checking::at(k(4)).set_with(Checking::balance, |c| req.a.max(c)));
        world.write(Checking::at(k(5)).set_with(Checking::balance, |c| c.min(req.b)));
        Ok(())
    }

    #[derive(Request)]
    pub struct Two {
        pub id: i64,
    }

    // two writes on one line: each is named by its column, so each is refused
    #[deed]
    pub fn two_on_a_line(world: &World<Records>, req: Two) -> Result<(), Never> {
        // one line, on purpose (not reformatted: the test needs both writes on it)
        world.write(Checking::at(req.id).set_with(Checking::balance, |c| c * 2)); world.write(Checking::at(req.id + 1).set_with(Checking::balance, |c| c * 3));
        Ok(())
    }

    pub fn catalog() -> mithaq::inspect::Catalog {
        mithaq::inspect::Catalog::builder()
            .kind::<Checking>()
            .deed::<odd_writes>()
            .deed::<fine_writes>()
            .deed::<two_on_a_line>()
            .build()
    }
}

#[test]
fn two_writes_on_one_line_are_two_writes() {
    let dep = sb::deployment();
    let p = mithaq_planner::report::print(&relative::catalog(), &dep, &|_| None);
    let two: Vec<_> = p.findings.iter().filter(|f| f.deed == "two_on_a_line" && f.what == "relative write no store lands").collect();
    assert_eq!(two.len(), 2, "{two:?}");
    let line = |at: &str| at.rsplitn(3, ':').nth(1).map(str::to_string);
    assert_eq!(line(&two[0].at), line(&two[1].at), "{two:?}");
    assert_ne!(two[0].at, two[1].at, "{two:?}");
}

#[test]
fn relative_writes_no_store_lands_are_refused_at_their_line() {
    let dep = sb::deployment();
    let p = mithaq_planner::report::print(&relative::catalog(), &dep, &|_| None);
    let rel: Vec<_> = p.findings.iter().filter(|f| f.what == "relative write no store lands" && f.deed != "two_on_a_line").collect();
    assert_eq!(rel.len(), 2, "{:?}", p.findings);
    assert!(rel.iter().all(|f| f.deed == "odd_writes" && f.at.contains("catalogs.rs:")), "{rel:?}");
    let fine = p.traces.iter().find(|t| t.name == "fine_writes").expect("traced");
    let sets: Vec<mithaq::inspect::Expr> = fine.paths.iter().flat_map(|p| match &p.outcome {
        mithaq::inspect::Outcome::Done { writes } => writes.iter().filter_map(|w| match &w.write {
            mithaq::inspect::Write::Set { sets, .. } => Some(sets[0].1.clone()),
            _ => None,
        }).collect(),
        _ => vec![],
    }).collect();
    assert_eq!(sets.len(), 6);
    for e in &sets {
        assert!(e.commits_relative(), "{e:?}");
        assert!(matches!(e, mithaq::inspect::Expr::Bin { l, .. } if **l == mithaq::inspect::Expr::Old), "{e:?}");
    }
    // `c - a + b - 1`: old + ((0 - a) + b - 1)
    assert_eq!(sets[3].val(), None);
}

// An answer field is traced: a field copying a read another deed can change is protected as a
// written value is (re-checked at the landing); a path that writes nothing guards no answer.
mod answers {
    use crate::sb::{Checking, Records, Savings};
    use mithaq::prelude::*;

    #[derive(Request)]
    pub struct Quote {
        pub id: i64,
        pub write: bool,
    }

    #[derive(Answer)]
    #[allow(dead_code)]
    pub struct Quoted {
        pub savings: i64,
    }

    #[deed]
    pub fn quote_fresh(world: &World<Records>, req: Quote) -> Result<Quoted, Never> {
        let s = world.get(Savings::key(req.id)).map(|s| s.balance).unwrap_or_else(|| lit(0));
        if req.write {
            world.update(Checking::key(req.id), |c| c.balance.set(1));
        }
        Ok(rec!(Quoted { savings: s }))
    }

    #[derive(Request)]
    pub struct BumpSavings {
        pub id: i64,
        pub amount: i64,
    }

    #[deed]
    pub fn bump_savings(world: &World<Records>, req: BumpSavings) -> Result<(), Never> {
        world.update(Savings::key(req.id), |s| s.balance += req.amount);
        Ok(())
    }

    pub fn catalog() -> mithaq::inspect::Catalog {
        mithaq::inspect::Catalog::builder()
            .kind::<Checking>()
            .kind::<Savings>()
            .deed::<quote_fresh>()
            .deed::<bump_savings>()
            .build()
    }
}

#[test]
fn answer_fields_are_protected_unless_declared() {
    let dep = sb::deployment();
    let cat = answers::catalog();
    let every: Vec<mithaq::inspect::DeedTrace> = cat.deeds.iter().map(|d| (d.trace_paths)(20_000)).collect();
    let ix = mithaq_planner::Index::build(&every, &dep);
    let all: Vec<&mithaq::inspect::DeedTrace> = every.iter().collect();
    let by = |n: &str| every.iter().find(|t| t.name == n).expect("traced");
    // undeclared: the balance the answer quotes is held to the landing (other deeds set Savings)
    let (fresh, fs) = mithaq_planner::checks::values_among(&ix, &dep, by("quote_fresh"), &all);
    assert!(fs.is_empty(), "{fs:?}");
    assert!(fresh.iter().any(|l| l.starts_with("answer Quoted.savings (") && l.contains("catalogs.rs:") && l.contains("re-check")), "{fresh:#?}");
    // only on the path that writes: the read-only path's answer is its reads' one moment
    // (a path that found no savings record answers a literal: nothing to hold)
    let (mut written, mut read_only) = (0, 0);
    for p in &by("quote_fresh").paths {
        let mithaq::inspect::Outcome::Done { writes } = &p.outcome else { continue };
        if p.asked.iter().any(|a| a.label.as_deref().is_some_and(|l| l.starts_with(mithaq::inspect::ANSWER))) {
            assert!(!writes.is_empty(), "{:?}", p.asked);
            written += 1;
        } else if writes.is_empty() {
            read_only += 1;
        }
    }
    assert_eq!((written, read_only), (1, 2));
}
