//! Charts (plan 10 §3.2, D119): Circular's own objects, written in one transaction each and
//! delivered on the workspace stream like any other.

use std::collections::HashSet;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use circular_auth::Operation;
use circular_types::codes::Code;
use circular_types::{
    Chart, ChartId, CreateChart, FieldSource, IssueId, Object, Provenance, UpdateChart, WorkspaceId,
};
use serde_json::json;
use sqlx::PgConnection;

use super::AppState;
use super::extract::{Body, Caller, Path};
use crate::db::{LockMode, Tx};
use crate::error::{Result, ServerError};

fn by(caller: &Caller) -> Provenance {
    Provenance {
        source: FieldSource::Circular,
        actor: Some(caller.0.user.clone()),
        github_at: None,
    }
}

/// The trimmed name, refused with `chart_name_empty` if blank.
fn name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(ServerError::api(Code::ChartNameEmpty, "a chart needs a name"));
    }
    Ok(name.to_owned())
}

/// `rows` without repeats, each kept at its first place.
fn dedup(mut rows: Vec<IssueId>) -> Vec<IssueId> {
    let mut seen = HashSet::with_capacity(rows.len());
    rows.retain(|r| seen.insert(r.clone()));
    rows
}

/// Refuses with `chart_row_unknown` any row that isn't an issue in the Project of `ws`, unless
/// `kept` holds it: a member that left the Project stays in the chart (plan 10 §3.2).
async fn check_rows(
    conn: &mut PgConnection,
    ws: &WorkspaceId,
    rows: &[IssueId],
    kept: &[IssueId],
) -> Result<()> {
    let ids: Vec<&str> = rows
        .iter()
        .filter(|r| !kept.contains(r))
        .map(IssueId::as_str)
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    let known: HashSet<String> = sqlx::query_scalar(
        "SELECT payload->>'issue' FROM objects
         WHERE type = 'project_item' AND workspace = $1 AND payload->>'issue' = ANY($2)",
    )
    .bind(ws.as_str())
    .bind(&ids)
    .fetch_all(conn)
    .await?
    .into_iter()
    .collect();
    let unknown: Vec<&str> = ids.into_iter().filter(|i| !known.contains(*i)).collect();
    if unknown.is_empty() {
        return Ok(());
    }
    Err(ServerError::Api {
        code: Code::ChartRowUnknown,
        message: format!(
            "{} of the chart's issues aren't in the workspace's Project",
            unknown.len()
        ),
        details: json!({ "issues": unknown }),
    })
}

/// Locks chart `id` of `ws`, failing with `not_found` if it belongs to another workspace.
async fn lock(tx: &mut Tx, ws: &WorkspaceId, id: &ChartId) -> Result<Object<Chart>> {
    let chart = tx.lock::<Chart>(id, LockMode::Update, None).await?;
    if chart.spec.workspace != *ws {
        return Err(ServerError::NotFound {
            what: format!("chart {id}"),
        });
    }
    Ok(chart)
}

/// `POST /api/v1/workspaces/{ws}/charts`.
pub(super) async fn create(
    State(s): State<AppState>,
    caller: Caller,
    Path(ws): Path<WorkspaceId>,
    Body(c): Body<CreateChart>,
) -> Result<(StatusCode, Json<Object<Chart>>)> {
    caller.check(&s, Operation::Write, &ws)?;
    let spec = Chart {
        workspace: ws.clone(),
        name: name(&c.name)?,
        rows: dedup(c.rows),
    };
    let mut tx = Tx::begin(&s.pool).await?;
    check_rows(tx.conn(), &ws, &spec.rows, &[]).await?;
    let id = ChartId::from_ulid(ulid::Ulid::new());
    let chart = tx.insert(id, &spec, &by(&caller)).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(chart)))
}

/// `PUT /api/v1/workspaces/{ws}/charts/{id}`: replaces the chart if it is still at
/// `base_version`, else refuses with `chart_stale` and the current chart (D119).
pub(super) async fn update(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, id)): Path<(WorkspaceId, ChartId)>,
    Body(u): Body<UpdateChart>,
) -> Result<Json<Object<Chart>>> {
    caller.check(&s, Operation::Write, &ws)?;
    let name = name(&u.name)?;
    let rows = dedup(u.rows);
    let mut tx = Tx::begin(&s.pool).await?;
    let old = lock(&mut tx, &ws, &id).await?;
    if old.version != u.base_version {
        return Err(ServerError::Api {
            code: Code::ChartStale,
            message: format!(
                "chart {id} is at version {}, not {}",
                old.version, u.base_version
            ),
            details: json!({ "chart": old }),
        });
    }
    check_rows(tx.conn(), &ws, &rows, &old.spec.rows).await?;
    let spec = Chart {
        workspace: ws,
        name,
        rows,
    };
    if spec == old.spec {
        return Ok(Json(old));
    }
    let chart = tx.update(&old, &spec, &by(&caller)).await?;
    tx.commit().await?;
    Ok(Json(chart))
}

/// `DELETE /api/v1/workspaces/{ws}/charts/{id}`.
pub(super) async fn remove(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, id)): Path<(WorkspaceId, ChartId)>,
) -> Result<StatusCode> {
    caller.check(&s, Operation::Write, &ws)?;
    let mut tx = Tx::begin(&s.pool).await?;
    let old = lock(&mut tx, &ws, &id).await?;
    tx.delete(&old, &by(&caller)).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}
