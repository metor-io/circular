//! `POST /api/v1/workspaces/{ws}/docs/{doc}/save`: saving a live draft to GitHub (plan 13
//! §3.2, D129). A request, not a frame, because the presser needs the answer.

use axum::Json;
use axum::extract::State;
use circular_auth::Operation;
use circular_types::live::{Doc, SaveRequest};
use circular_types::{DocId, Object, WorkspaceId};

use super::AppState;
use super::extract::{Body, Caller, Path};
use crate::error::{Result, ServerError};
use crate::sync::store;

pub(super) async fn save(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, doc)): Path<(WorkspaceId, DocId)>,
    Body(req): Body<SaveRequest>,
) -> Result<Json<Object<Doc>>> {
    caller.check(&s, Operation::Write, &ws)?;
    // The draft must be of an issue this workspace holds, or a file in one of its docs repos.
    let found = {
        let mut conn = s.pool.acquire().await?;
        let doc = store::find::<Doc>(&mut conn, &doc).await?;
        let file = doc.as_ref().and_then(|d| d.spec.target.file());
        let covers = match file {
            Some((repo, _)) => store::find::<circular_types::Workspace>(&mut conn, &ws)
                .await?
                .is_some_and(|w| w.spec.docs.as_ref().is_some_and(|d| d.covers(repo))),
            None => false,
        };
        match doc.as_ref().and_then(|d| d.spec.target.issue()) {
            None if covers => true,
            Some(issue) => sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (SELECT 1 FROM objects WHERE type = 'project_item' AND workspace = $1 \
                 AND payload->>'issue' = $2)",
            )
            .bind(ws.as_str())
            .bind(issue.as_str())
            .fetch_one(&mut *conn)
            .await?,
            None => false,
        }
    };
    if !found {
        return Err(ServerError::NotFound { what: format!("doc {doc}") });
    }
    let saved = s
        .hub
        .live()
        .save(&s.sync, &s.auth, &ws, &doc, req.epoch, req.through, &caller.0.user)
        .await?;
    Ok(Json(saved.doc))
}
