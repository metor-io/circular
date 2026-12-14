//! Pull requests in search (plan 16 §10, D162): `search_docs` rows gain a kind, and every
//! stored pull request is indexed on first start. `search_docs.issue` and `search_dirty.issue`
//! now hold a pull request's id as well as an issue's.

use sea_orm_migration::prelude::*;

use super::run;

#[derive(DeriveMigrationName)]
pub struct Migration;

const UP: &[&str] = &[
    "ALTER TABLE search_docs ADD COLUMN kind text NOT NULL DEFAULT 'issue'
       CHECK (kind IN ('issue', 'pull'))",
    "INSERT INTO search_dirty (issue) SELECT id FROM objects WHERE type = 'pull_request'
       ON CONFLICT DO NOTHING",
];

const DOWN: &[&str] = &[
    "DELETE FROM search_dirty WHERE issue IN (SELECT id FROM objects WHERE type = 'pull_request')",
    "DELETE FROM search_docs WHERE kind = 'pull'",
    "ALTER TABLE search_docs DROP COLUMN kind",
];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        run(manager, UP).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        run(manager, DOWN).await
    }
}
