//! Exports a gap report's reproduction: `cargo run -q -p venue-desk --example gap_repro -- --out DIR`.
#[path = "../gaps/gap-nullable-dependent-lock/repro.rs"]
mod repro;

fn main() -> std::process::ExitCode {
    let dep = mithaq_pg::deployment(&[("Parent", "parents"), ("Part", "parts")], &[]);
    mithaq_cli::export_main(&repro::catalog(), &dep)
}
