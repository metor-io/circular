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

/// The Postgres `LISTEN`/`NOTIFY` channel for object events.
pub const EVENTS_CHANNEL: &str = "circular_events";

/// Runs all pending migrations against `pool`.
pub async fn migrate(pool: &PgPool) -> Result<()> {
    let db = SqlxPostgresConnector::from_sqlx_postgres_pool(pool.clone());
    Migrator::up(&db, None)
        .await
        .map_err(ServerError::Migration)
}
