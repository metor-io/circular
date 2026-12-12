//! Search's tables (plan 06 §3.1): one document per issue, and the issues waiting to be
//! reindexed. Both are derived from `objects` and can be rebuilt at will.

use sea_orm_migration::prelude::*;

use super::run;

#[derive(DeriveMigrationName)]
pub struct Migration;

const UP: &[&str] = &[
    "CREATE EXTENSION IF NOT EXISTS vector",
    "CREATE TABLE search_docs (
       issue      text PRIMARY KEY,
       tsv        tsvector NOT NULL,
       -- NULL until embedded, or with no model.
       embedding  vector(384),
       -- The hash of the embedded text, so unchanged issues aren't embedded again.
       text_hash  bytea,
       model      text,
       indexed_at timestamptz NOT NULL DEFAULT now())",
    "CREATE INDEX search_docs_tsv ON search_docs USING gin (tsv)",
    // Vectors are normalized, so the inner product is the cosine.
    "CREATE INDEX search_docs_embedding ON search_docs USING hnsw (embedding vector_ip_ops)",
    "CREATE TABLE search_dirty (
       issue text PRIMARY KEY,
       since timestamptz NOT NULL DEFAULT now())",
    // Everything already stored is indexed on first start.
    "INSERT INTO search_dirty (issue) SELECT id FROM objects WHERE type = 'issue'",
];

const DOWN: &[&str] = &["DROP TABLE search_dirty", "DROP TABLE search_docs"];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        run(manager, UP).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        run(manager, DOWN).await
    }
}
