//! Scheduling (plan 10 §7): the issues that hold a link, which the server's scheduling graph is
//! built from on each `POST …/schedule` rather than from the whole Project.

use sea_orm_migration::prelude::*;

use super::run;

#[derive(DeriveMigrationName)]
pub struct Migration;

const UP: &[&str] = &["CREATE INDEX objects_issue_linked ON objects (id)
     WHERE type = 'issue'
       AND (payload->'blocked_by' <> '[]'::jsonb OR payload->'meta'->>'state' = 'valid')"];

const DOWN: &[&str] = &["DROP INDEX objects_issue_linked"];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        run(manager, UP).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        run(manager, DOWN).await
    }
}
