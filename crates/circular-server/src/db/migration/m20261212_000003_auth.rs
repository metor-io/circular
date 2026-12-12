//! Auth's tables (plan 03 §6.1): sign-in attempts and one-time codes, the indexes that find a
//! user's sessions, token and memberships, and the sync target kinds membership needs.

use sea_orm_migration::prelude::*;

use super::run;

#[derive(DeriveMigrationName)]
pub struct Migration;

const UP: &[&str] = &[
    // Valid for 10 minutes; taken with DELETE … RETURNING so each is used once.
    "CREATE TABLE signin_attempts (
       state            text PRIMARY KEY,
       pkce_verifier    text NOT NULL,
       client_challenge text NOT NULL,
       return_to        text NOT NULL,
       created_at       timestamptz NOT NULL DEFAULT now())",
    // Only the hash is stored, so a database read can't redeem a code.
    "CREATE TABLE signin_codes (
       code_hash        bytea PRIMARY KEY,
       session          text NOT NULL,
       client_challenge text NOT NULL,
       expires_at       timestamptz NOT NULL)",
    "CREATE UNIQUE INDEX objects_user_token_user ON objects ((payload->>'user')) WHERE type = 'user_token'",
    "CREATE INDEX objects_session_user ON objects ((payload->>'user')) WHERE type = 'session'",
    // Unique, so two writers can never give one user two memberships of a workspace.
    "CREATE UNIQUE INDEX objects_member_user ON objects ((payload->>'user'), workspace) WHERE type = 'member'",
    "ALTER TABLE sync_targets DROP CONSTRAINT sync_targets_kind_check",
    "ALTER TABLE sync_targets ADD CONSTRAINT sync_targets_kind_check CHECK (kind IN
       ('issue', 'item', 'comment', 'comments', 'project', 'repo', 'order', 'ref', 'team', 'revoked'))",
];

const DOWN: &[&str] = &[
    "DELETE FROM sync_targets WHERE kind IN ('team', 'revoked')",
    "ALTER TABLE sync_targets DROP CONSTRAINT sync_targets_kind_check",
    "ALTER TABLE sync_targets ADD CONSTRAINT sync_targets_kind_check CHECK (kind IN
       ('issue', 'item', 'comment', 'comments', 'project', 'repo', 'order', 'ref'))",
    "DROP INDEX objects_member_user",
    "DROP INDEX objects_session_user",
    "DROP INDEX objects_user_token_user",
    "DROP TABLE signin_codes",
    "DROP TABLE signin_attempts",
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
