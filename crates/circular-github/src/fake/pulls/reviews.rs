//! What only one user sees of a review pull request (plan 16 §8, §9): their viewed marks, their
//! pending review and `viewerCan*`, read with their token; and the review writes made as them.
//!
//! A pending review, its threads and its comments are invisible to every other token, the
//! installation's included, as on GitHub.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use wiremock::{Request, Respond, ResponseTemplate};

use super::super::{FakeGitHub, Refusal, State};
use super::{FakeRequest, FakeReview, FakeReviewComment, FakeReviewer, FakeThread, Prs};

impl FakeReview {
    /// Whether only its author can see it yet.
    pub(super) fn pending(&self) -> bool {
        self.state == "PENDING"
    }
}

impl Prs {
    /// Whether comment `id` belongs to a pending review.
    pub(super) fn pending_comment(&self, id: &str) -> bool {
        self.comments
            .get(id)
            .and_then(|c| c.review.as_ref())
            .and_then(|r| self.reviews.get(r))
            .is_some_and(FakeReview::pending)
    }

    /// Whether others can see `t`: it has a comment outside every pending review.
    pub(super) fn visible_thread(&self, t: &FakeThread) -> bool {
        t.comments.iter().any(|c| !self.pending_comment(c))
    }

    /// `user`'s pending review on `pull`.
    fn pending_of(&self, pull: &str, user: &str) -> Option<String> {
        self.reviews
            .iter()
            .find(|(_, r)| r.pull == pull && r.pending() && r.author.as_deref() == Some(user))
            .map(|(id, _)| id.clone())
    }

    /// Marks `paths` changed by a push: whoever viewed them sees them as `DISMISSED`.
    pub(in crate::fake) fn dismiss_viewed(&mut self, pull: &str, paths: &[String]) {
        for ((p, _), marks) in &mut self.viewed {
            if p != pull {
                continue;
            }
            for path in paths {
                if let Some(state) = marks.get_mut(path)
                    && state == "VIEWED"
                {
                    *state = "DISMISSED".into();
                }
            }
        }
    }

    /// Deletes comment `id`; a thread left empty goes too.
    fn remove_comment(&mut self, id: &str) -> Option<FakeReviewComment> {
        let c = self.comments.remove(id)?;
        if let Some(t) = self.threads.get_mut(&c.thread) {
            t.comments.retain(|x| x != id);
            if t.comments.is_empty() {
                self.threads.remove(&c.thread);
            }
        }
        Some(c)
    }
}

impl FakeGitHub {
    /// Sets `user`'s viewed mark on `path` of `pull`, as their clicks on github.com do:
    /// `VIEWED`, `UNVIEWED` or `DISMISSED`.
    pub fn set_viewed(&self, pull: &str, user: &str, path: &str, state: &str) {
        self.lock()
            .pr
            .viewed
            .entry((pull.to_owned(), user.to_owned()))
            .or_default()
            .insert(path.to_owned(), state.to_owned());
    }

    /// `user`'s viewed marks on `pull`, by path. Paths never marked aren't listed.
    pub fn viewed_marks(&self, pull: &str, user: &str) -> BTreeMap<String, String> {
        self.lock()
            .pr
            .viewed
            .get(&(pull.to_owned(), user.to_owned()))
            .cloned()
            .unwrap_or_default()
    }

    /// `user`'s pending review on `pull`, by id.
    pub fn pending_review(&self, pull: &str, user: &str) -> Option<String> {
        self.lock().pr.pending_of(pull, user)
    }

    /// A review's state: `PENDING`, `COMMENTED`, `APPROVED`, ….
    pub fn review_state(&self, review: &str) -> Option<String> {
        self.lock().pr.reviews.get(review).map(|r| r.state.clone())
    }

    /// The comments of a review, by id, oldest first.
    pub fn review_comments(&self, review: &str) -> Vec<String> {
        let s = self.lock();
        let mut v: Vec<(&chrono::DateTime<chrono::Utc>, &String)> = s
            .pr
            .comments
            .iter()
            .filter(|(_, c)| c.review.as_deref() == Some(review))
            .map(|(id, c)| (&c.created_at, id))
            .collect();
        v.sort();
        v.into_iter().map(|(_, id)| id.clone()).collect()
    }

    /// Whether a thread is resolved.
    pub fn thread_resolved(&self, thread: &str) -> bool {
        self.lock().pr.threads.get(thread).is_some_and(|t| t.resolved)
    }
}

/// The review writes [`State::mutate_reviews`] answers.
const FIELDS: &[&str] = &[
    "markFileAsViewed",
    "unmarkFileAsViewed",
    "addPullRequestReview",
    "addPullRequestReviewThread",
    "addPullRequestReviewThreadReply",
    "updatePullRequestReviewComment",
    "deletePullRequestReviewComment",
    "submitPullRequestReview",
    "deletePullRequestReview",
    "resolveReviewThread",
    "unresolveReviewThread",
    "requestReviews",
    "updatePullRequest",
    "convertPullRequestToDraft",
    "markPullRequestReadyForReview",
    "closePullRequest",
    "reopenPullRequest",
    "mergePullRequest",
    "enqueuePullRequest",
    "dequeuePullRequest",
    "enablePullRequestAutoMerge",
    "disablePullRequestAutoMerge",
];

/// GitHub's review state for a `PullRequestReviewEvent`.
fn submitted_state(event: &str) -> &'static str {
    match event {
        "APPROVE" => "APPROVED",
        "REQUEST_CHANGES" => "CHANGES_REQUESTED",
        _ => "COMMENTED",
    }
}

impl State {
    /// `PullViewer` as `user` reads it; `None` for a token of no user, which sees no marks and
    /// no pending review.
    pub(in crate::fake) fn answer_viewer(&mut self, vars: &Value, user: Option<&str>) -> Value {
        *self.calls.entry("PullViewer".into()).or_default() += 1;
        let id = vars["id"].as_str().unwrap_or_default().to_owned();
        if !self.pr.pulls.contains_key(&id) {
            return json!({"node": null});
        }
        let paths = self.pr_paths(&id);
        let marks = user
            .and_then(|u| self.pr.viewed.get(&(id.clone(), u.to_owned())))
            .cloned()
            .unwrap_or_default();
        let files: Vec<Value> = paths
            .iter()
            .map(|p| {
                let state = marks.get(p).map_or("UNVIEWED", String::as_str);
                json!({"path": p, "viewerViewedState": state})
            })
            .collect();
        let pending = user
            .and_then(|u| self.pr.pending_of(&id, u))
            .map(|rid| self.pending_json(&rid));
        let write = user.is_some_and(|u| !self.denied.contains(u));
        // Every thread of the pull, its sides and first comment, as GitHub lists them to the
        // author of a pending one too.
        let threads: Vec<Value> = self
            .pr
            .threads
            .values()
            .filter(|t| t.pull == id && !t.file)
            .map(|t| {
                json!({"diffSide": t.side, "startDiffSide": t.start.map(|_| t.side.clone()),
                "comments": {"nodes": t.comments.first().map(|c| json!({"id": c})).into_iter().collect::<Vec<_>>()}})
            })
            .collect();
        let p = &self.pr.pulls[&id];
        json!({"node": {"__typename": "PullRequest", "headRefOid": p.head_oid,
            "viewerCanUpdate": write, "viewerCanMergeAsAdmin": false,
            "viewerCanEnableAutoMerge": write, "viewerCanApplySuggestion": write,
            "repository": {"viewerPermission": if write { "WRITE" } else { "READ" }},
            "files": self.page(files, vars["files"].as_str()),
            "reviews": {"nodes": pending.into_iter().collect::<Vec<_>>()},
            "reviewThreads": {"nodes": threads}}})
    }

    /// `PullHeadAccess` as `user` reads it: nobody pushes to a fork in the fake, and only
    /// users `deny_writes` doesn't name write to the base repo.
    pub(in crate::fake) fn answer_head_access(
        &mut self,
        vars: &Value,
        user: Option<&str>,
    ) -> Value {
        *self.calls.entry("PullHeadAccess".into()).or_default() += 1;
        let id = vars["id"].as_str().unwrap_or_default();
        let Some(p) = self.pr.pulls.get(id) else {
            return json!({"node": null});
        };
        let writes = user.is_some_and(|u| !self.denied.contains(u));
        let permission = |w: bool| if w { "WRITE" } else { "READ" };
        let cross = p.head_repo.as_deref() != Some(p.repo.as_str());
        let head = p
            .head_repo
            .as_ref()
            .and_then(|r| self.repos.get(r))
            .map(|r| {
                json!({"nameWithOwner": format!("{}/{}", r.owner, r.name),
                "viewerPermission": permission(writes && !cross)})
            });
        json!({"node": {"__typename": "PullRequest", "headRefName": p.head, "headRefOid": p.head_oid,
            "isCrossRepository": cross, "maintainerCanModify": p.maintainer_can_modify,
            "headRepository": head, "repository": {"viewerPermission": permission(writes)}}})
    }

    /// A pending review with its comments, as `PullViewer` selects it.
    fn pending_json(&self, review: &str) -> Value {
        let r = &self.pr.reviews[review];
        let mut comments: Vec<(&chrono::DateTime<chrono::Utc>, Value)> = self
            .pr
            .comments
            .iter()
            .filter(|(_, c)| c.review.as_deref() == Some(review))
            .map(|(cid, c)| {
                let t = &self.pr.threads[&c.thread];
                let line = (!t.file && !t.outdated).then_some(t.line);
                (&c.created_at, json!({"id": cid, "body": c.body, "path": t.path,
                    "line": line, "startLine": if t.outdated { None } else { t.start },
                    "originalLine": (!t.file).then_some(t.line), "originalStartLine": t.start,
                    "outdated": t.outdated, "originalCommit": {"oid": c.commit},
                    "subjectType": if t.file { "FILE" } else { "LINE" },
                    "replyTo": c.reply_to.as_ref().map(|r| json!({"id": r}))}))
            })
            .collect();
        comments.sort_by(|a, b| a.0.cmp(b.0));
        let nodes: Vec<Value> = comments.into_iter().map(|(_, v)| v).collect();
        json!({"id": review, "body": r.body, "commit": {"oid": r.commit},
            "comments": {"nodes": nodes}})
    }

    /// Starts a thread on `pull` with its first comment, in `review` if given.
    fn new_thread(&mut self, pull: &str, review: Option<&str>, input: &Value, actor: &str) -> Result<String, Refusal> {
        let path = input["path"].as_str().unwrap_or_default().to_owned();
        let file = input["subjectType"].as_str() == Some("FILE") || input["line"].is_null();
        if !file && !self.pr_paths(pull).contains(&path) {
            return Err(("UNPROCESSABLE", format!("{path} isn't part of the diff")));
        }
        let thread = self.next_id("PRRT");
        let comment = self.next_id("PRRC");
        let now = self.tick();
        let p = self.pr.pulls.get_mut(pull).expect("pull request");
        let commit = p.head_oid.clone();
        self.pr.threads.insert(
            thread.clone(),
            FakeThread {
                pull: pull.into(),
                path,
                line: u32::try_from(input["line"].as_u64().unwrap_or(0)).unwrap_or(0),
                side: input["side"].as_str().unwrap_or("RIGHT").to_owned(),
                start: input["startLine"].as_u64().and_then(|l| u32::try_from(l).ok()),
                file,
                outdated: false,
                resolved: false,
                resolved_by: None,
                comments: vec![comment.clone()],
            },
        );
        self.pr.comments.insert(
            comment,
            FakeReviewComment {
                thread: thread.clone(),
                review: review.map(str::to_owned),
                reply_to: None,
                author: Some(actor.into()),
                body: input["body"].as_str().unwrap_or_default().to_owned(),
                commit,
                created_at: now,
                updated_at: now,
                minimized: None,
            },
        );
        Ok(thread)
    }

    /// Why GitHub won't merge, queue or auto-merge `pull` with `method`, if it won't: a moved
    /// head, a closed or draft pull request, a method the repo disallows, or conflicts.
    fn merge_refusal(
        &self,
        pull: &str,
        expected: Option<&str>,
        method: Option<&str>,
    ) -> Result<(), Refusal> {
        let p = &self.pr.pulls[pull];
        let refuse = |m: &str| Err(("UNPROCESSABLE", m.to_owned()));
        if expected.is_some_and(|e| e != p.head_oid) {
            return refuse("Head branch was modified. Review and try the merge again.");
        }
        if p.state != "OPEN" {
            return refuse("Pull request is not open");
        }
        if p.draft {
            return refuse("Pull request is in draft state");
        }
        let allowed = &self.repos[&p.repo].merge_methods;
        let disallowed = match method {
            Some("MERGE") if !allowed[0] => {
                Some("Merge commits are not allowed on this repository.")
            }
            Some("SQUASH") if !allowed[1] => {
                Some("Squash merges are not allowed on this repository.")
            }
            Some("REBASE") if !allowed[2] => {
                Some("Rebase merges are not allowed on this repository.")
            }
            _ => None,
        };
        if let Some(m) = disallowed {
            return refuse(m);
        }
        if p.mergeable == "CONFLICTING" {
            return refuse("Pull Request is not mergeable");
        }
        Ok(())
    }

    /// The review writes, if `field` is one.
    pub(in crate::fake) fn mutate_reviews(
        &mut self,
        field: &str,
        input: &Value,
        actor: &str,
    ) -> Option<Result<Value, Refusal>> {
        if !FIELDS.contains(&field) {
            return None;
        }
        let s = |k: &str| input[k].as_str().unwrap_or_default().to_owned();
        let missing = |what: &str, id: &str| ("NOT_FOUND", format!("no {what} {id}"));
        let ids = |k: &str| -> Vec<String> {
            input[k]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        };
        let pull_of = |st: &Self, id: &str| -> Result<(), Refusal> {
            if st.pr.pulls.contains_key(id) {
                Ok(())
            } else {
                Err(missing("pull request", id))
            }
        };
        let own_pending = |st: &Self, review: &str| -> Result<String, Refusal> {
            let r = st.pr.reviews.get(review).ok_or_else(|| missing("review", review))?;
            if !r.pending() || r.author.as_deref() != Some(actor) {
                return Err(missing("pending review", review));
            }
            Ok(r.pull.clone())
        };
        let result = (|| -> Result<Value, Refusal> {
            match field {
                "markFileAsViewed" | "unmarkFileAsViewed" => {
                    let pull = s("pullRequestId");
                    pull_of(self, &pull)?;
                    let state = if field == "markFileAsViewed" { "VIEWED" } else { "UNVIEWED" };
                    self.pr
                        .viewed
                        .entry((pull, actor.to_owned()))
                        .or_default()
                        .insert(s("path"), state.into());
                    Ok(json!({"clientMutationId": null}))
                }
                "addPullRequestReview" => {
                    let pull = s("pullRequestId");
                    pull_of(self, &pull)?;
                    let event = input["event"].as_str();
                    if event.is_none() && self.pr.pending_of(&pull, actor).is_some() {
                        return Err(("UNPROCESSABLE", "can only have one pending review per pull request".into()));
                    }
                    let id = self.next_id("PRR");
                    let now = self.tick();
                    let p = self.pr.pulls.get_mut(&pull).expect("checked");
                    p.updated_at = now;
                    if event.is_some_and(|e| e != "COMMENT") {
                        p.requests.retain(|r| r.reviewer != FakeReviewer::User(actor.into()));
                    }
                    let commit = input["commitOID"].as_str().map_or_else(|| p.head_oid.clone(), str::to_owned);
                    self.pr.reviews.insert(
                        id.clone(),
                        FakeReview {
                            pull: pull.clone(),
                            author: Some(actor.into()),
                            state: event.map_or("PENDING", submitted_state).into(),
                            body: s("body"),
                            commit,
                            submitted_at: now,
                        },
                    );
                    for t in input["threads"].as_array().into_iter().flatten() {
                        self.new_thread(&pull, Some(&id), t, actor)?;
                    }
                    Ok(json!({"pullRequestReview": {"id": id}}))
                }
                "addPullRequestReviewThread" => {
                    let review = s("pullRequestReviewId");
                    let pull = own_pending(self, &review)?;
                    let thread = self.new_thread(&pull, Some(&review), input, actor)?;
                    Ok(json!({"thread": {"id": thread}}))
                }
                "addPullRequestReviewThreadReply" => {
                    let thread = s("pullRequestReviewThreadId");
                    let t = self.pr.threads.get(&thread).ok_or_else(|| missing("thread", &thread))?;
                    let (pull, first) = (t.pull.clone(), t.comments.first().cloned());
                    let review = match input["pullRequestReviewId"].as_str() {
                        Some(r) => {
                            own_pending(self, r)?;
                            Some(r.to_owned())
                        }
                        None => None,
                    };
                    let comment = self.next_id("PRRC");
                    let now = self.tick();
                    let p = self.pr.pulls.get_mut(&pull).expect("thread's pull request");
                    p.updated_at = now;
                    let commit = p.head_oid.clone();
                    self.pr.threads.get_mut(&thread).expect("checked").comments.push(comment.clone());
                    self.pr.comments.insert(
                        comment.clone(),
                        FakeReviewComment {
                            thread,
                            review,
                            reply_to: first,
                            author: Some(actor.into()),
                            body: s("body"),
                            commit,
                            created_at: now,
                            updated_at: now,
                            minimized: None,
                        },
                    );
                    Ok(json!({"comment": {"id": comment}}))
                }
                "updatePullRequestReviewComment" => {
                    let id = s("pullRequestReviewCommentId");
                    let now = self.tick();
                    let c = self.pr.comments.get_mut(&id).ok_or_else(|| missing("comment", &id))?;
                    if c.author.as_deref() != Some(actor) {
                        return Err(("FORBIDDEN", format!("{actor} can't edit {id}")));
                    }
                    c.body = s("body");
                    c.updated_at = now;
                    Ok(json!({"pullRequestReviewComment": {"id": id}}))
                }
                "deletePullRequestReviewComment" => {
                    let id = s("id");
                    let c = self.pr.comments.get(&id).ok_or_else(|| missing("comment", &id))?;
                    if c.author.as_deref() != Some(actor) {
                        return Err(("FORBIDDEN", format!("{actor} can't delete {id}")));
                    }
                    self.pr.remove_comment(&id);
                    Ok(json!({"clientMutationId": null}))
                }
                "submitPullRequestReview" => {
                    let review = s("pullRequestReviewId");
                    let pull = own_pending(self, &review)?;
                    let event = s("event");
                    let now = self.tick();
                    let p = self.pr.pulls.get_mut(&pull).expect("review's pull request");
                    p.updated_at = now;
                    if event != "COMMENT" {
                        p.requests.retain(|r| r.reviewer != FakeReviewer::User(actor.into()));
                    }
                    let r = self.pr.reviews.get_mut(&review).expect("checked");
                    r.state = submitted_state(&event).into();
                    if let Some(b) = input["body"].as_str() {
                        r.body = b.into();
                    }
                    r.submitted_at = now;
                    Ok(json!({"pullRequestReview": {"id": review}}))
                }
                "deletePullRequestReview" => {
                    let review = s("pullRequestReviewId");
                    own_pending(self, &review)?;
                    let comments: Vec<String> = self
                        .pr
                        .comments
                        .iter()
                        .filter(|(_, c)| c.review.as_deref() == Some(review.as_str()))
                        .map(|(id, _)| id.clone())
                        .collect();
                    for c in comments {
                        self.pr.remove_comment(&c);
                    }
                    self.pr.reviews.remove(&review);
                    Ok(json!({"clientMutationId": null}))
                }
                "resolveReviewThread" | "unresolveReviewThread" => {
                    let id = s("threadId");
                    let t = self.pr.threads.get_mut(&id).ok_or_else(|| missing("thread", &id))?;
                    t.resolved = field == "resolveReviewThread";
                    t.resolved_by = t.resolved.then(|| actor.to_owned());
                    Ok(json!({"thread": {"id": id}}))
                }
                "requestReviews" => {
                    let pull = s("pullRequestId");
                    pull_of(self, &pull)?;
                    let now = self.tick();
                    let wanted: Vec<FakeReviewer> = ids("userIds")
                        .into_iter()
                        .map(FakeReviewer::User)
                        .chain(ids("teamIds").into_iter().map(FakeReviewer::Team))
                        .collect();
                    for r in &wanted {
                        let known = match r {
                            FakeReviewer::User(u) => self.users.contains_key(u),
                            FakeReviewer::Team(t) => self.teams.contains_key(t),
                        };
                        if !known {
                            return Err(missing("reviewer", &format!("{r:?}")));
                        }
                    }
                    let p = self.pr.pulls.get_mut(&pull).expect("checked");
                    if input["union"] != json!(true) {
                        p.requests.clear();
                    }
                    for reviewer in wanted {
                        p.requests.retain(|r| r.reviewer != reviewer);
                        p.requests.push(FakeRequest {
                            reviewer,
                            at: now,
                            by: (actor != "installation").then(|| actor.to_owned()),
                        });
                    }
                    p.updated_at = now;
                    Ok(json!({"pullRequest": {"id": pull}}))
                }
                "updatePullRequest" => {
                    let pull = s("pullRequestId");
                    pull_of(self, &pull)?;
                    let now = self.tick();
                    let p = self.pr.pulls.get_mut(&pull).expect("checked");
                    if let Some(t) = input["title"].as_str() {
                        p.title = t.into();
                    }
                    if let Some(b) = input["body"].as_str() {
                        p.body = b.into();
                    }
                    if input.get("assigneeIds").is_some() {
                        p.assignees = ids("assigneeIds");
                    }
                    if input.get("labelIds").is_some() {
                        p.labels = ids("labelIds");
                    }
                    if let Some(m) = input.get("milestoneId") {
                        p.milestone = m.as_str().map(str::to_owned);
                    }
                    p.updated_at = now;
                    Ok(json!({"pullRequest": {"id": pull}}))
                }
                "convertPullRequestToDraft" | "markPullRequestReadyForReview" => {
                    let pull = s("pullRequestId");
                    pull_of(self, &pull)?;
                    let now = self.tick();
                    let p = self.pr.pulls.get_mut(&pull).expect("checked");
                    p.draft = field == "convertPullRequestToDraft";
                    p.updated_at = now;
                    Ok(json!({"pullRequest": {"id": pull}}))
                }
                "closePullRequest" | "reopenPullRequest" => {
                    let pull = s("pullRequestId");
                    pull_of(self, &pull)?;
                    let now = self.tick();
                    let p = self.pr.pulls.get_mut(&pull).expect("checked");
                    if p.state == "MERGED" {
                        return Err(("UNPROCESSABLE", "the pull request is merged".into()));
                    }
                    let close = field == "closePullRequest";
                    p.state = if close { "CLOSED" } else { "OPEN" }.into();
                    p.closed_at = close.then_some(now);
                    p.updated_at = now;
                    Ok(json!({"pullRequest": {"id": pull}}))
                }
                "mergePullRequest" => {
                    let pull = s("pullRequestId");
                    pull_of(self, &pull)?;
                    self.merge_refusal(
                        &pull,
                        input["expectedHeadOid"].as_str(),
                        input["mergeMethod"].as_str(),
                    )?;
                    if self.pr.pulls[&pull].queue_required {
                        return Err((
                            "UNPROCESSABLE",
                            "Changes must be made through the merge queue".into(),
                        ));
                    }
                    if self.pr.pulls[&pull].merge_state == "BLOCKED" {
                        return Err((
                            "UNPROCESSABLE",
                            "At least 1 approving review is required by reviewers with write access.".into(),
                        ));
                    }
                    self.merge_pr_head(&pull, actor);
                    let now = self.tick();
                    let p = self.pr.pulls.get_mut(&pull).expect("checked");
                    p.state = "MERGED".into();
                    p.merged_at = Some(now);
                    p.closed_at = Some(now);
                    p.merged_by = Some(actor.to_owned());
                    p.auto_merge = None;
                    p.updated_at = now;
                    Ok(json!({"pullRequest": {"id": pull}}))
                }
                "enqueuePullRequest" => {
                    let pull = s("pullRequestId");
                    pull_of(self, &pull)?;
                    self.merge_refusal(&pull, input["expectedHeadOid"].as_str(), None)?;
                    let now = self.tick();
                    let first = self
                        .pr
                        .pulls
                        .values()
                        .filter_map(|p| p.queue.as_ref().map(|q| q.enqueued_at))
                        .min();
                    let p = self.pr.pulls.get_mut(&pull).expect("checked");
                    if !p.queue_required {
                        return Err((
                            "UNPROCESSABLE",
                            "Merge queue is not enabled for the base branch".into(),
                        ));
                    }
                    if p.queue.is_none() {
                        // Jumping puts it ahead of everything queued.
                        let at = match (input["jump"] == json!(true), first) {
                            (true, Some(first)) => first - chrono::Duration::seconds(1),
                            _ => now,
                        };
                        p.queue = Some(super::FakeQueue {
                            position: u32::MAX,
                            state: "QUEUED".into(),
                            enqueued_at: at,
                        });
                        p.updated_at = now;
                        let (repo, base) = (p.repo.clone(), p.base.clone());
                        self.pr.renumber(&repo, &base);
                    }
                    Ok(json!({"mergeQueueEntry": {"id": format!("MQE_{pull}")}}))
                }
                "dequeuePullRequest" => {
                    let pull = s("id");
                    pull_of(self, &pull)?;
                    let now = self.tick();
                    let p = self.pr.pulls.get_mut(&pull).expect("checked");
                    if p.queue.take().is_none() {
                        return Err((
                            "UNPROCESSABLE",
                            "Pull request is not in the merge queue".into(),
                        ));
                    }
                    p.updated_at = now;
                    let (repo, base) = (p.repo.clone(), p.base.clone());
                    self.pr.renumber(&repo, &base);
                    Ok(json!({"mergeQueueEntry": {"id": format!("MQE_{pull}")}}))
                }
                "enablePullRequestAutoMerge" => {
                    let pull = s("pullRequestId");
                    pull_of(self, &pull)?;
                    let method = s("mergeMethod");
                    self.merge_refusal(&pull, input["expectedHeadOid"].as_str(), Some(&method))?;
                    let now = self.tick();
                    let p = self.pr.pulls.get_mut(&pull).expect("checked");
                    // GitHub merges a clean pull request at once rather than waiting.
                    if p.merge_state == "CLEAN" {
                        return Err(("UNPROCESSABLE", "Pull request is in clean status".into()));
                    }
                    p.auto_merge = Some((method, Some(actor.to_owned())));
                    p.updated_at = now;
                    Ok(json!({"pullRequest": {"id": pull}}))
                }
                "disablePullRequestAutoMerge" => {
                    let pull = s("pullRequestId");
                    pull_of(self, &pull)?;
                    let now = self.tick();
                    let p = self.pr.pulls.get_mut(&pull).expect("checked");
                    p.auto_merge = None;
                    p.updated_at = now;
                    Ok(json!({"pullRequest": {"id": pull}}))
                }
                _ => Err(("UNKNOWN", format!("fake GitHub has no mutation {field}"))),
            }
        })();
        Some(result)
    }
}

/// `DELETE /repos/{owner}/{repo}/pulls/{number}/requested_reviewers`, as the token's user.
pub(in crate::fake) struct ReviewersRest(pub(in crate::fake) Arc<Mutex<State>>);

impl Respond for ReviewersRest {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let mut s = self.0.lock().expect("fake lock");
        let not_found = || ResponseTemplate::new(404).set_body_json(json!({"message": "Not Found"}));
        let token = super::super::bearer(req);
        let Some(actor) = s.oauth.access.get(token).cloned() else {
            return ResponseTemplate::new(401).set_body_json(json!({"message": "Bad credentials"}));
        };
        if s.denied.contains(&actor) {
            return ResponseTemplate::new(403).set_body_json(json!({"message": "Resource not accessible"}));
        }
        let parts: Vec<&str> = req.url.path().trim_start_matches('/').split('/').collect();
        let ["repos", owner, name, "pulls", number, "requested_reviewers"] = parts.as_slice() else {
            return not_found();
        };
        let Ok(body) = serde_json::from_slice::<Value>(&req.body) else {
            return ResponseTemplate::new(400);
        };
        let Some(repo) = s
            .repos
            .iter()
            .find(|(_, r)| r.owner.eq_ignore_ascii_case(owner) && r.name.eq_ignore_ascii_case(name))
            .map(|(id, _)| id.clone())
        else {
            return not_found();
        };
        let number: u64 = number.parse().unwrap_or_default();
        let Some(pull) = s
            .pr
            .pulls
            .iter()
            .find(|(_, p)| p.repo == repo && p.number == number)
            .map(|(id, _)| id.clone())
        else {
            return not_found();
        };
        let strings = |k: &str| -> Vec<String> {
            body[k]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        };
        let (logins, slugs) = (strings("reviewers"), strings("team_reviewers"));
        let users: Vec<String> = s
            .users
            .iter()
            .filter(|(_, u)| logins.iter().any(|l| u["login"].as_str().is_some_and(|x| x.eq_ignore_ascii_case(l))))
            .map(|(id, _)| id.clone())
            .collect();
        let teams: Vec<String> = s
            .teams
            .iter()
            .filter(|(_, t)| slugs.contains(&t.slug))
            .map(|(id, _)| id.clone())
            .collect();
        *s.calls.entry("rest:remove_reviewers".into()).or_default() += 1;
        s.writes.push(("removeRequestedReviewers".into(), actor));
        let now = s.tick();
        let p = s.pr.pulls.get_mut(&pull).expect("found");
        p.requests.retain(|r| match &r.reviewer {
            FakeReviewer::User(u) => !users.contains(u),
            FakeReviewer::Team(t) => !teams.contains(t),
        });
        p.updated_at = now;
        ResponseTemplate::new(200).set_body_json(json!({"node_id": pull, "number": number}))
    }
}
