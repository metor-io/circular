//! Merging and applying suggestions (plan 16 §9.5–9.6, D159, D160): merge, the merge queue,
//! auto-merge, and suggestions committed to the head branch as the user.
//!
//! Each runs with the acting user's token against the head the user looked at, so GitHub
//! refuses rather than merge or commit onto something they didn't see. A moved head answers
//! `pull_head_moved` with the new head; any other refusal of a merge answers `merge_refused`
//! with GitHub's message.

use std::collections::BTreeMap;

use circular_github::pulls::{GhHeadAccess, PullHeadAccessQuery};
use circular_github::{Mutation, MutationError, Writer};
use circular_types::codes::Code;
use circular_types::diff::{Suggestion, SuggestionError, SuggestionThread};
use circular_types::pull::ThreadSubject;
use circular_types::review::{
    ApplySuggestions, EnableAutoMerge, Enqueue, MergePull, PullWriteResult,
};
use circular_types::{
    Coded, Object, PullId, PullRequest, ReviewComment, ReviewThread, ThreadId, User,
};
use serde_json::json;

use super::SyncEngine;
use super::edit::{by, label};
use super::review::{Acting, Touched};
use super::store;
use crate::error::{Result, ServerError};

/// The answer to a write made against a head that moved.
fn head_moved(expected: &str, head: &str) -> ServerError {
    let short = |s: &str| s.chars().take(7).collect::<String>();
    ServerError::Api {
        code: Code::PullHeadMoved,
        message: format!(
            "the pull request's head moved from {} to {} since you looked",
            short(expected),
            short(head)
        ),
        details: json!({"expected": expected, "head": head}),
    }
}

/// GitHub's refusal to merge or queue, with its message.
fn refused(m: &Mutation, e: &MutationError) -> ServerError {
    ServerError::Api {
        code: Code::MergeRefused,
        message: format!("GitHub refused: {}", e.message),
        details: json!({"mutation": label(m), "type": e.kind, "message": e.message}),
    }
}

impl SyncEngine {
    /// The pull request as stored, once its head is `expected`. A stored head that differs is
    /// read again first, since the store may lag GitHub; a head GitHub has moved answers
    /// `pull_head_moved`.
    async fn at_head(
        &self,
        a: Acting<'_>,
        pull: &PullId,
        expected: &str,
    ) -> Result<Object<PullRequest>> {
        let stored = self.stored_pull(pull).await?;
        if stored.spec.fields.head.oid == expected {
            return Ok(stored);
        }
        self.refetch_pull(a.installation, pull.as_str(), &by(Some(a.user)))
            .await?;
        let fresh = self.stored_pull(pull).await?;
        if fresh.spec.fields.head.oid == expected {
            return Ok(fresh);
        }
        Err(head_moved(expected, &fresh.spec.fields.head.oid))
    }

    /// Runs `m` as the user. A refusal reads the pull request again: if its head left
    /// `expected` the answer is `pull_head_moved`, else GitHub's refusal as `merge_refused`.
    async fn merge_write(
        &self,
        a: Acting<'_>,
        pull: &PullId,
        m: Mutation,
        expected: Option<&str>,
    ) -> Result<()> {
        let result = self
            .github()
            .mutate(Writer::User(a.token), std::slice::from_ref(&m))
            .await?
            .pop()
            .unwrap_or(Ok(None));
        let Err(e) = result else {
            return Ok(());
        };
        self.refetch_pull(a.installation, pull.as_str(), &by(Some(a.user)))
            .await?;
        let head = self.stored_pull(pull).await?.spec.fields.head.oid;
        match expected {
            Some(x) if x != head => Err(head_moved(x, &head)),
            _ => Err(refused(&m, &e)),
        }
    }

    /// Reads the pull request and its base branch's queue again after a merge write.
    async fn after_merge_write(&self, a: Acting<'_>, pull: &PullId) -> Result<PullWriteResult> {
        let p = by(Some(a.user));
        self.refetch_pull(a.installation, pull.as_str(), &p).await?;
        let stored = self.stored_pull(pull).await?;
        let key = format!(
            "{}:{}",
            stored.spec.fields.repo, stored.spec.fields.base.name
        );
        self.refetch_merge_queue(a.installation, &key, &p).await?;
        self.answer(a, pull, Touched::default()).await
    }

    // --- §9.5 Merge ----------------------------------------------------------------------------

    /// Merges the pull request now with `m.method`, if its head is still `m.expected_head`.
    pub async fn merge_pull(
        &self,
        a: Acting<'_>,
        pull: &PullId,
        m: &MergePull,
    ) -> Result<PullWriteResult> {
        self.at_head(a, pull, &m.expected_head).await?;
        let mutation = Mutation::MergePull {
            pull: pull.to_string(),
            method: m.method.as_github(),
            expected_head: m.expected_head.clone(),
            headline: m.headline.clone(),
            body: m.body.clone(),
        };
        self.merge_write(a, pull, mutation, Some(&m.expected_head))
            .await?;
        self.after_merge_write(a, pull).await
    }

    /// Adds the pull request to its base branch's merge queue.
    pub async fn enqueue_pull(
        &self,
        a: Acting<'_>,
        pull: &PullId,
        e: &Enqueue,
    ) -> Result<PullWriteResult> {
        self.at_head(a, pull, &e.expected_head).await?;
        let mutation = Mutation::Enqueue {
            pull: pull.to_string(),
            expected_head: e.expected_head.clone(),
            jump: e.jump,
        };
        self.merge_write(a, pull, mutation, Some(&e.expected_head))
            .await?;
        self.after_merge_write(a, pull).await
    }

    /// Takes the pull request out of its merge queue.
    pub async fn dequeue_pull(&self, a: Acting<'_>, pull: &PullId) -> Result<PullWriteResult> {
        self.stored_pull(pull).await?;
        let mutation = Mutation::Dequeue {
            pull: pull.to_string(),
        };
        self.merge_write(a, pull, mutation, None).await?;
        self.after_merge_write(a, pull).await
    }

    /// Enables auto-merge with `e.method`; with `e.include_stack`, on the stack's layers below
    /// it first, bottom up, so the stack lands in order.
    pub async fn enable_auto_merge(
        &self,
        a: Acting<'_>,
        pull: &PullId,
        e: &EnableAutoMerge,
    ) -> Result<PullWriteResult> {
        let stored = match &e.expected_head {
            Some(x) => self.at_head(a, pull, x).await?,
            None => self.stored_pull(pull).await?,
        };
        let mut layers: Vec<(u32, PullId)> = Vec::new();
        if let (true, Some(place)) = (e.include_stack, &stored.spec.fields.stack) {
            const SQL: &str = "SELECT id, (payload->'stack'->>'position')::bigint FROM objects
                 WHERE type = 'pull_request' AND payload->'stack'->>'stack' = $1
                   AND payload->>'state' = 'open' AND NOT payload ? 'auto_merge'
                   AND (payload->'stack'->>'position')::bigint < $2";
            let rows: Vec<(String, i64)> = sqlx::query_as(SQL)
                .bind(&place.stack)
                .bind(i64::from(place.position))
                .fetch_all(self.pool())
                .await?;
            layers = rows
                .into_iter()
                .map(|(id, at)| (u32::try_from(at).unwrap_or(0), PullId::from(id)))
                .collect();
            layers.sort();
        }
        for (_, below) in &layers {
            let mutation = Mutation::EnableAutoMerge {
                pull: below.to_string(),
                method: e.method.as_github(),
                expected_head: None,
            };
            self.merge_write(a, below, mutation, None).await?;
            self.refetch_pull(a.installation, below.as_str(), &by(Some(a.user)))
                .await?;
        }
        let mutation = Mutation::EnableAutoMerge {
            pull: pull.to_string(),
            method: e.method.as_github(),
            expected_head: e.expected_head.clone(),
        };
        self.merge_write(a, pull, mutation, e.expected_head.as_deref())
            .await?;
        self.after_merge_write(a, pull).await
    }

    /// Disables auto-merge.
    pub async fn disable_auto_merge(
        &self,
        a: Acting<'_>,
        pull: &PullId,
    ) -> Result<PullWriteResult> {
        self.stored_pull(pull).await?;
        let mutation = Mutation::DisableAutoMerge {
            pull: pull.to_string(),
        };
        self.merge_write(a, pull, mutation, None).await?;
        self.after_merge_write(a, pull).await
    }

    // --- §9.6 Applying suggestions -------------------------------------------------------------

    /// Commits the suggestions in `s.comments` to the head branch as one commit by the user,
    /// resolves their threads, and reads the pull request and its threads again.
    pub async fn apply_suggestions(
        &self,
        a: Acting<'_>,
        pull: &PullId,
        s: &ApplySuggestions,
    ) -> Result<PullWriteResult> {
        if s.comments.is_empty() {
            return Err(ServerError::api(
                Code::SuggestionMissing,
                "choose at least one suggestion to apply",
            ));
        }
        let stored = self.at_head(a, pull, &s.expected_head).await?;
        let picked = self.suggestion_threads(pull, s).await?;

        // Where the commit goes: the head branch, if the user may push to it.
        let data = self
            .github()
            .graphql_as_user::<PullHeadAccessQuery>(
                a.token,
                &circular_github::queries::ById::new(pull.as_str()),
            )
            .await?;
        let Some(access) = data.into_node("PullRequest")? else {
            return Err(ServerError::NotFound {
                what: format!("pull request {pull}"),
            });
        };
        if access.head_ref_oid != s.expected_head {
            self.refetch_pull(a.installation, pull.as_str(), &by(Some(a.user)))
                .await?;
            return Err(head_moved(&s.expected_head, &access.head_ref_oid));
        }
        let Some(head_repo) = access.writable().map(str::to_owned) else {
            return Err(not_writable(&access));
        };

        // The new text of each file, from the head's blobs.
        let repo = &stored.spec.fields.repo;
        let mut additions = Vec::new();
        for (path, threads) in &picked {
            let found = self
                .blob_at(a.installation, repo, &s.expected_head, path)
                .await?
                .ok_or_else(|| {
                    ServerError::api(
                        Code::SuggestionOutOfRange,
                        format!("{path} isn't in the head"),
                    )
                })?;
            let blob = self.blob(a.installation, repo, &found.oid).await?;
            let text = blob
                .and_then(|b| b.bytes)
                .and_then(|b| String::from_utf8(b).ok())
                .ok_or_else(|| {
                    ServerError::api(
                        Code::SuggestionOutOfRange,
                        format!("{path} isn't text Circular can change"),
                    )
                })?;
            let lines: Vec<SuggestionThread> = threads.iter().map(Picked::thread).collect();
            let new =
                Suggestion::apply(&text, &lines).map_err(|e| suggestion_error(&e, threads))?;
            additions.push((path.clone(), new));
        }

        // One commit, as the user, with the suggestions' authors as co-authors.
        let (headline, body) = self.suggestion_message(a, s, &picked).await?;
        let commit = Mutation::Commit {
            repo: head_repo,
            branch: access.head_ref_name.clone(),
            expected_head: s.expected_head.clone(),
            headline,
            body,
            additions,
            deletions: Vec::new(),
        };
        let result = self
            .github()
            .mutate(Writer::User(a.token), std::slice::from_ref(&commit))
            .await?
            .pop()
            .unwrap_or(Ok(None));
        if let Err(e) = result {
            self.refetch_pull(a.installation, pull.as_str(), &by(Some(a.user)))
                .await?;
            let head = self.stored_pull(pull).await?.spec.fields.head.oid;
            if e.is_stale_head() || head != s.expected_head {
                return Err(head_moved(&s.expected_head, &head));
            }
            if e.is_forbidden() {
                return Err(not_writable(&access));
            }
            return Err(ServerError::api(
                Code::GithubGraphql,
                format!("GitHub refused the commit: {}", e.message),
            ));
        }

        // Resolve the applied threads, as github.com does.
        let threads: Vec<ThreadId> = picked
            .values()
            .flatten()
            .map(|t| t.thread.clone())
            .collect();
        let resolves: Vec<Mutation> = threads
            .iter()
            .map(|t| Mutation::ResolveThread {
                thread: t.to_string(),
                resolved: true,
            })
            .collect();
        let resolved = self.run_as(a.token, &resolves).await;
        let p = by(Some(a.user));
        self.refetch_pull(a.installation, pull.as_str(), &p).await?;
        self.refetch_pull_threads(a.installation, pull.as_str(), &p)
            .await?;
        resolved?;
        let touched = Touched {
            threads,
            ..Touched::default()
        };
        self.answer(a, pull, touched).await
    }

    /// The threads `s.comments` sit in, by path, each with its suggestion's lines. Refuses a
    /// comment outside `pull`, an outdated thread, a file thread and two comments in one
    /// thread.
    async fn suggestion_threads(
        &self,
        pull: &PullId,
        s: &ApplySuggestions,
    ) -> Result<BTreeMap<String, Vec<Picked>>> {
        let mut conn = self.pool().acquire().await?;
        let mut by_path: BTreeMap<String, Vec<Picked>> = BTreeMap::new();
        for id in &s.comments {
            let comment = store::find::<ReviewComment>(&mut conn, id)
                .await?
                .filter(|c| c.spec.pull == *pull)
                .ok_or_else(|| ServerError::NotFound {
                    what: format!("review comment {id} on pull request {pull}"),
                })?;
            let thread = store::find::<ReviewThread>(&mut conn, &comment.spec.thread)
                .await?
                .ok_or_else(|| ServerError::NotFound {
                    what: format!("review thread {}", comment.spec.thread),
                })?;
            if thread.spec.outdated {
                return Err(ServerError::Api {
                    code: Code::ThreadOutdated,
                    message: format!("the thread of {id} is outdated"),
                    details: json!({"comment": id}),
                });
            }
            let ThreadSubject::Line { side, line, start } = &thread.spec.subject else {
                return Err(ServerError::Api {
                    code: Code::SuggestionOutOfRange,
                    message: format!("{id} comments on a whole file, not on lines"),
                    details: json!({"comment": id}),
                });
            };
            let picked = Picked {
                comment: comment.id.clone(),
                thread: thread.id.clone(),
                author: comment.spec.author.clone(),
                body: comment.spec.body.clone(),
                start: start.map_or(*line, |s| s.line),
                line: *line,
                side: *side,
            };
            let file = by_path.entry(thread.spec.path.clone()).or_default();
            if file.iter().any(|p| p.thread == picked.thread) {
                return Err(ServerError::Api {
                    code: Code::SuggestionInvalid,
                    message: format!("{id} is in a thread already being applied"),
                    details: json!({"comment": id}),
                });
            }
            file.push(picked);
        }
        Ok(by_path)
    }

    /// The commit's headline and body: the user's message or github.com's default, then a
    /// `Co-authored-by:` trailer for each suggestion author but the user.
    async fn suggestion_message(
        &self,
        a: Acting<'_>,
        s: &ApplySuggestions,
        picked: &BTreeMap<String, Vec<Picked>>,
    ) -> Result<(String, String)> {
        let message = s
            .message
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty());
        let (headline, mut body) = match message.map(|m| m.split_once('\n').unwrap_or((m, ""))) {
            Some((h, b)) => (h.trim().to_owned(), b.trim().to_owned()),
            None => (ApplySuggestions::HEADLINE.to_owned(), String::new()),
        };
        let mut authors: Vec<_> = picked
            .values()
            .flatten()
            .filter_map(|p| p.author.clone())
            .filter(|u| u != a.user)
            .collect();
        authors.sort();
        authors.dedup();
        let mut conn = self.pool().acquire().await?;
        let mut trailers = Vec::new();
        let noreply = self.github().noreply_domain();
        for u in &authors {
            if let Some(user) = store::find::<User>(&mut conn, u).await? {
                trailers.push(user.spec.co_author(&noreply));
            }
        }
        if !trailers.is_empty() {
            if !body.is_empty() {
                body.push_str("\n\n");
            }
            body.push_str(&trailers.join("\n"));
        }
        Ok((headline, body))
    }
}

/// A suggestion picked to apply, with the lines its thread covers.
struct Picked {
    comment: circular_types::ReviewCommentId,
    thread: ThreadId,
    author: Option<circular_types::UserId>,
    body: String,
    /// The first and last line the thread covers, and their side.
    start: u32,
    line: u32,
    side: circular_types::diff::Side,
}

impl Picked {
    /// The thread as [`Suggestion::apply`] takes it. Outdated threads were refused already.
    fn thread(&self) -> SuggestionThread<'_> {
        SuggestionThread {
            start: self.start,
            line: self.line,
            side: self.side,
            outdated: false,
            body: &self.body,
        }
    }
}

/// `head_not_writable`, naming the head repo.
fn not_writable(access: &GhHeadAccess) -> ServerError {
    let repo = access
        .head_repository
        .as_ref()
        .map_or("a deleted fork", |r| r.name_with_owner.as_str());
    ServerError::Api {
        code: Code::HeadNotWritable,
        message: format!("you can't push to {repo}:{}", access.head_ref_name),
        details: json!({"repo": repo, "branch": access.head_ref_name}),
    }
}

/// A suggestion refused by [`Suggestion::apply`], naming the comment it came from.
fn suggestion_error(e: &SuggestionError, threads: &[Picked]) -> ServerError {
    let at = match e {
        SuggestionError::Missing { thread }
        | SuggestionError::Multiple { thread }
        | SuggestionError::LeftSide { thread }
        | SuggestionError::Outdated { thread }
        | SuggestionError::OutOfRange { thread, .. } => *thread,
        SuggestionError::Overlap { second, .. } => *second,
    };
    let comment = threads.get(at).map(|t| t.comment.to_string());
    ServerError::Api {
        code: e.code(),
        message: e.to_string(),
        details: json!({"comment": comment}),
    }
}
