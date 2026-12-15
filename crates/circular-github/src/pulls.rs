//! The GraphQL operations pull-request sync runs (plan 16 §4.2), with their response shapes.
//!
//! As in [`queries`](crate::queries), every lookup goes through `node(id:)`, so a deleted pull
//! request reads as a null node. Enumerations stay GitHub's strings here; sync maps them.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::client::Query;
use crate::queries::{
    ById, Connection, Count, GhActor, GhLabel, GhMilestone, GhRepo, GhUser, Login, Node, NodeData,
};

/// Pastes the fragments the pull request operations share after an operation.
macro_rules! with_fragments {
    ($op:literal) => {
        concat!(
            $op,
            "
fragment Actor on Actor { __typename login avatarUrl ... on Node { id } }
fragment Reviewer on RequestedReviewer { __typename
  ... on User { id login name avatarUrl } ... on Bot { id login avatarUrl }
  ... on Mannequin { id login avatarUrl } ... on Team { id slug } }
fragment ReviewStamp on PullRequestReview { id state submittedAt createdAt commit { oid } author { ...Actor } }
fragment PullFields on PullRequest {
  id number title state isDraft createdAt updatedAt closedAt mergedAt
  repository { id name owner { login } isPrivate isArchived }
  author { ...Actor }
  mergedBy { ...Actor }
  assignees(first: 20) { totalCount nodes { id login name avatarUrl } }
  labels(first: 50) { totalCount nodes { id name color description } }
  milestone { id number title dueOn state }
  baseRefName baseRefOid headRefName headRefOid
  headRepository { id owner { login } }
  changedFiles additions deletions mergeable mergeStateStatus reviewDecision isMergeQueueEnabled
  mergeSettings: repository { mergeCommitAllowed squashMergeAllowed rebaseMergeAllowed }
  comments { totalCount }
  reviewRequests(first: 50) { nodes { requestedReviewer { ...Reviewer } } }
  latestOpinionatedReviews(first: 50) { nodes { ...ReviewStamp } }
  latestReviews(first: 50) { nodes { ...ReviewStamp } }
  mergeQueueEntry { position state enqueuedAt estimatedTimeToMerge }
  autoMergeRequest { mergeMethod enabledAt enabledBy { ...Actor } }
  stack { id size } # stacks
  stackEntry { position } # stacks
  closingIssuesReferences(first: 25) { nodes { id } }
  commits(last: 1) { nodes { commit { oid committedDate statusCheckRollup { state
    contexts(first: 100) { totalCount nodes { __typename
      ... on CheckRun { status conclusion isRequired(pullRequestId: $id) }
      ... on StatusContext { state isRequired(pullRequestId: $id) } } } } } } }
  timelineItems(itemTypes: [REVIEW_REQUESTED_EVENT], last: 50) { nodes {
    ... on ReviewRequestedEvent { createdAt actor { ...Actor } requestedReviewer { ...Reviewer } } } }
}"
        )
    };
}

/// A commit, by oid.
#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Oid {
    pub oid: String,
}

// --- The head ----------------------------------------------------------------------------------

/// One pull request with everything its head stores (plan 16 §4.2), body aside.
pub struct PullHeadQuery;
impl Query for PullHeadQuery {
    const NAME: &'static str = "PullHead";
    const TEXT: &'static str = with_fragments!(
        "query PullHead($id: ID!) { node(id: $id) { __typename ... on PullRequest { ...PullFields } } }"
    );
    type Vars = ById;
    type Data = NodeData<GhPull>;
}

/// A pull request as `PullFields` returns it.
#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GhPull {
    pub id: String,
    pub number: u64,
    pub title: String,
    /// `OPEN`, `CLOSED` or `MERGED`.
    pub state: String,
    pub is_draft: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub closed_at: Option<DateTime<Utc>>,
    pub merged_at: Option<DateTime<Utc>>,
    pub repository: GhRepo,
    pub author: Option<GhActor>,
    pub merged_by: Option<GhActor>,
    pub assignees: Connection<GhUser>,
    pub labels: Option<Connection<GhLabel>>,
    pub milestone: Option<GhMilestone>,
    pub base_ref_name: String,
    pub base_ref_oid: String,
    pub head_ref_name: String,
    pub head_ref_oid: String,
    pub head_repository: Option<GhHeadRepo>,
    pub changed_files: u32,
    pub additions: u32,
    pub deletions: u32,
    /// `MERGEABLE`, `CONFLICTING` or `UNKNOWN`.
    pub mergeable: String,
    pub merge_state_status: Option<String>,
    pub review_decision: Option<String>,
    pub comments: Count,
    pub review_requests: Connection<GhReviewRequest>,
    pub latest_opinionated_reviews: Connection<GhReviewStamp>,
    pub latest_reviews: Connection<GhReviewStamp>,
    pub merge_queue_entry: Option<GhQueueEntry>,
    pub auto_merge_request: Option<GhAutoMerge>,
    #[serde(default)]
    pub stack: Option<GhStack>,
    #[serde(default)]
    pub stack_entry: Option<GhStackEntry>,
    pub closing_issues_references: Connection<Node>,
    pub commits: Connection<GhPullCommit>,
    pub timeline_items: Connection<GhRequestedEvent>,
    /// Whether the base branch merges through a merge queue.
    #[serde(default)]
    pub is_merge_queue_enabled: bool,
    /// The repo's allowed merge methods.
    #[serde(default)]
    pub merge_settings: Option<GhMergeSettings>,
}

/// Which merge methods a repo allows.
#[derive(Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GhMergeSettings {
    pub merge_commit_allowed: bool,
    pub squash_merge_allowed: bool,
    pub rebase_merge_allowed: bool,
}

/// The repo a head branch lives in.
#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct GhHeadRepo {
    pub id: String,
    pub owner: Login,
}

#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GhReviewRequest {
    pub requested_reviewer: Option<GhReviewer>,
}

/// A user, bot, mannequin or team asked for a review. Teams have a slug and no login.
#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GhReviewer {
    #[serde(rename = "__typename")]
    pub typename: String,
    pub id: Option<String>,
    #[serde(default)]
    pub login: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub avatar_url: Option<String>,
    #[serde(default)]
    pub slug: Option<String>,
}

/// A review as the head summarizes it.
#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GhReviewStamp {
    pub id: String,
    /// `PENDING`, `COMMENTED`, `APPROVED`, `CHANGES_REQUESTED` or `DISMISSED`.
    pub state: String,
    pub submitted_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub commit: Option<Oid>,
    pub author: Option<GhActor>,
}

#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GhQueueEntry {
    pub position: u32,
    /// GitHub's `MergeQueueEntryState`, such as `AWAITING_CHECKS`.
    pub state: String,
    pub enqueued_at: DateTime<Utc>,
    pub estimated_time_to_merge: Option<u64>,
}

#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GhAutoMerge {
    /// `MERGE`, `SQUASH` or `REBASE`.
    pub merge_method: String,
    pub enabled_at: Option<DateTime<Utc>>,
    pub enabled_by: Option<GhActor>,
}

#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct GhStack {
    pub id: String,
    pub size: u32,
}

#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct GhStackEntry {
    pub position: u32,
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
pub struct GhPullCommit {
    pub commit: GhRollupCommit,
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GhRollupCommit {
    pub oid: String,
    /// The committer date, the nearest GitHub comes to a push time (D190).
    #[serde(default)]
    pub committed_date: Option<DateTime<Utc>>,
    pub status_check_rollup: Option<GhRollup>,
}

/// A commit's checks and statuses, rolled up.
#[derive(Deserialize, Clone, Debug, PartialEq)]
pub struct GhRollup {
    /// `SUCCESS`, `FAILURE`, `ERROR`, `PENDING` or `EXPECTED`.
    pub state: String,
    pub contexts: Connection<GhContext>,
}

/// A check run or status context, as the head counts it.
#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GhContext {
    #[serde(rename = "__typename")]
    pub typename: String,
    /// A check run's `status`, such as `COMPLETED`.
    #[serde(default)]
    pub status: Option<String>,
    /// A completed check run's `conclusion`.
    #[serde(default)]
    pub conclusion: Option<String>,
    /// A status context's `state`.
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub is_required: Option<bool>,
}

/// A `ReviewRequestedEvent`, for when each request was made.
#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GhRequestedEvent {
    #[serde(default)]
    pub created_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub actor: Option<GhActor>,
    #[serde(default)]
    pub requested_reviewer: Option<GhReviewer>,
}

/// A pull request's body, read lazily (gap-fill 9).
pub struct PullBodyQuery;
impl Query for PullBodyQuery {
    const NAME: &'static str = "PullBody";
    const TEXT: &'static str =
        "query PullBody($id: ID!) { node(id: $id) { __typename ... on PullRequest { body updatedAt } } }";
    type Vars = ById;
    type Data = NodeData<GhPullBody>;
}

#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GhPullBody {
    pub body: String,
    pub updated_at: DateTime<Utc>,
}

// --- Reviews and threads -----------------------------------------------------------------------

/// Variables of [`PullThreadsQuery`]: one cursor per connection.
#[derive(Serialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct ThreadsPage {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reviews: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub threads: Option<String>,
}

/// A pull request's submitted reviews and review threads, 50 of each a page, with each thread's
/// first 30 comments.
pub struct PullThreadsQuery;
impl Query for PullThreadsQuery {
    const NAME: &'static str = "PullThreads";
    const TEXT: &'static str = "query PullThreads($id: ID!, $reviews: String, $threads: String) {
  node(id: $id) { __typename ... on PullRequest {
    reviews(first: 50, after: $reviews) { pageInfo { hasNextPage endCursor }
      nodes { id state body submittedAt createdAt commit { oid } author { __typename login avatarUrl ... on Node { id } } } }
    reviewThreads(first: 50, after: $threads) { pageInfo { hasNextPage endCursor }
      nodes { id path line startLine diffSide startDiffSide originalLine originalStartLine
        subjectType isOutdated isResolved resolvedBy { __typename login avatarUrl ... on Node { id } }
        comments(first: 30) { totalCount pageInfo { hasNextPage endCursor } nodes { ...ReviewCommentFields } } } }
  } } }
fragment ReviewCommentFields on PullRequestReviewComment {
  id body createdAt updatedAt isMinimized minimizedReason author { __typename login avatarUrl ... on Node { id } }
  commit { oid } originalCommit { oid } pullRequestReview { id }
}";
    type Vars = ThreadsPage;
    type Data = NodeData<GhThreadsPage>;
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GhThreadsPage {
    pub reviews: Connection<GhReview>,
    pub review_threads: Connection<GhThread>,
}

/// A review with its summary text.
#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GhReview {
    pub id: String,
    pub state: String,
    pub body: String,
    pub submitted_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub commit: Option<Oid>,
    pub author: Option<GhActor>,
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GhThread {
    pub id: String,
    pub path: String,
    pub line: Option<u32>,
    pub start_line: Option<u32>,
    /// `LEFT` or `RIGHT`.
    pub diff_side: Option<String>,
    pub start_diff_side: Option<String>,
    pub original_line: Option<u32>,
    pub original_start_line: Option<u32>,
    /// `LINE` or `FILE`.
    pub subject_type: Option<String>,
    pub is_outdated: bool,
    pub is_resolved: bool,
    pub resolved_by: Option<GhActor>,
    pub comments: Connection<GhReviewComment>,
}

#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GhReviewComment {
    pub id: String,
    pub body: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub is_minimized: bool,
    pub minimized_reason: Option<String>,
    pub author: Option<GhActor>,
    pub commit: Option<Oid>,
    pub original_commit: Option<Oid>,
    pub pull_request_review: Option<Node>,
}

/// The rest of a thread's comments, past the first 30.
pub struct ThreadCommentsQuery;
impl Query for ThreadCommentsQuery {
    const NAME: &'static str = "ThreadComments";
    const TEXT: &'static str = "query ThreadComments($id: ID!, $after: String) {
  node(id: $id) { __typename ... on PullRequestReviewThread {
    comments(first: 100, after: $after) { totalCount pageInfo { hasNextPage endCursor } nodes { ...ReviewCommentFields } } } } }
fragment ReviewCommentFields on PullRequestReviewComment {
  id body createdAt updatedAt isMinimized minimizedReason author { __typename login avatarUrl ... on Node { id } }
  commit { oid } originalCommit { oid } pullRequestReview { id }
}";
    type Vars = ById;
    type Data = NodeData<GhThreadComments>;
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
pub struct GhThreadComments {
    pub comments: Connection<GhReviewComment>,
}

// --- Listings ----------------------------------------------------------------------------------

/// Variables of [`RepoPullsQuery`].
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct PullsPage {
    pub id: String,
    /// `OPEN`, `CLOSED`, `MERGED`.
    pub states: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
}

/// A repo's pull requests, most recently updated first, 100 a page (plan 16 §4.6).
pub struct RepoPullsQuery;
impl Query for RepoPullsQuery {
    const NAME: &'static str = "RepoPulls";
    const TEXT: &'static str = "query RepoPulls($id: ID!, $states: [PullRequestState!], $after: String) {
  node(id: $id) { __typename ... on Repository {
    pullRequests(first: 100, after: $after, states: $states, orderBy: {field: UPDATED_AT, direction: DESC}) {
      pageInfo { hasNextPage endCursor } nodes { id number state updatedAt closedAt mergedAt headRefOid } } } } }";
    type Vars = PullsPage;
    type Data = NodeData<GhRepoPulls>;
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GhRepoPulls {
    pub pull_requests: Connection<GhPullStamp>,
}

/// A pull request in a listing.
#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GhPullStamp {
    pub id: String,
    pub number: u64,
    pub state: String,
    pub updated_at: DateTime<Utc>,
    pub closed_at: Option<DateTime<Utc>>,
    pub merged_at: Option<DateTime<Utc>>,
    pub head_ref_oid: String,
}

/// Variables of [`MergeQueueQuery`].
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct QueueOf {
    /// The repo's node id.
    pub id: String,
    pub branch: String,
}

/// A base branch's merge queue.
pub struct MergeQueueQuery;
impl Query for MergeQueueQuery {
    const NAME: &'static str = "MergeQueue";
    const TEXT: &'static str = "query MergeQueue($id: ID!, $branch: String!) {
  node(id: $id) { __typename ... on Repository { mergeQueue(branch: $branch) {
    entries(first: 100) { nodes { position state enqueuedAt estimatedTimeToMerge pullRequest { id } } } } } } }";
    type Vars = QueueOf;
    type Data = NodeData<GhRepoQueue>;
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GhRepoQueue {
    pub merge_queue: Option<GhMergeQueue>,
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
pub struct GhMergeQueue {
    pub entries: Connection<GhQueuedPull>,
}

#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GhQueuedPull {
    pub position: u32,
    pub state: String,
    pub enqueued_at: DateTime<Utc>,
    pub estimated_time_to_merge: Option<u64>,
    pub pull_request: Option<Node>,
}

// --- Checks ------------------------------------------------------------------------------------

/// The head commit's check runs and status contexts in full, for `GET …/pulls/{id}/checks`.
pub struct PullChecksQuery;
impl Query for PullChecksQuery {
    const NAME: &'static str = "PullChecks";
    const TEXT: &'static str = "query PullChecks($id: ID!) {
  node(id: $id) { __typename ... on PullRequest { headRefOid
    commits(last: 1) { nodes { commit { oid statusCheckRollup { state
      contexts(first: 100) { nodes { __typename
        ... on CheckRun { name status conclusion detailsUrl startedAt completedAt title
          isRequired(pullRequestId: $id) checkSuite { app { name } } }
        ... on StatusContext { context state description targetUrl createdAt
          isRequired(pullRequestId: $id) } } } } } } } } } }";
    type Vars = ById;
    type Data = NodeData<GhPullChecks>;
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GhPullChecks {
    pub head_ref_oid: String,
    pub commits: Connection<GhChecksCommit>,
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
pub struct GhChecksCommit {
    pub commit: GhChecksRollupCommit,
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GhChecksRollupCommit {
    pub oid: String,
    pub status_check_rollup: Option<GhChecksRollup>,
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
pub struct GhChecksRollup {
    pub contexts: Connection<GhCheck>,
}

/// A check run or status context in full.
#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GhCheck {
    #[serde(rename = "__typename")]
    pub typename: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub context: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub conclusion: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub details_url: Option<String>,
    #[serde(default)]
    pub target_url: Option<String>,
    #[serde(default)]
    pub started_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub completed_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub created_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub is_required: Option<bool>,
    #[serde(default)]
    pub check_suite: Option<GhCheckSuite>,
}

#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct GhCheckSuite {
    pub app: Option<GhApp>,
}

#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct GhApp {
    pub name: String,
}

/// Probes what review reads of a repo needs beyond D142: its default branch's checks and
/// statuses, and its merge queue (D161). An installation that hasn't approved them answers
/// with `FORBIDDEN` errors.
pub struct ReviewAccessQuery;
impl Query for ReviewAccessQuery {
    const NAME: &'static str = "ReviewAccess";
    const TEXT: &'static str = "query ReviewAccess($id: ID!) {
  node(id: $id) { __typename ... on Repository {
    defaultBranchRef { target { ... on Commit { checkSuites(first: 1) { totalCount } status { state } } } }
    mergeQueue { id } } } }";
    type Vars = ById;
    type Data = NodeData<serde_json::Value>;
}

impl GhReviewer {
    /// The reviewer as an actor, when it is one rather than a team.
    pub fn actor(&self) -> Option<GhActor> {
        (self.typename != "Team").then(|| GhActor {
            typename: self.typename.clone(),
            login: self.login.clone().unwrap_or_default(),
            avatar_url: self.avatar_url.clone().unwrap_or_default(),
            id: self.id.clone(),
        })
    }
}

// --- Revisions and blobs (plan 16 §4.3, §4.5) ---------------------------------------------------

/// `GET /repos/{o}/{r}/compare/{base}...{head}`, the parts revisions use.
#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct GhCompare {
    /// `ahead`, `behind`, `diverged` or `identical`: how `head` relates to `base`.
    pub status: String,
    pub base_commit: GhSha,
    pub merge_base_commit: GhSha,
    /// At most [`GhCompare::MAX_FILES`].
    #[serde(default)]
    pub files: Vec<GhFileChange>,
}

impl GhCompare {
    /// The most files the compare API lists.
    pub const MAX_FILES: usize = 300;
}

/// A commit, as REST names it.
#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct GhSha {
    pub sha: String,
}

/// One changed file, from the compare API or `pulls/{n}/files`.
#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct GhFileChange {
    pub filename: String,
    #[serde(default)]
    pub previous_filename: Option<String>,
    /// `added`, `removed`, `modified`, `renamed`, `copied`, `changed` or `unchanged`.
    pub status: String,
    /// The head side's blob; for a removed file, GitHub's placeholder.
    #[serde(default)]
    pub sha: Option<String>,
    #[serde(default)]
    pub additions: u32,
    #[serde(default)]
    pub deletions: u32,
    /// The unified diff, absent for binary files and large diffs.
    #[serde(default)]
    pub patch: Option<String>,
}

/// The most files `pulls/{n}/files` lists, 100 a page.
pub const MAX_PULL_FILES: usize = 3000;

/// What [`GitHub::blobs_at`] looks up: a path at a commit, or a blob by oid.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum BlobRef {
    /// `<commit>:<path>`, as `object(expression:)` takes it.
    Path { commit: String, path: String },
    Oid(String),
}

/// A blob as `BlobsAt` reads it.
#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GhBlob {
    pub oid: String,
    pub byte_size: u64,
    pub is_binary: Option<bool>,
    /// Only when asked for; `None` for binary blobs.
    #[serde(default)]
    pub text: Option<String>,
    /// GitHub cut `text` short; the REST blob read has the rest.
    #[serde(default)]
    pub is_truncated: Option<bool>,
}

/// A pull request's force pushes and submitted reviews, for rebuilding the revisions it had
/// before Circular saw it (plan 16 §4.3).
pub struct PullHistoryQuery;
impl Query for PullHistoryQuery {
    const NAME: &'static str = "PullHistory";
    const TEXT: &'static str = "query PullHistory($id: ID!, $after: String) {
  node(id: $id) { __typename ... on PullRequest {
    timelineItems(first: 100, after: $after, itemTypes: [HEAD_REF_FORCE_PUSHED_EVENT, PULL_REQUEST_REVIEW]) {
      pageInfo { hasNextPage endCursor }
      nodes { __typename
        ... on HeadRefForcePushedEvent { createdAt beforeCommit { oid committedDate } afterCommit { oid committedDate } }
        ... on PullRequestReview { state commit { oid committedDate } } } } } } }";
    type Vars = crate::queries::ById;
    type Data = NodeData<GhPullHistory>;
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GhPullHistory {
    pub timeline_items: Connection<GhHistoryItem>,
}

/// A force push or a review in a pull request's timeline.
#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GhHistoryItem {
    #[serde(rename = "__typename")]
    pub typename: String,
    #[serde(default)]
    pub before_commit: Option<GhDatedCommit>,
    #[serde(default)]
    pub after_commit: Option<GhDatedCommit>,
    /// A review's state; `PENDING` ones aren't history.
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub commit: Option<GhDatedCommit>,
}

/// A commit with its date, for ordering reconstructed revisions (gap-fill 8).
#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GhDatedCommit {
    pub oid: String,
    pub committed_date: DateTime<Utc>,
}

#[derive(Deserialize)]
struct RawBlob {
    #[serde(default)]
    encoding: String,
    #[serde(default)]
    content: String,
}


// --- The viewer's own state --------------------------------------------------------------------

/// Variables of [`PullViewerQuery`].
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct ViewerPage {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files: Option<String>,
}

/// What one user's token sees of a pull request and nobody else's does (plan 16 §8): viewed
/// marks by file, 100 a page, the pending review with its comments, and `viewerCan*`. Run with
/// the user's token, never the installation's.
pub struct PullViewerQuery;
impl Query for PullViewerQuery {
    const NAME: &'static str = "PullViewer";
    const TEXT: &'static str = "query PullViewer($id: ID!, $files: String) {
  node(id: $id) { __typename ... on PullRequest {
    headRefOid viewerCanUpdate viewerCanMergeAsAdmin viewerCanEnableAutoMerge viewerCanApplySuggestion
    repository { viewerPermission }
    files(first: 100, after: $files) { pageInfo { hasNextPage endCursor } nodes { path viewerViewedState } }
    reviews(states: PENDING, first: 1) { nodes { id body commit { oid }
      comments(first: 100) { nodes { id body path line startLine originalLine originalStartLine outdated
        originalCommit { oid } subjectType replyTo { id } } } } }
    reviewThreads(last: 100) { nodes { diffSide startDiffSide comments(first: 1) { nodes { id } } } }
  } } }";
    type Vars = ViewerPage;
    type Data = NodeData<GhPullViewer>;
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GhPullViewer {
    pub head_ref_oid: String,
    pub viewer_can_update: bool,
    pub viewer_can_merge_as_admin: bool,
    pub viewer_can_enable_auto_merge: bool,
    #[serde(default)]
    pub viewer_can_apply_suggestion: bool,
    pub repository: GhViewerRepo,
    pub files: Option<Connection<GhViewedFile>>,
    pub reviews: Option<Connection<GhPendingReview>>,
    /// The sides of the pull request's threads, by first comment. A review comment has no side
    /// of its own in GraphQL: its thread holds it, and the author's token sees their pending
    /// threads here too.
    #[serde(default)]
    pub review_threads: Option<Connection<GhThreadSides>>,
}

/// A review thread's sides and its first comment, which names the thread for
/// [`GhPullViewer::sides_of`].
#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GhThreadSides {
    pub diff_side: Option<String>,
    pub start_diff_side: Option<String>,
    pub comments: Connection<Node>,
}

impl GhPullViewer {
    /// The diff side and start side of the thread `comment` starts, `LEFT` or `RIGHT`; `None`
    /// when no listed thread starts with it.
    pub fn sides_of(&self, comment: &str) -> Option<(Option<&str>, Option<&str>)> {
        self.review_threads
            .iter()
            .flat_map(|c| c.items())
            .find(|t| t.comments.items().next().is_some_and(|c| c.id == comment))
            .map(|t| (t.diff_side.as_deref(), t.start_diff_side.as_deref()))
    }
}

#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GhViewerRepo {
    /// `ADMIN`, `MAINTAIN`, `WRITE`, `TRIAGE` or `READ`; null without access.
    pub viewer_permission: Option<String>,
}

/// Where a pull request's head branch lives and whether the token's user may push to it, for
/// applying suggestions (plan 16 §9.6). Run with the user's token.
pub struct PullHeadAccessQuery;
impl Query for PullHeadAccessQuery {
    const NAME: &'static str = "PullHeadAccess";
    const TEXT: &'static str = "query PullHeadAccess($id: ID!) {
  node(id: $id) { __typename ... on PullRequest {
    headRefName headRefOid isCrossRepository maintainerCanModify
    headRepository { nameWithOwner viewerPermission }
    repository { viewerPermission }
  } } }";
    type Vars = crate::queries::ById;
    type Data = NodeData<GhHeadAccess>;
}

/// [`PullHeadAccessQuery`]'s pull request.
#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GhHeadAccess {
    pub head_ref_name: String,
    pub head_ref_oid: String,
    pub is_cross_repository: bool,
    pub maintainer_can_modify: bool,
    /// `None` when the fork is gone.
    pub head_repository: Option<GhHeadRepoAccess>,
    pub repository: GhViewerRepo,
}

/// A head repo, by `owner/name`, with the user's permission on it.
#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GhHeadRepoAccess {
    pub name_with_owner: String,
    pub viewer_permission: Option<String>,
}

impl GhHeadAccess {
    /// The `owner/name` of the head repo, if the user may push to its branch: they write to
    /// it, or it is a fork that allows edits by maintainers and they write to the base.
    pub fn writable(&self) -> Option<&str> {
        let writes = |p: Option<&str>| matches!(p, Some("WRITE" | "MAINTAIN" | "ADMIN"));
        let head = self.head_repository.as_ref()?;
        let fork_edits = self.is_cross_repository
            && self.maintainer_can_modify
            && writes(self.repository.viewer_permission.as_deref());
        (writes(head.viewer_permission.as_deref()) || fork_edits)
            .then_some(head.name_with_owner.as_str())
    }
}

#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GhViewedFile {
    pub path: String,
    /// `VIEWED`, `UNVIEWED` or `DISMISSED`.
    pub viewer_viewed_state: String,
}

/// The viewer's pending review.
#[derive(Deserialize, Clone, Debug, PartialEq)]
pub struct GhPendingReview {
    pub id: String,
    pub body: String,
    pub commit: Option<Oid>,
    pub comments: Connection<GhPendingComment>,
}

/// A comment of a pending review: a new thread's first comment, or a reply to `reply_to`.
#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GhPendingComment {
    pub id: String,
    pub body: String,
    pub path: String,
    /// `None` once outdated: the head no longer holds the line.
    pub line: Option<u32>,
    pub start_line: Option<u32>,
    /// The line on the commit it was written on, which outlives a push.
    pub original_line: Option<u32>,
    pub original_start_line: Option<u32>,
    /// Whether a push moved the head past its lines.
    #[serde(default)]
    pub outdated: bool,
    pub original_commit: Option<Oid>,
    /// `LINE` or `FILE`.
    pub subject_type: Option<String>,
    pub reply_to: Option<Node>,
}
/// Whether a REST read failed because the commit or blob isn't there.
fn missing(e: &crate::GitHubError) -> bool {
    matches!(e, crate::GitHubError::Http { status: 404 | 422, .. })
}

impl crate::GitHub {
    /// `GET /repos/{repo}/compare/{base}...{head}`; `repo` is `owner/name`. `None` when GitHub
    /// no longer serves one of the commits.
    pub async fn compare(
        &self,
        installation: u64,
        repo: &str,
        base: &str,
        head: &str,
    ) -> Result<Option<GhCompare>, crate::GitHubError> {
        let path = format!(
            "repos/{repo}/compare/{}...{}?per_page=100",
            crate::files::encode_path(base),
            crate::files::encode_path(head)
        );
        match self.rest(installation, reqwest::Method::GET, &path, None).await {
            Ok(c) => Ok(Some(c)),
            Err(e) if missing(&e) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// The current files of pull request `number`, up to [`MAX_PULL_FILES`].
    pub async fn pull_files(
        &self,
        installation: u64,
        repo: &str,
        number: u64,
    ) -> Result<Vec<GhFileChange>, crate::GitHubError> {
        let mut all = Vec::new();
        for page in 1..=MAX_PULL_FILES / 100 {
            let path = format!("repos/{repo}/pulls/{number}/files?per_page=100&page={page}");
            let files: Vec<GhFileChange> = self
                .rest(installation, reqwest::Method::GET, &path, None)
                .await?;
            let last = files.len() < 100;
            all.extend(files);
            if last {
                break;
            }
        }
        Ok(all)
    }

    /// A blob's bytes by REST, for one too large for GraphQL's `text` or binary. `None` when
    /// the repo has no such blob.
    pub async fn git_blob(
        &self,
        installation: u64,
        repo: &str,
        oid: &str,
    ) -> Result<Option<Vec<u8>>, crate::GitHubError> {
        use base64::Engine;
        let path = format!("repos/{repo}/git/blobs/{oid}");
        let raw: RawBlob = match self.rest(installation, reqwest::Method::GET, &path, None).await {
            Ok(r) => r,
            Err(e) if missing(&e) => return Ok(None),
            Err(e) => return Err(e),
        };
        if raw.encoding != "base64" {
            return Ok(Some(raw.content.into_bytes()));
        }
        let clean: String = raw.content.split_whitespace().collect();
        base64::engine::general_purpose::STANDARD
            .decode(clean)
            .map(Some)
            .map_err(|e| crate::GitHubError::Unexpected {
                what: path,
                message: e.to_string(),
            })
    }

    /// Looks up blobs in the repo with node id `repo`, [`Self::BLOBS_PER_CALL`] per GraphQL
    /// call, with their text when `text` is set. Answers in the order of `refs`; `None` where
    /// there is no such blob.
    pub async fn blobs_at(
        &self,
        installation: u64,
        repo: &str,
        refs: &[BlobRef],
        text: bool,
    ) -> Result<Vec<Option<GhBlob>>, crate::GitHubError> {
        let fields = if text {
            "oid byteSize isBinary text isTruncated"
        } else {
            "oid byteSize isBinary"
        };
        let mut out = Vec::with_capacity(refs.len());
        for chunk in refs.chunks(Self::BLOBS_PER_CALL) {
            let mut params = vec!["$repo: ID!".to_owned()];
            let mut body = String::new();
            let mut vars = serde_json::Map::new();
            vars.insert("repo".into(), repo.into());
            for (i, r) in chunk.iter().enumerate() {
                let (var, ty, arg, value) = match r {
                    BlobRef::Path { commit, path } => {
                        (format!("p{i}"), "String!", "expression", format!("{commit}:{path}"))
                    }
                    BlobRef::Oid(oid) => (format!("o{i}"), "GitObjectID!", "oid", oid.clone()),
                };
                params.push(format!("${var}: {ty}"));
                body.push_str(&format!(" b{i}: object({arg}: ${var}) {{ ... on Blob {{ {fields} }} }}"));
                vars.insert(var, value.into());
            }
            let text = format!(
                "query BlobsAt({}) {{ node(id: $repo) {{ __typename ... on Repository {{{body} }} }} }}",
                params.join(", ")
            );
            let data: serde_json::Value = self
                .graphql_text(installation, "BlobsAt", &text, &serde_json::Value::Object(vars))
                .await?;
            let node = data.get("node").filter(|n| !n.is_null());
            for i in 0..chunk.len() {
                let blob = node
                    .and_then(|n| n.get(format!("b{i}")))
                    .filter(|b| b.get("oid").is_some())
                    .map(|b| serde_json::from_value::<GhBlob>(b.clone()))
                    .transpose()
                    .map_err(|e| crate::GitHubError::Unexpected {
                        what: "BlobsAt".into(),
                        message: e.to_string(),
                    })?;
                out.push(blob);
            }
        }
        Ok(out)
    }


    /// `DELETE /repos/{repo}/pulls/{number}/requested_reviewers` with a user's token: stops
    /// asking the users `logins` and the teams `slugs` for a review. GraphQL has no removal.
    pub async fn remove_reviewers(
        &self,
        token: &crate::Secret,
        repo: &str,
        number: u64,
        logins: &[String],
        slugs: &[String],
    ) -> Result<(), crate::GitHubError> {
        let path = format!("repos/{repo}/pulls/{number}/requested_reviewers");
        let body = serde_json::json!({"reviewers": logins, "team_reviewers": slugs});
        let _: serde_json::Value = self
            .rest_as_user(token, reqwest::Method::DELETE, &path, Some(&body))
            .await?;
        Ok(())
    }
    /// Blobs per `BlobsAt` call (plan 16 §4.5).
    pub const BLOBS_PER_CALL: usize = 50;
}
