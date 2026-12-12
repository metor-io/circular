//! The initial schema (plan 01 §5.1): objects, the watch feed and the field-change log.

use sea_orm_migration::prelude::*;

use super::run;

#[derive(DeriveMigrationName)]
pub struct Migration;

const UP: &[&str] = &[
    // CACHE 1: the watch hub's horizon relies on it (D56, as in metor-ci).
    "CREATE SEQUENCE circular_version_seq AS bigint CACHE 1",
    "CREATE TYPE object_type AS ENUM (
       'issue', 'project_item', 'comment', 'repo', 'user', 'label', 'milestone',
       'workspace', 'member', 'view', 'chart', 'session', 'user_token', 'write_job')",
    // version has no default: only Tx assigns it. No foreign keys between objects: sync may see
    // an item before its issue (plan 01 §5.1).
    "CREATE TABLE objects (
       id text PRIMARY KEY,
       type object_type NOT NULL,
       workspace text,
       version bigint NOT NULL,
       payload jsonb NOT NULL,
       created_at timestamptz NOT NULL DEFAULT now(),
       updated_at timestamptz NOT NULL DEFAULT now(),
       CHECK ((workspace IS NOT NULL) = (type IN ('project_item', 'member', 'view', 'chart', 'write_job'))))",
    "CREATE INDEX objects_type_version ON objects (type, version)",
    "CREATE INDEX objects_workspace ON objects (workspace, type) WHERE workspace IS NOT NULL",
    // Issues: by repo and number (references, webhooks), by parent (sub-issue trees), by blocker.
    "CREATE UNIQUE INDEX objects_issue_ref ON objects ((payload->>'repo'), ((payload->>'number')::bigint)) WHERE type = 'issue'",
    "CREATE INDEX objects_issue_parent ON objects ((payload->>'parent')) WHERE type = 'issue'",
    "CREATE INDEX objects_issue_blocked_by ON objects USING gin ((payload->'blocked_by') jsonb_path_ops) WHERE type = 'issue'",
    // Project items: one per workspace and issue; board order within a status; date ranges.
    "CREATE UNIQUE INDEX objects_item_issue ON objects (workspace, (payload->>'issue')) WHERE type = 'project_item'",
    "CREATE INDEX objects_item_status ON objects (workspace, (payload->>'status'), (payload->>'position')) WHERE type = 'project_item'",
    "CREATE INDEX objects_item_dates ON objects (workspace, (payload->>'start'), (payload->>'target')) WHERE type = 'project_item'",
    "CREATE INDEX objects_comment_issue ON objects ((payload->>'issue'), created_at) WHERE type = 'comment'",
    "CREATE UNIQUE INDEX objects_repo_name ON objects (lower(payload->>'owner'), lower(payload->>'name')) WHERE type = 'repo'",
    "CREATE UNIQUE INDEX objects_member ON objects (workspace, (payload->>'user')) WHERE type = 'member'",
    // The object-level watch feed. Prunable; field_events is not.
    "CREATE TABLE events (
       seq bigint PRIMARY KEY,
       xid xid8 NOT NULL DEFAULT pg_current_xact_id(),
       object_type object_type NOT NULL,
       object_id text NOT NULL,
       workspace text,
       op text NOT NULL CHECK (op IN ('create', 'update', 'delete')),
       payload jsonb,
       created_at timestamptz NOT NULL DEFAULT now(),
       CHECK (op <> 'delete' OR payload IS NULL),
       CHECK (object_type NOT IN ('session', 'user_token') OR payload IS NULL))",
    "CREATE INDEX events_object ON events (object_id, seq)",
    "CREATE INDEX events_created_at ON events (created_at)",
    "CREATE TABLE event_watermark (
       id boolean PRIMARY KEY DEFAULT true CHECK (id),
       pruned_through bigint NOT NULL DEFAULT 0)",
    "INSERT INTO event_watermark DEFAULT VALUES",
    // D44, D63: one row per changed logged field, kept forever.
    "CREATE TABLE field_events (
       id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
       seq bigint NOT NULL,
       object_type object_type NOT NULL,
       object_id text NOT NULL,
       workspace text,
       field text NOT NULL,
       old jsonb,
       new jsonb,
       actor text,
       source text NOT NULL CHECK (source IN ('webhook', 'poll', 'circular', 'reconcile')),
       observed_at timestamptz NOT NULL DEFAULT now(),
       github_at timestamptz)",
    "CREATE INDEX field_events_object ON field_events (object_id, id)",
    "CREATE INDEX field_events_workspace ON field_events (workspace, field, observed_at) WHERE workspace IS NOT NULL",
];

const DOWN: &[&str] = &[
    "DROP TABLE field_events",
    "DROP TABLE event_watermark",
    "DROP TABLE events",
    "DROP TABLE objects",
    "DROP TYPE object_type",
    "DROP SEQUENCE circular_version_seq",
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
