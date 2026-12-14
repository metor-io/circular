//! A file's live document per branch (plan 18, D179): `repo_file` documents are keyed by repo,
//! branch and path, and lose `review`, which the synced pull request replaces.

use sea_orm_migration::prelude::*;

use super::run;

#[derive(DeriveMigrationName)]
pub struct Migration;

const UP: &[&str] = &[
    "UPDATE objects SET payload = (payload - 'review') || jsonb_build_object('doc_key',
       'repo_file:' || (payload->'target'->>'repo') || ':' || (payload->'target'->>'branch')
         || ':' || (payload->'target'->>'path'))
     WHERE type = 'doc' AND payload->'target'->>'kind' = 'repo_file'",
    "UPDATE events SET payload = (payload - 'review') || jsonb_build_object('doc_key',
       'repo_file:' || (payload->'target'->>'repo') || ':' || (payload->'target'->>'branch')
         || ':' || (payload->'target'->>'path'))
     WHERE object_type = 'doc' AND payload->'target'->>'kind' = 'repo_file'",
];

const DOWN: &[&str] = &[
    // One document per file again: the newest branch's keeps the key.
    "DELETE FROM objects o WHERE o.type = 'doc' AND o.payload->'target'->>'kind' = 'repo_file'
       AND EXISTS (SELECT 1 FROM objects n WHERE n.type = 'doc'
         AND n.payload->'target'->>'kind' = 'repo_file'
         AND n.payload->'target'->>'repo' = o.payload->'target'->>'repo'
         AND n.payload->'target'->>'path' = o.payload->'target'->>'path'
         AND (n.updated_at, n.id) > (o.updated_at, o.id))",
    "UPDATE objects SET payload = payload || jsonb_build_object('doc_key',
       'repo_file:' || (payload->'target'->>'repo') || ':' || (payload->'target'->>'path'))
     WHERE type = 'doc' AND payload->'target'->>'kind' = 'repo_file'",
    "UPDATE events SET payload = payload || jsonb_build_object('doc_key',
       'repo_file:' || (payload->'target'->>'repo') || ':' || (payload->'target'->>'path'))
     WHERE object_type = 'doc' AND payload->'target'->>'kind' = 'repo_file'",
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
