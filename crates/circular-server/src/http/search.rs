//! `GET /api/v1/workspaces/{ws}/search` (plan 06 §4).

use axum::Json;
use axum::extract::State;
use circular_auth::Operation;
use circular_types::WorkspaceId;
use circular_types::api::SearchResults;
use serde::Deserialize;

use super::AppState;
use super::extract::{Caller, Path, Query};
use crate::error::Result;

/// The query string.
#[derive(Deserialize, Debug)]
pub(super) struct SearchParams {
    #[serde(default)]
    q: String,
    #[serde(default = "default_limit")]
    limit: usize,
    /// For a filter-only query, the board position to continue after.
    #[serde(default)]
    after: Option<String>,
}

const fn default_limit() -> usize {
    50
}

/// Searches the workspace's issues.
pub(super) async fn search(
    State(s): State<AppState>,
    caller: Caller,
    Path(ws): Path<WorkspaceId>,
    Query(p): Query<SearchParams>,
) -> Result<Json<SearchResults>> {
    caller.check(&s, Operation::Read, &ws)?;
    let today = chrono::Utc::now().date_naive();
    let results = s
        .search
        .search(
            &ws,
            &p.q,
            Some(&caller.0.user),
            today,
            p.limit,
            p.after.as_deref(),
        )
        .await?;
    Ok(Json(results))
}
