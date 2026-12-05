//! The checker's report on each benchmark, under its own catalog. Usage:
//! `cargo run -q -p mithaq-classics --example report [benchmark]`.

fn main() {
    let dep = mithaq_classics::deployment();
    let mut n = 0;
    let only = std::env::args().nth(1);
    for (name, cat) in [
        ("smallbank", mithaq_classics::smallbank::catalog()),
        ("courseware", mithaq_classics::courseware::catalog()),
        ("tpcc", mithaq_classics::tpcc::catalog()),
    ] {
        if only.as_deref().is_some_and(|o| o != name) {
            continue;
        }
        println!("######## {name}");
        let printed = mithaq_planner::report::print(&cat, &dep, &|_| None);
        n += printed.findings.len();
    }
    println!("\n######## {n} findings");
}
