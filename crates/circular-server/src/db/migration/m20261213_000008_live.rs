//! Live documents (plan 13 §6): the `doc` kind, and `doc_ops`, the edit log behind it.

use sea_orm_migration::prelude::*;

use super::run;

#[derive(DeriveMigrationName)]
pub struct Migration;

const UP: &[&str] = &[
    "ALTER TYPE object_type ADD VALUE IF NOT EXISTS 'doc'",
    // A target's document. Other kinds have no `doc_key`, and nulls never collide. The
    // predicate can't name 'doc': a value added in a transaction can't be used in it.
    "CREATE UNIQUE INDEX objects_doc_key ON objects ((payload->>'doc_key'))",
    // Seq order is commit order: writers hold a transaction advisory lock per document.
    "CREATE TABLE doc_ops (
       doc      text NOT NULL,
       epoch    integer NOT NULL,
       seq      bigint NOT NULL,
       replica  integer NOT NULL,
       lamport  bigint NOT NULL,
       op       jsonb NOT NULL,
       at       timestamptz NOT NULL DEFAULT now(),
       PRIMARY KEY (doc, epoch, lamport, replica),
       UNIQUE (doc, epoch, seq))",
];

const DOWN: &[&str] = &[
    "DROP TABLE doc_ops",
    "DROP INDEX objects_doc_key",
    // Postgres can't drop an enum value; `doc` objects go, and the value stays unused.
    "DELETE FROM objects WHERE type::text = 'doc'",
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
