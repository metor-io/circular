//! Pull requests and their reviews (plan 16): the mirrored kinds, the summaries a pull
//! request's head carries for the queue, and a workspace's review settings.
//!
//! Pull requests sync by repo rather than by Project item (D149). Reviews, threads and review
//! comments are mirrored like issue comments and load when a pull request opens. Conversation
//! comments are [`Comment`](crate::Comment)s whose subject is the pull request (D163).

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::{
    IssueId, LabelId, MilestoneId, PullId, PullReviewId, RepoId, ReviewCommentId, RevisionId,
    TeamId, ThreadId, UserId, ViewerId,
};
use crate::live::CheckState;
use crate::object::spec;

/// Defined once, in the diff module that reads them (plan 16 §5).
pub use crate::diff::{FileStatus, Hunk, Side};

pub mod attention;

/// How long closed and merged pull requests stay in a replica by default (D149).
pub const CLOSED_DAYS: u32 = 14;

/// A pull request's fields without its body: what a replica holds (plan 16 §2.1). Its JSON is
/// a [`PullRequest`]'s without `body` and `body_at`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct PullHead {
    pub repo: RepoId,
    pub number: u64,
    pub title: String,
    pub state: PullState,
    pub draft: bool,
    /// `None` when GitHub reports a deleted account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<UserId>,
    #[serde(default)]
    pub assignees: Vec<UserId>,
    #[serde(default)]
    pub labels: Vec<LabelId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub milestone: Option<MilestoneId>,
    pub base: BranchTip,
    pub head: HeadRef,
    /// The current revision's merge base, once revisions are recorded (plan 16 §4.3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_base: Option<String>,
    /// The current head's revision, once revisions are recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<RevisionId>,
    /// How many revisions exist, for "v3".
    #[serde(default)]
    pub revisions: u32,
    /// When the current head arrived, as near as GitHub says: the later of the head commit's
    /// committer date and when Circular saw it pushed (D190). `None` until read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pushed_at: Option<DateTime<Utc>>,
    /// The Markdown files the current revision changes (plan 18), so the Docs section lists
    /// what open pull requests add and change without reading their files.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub docs: Vec<DocChange>,
    pub changed_files: u32,
    pub additions: u32,
    pub deletions: u32,
    pub mergeable: Mergeable,
    /// GitHub's `mergeStateStatus`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_state: Option<MergeState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_decision: Option<ReviewDecision>,
    /// Reviewers asked for a review who haven't given one since.
    #[serde(default)]
    pub requests: Vec<ReviewRequest>,
    /// Each reviewer's latest review that isn't pending, by [`ReviewSummary::latest`].
    #[serde(default)]
    pub latest_reviews: Vec<ReviewSummary>,
    #[serde(default)]
    pub threads: ThreadSummary,
    /// When each person last wrote on it, by user: a conversation comment, a review or a
    /// review comment. For me reads whose turn it is from it (D190).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub said: Vec<Said>,
    /// The head commit's checks and statuses, rolled up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks: Option<CheckSummary>,
    /// Its place in the base branch's merge queue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue: Option<QueueEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_merge: Option<AutoMerge>,
    /// The merge methods the repo allows, in GitHub's order: merge commit, squash, rebase.
    /// Empty until a refetch reads them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub merge_methods: Vec<MergeMethod>,
    /// Whether the base branch merges through a merge queue, so merging means enqueueing.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub queue_required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack: Option<StackPlace>,
    /// Issues GitHub will close on merge (`closingIssuesReferences`), the "Development"
    /// sidebar's links included.
    #[serde(default)]
    pub closes: Vec<IssueId>,
    /// Conversation comments.
    pub comment_count: u32,
    pub github_created_at: DateTime<Utc>,
    pub github_updated_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_by: Option<UserId>,
}
spec!(PullHead, PullRequest, PullId, unscoped);

/// A pull request in one of a workspace's review repos, or linked to one of its issues (plan
/// 16, D149). A pull request body is prose only: Circular never writes a metadata block into
/// one.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct PullRequest {
    #[serde(flatten)]
    pub fields: PullHead,
    /// The description, read lazily (gap-fill 9).
    #[serde(default)]
    pub body: String,
    /// The pull request's `updatedAt` when `body` was read, so a refetch reads the body again
    /// only after GitHub reports a change. `None` before the first read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_at: Option<DateTime<Utc>>,
}
spec!(PullRequest, PullRequest, PullId, unscoped);

impl From<PullRequest> for PullHead {
    fn from(p: PullRequest) -> Self {
        p.fields
    }
}

impl From<crate::Object<PullRequest>> for crate::Object<PullHead> {
    fn from(o: crate::Object<PullRequest>) -> Self {
        Self {
            id: o.id,
            version: o.version,
            created_at: o.created_at,
            updated_at: o.updated_at,
            derived: crate::NoDerived {},
            spec: o.spec.fields,
        }
    }
}

impl PullHead {
    /// Whether the pull request is open, draft or not.
    pub fn is_open(&self) -> bool {
        self.state == PullState::Open
    }

    /// When it stopped being open: merged or closed.
    pub fn ended_at(&self) -> Option<DateTime<Utc>> {
        if self.is_open() {
            return None;
        }
        self.merged_at.or(self.closed_at)
    }

    /// Every user it names: author, assignees, requested reviewers and who asked them,
    /// reviewers, who merged it and who enabled auto-merge. The replica sends them with it.
    pub fn people(&self) -> impl Iterator<Item = &UserId> {
        self.author
            .iter()
            .chain(&self.assignees)
            .chain(self.requests.iter().flat_map(|r| {
                let user = match &r.reviewer {
                    Reviewer::User(u) => Some(u),
                    Reviewer::Team { .. } => None,
                };
                user.into_iter().chain(&r.by)
            }))
            .chain(self.latest_reviews.iter().map(|r| &r.author))
            .chain(self.said.iter().map(|s| &s.user))
            .chain(&self.merged_by)
            .chain(self.auto_merge.iter().filter_map(|a| a.enabled_by.as_ref()))
    }

    /// Whether `user` asked for, wrote, is assigned to or was asked to review it, as
    /// `involves:` reads it.
    pub fn involves(&self, user: &UserId) -> bool {
        self.author.as_ref() == Some(user)
            || self.assignees.contains(user)
            || self.requested(user)
            || self.reviewed_by(user)
    }

    /// Whether `user` has a pending review request.
    pub fn requested(&self, user: &UserId) -> bool {
        self.requests
            .iter()
            .any(|r| matches!(&r.reviewer, Reviewer::User(u) if u == user))
    }

    /// Whether `user` has a submitted review.
    pub fn reviewed_by(&self, user: &UserId) -> bool {
        self.latest_reviews.iter().any(|r| &r.author == user)
    }

    /// Whether it belongs to the Docs section (plan 18): its current revision changes a
    /// Markdown file, or it is one Circular opened to edit a document, which may not change
    /// anything yet.
    pub fn edits_docs(&self) -> bool {
        !self.docs.is_empty() || self.head.name.starts_with(crate::document::REVIEW_PREFIX)
    }

    /// Whether its current revision changes `path`.
    pub fn changes_doc(&self, path: &str) -> Option<&DocChange> {
        self.docs.iter().find(|d| d.path == path)
    }

    /// Whether its head branch is in its own repo, so a writer of the repo can push to it.
    pub fn head_in_repo(&self) -> bool {
        self.head.repo.as_ref() == Some(&self.repo)
    }
}

/// A Markdown file a pull request changes (plan 18).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct DocChange {
    pub path: String,
    pub status: FileStatus,
}

impl DocChange {
    /// The Markdown files among a revision's.
    pub fn of(files: &[RevisionFile]) -> Vec<Self> {
        files
            .iter()
            .filter(|f| crate::Document::is_markdown(&f.path))
            .map(|f| Self { path: f.path.clone(), status: f.status })
            .collect()
    }
}

/// Where a pull request stands.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum PullState {
    Open,
    Closed,
    Merged,
}

/// A branch and the commit it pointed at when last read.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct BranchTip {
    /// The branch name, such as `main`.
    pub name: String,
    pub oid: String,
}

/// A pull request's head branch.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct HeadRef {
    pub name: String,
    /// The repo holding the branch: the base repo, or a fork. `None` when the fork is gone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<RepoId>,
    /// The head repo owner's login, to show `fork:branch`. Forks aren't mirrored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    pub oid: String,
}

/// Whether GitHub can merge the head into the base without conflicts.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Mergeable {
    Mergeable,
    Conflicting,
    /// GitHub hasn't computed it yet.
    #[default]
    Unknown,
}

/// GitHub's `mergeStateStatus`: whether merging is allowed now, and if not, why.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum MergeState {
    Behind,
    Blocked,
    Clean,
    Dirty,
    Draft,
    HasHooks,
    Unknown,
    Unstable,
}

/// GitHub's overall review verdict under the base branch's rules.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ReviewDecision {
    ReviewRequired,
    Approved,
    ChangesRequested,
}

/// A pending review request (plan 16 §2.2).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ReviewRequest {
    pub reviewer: Reviewer,
    /// The latest `ReviewRequestedEvent` for this reviewer, if GitHub's timeline still shows
    /// one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_at: Option<DateTime<Utc>>,
    /// Who asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<UserId>,
}

/// Who a review is requested from.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Reviewer {
    User(UserId),
    /// A team, by node id and slug. Teams aren't mirrored, so the slug names it.
    Team { id: TeamId, slug: String },
}

/// A reviewer's latest review that isn't pending.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ReviewSummary {
    pub review: PullReviewId,
    pub author: UserId,
    pub state: ReviewState,
    /// The head it reviewed. `None` when GitHub no longer has that commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    pub submitted_at: DateTime<Utc>,
}

impl ReviewSummary {
    /// Each author's latest review, as GitHub's `latestOpinionatedReviews` plus authors who
    /// only commented: an approval, change request or dismissal stands over later comments,
    /// and a commented-only reviewer keeps their latest comment, so "since my last review"
    /// can start from it. Sorted by author.
    pub fn latest(reviews: impl IntoIterator<Item = ReviewSummary>) -> Vec<ReviewSummary> {
        let mut by_author: BTreeMap<UserId, ReviewSummary> = BTreeMap::new();
        for r in reviews {
            let rank = |s: &ReviewSummary| (s.state != ReviewState::Commented, s.submitted_at);
            match by_author.get(&r.author) {
                Some(held) if rank(held) >= rank(&r) => {}
                _ => {
                    by_author.insert(r.author.clone(), r);
                }
            }
        }
        by_author.into_values().collect()
    }
}

/// When one person last wrote on a pull request (D190).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Said {
    pub user: UserId,
    pub at: DateTime<Utc>,
}

/// A submitted review's verdict.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ReviewState {
    Commented,
    Approved,
    ChangesRequested,
    Dismissed,
}

/// A pull request's review threads, counted.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ThreadSummary {
    pub total: u32,
    pub unresolved: u32,
}

impl ThreadSummary {
    /// Counts `threads`.
    pub fn of<'a>(threads: impl IntoIterator<Item = &'a ReviewThread>) -> Self {
        threads.into_iter().fold(Self::default(), |mut s, t| {
            s.total += 1;
            s.unresolved += u32::from(!t.resolved);
            s
        })
    }
}

/// The head commit's check runs and status contexts, rolled up.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct CheckSummary {
    /// GitHub's rollup: failing if any check failed, else pending if any is running.
    pub state: CheckState,
    pub total: u32,
    pub failing: u32,
    pub pending: u32,
    /// Failing checks that branch protection requires.
    pub required_failing: u32,
}

/// A pull request's entry in its base branch's merge queue.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct QueueEntry {
    /// 1 for the next to merge; 0 while a client shows an enqueue GitHub hasn't placed yet.
    pub position: u32,
    pub state: QueueState,
    pub enqueued_at: DateTime<Utc>,
    /// GitHub's estimate of the seconds until it merges.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eta_secs: Option<u64>,
}

/// GitHub's `MergeQueueEntryState`.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum QueueState {
    Queued,
    AwaitingChecks,
    Mergeable,
    Unmergeable,
    Locked,
}

/// Auto-merge, once enabled.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct AutoMerge {
    pub method: MergeMethod,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled_by: Option<UserId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled_at: Option<DateTime<Utc>>,
}

/// How a pull request is merged.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum MergeMethod {
    Merge,
    Squash,
    Rebase,
}

impl MergeMethod {
    /// GitHub's `PullRequestMergeMethod`.
    pub const fn as_github(self) -> &'static str {
        match self {
            Self::Merge => "MERGE",
            Self::Squash => "SQUASH",
            Self::Rebase => "REBASE",
        }
    }
}

/// A pull request's layer in a GitHub stack.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct StackPlace {
    /// The stack's node id.
    pub stack: String,
    /// 1 for the bottom layer, next to the trunk.
    pub position: u32,
    /// How many layers the stack has.
    pub size: u32,
}

/// A submitted review (plan 16 §2.3). Pending reviews are never stored here: only their author
/// can see them (D151).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct PullReview {
    pub pull: PullId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<UserId>,
    pub state: ReviewState,
    #[serde(default)]
    pub body: String,
    /// The head it reviewed; `None` when GitHub no longer has the commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    pub submitted_at: DateTime<Utc>,
}
spec!(PullReview, PullReview, PullReviewId, unscoped);

/// A thread of review comments on a file or some of its lines.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ReviewThread {
    pub pull: PullId,
    pub path: String,
    /// Where it sits on the current head. An outdated thread keeps where it was written.
    pub subject: ThreadSubject,
    /// Where it was written: GitHub's original lines, on `original_commit`.
    pub original: ThreadSubject,
    /// The first comment's `originalCommit`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_commit: Option<String>,
    pub outdated: bool,
    pub resolved: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_by: Option<UserId>,
    /// Its comments, oldest first.
    pub comments: Vec<ReviewCommentId>,
}
spec!(ReviewThread, ReviewThread, ThreadId, unscoped);

/// What a thread comments on. Lines are GitHub's: 1-based file lines on one side of the diff,
/// as `addPullRequestReviewThread` takes them.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "on", rename_all = "snake_case")]
pub enum ThreadSubject {
    Line {
        side: Side,
        line: u32,
        /// The first line of a multi-line range.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start: Option<LineRef>,
    },
    /// The whole file.
    File,
}

/// A line on one side of a diff.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineRef {
    pub side: Side,
    pub line: u32,
}

/// One comment in a review thread.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ReviewComment {
    pub pull: PullId,
    pub thread: ThreadId,
    /// The review it was submitted with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<PullReviewId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<UserId>,
    pub body: String,
    /// The commit it was written on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// GitHub's `minimizedReason` when the comment is hidden, such as `outdated` or `spam`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimized: Option<String>,
    pub github_created_at: DateTime<Utc>,
    pub github_updated_at: DateTime<Utc>,
}
spec!(ReviewComment, ReviewComment, ReviewCommentId, unscoped);

/// One head of a pull request as Circular saw it, so old revisions stay addressable after a
/// force push (plan 16 §4.3). Derived: rebuildable from GitHub's timeline and the compare API.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct PullRevision {
    pub pull: PullId,
    /// 1, 2, 3: "v3".
    pub ordinal: u32,
    pub head: String,
    /// The base branch's tip when observed.
    pub base_tip: String,
    pub merge_base: String,
    pub kind: RevisionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pushed_by: Option<UserId>,
    pub observed_at: DateTime<Utc>,
    pub files: Vec<RevisionFile>,
    /// Whether GitHub's file list was cut off.
    #[serde(default)]
    pub truncated: bool,
}
spec!(PullRevision, PullRevision, RevisionId, unscoped);

/// How a revision came about.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum RevisionKind {
    Opened,
    Push,
    ForcePush,
    BaseChanged,
    /// Rebuilt from history when Circular first saw the pull request.
    Reconstructed,
}

/// One changed file of a revision.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct RevisionFile {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_path: Option<String>,
    pub status: FileStatus,
    /// At the merge base; `None` when added.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_blob: Option<String>,
    /// `None` when removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_blob: Option<String>,
    pub additions: u32,
    pub deletions: u32,
    /// The larger side's size in bytes.
    pub size: u64,
    pub binary: bool,
    pub generated: bool,
    /// GitHub's hunks, the lines it accepts comments on. `None` when GitHub sent no patch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hunks: Option<Vec<Hunk>>,
}

/// What GitHub holds for one user on one pull request, read with their token (plan 16 §8,
/// D150). Delivered only to `owner`. Mirrored from phase 3 of plan 16 on.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct PullViewer {
    pub owner: UserId,
    pub pull: PullId,
    /// `viewerViewedState` by path.
    #[serde(default)]
    pub viewed: BTreeMap<String, ViewedState>,
    /// The owner's pending review, if they have one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<PendingReview>,
    pub can: ViewerCan,
    pub permission: RepoPermission,
    /// The head the viewed marks were read at.
    pub head: String,
    /// When GitHub was last read for it.
    pub read_at: DateTime<Utc>,
    /// When its owner last opened the pull request in Circular or wrote to it. The 15-minute
    /// poll covers open pull requests opened in the last 7 days (plan 16 §8).
    pub opened_at: DateTime<Utc>,
}
spec!(PullViewer, PullViewer, ViewerId, unscoped);

impl PullViewer {
    /// How many of the files GitHub lists are marked viewed, and how many it lists.
    pub fn viewed_count(&self) -> (usize, usize) {
        let viewed = self.viewed.values().filter(|s| **s == ViewedState::Viewed).count();
        (viewed, self.viewed.len())
    }
}

/// Whether a user marked a file viewed.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ViewedState {
    Viewed,
    Unviewed,
    /// Viewed, then changed by a push.
    Dismissed,
}

/// A user's pending review.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct PendingReview {
    /// The review's node id.
    pub id: String,
    #[serde(default)]
    pub body: String,
    /// The commit it was started on.
    pub commit: String,
    #[serde(default)]
    pub threads: Vec<PendingThread>,
    #[serde(default)]
    pub replies: Vec<PendingReply>,
}

/// A new thread in a pending review.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct PendingThread {
    /// The comment's node id.
    pub id: String,
    pub path: String,
    /// Where it sits; for an outdated draft, where it sat on `original_commit`.
    pub subject: ThreadSubject,
    pub body: String,
    /// Whether a push moved the head past its lines, as a submitted thread's `outdated`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub outdated: bool,
    /// The commit it was written on, which an outdated draft's lines are read from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_commit: Option<String>,
}

/// A reply to an existing thread in a pending review.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct PendingReply {
    /// The comment's node id.
    pub id: String,
    pub thread: ThreadId,
    pub body: String,
}

/// What GitHub lets the viewer do on a pull request (`viewerCan*`).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ViewerCan {
    pub update: bool,
    pub merge_as_admin: bool,
    pub enable_auto_merge: bool,
    pub apply_suggestions: bool,
}

/// A user's permission on a repository.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum RepoPermission {
    None,
    Read,
    Triage,
    Write,
    Maintain,
    Admin,
}

/// A workspace's pull-request review settings (plan 16 §2.5). Off until turned on.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ReviewConfig {
    pub enabled: bool,
    /// Repos whose pull requests the workspace syncs (D149). Turning review on with none
    /// fills in the repos of the workspace's issues.
    #[serde(default)]
    pub repos: Vec<RepoId>,
    /// How long closed and merged pull requests stay in the replica.
    #[serde(default = "closed_days")]
    pub closed_days: u32,
    /// Logins treated as AI reviewers, beside GitHub's bots (D158).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ai_reviewers: Vec<String>,
}

const fn closed_days() -> u32 {
    CLOSED_DAYS
}

impl Default for ReviewConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            repos: Vec::new(),
            closed_days: CLOSED_DAYS,
            ai_reviewers: Vec::new(),
        }
    }
}

impl ReviewConfig {
    /// Whether review is on and covers `repo`.
    pub fn covers(&self, repo: &RepoId) -> bool {
        self.enabled && self.repos.contains(repo)
    }

    /// Whether a pull request belongs in the replica by repo at `now`: open, or ended within
    /// `closed_days`, in a covered repo. Pull requests linked to the workspace's issues belong
    /// too, whatever their repo; see [`PullHead::closes`].
    pub fn includes(&self, pull: &PullHead, now: DateTime<Utc>) -> bool {
        self.covers(&pull.repo)
            && (pull.is_open()
                || pull
                    .ended_at()
                    .is_none_or(|t| now - t <= Duration::days(i64::from(self.closed_days))))
    }

    /// Whether `issues` holds an issue `pull` closes.
    pub fn linked(pull: &PullHead, issues: &BTreeSet<IssueId>) -> bool {
        pull.closes.iter().any(|i| issues.contains(i))
    }
}

/// What kind of reviewer a user is, so a client can fold and filter bots' and AI reviewers'
/// comments (D158).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum ReviewerKind {
    #[default]
    Human,
    /// A `Bot` account that isn't a known AI reviewer, such as CI or a dependency updater.
    Bot,
    /// A bot [`AI_REVIEWERS`] names, or a login in the workspace's
    /// [`ReviewConfig::ai_reviewers`].
    Ai,
}

/// Bot logins every workspace treats as AI reviewers, beside its own list. Only `Bot`
/// accounts match, so a person who shares one of these logins stays human.
pub const AI_REVIEWERS: &[&str] = &[
    "copilot-pull-request-reviewer",
    "copilot",
    "coderabbitai",
    "gemini-code-assist",
    "greptile-apps",
    "sourcery-ai",
    "cursor",
    "claude",
];

impl ReviewerKind {
    /// Classifies `user` against `ai_reviewers`, the workspace's list of AI reviewer logins.
    /// Logins compare without case and without the `[bot]` suffix REST adds.
    pub fn of(user: &crate::User, ai_reviewers: &[String]) -> Self {
        let bare = |l: &str| l.strip_suffix("[bot]").unwrap_or(l).to_ascii_lowercase();
        let login = bare(&user.login);
        if ai_reviewers.iter().any(|l| bare(l) == login)
            || (user.bot && AI_REVIEWERS.contains(&login.as_str()))
        {
            Self::Ai
        } else if user.bot {
            Self::Bot
        } else {
            Self::Human
        }
    }

    /// Whether the user is a person.
    pub fn is_human(&self) -> bool {
        *self == Self::Human
    }
}

/// Which kind of thing a conversation comment is on (D163).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "snake_case")]
pub enum CommentSubject {
    Issue(IssueId),
    Pull(PullId),
}

impl CommentSubject {
    /// The subject's node id.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Issue(i) => i.as_str(),
            Self::Pull(p) => p.as_str(),
        }
    }

    /// The issue, if the subject is one.
    pub fn issue(&self) -> Option<&IssueId> {
        match self {
            Self::Issue(i) => Some(i),
            Self::Pull(_) => None,
        }
    }

    /// The pull request, if the subject is one.
    pub fn pull(&self) -> Option<&PullId> {
        match self {
            Self::Pull(p) => Some(p),
            Self::Issue(_) => None,
        }
    }
}

impl From<IssueId> for CommentSubject {
    fn from(i: IssueId) -> Self {
        Self::Issue(i)
    }
}

impl From<PullId> for CommentSubject {
    fn from(p: PullId) -> Self {
        Self::Pull(p)
    }
}

impl core::fmt::Display for CommentSubject {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(author: &str, state: ReviewState, at: &str) -> ReviewSummary {
        ReviewSummary {
            review: PullReviewId::from(format!("PRR_{author}_{at}")),
            author: UserId::from(author.to_owned()),
            state,
            commit: None,
            submitted_at: at.parse().unwrap(),
        }
    }

    #[test]
    fn latest_reviews_keep_opinions_over_later_comments() {
        let got = ReviewSummary::latest([
            summary("a", ReviewState::Approved, "2026-12-01T00:00:00Z"),
            summary("a", ReviewState::Commented, "2026-12-02T00:00:00Z"),
            summary("b", ReviewState::Commented, "2026-12-01T00:00:00Z"),
            summary("b", ReviewState::Commented, "2026-12-03T00:00:00Z"),
            summary("c", ReviewState::ChangesRequested, "2026-12-01T00:00:00Z"),
            summary("c", ReviewState::Approved, "2026-12-04T00:00:00Z"),
        ]);
        let states: Vec<_> = got.iter().map(|r| (r.author.as_str(), r.state, r.submitted_at.to_rfc3339())).collect();
        assert_eq!(
            states,
            [
                ("a", ReviewState::Approved, "2026-12-01T00:00:00+00:00".to_owned()),
                ("b", ReviewState::Commented, "2026-12-03T00:00:00+00:00".to_owned()),
                ("c", ReviewState::Approved, "2026-12-04T00:00:00+00:00".to_owned()),
            ]
        );
    }

    #[test]
    fn reviewers_classify_by_bot_and_list() {
        let user = |login: &str, bot: bool| crate::User {
            login: login.into(),
            name: None,
            avatar_url: String::new(),
            bot,
            reviewer: ReviewerKind::Human,
        };
        let list = vec!["acme-review[bot]".to_owned(), "Robo".to_owned()];
        assert_eq!(ReviewerKind::of(&user("ana", false), &list), ReviewerKind::Human);
        assert_eq!(ReviewerKind::of(&user("dependabot", true), &list), ReviewerKind::Bot);
        assert_eq!(ReviewerKind::of(&user("copilot-pull-request-reviewer", true), &[]), ReviewerKind::Ai);
        assert_eq!(ReviewerKind::of(&user("coderabbitai[bot]", true), &[]), ReviewerKind::Ai);
        // The built-in list covers bots only; the workspace's covers anyone.
        assert_eq!(ReviewerKind::of(&user("claude", false), &[]), ReviewerKind::Human);
        assert_eq!(ReviewerKind::of(&user("acme-review", true), &list), ReviewerKind::Ai);
        assert_eq!(ReviewerKind::of(&user("robo", false), &list), ReviewerKind::Ai);
        let mut u = user("robo", false);
        let reviews = ReviewConfig {
            ai_reviewers: list,
            ..ReviewConfig::default()
        };
        u.classify(Some(&reviews));
        assert_eq!(u.reviewer, ReviewerKind::Ai);
        // Never stored: the field is absent for a person.
        let json = serde_json::to_value(user("ana", false)).unwrap();
        assert!(json.get("reviewer").is_none());
        assert_eq!(serde_json::to_value(&u).unwrap()["reviewer"], "ai");
    }
}
