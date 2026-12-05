//! Exports the three classical benchmarks: `cargo run -p mithaq-classics --bin mithaq-classics-export -- --out DIR`.

fn main() -> std::process::ExitCode {
    let dep = mithaq_classics::deployment();
    let (smallbank, courseware, tpcc) = (
        mithaq_classics::smallbank::catalog(),
        mithaq_classics::courseware::catalog(),
        mithaq_classics::tpcc::catalog(),
    );
    mithaq_cli::export_main_named(&[("smallbank", &smallbank), ("courseware", &courseware), ("tpcc", &tpcc)], &dep)
}
