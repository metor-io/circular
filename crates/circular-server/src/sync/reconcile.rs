//! Reconciliation (D70, plan 02 §6): the incremental pass that catches what webhooks missed,
//! and the full sweep that rewrites whatever differs and collects unreferenced mirrors.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use chrono::{TimeDelta, Utc};
use circular_github::queries::{
    ById, ByIds, GhIssue, GhItem, IssuesQuery, IssuesSince, ProjectItemsQuery, RepoIssuesSinceQuery,
};
use circular_types::pull::PullHead;
use circular_types::{
    PullReview, ReviewComment, ReviewThread, Comment, FieldSource, Issue, IssueId, Label, MetaState, Milestone, Object, ProjectItem,
    ProjectItemId, Provenance, Repo, Spec, User, Workspace, WorkspaceId, position,
};
use sqlx::PgConnection;

use super::SyncEngine;
use super::store::{self, Kind, Target, select_objects};
use crate::db::with_retry;
use crate::error::Result;

/// Repo watermarks trail the newest update seen by this much, for clock skew and updates that
/// land while a page is read (plan 02 §6.1).
const OVERLAP: TimeDelta = TimeDelta::minutes(5);

impl SyncEngine {
    /// Runs whichever pass is due for each workspace.
    pub(super) async fn reconcile_due(&self) -> Result<()> {
        let (interval, source) = self.inner.config.incremental();
        let sweep_every =
            TimeDelta::hours(i64::try_from(self.inner.config.full_sweep_hours).unwrap_or(24));
        let interval = TimeDelta::from_std(interval).unwrap_or(TimeDelta::hours(1));
        let mut swept = false;
        let workspaces = store::workspaces(&mut *self.pool().acquire().await?).await?;
        for ws in &workspaces {
            let state = store::load_state(&mut *self.pool().acquire().await?, &ws.id).await?;
            let now = Utc::now();
            let result = if state.last_full.is_none_or(|t| now - t >= sweep_every) {
                swept = true;
                self.sweep_workspace(&ws.id).await
            } else if state.last_incremental.is_none_or(|t| now - t >= interval) {
                self.incremental(&ws.id, source).await
            } else {
                Ok(())
            };
            match result {
                Err(e) if e.is_token_rejected() => {
                    tracing::debug!(workspace = %ws.id, error = %e, "reconciliation paused");
                }
                Err(e) => tracing::error!(workspace = %ws.id, error = %e, "reconciliation failed"),
                Ok(()) => {}
            }
        }
        if swept {
            self.collect_garbage().await?;
        }
        Ok(())
    }

    /// The incremental pass (plan 02 §6.1): queues refetches for items and issues GitHub
    /// changed since the last pass, and reorders the board.
    pub async fn incremental(&self, ws: &WorkspaceId, source: FieldSource) -> Result<()> {
        let mut conn = self.pool().acquire().await?;
        let Some(workspace) = store::find::<Workspace>(&mut conn, ws).await? else {
            return Ok(());
        };
        let started = Utc::now();
        let mut state = store::load_state(&mut conn, ws).await?;
        let p = Provenance::new(source);
        let installation = workspace.spec.installation_id;
        let item =
            |id: &str| Target::new(Kind::Item, id, installation, p.clone()).with_workspace(ws);

        // Teams: re-check membership hourly, behind the webhooks (plan 03 §6.5).
        for (team, inst) in super::team::teams_of(std::slice::from_ref(&workspace), None) {
            let t = Target::new(Kind::Team, team.as_str(), inst, p.clone());
            store::enqueue(&mut conn, &t, Duration::ZERO).await?;
        }

        // Items: new, updated, or gone from the board.
        let order = self.item_order(&workspace).await?;
        let stored = workspace_items(&mut conn, ws).await?;
        let seen: BTreeSet<&str> = order.iter().map(|i| i.id.as_str()).collect();
        for i in &order {
            let known = stored.contains_key(&ProjectItemId::from(i.id.clone()));
            let fresher = state
                .item_updated_at
                .get(&i.id)
                .is_none_or(|t| i.updated_at > *t);
            if !known || fresher {
                store::enqueue(&mut conn, &item(&i.id), Duration::ZERO).await?;
            }
        }
        for (id, it) in &stored {
            if !seen.contains(id.as_str()) && !it.spec.archived {
                store::enqueue(&mut conn, &item(id.as_str()), Duration::ZERO).await?;
            }
        }
        drop(conn);
        let ids: Vec<String> = order.iter().map(|i| i.id.clone()).collect();
        self.apply_order(ws, &ids, &p).await?;

        // Issues: whatever each repo reports updated since its watermark.
        let mut conn = self.pool().acquire().await?;
        let issues = workspace_issues(&mut conn, ws).await?;
        let repos: BTreeSet<String> = issues
            .values()
            .map(|i| i.spec.repo.as_str().to_owned())
            .collect();
        let fallback = state.last_incremental.unwrap_or(started) - OVERLAP;
        for repo in repos {
            let since = state
                .repo_watermarks
                .get(&repo)
                .copied()
                .unwrap_or(fallback);
            let mut newest = since;
            let mut after: Option<String> = None;
            loop {
                let vars = IssuesSince {
                    id: repo.clone(),
                    since,
                    after: after.clone(),
                };
                let data = self
                    .github()
                    .graphql::<RepoIssuesSinceQuery>(installation, &vars)
                    .await?;
                let Some(page) = data.into_node("Repository")? else {
                    break;
                };
                for stamp in page.issues.items() {
                    newest = newest.max(stamp.updated_at);
                    let id = IssueId::from(stamp.id.clone());
                    if issues
                        .get(&id)
                        .is_some_and(|i| i.spec.github_updated_at < stamp.updated_at)
                    {
                        let t =
                            Target::new(Kind::Issue, stamp.id.as_str(), installation, p.clone());
                        store::enqueue(&mut conn, &t, Duration::ZERO).await?;
                    }
                }
                after = page.issues.next().map(str::to_owned);
                if after.is_none() {
                    break;
                }
            }
            state
                .repo_watermarks
                .insert(repo, (newest - OVERLAP).max(since));
        }
        // Item stamps may have moved on while this ran; keep the stored ones.
        let latest = store::load_state(&mut conn, ws).await?;
        state.item_updated_at = latest.item_updated_at;
        state.last_incremental = Some(started);
        store::save_state(&mut conn, ws, &state).await?;
        drop(conn);
        self.reconcile_pulls(ws, false).await?;
        self.inner.wake.notify_waiters();
        Ok(())
    }

    /// Refreshes every workspace's Project definition.
    pub(super) async fn refetch_definitions(&self) -> Result<()> {
        let p = Provenance::new(FieldSource::Reconcile);
        let workspaces = store::workspaces(&mut *self.pool().acquire().await?).await?;
        for ws in &workspaces {
            if let Err(e) = self.refetch_project(&ws.id, &p).await {
                tracing::warn!(workspace = %ws.id, error = %e, "refreshing the Project definition");
            }
        }
        Ok(())
    }

    /// The full sweep for one workspace (plan 02 §6.2): refetches the Project definition, every
    /// item, issue and comment, and writes whatever differs. The first sweep orders the board
    /// with evenly spaced keys.
    pub async fn sweep_workspace(&self, ws: &WorkspaceId) -> Result<()> {
        let started = Utc::now();
        let p = Provenance::new(FieldSource::Reconcile);
        self.refetch_project(ws, &p).await?;
        let mut conn = self.pool().acquire().await?;
        let Some(workspace) = store::find::<Workspace>(&mut conn, ws).await? else {
            return Ok(());
        };
        let installation = workspace.spec.installation_id;
        let stored = workspace_items(&mut conn, ws).await?;
        drop(conn);

        // Items, in board order.
        let mut items: Vec<GhItem> = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let vars = ById::page(workspace.spec.project.id.as_str(), after.as_deref());
            let data = self
                .github()
                .graphql::<ProjectItemsQuery>(installation, &vars)
                .await?;
            let Some(page) = data.into_node("ProjectV2")? else {
                tracing::warn!(workspace = %ws, "workspace's Project is gone or unreachable");
                return Ok(());
            };
            after = page.items.next().map(str::to_owned);
            items.extend(page.items.nodes.into_iter().flatten());
            if after.is_none() {
                break;
            }
        }
        let skipped = items.iter().filter(|i| i.issue().is_none()).count();
        if skipped > 0 {
            tracing::debug!(workspace = %ws, skipped, "pull requests and drafts skipped");
        }
        items.retain(|i| i.issue().is_some());
        let mut keys = if stored.is_empty() {
            position::spread(items.len())
                .into_iter()
                .map(Some)
                .collect()
        } else {
            vec![None; items.len()]
        };
        let mut item_stamps = BTreeMap::new();
        let mut issue_ids: BTreeSet<String> = BTreeSet::new();
        for (gh, key) in items.iter().zip(keys.iter_mut()) {
            if let Some(issue) = self
                .store_item(&workspace, &gh.id, Some(gh), key.take(), &p)
                .await?
            {
                issue_ids.insert(issue.as_str().to_owned());
            }
            item_stamps.insert(gh.id.clone(), gh.updated_at);
        }
        // Stored items the listing lacks: archived, or deleted.
        let listed: BTreeSet<&str> = items.iter().map(|i| i.id.as_str()).collect();
        for (id, it) in &stored {
            if !listed.contains(id.as_str()) {
                if let Some(issue) = self.refetch_item(ws, id.as_str(), None, &p).await? {
                    issue_ids.insert(issue.as_str().to_owned());
                }
            } else {
                issue_ids.insert(it.spec.issue.as_str().to_owned());
            }
        }
        if !stored.is_empty() {
            let ids: Vec<String> = items.iter().map(|i| i.id.clone()).collect();
            self.apply_order(ws, &ids, &p).await?;
        }

        // Issues, in batches, then their comments.
        let ids: Vec<String> = issue_ids.into_iter().collect();
        let mut with_comments = Vec::new();
        for batch in ids.chunks(IssuesQuery::BATCH) {
            let vars = ByIds {
                ids: batch.to_vec(),
            };
            let data = self
                .github()
                .graphql::<IssuesQuery>(installation, &vars)
                .await?;
            for (id, node) in batch.iter().zip(data.nodes) {
                let gh = node
                    .filter(|n| n.get("__typename").and_then(|t| t.as_str()) == Some("Issue"))
                    .map(serde_json::from_value::<GhIssue>)
                    .transpose()
                    .map_err(|e| circular_github::GitHubError::Unexpected {
                        what: "Issues".into(),
                        message: e.to_string(),
                    })?;
                match gh {
                    Some(gh) => {
                        if gh.comments.total_count > 0 {
                            with_comments.push(id.clone());
                        }
                        self.store_issue(installation, gh, None, &p).await?;
                    }
                    None => self.issue_gone(&IssueId::from(id.clone()), &p).await?,
                }
            }
        }
        for id in with_comments {
            self.refetch_comments(installation, &id, &p).await?;
        }

        let mut conn = self.pool().acquire().await?;
        let mut state = store::load_state(&mut conn, ws).await?;
        let issues = workspace_issues(&mut conn, ws).await?;
        for i in issues.values() {
            state
                .repo_watermarks
                .entry(i.spec.repo.as_str().to_owned())
                .or_insert(started - OVERLAP);
        }
        state.item_updated_at = item_stamps;
        state.last_full = Some(started);
        state.last_incremental = Some(started);
        store::save_state(&mut conn, ws, &state).await?;
        drop(conn);
        self.reconcile_pulls(ws, true).await?;
        Ok(())
    }

    /// Runs the full sweep for every workspace, then collects garbage.
    pub async fn full_sweep(&self) -> Result<()> {
        let workspaces = store::workspaces(&mut *self.pool().acquire().await?).await?;
        let p = Provenance::new(FieldSource::Reconcile);
        for ws in &workspaces {
            self.sweep_workspace(&ws.id).await?;
            if let Some(docs) = ws.spec.docs.as_ref().filter(|d| d.enabled) {
                self.enqueue_docs(ws.spec.installation_id, docs.repos.keys(), &p).await?;
            }
        }
        self.enqueue_orphan_docs(&workspaces).await?;
        self.collect_garbage().await
    }

    /// Deletes mirror objects nothing references (gap-fill 4): issues outside every workspace
    /// that no kept issue names as a predecessor, pull requests outside every review window
    /// that close no kept issue (plan 16 §4.6), comments of deleted issues and pull requests,
    /// and repos, users, labels and milestones no remaining object points to.
    pub async fn collect_garbage(&self) -> Result<()> {
        let p = Provenance::new(FieldSource::Reconcile);
        let mut conn = self.pool().acquire().await?;
        let items: Vec<Object<ProjectItem>> = all(&mut conn).await?;
        let issues: Vec<Object<Issue>> = all(&mut conn).await?;

        // Kept issues: those on a board, then the predecessors they name, transitively.
        let mut keep: BTreeSet<String> = items
            .iter()
            .map(|i| i.spec.issue.as_str().to_owned())
            .collect();
        let mut frontier: Vec<String> = keep.iter().cloned().collect();
        let by_id: BTreeMap<&str, &Object<Issue>> =
            issues.iter().map(|i| (i.id.as_str(), i)).collect();
        while let Some(id) = frontier.pop() {
            let Some(issue) = by_id.get(id.as_str()) else {
                continue;
            };
            let MetaState::Valid(meta) = &issue.spec.meta else {
                continue;
            };
            for pred in &meta.predecessors {
                if let Some(found) = super::resolve(&mut conn, &pred.issue).await?
                    && keep.insert(found.as_str().to_owned())
                {
                    frontier.push(found.as_str().to_owned());
                }
            }
        }
        drop(conn);
        let doomed: Vec<IssueId> = issues
            .iter()
            .filter(|i| !keep.contains(i.id.as_str()))
            .map(|i| i.id.clone())
            .collect();
        for id in &doomed {
            self.issue_gone(id, &p).await?;
        }

        let doomed_pulls = self.collect_pulls().await?;
        match self.prune_blobs().await {
            Ok(n) if n > 0 => tracing::debug!(n, "pruned unread blobs"),
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %e, "pruning blobs"),
        }

        let mut conn = self.pool().acquire().await?;
        let issues: Vec<Object<Issue>> = all(&mut conn).await?;
        let pulls: Vec<Object<PullHead>> = all(&mut conn).await?;
        let comments: Vec<Object<Comment>> = all(&mut conn).await?;
        let subjects: BTreeSet<&str> = issues
            .iter()
            .map(|i| i.id.as_str())
            .chain(pulls.iter().map(|p| p.id.as_str()))
            .collect();
        let orphan_comments: Vec<_> = comments
            .iter()
            .filter(|c| !subjects.contains(c.spec.subject.as_str()))
            .map(|c| c.id.clone())
            .collect();
        self.remove_all::<Comment>(&orphan_comments, &p).await?;

        let labels: BTreeSet<&str> = issues
            .iter()
            .flat_map(|i| i.spec.labels.iter().map(|l| l.as_str()))
            .chain(pulls.iter().flat_map(|p| p.spec.labels.iter().map(|l| l.as_str())))
            .collect();
        let milestones: BTreeSet<&str> = issues
            .iter()
            .filter_map(|i| i.spec.milestone.as_ref().map(|m| m.as_str()))
            .chain(pulls.iter().filter_map(|p| p.spec.milestone.as_ref().map(|m| m.as_str())))
            .collect();
        let stale_labels: Vec<_> = all::<Label>(&mut conn)
            .await?
            .into_iter()
            .filter(|l| !labels.contains(l.id.as_str()))
            .map(|l| l.id)
            .collect();
        self.remove_all::<Label>(&stale_labels, &p).await?;
        let stale_milestones: Vec<_> = all::<Milestone>(&mut conn)
            .await?
            .into_iter()
            .filter(|m| !milestones.contains(m.id.as_str()))
            .map(|m| m.id)
            .collect();
        self.remove_all::<Milestone>(&stale_milestones, &p).await?;

        let mut repos: BTreeSet<String> = issues
            .iter()
            .map(|i| i.spec.repo.as_str().to_owned())
            .chain(pulls.iter().map(|p| p.spec.repo.as_str().to_owned()))
            .collect();
        for w in all::<Workspace>(&mut conn).await? {
            repos.extend(w.spec.auto_add_repos.iter().map(|r| r.as_str().to_owned()));
            if let Some(docs) = &w.spec.docs {
                repos.extend(docs.repos.keys().map(|r| r.as_str().to_owned()));
            }
            if let Some(reviews) = &w.spec.reviews {
                repos.extend(reviews.repos.iter().map(|r| r.as_str().to_owned()));
            }
        }
        let documents = all::<circular_types::Document>(&mut conn).await?;
        repos.extend(documents.iter().map(|d| d.spec.repo.as_str().to_owned()));
        repos.extend(
            all::<Label>(&mut conn)
                .await?
                .into_iter()
                .map(|l| l.spec.repo.as_str().to_owned()),
        );
        repos.extend(
            all::<Milestone>(&mut conn)
                .await?
                .into_iter()
                .map(|m| m.spec.repo.as_str().to_owned()),
        );
        let stale_repos: Vec<_> = all::<Repo>(&mut conn)
            .await?
            .into_iter()
            .filter(|r| !repos.contains(r.id.as_str()))
            .map(|r| r.id)
            .collect();
        self.remove_all::<Repo>(&stale_repos, &p).await?;

        let comments: Vec<Object<Comment>> = all(&mut conn).await?;
        let mut users: BTreeSet<String> = BTreeSet::new();
        for i in &issues {
            users.extend(
                i.spec
                    .author
                    .iter()
                    .chain(&i.spec.assignees)
                    .map(|u| u.as_str().to_owned()),
            );
        }
        users.extend(
            comments
                .iter()
                .filter_map(|c| c.spec.author.as_ref().map(|u| u.as_str().to_owned())),
        );
        for pull in &pulls {
            users.extend(pull.spec.people().map(|u| u.as_str().to_owned()));
        }
        for r in all::<PullReview>(&mut conn).await? {
            users.extend(r.spec.author.map(|u| u.as_str().to_owned()));
        }
        for c in all::<ReviewComment>(&mut conn).await? {
            users.extend(c.spec.author.map(|u| u.as_str().to_owned()));
        }
        for t in all::<ReviewThread>(&mut conn).await? {
            users.extend(t.spec.resolved_by.map(|u| u.as_str().to_owned()));
        }
        users.extend(
            all::<circular_types::Member>(&mut conn)
                .await?
                .into_iter()
                .map(|m| m.spec.user.as_str().to_owned()),
        );
        users.extend(documents.iter().filter_map(|d| d.spec.updated_by.as_ref().map(|u| u.as_str().to_owned())));
        let stale_users: Vec<_> = all::<User>(&mut conn)
            .await?
            .into_iter()
            .filter(|u| !users.contains(u.id.as_str()))
            .map(|u| u.id)
            .collect();
        self.remove_all::<User>(&stale_users, &p).await?;
        let total = doomed.len()
            + doomed_pulls
            + orphan_comments.len()
            + stale_labels.len()
            + stale_milestones.len()
            + stale_repos.len()
            + stale_users.len();
        if total > 0 {
            tracing::info!(total, "collected unreferenced mirror objects");
        }
        Ok(())
    }

    async fn remove_all<T: Spec>(&self, ids: &[T::Id], p: &Provenance) -> Result<()> {
        for chunk in ids.chunks(100) {
            with_retry(self.pool(), |mut tx| async move {
                for id in chunk {
                    store::remove::<T>(&mut tx, id, p).await?;
                }
                tx.commit().await
            })
            .await?;
        }
        Ok(())
    }
}

/// Every object of a kind. The sweep holds them in memory; fine for the tens of thousands of
/// objects one server mirrors.
async fn all<T: Spec>(conn: &mut PgConnection) -> Result<Vec<Object<T>>> {
    const SQL: &str = select_objects!("WHERE type = $1::object_type ORDER BY id");
    store::list(conn, SQL, T::TYPE.as_str()).await
}

async fn workspace_items(
    conn: &mut PgConnection,
    ws: &WorkspaceId,
) -> Result<BTreeMap<ProjectItemId, Object<ProjectItem>>> {
    const SQL: &str = select_objects!("WHERE type = 'project_item' AND workspace = $1");
    let items = store::list::<ProjectItem>(conn, SQL, ws.as_str()).await?;
    Ok(items.into_iter().map(|i| (i.id.clone(), i)).collect())
}

/// The issues a workspace's items hold.
async fn workspace_issues(
    conn: &mut PgConnection,
    ws: &WorkspaceId,
) -> Result<BTreeMap<IssueId, Object<Issue>>> {
    const SQL: &str = select_objects!(
        "WHERE type = 'issue' AND id IN (SELECT payload->>'issue' FROM objects
           WHERE type = 'project_item' AND workspace = $1)"
    );
    let issues = store::list::<Issue>(conn, SQL, ws.as_str()).await?;
    Ok(issues.into_iter().map(|i| (i.id.clone(), i)).collect())
}
