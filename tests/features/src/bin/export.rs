//! Exports the feature cases: `cargo run -p mithaq-features --bin mithaq-features-export -- --out DIR`.

use mithaq_features as f;

fn main() -> std::process::ExitCode {
    let dep = mithaq_pg::deployment(f::TABLES, &[]);
    mithaq_cli::export_main_named(
        &[
            ("nullable_lock", &f::nullable_lock::catalog()),
            ("booking_refund", &f::booking_refund::catalog()),
            ("one_marked", &f::one_marked::catalog()),
            ("unique_name", &f::unique_name::catalog()),
            ("whole_lock", &f::whole_lock::catalog()),
            ("count_own_writes", &f::count_own_writes::catalog()),
            ("copied_value", &f::copied_value::catalog()),
            ("list_compare_delete", &f::list_compare_delete::catalog()),
            ("name_per_owner", &f::name_per_owner::catalog()),
            ("insert_from_selection", &f::insert_from_selection::catalog()),
            ("parent_lock_children", &f::parent_lock_children::catalog()),
            ("pay_for_booking", &f::pay_for_booking_send::catalog()),
        ],
        &dep,
    )
}
