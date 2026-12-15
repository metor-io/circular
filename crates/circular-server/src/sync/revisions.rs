//! Pull request revisions (plan 16 §4.3): the `pull_revision` writer, which records one head of
//! a pull request with its merge base and files, and on first sight rebuilds the revisions the
//! pull request had before Circular saw it.
//!
//! A revision is derived: everything in it comes from GitHub's compare API, `pulls/{n}/files`,
//! `BlobsAt` and the timeline, so a rebuild may renumber reconstructed ones (gap-fill 2).

use std::collections::BTreeMap;
use std::time::Duration;

use chrono::{DateTime, Utc};
use circular_github::RevisionCause as SignalCause;
use circular_github::pulls::{
    BlobRef, GhCompare, GhFileChange, GhPullHistory, MAX_PULL_FILES, PullHistoryQuery,
};
use circular_types::diff::Generated;
use circular_types::pull::{FileStatus, Hunk, RevisionFile, RevisionKind};
use circular_types::{
    Object, Provenance, PullId, PullRequest, PullRevision, Repo, RepoId, RevisionId, UserId,
};
use sqlx::PgConnection;

use super::pulls::{enum_of, of_pull};
use super::store::{self, Kind, Target};
use super::SyncEngine;
use crate::db::{LockMode, Tx, with_retry};
use crate::error::Result;

/// Why a revision target runs, as its `previous` column carries it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RevisionCause {
    /// A push from `before`: a `Push` if `before` is an ancestor of the new head, else a
    /// `ForcePush`.
    Push { before: String },
    /// The base branch changed.
    BaseChanged,
    /// A new head seen by a refetch or reconciliation, with no delivery behind it: compared
    /// with the current revision's head, or the first revision.
    Seen,
}

impl RevisionCause {
    /// The marker a base change stores in `previous`; a push stores its `before` oid.
    const BASE: &'static str = "base";

    fn parse(previous: Option<&str>) -> Self {
        match previous {
            Some(Self::BASE) => Self::BaseChanged,
            Some(before) => Self::Push {
                before: before.to_owned(),
            },
            None => Self::Seen,
        }
    }

    fn previous(&self) -> Option<String> {
        match self {
            Self::Push { before } => Some(before.clone()),
            Self::BaseChanged => Some(Self::BASE.to_owned()),
            Self::Seen => None,
        }
    }
}

impl From<SignalCause> for RevisionCause {
    fn from(c: SignalCause) -> Self {
        match c {
            SignalCause::Push { before } => Self::Push { before },
            SignalCause::BaseChanged => Self::BaseChanged,
        }
    }
}

/// The target that records `head` of `pull`.
pub(crate) fn target(pull: &str, head: &str, cause: &RevisionCause, installation: u64, p: &Provenance) -> Target {
    let t = Target::new(Kind::PullRevision, format!("{pull}:{head}"), installation, p.clone());
    match cause.previous() {
        Some(prev) => t.with_previous(prev),
        None => t,
    }
}

/// Queues `head` of `pull` to be recorded now.
pub(crate) async fn enqueue(
    conn: &mut PgConnection,
    pull: &str,
    head: &str,
    cause: &RevisionCause,
    installation: u64,
    p: &Provenance,
) -> Result<()> {
    store::enqueue(conn, &target(pull, head, cause, installation, p), Duration::ZERO).await
}

/// What the revision of one head holds, read from GitHub before it is written.
#[derive(Clone, Debug)]
struct Reading {
    head: String,
    base_tip: String,
    merge_base: String,
    files: Vec<RevisionFile>,
    truncated: bool,
    kind: RevisionKind,
    observed_at: DateTime<Utc>,
}

/// What a pull request's revisions read from GitHub need.
struct Ctx<'a> {
    installation: u64,
    repo: &'a RepoId,
    /// `owner/name`.
    full_name: String,
    pull: &'a PullRequest,
}

impl SyncEngine {
    /// Records `head` of a pull request (plan 16 §4.3). `key` is `pull:head`.
    pub(super) async fn refetch_revision(
        &self,
        installation: u64,
        key: &str,
        previous: Option<&str>,
        p: &Provenance,
    ) -> Result<()> {
        let Some((pull, head)) = key.split_once(':') else {
            return Ok(());
        };
        let pull_id = PullId::from(pull.to_owned());
        let cause = RevisionCause::parse(previous);
        let mut conn = self.pool().acquire().await?;
        let Some(stored) = store::find::<PullRequest>(&mut conn, &pull_id).await? else {
            return Ok(());
        };
        let Some(repo) = store::find::<Repo>(&mut conn, &stored.spec.fields.repo).await? else {
            return Ok(());
        };
        let revisions = of_pull::<PullRevision>(&mut conn, &pull_id).await?;
        drop(conn);
        let ctx = Ctx {
            installation,
            repo: &stored.spec.fields.repo,
            full_name: repo.spec.full_name(),
            pull: &stored.spec,
        };

        // A force push back to an old head is that old revision again.
        if cause != RevisionCause::BaseChanged && revisions.iter().any(|r| r.spec.head == head) {
            return self.write_revisions(&pull_id, Vec::new(), p).await.map(drop);
        }

        let mut readings = Vec::new();
        if revisions.is_empty() {
            readings = self.reconstruct(&ctx, &pull_id, head).await?;
        }
        let kind = match &cause {
            RevisionCause::BaseChanged => RevisionKind::BaseChanged,
            RevisionCause::Push { before } => self.push_kind(&ctx, before, head).await?,
            RevisionCause::Seen => {
                let current = stored
                    .spec
                    .fields
                    .revision
                    .as_ref()
                    .and_then(|id| revisions.iter().find(|r| &r.id == id))
                    .or_else(|| revisions.iter().max_by_key(|r| r.spec.ordinal));
                match current {
                    Some(c) => self.push_kind(&ctx, &c.spec.head, head).await?,
                    None => RevisionKind::Opened,
                }
            }
        };
        match self.read_revision(&ctx, head, kind, Utc::now()).await? {
            Some(r) => readings.push(r),
            None => {
                tracing::warn!(pull, head, "GitHub no longer serves the head; no revision recorded");
                return Ok(());
            }
        }
        let pushed_by = matches!(kind, RevisionKind::Push | RevisionKind::ForcePush)
            .then(|| p.actor.clone())
            .flatten();
        let written = self
            .write_revisions(&pull_id, readings.into_iter().map(|r| (r, pushed_by.clone())).collect(), p)
            .await?;
        for files in &written {
            if let Err(e) = self.prefetch_blobs(installation, ctx.repo, files).await {
                tracing::warn!(pull, error = %e, "prefetching blobs");
            }
        }
        Ok(())
    }

    /// `Push` if `before` is an ancestor of `after`, else `ForcePush`; a commit GitHub no longer
    /// serves counts as rewritten.
    async fn push_kind(&self, ctx: &Ctx<'_>, before: &str, after: &str) -> Result<RevisionKind> {
        let cmp = self
            .github()
            .compare(ctx.installation, &ctx.full_name, before, after)
            .await?;
        Ok(match cmp.map(|c| c.status) {
            Some(s) if s == "ahead" || s == "identical" => RevisionKind::Push,
            _ => RevisionKind::ForcePush,
        })
    }

    /// The revisions a pull request had before Circular saw it: the heads force pushes
    /// replaced and the commits reviews were submitted on, oldest commit first (gap-fill 8).
    /// Commits GitHub no longer serves are skipped.
    async fn reconstruct(&self, ctx: &Ctx<'_>, pull: &PullId, head: &str) -> Result<Vec<Reading>> {
        let mut heads: BTreeMap<String, DateTime<Utc>> = BTreeMap::new();
        let mut after: Option<String> = None;
        loop {
            let vars = circular_github::queries::ById::page(pull.as_str(), after.as_deref());
            let data = self
                .github()
                .graphql::<PullHistoryQuery>(ctx.installation, &vars)
                .await?;
            let Some(GhPullHistory { timeline_items }) = data.into_node("PullRequest")? else {
                return Ok(Vec::new());
            };
            for item in timeline_items.items() {
                let commit = match item.typename.as_str() {
                    "HeadRefForcePushedEvent" => item.before_commit.as_ref(),
                    "PullRequestReview" if item.state.as_deref() != Some("PENDING") => item.commit.as_ref(),
                    _ => None,
                };
                if let Some(c) = commit.filter(|c| c.oid != head) {
                    heads.entry(c.oid.clone()).or_insert(c.committed_date);
                }
            }
            after = timeline_items.next().map(str::to_owned);
            if after.is_none() {
                break;
            }
        }
        let mut by_date: Vec<(DateTime<Utc>, String)> = heads.into_iter().map(|(oid, at)| (at, oid)).collect();
        by_date.sort();
        let mut out = Vec::new();
        for (at, oid) in by_date {
            match self.read_revision(ctx, &oid, RevisionKind::Reconstructed, at).await? {
                Some(r) => out.push(r),
                None => tracing::info!(%pull, commit = oid, "GitHub no longer serves an old head; skipped"),
            }
        }
        Ok(out)
    }

    /// Reads one head's merge base and files: the compare API, `pulls/{n}/files` past its
    /// limit for the current head, base blobs and sizes by `BlobsAt`, hunks from the patches
    /// and generated files from the root `.gitattributes`. `None` if GitHub no longer serves
    /// the head.
    async fn read_revision(
        &self,
        ctx: &Ctx<'_>,
        head: &str,
        kind: RevisionKind,
        observed_at: DateTime<Utc>,
    ) -> Result<Option<Reading>> {
        let gh = self.github();
        let fields = &ctx.pull.fields;
        let Some(cmp) = gh
            .compare(ctx.installation, &ctx.full_name, &fields.base.name, head)
            .await?
        else {
            return Ok(None);
        };
        let current = head == fields.head.oid;
        let cut = cmp.files.len() >= GhCompare::MAX_FILES;
        let (changes, truncated) = if current && (cut || (cmp.files.len() as u64) < u64::from(fields.changed_files)) {
            let files = gh.pull_files(ctx.installation, &ctx.full_name, fields.number).await?;
            let truncated = files.len() >= MAX_PULL_FILES;
            (files, truncated)
        } else {
            (cmp.files, cut)
        };
        let merge_base = cmp.merge_base_commit.sha;

        // Base blobs by path at the merge base, head blobs by oid, for ids, sizes and binary.
        let mut refs = Vec::with_capacity(changes.len() * 2);
        for f in &changes {
            let status = status(f);
            refs.push((status != FileStatus::Added).then(|| BlobRef::Path {
                commit: merge_base.clone(),
                path: f.previous_filename.clone().unwrap_or_else(|| f.filename.clone()),
            }));
            refs.push(head_blob(f, status).map(BlobRef::Oid));
        }
        let wanted: Vec<BlobRef> = refs.iter().flatten().cloned().collect();
        let mut found = gh
            .blobs_at(ctx.installation, ctx.repo.as_str(), &wanted, false)
            .await?
            .into_iter();
        let resolved: Vec<_> = refs
            .iter()
            .map(|r| r.as_ref().and_then(|_| found.next().flatten()))
            .collect();
        let attributes = gh
            .blobs_at(
                ctx.installation,
                ctx.repo.as_str(),
                &[BlobRef::Path {
                    commit: head.to_owned(),
                    path: ".gitattributes".into(),
                }],
                true,
            )
            .await?
            .pop()
            .flatten()
            .and_then(|b| b.text)
            .unwrap_or_default();
        let generated = Generated::new(&attributes);

        let files = changes
            .iter()
            .zip(resolved.chunks(2))
            .map(|(f, blobs)| {
                let status = status(f);
                let (base, head) = (blobs[0].as_ref(), blobs[1].as_ref());
                RevisionFile {
                    path: f.filename.clone(),
                    previous_path: f.previous_filename.clone(),
                    status,
                    base_blob: base.map(|b| b.oid.clone()),
                    head_blob: head.map(|b| b.oid.clone()).or_else(|| head_blob(f, status)),
                    additions: f.additions,
                    deletions: f.deletions,
                    size: base.map_or(0, |b| b.byte_size).max(head.map_or(0, |b| b.byte_size)),
                    binary: [base, head].into_iter().flatten().any(|b| b.is_binary == Some(true)),
                    generated: generated.is_generated(&f.filename),
                    hunks: f.patch.as_deref().map(Hunk::parse_patch),
                }
            })
            .collect();
        Ok(Some(Reading {
            head: head.to_owned(),
            base_tip: cmp.base_commit.sha,
            merge_base,
            files,
            truncated,
            kind,
            observed_at,
        }))
    }

    /// Writes `readings`, in order, as revisions of `pull` in one transaction, then points the
    /// pull request at its current revision: the one whose head is the pull request's head,
    /// else the last one written. A reading whose head exists is skipped, unless it is a base
    /// change, which records the new merge base on it. Returns each written revision's files.
    async fn write_revisions(
        &self,
        pull: &PullId,
        readings: Vec<(Reading, Option<UserId>)>,
        p: &Provenance,
    ) -> Result<Vec<Vec<RevisionFile>>> {
        with_retry(self.pool(), |mut tx| {
            let readings = &readings;
            async move {
                let written = write_revisions(&mut tx, pull, readings, p).await?;
                tx.commit().await?;
                Ok(written)
            }
        })
        .await
    }
}

async fn write_revisions(
    tx: &mut Tx,
    pull: &PullId,
    readings: &[(Reading, Option<UserId>)],
    p: &Provenance,
) -> Result<Vec<Vec<RevisionFile>>> {
    // The pull request first: it serializes writers of its revisions.
    let Some(old) = store::lock::<PullRequest>(tx, pull, LockMode::NoKeyUpdate).await? else {
        return Ok(Vec::new());
    };
    let mut all: Vec<Object<PullRevision>> = of_pull::<PullRevision>(tx.conn(), pull).await?;
    let mut next = all.iter().map(|r| r.spec.ordinal).max().unwrap_or(0) + 1;
    let mut written = Vec::new();
    let mut last = None;
    for (r, pushed_by) in readings {
        match all.iter().position(|o| o.spec.head == r.head) {
            Some(at) if r.kind == RevisionKind::BaseChanged => {
                let held = &all[at];
                let mut spec = held.spec.clone();
                spec.base_tip = r.base_tip.clone();
                spec.merge_base = r.merge_base.clone();
                spec.files = r.files.clone();
                spec.truncated = r.truncated;
                if spec.merge_base != held.spec.merge_base {
                    spec.kind = RevisionKind::BaseChanged;
                }
                if spec != held.spec {
                    let locked = tx.lock::<PullRevision>(&held.id, LockMode::NoKeyUpdate, None).await?;
                    all[at] = tx.update(&locked, &spec, p).await?;
                    written.push(spec.files);
                }
                last = Some(all[at].id.clone());
            }
            Some(at) => last = Some(all[at].id.clone()),
            None => {
                let spec = PullRevision {
                    pull: pull.clone(),
                    ordinal: next,
                    head: r.head.clone(),
                    base_tip: r.base_tip.clone(),
                    merge_base: r.merge_base.clone(),
                    kind: r.kind,
                    pushed_by: pushed_by.clone(),
                    observed_at: r.observed_at,
                    files: r.files.clone(),
                    truncated: r.truncated,
                };
                next += 1;
                let id = RevisionId::from_ulid(ulid::Ulid::new());
                let o = tx.insert(id, &spec, p).await?;
                last = Some(o.id.clone());
                written.push(spec.files);
                all.push(o);
            }
        }
    }
    let current = all
        .iter()
        .find(|r| r.spec.head == old.spec.fields.head.oid)
        .or_else(|| last.as_ref().and_then(|id| all.iter().find(|r| &r.id == id)))
        .or_else(|| old.spec.fields.revision.as_ref().and_then(|id| all.iter().find(|r| &r.id == id)));
    let mut spec = old.spec.clone();
    spec.fields.revisions = u32::try_from(all.len()).unwrap_or(u32::MAX);
    if let Some(c) = current {
        spec.fields.revision = Some(c.id.clone());
        spec.fields.merge_base = Some(c.spec.merge_base.clone());
        spec.fields.docs = circular_types::pull::DocChange::of(&c.spec.files);
        // A push seen as it happened dates the head better than its commit date, which a
        // push of older commits predates (D190).
        let pushed = matches!(c.spec.kind, RevisionKind::Push | RevisionKind::ForcePush);
        if pushed && c.spec.head == old.spec.fields.head.oid {
            spec.fields.pushed_at = spec.fields.pushed_at.max(Some(c.spec.observed_at));
        }
    }
    if spec != old.spec {
        tx.update(&old, &spec, p).await?;
    }
    Ok(written)
}

fn status(f: &GhFileChange) -> FileStatus {
    enum_of(&f.status).unwrap_or(FileStatus::Modified)
}

/// The head blob GitHub named, unless the file is gone from the head.
fn head_blob(f: &GhFileChange, status: FileStatus) -> Option<String> {
    (status != FileStatus::Removed)
        .then(|| f.sha.clone())
        .flatten()
        .filter(|s| !s.is_empty() && s.bytes().any(|b| b != b'0'))
}
