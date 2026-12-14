//! The blob cache (plan 16 §4.5, D153): `git_blobs`, filled when a revision is written and on
//! demand, read by the blob routes, and pruned daily.
//!
//! Blobs are immutable and content-addressed, and the table is derived: it holds only what
//! GitHub holds and may be truncated at will. Rows are keyed by the repo a blob was read
//! through, so a read can't reach a blob through a repo the workspace doesn't cover.

use std::collections::BTreeSet;

use circular_github::pulls::{BlobRef, GhBlob};
use circular_types::api::BlobAt;
use circular_types::diff::{READ_BYTES, STORE_BYTES, is_binary};
use circular_types::pull::RevisionFile;
use circular_types::{Repo, RepoId};

use super::{SyncEngine, store};
use crate::error::Result;

/// A revision prefetches the blobs of at most this many files, in path order (plan 16 §4.5).
pub const PREFETCH_FILES: usize = 300;
/// Rows unread this long are pruned, unless an open pull request's recent revision names them.
const UNREAD_DAYS: i32 = 30;
/// An open pull request's latest revisions whose blobs pruning keeps: the current one and the
/// two before it.
const KEEP_REVISIONS: i64 = 3;

/// A blob's contents, from the cache or GitHub.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Blob {
    pub oid: String,
    pub size: u64,
    pub binary: bool,
    /// The bytes; `None` over [`READ_BYTES`], which is never read.
    pub bytes: Option<Vec<u8>>,
}

#[derive(sqlx::FromRow)]
struct BlobRow {
    oid: String,
    size: i32,
    is_binary: bool,
    bytes: Vec<u8>,
}

impl From<BlobRow> for Blob {
    fn from(r: BlobRow) -> Self {
        Self {
            oid: r.oid,
            size: u64::try_from(r.size).unwrap_or(0),
            binary: r.is_binary,
            bytes: Some(r.bytes),
        }
    }
}

impl SyncEngine {
    /// Stores the base and head blobs of `files` the cache lacks: the first
    /// [`PREFETCH_FILES`] in path order that are text, not generated and at most
    /// [`STORE_BYTES`]. Returns how many it stored.
    pub(super) async fn prefetch_blobs(
        &self,
        installation: u64,
        repo: &RepoId,
        files: &[RevisionFile],
    ) -> Result<usize> {
        let mut by_path: Vec<&RevisionFile> = files.iter().collect();
        by_path.sort_by(|a, b| a.path.cmp(&b.path));
        let wanted: BTreeSet<String> = by_path
            .into_iter()
            .take(PREFETCH_FILES)
            .filter(|f| !f.binary && !f.generated && f.size <= STORE_BYTES)
            .flat_map(|f| f.base_blob.iter().chain(&f.head_blob).cloned())
            .collect();
        let have = self.stored_oids(repo, &wanted).await?;
        let missing: Vec<String> = wanted.into_iter().filter(|o| !have.contains(o)).collect();
        if missing.is_empty() {
            return Ok(0);
        }
        let read = self.read_blobs(installation, repo, &missing).await?;
        Ok(read.iter().filter(|(_, b)| b.is_some()).count())
    }

    /// The oids among `oids` the cache holds for `repo`.
    async fn stored_oids(&self, repo: &RepoId, oids: &BTreeSet<String>) -> Result<BTreeSet<String>> {
        const SQL: &str = "SELECT oid FROM git_blobs WHERE repo = $1 AND oid = ANY($2)";
        let oids: Vec<&str> = oids.iter().map(String::as_str).collect();
        let found: Vec<String> = sqlx::query_scalar(SQL)
            .bind(repo.as_str())
            .bind(oids)
            .fetch_all(self.pool())
            .await?;
        Ok(found.into_iter().collect())
    }

    /// The cached blobs among `oids`, marking them read at most hourly.
    pub async fn stored_blobs(&self, repo: &RepoId, oids: &[String]) -> Result<Vec<Blob>> {
        const READ: &str = "SELECT oid, size, is_binary, bytes FROM git_blobs WHERE repo = $1 AND oid = ANY($2)";
        const TOUCH: &str = "UPDATE git_blobs SET read_at = now()
             WHERE repo = $1 AND oid = ANY($2) AND read_at < now() - interval '1 hour'";
        let rows: Vec<BlobRow> = sqlx::query_as(READ)
            .bind(repo.as_str())
            .bind(oids)
            .fetch_all(self.pool())
            .await?;
        if !rows.is_empty() {
            let found: Vec<&str> = rows.iter().map(|r| r.oid.as_str()).collect();
            sqlx::query(TOUCH)
                .bind(repo.as_str())
                .bind(found)
                .execute(self.pool())
                .await?;
        }
        Ok(rows.into_iter().map(Blob::from).collect())
    }

    /// Reads `oids` from GitHub through `repo`, [`GitHub::BLOBS_PER_CALL`] at a time, and stores
    /// those at most [`STORE_BYTES`]. Text GraphQL cut short, and binary blobs, are read by
    /// REST. Answers in the order of `oids`; `None` for a blob the repo doesn't have.
    ///
    /// [`GitHub::BLOBS_PER_CALL`]: circular_github::GitHub::BLOBS_PER_CALL
    pub async fn read_blobs(
        &self,
        installation: u64,
        repo: &RepoId,
        oids: &[String],
    ) -> Result<Vec<(String, Option<Blob>)>> {
        let refs: Vec<BlobRef> = oids.iter().cloned().map(BlobRef::Oid).collect();
        let found = self
            .github()
            .blobs_at(installation, repo.as_str(), &refs, true)
            .await?;
        let mut full_name = None;
        let mut out = Vec::with_capacity(oids.len());
        for (oid, gh) in oids.iter().zip(found) {
            let blob = match gh {
                None => None,
                Some(gh) => self.complete(installation, repo, &mut full_name, gh).await?,
            };
            if let Some(b) = &blob {
                self.store_blob(repo, b).await?;
            }
            out.push((oid.clone(), blob));
        }
        Ok(out)
    }

    /// A blob's bytes from what `BlobsAt` said: its text, or a REST read when the text was cut
    /// short or the blob is binary. Over [`READ_BYTES`], nothing is read.
    async fn complete(
        &self,
        installation: u64,
        repo: &RepoId,
        full_name: &mut Option<String>,
        gh: GhBlob,
    ) -> Result<Option<Blob>> {
        let binary = gh.is_binary == Some(true);
        if gh.byte_size > READ_BYTES {
            return Ok(Some(Blob {
                oid: gh.oid,
                size: gh.byte_size,
                binary,
                bytes: None,
            }));
        }
        let text = gh.text.filter(|_| gh.is_truncated != Some(true) && !binary);
        let bytes = match text {
            Some(t) => t.into_bytes(),
            None => {
                if full_name.is_none() {
                    let mut conn = self.pool().acquire().await?;
                    *full_name = store::find::<Repo>(&mut conn, repo)
                        .await?
                        .map(|r| r.spec.full_name());
                }
                let Some(name) = full_name.as_deref() else {
                    return Ok(None);
                };
                match self.github().git_blob(installation, name, &gh.oid).await? {
                    Some(b) => b,
                    None => return Ok(None),
                }
            }
        };
        Ok(Some(Blob {
            oid: gh.oid,
            size: gh.byte_size,
            binary: binary || is_binary(&bytes),
            bytes: Some(bytes),
        }))
    }

    async fn store_blob(&self, repo: &RepoId, b: &Blob) -> Result<()> {
        const SQL: &str = "INSERT INTO git_blobs (repo, oid, size, is_binary, bytes)
             VALUES ($1, $2, $3, $4, $5) ON CONFLICT (repo, oid) DO NOTHING";
        let Some(bytes) = b.bytes.as_ref().filter(|_| b.size <= STORE_BYTES) else {
            return Ok(());
        };
        sqlx::query(SQL)
            .bind(repo.as_str())
            .bind(&b.oid)
            .bind(i32::try_from(b.size).unwrap_or(i32::MAX))
            .bind(b.binary)
            .bind(bytes)
            .execute(self.pool())
            .await?;
        Ok(())
    }

    /// One blob, from the cache or read through. `None` if the repo doesn't have it.
    pub async fn blob(&self, installation: u64, repo: &RepoId, oid: &str) -> Result<Option<Blob>> {
        let oids = [oid.to_owned()];
        if let Some(b) = self.stored_blobs(repo, &oids).await?.pop() {
            return Ok(Some(b));
        }
        Ok(self.read_blobs(installation, repo, &oids).await?.pop().and_then(|(_, b)| b))
    }

    /// The blob `path` had at `commit`, for an outdated thread's original file (plan 16 §6.3).
    pub async fn blob_at(
        &self,
        installation: u64,
        repo: &RepoId,
        commit: &str,
        path: &str,
    ) -> Result<Option<BlobAt>> {
        let r = BlobRef::Path {
            commit: commit.to_owned(),
            path: path.to_owned(),
        };
        let found = self
            .github()
            .blobs_at(installation, repo.as_str(), &[r], false)
            .await?
            .pop()
            .flatten();
        Ok(found.map(|b| BlobAt {
            oid: b.oid,
            size: b.byte_size,
            binary: b.is_binary == Some(true),
        }))
    }

    /// Deletes blobs unread for 30 days, unless an open pull request's current revision or one
    /// of the two before it names them (plan 16 §4.5). Returns how many went.
    pub async fn prune_blobs(&self) -> Result<u64> {
        const KEPT: &str = "SELECT pr.payload->>'repo', f->>'base_blob', f->>'head_blob'
             FROM objects pr
             JOIN objects r ON r.type = 'pull_revision' AND r.payload->>'pull' = pr.id
             CROSS JOIN LATERAL jsonb_array_elements(r.payload->'files') f
             WHERE pr.type = 'pull_request' AND pr.payload->>'state' = 'open'
               AND (r.payload->>'ordinal')::bigint > (
                 SELECT max((x.payload->>'ordinal')::bigint) FROM objects x
                 WHERE x.type = 'pull_revision' AND x.payload->>'pull' = pr.id) - $1";
        const PRUNE: &str = "DELETE FROM git_blobs
             WHERE read_at < now() - make_interval(days => $1)
               AND (repo, oid) NOT IN (SELECT * FROM unnest($2::text[], $3::text[]))";
        let rows: Vec<(String, Option<String>, Option<String>)> = sqlx::query_as(KEPT)
            .bind(KEEP_REVISIONS)
            .fetch_all(self.pool())
            .await?;
        let mut keep: BTreeSet<(String, String)> = BTreeSet::new();
        for (repo, base, head) in rows {
            for oid in base.into_iter().chain(head) {
                keep.insert((repo.clone(), oid));
            }
        }
        let (repos, oids): (Vec<String>, Vec<String>) = keep.into_iter().unzip();
        let done = sqlx::query(PRUNE)
            .bind(UNREAD_DAYS)
            .bind(repos)
            .bind(oids)
            .execute(self.pool())
            .await?;
        Ok(done.rows_affected())
    }
}
