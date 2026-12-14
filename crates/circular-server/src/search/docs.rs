//! Documents in the index (plan 14 §7): each pinned document's sections, by full text and by
//! meaning, and the issues and files its text points at.

use std::collections::HashMap;

use circular_types::api::{Section, Snippet, SnippetSource};
use circular_types::document::{Reference, SectionText};
use circular_types::{Document, DocumentId, IssueId, IssueRef, Object, Repo, WorkspaceId};
use sha2::{Digest, Sha256};

use super::{BATCH, CANDIDATES, MIN_SIMILARITY, Search, embed, snippet};
use crate::error::{Result, ServerError};

/// The documents a workspace's Docs section covers, for scoping candidates.
macro_rules! in_workspace {
    () => {
        "s.document IN (
    SELECT d.id FROM objects d WHERE d.type = 'document' AND d.payload->>'repo' IN (
      SELECT jsonb_object_keys(payload->'docs'->'repos') FROM objects
       WHERE type = 'workspace' AND id = $1 AND (payload->'docs'->>'enabled')::boolean))"
    };
}

/// A section that matched, best first within its list.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct SectionHit {
    pub document: DocumentId,
    pub ordinal: i32,
    pub section: Section,
}

/// One section to store.
struct Row {
    headings: Vec<String>,
    lo: usize,
    hi: usize,
    body: String,
    hash: Option<Vec<u8>>,
    vector: Option<String>,
}

impl Search {
    /// Indexes one batch of documents dirty for at least `debounce` seconds. Returns how many.
    pub(super) async fn index_docs_round(&self, debounce: f64) -> Result<usize> {
        let claimed: Vec<(String, chrono::DateTime<chrono::Utc>)> = sqlx::query_as(
            "SELECT document, since FROM search_dirty_docs
              WHERE since <= now() - make_interval(secs => $1)
              ORDER BY since LIMIT $2",
        )
        .bind(debounce)
        .bind(BATCH)
        .fetch_all(&self.pool)
        .await?;
        for (id, since) in &claimed {
            self.index_document(&DocumentId::from(id.clone())).await?;
            sqlx::query("DELETE FROM search_dirty_docs WHERE document = $1 AND since = $2")
                .bind(id)
                .bind(since)
                .execute(&self.pool)
                .await?;
        }
        Ok(claimed.len())
    }

    /// Replaces one document's sections and links. A document that is gone or read-only has
    /// none.
    async fn index_document(&self, id: &DocumentId) -> Result<()> {
        let mut conn = self.pool.acquire().await?;
        let doc = crate::sync::store::find::<Document>(&mut conn, id).await?;
        let text: Option<String> = sqlx::query_scalar("SELECT text FROM document_text WHERE document = $1")
            .bind(id.as_str())
            .fetch_optional(&mut *conn)
            .await?;
        let (doc, text) = match (doc, text) {
            (Some(d), Some(t)) if d.spec.read_only.is_none() => (d, t),
            _ => {
                let mut tx = self.pool.begin().await?;
                for sql in ["DELETE FROM search_sections WHERE document = $1", "DELETE FROM search_links WHERE document = $1"] {
                    sqlx::query(sql)
                        .bind(id.as_str())
                        .execute(&mut *tx)
                        .await?;
                }
                return Ok(tx.commit().await?);
            }
        };
        let repo = crate::sync::store::find::<Repo>(&mut conn, &doc.spec.repo).await?;
        drop(conn);
        let links = self.links(&doc, repo.as_ref(), &text).await?;

        let mut rows: Vec<Row> = SectionText::split(&text)
            .into_iter()
            .map(|s| Row {
                body: text[s.range.clone()].to_owned(),
                lo: s.range.start,
                hi: s.range.end,
                headings: s.headings,
                hash: None,
                vector: None,
            })
            .collect();
        if let Some(e) = &self.embedder {
            // Vectors are kept by hash, so an inserted section doesn't re-embed the rest.
            let kept: HashMap<Vec<u8>, String> = sqlx::query_as::<_, (Vec<u8>, String)>(
                "SELECT text_hash, embedding::text FROM search_sections
                  WHERE document = $1 AND model = $2 AND text_hash IS NOT NULL AND embedding IS NOT NULL",
            )
            .bind(id.as_str())
            .bind(e.name())
            .fetch_all(&self.pool)
            .await?
            .into_iter()
            .collect();
            let mut to_embed = Vec::new();
            for (at, r) in rows.iter_mut().enumerate() {
                let input = e.truncate(&format!("{}\n{}\n\n{}", doc.spec.title, r.headings.join(" › "), r.body));
                let hash = Sha256::digest(input.as_bytes()).to_vec();
                match kept.get(&hash) {
                    Some(v) => r.vector = Some(v.clone()),
                    None => to_embed.push((at, input)),
                }
                r.hash = Some(hash);
            }
            if !to_embed.is_empty() {
                let e = e.clone();
                let texts: Vec<String> = to_embed.iter().map(|(_, t)| t.clone()).collect();
                let out = tokio::task::spawn_blocking(move || {
                    texts.chunks(16).map(|c| e.embed(c)).collect::<Result<Vec<_>>>()
                })
                .await
                .map_err(|e| ServerError::Model(e.to_string()))??;
                for ((at, _), v) in to_embed.iter().zip(out.into_iter().flatten()) {
                    rows[*at].vector = Some(embed::literal(&v));
                }
            }
        }

        let model = self.embedder.as_ref().map(|e| e.name());
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM search_sections WHERE document = $1")
            .bind(id.as_str())
            .execute(&mut *tx)
            .await?;
        for (ordinal, r) in rows.iter().enumerate() {
            sqlx::query(
                "INSERT INTO search_sections
                   (document, ordinal, headings, range_lo, range_hi, body, tsv, embedding, text_hash, model)
                 VALUES ($1, $2, $3, $4, $5, $6,
                   setweight(to_tsvector('english', $7), 'A')
                   || setweight(to_tsvector('english', $8), 'B')
                   || setweight(to_tsvector('english', $6), 'C'),
                   $9::vector, $10, $11)",
            )
            .bind(id.as_str())
            .bind(ordinal as i32)
            .bind(serde_json::json!(r.headings))
            .bind(r.lo as i32)
            .bind(r.hi as i32)
            .bind(&r.body)
            .bind(&doc.spec.title)
            .bind(r.headings.join(" "))
            .bind(r.vector.as_deref())
            .bind(r.hash.as_deref())
            .bind(r.vector.as_ref().and(model))
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query("DELETE FROM search_links WHERE document = $1")
            .bind(id.as_str())
            .execute(&mut *tx)
            .await?;
        for (kind, target) in &links {
            sqlx::query("INSERT INTO search_links (document, kind, target) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING")
                .bind(id.as_str())
                .bind(kind)
                .bind(target)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// What `text` points at that the store knows: issues by id, and other mirrored documents.
    async fn links(&self, doc: &Object<Document>, repo: Option<&Object<Repo>>, text: &str) -> Result<Vec<(&'static str, String)>> {
        let mut conn = self.pool.acquire().await?;
        let mut out = Vec::new();
        for r in Reference::all(text, &doc.spec.path, &self.github_host) {
            match r {
                Reference::Issue { repo: named, number } => {
                    let (owner, name) = match (named, repo) {
                        (Some(n), _) => n,
                        (None, Some(r)) => (r.spec.owner.clone(), r.spec.name.clone()),
                        (None, None) => continue,
                    };
                    let r = IssueRef { owner, repo: name, number };
                    if let Some(issue) = crate::sync::resolve(&mut conn, &r).await? {
                        out.push(("issue", issue.to_string()));
                    }
                }
                Reference::File(path) => {
                    let found: Option<String> = sqlx::query_scalar(
                        "SELECT id FROM objects WHERE type = 'document' AND payload->>'repo' = $1 AND payload->>'path' = $2",
                    )
                    .bind(doc.spec.repo.as_str())
                    .bind(&path)
                    .fetch_optional(&mut *conn)
                    .await?;
                    out.extend(found.map(|d| ("document", d)));
                }
            }
        }
        Ok(out)
    }

    /// Full-text section candidates in `ws`, each document once at its best section.
    pub(super) async fn doc_text_candidates(&self, ws: &WorkspaceId, text: &str) -> Result<Vec<SectionHit>> {
        let sql = concat!(
            "SELECT s.document, s.ordinal, s.headings, s.range_lo
               FROM search_sections s, websearch_to_tsquery('english', $2) q
              WHERE s.tsv @@ q AND ",
            in_workspace!(),
            "
              ORDER BY ts_rank_cd(s.tsv, q) DESC, s.document, s.ordinal LIMIT $3"
        );
        let rows: Vec<(String, i32, serde_json::Value, i32)> = sqlx::query_as(sql)
            .bind(ws.as_str())
            .bind(text)
            .bind(CANDIDATES)
            .fetch_all(&self.pool)
            .await?;
        Ok(collapse(rows))
    }

    /// Vector section candidates in `ws` near `v`, above the floor, each document once.
    pub(super) async fn doc_vector_candidates(&self, ws: &WorkspaceId, v: &str) -> Result<Vec<SectionHit>> {
        let sql = concat!(
            "SELECT s.document, s.ordinal, s.headings, s.range_lo
               FROM search_sections s
              WHERE s.embedding IS NOT NULL AND ",
            in_workspace!(),
            "
                AND -(s.embedding <#> $2::vector) >= $4
              ORDER BY s.embedding <#> $2::vector LIMIT $3"
        );
        let rows: Vec<(String, i32, serde_json::Value, i32)> = sqlx::query_as(sql)
            .bind(ws.as_str())
            .bind(v)
            .bind(CANDIDATES)
            .bind(MIN_SIMILARITY)
            .fetch_all(&self.pool)
            .await?;
        Ok(collapse(rows))
    }

    /// The matching passage of each section in `hits`, by document.
    pub(super) async fn section_snippets(&self, hits: &[&SectionHit], text: &str) -> Result<HashMap<String, Snippet>> {
        let mut out = HashMap::new();
        for h in hits {
            let marked: Option<String> = sqlx::query_scalar(
                "SELECT ts_headline('english', body, websearch_to_tsquery('english', $3),
                          'StartSel=\u{1}, StopSel=\u{2}, MaxWords=30, MinWords=12, MaxFragments=1')
                   FROM search_sections WHERE document = $1 AND ordinal = $2",
            )
            .bind(h.document.as_str())
            .bind(h.ordinal)
            .bind(text)
            .fetch_optional(&self.pool)
            .await?;
            if let Some(m) = marked {
                out.insert(h.document.to_string(), snippet(SnippetSource::Section, &m));
            }
        }
        Ok(out)
    }

    /// The documents in `ws` whose text mentions `issue` ("Mentioned in", plan 14 §6.3).
    pub async fn mentioned_in(&self, ws: &WorkspaceId, issue: &IssueId) -> Result<Vec<DocumentId>> {
        let sql = concat!(
            "SELECT s.document FROM search_links s
              WHERE s.kind = 'issue' AND s.target = $2 AND ",
            in_workspace!(),
            " ORDER BY s.document"
        );
        let rows: Vec<String> = sqlx::query_scalar(sql)
            .bind(ws.as_str())
            .bind(issue.as_str())
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.into_iter().map(DocumentId::from).collect())
    }
}

/// Collapses ranked sections to documents, keeping each one's best.
fn collapse(rows: Vec<(String, i32, serde_json::Value, i32)>) -> Vec<SectionHit> {
    let mut seen = std::collections::HashSet::new();
    rows.into_iter()
        .filter(|(d, ..)| seen.insert(d.clone()))
        .map(|(d, ordinal, headings, lo)| SectionHit {
            document: DocumentId::from(d),
            ordinal,
            section: Section {
                headings: serde_json::from_value(headings).unwrap_or_default(),
                offset: lo as u32,
            },
        })
        .collect()
}
