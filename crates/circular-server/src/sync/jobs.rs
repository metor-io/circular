//! The wr..chain(moves.iter().map(Self::Move))ap(|i| Self::Patch(i, patch))te-job queue (plan 05 §6.1, D88, D92): bulk patches and every write Circular makes on
//! its own.
//!
//! A job is a `write_job` object, so clients see it on the workspace stream. Workers lease it
//! through `write_job_leases`, as sync leases its targets, so `objects` holds only what clients
//! see.

use std::sync::Arc;
use std::time::Duration;

use circular_github::{GitHubError, Mutation, Secret, Writer};
use circular_types::codes::Code;
use circular_types::schedule::{Change, Shift};
use circular_types::{
    FieldSource, IssueId, IssuePatch, JobFailure, JobKind, JobState, Object, ProjectItem, Provenance, UserId,
    WorkspaceId, WriteJob, WriteJobId,
};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use super::edit::{Target, batch_error, by};
use super::store::{self, select_objects};
use super::{IDLE_POLL, SyncEngine, SyncHandle};
use crate::auth::Auth;
use crate::db::{LockMode, with_retry};
use crate::error::{Result, ServerError};

/// How long a claimed job is held before another worker may take it over.
const LEASE_SECS: f64 = 120.0;
/// Attempts per batch before a transient error fails what is left of the job.
const MAX_ATTEMPTS: u32 = 5;

/// How jobs run: `[server]`'s `write_workers` and `write_batch` (gap-fill 8).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JobConfig {
    pub workers: usize,
    /// Mutations per request in a bulk job.
    pub batch: usize,
    /// The pause between a bulk job's requests, under GitHub's secondary limits on mutations.
    pub pause: Duration,
}

impl Default for JobConfig {
    fn default() -> Self {
        Self {
            workers: 2,
            batch: 20,
            pause: Duration::from_secs(1),
        }
    }
}

/// Whether `e` may pass on its own: a 5xx, a rate limit or no response.
fn transient(e: &ServerError) -> bool {
    match e {
        ServerError::GitHub(g) => matches!(
            g,
            GitHubError::RateLimited { .. }
                | GitHubError::Transport { .. }
                | GitHubError::Http { status: 500.., .. }
        ),
        other => other.is_retryable(),
    }
}

fn failure(issue: Option<&IssueId>, e: &ServerError) -> JobFailure {
    JobFailure {
        issue: issue.cloned(),
        error: e.to_api(),
    }
}

/// How a run of a job ended.
pub(super) enum Outcome {
    /// Every unit ran; the job is finished.
    Finished,
    /// A transient error: try again after the backoff.
    Later,
    /// Canceled between batches.
    Canceled,
}

impl SyncEngine {
    /// Queues a job in `ws`. `requested_by` is `None` for system jobs.
    pub async fn enqueue_job(
        &self,
        ws: &WorkspaceId,
        kind: JobKind,
        requested_by: Option<&UserId>,
    ) -> Result<Object<WriteJob>> {
        let touches = touches(&kind);
        let spec = WriteJob::new(ws.clone(), kind, requested_by.cloned());
        let p = by(requested_by);
        let job = with_retry(self.pool(), |mut tx| {
            let (spec, p, touches) = (&spec, &p, &touches);
            async move {
                let id = WriteJobId::from_ulid(ulid::Ulid::new());
                let job = tx.insert(id, spec, p).await?;
                sqlx::query(
                    "INSERT INTO write_job_leases (job, workspace, issues) VALUES ($1, $2, $3)",
                )
                .bind(job.id.as_str())
                .bind(ws.as_str())
                .bind(touches)
                .execute(tx.conn())
                .await?;
                tx.commit().await?;
                Ok(job)
            }
        })
        .await?;
        self.inner.job_wake.notify_waiters();
        Ok(job)
    }

    /// The job `id` of `ws`.
    pub async fn job(&self, ws: &WorkspaceId, id: &WriteJobId) -> Result<Object<WriteJob>> {
        let mut conn = self.pool().acquire().await?;
        store::find::<WriteJob>(&mut conn, id)
            .await?
            .filter(|j| j.spec.workspace == *ws)
            .ok_or_else(|| ServerError::NotFound {
                what: format!("job {id}"),
            })
    }

    /// Cancels a queued or running job. A running one stops before its next batch.
    pub async fn cancel_job(
        &self,
        ws: &WorkspaceId,
        id: &WriteJobId,
        actor: &UserId,
    ) -> Result<Object<WriteJob>> {
        self.job(ws, id).await?;
        let p = by(Some(actor));
        with_retry(self.pool(), |mut tx| {
            let p = &p;
            async move {
                let old = tx.lock::<WriteJob>(id, LockMode::NoKeyUpdate, None).await?;
                if old.spec.is_finished() {
                    tx.commit().await?;
                    return Ok(old);
                }
                let mut new = old.spec.clone();
                new.state = JobState::Canceled;
                new.finished_at = Some(tx.now);
                let job = tx.update(&old, &new, p).await?;
                sqlx::query("DELETE FROM write_job_leases WHERE job = $1")
                    .bind(id.as_str())
                    .execute(tx.conn())
                    .await?;
                tx.commit().await?;
                Ok(job)
            }
        })
        .await
    }

    /// Requeues a failed job. A bulk patch keeps only its failed issues.
    pub async fn retry_job(
        &self,
        ws: &WorkspaceId,
        id: &WriteJobId,
        actor: &UserId,
    ) -> Result<Object<WriteJob>> {
        self.job(ws, id).await?;
        let p = by(Some(actor));
        let job = with_retry(self.pool(), |mut tx| {
            let p = &p;
            async move {
                let old = tx.lock::<WriteJob>(id, LockMode::NoKeyUpdate, None).await?;
                if old.spec.state != JobState::Failed {
                    return Err(ServerError::api(
                        Code::BadRequest,
                        "only a failed job can be retried",
                    ));
                }
                let mut new = old.spec.clone();
                if let JobKind::Patch { issues, .. } = &mut new.task {
                    let failed: Vec<IssueId> =
                        new.failures.iter().filter_map(|f| f.issue.clone()).collect();
                    // A failure for no issue (a missing token) failed every issue left.
                    if failed.len() == new.failures.len() {
                        issues.retain(|i| failed.contains(i));
                    } else {
                        issues.drain(..(new.done as usize).min(issues.len()));
                        issues.extend(failed);
                    }
                    new.total = u32::try_from(issues.len()).unwrap_or(u32::MAX);
                }
                new.state = JobState::Queued;
                new.done = 0;
                new.failures.clear();
                new.attempts = 0;
                new.finished_at = None;
                let job = tx.update(&old, &new, p).await?;
                sqlx::query(
                    "INSERT INTO write_job_leases (job, workspace, issues) VALUES ($1, $2, $3)
                     ON CONFLICT (job) DO UPDATE SET not_before = now(), leased_until = NULL",
                )
                .bind(id.as_str())
                .bind(ws.as_str())
                .bind(touches(&new.task))
                .execute(tx.conn())
                .await?;
                tx.commit().await?;
                Ok(job)
            }
        })
        .await?;
        self.inner.job_wake.notify_waiters();
        Ok(job)
    }

    /// Starts `config.workers` job workers.
    pub fn spawn_jobs(&self, auth: Arc<Auth>, config: JobConfig) -> SyncHandle {
        let cancel = CancellationToken::new();
        let mut tasks = JoinSet::new();
        for _ in 0..config.workers.max(1) {
            let s = self.clone();
            let c = cancel.clone();
            let auth = auth.clone();
            tasks.spawn(async move { s.job_loop(&auth, config, c).await });
        }
        SyncHandle { cancel, tasks }
    }

    async fn job_loop(&self, auth: &Auth, config: JobConfig, cancel: CancellationToken) {
        loop {
            let woken = self.inner.job_wake.notified();
            match self.claim_job().await {
                Ok(Some(id)) => {
                    if let Err(e) = self.run_job(auth, &id, config).await {
                        tracing::warn!(error = %e, job = %id, "write job failed to run");
                        let _ = self.release_job(&id, Duration::from_secs(5)).await;
                    }
                    continue;
                }
                Ok(None) => {}
                Err(e) => tracing::warn!(error = %e, "claiming a write job failed"),
            }
            tokio::select! {
                () = cancel.cancelled() => return,
                () = woken => {}
                () = tokio::time::sleep(IDLE_POLL) => {}
            }
        }
    }

    /// Runs every due job now, then everything sync queued, until neither is left. Tests use it
    /// in place of the workers.
    pub async fn drain_jobs(&self, auth: &Auth, config: JobConfig) -> Result<()> {
        loop {
            self.drain().await?;
            let Some(id) = self.claim_job().await? else {
                return Ok(());
            };
            self.run_job(auth, &id, config).await?;
        }
    }

    /// Leases the oldest due job that no earlier job's issues overlap, so jobs for one issue
    /// run in creation order.
    async fn claim_job(&self) -> Result<Option<WriteJobId>> {
        const SQL: &str = "UPDATE write_job_leases SET leased_until = now() + make_interval(secs => $1)
             WHERE job = (
               SELECT l.job FROM write_job_leases l
                WHERE l.not_before <= now() AND (l.leased_until IS NULL OR l.leased_until < now())
                  AND NOT EXISTS (SELECT 1 FROM write_job_leases o
                       WHERE (o.created_at, o.job) < (l.created_at, l.job) AND o.issues && l.issues)
                ORDER BY l.created_at, l.job LIMIT 1 FOR UPDATE SKIP LOCKED)
             RETURNING job";
        let id: Option<String> = sqlx::query_scalar(SQL)
            .bind(LEASE_SECS)
            .fetch_optional(self.pool())
            .await?;
        Ok(id.map(WriteJobId::from))
    }

    async fn renew_job(&self, id: &WriteJobId) -> Result<()> {
        sqlx::query(
            "UPDATE write_job_leases SET leased_until = now() + make_interval(secs => $2) WHERE job = $1",
        )
        .bind(id.as_str())
        .bind(LEASE_SECS)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    /// Returns a job to the queue, due after `after`.
    async fn release_job(&self, id: &WriteJobId, after: Duration) -> Result<()> {
        sqlx::query(
            "UPDATE write_job_leases SET leased_until = NULL,
               not_before = now() + make_interval(secs => $2) WHERE job = $1",
        )
        .bind(id.as_str())
        .bind(after.as_secs_f64())
        .execute(self.pool())
        .await?;
        Ok(())
    }

    /// Applies `f` to the stored job and returns the result. `None` if the job is gone.
    pub(super) async fn update_job(
        &self,
        id: &WriteJobId,
        f: impl Fn(&mut WriteJob, chrono::DateTime<chrono::Utc>) + Sync,
    ) -> Result<Option<Object<WriteJob>>> {
        with_retry(self.pool(), |mut tx| {
            let f = &f;
            async move {
                let Some(old) = store::lock::<WriteJob>(&mut tx, id, LockMode::NoKeyUpdate).await?
                else {
                    tx.commit().await?;
                    return Ok(None);
                };
                let mut new = old.spec.clone();
                f(&mut new, tx.now);
                let job = if new == old.spec {
                    old
                } else {
                    let p = by(old.spec.requested_by.as_ref());
                    tx.update(&old, &new, &p).await?
                };
                if job.spec.is_finished() {
                    sqlx::query("DELETE FROM write_job_leases WHERE job = $1")
                        .bind(id.as_str())
                        .execute(tx.conn())
                        .await?;
                }
                tx.commit().await?;
                Ok(Some(job))
            }
        })
        .await
    }

    /// Runs one leased job as far as it gets.
    async fn run_job(&self, auth: &Auth, id: &WriteJobId, config: JobConfig) -> Result<()> {
        let Some(job) = self
            .update_job(id, |j, _| {
                if !j.is_finished() {
                    j.state = JobState::Running;
                }
            })
            .await?
        else {
            sqlx::query("DELETE FROM write_job_leases WHERE job = $1")
                .bind(id.as_str())
                .execute(self.pool())
                .await?;
            return Ok(());
        };
        if job.spec.is_finished() {
            return Ok(());
        }
        let outcome = match &job.spec.task {
            JobKind::Patch { .. } | JobKind::Schedule { .. } => {
                self.run_units(auth, &job, config).await?
            }
            _ => self.run_single(&job).await?,
        };
        match outcome {
            Outcome::Finished => {
                self.update_job(id, |j, now| {
                    j.state = if j.failures.is_empty() {
                        JobState::Done
                    } else {
                        JobState::Failed
                    };
                    j.finished_at = Some(now);
                })
                .await?;
            }
            Outcome::Later => {
                let attempts = self.job(&job.spec.workspace, id).await?.spec.attempts;
                let backoff = Duration::from_secs(2u64.pow(attempts.min(8)));
                self.release_job(id, backoff).await?;
            }
            Outcome::Canceled => {}
        }
        Ok(())
    }

    /// Records a transient error. Past [`MAX_ATTEMPTS`] it fails every unit still to do.
    async fn transient_error(
        &self,
        job: &Object<WriteJob>,
        left: &[IssueId],
        e: &ServerError,
    ) -> Result<Outcome> {
        tracing::info!(error = %e, job = %job.id, "write job will retry");
        let updated = self
            .update_job(&job.id, |j, _| j.attempts += 1)
            .await?
            .ok_or_else(|| ServerError::NotFound {
                what: format!("job {}", job.id),
            })?;
        if updated.spec.attempts < MAX_ATTEMPTS {
            return Ok(Outcome::Later);
        }
        self.update_job(&job.id, |j, _| {
            if left.is_empty() {
                j.failures.push(failure(None, e));
            }
            j.failures.extend(left.iter().map(|i| failure(Some(i), e)));
            j.done = j.total;
        })
        .await?;
        Ok(Outcome::Finished)
    }

    /// A bulk patch or a schedule: batches of units, each batch one request with the
    /// requester's token.
    async fn run_units(
        &self,
        auth: &Auth,
        job: &Object<WriteJob>,
        config: JobConfig,
    ) -> Result<Outcome> {
        let units = Unit::of(&job.spec.task);
        let issues: Vec<IssueId> = units.iter().map(|u| u.issue().clone()).collect();
        let ws = &job.spec.workspace;
        let token: Secret = match &job.spec.requested_by {
            Some(user) => match auth.user_token(user).await {
                Ok(t) => t,
                Err(e) if transient(&e) => {
                    let left = &issues[job.spec.done as usize..];
                    return self.transient_error(job, left, &e).await;
                }
                Err(e) => {
                    self.update_job(&job.id, |j, _| j.failures.push(failure(None, &e)))
                        .await?;
                    return Ok(Outcome::Finished);
                }
            },
            None => {
                let e = ServerError::api(Code::JobFailed, "a bulk edit needs the user who asked for it");
                self.update_job(&job.id, |j, _| j.failures.push(failure(None, &e)))
                    .await?;
                return Ok(Outcome::Finished);
            }
        };
        let p = by(job.spec.requested_by.as_ref());
        let mut done = job.spec.done as usize;
        let mut first = true;
        while done < issues.len() {
            if !first && !config.pause.is_zero() {
                tokio::time::sleep(config.pause).await;
            }
            first = false;
            let current = self.job(ws, &job.id).await?;
            if current.spec.state == JobState::Canceled {
                return Ok(Outcome::Canceled);
            }
            self.renew_job(&job.id).await?;

            // Prepare issues until the batch holds `config.batch` mutations.
            let mut prepared: Vec<(Target, IssuePatch, std::ops::Range<usize>)> = Vec::new();
            let mut mutations: Vec<Mutation> = Vec::new();
            let mut failures = Vec::new();
            let mut taken = 0;
            for unit in &units[done..] {
                if taken > 0 && mutations.len() >= config.batch.max(1) {
                    break;
                }
                taken += 1;
                let issue = unit.issue();
                match self.prepare_unit(ws, unit).await {
                    Ok(None) => {}
                    Ok(Some((t, patch, m))) => {
                        let start = mutations.len();
                        mutations.extend(m);
                        prepared.push((t, patch, start..mutations.len()));
                    }
                    Err(e) if transient(&e) => {
                        return self.transient_error(job, &issues[done..], &e).await;
                    }
                    Err(e) => failures.push(failure(Some(issue), &e)),
                }
            }
            let results = match self
                .github()
                .mutate(Writer::User(&token), &mutations)
                .await
            {
                Ok(r) => r,
                Err(e) => {
                    let e = ServerError::GitHub(e);
                    if transient(&e) {
                        return self.transient_error(job, &issues[done..], &e).await;
                    }
                    failures.extend(prepared.iter().map(|(t, ..)| failure(Some(&t.issue.id), &e)));
                    Vec::new()
                }
            };
            if !results.is_empty() {
                for (t, patch, range) in &prepared {
                    let settled = self
                        .settle(t, patch, &mutations[range.clone()], &results[range.clone()], &p)
                        .await;
                    if let Err(e) = settled {
                        failures.push(failure(Some(&t.issue.id), &e));
                    }
                }
            }
            done += taken;
            let finished = u32::try_from(done).unwrap_or(u32::MAX);
            self.update_job(&job.id, |j, _| {
                j.done = finished;
                j.attempts = 0;
                j.failures.extend(failures.iter().cloned());
            })
            .await?;
        }
        Ok(Outcome::Finished)
    }

    /// A one-unit system job, with the installation token.
    async fn run_single(&self, job: &Object<WriteJob>) -> Result<Outcome> {
        let result = match &job.spec.task {
            JobKind::StatusSync { issue, change } => {
                self.run_status_sync(&job.spec.workspace, issue, change).await
            }
            JobKind::Reassert { item, option } => {
                self.run_reassert(&job.spec.workspace, item, option).await
            }
            JobKind::AutoAdd { issue } => self.run_auto_add(&job.spec.workspace, issue).await,
            JobKind::CreateFields { roles } => {
                return self.run_create_fields(job, roles).await;
            }
            JobKind::Patch { .. } | JobKind::Schedule { .. } => Ok(()),
        };
        match result {
            Ok(()) => {
                self.update_job(&job.id, |j, _| j.done = j.total).await?;
                Ok(Outcome::Finished)
            }
            Err(e) if transient(&e) => self.transient_error(job, &[], &e).await,
            Err(e) => {
                let issue = match &job.spec.task {
                    JobKind::StatusSync { issue, .. } | JobKind::AutoAdd { issue } => Some(issue),
                    _ => None,
                };
                self.update_job(&job.id, |j, _| {
                    j.failures.push(failure(issue, &e));
                    j.done = j.total;
                })
                .await?;
                Ok(Outcome::Finished)
            }
        }
    }

    /// Adds a newly opened issue to the Project, unless something already did (D6).
    async fn run_auto_add(&self, ws: &WorkspaceId, issue: &IssueId) -> Result<()> {
        let mut conn = self.pool().acquire().await?;
        if super::edit::item_for(&mut conn, ws, issue).await?.is_some() {
            return Ok(());
        }
        let Some(workspace) = store::find::<circular_types::Workspace>(&mut conn, ws).await? else {
            return Ok(());
        };
        drop(conn);
        self.add_to_project(&workspace, issue, &Provenance::new(FieldSource::Circular))
            .await?;
        Ok(())
    }

    /// Sends one system mutation and turns a refusal into the error.
    pub(crate) async fn system_write(&self, installation: u64, m: Mutation) -> Result<()> {
        let label = format!("{m:?}");
        let label = label.split([' ', '{', '(']).next().unwrap_or_default().to_owned();
        let results = self
            .github()
            .mutate(Writer::Installation(installation), &[m])
            .await?;
        batch_error(&results, &[label]).map_or(Ok(()), Err)
    }

    /// Deletes finished jobs older than `days` (gap-fill 10).
    pub async fn prune_jobs(&self, days: u32) -> Result<u64> {
        const OLD: &str = select_objects!(
            "WHERE type = 'write_job' AND payload->>'finished_at' IS NOT NULL
               AND (payload->>'finished_at')::timestamptz < now() - make_interval(days => $1::text::int)"
        );
        let old = {
            let mut conn = self.pool().acquire().await?;
            store::list::<WriteJob>(&mut conn, OLD, &days.to_string()).await?
        };
        let p = Provenance::new(FieldSource::Circular);
        let mut n = 0;
        for job in old {
            let removed = with_retry(self.pool(), |mut tx| {
                let (id, p) = (&job.id, &p);
                async move {
                    let r = store::remove::<WriteJob>(&mut tx, id, p).await?;
                    tx.commit().await?;
                    Ok(r)
                }
            })
            .await?;
            n += u64::from(removed);
        }
        Ok(n)
    }

    /// The item for `item`, if it is still stored in `ws`.
    pub(crate) async fn stored_item(
        &self,
        ws: &WorkspaceId,
        item: &circular_types::ProjectItemId,
    ) -> Result<Option<Object<ProjectItem>>> {
        let mut conn = self.pool().acquire().await?;
        Ok(store::find::<ProjectItem>(&mut conn, item)
            .await?
            .filter(|i| i.spec.workspace == *ws))
    }
}

/// The ids a job touches, for ordering: its issues, or its item for a reassertion.
fn touches(kind: &JobKind) -> Vec<String> {
    match kind {
        JobKind::Patch { issues, .. } => issues.iter().map(|i| i.as_str().to_owned()).collect(),
        JobKind::StatusSync { issue, .. } | JobKind::AutoAdd { issue } => {
            vec![issue.as_str().to_owned()]
        }
        JobKind::Reassert { item, .. } => vec![item.as_str().to_owned()],
        JobKind::CreateFields { .. } => Vec::new(),
        JobKind::Schedule { change, moves } => std::iter::once(change.issue())
            .chain(moves.iter().map(|m| &m.issue))
            .map(|i| i.as_str().to_owned())
            .collect(),
    }
}

/// One issue's write in a bulk patch or a schedule job.
pub(super) enum Unit<'a> {
    /// A bulk patch's patch on one of its issues.
    Patch(&'a IssueId, &'a IssuePatch),
    /// A schedule's move.
    Move(&'a Shift),
    /// A schedule's change, made a patch against the issue as it stands when the unit runs.
    Change(&'a Change),
}

impl<'a> Unit<'a> {
    /// The units of `task`, in the order they are written: for a schedule, the change, then
    /// each move.
    fn of(task: &'a JobKind) -> Vec<Self> {
        match task {
            JobKind::Patch { issues, patch } => issues
                .iter()
                .map(|i| Self::Patch(i, patch))
                .collect(),
            JobKind::Schedule { change, moves } => std::iter::once(Self::Change(change))
                .chain(moves.iter().map(Self::Move))
                .collect(),
            _ => Vec::new(),
        }
    }

    /// The issue the unit writes.
    pub(super) fn issue(&self) -> &'a IssueId {
        match self {
            Self::Patch(issue, _) => issue,
            Self::Move(m) => &m.issue,
            Self::Change(change) => change.issue(),
        }
    }
}
