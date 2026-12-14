//! Writing to GitHub (plan 05 §4, §5): inline edits, creating issues and comments.
//!
//! Every write ends by refetching what it touched through sync's own writers (D67), so the
//! store only ever holds what GitHub holds, and the field log names the acting user with source
//! `circular`.

use std::collections::{BTreeSet, VecDeque};

use circular_github::{FieldInput, Mutation, MutationError, Writer};
use circular_types::codes::Code;
use circular_types::pull::CommentSubject;
use circular_types::{
    CloseReason, Comment, CommentId, CreateIssue, FieldSource, Issue, IssueId, IssuePatch,
    IssueRef, Meta, MetaState, Object, OptionId, Predecessor, ProjectItem, Provenance, Repo,
    RepoId, SetEdit, StateChange, StatusCategory, UserId, Workspace, WorkspaceId, WriteResult,
};
use serde_json::json;
use sqlx::PgConnection;

use super::SyncEngine;
use super::store::{self, select_objects};
use crate::error::{Result, ServerError};

/// How long after a move the board's order is read again from GitHub, to correct any drift in
/// the keys moves store (D111). Order targets coalesce, so a burst of moves costs one pass.
const ORDER_CHECK: std::time::Duration = std::time::Duration::from_secs(600);

/// An issue as one workspace holds it.
pub(crate) struct Target {
    pub ws: Object<Workspace>,
    pub issue: Object<Issue>,
    pub item: Object<ProjectItem>,
    pub repo: Object<Repo>,
}

impl Target {
    fn installation(&self) -> u64 {
        self.ws.spec.installation_id
    }

    fn own_ref(&self) -> IssueRef {
        IssueRef {
            owner: self.repo.spec.owner.clone(),
            repo: self.repo.spec.name.clone(),
            number: self.issue.spec.number,
        }
    }
}

fn invalid(message: impl Into<String>) -> ServerError {
    ServerError::api(Code::PatchInvalid, message)
}

fn missing(what: String) -> ServerError {
    ServerError::NotFound { what }
}

/// Provenance for a write `actor` made through Circular.
pub(crate) fn by(actor: Option<&UserId>) -> Provenance {
    Provenance {
        source: FieldSource::Circular,
        actor: actor.cloned(),
        github_at: None,
    }
}

/// The item that holds `issue` in `ws`.
pub(crate) async fn item_for(
    conn: &mut PgConnection,
    ws: &WorkspaceId,
    issue: &IssueId,
) -> Result<Option<Object<ProjectItem>>> {
    const SQL: &str = select_objects!(
        "WHERE type = 'project_item' AND workspace = $1 AND payload->>'issue' = $2"
    );
    let row: Option<crate::db::ObjectRow> = sqlx::query_as(SQL)
        .bind(ws.as_str())
        .bind(issue.as_str())
        .fetch_optional(conn)
        .await?;
    Ok(row.map(Object::try_from).transpose()?)
}

/// GitHub's `IssueClosedStateReason` for `reason`.
pub(crate) const fn close_reason(reason: CloseReason) -> &'static str {
    match reason {
        CloseReason::Completed => "COMPLETED",
        CloseReason::NotPlanned => "NOT_PLANNED",
        CloseReason::Duplicate => "DUPLICATE",
    }
}

/// The error for a batch whose mutations didn't all succeed, if any failed. `labels` names each
/// mutation for the message.
pub(crate) fn batch_error(
    results: &[Result<Option<String>, MutationError>],
    labels: &[String],
) -> Option<ServerError> {
    let failed: Vec<(&String, &MutationError)> = results
        .iter()
        .zip(labels)
        .filter_map(|(r, l)| r.as_ref().err().map(|e| (l, e)))
        .collect();
    let (_, first) = failed.first()?;
    let code = if failed.iter().any(|(_, e)| e.is_forbidden()) {
        Code::GithubForbidden
    } else {
        Code::GithubGraphql
    };
    let details: Vec<_> = failed
        .iter()
        .map(|(l, e)| json!({"mutation": l, "type": e.kind, "message": e.message}))
        .collect();
    Some(ServerError::Api {
        code,
        message: format!("GitHub refused the write: {}", first.message),
        details: json!({ "failed": details }),
    })
}

/// A short label for a mutation, for errors.
pub(crate) fn label(m: &Mutation) -> String {
    let s = format!("{m:?}");
    s.split([' ', '{', '(']).next().unwrap_or_default().to_owned()
}

impl SyncEngine {
    /// The issue `id` as workspace `ws` holds it.
    pub(crate) async fn target(&self, ws: &WorkspaceId, id: &IssueId) -> Result<Target> {
        let mut conn = self.pool().acquire().await?;
        let workspace = store::find::<Workspace>(&mut conn, ws)
            .await?
            .ok_or_else(|| missing(format!("workspace {ws}")))?;
        let item = item_for(&mut conn, ws, id)
            .await?
            .ok_or_else(|| missing(format!("issue {id} in workspace {ws}")))?;
        let issue = store::find::<Issue>(&mut conn, id)
            .await?
            .ok_or_else(|| missing(format!("issue {id}")))?;
        let repo = store::find::<Repo>(&mut conn, &issue.spec.repo)
            .await?
            .ok_or_else(|| missing(format!("repo {}", issue.spec.repo)))?;
        Ok(Target {
            ws: workspace,
            issue,
            item,
            repo,
        })
    }

    /// The stored issue head and item, after a write.
    pub(crate) async fn result(&self, ws: &WorkspaceId, id: &IssueId) -> Result<WriteResult> {
        let t = self.target(ws, id).await?;
        Ok(WriteResult {
            issue: t.issue.into(),
            item: t.item,
        })
    }

    /// Writes `patch` to issue `id` of `ws` (plan 05 §4) and returns the stored result.
    pub async fn edit(
        &self,
        ws: &WorkspaceId,
        id: &IssueId,
        patch: &IssuePatch,
        writer: Writer<'_>,
        actor: &UserId,
    ) -> Result<WriteResult> {
        let t = self.target(ws, id).await?;
        patch
            .validate(
                &t.ws.spec,
                Some((id, &t.own_ref(), &t.issue.spec.meta)),
                false,
            )
            .map_err(|e| ServerError::api(circular_types::Coded::code(&e), e.to_string()))?;
        self.write_patch(t, patch, writer, &by(Some(actor))).await?;
        self.result(ws, id).await
    }

    /// Writes a validated patch to one target and refetches what it touched.
    pub(crate) async fn write_patch(
        &self,
        t: Target,
        patch: &IssuePatch,
        writer: Writer<'_>,
        p: &Provenance,
    ) -> Result<()> {
        let (t, batch) = self.prepare(t, patch).await?;
        let results = self.github().mutate(writer, &batch).await?;
        self.settle(&t, patch, &batch, &results, p).await
    }

    /// Reads what the patch needs fresh from GitHub and builds its mutations. Body edits splice
    /// into GitHub's current body, and relative set edits apply to its current sets.
    pub(crate) async fn prepare(
        &self,
        mut t: Target,
        patch: &IssuePatch,
    ) -> Result<(Target, Vec<Mutation>)> {
        if patch.touches_body() || patch.blocked_by.is_some() || relative(patch) {
            let fresh = Provenance::new(FieldSource::Reconcile);
            self.refetch_issue(t.installation(), t.issue.id.as_str(), None, &fresh)
                .await?;
            t = self.target(&t.ws.id, &t.issue.id).await?;
        }
        let body = self.spliced_body(&t, patch).await?;
        self.check_blockers(&t, patch).await?;
        let batch = self.mutations(&t, patch, body).await?;
        Ok((t, batch))
    }

    /// Refetches whatever the patch touched, even if part of it failed, records a status
    /// intent, and turns any refused mutation into the error.
    pub(crate) async fn settle(
        &self,
        t: &Target,
        patch: &IssuePatch,
        batch: &[Mutation],
        results: &[Result<Option<String>, MutationError>],
        p: &Provenance,
    ) -> Result<()> {
        let labels: Vec<String> = batch.iter().map(label).collect();
        let failure = batch_error(results, &labels);
        let installation = t.installation();
        // GitHub backed a field with an issue field since the definition was read: read it
        // again, so the next write goes through the issue.
        if results.iter().any(|r| r.as_ref().is_err_and(MutationError::needs_issue_field)) {
            self.refetch_project(&t.ws.id, p).await?;
        }
        if patch.touches_issue() {
            self.refetch_issue(installation, t.issue.id.as_str(), None, p)
                .await?;
        }
        if let Some(parent) = &patch.parent {
            let parents = [t.issue.spec.parent.clone(), parent.clone()];
            for other in parents.into_iter().flatten() {
                self.refetch_issue(installation, other.as_str(), None, p)
                    .await?;
            }
        }
        let item_fields = IssuePatch {
            position: None,
            ..patch.clone()
        };
        if item_fields.touches_item() {
            self.refetch_item(&t.ws.id, t.item.id.as_str(), None, p)
                .await?;
        }
        if let Some(m) = &patch.position {
            // The key between the new neighbours now (D111), and an order pass later to correct
            // any drift; or the pass at once if GitHub refused the move.
            let moved = batch
                .iter()
                .zip(results)
                .any(|(m, r)| matches!(m, Mutation::MoveItem { .. }) && r.is_ok());
            let mut check = ORDER_CHECK;
            if moved {
                let after = match &m.after {
                    Some(a) => {
                        let mut conn = self.pool().acquire().await?;
                        item_for(&mut conn, &t.ws.id, a).await?.map(|o| o.id)
                    }
                    None => None,
                };
                self.store_move(&t.ws.id, &t.item.id, after.as_ref(), p).await?;
            } else {
                check = std::time::Duration::ZERO;
            }
            let order = store::Target::new(
                store::Kind::Order,
                t.ws.spec.project.id.as_str(),
                installation,
                p.clone(),
            )
            .with_workspace(&t.ws.id);
            store::enqueue(&mut *self.pool().acquire().await?, &order, check).await?;
        }
        if let Some(Some(option)) = &patch.status
            && failure.is_none()
        {
            self.record_intent(t.item.id.as_str(), option, false).await?;
        }
        failure.map_or(Ok(()), Err)
    }

    /// The new body, if the patch rewrites it: the patch's prose (or GitHub's, unchanged)
    /// joined with the new metadata (or GitHub's, unchanged). Refuses a stale base (D89).
    async fn spliced_body(&self, t: &Target, patch: &IssuePatch) -> Result<Option<String>> {
        if !patch.touches_body() {
            return Ok(None);
        }
        let fresh = &t.issue.spec;
        if let Some(b) = &patch.body
            && b.base != fresh.prose
        {
            return Err(ServerError::Api {
                code: Code::EditConflict,
                message: "the description changed on GitHub since this edit started".into(),
                details: json!({"prose": fresh.prose, "version": t.issue.version}),
            });
        }
        let prose = patch.body.as_ref().map_or(&fresh.prose, |b| &b.prose);
        let mut meta = fresh.meta.clone();
        if patch.reset_meta {
            meta = MetaState::Absent;
        }
        if let Some(preds) = &patch.predecessors {
            if meta.meta().is_none() {
                return Err(invalid(
                    "the metadata block is invalid; reset it in the same edit to change predecessors",
                ));
            }
            let mut current = Vec::with_capacity(preds.len());
            for pred in preds {
                current.push(Predecessor {
                    issue: self.current_ref(&pred.issue).await?,
                    ..pred.clone()
                });
            }
            meta = if current.is_empty() {
                MetaState::Absent
            } else {
                MetaState::Valid(Meta {
                    predecessors: current,
                })
            };
        }
        meta.join(prose)
            .map(Some)
            .map_err(|e| ServerError::api(circular_types::Coded::code(&e), e.to_string()))
    }

    /// `r` under its repo's current name, if Circular knows the issue (D60).
    async fn current_ref(&self, r: &IssueRef) -> Result<IssueRef> {
        let mut conn = self.pool().acquire().await?;
        let Some(id) = super::resolve(&mut conn, r).await? else {
            return Ok(r.clone());
        };
        let Some(issue) = store::find::<Issue>(&mut conn, &id).await? else {
            return Ok(r.clone());
        };
        let Some(repo) = store::find::<Repo>(&mut conn, &issue.spec.repo).await? else {
            return Ok(r.clone());
        };
        Ok(IssueRef {
            owner: repo.spec.owner,
            repo: repo.spec.name,
            number: issue.spec.number,
        })
    }

    /// Refuses blockers that would close a cycle of native dependencies (D49).
    async fn check_blockers(&self, t: &Target, patch: &IssuePatch) -> Result<()> {
        let Some(edit) = &patch.blocked_by else {
            return Ok(());
        };
        let own = &t.issue.id;
        let mut conn = self.pool().acquire().await?;
        let mut seen = BTreeSet::new();
        let mut queue: VecDeque<IssueId> = edit.added().iter().cloned().collect();
        while let Some(next) = queue.pop_front() {
            if next == *own {
                return Err(invalid("that dependency would make the issue block itself"));
            }
            if !seen.insert(next.clone()) {
                continue;
            }
            if let Some(i) = store::find::<Issue>(&mut conn, &next).await? {
                queue.extend(i.spec.blocked_by);
            }
        }
        Ok(())
    }

    /// The mutations that write `patch` to `t`.
    async fn mutations(
        &self,
        t: &Target,
        patch: &IssuePatch,
        body: Option<String>,
    ) -> Result<Vec<Mutation>> {
        let id = t.issue.id.as_str().to_owned();
        let fresh = &t.issue.spec;
        let ids = |v: Vec<String>| Some(v);
        let mut out = Vec::new();
        let update = Mutation::UpdateIssue {
            id: id.clone(),
            title: patch.title.clone(),
            body,
            assignees: patch.assignees.as_ref().and_then(|e| {
                ids(e
                    .applied(&fresh.assignees)
                    .iter()
                    .map(|u| u.as_str().to_owned())
                    .collect())
            }),
            labels: patch.labels.as_ref().and_then(|e| {
                ids(e
                    .applied(&fresh.labels)
                    .iter()
                    .map(|l| l.as_str().to_owned())
                    .collect())
            }),
            milestone: patch
                .milestone
                .as_ref()
                .map(|m| m.as_ref().map(|m| m.as_str().to_owned())),
        };
        if let Mutation::UpdateIssue {
            title,
            body,
            assignees,
            labels,
            milestone,
            ..
        } = &update
            && (title.is_some()
                || body.is_some()
                || assignees.is_some()
                || labels.is_some()
                || milestone.is_some())
        {
            out.push(update);
        }
        match patch.state {
            Some(StateChange::Closed { reason }) => out.push(Mutation::CloseIssue {
                id: id.clone(),
                reason: close_reason(reason),
            }),
            Some(StateChange::Open) => out.push(Mutation::ReopenIssue { id: id.clone() }),
            None => {}
        }
        match &patch.parent {
            Some(Some(parent)) => out.push(Mutation::AddSubIssue {
                parent: parent.as_str().to_owned(),
                child: id.clone(),
            }),
            Some(None) => {
                if let Some(old) = &fresh.parent {
                    out.push(Mutation::RemoveSubIssue {
                        parent: old.as_str().to_owned(),
                        child: id.clone(),
                    });
                }
            }
            None => {}
        }
        if let Some(edit) = &patch.blocked_by {
            let want = edit.applied(&fresh.blocked_by);
            for b in want.iter().filter(|b| !fresh.blocked_by.contains(b)) {
                out.push(Mutation::AddBlockedBy {
                    issue: id.clone(),
                    blocker: b.as_str().to_owned(),
                });
            }
            for b in fresh.blocked_by.iter().filter(|b| !want.contains(b)) {
                out.push(Mutation::RemoveBlockedBy {
                    issue: id.clone(),
                    blocker: b.as_str().to_owned(),
                });
            }
        }
        out.extend(item_mutations(&t.ws.spec, t.item.id.as_str(), &id, patch)?);
        if let Some(m) = &patch.position {
            let after = match &m.after {
                Some(a) => {
                    let mut conn = self.pool().acquire().await?;
                    let item = item_for(&mut conn, &t.ws.id, a).await?.ok_or_else(|| {
                        invalid(format!("issue {a} isn't on this workspace's board"))
                    })?;
                    Some(item.id.as_str().to_owned())
                }
                None => None,
            };
            out.push(Mutation::MoveItem {
                project: t.ws.spec.project.id.as_str().to_owned(),
                item: t.item.id.as_str().to_owned(),
                after,
            });
        }
        Ok(out)
    }

    /// Records that Circular wrote `option` to `item`'s status, for reassertion (D43). `used`
    /// marks a reassertion's own write, which never triggers another.
    pub(crate) async fn record_intent(&self, item: &str, option: &OptionId, used: bool) -> Result<()> {
        sqlx::query(
            "INSERT INTO status_intents (item, option, written_at, used) VALUES ($1, $2, now(), $3)
             ON CONFLICT (item) DO UPDATE SET option = $2, written_at = now(), used = $3",
        )
        .bind(item)
        .bind(option.as_str())
        .bind(used)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    /// Creates an issue in `ws` (plan 05 §5): with the user's token, then added to the Project
    /// with the installation token, then the patch's item fields.
    pub async fn create(
        &self,
        ws: &WorkspaceId,
        c: &CreateIssue,
        writer: Writer<'_>,
        actor: &UserId,
    ) -> Result<WriteResult> {
        let workspace = {
            let mut conn = self.pool().acquire().await?;
            store::find::<Workspace>(&mut conn, ws)
                .await?
                .ok_or_else(|| missing(format!("workspace {ws}")))?
        };
        if c.title.trim().is_empty() {
            return Err(invalid("a title can't be blank"));
        }
        if c.patch.title.is_some() || c.patch.body.is_some() {
            return Err(invalid("put the title and description in the request, not the patch"));
        }
        if !c.patch.is_empty() {
            c.patch
                .validate(&workspace.spec, None, false)
                .map_err(|e| ServerError::api(circular_types::Coded::code(&e), e.to_string()))?;
        }
        let repo = self.known_repo(&c.repo).await?;
        if repo.spec.archived {
            return Err(invalid(format!("{} is archived", repo.spec.name)));
        }
        let p = by(Some(actor));
        let mut meta = MetaState::Absent;
        if let Some(preds) = c.patch.predecessors.as_ref().filter(|v| !v.is_empty()) {
            meta = MetaState::Valid(Meta {
                predecessors: preds.clone(),
            });
        }
        let body = meta
            .join(&c.prose)
            .map_err(|e| ServerError::api(circular_types::Coded::code(&e), e.to_string()))?;
        let create = Mutation::CreateIssue {
            repo: c.repo.as_str().to_owned(),
            title: c.title.trim().to_owned(),
            body,
            assignees: c
                .patch
                .assignees
                .as_ref()
                .map(|e| e.added().iter().map(|u| u.as_str().to_owned()).collect())
                .unwrap_or_default(),
            labels: c
                .patch
                .labels
                .as_ref()
                .map(|e| e.added().iter().map(|l| l.as_str().to_owned()).collect())
                .unwrap_or_default(),
            milestone: c
                .patch
                .milestone
                .clone()
                .flatten()
                .map(|m| m.as_str().to_owned()),
            parent: c
                .patch
                .parent
                .clone()
                .flatten()
                .map(|p| p.as_str().to_owned()),
        };
        let labels = [label(&create)];
        let results = self.github().mutate(writer, &[create]).await?;
        if let Some(e) = batch_error(&results, &labels) {
            return Err(e);
        }
        let Some(Ok(Some(issue))) = results.into_iter().next() else {
            return Err(ServerError::api(
                Code::GithubUnexpected,
                "GitHub created the issue but didn't return its id",
            ));
        };
        let installation = workspace.spec.installation_id;
        self.refetch_issue(installation, &issue, None, &p).await?;
        if let Some(parent) = c.patch.parent.clone().flatten() {
            self.refetch_issue(installation, parent.as_str(), None, &p)
                .await?;
        }
        let issue_id = IssueId::from(issue.clone());
        self.add_to_project(&workspace, &issue_id, &p).await?;

        // Item fields go in as the user, with a default status and the top of the board.
        let mut rest = IssuePatch {
            status: c.patch.status.clone(),
            priority: c.patch.priority,
            estimate: c.patch.estimate,
            start: c.patch.start,
            target: c.patch.target,
            cycle: c.patch.cycle.clone(),
            position: c.patch.position.clone(),
            blocked_by: c.patch.blocked_by.clone(),
            ..IssuePatch::default()
        };
        if rest.status.is_none() && workspace.spec.mapping.status.is_some() {
            rest.status = workspace
                .spec
                .statuses
                .iter()
                .find(|s| s.category == StatusCategory::Unstarted)
                .map(|s| Some(s.id.clone()));
        }
        if rest.position.is_none() {
            rest.position = Some(circular_types::Move { after: None });
        }
        let t = self.target(ws, &issue_id).await?;
        self.write_patch(t, &rest, writer, &p).await?;
        self.result(ws, &issue_id).await
    }

    /// A repo Circular mirrors; issues can only be created in those.
    async fn known_repo(&self, id: &RepoId) -> Result<Object<Repo>> {
        let mut conn = self.pool().acquire().await?;
        store::find::<Repo>(&mut conn, id)
            .await?
            .ok_or_else(|| invalid(format!("repo {id} isn't known to Circular")))
    }

    /// Adds `issue` to the workspace's Project with the installation token (D41) and stores the
    /// new item. Returns the item's id.
    pub(crate) async fn add_to_project(
        &self,
        ws: &Object<Workspace>,
        issue: &IssueId,
        p: &Provenance,
    ) -> Result<String> {
        let add = Mutation::AddItem {
            project: ws.spec.project.id.as_str().to_owned(),
            content: issue.as_str().to_owned(),
        };
        let labels = [label(&add)];
        let results = self
            .github()
            .mutate(Writer::Installation(ws.spec.installation_id), &[add])
            .await?;
        if let Some(e) = batch_error(&results, &labels) {
            return Err(e);
        }
        let Some(Ok(Some(item))) = results.into_iter().next() else {
            return Err(ServerError::api(
                Code::GithubUnexpected,
                "GitHub added the item but didn't return its id",
            ));
        };
        self.refetch_item(&ws.id, &item, None, p).await?;
        Ok(item)
    }

    /// Adds a comment to `issue` as the user.
    pub async fn add_comment(
        &self,
        ws: &WorkspaceId,
        subject: &CommentSubject,
        body: &str,
        writer: Writer<'_>,
        actor: &UserId,
    ) -> Result<Object<Comment>> {
        let installation = self.subject_installation(ws, subject).await?;
        if body.trim().is_empty() {
            return Err(invalid("a comment can't be blank"));
        }
        let m = Mutation::AddComment {
            subject: subject.as_str().to_owned(),
            body: body.to_owned(),
        };
        let labels = [label(&m)];
        let results = self.github().mutate(writer, &[m]).await?;
        if let Some(e) = batch_error(&results, &labels) {
            return Err(e);
        }
        let Some(Ok(Some(id))) = results.into_iter().next() else {
            return Err(ServerError::api(
                Code::GithubUnexpected,
                "GitHub added the comment but didn't return its id",
            ));
        };
        let p = by(Some(actor));
        self.refetch_comment(installation, &id, &p).await?;
        self.refetch_subject(installation, subject, &p).await?;
        self.stored_comment(&CommentId::from(id)).await
    }

    /// Edits or deletes (`body` is `None`) a comment on `subject` as the user.
    pub async fn change_comment(
        &self,
        ws: &WorkspaceId,
        subject: &CommentSubject,
        comment: &CommentId,
        body: Option<&str>,
        writer: Writer<'_>,
        actor: &UserId,
    ) -> Result<Option<Object<Comment>>> {
        let installation = self.subject_installation(ws, subject).await?;
        let stored = self.stored_comment(comment).await?;
        if stored.spec.subject != *subject {
            return Err(missing(format!("comment {comment} on {subject}")));
        }
        let m = match body {
            Some(b) if b.trim().is_empty() => return Err(invalid("a comment can't be blank")),
            Some(b) => Mutation::UpdateComment {
                id: comment.as_str().to_owned(),
                body: b.to_owned(),
            },
            None => Mutation::DeleteComment {
                id: comment.as_str().to_owned(),
            },
        };
        let labels = [label(&m)];
        let results = self.github().mutate(writer, &[m]).await?;
        if let Some(e) = batch_error(&results, &labels) {
            return Err(e);
        }
        let p = by(Some(actor));
        if body.is_some() {
            self.refetch_comment(installation, comment.as_str(), &p)
                .await?;
            return self.stored_comment(comment).await.map(Some);
        }
        self.refetch_comments(installation, subject.as_str(), &p)
            .await?;
        self.refetch_subject(installation, subject, &p).await?;
        Ok(None)
    }

    /// The installation that reads `subject` for `ws`. A pull request must be in the
    /// workspace's replica (plan 16 §6.3).
    async fn subject_installation(&self, ws: &WorkspaceId, subject: &CommentSubject) -> Result<u64> {
        match subject {
            CommentSubject::Issue(issue) => Ok(self.target(ws, issue).await?.installation()),
            CommentSubject::Pull(pull) => {
                let mut conn = self.pool().acquire().await?;
                if !crate::replica::has_pull(&mut conn, ws, pull.as_str()).await? {
                    return Err(missing(format!("pull request {pull} in workspace {ws}")));
                }
                let workspace = store::find::<Workspace>(&mut conn, ws)
                    .await?
                    .ok_or_else(|| missing(format!("workspace {ws}")))?;
                Ok(workspace.spec.installation_id)
            }
        }
    }

    /// Refetches the issue or pull request a comment is on, for its count.
    pub(super) async fn refetch_subject(&self, installation: u64, subject: &CommentSubject, p: &Provenance) -> Result<()> {
        match subject {
            CommentSubject::Issue(i) => self.refetch_issue(installation, i.as_str(), None, p).await,
            CommentSubject::Pull(pr) => self.refetch_pull(installation, pr.as_str(), p).await,
        }
    }

    async fn stored_comment(&self, id: &CommentId) -> Result<Object<Comment>> {
        let mut conn = self.pool().acquire().await?;
        store::find::<Comment>(&mut conn, id)
            .await?
            .ok_or_else(|| missing(format!("comment {id}")))
    }
}

/// The mutation that sets `value` on Project field `field` of `item`, or clears it with `None`.
/// GitHub refuses Project writes to a field an issue field backs, so those go to `issue`.
pub(crate) fn field_mutation(
    ws: &Workspace,
    item: &str,
    issue: &str,
    field: &circular_types::FieldId,
    value: Option<FieldInput>,
) -> Mutation {
    if let Some(backing) = ws.issue_fields.get(field) {
        let value = value.map(|v| match v {
            FieldInput::SingleSelect(o) => FieldInput::SingleSelect(
                backing
                    .options
                    .get(&circular_types::OptionId::from(o.clone()))
                    .cloned()
                    .unwrap_or(o),
            ),
            other => other,
        });
        return Mutation::SetIssueField {
            issue: issue.to_owned(),
            field: backing.id.clone(),
            value,
        };
    }
    let project = ws.project.id.as_str().to_owned();
    let (item, field) = (item.to_owned(), field.as_str().to_owned());
    match value {
        Some(value) => Mutation::SetField { project, item, field, value },
        None => Mutation::ClearField { project, item, field },
    }
}

/// The Project-field mutations for `patch` on `item`, whose issue is `issue`. Position is
/// handled by the caller.
pub(crate) fn item_mutations(
    ws: &Workspace,
    item: &str,
    issue: &str,
    patch: &IssuePatch,
) -> Result<Vec<Mutation>> {
    let m = &ws.mapping;
    let mut out = Vec::new();
    let mut field = |fid: Option<&circular_types::FieldId>, value: Option<FieldInput>| {
        let Some(fid) = fid else {
            return Err(invalid("that field isn't mapped in this workspace"));
        };
        out.push(field_mutation(ws, item, issue, fid, value));
        Ok(())
    };
    let date = |d: chrono::NaiveDate| FieldInput::Date(d.format("%Y-%m-%d").to_string());
    if let Some(s) = &patch.status {
        field(
            m.status.as_ref(),
            s.as_ref().map(|o| FieldInput::SingleSelect(o.as_str().to_owned())),
        )?;
    }
    if let Some(pr) = patch.priority {
        let pf = m.priority.as_ref();
        let value = match pr {
            Some(level) => Some(FieldInput::SingleSelect(
                pf.and_then(|f| f.options.get(&level))
                    .ok_or_else(|| invalid(format!("priority {level:?} isn't mapped")))?
                    .as_str()
                    .to_owned(),
            )),
            None => None,
        };
        field(pf.map(|f| &f.field), value)?;
    }
    if let Some(e) = patch.estimate {
        field(m.estimate.as_ref(), e.map(FieldInput::Number))?;
    }
    if let Some(d) = patch.start {
        field(m.start.as_ref(), d.map(date))?;
    }
    if let Some(d) = patch.target {
        field(m.target.as_ref(), d.map(date))?;
    }
    if let Some(c) = &patch.cycle {
        field(
            m.cycle.as_ref(),
            c.as_ref().map(|i| FieldInput::Iteration(i.as_str().to_owned())),
        )?;
    }
    Ok(out)
}

/// Whether a set edit in `patch` adds or removes members, so it needs GitHub's current set.
fn relative(patch: &IssuePatch) -> bool {
    let change = |e: Option<bool>| e == Some(true);
    change(patch.assignees.as_ref().map(SetEdit::is_change))
        || change(patch.labels.as_ref().map(SetEdit::is_change))
        || change(patch.blocked_by.as_ref().map(SetEdit::is_change))
}
