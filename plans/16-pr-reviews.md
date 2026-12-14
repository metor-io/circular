# Plan 16: Pull-request review (backend)

Status: **decided, 2026-12-14.** The user settled every decision below (D149–D163): each
recommendation, except that per-user state is **mirrored privately** (decision 2) and the
**whose-turn system is deferred** (decision 9). The GUI is planned afterwards, with the user.
This plan only says what the client needs from the backend.

Plan 16 makes Circular a place to review pull requests, beside the issues they close. GitHub
stays the database: every review, comment, thread, viewed mark and merge is GitHub's, written
with the reviewer's own token and visible on github.com. Circular adds what GitHub's API lacks:
a revision history that survives force pushes, interdiffs and a fast diff from blobs.

- **PRs become synced objects,** scoped by repo rather than by Project item (amends D69).
- **Reviews, threads and comments are mirrored** like issue comments. Per-user state (viewed
  files, the pending review, `viewerCan*`) is read with the user's token and mirrored into one
  owner-private object per user and PR, routed only to its owner (D150).
- **The server records revisions.** Every head the server sees becomes a `PullRevision` with
  its merge base and file list, so "since my last review" works after a rebase.
- **Diffs run in the client, from blobs.** One `circular_types::diff` module, wrapping
  `similar`'s histogram diff, serves the client and the server. The server serves and caches
  immutable blobs.
- **Writes go through the user's token and refetch** through sync's writers (plan 05 §1), and
  show at once (D103).

**Inputs.** `plans/investigations/pr-review-tools.md` (the survey and API table) and
`plans/investigations/diff-algorithms.md` (algorithms, crates and benchmarks). Plan 14 is the
closest precedent: it already reads trees and blobs, opens PRs and handles `push`,
`pull_request`, `pull_request_review` and `check_suite` for `circular/docs/*` heads.

## Settled

From the D-log and earlier plans:

- **GitHub is authoritative (D1, D67).** A webhook is a signal and sync refetches. Writes
  refetch through sync's writers with source `circular` (plan 05 §1).
- **User-authored writes use the user's token (D3, D41).** A review, a comment, a resolve, a
  merge: GitHub checks each against the reviewer's permissions and branch rules.
- **The read boundary is workspace membership (D29).** Members see every synced PR of the
  workspace, private repos included.
- **One object table, one `Tx` (D53, D59).** New kinds are objects. Derived bulk data, like
  `search_docs` and `document_text`, lives in side tables that can be rebuilt.
- **A replica plus per-subject opens (D80, plan 04 §5.4).** Heads in the snapshot, details
  loaded and watched while open.
- **The app already has Contents and Pull requests read and write, and the `push` and
  `pull_request` events (D142).**
- **Writes show at once (D103)** through the client's `Pending` overlay.

## Decisions

The user settled these on 2026-12-14. Each lists the options considered; the **bold** option is
the one taken, and §14 has the decision-log rows.

| # | Decision | Taken |
| --- | --- | --- |
| 1 | What is synced | (c) by repo, closed and merged for 14 days, plus linked PRs |
| 2 | Per-user state | **(b) mirrored into owner-private objects** (not the recommendation) |
| 3 | Draft reviews | (a) GitHub's pending review |
| 4 | Where diffs run | (a) the client, from blobs |
| 5 | Blobs | (c) Postgres cache, prefetched at each push |
| 6 | Diff crate | (a) `similar` only |
| 7 | Interdiff | (a) rebase-aware |
| 8 | Thresholds | as proposed |
| 9 | Whose turn | **deferred:** no attention system in this plan |
| 10 | AI reviewers | (b) classified |
| 11 | Merging | (a) from Circular |
| 12 | Suggestions | (a) applied in Circular |
| 13 | App permissions | (a) all three |
| 14 | Search | (a) PRs indexed, last phase |
| — | PR conversation comments | `Comment.issue` becomes `Comment.subject` (gap-fill 3) |

### 1. PRs and D69: what is synced

D69 ignores Project items that are PRs. Review needs PR objects whatever the Project holds.

- (a) **PRs that are Project items.** Reverses D69 narrowly. Few teams add PRs to their
  Project, so the review queue would be nearly empty.
- (b) **Only PRs linked to workspace issues** (`closingIssuesReferences`). Small, but a PR with
  no `Fixes #12` never shows, and those are often the ones that need a reviewer.
- (c) **Every open PR in the workspace's review repos, plus closed and merged ones for 14 days,
  plus any PR linked to a workspace issue wherever it lives.** The review repos are a workspace
  setting, defaulting to the repos its issues come from. Costs one PR listing per repo per
  reconciliation.
- (d) As (c) but with every closed PR, ever. Full history for search and analytics, at a large
  first-sync cost on old repos.

**Recommend (c).** D69 stays for Project items: a PR item is still not a `ProjectItem`.
PRs arrive by repo instead. Older closed PRs stay mirrored if anything references them
(a linked issue, a review queue entry) and are otherwise collected by the daily sweep.

### 2. Per-user GitHub state: read through or mirror

Viewed files (`viewerViewedState`), the user's pending review and `viewerCan*` exist only per
user, have no webhooks, and need the user's token.

- (a) **Read through, never stored.** `GET …/pulls/{id}/viewer` reads them with the user's token
  when a PR opens, with a 10-second in-memory cache that the user's own writes invalidate.
  The hub needs no per-user routing. A change made on github.com shows at the next open or
  focus.
- (b) **Mirror into owner-private objects,** refreshed on open and by a per-user poll. Gives a
  queue that shows "3 of 12 files viewed" without opening, but adds a third privacy class to
  the hub (routed only to its owner), polling cost per user, and state no webhook keeps fresh.

*Recommended (a); the user took (b)*, so the queue can show "3 of 12 files viewed" without
opening a PR. §8 describes the mirror.

### 3. Draft reviews: GitHub's pending review or Circular's own

- (a) **GitHub's pending review.** "Add to review" calls `addPullRequestReview` (no `event`) the
  first time and `addPullRequestReviewThread` after. Drafts survive across devices, show in
  github.com's own pending review, and the store holds nothing GitHub doesn't. Each added
  comment is a mutation (a few hundred ms, hidden by the overlay). GitHub allows one pending
  review per user and PR, so github.com and Circular share it rather than collide.
- (b) **Circular-held drafts,** a per-user object submitted as one
  `addPullRequestReview(event, threads: [...])`. One mutation, works offline, but it's a second
  home for unsent text (a storage-rule amendment like D127), invisible on github.com, and it
  must still adopt a pending review the user started there, since GitHub refuses a second.
- (c) **Hybrid:** local drafts, mirrored to the pending review on a debounce. Most code, two
  sources of truth.

**Recommend (a).** The text being typed stays in the client until "Add to review", as the
comment composer's does today. Under (b), §9.2 changes to a draft object and a single submit.

### 4. Where diffs are computed

- (a) **In the client, from blobs the server serves.** The investigation measured 55 ms in wasm
  for a 125k-line file. The wire carries immutable blobs only, which cache forever. Whitespace
  modes, moves and interdiff choices are instant toggles.
- (b) **On the server, results shipped.** A new wire format for hunks, every toggle a round
  trip, and the server pays CPU per viewer.

**Recommend (a).** The server uses the same module only where it must: applying suggestions
(§9.6).

### 5. Blob storage

Old revisions' commits can become unreachable after a force push, and GitHub may eventually
garbage-collect them. Blobs are immutable and content-addressed.

- (a) **Fetch through every time,** with an in-process LRU. Simplest. Old revisions can vanish,
  and every open of a 200-file PR costs GitHub calls.
- (b) **A Postgres cache, `git_blobs`, filled on demand,** derived like `search_docs`, size
  capped, pruned when unread.
- (c) **(b), plus prefetch at each push** of the changed files' blobs for PRs in scope, so
  opening is instant and the revisions a reviewer saw stay readable after a force push.

**Recommend (c),** with a 1 MiB per-blob cap (larger blobs read through, never stored), and a
prune of blobs unread for 30 days that no open PR's revision references. It's a new kind of
bulk data, but it is still only what GitHub holds.

### 6. Diff crate

- (a) **`similar` 3.3 alone**, histogram with the indent heuristic, wrapped so its Myers,
  Patience and deadline APIs can't be reached. One crate for lines, words, moves
  (`EditScript`) and the three-way merge interdiff needs. 3–5× slower than imara, still fast.
- (b) **`gix-imara-diff` for lines, `similar` for the rest.** Closest to git (88 of 89 files);
  two crates with two token models.

**Recommend (a)**, as the investigation does. The wrapper hides the crate, so (b) stays a
local change if profiling ever asks for it.

### 7. Interdiff model

- (a) **Rebase-aware:** per file, if the merge base didn't move, diff old head against new head;
  otherwise three-way-merge `old_base → old_head` onto `new_base` and diff that against
  `new_head`; on a conflict, fall back to head-to-head with "due to rebase" marks.
- (b) **Head-to-head only** in the first version. Simple, and wrong after every rebase, which is
  the case reviewers complain about most.
- (c) **Commit-pairing range-diff.** Only needed for commit-by-commit review.

**Recommend (a)**, with (c) left for a later plan. The backend's part is the same for (a) and
(b): revisions with merge bases and blob ids (§4.3).

### 8. Size thresholds

Proposed numbers, from the investigation:

| Threshold | Value |
| --- | --- |
| Binary | a NUL byte in the first 8 KB, or GitHub's `isBinary` |
| Collapsed behind "Load diff" | over 1 MiB or 20,000 lines, generated, or a lockfile |
| Stored in `git_blobs` | at most 1 MiB; larger read through |
| Never read | over 10 MiB: file-level comments only, "too large" |
| Intra-line refinement skipped | similarity under 0.5, a line over 1,000 chars, a block over 200 lines |
| Moved block minimum | 3 lines and 20 alphanumeric characters |

**Recommend these.** They are constants in `circular_types::diff`, so changing one later is
a one-line edit.

### 9. Whose turn: attention rules

- (a) **GitHub's notion only:** you are requested and haven't reviewed. Misses "returned to
  you", unanswered threads and pushes since your review.
- (b) **A derived attention set, Gerrit-style,** computed by a pure function in `circular-types`
  from synced data (§7). It never writes anything to GitHub.
- (c) **(b) plus Circular-only state:** snooze ("until a push", "until Monday") and manual
  attention edits, stored per user as Circular state (D9).

*Recommended (b); the user deferred the whole system.* No attention set is computed in this
plan. The data it would need (review requests, latest reviews, revisions) is synced anyway, so
a later plan can add it without backend changes.

### 10. AI and bot review comments

- (a) **Nothing special:** `User.bot` already exists, and the client can group by it.
- (b) **Classify reviewers:** bots plus a workspace list of AI reviewer logins
  (`copilot-pull-request-reviewer`, `coderabbitai`, …) get `ReviewerKind::Ai`, and comments
  carry GitHub's `isMinimized` and `minimizedReason`, so the client can fold and filter them.
- (c) **(b) plus parsed severities** from known bots' formats. Brittle; formats change.

**Recommend (b).** Severity parsing can follow if the user wants it.

### 11. Merging from Circular

D137 keeps documents' PRs merged only on GitHub. Review is different: merging is the end of
the reviewer's job.

- (a) **Merge, enqueue, dequeue and auto-merge from Circular,** with the user's token and
  `expectedHeadOid`. GitHub enforces branch rules and required checks; "bypass" is whatever the
  user's own permissions allow.
- (b) **Show state only, merge on GitHub,** as for documents.

**Recommend (a).** D137 stays for document PRs' saves; nothing stops merging those from the
review page too, which a decision row should say.

### 12. Applying suggested changes

GitHub has no apply mutation (confirmed: none in the pulls reference).

- (a) **Apply in Circular:** read the head blobs, replace each suggestion's line range, commit
  all selected suggestions with one `createCommitOnBranch` as the user, then resolve their
  threads. Fork heads need push access to the fork (maintainer edits), checked with the user's
  token; otherwise refuse.
- (b) **Author suggestions only,** apply on GitHub.

**Recommend (a), in the last phase.** Batch apply is a feature GitHub's API users ask for and the
pieces already exist (plan 14's commits).

### 13. App permissions and events

Beyond D142, review needs:

| Permission | Why |
| --- | --- |
| Checks: read | `check_run`, `check_suite`, the rollup's check runs |
| Commit statuses: read | `status` events and legacy status contexts |
| Merge queues: read | `merge_group` events |

Events: `pull_request_review`, `pull_request_review_comment`, `pull_request_review_thread`,
`issue_comment` (already subscribed), `check_run`, `check_suite`, `status`, `merge_group`.
Pull requests: read and write and Contents: read and write are D142's.

- (a) **Add all three to the main app.** Another org-owner approval, as D142 needed.
- (b) **Skip checks and queues:** refresh rollups only when a PR refetches for other reasons.
  CI state goes stale for hours, and the investigation ranks CI in the list as wanted.

**Recommend (a).** As with D142, review stays off for an installation until an owner approves,
and settings says why.

### 14. Search

- (a) **Index PRs beside issues:** title, body and conversation, by full text and meaning,
  `is:pr`. D96's "results are issues" becomes "issues, documents and PRs".
- (b) **Not in this plan.**

**Recommend (a), as the last phase.** It is plan 06's pipeline with one more source, as plan 14
did for documents. Review comments are left out at first: they're about lines, not what the PR is.

## 1. Shape

```
GitHub ──pull_request / review / thread / comment / check / merge_group / push──▶ inbox
                                                                                   │ signals
  sync targets: pull · pull_threads · pull_revision · pull_list · merge_queue      ▼
        │ refetch (installation token)                       writers ─▶ Tx ─▶ objects, events
        ├─ PullRequest (head in the snapshot) ──────────────────────────▶ replica, hub
        ├─ PullReview, ReviewThread, ReviewComment, PullRevision ───────▶ open PRs only
        └─ blob prefetch ─▶ git_blobs (derived)                         ▶ GET …/blobs

client: replica + Pending ─▶ filters ─▶ queue (with the user's own PullViewer objects)
        open PR ─▶ revisions + blobs ─▶ circular_types::diff ─▶ hunks, intra-line, moves, interdiff
        user's token reads ─▶ PullViewer (owner-private: viewed, pending review, can)
        writes: POST …/pulls/{id}/… ─▶ user's token ─▶ GitHub ─▶ refetch ─▶ events
```

## 2. Model (`circular-types`)

New mirror kinds are keyed by GitHub node id (D54). One Circular-keyed kind holds revisions.
All are shared (unscoped), like `Issue` and `Comment` (D55): one PR, many workspaces.

| Kind | Id | Node prefix | In the snapshot |
| --- | --- | --- | --- |
| `PullRequest` | `PullId` | `PR_` | as `PullHead` (no body) |
| `PullReview` | `PullReviewId` | `PRR_` | no; summarized on the PR |
| `ReviewThread` | `ThreadId` | `PRRT_` | no; summarized on the PR |
| `ReviewComment` | `ReviewCommentId` | `PRRC_` | no |
| `PullRevision` | `RevisionId` | Circular, `prv_<ULID>` | no |
| `PullViewer` | `ViewerId` | Circular, `pvw_<ULID>` | yes, the owner's own only (§8) |

A user's pending review is stored only inside their own `PullViewer` (decisions 2 and 3). Sync
reads with the installation token, which can't see it.

### 2.1 `PullRequest`

```rust
/// A pull request in one of a workspace's review repos, or linked to one of its issues
/// (plan 16, D149). The body is read when the PR opens.
pub struct PullRequest {
    pub repo: RepoId,
    pub number: u64,
    pub title: String,
    pub body: String,
    pub state: PullState,                 // Open, Closed, Merged
    pub draft: bool,
    pub author: Option<UserId>,
    pub assignees: Vec<UserId>,
    pub labels: Vec<LabelId>,
    pub milestone: Option<MilestoneId>,
    pub base: BranchTip,                  // ref name and the base tip last seen
    pub head: HeadRef,                    // ref, head repo (None when the fork is gone), oid
    /// The current revision's merge base, from the compare API (§4.3).
    pub merge_base: Option<String>,
    pub revision: Option<RevisionId>,     // the current head's revision
    pub revisions: u32,                   // how many revisions exist, for "v3"
    pub changed_files: u32,
    pub additions: u32,
    pub deletions: u32,
    pub mergeable: Mergeable,             // Mergeable, Conflicting, Unknown
    pub merge_state: Option<MergeState>,  // GitHub's mergeStateStatus: Behind, Blocked, Clean, Dirty, …
    pub review_decision: Option<ReviewDecision>,
    pub requests: Vec<ReviewRequest>,     // §2.2
    pub latest_reviews: Vec<ReviewSummary>, // one per reviewer, §2.2
    pub threads: ThreadSummary,           // §2.2
    pub checks: Option<CheckSummary>,     // the head's rollup, §2.2
    pub queue: Option<QueueEntry>,        // position, state, enqueued_at, eta
    pub auto_merge: Option<AutoMerge>,    // method, enabled_by
    pub stack: Option<StackPlace>,        // stack node id, number, position, size
    /// Issues GitHub will close on merge (`closingIssuesReferences`).
    pub closes: Vec<IssueId>,
    pub comment_count: u32,
    pub github_created_at: DateTime<Utc>,
    pub github_updated_at: DateTime<Utc>,
    pub closed_at: Option<DateTime<Utc>>,
    pub merged_at: Option<DateTime<Utc>>,
    pub merged_by: Option<UserId>,
}
spec!(PullRequest, PullRequest, PullId, unscoped);
```

- **`PullHead`** is `PullRequest` without `body`, plus `body_version`, as `IssueHead` is
  (plan 04 §3). Snapshot lines and stream events use it unless the PR is open on that stream.
- **No metadata block.** A PR body is prose only. Circular never writes TOML into PRs.
- **`closes`** is what GitHub resolves, including "Development" sidebar links. Issues outside
  every workspace are mirrored by a `ref`-style fetch only if the PR is in scope (D71).

### 2.2 Summaries on the head

The queue's filters run on the replica, so the head carries what they need.
Each is computed by the writer from what it just read, like the typed Project fields (plan 01
§3.2 gap-fill), and holds nothing GitHub doesn't.

```rust
pub struct ReviewRequest {
    pub reviewer: Reviewer,               // User(UserId) or Team { id, slug }
    pub requested_at: DateTime<Utc>,      // the latest ReviewRequestedEvent for it
    pub by: Option<UserId>,
}

/// A reviewer's latest review that isn't pending: GitHub's `latestOpinionatedReviews` plus
/// commented-only reviewers, so "since my last review" can start from a comment-only review.
pub struct ReviewSummary {
    pub review: PullReviewId,
    pub author: UserId,
    pub state: ReviewState,               // Commented, Approved, ChangesRequested, Dismissed
    pub commit: String,                   // the head it reviewed
    pub submitted_at: DateTime<Utc>,
}

pub struct ThreadSummary {
    pub total: u32,
    pub unresolved: u32,
}

pub struct CheckSummary {
    pub state: CheckState,                // reuses live::CheckState: Pending, Passing, Failing
    pub total: u32,
    pub failing: u32,
    pub pending: u32,
    pub required_failing: u32,
}
```

### 2.3 Reviews, threads, comments

```rust
pub struct PullReview {
    pub pull: PullId,
    pub author: Option<UserId>,
    pub state: ReviewState,
    pub body: String,
    pub commit: String,                   // `commit.oid`
    pub submitted_at: DateTime<Utc>,
}

pub struct ReviewThread {
    pub pull: PullId,
    pub path: String,
    pub subject: ThreadSubject,           // Line { side, line, start: Option<(Side, u32)> } | File
    /// Where it was written: GitHub's original lines, on `original_commit`.
    pub original: ThreadSubject,
    pub original_commit: String,          // the first comment's `originalCommit.oid`
    pub outdated: bool,
    pub resolved: bool,
    pub resolved_by: Option<UserId>,
    pub comments: Vec<ReviewCommentId>,   // in order
}

pub struct ReviewComment {
    pub pull: PullId,
    pub thread: ThreadId,
    pub review: Option<PullReviewId>,
    pub author: Option<UserId>,
    pub body: String,
    pub commit: String,
    pub minimized: Option<String>,        // GitHub's minimizedReason when hidden
    pub github_created_at: DateTime<Utc>,
    pub github_updated_at: DateTime<Utc>,
}
```

- **Lines are GitHub's.** `line` and `start` are 1-based file line numbers on the `Right`
  (head) or `Left` (merge base) side, exactly what `addPullRequestReviewThread` takes, so a
  blob-based diff maps to them without translation (§5.3).
- **Suggestions stay in the body** (```` ```suggestion ```` fences). The diff module parses them
  (§5.4).
- **Conversation comments** are `Comment`s. `Comment.issue` becomes `Comment.subject`, an
  `IssueId` or a `PullId` (gap-fill 3). This changes the wire golden.

### 2.4 `PullRevision`

```rust
/// One head of a PR as Circular saw it, so old revisions stay addressable after a force push
/// (plan 16 §4.3). Derived: rebuildable from GitHub's timeline and the compare API.
pub struct PullRevision {
    pub pull: PullId,
    pub ordinal: u32,                     // 1, 2, 3: "v3"
    pub head: String,
    pub base_tip: String,                 // the base ref's tip when observed
    pub merge_base: String,
    pub kind: RevisionKind,               // Opened, Push, ForcePush, BaseChanged, Reconstructed
    pub pushed_by: Option<UserId>,
    pub observed_at: DateTime<Utc>,
    pub files: Vec<RevisionFile>,
    /// True when GitHub's file list was cut off (over 3,000 files).
    pub truncated: bool,
}

pub struct RevisionFile {
    pub path: String,
    pub previous_path: Option<String>,
    pub status: FileStatus,               // Added, Modified, Removed, Renamed, Copied
    pub base_blob: Option<String>,        // at the merge base; None when added
    pub head_blob: Option<String>,        // None when removed
    pub additions: u32,
    pub deletions: u32,
    pub size: u64,                        // the larger side's byte size
    pub binary: bool,
    pub generated: bool,                  // linguist-generated or a known lockfile (§5.5)
    /// GitHub's hunks, `@@ -a,b +c,d @@`, the lines it accepts comments on. None when GitHub
    /// sent no patch (binary, too large): file-level comments only.
    pub hunks: Option<Vec<Hunk>>,
}
```

Unique on `(pull, head)`. A force push back to an old head reuses that revision.

### 2.5 Workspace settings

```rust
pub struct ReviewConfig {
    pub enabled: bool,
    /// Repos whose PRs the workspace syncs (D149). Defaults to the repos of its issues.
    pub repos: Vec<RepoId>,
    /// How long closed and merged PRs stay in the replica.
    pub closed_days: u32,                 // 14
    /// Logins treated as AI reviewers, beside GitHub's bots (D158).
    pub ai_reviewers: Vec<String>,
}
```

`Workspace.reviews: Option<ReviewConfig>`, `None` by default, as `Workspace.docs` is.

### 2.6 Wire

- `SnapshotLine` and `AnyEvent` gain `pull_request` (as `PullHead`), `pull_review`,
  `review_thread`, `review_comment` and `pull_revision`.
- `SnapshotLine` and `AnyEvent` gain `pull_viewer`, delivered only to its owner (§8).
- `ClientFrame` gains `OpenPull { pull }` and `ClosePull { pull }` (§6.2).
- `User` gains `reviewer: ReviewerKind` (`Human`, `Bot`, `Ai`) as a **derived** field computed
  with the workspace's list at read time. It isn't stored, so changing the list rewrites nothing.
- Every new kind and frame is pinned in `tests/wire.rs`.

## 3. Schema (`circular-server::db`)

Migration `m2026121x_000010_pulls`:

```sql
ALTER TYPE object_type ADD VALUE 'pull_request';
ALTER TYPE object_type ADD VALUE 'pull_review';
ALTER TYPE object_type ADD VALUE 'review_thread';
ALTER TYPE object_type ADD VALUE 'review_comment';
ALTER TYPE object_type ADD VALUE 'pull_revision';
ALTER TYPE object_type ADD VALUE 'pull_viewer';
CREATE UNIQUE INDEX objects_pull_viewer ON objects ((payload->>'owner'), (payload->>'pull'))
  WHERE type = 'pull_viewer';

CREATE UNIQUE INDEX objects_pull_ref ON objects ((payload->>'repo'), ((payload->>'number')::bigint))
  WHERE type = 'pull_request';
CREATE INDEX objects_pull_open ON objects ((payload->>'repo'))
  WHERE type = 'pull_request' AND payload->>'state' = 'open';
CREATE INDEX objects_pull_closes ON objects USING gin ((payload->'closes')) WHERE type = 'pull_request';
CREATE INDEX objects_by_pull ON objects ((payload->>'pull'))
  WHERE type IN ('pull_review', 'review_thread', 'review_comment', 'pull_revision');
CREATE UNIQUE INDEX objects_revision_head ON objects ((payload->>'pull'), (payload->>'head'))
  WHERE type = 'pull_revision';
-- `comment.issue` becomes `comment.subject` (gap-fill 3): rewrite payloads, rebuild the index.

ALTER TABLE sync_targets DROP CONSTRAINT sync_targets_kind_check;
ALTER TABLE sync_targets ADD CONSTRAINT sync_targets_kind_check CHECK (kind IN
  ('issue', 'item', 'comment', 'comments', 'project', 'repo', 'order', 'ref', 'team',
   'revoked', 'docs', 'pull', 'pull_threads', 'pull_revision', 'pull_list', 'merge_queue',
   'pull_viewer'));

-- Immutable blob contents (D153). Derived; safe to truncate.
CREATE TABLE git_blobs (
  repo       text NOT NULL,          -- the repo node id it was read through
  oid        text NOT NULL,
  size       integer NOT NULL,
  binary     boolean NOT NULL,
  bytes      bytea NOT NULL,         -- at most 1 MiB; larger blobs are never stored
  fetched_at timestamptz NOT NULL DEFAULT now(),
  read_at    timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (repo, oid));
CREATE INDEX git_blobs_read_at ON git_blobs (read_at);

ALTER TABLE sync_state ADD COLUMN pull_watermarks jsonb NOT NULL DEFAULT '{}';  -- repo → updatedAt
```

- **`Tx` writes all six kinds,** with events as usual. `pull_viewer` events carry their payload
  but are routed only to the owner's streams (§8), the third privacy class beside shared
  objects and the payload-free private kinds. `field_events` (D44) log a PR's
  `state`, `draft`, `review_decision` and `requests`, so time-in-review can be charted later
  (gap-fill 6). Reviews, threads and comments log nothing.
- **Blobs are keyed by repo and oid,** not oid alone, so a read can't reach a blob through a
  repo the workspace doesn't cover. Forks' objects are read through the base repo, which
  holds PR heads under `refs/pull/N/head`.
- **`read_at`** is touched at most once an hour per row, to keep reads cheap.

## 4. Sync (`circular-github`, `circular-server::sync`)

### 4.1 Signals

`Delivery::signals()` gains PR signals. Deliveries on `circular/docs/*` heads keep their
`Docs` signal too.

| Delivery | Signals |
| --- | --- |
| `pull_request.opened/reopened/edited/closed/ready_for_review/converted_to_draft/labeled/…/assigned/…` | `Pull(id)` |
| `pull_request.synchronize` | `Pull(id)`, `Revision { pull, before, after }` |
| `pull_request.review_requested/review_request_removed` | `Pull(id)` |
| `pull_request.enqueued/dequeued` | `Pull(id)`, `MergeQueue(repo, base)` |
| `pull_request.auto_merge_enabled/disabled`, `stacked` | `Pull(id)` |
| `pull_request_review.*` | `Pull(id)`, `PullThreads(id)` |
| `pull_request_review_comment.*` | `PullThreads(id)` |
| `pull_request_review_thread.resolved/unresolved` | `PullThreads(id)` (the head's summary changes) |
| `issue_comment.*` on a PR | `Comment(id)` and `Pull(id)` (count) |
| `check_run.*`, `check_suite.*` | `Pull(id)` for each of `pull_requests[]`; `head_sha` lookup when empty (forks) |
| `status` | `Pull` for open PRs whose head is `sha`, by index |
| `merge_group.*` | `MergeQueue(repo, base)` |
| `push` to a base branch | none: a base moving doesn't change a PR's merge base |

- **Scope check.** The inbox drops PR signals for repos no workspace reviews, unless the PR
  is already stored (it may be linked to an issue). A PR linked from a workspace issue is
  found when that issue refetches: `IssueFull` gains `closedByPullRequestsReferences(first:
  10)`, and an unknown PR id becomes a `pull` target.
- **No unstack action.** GitHub sends `stacked` when a PR joins a stack, and nothing when it
  leaves. The `pull` refetch reads `stack` every time, and reconciliation catches the rest.
- **Coalescing.** CI sends many `check_run` deliveries per push. The 2 s `not_before`
  coalescing (plan 02 §5.2) turns a burst into one refetch; `pull` targets from checks wait
  **10 s** instead (gap-fill 7).

### 4.2 Queries

| Operation | Purpose | Rough cost |
| --- | --- | --- |
| `PullHead($id)` | the head fields of §2.1: refs and oids, mergeable, `mergeStateStatus`, `reviewDecision`, `reviewRequests(first: 50)`, `latestOpinionatedReviews(first: 50)`, `isInMergeQueue`, `mergeQueueEntry { position state estimatedTimeToMerge enqueuedAt }`, `autoMergeRequest`, `stack { id number size } stackEntry { position }`, `closingIssuesReferences(first: 25)`, `statusCheckRollup { state contexts(first: 100) { … isRequired(pullRequestId:) } }`, `timelineItems(itemTypes: [REVIEW_REQUESTED_EVENT], last: 50)` for request times | ~2 points |
| `PullBody($id)` | `body` | 1 |
| `PullThreads($id, $after)` | `reviews(first: 50)` and `reviewThreads(first: 50) { … comments(first: 30) }`, paged; plus commented-only reviewers for `latest_reviews` | 2–20 |
| `PullComments($id, $after)` | conversation comments, as `IssueComments` | 1 |
| `PullHistory($id, $after)` | `timelineItems(itemTypes: [HEAD_REF_FORCE_PUSHED_EVENT, BASE_REF_CHANGED_EVENT, BASE_REF_FORCE_PUSHED_EVENT])` for reconstruction (§4.3) | 1 |
| `RepoPulls($owner, $name, $states, $after)` | `pullRequests(orderBy: UPDATED_AT DESC)` ids and `updatedAt`, stopping at the watermark | 1/page |
| `Pulls(ids:)` | 25 heads per call, for sweeps | ~10 |
| `BlobsAt` | aliased `object(expression: "<oid>:<path>") { ... on Blob { oid byteSize isBinary } }` and `object(oid:) { ... on Blob { text isTruncated } }`, 50 per call | 1–5 |
| REST `GET /repos/{o}/{r}/compare/{base}...{head}` | `merge_base_commit`, files with head blob `sha` and `patch` (300 files) | 1 REST |
| REST `GET /repos/{o}/{r}/pulls/{n}/files` | the current revision's files with `patch` and head `sha`, 100 a page, up to 3,000 | 1 REST/100 files |
| REST `GET /repos/{o}/{r}/git/blobs/{oid}` | a blob over GraphQL's text limit, raw | 1 REST |

GraphQL budgets are 5,000 points an hour per installation (more on large orgs). A workspace
with 300 open PRs and 100 pushes a day costs roughly: 100 revisions × (1 compare + 1 files
page + 2 blob batches) REST and GraphQL calls, plus a few thousand cheap head refetches from
checks. That fits, but CI-heavy repos make `PullHead` the dominant cost, hence the longer
coalescing for check signals. The live suite (§12) measures real costs before the defaults
are fixed.

### 4.3 Revisions

A **`pull_revision` target** `{pull, head}` records one revision:

1. Skip if `(pull, head)` exists. A force push back to an old head is that old revision.
2. Compare `base_tip...head` (REST) for `merge_base_commit` and the file list. If the PR's
   files exceed 300, read the files from `pulls/{n}/files` instead when `head` is the current
   head; for an older head over 300 files, mark `truncated`.
3. Resolve each file's `base_blob` with `BlobsAt` (`<merge_base>:<path>`, the previous path for
   renames), and its binary flag and size.
4. Parse each `patch`'s `@@` headers into `hunks`. No `patch` means `hunks: None`.
5. Mark `generated` from the head's root `.gitattributes` (`linguist-generated`, `-diff`) and a
   built-in lockfile list (§5.5).
6. Write the revision and the PR's `revision`, `revisions` and `merge_base` in one `Tx`.
7. Queue blob prefetch (§4.5).

**Sources of revisions:**
- `pull_request.opened` and the first sight of a PR: revision 1 at the current head.
- `pull_request.synchronize` carries `before` and `after`: a revision for `after`, kind `Push`
  if `before` is an ancestor of `after` (the compare's `status` is `ahead`), else `ForcePush`.
- `pull_request.edited` with `changes.base`: `BaseChanged`.
- **Reconstruction**, when Circular first sees a PR that already has history: the heads named
  by force-push events' `beforeCommit`, and the commits of every submitted review, ordered by
  date, become `Reconstructed` revisions. Every review's commit is then a revision, so "since
  my last review" works for PRs that predate Circular. Commits that GitHub no longer serves are
  skipped and logged.

**Ordinals** follow observation order. Reconstructed revisions are numbered by commit date
before the live ones (gap-fill 8).

### 4.4 Writers

- **`pull`**: `PullHead`, mapped to `PullRequest` with the body kept from the stored object;
  `PullBody` only when the PR is open on some stream or the head's `updatedAt` passed the body's
  (gap-fill 9). Upserts referenced repos, users, labels, milestones. A new head oid queues
  `pull_revision`. A new or changed `closes` doesn't fetch issues outside every workspace.
- **`pull_threads`**: reviews, threads and comments of one PR, paged. Deletes those GitHub no
  longer lists. Recomputes `latest_reviews` and `threads` on the PR in the same `Tx`.
- **`merge_queue`**: the queue's entries for `(repo, base)`; writes every queued PR's `queue`
  field, since one leaving moves the rest.
- **`pull_list`**: the reconciliation page of a repo (§4.6).

### 4.5 Blobs (D153)

- **Prefetch.** After a revision is written, a `blobs` job (in-process, not a sync target)
  reads the base and head blobs of each non-binary, non-generated file under 1 MiB, 50 per
  `BlobsAt` call, and inserts the missing ones. A PR with more than 300 changed files
  prefetches only the first 300 in path order; the rest load on demand.
- **On demand.** `GET …/blobs/{oid}` serves from `git_blobs`, else reads through with the
  installation token, stores it if small enough, and answers.
- **Too big for GraphQL text.** `isTruncated` falls back to REST `git/blobs`.
- **Pruning,** daily: delete rows unread for 30 days unless an open PR's current or
  previous-but-one revision names them.
- **Never in `objects`,** never in events. A revision names blob ids only.

### 4.6 Reconciliation (D70)

- **Hourly,** per review repo: page `RepoPulls(states: OPEN)` and `RepoPulls(states: [CLOSED,
  MERGED])` by `updatedAt` down to the repo's `pull_watermarks` entry minus 5 minutes. Each
  changed PR gets `pull` and `pull_threads` targets. Each open PR whose stored head differs
  from GitHub's gets a `pull_revision`.
- **Daily,** per review repo: every open PR is refetched, open PRs missing from the listing
  are refetched (closed, transferred out of scope, or deleted), and closed PRs older than
  `closed_days` that nothing references are collected. A PR is referenced when a workspace
  issue's refetch lists it or it's open in a stream.
- **Turning review on** for a workspace bootstraps each repo: open PRs, plus closed ones within
  `closed_days`, each with its threads and a reconstructed revision history.
- **Polling mode (D46) and token mode (D112)** use the hourly pass on their short interval.

## 5. Diffs (`circular_types::diff`)

One module, built for wasm and native, used by the client to render and by the server to apply
suggestions. It wraps `similar` (D154) so the traps the investigation found can't be reached.

### 5.1 The wrapper

```rust
/// Line diff options. There is no algorithm choice: histogram with git's indent heuristic,
/// never a deadline, so client and server produce identical diffs.
pub struct DiffOptions { pub whitespace: Whitespace, pub context: u32 }
pub enum Whitespace { Exact, IgnoreChange /* -b */, IgnoreAll /* -w */ }

pub struct Text<'a> { /* lines split once, LF-normalized, with the original ending kept */ }

pub struct LineDiff { pub ops: Vec<Op> }  // Equal, Delete, Insert, Replace, with line ranges
impl LineDiff {
    pub fn new(old: &Text, new: &Text, opts: &DiffOptions) -> Self;
    pub fn hunks(&self, context: u32) -> Vec<DiffHunk>;
    /// Word-level highlights inside replaced blocks, with the cutoffs of D156.
    pub fn inline(&self, old: &Text, new: &Text) -> Vec<InlineChange>;
    /// Moved blocks (`similar::EditScript`), at least D156's minimum, ignoring copies.
    pub fn moves(&self, old: &Text, new: &Text) -> Vec<Move>;
}
```

- **Only `Algorithm::Histogram`** is ever constructed, with `indent_heuristic(true)`.
- **Only the `*_deadline(None)` inline APIs** are called. The plain ones take a 500 ms deadline,
  and `Instant::now()` panics on `wasm32-unknown-unknown`.
- **`similar` isn't re-exported.** A clippy `disallowed_methods` list in `circular-types` bans
  `Algorithm::Myers`, `Algorithm::Patience`, `timeout` and the deadline-taking defaults.
- **Tokens for intra-line** are Unicode words by default. The GUI may pass its highlighter's
  token boundaries (arborium, plan 15) through `inline_with(tokens)`.
- **Binary detection** is a NUL byte in the first 8 KB, or the revision's `binary` flag.

### 5.2 Interdiff (D155)

```rust
pub struct Sides<'a> { pub old_base: Option<&'a str>, pub old_head: Option<&'a str>,
                       pub new_base: Option<&'a str>, pub new_head: Option<&'a str> }

pub struct Interdiff { pub diff: LineDiff, pub left: String, pub rebase: Vec<LineRange>, pub mode: InterdiffMode }
pub enum InterdiffMode { HeadToHead, Rebased, RebaseConflict }

impl Interdiff {
    /// Per file: what the author changed between two revisions, without upstream changes.
    pub fn new(sides: &Sides, opts: &DiffOptions) -> Self;
}
```

1. Same merge base (`old_base == new_base` by blob): diff `old_head` → `new_head`. `HeadToHead`.
2. Otherwise three-way-merge `old_base → old_head` onto `new_base` (`similar::TextMerge`),
   giving `left`, and diff `left` → `new_head`. `Rebased`.
3. On a conflict: diff `old_head` → `new_head`, and mark in `rebase` the new-side lines that the
   diff `old_base` → `new_base` explains. `RebaseConflict`.

The file set is the union of both revisions' files. A file in only one revision compares its
merge-base blob on the other side, which is what the reviewer saw then. The server provides
four blob ids per file from the two `PullRevision`s; nothing about interdiffs is stored.

### 5.3 Commentable lines

GitHub accepts a line comment only on a line inside its own diff of that file. Our histogram
hunks may differ from GitHub's slightly, so GitHub's hunks (from `patch`, stored on the
revision) stay the map:

```rust
pub struct Commentable { /* GitHub's hunk ranges per side */ }
impl Commentable {
    pub fn new(hunks: Option<&[Hunk]>) -> Self;
    pub fn line(&self, side: Side, line: u32) -> bool;
    pub fn range(&self, side: Side, start: u32, end: u32) -> bool;  // one hunk, as GitHub requires
}
```

- Comments are only written on the **current** revision (GitHub anchors them to the head). An
  interdiff view maps a chosen line back to the current head's line before commenting, and
  offers a file comment where the line isn't commentable.
- **Spike first (§13 phase 0).** The 2026 "Files changed" page lets people comment on any line.
  If the API now accepts lines outside hunks, `Commentable` becomes "any line of the head
  blob", and `hunks` only feeds display.

### 5.4 Suggestions

`Suggestion::parse(body) -> Vec<Suggestion>` finds ```` ```suggestion ```` fences.
`Suggestion::apply(head_text, threads) -> Result<String, SuggestionError>` replaces each
thread's `start..=line` on the right side, refusing overlaps and outdated threads. The server
runs it (§9.6); the client runs it to preview.

### 5.5 Generated files

`Generated::new(gitattributes) .is_generated(path)` matches `linguist-generated` and `-diff`
patterns from the root `.gitattributes`, plus a fixed list: `Cargo.lock`, `package-lock.json`,
`yarn.lock`, `pnpm-lock.yaml`, `poetry.lock`, `go.sum`, `flake.lock`, `*.min.js`, `*.min.css`.
The server stores the result on `RevisionFile.generated`; nested `.gitattributes` are a later
refinement (gap-fill 10).

## 6. API and watch (`circular-server::http`, `hub`)

### 6.1 Replica

The snapshot of `ws` gains, after issues:

- `pull_request` heads: PRs whose repo is in `ws.reviews.repos` and that are open or closed
  within `closed_days`, plus PRs whose `closes` names one of the workspace's issues.
- the shared objects they reference (authors, assignees, requested users, reviewers in
  `latest_reviews`, labels, milestones, repos), through the existing reference closure.

The hub's routing (plan 04 §5.3) gains a per-workspace set of review repos and a
`pull → in replica` membership, updated from PR events: a PR joins when it opens in a review
repo or links a workspace issue. Closed PRs leaving the window stay until the next snapshot,
as shared objects do.

### 6.2 Open PRs

`OpenPull { pull }` on a stream delivers, until `ClosePull`:

- the full `PullRequest`, body included;
- its `pull_review`, `review_thread`, `review_comment` and `pull_revision` events;
- its conversation `comment` events.

Open PRs count toward the stream's 20 open subjects with issues. Opening queues a `pull_body`
refresh if the body is older than the head's `updatedAt`.

### 6.3 Routes

All under `/api/v1/workspaces/{ws}`, member-only, 404 for a PR outside the replica's scope.

| Method and path | What |
| --- | --- |
| `GET …/pulls/{id}` | the full `PullRequest` |
| `GET …/pulls/{id}/detail` | `PullDetail { reviews, threads, comments, revisions, conversation }` in one response |
| `GET …/pulls/{id}/checks` | each check run and status context, read through with the installation token, cached 30 s |
| `GET …/pulls/{id}/viewer` | the user's `PullViewer`, refreshed with their token if older than 10 s (§8) |
| `GET …/repos/{repo}/blobs/{oid}` | raw bytes, `Cache-Control: immutable, max-age=31536000`, `ETag: oid`; 413 `blob_too_large` over 10 MiB |
| `POST …/repos/{repo}/blobs` `{oids}` | NDJSON of `{oid, size, binary, text}` for many blobs, for the first paint of a PR |
| `GET …/repos/{repo}/blob?commit=&path=` | `{oid}` for an outdated thread's original file, via `object(expression:)` |
| writes | §9 |

The client can open a PR's first screen with three requests: `detail`, `viewer` and one blob
batch for the files on screen.

### 6.4 Query language

`circular_types::query` gains PR filters, evaluated on the replica (D94): `is:pr`,
`is:issue`, `state:open|merged|closed`, `draft:`, `review:requested|approved|changes`,
`reviewer:@me`, `author:@me`, `checks:failing|pending|passing`, `queue:`, `viewed:` (the
user's own `PullViewer`, §8), `stack:`. A PR satisfies `repo:`, `label:`, `assignee:` as an
issue does.

## 7. Since my last review

The whose-turn system is deferred (decision 9). What remains of §7 is how a diff picks its
left side: "since my last review" is the revision whose head is the user's latest review's
`commit`, from `latest_reviews`. A user who never reviewed starts at the merge base. A later
attention plan needs no new synced data: requests with `requested_at`, latest reviews,
revisions and thread summaries are all on the head already.

## 8. Per-user state (D150)

Each user's GitHub-only state on a PR is mirrored into one owner-private object, so the queue
can show it without opening the PR.

```rust
/// What GitHub holds for one user on one PR, read with their token (plan 16, D150).
/// Delivered only to `owner`.
pub struct PullViewer {
    pub owner: UserId,
    pub pull: PullId,
    /// `viewerViewedState` per path: Viewed, Unviewed, Dismissed ("changed since viewed").
    pub viewed: BTreeMap<String, ViewedState>,
    /// The user's pending review, with its threads and replies, if they have one.
    pub pending: Option<PendingReview>,
    pub can: ViewerCan,       // update, merge (viewerCanMergeAsAdmin, viewerCanEnableAutoMerge), apply suggestions, resolve per thread
    pub permission: RepoPermission,
    /// The head the viewed marks were read at, and when.
    pub head: String,
    pub read_at: DateTime<Utc>,
}
spec!(PullViewer, PullViewer, ViewerId, private_to_owner);
pub struct PendingReview { pub id: String, pub body: String, pub commit: String,
                           pub threads: Vec<PendingThread>, pub replies: Vec<PendingReply> }
```

- **Read** by one GraphQL query with the user's token (plan 03 §6.4):
  `files(first: 100) { path viewerViewedState }` paged, `reviews(states: PENDING, first: 1)`
  with its comments, and `viewerCan*`. A `pull_viewer` sync target names `(owner, pull)` and
  runs with the owner's token, never the installation's.
- **Refreshed:**
  - when the PR opens on one of the owner's streams, if `read_at` is older than 10 s;
  - after each of the owner's own writes (§9), from the mutation's answer where it carries
    enough, else by a refetch;
  - after a push to the PR (`synchronize`), for every owner with a `PullViewer` on it, since
    GitHub resets viewed marks on files the push changed; these are spread over a minute;
  - by a poll every 15 minutes, for open PRs whose viewer was read in the last 7 days, so a
    change made on github.com shows without opening. The poll is per user and capped at 100
    PRs a pass, oldest `read_at` first.
- **Routing.** The hub delivers `pull_viewer` lines and events only to streams of `owner`, in
  every workspace whose replica holds the PR. The snapshot includes the owner's viewers for
  PRs in the replica. Other members never see them, and search never indexes them.
- **Lifetime.** A viewer is deleted when its PR leaves every workspace's scope, when the owner
  leaves the workspace, or when their token is revoked (plan 03's `revoked` target). Its
  events then carry no payload, as a private kind's do.
- **A missing or revoked token** answers `user_token_missing` (2009) on open: the PR reads, but
  viewed marks and drafts don't, and the client asks for sign-in.
- **Token mode (D112)** works the same: people read and write with their OAuth App tokens.
- **Storage rules.** The viewer holds only what GitHub holds for that user, so it keeps the rule
  that the store mirrors GitHub. It is the third privacy class: payload-bearing, owner-routed.
  CLAUDE.md's storage rules gain a line for it when phase 3 lands.

## 9. Writes

Every write is inline, with the acting user's token (D41), and then refetches what it touched
through sync's writers with `{source: circular, actor: user}` (plan 05 §1). The answer carries
the refetched objects' versions so the client's `Pending` overlay knows when to drop (plan 05
§7). Nothing is queued except §9.8.

### 9.1 Viewed files

`PUT …/pulls/{id}/viewed {path, viewed}` calls `markFileAsViewed` or `unmarkFileAsViewed`,
then writes the user's `PullViewer` with the new marks. Several paths are sent as one aliased
batch (`{paths, viewed}`), for "mark folder viewed".

### 9.2 Draft comments: the pending review (D151)

| Route | GitHub |
| --- | --- |
| `POST …/pulls/{id}/review/threads {path, subject, body}` | `addPullRequestReview(pullRequestId, commitOID: head, threads: [..])` with no `event` when the user has no pending review; else `addPullRequestReviewThread(pullRequestReviewId, …)` |
| `POST …/threads/{id}/replies {body, pending}` | `addPullRequestReviewThreadReply`, with the pending review's id when `pending` (added to the review), without it to post at once |
| `PATCH …/review/comments/{id} {body}` | `updatePullRequestReviewComment` |
| `DELETE …/review/comments/{id}` | `deletePullRequestReviewComment` |
| `POST …/pulls/{id}/review/submit {event, body}` | `submitPullRequestReview(event)`; with no pending review, `addPullRequestReview(event, body)` |
| `DELETE …/pulls/{id}/review` | `deletePullRequestReview` |

- The **commentable check** (§5.3) runs on the server too, refusing with `line_not_commentable`
  before GitHub does, so the error names the line.
- A **pending review on an old commit** (head moved since it started) stays on its commit, as
  on github.com. Its threads show as outdated after submission. The viewer response says which
  commit it's on, so the client can warn.
- **Submitting** refetches `pull` and `pull_threads`, so every member sees the review at once
  through the watch.
- Each of these writes the user's `PullViewer` with the pending review GitHub answers, so the
  draft shows on the user's other devices through the watch.

### 9.3 Threads

`POST …/threads/{id}/resolve` and `…/unresolve`: `resolveReviewThread` and
`unresolveReviewThread`. Refetches `pull_threads`.

### 9.4 Reviewers and PR fields

- `POST …/pulls/{id}/reviewers {add: {users, teams}, remove: {users, teams}}`: `requestReviews`
  with `union: true` for additions, REST `DELETE …/pulls/{n}/requested_reviewers` for removals.
  `requestCopilotCodeReview` isn't exposed (gap-fill 11).
- `PATCH …/pulls/{id}` with a `PullPatch` (title, body with `base` as D89, assignees, labels,
  milestone, draft): `updatePullRequest`, `markPullRequestReadyForReview`,
  `convertPullRequestToDraft`, `closePullRequest`, `reopenPullRequest`. One typed patch drives
  the write, the overlay and undo, as `IssuePatch` does (D87).
- Conversation comments reuse the comment routes, generalized to a subject (gap-fill 3).

### 9.5 Merge (D159)

- `POST …/pulls/{id}/merge {method, expected_head, headline?, body?}`: `mergePullRequest` with
  `expectedHeadOid`. A moved head answers `pull_head_moved` with the new head, so the client
  shows what changed before the user tries again.
- `POST …/pulls/{id}/enqueue {expected_head, jump}` and `DELETE …/pulls/{id}/enqueue`:
  `enqueuePullRequest`, `dequeuePullRequest`.
- `PUT …/pulls/{id}/auto-merge {method, include_stack}` and `DELETE`:
  `enablePullRequestAutoMerge`, `disablePullRequestAutoMerge`.
- GitHub's refusal (rules, required reviews, checks) answers `merge_refused` with GitHub's
  message in `details`.

### 9.6 Applying suggestions (D160)

`POST …/pulls/{id}/suggestions/apply {comments, expected_head, message?}`:

1. Refuse if the head isn't `expected_head` (`pull_head_moved`) or any thread is outdated
   (`thread_outdated`).
2. Read the head blobs of the touched files and run `Suggestion::apply` (§5.4).
3. `createCommitOnBranch` on the head repo's branch with `expectedHeadOid`, as the user; the
   message defaults to "Apply suggestions from code review" with `Co-authored-by:` trailers for
   the suggestions' authors (plan 14's trailer format).
4. Resolve the applied threads, as github.com does.
5. Refetch `pull` (which queues the revision) and `pull_threads`.

A fork head the user can't push to answers `head_not_writable`.

### 9.7 Optimistic display (D103)

`circular-client::Pending` gains PR operations with inverses: a draft thread or reply (shown
in the pending review at once), resolve, viewed marks, reviewer changes, `PullPatch`, submit
(shows the review, empties the pending one), merge (shows "Merging…" until the refetch), and
enqueue. Failure drops the overlay and the client shows the `ApiError`.

### 9.8 Bulk

Bulk PR edits (request a reviewer on twenty PRs, label many) are a `JobKind::PullPatch {
pulls, patch }` on plan 05's queue, using the requester's token. They come with the GUI that
needs them, not in this plan's phases.

## 10. Search (D162, last phase)

- **`search_docs`** gains rows for PRs: title (A), body (B), conversation comments (C), keyed by
  PR id with a `kind` column. `Tx` marks a PR dirty when it or a conversation comment is
  written. The vector is one per PR, like issues (D35).
- **Hits** gain `HitTarget::Pull(PullId)` beside issues and documents (plan 14's `HitTarget`).
- `is:pr` and `is:issue` filter. Review comments aren't indexed.
- An issue's page can list its PRs from `closes` without search.

## 11. Error codes

Numbers are the next free ones in `codes.lock` on 2026-12-14. Recheck before assigning, since
other plans may take them first.

| Code | Name | Status | When |
| --- | --- | --- | --- |
| CIR-1024 | `line_not_commentable` | 422 | a line or range outside GitHub's hunks (§5.3) |
| CIR-1025 | `suggestion_invalid` | 422 | overlapping suggestions, or none in the comments |
| CIR-3024 | `pull_head_moved` | 409 | `expected_head` isn't the head |
| CIR-3025 | `thread_outdated` | 409 | applying a suggestion on an outdated thread |
| CIR-3026 | `blob_too_large` | 413 | a blob over the read limit |
| CIR-4017 | `reviews_not_permitted` | 403 | the installation hasn't approved Checks, Commit statuses or Merge queues |
| CIR-4018 | `merge_refused` | 409 | GitHub refused a merge or enqueue |
| CIR-4019 | `head_not_writable` | 403 | the head branch is in a fork the user can't push to |

## 12. Tests

- **`circular-types`:**
  - `diff`: histogram output on fixtures from the investigation's corpus; whitespace modes keep
    real line numbers; `inline` cutoffs; moves on a moved function; binary detection.
  - `Interdiff`: an unchanged PR rebased onto a new base gives an empty interdiff (proptest:
    random base edits disjoint from the change); a conflicting rebase falls back with rebase
    marks; added and removed files.
  - `Commentable` from parsed hunks; `Suggestion` parse and apply, overlaps refused.
  - `query`: the PR filters.
  - **wasm:** `just check` already checks `circular-types` for wasm32; a `wasm-bindgen-test` of
    `LineDiff` and `Interdiff` guards against a deadline call sneaking in.
  - `tests/wire.rs` pins `PullRequest`, `PullHead`, `PullReview`, `ReviewThread`,
    `ReviewComment`, `PullRevision`, `PullViewer`, the new frames and `Comment.subject`.
- **`db_pull_viewer_`**: a viewer reaches only its owner's streams and snapshot; a push
  refreshes its owner's marks; the poll's cap; deletion on leaving scope, leaving the workspace
  and token revocation.
- **`FakeGitHub`** grows, beside plan 14's git model: PRs with heads and bases, pushes and
  force pushes (with `synchronize` deliveries carrying before and after), compare and
  `pulls/{n}/files` with patches, reviews and pending reviews visible only to their author's
  token, threads and comments with outdated and resolved, per-user viewed state, review
  requests with timeline events, check runs and statuses, the merge queue, auto-merge, stacks,
  `closingIssuesReferences`, `createCommitOnBranch` on a PR head, and `merge_group` deliveries.
- **`db_pulls_`** (sync): scope (review repos, linked PRs, out-of-scope dropped); a push makes a
  revision with merge base, hunks and blob ids; a force push and a rebase make revisions of the
  right kind; reconstruction from force-push events and review commits; thread summaries and
  `latest_reviews`; check bursts coalesce; queue positions move when one PR leaves; hourly and
  daily reconciliation repair missed deliveries; blob prefetch and pruning.
- **`db_api_pulls_`**: snapshot and watch scope; `OpenPull` delivers threads and revisions;
  `detail`, `viewer` (a pending review appears only for its author), blobs and the batch, 404
  outside scope.
- **`db_api_reviews_`** (writes): draft thread creates the pending review and the second adds
  to it; submit shows the review to another member's stream; resolve; viewed marks; reviewers;
  `PullPatch` with a body conflict; merge with a moved head; enqueue; apply suggestions commits
  as the user and resolves threads; a fork head refused.
- **Live suite (`live_pulls_`, opt-in):** commentable lines outside hunks (§5.3's spike),
  whether the installation token sees pending reviews (it must not), whether force-pushed
  commits stay readable, real GraphQL costs of `PullHead` and `PullThreads`, and the `stack`
  fields.

## 13. Phases

Each phase ships on its own.

0. **Spikes against the live API** (a day): commentable lines, pending-review visibility,
   old-commit availability, query costs, stack fields. Their answers may change §5.3 and §4.2.
1. **Read-only sync.** Kinds, migration, `ReviewConfig`, app permissions and events, signals,
   `pull`, `pull_threads`, `merge_queue` and `pull_list` targets, reconciliation and bootstrap,
   replica and hub routing, `OpenPull`, `detail` and `checks` routes, the PR query filters,
   linked issues both ways, `Comment.subject`, the fake. The GUI plan can start here.
2. **Revisions, blobs and diffs.** `pull_revision` with reconstruction, `git_blobs` with
   prefetch and pruning, the blob routes, `circular_types::diff` (line, inline, moves,
   interdiff, commentable, generated).
3. **Per-user state and review writes.** `PullViewer` with owner routing, refresh and poll,
   the viewer route, viewed marks, the pending review, submit, replies, resolve, reviewers,
   `PullPatch`, the client's `Pending` operations, the `viewed:` filter.
4. **AI reviewers.** Classification, `ReviewerKind`, minimized state, the `reviewer:` filter.
5. **Merge and suggestions.** Merge, enqueue, auto-merge, applying suggestions.
6. **Search.** PRs in `search_docs`, `HitTarget::Pull`, `is:pr`.

## 14. Decision-log rows

Recorded in `00-overview.md` on 2026-12-14.

| # | Topic | Proposed decision |
|---|-------|----------|
| D149 | PR scope | **PRs sync by repo:** every open PR in the workspace's review repos (default: its issues' repos), closed and merged ones for 14 days, and any PR linked to a workspace issue. Amends D69: PR Project items are still not `ProjectItem`s. |
| D150 | Per-user state | **Mirrored into one owner-private `PullViewer` per user and PR:** viewed files, the pending review and `viewerCan*`, read with the user's token on open, after their writes, after pushes and by a 15-minute poll, and delivered only to the owner. |
| D151 | Draft reviews | **GitHub's pending review.** "Add to review" writes to it at once; submit is `submitPullRequestReview`. Circular holds no draft review. |
| D152 | Diffs | **Computed in the client from blobs,** by `circular_types::diff`, shared with the server. |
| D153 | Blobs | **A derived `git_blobs` cache in Postgres,** filled at each push for PRs in scope and on demand, 1 MiB per blob, pruned after 30 days unread. |
| D154 | Diff crate | **`similar`, histogram with the indent heuristic only, no deadlines,** behind a wrapper. |
| D155 | Interdiff | **Rebase-aware per file:** head-to-head when the merge base holds, else the old change re-applied onto the new base, falling back to head-to-head with "due to rebase" marks. |
| D156 | Thresholds | **The thresholds of decision 8:** binary by NUL, collapse over 1 MiB or 20k lines or generated, store blobs up to 1 MiB, intra-line and move cutoffs. |
| D157 | Attention | **Deferred.** No whose-turn system for now; the synced data a later plan would need is kept. |
| D158 | AI reviewers | **Bots plus a workspace list of AI logins** are classified, and keep GitHub's minimized state. |
| D159 | Merging | **Merge, enqueue and auto-merge from Circular** with the user's token and `expectedHeadOid`. D137 still governs document saves. |
| D160 | Suggestions | **Applied in Circular** as one commit by the user on the head branch, then resolved. |
| D161 | App permissions | **Checks, Commit statuses and Merge queues: read,** with the review events. Review stays off for an installation until approved. |
| D162 | PR search | **PRs are indexed beside issues** (title, body, conversation), with `is:pr`. |
| D163 | PR conversation comments | **`Comment.issue` becomes `Comment.subject`,** an issue or a PR, so conversation comments reuse the comment kind and routes; payloads are migrated once and the wire golden changes. |

## Gap-fills (flag any you disagree with)

1. **PRs are shared objects,** one per GitHub PR for every workspace, like issues (D55).
2. **Revisions are objects** keyed `prv_<ULID>` and unique on `(pull, head)`, so they stream to
   open PRs. They're derived, so a rebuild from the timeline is allowed to renumber
   reconstructed ones.
3. **`Comment.issue` becomes `Comment.subject`,** holding an issue or a PR id, so PR
   conversation comments reuse the comment kind and routes. The migration rewrites payloads and
   the wire golden changes.
4. **A pending review is stored only in its author's `PullViewer`** (D150). Sync's
   installation token can't see it, so no shared object ever holds it.
5. **Document PRs (`circular/docs/*`) are synced as PRs too** when their repo is a review repo.
   `Doc.review` stays as plan 14 built it; folding it into a `PullId` reference is a follow-up.
   (Done in plan 18: `Doc.review` is gone, and a document finds its PRs among the synced ones.)
6. **`field_events` log PR state, draft, review decision and requests,** for later
   time-in-review charts.
7. **Check signals coalesce for 10 s,** other PR signals for plan 02's 2 s.
8. **Revision ordinals** follow commit date for reconstructed ones and observation order after.
9. **PR bodies are fetched lazily:** only when the PR is open on a stream or when search needs
   them (phase 6), so CI churn never refetches bodies.
10. **Only the root `.gitattributes`** decides generated files at first.
11. **Copilot review requests aren't exposed** in this plan; Copilot's reviews sync like any
    bot's.
12. **The blob batch route answers NDJSON** so the first files paint before the last arrive.
13. **Merge-base, not base tip, is the left side** of every diff, as GitHub's three-dot diff
    is.

## Risks and open questions

- **Commentable lines.** If GitHub now accepts any line, §5.3 simplifies; if our histogram
  hunks and GitHub's differ more than expected, some lines show a file-comment fallback.
- **GC of force-pushed commits.** GitHub doesn't document how long unreachable commits stay
  readable. `git_blobs` prefetch protects the files a reviewer could have seen, not whole old
  trees.
- **Check churn.** A monorepo with hundreds of checks per push makes `PullHead` refetches the
  main GraphQL cost. The live suite measures it; a per-repo limit on check-driven refetches
  may be needed.
- **No unstack webhook.** Stack membership can be stale until the next `pull` refetch or
  hourly pass.
- **Large PRs.** Past 3,000 files GitHub's list stops; past 300, older revisions' file lists
  come from compare and are truncated. A tree diff of two commits (`git/trees` recursive) is
  the fallback if this matters.
- **Pending reviews across clients.** A user drafting on github.com and in Circular at once sees
  the other's comments only on the next viewer read.

## Implementation notes (phase 1)

Small choices made while building read-only sync. Flag any that should change.

- **Two migrations.** `m20261214_000010_pull_kinds` adds the six enum values and
  `m20261214_000011_pulls` the rest: sea-orm runs each migration in its own transaction, and a
  value added to an enum can't be used in the transaction that adds it, so indexes whose
  predicates name `pull_request` must come after. An extra index, `objects_pull_head` on
  `head.oid`, finds the pull requests a `status` delivery (or a fork's `check_run`) is about.
- **`git_blobs.is_binary`,** not `binary`: `binary` is reserved in Postgres. The table is
  created now and stays empty until phase 2.
- **`Comment.subject`** is externally tagged: `{"issue": "I_…"}` or `{"pull": "PR_…"}`. The
  migration rewrites stored payloads and the payloads of kept `events`, and replaces
  `objects_comment_issue` with two indexes on `subject.issue` and `subject.pull`. The comment
  writers, `Tx`'s search marking, the hub, search's SQL and garbage collection all read the
  subject. `IssueComments` and `Comment` ask for `pullRequest { id }` and work on either.
- **`PullRequest` is `PullHead` flattened plus `body` and `body_at`.** The replica, snapshot
  lines and closed-stream events carry `PullHead`; open streams get `pull_request_full`.
- **A `pull_body` target kind** (beside plan 16's list) reads the body lazily: `OpenPull`
  queues it, and `GET …/pulls/{id}` and `…/detail` read it through. It reads only when
  `body_at` is older than the head's `updatedAt`. The `pull` writer never reads bodies.
- **The merge queue target is keyed `repo:branch`.** Git forbids `:` in branch names.
- **Signals.** `Pull` and `PullThreads` carry the repo so the inbox can drop pull requests no
  workspace covers and that aren't stored. `Checks { repo, numbers, sha }` is resolved in
  the inbox against stored pull requests by number or head oid and queued with a 10 s delay.
  `pull_request.enqueued/dequeued` and `merge_group.*` queue `merge_queue`. An `issue_comment`
  on a pull request queues the comment (or the conversation, when deleted) and the pull
  request, for its count.
- **Check and merge-queue refusals are tolerated.** GraphQL `FORBIDDEN` on
  `statusCheckRollup` or `mergeQueueEntry` reads as none, with a warning, as issue fields
  are. `reviews_not_permitted` (CIR-4017) comes from a `ReviewAccess` probe when review is
  turned on or a repo is added: a refusal there fails the settings change.
- **Turning review on with no repos** fills in the repos of the workspace's issues at
  `PATCH` time, as documents do, and queues a `pull_list` target per repo: the bootstrap
  pass, which lists open pull requests and those updated within `closed_days`.
- **Watermarks.** The hourly pass keeps `sync_state.pull_watermarks` per workspace and repo,
  from the newest `updatedAt` listed minus 5 minutes, never older than the window. The daily
  sweep refetches every listed pull request. Stored open pull requests missing from the open
  listing are refetched and so deleted or closed.
- **Scope is decided twice.** Sync stores a pull request if any workspace's window includes
  it or it closes a stored issue. The replica and hub decide per workspace; the hub lets a
  pull request join on an event (window or linked issue) and keeps it until the next snapshot.
  Garbage collection removes stored pull requests outside every window that close no stored
  issue, with their reviews, threads, comments and conversation.
- **Reviews and threads.** `latest_reviews` comes from `latestOpinionatedReviews` plus
  `latestReviews` on the head, and is recomputed from all reviews by `pull_threads`, both via
  `ReviewSummary::latest`. A thread is written before its comments so streams deliver it first.
- **Checks route.** `GET …/pulls/{id}/checks` keeps reads 30 s in the sync engine's memory.
  `Check.outcome` is GitHub's word, uppercase.
- **Query.** `is:issue`, `is:pr`, `is:merged`, `is:draft`, `state:`, `draft:`, `review:`
  (`requested`, `approved`, `changes`, `none`), `reviewer:`, `reviewed-by:`, `involves:`,
  `checks:`, `queue:` (yes/no or a queue state) and `stack:`. `Resolved::matches_pull` applies
  them; a filter only one kind has excludes the other kind, negated or not, as documents
  already do. `involves:` on issues means author or assignee.
- **Client.** `Replica` gains `pulls`, `pull_bodies`, `reviews`, `threads`,
  `review_comments`, `revisions` and `viewers`, with `put_pull`, `put_pull_detail`,
  `forget_pull`, `pulls_closing`, `comments_on_pull`, `threads_on` and `filter_pulls`.
  `Client` gains `pull`, `pull_detail`, `pull_checks`, `pull_comments` and the conversation
  writes; `Watch` gains `open_pull` and `close_pull`, sharing `MAX_OPEN` with issues and
  resent on reconnect.
- **Not built yet:** revisions, blobs and diffs (phase 2), `PullViewer` sync and routing
  (phase 3; the kind and index exist), `ReviewerKind` (phase 4). `SyncEngine::drain_inbox`
  exists for tests that look at what a burst queues.

## Implementation notes (phase 2)

Small choices made while building revisions and blobs. Flag any that should change.

- **One definition each.** `pull::{Side, FileStatus, Hunk}` are the diff module's, re-exported.
  `FileStatus` so gains GitHub's `changed` and `unchanged`; the JSON of the old variants is the
  same, so no wire golden changed.
- **The `pull_revision` target** is keyed `pull:head`. Its `previous` column says why: the
  `before` oid of a `synchronize`, `base` for `edited` with `changes.base`, or nothing for a
  head a `pull` refetch or the hourly pass saw. `Signal::Revision { pull, repo, head, cause }`
  carries the first two. The `pull` writer queues one whenever the head changes or no revision
  is recorded, and no longer overwrites `revision`, `revisions` or `merge_base`: it copies them
  from the locked row, since the revision writer may have run since its read.
- **Push or force push** is the compare of `before...head` (or, with no delivery, of the
  current revision's head): `ahead` or `identical` is a push, anything else, a commit GitHub no
  longer serves included, a force push. `pushed_by` is the delivery's sender, so reconciled
  pushes have none.
- **First sight** is a pull request with no revisions. Reconstruction reads `PullHistory`
  (`HEAD_REF_FORCE_PUSHED_EVENT` and `PULL_REQUEST_REVIEW`; the base-ref event types aren't
  needed), takes each force push's `beforeCommit` and each submitted review's commit, numbers
  them by commit date from 1, and gives the current head the next ordinal as `Opened`. A
  reconstructed revision's `observed_at` is its commit date. A commit the compare API refuses
  is skipped and logged. Everything is written in one `Tx`, under a lock on the pull request,
  which serializes revision writers and their ordinals.
- **A base change keeps the head,** and revisions are unique on `(pull, head)`, so the
  revision of that head is rewritten in place: new merge base, base tip and files, kind
  `BaseChanged`, same ordinal. A base change that arrives with a new head is a new revision.
  A force push back to an old head points the pull request at that old revision again.
- **The current revision** is the one whose head is the pull request's stored head, else the
  last one written. A `synchronize` can be processed before the `pull` refetch moves the head;
  the refetch then queues the same head, which finds the revision and points at it.
- **File lists.** The current head reads `pulls/{n}/files` when the compare's list reaches
  300 or is shorter than the pull request's `changed_files`; `truncated` then means 3,000. An
  older head past 300 is `truncated`. `size` is the larger side's `byteSize` and `binary` is
  GitHub's `isBinary` on either side, both from `BlobsAt`. The root `.gitattributes` is one more
  `BlobsAt` call, with text, per revision.
- **Prefetch runs inline** after the revision's `Tx`, in the same worker, rather than as a
  queued job, so `drain` covers it; a failure is logged and doesn't fail the target. Text comes
  from `BlobsAt`; a truncated or binary blob comes from REST `git/blobs`. GraphQL text is
  stored as its UTF-8 bytes, which differ from the blob's only if the file isn't UTF-8.
- **Pruning** runs with the daily garbage collection. "Current or previous-but-one" is read as
  the latest three revisions of each open pull request: their blobs are kept whatever their
  `read_at`.
- **Blob routes' scope** is a review repo of the workspace or the repo of a pull request its
  replica holds (`replica::covers_repo`). The single blob answers `Cache-Control: private,
  max-age=31536000, immutable` (private: it needs a session) and a quoted `ETag`, and 304 to a
  matching `If-None-Match`. The batch takes at most 500 oids (`bad_request` past that),
  answers cached ones first, then reads the rest 50 at a time; an unknown oid is a line with
  `missing: true`, a binary blob's line has no text (the single route serves bytes), and a
  GitHub failure ends the stream early, so the client sees fewer lines than it asked for.
  `blob?commit=&path=` answers `{oid, size, binary}`.
- **Codes.** `blob_too_large` is CIR-3026. `SuggestionError`'s variants each got a code:
  `Overlap` keeps CIR-1025 `suggestion_invalid` (its help now speaks of overlaps), `Missing`
  is CIR-1026 `suggestion_missing`, `Multiple` CIR-1027 `suggestion_ambiguous`, `LeftSide`
  CIR-1028 `suggestion_left_side`, `OutOfRange` CIR-1029 `suggestion_out_of_range`, and
  `Outdated` stays `thread_outdated`. CIR-1024 stays free for `line_not_commentable`.
- **GitHub client.** `GitHub::graphql_text` runs a document built at run time; `blobs_at`
  builds `BlobsAt` with one alias and one variable per blob (`$p{i}` for `commit:path`,
  `$o{i}` for an oid), so paths need no escaping. `compare`, `pull_files` and `git_blob` are
  the REST reads.
- **The fake.** Review pull requests now sit on plan 14's git model, whose commits gained
  parents and dates: `add_pr` branches `head` from `base` with one commit adding
  `pr-{number}.txt`. Tests change them with `push_pr`, `force_push_pr`, `rebase_pr`,
  `retarget_pr` and `forget_commit`, and deliver `synchronize_payload` and
  `base_changed_payload`. It answers compare and `pulls/{n}/files` with patches rendered by the
  diff module, `git/blobs`, `BlobsAt` (text cut at 100,000 bytes) and `PullHistory`;
  `set_compare_limit` lowers the compare's 300.
- **Client.** `Client::blob` (bytes), `blobs` and `blobs_each` (the NDJSON batch, streamed on
  native and wasm as the snapshot is) and `blob_at`. Revisions arrive in `pull_detail` and, for
  an open pull request, as `AnyEvent::PullRevision` into `Replica::revisions`.

## Implementation notes (phase 3)

Small choices made while building per-user state and the review writes. Flag any that should
change.

- **`PullViewer.opened_at`** is new beside `read_at`: when the owner last opened the pull
  request or wrote to it. The poll's "read in the last 7 days" reads it rather than `read_at`,
  since the poll's own reads move `read_at` and would keep a viewer polled forever. Every read
  writes a new version, since `read_at` changes; the wire golden gained the field.
- **The `pull_viewer` target** is keyed `owner:pull` and runs with the owner's token from
  `Auth`, which `AppState::new` hands sync (`SyncEngine::attach_auth`). `previous` is `open`
  when the owner opened the pull request, which moves `opened_at`. Without a token the target
  deletes the viewer and succeeds; a pull request GitHub no longer has deletes it too.
  `SyncEngine::refresh_viewer` is the one reader, used by the target, the viewer route and every
  write.
- **Refresh triggers.** `OpenPull` queues a read when the caller's viewer is missing or older
  than 10 s. `GET …/viewer` reads inline under the same rule. A `synchronize` (the `Push` cause
  of `Signal::Revision`) queues one read per owner, delayed `i × 60 s / n`. The poll runs from
  the schedule loop every 15 minutes (in memory, so a restart runs it at once);
  `SyncEngine::poll_viewers(cap)` is public for tests, and takes, per owner, the viewers of open
  pull requests opened in the last 7 days, oldest `read_at` first, at most `cap` (100).
- **Writes read the viewer again rather than parsing GitHub's answer.** The plan allows the
  mutation's answer "where it carries enough"; none of them carries the whole pending review,
  so every write that touches it, and viewed marks, reads `PullViewer` once more with the
  user's token. A write answers `PullWriteResult { pull, viewer, reviews, threads, comments }`.
- **Pending comments map to threads and replies** by `replyTo`: a reply to a stored review
  comment is a `PendingReply` on that comment's thread; a reply to a thread that is itself
  still a draft, or not yet synced, is left out.
- **Routing.** The snapshot sends the caller's viewers of pull requests in the replica, after
  the pull requests (`replica::read` takes the owner; search passes none). A stream keeps the
  ids of the caller's viewers, since a viewer's delete carries no payload: an update routes when
  its owner is the caller and its pull request is in the replica, a delete when its id is known.
- **Lifetime.** `delete_pull` deletes the pull request's viewers, which covers leaving scope
  (garbage collection) and GitHub deleting it. `revoke_user` deletes the user's. When a
  `Member` is deleted, the user's viewers of pull requests no workspace they still belong to
  holds go (`replica::pull_in_any`). `pulls_in!` now takes the workspace expression, so that
  check runs as one query over every workspace.
- **Routes.** `GET …/pulls/{id}/viewer`; `PATCH …/pulls/{id}` (`PullPatch`); `PUT
  …/pulls/{id}/viewed {paths, viewed}` (always a list; one path is a list of one);
  `POST …/review/threads`; `POST …/threads/{thread}/replies`, `…/resolve`, `…/unresolve`;
  `PATCH` and `DELETE …/review/comments/{comment}` (a draft's or a submitted comment's);
  `POST …/review/submit`; `DELETE …/review`; `POST …/reviewers`. All under
  `/api/v1/workspaces/{ws}/pulls/{id}`, all 404 for a pull request outside the replica, all
  answering `PullWriteResult`.
- **The pending review.** A line thread with no pending review is `addPullRequestReview` with
  `commitOID` the stored head and the thread; a file thread with none starts an empty review,
  then adds the thread, since `DraftPullRequestReviewThread` has no subject type. A pending
  reply with none starts an empty review too. Which review is pending is read from GitHub
  (a viewer refresh) before each of these, not from the stored viewer. Submitting with no
  pending review needs a body unless it approves.
- **The commentable check** reads the current revision's file: a path not in it is refused
  unless the revision's list was truncated, and lines must sit in one hunk (a range across
  sides checks each end). With no revision recorded, GitHub decides.
  `line_not_commentable` is CIR-1024 (422), with `{path, line, side}` in `details`.
- **`PullPatch`.** One aliased batch of `updatePullRequest` (title, body, assignees and labels
  as whole sets from `SetEdit::applied` on the stored head, milestone), then
  `convertPullRequestToDraft` or `markPullRequestReadyForReview` and `closePullRequest` or
  `reopenPullRequest` when they change something. The body's base is checked against a fresh
  `PullBody` read; on a conflict the server stores what GitHub holds (with the caller's
  provenance) and answers `edit_conflict` with `{prose, version}`, as issues do. Whatever part
  of a batch lands is refetched even when another part was refused.
- **Reviewers.** Removal sends logins (from stored users) and team slugs (from the pull
  request's requests) to REST `DELETE …/requested_reviewers`; `GitHub::remove_reviewers` does
  it with the user's token.
- **Client.** `Client::{pull_viewer, edit_pull, mark_viewed, add_review_thread,
  reply_to_thread, resolve_thread, edit_review_comment, delete_review_comment, submit_review,
  discard_review, edit_reviewers}`, and `pull_edit` to send a `PullEdit`. `Replica::viewer_of`,
  `put_viewer` and `put_pull_write`; `filter_pulls` passes the caller's viewer to `viewed:`,
  which `Resolved::matches_pull_with` takes (`matches_pull` sees none). The overlay:
  `Pending::apply_pull(replica, pull, PullEdit, me, now)`, `resolve_pull`, `undo_pull`
  (patches, reviewers, resolves and viewed marks undo; drafts, submit and discard don't),
  `touches_pull`, and the views `pull` (head and body), `viewer` (marks and drafts; a draft
  not yet in GitHub's answer has an id starting `pending_`), `thread` (resolves) and `replies`
  (immediate replies in flight). An entry drops once the replica reaches every version its
  answer carried.
- **The fake.** Pending reviews and their comments are hidden from every read but their
  author's `PullViewer`; viewed marks are per user and pull request, and a push turns marks on
  the files it changed into `DISMISSED`; `viewerCan*` is false and permission `READ` for a
  denied user. It answers every mutation above and REST `DELETE …/requested_reviewers`, and
  tests read its state with `viewed_marks`, `pending_review`, `review_state`,
  `review_comments` and `thread_resolved`.

## Implementation notes (phases 4–6)

Small choices made while building AI reviewers, merging and suggestions, and search. Flag any
that should change.

### Phase 4: AI reviewers

- **`ReviewerKind::of(user, ai_reviewers)`** is the one classifier: a login in the
  workspace's `ai_reviewers` is `Ai` whatever the account; a `Bot` account is `Ai` if its login
  is in the built-in `pull::AI_REVIEWERS` (Copilot's reviewer, CodeRabbit, Gemini Code
  Assist, Greptile, Sourcery, Cursor, Claude), else `Bot`; everyone else is `Human`. Logins
  compare without case and without REST's `[bot]` suffix. The built-in list is a gap-fill:
  without it every workspace would have to list Copilot by hand.
- **`User.reviewer`** is filled when served: the snapshot, the hub's user events and its
  fill-ins classify with the serving workspace's list. It is skipped in JSON when `Human`, and
  the store always holds `Human`, so no wire golden of a person changed. A change to the list
  resends nothing, so the client's `Replica::reviewer_kind(user)` recomputes from the
  replica's workspace; the GUI should use it rather than the served field.
- **Minimized state.** Review comments already carried `minimized`; conversation comments now
  do too (`Comment.minimized`, GitHub's `minimizedReason` lowercased), from
  `isMinimized minimizedReason` on `IssueComments` and `Comment`.
- **The filter.** `reviewer:` takes `ai`, `bot` or `human` besides a login: a pull request
  matches when someone of that kind is asked for a review or has given one (requests and
  `latest_reviews`). `reviewer:@bot` still names a user called `bot`.
- **`User::co_author`** moved from `live::files` onto the type, for suggestions' trailers.
- **The fake** gained `add_bot` (a user whose `__typename` is `Bot`), `minimize_pr_comment`
  and `minimize_comment`.

### Phase 5: Merge and suggestions

- **Merge settings live on `PullHead`**, not `Repo`: `merge_methods` (from the pull request's
  `repository { mergeCommitAllowed squashMergeAllowed rebaseMergeAllowed }`, in GitHub's
  order) and `queue_required` (`isMergeQueueEnabled`). Every pull request refetch reads them,
  so they stay current without a repo sync, and the `Repo` upsert can't clobber them. Both are
  skipped in JSON when empty or false.
- **Codes:** `pull_head_moved` (3024, 409; details `{expected, head}`), `merge_refused` (4018,
  409; details `{mutation, type, message}` with GitHub's message) and `head_not_writable`
  (4019, 403; details `{repo, branch}`).
- **Routes:** `POST …/pulls/{id}/merge`, `POST|DELETE …/enqueue`, `PUT|DELETE …/auto-merge`,
  `POST …/suggestions/apply`, all as the caller and answering `PullWriteResult`. The server
  checks the expected head against the store first, refetching once if they differ, so a
  moved head is refused before GitHub is asked; a GitHub refusal refetches and answers
  `pull_head_moved` if the head moved meanwhile, else `merge_refused`. Merge-queue writes
  also re-read the base branch's queue.
- **Auto-merge on a stack** (`include_stack`) enables it on the stored lower layers that are
  open and lack it, bottom up, then on this one, each with the same method. The layers'
  heads aren't checked: the user only looked at this one.
- **Applying suggestions** reads `PullHeadAccess` as the user to find the head repo and
  whether they may push (`viewerPermission` on the head repo, or a cross-repo head with
  `maintainerCanModify` and base write); otherwise `head_not_writable` before any blob is read.
  Each file's text comes from the head's blob, `Suggestion::apply` builds the new text, and
  one `createCommitOnBranch` commits them all with `expectedHeadOid`. The headline is the
  user's first line or `Apply suggestions from code review`, and the body ends with a
  `Co-authored-by:` trailer per suggestion author but the user (`User::co_author`). Threads
  are resolved after the commit; the refetch then reads the new head, and the new revision
  appears once sync runs the target it queued. A file thread or two comments in one thread
  is refused with `suggestion_out_of_range` or `suggestion_invalid`.
- **Client:** `merge_pull`, `enqueue_pull`, `dequeue_pull`, `enable_auto_merge`,
  `disable_auto_merge` and `apply_suggestions`, and `PullEdit::{Merge, Enqueue, Dequeue,
  EnableAutoMerge, DisableAutoMerge, ApplySuggestions}`. The overlay shows an enqueue as
  queued at position 0 (placed by GitHub on refetch), auto-merge on or off at once, and
  applied threads resolved; `Pending::merging(pull)` and `Pending::applying(pull)` say when to
  show "Merging…" and "Applying…". Enqueue and auto-merge undo; merge and apply don't.
- **The fake** merges (refusing a moved head, a closed or draft pull request, a disallowed
  method, conflicts, `BLOCKED`, and a queue-required branch), queues with `jump`, enables
  auto-merge (refusing a `CLEAN` pull request, as GitHub does), and moves a review pull
  request's head when `createCommitOnBranch` commits to its branch. Forks are never writable
  by the user there.

### Phase 6: Search

- **One table for both.** Migration 12 adds `search_docs.kind` (`issue` or `pull`) and marks
  every stored pull request dirty. The `issue` columns of `search_docs` and `search_dirty`
  now hold a pull request's id too; renaming them wasn't worth the churn of every query.
- **`Tx`** marks a pull request dirty when it is written and when a conversation comment on it
  is (`subject.pull`). Review comments aren't indexed (§10).
- **The text** is the title (A), the body (B) and the conversation (C), one vector per pull
  request, as issues. Snippets come from the same three.
- **Scope.** Candidates are the board's issues and the pull requests in the workspace's
  replica (`replica::pulls_in!`, now exported), so a pull request outside every review repo,
  or closed past `closed_days`, isn't found. Filters run `Resolved::matches_pull` on the
  replica's heads without the caller's viewer, so in search every pull request counts as
  unviewed for `viewed:`.
- **Hits** are `HitTarget::Pull { pull }` (`{"kind": "pull", "pull": "PR_…"}`), with
  `HitTarget::pull()` beside `issue()`. Text queries rank issues, pull requests and documents
  together; `is:pr` and `is:issue` narrow them, and pull-request-only filters (`is:draft`,
  `review:` and the rest) drop issues. A filter-only `is:pr` lists the replica's pull requests
  by `github_updated_at`, newest first, unpaged: `after` answers nothing more.
- **Bodies for search (gap-fill 9).** A refetch queues a `pull_body` read when the stored body
  was never read or the title changed, as an edit does. Pushes and CI churn don't reread it;
  a body edited alone is read when someone opens the page, as before.
