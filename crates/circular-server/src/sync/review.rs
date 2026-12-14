//! Writes to pull requests and their reviews (plan 16 §9.1–9.4): viewed marks, the pending
//! review's drafts, submitting, resolving, reviewers and the pull request's own fields.
//!
//! Each runs inline with the acting user's token, then refetches what it touched through sync's
//! writers with source `circular` and the user, and answers the refetched objects. Drafts are
//! in GitHub's pending review, which only its author can read, so every write to it reads the
//! author's viewer again.

use circular_github::{DraftThread, Mutation, Secret, Writer};
use circular_github::pulls::{GhPullBody, PullBodyQuery};
use circular_types::codes::Code;
use circular_types::diff::{Commentable, Side};
use circular_types::pull::{Reviewer, ThreadSubject};
use circular_types::review::{
    MarkViewed, NewReply, NewThread, PullWriteResult, ReviewersEdit, SubmitReview,
};
use circular_types::{
    Object, PullId, PullPatch, PullRequest, PullReview, PullReviewId, PullRevision, Repo,
    ReviewComment, ReviewCommentId, ReviewThread, ThreadId, User, UserId,
};
use serde_json::json;

use super::SyncEngine;
use super::edit::{batch_error, by, label};
use super::store;
use crate::error::{Result, ServerError};

/// Who writes, and with what: the workspace's installation for the refetches, and the acting
/// user with their token for GitHub.
#[derive(Clone, Copy, Debug)]
pub struct Acting<'a> {
    pub installation: u64,
    pub user: &'a UserId,
    pub token: &'a Secret,
}

fn invalid(message: impl Into<String>) -> ServerError {
    ServerError::api(Code::PatchInvalid, message)
}

fn missing(what: String) -> ServerError {
    ServerError::NotFound { what }
}

/// GitHub's name for a side of the diff.
const fn side(s: Side) -> &'static str {
    match s {
        Side::Left => "LEFT",
        Side::Right => "RIGHT",
    }
}

/// What a write touched, for its answer.
#[derive(Default)]
pub(super) struct Touched {
    pub(super) viewer: bool,
    pub(super) reviews: Vec<PullReviewId>,
    pub(super) threads: Vec<ThreadId>,
    pub(super) comments: Vec<ReviewCommentId>,
}

impl SyncEngine {
    /// Runs `batch` as the user; fails with GitHub's refusal if any mutation failed. Answers
    /// the ids the mutations created.
    pub(super) async fn run_as(
        &self,
        token: &Secret,
        batch: &[Mutation],
    ) -> Result<Vec<Option<String>>> {
        let labels: Vec<String> = batch.iter().map(label).collect();
        let results = self.github().mutate(Writer::User(token), batch).await?;
        if let Some(e) = batch_error(&results, &labels) {
            return Err(e);
        }
        Ok(results.into_iter().map(|r| r.ok().flatten()).collect())
    }

    /// The created id of a one-mutation batch.
    async fn run_one(&self, token: &Secret, m: Mutation) -> Result<String> {
        self.run_as(token, std::slice::from_ref(&m))
            .await?
            .into_iter()
            .next()
            .flatten()
            .ok_or_else(|| {
                ServerError::api(
                    Code::GithubUnexpected,
                    format!("GitHub took {} but didn't return what it made", label(&m)),
                )
            })
    }

    pub(super) async fn stored_pull(&self, pull: &PullId) -> Result<Object<PullRequest>> {
        store::find::<PullRequest>(&mut *self.pool().acquire().await?, pull)
            .await?
            .ok_or_else(|| missing(format!("pull request {pull}")))
    }

    /// A stored thread of `pull`.
    pub(super) async fn stored_thread(
        &self,
        pull: &PullId,
        thread: &ThreadId,
    ) -> Result<Object<ReviewThread>> {
        store::find::<ReviewThread>(&mut *self.pool().acquire().await?, thread)
            .await?
            .filter(|t| t.spec.pull == *pull)
            .ok_or_else(|| missing(format!("review thread {thread} on pull request {pull}")))
    }

    /// The answer: what `t` names as stored now, and the user's viewer if it was read.
    pub(super) async fn answer(
        &self,
        a: Acting<'_>,
        pull: &PullId,
        t: Touched,
    ) -> Result<PullWriteResult> {
        let viewer = if t.viewer {
            self.refresh_viewer(a.token, a.user, pull, true, &by(Some(a.user))).await?
        } else {
            None
        };
        let mut conn = self.pool().acquire().await?;
        let mut out = PullWriteResult {
            pull: store::find::<PullRequest>(&mut conn, pull)
                .await?
                .ok_or_else(|| missing(format!("pull request {pull}")))?,
            viewer,
            reviews: Vec::new(),
            threads: Vec::new(),
            comments: Vec::new(),
        };
        for id in &t.reviews {
            out.reviews.extend(store::find::<PullReview>(&mut conn, id).await?);
        }
        for id in &t.threads {
            out.threads.extend(store::find::<ReviewThread>(&mut conn, id).await?);
        }
        for id in &t.comments {
            out.comments.extend(store::find::<ReviewComment>(&mut conn, id).await?);
        }
        Ok(out)
    }

    /// Refuses a thread on lines GitHub won't take a comment on (plan 16 §5.3), judged by the
    /// current revision's hunks. Without a recorded revision GitHub decides.
    async fn check_commentable(&self, pull: &Object<PullRequest>, t: &NewThread) -> Result<()> {
        let ThreadSubject::Line { side: end_side, line, start } = &t.subject else {
            return Ok(());
        };
        let Some(rev) = &pull.spec.fields.revision else {
            return Ok(());
        };
        let Some(rev) = store::find::<PullRevision>(&mut *self.pool().acquire().await?, rev).await? else {
            return Ok(());
        };
        let refuse = |why: &str| ServerError::Api {
            code: Code::LineNotCommentable,
            message: format!("{}:{line} {why}", t.path),
            details: json!({"path": t.path, "line": line, "side": side(*end_side)}),
        };
        let Some(file) = rev.spec.files.iter().find(|f| f.path == t.path) else {
            if rev.spec.truncated {
                return Ok(());
            }
            return Err(refuse("isn't in this pull request's diff"));
        };
        let c = Commentable::new(file.hunks.as_deref());
        let ok = match start {
            Some(s) if s.side == *end_side => c.range(*end_side, s.line, *line),
            Some(s) => c.line(s.side, s.line) && c.line(*end_side, *line),
            None => c.line(*end_side, *line),
        };
        if ok {
            Ok(())
        } else {
            Err(refuse("is outside GitHub's hunks; comment on the file instead"))
        }
    }

    /// The user's pending review on `pull`, as GitHub holds it now.
    async fn pending_review(&self, a: Acting<'_>, pull: &PullId) -> Result<Option<String>> {
        let viewer = self.refresh_viewer(a.token, a.user, pull, true, &by(Some(a.user))).await?;
        Ok(viewer.and_then(|v| v.spec.pending).map(|p| p.id))
    }

    // --- §9.1 Viewed files ---------------------------------------------------------------------

    /// Marks `m.paths` viewed or not, as one batch, and reads the user's viewer again.
    pub async fn mark_viewed(&self, a: Acting<'_>, pull: &PullId, m: &MarkViewed) -> Result<PullWriteResult> {
        self.stored_pull(pull).await?;
        if m.paths.is_empty() {
            return Err(invalid("name at least one path"));
        }
        let batch: Vec<Mutation> = m
            .paths
            .iter()
            .map(|path| Mutation::MarkFileViewed {
                pull: pull.to_string(),
                path: path.clone(),
                viewed: m.viewed,
            })
            .collect();
        self.run_as(a.token, &batch).await?;
        let t = Touched {
            viewer: true,
            ..Touched::default()
        };
        self.answer(a, pull, t).await
    }

    // --- §9.2 The pending review ---------------------------------------------------------------

    /// Adds a thread to the user's pending review, starting one on the head if they have none
    /// (D151).
    pub async fn add_review_thread(&self, a: Acting<'_>, pull: &PullId, t: &NewThread) -> Result<PullWriteResult> {
        let stored = self.stored_pull(pull).await?;
        if t.body.trim().is_empty() {
            return Err(invalid("a comment can't be blank"));
        }
        self.check_commentable(&stored, t).await?;
        let draft = DraftThread {
            path: t.path.clone(),
            body: t.body.clone(),
            line: match &t.subject {
                ThreadSubject::Line { side: s, line, .. } => Some((*line, side(*s))),
                ThreadSubject::File => None,
            },
            start: match &t.subject {
                ThreadSubject::Line { start: Some(s), .. } => Some((s.line, side(s.side))),
                _ => None,
            },
        };
        match self.pending_review(a, pull).await? {
            Some(review) => {
                self.run_one(a.token, Mutation::AddReviewThread { review, thread: draft })
                    .await?;
            }
            // `addPullRequestReview` takes only line threads, so a file comment starts an empty
            // review first.
            None if draft.line.is_none() => {
                let review = self.start_review(a, &stored).await?;
                self.run_one(a.token, Mutation::AddReviewThread { review, thread: draft })
                    .await?;
            }
            None => {
                let m = Mutation::AddReview {
                    pull: pull.to_string(),
                    commit: Some(stored.spec.fields.head.oid.clone()),
                    event: None,
                    body: None,
                    threads: vec![draft],
                };
                self.run_one(a.token, m).await?;
            }
        }
        let touched = Touched {
            viewer: true,
            ..Touched::default()
        };
        self.answer(a, pull, touched).await
    }

    /// Starts an empty pending review on the head.
    async fn start_review(&self, a: Acting<'_>, pull: &Object<PullRequest>) -> Result<String> {
        let m = Mutation::AddReview {
            pull: pull.id.to_string(),
            commit: Some(pull.spec.fields.head.oid.clone()),
            event: None,
            body: None,
            threads: Vec::new(),
        };
        self.run_one(a.token, m).await
    }

    /// Replies in a thread: into the user's pending review, starting one if needed, or at once.
    pub async fn reply_to_thread(
        &self,
        a: Acting<'_>,
        pull: &PullId,
        thread: &ThreadId,
        r: &NewReply,
    ) -> Result<PullWriteResult> {
        let stored = self.stored_pull(pull).await?;
        self.stored_thread(pull, thread).await?;
        if r.body.trim().is_empty() {
            return Err(invalid("a reply can't be blank"));
        }
        let review = if r.pending {
            match self.pending_review(a, pull).await? {
                Some(review) => Some(review),
                None => Some(self.start_review(a, &stored).await?),
            }
        } else {
            None
        };
        let comment = self
            .run_one(
                a.token,
                Mutation::ReplyToThread {
                    thread: thread.to_string(),
                    review,
                    body: r.body.clone(),
                },
            )
            .await?;
        let touched = if r.pending {
            Touched {
                viewer: true,
                ..Touched::default()
            }
        } else {
            self.refetch_pull_threads(a.installation, pull.as_str(), &by(Some(a.user)))
                .await?;
            Touched {
                threads: vec![thread.clone()],
                comments: vec![ReviewCommentId::from(comment)],
                ..Touched::default()
            }
        };
        self.answer(a, pull, touched).await
    }

    /// Edits a review comment, or with `body` `None` deletes it: a draft in the user's pending
    /// review, or one already submitted.
    pub async fn change_review_comment(
        &self,
        a: Acting<'_>,
        pull: &PullId,
        comment: &ReviewCommentId,
        body: Option<&str>,
    ) -> Result<PullWriteResult> {
        self.stored_pull(pull).await?;
        let stored = store::find::<ReviewComment>(&mut *self.pool().acquire().await?, comment)
            .await?
            .filter(|c| c.spec.pull == *pull);
        let m = match body {
            Some(b) if b.trim().is_empty() => return Err(invalid("a comment can't be blank")),
            Some(b) => Mutation::UpdateReviewComment {
                id: comment.to_string(),
                body: b.to_owned(),
            },
            None => Mutation::DeleteReviewComment {
                id: comment.to_string(),
            },
        };
        self.run_as(a.token, &[m]).await?;
        let touched = match stored {
            Some(c) => {
                self.refetch_pull_threads(a.installation, pull.as_str(), &by(Some(a.user)))
                    .await?;
                Touched {
                    threads: vec![c.spec.thread],
                    comments: vec![comment.clone()],
                    ..Touched::default()
                }
            }
            None => Touched {
                viewer: true,
                ..Touched::default()
            },
        };
        self.answer(a, pull, touched).await
    }

    /// Submits the user's pending review with `s.event`, or with none, a review of only a body.
    /// Everyone sees it at once: the pull request and its threads are refetched.
    pub async fn submit_review(&self, a: Acting<'_>, pull: &PullId, s: &SubmitReview) -> Result<PullWriteResult> {
        let stored = self.stored_pull(pull).await?;
        let m = match self.pending_review(a, pull).await? {
            Some(review) => Mutation::SubmitReview {
                review,
                event: s.event.as_github(),
                body: s.body.clone(),
            },
            None => {
                if s.body.trim().is_empty() && s.event != circular_types::review::ReviewEvent::Approve {
                    return Err(invalid("a review with no drafts needs a body, unless it approves"));
                }
                Mutation::AddReview {
                    pull: pull.to_string(),
                    commit: Some(stored.spec.fields.head.oid.clone()),
                    event: Some(s.event.as_github()),
                    body: Some(s.body.clone()),
                    threads: Vec::new(),
                }
            }
        };
        let review = self.run_one(a.token, m).await?;
        let p = by(Some(a.user));
        self.refetch_pull(a.installation, pull.as_str(), &p).await?;
        self.refetch_pull_threads(a.installation, pull.as_str(), &p).await?;
        let touched = Touched {
            viewer: true,
            reviews: vec![PullReviewId::from(review)],
            ..Touched::default()
        };
        self.answer(a, pull, touched).await
    }

    /// Deletes the user's pending review with its drafts. Without one there is nothing to do.
    pub async fn discard_review(&self, a: Acting<'_>, pull: &PullId) -> Result<PullWriteResult> {
        self.stored_pull(pull).await?;
        if let Some(review) = self.pending_review(a, pull).await? {
            self.run_as(a.token, &[Mutation::DeleteReview { review }]).await?;
        }
        let touched = Touched {
            viewer: true,
            ..Touched::default()
        };
        self.answer(a, pull, touched).await
    }

    // --- §9.3 Threads --------------------------------------------------------------------------

    /// Resolves a thread, or with `resolved` false, unresolves it.
    pub async fn resolve_thread(
        &self,
        a: Acting<'_>,
        pull: &PullId,
        thread: &ThreadId,
        resolved: bool,
    ) -> Result<PullWriteResult> {
        self.stored_pull(pull).await?;
        self.stored_thread(pull, thread).await?;
        let m = Mutation::ResolveThread {
            thread: thread.to_string(),
            resolved,
        };
        self.run_as(a.token, &[m]).await?;
        self.refetch_pull_threads(a.installation, pull.as_str(), &by(Some(a.user)))
            .await?;
        let touched = Touched {
            threads: vec![thread.clone()],
            ..Touched::default()
        };
        self.answer(a, pull, touched).await
    }

    // --- §9.4 Reviewers and fields -------------------------------------------------------------

    /// Asks `e.add` for a review, keeping those already asked, and stops asking `e.remove`.
    pub async fn edit_reviewers(&self, a: Acting<'_>, pull: &PullId, e: &ReviewersEdit) -> Result<PullWriteResult> {
        let stored = self.stored_pull(pull).await?;
        if e.is_empty() {
            return Err(invalid("name a reviewer to add or remove"));
        }
        if !e.add.is_empty() {
            let m = Mutation::RequestReviews {
                pull: pull.to_string(),
                users: e.add.users.iter().map(ToString::to_string).collect(),
                teams: e.add.teams.iter().map(ToString::to_string).collect(),
            };
            self.run_as(a.token, &[m]).await?;
        }
        if !e.remove.is_empty() {
            let mut conn = self.pool().acquire().await?;
            let repo = store::find::<Repo>(&mut conn, &stored.spec.fields.repo)
                .await?
                .ok_or_else(|| missing(format!("repo {}", stored.spec.fields.repo)))?;
            let mut logins = Vec::new();
            for u in &e.remove.users {
                let user = store::find::<User>(&mut conn, u)
                    .await?
                    .ok_or_else(|| missing(format!("user {u}")))?;
                logins.push(user.spec.login);
            }
            let slugs: Vec<String> = stored
                .spec
                .fields
                .requests
                .iter()
                .filter_map(|r| match &r.reviewer {
                    Reviewer::Team { id, slug } if e.remove.teams.contains(id) => Some(slug.clone()),
                    _ => None,
                })
                .collect();
            drop(conn);
            let full = format!("{}/{}", repo.spec.owner, repo.spec.name);
            self.github()
                .remove_reviewers(a.token, &full, stored.spec.fields.number, &logins, &slugs)
                .await?;
        }
        self.refetch_pull(a.installation, pull.as_str(), &by(Some(a.user)))
            .await?;
        self.answer(a, pull, Touched::default()).await
    }

    /// Writes `patch` to the pull request (plan 16 §9.4). A description edit whose `base` no
    /// longer equals GitHub's body is refused with `edit_conflict` (D89).
    pub async fn edit_pull(&self, a: Acting<'_>, pull: &PullId, patch: &PullPatch) -> Result<PullWriteResult> {
        let stored = self.stored_pull(pull).await?;
        if patch.is_empty() {
            return Err(invalid("the patch changes nothing"));
        }
        if patch.title.as_deref().is_some_and(|t| t.trim().is_empty()) {
            return Err(invalid("a title can't be blank"));
        }
        let p = by(Some(a.user));
        if let Some(b) = &patch.body {
            let data = self
                .github()
                .graphql::<PullBodyQuery>(a.installation, &circular_github::queries::ById::new(pull.as_str()))
                .await?;
            let Some(GhPullBody { body, .. }) = data.into_node("PullRequest")? else {
                return Err(missing(format!("pull request {pull}")));
            };
            if b.base != body {
                // Store what GitHub holds, so the client's merge starts from it.
                self.read_pull_body(a.installation, pull, &p, true).await?;
                let version = self.stored_pull(pull).await?.version;
                return Err(ServerError::Api {
                    code: Code::EditConflict,
                    message: "the description changed on GitHub since this edit started".into(),
                    details: json!({"prose": body, "version": version}),
                });
            }
        }
        let fields = &stored.spec.fields;
        let id = pull.to_string();
        let mut batch = Vec::new();
        if patch.touches_fields() {
            batch.push(Mutation::UpdatePullRequest {
                id: id.clone(),
                title: patch.title.clone(),
                body: patch.body.as_ref().map(|b| b.prose.clone()),
                assignees: patch
                    .assignees
                    .as_ref()
                    .map(|e| e.applied(&fields.assignees).iter().map(ToString::to_string).collect()),
                labels: patch
                    .labels
                    .as_ref()
                    .map(|e| e.applied(&fields.labels).iter().map(ToString::to_string).collect()),
                milestone: patch.milestone.as_ref().map(|m| m.as_ref().map(ToString::to_string)),
            });
        }
        if let Some(draft) = patch.draft
            && draft != fields.draft
        {
            batch.push(Mutation::SetDraft { id: id.clone(), draft });
        }
        if let Some(s) = patch.state {
            let open = s == circular_types::review::PullStateChange::Open;
            if open != fields.is_open() {
                batch.push(Mutation::SetPullOpen { id: id.clone(), open });
            }
        }
        // One batch: GitHub runs aliased mutations in order and reports each.
        let results = self.run_as(a.token, &batch).await;
        // Refetch whatever landed, even when part of the batch was refused.
        self.refetch_pull(a.installation, pull.as_str(), &p).await?;
        if patch.body.is_some() {
            self.read_pull_body(a.installation, pull, &p, true).await?;
        }
        results?;
        self.answer(a, pull, Touched::default()).await
    }
}
