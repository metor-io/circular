//! Pull requests (plan 16 §6.3): the full pull request, its page's detail, its checks, and its
//! conversation comments. Every route answers 404 for a pull request outside the workspace's
//! replica.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use circular_auth::Operation;
use circular_github::Writer;
use circular_types::api::{PullChecks, PullDetail};
use circular_types::{
    Comment, CommentBody, CommentId, Object, PullId, PullRequest, Workspace, WorkspaceId,
};

use super::AppState;
use super::extract::{Body, Caller, Path};
use crate::error::{Result, ServerError};
use crate::sync::store::{self, select_objects};

fn missing(what: String) -> ServerError {
    ServerError::NotFound { what }
}

/// The installation of `ws`, once `pull` is known to be in its replica.
async fn check_pull(s: &AppState, ws: &WorkspaceId, pull: &PullId) -> Result<u64> {
    let mut conn = s.pool.acquire().await?;
    if !crate::replica::has_pull(&mut conn, ws, pull.as_str()).await? {
        return Err(missing(format!("pull request {pull} in workspace {ws}")));
    }
    let workspace = store::find::<Workspace>(&mut conn, ws)
        .await?
        .ok_or_else(|| missing(format!("workspace {ws}")))?;
    Ok(workspace.spec.installation_id)
}

/// `GET /api/v1/workspaces/{ws}/pulls/{id}`: the full pull request, body included.
pub(super) async fn pull(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, id)): Path<(WorkspaceId, PullId)>,
) -> Result<Json<Object<PullRequest>>> {
    caller.check(&s, Operation::Read, &ws)?;
    let installation = check_pull(&s, &ws, &id).await?;
    if let Err(e) = s.sync.refresh_pull_body(installation, &id).await {
        tracing::warn!(pull = %id, error = %e, "reading a pull request's body");
    }
    let mut conn = s.pool.acquire().await?;
    store::find::<PullRequest>(&mut conn, &id)
        .await?
        .map(Json)
        .ok_or_else(|| missing(format!("pull request {id}")))
}

/// `GET /api/v1/workspaces/{ws}/pulls/{id}/detail`.
pub(super) async fn detail(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, id)): Path<(WorkspaceId, PullId)>,
) -> Result<Json<PullDetail>> {
    caller.check(&s, Operation::Read, &ws)?;
    let installation = check_pull(&s, &ws, &id).await?;
    s.sync
        .pull_detail(installation, &id)
        .await?
        .map(Json)
        .ok_or_else(|| missing(format!("pull request {id}")))
}

/// `GET /api/v1/workspaces/{ws}/pulls/{id}/checks`: read through, kept 30 s.
pub(super) async fn checks(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, id)): Path<(WorkspaceId, PullId)>,
) -> Result<Json<PullChecks>> {
    caller.check(&s, Operation::Read, &ws)?;
    let installation = check_pull(&s, &ws, &id).await?;
    Ok(Json(s.sync.pull_checks(installation, &id).await?))
}

/// `GET /api/v1/workspaces/{ws}/pulls/{id}/comments`: the conversation, oldest first.
pub(super) async fn comments(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, id)): Path<(WorkspaceId, PullId)>,
) -> Result<Json<Vec<Object<Comment>>>> {
    caller.check(&s, Operation::Read, &ws)?;
    check_pull(&s, &ws, &id).await?;
    const SQL: &str = select_objects!(
        "WHERE type = 'comment' AND payload->'subject'->>'pull' = $1 ORDER BY payload->>'github_created_at', id"
    );
    let mut conn = s.pool.acquire().await?;
    Ok(Json(store::list::<Comment>(&mut conn, SQL, id.as_str()).await?))
}

/// `POST /api/v1/workspaces/{ws}/pulls/{id}/comments`.
pub(super) async fn add_comment(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, id)): Path<(WorkspaceId, PullId)>,
    Body(c): Body<CommentBody>,
) -> Result<(StatusCode, Json<Object<Comment>>)> {
    caller.check(&s, Operation::Write, &ws)?;
    let user = &caller.0.user;
    let token = s.auth.user_token(user).await?;
    let comment = s
        .sync
        .add_comment(&ws, &id.into(), &c.body, Writer::User(&token), user)
        .await?;
    Ok((StatusCode::CREATED, Json(comment)))
}

/// `PATCH /api/v1/workspaces/{ws}/pulls/{id}/comments/{cid}`: last-write-wins.
pub(super) async fn edit_comment(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, id, cid)): Path<(WorkspaceId, PullId, CommentId)>,
    Body(c): Body<CommentBody>,
) -> Result<Json<Object<Comment>>> {
    caller.check(&s, Operation::Write, &ws)?;
    let user = &caller.0.user;
    let token = s.auth.user_token(user).await?;
    s.sync
        .change_comment(&ws, &id.into(), &cid, Some(&c.body), Writer::User(&token), user)
        .await?
        .map(Json)
        .ok_or_else(|| missing(format!("comment {cid}")))
}

/// `DELETE /api/v1/workspaces/{ws}/pulls/{id}/comments/{cid}`.
pub(super) async fn delete_comment(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, id, cid)): Path<(WorkspaceId, PullId, CommentId)>,
) -> Result<StatusCode> {
    caller.check(&s, Operation::Write, &ws)?;
    let user = &caller.0.user;
    let token = s.auth.user_token(user).await?;
    s.sync
        .change_comment(&ws, &id.into(), &cid, None, Writer::User(&token), user)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
