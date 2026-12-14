# Investigation: pull-request review tools

Status: research for a design, 2026-12-14. Nothing here is decided. Circular ignores pull
requests today (D69), and D142 already grants the main App read and write on pull requests and
contents for documents. This surveys the review tools worth learning from, what people praise and
dislike in each, and what GitHub's APIs let a third-party client do.

Sources are linked inline. Vendor pages are marked where their claims are self-interested.
Community sentiment is thinner than it should be for several tools: search found few Hacker News
threads directly, so some quotes come through secondary reporting.

## Summary

- **The field moved a lot in 2026.** GitHub shipped native stacked PRs (preview July 30, GA
  October 6), made its rebuilt "Files changed" page the default (January), and Linear shipped
  **Diffs**, review inside Linear (May 28). Graphite now belongs to Cursor (December 2025). A
  Linear-style GitHub review client is no longer a novel idea. Linear is now the direct
  comparison.
- **What reviewers love is consistent across tools:** a queue that says whose turn it is, a
  diff *since my last review*, per-file reviewed state, drafts batched into one review, fast
  keyboard navigation, and a page that renders instantly.
- **What they hate is just as consistent:** slow pages on big diffs, losing their place after a
  force push, one-comment-at-a-time submission, and AI reviewers that post a lot of low-value
  comments.
- **GitHub's GraphQL API covers most of it:** pending reviews, threads on lines, ranges and files,
  resolve and unresolve, per-viewer file viewed state, review requests, merge queue, check rollups,
  force-push events and (new) stacks. There is **no API to apply a suggestion** and **no
  interdiff**. A client builds both itself.

## The tools

### GitHub pull requests (classic and the new "Files changed")

**Model.** A PR is a branch compared with a base. Reviews are batches of comments with a verdict
(comment, approve, request changes). Threads attach to a line, a range or a file and can be
resolved. Since 2019 each viewer can mark a file *viewed*, and the mark clears with a "changed
since last view" badge when the file changes again
([GitHub blog](https://github.blog/news-insights/product-news/mark-files-as-viewed/)).

**The new Files changed page.** It entered public preview in June 2025
([changelog](https://github.blog/changelog/2025-06-26-improved-pull-request-files-changed-experience-now-in-public-preview/))
and became the default on 2026-01-22
([changelog](https://github.blog/changelog/2026-01-22-improved-pull-request-files-changed-page-on-by-default/)).
It adds comments on any line, the description in a side panel, a resizable file tree that flags
files with comments or errors, pending comments saved locally across a refresh, and split and
unified views that switch without a reload. Commit-by-commit review with "commits since last
review", plus `C` and `T` shortcuts, arrived in December 2025
([changelog](https://github.blog/changelog/2025-12-11-review-commit-by-commit-improved-filtering-and-more-in-the-pull-request-files-changed-public-preview/)).
All comments in a side panel came in February 2026
([changelog](https://github.blog/changelog/2026-02-19-access-all-pull-request-comments-without-leaving-the-new-files-changed-page/)),
and code beside comments in March
([changelog](https://github.blog/changelog/2026-03-19-view-code-and-comments-side-by-side-in-pull-request-files-changed-page/)).
For large PRs an experimental **virtualized** mode gives up browser find, select-all and printing
in exchange for responsiveness. The page first capped out at 300 files, later 1,000.

**Complaints.** Speed tops the list. A widely shared April 2025 post measured more than 5 s to
switch from Conversation to Files changed, 2 s freezes on large diffs, and thousands of hidden
per-line "+" buttons inflating the DOM: "Client side routing should be instant"
([yoyo-code](https://www.yoyo-code.com/why-is-github-ui-getting-so-much-slower)). Re-review is
weak: after a force push, "changes since last review" degrades
([Pyor, Gerrit vs GitHub](https://dev.to/pyor/gerrit-vs-github-two-code-review-models-compared-ccl),
from a vendor of a GitHub review client). Users also miss force-push diff links. Commenting
defaults to single comments, which Phabricator users dislike: "99% of the time I don't want to
submit a single comment immediately"
([David Gomes, Feb 2026](https://davidgomes.com/phabricator-code-review)).

**Stacked PRs.** Public preview came on 2026-07-30
([changelog](https://github.blog/changelog/2026-07-30-stacked-pull-requests-are-now-in-public-preview/))
and GA on 2026-10-06
([changelog](https://github.blog/changelog/2026-10-06-stacked-pull-requests-generally-available)).
A stack is a chain of same-repo PRs, each based on the one below. Each shows only its layer's diff.
Every layer is checked against the trunk's rules. Merges go bottom-up and atomically, and a stack
enters the merge queue as one group. Server-side cascading rebase keeps approvals when the diff
is unchanged. `Shift+J`/`Shift+K` move through the stack
([reference](https://docs.github.com/en/pull-requests/reference/stacked-pull-requests)).
Feedback in the
[preview discussion](https://github.com/orgs/community/discussions/201439) complains about
all-or-nothing merging, phantom rebase conflicts, signing and CI stalls, no cross-fork stacks, a
hard-to-find unstack control, and missing approval and CI status in the stack list. On HN:
"Merging an entire stack is completely broken in many cases". Supportive comments included "to
this day I miss Phabricator and landing stacked changes"
([AIM, July 2026](https://analyticsindiamag.com/ai-features/is-github-taking-the-right-bet-with-stacked-pull-requests)).

### Graphite

**Model.** Stacked PRs on top of GitHub, with a CLI (`gt`) and its own review web app. Each PR has
numbered **versions**. By default the page diffs v1 against the latest, and `V` or a Compare
dropdown picks any two
([docs](https://graphite.com/docs/pull-request-versions)). The **inbox** is pitched as "an email
client for your PRs", with six default sections (Needs your review, Approved, Returned to you,
Merging and recently merged, Drafts, Waiting for review). Sections are editable and shareable
filters, with `Cmd+K` search
([docs](https://graphite.com/docs/pull-request-inbox)). Review verbs are chorded keys (`R C`,
`R N`, `R A`). Its AI reviewer, first "Graphite Reviewer" and then "Diamond", is now folded with
chat into **Graphite Agent**
([blog](https://graphite.com/blog/introducing-graphite-agent-and-pricing)). Cursor agreed to buy
Graphite on 2025-12-19 and says the product continues standalone
([Cursor](https://cursor.com/blog/graphite), [TechCrunch](https://techcrunch.com/2025/12/19/cursor-continues-acquisition-spree-with-graphite-deal)).

**Praise.** Former Phabricator users call it "the modern, better version of Phabricator. The ethos
lives on". They cite its speed, amend deltas and drafts
([Gomes](https://davidgomes.com/phabricator-code-review)). A year-long user says it "has taken so
much pain out of fast trunk-based development"
([Product Hunt](https://www.producthunt.com/products/graphite/reviews)).

**Complaints.** It has a learning curve and only pays off if the whole team adopts the CLI. Some
dislike the diff view's comment-panel layout (Product Hunt). Stack merging with squash forces
re-approvals. The full experience needs a Graphite seat for every reviewer
([Mergify comparison](https://docs.mergify.com/stacks/compare/graphite), a competitor).
Pricing churns, and AI limits go unstated.

### Linear Diffs and Reviews

This is the closest analogue to what Circular would build. **Diffs** launched on 2026-05-28
([Tuomas Artman, "Code review should be fast"](https://linear.app/blog/code-review-should-be-fast)).
It rests on three principles: fast, focused, in context. Specifics:

- **Reviews queue** (`G R`) with To Review and Created tabs, grouping by status, author, repo,
  team, size and priority, **snoozing** (for a time, until a comment, or until re-review), and
  options to hide team requests and bot activity. Approve, request changes and comment sync to
  GitHub. Merge, including "Bypass & merge", works from Linear. Stacked PRs show each member's
  review, check and merge status. Failed checks and merge-queue changes notify
  ([docs](https://linear.app/docs/reviews)).
- **Guide**: large PRs are split into "chapters" in the order the change was developed, core
  change first and glue last.
- **Structural highlighting** strips formatting-only changes "so what is left on the page is the
  actual change".
- **Context**: the issue, project and customer signal sit beside the code. Preview builds and
  recordings attach to comments. An agent can address comments, and the reviewer can join that
  session ([June 2026 post](https://linear.app/blog/reviewing-code-in-the-agent-era)).
- A **Linear review agent** reviews eligible PRs automatically
  ([docs](https://linear.app/docs/review-agent)).

Reception on [Product Hunt](https://www.producthunt.com/p/linear/linear-diffs) was positive and
small (159 upvotes). People liked "collapsing the context switch between issue tracker and code
review". One open question was whether inline comments sync both ways with GitHub's review state.
Linear's CTO publicly called stacked PRs "an outdated, inefficient solution" and argues for better
large-change review instead ([AIM](https://analyticsindiamag.com/ai-features/is-github-taking-the-right-bet-with-stacked-pull-requests)).
Linear nonetheless shows GitHub's stacks.

### Gerrit

**Model.** One commit is one *change*, identified by a `Change-Id` trailer and revised as numbered
**patch sets**. Either diff side can be any patch set or Base. Each file has a **reviewed
checkbox**, optionally ticked on view. Comments are drafts until sent with the vote. Comments
start unresolved and close with **Done** or **Ack**. Whitespace can be ignored at four levels.
Related Changes shows the stack. `?` lists shortcuts, with vim-style motion
([review UI docs](https://gerrit-review.googlesource.com/Documentation/user-review-ui.html)).
Approval is scored labels plus submit rules.

**Attention set** (since 3.3) is the model for "whose turn is it". Each change keeps the set of
users expected to act. Adding a reviewer adds them. Replying moves attention to the other party.
A new patch set doesn't change it. Bots don't drive it. The owner can be re-added after
inactivity ([docs](https://gerrit-review.googlesource.com/Documentation/user-attention-set.html)).

**Praise.** Iteration is native: re-reviewers read only what changed, and the gate lives in the
data model ([Pyor](https://dev.to/pyor/gerrit-vs-github-two-code-review-models-compared-ccl)).
**Complaints.** The UI and onboarding are hard: Change-Ids, `refs/for` pushes, amend-only
iteration. Wikimedia's developer surveys show newcomers avoid it and ask for GitHub or GitLab
([2026 survey](https://www.mediawiki.org/wiki/Developer_Satisfaction_Survey/2026/Code_review)).

### Google Critique (as described publicly)

Per *Software Engineering at Google*, ch. 19
([abseil.io](https://abseil.io/resources/swe-book/html/ch19.html)), Critique diffs **any pair of
snapshots** with a drag-and-drop widget. It has intraline diffs on word boundaries, graded
whitespace ignoring and **move detection**. Hotkeys jump between modified sections. Static
analysis results (Tricorder) appear as chips with one-click fixes. Comments are drafted and
published together, start unresolved, and close with Done or Ack. An **attention set** bolds whose
turn it is, and the dashboard's first section is "needs your attention". LGTM (quality) is
separate from Approval (ownership). Google's ML-suggested edits for reviewer comments resolved
about 7.5% of comments
([Google Research, 2023](https://research.google/blog/resolving-code-review-comments-with-ml/)).
The 2018 case study found reviews at Google small and fast, with high satisfaction
([paper](https://research.google/pubs/pub47025/)).

### Phabricator Differential, Phorge, and Meta's tools

**Model.** A *revision* with *diffs*, updated by `arc diff`. Stacks are made of dependent
revisions, which Meta popularized
([Pragmatic Engineer](https://newsletter.pragmaticengineer.com/p/stacked-diffs)). Phabricator has
been unmaintained since June 2021. **Phorge** is the community fork
([we.phorge.it](https://we.phorge.it)).

**What people still miss** ([Gomes, Feb 2026](https://davidgomes.com/phabricator-code-review)):
four-colour diffs, where pure moves and moves with edits are shown apart from additions; summary,
test plan and code on one vertical page; **every comment a draft by default**; easy diffs between
amends; and a snappy UI.

**Meta internally** measures **Time In Review** at P75, because "the longer someone's slowest 25
percent of diffs take to review, the less satisfied they were". It watches **Eyeball Time** as a
guardrail against rubber-stamping. Three experiments: **Next Reviewable Diff**, an auto-play queue
(+17% daily review actions); a better **reviewer recommender** (top-3 accuracy from under 60% to
about 75%); and **Nudgebot**, which pings likely reviewers on stale diffs (−7% Time In Review,
−12% of diffs waiting over 3 days)
([Meta engineering, 2022](https://engineering.fb.com/2022/11/16/culture/meta-code-review-time-improving/)).
Meta's **ReviewStack** was a demo GitHub review UI for Sapling stacks
([Sapling announcement](https://engineering.fb.com/2022/11/15/open-source/sapling-source-control-scalable/)).

### GitLab merge requests

An MR has **versions**, one per push, and any two can be compared. Files carry a **Viewed**
checkbox that hides a file until it changes. There is a file-by-file mode, a whitespace toggle,
generated files (lockfiles, minified code) **collapsed by default** and configurable through
`.gitattributes`, inline or side-by-side layout, and `[`, `]`, `j`, `k` navigation
([docs](https://docs.gitlab.com/user/project/merge_requests/changes/)). Comments batch into a
review with "Start a review". Suggestions apply from the browser. GitLab Duo added follow-up
re-reviews that don't repeat addressed findings (19.5). In 19.6 beta, Duo can block merges by
requesting changes ([19.5 notes](https://docs.gitlab.com/releases/19/gitlab-19-5-released/)).
Wikimedia contributors rate it far above Gerrit for approachability.

### Reviewable

Reviewable is a GitHub-only review layer. Its **file matrix** has one column per revision, with
per-file reviewed marks and arbitrary diff bounds
([docs](https://docs.reviewable.io/files)). **Discussions** are tracked as *unreplied for you*
until you acknowledge, reply or mark read, and a discussion matrix gives an overview, now with
on-device Gemini Nano summaries ([docs](https://docs.reviewable.io/discussions)). Comments
snapshot revisions so their context survives force pushes. Praise centres on batch commenting and
rigorous re-review. Complaints: "every new developer… spends their first few reviews being confused
and frustrated", and about 10 s load times
([HN comment](https://hn.svelte.dev/item/31841215)).

### CodeApprove

A small GitHub review tool for "power users", built in Critique's mould (whose-turn tracking,
unresolved-comment tracking, keyboard shortcuts). Public documentation is thin and the homepage
didn't render for this survey
([toolradar](https://toolradar.com/tools/codeapprove)). It is worth a hands-on look, not a design
source.

### GitButler, Jujutsu tools, Tangled

GitButler publishes stacks as native GitHub stacks when available and falls back to ordinary PRs
with stack notes ([docs](https://docs.gitbutler.com/features/branch-management/stacked-branches)).
**Butler Review** reviewed a branch as a **patch series**: approve each commit, with the branch
approved when all are. It is *paused*, and it never shipped interdiffs ("reviewers must re-read the
whole patch")
([docs](https://docs.gitbutler.com/review/overview)). jj users push stacks with `jj-stack`,
`jj-spr`, `jjpr` or `jj-vine`, which keep PRs keyed to change IDs so review history follows a
change ([jj-stack](https://pypi.org/project/jj-stack/)). The forge Tangled reviews jj changes
across revisions natively. GitHub's stack docs say jj and Sapling can push the branches, but the
stack itself is opened through `gh` or the website.

### Aviator and Mergify (merge queues and stacks)

**Aviator**: the `av` CLI for stacks (free, no account) plus MergeQueue, which treats a stack as
one queued unit ([docs](https://docs.aviator.co/mergequeue/how-to-guides/merging-stacked-prs)).
Its newest bet is **Verify** (beta, 2026-10-20), where reviewers judge a change against its stated
intent and acceptance criteria rather than reading the diff, plus "SpecBits" that show a change's
shape before the diff. Other recent additions are flaky-test quarantine and holding a queued PR
while its stacked review is a draft ([changelog](https://aviator.co/changelog)). **Mergify**
queues stacks as a unit, dequeues successors when one fails, and since 2026-08-12 can merge
GitHub-native stacks ([docs](https://docs.mergify.com/merge-queue/stacks)). All sources here are
vendor-written.

### AI reviewers (CodeRabbit, Copilot, Graphite Agent, Linear, Duo)

The best evidence is a July 2026 study of 31,073 CodeRabbit comments across 10,191 PRs. 36.4% were
accepted and 56.3% rejected. The rejections were mostly false positives, out-of-scope comments and
misread design intent. Naming and test suggestions were the most often accepted
([arXiv 2607.03316](https://www.alphaxiv.org/abs/2607.03316)). Copilot review now touches more than
one in five GitHub reviews by GitHub's own count
([GitHub blog](https://github.blog/news-insights/product-news/60-million-copilot-code-reviews-and-counting/)).
Users report a **fix-push-review loop**: five rounds of fresh comments on one PR, about 3 of 24
useful, with severity labels that didn't match impact. They asked for verify-only re-reviews, a
severity threshold and no automatic re-review
([discussion #189767](https://github.com/orgs/community/discussions/189767)). G2 and Product Hunt
reviewers say human comments "get lost" among bot comments. The vendors' answers are
CodeRabbit's `quiet` profile, Copilot's grouped comments and severities (May 2026), and GitLab's
non-repeating follow-ups.

### Pierre, Zed, Vercel, Tuple, JetBrains

- **Pierre** began as a YC review tool. Its lasting contribution is **`@pierre/diffs`**, an
  open-source renderer: virtualized so only visible rows exist, Shiki highlighting run lazily on
  visible rows, character-level intraline changes, split and stacked layouts, and annotations that
  don't block the first paint. **DiffsHub** (2026-05-20) opens any public GitHub diff by swapping
  the domain and claims millions of lines render instantly
  ([write-up](https://noqta.tn/en/blog/diffshub-pierre-virtualized-github-diff-viewer-2026)).
  This is the performance bar to match.
- **Zed** reviews in an editable multibuffer: the branch diff plus a "Review Diff" button that
  hands the whole diff to an agent, and per-file +/− counts in headers
  ([release notes](https://zed.dev/releases/preview/0.226.0)).
- **Vercel** comments sit on preview deployments: pin a comment on the running UI, resolve with a
  checkbox, PR owners notified ([docs](https://vercel.com/docs/comments)). It is review of
  behaviour, not code, and Linear echoes it with preview builds.
- **Tuple** is a pairing tool with no documented review feature. It is relevant only as "review
  together, live".
- **JetBrains** retired Upsource (end of sales 2022, support ended 2023) for Space, then shut
  Space in 2025 ([JetBrains](https://blog.jetbrains.com/upsource/2022/01/31/upsource-end-of-sales-announcement/),
  [DevClass](https://www.devclass.com/ci-cd/2024/05/28/customers-protest-as-jetbrains-ends-space-collaboration-platform-intros-spacecode-as-partial-alternative/1631438)).
  JetBrains cited an industry trend away from standalone review tools. The lesson is that a review
  tool detached from where work is tracked struggles. A review tool that lives *with* the issue
  tracker is the opposite bet, and the one Linear made.

## Cross-cutting themes

**Stacks are now table stakes, but the unit of review is still disputed.** GitHub, Graphite,
Aviator, Mergify, GitButler and Linear all show stacks. Gerrit and Critique review single commits.
Butler Review reviews patch series. Linear's CTO argues for better large-PR review (guided
chapters) over stacking. GitHub's GA stacks make the question moot for a GitHub client: show the
stack GitHub has, with every layer's review, CI and merge state. That is the top complaint in
GitHub's own preview thread.

**Interdiff is the feature reviewers miss most when it's absent.** Gerrit patch sets, Critique
snapshot pairs, Graphite versions, Reviewable's matrix, GitLab versions and Phabricator amend
deltas all serve the second review. GitHub's "since last review" breaks on force push, and
Butler Review's lack of interdiff was its admitted gap. A rebase needs a *range-diff*, not
before..after: comparing the old and new head directly drags in every upstream change.

**Per-file viewed state is universal** in Gerrit, GitLab, GitHub and Reviewable. The valuable part
is the reset: a file changed since you viewed it must say so.

**Whose turn is it.** Gerrit and Critique's attention set, Graphite's "Returned to you", and
Reviewable's "unreplied for you" all answer one question better than GitHub's review-requested
filter. Meta's data supports the investment: the slow tail drives dissatisfaction, and
nudges and next-diff auto-play measurably help.

**Drafts by default, published as one review.** This is Critique, Gerrit, Phabricator, GitLab and
Reviewable. GitHub's single-comment default is a frequent irritant. Comment states should carry
meaning: unresolved means "must address", and Done and Ack close a thread.

**Keyboard-first and instant.** Every tool praised for speed (Graphite, Phabricator, Critique)
is also keyboard-driven. GitHub's slowness is the most-cited complaint against it. Virtualization
is the known fix (GitHub's experimental mode, Pierre). The trade-off is browser find, so a
virtualized view needs its own search.

**Diff rendering quality.** Users notice split and unified views, word-level intraline highlights,
graded whitespace ignore, **moved-code detection** (Critique; Phabricator's four colours; absent
on GitHub), syntax highlighting, collapsed generated files (GitLab via `.gitattributes`; GitHub
honours `linguist-generated`), and Linear's newer structural (AST-aware) formatting suppression.

**CI and merge in the review surface.** Critique's analyzer chips, Linear's checks and merge-queue
events in the queue, and stacked merge through the queue (GitHub, Aviator, Mergify). Reviewers
want CI state *in the list*, not only on the page.

**AI review noise is the new failure mode.** Roughly a third of AI comments are accepted. The tools
people tolerate post fewer comments (severity thresholds, quiet profiles), don't repeat
themselves after a push, and keep bot comments visually separate from humans'. Agent-written PRs
are raising review volume, about +50% at Linear in one quarter, which makes the queue and
triage the bottleneck more than the diff.

## What GitHub's API exposes

From the GraphQL reference ([pulls](https://docs.github.com/en/graphql/reference/pulls)) and REST
([pulls](https://docs.github.com/en/rest/pulls/pulls)):

| Need | API | Notes |
| --- | --- | --- |
| Changed files, per-viewer viewed state | GraphQL `PullRequest.files { path additions deletions changeType viewerViewedState }`, `FileViewedState` = `VIEWED`/`UNVIEWED`/`DISMISSED` | `DISMISSED` is the "changed since viewed" reset. Per viewer, so it must be read with the user's token, not the installation's. |
| Mark viewed | `markFileAsViewed` / `unmarkFileAsViewed` (`pullRequestId`, `path`) | Writes back to github.com, so state is shared with the web UI. |
| Diff text | REST `GET pulls/{n}` with `application/vnd.github.diff`, or `GET pulls/{n}/files` (`patch` per file, at most 3,000 files, 100 per page) | GraphQL has no patch text. Big patches can be omitted; fall back to git objects (Contents permission, D142) or the compare API. |
| Pending (draft) review | `addPullRequestReview` without `event` creates a pending review; `addPullRequestReviewThread` (path, `line`, `side`, `startLine`, `startSide`, `subjectType` LINE or FILE); `addPullRequestReviewThreadReply`; `submitPullRequestReview` (event); `deletePullRequestReview` | Pending reviews belong to their author and are visible only to them. Drafts can live on GitHub, which survives across devices, or locally until submit. |
| Threads | `PullRequestReviewThread { isResolved isOutdated isCollapsed line startLine diffSide subjectType path viewerCanResolve resolvedBy }`; `resolveReviewThread` / `unresolveReviewThread` | GitHub resolution is binary: Gerrit's Done/Ack nuance would have to be a convention. |
| Suggested changes | ` ```suggestion ` blocks in comment bodies; `viewerCanApplySuggestion` | **No apply-suggestion mutation.** A client applies suggestions itself by writing a commit (e.g. `createCommitOnBranch`). Batch apply is the client's to build. |
| Review requests, verdict | `requestReviews` (users, teams, bots, `union`), `requestReviewsByLogin`, `requestCopilotCodeReview`; `reviewDecision`; `reviewRequests`; `latestOpinionatedReviews` | No attention-set concept: Circular would derive one. |
| Interdiff | `HeadRefForcePushedEvent { beforeCommit afterCommit }` in the timeline; REST compare | No range-diff. Computing "since my last review" across rebases needs the server to diff git objects itself, as Graphite and Reviewable do. |
| CI | `statusCheckRollup`, check runs and suites | Webhooks `check_run`, `check_suite`, `status`. |
| Merge queue | `enqueuePullRequest` (`expectedHeadOid`, `jump`), `dequeuePullRequest`, `MergeQueue { entries nextEntryEstimatedTimeToMerge }` | `merge_group` webhook. |
| Stacks | `PullRequest.stack { baseRefName entries number size }`, `stackEntry`; `includeStack` on auto-merge; `ADDED_TO_STACK_EVENT` and `REMOVED_FROM_STACK_EVENT`; `pull_request` webhook `stacked` action | No mutations to create or reorder stacks were found: those go through `gh stack` or the website. |

Webhooks for sync are `pull_request`, `pull_request_review`, `pull_request_review_comment`,
`pull_request_review_thread`, `check_run`, `check_suite` and `merge_group`. Viewed state and
pending reviews are per user and have no webhook, so they are fetched with the user's token on
open. This matters for D69 and the storage rule that the store holds only what GitHub holds.

## Ranked features for a Linear-style GitHub review client

1. **A review queue that knows whose turn it is.** Derive an attention set from review requests,
   latest reviews, unresolved threads authored by others, and pushes since your last review.
   Group it like Linear's Reviews and Graphite's inbox, and let users snooze. This is where Circular
   can beat GitHub most, from data it already syncs. *API: all derivable from synced
   review, request and timeline data.*
2. **Instant, virtualized, keyboard-driven diff.** File tree, `j`/`k` between files and hunks,
   `n`/`p` between threads, chorded verbs. It must stay instant at thousands of files, with its own
   find, since virtualization breaks browser find. gpui renders natively, which helps here. *API:
   REST diff or files, plus git objects for large diffs.*
3. **Per-file viewed state with "changed since viewed", plus review progress** (n of m files,
   unresolved count). *API: `viewerViewedState`, `markFileAsViewed`, read with the user's token.*
4. **Drafts by default, submitted as one review** with a verdict, never lost on refresh. *API:
   pending review mutations. Choosing between server-side pending reviews and local drafts is a
   user decision.*
5. **Since-my-last-review interdiff that survives force pushes**, with any-two-versions compare
   (Graphite's `V`). *API: force-push events give the commits, and Circular computes the range-diff
   itself.*
6. **Threads with clear states:** resolve and unresolve, outdated threads shown on their original
   code, and file-level comments. *API: covered. Done/Ack would only be a convention.*
7. **Suggested changes, authored and applied, including batch apply.** *API: authoring via
   comment body; apply is client-built.*
8. **Stacks shown as GitHub has them**, with each layer's review, CI and merge state in the list,
   and `Shift+J`/`K` navigation. *API: `stack` and `stackEntry` fields, plus the webhook action.*
9. **CI and merge in place:** check rollup in the list and the header, merge and enqueue from the
   client, merge-queue position. *API: covered.*
10. **Diff quality:** split and unified, word-level intraline, whitespace modes, syntax
    highlighting (the C grammars from plan 15 already exist), generated files collapsed via
    `linguist-generated`, then moved-code detection. *Client-side.*
11. **The linked issue beside the code.** Circular's natural advantage, as it is Linear's: the
    issue, its project, metadata and sub-issues in a side panel. *Already in the replica once PRs
    link to issues.*
12. **AI review handled quietly:** bot comments grouped and visually separate, collapsible, and
    filterable by severity. Optional, never the default view. *API: author type on comments.*

## Pitfalls to avoid

- **Slow first paint.** GitHub's reputation shows that reviewers abandon slow tools. Fetch lazily,
  virtualize, and highlight only what is visible.
- **Losing the reviewer's place** after a force push or rebase: no interdiff, viewed marks reset
  wholesale, threads detached.
- **One comment, one notification.** Make batching the default.
- **Inventing state GitHub can't hold.** Custom review states, Done/Ack and a private attention
  set don't round-trip, so others on github.com won't see them. Derive what can be derived and keep
  writes to what GitHub stores (CLAUDE.md storage rules).
- **Requiring everyone to switch.** Graphite's and Reviewable's adoption cost was full-team buy-in.
  A Circular reviewer's actions must look native on github.com.
- **AI noise and loops.** No automatic re-review flood, and no bot comments interleaved
  indistinguishably with human ones.
- **Using the installation token for per-user data.** Viewed state, pending reviews and
  `viewerCan*` fields need the acting user's token (plan 03 user tokens).
- **Over-investing in stack management.** GitHub now owns stack creation and rebase. A client
  should show stacks well, not reimplement `gh stack`.
- **Separate tool fatigue.** Upsource and Space died standalone. Review should be a view of
  Circular's existing work, not a second app.

## Decisions this raises for the user

These are not decided here:

- Whether PRs become synced objects, which reverses D69.
- Server-side pending reviews or local drafts.
- Whether to compute interdiffs server-side from git objects.
- Whether "whose turn" is a derived field and what rules define it.
- How much AI-review filtering to build.
