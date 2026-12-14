//! GraphQL mutations, sent as one aliased document per batch (plan 05 §4, §6.1).
//!
//! GitHub runs a document's mutations in order and reports errors per alias, so one batch can
//! partly succeed. [`GitHub::mutate`] returns one result per mutation.

use serde_json::{Map, Value, json};

use crate::client::GitHub;
use crate::error::GitHubError;
use crate::secret::Secret;

/// Who a batch writes as (D41).
#[derive(Clone, Copy, Debug)]
pub enum Writer<'a> {
    /// The App's installation token: system writes.
    Installation(u64),
    /// A user's token: edits GitHub checks against their permissions.
    User(&'a Secret),
}

/// A Project field value, as `updateProjectV2ItemFieldValue` takes it.
#[derive(Clone, Debug, PartialEq)]
pub enum FieldInput {
    SingleSelect(String),
    Number(f64),
    /// `YYYY-MM-DD`.
    Date(String),
    Iteration(String),
    Text(String),
}

/// A field type `createProjectV2Field` can create.
#[derive(Clone, Debug, PartialEq)]
pub enum NewField {
    SingleSelect(Vec<String>),
    Number,
    Date,
    /// Iterations of `days` days starting on `start` (`YYYY-MM-DD`).
    Iteration { start: String, days: u32 },
}

/// One mutation. Node ids throughout.
#[derive(Clone, Debug, PartialEq)]
pub enum Mutation {
    UpdateIssue {
        id: String,
        title: Option<String>,
        body: Option<String>,
        assignees: Option<Vec<String>>,
        labels: Option<Vec<String>>,
        /// `Some(None)` clears the milestone.
        milestone: Option<Option<String>>,
    },
    /// `reason` is GitHub's `IssueClosedStateReason`: `COMPLETED`, `NOT_PLANNED`, `DUPLICATE`.
    CloseIssue { id: String, reason: &'static str },
    ReopenIssue { id: String },
    CreateIssue {
        repo: String,
        title: String,
        body: String,
        assignees: Vec<String>,
        labels: Vec<String>,
        milestone: Option<String>,
        parent: Option<String>,
    },
    AddSubIssue { parent: String, child: String },
    RemoveSubIssue { parent: String, child: String },
    AddBlockedBy { issue: String, blocker: String },
    RemoveBlockedBy { issue: String, blocker: String },
    SetField {
        project: String,
        item: String,
        field: String,
        value: FieldInput,
    },
    ClearField {
        project: String,
        item: String,
        field: String,
    },
    /// Sets, or with `None` clears, an issue field on an issue: how a Project field backed by
    /// one is written. A single select names the issue field's option.
    SetIssueField {
        issue: String,
        field: String,
        value: Option<FieldInput>,
    },
    /// Places the item after `after`, or first.
    MoveItem {
        project: String,
        item: String,
        after: Option<String>,
    },
    AddItem { project: String, content: String },
    AddComment { subject: String, body: String },
    UpdateComment { id: String, body: String },
    DeleteComment { id: String },
    CreateField {
        project: String,
        name: String,
        kind: NewField,
    },
    /// A branch named `name` at commit `oid`. Creates the review branch of a document
    /// (plan 14).
    CreateBranch { repo: String, name: String, oid: String },
    /// One commit on `branch` of `repo` (`owner/name`), refused unless the branch is still at
    /// `expected_head`. `additions` are paths and their new contents.
    Commit {
        repo: String,
        branch: String,
        expected_head: String,
        headline: String,
        body: String,
        additions: Vec<(String, String)>,
        deletions: Vec<String>,
    },
    /// A pull request from `head` into `base`.
    CreatePullRequest {
        repo: String,
        base: String,
        head: String,
        title: String,
        body: String,
        draft: bool,
    },
    // Pull-request review (plan 16 §9). Node ids throughout; lines are GitHub's.
    /// Marks `path` of a pull request viewed, or with `viewed` false, not viewed.
    MarkFileViewed {
        pull: String,
        path: String,
        viewed: bool,
    },
    /// Starts the viewer's pending review on `commit`, with `threads`, or submits a review
    /// at once when `event` is set. Creates the review.
    AddReview {
        pull: String,
        commit: Option<String>,
        /// GitHub's `PullRequestReviewEvent`, such as `APPROVE`.
        event: Option<&'static str>,
        body: Option<String>,
        threads: Vec<DraftThread>,
    },
    /// Adds a thread to the pending review `review`. Creates the thread.
    AddReviewThread { review: String, thread: DraftThread },
    /// Replies in `thread`, into the pending review `review` if given, else at once. Creates
    /// the comment.
    ReplyToThread {
        thread: String,
        review: Option<String>,
        body: String,
    },
    UpdateReviewComment { id: String, body: String },
    DeleteReviewComment { id: String },
    /// Submits the pending review `review` with `event`.
    SubmitReview {
        review: String,
        event: &'static str,
        body: String,
    },
    /// Deletes the pending review `review`, with its comments.
    DeleteReview { review: String },
    /// Resolves a review thread, or with `resolved` false, unresolves it.
    ResolveThread { thread: String, resolved: bool },
    /// Asks users and teams for a review, keeping those already asked.
    RequestReviews {
        pull: String,
        users: Vec<String>,
        teams: Vec<String>,
    },
    UpdatePullRequest {
        id: String,
        title: Option<String>,
        body: Option<String>,
        assignees: Option<Vec<String>>,
        labels: Option<Vec<String>>,
        /// `Some(None)` clears the milestone.
        milestone: Option<Option<String>>,
    },
    /// Converts a pull request to a draft, or with `draft` false, marks it ready for review.
    SetDraft { id: String, draft: bool },
    /// Closes a pull request, or with `open`, reopens it.
    SetPullOpen {
        id: String,
        open: bool,
    },
    /// Merges a pull request with `method` (GitHub's `PullRequestMergeMethod`), refused unless
    /// its head is still `expected_head` (plan 16 §9.5).
    MergePull {
        pull: String,
        method: &'static str,
        expected_head: String,
        headline: Option<String>,
        body: Option<String>,
    },
    /// Adds a pull request to its base branch's merge queue, at the front with `jump`.
    Enqueue {
        pull: String,
        expected_head: String,
        jump: bool,
    },
    /// Takes a pull request out of its merge queue.
    Dequeue {
        pull: String,
    },
    /// Enables auto-merge with `method`, refused if the head moved past `expected_head`.
    EnableAutoMerge {
        pull: String,
        method: &'static str,
        expected_head: Option<String>,
    },
    DisableAutoMerge {
        pull: String,
    },
}

/// A new review thread: a line, a range of lines, or with `line` `None`, the whole file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftThread {
    pub path: String,
    pub body: String,
    /// The last line and its side, `LEFT` or `RIGHT`.
    pub line: Option<(u32, &'static str)>,
    /// A range's first line and its side.
    pub start: Option<(u32, &'static str)>,
}

impl DraftThread {
    fn input(&self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("path".into(), json!(self.path));
        m.insert("body".into(), json!(self.body));
        match self.line {
            Some((line, side)) => {
                m.insert("line".into(), json!(line));
                m.insert("side".into(), json!(side));
                m.insert("subjectType".into(), json!("LINE"));
            }
            None => {
                m.insert("subjectType".into(), json!("FILE"));
            }
        }
        if let Some((line, side)) = self.start {
            m.insert("startLine".into(), json!(line));
            m.insert("startSide".into(), json!(side));
        }
        m
    }
}

/// Why one mutation in a batch failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MutationError {
    /// GitHub's error `type`, such as `FORBIDDEN` or `NOT_FOUND`, if it gave one.
    pub kind: Option<String>,
    pub message: String,
}

impl MutationError {
    /// Whether GitHub refused a Project field write because an issue field backs the field.
    pub fn needs_issue_field(&self) -> bool {
        self.message.contains("updateIssueFieldValue")
    }

    /// Whether GitHub refused a commit or merge because the branch moved past the expected head.
    pub fn is_stale_head(&self) -> bool {
        self.kind.as_deref() == Some("STALE_DATA")
            || self.message.contains("Expected branch to point to")
            || self.message.contains("Head branch was modified")
    }

    /// Whether GitHub refused for lack of permission.
    pub fn is_forbidden(&self) -> bool {
        matches!(self.kind.as_deref(), Some("FORBIDDEN" | "INSUFFICIENT_SCOPES"))
            || self.message.contains("does not have permission")
            || self.message.contains("Resource not accessible")
    }
}

/// What a successful mutation created, when it creates something.
pub type Created = Option<String>;

impl Mutation {
    /// The field name, input type and result selection.
    fn parts(&self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::UpdateIssue { .. } => ("updateIssue", "UpdateIssueInput", "issue { id }"),
            Self::CloseIssue { .. } => ("closeIssue", "CloseIssueInput", "issue { id }"),
            Self::ReopenIssue { .. } => ("reopenIssue", "ReopenIssueInput", "issue { id }"),
            Self::CreateIssue { .. } => ("createIssue", "CreateIssueInput", "issue { id }"),
            Self::AddSubIssue { .. } => ("addSubIssue", "AddSubIssueInput", "issue { id }"),
            Self::RemoveSubIssue { .. } => {
                ("removeSubIssue", "RemoveSubIssueInput", "issue { id }")
            }
            Self::AddBlockedBy { .. } => ("addBlockedBy", "AddBlockedByInput", "issue { id }"),
            Self::RemoveBlockedBy { .. } => {
                ("removeBlockedBy", "RemoveBlockedByInput", "issue { id }")
            }
            Self::SetField { .. } => (
                "updateProjectV2ItemFieldValue",
                "UpdateProjectV2ItemFieldValueInput",
                "projectV2Item { id }",
            ),
            Self::ClearField { .. } => (
                "clearProjectV2ItemFieldValue",
                "ClearProjectV2ItemFieldValueInput",
                "projectV2Item { id }",
            ),
            Self::SetIssueField { .. } => {
                ("setIssueFieldValue", "SetIssueFieldValueInput", "issue { id }")
            }
            Self::MoveItem { .. } => (
                "updateProjectV2ItemPosition",
                "UpdateProjectV2ItemPositionInput",
                "clientMutationId",
            ),
            Self::AddItem { .. } => (
                "addProjectV2ItemById",
                "AddProjectV2ItemByIdInput",
                "item { id }",
            ),
            Self::AddComment { .. } => (
                "addComment",
                "AddCommentInput",
                "commentEdge { node { id } }",
            ),
            Self::UpdateComment { .. } => (
                "updateIssueComment",
                "UpdateIssueCommentInput",
                "issueComment { id }",
            ),
            Self::DeleteComment { .. } => {
                ("deleteIssueComment", "DeleteIssueCommentInput", "clientMutationId")
            }
            Self::CreateField { .. } => (
                "createProjectV2Field",
                "CreateProjectV2FieldInput",
                "projectV2Field { ... on ProjectV2FieldCommon { id } }",
            ),
            Self::CreateBranch { .. } => ("createRef", "CreateRefInput", "ref { id }"),
            Self::Commit { .. } => (
                "createCommitOnBranch",
                "CreateCommitOnBranchInput",
                "commit { oid }",
            ),
            Self::CreatePullRequest { .. } => (
                "createPullRequest",
                "CreatePullRequestInput",
                "pullRequest { id }",
            ),
            Self::MarkFileViewed { viewed: true, .. } => {
                ("markFileAsViewed", "MarkFileAsViewedInput", "clientMutationId")
            }
            Self::MarkFileViewed { .. } => {
                ("unmarkFileAsViewed", "UnmarkFileAsViewedInput", "clientMutationId")
            }
            Self::AddReview { .. } => (
                "addPullRequestReview",
                "AddPullRequestReviewInput",
                "pullRequestReview { id }",
            ),
            Self::AddReviewThread { .. } => (
                "addPullRequestReviewThread",
                "AddPullRequestReviewThreadInput",
                "thread { id }",
            ),
            Self::ReplyToThread { .. } => (
                "addPullRequestReviewThreadReply",
                "AddPullRequestReviewThreadReplyInput",
                "comment { id }",
            ),
            Self::UpdateReviewComment { .. } => (
                "updatePullRequestReviewComment",
                "UpdatePullRequestReviewCommentInput",
                "pullRequestReviewComment { id }",
            ),
            Self::DeleteReviewComment { .. } => (
                "deletePullRequestReviewComment",
                "DeletePullRequestReviewCommentInput",
                "clientMutationId",
            ),
            Self::SubmitReview { .. } => (
                "submitPullRequestReview",
                "SubmitPullRequestReviewInput",
                "pullRequestReview { id }",
            ),
            Self::DeleteReview { .. } => (
                "deletePullRequestReview",
                "DeletePullRequestReviewInput",
                "clientMutationId",
            ),
            Self::ResolveThread { resolved: true, .. } => {
                ("resolveReviewThread", "ResolveReviewThreadInput", "thread { id }")
            }
            Self::ResolveThread { .. } => {
                ("unresolveReviewThread", "UnresolveReviewThreadInput", "thread { id }")
            }
            Self::RequestReviews { .. } => {
                ("requestReviews", "RequestReviewsInput", "pullRequest { id }")
            }
            Self::UpdatePullRequest { .. } => {
                ("updatePullRequest", "UpdatePullRequestInput", "pullRequest { id }")
            }
            Self::SetDraft { draft: true, .. } => (
                "convertPullRequestToDraft",
                "ConvertPullRequestToDraftInput",
                "pullRequest { id }",
            ),
            Self::SetDraft { .. } => (
                "markPullRequestReadyForReview",
                "MarkPullRequestReadyForReviewInput",
                "pullRequest { id }",
            ),
            Self::SetPullOpen { open: true, .. } => (
                "reopenPullRequest",
                "ReopenPullRequestInput",
                "pullRequest { id }",
            ),
            Self::SetPullOpen { .. } => (
                "closePullRequest",
                "ClosePullRequestInput",
                "pullRequest { id }",
            ),
            Self::MergePull { .. } => (
                "mergePullRequest",
                "MergePullRequestInput",
                "pullRequest { id }",
            ),
            Self::Enqueue { .. } => (
                "enqueuePullRequest",
                "EnqueuePullRequestInput",
                "mergeQueueEntry { id }",
            ),
            Self::Dequeue { .. } => (
                "dequeuePullRequest",
                "DequeuePullRequestInput",
                "mergeQueueEntry { id }",
            ),
            Self::EnableAutoMerge { .. } => (
                "enablePullRequestAutoMerge",
                "EnablePullRequestAutoMergeInput",
                "pullRequest { id }",
            ),
            Self::DisableAutoMerge { .. } => (
                "disablePullRequestAutoMerge",
                "DisablePullRequestAutoMergeInput",
                "pullRequest { id }",
            ),
        }
    }

    /// The mutation's input object.
    fn input(&self) -> Value {
        let mut m = Map::new();
        let mut put = |k: &str, v: Value| {
            m.insert(k.into(), v);
        };
        match self {
            Self::UpdateIssue {
                id,
                title,
                body,
                assignees,
                labels,
                milestone,
            } => {
                put("id", json!(id));
                if let Some(t) = title {
                    put("title", json!(t));
                }
                if let Some(b) = body {
                    put("body", json!(b));
                }
                if let Some(a) = assignees {
                    put("assigneeIds", json!(a));
                }
                if let Some(l) = labels {
                    put("labelIds", json!(l));
                }
                if let Some(ms) = milestone {
                    put("milestoneId", json!(ms));
                }
            }
            Self::CloseIssue { id, reason } => {
                put("issueId", json!(id));
                put("stateReason", json!(reason));
            }
            Self::ReopenIssue { id } => put("issueId", json!(id)),
            Self::CreateIssue {
                repo,
                title,
                body,
                assignees,
                labels,
                milestone,
                parent,
            } => {
                put("repositoryId", json!(repo));
                put("title", json!(title));
                put("body", json!(body));
                put("assigneeIds", json!(assignees));
                put("labelIds", json!(labels));
                if let Some(ms) = milestone {
                    put("milestoneId", json!(ms));
                }
                if let Some(p) = parent {
                    put("parentIssueId", json!(p));
                }
            }
            Self::AddSubIssue { parent, child } => {
                put("issueId", json!(parent));
                put("subIssueId", json!(child));
                put("replaceParent", json!(true));
            }
            Self::RemoveSubIssue { parent, child } => {
                put("issueId", json!(parent));
                put("subIssueId", json!(child));
            }
            Self::AddBlockedBy { issue, blocker } | Self::RemoveBlockedBy { issue, blocker } => {
                put("issueId", json!(issue));
                put("blockingIssueId", json!(blocker));
            }
            Self::SetField {
                project,
                item,
                field,
                value,
            } => {
                put("projectId", json!(project));
                put("itemId", json!(item));
                put("fieldId", json!(field));
                put(
                    "value",
                    match value {
                        FieldInput::SingleSelect(o) => json!({"singleSelectOptionId": o}),
                        FieldInput::Number(n) => json!({"number": n}),
                        FieldInput::Date(d) => json!({"date": d}),
                        FieldInput::Iteration(i) => json!({"iterationId": i}),
                        FieldInput::Text(t) => json!({"text": t}),
                    },
                );
            }
            Self::ClearField {
                project,
                item,
                field,
            } => {
                put("projectId", json!(project));
                put("itemId", json!(item));
                put("fieldId", json!(field));
            }
            Self::SetIssueField { issue, field, value } => {
                put("issueId", json!(issue));
                let mut f = json!({"fieldId": field});
                let key = |v: &FieldInput| match v {
                    FieldInput::SingleSelect(o) => ("singleSelectOptionId", json!(o)),
                    FieldInput::Number(n) => ("numberValue", json!(n)),
                    FieldInput::Date(d) => ("dateValue", json!(d)),
                    // Issue fields have no iterations; a text value is the nearest.
                    FieldInput::Iteration(t) | FieldInput::Text(t) => ("textValue", json!(t)),
                };
                let (k, v) = match value {
                    Some(value) => key(value),
                    None => ("delete", json!(true)),
                };
                f[k] = v;
                put("issueFields", json!([f]));
            }
            Self::MoveItem {
                project,
                item,
                after,
            } => {
                put("projectId", json!(project));
                put("itemId", json!(item));
                put("afterId", json!(after));
            }
            Self::AddItem { project, content } => {
                put("projectId", json!(project));
                put("contentId", json!(content));
            }
            Self::AddComment { subject, body } => {
                put("subjectId", json!(subject));
                put("body", json!(body));
            }
            Self::UpdateComment { id, body } => {
                put("id", json!(id));
                put("body", json!(body));
            }
            Self::DeleteComment { id } => put("id", json!(id)),
            Self::CreateField {
                project,
                name,
                kind,
            } => {
                put("projectId", json!(project));
                put("name", json!(name));
                match kind {
                    NewField::SingleSelect(options) => {
                        put("dataType", json!("SINGLE_SELECT"));
                        let opts: Vec<Value> = options
                            .iter()
                            .map(|o| json!({"name": o, "color": "GRAY", "description": ""}))
                            .collect();
                        put("singleSelectOptions", json!(opts));
                    }
                    NewField::Number => put("dataType", json!("NUMBER")),
                    NewField::Date => put("dataType", json!("DATE")),
                    NewField::Iteration { start, days } => {
                        put("dataType", json!("ITERATION"));
                        put(
                            "iterationConfiguration",
                            json!({"startDate": start, "duration": days, "iterations": []}),
                        );
                    }
                }
            }
            Self::CreateBranch { repo, name, oid } => {
                put("repositoryId", json!(repo));
                put("name", json!(format!("refs/heads/{name}")));
                put("oid", json!(oid));
            }
            Self::Commit {
                repo,
                branch,
                expected_head,
                headline,
                body,
                additions,
                deletions,
            } => {
                use base64::Engine;
                let b64 = base64::engine::general_purpose::STANDARD;
                put(
                    "branch",
                    json!({"repositoryNameWithOwner": repo, "branchName": branch}),
                );
                put("expectedHeadOid", json!(expected_head));
                put("message", json!({"headline": headline, "body": body}));
                let additions: Vec<Value> = additions
                    .iter()
                    .map(|(path, contents)| json!({"path": path, "contents": b64.encode(contents)}))
                    .collect();
                let deletions: Vec<Value> = deletions.iter().map(|p| json!({"path": p})).collect();
                put(
                    "fileChanges",
                    json!({"additions": additions, "deletions": deletions}),
                );
            }
            Self::CreatePullRequest {
                repo,
                base,
                head,
                title,
                body,
                draft,
            } => {
                put("repositoryId", json!(repo));
                put("baseRefName", json!(base));
                put("headRefName", json!(head));
                put("title", json!(title));
                put("body", json!(body));
                put("draft", json!(draft));
            }
            Self::MarkFileViewed { pull, path, .. } => {
                put("pullRequestId", json!(pull));
                put("path", json!(path));
            }
            Self::AddReview {
                pull,
                commit,
                event,
                body,
                threads,
            } => {
                put("pullRequestId", json!(pull));
                if let Some(c) = commit {
                    put("commitOID", json!(c));
                }
                if let Some(e) = event {
                    put("event", json!(e));
                }
                if let Some(b) = body {
                    put("body", json!(b));
                }
                if !threads.is_empty() {
                    // `DraftPullRequestReviewThread` takes no subject type: lines only.
                    let threads: Vec<Value> = threads
                        .iter()
                        .map(|t| {
                            let mut m = t.input();
                            m.remove("subjectType");
                            Value::Object(m)
                        })
                        .collect();
                    put("threads", json!(threads));
                }
            }
            Self::AddReviewThread { review, thread } => {
                for (k, v) in thread.input() {
                    put(&k, v);
                }
                put("pullRequestReviewId", json!(review));
            }
            Self::ReplyToThread {
                thread,
                review,
                body,
            } => {
                put("pullRequestReviewThreadId", json!(thread));
                if let Some(r) = review {
                    put("pullRequestReviewId", json!(r));
                }
                put("body", json!(body));
            }
            Self::UpdateReviewComment { id, body } => {
                put("pullRequestReviewCommentId", json!(id));
                put("body", json!(body));
            }
            Self::DeleteReviewComment { id } => put("id", json!(id)),
            Self::SubmitReview {
                review,
                event,
                body,
            } => {
                put("pullRequestReviewId", json!(review));
                put("event", json!(event));
                put("body", json!(body));
            }
            Self::DeleteReview { review } => put("pullRequestReviewId", json!(review)),
            Self::ResolveThread { thread, .. } => put("threadId", json!(thread)),
            Self::RequestReviews { pull, users, teams } => {
                put("pullRequestId", json!(pull));
                put("userIds", json!(users));
                put("teamIds", json!(teams));
                put("union", json!(true));
            }
            Self::UpdatePullRequest {
                id,
                title,
                body,
                assignees,
                labels,
                milestone,
            } => {
                put("pullRequestId", json!(id));
                if let Some(t) = title {
                    put("title", json!(t));
                }
                if let Some(b) = body {
                    put("body", json!(b));
                }
                if let Some(a) = assignees {
                    put("assigneeIds", json!(a));
                }
                if let Some(l) = labels {
                    put("labelIds", json!(l));
                }
                if let Some(ms) = milestone {
                    put("milestoneId", json!(ms));
                }
            }
            Self::SetDraft { id, .. } | Self::SetPullOpen { id, .. } => {
                put("pullRequestId", json!(id));
            }
            Self::MergePull {
                pull,
                method,
                expected_head,
                headline,
                body,
            } => {
                put("pullRequestId", json!(pull));
                put("mergeMethod", json!(method));
                put("expectedHeadOid", json!(expected_head));
                if let Some(h) = headline {
                    put("commitHeadline", json!(h));
                }
                if let Some(b) = body {
                    put("commitBody", json!(b));
                }
            }
            Self::Enqueue {
                pull,
                expected_head,
                jump,
            } => {
                put("pullRequestId", json!(pull));
                put("expectedHeadOid", json!(expected_head));
                if *jump {
                    put("jump", json!(true));
                }
            }
            // `dequeuePullRequest` names the pull request `id`.
            Self::Dequeue { pull } => put("id", json!(pull)),
            Self::EnableAutoMerge {
                pull,
                method,
                expected_head,
            } => {
                put("pullRequestId", json!(pull));
                put("mergeMethod", json!(method));
                if let Some(h) = expected_head {
                    put("expectedHeadOid", json!(h));
                }
            }
            Self::DisableAutoMerge { pull } => put("pullRequestId", json!(pull)),
        }
        Value::Object(m)
    }

    /// The id a successful result names, from its selection.
    fn created(&self, data: &Value) -> Created {
        let pick = |path: &[&str]| {
            let mut v = data;
            for p in path {
                v = v.get(p)?;
            }
            v.as_str().map(str::to_owned)
        };
        match self {
            Self::CreateIssue { .. } => pick(&["issue", "id"]),
            Self::AddItem { .. } => pick(&["item", "id"]),
            Self::AddComment { .. } => pick(&["commentEdge", "node", "id"]),
            Self::CreateField { .. } => pick(&["projectV2Field", "id"]),
            Self::CreateBranch { .. } => pick(&["ref", "id"]),
            Self::Commit { .. } => pick(&["commit", "oid"]),
            Self::CreatePullRequest { .. } => pick(&["pullRequest", "id"]),
            Self::AddReview { .. } | Self::SubmitReview { .. } => {
                pick(&["pullRequestReview", "id"])
            }
            Self::AddReviewThread { .. } => pick(&["thread", "id"]),
            Self::ReplyToThread { .. } => pick(&["comment", "id"]),
            _ => None,
        }
    }
}

/// The document and variables for `batch`: `m{i}: field(input: $v{i}) { selection }`.
pub fn document(batch: &[Mutation]) -> (String, Value) {
    let mut params = Vec::new();
    let mut fields = Vec::new();
    let mut vars = Map::new();
    for (i, m) in batch.iter().enumerate() {
        let (field, input, selection) = m.parts();
        params.push(format!("$v{i}: {input}!"));
        fields.push(format!("  m{i}: {field}(input: $v{i}) {{ {selection} }}"));
        vars.insert(format!("v{i}"), m.input());
    }
    let text = format!(
        "mutation Batch({}) {{\n{}\n}}",
        params.join(", "),
        fields.join("\n")
    );
    (text, Value::Object(vars))
}

impl GitHub {
    /// Sends `batch` as one document. The outer error is for the request as a whole (transport,
    /// HTTP, rate limits); each mutation then succeeded or failed on its own.
    pub async fn mutate(
        &self,
        writer: Writer<'_>,
        batch: &[Mutation],
    ) -> Result<Vec<Result<Created, MutationError>>, GitHubError> {
        if batch.is_empty() {
            return Ok(Vec::new());
        }
        let (text, vars) = document(batch);
        let body = json!({"query": text, "variables": vars, "operationName": "Batch"});
        let resp = self.post_graphql(writer, "Batch", &body).await?;
        let data = resp.get("data").cloned().unwrap_or(Value::Null);
        let errors = resp
            .get("errors")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if errors
            .iter()
            .any(|e| e.get("type").and_then(Value::as_str) == Some("RATE_LIMITED"))
        {
            return Err(GitHubError::RateLimited {
                what: "mutation batch".into(),
            });
        }
        let error_for = |alias: &str| {
            errors.iter().find_map(|e| {
                let at = e.get("path")?.as_array()?.first()?.as_str()?;
                (at == alias).then(|| MutationError {
                    kind: e.get("type").and_then(Value::as_str).map(str::to_owned),
                    message: e
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("mutation failed")
                        .to_owned(),
                })
            })
        };
        // Errors without a path apply to every mutation that has no data.
        let general = errors
            .iter()
            .find(|e| e.get("path").is_none())
            .map(|e| MutationError {
                kind: e.get("type").and_then(Value::as_str).map(str::to_owned),
                message: e
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("mutation failed")
                    .to_owned(),
            });
        Ok(batch
            .iter()
            .enumerate()
            .map(|(i, m)| {
                let alias = format!("m{i}");
                match data.get(&alias).filter(|v| !v.is_null()) {
                    Some(d) => Ok(m.created(d)),
                    None => Err(error_for(&alias).or_else(|| general.clone()).unwrap_or(
                        MutationError {
                            kind: None,
                            message: "GitHub returned no result".into(),
                        },
                    )),
                }
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issue_field_writes() {
        let set = Mutation::SetIssueField {
            issue: "I_1".into(),
            field: "IFSS_prio".into(),
            value: Some(FieldInput::SingleSelect("IFO_hi".into())),
        };
        let clear = Mutation::SetIssueField {
            issue: "I_1".into(),
            field: "IFD_start".into(),
            value: None,
        };
        let (text, vars) = document(&[set, clear]);
        assert!(text.contains("$v0: SetIssueFieldValueInput!"), "{text}");
        assert!(text.contains("m1: setIssueFieldValue(input: $v1) { issue { id } }"), "{text}");
        assert_eq!(
            vars,
            json!({
                "v0": {"issueId": "I_1",
                       "issueFields": [{"fieldId": "IFSS_prio", "singleSelectOptionId": "IFO_hi"}]},
                "v1": {"issueId": "I_1", "issueFields": [{"fieldId": "IFD_start", "delete": true}]},
            })
        );
    }
}
