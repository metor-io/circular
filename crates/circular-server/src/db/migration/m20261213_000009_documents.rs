//! Documents (plan 14): the `document` kind, the `docs` sync target, the text sync last read
//! for the indexer, and the index's sections and links.

use sea_orm_migration::prelude::*;

use super::run;

#[derive(DeriveMigrationName)]
pub struct Migration;

const UP: &[&str] = &[
    "ALTER TYPE object_type ADD VALUE IF NOT EXISTS 'document'",
    // Documents are found by repo and path. Other kinds have no `path`.
    "CREATE INDEX objects_document_path ON objects ((payload->>'repo'), (payload->>'path'))
       WHERE payload ? 'path'",
    "ALTER TABLE sync_targets DROP CONSTRAINT sync_targets_kind_check",
    "ALTER TABLE sync_targets ADD CONSTRAINT sync_targets_kind_check CHECK (kind IN
       ('issue', 'item', 'comment', 'comments', 'project', 'repo', 'order', 'ref', 'team',
        'revoked', 'docs'))",
    // What sync read of each document, so the indexer never calls GitHub. Derived: sync's
    // reconciliation rewrites it.
    "CREATE TABLE document_text (
       document  text PRIMARY KEY,
       blob      text NOT NULL,
       text      text NOT NULL)",
    // A document's sections (plan 14 §7.2): each one embedded and ranked on its own.
    "CREATE TABLE search_sections (
       document   text NOT NULL,
       ordinal    integer NOT NULL,
       headings   jsonb NOT NULL,
       range_lo   integer NOT NULL,
       range_hi   integer NOT NULL,
       body       text NOT NULL,
       tsv        tsvector NOT NULL,
       embedding  vector(384),
       text_hash  bytea,
       model      text,
       PRIMARY KEY (document, ordinal))",
    "CREATE INDEX search_sections_tsv ON search_sections USING gin (tsv)",
    "CREATE INDEX search_sections_embedding ON search_sections USING hnsw (embedding vector_ip_ops)",
    "CREATE TABLE search_dirty_docs (
       document  text PRIMARY KEY,
       since     timestamptz NOT NULL DEFAULT now())",
    // Each document's issue references and relative links, for "Mentioned in" (§7.5).
    "CREATE TABLE search_links (
       document  text NOT NULL,
       kind      text NOT NULL CHECK (kind IN ('issue', 'document')),
       target    text NOT NULL,
       PRIMARY KEY (document, kind, target))",
    "CREATE INDEX search_links_target ON search_links (kind, target)",
];

const DOWN: &[&str] = &[
    "DROP TABLE search_links",
    "DROP TABLE search_dirty_docs",
    "DROP TABLE search_sections",
    "DROP TABLE document_text",
    "DELETE FROM sync_targets WHERE kind = 'docs'",
    "ALTER TABLE sync_targets DROP CONSTRAINT sync_targets_kind_check",
    "ALTER TABLE sync_targets ADD CONSTRAINT sync_targets_kind_check CHECK (kind IN
       ('issue', 'item', 'comment', 'comments', 'project', 'repo', 'order', 'ref', 'team',
        'revoked'))",
    "DROP INDEX objects_document_path",
    // Postgres can't drop an enum value; `document` objects go, and the value stays unused.
    "DELETE FROM objects WHERE type::text = 'document'",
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
