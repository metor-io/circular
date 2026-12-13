//! Documents (plan 14 §3): the mirror of each docs repo's pinned Markdown files at its default
//! branch, and the reviews and drafts of files being edited.

use std::collections::{BTreeMap, BTreeSet};

use circular_github::files::GhTreeEntry;
use circular_types::document::{Document, DocsConfig};
use circular_types::{DocumentId, FieldSource, Object, Provenance, RepoId, Workspace};
use sqlx::PgConnection;

use super::SyncEngine;
use super::store::{self, Kind, Target};
use crate::db::Tx;
use crate::error::Result;
use crate::live::files::{self, FileAt, RepoHead};

const BY_REPO: &str = store::select_objects!(
    "WHERE type = 'document' AND payload->>'repo' = $1 ORDER BY id"
);

const FILE_DOCS: &str = store::select_objects!(
    "WHERE type = 'doc' AND payload->'target'->>'repo' = $1 ORDER BY id"
);

/// Every workspace's docs settings for `repo`, merged: what any of them pins is mirrored.
fn merged(workspaces: &[Object<Workspace>], repo: &RepoId) -> Option<DocsConfig> {
    let mut folders = Vec::new();
    let mut covered = false;
    for w in workspaces {
        let Some(d) = w.spec.docs.as_ref().filter(|d| d.covers(repo)) else {
            continue;
        };
        covered = true;
        folders.extend(d.repos[repo].iter().cloned());
    }
    covered.then(|| DocsConfig {
        enabled: true,
        repos: BTreeMap::from([(repo.clone(), folders)]),
    })
}

/// The pinned Markdown files of a tree.
fn pinned<'a>(tree: &'a [GhTreeEntry], config: &DocsConfig, repo: &RepoId) -> Vec<&'a GhTreeEntry> {
    tree.iter()
        .filter(|e| e.kind == "blob" && Document::is_markdown(&e.path) && config.pinned(repo, &e.path))
        .collect()
}

/// The documents mirrored for `repo`, by path.
pub(crate) async fn by_path(conn: &mut PgConnection, repo: &RepoId) -> Result<BTreeMap<String, Object<Document>>> {
    let docs = store::list::<Document>(conn, BY_REPO, repo.as_str()).await?;
    Ok(docs.into_iter().map(|d| (d.spec.path.clone(), d)).collect())
}

impl SyncEngine {
    /// Brings `repo`'s documents up to GitHub: the mirror of its pinned files, the reviews of
    /// files being edited, and their drafts.
    pub(super) async fn refetch_docs(&self, installation: u64, repo: &str, p: &Provenance) -> Result<()> {
        let repo = RepoId::from(repo.to_owned());
        let mut conn = self.pool().acquire().await?;
        let workspaces = store::workspaces(&mut conn).await?;
        let config = merged(&workspaces, &repo);
        let existing = by_path(&mut conn, &repo).await?;
        drop(conn);
        let Some(config) = config else {
            // No workspace documents the repo any more.
            return self.drop_documents(existing.into_values().collect(), p).await;
        };
        let head = match files::repo_head(self.github(), &mut *self.pool().acquire().await?, &repo).await {
            Ok(h) => RepoHead { installation, ..h },
            Err(crate::error::ServerError::NotFound { .. }) => return Ok(()),
            Err(e) => return Err(e),
        };
        self.mirror(&repo, &head, &config, existing, p).await?;
        self.refresh_drafts(&repo, &head).await
    }

    /// Rewrites the mirror of `repo` at the default branch's head.
    async fn mirror(
        &self,
        repo: &RepoId,
        head: &RepoHead,
        config: &DocsConfig,
        mut existing: BTreeMap<String, Object<Document>>,
        p: &Provenance,
    ) -> Result<()> {
        let tree = self.github().tree(head.installation, &head.full_name, &head.head).await?;
        if tree.truncated {
            tracing::warn!(%repo, "the repository's tree is too large to list whole; some documents may be missing");
        }
        let mut changed = Vec::new();
        for entry in pinned(&tree.tree, config, repo) {
            let old = existing.remove(&entry.path);
            if old.as_ref().is_some_and(|o| o.spec.blob == entry.sha) {
                continue;
            }
            let size = entry.size;
            let read = match size as usize <= circular_types::document::MAX_FILE_BYTES {
                true => self.github().read_file(head.installation, &head.full_name, &head.head, &entry.path).await?,
                false => None,
            };
            let (text, style, read_only) = FileAt::parse(read.as_ref().and_then(|f| f.bytes.as_deref()), size);
            let doc = Document {
                repo: repo.clone(),
                path: entry.path.clone(),
                title: Document::title_of(&text, &entry.path),
                blob: entry.sha.clone(),
                commit: head.head.clone(),
                size,
                style,
                read_only,
                updated_by: p.actor.clone().filter(|_| p.source == FieldSource::Circular),
                changed_at: chrono::Utc::now(),
            };
            let id = old.map_or_else(|| DocumentId::from_ulid(ulid::Ulid::new()), |o| o.id);
            changed.push((id, doc, text));
        }
        let mut tx = Tx::begin(self.pool()).await?;
        for (id, doc, text) in &changed {
            store::put(&mut tx, id.clone(), doc, p).await?;
            sqlx::query(
                "INSERT INTO document_text (document, blob, text) VALUES ($1, $2, $3)
                 ON CONFLICT (document) DO UPDATE SET blob = excluded.blob, text = excluded.text",
            )
            .bind(id.as_str())
            .bind(&doc.blob)
            .bind(text)
            .execute(tx.conn())
            .await?;
        }
        for gone in existing.values() {
            tx.delete(gone, p).await?;
            sqlx::query("DELETE FROM document_text WHERE document = $1")
                .bind(gone.id.as_str())
                .execute(tx.conn())
                .await?;
        }
        tx.commit().await
    }

    async fn drop_documents(&self, docs: Vec<Object<Document>>, p: &Provenance) -> Result<()> {
        if docs.is_empty() {
            return Ok(());
        }
        let mut tx = Tx::begin(self.pool()).await?;
        for d in &docs {
            tx.delete(d, p).await?;
            sqlx::query("DELETE FROM document_text WHERE document = $1")
                .bind(d.id.as_str())
                .execute(tx.conn())
                .await?;
        }
        tx.commit().await
    }

    /// Refreshes every file draft of `repo`: its review's state, and GitHub's text where it
    /// moved.
    async fn refresh_drafts(&self, repo: &RepoId, head: &RepoHead) -> Result<()> {
        let Some(live) = self.live() else { return Ok(()) };
        let docs = {
            let mut conn = self.pool().acquire().await?;
            store::list::<circular_types::live::Doc>(&mut conn, FILE_DOCS, repo.as_str()).await?
        };
        for doc in docs {
            if doc.spec.session.is_none() && !doc.spec.review.as_ref().is_some_and(|r| r.open()) {
                continue;
            }
            if let Err(e) = live.refresh_file(self.github(), head, &doc).await {
                tracing::warn!(error = %e, doc = %doc.id, "refreshing a file draft failed");
            }
        }
        Ok(())
    }

    /// Queues a docs refetch of `repos`, read with `installation`.
    pub async fn enqueue_docs<'a>(
        &self,
        installation: u64,
        repos: impl IntoIterator<Item = &'a RepoId>,
        p: &Provenance,
    ) -> Result<()> {
        let mut conn = self.pool().acquire().await?;
        for repo in repos {
            let t = Target::new(Kind::Docs, repo.as_str(), installation, p.clone());
            store::enqueue(&mut conn, &t, std::time::Duration::ZERO).await?;
        }
        Ok(())
    }

    /// Queues a docs refetch of every repo with mirrored documents that no workspace covers
    /// any more, so their mirror goes.
    pub(super) async fn enqueue_orphan_docs(&self, workspaces: &[Object<Workspace>]) -> Result<()> {
        let mut conn = self.pool().acquire().await?;
        let repos: Vec<String> =
            sqlx::query_scalar("SELECT DISTINCT payload->>'repo' FROM objects WHERE type = 'document'")
                .fetch_all(&mut *conn)
                .await?;
        let covered: BTreeSet<&str> = workspaces
            .iter()
            .filter_map(|w| w.spec.docs.as_ref().filter(|d| d.enabled))
            .flat_map(|d| d.repos.keys().map(RepoId::as_str))
            .collect();
        let p = Provenance::new(FieldSource::Reconcile);
        for repo in repos.iter().filter(|r| !covered.contains(r.as_str())) {
            let t = Target::new(Kind::Docs, repo.as_str(), 0, p.clone());
            store::enqueue(&mut conn, &t, std::time::Duration::ZERO).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_pinned_markdown_is_mirrored() {
        let repo = RepoId::from("R_1".to_owned());
        let config = DocsConfig {
            enabled: true,
            repos: BTreeMap::from([(repo.clone(), vec!["docs".to_owned()])]),
        };
        let entry = |path: &str, kind: &str| GhTreeEntry {
            path: path.into(),
            kind: kind.into(),
            sha: "s".into(),
            size: 1,
        };
        let tree = vec![
            entry("docs", "tree"),
            entry("docs/a.md", "blob"),
            entry("docs/b.png", "blob"),
            entry("docs/deep/c.markdown", "blob"),
            entry("README.md", "blob"),
            entry("docsx/d.md", "blob"),
        ];
        let paths: Vec<&str> = pinned(&tree, &config, &repo).iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, ["docs/a.md", "docs/deep/c.markdown"]);
    }
}
