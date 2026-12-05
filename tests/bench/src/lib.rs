//! Each benchmark is a module with its kinds, its deeds and its catalog; the tables are this
//! crate's own (`schema.sql`), in a database of their own.

pub mod courseware;
pub mod smallbank;
pub mod tpcc;

/// The Postgres keeper deployment for all three classical benchmarks.
pub fn deployment() -> mithaq_planner::Deployment {
    let mut dep = mithaq_pg::deployment(&[], &[]);
    for schema in [smallbank::SmallBank::schema(), courseware::Courseware::schema(), tpcc::Tpcc::schema()] {
        if let Some(keeper) = dep.keepers.get_mut(schema.arena) {
            mithaq_planner::populate_keeper_from_schema(&schema, keeper);
        }
    }
    dep
}
