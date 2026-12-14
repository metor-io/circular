//! Workspace reads: the workspace, its snapshot, and per-issue reads (plan 04 §4–5).

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::header;
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use circular_auth::Operation;
use circular_types::api::SnapshotLine;
use circular_types::{Comment, FieldEvent, Issue, IssueId, Object, Workspace, WorkspaceId};
use serde::Deserialize;
use tokio::sync::mpsc;

use super::AppState;
use super::extract::{Caller, Path, Query};
use crate::db::convert::FieldEventRow;
use crate::error::{Result, ServerError};
use crate::replica;
use crate::sync::store::{self, select_objects};

fn missing(what: String) -> ServerError {
    ServerError::NotFound { what }
}

/// `GET /api/v1/workspaces/{ws}`.
pub(super) async fn get(
    State(s): State<AppState>,
    caller: Caller,
    Path(ws): Path<WorkspaceId>,
) -> Result<Json<Object<Workspace>>> {
    caller.check(&s, Operation::Read, &ws)?;
    let mut conn = s.pool.acquire().await?;
    store::find::<Workspace>(&mut conn, &ws)
        .await?
        .map(Json)
        .ok_or_else(|| missing(format!("workspace {ws}")))
}

/// `GET /api/v1/workspaces/{ws}/snapshot`: NDJSON at the hub's head (plan 04 §5.1).
pub(super) async fn snapshot(
    State(s): State<AppState>,
    caller: Caller,
    Path(ws): Path<WorkspaceId>,
) -> Result<Response> {
    caller.check(&s, Operation::Read, &ws)?;
    {
        let mut conn = s.pool.acquire().await?;
        if store::find::<Workspace>(&mut conn, &ws).await?.is_none() {
            return Err(missing(format!("workspace {ws}")));
        }
    }
    let caller_user = caller.0.user.clone();
    s.hub.ready().await?;
    // The version is read before the snapshot's transaction starts, so every event at or
    // below it is in the snapshot; newer changes it shows arrive again on the stream and are
    // dropped by version.
    let version = s.hub.head();
    let mut txn = s.pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *txn)
        .await?;
    let (tx, rx) = mpsc::channel::<SnapshotLine>(256);
    tokio::spawn(async move {
        let header = SnapshotLine::Header {
            version,
            workspace: ws.clone(),
        };
        if tx.send(header).await.is_err() {
            return;
        }
        match replica::read(&mut txn, &ws, Some(&caller_user), &tx).await {
            Ok(true) => {}
            // Without `end`, the client discards what it got.
            Ok(false) => return,
            Err(e) => {
                tracing::warn!(error = %e, %ws, "snapshot failed");
                return;
            }
        }
        let _ = tx.send(SnapshotLine::End { count: 0 }).await;
    });
    // Counts object lines on the way out, so `end` carries the total. Fused, because the
    // compression layer polls the body again after it ends, and `unfold` panics then.
    let stream = futures_util::stream::unfold((rx, 0u64), |(mut rx, count)| async move {
        let mut line = rx.recv().await?;
        let count = match &mut line {
            SnapshotLine::Header { .. } => count,
            SnapshotLine::End { count: c } => {
                *c = count;
                count
            }
            _ => count + 1,
        };
        let mut v = serde_json::to_vec(&line).unwrap_or_default();
        v.push(b'\n');
        Some((Ok::<_, std::io::Error>(Bytes::from(v)), (rx, count)))
    })
    .fuse();
    Ok((
        [(header::CONTENT_TYPE, "application/x-ndjson")],
        Body::from_stream(stream),
    )
        .into_response())
}

/// Whether `issue` has an item in `ws`; issues are reached only through a workspace that holds
/// them (D81).
async fn check_issue(s: &AppState, ws: &WorkspaceId, issue: &IssueId) -> Result<Option<String>> {
    let item: Option<String> = sqlx::query_scalar(
        "SELECT id FROM objects WHERE type = 'project_item' AND workspace = $1 AND payload->>'issue' = $2",
    )
    .bind(ws.as_str())
    .bind(issue.as_str())
    .fetch_optional(&s.pool)
    .await?;
    item.map(Some)
        .ok_or_else(|| missing(format!("issue {issue} in workspace {ws}")))
}

/// `GET /api/v1/workspaces/{ws}/issues/{id}`: the full issue, body included.
pub(super) async fn issue(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, id)): Path<(WorkspaceId, IssueId)>,
) -> Result<Json<Object<Issue>>> {
    caller.check(&s, Operation::Read, &ws)?;
    check_issue(&s, &ws, &id).await?;
    let mut conn = s.pool.acquire().await?;
    store::find::<Issue>(&mut conn, &id)
        .await?
        .map(Json)
        .ok_or_else(|| missing(format!("issue {id}")))
}

/// `GET /api/v1/workspaces/{ws}/issues/{id}/comments`: oldest first.
pub(super) async fn comments(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, id)): Path<(WorkspaceId, IssueId)>,
) -> Result<Json<Vec<Object<Comment>>>> {
    caller.check(&s, Operation::Read, &ws)?;
    check_issue(&s, &ws, &id).await?;
    const SQL: &str = select_objects!(
        "WHERE type = 'comment' AND payload->'subject'->>'issue' = $1 ORDER BY payload->>'github_created_at', id"
    );
    let mut conn = s.pool.acquire().await?;
    Ok(Json(store::list::<Comment>(&mut conn, SQL, id.as_str()).await?))
}

#[derive(Deserialize)]
pub(super) struct HistoryParams {
    /// Field-event ids below this one; omit for the newest.
    before: Option<i64>,
    limit: Option<i64>,
}

/// `GET /api/v1/workspaces/{ws}/issues/{id}/history`: field changes to the issue and its item
/// in this workspace, newest first.
pub(super) async fn history(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, id)): Path<(WorkspaceId, IssueId)>,
    Query(p): Query<HistoryParams>,
) -> Result<Json<Vec<FieldEvent>>> {
    caller.check(&s, Operation::Read, &ws)?;
    let item = check_issue(&s, &ws, &id).await?.unwrap_or_default();
    let rows: Vec<FieldEventRow> = sqlx::query_as(
        "SELECT id, seq, object_type::text AS object_type, object_id, workspace, field, old, new, \
                actor, source, observed_at, github_at \
         FROM field_events WHERE object_id IN ($1, $2) AND id < $3 ORDER BY id DESC LIMIT $4",
    )
    .bind(id.as_str())
    .bind(&item)
    .bind(p.before.unwrap_or(i64::MAX))
    .bind(p.limit.unwrap_or(100).clamp(1, 500))
    .fetch_all(&s.pool)
    .await?;
    Ok(Json(
        rows.into_iter()
            .map(FieldEvent::try_from)
            .collect::<Result<_, _>>()?,
    ))
}
