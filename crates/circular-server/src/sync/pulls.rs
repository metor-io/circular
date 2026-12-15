//! Pull-request sync (plan 16 §4): the `pull`, `pull_body`, `pull_threads`, `merge_queue` and
//! `pull_list` writers, review scope, reconciliation of review repos and garbage collection.
//!
//! A pull request is stored when a workspace reviews its repo and it is open or ended within
//! `closed_days`, or when it closes an issue some workspace holds (D149). Everything else is
//! dropped unread or collected.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use circular_github::pulls::{
    GhCheck, PullChecksQuery,
    GhPull, GhPullBody, GhReview, GhReviewComment, GhReviewer, GhReviewStamp, GhRollup, GhThread,
    GhThreadComments, GhThreadsPage, MergeQueueQuery, PullBodyQuery, PullHeadQuery, PullsPage,
    PullThreadsQuery, QueueOf, RepoPullsQuery, ThreadCommentsQuery, ThreadsPage,
};
use circular_github::queries::{Connection, GhActor};
use circular_types::live::CheckState;
use circular_types::pull::{
    AutoMerge, BranchTip, CheckSummary, HeadRef, LineRef, MergeMethod, Mergeable, PullHead,
    PullState, QueueEntry, ReviewRequest, ReviewSummary, Reviewer, Said, Side, StackPlace, ThreadSubject,
    ThreadSummary,
};
use circular_types::api::{Check, CheckKind, PullChecks, PullDetail};
use circular_types::{
    Comment, FieldSource, IssueId, LabelId, Object, Provenance, PullId, PullRequest, PullReview,
    PullReviewId, RepoId, ReviewComment, ReviewCommentId, ReviewThread, Spec, TeamId, ThreadId,
    UserId, Workspace, WorkspaceId,
};
use serde::de::DeserializeOwned;
use sqlx::PgConnection;

use super::store::{self, Kind, Put, Target, select_objects};
use super::write::{comments_of, write_user};
use super::{SyncEngine, map};
use crate::db::{LockMode, Tx, with_retry};
use crate::error::Result;

/// Follow-ups run at once.
const NOW: Duration = Duration::ZERO;
/// Check signals wait this long, since CI sends bursts (gap-fill 7).
pub(super) const CHECKS_COALESCE: Duration = Duration::from_secs(10);
/// Pull request watermarks trail the newest update seen by this much (plan 02 §6.1).
const OVERLAP: TimeDelta = TimeDelta::minutes(5);

/// Which repos some workspace reviews, each with the longest `closed_days` among them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ReviewScope(BTreeMap<RepoId, u32>);

impl ReviewScope {
    /// The scope of every workspace with review on.
    pub(crate) async fn load(conn: &mut PgConnection) -> Result<Self> {
        Ok(Self::of(store::workspaces(conn).await?.iter().map(|w| &w.spec)))
    }

    /// The scope of `workspaces`: their review repos and docs repos (D180).
    pub(crate) fn of<'a>(workspaces: impl IntoIterator<Item = &'a Workspace>) -> Self {
        let mut repos = BTreeMap::new();
        for w in workspaces {
            for (repo, days) in w.pull_repos() {
                let held = repos.entry(repo).or_insert(days);
                *held = (*held).max(days);
            }
        }
        Self(repos)
    }

    /// Whether some workspace reviews `repo`.
    pub(crate) fn covers(&self, repo: &RepoId) -> bool {
        self.0.contains_key(repo)
    }

    /// Whether `pull` belongs by repo at `now`: open, or ended within its repo's window.
    pub(crate) fn includes(&self, pull: &PullHead, now: DateTime<Utc>) -> bool {
        self.0.get(&pull.repo).is_some_and(|days| {
            pull.ended_at()
                .is_none_or(|t| now - t <= TimeDelta::days(i64::from(*days)))
        })
    }

    /// The covered repos and their windows.
    pub(crate) fn repos(&self) -> impl Iterator<Item = (&RepoId, u32)> {
        self.0.iter().map(|(r, d)| (r, *d))
    }
}

/// The review scope, loaded into `held` on first use.
pub(super) async fn scope<'a>(
    conn: &mut PgConnection,
    held: &'a mut Option<ReviewScope>,
) -> Result<&'a ReviewScope> {
    if held.is_none() {
        *held = Some(ReviewScope::load(conn).await?);
    }
    Ok(held.get_or_insert_default())
}

/// Whether a signal about `pull` in `repo` counts: the pull request is stored, or some
/// workspace reviews its repo (plan 16 §4.1).
pub(super) async fn in_scope(
    conn: &mut PgConnection,
    held: &mut Option<ReviewScope>,
    pull: &str,
    repo: &str,
) -> Result<bool> {
    if scope(conn, held).await?.covers(&RepoId::from(repo.to_owned())) {
        return Ok(true);
    }
    let id = PullId::from(pull.to_owned());
    Ok(store::find::<PullHead>(conn, &id).await?.is_some())
}

/// Whether some workspace holds an issue among `closes`.
async fn links_stored_issue(conn: &mut PgConnection, closes: &[IssueId]) -> Result<bool> {
    if closes.is_empty() {
        return Ok(false);
    }
    const SQL: &str = "SELECT EXISTS (SELECT 1 FROM objects WHERE type = 'issue' AND id = ANY($1))";
    let ids: Vec<&str> = closes.iter().map(IssueId::as_str).collect();
    Ok(sqlx::query_scalar(SQL).bind(ids).fetch_one(conn).await?)
}

/// Every stored object of `T` about `pull`.
pub(super) async fn of_pull<T: Spec>(conn: &mut PgConnection, pull: &PullId) -> Result<Vec<Object<T>>> {
    const SQL: &str = select_objects!("WHERE type::text = $2 AND payload->>'pull' = $1");
    let rows = sqlx::query_as::<_, crate::db::convert::ObjectRow>(SQL)
        .bind(pull.as_str())
        .bind(T::TYPE.as_str())
        .fetch_all(conn)
        .await?;
    Ok(rows
        .into_iter()
        .map(Object::try_from)
        .collect::<Result<_, _>>()?)
}

impl SyncEngine {
    // --- The head ------------------------------------------------------------------------------

    /// Refetches a pull request's head and writes it if it is in scope or already stored.
    pub(crate) async fn refetch_pull(&self, installation: u64, id: &str, p: &Provenance) -> Result<()> {
        let data = self
            .github()
            .graphql::<PullHeadQuery>(installation, &circular_github::queries::ById::new(id))
            .await?;
        let pull_id = PullId::from(id.to_owned());
        let Some(gh) = data.into_node("PullRequest")? else {
            return self.pull_gone(&pull_id, p).await;
        };
        let mut conn = self.pool().acquire().await?;
        let stored = store::find::<PullRequest>(&mut conn, &pull_id).await?;
        let head = map_pull(&gh, stored.as_ref().map(|s| &s.spec.fields));
        let scope = ReviewScope::load(&mut conn).await?;
        let in_scope =
            scope.includes(&head, Utc::now()) || links_stored_issue(&mut conn, &head.closes).await?;
        if !in_scope && stored.is_none() {
            tracing::debug!(pull = id, "pull request outside every workspace; dropped");
            return Ok(());
        }
        drop(conn);
        let spec = PullRequest {
            fields: head,
            body: stored.as_ref().map(|s| s.spec.body.clone()).unwrap_or_default(),
            body_at: stored.as_ref().and_then(|s| s.spec.body_at),
        };
        let put = with_retry(self.pool(), |mut tx| {
            let (gh, mut spec, pull_id) = (&gh, spec.clone(), pull_id.clone());
            async move {
                write_pull_refs(&mut tx, gh, p).await?;
                // Revisions are the revision writer's, which may have run since the read.
                if let Some(held) = store::lock::<PullRequest>(&mut tx, &pull_id, LockMode::NoKeyUpdate).await? {
                    spec.fields.revision = held.spec.fields.revision;
                    spec.fields.revisions = held.spec.fields.revisions;
                    spec.fields.merge_base = held.spec.fields.merge_base;
                    spec.fields.docs = held.spec.fields.docs;
                    spec.fields.said = held.spec.fields.said;
                    if held.spec.fields.head.oid == spec.fields.head.oid {
                        spec.fields.pushed_at = spec.fields.pushed_at.max(held.spec.fields.pushed_at);
                    }
                }
                let (put, _) = store::put(&mut tx, pull_id, &spec, p).await?;
                tx.commit().await?;
                Ok(put)
            }
        })
        .await?;

        // Follow-ups: a new pull request's threads and conversation, and a new head's revision
        // (plan 16 §4.4).
        let mut conn = self.pool().acquire().await?;
        let old_head = stored.as_ref().map(|s| &s.spec.fields.head.oid);
        let unrecorded = stored.as_ref().is_none_or(|s| s.spec.fields.revision.is_none());
        if old_head != Some(&spec.fields.head.oid) || unrecorded {
            let cause = super::revisions::RevisionCause::Seen;
            super::revisions::enqueue(&mut conn, id, &spec.fields.head.oid, &cause, installation, p).await?;
        }
        let old_count = stored.as_ref().map(|s| s.spec.fields.comment_count);
        let new_count = spec.fields.comment_count;
        if put == Put::Created {
            let t = Target::new(Kind::PullThreads, id, installation, p.clone());
            store::enqueue(&mut conn, &t, NOW).await?;
        }
        // Search needs the body (gap-fill 9): read it once, and again when the title changes,
        // as an edit does; CI churn never rereads it. An open page reads it fresh anyway.
        let unread = stored.as_ref().is_none_or(|s| s.spec.body_at.is_none());
        let retitled = stored.as_ref().is_some_and(|s| s.spec.fields.title != spec.fields.title);
        if unread || retitled {
            let t = Target::new(Kind::PullBody, id, installation, Provenance::new(FieldSource::Reconcile));
            store::enqueue(&mut conn, &t, NOW).await?;
        }
        if old_count != Some(new_count) && (new_count > 0 || old_count.is_some_and(|c| c > 0)) {
            let t = Target::new(Kind::Comments, id, installation, p.clone());
            store::enqueue(&mut conn, &t, NOW).await?;
        }
        Ok(())
    }

    /// Reads a pull request's body if the stored one is older than its head (gap-fill 9).
    pub(crate) async fn refresh_pull_body(&self, installation: u64, id: &PullId) -> Result<()> {
        self.read_pull_body(installation, id, &Provenance::new(FieldSource::Reconcile), false)
            .await
    }

    /// Reads a pull request's body and writes it with `p`; unless `force`, only when the
    /// stored one is older than its head.
    pub(super) async fn read_pull_body(
        &self,
        installation: u64,
        id: &PullId,
        p: &Provenance,
        force: bool,
    ) -> Result<()> {
        let stored = store::find::<PullRequest>(&mut *self.pool().acquire().await?, id).await?;
        let Some(stored) = stored else {
            return Ok(());
        };
        if !force
            && stored
                .spec
                .body_at
                .is_some_and(|at| at >= stored.spec.fields.github_updated_at)
        {
            return Ok(());
        }
        let data = self
            .github()
            .graphql::<PullBodyQuery>(installation, &circular_github::queries::ById::new(id.as_str()))
            .await?;
        let Some(GhPullBody { body, updated_at }) = data.into_node("PullRequest")? else {
            return Ok(());
        };
        with_retry(self.pool(), |mut tx| {
            let body = body.clone();
            async move {
                if let Some(old) = store::lock::<PullRequest>(&mut tx, id, LockMode::NoKeyUpdate).await? {
                    let mut spec = old.spec.clone();
                    spec.body = body;
                    spec.body_at = Some(updated_at.max(old.spec.fields.github_updated_at));
                    if spec != old.spec {
                        tx.update(&old, &spec, p).await?;
                    }
                }
                tx.commit().await
            }
        })
        .await
    }

    /// Deletes a pull request GitHub no longer has, with everything about it.
    pub(super) async fn pull_gone(&self, id: &PullId, p: &Provenance) -> Result<()> {
        with_retry(self.pool(), |mut tx| async move {
            delete_pull(&mut tx, id, p).await?;
            tx.commit().await
        })
        .await
    }

    // --- Reviews and threads -------------------------------------------------------------------

    /// Mirrors a pull request's submitted reviews, review threads and review comments, deletes
    /// those GitHub no longer lists, and recounts the head's summaries in the same transaction.
    pub(super) async fn refetch_pull_threads(
        &self,
        installation: u64,
        id: &str,
        p: &Provenance,
    ) -> Result<()> {
        let pull_id = PullId::from(id.to_owned());
        if store::find::<PullRequest>(&mut *self.pool().acquire().await?, &pull_id)
            .await?
            .is_none()
        {
            return Ok(());
        }
        let mut reviews: Vec<GhReview> = Vec::new();
        let mut threads: Vec<GhThread> = Vec::new();
        let mut vars = ThreadsPage {
            id: id.to_owned(),
            ..ThreadsPage::default()
        };
        let (mut more_reviews, mut more_threads) = (true, true);
        while more_reviews || more_threads {
            let data = self
                .github()
                .graphql::<PullThreadsQuery>(installation, &vars)
                .await?;
            let Some(GhThreadsPage {
                reviews: r,
                review_threads: t,
            }) = data.into_node("PullRequest")?
            else {
                return self.pull_gone(&pull_id, p).await;
            };
            if more_reviews {
                vars.reviews = r.next().map(str::to_owned);
                more_reviews = vars.reviews.is_some();
                reviews.extend(r.nodes.into_iter().flatten());
            }
            if more_threads {
                vars.threads = t.next().map(str::to_owned);
                more_threads = vars.threads.is_some();
                threads.extend(t.nodes.into_iter().flatten());
            }
        }
        for t in &mut threads {
            let mut after = t.comments.next().map(str::to_owned);
            while let Some(cursor) = after {
                let vars = circular_github::queries::ById::page(t.id.as_str(), Some(&cursor));
                let data = self
                    .github()
                    .graphql::<ThreadCommentsQuery>(installation, &vars)
                    .await?;
                let Some(GhThreadComments { comments }) = data.into_node("PullRequestReviewThread")?
                else {
                    break;
                };
                after = comments.next().map(str::to_owned);
                t.comments.nodes.extend(comments.nodes);
            }
        }
        with_retry(self.pool(), |mut tx| {
            let (reviews, threads, pull_id) = (&reviews, &threads, pull_id.clone());
            async move {
                write_threads(&mut tx, &pull_id, reviews, threads, p).await?;
                tx.commit().await
            }
        })
        .await
    }

    // --- The merge queue -----------------------------------------------------------------------

    /// Writes the queue entries of every stored pull request onto `key`'s base branch, since one
    /// leaving moves the rest. `key` is `repo:branch`.
    pub(super) async fn refetch_merge_queue(
        &self,
        installation: u64,
        key: &str,
        p: &Provenance,
    ) -> Result<()> {
        let Some((repo, branch)) = key.split_once(':') else {
            return Ok(());
        };
        let vars = QueueOf {
            id: repo.to_owned(),
            branch: branch.to_owned(),
        };
        let data = self
            .github()
            .graphql::<MergeQueueQuery>(installation, &vars)
            .await?;
        let Some(page) = data.into_node("Repository")? else {
            return Ok(());
        };
        let entries: BTreeMap<PullId, QueueEntry> = page
            .merge_queue
            .iter()
            .flat_map(|q| q.entries.items())
            .filter_map(|e| {
                let pull = PullId::from(e.pull_request.as_ref()?.id.clone());
                let entry = QueueEntry {
                    position: e.position,
                    state: enum_of(&e.state)?,
                    enqueued_at: e.enqueued_at,
                    eta_secs: e.estimated_time_to_merge,
                };
                Some((pull, entry))
            })
            .collect();
        with_retry(self.pool(), |mut tx| {
            let entries = &entries;
            async move {
                const SQL: &str = "SELECT id FROM objects WHERE type = 'pull_request'
                     AND payload->>'repo' = $1 AND payload->'base'->>'name' = $2";
                let ids: Vec<String> = sqlx::query_scalar(SQL)
                    .bind(repo)
                    .bind(branch)
                    .fetch_all(tx.conn())
                    .await?;
                for id in ids {
                    let id = PullId::from(id);
                    let Some(old) = store::lock::<PullRequest>(&mut tx, &id, LockMode::NoKeyUpdate).await?
                    else {
                        continue;
                    };
                    let queue = entries.get(&id).cloned();
                    if old.spec.fields.queue != queue {
                        let mut spec = old.spec.clone();
                        spec.fields.queue = queue;
                        tx.update(&old, &spec, p).await?;
                    }
                }
                tx.commit().await
            }
        })
        .await
    }

    // --- Listings and reconciliation (plan 16 §4.6) ----------------------------------------------

    /// The bootstrap pass of one review repo: every open pull request and those ended within
    /// the window, each refetched with its threads.
    pub(super) async fn refetch_pull_list(
        &self,
        installation: u64,
        repo: &str,
        p: &Provenance,
    ) -> Result<()> {
        let scope = ReviewScope::load(&mut *self.pool().acquire().await?).await?;
        let repo_id = RepoId::from(repo.to_owned());
        let Some(days) = scope.repos().find(|(r, _)| **r == repo_id).map(|(_, d)| d) else {
            return Ok(());
        };
        let since = Utc::now() - TimeDelta::days(i64::from(days));
        self.pull_pass(installation, &repo_id, since, true, p).await?;
        Ok(())
    }

    /// Lists `repo`'s open pull requests and those updated since `since`, and queues a refetch
    /// for each one GitHub changed past the stored copy (or every listed one, with `all`), and
    /// for stored open ones the listing no longer shows. Returns the newest `updatedAt` seen.
    async fn pull_pass(
        &self,
        installation: u64,
        repo: &RepoId,
        since: DateTime<Utc>,
        all: bool,
        p: &Provenance,
    ) -> Result<DateTime<Utc>> {
        // With each, the head of its current revision, to spot missed pushes (plan 16 §4.6).
        const STORED: &str = "SELECT p.id, p.payload->>'state', (p.payload->>'github_updated_at')::timestamptz,
               r.payload->>'head'
             FROM objects p LEFT JOIN objects r ON r.type = 'pull_revision' AND r.id = p.payload->>'revision'
             WHERE p.type = 'pull_request' AND p.payload->>'repo' = $1";
        let mut conn = self.pool().acquire().await?;
        let stored: BTreeMap<String, (String, DateTime<Utc>, Option<String>)> =
            sqlx::query_as::<_, (String, String, DateTime<Utc>, Option<String>)>(STORED)
                .bind(repo.as_str())
                .fetch_all(&mut *conn)
                .await?
                .into_iter()
                .map(|(id, state, at, head)| (id, (state, at, head)))
                .collect();
        let mut newest = since;
        let mut listed_open = BTreeSet::new();
        let mut queue = BTreeSet::new();
        let mut heads = Vec::new();
        for (states, open) in [(vec!["OPEN"], true), (vec!["CLOSED", "MERGED"], false)] {
            let mut after: Option<String> = None;
            'pages: loop {
                let vars = PullsPage {
                    id: repo.as_str().to_owned(),
                    states: states.iter().map(|s| (*s).to_owned()).collect(),
                    after: after.clone(),
                };
                let data = self
                    .github()
                    .graphql::<RepoPullsQuery>(installation, &vars)
                    .await?;
                let Some(page) = data.into_node("Repository")? else {
                    return Ok(newest);
                };
                for stamp in page.pull_requests.items() {
                    if !open && stamp.updated_at < since {
                        break 'pages;
                    }
                    newest = newest.max(stamp.updated_at);
                    if open {
                        listed_open.insert(stamp.id.clone());
                        let recorded = stored.get(&stamp.id).map(|(_, _, head)| head.as_deref());
                        if recorded.is_some_and(|h| h != Some(stamp.head_ref_oid.as_str())) {
                            heads.push((stamp.id.clone(), stamp.head_ref_oid.clone()));
                        }
                    }
                    let changed = stored
                        .get(&stamp.id)
                        .is_none_or(|(_, at, _)| *at < stamp.updated_at);
                    if all || changed {
                        queue.insert(stamp.id.clone());
                    }
                }
                after = page.pull_requests.next().map(str::to_owned);
                if after.is_none() {
                    break;
                }
            }
        }
        for (id, (state, _, _)) in &stored {
            if state == "open" && !listed_open.contains(id) {
                queue.insert(id.clone());
            }
        }
        for id in &queue {
            for kind in [Kind::Pull, Kind::PullThreads] {
                let t = Target::new(kind, id.as_str(), installation, p.clone());
                store::enqueue(&mut conn, &t, NOW).await?;
            }
        }
        let seen = super::revisions::RevisionCause::Seen;
        for (id, head) in &heads {
            super::revisions::enqueue(&mut conn, id, head, &seen, installation, p).await?;
        }
        self.inner.wake.notify_waiters();
        Ok(newest)
    }

    /// The hourly pass over a workspace's review and docs repos (D180), from each repo's
    /// watermark; with `all`, the daily one, which refetches every open pull request.
    pub(super) async fn reconcile_pulls(&self, ws: &WorkspaceId, all: bool) -> Result<()> {
        let mut conn = self.pool().acquire().await?;
        let Some(workspace) = store::find::<Workspace>(&mut conn, ws).await? else {
            return Ok(());
        };
        let repos = workspace.spec.pull_repos();
        if repos.is_empty() {
            return Ok(());
        }
        let installation = workspace.spec.installation_id;
        let p = Provenance::new(FieldSource::Reconcile);
        let mut marks = store::load_state(&mut conn, ws).await?.pull_watermarks;
        drop(conn);
        for (repo, days) in &repos {
            let window = Utc::now() - TimeDelta::days(i64::from(*days));
            let since = match (all, marks.get(repo.as_str())) {
                (false, Some(mark)) => (*mark).max(window),
                _ => window,
            };
            let newest = self.pull_pass(installation, repo, since, all, &p).await?;
            marks.insert(repo.as_str().to_owned(), (newest - OVERLAP).max(since));
        }
        let mut conn = self.pool().acquire().await?;
        let mut state = store::load_state(&mut conn, ws).await?;
        state.pull_watermarks = marks;
        store::save_state(&mut conn, ws, &state).await?;
        Ok(())
    }

    /// Queues the bootstrap of every review and docs repo of `ws` (plan 16 §4.6, D180).
    pub(crate) async fn bootstrap_reviews(&self, ws: &Object<Workspace>) -> Result<()> {
        let repos = ws.spec.pull_repos();
        let p = Provenance::new(FieldSource::Reconcile);
        let mut conn = self.pool().acquire().await?;
        for repo in repos.keys() {
            let t = Target::new(Kind::PullList, repo.as_str(), ws.spec.installation_id, p.clone());
            store::enqueue(&mut conn, &t, NOW).await?;
        }
        self.inner.wake.notify_waiters();
        Ok(())
    }

    /// Deletes stored pull requests nothing keeps: outside every review window and closing no
    /// stored issue. Returns how many went.
    pub(super) async fn collect_pulls(&self) -> Result<usize> {
        let mut conn = self.pool().acquire().await?;
        let scope = ReviewScope::load(&mut conn).await?;
        const ALL: &str = select_objects!("WHERE type = 'pull_request' AND $1 = $1");
        let pulls = store::list::<circular_types::pull::PullHead>(&mut conn, ALL, "").await?;
        let now = Utc::now();
        let mut gone = Vec::new();
        for pull in pulls {
            if scope.includes(&pull.spec, now) || links_stored_issue(&mut conn, &pull.spec.closes).await? {
                continue;
            }
            gone.push(pull.id);
        }
        drop(conn);
        let p = Provenance::new(FieldSource::Reconcile);
        for id in &gone {
            self.pull_gone(id, &p).await?;
        }
        Ok(gone.len())
    }

    /// The pull requests a check signal names, by number in `repo` or by head commit.
    pub(super) async fn pulls_checked(
        conn: &mut PgConnection,
        repo: &str,
        numbers: &[u64],
        sha: Option<&str>,
    ) -> Result<Vec<String>> {
        const SQL: &str = "SELECT id FROM objects WHERE type = 'pull_request' AND payload->>'repo' = $1
             AND ((payload->>'number')::bigint = ANY($2) OR payload->'head'->>'oid' = $3)";
        let numbers: Vec<i64> = numbers.iter().filter_map(|n| i64::try_from(*n).ok()).collect();
        Ok(sqlx::query_scalar(SQL)
            .bind(repo)
            .bind(numbers)
            .bind(sha)
            .fetch_all(conn)
            .await?)
    }
}

/// Deletes a pull request with its reviews, threads, review comments, revisions and
/// conversation comments.
pub(super) async fn delete_pull(tx: &mut Tx, id: &PullId, p: &Provenance) -> Result<()> {
    for c in of_pull::<ReviewComment>(tx.conn(), id).await? {
        store::remove::<ReviewComment>(tx, &c.id, p).await?;
    }
    for t in of_pull::<ReviewThread>(tx.conn(), id).await? {
        store::remove::<ReviewThread>(tx, &t.id, p).await?;
    }
    for r in of_pull::<PullReview>(tx.conn(), id).await? {
        store::remove::<PullReview>(tx, &r.id, p).await?;
    }
    for r in of_pull::<circular_types::PullRevision>(tx.conn(), id).await? {
        store::remove::<circular_types::PullRevision>(tx, &r.id, p).await?;
    }
    for c in comments_of(tx.conn(), id.as_str()).await? {
        store::remove::<Comment>(tx, &c, p).await?;
    }
    super::viewer::remove_of_pull(tx, id, p).await?;
    store::remove::<PullRequest>(tx, id, p).await?;
    Ok(())
}

/// Writes the repo, people, labels and milestone a pull request names.
async fn write_pull_refs(tx: &mut Tx, gh: &GhPull, p: &Provenance) -> Result<()> {
    let repo_id = RepoId::from(gh.repository.id.clone());
    super::write::write_repo(tx, repo_id.clone(), &gh.repository, p).await?;
    let actors = gh
        .author
        .iter()
        .chain(&gh.merged_by)
        .chain(gh.latest_reviews.items().filter_map(|r| r.author.as_ref()))
        .chain(gh.latest_opinionated_reviews.items().filter_map(|r| r.author.as_ref()))
        .chain(gh.auto_merge_request.iter().filter_map(|a| a.enabled_by.as_ref()))
        .chain(gh.timeline_items.items().filter_map(|e| e.actor.as_ref()))
        .cloned()
        .chain(
            gh.review_requests
                .items()
                .filter_map(|r| r.requested_reviewer.as_ref()?.actor()),
        );
    for a in actors {
        if let Some((uid, user)) = map::actor(&a) {
            write_user(tx, uid, user, p).await?;
        }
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
    Ok(())
}

/// Writes one pull request's reviews, threads and comments, deletes stale ones, and updates the
/// head's `latest_reviews` and `threads`.
async fn write_threads(
    tx: &mut Tx,
    pull: &PullId,
    reviews: &[GhReview],
    threads: &[GhThread],
    p: &Provenance,
) -> Result<()> {
    let actors = reviews
        .iter()
        .filter_map(|r| r.author.as_ref())
        .chain(threads.iter().filter_map(|t| t.resolved_by.as_ref()))
        .chain(
            threads
                .iter()
                .flat_map(|t| t.comments.items())
                .filter_map(|c| c.author.as_ref()),
        );
    for a in actors {
        if let Some((uid, user)) = map::actor(a) {
            write_user(tx, uid, user, p).await?;
        }
    }
    let mut keep_reviews = BTreeSet::new();
    let mut summaries = Vec::new();
    for r in reviews {
        let Some(review) = map_review(pull, r) else {
            continue;
        };
        let id = PullReviewId::from(r.id.clone());
        if let Some(author) = &review.author {
            summaries.push(ReviewSummary {
                review: id.clone(),
                author: author.clone(),
                state: review.state,
                commit: review.commit.clone(),
                submitted_at: review.submitted_at,
            });
        }
        keep_reviews.insert(id.clone());
        store::put(tx, id, &review, p).await?;
    }
    let mut keep_threads = BTreeSet::new();
    let mut keep_comments = BTreeSet::new();
    let mut specs = Vec::new();
    for t in threads {
        // The thread first, so a stream delivers it before its comments.
        let thread_id = ThreadId::from(t.id.clone());
        let spec = map_thread(pull, t);
        keep_threads.insert(thread_id.clone());
        store::put(tx, thread_id.clone(), &spec, p).await?;
        specs.push(spec);
        for c in t.comments.items() {
            let id = ReviewCommentId::from(c.id.clone());
            keep_comments.insert(id.clone());
            store::put(tx, id, &map_review_comment(pull, &thread_id, c), p).await?;
        }
    }
    for c in of_pull::<ReviewComment>(tx.conn(), pull).await? {
        if !keep_comments.contains(&c.id) {
            store::remove::<ReviewComment>(tx, &c.id, p).await?;
        }
    }
    for t in of_pull::<ReviewThread>(tx.conn(), pull).await? {
        if !keep_threads.contains(&t.id) {
            store::remove::<ReviewThread>(tx, &t.id, p).await?;
        }
    }
    for r in of_pull::<PullReview>(tx.conn(), pull).await? {
        if !keep_reviews.contains(&r.id) {
            store::remove::<PullReview>(tx, &r.id, p).await?;
        }
    }
    if let Some(old) = store::lock::<PullRequest>(tx, pull, LockMode::NoKeyUpdate).await? {
        let mut spec = old.spec.clone();
        spec.fields.threads = ThreadSummary::of(&specs);
        spec.fields.latest_reviews = ReviewSummary::latest(summaries);
        spec.fields.said = said_on(tx.conn(), pull).await?;
        if spec != old.spec {
            tx.update(&old, &spec, p).await?;
        }
    }
    Ok(())
}

/// When each person last wrote on `pull`, from its stored conversation comments, reviews and
/// review comments (D190).
async fn said_on(conn: &mut PgConnection, pull: &PullId) -> Result<Vec<Said>> {
    const SQL: &str = "SELECT author, max(at) FROM (
           SELECT payload->>'author' AS author, (payload->>'github_created_at')::timestamptz AS at
             FROM objects WHERE type = 'comment' AND payload->'subject'->>'pull' = $1
           UNION ALL SELECT payload->>'author', (payload->>'github_created_at')::timestamptz
             FROM objects WHERE type = 'review_comment' AND payload->>'pull' = $1
           UNION ALL SELECT payload->>'author', (payload->>'submitted_at')::timestamptz
             FROM objects WHERE type = 'pull_review' AND payload->>'pull' = $1) s
         WHERE author IS NOT NULL GROUP BY author ORDER BY author";
    let rows: Vec<(String, DateTime<Utc>)> = sqlx::query_as(SQL).bind(pull.as_str()).fetch_all(conn).await?;
    Ok(rows.into_iter().map(|(user, at)| Said { user: UserId::from(user), at }).collect())
}

/// Recounts the stored pull request's `said` after its conversation changed.
pub(super) async fn update_said(tx: &mut Tx, pull: &PullId, p: &Provenance) -> Result<()> {
    let Some(old) = store::lock::<PullRequest>(tx, pull, LockMode::NoKeyUpdate).await? else {
        return Ok(());
    };
    let said = said_on(tx.conn(), pull).await?;
    if said != old.spec.fields.said {
        let mut spec = old.spec.clone();
        spec.fields.said = said;
        tx.update(&old, &spec, p).await?;
    }
    Ok(())
}

// --- Mappings ------------------------------------------------------------------------------------

/// GitHub's `SCREAMING_CASE` enum value as one of ours in `snake_case`.
pub(super) fn enum_of<T: DeserializeOwned>(s: &str) -> Option<T> {
    serde_json::from_value(serde_json::Value::String(s.to_ascii_lowercase())).ok()
}

fn reviewer(r: &GhReviewer) -> Option<Reviewer> {
    let id = r.id.clone()?;
    Some(if r.typename == "Team" {
        Reviewer::Team {
            id: TeamId::from(id),
            slug: r.slug.clone().unwrap_or_default(),
        }
    } else {
        Reviewer::User(UserId::from(id))
    })
}

fn actor_id(a: Option<&GhActor>) -> Option<UserId> {
    map::actor_id(a?)
}

fn summary(r: &GhReviewStamp) -> Option<ReviewSummary> {
    Some(ReviewSummary {
        review: PullReviewId::from(r.id.clone()),
        author: actor_id(r.author.as_ref())?,
        state: enum_of(&r.state)?,
        commit: r.commit.as_ref().map(|c| c.oid.clone()),
        submitted_at: r.submitted_at.unwrap_or(r.created_at),
    })
}

/// The head's checks from the commit's rollup.
fn checks(rollup: &GhRollup) -> CheckSummary {
    const FAILED: [&str; 7] = [
        "FAILURE",
        "ERROR",
        "TIMED_OUT",
        "CANCELLED",
        "ACTION_REQUIRED",
        "STARTUP_FAILURE",
        "STALE",
    ];
    let mut s = CheckSummary {
        state: match rollup.state.as_str() {
            "SUCCESS" => CheckState::Passing,
            "FAILURE" | "ERROR" => CheckState::Failing,
            _ => CheckState::Pending,
        },
        total: 0,
        failing: 0,
        pending: 0,
        required_failing: 0,
    };
    for c in rollup.contexts.items() {
        s.total += 1;
        let outcome = c
            .conclusion
            .as_deref()
            .or(c.state.as_deref())
            .unwrap_or_default();
        let running = match c.typename.as_str() {
            "CheckRun" => c.status.as_deref() != Some("COMPLETED"),
            _ => matches!(outcome, "PENDING" | "EXPECTED"),
        };
        if running {
            s.pending += 1;
        } else if FAILED.contains(&outcome) {
            s.failing += 1;
            s.required_failing += u32::from(c.is_required == Some(true));
        }
    }
    s.total = s.total.max(rollup.contexts.total_count.unwrap_or(0));
    s
}

/// The head of a pull request. What other writers own (`threads`, revisions) comes from
/// `stored`.
pub(super) fn map_pull(gh: &GhPull, stored: Option<&PullHead>) -> PullHead {
    let ids = |c: &Connection<circular_github::queries::Node>| -> Vec<IssueId> {
        c.items().map(|n| IssueId::from(n.id.clone())).collect()
    };
    let requests = gh
        .review_requests
        .items()
        .filter_map(|r| reviewer(r.requested_reviewer.as_ref()?))
        .map(|who| {
            let asked = gh
                .timeline_items
                .items()
                .filter(|e| e.requested_reviewer.as_ref().and_then(reviewer).as_ref() == Some(&who))
                .max_by_key(|e| e.created_at);
            ReviewRequest {
                reviewer: who,
                requested_at: asked.and_then(|e| e.created_at),
                by: asked.and_then(|e| actor_id(e.actor.as_ref())),
            }
        })
        .collect();
    let latest = ReviewSummary::latest(
        gh.latest_opinionated_reviews
            .items()
            .chain(gh.latest_reviews.items())
            .filter(|r| r.state != "PENDING")
            .filter_map(summary),
    );
    let rollup_commit = gh.commits.items().last().map(|c| &c.commit);
    let rollup = rollup_commit.and_then(|c| c.status_check_rollup.as_ref());
    let state = match gh.state.as_str() {
        "MERGED" => PullState::Merged,
        "CLOSED" => PullState::Closed,
        _ => PullState::Open,
    };
    PullHead {
        repo: RepoId::from(gh.repository.id.clone()),
        number: gh.number,
        title: gh.title.clone(),
        state,
        draft: gh.is_draft,
        author: actor_id(gh.author.as_ref()),
        assignees: gh.assignees.items().map(|u| UserId::from(u.id.clone())).collect(),
        labels: gh
            .labels
            .iter()
            .flat_map(Connection::items)
            .map(|l| LabelId::from(l.id.clone()))
            .collect(),
        milestone: gh
            .milestone
            .as_ref()
            .map(|m| circular_types::MilestoneId::from(m.id.clone())),
        base: BranchTip {
            name: gh.base_ref_name.clone(),
            oid: gh.base_ref_oid.clone(),
        },
        head: HeadRef {
            name: gh.head_ref_name.clone(),
            repo: gh.head_repository.as_ref().map(|r| RepoId::from(r.id.clone())),
            owner: gh.head_repository.as_ref().map(|r| r.owner.login.clone()),
            oid: gh.head_ref_oid.clone(),
        },
        merge_base: stored.and_then(|s| s.merge_base.clone()),
        revision: stored.and_then(|s| s.revision.clone()),
        revisions: stored.map_or(0, |s| s.revisions),
        pushed_at: rollup_commit
            .and_then(|c| c.committed_date)
            .max(stored.filter(|s| s.head.oid == gh.head_ref_oid).and_then(|s| s.pushed_at)),
        docs: stored.map(|s| s.docs.clone()).unwrap_or_default(),
        changed_files: gh.changed_files,
        additions: gh.additions,
        deletions: gh.deletions,
        mergeable: enum_of(&gh.mergeable).unwrap_or(Mergeable::Unknown),
        merge_state: gh.merge_state_status.as_deref().and_then(enum_of),
        review_decision: gh.review_decision.as_deref().and_then(enum_of),
        requests,
        latest_reviews: latest,
        threads: stored.map(|s| s.threads).unwrap_or_default(),
        said: stored.map(|s| s.said.clone()).unwrap_or_default(),
        checks: rollup.map(checks),
        queue: gh.merge_queue_entry.as_ref().and_then(|q| {
            Some(QueueEntry {
                position: q.position,
                state: enum_of(&q.state)?,
                enqueued_at: q.enqueued_at,
                eta_secs: q.estimated_time_to_merge,
            })
        }),
        merge_methods: gh
            .merge_settings
            .map(|m| {
                [
                    (m.merge_commit_allowed, MergeMethod::Merge),
                    (m.squash_merge_allowed, MergeMethod::Squash),
                    (m.rebase_merge_allowed, MergeMethod::Rebase),
                ]
                .into_iter()
                .filter_map(|(allowed, method)| allowed.then_some(method))
                .collect()
            })
            .unwrap_or_default(),
        queue_required: gh.is_merge_queue_enabled,
        auto_merge: gh.auto_merge_request.as_ref().and_then(|a| {
            Some(AutoMerge {
                method: enum_of(&a.merge_method)?,
                enabled_by: actor_id(a.enabled_by.as_ref()),
                enabled_at: a.enabled_at,
            })
        }),
        stack: gh.stack.as_ref().zip(gh.stack_entry.as_ref()).map(|(s, e)| StackPlace {
            stack: s.id.clone(),
            position: e.position,
            size: s.size,
        }),
        closes: ids(&gh.closing_issues_references),
        comment_count: gh.comments.total_count,
        github_created_at: gh.created_at,
        github_updated_at: gh.updated_at,
        closed_at: gh.closed_at,
        merged_at: gh.merged_at,
        merged_by: actor_id(gh.merged_by.as_ref()),
    }
}

/// A submitted review; pending ones are `None`.
fn map_review(pull: &PullId, r: &GhReview) -> Option<PullReview> {
    Some(PullReview {
        pull: pull.clone(),
        author: actor_id(r.author.as_ref()),
        state: enum_of(&r.state)?,
        body: r.body.clone(),
        commit: r.commit.as_ref().map(|c| c.oid.clone()),
        submitted_at: r.submitted_at.unwrap_or(r.created_at),
    })
}

pub(super) fn subject(file: bool, side: Option<&str>, line: Option<u32>, start_side: Option<&str>, start: Option<u32>) -> ThreadSubject {
    let side_of = |s: Option<&str>| s.and_then(enum_of::<Side>).unwrap_or(Side::Right);
    match line {
        Some(line) if !file => ThreadSubject::Line {
            side: side_of(side),
            line,
            start: start.filter(|s| *s != line).map(|l| LineRef {
                side: side_of(start_side.or(side)),
                line: l,
            }),
        },
        _ => ThreadSubject::File,
    }
}

fn map_thread(pull: &PullId, t: &GhThread) -> ReviewThread {
    let file = t.subject_type.as_deref() == Some("FILE");
    let side = t.diff_side.as_deref();
    let start_side = t.start_diff_side.as_deref();
    ReviewThread {
        pull: pull.clone(),
        path: t.path.clone(),
        subject: subject(file, side, t.line, start_side, t.start_line),
        original: subject(file, side, t.original_line, start_side, t.original_start_line),
        original_commit: t
            .comments
            .items()
            .next()
            .and_then(|c| c.original_commit.as_ref())
            .map(|c| c.oid.clone()),
        outdated: t.is_outdated,
        resolved: t.is_resolved,
        resolved_by: actor_id(t.resolved_by.as_ref()),
        comments: t
            .comments
            .items()
            .map(|c| ReviewCommentId::from(c.id.clone()))
            .collect(),
    }
}

fn map_review_comment(pull: &PullId, thread: &ThreadId, c: &GhReviewComment) -> ReviewComment {
    ReviewComment {
        pull: pull.clone(),
        thread: thread.clone(),
        review: c
            .pull_request_review
            .as_ref()
            .map(|r| PullReviewId::from(r.id.clone())),
        author: actor_id(c.author.as_ref()),
        body: c.body.clone(),
        commit: c.commit.as_ref().map(|o| o.oid.clone()),
        minimized: c
            .is_minimized
            .then(|| c.minimized_reason.clone().unwrap_or_default().to_lowercase()),
        github_created_at: c.created_at,
        github_updated_at: c.updated_at,
    }
}

// --- Reads for the API (plan 16 §6.3) ------------------------------------------------------------

/// Checks read through from GitHub, by pull request, with when they were read.
pub(super) type ChecksCache =
    std::sync::Mutex<std::collections::HashMap<PullId, (std::time::Instant, PullChecks)>>;

/// How long a read of a pull request's checks is served again.
const CHECKS_FRESH: Duration = Duration::from_secs(30);

impl SyncEngine {
    /// The head commit's check runs and status contexts, read through with `installation`
    /// and kept for 30 s. A refused read (D161) answers `reviews_not_permitted`.
    pub async fn pull_checks(&self, installation: u64, pull: &PullId) -> Result<PullChecks> {
        if let Some((at, held)) = self.inner.checks.lock().expect("checks lock").get(pull)
            && at.elapsed() < CHECKS_FRESH
        {
            return Ok(held.clone());
        }
        let data = self
            .github()
            .graphql::<PullChecksQuery>(installation, &circular_github::queries::ById::new(pull.as_str()))
            .await?;
        let Some(gh) = data.into_node("PullRequest")? else {
            return Err(crate::error::ServerError::NotFound {
                what: format!("pull request {pull}"),
            });
        };
        let commit = gh.commits.items().last().map(|c| &c.commit);
        let checks = commit
            .and_then(|c| c.status_check_rollup.as_ref())
            .map(|r| r.contexts.items().map(map_check).collect())
            .unwrap_or_default();
        let out = PullChecks {
            head: gh.head_ref_oid,
            checks,
        };
        let mut cache = self.inner.checks.lock().expect("checks lock");
        cache.retain(|_, (at, _)| at.elapsed() < CHECKS_FRESH);
        cache.insert(pull.clone(), (std::time::Instant::now(), out.clone()));
        Ok(out)
    }

    /// Everything a pull request's page loads (plan 16 §6.3), its body refreshed first if
    /// stale. `None` if it isn't stored.
    pub async fn pull_detail(&self, installation: u64, pull: &PullId) -> Result<Option<PullDetail>> {
        if let Err(e) = self.refresh_pull_body(installation, pull).await {
            tracing::warn!(%pull, error = %e, "reading a pull request's body");
        }
        let mut conn = self.pool().acquire().await?;
        let Some(head) = store::find::<PullRequest>(&mut conn, pull).await? else {
            return Ok(None);
        };
        let by_time = |a: &Object<ReviewComment>, b: &Object<ReviewComment>| {
            (a.spec.github_created_at, &a.id).cmp(&(b.spec.github_created_at, &b.id))
        };
        let mut comments = of_pull::<ReviewComment>(&mut conn, pull).await?;
        comments.sort_by(by_time);
        let mut reviews = of_pull::<PullReview>(&mut conn, pull).await?;
        reviews.sort_by(|a, b| (a.spec.submitted_at, &a.id).cmp(&(b.spec.submitted_at, &b.id)));
        let mut revisions = of_pull::<circular_types::PullRevision>(&mut conn, pull).await?;
        revisions.sort_by_key(|r| r.spec.ordinal);
        const CONVERSATION: &str = select_objects!(
            "WHERE type = 'comment' AND payload->'subject'->>'pull' = $1
             ORDER BY payload->>'github_created_at', id"
        );
        let conversation = store::list::<Comment>(&mut conn, CONVERSATION, pull.as_str()).await?;
        Ok(Some(PullDetail {
            pull: head,
            reviews,
            threads: of_pull::<ReviewThread>(&mut conn, pull).await?,
            comments,
            revisions,
            conversation,
        }))
    }
}

fn map_check(c: &GhCheck) -> Check {
    let run = c.typename == "CheckRun";
    let outcome = if run {
        c.conclusion.clone().or_else(|| c.status.clone())
    } else {
        c.state.clone()
    }
    .unwrap_or_default();
    let failing = matches!(
        outcome.as_str(),
        "FAILURE" | "ERROR" | "TIMED_OUT" | "CANCELLED" | "ACTION_REQUIRED" | "STARTUP_FAILURE" | "STALE"
    );
    let pending = if run {
        c.status.as_deref() != Some("COMPLETED")
    } else {
        matches!(outcome.as_str(), "PENDING" | "EXPECTED")
    };
    Check {
        kind: if run { CheckKind::Run } else { CheckKind::Status },
        name: c.name.clone().or_else(|| c.context.clone()).unwrap_or_default(),
        state: if pending {
            CheckState::Pending
        } else if failing {
            CheckState::Failing
        } else {
            CheckState::Passing
        },
        outcome,
        required: c.is_required == Some(true),
        description: c.title.clone().or_else(|| c.description.clone()),
        url: c.details_url.clone().or_else(|| c.target_url.clone()),
        app: c.check_suite.as_ref().and_then(|s| s.app.as_ref()).map(|a| a.name.clone()),
        started_at: c.started_at.or(c.created_at),
        completed_at: c.completed_at,
    }
}

impl SyncEngine {
    /// Checks the App may read each repo's checks, statuses and merge queue, as review needs
    /// (D161). Fails with `reviews_not_permitted` naming the first repo it can't.
    pub async fn check_review_access(&self, installation: u64, repos: &[RepoId]) -> Result<()> {
        for repo in repos {
            let vars = circular_github::queries::ById::new(repo.as_str());
            match self
                .github()
                .graphql::<circular_github::pulls::ReviewAccessQuery>(installation, &vars)
                .await
            {
                Ok(_) => {}
                Err(circular_github::GitHubError::GraphQl { messages, .. })
                    if messages.iter().any(|m| m.contains("Resource not accessible")) =>
                {
                    return Err(crate::error::ServerError::api(
                        circular_types::codes::Code::ReviewsNotPermitted,
                        format!(
                            "the GitHub App can't read checks or the merge queue of repo {repo}; an owner must approve its Checks, Commit statuses and Merge queues permissions"
                        ),
                    ));
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }
}
