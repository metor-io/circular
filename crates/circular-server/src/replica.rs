//! What a workspace replica holds (plan 04 §5.1): the queries the snapshot streams and the
//! watch hub seeds its routing from.

use std::collections::{HashMap, HashSet};

use circular_types::api::{IssueHead, SnapshotLine};
use circular_types::pull::{PullHead, PullViewer};
use circular_types::{
    Chart, Label, Member, Milestone, Object, ObjectType, ProjectItem, Repo, Spec, User, UserId, Workspace,
    WorkspaceId, WriteJob,
};
use sqlx::PgConnection;

use crate::db::convert::ObjectRow;
use crate::error::Result;

use crate::sync::store::select_objects;

const WORKSPACE: &str = select_objects!("WHERE type = 'workspace' AND id = $1");
const MEMBERS: &str = select_objects!("WHERE type = 'member' AND workspace = $1 ORDER BY id");
const ITEMS: &str = select_objects!("WHERE type = 'project_item' AND workspace = $1 ORDER BY id");
const JOBS: &str = select_objects!("WHERE type = 'write_job' AND workspace = $1 ORDER BY id");
const CHARTS: &str = select_objects!("WHERE type = 'chart' AND workspace = $1 ORDER BY id");
const ONE: &str = select_objects!("WHERE id = $1 AND type = $2::object_type");

/// The workspace's issues: those its Project items hold.
const ISSUES: &str = "SELECT o.id, o.type::text AS type, o.workspace, o.version, o.payload, o.created_at, o.updated_at
     FROM objects o
     WHERE o.type = 'issue' AND o.id IN (
       SELECT payload->>'issue' FROM objects WHERE type = 'project_item' AND workspace = $1)
     ORDER BY o.id";

/// The pull requests in the workspace's replica (plan 16 §6.1): those of its review repos that
/// are open or ended within `closed_days`, those that close one of its issues, and those of its
/// docs repos that edit documents, open or ended within 14 days (D180). Binds the workspace as
/// `$1`.
macro_rules! pulls_in {
    () => {
        $crate::replica::pulls_in!("$1")
    };
    ($ws:literal) => {
        concat!("type = 'pull_request' AND (
           (payload->>'repo' IN (
              SELECT jsonb_array_elements_text(payload->'reviews'->'repos') FROM objects
              WHERE type = 'workspace' AND id = ", $ws, " AND (payload->'reviews'->>'enabled')::boolean)
            AND (payload->>'state' = 'open'
              OR COALESCE(payload->>'merged_at', payload->>'closed_at')::timestamptz > now() - make_interval(
                   days => (SELECT COALESCE((payload->'reviews'->>'closed_days')::int, 14)
                            FROM objects WHERE type = 'workspace' AND id = ", $ws, "))))
           OR (payload->>'repo' IN (
                 SELECT jsonb_object_keys(payload->'docs'->'repos') FROM objects
                 WHERE type = 'workspace' AND id = ", $ws, " AND (payload->'docs'->>'enabled')::boolean)
               AND (jsonb_array_length(COALESCE(payload->'docs', '[]'::jsonb)) > 0
                 OR payload->'head'->>'name' LIKE 'circular/docs/%')
               AND (payload->>'state' = 'open'
                 OR COALESCE(payload->>'merged_at', payload->>'closed_at')::timestamptz > now() - interval '14 days'))
           OR COALESCE(payload->'closes', '[]'::jsonb) ?| ARRAY(
              SELECT payload->>'issue' FROM objects WHERE type = 'project_item' AND workspace = ", $ws, "))")
    };
}

pub(crate) use pulls_in;

/// The workspace's pull requests, as heads.
const PULLS: &str = select_objects!(concat!("WHERE ", pulls_in!(), " ORDER BY id"));

/// The ids of the workspace's pull requests.
const PULL_IDS: &str = concat!("SELECT id FROM objects WHERE ", pulls_in!());

/// One user's viewers (plan 16 §8) of the workspace's pull requests. Binds the workspace as
/// `$1` and the owner as `$2`.
const VIEWERS: &str = select_objects!(concat!(
    "WHERE type = 'pull_viewer' AND payload->>'owner' = $2 AND payload->>'pull' IN (
       SELECT id FROM objects WHERE ", pulls_in!(), ") ORDER BY id"
));

/// The repos whose documents the workspace's Docs section covers (plan 14).
macro_rules! doc_repos {
    () => {
        "SELECT jsonb_object_keys(payload->'docs'->'repos') FROM objects
          WHERE type = 'workspace' AND id = $1 AND (payload->'docs'->>'enabled')::boolean"
    };
}

/// Live documents of the workspace's issues (plan 13 §6.1) and of files in its docs repos.
const DOCS: &str = select_objects!(
    "WHERE type = 'doc' AND (payload->'target'->>'issue' IN (
       SELECT payload->>'issue' FROM objects WHERE type = 'project_item' AND workspace = $1)
       OR payload->'target'->>'repo' IN (
         SELECT jsonb_object_keys(payload->'docs'->'repos') FROM objects
         WHERE type = 'workspace' AND id = $1 AND (payload->'docs'->>'enabled')::boolean))
     ORDER BY id"
);

/// The pinned documents of the workspace's docs repos (D136).
const DOCUMENTS: &str = select_objects!(
    "WHERE type = 'document' AND payload->>'repo' IN (
       SELECT jsonb_object_keys(payload->'docs'->'repos') FROM objects
       WHERE type = 'workspace' AND id = $1 AND (payload->'docs'->>'enabled')::boolean)
     ORDER BY id"
);

/// The repos the workspace's Docs section covers.
pub async fn doc_repos(conn: &mut PgConnection, ws: &WorkspaceId) -> Result<HashSet<String>> {
    let repos: Vec<String> = sqlx::query_scalar(doc_repos!()).bind(ws.as_str()).fetch_all(conn).await?;
    Ok(repos.into_iter().collect())
}

/// The shared objects the replica references, of the kind `$2`.
const SHARED: &str = concat!("WITH pulls AS (SELECT payload FROM objects WHERE ", pulls_in!(), "),
     issues AS (
       SELECT o.payload FROM objects o
       WHERE o.type = 'issue' AND o.id IN (
         SELECT payload->>'issue' FROM objects WHERE type = 'project_item' AND workspace = $1)),
     refs AS (
       SELECT payload->>'repo' AS id FROM issues
       UNION SELECT payload->>'author' FROM issues
       UNION SELECT jsonb_array_elements_text(payload->'assignees') FROM issues
       UNION SELECT jsonb_array_elements_text(payload->'labels') FROM issues
       UNION SELECT payload->>'milestone' FROM issues
       UNION SELECT payload->>'repo' FROM pulls
       UNION SELECT payload->>'author' FROM pulls
       UNION SELECT payload->>'merged_by' FROM pulls
       UNION SELECT jsonb_array_elements_text(payload->'assignees') FROM pulls
       UNION SELECT jsonb_array_elements_text(payload->'labels') FROM pulls
       UNION SELECT payload->>'milestone' FROM pulls
       UNION SELECT r->'reviewer'->>'user' FROM pulls, jsonb_array_elements(payload->'requests') r
       UNION SELECT r->>'by' FROM pulls, jsonb_array_elements(payload->'requests') r
       UNION SELECT r->>'author' FROM pulls, jsonb_array_elements(payload->'latest_reviews') r
       UNION SELECT s->>'user' FROM pulls, jsonb_array_elements(payload->'said') s
       UNION SELECT payload->'auto_merge'->>'enabled_by' FROM pulls
       UNION SELECT jsonb_array_elements_text(payload->'reviews'->'repos') FROM objects
         WHERE type = 'workspace' AND id = $1 AND (payload->'reviews'->>'enabled')::boolean
       UNION SELECT payload->>'user' FROM objects WHERE type = 'member' AND workspace = $1
       UNION SELECT jsonb_object_keys(payload->'docs'->'repos') FROM objects
         WHERE type = 'workspace' AND id = $1 AND (payload->'docs'->>'enabled')::boolean
       UNION SELECT d.payload->>'updated_by' FROM objects d
         WHERE d.type = 'document' AND d.payload->>'repo' IN (
           SELECT jsonb_object_keys(payload->'docs'->'repos') FROM objects
           WHERE type = 'workspace' AND id = $1 AND (payload->'docs'->>'enabled')::boolean))
     SELECT id, type::text AS type, workspace, version, payload, created_at, updated_at
     FROM objects WHERE type = $2::object_type AND id IN (SELECT id FROM refs WHERE id IS NOT NULL)
     ORDER BY id");

/// The kinds a replica's shared objects come in.
pub const SHARED_KINDS: [ObjectType; 4] = [
    ObjectType::Repo,
    ObjectType::User,
    ObjectType::Label,
    ObjectType::Milestone,
];

async fn rows(
    conn: &mut PgConnection,
    sql: &'static str, ws: &WorkspaceId, ty: Option<ObjectType>) -> Result<Vec<ObjectRow>> {
    let mut q = sqlx::query_as::<_, ObjectRow>(sql).bind(ws.as_str());
    if let Some(ty) = ty {
        q = q.bind(ty.as_str());
    }
    Ok(q.fetch_all(conn).await?)
}

fn typed<T: Spec>(rows: Vec<ObjectRow>) -> Result<Vec<Object<T>>> {
    Ok(rows
        .into_iter()
        .map(Object::try_from)
        .collect::<Result<_, _>>()?)
}

/// Reads the replica of `ws` kind by kind, in snapshot order, sending each object to `out`,
/// with `owner`'s own viewers of its pull requests when given (plan 16 §8). Returns `false` if
/// the workspace doesn't exist. Fails with `unavailable` if `out` closes.
pub async fn read(
    conn: &mut PgConnection,
    ws: &WorkspaceId,
    owner: Option<&UserId>,
    out: &tokio::sync::mpsc::Sender<SnapshotLine>,
) -> Result<bool> {
    let emit = async |lines: Vec<SnapshotLine>| -> Result<()> {
        for l in lines {
            out.send(l).await.map_err(|_| {
                crate::error::ServerError::api(
                    circular_types::codes::Code::Unavailable,
                    "the snapshot's reader went away",
                )
            })?;
        }
        Ok(())
    };
    let Some(row) = sqlx::query_as::<_, ObjectRow>(WORKSPACE)
        .bind(ws.as_str())
        .fetch_optional(&mut *conn)
        .await?
    else {
        return Ok(false);
    };
    let workspace = Object::<Workspace>::try_from(row)?;
    let reviews = workspace.spec.reviews.clone();
    emit(vec![SnapshotLine::Workspace(workspace)]).await?;
    let members = typed::<Member>(rows(conn, MEMBERS, ws, None).await?)?;
    emit(members.into_iter().map(SnapshotLine::Member).collect()).await?;
    let items = typed::<ProjectItem>(rows(conn, ITEMS, ws, None).await?)?;
    emit(items.into_iter().map(SnapshotLine::ProjectItem).collect()).await?;
    let jobs = typed::<WriteJob>(rows(conn, JOBS, ws, None).await?)?;
    emit(jobs.into_iter().map(SnapshotLine::WriteJob).collect()).await?;
    let charts = typed::<Chart>(rows(conn, CHARTS, ws, None).await?)?;
    emit(charts.into_iter().map(SnapshotLine::Chart).collect()).await?;
    let issues = typed::<IssueHead>(rows(conn, ISSUES, ws, None).await?)?;
    emit(issues.into_iter().map(SnapshotLine::Issue).collect()).await?;
    let pulls = typed::<PullHead>(rows(conn, PULLS, ws, None).await?)?;
    emit(pulls.into_iter().map(SnapshotLine::PullRequest).collect()).await?;
    if let Some(owner) = owner {
        let viewers: Vec<Object<PullViewer>> = typed(
            sqlx::query_as::<_, ObjectRow>(VIEWERS)
                .bind(ws.as_str())
                .bind(owner.as_str())
                .fetch_all(&mut *conn)
                .await?,
        )?;
        emit(viewers.into_iter().map(SnapshotLine::PullViewer).collect()).await?;
    }
    let docs = typed::<circular_types::live::Doc>(rows(conn, DOCS, ws, None).await?)?;
    emit(docs.into_iter().map(SnapshotLine::Doc).collect()).await?;
    let documents = typed::<circular_types::Document>(rows(conn, DOCUMENTS, ws, None).await?)?;
    emit(documents.into_iter().map(SnapshotLine::Document).collect()).await?;
    for ty in SHARED_KINDS {
        let r = rows(conn, SHARED, ws, Some(ty)).await?;
        let lines = match ty {
            ObjectType::Repo => typed::<Repo>(r)?.into_iter().map(SnapshotLine::Repo).collect(),
            ObjectType::User => typed::<User>(r)?
                .into_iter()
                .map(|mut u| {
                    u.spec.classify(reviews.as_ref());
                    SnapshotLine::User(u)
                })
                .collect(),
            ObjectType::Label => typed::<Label>(r)?.into_iter().map(SnapshotLine::Label).collect(),
            _ => typed::<Milestone>(r)?
                .into_iter()
                .map(SnapshotLine::Milestone)
                .collect(),
        };
        emit(lines).await?;
    }
    Ok(true)
}

/// What the hub routes by: the workspace's items (item to issue) and the shared ids its replica
/// references now.
pub async fn routing(
    conn: &mut PgConnection,
    ws: &WorkspaceId,
) -> Result<(HashMap<String, String>, HashSet<String>)> {
    let items: Vec<(String, String)> = sqlx::query_as(
        "SELECT id, payload->>'issue' FROM objects WHERE type = 'project_item' AND workspace = $1",
    )
    .bind(ws.as_str())
    .fetch_all(&mut *conn)
    .await?;
    let mut shared = HashSet::new();
    for ty in SHARED_KINDS {
        shared.extend(rows(conn, SHARED, ws, Some(ty)).await?.into_iter().map(|r| r.id));
    }
    Ok((items.into_iter().collect(), shared))
}

/// The ids of the pull requests in the replica of `ws`.
pub async fn pulls(conn: &mut PgConnection, ws: &WorkspaceId) -> Result<HashSet<String>> {
    let ids: Vec<String> = sqlx::query_scalar(PULL_IDS).bind(ws.as_str()).fetch_all(conn).await?;
    Ok(ids.into_iter().collect())
}

/// The ids of `owner`'s viewers of the pull requests in the replica of `ws`, as the hub routes
/// their deletes by.
pub async fn viewers(conn: &mut PgConnection, ws: &WorkspaceId, owner: &UserId) -> Result<HashSet<String>> {
    const SQL: &str = concat!(
        "SELECT id FROM objects WHERE type = 'pull_viewer' AND payload->>'owner' = $2
           AND payload->>'pull' IN (SELECT id FROM objects WHERE ", pulls_in!(), ")"
    );
    let ids: Vec<String> = sqlx::query_scalar(SQL).bind(ws.as_str()).bind(owner.as_str()).fetch_all(conn).await?;
    Ok(ids.into_iter().collect())
}

/// Whether any workspace's replica holds `pull`, or with `member`, any workspace they belong
/// to, so their viewers of it stay (plan 16 §8).
pub async fn pull_in_any(conn: &mut PgConnection, pull: &str, member: Option<&UserId>) -> Result<bool> {
    const SQL: &str = concat!(
        "SELECT EXISTS (SELECT 1 FROM objects w WHERE w.type = 'workspace'
           AND ($2::text IS NULL OR EXISTS (SELECT 1 FROM objects m WHERE m.type = 'member'
             AND m.workspace = w.id AND m.payload->>'user' = $2))
           AND EXISTS (
           SELECT 1 FROM objects WHERE id = $1 AND ",
        pulls_in!("w.id"),
        "))"
    );
    Ok(sqlx::query_scalar(SQL).bind(pull).bind(member.map(UserId::as_str)).fetch_one(conn).await?)
}

/// Whether `pull` is in the replica of `ws`, as routes check before answering (plan 16 §6.3).
pub async fn has_pull(conn: &mut PgConnection, ws: &WorkspaceId, pull: &str) -> Result<bool> {
    const SQL: &str = concat!("SELECT EXISTS (SELECT 1 FROM objects WHERE id = $2 AND ", pulls_in!(), ")");
    Ok(sqlx::query_scalar(SQL).bind(ws.as_str()).bind(pull).fetch_one(conn).await?)
}

/// One object as a snapshot line, by type and id, if it exists. Issues come as heads.
pub async fn line(conn: &mut PgConnection, ty: ObjectType, id: &str) -> Result<Option<SnapshotLine>> {
    let Some(row) = sqlx::query_as::<_, ObjectRow>(ONE)
        .bind(id)
        .bind(ty.as_str())
        .fetch_optional(conn)
        .await?
    else {
        return Ok(None);
    };
    Ok(Some(match ty {
        ObjectType::Issue => SnapshotLine::Issue(Object::try_from(row)?),
        ObjectType::Repo => SnapshotLine::Repo(Object::try_from(row)?),
        ObjectType::User => SnapshotLine::User(Object::try_from(row)?),
        ObjectType::Label => SnapshotLine::Label(Object::try_from(row)?),
        ObjectType::Milestone => SnapshotLine::Milestone(Object::try_from(row)?),
        ObjectType::ProjectItem => SnapshotLine::ProjectItem(Object::try_from(row)?),
        ObjectType::Member => SnapshotLine::Member(Object::try_from(row)?),
        ObjectType::Workspace => SnapshotLine::Workspace(Object::try_from(row)?),
        ObjectType::WriteJob => SnapshotLine::WriteJob(Object::try_from(row)?),
        ObjectType::Chart => SnapshotLine::Chart(Object::try_from(row)?),
        ObjectType::Doc => SnapshotLine::Doc(Object::try_from(row)?),
        ObjectType::Document => SnapshotLine::Document(Object::try_from(row)?),
        ObjectType::PullRequest => SnapshotLine::PullRequest(Object::try_from(row)?),
        ObjectType::PullReview => SnapshotLine::PullReview(Object::try_from(row)?),
        ObjectType::ReviewThread => SnapshotLine::ReviewThread(Object::try_from(row)?),
        ObjectType::ReviewComment => SnapshotLine::ReviewComment(Object::try_from(row)?),
        ObjectType::PullViewer => SnapshotLine::PullViewer(Object::try_from(row)?),
        _ => return Ok(None),
    }))
}

/// Whether the workspace's replica covers `repo`: one of its review repos, or the repo of a
/// pull request it holds (plan 16 §6.3). Blob reads go through no other repo.
pub async fn covers_repo(conn: &mut PgConnection, ws: &WorkspaceId, repo: &str) -> Result<bool> {
    const SQL: &str = concat!(
        "SELECT EXISTS (SELECT 1 FROM objects WHERE type = 'workspace' AND id = $1
           AND (payload->'reviews'->>'enabled')::boolean AND payload->'reviews'->'repos' ? $2)
         OR EXISTS (SELECT 1 FROM objects WHERE payload->>'repo' = $2 AND ",
        pulls_in!(),
        ")"
    );
    Ok(sqlx::query_scalar(SQL).bind(ws.as_str()).bind(repo).fetch_one(conn).await?)
}
