//! Postgres schema, migrations, raw SQL, row conversions and the write transaction.

pub mod convert;
pub mod migration;
pub mod sql;
pub mod tx;

use sea_orm::SqlxPostgresConnector;
use sea_orm_migration::MigratorTrait;
use sqlx::PgPool;

pub use convert::{EventRow, FieldEventRow, ObjectRow};
pub use migration::Migrator;
pub use tx::{LockMode, Tx, with_retry};

use crate::error::{Result, ServerError};

pub use crate::hub::EVENTS_CHANNEL;

/// Runs all pending migrations against `pool`.
pub async fn migrate(pool: &PgPool) -> Result<()> {
    let db = SqlxPostgresConnector::from_sqlx_postgres_pool(pool.clone());
    Migrator::up(&db, None)
        .await
        .map_err(ServerError::Migration)
}

/// Deletes `events` rows older than `days` and advances the watermark past them, in one
/// transaction (D86). A watch resuming from before the watermark must reload its snapshot.
/// `field_events` are kept forever (D44). Returns the rows deleted.
pub async fn prune_events(pool: &PgPool, days: u32) -> Result<u64> {
    const SQL: &str = "WITH gone AS (
           DELETE FROM events WHERE created_at < now() - make_interval(days => $1) RETURNING seq)
         UPDATE event_watermark
         SET pruned_through = GREATEST(pruned_through, (SELECT coalesce(max(seq), 0) FROM gone))
         RETURNING (SELECT count(*) FROM gone)";
    let n: i64 = sqlx::query_scalar(SQL)
        .bind(i32::try_from(days).unwrap_or(i32::MAX))
        .fetch_one(pool)
        .await?;
    Ok(u64::try_from(n).unwrap_or(0))
}
