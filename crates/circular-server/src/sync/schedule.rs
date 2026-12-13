//! Auto-scheduling (plan 10 §5.2, D116): the server's own push of a client's change, and the
//! job that writes the change and its moves.
//!
//! The graph is built per request from the issues that hold links, with the issues their links
//! name and those the change names, not from the whole Project (plan 10 §7). An issue with no
//! links is never reached by a push, so leaving it out changes no outcome.

use std::collections::{HashMap, HashSet};

use circular_github::Mutation;
use circular_types::api::IssueHead;
use circular_types::codes::Code;
use circular_types::schedule::{Change, Graph, ScheduleError, Shift, Task};
use circular_types::{
    Coded, Issue, IssueId, IssuePatch, IssueRef, JobKind, Object, ProjectItem, Repo,
    ScheduleRequest, UserId, WorkspaceId, WriteJob,
};
use serde_json::{Value, json};
use sqlx::PgConnection;

use super::SyncEngine;
use super::edit::Target;
use super::jobs::Unit;
use super::store;
use crate::error::{Result, ServerError};

/// The Project's issues that hold a link, with their items. The condition matches the partial
/// index `objects_issue_linked`.
const LINKED: &str = "SELECT i.id, i.payload, it.payload FROM objects i
       JOIN objects it ON it.type = 'project_item' AND it.workspace = $1 AND it.payload->>'issue' = i.id
     WHERE i.type = 'issue'
       AND (i.payload->'blocked_by' <> '[]'::jsonb OR i.payload->'meta'->>'state' = 'valid')";

/// The Project's issues among `$2`, with their items.
const SOME: &str = "SELECT i.id, i.payload, it.payload FROM objects i
       JOIN objects it ON it.type = 'project_item' AND it.workspace = $1 AND it.payload->>'issue' = i.id
     WHERE i.type = 'issue' AND i.id = ANY($2)";

type TaskRow = (String, Value, Value);

fn task(row: TaskRow) -> Result<Task> {
    let (id, issue, item) = row;
    let decode = |e: serde_json::Error| crate::db::convert::ConvertError::Payload(e);
    let head: IssueHead = serde_json::from_value(issue).map_err(decode)?;
    let item: ProjectItem = serde_json::from_value(item).map_err(decode)?;
    Ok(Task::new(IssueId::from(id), &head, &item))
}

/// Whether two sets of moves are the same, in any order.
fn same_moves(a: &[Shift], b: &[Shift]) -> bool {
    let key = |s: &Shift| (s.issue.clone(), s.from, s.to);
    let mut a: Vec<_> = a.iter().map(key).collect();
    let mut b: Vec<_> = b.iter().map(key).collect();
    a.sort_by(|x, y| x.0.cmp(&y.0));
    b.sort_by(|x, y| x.0.cmp(&y.0));
    a == b
}

fn refused(e: &ScheduleError) -> ServerError {
    let details = match e {
        ScheduleError::Cycle { path } => json!({ "path": path }),
        ScheduleError::SelfLink => Value::Null,
    };
    ServerError::Api {
        code: e.code(),
        message: e.to_string(),
        details,
    }
}

/// The reference of issue `id` under its repo's current name, if Circular holds both.
async fn issue_ref(conn: &mut PgConnection, id: &IssueId) -> Result<Option<IssueRef>> {
    let Some(issue) = store::find::<Issue>(conn, id).await? else {
        return Ok(None);
    };
    let Some(repo) = store::find::<Repo>(conn, &issue.spec.repo).await? else {
        return Ok(None);
    };
    Ok(Some(IssueRef {
        owner: repo.spec.owner,
        repo: repo.spec.name,
        number: issue.spec.number,
    }))
}

impl SyncEngine {
    /// Pushes `r.change` through the graph of `ws` and queues it with its moves on `actor`'s
    /// token. Refuses with `schedule_stale` and the server's outcome when the moves differ from
    /// `r.expect`, and with `schedule_cycle` or `link_self` for a link that can't be made.
    pub async fn schedule(
        &self,
        ws: &WorkspaceId,
        r: &ScheduleRequest,
        actor: &UserId,
    ) -> Result<Object<WriteJob>> {
        let t = self.target(ws, r.change.issue()).await?;
        let mut conn = self.pool().acquire().await?;
        if let Change::Link { predecessor, .. } = &r.change
            && store::find::<Issue>(&mut conn, predecessor).await?.is_none()
        {
            return Err(ServerError::NotFound {
                what: format!("issue {predecessor}"),
            });
        }
        let graph = self.graph(&mut conn, ws, &r.change).await?;
        drop(conn);
        let outcome = graph.push(&r.change).map_err(|e| refused(&e))?;
        if !same_moves(&outcome.shifts, &r.expect) {
            return Err(ServerError::Api {
                code: Code::ScheduleStale,
                message: format!(
                    "the change moves {} issues now, not the {} expected",
                    outcome.shifts.len(),
                    r.expect.len()
                ),
                details: serde_json::to_value(&outcome)
                    .map_err(crate::db::convert::ConvertError::Payload)?,
            });
        }
        let invalid = |e: circular_types::PatchError| ServerError::api(e.code(), e.to_string());
        let patch = self.change_patch(&t, &r.change).await?;
        if !patch.is_empty() {
            let own = IssueRef {
                owner: t.repo.spec.owner.clone(),
                repo: t.repo.spec.name.clone(),
                number: t.issue.spec.number,
            };
            patch
                .validate(&t.ws.spec, Some((&t.issue.id, &own, &t.issue.spec.meta)), false)
                .map_err(invalid)?;
        }
        if let Some(m) = outcome.shifts.first() {
            m.patch()
                .validate(&t.ws.spec, None, false)
                .map_err(invalid)?;
        }
        let kind = JobKind::Schedule {
            change: r.change.clone(),
            moves: outcome.shifts,
        };
        self.enqueue_job(ws, kind, Some(actor)).await
    }

    /// The scheduling graph of `ws` for `change`: every issue in its Project that holds a link,
    /// the Project's issues those links name, and the change's issues.
    async fn graph(&self, conn: &mut PgConnection, ws: &WorkspaceId, change: &Change) -> Result<Graph> {
        let rows: Vec<TaskRow> = sqlx::query_as(LINKED)
            .bind(ws.as_str())
            .fetch_all(&mut *conn)
            .await?;
        let mut tasks = rows.into_iter().map(task).collect::<Result<Vec<_>>>()?;
        let mut refs = HashMap::new();
        for p in tasks.iter().flat_map(|t| &t.predecessors) {
            if !refs.contains_key(&p.issue) {
                let id = super::resolve(&mut *conn, &p.issue).await?;
                refs.insert(p.issue.clone(), id);
            }
        }
        let have: HashSet<&IssueId> = tasks.iter().map(|t| &t.id).collect();
        let mut more: HashSet<&str> = tasks
            .iter()
            .flat_map(|t| &t.blocked_by)
            .chain(refs.values().flatten())
            .filter(|i| !have.contains(i))
            .map(IssueId::as_str)
            .collect();
        let named = match change {
            Change::Dates { issue, .. } => vec![issue],
            Change::Link {
                successor,
                predecessor,
                ..
            }
            | Change::Unlink {
                successor,
                predecessor,
            } => vec![successor, predecessor],
        };
        more.extend(named.into_iter().filter(|i| !have.contains(i)).map(IssueId::as_str));
        let more: Vec<&str> = more.into_iter().collect();
        if !more.is_empty() {
            let rows: Vec<TaskRow> = sqlx::query_as(SOME)
                .bind(ws.as_str())
                .bind(&more)
                .fetch_all(&mut *conn)
                .await?;
            let extra = rows.into_iter().map(task).collect::<Result<Vec<_>>>()?;
            tasks.extend(extra);
        }
        // The replica's order, so ties in the walk break the same way on both sides.
        tasks.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(Graph::new(tasks, |r| refs.get(r).cloned().flatten()))
    }

    /// The patch that writes `change` to `t`, its issue, as `t` stands now.
    pub(super) async fn change_patch(&self, t: &Target, change: &Change) -> Result<IssuePatch> {
        let head = IssueHead::from(t.issue.spec.clone());
        let predecessor = match change {
            Change::Dates { .. } => return Ok(change.patch(&head, None, |_| None).unwrap_or_default()),
            Change::Link { predecessor, .. } | Change::Unlink { predecessor, .. } => predecessor,
        };
        let mut conn = self.pool().acquire().await?;
        let own = issue_ref(&mut conn, predecessor).await?;
        let mut refs = HashMap::new();
        for p in head.meta.meta().map(|m| m.predecessors).unwrap_or_default() {
            let id = super::resolve(&mut conn, &p.issue).await?;
            refs.insert(p.issue, id);
        }
        change
            .patch(&head, own.as_ref(), |r| refs.get(r).cloned().flatten())
            .ok_or_else(|| ServerError::NotFound {
                what: format!("issue {predecessor}"),
            })
    }

    /// Prepares one unit of a bulk patch or schedule job: its target, its patch and the
    /// mutations that write it. `None` when the unit has nothing to write.
    pub(super) async fn prepare_unit(
        &self,
        ws: &WorkspaceId,
        unit: &Unit<'_>,
    ) -> Result<Option<(Target, IssuePatch, Vec<Mutation>)>> {
        let t = self.target(ws, unit.issue()).await?;
        let patch = match unit {
            Unit::Patch(_, patch) => (*patch).clone(),
            Unit::Move(m) => m.patch(),
            Unit::Change(change) => self.change_patch(&t, change).await?,
        };
        if patch.is_empty() {
            return Ok(None);
        }
        let (t, mutations) = self.prepare(t, &patch).await?;
        Ok(Some((t, patch, mutations)))
    }
}
