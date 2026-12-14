//! Per-user review state and review writes (plan 16 §8, §9). Every write runs with the
//! caller's own token, which answers `user_token_missing` when they have none, and answers a
//! [`PullWriteResult`] of what it refetched.

use axum::Json;
use axum::extract::State;
use circular_auth::Operation;
use circular_types::review::{
    ApplySuggestions, EnableAutoMerge, Enqueue, MarkViewed, MergePull, NewReply, NewThread,
    PullWriteResult, ReviewersEdit, SubmitReview,
};
use circular_types::{
    CommentBody, FieldSource, Object, Provenance, PullId, PullPatch, ReviewCommentId, ThreadId,
    WorkspaceId, pull::PullViewer,
};

use super::AppState;
use super::extract::{Body, Caller, Path};
use crate::error::{Result, ServerError};
use crate::sync::Acting;

/// The installation of `ws`, once `pull` is known to be in its replica.
async fn check_pull(s: &AppState, ws: &WorkspaceId, pull: &PullId) -> Result<u64> {
    let mut conn = s.pool.acquire().await?;
    if !crate::replica::has_pull(&mut conn, ws, pull.as_str()).await? {
        return Err(ServerError::NotFound {
            what: format!("pull request {pull} in workspace {ws}"),
        });
    }
    let workspace = crate::sync::store::find::<circular_types::Workspace>(&mut conn, ws)
        .await?
        .ok_or_else(|| ServerError::NotFound {
            what: format!("workspace {ws}"),
        })?;
    Ok(workspace.spec.installation_id)
}

/// Runs `f` as the caller on `pull` of `ws`, after checking they may write there.
macro_rules! acting {
    ($s:expr, $caller:expr, $ws:expr, $pull:expr, |$a:ident| $body:expr) => {{
        $caller.check(&$s, Operation::Write, &$ws)?;
        let installation = check_pull(&$s, &$ws, &$pull).await?;
        let user = &$caller.0.user;
        let token = $s.auth.user_token(user).await?;
        let $a = Acting {
            installation,
            user,
            token: &token,
        };
        Ok(Json($body.await?))
    }};
}

/// `GET /api/v1/workspaces/{ws}/pulls/{id}/viewer`: the caller's own state on the pull
/// request, read again from GitHub unless read in the last 10 s.
pub(super) async fn viewer(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, id)): Path<(WorkspaceId, PullId)>,
) -> Result<Json<Object<PullViewer>>> {
    caller.check(&s, Operation::Read, &ws)?;
    check_pull(&s, &ws, &id).await?;
    let user = &caller.0.user;
    let token = s.auth.user_token(user).await?;
    let held = crate::sync::viewer::find(&mut *s.pool.acquire().await?, user, &id).await?;
    if let Some(v) = held
        && chrono::Utc::now() - v.spec.read_at <= crate::sync::viewer::FRESH
    {
        return Ok(Json(v));
    }
    s.sync
        .refresh_viewer(&token, user, &id, true, &Provenance::new(FieldSource::Reconcile))
        .await?
        .map(Json)
        .ok_or_else(|| ServerError::NotFound {
            what: format!("pull request {id}"),
        })
}

/// `PATCH /api/v1/workspaces/{ws}/pulls/{id}`.
pub(super) async fn edit_pull(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, id)): Path<(WorkspaceId, PullId)>,
    Body(patch): Body<PullPatch>,
) -> Result<Json<PullWriteResult>> {
    acting!(s, caller, ws, id, |a| s.sync.edit_pull(a, &id, &patch))
}

/// `PUT /api/v1/workspaces/{ws}/pulls/{id}/viewed`.
pub(super) async fn mark_viewed(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, id)): Path<(WorkspaceId, PullId)>,
    Body(m): Body<MarkViewed>,
) -> Result<Json<PullWriteResult>> {
    acting!(s, caller, ws, id, |a| s.sync.mark_viewed(a, &id, &m))
}

/// `POST /api/v1/workspaces/{ws}/pulls/{id}/review/threads`.
pub(super) async fn add_thread(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, id)): Path<(WorkspaceId, PullId)>,
    Body(t): Body<NewThread>,
) -> Result<Json<PullWriteResult>> {
    acting!(s, caller, ws, id, |a| s.sync.add_review_thread(a, &id, &t))
}

/// `POST /api/v1/workspaces/{ws}/pulls/{id}/threads/{thread}/replies`.
pub(super) async fn reply(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, id, thread)): Path<(WorkspaceId, PullId, ThreadId)>,
    Body(r): Body<NewReply>,
) -> Result<Json<PullWriteResult>> {
    acting!(s, caller, ws, id, |a| s.sync.reply_to_thread(a, &id, &thread, &r))
}

/// `POST /api/v1/workspaces/{ws}/pulls/{id}/threads/{thread}/resolve`.
pub(super) async fn resolve(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, id, thread)): Path<(WorkspaceId, PullId, ThreadId)>,
) -> Result<Json<PullWriteResult>> {
    acting!(s, caller, ws, id, |a| s.sync.resolve_thread(a, &id, &thread, true))
}

/// `POST /api/v1/workspaces/{ws}/pulls/{id}/threads/{thread}/unresolve`.
pub(super) async fn unresolve(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, id, thread)): Path<(WorkspaceId, PullId, ThreadId)>,
) -> Result<Json<PullWriteResult>> {
    acting!(s, caller, ws, id, |a| s.sync.resolve_thread(a, &id, &thread, false))
}

/// `PATCH /api/v1/workspaces/{ws}/pulls/{id}/review/comments/{comment}`.
pub(super) async fn edit_comment(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, id, comment)): Path<(WorkspaceId, PullId, ReviewCommentId)>,
    Body(c): Body<CommentBody>,
) -> Result<Json<PullWriteResult>> {
    acting!(s, caller, ws, id, |a| s
        .sync
        .change_review_comment(a, &id, &comment, Some(&c.body)))
}

/// `DELETE /api/v1/workspaces/{ws}/pulls/{id}/review/comments/{comment}`.
pub(super) async fn delete_comment(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, id, comment)): Path<(WorkspaceId, PullId, ReviewCommentId)>,
) -> Result<Json<PullWriteResult>> {
    acting!(s, caller, ws, id, |a| s.sync.change_review_comment(a, &id, &comment, None))
}

/// `POST /api/v1/workspaces/{ws}/pulls/{id}/review/submit`.
pub(super) async fn submit(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, id)): Path<(WorkspaceId, PullId)>,
    Body(r): Body<SubmitReview>,
) -> Result<Json<PullWriteResult>> {
    acting!(s, caller, ws, id, |a| s.sync.submit_review(a, &id, &r))
}

/// `DELETE /api/v1/workspaces/{ws}/pulls/{id}/review`: discards the caller's pending review.
pub(super) async fn discard(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, id)): Path<(WorkspaceId, PullId)>,
) -> Result<Json<PullWriteResult>> {
    acting!(s, caller, ws, id, |a| s.sync.discard_review(a, &id))
}

/// `POST /api/v1/workspaces/{ws}/pulls/{id}/reviewers`.
pub(super) async fn reviewers(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, id)): Path<(WorkspaceId, PullId)>,
    Body(e): Body<ReviewersEdit>,
) -> Result<Json<PullWriteResult>> {
    acting!(s, caller, ws, id, |a| s.sync.edit_reviewers(a, &id, &e))
}

/// `POST /api/v1/workspaces/{ws}/pulls/{id}/merge`.
pub(super) async fn merge(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, id)): Path<(WorkspaceId, PullId)>,
    Body(m): Body<MergePull>,
) -> Result<Json<PullWriteResult>> {
    acting!(s, caller, ws, id, |a| s.sync.merge_pull(a, &id, &m))
}

/// `POST /api/v1/workspaces/{ws}/pulls/{id}/enqueue`.
pub(super) async fn enqueue(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, id)): Path<(WorkspaceId, PullId)>,
    Body(e): Body<Enqueue>,
) -> Result<Json<PullWriteResult>> {
    acting!(s, caller, ws, id, |a| s.sync.enqueue_pull(a, &id, &e))
}

/// `DELETE /api/v1/workspaces/{ws}/pulls/{id}/enqueue`.
pub(super) async fn dequeue(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, id)): Path<(WorkspaceId, PullId)>,
) -> Result<Json<PullWriteResult>> {
    acting!(s, caller, ws, id, |a| s.sync.dequeue_pull(a, &id))
}

/// `PUT /api/v1/workspaces/{ws}/pulls/{id}/auto-merge`.
pub(super) async fn enable_auto_merge(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, id)): Path<(WorkspaceId, PullId)>,
    Body(e): Body<EnableAutoMerge>,
) -> Result<Json<PullWriteResult>> {
    acting!(s, caller, ws, id, |a| s.sync.enable_auto_merge(a, &id, &e))
}

/// `DELETE /api/v1/workspaces/{ws}/pulls/{id}/auto-merge`.
pub(super) async fn disable_auto_merge(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, id)): Path<(WorkspaceId, PullId)>,
) -> Result<Json<PullWriteResult>> {
    acting!(s, caller, ws, id, |a| s.sync.disable_auto_merge(a, &id))
}

/// `POST /api/v1/workspaces/{ws}/pulls/{id}/suggestions/apply`.
pub(super) async fn apply_suggestions(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, id)): Path<(WorkspaceId, PullId)>,
    Body(a): Body<ApplySuggestions>,
) -> Result<Json<PullWriteResult>> {
    acting!(s, caller, ws, id, |acting| s
        .sync
        .apply_suggestions(acting, &id, &a))
}
