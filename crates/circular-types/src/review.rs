//! Writes to pull requests and their reviews (plan 16 §9): the request bodies, the typed
//! [`PullPatch`] that drives the write, the client's overlay and undo, and what every write
//! answers.
//!
//! Every write runs with the acting user's token and refetches what it touched (plan 05 §1).
//! Drafts live in GitHub's pending review (D151), which only its author sees, so they show in
//! the author's [`PullViewer`].

use serde::{Deserialize, Serialize};

use crate::api::double_option;
use crate::ids::{LabelId, MilestoneId, ReviewCommentId, TeamId, UserId};
use crate::object::Object;
use crate::pull::{
    MergeMethod, PullHead, PullRequest, PullReview, PullState, PullViewer, ReviewComment,
    ReviewState, ReviewThread, Reviewer, ThreadSubject,
};
use crate::write::{BodyEdit, SetEdit};

/// `PUT …/pulls/{id}/viewed`: marks files viewed or not viewed. Several paths go as one
/// aliased batch, for "mark folder viewed" (plan 16 §9.1).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct MarkViewed {
    pub paths: Vec<String>,
    pub viewed: bool,
}

/// `POST …/pulls/{id}/review/threads`: a new thread in the caller's pending review, which the
/// first one starts (D151).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct NewThread {
    pub path: String,
    /// GitHub's lines on the current head's diff. The server refuses lines outside GitHub's
    /// hunks with `line_not_commentable`.
    pub subject: ThreadSubject,
    pub body: String,
}

/// `POST …/pulls/{id}/threads/{thread}/replies`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct NewReply {
    pub body: String,
    /// Adds the reply to the caller's pending review, starting one if needed, rather than
    /// posting it at once.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending: bool,
}

/// `POST …/pulls/{id}/review/submit`: submits the caller's pending review, or with none, a
/// review of only a body.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct SubmitReview {
    pub event: ReviewEvent,
    #[serde(default)]
    pub body: String,
}

/// What submitting a review says.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ReviewEvent {
    Comment,
    Approve,
    RequestChanges,
}

impl ReviewEvent {
    /// GitHub's `PullRequestReviewEvent`.
    pub const fn as_github(self) -> &'static str {
        match self {
            Self::Comment => "COMMENT",
            Self::Approve => "APPROVE",
            Self::RequestChanges => "REQUEST_CHANGES",
        }
    }

    /// The state the submitted review has.
    pub const fn state(self) -> ReviewState {
        match self {
            Self::Comment => ReviewState::Commented,
            Self::Approve => ReviewState::Approved,
            Self::RequestChanges => ReviewState::ChangesRequested,
        }
    }
}

/// `POST …/pulls/{id}/reviewers`: reviewers to ask and to stop asking (plan 16 §9.4).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct ReviewersEdit {
    #[serde(default, skip_serializing_if = "ReviewerSet::is_empty")]
    pub add: ReviewerSet,
    #[serde(default, skip_serializing_if = "ReviewerSet::is_empty")]
    pub remove: ReviewerSet,
}

/// Users and teams, by node id.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct ReviewerSet {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub users: Vec<UserId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub teams: Vec<TeamId>,
}

impl ReviewerSet {
    /// Whether it names no one.
    pub fn is_empty(&self) -> bool {
        self.users.is_empty() && self.teams.is_empty()
    }

    /// Whether it names `r`.
    pub fn contains(&self, r: &Reviewer) -> bool {
        match r {
            Reviewer::User(u) => self.users.contains(u),
            Reviewer::Team { id, .. } => self.teams.contains(id),
        }
    }
}

impl ReviewersEdit {
    /// Whether the edit changes nothing.
    pub fn is_empty(&self) -> bool {
        self.add.is_empty() && self.remove.is_empty()
    }

    /// Applies the edit to a pull request's requests, as the write is expected to land. A team
    /// added here shows by id until the refetch brings its slug.
    pub fn apply(&self, pull: &mut PullHead) {
        pull.requests.retain(|r| !self.remove.contains(&r.reviewer));
        let added = self
            .add
            .users
            .iter()
            .map(|u| Reviewer::User(u.clone()))
            .chain(self.add.teams.iter().map(|t| Reviewer::Team {
                id: t.clone(),
                slug: t.to_string(),
            }));
        for reviewer in added {
            if !pull.requests.iter().any(|r| r.reviewer == reviewer) {
                pull.requests.push(crate::pull::ReviewRequest {
                    reviewer,
                    requested_at: None,
                    by: None,
                });
            }
        }
    }

    /// The edit that undoes this one on `pull` as it was before: asks again whoever this one
    /// removed and stops asking whoever it newly added.
    pub fn inverse(&self, pull: &PullHead) -> Self {
        let asked = |r: &Reviewer| pull.requests.iter().any(|q| q.reviewer == *r);
        let mut out = Self::default();
        for u in &self.add.users {
            if !asked(&Reviewer::User(u.clone())) {
                out.remove.users.push(u.clone());
            }
        }
        for r in pull.requests.iter().filter(|r| self.remove.contains(&r.reviewer)) {
            match &r.reviewer {
                Reviewer::User(u) => out.add.users.push(u.clone()),
                Reviewer::Team { id, .. } => out.add.teams.push(id.clone()),
            }
        }
        for t in &self.add.teams {
            let known = pull
                .requests
                .iter()
                .any(|r| matches!(&r.reviewer, Reviewer::Team { id, .. } if id == t));
            if !known {
                out.remove.teams.push(t.clone());
            }
        }
        out
    }
}

/// Opening or closing a pull request. Merging is a write of its own (plan 16 §9.5).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PullStateChange {
    Open,
    Closed,
}

/// `PATCH …/pulls/{id}`: a partial update of a pull request (plan 16 §9.4). One patch drives
/// the write, the client's overlay and undo, as [`IssuePatch`](crate::IssuePatch) does (D87).
/// `None` leaves a field alone; `milestone: Some(None)` clears it.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct PullPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The new description and the one it was based on (D89): the server refuses it with
    /// `edit_conflict` if GitHub's body no longer equals `base`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<BodyEdit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignees: Option<SetEdit<UserId>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<SetEdit<LabelId>>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    pub milestone: Option<Option<MilestoneId>>,
    /// `true` converts to a draft, `false` marks ready for review.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<PullStateChange>,
}

impl PullPatch {
    /// Whether the patch changes nothing.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Whether the patch goes through `updatePullRequest`.
    pub fn touches_fields(&self) -> bool {
        self.title.is_some()
            || self.body.is_some()
            || self.assignees.is_some()
            || self.labels.is_some()
            || self.milestone.is_some()
    }

    /// Applies the patch to a pull request's head and description, as the write is expected
    /// to land.
    pub fn apply(&self, pull: &mut PullHead, body: &mut Option<String>) {
        if let Some(t) = &self.title {
            pull.title.clone_from(t);
        }
        if let Some(b) = &self.body {
            *body = Some(b.prose.clone());
        }
        if let Some(e) = &self.assignees {
            pull.assignees = e.applied(&pull.assignees);
        }
        if let Some(e) = &self.labels {
            pull.labels = e.applied(&pull.labels);
        }
        if let Some(m) = &self.milestone {
            pull.milestone.clone_from(m);
        }
        if let Some(d) = self.draft {
            pull.draft = d;
        }
        if let Some(s) = self.state
            && pull.state != PullState::Merged
        {
            pull.state = match s {
                PullStateChange::Open => PullState::Open,
                PullStateChange::Closed => PullState::Closed,
            };
        }
    }

    /// The patch that undoes this one, from the pull request before it applied. A description
    /// undo carries the edited text as its base, so a later edit on GitHub makes it a
    /// conflict rather than an overwrite.
    pub fn inverse(&self, pull: &PullHead) -> Self {
        Self {
            title: self.title.as_ref().map(|_| pull.title.clone()),
            body: self.body.as_ref().map(|b| BodyEdit {
                base: b.prose.clone(),
                prose: b.base.clone(),
            }),
            assignees: self
                .assignees
                .as_ref()
                .map(|_| SetEdit::Set(pull.assignees.clone())),
            labels: self.labels.as_ref().map(|_| SetEdit::Set(pull.labels.clone())),
            milestone: self.milestone.as_ref().map(|_| pull.milestone.clone()),
            draft: self.draft.map(|_| pull.draft),
            state: self.state.map(|_| {
                if pull.is_open() {
                    PullStateChange::Open
                } else {
                    PullStateChange::Closed
                }
            }),
        }
    }
}

/// `POST …/pulls/{id}/merge`: merges the pull request now (plan 16 §9.5, D159).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct MergePull {
    pub method: MergeMethod,
    /// The head the user looked at. GitHub refuses the merge if the head moved, and the
    /// server answers `pull_head_moved` with the new head.
    pub expected_head: String,
    /// The merge or squash commit's headline; GitHub's default when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headline: Option<String>,
    /// The commit message's body; GitHub's default when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

/// `POST …/pulls/{id}/enqueue`: adds the pull request to its base branch's merge queue.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Enqueue {
    pub expected_head: String,
    /// Puts it at the front of the queue, if the user's permissions allow.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub jump: bool,
}

/// `PUT …/pulls/{id}/auto-merge`: merges the pull request once its requirements are met.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct EnableAutoMerge {
    pub method: MergeMethod,
    /// Enables auto-merge on the layers of its stack below it too, bottom first.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub include_stack: bool,
    /// The head the user looked at; GitHub refuses if it moved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_head: Option<String>,
}

/// `POST …/pulls/{id}/suggestions/apply`: commits the suggestions in `comments` to the head
/// branch as the user, then resolves their threads (plan 16 §9.6, D160).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ApplySuggestions {
    /// Review comments holding one suggestion each, at most one per thread.
    pub comments: Vec<ReviewCommentId>,
    pub expected_head: String,
    /// The commit message; its first line is the headline. "Apply suggestions from code
    /// review" when absent. `Co-authored-by:` trailers for the suggestions' authors follow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl ApplySuggestions {
    /// The commit headline when the user gives none, as github.com's.
    pub const HEADLINE: &'static str = "Apply suggestions from code review";
}

/// What every pull request write answers: the objects it refetched, at the versions the
/// client's overlay waits for (plan 16 §9). They are what GitHub now holds, so a client may put
/// them straight into its replica.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct PullWriteResult {
    /// The pull request, body included.
    pub pull: Object<PullRequest>,
    /// The caller's own state on it, after writes to the pending review and viewed marks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewer: Option<Object<PullViewer>>,
    /// Reviews the write submitted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reviews: Vec<Object<PullReview>>,
    /// Threads the write touched that still exist.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub threads: Vec<Object<ReviewThread>>,
    /// Review comments the write touched that still exist.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub comments: Vec<Object<ReviewComment>>,
}
