//! Pull-request review (plan 16 §3): the indexes of its kinds, its sync targets, blob storage,
//! pull request watermarks, and `comment.issue` becoming `comment.subject` (D163).

use sea_orm_migration::prelude::*;

use super::run;

#[derive(DeriveMigrationName)]
pub struct Migration;

const UP: &[&str] = &[
    // A user's own state on a pull request: one per owner and pull request (D150).
    "CREATE UNIQUE INDEX objects_pull_viewer ON objects ((payload->>'owner'), (payload->>'pull'))
       WHERE type = 'pull_viewer'",
    "CREATE UNIQUE INDEX objects_pull_ref ON objects ((payload->>'repo'), ((payload->>'number')::bigint))
       WHERE type = 'pull_request'",
    "CREATE INDEX objects_pull_open ON objects ((payload->>'repo'))
       WHERE type = 'pull_request' AND payload->>'state' = 'open'",
    "CREATE INDEX objects_pull_head ON objects ((payload->'head'->>'oid')) WHERE type = 'pull_request'",
    "CREATE INDEX objects_pull_closes ON objects USING gin ((payload->'closes')) WHERE type = 'pull_request'",
    "CREATE INDEX objects_by_pull ON objects ((payload->>'pull'))
       WHERE type IN ('pull_review', 'review_thread', 'review_comment', 'pull_revision')",
    "CREATE UNIQUE INDEX objects_revision_head ON objects ((payload->>'pull'), (payload->>'head'))
       WHERE type = 'pull_revision'",
    // A comment is on an issue or a pull request: `{"issue": id}` or `{"pull": id}`.
    "UPDATE objects SET payload = (payload - 'issue')
       || jsonb_build_object('subject', jsonb_build_object('issue', payload->'issue'))
     WHERE type = 'comment' AND payload ? 'issue'",
    "UPDATE events SET payload = (payload - 'issue')
       || jsonb_build_object('subject', jsonb_build_object('issue', payload->'issue'))
     WHERE object_type = 'comment' AND payload ? 'issue'",
    "DROP INDEX objects_comment_issue",
    "CREATE INDEX objects_comment_issue ON objects ((payload->'subject'->>'issue'), created_at)
       WHERE type = 'comment'",
    "CREATE INDEX objects_comment_pull ON objects ((payload->'subject'->>'pull'), created_at)
       WHERE type = 'comment'",
    "ALTER TABLE sync_targets DROP CONSTRAINT sync_targets_kind_check",
    "ALTER TABLE sync_targets ADD CONSTRAINT sync_targets_kind_check CHECK (kind IN
       ('issue', 'item', 'comment', 'comments', 'project', 'repo', 'order', 'ref', 'team',
        'revoked', 'docs', 'pull', 'pull_body', 'pull_threads', 'pull_revision', 'pull_list',
        'merge_queue', 'pull_viewer'))",
    // Immutable blob contents (D153). Derived; safe to truncate.
    "CREATE TABLE git_blobs (
       repo       text NOT NULL,
       oid        text NOT NULL,
       size       integer NOT NULL,
       is_binary  boolean NOT NULL,
       bytes      bytea NOT NULL,
       fetched_at timestamptz NOT NULL DEFAULT now(),
       read_at    timestamptz NOT NULL DEFAULT now(),
       PRIMARY KEY (repo, oid))",
    "CREATE INDEX git_blobs_read_at ON git_blobs (read_at)",
    // Per review repo, the newest pull request `updatedAt` the hourly pass has seen.
    "ALTER TABLE sync_state ADD COLUMN pull_watermarks jsonb NOT NULL DEFAULT '{}'",
];

const DOWN: &[&str] = &[
    "ALTER TABLE sync_state DROP COLUMN pull_watermarks",
    "DROP TABLE git_blobs",
    "DELETE FROM sync_targets WHERE kind IN ('pull', 'pull_body', 'pull_threads', 'pull_revision',
       'pull_list', 'merge_queue', 'pull_viewer')",
    "ALTER TABLE sync_targets DROP CONSTRAINT sync_targets_kind_check",
    "ALTER TABLE sync_targets ADD CONSTRAINT sync_targets_kind_check CHECK (kind IN
       ('issue', 'item', 'comment', 'comments', 'project', 'repo', 'order', 'ref', 'team',
        'revoked', 'docs'))",
    // Pull request conversation comments have no issue to go back to.
    "DELETE FROM objects WHERE type = 'comment' AND payload->'subject' ? 'pull'",
    "DROP INDEX objects_comment_pull",
    "DROP INDEX objects_comment_issue",
    "UPDATE objects SET payload = (payload - 'subject')
       || jsonb_build_object('issue', payload->'subject'->'issue')
     WHERE type = 'comment' AND payload ? 'subject'",
    "UPDATE events SET payload = (payload - 'subject')
       || jsonb_build_object('issue', payload->'subject'->'issue')
     WHERE object_type = 'comment' AND payload ? 'subject'",
    "CREATE INDEX objects_comment_issue ON objects ((payload->>'issue'), created_at) WHERE type = 'comment'",
    "DROP INDEX objects_revision_head",
    "DROP INDEX objects_by_pull",
    "DROP INDEX objects_pull_closes",
    "DROP INDEX objects_pull_head",
    "DROP INDEX objects_pull_open",
    "DROP INDEX objects_pull_ref",
    "DROP INDEX objects_pull_viewer",
    "DELETE FROM objects WHERE type::text IN ('pull_request', 'pull_review', 'review_thread',
       'review_comment', 'pull_revision', 'pull_viewer')",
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
