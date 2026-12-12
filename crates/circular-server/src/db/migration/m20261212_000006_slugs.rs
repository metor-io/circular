//! Workspace slugs (plan 07 §2, D99): unique among current slugs. Workspaces stored before
//! slugs have none; the server gives them one through `Tx` at startup, so the change has a
//! version and an event like any other.

use sea_orm_migration::prelude::*;

use super::run;

#[derive(DeriveMigrationName)]
pub struct Migration;

const UP: &[&str] = &["CREATE UNIQUE INDEX objects_workspace_slug ON objects ((payload->>'slug'))
     WHERE type = 'workspace' AND payload ? 'slug'"];

const DOWN: &[&str] = &["DROP INDEX objects_workspace_slug"];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        run(manager, UP).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        run(manager, DOWN).await
    }
}
