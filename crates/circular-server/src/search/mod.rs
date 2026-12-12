//! Search (plan 06): the index of issue text and vectors, and hybrid queries over it.
//!
//! `Tx` marks issues dirty when an issue or comment changes. The indexer rebuilds their
//! documents a moment later. Queries rank full text and vectors, fuse them with reciprocal rank
//! fusion, and apply the query language's filters, the same code the GUI runs (D94).

mod embed;

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use chrono::NaiveDate;
use circular_types::api::{
    IssueHead, MatchedBy, SearchHit, SearchResults, SnapshotLine, Snippet, SnippetSource,
};
use circular_types::codes::Code;
use circular_types::query::{Context, Map, Query, Resolved};
use circular_types::{
    CommentId, IssueId, Label, Milestone, Object, ProjectItem, Repo, User, UserId, Workspace,
    WorkspaceId,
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
/// The lowest cosine similarity a vector candidate may have (gap-fill 2).
const MIN_SIMILARITY: f64 = 0.35;
/// Reciprocal rank fusion's constant.
const RRF_K: f64 = 60.0;
/// Snippet highlight markers, swapped for byte ranges.
const START: char = '\u{1}';
const STOP: char = '\u{2}';

/// `[server.search]` (plan 06 §6).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SearchConfig {
    /// bge-small-en-v1.5's files (D93). Without it, search is full text only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_dir: Option<PathBuf>,
}

/// The search index and queries. Cheap to clone.
#[derive(Clone, Debug)]
pub struct Search {
    pool: PgPool,
    embedder: Option<Arc<Embedder>>,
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
        }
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
        Ok(n)
    }

    /// Indexes dirty issues until `cancel` fires.
    pub async fn run(self, cancel: CancellationToken) {
        match self.check_model().await {
            Ok(0) => {}
            Ok(n) => tracing::info!(issues = n, "the embedding model changed; reindexing"),
            Err(e) => tracing::warn!(error = %e, "checking the index's model failed"),
        }
        loop {
            match self.index_round(DEBOUNCE_SECS).await {
                Ok(0) => {}
                Ok(_) => continue,
                Err(e) => tracing::warn!(error = %e, "indexing failed"),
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
        while self.index_round(0.0).await? > 0 {}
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
        let texts: Vec<(String, String, String, String)> = sqlx::query_as(
            "SELECT i.id, coalesce(i.payload->>'title', ''), coalesce(i.payload->>'prose', ''),
                    coalesce((SELECT string_agg(c.payload->>'body', E'\n\n'
                                ORDER BY c.payload->>'github_created_at' DESC)
                              FROM objects c
                             WHERE c.type = 'comment' AND c.payload->>'issue' = i.id), '')
               FROM objects i WHERE i.type = 'issue' AND i.id = ANY($1)",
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
        for (id, title, prose, comments) in &texts {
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
            docs.push((id, title, prose, comments, hash, same));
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
        for (at, (id, title, prose, comments, hash, same)) in docs.iter().enumerate() {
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
                "INSERT INTO search_docs (issue, tsv, embedding, text_hash, model)
                 VALUES ($1, setweight(to_tsvector('english', $2), 'A')
                          || setweight(to_tsvector('english', $3), 'B')
                          || setweight(to_tsvector('english', $4), 'C'), $5::vector, $6, $7)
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
            .execute(&mut *tx)
            .await?;
        }
        // Issues that are gone lose their documents.
        sqlx::query(
            "DELETE FROM search_docs d WHERE d.issue = ANY($1)
               AND NOT EXISTS (SELECT 1 FROM objects o WHERE o.type = 'issue' AND o.id = d.issue)",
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
                    issue: i.spec.issue.clone(),
                    score: 0.0,
                    matched: MatchedBy::Filter,
                    snippet: None,
                })
                .collect();
            return Ok(SearchResults { hits, semantic });
        }

        let text_ranked = self.text_candidates(ws, &query.text).await?;
        let meaning_ranked = self.vector_candidates(ws, &query.text).await?;
        let hits = fuse(&resolved, &text_ranked, &meaning_ranked, &passes, limit);
        let texty: Vec<String> = hits
            .iter()
            .filter(|h| matches!(h.matched, MatchedBy::Text | MatchedBy::Both))
            .map(|h| h.issue.as_str().to_owned())
            .collect();
        let mut snippets = self.snippets(&texty, &query.text).await?;
        let hits = hits
            .into_iter()
            .map(|mut h| {
                h.snippet = snippets.remove(h.issue.as_str());
                h
            })
            .collect();
        Ok(SearchResults { hits, semantic })
    }

    /// Full-text candidates in `ws`, best first.
    async fn text_candidates(&self, ws: &WorkspaceId, text: &str) -> Result<Vec<IssueId>> {
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT d.issue FROM search_docs d, websearch_to_tsquery('english', $2) q
              WHERE d.tsv @@ q AND d.issue IN (
                SELECT payload->>'issue' FROM objects WHERE type = 'project_item' AND workspace = $1)
              ORDER BY ts_rank_cd(d.tsv, q) DESC, d.issue LIMIT $3",
        )
        .bind(ws.as_str())
        .bind(text)
        .bind(CANDIDATES)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(IssueId::from).collect())
    }

    /// Vector candidates in `ws` above the similarity floor, nearest first. Empty without a
    /// model.
    async fn vector_candidates(&self, ws: &WorkspaceId, text: &str) -> Result<Vec<IssueId>> {
        let Some(e) = self.embedder.clone() else {
            return Ok(Vec::new());
        };
        let text = text.to_owned();
        let v = tokio::task::spawn_blocking(move || e.embed_query(&text))
            .await
            .map_err(|e| ServerError::Model(e.to_string()))??;
        let rows: Vec<(String, f64)> = sqlx::query_as(
            "SELECT d.issue, -(d.embedding <#> $2::vector)::float8 AS sim FROM search_docs d
              WHERE d.embedding IS NOT NULL AND d.issue IN (
                SELECT payload->>'issue' FROM objects WHERE type = 'project_item' AND workspace = $1)
              ORDER BY d.embedding <#> $2::vector LIMIT $3",
        )
        .bind(ws.as_str())
        .bind(embed::literal(&v))
        .bind(CANDIDATES)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter(|(_, sim)| *sim >= MIN_SIMILARITY)
            .map(|(i, _)| IssueId::from(i))
            .collect())
    }

    /// The best-matching passage of each issue: its title, prose or a comment.
    async fn snippets(&self, issues: &[String], text: &str) -> Result<HashMap<String, Snippet>> {
        if issues.is_empty() {
            return Ok(HashMap::new());
        }
        let rows: Vec<(String, String, Option<String>, String)> = sqlx::query_as(
            "WITH q AS (SELECT websearch_to_tsquery('english', $2) AS q),
             src AS (
               SELECT id AS issue, 0 AS ord, 'title' AS kind, NULL::text AS comment,
                      coalesce(payload->>'title', '') AS body
                 FROM objects WHERE type = 'issue' AND id = ANY($1)
               UNION ALL
               SELECT id, 1, 'body', NULL, coalesce(payload->>'prose', '')
                 FROM objects WHERE type = 'issue' AND id = ANY($1)
               UNION ALL
               SELECT payload->>'issue', 2, 'comment', id, coalesce(payload->>'body', '')
                 FROM objects WHERE type = 'comment' AND payload->>'issue' = ANY($1)),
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

/// Reciprocal rank fusion of the two lists, after the filters; exact references first.
fn fuse(
    resolved: &Resolved,
    text: &[IssueId],
    meaning: &[IssueId],
    passes: &dyn Fn(&IssueId) -> bool,
    limit: usize,
) -> Vec<SearchHit> {
    let mut scores: BTreeMap<&IssueId, (f64, bool, bool)> = BTreeMap::new();
    let rank = |i: usize| 1.0 / (RRF_K + (i + 1) as f64);
    for (i, id) in text.iter().filter(|id| passes(id)).enumerate() {
        let e = scores.entry(id).or_default();
        e.0 += rank(i);
        e.1 = true;
    }
    for (i, id) in meaning.iter().filter(|id| passes(id)).enumerate() {
        let e = scores.entry(id).or_default();
        e.0 += rank(i);
        e.2 = true;
    }
    let mut hits: Vec<SearchHit> = resolved
        .refs
        .iter()
        .filter(|id| passes(id))
        .map(|id| SearchHit {
            issue: id.clone(),
            // Above any fused score, which is at most 2/(k + 1).
            score: 1.0,
            matched: MatchedBy::Reference,
            snippet: None,
        })
        .collect();
    let mut ranked: Vec<(&IssueId, (f64, bool, bool))> = scores
        .into_iter()
        .filter(|(id, _)| !resolved.refs.contains(id))
        .collect();
    ranked.sort_by(|a, b| b.1.0.total_cmp(&a.1.0).then_with(|| a.0.cmp(b.0)));
    hits.extend(ranked.into_iter().map(|(id, (score, t, m))| SearchHit {
        issue: id.clone(),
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

/// A workspace's objects, as its snapshot holds them, for resolving and matching queries.
struct Tables {
    workspace: Object<Workspace>,
    issues: Map<IssueHead>,
    items: Map<ProjectItem>,
    repos: Map<Repo>,
    users: Map<User>,
    labels: Map<Label>,
    milestones: Map<Milestone>,
}

impl Tables {
    /// Reads `ws` the way a snapshot does (plan 04 §5.1).
    async fn load(pool: &PgPool, ws: &WorkspaceId) -> Result<Self> {
        let mut conn = pool.acquire().await?;
        let (out, mut lines) = tokio::sync::mpsc::channel(1024);
        let ws_owned = ws.clone();
        let read = async move {
            let r = crate::replica::read(&mut conn, &ws_owned, &out).await;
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
