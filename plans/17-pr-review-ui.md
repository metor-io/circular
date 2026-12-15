# Plan 17: Pull-request review (GUI)

Status: **decided, 2026-12-14.** The user settled every decision below (D164–D178): each
recommendation, except that PRs live in a general **Pull requests** view of every open PR, with
filters for the ones to review, rather than a Reviews inbox (decision 1). The sectioned "For me"
inbox (decision 2) is one of that view's tabs.

Plan 16 made pull requests synced objects with revisions, blobs, a client-side diff module, the
user's own `PullViewer` and review writes. This plan is the GUI on top of it: where PRs live in
the app, the review queue, the PR page, the diff view, commenting and reviewing, and merging.

- **Pull requests is a sidebar section** beside Issues: every open PR, with filters and a
  sectioned "For me" tab for the ones to review. The issue page lists the PRs that close it.
- **The PR page reads like the issue page:** the title and body edit in place, the properties
  column on the right holds reviewers, checks and the linked issues, and a second view,
  Changes, holds the diff.
- **The diff is a new virtualized metor-gpui widget,** fed rows that `circular_types::diff`
  computed in the client from blobs, highlighted with plan 15's arborium grammars.
- **Comments are drafts by default** (D151's pending review). A pill in the corner counts them
  and opens the submit card.
- **Every write shows at once (D103),** and every failure rolls back and says why.

**Inputs.** `plans/16-pr-reviews.md` (the backend, D149–D163),
`plans/investigations/pr-review-tools.md` (what reviewers praise and hate),
`plans/investigations/diff-algorithms.md` (what the diff module can show), plan 07 (the shell),
plans 13–15 (the editor, the Docs section, highlighting), and the GUI rules in `CLAUDE.md`.

## Settled

From the D-log, plan 16 and `CLAUDE.md`:

- **Web only (D100),** one gpui codebase on metor-gpui (D97), new generic widgets in metor-gpui
  on `sphw/circular-widgets` (D98), shared with metor-ci.
- **Shapes and type (D102, CLAUDE.md).** Rounded rectangles only: review-state markers,
  avatars, chips and badges included. Sizes from `CONTROL_HEIGHT`, `CONTROL_RADIUS`,
  `PILL_RADIUS`; 6px for cards and popups. Text from `TEXT`, `SMALL`, `HEADING`, `TITLE`, `H1`,
  `H2`. The app's one font is metor-gpui's bundled monospace, so code and prose share metrics.
- **GUI rules (CLAUDE.md).** Edit in place; leaving an editor keeps what was typed; a caret only
  while focused; every menu is the `Inspector`, anchored at a click or centered for a key; writes
  show at once; fit to content; measure alignment; share widgets with metor-ci.
- **Peek (D101)** is a centered popup with the page's layout. The page bar is metor-ci's, and
  tabs are `common::selector` sliders.
- **The live editor (D121–D123, D133)**: idle it is its static element, and D121 already says
  the comment composer uses it, single-user.
- **Plan 16 (D149–D163)** as summarized at its top; the ones that shape the GUI most are D150
  (viewed progress in the queue), D151 (Add to review writes at once), D155 (interdiff), D157
  (no attention system) and D159 (merging from Circular).

**What doesn't exist yet in the GUI:** comments of any kind (plan 11 hasn't run), so the
thread card and the composer are built here and reused by plan 11 for issues; a file tree (the
Docs tree is hand-built in `views/docs.rs`); a diff view; icons for branches, pulls, merges and
comments (metor-gpui's `Icon` has none).

## Decisions

The user settled these on 2026-12-14. Each lists the options considered; the table says which
was taken, and §13 has the decision-log rows.

| # | Decision | Taken |
| --- | --- | --- |
| 1 | Where PRs live | **a general Pull requests view** of every open PR, with filters for the ones to review (the user's own option) |
| 2 | Queue shape without an attention system | (b) a sectioned **For me** inbox of fixed queries, as a tab of the Pull requests view |
| 3 | PR page layout | (c) **Overview and Changes** views of one page, sharing the properties column |
| 4 | Default diff layout | (a) **unified**, split one key away, remembered |
| 5 | File navigation | (a) a **file tree** with compressed folders, plus fuzzy "go to file" |
| 6 | How comments render | (a) **inline cards** in the diff, full width |
| 7 | What a new comment does | (a) **Add to review by default** in Changes; Overview comments post at once |
| 8 | Review submit flow | (b) a **pending-review pill** that opens a submit card |
| 9 | Keyboard scheme | (a) **single keys over a line cursor**, Gerrit and GitLab style |
| 10 | PRs in issue lists | (c) **not as rows;** a PR chip on issue rows and a section on the issue page |
| 11 | Revision picker | (b) a **revision strip** in the Changes toolbar |
| 12 | Body editing | (a) the **same editor, single-user,** saved with a base like D89 |
| 13 | AI and bot comments | (a) **folded** to one line per thread, with a display toggle |
| 14 | Where merging happens | (a) a **merge button in the header** plus a status card on Overview |

### 1. Where PRs live

- (a) **One sidebar item, Reviews,** after Issues, at `/{slug}/reviews`, with tabs inside
  (decision 2). `G R` goes there. A count beside it says how many PRs request your review.
  One new entry, the same shape as Issues and My issues.
- (b) **A Reviews group of several items** (Requested, Mine, All, Merged), as Linear's sidebar
  holds views. Each is one click, but the sidebar doubles in length for one feature, and the
  group has to be hidden when reviews are off.
- (c) **No new section:** PRs appear in Issues and My issues, filtered with `is:pr`. One list,
  but issue columns (status, priority, estimate, cycle) mean nothing for a PR, and the review
  columns mean nothing for an issue.

*Recommended (a); the user chose a general view instead:* one sidebar item, **Pull
requests**, at `/{slug}/pulls`, opening on every open PR with the list's filters and display
options. Quick filters narrow it to the ones to review, and For me (decision 2) is a tab. `G P`
goes there. The item shows only when `ws.reviews` is on, as Docs does.

### 2. The queue, without an attention system (D157)

GitHub's own notions are still available: requested reviewers, latest reviews per reviewer, the
review decision, checks, drafts and `PullViewer.viewed`. They don't say whose turn it is, but
they sort most of a reviewer's day.

- (a) **Tabs of fixed filters:** To review, Mine, All open, Merged. Simple and familiar
  (GitHub's pulls page). A reviewer switches tabs to see everything that concerns them.
- (b) **A sectioned inbox, For me, plus All.** For me is one scroll of sections, each a fixed
  query shown on its header, as Graphite's inbox: *Review requested*, *Changes requested on
  yours*, *Approved, ready to merge*, *Yours, waiting*, *Reviewed by you*, *Your drafts*,
  *Recently merged*. All lists every synced PR with the list's grouping and display options.
- (c) **The issue list's machinery only:** one list with `Display` groupings (by review state,
  author, repo) and the query bar. Most reuse, but nothing says "this is yours to do".

**Recommend (b).** It answers "what do I owe" on one screen, which the survey ranks first, from
data already on `PullHead`. A later attention plan replaces the queries behind the sections, not
the page. Section queries are plain plan 06 queries (§3.2), so a user can read what each means.

### 3. PR page layout

- (a) **Tabs, GitHub's classic:** Conversation and Files changed. Reviewers bounce between them;
  the linked issue and checks are on one tab only.
- (b) **One vertical page,** Phabricator's: summary, then every file, then the conversation.
  Nothing to switch, but a 200-file PR buries the conversation and the merge state.
- (c) **Two views, Overview and Changes, sharing a header and the properties column.** Overview
  is the issue page's layout: title, body, merge status and the timeline. Changes is the diff,
  with the file tree on the left. The properties column (reviewers, checks, linked issues,
  labels) is the same on both and folds away, and folds by default on Changes.
- (d) **Diff-first,** Linear Diffs' and GitHub's new page: the diff is the page and the
  description sits in a side panel. Best for reviewers, odd for authors and for a PR read from
  its issue.

**Recommend (c).** It reuses the issue page's layout and its properties column, and the linked
issue stays in view in both. The route says which view is shown, so the queue can open a
review request straight into Changes. Under (d), §4 shrinks into a side panel and Overview goes.

### 4. Default diff layout

At 1440px with the sidebar (220) and the file tree (260), the diff gets 960px with the
properties folded. Unified then fits about 120 columns of code; split about 58 per side.

- (a) **Unified by default,** split with `S` or the toolbar switch, remembered per user.
- (b) **Split by default,** GitHub's classic for wide screens; 58 columns wraps or clips most
  Rust.
- (c) **By width:** split above a threshold. Resizing the window or folding a column would
  switch layouts and move everything, against the "nothing moves" rule.

**Recommend (a).**

### 5. File navigation

- (a) **A file tree** on the left, folders compressed where they hold one child
  (`src/views/`), with status, `+/−`, a viewed mark and a comment count per file. `T` opens a
  fuzzy "go to file" in the `Inspector`.
- (b) **A flat list** of paths, grouped by top-level folder. Simpler, long on deep trees.
- (c) **No column:** only "go to file" and sticky headers. Most room for code, hardest to see
  progress.

**Recommend (a).** Every tool the survey praised has one, and the viewed marks need a home. It
folds away with `⇧[`.

### 6. How comments render

- (a) **Inline cards** under the line they're on, across the diff's width (both columns in
  split), as GitHub and GitLab do.
- (b) **A margin column** of cards beside the code, aligned to their lines, as Google Docs or
  Reviewable. Code never moves, but it costs 300px and cards collide on dense hunks.
- (c) **Both:** inline cards, plus a list of every thread in a side panel.

**Recommend (a),** with the thread list as Overview's "Review threads" section rather than a
second panel. Inline cards are what "edit in place" means for a comment.

### 7. What a new comment does

D151 settled the mechanism: "Add to review" writes into GitHub's pending review at once.
Which action is the default is a UX choice.

- (a) **Drafts by default in Changes.** `⌘Enter`, Escape and a click elsewhere all add the
  comment to your review; "Comment now" (`⇧⌘Enter`) posts a single comment. Replies in the diff
  follow the same rule. Conversation comments on Overview post at once, since they are issue
  comments, not review comments.
- (b) **Single comments by default,** GitHub's. The survey's most repeated irritant.
- (c) **Ask the first time,** then remember. One more choice nobody wants to make.

**Recommend (a).** It is the survey's "drafts by default" and fits the editor rule: leaving a
composer keeps what was typed by adding it to your review, never by discarding it.

### 8. Review submit flow

- (a) **An `Inspector` menu:** Comment, Approve, Request changes rows, then a text row for the
  summary. Fits "every menu is the Inspector", but a review summary is Markdown, often several
  paragraphs, and a one-line text row is the wrong editor for it.
- (b) **A pending-review pill** in the bottom-right corner, where plan 13's draft pill sits
  ("Review · 4 comments"). A click or `⇧R` opens a **submit card** anchored above it: the
  summary in the live editor, a selector for the verdict, the drafts listed with jumps to each,
  and Submit (`⌘Enter`).
- (c) **A modal** over a scrim. Hides the diff the reviewer may want to glance at while writing
  the summary.

**Recommend (b).** It isn't a menu, it's a form with a Markdown field; the verdict selector is
metor's `Switch::choice`. The card is a popup (6px radius) that fades where it was, like the
menus. Its "…" (discard the review) is an Inspector menu.

### 9. Keyboard scheme

- (a) **Single keys over a line cursor.** The diff has a focused line, as Gerrit's. `↑`/`↓`
  move it, `J`/`K` jump between changes, `N`/`P` between files, `⇧N`/`⇧P` between threads,
  `Enter` comments, `V` marks the file viewed and moves on. Matches the list's `J`/`K`.
- (b) **Graphite's chords** (`R A` approve, `R C` comment) for verbs on top of (a)'s motion.
  More to learn; Circular's chord is reserved for `G`.
- (c) **Mouse-first,** a few keys. Against every tool the survey found people praise.

**Recommend (a),** with the whole table in §6.9. The global keys (`⌘K`, `C`, `G`, `[`, `?`)
stay global, so the diff never takes them.

### 10. PRs in issue lists

- (a) **Separate only:** PRs appear only under Pull requests, and an issue's page lists its PRs.
- (b) **Mixed on request:** `is:pr` in the Issues query shows PR rows among issues, with blank
  issue columns.
- (c) **(a), plus a PR chip on issue rows:** an issue with an open PR that closes it shows a
  small chip with the PR's state and checks, in list, table and board cards.

**Recommend (c).** It is the "linked issue beside the code" advantage in the other direction,
without rows whose columns mean nothing. The chip is a display property like labels, so it can
be hidden.

### 11. Revision picker

- (a) **One menu:** "Since my last review (v3 → v5)", "All changes", "v4 → v5" and so on, as an
  `Inspector` list. Compact, but the range is hidden until opened.
- (b) **A revision strip** in the toolbar: `base · v1 · v2 · v3 · v4 · v5`, the shown range
  highlighted between two handles. Click a revision to make it the right end; `⇧`-click for the
  left. A "since my review" marker sits on the revision you last reviewed. `⇧V` opens (a)'s
  menu centered, for the keyboard.
- (c) **Reviewable's file matrix:** a column per revision per file. Powerful and the reason
  newcomers are confused.

**Recommend (b).** Gerrit's and Graphite's model, always visible, and a strip fits its content.

### 12. Body editing

Plan 16 writes a body through `PullPatch.body` with a base (D89), not as a live document.

- (a) **The description's editor, single-user.** Click to edit in place; leaving saves through
  `PullPatch` with the base; a conflict reopens it with GitHub's text beside yours (D103's
  description flow). No backend change.
- (b) **Live, as issue descriptions are (D121):** a `Target::PullBody` with a sink in
  `circular-server::live`. Several editors at once, but a backend plan of its own, for prose
  that is rarely co-edited.
- (c) **Read-only;** edit on GitHub.

**Recommend (a).** It looks the same as a live description (static element idle, in place
while editing), so (b) can replace it later without a visible change.

### 13. AI and bot comments (D158)

- (a) **Folded:** an AI or bot thread shows as one line ("coderabbitai · 2 comments ·
  Nitpick: …") that expands on click; GitHub-minimized comments stay folded with their reason.
  A display toggle "Show AI comments expanded" is remembered. Threads where a human replied
  unfold.
- (b) **Hidden** behind a toolbar toggle, with a count. Quietest, but a useful bot comment is
  invisible.
- (c) **Shown as humans',** with a badge. The survey's "human comments get lost".

**Recommend (a).**

### 14. Where merging happens

- (a) **A merge button in the header,** a split button (`Squash and merge ▾`), on both views,
  and a merge-status card on Overview listing what blocks it.
- (b) **Only GitHub's merge box** at the end of the conversation. A reviewer in Changes must
  switch views to merge.

**Recommend (a).**

## 1. Shape

```
crates/circular-ui/src/
  review.rs          pure core: queue sections, the file tree, diff rows, navigation,
                     the default range, line mapping for comments (unit-tested natively)
  route.rs           Route::Pulls, Route::Pull (+ PullView)
  workspace.rs       OpenPull: detail, viewer, revisions, blob and diff caches, tasks
  views/
    reviews.rs       the queue page
    pull.rs          the PR page: header, Overview, properties column, merge card
    changes.rs       the Changes view: toolbar, tree, the DiffView host
    thread.rs        thread cards and the composer (reused by plan 11 for issues)
    review_bar.rs    the pending-review pill and the submit card
    merge.rs         the merge button, its menus and conflict states
```

`review.rs` is to this plan what `board.rs` and `timeline.rs` are to plans 08 and 10: plain data
in, plain rows out, so navigation and layout are tested without a window. The views draw what it
returns.

## 2. Routes, sidebar and links

### 2.1 Routes (D99 style)

```
/{slug}/pulls[?tab=open|for-me|merged&q=…]           the Pull requests view (§3)
/{slug}/pull/{owner}/{repo}/{number}                  the PR's Overview (§4)
/{slug}/pull/{owner}/{repo}/{number}/changes[?from=&to=&file=&line=]
                                                      Changes (§5); from/to are revision
                                                      ordinals or `base`; line is `R12` or `L40`
```

- `Route::Pulls { ws, tab, q }` and `Route::Pull { ws, pull: IssuePath, view: PullView }`,
  where `PullView` is `Overview` or `Changes { from, to, at }`. `IssuePath` already is
  `owner/repo#n`, and GitHub numbers issues and PRs from one sequence per repo, so the type fits.
- `Section::Pulls` lights the sidebar item for both.
- Changing the range, the file or the line replaces history; switching between Overview and
  Changes pushes it, so Back returns to Overview.
- The title follows the route: "circular#412 · Metor", "Pull requests · Metor".
- **One sequence, two routes.** A route to `/issue/o/r/412` that names a PR (the replica holds
  `PullRequest` 412, not `Issue` 412) redirects to `/pull/o/r/412`, and the other way round, so
  a hand-typed or old link lands.

### 2.2 Sidebar and chord

| Item | Route | Shown when |
| --- | --- | --- |
| My issues | `/{slug}/my-issues` | always |
| Issues | `/{slug}/issues` | always |
| **Pull requests** | `/{slug}/pulls` | `ws.reviews` is on |
| Board, Timeline, Docs, Settings | as today | as today |

- Icon: a new `Icon::PullRequest` (§10).
- A count beside the label: open PRs requesting your review (you, or a team you're in) that
  you haven't reviewed since the request. It is GitHub's notion, not an attention set (D157),
  and the same query as the first section of For me (§3.2). Hidden at zero.
- `G P` goes to Pull requests in the chord. `G` then `P` is free today.
- **Review off for the installation** (`reviews_not_permitted`, 4017): the item shows, and the
  page says the org owner must approve Checks, Commit statuses and Merge queues, with a link to
  the installation's settings, as Docs does for D142.

### 2.3 Pasted and followed links

- **The palette.** `repo#412` and `owner/repo#412` jump to the issue or the PR, whichever the
  replica holds. A pasted `https://github.com/o/r/pull/412` (also `/files`, `/commits`,
  `/changes`) jumps to the PR; `…/files#diff-<sha>R12` and `#discussion_r<id>` open Changes at
  that file and line or thread when the detail has loaded. A URL to a PR outside the replica
  says so and offers GitHub.
- **Links in Markdown.** `views::docs::follow_link`'s GitHub-URL branch gains `pull`, and the
  same resolver serves PR bodies, comments and issue descriptions: a link to a PR in scope
  opens it in Circular.
- **The Docs review link.** Plan 14's review header ("In review #12") opens the PR page in
  Circular rather than GitHub when the docs repo is a review repo (plan 16 gap-fill 5).

## 3. The review queue

### 3.1 Layout

```
┌──────────────────┬─────────────────────────────────────────────────────────────────────────────────────────────┐
│ ▣ Metor        ▾ │ Pull requests  [Open│For me│Merged]  Requested ✕ Mine Reviewed  Filter…  [List│Table] Display ▾ │
│                  ├─────────────────────────────────────────────────────────────────────────────────────────────┤
│ ☆ My issues      │ Review requested · 3                                         reviewer:@me review:requested │
│ ≡ Issues         │ ▢ circular#412  Diff view: virtualized rows   2/4  ▪sphw  +812 −90  ▣✓ 12  ▪✓ ▪●  ◔ 3/12  ▸4  2h │
│ ⇅ Pull requ…   3 │ ▢ circular#409  Fix webhook retry backoff          ▪alice  +40 −12  ▣✗ 1/9  ▪●    ◔ 0/4       5h │
│ ▦ Board          │ ▢ metor#88      Inspector: embedded mode           ▪bo    +230 −31  ▣◷ 3   —      ◔ –/7  ▸1  1d │
│ ◫ Timeline       │                                                                                             │
│ ▤ Docs           │ Changes requested on yours · 1                                author:@me review:changes      │
│                  │ ▢ circular#401  Board lanes by cycle                ▪sphw  +301 −77  ▣✓ 12  ▪✗alice       ▸2  1d │
│                  │                                                                                             │
│                  │ Approved, ready to merge · 1                       author:@me review:approved checks:passing │
│                  │ ▢ circular#398  Search: snippet highlights          ▪sphw  +55 −8    ▣✓ 12  ▪✓bo        Merge  3h │
│                  │                                                                                             │
│                  │ Yours, waiting · 2      Reviewed by you · 4      Your drafts · 1      Recently merged · 9   │
│ ⚙ Settings       │ (folded sections show as one line each; a click or Enter unfolds)                           │
└──────────────────┴─────────────────────────────────────────────────────────────────────────────────────────────┘
```

Columns, left to right, each a display property that can be hidden (`Display.hidden`):

| Column | What it shows |
| --- | --- |
| State | a rounded-square badge in `status_icon`'s style: open, draft (dashed), merged, closed, queued |
| Key | `repo#412` |
| Title | the title; a draft PR's in `text_secondary` |
| Stack | `2/4` when the PR is in a stack (`StackPlace`), with the stack's tooltip |
| Author | avatar and login |
| Size | `+812 −90`, and a 5-cell bar (XS–XL by changed lines) in `SMALL` |
| Checks | `CheckSummary`: a state badge and `failing/total` or the total |
| Reviews | one small avatar per reviewer in `latest_reviews` and `requests`, each with a corner mark: approved, changes, commented, requested. Rounded squares (D102) |
| Viewed | your `PullViewer`: a progress ring (data, so a circle is allowed) and `3/12`; `–` when you have no viewer yet; amber when files changed since you viewed them |
| Threads | `▸4`, unresolved threads, when any |
| Merge | "Merge" when you can merge and it's clean, "Queued 2nd", "Auto-merge" |
| Updated | relative time |

The Table style is metor-gpui's `Table` with these as `Col`s, as the issue table does; the List
style is metor-ci's cards. Rows are 36px, as the issue list's.

### 3.2 Tabs, quick filters and sections

The view has three tabs: **Open** (the default), **For me** and **Merged**.

**Open** is every open PR the workspace syncs, with the issue list's machinery: the query bar,
`Display` with grouping by repo (default), author, review state, checks, stack or none, and
order by updated, created, size or oldest request. Beside the tabs sit **quick filters**,
toggles that add a query to the bar and combine with it:

| Quick filter | Adds |
| --- | --- |
| Requested | `review:requested reviewer:@me` (for you or a team you're in, not reviewed since) |
| Mine | `author:@me` |
| Reviewed | `reviewed-by:@me` |
| Drafts | `draft:true` (drafts are shown by default; the toggle narrows to them) |

The quick filters are chips in the toolbar, as the issue list's filter chips; a set filter shows
`✕` to clear it. They are remembered per user with the view's display options.

**For me** is one scroll of sections. Each is a fixed query in plan 06's language plus plan 16's
PR filters, shown in `text_tertiary` at the right of its header:

| Section | Query | Order |
| --- | --- | --- |
| Review requested | `is:pr state:open draft:false review:requested reviewer:@me` | oldest request first |
| Changes requested on yours | `is:pr state:open author:@me review:changes` | updated |
| Approved, ready to merge | `is:pr state:open author:@me review:approved` | updated |
| Yours, waiting | `is:pr state:open author:@me draft:false -review:approved -review:changes` | oldest first |
| Reviewed by you | `is:pr state:open reviewed-by:@me -author:@me` | updated |
| Your drafts | `is:pr state:open author:@me draft:true` | updated |
| Recently merged | `is:pr state:merged involves:@me` | merged, newest first |

- `review:requested reviewer:@me` means requested and not reviewed since the request, from
  `requests[].requested_at` and `latest_reviews`. Team requests count when you're in the team.
- `reviewed-by:` and `involves:` are two filters plan 16 §6.4 doesn't list (gap-fill 2).
- A PR appears in the first section that holds it, so it's never listed twice.
- Empty sections hide; sections fold with a click, remembered, as list groups do. Recently
  merged starts folded.
- **Where an attention set slots in later:** the first section's query becomes the derived
  "your turn" set, and a section for "returned to you" joins it. The page doesn't change.

**Merged** is Open's machinery with `state:merged`, grouped by day.

The query bar filters every tab as the issue list's does, locally per keystroke (D94); text
search for PRs waits for plan 16 phase 6, until then text matches titles in the replica.

### 3.3 Keys, selection and peek

- `J`/`K`/`↑`/`↓` move, `Enter` opens, `Space` peeks (§4.6), `/` focuses the query, `1`/`2`/`3`
  switch tabs. `Enter` opens a row from Review requested or Reviewed by you into Changes, and
  any other into Overview.
- No marking or bulk edits yet (plan 16 §9.8 waits for a GUI that needs it, gap-fill 3).
- Right-click: Open, Open changes, Open on GitHub, Copy link, Copy `repo#412`, Request
  reviewers…, Mark all files viewed.

### 3.4 States

- **Loading:** the replica holds every head, so the queue draws from the snapshot with no
  extra request. Only the Viewed column waits on viewers, and draws `–` until they arrive.
- **Empty For me:** "Nothing is waiting on you." with links to Open and to the review repos'
  settings. **Empty Open:** "No pull requests in {repos}." with "Choose repos" for admins.
- **No user token** (`user_token_missing`, 2009): viewed progress and drafts can't be read. A
  banner over the queue says "Sign in again to see your viewed files and drafts", with Sign in.
- **Reviews off for the installation:** §2.2.

## 4. The PR page

### 4.1 Overview

```
┌──────────────────┬─────────────────────────────────────────────────────────────────────────────────────────────┐
│ sidebar          │ Pull requests › circular#412  [Overview│Changes 23]   GitHub  ⧉  ⋯  [Squash and merge│▾]  ◨ │
│                  ├────────────────────────────────────────────────────────────────┬────────────────────────────┤
│                  │                                                                │ Reviewers                + │
│                  │  Diff view: virtualized rows                     (TITLE, 20)   │ ▪ alice      ▪✓ Approved   │
│                  │  ▣ Open  ▪sphw wants to merge 7 commits into main from         │ ▪ bo         ▪◷ Requested  │
│                  │  sphw/diff-view   ⧉                                            │ ▪ @metor/ui  ▪◷ Requested  │
│                  │  Stack  ▣#410 ✓ › ▣#411 ✓ › ▣#412 (here) › ▣#415 ✗             │ AI                         │
│                  │                                                                │ ▪ coderabbit ▪● 6 comments │
│                  │  Body, in the description's editor (static until clicked)…     │                            │
│                  │                                                                │ Checks           ▣✗ 1 / 12 │
│                  │  ┌──────────────────────────────────────────────────────────┐  │ ▣✗ test (wasm)  required   │
│                  │  │ ▣✗ Not ready to merge                                    │  │ ▣✓ 11 passing             ▸│
│                  │  │   1 required check failing: test (wasm)        Details   │  │                            │
│                  │  │   1 of 2 required approvals · Changes requested: none    │  │ Closes                     │
│                  │  │   No conflicts with main                                 │  │ ▣▶ circular#377 Diff view  │
│                  │  └──────────────────────────────────────────────────────────┘  │                            │
│                  │                                                                │ Assignees    ▪sphw         │
│                  │  Review threads · 4 unresolved of 9                          ▸ │ Labels       ▪ review      │
│                  │                                                                │ Milestone    Set milestone │
│                  │  Activity                                                      │                            │
│                  │  ▪ sphw opened · 2d                                            │                            │
│                  │  ▪ sphw pushed v2 (force push) · compare v1 → v2 · 1d          │                            │
│                  │  ▪ alice approved · 3 comments on files ▸ · 20h                │                            │
│                  │    "Looks good; one nit on the gutter." (review summary)       │                            │
│                  │  ▪ bo commented · 5h                                           │                            │
│                  │  ┌ Leave a comment… (posts at once) ─────────────────────────┐ │                            │
│                  │                                                       Review · 2 comments ▴ (pill)      │
└──────────────────┴─────────────────────────────────────────────────────────────────────────────────────────────┘
```

**Header (the page bar).** Breadcrumb `Pull requests › repo#412`; the Overview/Changes selector, with
the changed-file count on Changes; "GitHub"; copy link; "…" (Convert to draft, Close, Reopen,
Copy branch name, Open on GitHub); the merge button (§7); the properties toggle
(`Icon::RightSideBar`). The selector sits in the bar so switching views moves nothing else.

**Main column,** centered, at most 760px, as the issue page:

- **Title** in place at `TITLE`, single-line (Enter saves, Escape cancels, a click elsewhere
  saves), through `PullPatch.title`. Read-only when `viewer.can.update` is false.
- **Byline:** the state badge, the author, "wants to merge N commits into `base` from `head`"
  (merged: "merged … by …"), with copy buttons on the branch names. A fork head shows
  `owner:branch`. A deleted fork shows "unknown repository".
- **Stack strip,** when `stack` is set: every PR of the stack in the replica, in position
  order, each a chip with its state badge, `#n` and checks badge; the current one is outlined.
  A member outside the replica shows as a muted `#n` linking to GitHub. `⇧J`/`⇧K` move up and
  down the stack (GitHub's keys).
- **Body** (decision 12): the live editor's static element, "Add a description…" when empty.
  A click or `E` edits it in place; leaving saves. Read-only without `can.update`. Until the
  detail arrives, the body area shows one muted "Loading…" line at body size.
- **Merge status card** (6px card on `bg_secondary`): one line per blocker or fact, in order:
  conflicts, required checks failing or pending, required reviews missing, changes requested,
  behind base (`merge_state: Behind`), queue position and ETA, auto-merge set by whom. Each
  line has its action when Circular has one (Details opens the check on GitHub; "Update
  branch" is not in plan 16, so it links to GitHub). Clean shows a single "Ready to merge" line.
- **Review threads:** a folded summary line ("4 unresolved of 9"). Unfolded, it lists each
  thread as a compact card: path and line, first comment's first line, state. A click opens
  Changes at that thread.
- **Activity:** opened, pushes (each revision as "pushed v3 (force push)" with a "compare
  v2 → v3" link into Changes with that range), base changes, review requests, reviews (state,
  summary body, "3 comments on files" linking to Changes filtered to that review's threads),
  conversation comments as cards, labels and assignees changes from `field_events` when plan 16
  logs them, merge and close. Bot and AI entries fold (decision 13).
- **Conversation composer** at the end: the editor, single-user, "Leave a comment…". It posts
  a conversation comment at once (`⌘Enter`, or a click elsewhere with text in it). It is not
  part of the review.

**Properties column** (280px on `bg_secondary`, the issue page's), shared with Changes:

- **Reviewers:** requested users and teams and everyone in `latest_reviews`, each with avatar
  and state; AI reviewers under an "AI" subheading, muted. `+` (or `R`) opens a multi-select
  `Inspector` of members and teams, from the replica and plan 07's live lookups; a remove is
  a toggle in the same menu. Re-request on a reviewer who reviewed is its row's "…".
- **Checks:** the rollup badge and `failing / total`. Unfolded, it reads `GET …/checks` (30 s
  cache) and lists runs: state, name, a "required" tag, duration; a click opens the run on
  GitHub. Failing first.
- **Closes:** the linked issues (`closes`), each with status badge, key and title. A click
  peeks the issue over the PR page (D101); `Enter` in the peek goes to its page.
- **Assignees, Labels, Milestone:** the issue page's rows and pickers, writing `PullPatch`.

### 4.2 The issue page's side

- A **Pull requests** section under sub-issues lists every PR whose `closes` holds the issue,
  in the PR row style (state, key, title, checks, review decision), newest first. Merged and
  closed ones are dimmed. Empty: the section hides.
- **The PR chip** (decision 10) on issue rows, table cells and board cards: the open PR's
  state badge with its checks mark, `#412` on hover. Several open PRs show the first and `+1`.
  A display property, `Prop::Pull`, on by default.

### 4.3 Draft, ready, close

- The author's draft PR shows "Ready for review" as the header's primary button in place of
  merge. "Convert to draft", "Close" and "Reopen" are in "…". All are `PullPatch` writes.

### 4.4 Loading and errors

- A PR in the replica draws its header, title, byline, stack and properties from the head at
  once; `OpenPull` and `GET …/detail` fill in the body, threads and activity.
- A route to a PR the replica doesn't hold: "This pull request isn't in {workspace}'s review
  repos" with "Open on GitHub", and for admins, "Add {repo} to review repos".
- A PR that leaves scope while open stays shown, read-only, with a banner.

### 4.5 Document PRs

A `circular/docs/*` PR is an ordinary PR here (plan 16 gap-fill 5). Its byline adds "Document
review for `{path}`" linking to the document. Merging it from Circular is allowed (plan 16
decision 11); D137 still governs how saves reach its branch.

### 4.6 Peek

`Space` on a queue row, or a click on a PR chip or a "Pull requests" row, opens the PR in the
peek popup (D101) with Overview's layout and the properties under the title. `2` or "Open
changes" goes to the page's Changes; `Enter` to its Overview.

## 5. The diff view: Changes

### 5.1 Layout, unified

```
┌──────────────────┬─────────────────────────────────────────────────────────────────────────────────────────────┐
│ sidebar          │ Pull requests › circular#412  [Overview│Changes 23]   GitHub  ⧉  ⋯  [Squash and merge│▾]  ◨ │
│                  ├─────────────────────────────────────────────────────────────────────────────────────────────┤
│                  │ base·v1·v2·[v3 ━━ v4 ━━ v5]  since your review ▾   [Exact│-b│-w]  [Unified│Split]  ◔ 7/23  ⌕ │
│                  ├────────────────────────┬────────────────────────────────────────────────────────────────────┤
│                  │ Filter files…          │ ▾ crates/circular-ui/src/views/changes.rs   M  +312 −0   ▸2  ☐ Viewed│
│                  │ ▾ crates/              │ ┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄ │
│                  │  ▾ circular-ui/src/    │  ⋯ Expand 40 lines ↑                         @@ impl ChangesView   │
│                  │    ☑ app.rs     +12 −3 │   88  88    fn toolbar(&self, cx: &App) -> Div {                   │
│                  │    ▾ views/            │   89     −      let mode = Mode::Unified;                          │
│                  │      ☐ changes.rs +312 │      89  +      let mode = Settings::get(cx).diff_mode;            │
│                  │      ◐ thread.rs ▸2    │   90  90        div().flex().child(selector(mode))                 │
│                  │      ☐ pull.rs  +201   │ ┌───────────────────────────────────────────────────────────────┐  │
│                  │  ▸ circular-types/ ··· │ │ ▪ alice · 20h                                    Resolve   ⋯  │  │
│                  │ ▾ plans/               │ │ Should this be remembered per repo instead?                   │  │
│                  │    ☐ 17-pr-review… +A  │ │ ▪ sphw · Pending                                              │  │
│                  │ ⊟ Cargo.lock  generated│ │ Per user: the width argument in decision 4.                   │  │
│                  │                        │ │ Reply…                                                        │  │
│                  │ 23 files · 7 viewed    │ └───────────────────────────────────────────────────────────────┘  │
│                  │                        │   91  91        …                                                  │
│                  │                        │ ▸ crates/circular-ui/src/app.rs  M +12 −3   ☑ Viewed   (folded)    │
│                  │                        │ ▾ Cargo.lock  generated · +1,204 −880          Load diff           │
│                  │                        │                                          Review · 2 comments ▴     │
└──────────────────┴────────────────────────┴────────────────────────────────────────────────────────────────────┘
```

### 5.2 Layout, split

```
│ ▾ crates/circular-ui/src/views/changes.rs   M  +14 −6   ▸1                                       ☐ Viewed │
│  ⋯ Expand 40 lines ↑                                                                @@ impl ChangesView   │
│   88    fn toolbar(&self, cx: &App) -> Div {    │   88    fn toolbar(&self, cx: &App) -> Div {             │
│   89 −      let mode = Mode::Unified;           │   89 +      let mode = Settings::get(cx).diff_mode;      │
│   90        div().flex().child(selector(mode))  │   90        div().flex().child(selector(mode))           │
│ ┌──────────────────────────────────────────────────────────────────────────────────────────────────────┐ │
│ │ (a thread card spans both sides; a left-side thread is drawn with a left-side marker)                 │ │
│ └──────────────────────────────────────────────────────────────────────────────────────────────────────┘ │
│  ▒▒ 120 ⇢ moved to line 400 ▒▒ (dimmed block)   │                                                     │
```

- The **toolbar** (one 36px row under the page bar): the revision strip (§5.6), the whitespace
  selector (Exact, Ignore changes `-b`, Ignore all `-w`), the Unified/Split selector, viewed
  progress (ring and `7/23`; amber when files changed since viewed), find (`⌕`), and a "…"
  display menu: show moves, wrap lines, show AI comments expanded, collapse viewed files.
- The **file tree** column (260px default, resizable, folds with `⇧[`), §5.3.
- The **diff** fills the rest: one scroll of every file, each starting with a sticky file
  header. Properties fold by default on Changes, remembered separately from Overview's
  (`changes_properties_collapsed`).

### 5.3 The file tree

- Folders are compressed when they hold one child, as `crates/circular-ui/src/`. Folders fold;
  a folder whose files are all viewed folds by default.
- Each file row: viewed box (`☐`, `☑`, or amber `◐` for "changed since viewed", GitHub's
  `DISMISSED`), name, status letter or tag (A, M, D, R with the old name on hover, "generated",
  "binary"), `+/−` in `SMALL`, and `▸n` unresolved threads. The current file (the one at the
  top of the diff) is tinted `selection_bg`.
- `Filter files…` narrows by fuzzy path; "Unviewed only" and "With threads" are toggles in its
  menu.
- A folder's right-click: Mark folder viewed (one aliased write, plan 16 §9.1), Unmark,
  Collapse all in the diff.
- `T` opens "Go to file", an `Inspector` over every path, centered.
- Over 3,000 files or `truncated`: a last row says "GitHub lists at most 3,000 files" with a
  link.

### 5.4 Rows

The diff is a list of rows built by `review::DiffRows` from the revision's files, the computed
diffs, the threads, the viewer and the display. The widget draws rows; it never computes diffs.

| Row | Height | What |
| --- | --- | --- |
| File header | 32, sticky | fold chevron, path (old → new for renames), status, `+/−`, threads, "Viewed" box, "…" (Open file on GitHub, Copy path, Comment on file, Collapse all others) |
| Notice | 32 | binary ("Binary file not shown"), too large ("Over 10 MiB: comment on the file only"), collapsed ("Generated", "Lockfile", "Large diff · 24,000 lines" with **Load diff**), "Renamed without changes", "Only whitespace changed" (under `-w`) |
| Fold | 24 | `⋯ Expand 20 lines ↑ ↓` or `Expand all 312 lines`, with the next hunk's enclosing scope (`@@ impl ChangesView`) right-aligned |
| Line | 20 | unified: old number, new number, sign, code; split: number and code per side |
| Moved | 20 | a line of a moved block, dimmed, with a gutter bar in the move color; its first line carries "moved from line 400 ↗" or "moved to line 120 ↗" |
| Thread | variable | a thread card (§6.1) |
| Composer | variable | the composer (§6.2) |

- **Colors** come from new theme slots (§10): added and removed backgrounds at low strength,
  stronger for intra-line words, a move color, and a neutral hatch for rebase lines.
- **Intra-line** words from `LineDiff::inline`, skipped by D156's cutoffs; the module may be
  given arborium's token boundaries (`inline_with`), so a change highlights whole identifiers.
- **Moves** (D156's minimum) are on by default and skip generated files. A click on "moved
  from line 400" scrolls there and flashes the block.
- **Rebase lines** (`InterdiffMode::RebaseConflict`): lines `rebase` names get the hatch and a
  gutter mark, "Changed by the rebase, not the author" on hover. A file header says "compared
  head to head: the rebase conflicted".
- **Whitespace modes** keep real line numbers (the module guarantees it).
- **Wrapping** is off by default. Long lines scroll sideways, per file, with a shared offset for
  the file's rows; in split each side scrolls on its own. "Wrap lines" turns it on, and rows
  then take their wrapped height.
- **Line height** is 20px at `TEXT`; the numbers' gutter fits the file's largest number.

### 5.5 Highlighting

- **Whole blobs, not hunks.** Each side's blob is highlighted once with plan 15's
  `Token::spans(language, text)`, cached by language and text, so context and expanded lines
  are coloured right and nothing is parsed twice. Spans are split per line for the rows.
- **The language comes from the path,** a table of extensions to plan 15's fence names (`rs` →
  rust, `tsx` → typescript, …). D147's list: Rust, TOML, JSON, YAML, Bash, Python, TypeScript,
  JavaScript, C, C++, Nix, Diff. Others draw plain.
- **Plain first, colour after.** Rows draw plain at once; spans arrive when the file nears the
  view and swap in. The font and sizes don't change, so nothing moves.
- **Cost.** A 2 KB block takes 0.4 ms (plan 15); a large file's parse is done in its own slice
  (§5.8). Files over 20,000 lines are never highlighted.

### 5.6 Revisions

The strip shows `base`, then `v1 … vN` from the PR's `PullRevision`s, each a chip in
`PILL_RADIUS` with a tooltip (kind, who pushed, when; "force push", "base changed",
"reconstructed"). The shown range is the chips between two handles, tinted.

- **Default range:** if you reviewed and the head has moved since, *since your review*: from the
  revision at your latest review's commit (plan 16 §7) to the head. Otherwise `base → head`.
- **A label** under the strip says what's shown: "Since your review (v3 → v5): 6 files", or
  "All changes".
- **Interdiff** (`from` is a revision) uses `Interdiff::new` per file; the file set is the
  union, and a file in only one revision shows against its merge-base blob (plan 16 §5.2).
  Files unchanged between the two revisions are listed in the tree, dimmed, under "Unchanged
  since v3", and left out of the diff.
- **Comments in an interdiff.** Comments go on the current head only (plan 16 §5.3). When the
  right end is the head, lines map directly. When it isn't, the gutter's comment affordance
  is hidden, and a note in the toolbar says "Comments go on the latest revision · Show v5".
- **A push while you read.** The strip gains `v6` with a short highlight and the label "New:
  v6 · Show"; the view doesn't move until you choose.
- `⇧V` opens the strip as a centered `Inspector` list: "Since your review", "All changes",
  then every pair from the head back, then "Custom…" (two picks).

### 5.7 Threads in the diff

- A thread on a line of the shown right side sits after that line (after its last line for a
  range, with the range's lines tinted while the card is hovered or focused). A left-side
  thread sits after its left line, with a left marker in split.
- **File threads** (`ThreadSubject::File`) sit under the file header.
- **Outdated threads** gather in an "Outdated · 3" fold under the file header. Each card shows
  its original lines as a small diff read from `original_commit` (`GET …/blob?commit=&path=`),
  with "Outdated" in its header, and its comments as usual.
- **In an interdiff**, threads are placed by mapping their line through the diff; a thread
  whose line isn't shown joins the file's fold.
- **Resolved threads** draw folded: "Resolved by bo · 3 comments", unfolding on click.
- **AI and bot threads** draw folded to one line (decision 13), unless a human replied.

### 5.8 Performance

Reviewers abandon slow tools (the survey's first pitfall). gpui draws to a canvas, so the
browser's find never worked here; the view has its own (§5.10).

| Target | Budget |
| --- | --- |
| Open a PR in the replica: header, properties, tree | same frame as the click |
| First diff rows of the files on screen | 150 ms after the first blob batch answers |
| Scrolling a 50,000-row diff | 60 fps: only visible rows are built and laid out |
| Unified ⇄ split | one frame: the rows are re-shaped, nothing recomputed |
| Whitespace mode change | the files on screen in 100 ms, the rest in the background |
| Fold or unfold a file | one frame |
| A 3,000-file PR | the tree is virtualized; diffs computed only as files near the view |

How:

- **Single-threaded wasm.** Diffs and highlights run on the foreground executor in slices of at
  most 8 ms, files on screen first, then the next ones in scroll order, then the rest. A
  slice never splits a file's diff; a file whose diff alone would exceed the slice is above
  the collapse threshold anyway (20,000 lines).
- **Caches** in `OpenPull`: blobs by oid (an LRU of decoded text capped at 64 MB, re-read from
  the server's immutable cache when evicted); diffs keyed by `(left oid, right oid,
  whitespace)`; spans by blob. A range change reuses every file whose blob pair didn't change.
- **Blobs** arrive by the NDJSON batch route (plan 16 §6.3) for files on screen, then in
  batches of 50 ahead of the scroll.
- **Rows** live in gpui's variable-height `list` (`ListState`), whose item count is the row
  count; heights are known for every row but cards and the composer, which measure once.
- **Row building** is incremental: folding a file or opening a composer splices that file's
  rows, not the whole list.

### 5.9 Selection, cursor and copying

- **The line cursor** is a 2px bar in the gutter and a faint row tint, lit only after keys move
  it (as the list's `lit`). `↑`/`↓` move it across lines, folds and cards; `⇧↑`/`⇧↓` extend a
  range, kept within one hunk when the comment is a line comment (GitHub's rule).
- **Mouse:** a click on a line number places the cursor; a drag down the numbers selects a
  range; the `+` on a hovered commentable line opens the composer for it (or the range).
- **Commentable lines** come from `Commentable` (plan 16 §5.3). On a line GitHub won't take, the
  `+` is replaced by a tooltip, "GitHub takes comments only near changes. Comment on the
  file?", which opens a file comment. If phase 0's spike finds any line commentable, the
  tooltip goes.
- **Copying code:** a drag across code selects text as metor-gpui's `selection` does, keyed by
  row index and offset, so the selection survives rows leaving the view; `⌘C` copies from the
  model, without numbers or signs.

### 5.10 Find

`⌘F` opens a find bar over the diff's top-right: a `TextField`, the match count, previous and
next (`⇧Enter`, `Enter`), case and "in shown files only". It searches the text of the shown
revisions, both sides, including folded context, and expands a fold to show a match. Matches
are highlighted in the rows; the current one is outlined.

### 5.11 Viewed files

- `V`, or the header's box, marks the file viewed: the box fills, the file folds to its
  header, and the cursor moves to the next unviewed file. `V` on a viewed file unmarks it.
- "Changed since viewed" (`DISMISSED`) files show amber in the tree and the header, unfolded.
- The toolbar's progress and the queue's column read the same `PullViewer`.
- A viewed file under `Load diff` stays collapsed; marking a collapsed file viewed is allowed.

### 5.12 Empty, loading and error states

- **No changes** in the range: "v3 and v5 are the same" or "No changes", with "Show all
  changes".
- **Blobs loading:** a file's rows draw as soon as its two blobs arrive; until then its header
  and a single "Loading…" row.
- **A blob that fails** (`blob_too_large`, 3026, or a network error): a notice row with the
  reason and "Retry"; the rest of the PR is unaffected.
- **An old revision GitHub has collected:** the strip's chip is struck through with "No
  longer on GitHub", and files whose blobs weren't cached say so.
- **No user token:** the diff reads; viewed marks and the composer say "Sign in again to
  review".

## 6. Commenting and reviewing

### 6.1 The thread card

A 6px card on `bg_secondary` across the diff's width, inset 8px:

- Each comment: avatar (rounded square), author, a "Pending" pill on your drafts (the draft
  colour, as `draft_mark`), an "AI" or "bot" pill for classified reviewers, relative time,
  "edited", and a "…" (Edit, Delete for your own; Copy link; Open on GitHub; Hide is GitHub's
  minimize, not in plan 16).
- The body is the editor's static element, with Markdown, code highlighting and suggestions
  (§6.3). Your own comment edits in place on click, as a description does, and saves
  `PATCH …/review/comments/{id}` on leaving.
- The card's footer: "Reply…" (an idle composer that is the editor's placeholder line, so
  starting a reply moves nothing), and Resolve or Unresolve.
- Resolved: one line, "Resolved by bo · 3 comments", unfolding on click.

### 6.2 The composer

- `Enter` on the cursor (or `+`) opens a composer under the line or range: a card with the
  editor, empty, focused. No title or box beyond the card; it's the same card a thread has, so
  the comment, once added, appears exactly where it was typed.
- **Leaving keeps the text (decision 7):** `⌘Enter`, `Escape` or a click elsewhere adds it to
  your review. An empty composer just closes. "Comment now" (`⇧⌘Enter`) posts a single
  comment. The two are buttons on the card's footer, "Add to review" first.
- **Replies** use the same composer in the card's footer, with the same rule: added to your
  review when you have, or start, one.
- **Overview's composer** posts conversation comments at once; it has no "Add to review".
- **Suggest** (`⌘⇧S` in the composer, or its footer button) inserts a ```` ```suggestion ````
  fence holding the selected lines from the head, caret inside.
- **Starting a review on an old commit.** If your pending review is on an older commit than the
  head (plan 16 §9.2), the composer's footer says "Your review is on v4; v5 was pushed" with
  "Discard review and start on v5".

### 6.3 Suggested changes

- **Rendering.** A suggestion block draws as a small diff inside the comment: the thread's
  head lines removed, the suggestion's lines added, highlighted like the file.
- **Applying** (plan 16 phase 5): each suggestion has a checkbox, "Add to batch", for users
  whose `PullViewer.can` allows it. Checking one shows a tray in the toolbar, "3 suggestions ·
  Apply". Apply opens a centered `Inspector` page: the commit message (a text row defaulting to
  "Apply suggestions from code review"), the list of files, and "Commit to `sphw/diff-view`".
  The client previews with `Suggestion::apply` before sending.
- **Refusals shown before trying:** outdated threads (unchecked and disabled, "Outdated"),
  overlapping suggestions (the second disabled, "Overlaps the one above"), a fork you can't
  push to (the tray says why), a head that moved (§7.3's flow).
- **After applying,** the threads resolve, a new revision appears in the strip, and a toast
  names the commit.

### 6.4 The pending review and submit

- **The pill** sits in the bottom-right corner on both views while you have a pending review or
  a draft being typed: "Review · 4 comments". The live editor's draft pill stacks above it when
  both show.
- **The submit card** (`⇧R` or a click) opens above the pill, 480px wide:
  - a verdict selector: Comment, Approve, Request changes (Approve and Request changes disabled
    on your own PR, as GitHub refuses them; the tooltip says so);
  - the summary in the editor, single-user, kept in your `PullViewer.pending.body` once typed
    (it is the pending review's body);
  - the drafts, one line each (path:line and first words), each jumping to its card;
  - Submit (`⌘Enter`) and "…" (Discard review: an Inspector confirm row naming the count of
    drafts, since this deletes text from GitHub).
- **With no drafts,** `⇧R` opens the same card to approve or comment with only a summary.
- **Approve from the keyboard:** `⇧R`, then `→` on the selector, then `⌘Enter`. Graphite-style
  verbs aren't added (decision 9).

### 6.5 Resolve

`X` on a focused thread (or its button) resolves or unresolves. The card folds at once.

## 7. Merging

### 7.1 The merge button

A split button in the page bar, `CONTROL_HEIGHT`, `CONTROL_RADIUS`: the primary label is the
last method you used in this repo, the chevron opens an `Inspector` anchored under it (centered
for `⇧M`).

| PR state | Primary | Menu |
| --- | --- | --- |
| Draft, yours | Ready for review | — |
| Clean, no queue | Squash and merge (last used) | Merge commit, Squash and merge, Rebase and merge; Enable auto-merge |
| Blocked (checks pending) | Enable auto-merge | the methods, disabled with the reason; "Merge without waiting" if `can` allows bypass |
| Blocked (reviews, failing checks) | Merge (disabled, reason on hover) | Enable auto-merge; bypass as above, in the failure tone |
| Queue required | Add to merge queue | Jump the queue (if allowed); Enable auto-merge |
| In the queue | Queued 2nd · ETA 14m | Remove from queue |
| Auto-merge on | Auto-merge: squash | Disable auto-merge |
| Conflicting | Has conflicts | Open on GitHub to resolve |
| Merged, closed | — (hidden) | — |

- **Allowed methods** come from the repo's settings (merge commit, squash, rebase allowed),
  which plan 16 doesn't sync yet (gap-fill 4).
- **Squash and merge commit** ask for the commit message: the menu's next page has the
  headline and body as text rows (GitHub's defaults prefilled), and "Confirm squash and merge".
- **Stacked PRs:** auto-merge offers "Include the stack below" (`include_stack`).

### 7.2 Showing it at once

- Merge: the state badge turns "Merging…" and the button disables, until the refetch shows
  merged. Enqueue: "Queued" with no position until the queue refetch gives one. Auto-merge:
  the button shows it on.

### 7.3 "The PR changed"

Every merge, enqueue and suggestion apply sends the head the user is looking at as
`expected_head`.

- On `pull_head_moved` (3024), the merge card on Overview and a popup under the button say
  "v6 was pushed while you looked" with the files it changed and **Review v5 → v6** (opens
  Changes with that range) and **Merge v6 anyway** (sends the new head). Nothing is retried
  silently.
- `merge_refused` (4018) shows GitHub's message in the merge card and a toast.

## 8. Writes, shown at once (D103)

Every write goes through `Pending` with plan 16 §9.7's operations.

| Write | Shown at once | On failure |
| --- | --- | --- |
| Viewed / unviewed | box, fold, progress, queue column | box reverts; toast "Couldn't mark viewed: …" |
| Add to review (thread) | the card with "Pending" | the card stays as an unsent composer with your text and the error under it; Retry |
| Comment now, reply | the card, unmarked | as above |
| Edit a comment | the new text | the editor reopens with your text and the error |
| Delete a comment or draft | gone | back, toast |
| Submit review | the review in Activity, the pill gone, reviewer state updated | the pill and card return with summary and verdict; toast |
| Discard review | drafts gone | back, toast |
| Resolve / unresolve | folded or unfolded | reverts, toast |
| Reviewers | added or removed in the column and the queue | reverts, toast naming who |
| Title, labels, assignees, milestone, draft, close, reopen | `PullPatch` overlay | reverts, toast |
| Body | the new text, editor closed | `edit_conflict`: reopens with GitHub's text beside yours (D103) |
| Merge, enqueue, auto-merge | §7.2 | §7.3; otherwise reverts with GitHub's message |
| Apply suggestions | the threads resolved, "Applying…" in the tray | threads unresolve; the tray says why (`thread_outdated`, `head_not_writable`, `suggestion_invalid`) |
| Conversation comment | the card in Activity | the composer gets the text back |

Text that failed to send stays in its composer, and the composer keeps unsent text in
`sessionStorage` per PR and line until it sends, so a reload can't lose it (gap-fill 6).

## 9. Keys and the palette

### 9.1 Bindings

Two new scopes, `Scope::Pull` (Overview and peek) and `Scope::Changes`, plus `Scope::Pulls`
for the queue. Global keys stay global.

| Keys | Scope | Action |
| --- | --- | --- |
| `G` `P` | Global (chord) | Pull requests |
| `J`/`K`, `↑`/`↓` | Pulls | next, previous PR |
| `Enter`, `Space` | Pulls | open, peek |
| `1` `2` `3` | Pulls | Open, For me, Merged |
| `/` | Pulls | filter |
| `1` `2` | Pull, Changes | Overview, Changes |
| `E` | Pull | edit the body |
| `R` | Pull, Changes | reviewers |
| `A`, `L` | Pull | assignees, labels |
| `⇧J`/`⇧K` | Pull, Changes | down, up the stack |
| `⇧M` | Pull, Changes | merge menu |
| `⇧R` | Pull, Changes | submit review card |
| `↑`/`↓` | Changes | line cursor |
| `⇧↑`/`⇧↓` | Changes | extend the range |
| `J`/`K` | Changes | next, previous change (hunk), across files |
| `N`/`P` | Changes | next, previous file |
| `⇧N`/`⇧P` | Changes | next, previous unresolved thread |
| `Enter` | Changes | comment on the line or range; on a thread, reply |
| `X` | Changes | resolve or unresolve the thread |
| `V` | Changes | viewed, then the next unviewed file |
| `O` | Changes | fold or unfold the file |
| `T` | Changes | go to file |
| `S` | Changes | unified or split |
| `W` | Changes | next whitespace mode |
| `⇧V` | Changes | revision menu |
| `⇧[` | Changes | fold the file tree |
| `⌘F` | Changes | find |
| `Escape` | Changes | clear the range; close find |

`keys.rs`'s `no_binding_is_shadowed` test covers the new scopes, and the `?` sheet and the
palette read them as today.

### 9.2 The palette

On a PR: Open changes, Submit review…, Mark all viewed, Request reviewers…, Merge…, Enable
auto-merge, Copy branch name, Open on GitHub, Convert to draft, Close. Navigation gains
"Pull requests". Typing `repo#412` or a pasted PR URL jumps (§2.3). Once plan 16 phase 6 lands, PR
hits join issue and document hits with their state badge.

## 10. New widgets and theme (metor-gpui, `sphw/circular-widgets`)

Generic, with gallery entries, shared with metor-ci (D98). metor-gpui can't depend on
`circular-types`, so the diff widget takes its own plain row data.

| Widget | What it is |
| --- | --- |
| `diff::DiffView` | The virtualized diff: a delegate supplies rows (file header, notice, fold, line, moved line, block), each line with numbers, a kind, the text, token spans and intra-line ranges; unified and split layouts of the same rows; sticky headers; per-file horizontal scroll; the gutter cursor and range selection; text selection by model position; host-drawn blocks for cards and composers; find highlights. metor-ci can show a job's config diff with it. |
| `path_tree::PathTree` | A virtualized tree of paths: compressed folders, fold state, a leading slot (check box), trailing slots (counts, tags), fuzzy filter, keyboard. The Docs tree can move onto it later. |
| `button::SplitButton` | A primary action and a chevron that opens a menu, in `CONTROL_HEIGHT` and `CONTROL_RADIUS`. |
| `FindBar` | A small find field with count, previous and next, for any virtualized view (metor-ci's logs too). |
| Revision strip | `Switch::choice` can't hold a range, so a `RangeStrip`: chips with two handles and a tinted span. |
| Icons | `PullRequest`, `PullDraft`, `Merge`, `Branch`, `Commit`, `Comment`, `Eye` (viewed), `FileAdded`, `FileRemoved`, `FileRenamed`, `ExternalLink`, `Copy` (plan 07 noted the last two are missing). |
| Theme | `diff_added_bg`, `diff_removed_bg`, `diff_added_word`, `diff_removed_word`, `diff_moved`, `diff_rebase`, in both themes, checked for contrast against `inserted` and `deleted` syntax colours. |

In `circular-ui`: the thread card and composer (`views::thread`, reused by plan 11), the
pending pill and submit card, the merge card, the stack strip, the reviewer column. The editor,
`Inspector`, `Table`, `selector`, `progress_pill`, `Avatar`, `Toast` and `Banner` are reused
as they are.

## 11. Phases

Aligned with plan 16 §13. Each ships on its own.

| UI phase | After backend | What ships |
| --- | --- | --- |
| A. Read | 1 (read-only sync) | Routes, sidebar item and count, `G P`; the queue without the Viewed column; Overview read-only (title, body static, byline, stack strip, merge status card as text, Activity with reviews and conversation comments, review threads as read-only cards); the properties column (reviewers, checks, closes, labels) read-only; peek; the issue page's Pull requests section and the PR chip; pasted URLs and links; `PathTree`, the icons. Conversation comments post if `Comment.subject` routes land in phase 1. |
| B. Diff | 2 (revisions, blobs, diffs) | `DiffView`, the theme slots, Changes with the tree, unified and split, highlighting, intra-line, moves, whitespace, expand context, Load diff, the revision strip and interdiff, outdated and resolved threads in place (read-only), find, the line cursor and keys. Performance targets checked here. |
| C. Review | 3 (per-user state, review writes) | Viewed marks and progress (toolbar and queue), the composer and Add to review, replies, edits, deletes, resolve, the pending pill and submit card, suggestion authoring (it's only text), reviewers picker, title and body editing, draft and ready, close and reopen, `PullPatch` pickers, the sign-in banner for a missing token. |
| D. AI | 4 (classification) | AI and bot pills, folded threads, the AI group under Reviewers, the display toggle. |
| E. Merge | 5 (merge, suggestions) | The merge button and menus, queue and auto-merge, "the PR changed", applying suggestions with the tray. |
| F. Search | 6 (search) | PR hits in the palette and the queue's text search. |

## 12. Tests

- **`review.rs`** (native): sections, the tree, `DiffRows` for every file kind, thread
  placement (line, range, left, file, outdated, interdiff), navigation, the default range, and
  comment mapping from an interdiff.
- **`route.rs`** and **`keys.rs`:** round trips, issue ⇄ pull redirects, GitHub PR URLs; the
  new scopes unshadowed.
- **`ui` suite** (`db_ui_pulls_`, against `FakeGitHub`): queue sections; open, switch views,
  first rows; `V` updates the queue's progress; a draft shows Pending at once and survives a
  reconnect; submit reaches another member; a failed write rolls back; a moved head shows the
  "changed" flow.
- **metor-gpui:** `DiffView` gallery entries and a scroll bench at 50,000 rows, native and
  wasm; `PathTree` tests.

## 13. Decision-log rows

Proposed for `00-overview.md` once the user settles them.

| # | Topic | Proposed decision |
|---|-------|----------|
| D164 | Where PRs live | **A general Pull requests view** at `/{slug}/pulls`, `G P`: every open PR with the list's filters, quick filters for the ones to review, and a For me tab; a count of open requests for you beside the sidebar item; PR pages at `/{slug}/pull/{owner}/{repo}/{n}[/changes]`. |
| D165 | Review queue | **For me, a sectioned inbox of fixed queries** (requested, changes requested on yours, approved, waiting, reviewed by you, drafts, merged), **a tab of the Pull requests view** beside Open and Merged. No attention set (D157). |
| D166 | PR page | **Overview and Changes views of one page,** sharing the header and the issue page's properties column (reviewers, checks, closing issues), which folds by default on Changes. |
| D167 | Diff layout | **Unified by default,** split with `S`, remembered per user. |
| D168 | File navigation | **A file tree with compressed folders and viewed marks,** plus "go to file" (`T`). |
| D169 | Comments in the diff | **Inline cards** across the diff's width; outdated threads gather under their file header with their original code. |
| D170 | New comments | **Drafts by default in Changes:** leaving a composer adds it to the pending review; "Comment now" is `⇧⌘Enter`. Overview's conversation comments post at once. |
| D171 | Submitting | **A pending-review pill** opening a submit card: verdict selector, Markdown summary, drafts list. |
| D172 | Review keys | **Single keys over a line cursor:** `J`/`K` changes, `N`/`P` files, `⇧N`/`⇧P` threads, `Enter` comment, `V` viewed, `X` resolve, `⇧R` submit. |
| D173 | PRs in issue lists | **Not as rows.** Issue rows, cards and pages show the PRs that close them. |
| D174 | Revision picker | **A revision strip** (`base · v1 … vN`) with a range, defaulting to since your last review; `⇧V` for a menu. |
| D175 | PR body editing | **The description's editor, single-user,** saved through `PullPatch` with a base; conflicts as D103's. |
| D176 | AI comments | **Folded to one line per thread,** unfolded when a human replied or by a display toggle. |
| D177 | Merge control | **A split merge button in the header** on both views, plus a merge-status card on Overview. |
| D178 | Review widgets | **`DiffView`, `PathTree`, `SplitButton`, `FindBar`, `RangeStrip`, diff theme slots and review icons go into metor-gpui** on `sphw/circular-widgets`. |

## Gap-fills (flag any you disagree with)

1. **One scroll of all files** with sticky headers, not file-at-a-time. Viewed files fold to
   their header, so the scroll shortens as a review goes.
2. **Two more query filters,** `reviewed-by:` and `involves:` (author, assignee, requested or
   reviewed), evaluated on the replica like plan 16 §6.4's. A small `circular_types::query`
   addition.
3. **No marking or bulk PR edits** in the queue yet; plan 16 §9.8's job comes when they do.
4. **Repo merge settings are needed:** `mergeCommitAllowed`, `squashMergeAllowed`,
   `rebaseMergeAllowed` and whether a merge queue is required. A small addition to the `Repo`
   kind's refetch, flagged back to plan 16.
5. **No commit-by-commit view.** Revisions are the unit; commits aren't modelled (plan 16
   decision 7(c) left range-diff for later).
6. **Unsent composer text is kept in `sessionStorage`** per PR, path and line until it sends,
   so a reload or a failed send never loses it. It is the browser's, not the server's, so the
   storage rules hold.
7. **The merge method is remembered per repo** in `localStorage`, as display options are.
8. **Line rows are 20px** at `TEXT`; file headers and notices 32px; folds 24px.
9. **Generated and lockfiles collapse** behind "Load diff" (D156) and don't count against
   viewed progress until opened; marking one viewed counts it.
10. **The sidebar count** is "requested and not reviewed since the request", GitHub's notion,
    not an attention set.
11. **Stack members outside the replica** show as muted `#n` links to GitHub.
12. **Hide (minimize) a comment** isn't offered; plan 16 has no route for it.

## Risks and open questions

- **`DiffView` is the largest widget yet.** gpui's `list` handles variable heights, but sticky
  headers, per-file horizontal scroll and selection across virtualized rows are new. Build it
  first, behind its gallery bench, before Changes depends on it.
- **Highlighting cost on big files.** arborium parses whole blobs; a 15,000-line file may take
  tens of milliseconds in wasm, a frame drop if not sliced. Measure in phase B; the fallback is
  plain text above a size.
- **Commentable lines.** If phase 0 finds GitHub accepts any line, §5.9's tooltip goes; if
  GitHub's hunks and ours differ more than expected, more lines fall back to file comments.
- **Pending reviews across clients.** A draft added on github.com appears in Circular only on
  the next viewer read (plan 16's risk); the pill may undercount for up to 15 minutes.
- **Approve on your own PR** and similar GitHub refusals depend on `viewerCan*` fields plan 16
  mirrors; any that aren't mirrored show only as errors after trying.
- **Find without the browser** covers the diff only, not Overview; Overview is short enough to
  scroll, but a general find for every page is a later shell feature.

## Implementation notes (phase A)

Phase A (Read) landed in `circular-ui`: `review` (the pure core), `views::pull` (the page and
peek) and `views::pulls` (the view), with routes, keys, the sidebar item, the `G P` chord, the
palette, the issue page's section and the PR chip. Small choices made along the way:

1. **Requested means an outstanding request.** The Requested chip and For me's first section
   use `reviewer:@me` without `review:requested`. `review:` reads GitHub's review decision,
   which repositories without required reviews never set, so the plan's query would show
   nothing there. Team requests don't count yet: the replica doesn't know members' teams.
2. **Quick filters live in the route's `q`**, not in Settings, so Back undoes them and a link
   carries them. The chips aren't shown on For me, whose sections are fixed queries.
3. **The view's free text matches titles in the page.** `QueryBar::local` skips the server's
   search, which doesn't index pull requests until plan 16 phase 6; the words match
   `repo#n title`, ignoring case.
4. **Enter opens Overview.** The Changes tab (`2`, or the header's selector) shows a placeholder
   with the file counts and a link to GitHub's files until phase B.
5. **Bodies, reviews and comments draw through `Editor::idle_element`**, so a plain click
   follows a link. One `LinkHandler` (`views::pull::link_handler`) sends GitHub links to issues
   and pull requests the replica holds to their pages; the issue description and documents
   use the same `review::github_route`.
6. **The composer** posts on ⌘Enter and when a click leaves it with text; Escape leaves it and
   keeps the text unposted. A posted comment shows at once as a dimmed card; a failure puts
   the text back and says why in a toast.
7. **The PR peek is its own popup** (`Root::pull_peek`), laid out as the page. Opening an
   issue's peek closes it and the other way round. PR chips on rows and cards, and rows in the
   issue page's Pull requests section, peek through the deferred `app::peek_pull`.
8. **A pull request that leaves the replica** stays on its page as it last was, under a banner.
   One the replica never held shows "isn't in this workspace's review repos" with a GitHub
   button.
9. **Viewers are counted** in `WorkspaceState`: the first view of a pull request sends
   `OpenPull` and reads the detail; the last to close sends `ClosePull` and forgets the
   detail. The page and a peek of the same pull request share one open.
10. **`Watch` resends opened pull requests on reconnect.** Its `track` now records
    `OpenPull`/`ClosePull` frames sent through the outbox, as it did for joins: the one
    change outside `circular-ui`.
11. **Closes rows navigate to the issue** rather than peek it, since the PR may itself be in
    the peek.
12. **`Prop::Pull`** ("Pull requests") is the hideable display property for the PR chip, in the
    list's title cell (so also the table) and the board card's key row. The chip shows only
    open pull requests.
13. **Checks** read `pull_checks` once when the view opens; failing first, then pending, then
    passing, by name.
14. **metor-gpui** is pinned at `fc38a1f4` (`sphw/circular-widgets`) for the pull request icons.

Not yet: the Viewed column (phase B), team membership for "requested of my team", and the
palette's list of every pull request by title (only `repo#n` and pasted URLs jump).

## Implementation notes (phase B)

Phase B (Diff) landed as `views::changes` (the view) over `review::changes` (its pure core:
ranges, the files a range compares, each file's rows, thread placement, navigation, find).
Small choices made along the way:

1. **Caches live in the Changes view,** not in `OpenPull` on `WorkspaceState`: blobs by oid,
   `commit:path` lookups, highlighting by blob and diffs by blobs and whitespace mode. The view
   lives as long as the page, so switching to Overview and back reuses them; a range change
   reuses every file whose blobs didn't change. No LRU cap yet (§5.8's 64 MB).
2. **Diff order is the tree's order** (folders first, then by name, `review::changes::tree_order`),
   so `N`/`P`, the tree and the scroll agree.
3. **Work is sliced** on the foreground executor: blobs come by `blobs_each`, the files at and
   below the top first (8 files in the first batch, then 50 oids a batch); diffs run in slices of
   at most 8 ms with a 1 ms timer between them, so the browser draws; files near the view are
   highlighted after their diff, others only when the view nears them. Rows draw plain, then
   colour, with the same row count, so nothing moves. A slice never splits one file's diff:
   measured natively, a 15,000-line file with 2,000 changed blocks takes about 170 ms to diff
   and 130 ms to highlight in release, which is a frame drop in wasm (see Not yet).
4. **Splices are per file run:** a file's rows are rebuilt and spliced into `DiffView` by the
   range of files that changed, keeping the scroll and measured heights. Building 17,000 rows
   took 2.6 ms and laying them out 0.2 ms natively.
5. **A push while reading doesn't move the view.** The range resolves once; later revisions show
   as fresh chips and "New: vN · Show". A revision in the shown range that changes in place (a
   base change) rebuilds it.
6. **Threads not on shown lines** gather with outdated ones in one notice under the header,
   "Outdated · 2, not on the lines shown · 1", with Show/Hide. Right-side threads place only
   when the range ends at the head; left-side ones only when it is also not an interdiff (they
   anchor to the head's merge base). A thread whose line lies in folded context joins the fold
   rather than expanding it. Resolved cards fold to "Resolved by bo · 3 comments".
7. **Outdated cards say where they were written** ("path · line 12 of abc1234") instead of
   showing the original lines read from `original_commit`; that read waits for phase C.
8. **Interdiff blobs a revision doesn't list** are its merge base's: the other revision's
   `base_blob` when the merge bases agree, else `blob_at(merge_base, path)`, and a refused
   lookup reads as the file being absent. Interdiff counts in headers and the tree come from the
   computed diff; files listed by both revisions with the same blobs are dimmed in the tree and
   left out of the diff, and the tree's footer counts them.
9. **Settings** gain `diff_split`, `diff_wrap`, `diff_moves`, `changes_tree_collapsed` and
   `changes_properties_collapsed` (true by default, so properties fold on Changes). Whitespace
   mode is per view, not remembered.
10. **Keys:** a `Scope::Changes`, checked before `Scope::Pull`. `↑`/`↓` (with `⇧` to extend)
    drive the cursor from the root too; `{` folds the tree (gpui on the web reports `⇧[` as `{`;
    natively the global `[` takes it). The root passes keys on when Changes' diff or tree has
    focus, as it does for the timeline's plot. `DiffView` gained `set_cursor` (metor-gpui
    `46eaf5ab`) so `J`/`K`/`N`/`P`/`⇧N`/`⇧P` light the cursor as the arrows do.
11. **The route follows the cursor:** `file=` and `line=` are written (replacing history) on
    cursor moves, file picks and range picks; a route's line is reached once its file is diffed,
    expanding the fold that hides it.
12. **Tabs** are expanded to 4 columns in the rows, with token, word and find ranges mapped.
13. **Comment `+`s are off** (`commentable: false`) until the composer lands in phase C.

Not yet: the original-lines snippet of outdated cards; find across folded context; "Unchanged
since vN" as its own tree group; a resizable tree; the rebase-conflict header note; the blob
LRU; splitting a huge file's diff or highlight across slices (or folding files by changed-block
count); AI folding (phase D). No visual pass was possible in this environment (no browser or
display), and the 50,000-row scroll wasn't measured on screen.

## Implementation notes (phase C)

1. **Pure core in `review::thread`:** comment mapping (`comment_at`, `Mapping`), the
   suggestion fence, pill counts and the drafts list, viewed progress, the cards (`cards`, which
   joins the replica's threads with the `Pending` overlay, the caller's drafts and local comment
   edits), and the composer's send rule (`Send::of`). Unit tests cover each. `review::changes`
   gained `RowRef::Composer` and per-line `commentable`, from GitHub's hunks through
   `Commentable` and the range's mapping.
2. **Mapping to the head:** comments go on the head only. A range that ends on an older
   revision offers no `+`; Enter there toasts and the toolbar says "Comments go on the latest
   revision · Show vN". In an interdiff the new side maps (it is the head) and the old side does
   not. A line or range outside GitHub's hunks opens a file comment with a note saying why, and
   a `line_not_commentable` refusal (CIR-1024) reopens the composer as a file comment, keeping
   the text.
3. **The composer** (`views::thread::Composer`) is the live Markdown editor, single-user. One is
   open at a time in Changes: a new thread sits as a row after its line and threads (or under the
   file header), a reply or an edit sits inside its card. Opening another leaves the first,
   which sends it. ⌘Enter, Escape and a click elsewhere add to the review (D170); ⇧⌘Enter and
   the button post at once; ⌘⇧S or "Suggest" inserts a `suggestion` fence of the head's lines.
   Unsent text is kept in `sessionStorage`, keyed by the thread, reply or comment, until it sends.
   A failure reopens the composer with the text and "Not sent: …"; if another composer is open
   by then, a toast says so and the text stays kept.
4. **"Comment now" on a new thread** has no route of its own (GitHub posts a lone thread by
   submitting a review). With no pending review it sends the draft and then submits it as a
   Comment review with no body; with drafts pending it is not offered, since submitting would
   take them too. Replies post at once with `NewReply { pending: false }`.
5. **Editing and deleting one's own review comments** use `edit_review_comment` and
   `delete_review_comment`, which aren't `PullEdit`s, so `WorkspaceState::comment_edits` holds
   them as an overlay of its own: the card shows the new text (or drops the comment) at once,
   and the entry goes when the answer lands or rolls back on failure. No client change.
6. **The submit card's summary** is kept on this side (and in `sessionStorage`) until Submit,
   seeded once from the pending review's body: the API has no route to update a pending review's
   body. The verdict is Comment only on one's own pull request. A failed submit reopens the card
   with the verdict, summary and drafts. The "…" menu discards, naming the draft count.
7. **Viewed marks:** `V` toggles the cursor's file and, when it marked one, moves to the next
   unviewed file's header (wrapping). Marked files fold to their header; files already viewed
   fold once when a range is shown and the viewer is known. Header and tree boxes are empty,
   checked, or amber for "changed since viewed" (GitHub's `DISMISSED`). A folder's context menu
   marks or unmarks every file under it in one write. The Changes toolbar shows the progress
   ring with the count of changed-since files in amber. The queue's Viewed column (a new
   `PullProp`) reads the replica's viewer, so it shows only for pull requests opened since
   sign-in; opening a pull request now also reads the viewer.
8. **Overview editing:** the title edits in place as the issue page's, and Escape saves too. The
   body edits in place in the same editor that draws it, single-user, from the text shown as
   its base; a click-away, Escape or ⌘Enter saves. An `edit_conflict` (D89) shows a card with
   "Yours" beside "GitHub's" and "Use GitHub's" or "Keep mine" (which saves again against
   GitHub's text). Title and body show through `Pending::pull`, so a save shows at once.
9. **State and properties:** the header's "…" offers Ready for review or Convert to draft,
   Close or Reopen, Copy branch name and Open on GitHub; the author of a draft also gets a
   "Ready for review" button. Reviewers, Assignees, Labels and Milestone (now always listed)
   have a `+` that opens an Inspector at the click; `R`, `A` and `L` open them centered.
   Reviewers write `ReviewersEdit`, the rest `PullPatch`. Teams in the picker are the
   workspace's member and admin teams plus any team already requested on a pull request: teams
   aren't mirrored.
10. **A missing user token** (`user_token_missing`, 401) no longer reaches `Session::expire`,
    which signs out on any 401. `WorkspaceState::token_missing` is set instead, from the viewer
    read or any write, and a banner on the queue and the pull request page signs in again.
11. **Keys:** `Enter` (comment or reply), `V` and `X` in Changes; `⇧R` (submit card), `R`, `E`,
    `A` and `L` on a pull request.
12. **Tests:** `db_ui_pulls_review` drafts from `Enter`, checks the Pending card before and after
    a reconnect, marks a file viewed and reads the queue's progress, submits from `⇧R` and reads
    the review back as another member, then rolls back a refused write.

Not yet: the original-lines snippet of outdated cards; a reply composer's Suggest (only new
threads fence lines); applying suggestions (phase D); a thread's own "…" (copy link, open on
GitHub) apart from its comments'; drafts on an interdiff's old side. No visual pass was possible
in this environment.

## Implementation notes (phases D–F)

1. **Folding (D176):** `review::thread::Fold` decides a thread or Overview entry. A thread
   opened by a bot or an AI reviewer folds to one line ("coderabbitai · 2 comments · first
   words") with a `bot` or `AI` pill, until a person replies. GitHub-minimized comments fold
   with their reason ("Hidden as off topic") even after a human reply. Resolved threads fold as
   before. The remembered toggle "Show AI comments expanded" (`Settings::ai_expanded`, in the
   Changes Display menu and the page's "…") opens bot threads too. Overview folds each review
   or comment entry on its own, and an unfolded one can be folded again.
2. **Reviewers:** the properties column lists people and teams first. Bots and AI reviewers
   come after them under an "AI" subheading, with a `bot` tag on bots and "n comments" when
   they have commented.
3. **Review settings:** workspace settings has a "Pull-request review" section with the switch,
   a toggle per repository, "Closed for N days" and an "AI reviewers" field. The field takes
   commas, spaces or new lines, strips `@` and `[bot]`, and drops repeats ignoring case. Both
   numbers are checked on Save, as the other General fields are.
4. **Merge button (D177):** `review::merge::MergeControl::of` is the §7.1 table:
   - Merged or closed hides the button. A merge in flight shows "Merging…".
   - The author's draft shows "Ready for review". Others see it greyed with the reason.
   - A queued pull request shows "Queued 2nd · ETA 14m" with Remove from queue. Auto-merge on
     shows "Auto-merge: squash" with Disable.
   - Conflicts show "Has conflicts" with Open on GitHub.
   - `queue_required` gives Add to merge queue, plus Jump for admins and Enable auto-merge.
   - Clean, unstable, has-hooks or unknown gives the method, chosen from `merge_methods` (all
     three when empty). The default is the last method used in that repository
     (`Settings::merge_methods`), else squash.
   - Blocked with only pending checks offers Enable auto-merge. The methods are greyed "Waiting
     for checks", admins get "Merge without waiting", and above a stack's bottom layer "with the
     stack below" is offered.
   - Otherwise the button is greyed with the blocker ("Checks are failing", "Changes were
     requested", …).

   `views::merge::MergeBar` sits in the page bar on Overview and Changes alike, with `⇧M` for
   its menu. Squash and merge commits open a centered page first: Headline (GitHub's default),
   Body, Confirm (`menu::open_rows`, new). The merge card shows "Merging…" through
   `Pending::merging`.
5. **The PR changed (§7.3):** `pull_head_moved` keeps `MergeIssue::Moved`. A popup under the
   button and lines in the merge card say "v3 was pushed while you looked". They list the files
   whose head blobs differ between the two revisions and offer "Review v2 → v3" (Changes with
   that range) and "Merge v3 anyway" (the same request against the new head). The server's
   refetch doesn't record the new revision, which comes with the webhook. Until it does, the
   headline names the commit, and the file list fills in when the revision arrives.
   `merge_refused` shows "GitHub refused: …" in the card and a toast.
6. **Suggestion tray (§6.3):** each comment holding a suggestion gets an "Apply" box when
   `viewer.can.apply_suggestions`. `review::suggest` holds the rules:
   - A box is greyed, with the reason as its tooltip, for an outdated thread, the old side, a
     file-level comment, several fences in one comment, or a draft.
   - Once one is picked, another of its thread is greyed "Its thread has one in the batch", and
     one on lines that overlap it "Overlaps one in the batch".

   The toolbar shows "N suggestions · Apply", or "Applying…" through `Pending::applying`.
   Apply reads any head blobs the preview needs and opens a centered page. It holds the commit
   message (GitHub's default headline), each file's "+a −r · n" from `Suggestion::apply` run
   here, and "Commit to {branch}". The commit row is left out when a file can't be applied.
   Errors stay in the tray: `head_not_writable` ("You can't push to …"), `thread_outdated`,
   and a moved head.
7. **Search (F):** the palette lists pull requests by title, tagged `repo#n`, after issues. The
   Pull requests bar is now `QueryBar::pulls`: its words go to the server as `is:pr {words}`.
   Until the server answers, the local title match is shown; then the hits replace it. A
   `repo#n` or `#n` key still matches locally.
8. **Outdated cards** read their original lines from `original_commit` (`blob_at`, then the
   blob) once each, and show three lines of context around the thread's lines.
9. **Suggest in replies:** a reply composer offers Suggest when the thread is on the head's
   right side and not outdated, fencing the thread's lines.
10. **Large files:** a plain diff over 3,000 lines runs in steps across slices:
    - the line diff, in one step;
    - word diffs, 256 diff steps at a time;
    - moved blocks, skipped over 5,000 lines;
    - the rows.

    Highlighting a blob over 3,000 lines runs in steps of about 300 lines, each ending at an
    unindented line. A test checks that the result equals highlighting the file whole on a
    Rust file. The line diff of one very large file is still a single step, and interdiffs run
    whole. The slice budget is still 8 ms.
11. **Cache caps:**
    - Blobs: 64 MiB of text.
    - Diffs: 256, dropping only those no file shows.
    - Highlights: 500,000 lines.

    Each cache drops its oldest entries first, never one the current range uses.
12. **Interdiffs:**
    - Unchanged files are listed in the tree under a folded "Unchanged since vN" folder. It
      sorts first, as `PathTree` orders folders by name. Pinning it last needs a `PathTree`
      option.
    - A file whose rebase conflicted gets a notice above its lines.
13. **`⇧[`:** Changes binds both `{` (web) and `[` with Shift (native). The root asks Changes
    first for that key, before the global `[`.
14. **Tests:**
    - Pure: folding, merge-control states (methods, queue, auto-merge, blockers, moved files),
      tray selection and preview, AI logins, highlight steps, the rebase note.
    - `db_ui_pulls_merge_and_find`: the palette opens a pull request by title, and the Pull
      requests view finds one by a word only in its body through the server. Then a push the
      page hasn't seen refuses the merge, the changed flow lists the file once the webhook
      lands, and "Merge anyway" merges it.

Not yet:
- a trailing "Unchanged" folder;
- a tray preview that shows the changed lines, not just counts;
- Overview's merge card showing the queue's ETA beside the button's;
- no visual pass was possible in this environment.

## Implementation notes (after use)

- **Outdated drafts.** A pending comment GitHub can no longer place (`line: null`, or
  `outdated`) once passed for a comment on the whole file. The viewer query now reads its
  `originalLine`, `originalStartLine`, `outdated` and `originalCommit`; `PendingThread` keeps the
  original lines with `outdated` and `original_commit`, and its card sits in the file's Outdated
  fold with the lines it was written on, as a submitted outdated thread's does. The submit
  card lists it as `path:line · outdated`.
- **Jumping to a draft** goes to its card, not its line: the review bar asks the page, which
  tells Changes the thread (`Changes::go_to_thread`); a card in the Outdated fold opens it. It
  goes again when Changes is already at that file, which the route alone couldn't.
- **Late-diffed files.** metor-gpui's `DiffView::splice` left new rows without a height until
  drawn, so a scroll to a row in a file diffed after the first frame landed at the file's start.
  Spliced rows now take a line's height (metor-gpui 23e300b1).
