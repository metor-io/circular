//! Schema migrations, run by `serve` on startup (plan 04) and by `circular migrate`.

use sea_orm_migration::prelude::*;

mod m20261212_000001_init;
mod m20261212_000002_sync;
mod m20261212_000003_auth;
mod m20261212_000004_writes;
mod m20261212_000005_search;
mod m20261212_000006_slugs;
mod m20261213_000007_schedule;
mod m20261213_000008_live;
mod m20261213_000009_documents;
mod m20261214_000010_pull_kinds;
mod m20261214_000011_pulls;
mod m20261214_000012_pull_search;
mod m20261214_000013_doc_branches;

/// Every migration, oldest first.
pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![
            Box::new(m20261212_000001_init::Migration),
            Box::new(m20261212_000002_sync::Migration),
            Box::new(m20261212_000003_auth::Migration),
            Box::new(m20261212_000004_writes::Migration),
            Box::new(m20261212_000005_search::Migration),
            Box::new(m20261212_000006_slugs::Migration),
            Box::new(m20261213_000007_schedule::Migration),
            Box::new(m20261213_000008_live::Migration),
            Box::new(m20261213_000009_documents::Migration),
            Box::new(m20261214_000010_pull_kinds::Migration),
            Box::new(m20261214_000011_pulls::Migration),
            Box::new(m20261214_000012_pull_search::Migration),
            Box::new(m20261214_000013_doc_branches::Migration),
        ]
    }
}

/// Runs raw statements in order. The sea-query DSL handles partial, expression and GIN indexes
/// and enum types unevenly, so migrations are SQL.
pub(super) async fn run(manager: &SchemaManager<'_>, stmts: &[&str]) -> Result<(), DbErr> {
    let conn = manager.get_connection();
    for s in stmts {
        conn.execute_unprepared(s).await?;
    }
    Ok(())
}
