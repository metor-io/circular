//! Writes to GitHub (plan 05 §3): inline edits, creating issues, comments, and jobs.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use circular_auth::Operation;
use circular_github::Writer;
use circular_types::{
    BulkPatch, Comment, CommentBody, CommentId, CreateFields, CreateIssue, IssueId, IssuePatch,
    JobKind, Object, ScheduleRequest, Workflow, Workspace, WorkspaceId, WriteJob, WriteJobId,
    WriteResult,
};

use super::AppState;
use super::extract::{Body, Caller, Path};
use crate::error::{Result, ServerError};
use crate::sync::store;

/// `PATCH /api/v1/workspaces/{ws}/issues/{id}` (plan 05 §4).
pub(super) async fn edit(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, id)): Path<(WorkspaceId, IssueId)>,
    Body(patch): Body<IssuePatch>,
) -> Result<Json<WriteResult>> {
    caller.check(&s, Operation::Write, &ws)?;
    let user = &caller.0.user;
    let token = s.auth.user_token(user).await?;
    let result = s
        .sync
        .edit(&ws, &id, &patch, Writer::User(&token), user)
        .await?;
    Ok(Json(result))
}

/// `PATCH /api/v1/workspaces/{ws}/issues`: a bulk edit, queued (D88).
pub(super) async fn bulk(
    State(s): State<AppState>,
    caller: Caller,
    Path(ws): Path<WorkspaceId>,
    Body(b): Body<BulkPatch>,
) -> Result<(StatusCode, Json<Object<WriteJob>>)> {
    caller.check(&s, Operation::Write, &ws)?;
    let workspace = {
        let mut conn = s.pool.acquire().await?;
        store::find::<Workspace>(&mut conn, &ws).await?
    }
    .ok_or_else(|| ServerError::NotFound {
        what: format!("workspace {ws}"),
    })?;
    b.patch
        .validate(&workspace.spec, None, true)
        .map_err(|e| ServerError::api(circular_types::Coded::code(&e), e.to_string()))?;
    if b.issues.is_empty() {
        return Err(ServerError::api(
            circular_types::codes::Code::PatchInvalid,
            "a bulk edit needs at least one issue",
        ));
    }
    // Fail early rather than in the job: the token must exist now.
    s.auth.user_token(&caller.0.user).await?;
    let mut issues = b.issues;
    let mut seen = std::collections::BTreeSet::new();
    issues.retain(|i| seen.insert(i.clone()));
    let max = s.limits.max_bulk_issues;
    if issues.len() > max {
        return Err(ServerError::api(
            circular_types::codes::Code::BulkTooLarge,
            format!("a bulk edit can change at most {max} issues at once, and this one names {}", issues.len()),
        ));
    }
    let kind = JobKind::Patch {
        issues,
        patch: Box::new(b.patch),
    };
    let job = s.sync.enqueue_job(&ws, kind, Some(&caller.0.user)).await?;
    Ok((StatusCode::ACCEPTED, Json(job)))
}

/// `POST /api/v1/workspaces/{ws}/issues` (plan 05 §5).
pub(super) async fn create(
    State(s): State<AppState>,
    caller: Caller,
    Path(ws): Path<WorkspaceId>,
    Body(c): Body<CreateIssue>,
) -> Result<(StatusCode, Json<WriteResult>)> {
    caller.check(&s, Operation::Write, &ws)?;
    let user = &caller.0.user;
    let token = s.auth.user_token(user).await?;
    let result = s.sync.create(&ws, &c, Writer::User(&token), user).await?;
    Ok((StatusCode::CREATED, Json(result)))
}

/// `POST /api/v1/workspaces/{ws}/issues/{id}/comments`.
pub(super) async fn add_comment(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, id)): Path<(WorkspaceId, IssueId)>,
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

/// `PATCH /api/v1/workspaces/{ws}/issues/{id}/comments/{cid}`: last-write-wins (gap-fill 9).
pub(super) async fn edit_comment(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, id, cid)): Path<(WorkspaceId, IssueId, CommentId)>,
    Body(c): Body<CommentBody>,
) -> Result<Json<Object<Comment>>> {
    caller.check(&s, Operation::Write, &ws)?;
    let user = &caller.0.user;
    let token = s.auth.user_token(user).await?;
    let comment = s
        .sync
        .change_comment(&ws, &id.into(), &cid, Some(&c.body), Writer::User(&token), user)
        .await?
        .ok_or_else(|| ServerError::NotFound {
            what: format!("comment {cid}"),
        })?;
    Ok(Json(comment))
}

/// `DELETE /api/v1/workspaces/{ws}/issues/{id}/comments/{cid}`.
pub(super) async fn delete_comment(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, id, cid)): Path<(WorkspaceId, IssueId, CommentId)>,
) -> Result<StatusCode> {
    caller.check(&s, Operation::Write, &ws)?;
    let user = &caller.0.user;
    let token = s.auth.user_token(user).await?;
    s.sync
        .change_comment(&ws, &id.into(), &cid, None, Writer::User(&token), user)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/v1/workspaces/{ws}/jobs/{id}`.
pub(super) async fn job(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, id)): Path<(WorkspaceId, WriteJobId)>,
) -> Result<Json<Object<WriteJob>>> {
    caller.check(&s, Operation::Read, &ws)?;
    Ok(Json(s.sync.job(&ws, &id).await?))
}

/// `POST /api/v1/workspaces/{ws}/jobs/{id}/retry`.
pub(super) async fn retry_job(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, id)): Path<(WorkspaceId, WriteJobId)>,
) -> Result<Json<Object<WriteJob>>> {
    caller.check(&s, Operation::SystemWrite, &ws)?;
    Ok(Json(s.sync.retry_job(&ws, &id, &caller.0.user).await?))
}

/// `DELETE /api/v1/workspaces/{ws}/jobs/{id}`: cancels it.
pub(super) async fn cancel_job(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, id)): Path<(WorkspaceId, WriteJobId)>,
) -> Result<Json<Object<WriteJob>>> {
    caller.check(&s, Operation::SystemWrite, &ws)?;
    Ok(Json(s.sync.cancel_job(&ws, &id, &caller.0.user).await?))
}

/// `POST /api/v1/workspaces/{ws}/fields`: a job that creates and maps fields (plan 05 §8).
pub(super) async fn create_fields(
    State(s): State<AppState>,
    caller: Caller,
    Path(ws): Path<WorkspaceId>,
    Body(c): Body<CreateFields>,
) -> Result<(StatusCode, Json<Object<WriteJob>>)> {
    caller.check(&s, Operation::Configure, &ws)?;
    if c.roles.is_empty() {
        return Err(ServerError::api(
            circular_types::codes::Code::BadRequest,
            "name at least one role",
        ));
    }
    let kind = JobKind::CreateFields { roles: c.roles };
    let job = s.sync.enqueue_job(&ws, kind, Some(&caller.0.user)).await?;
    Ok((StatusCode::ACCEPTED, Json(job)))
}

/// `GET /api/v1/workspaces/{ws}/workflows`: the Project's workflows, read live (D43).
pub(super) async fn workflows(
    State(s): State<AppState>,
    caller: Caller,
    Path(ws): Path<WorkspaceId>,
) -> Result<Json<Vec<Workflow>>> {
    caller.check(&s, Operation::Configure, &ws)?;
    Ok(Json(s.sync.workflows(&ws).await?))
}

/// `POST /api/v1/workspaces/{ws}/schedule` (plan 10 §5.2, D116): pushes the change through the
/// server's graph and queues it with its moves, or refuses with `schedule_stale` and the
/// server's outcome when the client expected other moves.
pub(super) async fn schedule(
    State(s): State<AppState>,
    caller: Caller,
    Path(ws): Path<WorkspaceId>,
    Body(r): Body<ScheduleRequest>,
) -> Result<(StatusCode, Json<Object<WriteJob>>)> {
    caller.check(&s, Operation::Write, &ws)?;
    // Fail early rather than in the job: the token must exist now.
    s.auth.user_token(&caller.0.user).await?;
    let job = s.sync.schedule(&ws, &r, &caller.0.user).await?;
    Ok((StatusCode::ACCEPTED, Json(job)))
}
