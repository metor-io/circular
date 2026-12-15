//! The fake's pull requests for review (plan 16): heads and bases, reviews, review threads and
//! their comments, review requests with their timeline events, checks and statuses, merge
//! queues, auto-merge, stacks and linked issues, the GraphQL reads sync makes of them, and the
//! webhook payloads GitHub sends.
//!
//! These are separate from the documents' pull requests in `git`, which only plan 14's review
//! branches use.

use std::collections::{BTreeMap, HashSet};

use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use super::{FakeGitHub, INSTALLATION, State};

mod reviews;
pub(super) use reviews::ReviewersRest;

/// Every review pull request and what hangs off them.
#[derive(Default)]
pub(super) struct Prs {
    pub(super) pulls: BTreeMap<String, FakePr>,
    reviews: BTreeMap<String, FakeReview>,
    threads: BTreeMap<String, FakeThread>,
    comments: BTreeMap<String, FakeReviewComment>,
    /// Force pushes, oldest first: the pull request, the head before and after, and when.
    pub(super) force_pushes: Vec<(String, String, String, DateTime<Utc>)>,
    /// Repos whose checks, statuses and merge queue the App may not read (D161).
    denied: HashSet<String>,
    /// Each user's viewed marks, by pull request and user, then path: `VIEWED`, `UNVIEWED` or
    /// `DISMISSED`. Unlisted paths are unviewed.
    viewed: BTreeMap<(String, String), BTreeMap<String, String>>,
}

/// A pull request, as a test sets it up. Change it with [`FakeGitHub::with_pr`].
#[derive(Clone, Debug, PartialEq)]
pub struct FakePr {
    pub repo: String,
    pub number: u64,
    pub title: String,
    pub body: String,
    /// `OPEN`, `CLOSED` or `MERGED`.
    pub state: String,
    pub draft: bool,
    /// A user id.
    pub author: Option<String>,
    pub assignees: Vec<String>,
    pub labels: Vec<String>,
    pub milestone: Option<String>,
    pub base: String,
    pub base_oid: String,
    pub head: String,
    pub head_oid: String,
    /// The repo holding the head branch: the base repo by default, `None` for a deleted fork.
    pub head_repo: Option<String>,
    pub changed_files: u32,
    pub additions: u32,
    pub deletions: u32,
    /// `MERGEABLE`, `CONFLICTING` or `UNKNOWN`.
    pub mergeable: String,
    pub merge_state: String,
    /// Whether its base branch merges through a merge queue: merging is then refused and
    /// enqueueing allowed.
    pub queue_required: bool,
    /// Whether a fork head allows edits by the base repo's maintainers.
    pub maintainer_can_modify: bool,
    /// Pending review requests, oldest first.
    pub requests: Vec<FakeRequest>,
    /// Issue ids it closes on merge.
    pub closes: Vec<String>,
    pub checks: Vec<FakeCheck>,
    pub queue: Option<FakeQueue>,
    /// The merge method and who enabled it.
    pub auto_merge: Option<(String, Option<String>)>,
    /// The stack's id, this layer's position and the stack's size.
    pub stack: Option<(String, u32, u32)>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub closed_at: Option<DateTime<Utc>>,
    pub merged_at: Option<DateTime<Utc>>,
    pub merged_by: Option<String>,
}

/// A pending review request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakeRequest {
    pub reviewer: FakeReviewer,
    pub at: DateTime<Utc>,
    /// The user who asked.
    pub by: Option<String>,
}

/// Who a review is asked of: a user id or a team id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FakeReviewer {
    User(String),
    Team(String),
}

/// A check run, or a status context with `context` set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakeCheck {
    pub name: String,
    /// A run's conclusion (`SUCCESS`, `FAILURE`, …) or `IN_PROGRESS` and `QUEUED` while it
    /// runs; a context's state (`SUCCESS`, `PENDING`, `FAILURE`, `ERROR`).
    pub outcome: String,
    pub required: bool,
    /// A legacy status context rather than a check run.
    pub context: bool,
}

impl FakeCheck {
    /// A check run with `outcome`.
    pub fn run(name: &str, outcome: &str) -> Self {
        Self {
            name: name.into(),
            outcome: outcome.into(),
            required: false,
            context: false,
        }
    }

    /// A required check run with `outcome`.
    #[must_use]
    pub fn required(mut self) -> Self {
        self.required = true;
        self
    }

    fn pending(&self) -> bool {
        matches!(self.outcome.as_str(), "IN_PROGRESS" | "QUEUED" | "PENDING" | "EXPECTED" | "WAITING")
    }

    fn failing(&self) -> bool {
        matches!(
            self.outcome.as_str(),
            "FAILURE" | "ERROR" | "TIMED_OUT" | "CANCELLED" | "ACTION_REQUIRED" | "STARTUP_FAILURE"
        )
    }
}

/// A merge queue entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakeQueue {
    pub position: u32,
    pub state: String,
    pub enqueued_at: DateTime<Utc>,
}

struct FakeReview {
    pull: String,
    author: Option<String>,
    state: String,
    body: String,
    commit: String,
    submitted_at: DateTime<Utc>,
}

struct FakeThread {
    pull: String,
    path: String,
    line: u32,
    /// `LEFT` or `RIGHT`.
    side: String,
    /// A range's first line, on `side`.
    start: Option<u32>,
    /// A comment on the whole file; `line` is then 0.
    file: bool,
    outdated: bool,
    resolved: bool,
    resolved_by: Option<String>,
    comments: Vec<String>,
}

struct FakeReviewComment {
    thread: String,
    review: Option<String>,
    /// The thread's first comment, for a reply.
    reply_to: Option<String>,
    author: Option<String>,
    body: String,
    commit: String,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    /// GitHub's `minimizedReason` once hidden.
    minimized: Option<String>,
}

impl Prs {
    /// The pull requests that close `issue`, for its `closedByPullRequestsReferences`.
    pub(super) fn closing(&self, issue: &str) -> Vec<Value> {
        self.pulls
            .iter()
            .filter(|(_, p)| p.closes.iter().any(|i| i == issue))
            .map(|(id, _)| json!({"id": id}))
            .collect()
    }

    /// Renumbers the queue of `repo`'s `base` in enqueue order, from 1.
    fn renumber(&mut self, repo: &str, base: &str) {
        let mut queued: Vec<(DateTime<Utc>, u32, String)> = self
            .pulls
            .iter()
            .filter(|(_, p)| p.repo == repo && p.base == base)
            .filter_map(|(id, p)| p.queue.as_ref().map(|q| (q.enqueued_at, q.position, id.clone())))
            .collect();
        queued.sort();
        for (n, (_, _, id)) in queued.into_iter().enumerate() {
            if let Some(q) = self.pulls.get_mut(&id).and_then(|p| p.queue.as_mut()) {
                q.position = u32::try_from(n + 1).unwrap_or(u32::MAX);
            }
        }
    }
}

impl FakeGitHub {
    /// Opens a pull request from `head` onto `base` in `repo` and returns its id. The head
    /// branch starts at the base's tip with one commit adding `pr-{number}.txt`; the base
    /// branch is made from the default branch if it doesn't exist.
    pub fn add_pr(&self, repo: &str, number: u64, title: &str, base: &str, head: &str) -> String {
        let mut s = self.lock();
        let file = format!("pr-{number}.txt");
        let (base_oid, head_oid) = s.git.start_branch(repo, base, head, (&file, "1\n"));
        let id = s.insert_pr(repo, number, title, (base, base_oid), (head, head_oid));
        let p = s.pr.pulls.get_mut(&id).expect("pull request");
        (p.changed_files, p.additions) = (1, 1);
        id
    }

    /// Changes a pull request as `f` does, and bumps its `updatedAt` as GitHub does for any
    /// change but a check's.
    pub fn with_pr(&self, pull: &str, f: impl FnOnce(&mut FakePr)) {
        let mut s = self.lock();
        let now = s.tick();
        let p = s.pr.pulls.get_mut(pull).expect("pull request");
        f(p);
        p.updated_at = now;
        if p.state != "OPEN" && p.closed_at.is_none() {
            p.closed_at = Some(now);
        }
        if p.state == "MERGED" && p.merged_at.is_none() {
            p.merged_at = Some(now);
        }
    }

    /// A pull request as the fake holds it.
    pub fn pr(&self, pull: &str) -> FakePr {
        self.lock().pr.pulls[pull].clone()
    }

    /// Deletes a pull request, as GitHub does for spam.
    pub fn delete_pr(&self, pull: &str) {
        let mut s = self.lock();
        s.pr.pulls.remove(pull);
        s.comments.retain(|_, c| c.subject != pull);
    }

    /// Sets a pull request's checks without touching its `updatedAt`, as CI does.
    pub fn set_pr_checks(&self, pull: &str, checks: Vec<FakeCheck>) {
        self.lock().pr.pulls.get_mut(pull).expect("pull request").checks = checks;
    }

    /// Asks `reviewer`, a user id, to review on behalf of `by`.
    pub fn request_pr_review(&self, pull: &str, reviewer: FakeReviewer, by: Option<&str>) {
        let mut s = self.lock();
        let now = s.tick();
        let p = s.pr.pulls.get_mut(pull).expect("pull request");
        p.requests.retain(|r| r.reviewer != reviewer);
        p.requests.push(FakeRequest {
            reviewer,
            at: now,
            by: by.map(str::to_owned),
        });
        p.updated_at = now;
    }

    /// Submits a review: `APPROVED`, `CHANGES_REQUESTED`, `COMMENTED` or `DISMISSED`. The
    /// author's pending request goes, as on GitHub. Returns the review's id.
    pub fn add_pr_review(&self, pull: &str, author: &str, state: &str, body: &str) -> String {
        let mut s = self.lock();
        let id = s.next_id("PRR");
        let now = s.tick();
        let p = s.pr.pulls.get_mut(pull).expect("pull request");
        p.requests.retain(|r| r.reviewer != FakeReviewer::User(author.into()));
        p.updated_at = now;
        let commit = p.head_oid.clone();
        s.pr.reviews.insert(
            id.clone(),
            FakeReview {
                pull: pull.into(),
                author: Some(author.into()),
                state: state.into(),
                body: body.into(),
                commit,
                submitted_at: now,
            },
        );
        id
    }

    /// Starts a review thread on `line` of `path`'s head side, with its first comment, as part
    /// of `review` if given. Returns the thread's and the comment's ids.
    pub fn add_pr_thread(
        &self,
        pull: &str,
        review: Option<&str>,
        author: &str,
        path: &str,
        line: u32,
        body: &str,
    ) -> (String, String) {
        let mut s = self.lock();
        let thread = s.next_id("PRRT");
        let comment = s.next_id("PRRC");
        let now = s.tick();
        let p = s.pr.pulls.get_mut(pull).expect("pull request");
        p.updated_at = now;
        let commit = p.head_oid.clone();
        s.pr.threads.insert(
            thread.clone(),
            FakeThread {
                pull: pull.into(),
                path: path.into(),
                line,
                side: "RIGHT".into(),
                start: None,
                file: false,
                outdated: false,
                resolved: false,
                resolved_by: None,
                comments: vec![comment.clone()],
            },
        );
        s.pr.comments.insert(
            comment.clone(),
            FakeReviewComment {
                thread: thread.clone(),
                review: review.map(str::to_owned),
                reply_to: None,
                author: Some(author.into()),
                body: body.into(),
                commit,
                created_at: now,
                updated_at: now,
                minimized: None,
            },
        );
        (thread, comment)
    }

    /// Replies in a thread and returns the comment's id.
    pub fn reply_pr_thread(&self, thread: &str, author: &str, body: &str) -> String {
        let mut s = self.lock();
        let comment = s.next_id("PRRC");
        let now = s.tick();
        let t = s.pr.threads.get_mut(thread).expect("thread");
        let first = t.comments.first().cloned();
        t.comments.push(comment.clone());
        let pull = t.pull.clone();
        let p = s.pr.pulls.get_mut(&pull).expect("pull request");
        p.updated_at = now;
        let commit = p.head_oid.clone();
        s.pr.comments.insert(
            comment.clone(),
            FakeReviewComment {
                thread: thread.into(),
                review: None,
                reply_to: first,
                author: Some(author.into()),
                body: body.into(),
                commit,
                created_at: now,
                updated_at: now,
                minimized: None,
            },
        );
        comment
    }

    /// Resolves a thread as `by`, or unresolves it with `None`.
    pub fn resolve_pr_thread(&self, thread: &str, by: Option<&str>) {
        let mut s = self.lock();
        let t = s.pr.threads.get_mut(thread).expect("thread");
        t.resolved = by.is_some();
        t.resolved_by = by.map(str::to_owned);
    }

    /// The thread `comment` is in.
    pub fn pr_thread_of(&self, comment: &str) -> String {
        self.lock().pr.comments.get(comment).expect("comment").thread.clone()
    }

    /// Marks a thread outdated, as a push past its lines does.
    pub fn outdate_pr_thread(&self, thread: &str) {
        self.lock().pr.threads.get_mut(thread).expect("thread").outdated = true;
    }

    /// Hides a review comment as a maintainer does, with GitHub's reason, such as `OUTDATED`.
    pub fn minimize_pr_comment(&self, comment: &str, reason: &str) {
        let mut s = self.lock();
        let now = s.tick();
        let c = s.pr.comments.get_mut(comment).expect("review comment");
        c.minimized = Some(reason.to_owned());
        c.updated_at = now;
    }

    /// Deletes a review comment; a thread left empty goes too.
    pub fn delete_pr_comment(&self, comment: &str) {
        let mut s = self.lock();
        let Some(c) = s.pr.comments.remove(comment) else {
            return;
        };
        if let Some(t) = s.pr.threads.get_mut(&c.thread) {
            t.comments.retain(|x| x != comment);
            if t.comments.is_empty() {
                s.pr.threads.remove(&c.thread);
            }
        }
    }

    /// Adds a pull request to its base branch's merge queue, last.
    pub fn enqueue_pr(&self, pull: &str) {
        let mut s = self.lock();
        let now = s.tick();
        let p = s.pr.pulls.get_mut(pull).expect("pull request");
        p.queue = Some(FakeQueue {
            position: u32::MAX,
            state: "QUEUED".into(),
            enqueued_at: now,
        });
        p.updated_at = now;
        let (repo, base) = (p.repo.clone(), p.base.clone());
        s.pr.renumber(&repo, &base);
    }

    /// Takes a pull request out of its merge queue; those behind it move up.
    pub fn dequeue_pr(&self, pull: &str) {
        let mut s = self.lock();
        let now = s.tick();
        let p = s.pr.pulls.get_mut(pull).expect("pull request");
        p.queue = None;
        p.updated_at = now;
        let (repo, base) = (p.repo.clone(), p.base.clone());
        s.pr.renumber(&repo, &base);
    }

    /// Makes GitHub refuse the App's reads of `repo`'s checks, statuses and merge queue, as for
    /// an installation that hasn't approved D161's permissions.
    pub fn deny_review_reads(&self, repo: &str) {
        self.lock().pr.denied.insert(repo.to_owned());
    }

    // --- Deliveries -------------------------------------------------------------------------

    fn pr_ref(s: &State, pull: &str) -> Value {
        let p = &s.pr.pulls[pull];
        json!({"node_id": pull, "number": p.number,
            "head": {"ref": p.head, "sha": p.head_oid}, "base": {"ref": p.base}})
    }

    /// A `pull_request` delivery's payload.
    pub fn pr_payload(&self, pull: &str, action: &str) -> Value {
        let s = self.lock();
        json!({"action": action, "pull_request": Self::pr_ref(&s, pull),
            "repository": {"node_id": s.pr.pulls[pull].repo},
            "installation": {"id": INSTALLATION}})
    }

    /// A `pull_request_review`, `pull_request_review_comment` or `pull_request_review_thread`
    /// delivery's payload; they share their shape where sync looks.
    pub fn pr_review_payload(&self, pull: &str, action: &str) -> Value {
        self.pr_payload(pull, action)
    }

    /// An `issue_comment` delivery's payload for a comment on a pull request's conversation.
    pub fn pr_comment_payload(&self, pull: &str, comment: &str, action: &str) -> Value {
        let s = self.lock();
        json!({"action": action,
            "issue": {"node_id": pull, "number": s.pr.pulls[pull].number, "pull_request": {}},
            "comment": {"node_id": comment},
            "repository": {"node_id": s.pr.pulls[pull].repo},
            "installation": {"id": INSTALLATION}})
    }

    /// A `check_run` delivery's payload for a run on the pull request's head. With `fork`, it
    /// names no pull requests, as for a fork's head.
    pub fn check_run_payload(&self, pull: &str, fork: bool) -> Value {
        let s = self.lock();
        let p = &s.pr.pulls[pull];
        let prs = if fork { json!([]) } else { json!([{"number": p.number}]) };
        json!({"action": "completed",
            "check_run": {"head_sha": p.head_oid, "pull_requests": prs},
            "repository": {"node_id": p.repo},
            "installation": {"id": INSTALLATION}})
    }

    /// A `status` delivery's payload for the pull request's head.
    pub fn status_payload(&self, pull: &str) -> Value {
        let s = self.lock();
        let p = &s.pr.pulls[pull];
        json!({"sha": p.head_oid, "state": "success",
            "repository": {"node_id": p.repo},
            "installation": {"id": INSTALLATION}})
    }

    /// A `merge_group` delivery's payload for `repo`'s `branch`.
    pub fn merge_group_payload(&self, repo: &str, branch: &str, action: &str) -> Value {
        json!({"action": action,
            "merge_group": {"base_ref": format!("refs/heads/{branch}")},
            "repository": {"node_id": repo},
            "installation": {"id": INSTALLATION}})
    }
}

impl State {
    /// Stores an open pull request numbered `number` from `head` onto `base`, each with the
    /// commit it points at, and returns its id.
    pub(super) fn insert_pr(
        &mut self,
        repo: &str,
        number: u64,
        title: &str,
        (base, base_oid): (&str, String),
        (head, head_oid): (&str, String),
    ) -> String {
        let id = self.next_id("PR");
        let now = self.tick();
        self.pr.pulls.insert(
            id.clone(),
            FakePr {
                repo: repo.into(),
                number,
                title: title.into(),
                body: String::new(),
                state: "OPEN".into(),
                draft: false,
                author: None,
                assignees: Vec::new(),
                labels: Vec::new(),
                milestone: None,
                base: base.into(),
                base_oid,
                head: head.into(),
                head_oid,
                head_repo: Some(repo.into()),
                changed_files: 0,
                additions: 0,
                deletions: 0,
                mergeable: "MERGEABLE".into(),
                merge_state: "CLEAN".into(),
                queue_required: false,
                maintainer_can_modify: true,
                requests: Vec::new(),
                closes: Vec::new(),
                checks: Vec::new(),
                queue: None,
                auto_merge: None,
                stack: None,
                created_at: now,
                updated_at: now,
                closed_at: None,
                merged_at: None,
                merged_by: None,
            },
        );
        id
    }
}

impl State {
    fn reviewer_json(&self, r: &FakeReviewer) -> Value {
        match r {
            FakeReviewer::User(u) => {
                let mut v = self.actor(Some(u));
                if let Some(o) = v.as_object_mut() {
                    o.insert("name".into(), Value::Null);
                }
                v
            }
            FakeReviewer::Team(t) => {
                let slug = self.teams.get(t).map(|t| t.slug.clone()).unwrap_or_default();
                json!({"__typename": "Team", "id": t, "slug": slug})
            }
        }
    }

    fn review_stamp(&self, id: &str) -> Value {
        let r = &self.pr.reviews[id];
        json!({"id": id, "state": r.state, "body": r.body, "submittedAt": r.submitted_at,
            "createdAt": r.submitted_at, "commit": {"oid": r.commit},
            "author": self.actor(r.author.as_ref())})
    }

    /// Each author's latest review, or latest opinionated one, by GitHub's rules.
    fn latest_reviews(&self, pull: &str, opinionated: bool) -> Vec<Value> {
        let mut latest: BTreeMap<&str, (&String, &FakeReview)> = BTreeMap::new();
        for (id, r) in self.pr.reviews.iter().filter(|(_, r)| r.pull == pull && !r.pending()) {
            if opinionated && r.state == "COMMENTED" {
                continue;
            }
            let author = r.author.as_deref().unwrap_or_default();
            if latest.get(author).is_none_or(|(_, held)| held.submitted_at <= r.submitted_at) {
                latest.insert(author, (id, r));
            }
        }
        latest.values().map(|(id, _)| self.review_stamp(id)).collect()
    }

    /// GitHub's review decision: changes requested by anyone, else approved by anyone, else
    /// required while someone is asked.
    fn review_decision(&self, pull: &str) -> Value {
        let latest = self.latest_reviews(pull, true);
        let has = |s: &str| latest.iter().any(|r| r["state"] == s);
        if has("CHANGES_REQUESTED") {
            json!("CHANGES_REQUESTED")
        } else if has("APPROVED") {
            json!("APPROVED")
        } else if !self.pr.pulls[pull].requests.is_empty() {
            json!("REVIEW_REQUIRED")
        } else {
            Value::Null
        }
    }

    fn rollup(&self, pull: &str) -> Value {
        let p = &self.pr.pulls[pull];
        if p.checks.is_empty() || self.pr.denied.contains(&p.repo) {
            return Value::Null;
        }
        let state = if p.checks.iter().any(FakeCheck::failing) {
            "FAILURE"
        } else if p.checks.iter().any(FakeCheck::pending) {
            "PENDING"
        } else {
            "SUCCESS"
        };
        let contexts: Vec<Value> = p
            .checks
            .iter()
            .map(|c| match (c.context, c.pending()) {
                (true, _) => json!({"__typename": "StatusContext", "context": c.name, "state": c.outcome,
                    "description": null, "targetUrl": null, "createdAt": p.updated_at,
                    "isRequired": c.required}),
                (false, true) => json!({"__typename": "CheckRun", "name": c.name, "status": c.outcome,
                    "conclusion": null, "detailsUrl": null, "startedAt": p.updated_at, "completedAt": null,
                    "title": null, "isRequired": c.required,
                    "checkSuite": {"app": {"name": "GitHub Actions"}}}),
                (false, false) => json!({"__typename": "CheckRun", "name": c.name, "status": "COMPLETED",
                    "conclusion": c.outcome, "detailsUrl": null, "startedAt": p.updated_at,
                    "completedAt": p.updated_at, "title": null, "isRequired": c.required,
                    "checkSuite": {"app": {"name": "GitHub Actions"}}}),
            })
            .collect();
        json!({"state": state, "contexts": {"totalCount": contexts.len(), "nodes": contexts}})
    }

    fn pr_json(&self, id: &str) -> Value {
        let p = &self.pr.pulls[id];
        let repo = &self.repos[&p.repo];
        let page = |nodes: Vec<Value>| json!({"totalCount": nodes.len(), "nodes": nodes});
        let comments = self.comments.values().filter(|c| c.subject == id).count();
        let requests: Vec<Value> = p
            .requests
            .iter()
            .map(|r| json!({"requestedReviewer": self.reviewer_json(&r.reviewer)}))
            .collect();
        let timeline: Vec<Value> = p
            .requests
            .iter()
            .map(|r| {
                json!({"createdAt": r.at, "actor": self.actor(r.by.as_ref()),
                    "requestedReviewer": self.reviewer_json(&r.reviewer)})
            })
            .collect();
        let head_repo = p.head_repo.as_ref().map(|r| {
            let owner = self.repos.get(r).map(|r| r.owner.clone()).unwrap_or_default();
            json!({"id": r, "owner": {"login": owner}})
        });
        let denied = self.pr.denied.contains(&p.repo);
        let queue = p.queue.as_ref().filter(|_| !denied).map(|q| {
            json!({"position": q.position, "state": q.state, "enqueuedAt": q.enqueued_at,
                "estimatedTimeToMerge": 600})
        });
        let mut out = json!({
            "__typename": "PullRequest", "id": id, "number": p.number, "title": p.title,
            "state": p.state, "isDraft": p.draft,
            "createdAt": p.created_at, "updatedAt": p.updated_at,
            "closedAt": p.closed_at, "mergedAt": p.merged_at,
            "repository": self.repo_json(&p.repo),
            "author": self.actor(p.author.as_ref()),
            "mergedBy": self.actor(p.merged_by.as_ref()),
            "assignees": page(p.assignees.iter().filter_map(|u| self.users.get(u).cloned()).collect()),
            "labels": page(p.labels.iter().filter_map(|l| repo.labels.get(l).cloned()).collect()),
            "milestone": p.milestone.as_ref().and_then(|m| repo.milestones.get(m)).cloned(),
            "baseRefName": p.base, "baseRefOid": self.git.tip(&p.repo, &p.base).unwrap_or(&p.base_oid),
            "headRefName": p.head, "headRefOid": p.head_oid,
            "headRepository": head_repo,
        });
        let rest = json!({
            "changedFiles": p.changed_files, "additions": p.additions, "deletions": p.deletions,
            "mergeable": p.mergeable, "mergeStateStatus": p.merge_state,
            "isMergeQueueEnabled": p.queue_required,
            "mergeSettings": {"mergeCommitAllowed": repo.merge_methods[0],
                "squashMergeAllowed": repo.merge_methods[1], "rebaseMergeAllowed": repo.merge_methods[2]},
            "reviewDecision": self.review_decision(id),
            "comments": {"totalCount": comments},
            "reviewRequests": {"nodes": requests},
            "latestOpinionatedReviews": {"nodes": self.latest_reviews(id, true)},
            "latestReviews": {"nodes": self.latest_reviews(id, false)},
            "mergeQueueEntry": queue,
            "autoMergeRequest": p.auto_merge.as_ref().map(|(method, by)| json!({
                "mergeMethod": method, "enabledAt": p.updated_at, "enabledBy": self.actor(by.as_ref())})),
            "stack": p.stack.as_ref().map(|(sid, _, size)| json!({"id": sid, "size": size})),
            "stackEntry": p.stack.as_ref().map(|(_, pos, _)| json!({"position": pos})),
            "closingIssuesReferences": {"nodes": p.closes.iter().map(|i| json!({"id": i})).collect::<Vec<_>>()},
            "commits": {"nodes": [{"commit": {"oid": p.head_oid, "committedDate": self.git.commit_date(&p.head_oid),
                "statusCheckRollup": self.rollup(id)}}]},
            "timelineItems": {"nodes": timeline},
        });
        if let (Some(o), Value::Object(rest)) = (out.as_object_mut(), rest) {
            o.extend(rest);
        }
        out
    }

    fn thread_json(&self, id: &str, after: Option<&str>) -> Value {
        let t = &self.pr.threads[id];
        let comments: Vec<Value> = t
            .comments
            .iter()
            .filter(|c| !self.pr.pending_comment(c))
            .map(|c| self.review_comment_json(c))
            .collect();
        let on_line = !t.outdated && !t.file;
        let side = if on_line { json!(t.side) } else { Value::Null };
        let start = t.start.filter(|_| on_line);
        json!({"id": id, "path": t.path,
            "line": if on_line { json!(t.line) } else { Value::Null },
            "startLine": start, "diffSide": side,
            "startDiffSide": if start.is_some() { side.clone() } else { Value::Null },
            "originalLine": if t.file { Value::Null } else { json!(t.line) },
            "originalStartLine": t.start,
            "subjectType": if t.file { "FILE" } else { "LINE" },
            "isOutdated": t.outdated, "isResolved": t.resolved,
            "resolvedBy": self.actor(t.resolved_by.as_ref()),
            "comments": self.page(comments, after)})
    }

    fn review_comment_json(&self, id: &str) -> Value {
        let c = &self.pr.comments[id];
        json!({"id": id, "body": c.body, "createdAt": c.created_at, "updatedAt": c.updated_at,
            "isMinimized": c.minimized.is_some(), "minimizedReason": c.minimized,
            "author": self.actor(c.author.as_ref()),
            "commit": {"oid": c.commit}, "originalCommit": {"oid": c.commit},
            "pullRequestReview": c.review.as_ref().map(|r| json!({"id": r}))})
    }

    /// The pull request GraphQL the fake answers, if `op` is one: data and errors.
    pub(super) fn answer_pulls(&mut self, op: &str, vars: &Value) -> Option<(Value, Vec<Value>)> {
        let id = vars["id"].as_str().unwrap_or_default();
        let typed = |v: Option<Value>| json!({"node": v});
        let refused = |path: &[&str]| {
            json!({"type": "FORBIDDEN", "message": "Resource not accessible by integration", "path": path})
        };
        let mut errors = Vec::new();
        let data = match op {
            "PullHead" => {
                let node = self.pr.pulls.contains_key(id).then(|| self.pr_json(id));
                if let Some(p) = self.pr.pulls.get(id).filter(|p| self.pr.denied.contains(&p.repo)) {
                    if !p.checks.is_empty() {
                        errors.push(refused(&["node", "commits", "nodes", "0", "commit", "statusCheckRollup"]));
                    }
                    if p.queue.is_some() {
                        errors.push(refused(&["node", "mergeQueueEntry"]));
                    }
                }
                typed(node)
            }
            "PullBody" => typed(self.pr.pulls.get(id).map(|p| {
                json!({"__typename": "PullRequest", "body": p.body, "updatedAt": p.updated_at})
            })),
            "PullThreads" => {
                if !self.pr.pulls.contains_key(id) {
                    return Some((typed(None), errors));
                }
                let reviews: Vec<Value> = self
                    .pr
                    .reviews
                    .iter()
                    .filter(|(_, r)| r.pull == id && !r.pending())
                    .map(|(rid, _)| self.review_stamp(rid))
                    .collect();
                let threads: Vec<Value> = self
                    .pr
                    .threads
                    .iter()
                    .filter(|(_, t)| t.pull == id && self.pr.visible_thread(t))
                    .map(|(tid, _)| self.thread_json(tid, None))
                    .collect();
                typed(Some(json!({"__typename": "PullRequest",
                    "reviews": self.page(reviews, vars["reviews"].as_str()),
                    "reviewThreads": self.page(threads, vars["threads"].as_str())})))
            }
            "ThreadComments" => typed(self.pr.threads.contains_key(id).then(|| {
                let mut t = self.thread_json(id, vars["after"].as_str());
                t["__typename"] = json!("PullRequestReviewThread");
                t
            })),
            "RepoPulls" => {
                if !self.repos.contains_key(id) {
                    return Some((typed(None), errors));
                }
                let states: Vec<&str> = vars["states"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                let mut hits: Vec<(&String, &FakePr)> = self
                    .pr
                    .pulls
                    .iter()
                    .filter(|(_, p)| p.repo == id && (states.is_empty() || states.contains(&p.state.as_str())))
                    .collect();
                hits.sort_by_key(|(_, p)| std::cmp::Reverse(p.updated_at));
                let all = hits
                    .into_iter()
                    .map(|(pid, p)| {
                        json!({"id": pid, "number": p.number, "state": p.state, "updatedAt": p.updated_at,
                            "closedAt": p.closed_at, "mergedAt": p.merged_at, "headRefOid": p.head_oid})
                    })
                    .collect();
                typed(Some(json!({"__typename": "Repository",
                    "pullRequests": self.page(all, vars["after"].as_str())})))
            }
            "MergeQueue" => {
                if !self.repos.contains_key(id) {
                    return Some((typed(None), errors));
                }
                if self.pr.denied.contains(id) {
                    errors.push(refused(&["node", "mergeQueue"]));
                    return Some((typed(Some(json!({"__typename": "Repository", "mergeQueue": null}))), errors));
                }
                let branch = vars["branch"].as_str().unwrap_or_default();
                let mut entries: Vec<(u32, Value)> = self
                    .pr
                    .pulls
                    .iter()
                    .filter(|(_, p)| p.repo == id && p.base == branch)
                    .filter_map(|(pid, p)| {
                        let q = p.queue.as_ref()?;
                        Some((q.position, json!({"position": q.position, "state": q.state,
                            "enqueuedAt": q.enqueued_at, "estimatedTimeToMerge": 600,
                            "pullRequest": {"id": pid}})))
                    })
                    .collect();
                entries.sort_by_key(|(p, _)| *p);
                let nodes: Vec<Value> = entries.into_iter().map(|(_, v)| v).collect();
                typed(Some(json!({"__typename": "Repository",
                    "mergeQueue": {"entries": {"nodes": nodes}}})))
            }
            "PullChecks" => {
                let Some(p) = self.pr.pulls.get(id) else {
                    return Some((typed(None), errors));
                };
                if self.pr.denied.contains(&p.repo) && !p.checks.is_empty() {
                    errors.push(refused(&["node", "commits", "nodes", "0", "commit", "statusCheckRollup"]));
                }
                typed(Some(json!({"__typename": "PullRequest", "headRefOid": p.head_oid,
                    "commits": {"nodes": [{"commit": {"oid": p.head_oid, "statusCheckRollup": self.rollup(id)}}]}})))
            }
            "PullHistory" => {
                if !self.pr.pulls.contains_key(id) {
                    return Some((typed(None), errors));
                }
                let dated = |oid: &str| {
                    self.git
                        .commit_date(oid)
                        .map(|at| json!({"oid": oid, "committedDate": at}))
                };
                let mut items: Vec<(DateTime<Utc>, Value)> = self
                    .pr
                    .force_pushes
                    .iter()
                    .filter(|(p, ..)| p == id)
                    .map(|(_, before, after, at)| {
                        (*at, json!({"__typename": "HeadRefForcePushedEvent", "createdAt": at,
                            "beforeCommit": dated(before), "afterCommit": dated(after)}))
                    })
                    .collect();
                items.extend(self.pr.reviews.values().filter(|r| r.pull == id && !r.pending()).map(|r| {
                    (r.submitted_at, json!({"__typename": "PullRequestReview", "state": r.state,
                        "commit": dated(&r.commit)}))
                }));
                items.sort_by_key(|(at, _)| *at);
                let all = items.into_iter().map(|(_, v)| v).collect();
                typed(Some(json!({"__typename": "PullRequest",
                    "timelineItems": self.page(all, vars["after"].as_str())})))
            }
            "ReviewAccess" => {
                if !self.repos.contains_key(id) {
                    return Some((typed(None), errors));
                }
                if self.pr.denied.contains(id) {
                    errors.push(refused(&["node", "defaultBranchRef", "target", "checkSuites"]));
                    errors.push(refused(&["node", "mergeQueue"]));
                }
                typed(Some(json!({"__typename": "Repository",
                    "defaultBranchRef": {"target": {"checkSuites": {"totalCount": 0}, "status": null}},
                    "mergeQueue": null})))
            }
            _ => return None,
        };
        *self.calls.entry(op.into()).or_default() += 1;
        Some((data, errors))
    }
}
