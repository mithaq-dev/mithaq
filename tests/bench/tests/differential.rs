use mithaq::inspect::Value;
use mithaq::{Req, Request as DeedRequest};
use mithaq::Deed;
use mithaq_classics::{courseware as cw, smallbank as sb, tpcc};
use mithaq_pg::pg::*;
use mithaq_runtime::landing::{collect_slots, group_model, loop_sites, model_key, owed_texts, slots_of, LABELS};
use mithaq_runtime::store::Store;
use mithaq_runtime::{rec, Memory};
use std::collections::HashMap;
use std::sync::atomic::AtomicI64;
use std::sync::{Arc, Mutex};

type Cache = HashMap<(String, String), Option<Arc<mithaq_pg::template::Template>>>;

struct Diff {
    cx: Cx,
    mem: Memory,
    registry: mithaq::inspect::Registry,
    by_class: Cache,
    by_summary: Cache,
    bound: usize,
    wrong: Vec<String>,
}

impl Diff {
    fn new(cat: &mithaq::inspect::Catalog) -> Diff {
        let dep = mithaq_classics::deployment();
        let (ix, guarantees, plans) = cat.with_registry(|| checker(cat, &dep));
        let cx = Cx {
            dep,
            ix,
            guarantees,
            plans,
            // the store's set re-checks: none here (the in-memory landings take no statements)
            sets: Default::default(),
            value_reads: Default::default(),
            media: Arc::new(Mutex::new(mithaq_runtime::fakes::ObjectStore::new(1, Default::default()))),
            gateway: Arc::new(Mutex::new(mithaq_runtime::fakes::Gateway::new(1, Default::default()))),
            clock: Arc::new(AtomicI64::new(1_800_000_000_000_000)),
            observer: None,
        };
        Diff {
            cx,
            mem: Memory::default(),
            registry: cat.registry.clone(),
            by_class: Cache::new(),
            by_summary: Cache::new(),
            bound: 0,
            wrong: vec![],
        }
    }

    fn put(&mut self, kind: &str, fields: &[(&str, Value)]) {
        self.mem.put(kind, rec(fields));
    }

    /// One request: decided, each of its models bound to a compiled landing and checked against's,
    /// then landed in memory.
    fn run<D: Deed<Req = Req<R>>, R: DeedRequest + 'static>(&mut self, req: R) {
        let req = Req::new(req);
        mithaq::inspect::with_registry(&self.registry, || {
            let d = mithaq_runtime::decide::<D>(&self.mem, &req);
            let compiled = self.cx.plans.get(D::NAME).and_then(|p| p.compiled.clone()).expect("a plan");
            LABELS.with(|l| *l.borrow_mut() = Arc::new(mithaq_runtime::fast::labels_of(&compiled)));
            let writes = d.run.writes.iter().any(|w| !matches!(w.write, mithaq::inspect::Write::Each { .. }));
            if matches!(d.run.out, Ok(Ok(_))) && writes {
                let plain = (d.run.asked.clone(), d.run.locks.clone(), d.run.writes.clone());
                let models: Vec<_> = group_model(&plain, &loop_sites(&compiled.paths)).into_iter().chain([plain]).collect();
                for m in &models {
                    let slots = collect_slots(m);
                    let class = format!("{:?}", slots.key());
                    let summary = model_key(m, &slots_of(m, None).0);
                    for (cache, key) in [(0, class), (1, summary)] {
                        let c = if cache == 0 { &mut self.by_class } else { &mut self.by_summary };
                        let k = (D::NAME.to_string(), key);
                        let tpl = match c.get(&k) {
                            Some(t) if t.as_ref().is_none_or(|t| <Conn as Store>::fits(t, &slots)) => t.clone(),
                            _ => {
                                let t = <Conn as Store>::compile_landing(&self.cx, D::NAME, m).unwrap_or(None);
                                c.insert(k, t.clone());
                                t
                            }
                        };
                        let Some(tpl) = tpl else { continue };
                        let Some(call) = <Conn as Store>::bind(&tpl, &slots, &owed_texts(m, &self.cx.dep)) else { continue };
                        self.bound += 1;
                        if let Err(e) = <Conn as Store>::verify(&self.cx, D::NAME, (&m.0, &m.1, &m.2), &call) {
                            self.wrong.push(format!("{} ({}): {}", D::NAME, ["class key", "summary key"][cache], e.chars().take(600).collect::<String>()));
                        }
                    }
                }
            }
            let ctx = mithaq_runtime::Ctx { dep: &self.cx.dep, ix: &self.cx.ix, guarantees: &self.cx.guarantees };
            let _ = mithaq_runtime::land::<D>(&ctx, &mut self.mem, &req, d);
        });
    }

    fn done(self, name: &str, at_least: usize) {
        assert!(self.bound >= at_least, "{name}: only {} bound landings checked", self.bound);
        assert!(self.wrong.is_empty(), "{name}: {} of {} bound landings differ from the engine's:\n{}", self.wrong.len(), self.bound, self.wrong.join("\n"));
        eprintln!("{name}: {} bound landings, each the engine's", self.bound);
    }
}

fn i(n: i64) -> Value {
    Value::Int(n)
}
fn t(s: &str) -> Value {
    Value::Text(s.into())
}
fn uuid(n: u64) -> String {
    format!("00000000-0000-4000-8000-{n:012}")
}

#[test]
fn tpcc_bound_landings_match_symbolic() {
    let mut x = Diff::new(&tpcc::catalog());
    for w in 1..=2 {
        x.put("Warehouse", &[("w_id", i(w)), ("w_name", t("W")), ("w_tax", i(1)), ("w_ytd", i(0))]);
        for d in 1..=2 {
            x.put("District", &[("d_w_id", i(w)), ("d_id", i(d)), ("d_name", t("D")), ("d_tax", i(2)), ("d_ytd", i(0)), ("d_next_o_id", i(1))]);
            for c in 1..=3 {
                let f: Vec<(&str, Value)> = vec![
                    ("c_w_id", i(w)),
                    ("c_d_id", i(d)),
                    ("c_id", i(c)),
                    ("c_first", t(&format!("F{c}"))),
                    ("c_middle", t("OE")),
                    ("c_last", t(&format!("L{}", c % 2))),
                    ("c_credit", t(if c == 3 { "BC" } else { "GC" })),
                    ("c_discount", i(1)),
                    ("c_balance", i(3)),
                    ("c_ytd_payment", i(0)),
                    ("c_payment_cnt", i(0)),
                    ("c_delivery_cnt", i(0)),
                    ("c_data", t("data")),
                ];
                x.put("Customer", &f);
            }
        }
        for it in 1..=4 {
            let mut f: Vec<(&str, Value)> = vec![("s_w_id", i(w)), ("s_i_id", i(it)), ("s_quantity", i(12)), ("s_ytd", i(0)), ("s_order_cnt", i(0)), ("s_remote_cnt", i(0)), ("s_data", t("s"))];
            let names = ["s_dist_01", "s_dist_02", "s_dist_03", "s_dist_04", "s_dist_05", "s_dist_06", "s_dist_07", "s_dist_08", "s_dist_09", "s_dist_10"];
            for (k, n) in names.iter().enumerate() {
                f.push((n, t(&format!("S{w}-{it}-{}", k + 1))));
            }
            x.put("Stock", &f);
        }
    }
    for it in 1..=4 {
        x.put("Article", &[("i_id", i(it)), ("i_name", t("I")), ("i_price", i(it)), ("i_data", t("d"))]);
    }
    let mut rng = mithaq_runtime::fakes::Rng::new(5);
    let mut r = |n: u64| 1 + rng.below(n) as i64;
    for k in 0..160u64 {
        let at = 1_800_000_000_000_000 + k as i64;
        match k % 8 {
            0..=3 => {
                let n = r(3);
                let lines = (1..=n).map(|q| tpcc::Line { number: q, i_id: r(4), supply_w_id: r(2), quantity: r(3) }).collect();
                x.run::<tpcc::new_order, _>(tpcc::NewOrderTx { w_id: r(2), d_id: r(2), c_id: r(3), lines, entry_d: at });
            }
            4 => {
                let by = if r(2) == 1 { tpcc::CustomerBy::Number { c_id: r(3) } } else { tpcc::CustomerBy::LastName { c_last: format!("L{}", r(2) - 1) } };
                let (w, d) = (r(2), r(2));
                x.run::<tpcc::payment, _>(tpcc::PaymentTx { w_id: w, d_id: d, c_w_id: w, c_d_id: d, customer: by, h_amount: r(3), h_date: at, h_id: tpcc::HistoryId(uuid(k)) });
            }
            5 => x.run::<tpcc::delivery, _>(tpcc::DeliveryTx { w_id: r(2), o_carrier_id: r(3), delivery_d: at }),
            6 => x.run::<tpcc::order_status, _>(tpcc::OrderStatusTx { w_id: r(2), d_id: r(2), customer: tpcc::CustomerBy::Number { c_id: r(3) } }),
            _ => x.run::<tpcc::stock_level, _>(tpcc::StockLevelTx { w_id: r(2), d_id: r(2), threshold: r(12) }),
        }
    }
    x.done("tpcc", 100);
}

#[test]
fn smallbank_bound_landings_match_symbolic() {
    let mut x = Diff::new(&sb::catalog());
    for c in 1..=3 {
        x.put("Account", &[("name", t(&format!("N{c}"))), ("customer_id", i(c))]);
        x.put("Savings", &[("customer_id", i(c)), ("balance", i(c))]);
        x.put("Checking", &[("customer_id", i(c)), ("balance", i(3))]);
    }
    let mut rng = mithaq_runtime::fakes::Rng::new(7);
    let mut r = |n: u64| 1 + rng.below(n) as i64;
    for k in 0..200 {
        let name = |n: i64| format!("N{n}");
        match k % 5 {
            0 => x.run::<sb::balance, _>(sb::Balance { name: name(r(3)) }),
            1 => x.run::<sb::deposit_checking, _>(sb::DepositChecking { name: name(r(4)), amount: r(3) }),
            2 => x.run::<sb::transact_savings, _>(sb::TransactSavings { name: name(r(3)), amount: r(3) }),
            3 => x.run::<sb::amalgamate, _>(sb::Amalgamate { from: name(r(3)), to: name(r(3)) }),
            _ => x.run::<sb::write_check, _>(sb::WriteCheck { name: name(r(3)), amount: r(3) }),
        }
    }
    x.done("smallbank", 100);
}

#[test]
fn courseware_bound_landings_match_symbolic() {
    let mut x = Diff::new(&cw::catalog());
    let mut rng = mithaq_runtime::fakes::Rng::new(9);
    let mut r = |n: u64| rng.below(n);
    for k in 0..200u64 {
        let (s, c) = (cw::StudentId(uuid(1 + r(3))), cw::CourseId(uuid(101 + r(3))));
        match k % 5 {
            0 => x.run::<cw::register, _>(cw::Register { id: s, name: "S".into() }),
            1 => x.run::<cw::add_course, _>(cw::AddCourse { id: c, name: "C".into(), capacity: 1 + r(3) as i64 }),
            2 | 3 => x.run::<cw::enroll, _>(cw::Enroll { student: s, course: c, id: cw::EnrollmentId(uuid(1000 + k)) }),
            _ => {
                if r(2) == 0 {
                    x.run::<cw::deregister, _>(cw::Deregister { student: s })
                } else {
                    x.run::<cw::cancel_course, _>(cw::CancelCourse { course: c })
                }
            }
        }
    }
    x.done("courseware", 60);
}
