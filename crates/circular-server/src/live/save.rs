//! Saving a draft to GitHub (plan 13 §7.2, D129, D130): one explicit Save, or the autosave
//! once a draft has sat unsaved with nobody in it.

use circular_github::Writer;
use circular_types::codes::Code;
use circular_types::live::{self, GithubVersion, MAX_SAVES, Save, Saving};
use circular_types::text::Doc as Text;
use circular_types::{BodyEdit, DocId, IssuePatch, Object, UserId, WorkspaceId};

use super::{Live, not_live, store};
use crate::auth::Auth;
use crate::error::{Result, ServerError};
use crate::sync::SyncEngine;

/// What a save did.
#[derive(Clone, Debug, PartialEq)]
pub struct Saved {
    pub doc: Object<live::Doc>,
    /// The text matched GitHub's already, so nothing was written.
    pub unchanged: bool,
}

/// How long a save's lease holds before another may take it.
const LEASE: chrono::Duration = chrono::Duration::minutes(2);

impl Live {
    /// Saves the text at `through` of `epoch` as `by`, with their token (§7.2). If GitHub's
    /// text changed meanwhile, the change is merged into the draft and the save answers
    /// `doc_changed`, so nobody's name goes on a merge they haven't seen.
    #[allow(clippy::too_many_arguments)]
    pub async fn save(
        &self,
        sync: &SyncEngine,
        auth: &Auth,
        ws: &WorkspaceId,
        doc: &DocId,
        epoch: u32,
        through: i64,
        by: &UserId,
    ) -> Result<Saved> {
        let token = auth.user_token(by).await?;
        self.write(sync, Some(ws), doc, Some((epoch, through)), by, Writer::User(&token), false).await
    }

    /// Saves a draft nobody is in under its latest contributor's token, falling back to earlier
    /// ones, and records it as an autosave. A change on GitHub is merged and saved too.
    pub(super) async fn autosave(&self, sync: &SyncEngine, auth: &Auth, doc: &Object<live::Doc>) -> Result<()> {
        let Some(session) = &doc.spec.session else { return Ok(()) };
        let ws = match doc.spec.target.issue() {
            Some(issue) => {
                let ws: Option<String> = sqlx::query_scalar(
                    "SELECT workspace FROM objects WHERE type = 'project_item' AND payload->>'issue' = $1 LIMIT 1",
                )
                .bind(issue.as_str())
                .fetch_optional(self.pool())
                .await?;
                let Some(ws) = ws.map(WorkspaceId::from) else { return Ok(()) };
                Some(ws)
            }
            None => None,
        };
        let mut last = None;
        for user in session.contributors.iter().rev() {
            let token = match auth.user_token(user).await {
                Ok(t) => t,
                Err(e) => {
                    last = Some(e);
                    continue;
                }
            };
            for _ in 0..3 {
                match self.write(sync, ws.as_ref(), &doc.id, None, user, Writer::User(&token), true).await {
                    Err(ServerError::Api { code: Code::DocChanged, .. }) => continue,
                    Err(e) if matches!(e.code(), Code::GithubHttp | Code::Forbidden | Code::UserTokenMissing) => {
                        last = Some(e);
                        break;
                    }
                    other => return other.map(|_| ()),
                }
            }
        }
        if let Some(e) = last {
            let error = e.to_api();
            store::update(self.pool(), &doc.id, |spec, _| {
                if let Some(s) = spec.session.as_mut() {
                    s.error = Some(error.clone());
                }
                Ok(())
            })
            .await?;
            return Err(e);
        }
        Ok(())
    }

    /// One save: take the lease, write through sync's edit path for an issue or as a commit
    /// for a file, and record the result. `ws` is the issue's workspace.
    #[allow(clippy::too_many_arguments)]
    async fn write(
        &self,
        sync: &SyncEngine,
        ws: Option<&WorkspaceId>,
        doc: &DocId,
        at: Option<(u32, i64)>,
        by: &UserId,
        writer: Writer<'_>,
        autosave: bool,
    ) -> Result<Saved> {
        let current = {
            let mut conn = self.pool().acquire().await?;
            crate::sync::store::find::<live::Doc>(&mut conn, doc).await?
        }
        .ok_or_else(|| ServerError::NotFound { what: format!("doc {doc}") })?;
        let session = current.spec.session.clone().ok_or_else(not_live)?;
        if at.is_some_and(|(epoch, _)| epoch != session.epoch) {
            return Err(not_live());
        }
        // The text to save, and the text GitHub was known to hold.
        let ops = store::ops(&mut *self.pool().acquire().await?, doc, session.epoch, -1).await?;
        let last_seq = ops.last().map_or(-1, |(s, _)| *s);
        let through = at.map_or(last_seq, |(_, t)| t.min(last_seq));
        let mut full = Text::new(u16::MAX);
        full.apply_all(ops.iter().map(|(_, op)| op.clone()));
        let mut upto = Text::new(u16::MAX);
        upto.apply_all(ops.iter().filter(|(s, _)| *s <= through).map(|(_, op)| op.clone()));
        let text = upto.text().to_string();
        let github = full.text_at(&session.synced_at);
        let sha = store::sha256(&text);

        // The lease.
        let (who, auto, sha_lease) = (by.clone(), autosave, sha.clone());
        store::update(self.pool(), doc, |spec, now| {
            let s = spec.session.as_mut().ok_or_else(not_live)?;
            if s.saving.as_ref().is_some_and(|l| now - l.since < LEASE) {
                return Err(ServerError::api(Code::SaveInProgress, "someone is saving this draft; wait for it to finish"));
            }
            s.saving = Some(Saving {
                by: who.clone(),
                autosave: auto,
                since: now,
                sha256: sha_lease.clone(),
            });
            Ok(())
        })
        .await?;

        let issue_version = GithubVersion::IssueBody { prose_sha256: sha.clone() };
        let written = match (text == github, current.spec.target.issue()) {
            (true, _) => Ok((true, session.synced.clone())),
            (false, Some(issue)) => {
                let patch = IssuePatch {
                    body: Some(BodyEdit {
                        base: github.clone(),
                        prose: text.clone(),
                    }),
                    ..Default::default()
                };
                let ws = ws.ok_or_else(|| ServerError::api(Code::Forbidden, "no workspace has the issue"))?;
                sync.edit(ws, issue, &patch, writer, by).await.map(|_| (false, issue_version.clone()))
            }
            (false, None) => self
                .write_file(sync.github(), &current, &session, &text, by, writer)
                .await
                .map(|v| (false, v)),
        };
        match written {
            Ok((unchanged, saved)) => {
                let contributors = session.contributors.clone();
                let version = upto.version().clone();
                let (who, epoch) = (by.clone(), session.epoch);
                let doc = store::update(self.pool(), doc, |spec, now| {
                    let s = spec.session.as_mut().ok_or_else(not_live)?;
                    s.saving = None;
                    s.error = None;
                    s.synced = saved.clone();
                    s.synced_at = version.clone();
                    if through >= last_seq {
                        s.dirty_since = None;
                        s.contributors.clear();
                    }
                    if !unchanged {
                        spec.saves.insert(
                            0,
                            Save {
                                epoch,
                                seq: through,
                                by: who.clone(),
                                contributors: contributors.clone(),
                                autosave,
                                at: now,
                                version: saved.clone(),
                            },
                        );
                        spec.saves.truncate(MAX_SAVES);
                    }
                    Ok(())
                })
                .await?;
                self.refresh(&doc).await;
                self.tell_refresh(&doc.id).await;
                Ok(Saved { doc, unchanged })
            }
            Err(ServerError::Api { code: Code::EditConflict, details, .. }) => {
                self.release(doc, None).await?;
                let fresh = details.get("prose").and_then(|p| p.as_str()).unwrap_or_default().to_owned();
                self.observed(doc, &fresh, GithubVersion::IssueBody { prose_sha256: store::sha256(&fresh) }).await?;
                Err(ServerError::api(Code::DocChanged, "the description changed on GitHub and was merged into the draft; check it and save again"))
            }
            Err(e @ ServerError::Api { code: Code::DocChanged, .. }) => {
                self.release(doc, None).await?;
                Err(e)
            }
            Err(e) => {
                self.release(doc, Some(e.to_api())).await?;
                Err(e)
            }
        }
    }

    /// Clears the lease, recording `error` for everyone if the save failed.
    async fn release(&self, doc: &DocId, error: Option<circular_types::api::ApiError>) -> Result<()> {
        store::update(self.pool(), doc, |spec, _| {
            if let Some(s) = spec.session.as_mut() {
                s.saving = None;
                s.error = error.clone();
            }
            Ok(())
        })
        .await?;
        Ok(())
    }
}
