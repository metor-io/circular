//! Sync's database access: object helpers over [`Tx`], the refetch queue, the inbox and
//! reconciliation state.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use circular_types::{FieldSource, Object, Provenance, Spec, UserId, Workspace, WorkspaceId};
use serde_json::Value;
use sqlx::{PgConnection, PgPool};

use crate::db::convert::{ConvertError, ObjectRow};
use crate::db::{LockMode, Tx};
use crate::error::{Result, ServerError};

macro_rules! select_objects {
    ($($rest:tt)+) => {
        concat!(
            "SELECT id, type::text AS type, workspace, version, payload, created_at, updated_at \
             FROM objects ",
            $($rest)+
        )
    };
}
pub(crate) use select_objects;

/// Reads the `T` with `id`, if there is one.
pub async fn find<T: Spec>(conn: &mut PgConnection, id: &T::Id) -> Result<Option<Object<T>>> {
    let row = sqlx::query_as::<_, ObjectRow>(crate::db::sql::FIND_OBJECT)
        .bind(id.as_ref())
        .bind(T::TYPE.as_str())
        .fetch_optional(conn)
        .await?;
    Ok(row.map(Object::try_from).transpose()?)
}

/// Every `T` matching `sql`, a full `SELECT` built with [`select_objects`] and binding `arg`.
pub async fn list<T: Spec>(
    conn: &mut PgConnection,
    sql: &'static str,
    arg: &str,
) -> Result<Vec<Object<T>>> {
    let rows = sqlx::query_as::<_, ObjectRow>(sql)
        .bind(arg)
        .fetch_all(conn)
        .await?;
    Ok(rows
        .into_iter()
        .map(Object::try_from)
        .collect::<Result<_, _>>()?)
}

/// Locks the `T` with `id` for an update or delete, if there is one.
pub async fn lock<T: Spec>(tx: &mut Tx, id: &T::Id, mode: LockMode) -> Result<Option<Object<T>>> {
    match tx.lock::<T>(id, mode, None).await {
        Ok(o) => Ok(Some(o)),
        Err(ServerError::NotFound { .. }) => Ok(None),
        Err(e) => Err(e),
    }
}

/// What [`put`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Put {
    Created,
    Updated,
    Unchanged,
}

/// Inserts `spec`, or updates the stored object if it differs, so an unchanged refetch never
/// bumps the version (plan 02 §5.3). Returns what it did and the previous spec.
pub async fn put<T: Spec>(
    tx: &mut Tx,
    id: T::Id,
    spec: &T,
    provenance: &Provenance,
) -> Result<(Put, Option<T>)> {
    match lock::<T>(tx, &id, LockMode::NoKeyUpdate).await? {
        Some(old) if &old.spec == spec => Ok((Put::Unchanged, Some(old.spec))),
        Some(old) => {
            tx.update(&old, spec, provenance).await?;
            Ok((Put::Updated, Some(old.spec)))
        }
        None => {
            tx.insert(id, spec, provenance).await?;
            Ok((Put::Created, None))
        }
    }
}

/// Deletes the `T` with `id` if there is one. Returns whether it existed.
pub async fn remove<T: Spec>(tx: &mut Tx, id: &T::Id, provenance: &Provenance) -> Result<bool> {
    match lock::<T>(tx, id, LockMode::Update).await? {
        Some(old) => {
            tx.delete(&old, provenance).await?;
            Ok(true)
        }
        None => Ok(false),
    }
}

/// The workspace whose Project is `project`.
pub async fn workspace_for_project(
    conn: &mut PgConnection,
    project: &str,
) -> Result<Option<Object<Workspace>>> {
    const SQL: &str = select_objects!(
        "WHERE type = 'workspace' AND payload->'project'->>'id' = $1 ORDER BY id LIMIT 1"
    );
    Ok(list::<Workspace>(conn, SQL, project).await?.pop())
}

/// Every workspace.
pub async fn workspaces(conn: &mut PgConnection) -> Result<Vec<Object<Workspace>>> {
    const SQL: &str = select_objects!("WHERE type = 'workspace' AND $1 = $1 ORDER BY id");
    list(conn, SQL, "").await
}

// --- The refetch queue -------------------------------------------------------------------------

/// What a sync target refetches (plan 02 §5.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Issue,
    Item,
    Comment,
    /// All of an issue's comments, keyed by the issue.
    Comments,
    Project,
    Repo,
    /// A workspace's board order, keyed by its Project.
    Order,
    /// An issue known only by `owner/repo#N`, such as a predecessor outside every workspace.
    Ref,
    /// A GitHub team's members, keyed by the team (plan 03 §6.5).
    Team,
    /// A user who revoked the App, keyed by the user: their token and sessions go.
    Revoked,
    /// A repo's documents and reviews, keyed by the repo (plan 14 §3).
    Docs,
    /// A pull request's head, keyed by the pull request (plan 16 §4.4).
    Pull,
    /// A pull request's body, read only when someone opens it (gap-fill 9).
    PullBody,
    /// A pull request's reviews, review threads and review comments.
    PullThreads,
    /// A base branch's merge queue, keyed by `repo:branch`.
    MergeQueue,
    /// A review repo's pull requests, listed in full and refetched, keyed by the repo; the
    /// pass that bootstraps review (plan 16 §4.6).
    PullList,
    /// One head of a pull request to record as a revision, keyed by `pull:head` (plan 16
    /// §4.3). `previous` carries why: see [`RevisionCause`](super::revisions::RevisionCause).
    PullRevision,
    /// One user's own state on a pull request, keyed by `owner:pull`, read with the owner's
    /// token (plan 16 §8).
    PullViewer,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Issue => "issue",
            Self::Item => "item",
            Self::Comment => "comment",
            Self::Comments => "comments",
            Self::Project => "project",
            Self::Repo => "repo",
            Self::Order => "order",
            Self::Ref => "ref",
            Self::Team => "team",
            Self::Revoked => "revoked",
            Self::Docs => "docs",
            Self::Pull => "pull",
            Self::PullBody => "pull_body",
            Self::PullThreads => "pull_threads",
            Self::MergeQueue => "merge_queue",
            Self::PullList => "pull_list",
            Self::PullRevision => "pull_revision",
            Self::PullViewer => "pull_viewer",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "issue" => Self::Issue,
            "item" => Self::Item,
            "comment" => Self::Comment,
            "comments" => Self::Comments,
            "project" => Self::Project,
            "repo" => Self::Repo,
            "order" => Self::Order,
            "ref" => Self::Ref,
            "team" => Self::Team,
            "revoked" => Self::Revoked,
            "docs" => Self::Docs,
            "pull" => Self::Pull,
            "pull_body" => Self::PullBody,
            "pull_threads" => Self::PullThreads,
            "merge_queue" => Self::MergeQueue,
            "pull_list" => Self::PullList,
            "pull_revision" => Self::PullRevision,
            "pull_viewer" => Self::PullViewer,
            _ => return None,
        })
    }
}

/// A queued refetch.
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub kind: Kind,
    pub node_id: String,
    pub workspace: Option<WorkspaceId>,
    pub installation: u64,
    /// For a transferred issue, the node it had before (plan 02 §5.5).
    pub previous: Option<String>,
    pub provenance: Provenance,
    pub generation: i64,
    pub attempts: i32,
}

impl Target {
    /// A target to enqueue.
    pub fn new(
        kind: Kind,
        node_id: impl Into<String>,
        installation: u64,
        provenance: Provenance,
    ) -> Self {
        Self {
            kind,
            node_id: node_id.into(),
            workspace: None,
            installation,
            previous: None,
            provenance,
            generation: 0,
            attempts: 0,
        }
    }

    #[must_use]
    pub fn with_workspace(mut self, ws: &WorkspaceId) -> Self {
        self.workspace = Some(ws.clone());
        self
    }

    #[must_use]
    pub fn with_previous(mut self, previous: impl Into<String>) -> Self {
        self.previous = Some(previous.into());
        self
    }
}

#[derive(sqlx::FromRow)]
struct TargetRow {
    kind: String,
    node_id: String,
    workspace: Option<String>,
    installation: i64,
    previous: Option<String>,
    source: String,
    actor: Option<String>,
    github_at: Option<DateTime<Utc>>,
    generation: i64,
    attempts: i32,
}

impl TryFrom<TargetRow> for Target {
    type Error = ServerError;

    fn try_from(r: TargetRow) -> Result<Self> {
        let corrupt = |what: &str| ServerError::Convert(ConvertError::BadTarget(what.to_owned()));
        Ok(Self {
            kind: Kind::parse(&r.kind).ok_or_else(|| corrupt(&r.kind))?,
            node_id: r.node_id,
            workspace: r
                .workspace
                .map(|w| WorkspaceId::parse(&w))
                .transpose()
                .map_err(|_| corrupt("a bad workspace"))?,
            installation: u64::try_from(r.installation)
                .map_err(|_| corrupt("a bad installation"))?,
            previous: r.previous,
            provenance: Provenance {
                source: FieldSource::parse(&r.source).ok_or_else(|| corrupt(&r.source))?,
                actor: r.actor.map(UserId::from),
                github_at: r.github_at,
            },
            generation: r.generation,
            attempts: r.attempts,
        })
    }
}

/// Queues `t`, or folds it into the pending target for the same thing: the newest provenance
/// wins and the earlier slot is kept, so a burst of signals is one refetch (gap-fill 2).
pub async fn enqueue(
    conn: &mut PgConnection,
    t: &Target,
    delay: std::time::Duration,
) -> Result<()> {
    const SQL: &str = "INSERT INTO sync_targets
         (kind, node_id, workspace, installation, previous, source, actor, github_at, not_before)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, now() + make_interval(secs => $9))
         ON CONFLICT (kind, node_id) DO UPDATE SET
           workspace = COALESCE(EXCLUDED.workspace, sync_targets.workspace),
           installation = EXCLUDED.installation,
           previous = COALESCE(EXCLUDED.previous, sync_targets.previous),
           source = EXCLUDED.source,
           actor = EXCLUDED.actor,
           github_at = EXCLUDED.github_at,
           generation = sync_targets.generation + 1,
           not_before = LEAST(sync_targets.not_before, EXCLUDED.not_before)";
    sqlx::query(SQL)
        .bind(t.kind.as_str())
        .bind(&t.node_id)
        .bind(t.workspace.as_ref().map(WorkspaceId::as_str))
        .bind(i64::try_from(t.installation).unwrap_or(i64::MAX))
        .bind(&t.previous)
        .bind(t.provenance.source.as_str())
        .bind(t.provenance.actor.as_ref().map(UserId::as_str))
        .bind(t.provenance.github_at)
        .bind(delay.as_secs_f64())
        .execute(conn)
        .await?;
    Ok(())
}

/// Leases the next due target to the caller for five minutes. With `eager`, targets still in
/// their coalescing delay count as due, but failed ones still wait out their backoff.
pub async fn claim(pool: &PgPool, eager: bool) -> Result<Option<Target>> {
    const SQL: &str = "UPDATE sync_targets t
         SET leased_until = now() + interval '5 minutes', attempts = t.attempts + 1
         FROM (SELECT kind, node_id FROM sync_targets
               WHERE (not_before <= now() OR ($1 AND attempts = 0))
                 AND (leased_until IS NULL OR leased_until < now())
               ORDER BY kind = 'order', not_before
               LIMIT 1 FOR UPDATE SKIP LOCKED) c
         WHERE t.kind = c.kind AND t.node_id = c.node_id
         RETURNING t.kind, t.node_id, t.workspace, t.installation, t.previous, t.source, t.actor,
                   t.github_at, t.generation, t.attempts";
    let row = sqlx::query_as::<_, TargetRow>(SQL)
        .bind(eager)
        .fetch_optional(pool)
        .await?;
    row.map(Target::try_from).transpose()
}

/// Removes a finished target, unless a newer signal arrived while it ran; then it is released
/// to run again.
pub async fn finish(pool: &PgPool, t: &Target) -> Result<()> {
    const DELETE: &str =
        "DELETE FROM sync_targets WHERE kind = $1 AND node_id = $2 AND generation = $3";
    const RELEASE: &str = "UPDATE sync_targets SET leased_until = NULL, attempts = 0, error = NULL
         WHERE kind = $1 AND node_id = $2";
    let done = sqlx::query(DELETE)
        .bind(t.kind.as_str())
        .bind(&t.node_id)
        .bind(t.generation)
        .execute(pool)
        .await?;
    if done.rows_affected() == 0 {
        sqlx::query(RELEASE)
            .bind(t.kind.as_str())
            .bind(&t.node_id)
            .execute(pool)
            .await?;
    }
    Ok(())
}

/// Releases a failed target to retry after an exponential backoff, capped at an hour.
pub async fn fail(pool: &PgPool, t: &Target, error: &str) -> Result<()> {
    const SQL: &str = "UPDATE sync_targets SET leased_until = NULL, error = $3,
           not_before = now() + make_interval(secs => LEAST(3600, power(2, LEAST(attempts, 12))))
         WHERE kind = $1 AND node_id = $2";
    sqlx::query(SQL)
        .bind(t.kind.as_str())
        .bind(&t.node_id)
        .bind(error)
        .execute(pool)
        .await?;
    Ok(())
}

// --- The inbox ---------------------------------------------------------------------------------

/// A stored delivery.
#[derive(sqlx::FromRow, Debug)]
pub struct DeliveryRow {
    pub id: String,
    pub event: String,
    pub payload: Value,
    pub received_at: DateTime<Utc>,
}

/// Records a delivery. A repeated delivery id is dropped. Returns whether it was new.
pub async fn insert_delivery(
    pool: &PgPool,
    id: &str,
    event: &str,
    action: Option<&str>,
    installation: Option<u64>,
    payload: &Value,
) -> Result<bool> {
    const SQL: &str = "INSERT INTO webhook_deliveries (id, event, action, installation, payload)
         VALUES ($1, $2, $3, $4, $5) ON CONFLICT (id) DO NOTHING";
    let r = sqlx::query(SQL)
        .bind(id)
        .bind(event)
        .bind(action)
        .bind(installation.and_then(|i| i64::try_from(i).ok()))
        .bind(payload)
        .execute(pool)
        .await?;
    Ok(r.rows_affected() == 1)
}

/// Inbox rows stop retrying after this many attempts and stay for an admin (gap-fill 8).
pub const MAX_DELIVERY_ATTEMPTS: i32 = 10;

/// Locks the oldest pending delivery inside `conn`'s transaction.
pub async fn next_delivery(conn: &mut PgConnection) -> Result<Option<DeliveryRow>> {
    const SQL: &str = "SELECT id, event, payload, received_at FROM webhook_deliveries
         WHERE processed_at IS NULL AND next_attempt <= now() AND attempts < $1
         ORDER BY received_at, id LIMIT 1 FOR UPDATE SKIP LOCKED";
    Ok(sqlx::query_as(SQL)
        .bind(MAX_DELIVERY_ATTEMPTS)
        .fetch_optional(conn)
        .await?)
}

pub async fn delivery_processed(conn: &mut PgConnection, id: &str) -> Result<()> {
    const SQL: &str =
        "UPDATE webhook_deliveries SET processed_at = now(), error = NULL WHERE id = $1";
    sqlx::query(SQL).bind(id).execute(conn).await?;
    Ok(())
}

pub async fn delivery_failed(pool: &PgPool, id: &str, error: &str) -> Result<()> {
    const SQL: &str = "UPDATE webhook_deliveries SET attempts = attempts + 1, error = $2,
           next_attempt = now() + make_interval(secs => LEAST(3600, power(2, attempts + 1)))
         WHERE id = $1";
    sqlx::query(SQL).bind(id).bind(error).execute(pool).await?;
    Ok(())
}

/// Deletes processed deliveries older than `days`.
pub async fn prune_deliveries(pool: &PgPool, days: u32) -> Result<u64> {
    const SQL: &str = "DELETE FROM webhook_deliveries
         WHERE processed_at IS NOT NULL AND processed_at < now() - make_interval(days => $1)";
    let r = sqlx::query(SQL)
        .bind(i32::try_from(days).unwrap_or(i32::MAX))
        .execute(pool)
        .await?;
    Ok(r.rows_affected())
}

// --- Reconciliation state ----------------------------------------------------------------------

/// A workspace's reconciliation state (plan 02 §6.1).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SyncState {
    pub last_incremental: Option<DateTime<Utc>>,
    pub last_full: Option<DateTime<Utc>>,
    pub repo_watermarks: BTreeMap<String, DateTime<Utc>>,
    pub item_updated_at: BTreeMap<String, DateTime<Utc>>,
    /// Per review repo, the newest pull request `updatedAt` the hourly pass saw (plan 16 §4.6).
    pub pull_watermarks: BTreeMap<String, DateTime<Utc>>,
}

#[derive(sqlx::FromRow)]
struct StateRow {
    last_incremental: Option<DateTime<Utc>>,
    last_full: Option<DateTime<Utc>>,
    repo_watermarks: Value,
    item_updated_at: Value,
    pull_watermarks: Value,
}

pub async fn load_state(conn: &mut PgConnection, ws: &WorkspaceId) -> Result<SyncState> {
    const SQL: &str = "SELECT last_incremental, last_full, repo_watermarks, item_updated_at,
           pull_watermarks
         FROM sync_state WHERE workspace = $1";
    let row: Option<StateRow> = sqlx::query_as(SQL)
        .bind(ws.as_str())
        .fetch_optional(conn)
        .await?;
    Ok(row.map_or_else(SyncState::default, |r| SyncState {
        last_incremental: r.last_incremental,
        last_full: r.last_full,
        repo_watermarks: serde_json::from_value(r.repo_watermarks).unwrap_or_default(),
        item_updated_at: serde_json::from_value(r.item_updated_at).unwrap_or_default(),
        pull_watermarks: serde_json::from_value(r.pull_watermarks).unwrap_or_default(),
    }))
}

pub async fn save_state(conn: &mut PgConnection, ws: &WorkspaceId, s: &SyncState) -> Result<()> {
    const SQL: &str = "INSERT INTO sync_state
         (workspace, last_incremental, last_full, repo_watermarks, item_updated_at, pull_watermarks)
         VALUES ($1, $2, $3, $4, $5, $6)
         ON CONFLICT (workspace) DO UPDATE SET last_incremental = EXCLUDED.last_incremental,
           last_full = EXCLUDED.last_full, repo_watermarks = EXCLUDED.repo_watermarks,
           item_updated_at = EXCLUDED.item_updated_at, pull_watermarks = EXCLUDED.pull_watermarks";
    sqlx::query(SQL)
        .bind(ws.as_str())
        .bind(s.last_incremental)
        .bind(s.last_full)
        .bind(serde_json::to_value(&s.repo_watermarks).expect("map serializes"))
        .bind(serde_json::to_value(&s.item_updated_at).expect("map serializes"))
        .bind(serde_json::to_value(&s.pull_watermarks).expect("map serializes"))
        .execute(conn)
        .await?;
    Ok(())
}

/// Records one item's `updatedAt` without touching the rest of the state.
pub async fn record_item_updated(
    conn: &mut PgConnection,
    ws: &WorkspaceId,
    item: &str,
    at: Option<DateTime<Utc>>,
) -> Result<()> {
    const SET: &str = "INSERT INTO sync_state (workspace, item_updated_at)
         VALUES ($1, jsonb_build_object($2::text, $3::timestamptz))
         ON CONFLICT (workspace) DO UPDATE
         SET item_updated_at = sync_state.item_updated_at || jsonb_build_object($2::text, $3::timestamptz)";
    const UNSET: &str =
        "UPDATE sync_state SET item_updated_at = item_updated_at - $2::text WHERE workspace = $1";
    let q = match at {
        Some(_) => sqlx::query(SET),
        None => sqlx::query(UNSET),
    };
    let q = q.bind(ws.as_str()).bind(item);
    let q = if at.is_some() { q.bind(at) } else { q };
    q.execute(conn).await?;
    Ok(())
}
