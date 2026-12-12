//! Sync's tables (plan 02 §5–6): the webhook inbox, the refetch queue and reconciliation state,
//! plus the indexes sync's lookups need.

use sea_orm_migration::prelude::*;

use super::run;

#[derive(DeriveMigrationName)]
pub struct Migration;

const UP: &[&str] = &[
    "CREATE TABLE webhook_deliveries (
       id            text PRIMARY KEY,
       event         text NOT NULL,
       action        text,
       installation  bigint,
       payload       jsonb NOT NULL,
       received_at   timestamptz NOT NULL DEFAULT now(),
       attempts      integer NOT NULL DEFAULT 0,
       next_attempt  timestamptz NOT NULL DEFAULT now(),
       processed_at  timestamptz,
       error         text)",
    "CREATE INDEX webhook_deliveries_pending ON webhook_deliveries (next_attempt) WHERE processed_at IS NULL",
    "CREATE INDEX webhook_deliveries_processed ON webhook_deliveries (processed_at) WHERE processed_at IS NOT NULL",
    // One row per thing to refetch. `generation` counts signals, so a worker that finishes
    // while a newer signal arrived leaves the row for another pass; `leased_until` hands a row
    // to one worker without holding a transaction open across the GitHub call.
    "CREATE TABLE sync_targets (
       kind          text NOT NULL CHECK (kind IN
                       ('issue', 'item', 'comment', 'comments', 'project', 'repo', 'order', 'ref')),
       node_id       text NOT NULL,
       workspace     text,
       installation  bigint NOT NULL,
       previous      text,
       source        text NOT NULL CHECK (source IN ('webhook', 'poll', 'circular', 'reconcile')),
       actor         text,
       github_at     timestamptz,
       not_before    timestamptz NOT NULL DEFAULT now(),
       leased_until  timestamptz,
       generation    bigint NOT NULL DEFAULT 0,
       attempts      integer NOT NULL DEFAULT 0,
       error         text,
       PRIMARY KEY (kind, node_id),
       CHECK (kind NOT IN ('item', 'project', 'order') OR workspace IS NOT NULL))",
    "CREATE INDEX sync_targets_due ON sync_targets (not_before)",
    "CREATE TABLE sync_state (
       workspace        text PRIMARY KEY,
       last_incremental timestamptz,
       last_full        timestamptz,
       repo_watermarks  jsonb NOT NULL DEFAULT '{}',
       item_updated_at  jsonb NOT NULL DEFAULT '{}')",
    "CREATE INDEX objects_issue_former_refs ON objects USING gin ((payload->'former_refs')) WHERE type = 'issue'",
    "CREATE INDEX objects_issue_labels ON objects USING gin ((payload->'labels') jsonb_path_ops) WHERE type = 'issue'",
    "CREATE INDEX objects_issue_milestone ON objects ((payload->>'milestone')) WHERE type = 'issue'",
    "CREATE INDEX objects_repo_former_names ON objects USING gin ((payload->'former_names')) WHERE type = 'repo'",
    "CREATE INDEX objects_workspace_project ON objects ((payload->'project'->>'id')) WHERE type = 'workspace'",
];

const DOWN: &[&str] = &[
    "DROP INDEX objects_workspace_project",
    "DROP INDEX objects_repo_former_names",
    "DROP INDEX objects_issue_milestone",
    "DROP INDEX objects_issue_labels",
    "DROP INDEX objects_issue_former_refs",
    "DROP TABLE sync_state",
    "DROP TABLE sync_targets",
    "DROP TABLE webhook_deliveries",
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
