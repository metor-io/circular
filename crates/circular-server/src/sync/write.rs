//! The writers (plan 02 §5.3): each refetches one thing from GitHub and writes what changed in
//! one transaction, then queues the follow-ups it implies.

use std::collections::BTreeSet;
use std::time::Duration;

use circular_github::Query;
use circular_github::queries::{
    ById, ByRef, CommentQuery, Connection, GhComment, GhIssue, GhItem, IssueAssigneesPage,
    IssueBlockedByPage, IssueByRefQuery, IssueCommentsQuery, IssueLabelsPage, IssuePage,
    IssueQuery, IssueSubIssuesPage, NodeData, ProjectDefinitionQuery, ProjectItemIdsQuery,
    ProjectItemQuery, RepoQuery,
};
use circular_types::pull::CommentSubject;
use circular_types::{
    PullId, PullRequest, Comment, CommentId, Issue, IssueId, IssueRef, MetaState, Object, ProjectItem, ProjectItemId,
    Provenance, Repo, RepoId, Workspace, WorkspaceId, position,
};
use serde::de::DeserializeOwned;
use sqlx::PgConnection;

use super::store::{self, Kind, Put, Target};
use super::{SyncEngine, map};
use crate::db::{LockMode, Tx, with_retry};
use crate::error::{Result, ServerError};

/// Follow-ups wait no longer than this; they come from a refetch, not a burst.
const NOW: Duration = Duration::ZERO;

impl SyncEngine {
    /// Refetches `t` and writes the result.
    pub(super) async fn refetch(&self, t: &Target) -> Result<()> {
        let id = t.node_id.as_str();
        let p = &t.provenance;
        match t.kind {
            Kind::Issue => {
                self.refetch_issue(t.installation, id, t.previous.as_deref(), p)
                    .await
            }
            Kind::Ref => self.refetch_ref(t.installation, id, p).await,
            Kind::Item => {
                let ws = t.workspace.as_ref().ok_or_else(|| missing_workspace(t))?;
                self.refetch_item(ws, id, None, p).await.map(drop)
            }
            Kind::Comment => self.refetch_comment(t.installation, id, p).await,
            Kind::Comments => self.refetch_comments(t.installation, id, p).await,
            Kind::Project => {
                let ws = t.workspace.as_ref().ok_or_else(|| missing_workspace(t))?;
                self.refetch_project(ws, p).await
            }
            Kind::Repo => self.refetch_repo(t.installation, id, p).await,
            Kind::Order => {
                let ws = t.workspace.as_ref().ok_or_else(|| missing_workspace(t))?;
                self.refetch_order(ws, p).await
            }
            Kind::Team => self.refetch_team(t.installation, id, p).await,
            Kind::Revoked => self.revoke(id, p).await,
            Kind::Docs => self.refetch_docs(t.installation, id, p).await,
            Kind::Pull => self.refetch_pull(t.installation, id, p).await,
            Kind::PullBody => {
                self.refresh_pull_body(t.installation, &circular_types::PullId::from(id.to_owned()))
                    .await
            }
            Kind::PullThreads => self.refetch_pull_threads(t.installation, id, p).await,
            Kind::MergeQueue => self.refetch_merge_queue(t.installation, id, p).await,
            Kind::PullList => self.refetch_pull_list(t.installation, id, p).await,
            Kind::PullRevision => {
                self.refetch_revision(t.installation, id, t.previous.as_deref(), p)
                    .await
            }
            Kind::PullViewer => self.refetch_viewer(id, t.previous.as_deref(), p).await,
        }
    }

    // --- Issues ------------------------------------------------------------------------------

    pub(super) async fn refetch_issue(
        &self,
        installation: u64,
        id: &str,
        previous: Option<&str>,
        p: &Provenance,
    ) -> Result<()> {
        let gh = fetch_node::<IssueQuery, GhIssue>(self, installation, id, "Issue").await?;
        match gh {
            Some(gh) => self.store_issue(installation, gh, previous, p).await,
            None => self.issue_gone(&IssueId::from(id.to_owned()), p).await,
        }
    }

    async fn refetch_ref(&self, installation: u64, r: &str, p: &Provenance) -> Result<()> {
        let Ok(r) = IssueRef::parse(r) else {
            return Ok(());
        };
        if super::resolve(&mut *self.pool().acquire().await?, &r)
            .await?
            .is_some()
        {
            return Ok(());
        }
        let vars = ByRef {
            owner: r.owner.clone(),
            name: r.repo.clone(),
            number: r.number,
        };
        let data = self
            .github()
            .graphql::<IssueByRefQuery>(installation, &vars)
            .await?;
        match data.repository.and_then(|s| s.issue) {
            Some(gh) => self.store_issue(installation, gh, None, p).await,
            None => {
                tracing::debug!(%r, "predecessor names no issue GitHub has");
                Ok(())
            }
        }
    }

    /// Writes an issue and what it references, then queues its comments, items and
    /// predecessors when they need a refetch.
    pub(super) async fn store_issue(
        &self,
        installation: u64,
        mut gh: GhIssue,
        previous: Option<&str>,
        p: &Provenance,
    ) -> Result<()> {
        self.complete_connections(installation, &mut gh).await?;
        let id = IssueId::from(gh.id.clone());
        let previous = previous.map(|s| IssueId::from(s.to_owned()));
        let (put, stored) = with_retry(self.pool(), |mut tx| {
            let gh = &gh;
            let id = id.clone();
            let previous = previous.clone();
            async move {
                let r = write_issue(&mut tx, gh, id, previous.as_ref(), p).await?;
                tx.commit().await?;
                Ok(r)
            }
        })
        .await?;
        let issue = map::issue(&gh, Vec::new());
        if put != Put::Unchanged {
            let stored_issue = {
                let mut conn = self.pool().acquire().await?;
                store::find::<Issue>(&mut conn, &id).await?
            };
            if let Some(new) = stored_issue {
                self.after_issue(&id, stored.as_ref(), &new.spec).await?;
            }
        }

        // Follow-ups.
        let mut conn = self.pool().acquire().await?;
        let stored_count = stored.as_ref().map(|s| s.comment_count);
        let count_changed = stored_count != Some(issue.comment_count);
        let any_comments = issue.comment_count > 0 || stored_count.is_some_and(|c| c > 0);
        if (put == Put::Created || previous.is_some() || count_changed) && any_comments {
            let t = Target::new(Kind::Comments, id.as_str(), installation, p.clone());
            store::enqueue(&mut conn, &t, NOW).await?;
        }
        for item in gh.project_items.items() {
            let Some(ws) = store::workspace_for_project(&mut conn, &item.project.id).await? else {
                continue;
            };
            let stored =
                store::find::<ProjectItem>(&mut conn, &ProjectItemId::from(item.id.clone()))
                    .await?;
            if stored.is_none_or(|s| s.spec.issue != id) {
                let t = Target::new(Kind::Item, &item.id, ws.spec.installation_id, p.clone())
                    .with_workspace(&ws.id);
                store::enqueue(&mut conn, &t, NOW).await?;
            }
        }
        if let MetaState::Valid(meta) = &issue.meta {
            for pred in &meta.predecessors {
                if super::resolve(&mut conn, &pred.issue).await?.is_none() {
                    let t = Target::new(Kind::Ref, pred.issue.to_string(), installation, p.clone());
                    store::enqueue(&mut conn, &t, NOW).await?;
                }
            }
        }
        // Pull requests that close it, the "Development" links included: one not stored yet
        // joins the replica as a linked pull request (plan 16 §4.1).
        for pr in gh.closed_by_pull_requests_references.iter().flat_map(Connection::items) {
            let stored = store::find::<PullRequest>(&mut conn, &PullId::from(pr.id.clone())).await?;
            if stored.is_none() {
                let t = Target::new(Kind::Pull, pr.id.as_str(), installation, p.clone());
                store::enqueue(&mut conn, &t, NOW).await?;
            }
        }
        Ok(())
    }

    /// Fetches the rest of any connection longer than its first page (gap-fill 9).
    async fn complete_connections(&self, installation: u64, gh: &mut GhIssue) -> Result<()> {
        if !gh.assignees.is_complete() {
            gh.assignees = self
                .all_pages::<IssueAssigneesPage, _>(installation, &gh.id)
                .await?;
        }
        if gh.labels.as_ref().is_some_and(|l| !l.is_complete()) {
            gh.labels = Some(
                self.all_pages::<IssueLabelsPage, _>(installation, &gh.id)
                    .await?,
            );
        }
        if !gh.sub_issues.is_complete() {
            gh.sub_issues = self
                .all_pages::<IssueSubIssuesPage, _>(installation, &gh.id)
                .await?;
        }
        if !gh.blocked_by.is_complete() {
            gh.blocked_by = self
                .all_pages::<IssueBlockedByPage, _>(installation, &gh.id)
                .await?;
        }
        Ok(())
    }

    async fn all_pages<Q, T>(&self, installation: u64, id: &str) -> Result<Connection<T>>
    where
        Q: Query<Vars = ById, Data = NodeData<IssuePage<T>>>,
        T: DeserializeOwned,
    {
        let mut nodes = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let data = self
                .github()
                .graphql::<Q>(installation, &ById::page(id, after.as_deref()))
                .await?;
            let Some(page) = data.into_node("Issue")? else {
                break;
            };
            after = page.page.next().map(str::to_owned);
            nodes.extend(page.page.nodes);
            if after.is_none() {
                break;
            }
        }
        Ok(Connection {
            total_count: u32::try_from(nodes.len()).ok(),
            page_info: None,
            nodes,
        })
    }

    /// Deletes an issue GitHub no longer has, with its items and comments.
    pub(super) async fn issue_gone(&self, id: &IssueId, p: &Provenance) -> Result<()> {
        with_retry(self.pool(), |mut tx| async move {
            delete_issue(&mut tx, id, p).await?;
            tx.commit().await
        })
        .await
    }

    // --- Comments ----------------------------------------------------------------------------

    pub(super) async fn refetch_comment(&self, installation: u64, id: &str, p: &Provenance) -> Result<()> {
        let gh =
            fetch_node::<CommentQuery, GhComment>(self, installation, id, "IssueComment").await?;
        let comment_id = CommentId::from(id.to_owned());
        with_retry(self.pool(), |mut tx| {
            let gh = gh.clone();
            let comment_id = comment_id.clone();
            async move {
                let subject = match gh {
                    Some(gh) => {
                        // Comments of issues and pull requests outside every workspace aren't
                        // mirrored.
                        let subject = map::comment(&gh).1.subject;
                        if subject_stored(tx.conn(), &subject).await? {
                            write_comment(&mut tx, &gh, p).await?;
                        }
                        Some(subject)
                    }
                    None => {
                        let held = store::find::<Comment>(tx.conn(), &comment_id).await?;
                        store::remove::<Comment>(&mut tx, &comment_id, p).await?;
                        held.map(|c| c.spec.subject)
                    }
                };
                if let Some(CommentSubject::Pull(pull)) = subject {
                    super::pulls::update_said(&mut tx, &pull, p).await?;
                }
                tx.commit().await
            }
        })
        .await
    }

    /// Mirrors every comment on an issue or pull request's conversation and deletes stored ones
    /// GitHub no longer has (D163).
    pub(super) async fn refetch_comments(
        &self,
        installation: u64,
        issue: &str,
        p: &Provenance,
    ) -> Result<()> {
        let subject = {
            let mut conn = self.pool().acquire().await?;
            let pull = CommentSubject::Pull(PullId::from(issue.to_owned()));
            if subject_stored(&mut conn, &pull).await? {
                pull
            } else {
                CommentSubject::Issue(IssueId::from(issue.to_owned()))
            }
        };
        if !subject_stored(&mut *self.pool().acquire().await?, &subject).await? {
            return Ok(());
        }
        let mut all = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let vars = ById::page(issue, after.as_deref());
            let data = self
                .github()
                .graphql::<IssueCommentsQuery>(installation, &vars)
                .await?;
            let Some(page) = data.into_node_of(&["Issue", "PullRequest"])? else {
                // The subject is gone; its own refetch deletes it.
                return Ok(());
            };
            after = page.comments.next().map(str::to_owned);
            all.extend(page.comments.nodes.into_iter().flatten());
            if after.is_none() {
                break;
            }
        }
        with_retry(self.pool(), |mut tx| {
            let all = &all;
            let subject = subject.clone();
            async move {
                let keep: BTreeSet<&str> = all.iter().map(|c| c.id.as_str()).collect();
                for c in all {
                    write_comment(&mut tx, c, p).await?;
                }
                for stale in comments_of(tx.conn(), subject.as_str()).await? {
                    if !keep.contains(stale.as_str()) {
                        store::remove::<Comment>(&mut tx, &stale, p).await?;
                    }
                }
                if let CommentSubject::Pull(pull) = &subject {
                    super::pulls::update_said(&mut tx, pull, p).await?;
                }
                tx.commit().await
            }
        })
        .await
    }

    // --- Items, the Project and order ---------------------------------------------------------

    /// Refetches an item. `position` overrides where a new item goes, for the sweep's first
    /// ordering. Returns the issue the item holds, if it is stored.
    pub(super) async fn refetch_item(
        &self,
        ws: &WorkspaceId,
        id: &str,
        position: Option<String>,
        p: &Provenance,
    ) -> Result<Option<IssueId>> {
        let Some(workspace) =
            store::find::<Workspace>(&mut *self.pool().acquire().await?, ws).await?
        else {
            return Ok(None);
        };
        let gh = fetch_node::<ProjectItemQuery, GhItem>(
            self,
            workspace.spec.installation_id,
            id,
            "ProjectV2Item",
        )
        .await?;
        self.store_item(&workspace, id, gh.as_ref(), position, p)
            .await
    }

    /// Writes one item as `gh` has it, or deletes it when `gh` is `None` or holds no issue.
    pub(super) async fn store_item(
        &self,
        ws: &Object<Workspace>,
        id: &str,
        gh: Option<&GhItem>,
        position: Option<String>,
        p: &Provenance,
    ) -> Result<Option<IssueId>> {
        let item_id = ProjectItemId::from(id.to_owned());
        let issue = gh
            .filter(|g| g.project.id == ws.spec.project.id.as_str())
            .and_then(|g| Some((g, IssueId::from(g.issue()?.to_owned()))));
        let Some((gh, issue)) = issue else {
            if gh.is_some_and(|g| g.issue().is_none()) {
                tracing::debug!(item = id, "item holds a pull request or draft; skipped");
            }
            with_retry(self.pool(), |mut tx| {
                let item_id = item_id.clone();
                async move {
                    store::remove::<ProjectItem>(&mut tx, &item_id, p).await?;
                    store::record_item_updated(tx.conn(), &ws.id, id, None).await?;
                    tx.commit().await
                }
            })
            .await?;
            return Ok(None);
        };
        let (created, old, spec) = with_retry(self.pool(), |mut tx| {
            let issue = issue.clone();
            let item_id = item_id.clone();
            let position = position.clone();
            async move {
                let stored =
                    store::lock::<ProjectItem>(&mut tx, &item_id, LockMode::NoKeyUpdate).await?;
                // An item for the same issue under another id is stale: GitHub allows one.
                for other in items_of_issue(tx.conn(), &ws.id, &issue).await? {
                    if other != item_id {
                        store::remove::<ProjectItem>(&mut tx, &other, p).await?;
                    }
                }
                let position = match (&stored, position) {
                    (Some(s), _) => s.spec.position.clone(),
                    (None, Some(pos)) => pos,
                    (None, None) => {
                        position::between(last_position(tx.conn(), &ws.id).await?.as_deref(), None)
                    }
                };
                let spec = map::item(gh, issue.clone(), (&ws.id, &ws.spec), position);
                let (put, old) = store::put(&mut tx, item_id.clone(), &spec, p).await?;
                store::record_item_updated(tx.conn(), &ws.id, id, Some(gh.updated_at)).await?;
                tx.commit().await?;
                Ok((put == Put::Created, old, spec))
            }
        })
        .await?;
        self.after_item(ws, &item_id, old.as_ref(), &spec, p).await?;
        let mut conn = self.pool().acquire().await?;
        if created || store::find::<Issue>(&mut conn, &issue).await?.is_none() {
            let t = Target::new(
                Kind::Issue,
                issue.as_str(),
                ws.spec.installation_id,
                p.clone(),
            );
            store::enqueue(&mut conn, &t, NOW).await?;
        }
        Ok(Some(issue))
    }

    /// Refreshes a workspace's Project definition.
    pub(super) async fn refetch_project(&self, ws: &WorkspaceId, p: &Provenance) -> Result<()> {
        let Some(stored) = store::find::<Workspace>(&mut *self.pool().acquire().await?, ws).await?
        else {
            return Ok(());
        };
        let project = stored.spec.project.id.as_str();
        let gh = fetch_node::<ProjectDefinitionQuery, _>(
            self,
            stored.spec.installation_id,
            project,
            "ProjectV2",
        )
        .await?;
        let Some(gh) = gh else {
            tracing::warn!(workspace = %ws, project, "workspace's Project is gone or unreachable");
            return Ok(());
        };
        with_retry(self.pool(), |mut tx| {
            let gh = &gh;
            async move {
                if let Some(old) =
                    store::lock::<Workspace>(&mut tx, ws, LockMode::NoKeyUpdate).await?
                {
                    let new = map::definition(gh, &old.spec);
                    if new != old.spec {
                        tx.update(&old, &new, p).await?;
                    }
                }
                tx.commit().await
            }
        })
        .await
    }

    /// Reads a Project's item order from GitHub and rekeys the stored items to match, rewriting
    /// as few keys as it can (plan 02 §5.4).
    pub(super) async fn refetch_order(&self, ws: &WorkspaceId, p: &Provenance) -> Result<()> {
        let Some(workspace) =
            store::find::<Workspace>(&mut *self.pool().acquire().await?, ws).await?
        else {
            return Ok(());
        };
        let order = self.item_order(&workspace).await?;
        let ids: Vec<String> = order.into_iter().map(|s| s.id).collect();
        self.apply_order(ws, &ids, p).await
    }

    /// The Project's issue items in board order.
    pub(super) async fn item_order(
        &self,
        ws: &Object<Workspace>,
    ) -> Result<Vec<circular_github::queries::GhItemStub>> {
        let mut out = Vec::new();
        let mut after: Option<String> = None;
        let project = ws.spec.project.id.as_str();
        loop {
            let vars = ById::page(project, after.as_deref());
            let data = self
                .github()
                .graphql::<ProjectItemIdsQuery>(ws.spec.installation_id, &vars)
                .await?;
            let Some(page) = data.into_node("ProjectV2")? else {
                break;
            };
            after = page.items.next().map(str::to_owned);
            out.extend(
                page.items
                    .nodes
                    .into_iter()
                    .flatten()
                    .filter(|i| i.issue().is_some()),
            );
            if after.is_none() {
                break;
            }
        }
        Ok(out)
    }

    /// Rekeys the stored items among `ids` (GitHub's order) and writes the keys that change.
    /// Records a move GitHub has accepted: the item's key goes between its new neighbours'
    /// (D111), so the move costs no order pass on the request path. `after` is the item it now
    /// follows, or `None` for the top. A coalesced pass later corrects any drift.
    pub(super) async fn store_move(
        &self,
        ws: &WorkspaceId,
        item: &ProjectItemId,
        after: Option<&ProjectItemId>,
        p: &Provenance,
    ) -> Result<()> {
        // Keys compare bytewise, as the client sorts them.
        const KEY: &str = "SELECT payload->>'position' FROM objects
             WHERE type = 'project_item' AND id = $1";
        const NEXT: &str = "SELECT min(payload->>'position' COLLATE \"C\") FROM objects
             WHERE type = 'project_item' AND workspace = $1 AND id <> $2
               AND ($3::text IS NULL OR payload->>'position' COLLATE \"C\" > $3)";
        with_retry(self.pool(), |mut tx| async move {
            let Some(old) = store::lock::<ProjectItem>(&mut tx, item, LockMode::NoKeyUpdate).await?
            else {
                return tx.commit().await;
            };
            let lower: Option<String> = match after {
                Some(a) => sqlx::query_scalar(KEY).bind(a.as_str()).fetch_optional(tx.conn()).await?,
                None => None,
            };
            let upper: Option<String> = sqlx::query_scalar(NEXT)
                .bind(ws.as_str())
                .bind(item.as_str())
                .bind(lower.as_deref())
                .fetch_one(tx.conn())
                .await?;
            let key = position::between(lower.as_deref(), upper.as_deref());
            if key != old.spec.position {
                let spec = ProjectItem {
                    position: key,
                    ..old.spec.clone()
                };
                tx.update(&old, &spec, p).await?;
            }
            tx.commit().await
        })
        .await
    }

    pub(super) async fn apply_order(
        &self,
        ws: &WorkspaceId,
        ids: &[String],
        p: &Provenance,
    ) -> Result<()> {
        with_retry(self.pool(), |mut tx| async move {
            let mut items = Vec::new();
            for id in ids {
                let item_id = ProjectItemId::from(id.clone());
                if let Some(o) =
                    store::lock::<ProjectItem>(&mut tx, &item_id, LockMode::NoKeyUpdate).await?
                    && &o.spec.workspace == ws
                {
                    items.push(o);
                }
            }
            let keys: Vec<Option<&str>> = items
                .iter()
                .map(|o| Some(o.spec.position.as_str()))
                .collect();
            let fresh = position::rekey(&keys);
            for (old, key) in items.iter().zip(fresh) {
                if let Some(key) = key {
                    let spec = ProjectItem {
                        position: key,
                        ..old.spec.clone()
                    };
                    tx.update(old, &spec, p).await?;
                }
            }
            tx.commit().await
        })
        .await
    }

    // --- Repos -------------------------------------------------------------------------------

    async fn refetch_repo(&self, installation: u64, id: &str, p: &Provenance) -> Result<()> {
        let repo_id = RepoId::from(id.to_owned());
        if store::find::<Repo>(&mut *self.pool().acquire().await?, &repo_id)
            .await?
            .is_none()
        {
            return Ok(());
        }
        let Some(gh) = fetch_node::<RepoQuery, _>(self, installation, id, "Repository").await?
        else {
            // A deleted repo's issues go when they are refetched.
            return Ok(());
        };
        with_retry(self.pool(), |mut tx| {
            let gh = &gh;
            let repo_id = repo_id.clone();
            async move {
                write_repo(&mut tx, repo_id, gh, p).await?;
                tx.commit().await
            }
        })
        .await
    }
}

/// Runs `Q` on the node `id` and reads it as a `typename`.
async fn fetch_node<Q, T>(
    s: &SyncEngine,
    installation: u64,
    id: &str,
    typename: &str,
) -> Result<Option<T>>
where
    Q: Query<Vars = ById, Data = NodeData<T>>,
    T: DeserializeOwned,
{
    let data = s
        .github()
        .graphql::<Q>(installation, &ById::new(id))
        .await?;
    Ok(data.into_node(typename)?)
}

fn missing_workspace(t: &Target) -> ServerError {
    ServerError::Convert(crate::db::convert::ConvertError::BadTarget(format!(
        "{} {} has no workspace",
        t.kind.as_str(),
        t.node_id
    )))
}

/// Writes an issue with its repo, people, labels and milestone. Returns what happened to the
/// issue and its previous spec.
async fn write_issue(
    tx: &mut Tx,
    gh: &GhIssue,
    id: IssueId,
    previous: Option<&IssueId>,
    p: &Provenance,
) -> Result<(Put, Option<Issue>)> {
    let repo_id = RepoId::from(gh.repository.id.clone());
    write_repo(tx, repo_id.clone(), &gh.repository, p).await?;
    if let Some((uid, user)) = gh.author.as_ref().and_then(map::actor) {
        write_user(tx, uid, user, p).await?;
    }
    for u in gh.assignees.items() {
        let (uid, user) = map::user(u);
        write_user(tx, uid, user, p).await?;
    }
    for l in gh.labels.iter().flat_map(Connection::items) {
        let (lid, label) = map::label(l, &repo_id);
        store::put(tx, lid, &label, p).await?;
    }
    if let Some(m) = &gh.milestone {
        let (mid, milestone) = map::milestone(m, &repo_id);
        store::put(tx, mid, &milestone, p).await?;
    }

    let stored = store::lock::<Issue>(tx, &id, LockMode::NoKeyUpdate).await?;
    let mut former_refs = stored
        .as_ref()
        .map(|s| s.spec.former_refs.clone())
        .unwrap_or_default();

    // A transfer: the old node goes first, so its references carry over (plan 02 §5.5).
    if let Some(prev) = previous.filter(|p| *p != &id)
        && let Some(old) = store::lock::<Issue>(tx, prev, LockMode::Update).await?
    {
        if let Some(old_repo) = store::find::<Repo>(tx.conn(), &old.spec.repo).await? {
            former_refs.push(IssueRef {
                owner: old_repo.spec.owner,
                repo: old_repo.spec.name,
                number: old.spec.number,
            });
        }
        former_refs.extend(old.spec.former_refs.iter().cloned());
        delete_issue(tx, prev, p).await?;
    }
    // GitHub numbers are unique per repo: another stored issue with this number is gone.
    const SAME_REF: &str = "SELECT id FROM objects WHERE type = 'issue'
         AND payload->>'repo' = $1 AND (payload->>'number')::bigint = $2 AND id <> $3";
    let clash: Option<String> = sqlx::query_scalar(SAME_REF)
        .bind(repo_id.as_str())
        .bind(i64::try_from(gh.number).unwrap_or(i64::MAX))
        .bind(id.as_str())
        .fetch_optional(tx.conn())
        .await?;
    if let Some(clash) = clash {
        delete_issue(tx, &IssueId::from(clash), p).await?;
    }

    let own = map::issue_ref(gh);
    let mut seen = BTreeSet::new();
    former_refs.retain(|r| !r.same_issue(&own) && seen.insert(r.to_string().to_lowercase()));
    let spec = map::issue(gh, former_refs);
    let put = match stored {
        Some(old) if old.spec == spec => (Put::Unchanged, Some(old.spec)),
        Some(old) => {
            tx.update(&old, &spec, p).await?;
            (Put::Updated, Some(old.spec))
        }
        None => {
            tx.insert(id, &spec, p).await?;
            (Put::Created, None)
        }
    };
    Ok(put)
}

/// Writes a repo, recording a rename in `former_names`.
pub(super) async fn write_repo(
    tx: &mut Tx,
    id: RepoId,
    gh: &circular_github::queries::GhRepo,
    p: &Provenance,
) -> Result<()> {
    let stored = store::lock::<Repo>(tx, &id, LockMode::NoKeyUpdate).await?;
    let spec = map::repo(gh, stored.as_ref().map(|s| &s.spec));
    match stored {
        Some(old) if old.spec == spec => {}
        Some(old) => {
            tx.update(&old, &spec, p).await?;
        }
        None => {
            tx.insert(id, &spec, p).await?;
        }
    }
    Ok(())
}

/// Writes a user. An author carries no display name, so a stored one is kept.
pub(super) async fn write_user(
    tx: &mut Tx,
    id: circular_types::UserId,
    mut user: circular_types::User,
    p: &Provenance,
) -> Result<()> {
    let stored = store::lock::<circular_types::User>(tx, &id, LockMode::NoKeyUpdate).await?;
    if let Some(old) = &stored
        && user.name.is_none()
    {
        user.name.clone_from(&old.spec.name);
    }
    match stored {
        Some(old) if old.spec == user => {}
        Some(old) => {
            tx.update(&old, &user, p).await?;
        }
        None => {
            tx.insert(id, &user, p).await?;
        }
    }
    Ok(())
}

async fn write_comment(tx: &mut Tx, gh: &GhComment, p: &Provenance) -> Result<()> {
    if let Some((uid, user)) = gh.author.as_ref().and_then(map::actor) {
        write_user(tx, uid, user, p).await?;
    }
    let (id, comment) = map::comment(gh);
    store::put(tx, id, &comment, p).await?;
    Ok(())
}

/// Deletes an issue with its comments and its items in every workspace.
pub(super) async fn delete_issue(tx: &mut Tx, id: &IssueId, p: &Provenance) -> Result<()> {
    const ITEMS: &str =
        "SELECT id FROM objects WHERE type = 'project_item' AND payload->>'issue' = $1";
    for c in comments_of(tx.conn(), id.as_str()).await? {
        store::remove::<Comment>(tx, &c, p).await?;
    }
    let items: Vec<String> = sqlx::query_scalar(ITEMS)
        .bind(id.as_str())
        .fetch_all(tx.conn())
        .await?;
    for i in items {
        store::remove::<ProjectItem>(tx, &ProjectItemId::from(i), p).await?;
    }
    store::remove::<Issue>(tx, id, p).await?;
    Ok(())
}

/// The comments on an issue's or pull request's conversation, by the subject's id.
pub(super) async fn comments_of(conn: &mut PgConnection, subject: &str) -> Result<Vec<CommentId>> {
    const SQL: &str = "SELECT id FROM objects WHERE type = 'comment'
         AND (payload->'subject'->>'issue' = $1 OR payload->'subject'->>'pull' = $1)";
    let ids: Vec<String> = sqlx::query_scalar(SQL)
        .bind(subject)
        .fetch_all(conn)
        .await?;
    Ok(ids.into_iter().map(CommentId::from).collect())
}

/// Whether the issue or pull request a comment is on is stored.
pub(super) async fn subject_stored(conn: &mut PgConnection, subject: &CommentSubject) -> Result<bool> {
    Ok(match subject {
        CommentSubject::Issue(i) => store::find::<Issue>(conn, i).await?.is_some(),
        CommentSubject::Pull(p) => store::find::<PullRequest>(conn, p).await?.is_some(),
    })
}

async fn items_of_issue(
    conn: &mut PgConnection,
    ws: &WorkspaceId,
    issue: &IssueId,
) -> Result<Vec<ProjectItemId>> {
    const SQL: &str = "SELECT id FROM objects WHERE type = 'project_item' AND workspace = $1 AND payload->>'issue' = $2";
    let ids: Vec<String> = sqlx::query_scalar(SQL)
        .bind(ws.as_str())
        .bind(issue.as_str())
        .fetch_all(conn)
        .await?;
    Ok(ids.into_iter().map(ProjectItemId::from).collect())
}

/// The highest position key in a workspace. Keys compare bytewise, hence `COLLATE "C"`.
pub(super) async fn last_position(
    conn: &mut PgConnection,
    ws: &WorkspaceId,
) -> Result<Option<String>> {
    const SQL: &str = r#"SELECT max(payload->>'position' COLLATE "C") FROM objects
         WHERE type = 'project_item' AND workspace = $1"#;
    Ok(sqlx::query_scalar(SQL)
        .bind(ws.as_str())
        .fetch_one(conn)
        .await?)
}
