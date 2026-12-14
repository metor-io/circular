//! Pull-request review's kinds (plan 16 §3). Values added to an enum can't be used in the
//! transaction that adds them, so the indexes that name them come in the next migration.

use sea_orm_migration::prelude::*;

use super::run;

#[derive(DeriveMigrationName)]
pub struct Migration;

const UP: &[&str] = &[
    "ALTER TYPE object_type ADD VALUE IF NOT EXISTS 'pull_request'",
    "ALTER TYPE object_type ADD VALUE IF NOT EXISTS 'pull_review'",
    "ALTER TYPE object_type ADD VALUE IF NOT EXISTS 'review_thread'",
    "ALTER TYPE object_type ADD VALUE IF NOT EXISTS 'review_comment'",
    "ALTER TYPE object_type ADD VALUE IF NOT EXISTS 'pull_revision'",
    "ALTER TYPE object_type ADD VALUE IF NOT EXISTS 'pull_viewer'",
];

// Postgres can't drop an enum value; the next migration's down removes their objects.
const DOWN: &[&str] = &[];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        run(manager, UP).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        run(manager, DOWN).await
    }
}
