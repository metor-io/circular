//! Keeping a Project's status and the issue's open/closed state in line (plan 05 §6.3, D7, D90),
//! reasserting statuses a Project workflow overwrote (§6.2, D43), and auto-add (D6).
//!
//! Sync calls the hooks here after it stores an item or an issue. They only queue jobs; the jobs
//! check GitHub again before they write, so two quick toggles don't fight.

use chrono::{Duration, Utc};
use circular_github::{FieldInput, Mutation};
use circular_types::{
    CloseReason, FieldSource, Issue, IssueId, IssueState, JobKind, Object, OptionId, ProjectItem,
    ProjectItemId, Provenance, StatusCategory, StatusSync, Workspace, WorkspaceId,
};

use super::SyncEngine;
use super::edit::{close_reason, field_mutation};
use super::store::{self, select_objects};
use crate::error::Result;

/// How long after Circular writes a status a workflow's change to it is reverted.
const REASSERT_WINDOW: Duration = Duration::minutes(2);
/// How recently an issue must have been opened for auto-add to pick it up.
const AUTO_ADD_WINDOW: Duration = Duration::hours(24);

fn category(ws: &Workspace, status: Option<&OptionId>) -> Option<StatusCategory> {
    status.and_then(|s| ws.status(s)).map(|s| s.category)
}

fn terminal(c: Option<StatusCategory>) -> bool {
    matches!(c, Some(StatusCategory::Done | StatusCategory::Canceled))
}

/// The status a closed issue's item should move to, by close reason.
fn closed_status(ws: &Workspace, reason: CloseReason) -> Option<OptionId> {
    let canceled = || {
        ws.statuses
            .iter()
            .find(|s| s.category == StatusCategory::Canceled)
            .map(|s| s.id.clone())
    };
    match reason {
        CloseReason::Completed => ws.default_done.clone(),
        CloseReason::NotPlanned | CloseReason::Duplicate => {
            canceled().or_else(|| ws.default_done.clone())
        }
    }
}

/// Whether the issue's state and its item's status agree, so no rule has anything to do.
pub(crate) fn agrees(ws: &Workspace, state: IssueState, status: Option<&OptionId>) -> bool {
    let c = category(ws, status);
    match state {
        IssueState::Open => !terminal(c),
        IssueState::Closed { reason } => {
            let want = closed_status(ws, reason);
            want.is_none() || c == category(ws, want.as_ref())
        }
    }
}

/// The rule for a status change on an item (§6.3's first three rows).
pub(crate) fn item_rule(
    ws: &Workspace,
    before: Option<&OptionId>,
    after: Option<&OptionId>,
    state: IssueState,
) -> Option<StatusSync> {
    if before == after {
        return None;
    }
    let (was, now) = (category(ws, before), category(ws, after));
    match (state, now) {
        (IssueState::Open, Some(StatusCategory::Done)) => Some(StatusSync::Close {
            reason: CloseReason::Completed,
        }),
        (IssueState::Open, Some(StatusCategory::Canceled)) => Some(StatusSync::Close {
            reason: CloseReason::NotPlanned,
        }),
        (IssueState::Closed { .. }, Some(_)) if terminal(was) && !terminal(now) => {
            Some(StatusSync::Reopen)
        }
        _ => None,
    }
}

/// The rule for an issue closing or reopening (§6.3's last three rows). `previous` is the
/// status before the item last moved into `done` or `canceled` (D90).
pub(crate) fn issue_rule(
    ws: &Workspace,
    before: IssueState,
    after: IssueState,
    status: Option<&OptionId>,
    previous: Option<OptionId>,
) -> Option<StatusSync> {
    if before == after || agrees(ws, after, status) {
        return None;
    }
    let option = match after {
        IssueState::Closed { reason } => closed_status(ws, reason)?,
        IssueState::Open => previous
            .filter(|p| ws.status(p).is_some_and(|s| !terminal(Some(s.category))))
            .or_else(|| {
                ws.statuses
                    .iter()
                    .find(|s| s.category == StatusCategory::Unstarted)
                    .map(|s| s.id.clone())
            })?,
    };
    (Some(&option) != status).then_some(StatusSync::SetStatus { option })
}

impl SyncEngine {
    /// After sync stores an item: reassert a status a workflow overwrote, else queue a status
    /// sync if the status moved against the issue's state. Mapping another field as Status
    /// moves nothing, so it queues nothing.
    pub(super) async fn after_item(
        &self,
        ws: &Object<Workspace>,
        id: &ProjectItemId,
        old: Option<&ProjectItem>,
        new: &ProjectItem,
        p: &Provenance,
    ) -> Result<()> {
        // A new item is the sweep or an add, not a change of status.
        let Some(old) = old else {
            return Ok(());
        };
        // The old status is read from the field mapped now. After a remap the stored status
        // is another field's, and comparing it would read every item as moved and close
        // issues in bulk.
        let before = ws.spec.mapping.status.as_ref().and_then(|f| old.option(f));
        if before == new.status.as_ref() {
            return Ok(());
        }
        if p.source != FieldSource::Circular
            && let Some(option) = self.overwritten(id, new.status.as_ref()).await?
        {
            let kind = JobKind::Reassert {
                item: id.clone(),
                option,
            };
            self.enqueue_job(&ws.id, kind, None).await?;
            return Ok(());
        }
        let issue = {
            let mut conn = self.pool().acquire().await?;
            store::find::<Issue>(&mut conn, &new.issue).await?
        };
        let Some(issue) = issue else {
            return Ok(());
        };
        if let Some(change) = item_rule(
            &ws.spec,
            before,
            new.status.as_ref(),
            issue.spec.state,
        ) {
            let kind = JobKind::StatusSync {
                issue: new.issue.clone(),
                change,
            };
            self.enqueue_job(&ws.id, kind, None).await?;
        }
        Ok(())
    }

    /// The status Circular wrote to `item` within the window, if `now` differs from it and it
    /// hasn't been reasserted yet. Marks it used.
    async fn overwritten(
        &self,
        item: &ProjectItemId,
        now: Option<&OptionId>,
    ) -> Result<Option<OptionId>> {
        let cutoff = Utc::now() - REASSERT_WINDOW;
        let option: Option<String> = sqlx::query_scalar(
            "UPDATE status_intents SET used = true
              WHERE item = $1 AND NOT used AND written_at > $2 AND option IS DISTINCT FROM $3
             RETURNING option",
        )
        .bind(item.as_str())
        .bind(cutoff)
        .bind(now.map(OptionId::as_str))
        .fetch_optional(self.pool())
        .await?;
        Ok(option.map(OptionId::from))
    }

    /// After sync stores an issue: queue status syncs for its items if it closed or reopened,
    /// and auto-add it if it is new.
    pub(super) async fn after_issue(
        &self,
        id: &IssueId,
        old: Option<&Issue>,
        new: &Issue,
    ) -> Result<()> {
        match old {
            Some(old) if old.state != new.state => self.issue_moved(id, old.state, new).await,
            Some(_) => Ok(()),
            None => self.maybe_auto_add(id, new).await,
        }
    }

    async fn issue_moved(&self, id: &IssueId, before: IssueState, new: &Issue) -> Result<()> {
        const ITEMS: &str = select_objects!(
            "WHERE type = 'project_item' AND payload->>'issue' = $1 ORDER BY id"
        );
        let mut conn = self.pool().acquire().await?;
        let items = store::list::<ProjectItem>(&mut conn, ITEMS, id.as_str()).await?;
        for item in items {
            let Some(ws) = store::find::<Workspace>(&mut conn, &item.spec.workspace).await? else {
                continue;
            };
            let previous = if new.state == IssueState::Open {
                previous_status(&mut conn, &ws.spec, &item.id).await?
            } else {
                None
            };
            let change = issue_rule(
                &ws.spec,
                before,
                new.state,
                item.spec.status.as_ref(),
                previous,
            );
            if let Some(change) = change {
                let kind = JobKind::StatusSync {
                    issue: id.clone(),
                    change,
                };
                self.enqueue_job(&ws.id, kind, None).await?;
            }
        }
        Ok(())
    }

    async fn maybe_auto_add(&self, id: &IssueId, new: &Issue) -> Result<()> {
        if new.state != IssueState::Open || new.github_created_at < Utc::now() - AUTO_ADD_WINDOW {
            return Ok(());
        }
        let mut conn = self.pool().acquire().await?;
        for ws in store::workspaces(&mut conn).await? {
            if !ws.spec.auto_add_repos.contains(&new.repo) {
                continue;
            }
            if super::edit::item_for(&mut conn, &ws.id, id).await?.is_some() {
                continue;
            }
            self.enqueue_job(&ws.id, JobKind::AutoAdd { issue: id.clone() }, None)
                .await?;
        }
        Ok(())
    }

    /// Runs a status-sync job: reads both sides fresh and writes only if they still disagree.
    pub(super) async fn run_status_sync(
        &self,
        ws: &WorkspaceId,
        issue: &IssueId,
        change: &StatusSync,
    ) -> Result<()> {
        let fresh = Provenance::new(FieldSource::Reconcile);
        let Ok(t) = self.target(ws, issue).await else {
            return Ok(());
        };
        let installation = t.ws.spec.installation_id;
        self.refetch_issue(installation, issue.as_str(), None, &fresh)
            .await?;
        self.refetch_item(ws, t.item.id.as_str(), None, &fresh)
            .await?;
        let Ok(t) = self.target(ws, issue).await else {
            return Ok(());
        };
        if agrees(&t.ws.spec, t.issue.spec.state, t.item.spec.status.as_ref()) {
            return Ok(());
        }
        let p = Provenance::new(FieldSource::Circular);
        let m = match change {
            StatusSync::Close { reason } => {
                if t.issue.spec.state != IssueState::Open {
                    return Ok(());
                }
                Mutation::CloseIssue {
                    id: issue.as_str().to_owned(),
                    reason: close_reason(*reason),
                }
            }
            StatusSync::Reopen => {
                if t.issue.spec.state == IssueState::Open {
                    return Ok(());
                }
                Mutation::ReopenIssue {
                    id: issue.as_str().to_owned(),
                }
            }
            StatusSync::SetStatus { option } => {
                let Some(field) = &t.ws.spec.mapping.status else {
                    return Ok(());
                };
                field_mutation(
                    &t.ws.spec,
                    t.item.id.as_str(),
                    issue.as_str(),
                    field,
                    Some(FieldInput::SingleSelect(option.as_str().to_owned())),
                )
            }
        };
        self.system_write(installation, m).await?;
        match change {
            StatusSync::SetStatus { option } => {
                self.record_intent(t.item.id.as_str(), option, false).await?;
                self.refetch_item(ws, t.item.id.as_str(), None, &p).await?;
            }
            _ => {
                self.refetch_issue(installation, issue.as_str(), None, &p)
                    .await?;
            }
        }
        Ok(())
    }

    /// Writes back the status a workflow overwrote, once: its intent is already used, so a
    /// workflow that changes it again wins (D43).
    pub(super) async fn run_reassert(
        &self,
        ws: &WorkspaceId,
        item: &ProjectItemId,
        option: &OptionId,
    ) -> Result<()> {
        let workspace = {
            let mut conn = self.pool().acquire().await?;
            store::find::<Workspace>(&mut conn, ws).await?
        };
        let (Some(workspace), Some(field)) = (
            workspace.as_ref(),
            workspace.as_ref().and_then(|w| w.spec.mapping.status.clone()),
        ) else {
            return Ok(());
        };
        let Some(stored) = self.stored_item(ws, item).await? else {
            return Ok(());
        };
        let m = field_mutation(
            &workspace.spec,
            item.as_str(),
            stored.spec.issue.as_str(),
            &field,
            Some(FieldInput::SingleSelect(option.as_str().to_owned())),
        );
        self.system_write(workspace.spec.installation_id, m).await?;
        self.record_intent(item.as_str(), option, true).await?;
        let p = Provenance::new(FieldSource::Circular);
        self.refetch_item(ws, item.as_str(), None, &p).await?;
        Ok(())
    }
}

/// The status `item` had before it last moved into `done` or `canceled`, from its field log
/// (D90).
async fn previous_status(
    conn: &mut sqlx::PgConnection,
    ws: &Workspace,
    item: &ProjectItemId,
) -> Result<Option<OptionId>> {
    let rows: Vec<(Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT old #>> '{}', new #>> '{}' FROM field_events
          WHERE object_id = $1 AND field = 'status' ORDER BY id DESC LIMIT 50",
    )
    .bind(item.as_str())
    .fetch_all(conn)
    .await?;
    for (old, new) in rows {
        let (old, new) = (old.map(OptionId::from), new.map(OptionId::from));
        if terminal(category(ws, new.as_ref())) && !terminal(category(ws, old.as_ref())) {
            return Ok(old);
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ws() -> Workspace {
        serde_json::from_value(serde_json::json!({
            "name": "w", "installation_id": 1,
            "project": {"id": "PVT_1", "owner": "o", "number": 1, "title": "t"},
            "statuses": [
                {"id": "todo", "name": "Todo", "color": "GRAY", "category": "unstarted"},
                {"id": "doing", "name": "Doing", "color": "GRAY", "category": "started"},
                {"id": "done", "name": "Done", "color": "GRAY", "category": "done"},
                {"id": "wont", "name": "Won't", "color": "GRAY", "category": "canceled"}
            ],
            "mapping": {"status": "PVTSSF_1"},
            "default_done": "done",
            "estimate_scale": "fibonacci"
        }))
        .expect("workspace")
    }

    fn o(s: &str) -> Option<OptionId> {
        Some(OptionId::from(s.to_owned()))
    }

    const OPEN: IssueState = IssueState::Open;
    const DONE: IssueState = IssueState::Closed {
        reason: CloseReason::Completed,
    };
    const NOT_PLANNED: IssueState = IssueState::Closed {
        reason: CloseReason::NotPlanned,
    };

    #[test]
    fn item_rules() {
        let ws = ws();
        let close = |r| Some(StatusSync::Close { reason: r });
        type Case = (Option<OptionId>, Option<OptionId>, IssueState, Option<StatusSync>);
        let cases: &[Case] = &[
            (o("doing"), o("done"), OPEN, close(CloseReason::Completed)),
            (o("doing"), o("wont"), OPEN, close(CloseReason::NotPlanned)),
            (o("done"), o("doing"), DONE, Some(StatusSync::Reopen)),
            (o("wont"), o("todo"), NOT_PLANNED, Some(StatusSync::Reopen)),
            // Agreeing already, or no move at all.
            (o("doing"), o("done"), DONE, None),
            (o("done"), o("done"), OPEN, None),
            (o("todo"), o("doing"), OPEN, None),
            // Moving between terminal statuses, or clearing one, doesn't reopen.
            (o("done"), o("wont"), DONE, None),
            (o("done"), None, DONE, None),
        ];
        for (before, after, state, want) in cases {
            assert_eq!(
                item_rule(&ws, before.as_ref(), after.as_ref(), *state),
                *want,
                "{before:?} -> {after:?} while {state:?}"
            );
        }
    }

    #[test]
    fn issue_rules() {
        let ws = ws();
        let set = |s: &str| Some(StatusSync::SetStatus { option: OptionId::from(s.to_owned()) });
        type Case = (IssueState, IssueState, Option<OptionId>, Option<OptionId>, Option<StatusSync>);
        let cases: &[Case] = &[
            (OPEN, DONE, o("doing"), None, set("done")),
            (OPEN, NOT_PLANNED, o("doing"), None, set("wont")),
            (OPEN, NOT_PLANNED, o("done"), None, set("wont")),
            (DONE, OPEN, o("done"), o("doing"), set("doing")),
            // No previous status: the first unstarted option.
            (DONE, OPEN, o("done"), None, set("todo")),
            // Already agreeing.
            (OPEN, DONE, o("done"), None, None),
            (DONE, OPEN, o("doing"), None, None),
            (DONE, DONE, o("doing"), None, None),
        ];
        for (before, after, status, previous, want) in cases {
            assert_eq!(
                issue_rule(&ws, *before, *after, status.as_ref(), previous.clone()),
                *want,
                "{before:?} -> {after:?} at {status:?}"
            );
        }
    }

    #[test]
    fn not_planned_falls_back_to_done() {
        let mut ws = ws();
        ws.statuses.retain(|s| s.category != StatusCategory::Canceled);
        assert_eq!(
            issue_rule(&ws, OPEN, NOT_PLANNED, o("doing").as_ref(), None),
            Some(StatusSync::SetStatus {
                option: OptionId::from("done".to_owned())
            })
        );
        assert!(agrees(&ws, NOT_PLANNED, o("done").as_ref()));
    }
}
