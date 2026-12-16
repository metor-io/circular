//! Search (plan 06): the index of issue, pull request and document text and vectors, and
//! hybrid queries over it.
//!
//! `Tx` marks issues and pull requests dirty when they or their comments change (plan 16 §10).
//! The indexer rebuilds their documents a moment later. Queries rank full text and vectors, fuse them with reciprocal rank
//! fusion, and apply the query language's filters, the same code the GUI runs (D94).

mod docs;
mod embed;

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use chrono::NaiveDate;
use circular_types::api::{
    HitTarget, IssueHead, MatchedBy, SearchHit, SearchResults, Section, SnapshotLine, Snippet,
    SnippetSource,
};
use circular_types::codes::Code;
use circular_types::query::{Context, Map, Query, Resolved};
use circular_types::{
    CommentId, Document, DocumentId, IssueId, Label, Milestone, Object, ProjectItem, PullHead, PullId, Repo,
    User, UserId, Workspace, WorkspaceId,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;

pub use embed::{DIM, Embedder};

use crate::error::{Result, ServerError};

/// How long an issue stays dirty before it is indexed, so a burst of edits is indexed once.
const DEBOUNCE_SECS: f64 = 2.0;
/// Issues indexed per round.
const BATCH: i64 = 32;
/// How often the indexer looks for dirty issues.
const POLL: Duration = Duration::from_secs(1);
/// Candidates taken from each ranked list (gap-fill 2).
const CANDIDATES: i64 = 200;
/// Reciprocal rank fusion's constant.
const RRF_K: f64 = 60.0;
/// How much a meaning list's ranks count against a text list's (D192): a hit found by
/// meaning alone ranks below one its words found at the same place.
const MEANING_WEIGHT: f64 = 0.5;
/// Snippet highlight markers, swapped for byte ranges.
const START: char = '\u{1}';
const STOP: char = '\u{2}';

/// The index entries a workspace's search covers: its board's issues and the pull requests
/// in its replica. Binds the workspace as `$1`; the entry is `d`.
macro_rules! subjects_in {
    () => {
        concat!(
            "((d.kind = 'issue' AND d.issue IN (
                SELECT payload->>'issue' FROM objects WHERE type = 'project_item' AND workspace = $1))
              OR (d.kind = 'pull' AND d.issue IN (SELECT id FROM objects WHERE ",
            crate::replica::pulls_in!(),
            ")))"
        )
    };
}

/// `[server.search]` (plan 06 §6).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SearchConfig {
    /// bge-small-en-v1.5's files (D93). Without it, search is full text only. `circular serve`
    /// falls back to `CIRCULAR_MODEL_DIR`, which the dev shell sets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_dir: Option<PathBuf>,
}

/// The search index and queries. Cheap to clone.
#[derive(Clone, Debug)]
pub struct Search {
    pool: PgPool,
    embedder: Option<Arc<Embedder>>,
    /// GitHub's web host, whose issue links documents reference.
    github_host: Arc<str>,
}

/// A dirty issue claimed for indexing, with the mark it was claimed at.
struct Claimed {
    issue: String,
    since: chrono::DateTime<chrono::Utc>,
}

impl Search {
    /// Search over `pool`, with vectors from `embedder` if there is one.
    pub fn new(pool: PgPool, embedder: Option<Embedder>) -> Self {
        Self {
            pool,
            embedder: embedder.map(Arc::new),
            github_host: Arc::from("github.com"),
        }
    }

    /// Reads issue links on `host`, such as a GHES host, in documents.
    #[must_use]
    pub fn with_github_host(mut self, host: &str) -> Self {
        self.github_host = Arc::from(host);
        self
    }

    /// Loads the model `config` names, if it names one. An unreadable model is
    /// `model_invalid`, and the server doesn't start (D93).
    pub fn from_config(pool: PgPool, config: &SearchConfig) -> Result<Self> {
        let embedder = config
            .model_dir
            .as_deref()
            .map(Embedder::load)
            .transpose()?;
        Ok(Self::new(pool, embedder))
    }

    /// Whether vector search is on.
    pub fn semantic(&self) -> bool {
        self.embedder.is_some()
    }

    /// Marks every issue embedded by another model dirty, so a model change reindexes all
    /// (D34). Run once at startup.
    pub async fn check_model(&self) -> Result<u64> {
        let Some(e) = &self.embedder else {
            return Ok(0);
        };
        let n = sqlx::query(
            "INSERT INTO search_dirty (issue)
             SELECT issue FROM search_docs WHERE model IS DISTINCT FROM $1
             ON CONFLICT DO NOTHING",
        )
        .bind(e.name())
        .execute(&self.pool)
        .await?
        .rows_affected();
        let docs = sqlx::query(
            "INSERT INTO search_dirty_docs (document)
             SELECT DISTINCT document FROM search_sections WHERE model IS DISTINCT FROM $1
             ON CONFLICT DO NOTHING",
        )
        .bind(e.name())
        .execute(&self.pool)
        .await?
        .rows_affected();
        Ok(n + docs)
    }

    /// Indexes dirty issues until `cancel` fires.
    pub async fn run(self, cancel: CancellationToken) {
        match self.check_model().await {
            Ok(0) => {}
            Ok(n) => tracing::info!(issues = n, "the embedding model changed; reindexing"),
            Err(e) => tracing::warn!(error = %e, "checking the index's model failed"),
        }
        loop {
            let issues = self.index_round(DEBOUNCE_SECS).await;
            let docs = self.index_docs_round(DEBOUNCE_SECS).await;
            match (issues, docs) {
                (Ok(0), Ok(0)) => {}
                (Ok(_), Ok(_)) => continue,
                (Err(e), _) | (_, Err(e)) => tracing::warn!(error = %e, "indexing failed"),
            }
            tokio::select! {
                () = cancel.cancelled() => return,
                () = tokio::time::sleep(POLL) => {}
            }
        }
    }

    /// Indexes every dirty issue now, ignoring the debounce. Tests use it in place of the
    /// indexer.
    pub async fn index_now(&self) -> Result<()> {
        while self.index_round(0.0).await? + self.index_docs_round(0.0).await? > 0 {}
        Ok(())
    }

    /// Indexes one batch of issues dirty for at least `debounce` seconds. Returns how many.
    async fn index_round(&self, debounce: f64) -> Result<usize> {
        let claimed: Vec<(String, chrono::DateTime<chrono::Utc>)> = sqlx::query_as(
            "SELECT issue, since FROM search_dirty
              WHERE since <= now() - make_interval(secs => $1)
              ORDER BY since LIMIT $2",
        )
        .bind(debounce)
        .bind(BATCH)
        .fetch_all(&self.pool)
        .await?;
        let claimed: Vec<Claimed> = claimed
            .into_iter()
            .map(|(issue, since)| Claimed { issue, since })
            .collect();
        if claimed.is_empty() {
            return Ok(0);
        }
        let ids: Vec<String> = claimed.iter().map(|c| c.issue.clone()).collect();
        // An issue's text is its prose; a pull request's, its body, read lazily (gap-fill 9).
        let texts: Vec<(String, String, String, String, String)> = sqlx::query_as(
            "SELECT i.id, CASE i.type WHEN 'issue' THEN 'issue' ELSE 'pull' END,
                    coalesce(i.payload->>'title', ''),
                    coalesce(CASE i.type WHEN 'issue' THEN i.payload->>'prose'
                                         ELSE i.payload->>'body' END, ''),
                    coalesce((SELECT string_agg(c.payload->>'body', E'\n\n'
                                ORDER BY c.payload->>'github_created_at' DESC)
                              FROM objects c
                             WHERE c.type = 'comment'
                               AND (c.payload->'subject'->>'issue' = i.id
                                    OR c.payload->'subject'->>'pull' = i.id)), '')
               FROM objects i WHERE i.type IN ('issue', 'pull_request') AND i.id = ANY($1)",
        )
        .bind(&ids)
        .fetch_all(&self.pool)
        .await?;
        let stored: HashMap<String, (Option<Vec<u8>>, Option<String>)> =
            sqlx::query_as::<_, (String, Option<Vec<u8>>, Option<String>)>(
                "SELECT issue, text_hash, model FROM search_docs WHERE issue = ANY($1)",
            )
            .bind(&ids)
            .fetch_all(&self.pool)
            .await?
            .into_iter()
            .map(|(i, h, m)| (i, (h, m)))
            .collect();

        // Embed what changed, in one blocking batch.
        let mut docs = Vec::new();
        let mut to_embed = Vec::new();
        for (id, kind, title, prose, comments) in &texts {
            let (hash, text) = match &self.embedder {
                Some(e) => {
                    let text = e.truncate(&format!("{title}\n\n{prose}\n\n{comments}"));
                    (Some(Sha256::digest(text.as_bytes()).to_vec()), Some(text))
                }
                None => (None, None),
            };
            let same = self.embedder.as_ref().is_some_and(|e| {
                stored
                    .get(id)
                    .is_some_and(|(h, m)| *h == hash && m.as_deref() == Some(e.name()))
            });
            if let (Some(text), false) = (text, same) {
                to_embed.push((docs.len(), text));
            }
            docs.push((id, kind, title, prose, comments, hash, same));
        }
        let mut vectors: HashMap<usize, String> = HashMap::new();
        if let Some(e) = &self.embedder
            && !to_embed.is_empty()
        {
            let e = e.clone();
            let texts: Vec<String> = to_embed.iter().map(|(_, t)| t.clone()).collect();
            let out = tokio::task::spawn_blocking(move || {
                texts
                    .chunks(16)
                    .map(|c| e.embed(c))
                    .collect::<Result<Vec<_>>>()
            })
            .await
            .map_err(|e| ServerError::Model(e.to_string()))??;
            for ((at, _), v) in to_embed.iter().zip(out.into_iter().flatten()) {
                vectors.insert(*at, embed::literal(&v));
            }
        }

        let model = self.embedder.as_ref().map(|e| e.name());
        let mut tx = self.pool.begin().await?;
        for (at, (id, kind, title, prose, comments, hash, same)) in docs.iter().enumerate() {
            // An unchanged embedding is kept by leaving its columns alone.
            if *same {
                sqlx::query(
                    "UPDATE search_docs SET indexed_at = now(),
                       tsv = setweight(to_tsvector('english', $2), 'A')
                          || setweight(to_tsvector('english', $3), 'B')
                          || setweight(to_tsvector('english', $4), 'C')
                     WHERE issue = $1",
                )
                .bind(id.as_str())
                .bind(title.as_str())
                .bind(prose.as_str())
                .bind(comments.as_str())
                .execute(&mut *tx)
                .await?;
                continue;
            }
            sqlx::query(
                "INSERT INTO search_docs (issue, tsv, embedding, text_hash, model, kind)
                 VALUES ($1, setweight(to_tsvector('english', $2), 'A')
                          || setweight(to_tsvector('english', $3), 'B')
                          || setweight(to_tsvector('english', $4), 'C'), $5::vector, $6, $7, $8)
                 ON CONFLICT (issue) DO UPDATE SET tsv = excluded.tsv, indexed_at = now(),
                   embedding = excluded.embedding, text_hash = excluded.text_hash,
                   model = excluded.model",
            )
            .bind(id.as_str())
            .bind(title.as_str())
            .bind(prose.as_str())
            .bind(comments.as_str())
            .bind(vectors.get(&at))
            .bind(hash.as_deref())
            .bind(model)
            .bind(kind.as_str())
            .execute(&mut *tx)
            .await?;
        }
        // Issues and pull requests that are gone lose their documents.
        sqlx::query(
            "DELETE FROM search_docs d WHERE d.issue = ANY($1)
               AND NOT EXISTS (SELECT 1 FROM objects o
                                WHERE o.type IN ('issue', 'pull_request') AND o.id = d.issue)",
        )
        .bind(&ids)
        .execute(&mut *tx)
        .await?;
        // A mark that moved on while indexing stays, and is indexed again.
        for c in &claimed {
            sqlx::query("DELETE FROM search_dirty WHERE issue = $1 AND since = $2")
                .bind(&c.issue)
                .bind(c.since)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(claimed.len())
    }

    /// Runs `q` in `ws` for `me`. `after` pages a filter-only query by board position.
    pub async fn search(
        &self,
        ws: &WorkspaceId,
        q: &str,
        me: Option<&UserId>,
        today: NaiveDate,
        limit: usize,
        after: Option<&str>,
    ) -> Result<SearchResults> {
        let invalid = |e: circular_types::query::QueryError| ServerError::Api {
            code: Code::QueryInvalid,
            message: e.message.clone(),
            details: serde_json::json!({"range": [e.range.start, e.range.end]}),
        };
        let query = Query::parse(q).map_err(invalid)?;
        let tables = Tables::load(&self.pool, ws).await?;
        let ctx = tables.context(me, today);
        let resolved = query.resolve(&ctx).map_err(invalid)?;
        let semantic = self.semantic();
        let limit = limit.clamp(1, 500);

        // The issue's item in this workspace, for filters and the boundary (D29).
        let item_of: HashMap<&IssueId, &Object<ProjectItem>> =
            tables.items.values().map(|i| (&i.spec.issue, i)).collect();
        let passes = |id: &IssueId| {
            let (Some(item), Some(issue)) = (item_of.get(id), tables.issues.get(id)) else {
                return false;
            };
            resolved.matches(id, &issue.spec, &item.spec)
        };

        // Documents the Docs section covers that pass the filters (plan 14 §7.4).
        let docs_pass = |id: &DocumentId| {
            tables
                .documents
                .get(id)
                .is_some_and(|d| resolved.matches_document(&d.spec.repo))
        };
        // Pull requests in the workspace's replica that pass (plan 16 §10).
        let pull_passes = |id: &PullId| tables.pulls.get(id).is_some_and(|p| resolved.matches_pull(&p.spec));
        let passes_key = |k: &Key| match k {
            Key::Issue(id) => passes(id),
            Key::Pull(id) => pull_passes(id),
            Key::Document(id) => docs_pass(id),
        };

        if !query.has_text() && resolved.documents_only() {
            let mut docs: Vec<&Object<Document>> =
                tables.documents.values().filter(|d| docs_pass(&d.id)).collect();
            docs.sort_by_key(|d| d.spec.title.to_lowercase());
            let hits = docs
                .into_iter()
                .take(limit)
                .map(|d| SearchHit {
                    target: HitTarget::Document {
                        document: d.id.clone(),
                        section: Section { headings: Vec::new(), offset: 0 },
                    },
                    score: 0.0,
                    matched: MatchedBy::Filter,
                    snippet: None,
                })
                .collect();
            return Ok(SearchResults { hits, semantic });
        }
        if !query.has_text() && resolved.pulls_only() {
            // Pull requests have no board position: the latest updated first, unpaged.
            let mut pulls: Vec<&Object<PullHead>> =
                tables.pulls.values().filter(|p| pull_passes(&p.id)).collect();
            pulls.sort_by(|a, b| {
                (b.spec.github_updated_at, &a.id).cmp(&(a.spec.github_updated_at, &b.id))
            });
            let hits = pulls
                .into_iter()
                .take(if after.is_some() { 0 } else { limit })
                .map(|p| SearchHit {
                    target: HitTarget::Pull { pull: p.id.clone() },
                    score: 0.0,
                    matched: MatchedBy::Filter,
                    snippet: None,
                })
                .collect();
            return Ok(SearchResults { hits, semantic });
        }
        if !query.has_text() {
            let mut items: Vec<&Object<ProjectItem>> = tables
                .items
                .values()
                .filter(|i| after.is_none_or(|a| i.spec.position.as_str() > a))
                .filter(|i| passes(&i.spec.issue))
                .collect();
            items.sort_by(|a, b| a.spec.position.cmp(&b.spec.position));
            let hits = items
                .into_iter()
                .take(limit)
                .map(|i| SearchHit {
                    target: HitTarget::Issue { issue: i.spec.issue.clone() },
                    score: 0.0,
                    matched: MatchedBy::Filter,
                    snippet: None,
                })
                .collect();
            return Ok(SearchResults { hits, semantic });
        }

        let vector = self.query_vector(&query.text).await?;
        let issue_text = self.text_candidates(ws, &query.text).await?;
        let issue_meaning = match &vector {
            Some(v) => self.vector_candidates(ws, v).await?,
            None => Vec::new(),
        };
        let doc_text = self.doc_text_candidates(ws, &query.text).await?;
        let doc_meaning = match &vector {
            Some(v) => self.doc_vector_candidates(ws, v).await?,
            None => Vec::new(),
        };
        let as_keys = |hits: &[docs::SectionHit]| -> Vec<Key> { hits.iter().map(|h| Key::Document(h.document.clone())).collect() };
        let lists = [
            (issue_text, true),
            (issue_meaning, false),
            (as_keys(&doc_text), true),
            (as_keys(&doc_meaning), false),
        ];
        // A document's section: its best by text, else by meaning.
        let mut sections: HashMap<&DocumentId, &docs::SectionHit> = HashMap::new();
        for h in doc_meaning.iter().chain(&doc_text) {
            sections.insert(&h.document, h);
        }
        let hits = fuse(&resolved, &lists, &passes_key, limit);
        let texty = |h: &&SearchHit| matches!(h.matched, MatchedBy::Text | MatchedBy::Both);
        let issues: Vec<String> = hits
            .iter()
            .filter(texty)
            .filter_map(|h| match &h.target {
                HitTarget::Issue { issue } => Some(issue.as_str().to_owned()),
                HitTarget::Pull { pull } => Some(pull.as_str().to_owned()),
                HitTarget::Document { .. } => None,
            })
            .collect();
        let mut snippets = self.snippets(&issues, &query.text).await?;
        let doc_hits: Vec<&docs::SectionHit> = hits
            .iter()
            .filter(texty)
            .filter_map(|h| match &h.target {
                HitTarget::Document { document, .. } => sections.get(document).copied(),
                HitTarget::Issue { .. } | HitTarget::Pull { .. } => None,
            })
            .collect();
        snippets.extend(self.section_snippets(&doc_hits, &query.text).await?);
        let hits = hits
            .into_iter()
            .map(|mut h| {
                if let HitTarget::Document { document, section } = &mut h.target
                    && let Some(s) = sections.get(document)
                {
                    *section = s.section.clone();
                }
                let key = match &h.target {
                    HitTarget::Issue { issue } => issue.as_str(),
                    HitTarget::Pull { pull } => pull.as_str(),
                    HitTarget::Document { document, .. } => document.as_str(),
                };
                h.snippet = snippets.remove(key);
                h
            })
            .collect();
        Ok(SearchResults { hits, semantic })
    }

    /// Full-text candidates in `ws`, issues and pull requests, best first.
    async fn text_candidates(&self, ws: &WorkspaceId, text: &str) -> Result<Vec<Key>> {
        const SQL: &str = concat!(
            "SELECT d.issue, d.kind FROM search_docs d, websearch_to_tsquery('english', $2) q
              WHERE d.tsv @@ q AND ", subjects_in!(), "
              ORDER BY ts_rank_cd(d.tsv, q) DESC, d.issue LIMIT $3"
        );
        let rows: Vec<(String, String)> = sqlx::query_as(SQL)
            .bind(ws.as_str())
            .bind(text)
            .bind(CANDIDATES)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.into_iter().map(Key::from).collect())
    }

    /// The embedder's similarity floor for vector candidates.
    fn floor(&self) -> f64 {
        self.embedder.as_ref().map_or(1.0, |e| e.floor())
    }

    /// The query's embedding as a vector literal, without a model `None`.
    async fn query_vector(&self, text: &str) -> Result<Option<String>> {
        let Some(e) = self.embedder.clone() else {
            return Ok(None);
        };
        let text = text.to_owned();
        let v = tokio::task::spawn_blocking(move || e.embed_query(&text))
            .await
            .map_err(|e| ServerError::Model(e.to_string()))??;
        Ok(Some(embed::literal(&v)))
    }

    /// Vector candidates in `ws` near `v` above the similarity floor, nearest first.
    async fn vector_candidates(&self, ws: &WorkspaceId, v: &str) -> Result<Vec<Key>> {
        const SQL: &str = concat!(
            "SELECT d.issue, d.kind, -(d.embedding <#> $2::vector)::float8 AS sim FROM search_docs d
              WHERE d.embedding IS NOT NULL AND ", subjects_in!(), "
              ORDER BY d.embedding <#> $2::vector LIMIT $3"
        );
        let rows: Vec<(String, String, f64)> = sqlx::query_as(SQL)
            .bind(ws.as_str())
            .bind(v)
            .bind(CANDIDATES)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows
            .into_iter()
            .filter(|(_, _, sim)| *sim >= self.floor())
            .map(|(id, kind, _)| Key::from((id, kind)))
            .collect())
    }

    /// The best-matching passage of each issue or pull request: its title, prose or body, or a
    /// conversation comment.
    async fn snippets(&self, issues: &[String], text: &str) -> Result<HashMap<String, Snippet>> {
        if issues.is_empty() {
            return Ok(HashMap::new());
        }
        let rows: Vec<(String, String, Option<String>, String)> = sqlx::query_as(
            "WITH q AS (SELECT websearch_to_tsquery('english', $2) AS q),
             src AS (
               SELECT id AS issue, 0 AS ord, 'title' AS kind, NULL::text AS comment,
                      coalesce(payload->>'title', '') AS body
                 FROM objects WHERE type IN ('issue', 'pull_request') AND id = ANY($1)
               UNION ALL
               SELECT id, 1, 'body', NULL,
                      coalesce(CASE type WHEN 'issue' THEN payload->>'prose' ELSE payload->>'body' END, '')
                 FROM objects WHERE type IN ('issue', 'pull_request') AND id = ANY($1)
               UNION ALL
               SELECT coalesce(payload->'subject'->>'issue', payload->'subject'->>'pull'), 2, 'comment', id,
                      coalesce(payload->>'body', '')
                 FROM objects WHERE type = 'comment'
                  AND (payload->'subject'->>'issue' = ANY($1) OR payload->'subject'->>'pull' = ANY($1))),
             ranked AS (
               SELECT src.*, row_number() OVER (PARTITION BY issue
                        ORDER BY ts_rank_cd(to_tsvector('english', body), q.q) DESC, ord) AS rn
                 FROM src, q WHERE to_tsvector('english', body) @@ q.q)
             SELECT issue, kind, comment,
                    ts_headline('english', body, q.q,
                      'StartSel=\u{1}, StopSel=\u{2}, MaxWords=30, MinWords=12, MaxFragments=1')
               FROM ranked, q WHERE rn = 1",
        )
        .bind(issues)
        .bind(text)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(issue, kind, comment, marked)| {
                let source = match (kind.as_str(), comment) {
                    ("comment", Some(id)) => SnippetSource::Comment {
                        id: CommentId::from(id),
                    },
                    ("title", _) => SnippetSource::Title,
                    _ => SnippetSource::Body,
                };
                (issue, snippet(source, &marked))
            })
            .collect())
    }
}

/// Turns `ts_headline`'s markers into byte ranges.
fn snippet(source: SnippetSource, marked: &str) -> Snippet {
    let mut text = String::with_capacity(marked.len());
    let mut highlights = Vec::new();
    let mut open = None;
    for c in marked.chars() {
        let at = u32::try_from(text.len()).unwrap_or(u32::MAX);
        match c {
            START => open = Some(at),
            STOP => {
                if let Some(s) = open.take() {
                    highlights.push([s, at]);
                }
            }
            c => text.push(c),
        }
    }
    Snippet {
        source,
        text,
        highlights,
    }
}

/// What a ranked list holds: issues, pull requests and documents rank against each other
/// (plan 14 §7.4, plan 16 §10).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Key {
    Issue(IssueId),
    Pull(PullId),
    Document(DocumentId),
}

impl From<(String, String)> for Key {
    /// An index entry's id and `kind`.
    fn from((id, kind): (String, String)) -> Self {
        match kind.as_str() {
            "pull" => Self::Pull(PullId::from(id)),
            _ => Self::Issue(IssueId::from(id)),
        }
    }
}

/// Reciprocal rank fusion of the ranked `lists`, each marked whether it ranks by text, after
/// the filters; exact references first.
fn fuse(
    resolved: &Resolved,
    lists: &[(Vec<Key>, bool)],
    passes: &dyn Fn(&Key) -> bool,
    limit: usize,
) -> Vec<SearchHit> {
    let mut scores: BTreeMap<&Key, (f64, bool, bool)> = BTreeMap::new();
    let rank = |i: usize| 1.0 / (RRF_K + (i + 1) as f64);
    for (list, by_text) in lists {
        let weight = if *by_text { 1.0 } else { MEANING_WEIGHT };
        for (i, key) in list.iter().filter(|k| passes(k)).enumerate() {
            let e = scores.entry(key).or_default();
            e.0 += weight * rank(i);
            match by_text {
                true => e.1 = true,
                false => e.2 = true,
            }
        }
    }
    let refs: Vec<Key> = resolved.refs.iter().cloned().map(Key::Issue).collect();
    let mut hits: Vec<SearchHit> = refs
        .iter()
        .filter(|k| passes(k))
        .map(|key| SearchHit {
            target: key.target(),
            // Above any fused score, which is at most 2/(k + 1).
            score: 1.0,
            matched: MatchedBy::Reference,
            snippet: None,
        })
        .collect();
    let mut ranked: Vec<(&Key, (f64, bool, bool))> = scores
        .into_iter()
        .filter(|(key, _)| !refs.contains(key))
        .collect();
    ranked.sort_by(|a, b| b.1.0.total_cmp(&a.1.0).then_with(|| a.0.cmp(b.0)));
    hits.extend(ranked.into_iter().map(|(key, (score, t, m))| SearchHit {
        target: key.target(),
        score,
        matched: match (t, m) {
            (true, true) => MatchedBy::Both,
            (true, false) => MatchedBy::Text,
            _ => MatchedBy::Meaning,
        },
        snippet: None,
    }));
    hits.truncate(limit);
    hits
}

impl Key {
    /// The hit's target. A document's section is filled in after fusion.
    fn target(&self) -> HitTarget {
        match self {
            Self::Issue(issue) => HitTarget::Issue { issue: issue.clone() },
            Self::Pull(pull) => HitTarget::Pull { pull: pull.clone() },
            Self::Document(document) => HitTarget::Document {
                document: document.clone(),
                section: Section { headings: Vec::new(), offset: 0 },
            },
        }
    }
}

/// A workspace's objects, as its snapshot holds them, for resolving and matching queries.
struct Tables {
    workspace: Object<Workspace>,
    issues: Map<IssueHead>,
    items: Map<ProjectItem>,
    repos: Map<Repo>,
    users: Map<User>,
    labels: Map<Label>,
    milestones: Map<Milestone>,
    /// The pull requests in the workspace's replica.
    pulls: BTreeMap<PullId, Object<PullHead>>,
    /// The pinned documents of the workspace's docs repos.
    documents: BTreeMap<DocumentId, Object<Document>>,
}

impl Tables {
    /// Reads `ws` the way a snapshot does (plan 04 §5.1).
    async fn load(pool: &PgPool, ws: &WorkspaceId) -> Result<Self> {
        let mut conn = pool.acquire().await?;
        let (out, mut lines) = tokio::sync::mpsc::channel(1024);
        let ws_owned = ws.clone();
        let read = async move {
            let r = crate::replica::read(&mut conn, &ws_owned, None, &out).await;
            drop(out);
            r
        };
        let collect = async {
            let mut all = Vec::new();
            while let Some(l) = lines.recv().await {
                all.push(l);
            }
            all
        };
        let (read, all) = tokio::join!(read, collect);
        read?;
        let mut workspace = None;
        let mut documents = BTreeMap::new();
        let mut pulls = BTreeMap::new();
        let mut t = (
            Map::<IssueHead>::new(),
            Map::<ProjectItem>::new(),
            Map::<Repo>::new(),
            Map::<User>::new(),
            Map::<Label>::new(),
            Map::<Milestone>::new(),
        );
        for l in all {
            match l {
                SnapshotLine::Workspace(w) => workspace = Some(w),
                SnapshotLine::Issue(o) => {
                    t.0.insert(o.id.clone(), o);
                }
                SnapshotLine::ProjectItem(o) => {
                    t.1.insert(o.id.clone(), o);
                }
                SnapshotLine::Repo(o) => {
                    t.2.insert(o.id.clone(), o);
                }
                SnapshotLine::User(o) => {
                    t.3.insert(o.id.clone(), o);
                }
                SnapshotLine::Label(o) => {
                    t.4.insert(o.id.clone(), o);
                }
                SnapshotLine::Milestone(o) => {
                    t.5.insert(o.id.clone(), o);
                }
                SnapshotLine::Document(o) => {
                    documents.insert(o.id.clone(), o);
                }
                SnapshotLine::PullRequest(o) => {
                    pulls.insert(o.id.clone(), o);
                }
                _ => {}
            }
        }
        let workspace = workspace.ok_or_else(|| ServerError::NotFound {
            what: format!("workspace {ws}"),
        })?;
        Ok(Self {
            workspace,
            issues: t.0,
            items: t.1,
            repos: t.2,
            users: t.3,
            labels: t.4,
            milestones: t.5,
            pulls,
            documents,
        })
    }

    fn context<'a>(&'a self, me: Option<&'a UserId>, today: NaiveDate) -> Context<'a> {
        Context {
            workspace: &self.workspace.spec,
            issues: &self.issues,
            items: &self.items,
            repos: &self.repos,
            users: &self.users,
            labels: &self.labels,
            milestones: &self.milestones,
            me,
            today,
        }
    }
}
