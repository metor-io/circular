# Plan 20: The pull-request inbox: whose turn it is

Status: **built, 2026-12-15.** The user settled the two decisions below (D189–D190). The rest
of this plan is how they were built; the gap-fills are choices made along the way.

The user asked: "For PRs we should default to the for you page, with reviews requested at the
top. This should be like an Inbox from Graphite or the similar feature from Gerrit." Plan 17's
For me tab was a list of fixed queries (D165) with no notion of whose turn it is (D157): a pull
request you reviewed sat in "Reviewed by you" whether or not the author had answered, and your
own sat in "Changes requested on yours" after you pushed the fix. This plan makes For me an
inbox of turns, Gerrit's attention set derived from synced data, and makes it the landing tab.

**Inputs.** Plan 16 (PR sync, D149–D163, §9's attention options), plan 17 (the Pull requests
view, D164–D178) and the GUI rules in `CLAUDE.md`.

## Decisions

| # | Decision | Amends |
|---|----------|--------|
| D189 | **`/{slug}/pulls` opens on For me.** For me is the default tab and comes first: For me, Open, Merged, on `1` `2` `3`. The route leaves `tab=for-me` out; `G P`, the sidebar item and its count land on it. Open and Merged stay. | D164, plan 17 §3.2's "Open (the default)" |
| D190 | **For me is a Gerrit-style inbox of whose turn it is.** A pure function derives each open pull request's turn for the viewer from its synced head; nothing is stored or written to GitHub. Sections, in order: **Needs your review**, **Returned to you**, **Ready to merge**, **Waiting on others**, **Drafts**, **Recently merged** (folded). Rows of the first two say why in muted text. Needs your review lists the longest wait first. | D157 (superseded), D165's sections |

## 1. Turns

`circular_types::pull::attention::Turn::of(pull, me, human)` reads a head and says where it
stands for `me`. It is pure and shared, so the CLI or the server can use it later.

| Turn | When | Section |
| --- | --- | --- |
| `Review { Requested }` | someone else's open, non-draft PR with a pending request for `me` | Needs your review |
| `Review { Again { commits, replied } }` | `me` reviewed it (not an approval), and since `me`'s last word the author pushed (the review's commit isn't the head, and the head arrived after `me`'s last word) or wrote | Needs your review |
| `Returned { by }` | `me`'s open, non-draft PR, and a person other than `me` wrote after `me`'s last push or word, unless that was only an approval | Returned to you |
| `Ready` | `me`'s, nothing returned, approved (GitHub's decision where the branch requires reviews, else an approval and no standing change request), checks not failing | Ready to merge |
| `Waiting` | `me`'s, otherwise; or one `me` reviewed that isn't `me`'s turn, approved ones included | Waiting on others |
| `Draft` | `me`'s draft | Drafts |
| `Uninvolved` | anything else, and everything not open | none (merged ones go by query) |

"Last word" is the later of a person's latest `said` entry and their latest review. An
author's "last push or word" also counts `pushed_at`. Recently merged keeps plan 17's query,
`is:pr state:merged involves:@me`.

Each pull request has one turn, so it shows in one section. The bar's filter and words narrow
every section, as before.

**Why.** Needs your review rows say "review requested", "new commits since your review",
"bo replied" or "new commits, bo replied". Returned to you rows say "changes requested by bo",
"bo and cy commented", or both joined by a comma.

**Order.** Needs your review and Returned to you list the longest wait first: by when it became
your turn (the request's time, or the earlier of the push and the reply after your last word;
the earliest answer for returned). Waiting on others is oldest first, Ready to merge and Drafts
are most recently updated first, Recently merged newest first.

## 2. Data

Plan 16 §7 expected the head to hold everything an attention set needs. It held requests,
latest reviews and their commits, but not when the head arrived or who last wrote: replies to
threads and conversation comments live only in objects the replica loads when a pull request
opens. Two fields join `PullHead` (both omitted on the wire when empty; `wire.rs` pins them):

- **`pushed_at: Option<DateTime>`**, when the current head arrived: the later of the head
  commit's `committedDate` (now read with the head, `commits(last: 1)`) and, for a push the
  revision writer saw (`Push` or `ForcePush`), the revision's `observed_at`. A refetch keeps the
  stored value while the head is unchanged, since only the revision writer knows the push time.
- **`said: Vec<Said { user, at }>`**, each person's latest conversation comment, review or
  review comment, by user. One SQL aggregate over the stored `comment`, `review_comment` and
  `pull_review` objects of the pull request (`sync::pulls::said_on`) recounts it when the
  threads writer runs and when the comment writers write or delete a comment on a pull
  request. `refetch_pull` keeps it, as it keeps `threads`.

`PullHead::people` and the snapshot's shared-object query include `said`'s users, so a replica
can name who replied.

Existing heads fill in as they are refetched: the daily pass refetches every open pull request
with its threads, which recounts `said` from everything stored.

## 3. GUI

- `review::SECTIONS` holds the six sections with a key, a title, a hint and an order. `rows`
  computes each open pull request's turn once and buckets it. `review::turn` passes
  `Replica::reviewer_kind(..).is_human()` as `human`.
- `PullRow::Header.query` becomes `hint`, a few words on what the section holds, in
  `text_tertiary` at the header's right. `PullRow::Item` gains `why`.
- A row's title and its why share the title cell: the why follows the title in `SMALL`
  `text_tertiary`, and the title's ellipsis gives way to it.
- The sidebar's count is now Needs your review's (`review::review_count`), before the bar's
  filter.

## 4. Tests

- `circular-types`: `attention::tests` walks one pull request through request, comment, push,
  change request, reply, push and approval from both sides, and covers bots, approvals,
  failing checks, review decisions, drafts and merged ones.
- `circular-ui`: `review::tests::for_me_sections_hold_each_pull_once` (every section, its order
  and why text) and `for_me_follows_the_turn` (one pull request moving between sections for
  the reviewer and the author).
- `circular-server`: `db_api_pulls_snapshot_watch_and_open` checks `said` and `pushed_at` are
  synced; `db_ui_pulls_inbox_and_overview` starts at `/metor/pulls`, expects the new sections
  and why text, and checks `G P` comes back to For me with a bare route.

## Gap-fills (flag any you disagree with)

1. **Tab order.** For me moves first, so `1` is For me and `2` Open. The default tab first
   reads naturally and matches Graphite.
2. **An approval is a verdict, not a turn.** It never returns a pull request to its author,
   and a later push or reply doesn't call an approver back: only a new request does. GitHub's
   "dismiss stale approvals" turns the review into `Dismissed`, which counts as a review that
   wants another look.
3. **Only people hand a pull request back.** Comments from bots and AI reviewers (D158) don't
   return it to the author; otherwise CI and review bots would keep every pull request in
   Returned to you.
4. **Replies are the author's only.** On the reviewer's side, "replied" means the author wrote
   after the reviewer's last word. The head doesn't say which thread a comment is in, so a
   third person's reply in your thread doesn't make it your turn.
5. **Why names people, not counts.** `said` keeps each person's latest time, not every
   comment, so rows say "bo replied" rather than "2 new comments". Counting would need a list
   of every comment's author and time on the head.
6. **Push time is approximate.** `committedDate` predates the push when older commits are
   pushed; a push the revision writer sees as it happens corrects it. Until a head has
   `pushed_at`, "new commits" rests on the review's commit alone, and Returned to you counts
   any answer since the author's last word.
7. **Headers show a hint instead of a query.** Turns aren't queries, so a query on the header
   would be wrong. The hints: "requested, or new since your review", "reviewers answered since
   your last push or reply", "approved, checks not failing", "on reviewers, or on the author",
   "yours", "involving you".
8. **Drafts.** Nobody's turn to review a draft: a request on one waits until it is ready. A
   draft you reviewed is Waiting on others.
9. **Conflicts don't block Ready to merge.** The row's merge column shows them; the section
   follows the decision's three conditions.
10. **Returned to you is oldest first too,** like Needs your review.
11. **Team requests still don't count** (plan 17 gap-fill 1): the replica doesn't know teams'
    members.

## Not yet

- The palette's "Go to pull requests" still opens the Open tab (`views::palette`), left for a
  pass that isn't editing the palette at the same time.
- Snoozing and manual attention edits (plan 16 §9 option c).
- "Enter opens Changes from Needs your review" (plan 17 §3.3) is still Overview.
