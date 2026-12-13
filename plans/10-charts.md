# Plan 10: Timeline, charts and auto-scheduling

Plan 10 builds Circular's planning views on plan 09's `Plan` widget:

- the **workspace timeline**, `/{slug}/timeline?q=…`: every dated issue, filtered like the list
  (D113)
- **charts**, `/{slug}/chart/{id}`: named plans with explicit membership and their own row
  order (D19, D113), listed under Timeline in the sidebar
- rows as the sub-issue tree, in a manual order on charts, with undated members in an
  Unscheduled section (D114)
- dates edited by dragging, resizing or drawing bars, and by keys
- links of the four kinds (D16) drawn, edited and removed, written natively or to the
  metadata block (D18)
- **auto-scheduling** (D17, D49): a pure scheduler shared by client and server (D116), ghost
  bars while dragging and a confirm bar before writing (D115), and one durable job per push

## Settled

Settled 2026-12-12, before the plan was written (D113–D116):

- **D113, what Timeline opens:** a workspace timeline of every dated issue, filtered by the
  query bar, plus named charts listed under it in the sidebar.
- **D114, rows:** the sub-issue tree, collapsible; on charts in an order the user drags, stored
  with the chart. Undated members sit in an Unscheduled section and get dates by drawing.
- **D115, the preview:** ghost bars while dragging, for every issue that would move, with a
  count of those off the chart. On release, a confirm bar ("Moves 7 issues, 3 not on this
  chart") with Apply and Cancel; Enter applies. A change that pushes nothing writes at once.
- **D116, the scheduler:** pure code in `circular-types`, run by the client for the preview
  and again by the server, which checks the client's result and queues the writes as one job.

## Decisions

Settled 2026-12-12: the user chose the recommendation for all five. Decisions 1, 2 and 5 are
D118–D120. The options are kept for the record.

1. **Parent rows.** A parent whose sub-issues are on the view has its own dates too.
   - (a) It draws a summary bracket spanning its descendants' bars and its own dates. The
     bracket isn't dragged; its own dates are edited in the peek. A parent without shown
     children is an ordinary bar.
   - (b) As (a), but dragging the bracket moves the parent and every descendant by the same
     days, previewed and written as one push.
   - (c) It draws only its own dates, as any other bar; the tree is only indentation.

   **Recommendation: (a).** It shows a parent's real extent without inventing a write that
   moves many issues by one gesture. (b) can follow once pushes are trusted. Under (c),
   `Span::Summary` goes unused.

2. **How a chart is stored.**
   - (a) One object: `Chart { workspace, name, rows: Vec<IssueId> }`, the members in display
     order, replaced whole by `PUT …/charts/{id}` with the version it was based on. A stale
     version is refused, and the client replays its change on the new rows.
   - (b) One object per member, `ChartRow { chart, issue, position }`, with fractional
     positions as the board's (D11), so concurrent edits merge.
   - (c) A saved view (D9) holding a query, with no explicit membership.

   **Recommendation: (a).** Charts hold tens to hundreds of issues and are edited by a few
   people, so whole-list writes are small and conflicts rare; replaying a reorder or an add on
   a newer list is simple. Under (b) the replica gains a kind and the row order needs keys.
   (c) contradicts D19.

3. **Adding issues to a chart.**
   - (a) "Add to chart…" in the list, board and peek menus and the palette (marked issues
     included), and an "Add issues" field at the chart's foot that searches the workspace.
     Adding a parent adds its sub-issues too, unless the menu's "Without sub-issues" is chosen.
   - (b) As (a), but a parent is added alone.
   - (c) Only from inside the chart.

   **Recommendation: (a).** Charts are usually built from a parent's subtree, and the tree
   rows (D114) assume children come with their parent.

4. **The workspace timeline's scope.**
   - (a) Open issues with a start or a target, plus closed ones within the board's completed
     window, nested by sub-issue tree, ordered by start date then target, filtered by the query.
     No Unscheduled section: undated issues are the list's business.
   - (b) As (a), with an Unscheduled section of every undated open issue.
   - (c) Every issue in the query, dated or not.

   **Recommendation: (a).** A 50,000-item Project has far more undated issues than dated ones,
   and an Unscheduled section of thousands of rows helps nobody; charts have one because their
   members were chosen.

5. **When a link is created that its dates already break.**
   - (a) It pushes the successor (and onward), previewed and confirmed as a drag is.
   - (b) It is saved and drawn as violated; nothing moves until the next date change.
   - (c) It asks.

   **Recommendation: (a).** A link means "this follows that"; leaving it broken makes the
   chart lie until someone touches it. The confirm bar already asks.

## 1. Shape

```
circular-types   schedule (graph, push, cycles), Chart spec, Schedule request and job kind
circular-server  charts API, POST …/schedule, the Schedule job
circular-client  Pending overlays for schedule and chart edits; typed calls
circular-ui      views/timeline.rs (both pages), views/chart_menu.rs, route, keys, sidebar
metor-gpui       plan::Plan (plan 09)
```

## 2. The scheduler (`circular_types::schedule`)

### 2.1 The graph

`Graph::new(issues)` takes every issue's id, `start`, `target`, state, `blocked_by` and meta
predecessors, from the replica on the client and from the store on the server.

- **Edges:** each `blocked_by` entry is an FS link with no lag. A meta predecessor adds its
  kind and lag; an FS meta entry for a pair `blocked_by` also holds replaces the native edge's
  lag of 0 (D18: the native link plus a lag entry).
- **References:** meta predecessors name `owner/repo#n`; they resolve through the replica's
  repos and numbers. One that doesn't resolve, or names an issue outside the Project, is a
  stub (D39): drawn dashed, never constraining or pushed.
- **Fixed nodes:** closed issues and issues missing a start or target. They are never moved
  (D49), and pushes through them stop there; the outcome lists them as skipped.

`Graph` is built once per replica change and cached beside the timeline's rows; it is O(issues
+ links).

### 2.2 Push

`graph.push(change) -> Outcome`, where `change` is new dates for one issue, or a new or
changed link.

- Applies `change`, then walks successors in topological order from the changed node.
  For each, the constraint of D49 per incoming edge gives the earliest start or finish; if
  the node violates any, it moves forward by the largest shortfall, keeping its duration.
  Nothing moves earlier.
- `Outcome { moves: Vec<Move { issue, from: (start, target), to: (start, target) }>, skipped:
  Vec<(IssueId, Skip)> }`, where `Skip` is `Closed`, `Undated` or `Stub`.
- A link whose addition closes a cycle is refused: `Err(Cycle(path))`.
- Moves are in topological order, so writes land predecessors first.

### 2.3 Link state

`graph.state(edge)` is `Met`, `Violated` or `Stub`, for drawing (plan 09 §6.1). Violations
appear only from edits made elsewhere, such as dates changed on GitHub, since Circular's own
writes push.

## 3. Charts

### 3.1 The object (decision 2)

```rust
pub struct Chart {
    pub workspace: WorkspaceId,
    pub name: String,
    pub rows: Vec<IssueId>,       // members, in display order
}
```

It replaces plan 01's placeholder, streams like any workspace object, and joins the
snapshot. Its wire form is pinned in `tests/wire.rs`.

### 3.2 API

| Route | What |
| --- | --- |
| `POST /api/v1/workspaces/{ws}/charts` | create `{ name, rows }`; returns the chart |
| `PUT …/charts/{id}` | `{ base_version, name, rows }`; refused with `chart_stale` when `base_version` is old |
| `DELETE …/charts/{id}` | delete |

Members must be issues in the workspace's Project; unknown ids are refused with
`chart_row_unknown`. Any member may edit any chart (as views, D9). An issue that leaves the
Project stays in `rows` and is skipped when drawn, so returning it restores its place.

### 3.3 Row order (D114)

`rows` is a flat order. The tree comes from sub-issues: a member whose parent is a member
draws under it, in the order the children appear in `rows`. Dragging a row:

- **before or after** another row puts it next to that row in `rows` and keeps its parent;
- **into** another row makes it that issue's sub-issue (a parent write, `replaceParent`, D109's
  path), shown at once (D103), and appends it to that row's children;
- dragging a sub-issue **out to the top level** (before or after a top-level row) removes its
  parent.

Parent changes are ordinary inline edits; only `rows` changes on the chart.

## 4. Pages

### 4.1 Routes and sidebar

- `Route::Timeline { ws, q }` at `/{ws}/timeline[?q=]` and `Route::Chart { ws, id }` at
  `/{ws}/chart/{id}`, with round-trip tests.
- The sidebar's Timeline item is enabled (plan 07 left it off). Charts list under it, by
  name, with a `+` that creates "Untitled chart" and opens it with its name in edit (edit in
  place). `G T` opens the timeline.

### 4.2 Layout

Both pages are one view, `TimelineView`, over a `Plan` and a delegate that holds rows, links
and ghosts.

- **Bar:** the query field (timeline only; decision 4), the scale switcher, Today, and the
  display menu: show links, show closed issues, show stubs. Charts show their name, editable
  in place, and a "…" menu (rename, delete).
- **Label:** status icon, key in `SMALL`, title, and the assignee's avatar at the right, as
  list rows draw them. A parent has the list's chevron and folds; folds are saved per view in
  `Settings.folded` (`timeline` or `chart:{id}`).
- **Bars** take the status color; closed issues are faint. Issues with only one date draw a
  one-day bar on it, `fixed` until the other date is set (D49 never moves them).
- **Unscheduled** (charts only): undated members, under a section row; drawing a bar sets both
  dates (a write that may push).
- **Display** is saved per view in `Settings.displays` with the list's `Display` (D110): the
  scale and the three toggles join it.

### 4.3 Keys (D48)

`Scope::Timeline`: J/K rows, Space peek, Enter open, X mark, ⌘A mark all, the property keys
(S, P, A, L, …) on the marked or focused issues, `⇧←`/`⇧→` move the bar a day,
`⌥⇧←`/`⌥⇧→` move its target a day, `T` today, `-`/`=` scale out and in, `⌫` remove from the
chart (charts only), and `/` the query. The key table's shadowing test covers the scope.

### 4.4 Menus (metor's `Inspector`)

- **Row or bar:** the list's issue menu, plus Set dates… (the date picker for both), Add
  predecessor… and Add successor… (an issue picker, then FS), Remove from chart.
- **Link:** the kind (four checks), lag (a number field, days, negative for lead), Remove.
- Changing a kind or lag, like creating a link, runs through the scheduler (decision 5).

## 5. Editing and scheduling

### 5.1 The preview (D115)

- On `Moving`, the view runs `graph.push` on the replica with Pending applied and sets the
  moves as ghosts; moves of issues not on the view are counted, and the count shows in the
  plot's corner. Skipped issues aren't ghosts.
- On `Moved` with no moves, the date edit is an ordinary inline edit (plan 05), shown at once.
- On `Moved` with moves, the bar stays at its new days as a ghost and the **confirm bar**
  rises at the foot of the page: "Moves 7 issues · 3 not on this chart · 2 skipped" with
  Apply (Enter) and Cancel (Escape). The skipped count lists the issues on hover, with why.
  Any other edit, or leaving the page, cancels.
- `Linked` runs the same path with the new link as the change (decision 5); a link that would
  close a cycle is refused with a toast naming the loop, and nothing is drawn.

### 5.2 The write (D116)

`POST /api/v1/workspaces/{ws}/schedule`:

```rust
pub struct ScheduleRequest {
    pub change: ScheduleChange,       // Dates { issue, start, target } | Link { .. } | Unlink { .. }
    pub expect: Vec<Move>,            // the client's outcome
}
```

The server builds its graph from the store, runs `push`, and compares. If the moves differ,
it answers `schedule_stale` with its own outcome, and the client replaces the preview with it,
keeping the confirm bar open. Otherwise it queues `JobKind::Schedule { change, moves }` on the
requester's token and answers with the job.

The job writes the change first (dates through the Project fields, a link through
`blocked_by` for an FS link with no lag, else the successor's meta `predecessors`, D18), then
each move's dates, in order, batched as other jobs are (plan 05 §6.1). Failures are per issue
and don't stop the rest. The client overlays the change and every move through `Pending` at
once, as bulk patches are (D103), and the job's toast reports progress and failures.

Link writes: changing FS-no-lag to any other kind or lag removes the native `blocked_by` and
writes a meta entry, and the reverse; a meta entry is written only on a valid block (D40).

## 6. Codes

1xxx: `schedule_cycle` (a link would close a loop), `link_self`, `chart_row_unknown`,
`chart_name_empty`. 3xxx: `chart_stale`, `schedule_stale`. `just gen-errors` after adding them.

## 7. Performance

- `Graph` building and the timeline's rows run once per replica change, coalesced per frame as
  the board's `cells` is; target under 10 ms natively for a 50,000-item Project with 5,000 dated
  issues and 5,000 links.
- `push` from one node is O(reachable nodes + edges); `Moving` fires once per day crossed.
- The server builds its graph per schedule request from an index query over dated issues with
  links, not the whole Project.

## 8. Tests

- **Pure (`circular-types`):** each link kind's constraint with lag and lead; a chain; a
  diamond pushed by its largest shortfall; nothing moves earlier; durations kept; closed,
  undated and stub nodes skipped and listed; a cycle refused with its path; moves in
  topological order. A proptest: after `push`, no edge between two scheduled, open nodes on
  the moved paths is violated.
- **Wire:** `Chart`, `ScheduleRequest`, `JobKind::Schedule`.
- **Server (`db_api_schedule_*`, `db_api_chart_*`):** a push writes every move through one job;
  a stale expectation is answered with the server's outcome; an FS link with no lag is native
  and one with lag adds a meta entry; changing kinds moves between them; a cycle is refused;
  chart create, reorder, stale version, unknown member.
- **GUI (`db_ui_timeline_*`):** the timeline shows dated issues nested and filtered; dragging a
  bar with no successors writes at once; dragging one with successors shows ghosts and the
  confirm bar, Apply writes, Cancel restores; a chart: create, add a parent with its
  sub-issues, reorder, drag into a row to reparent, draw a bar on an unscheduled member, draw a
  link, remove from the chart.
- **Browser pass:** drag feel, the preview on a 200-issue chain, scrolling a 2,000-row chart.

## 9. Implementation steps

1. `schedule` in `circular-types`, with its tests and proptest.
2. `Chart`, the charts API, and replica and client support.
3. `ScheduleRequest`, the endpoint, and `JobKind::Schedule`, with the server tests.
4. Plan 09's widget pinned; `TimelineView` for the workspace timeline: rows, bars, links,
   display, keys, peek.
5. Editing: inline date edits, the preview and confirm bar, links and their menu.
6. Charts: routes, sidebar, membership, Unscheduled, reordering and reparenting.
7. Tests, the performance measurement, the browser pass, and docs (CLAUDE.md's layout table).

## 10. Acceptance criteria

- Timeline shows every dated open issue as the sub-issue tree, filtered by the query.
- A chart can be created, filled from a parent's subtree, reordered, and survives a reload.
- Dragging a bar whose successors would move shows every move before anything is written,
  including issues off the chart; Apply writes them all, and GitHub's Project shows the new
  dates afterwards.
- Links of all four kinds can be drawn and edited; FS links with no lag show on GitHub as
  "blocked by".
- A link that would close a cycle is refused.
- `just check` and `just test` pass.

## Gap-fills (flag any you disagree with)

1. **A one-date issue** draws a one-day bar and can't be dragged until its other date is set.
2. **Any member edits any chart**, as with views.
3. **Members that leave the Project** stay in `rows`, unseen, until they return or someone
   removes them.
4. **The confirm bar cancels** on any other edit or on leaving the page.
5. **`G T`** opens the timeline; charts have no chord.
6. **Folds and display** are saved per view in `Settings`, as the list and board save theirs.

## Implementation notes

1. **`schedule` (step 1).** A move is `Shift`, since `write::Move` exists. A `Link` change
   replaces every link its pair holds, and `Unlink` removes them all; a pair carries one link
   in the editor. Codes: `schedule_cycle` (CIR-1020) and `link_self` (CIR-1021).
2. **The changed issue is taken at its new dates** even when it is closed or undated: the edit
   is the caller's, so its successors are pushed from there. Its own incoming links aren't
   enforced on it; a date edit that breaks them shows as a violated link.
3. **A fixed issue is listed as skipped** only when the push reaches it: a predecessor whose
   dates changed, or the new link, leads into it. Undated predecessors constrain through the
   date they have.
4. **A change naming an issue outside the graph** moves nothing and lists that issue as `Stub`.
   A blocked-by id outside the graph is a stub too, and a meta FS entry for it sets its lag.
5. **Cycles already in the data** (made on GitHub) don't hang a push: the topological walk
   breaks them at the lowest-indexed waiting issue. `Cycle`'s path runs from the new link's
   successor to its predecessor along existing links.
6. **`state` and `links`** call a link `Met` when a date it needs is missing.
7. **`Chart` (step 2)** lives in `circular_types::chart` with `CreateChart` and `UpdateChart`;
   `SnapshotLine::Chart` and `AnyEvent::Chart` carry it, after write jobs in the snapshot.
   Repeated rows are dropped, keeping the first; the name is stored trimmed. `chart_stale`'s
   details are `{"chart": <the current chart>}`, `chart_row_unknown`'s `{"issues": [...]}`. A
   row already in the stored chart passes even if its issue left the Project (§3.2).
8. **Chart writes are `Operation::Write`**, the members' level, since any member edits any
   chart; `Configure` stays admin-only, and its doc no longer names charts. No GitHub token is
   needed.
9. **Creating a chart isn't overlaid.** It never waits on GitHub, so the view awaits the
   `POST` and then shows the answer through `Pending::chart_saved` until the stream brings it.
10. **The chart overlay keeps edits as operations** (`circular_client::ChartEdit`: rename,
    place, append, remove) and sends one `PUT` per chart at a time, built from the newest chart
    known, so a `chart_stale` refusal replays the edits on the chart it carries.
11. **`ScheduleRequest.expect` is compared as a set**, by issue and spans, since the walk's
    order between unrelated issues may differ when the client's graph holds issues the
    server's doesn't. The job writes the server's order.
12. **The server's graph** is the Project's issues with links (`blocked_by` non-empty or a valid
    block), read through the partial index `objects_issue_linked` (migration 7), plus the
    Project issues those links name and the change's issues, sorted by id as the replica is.
    An issue with no links is never reached, so leaving it out changes no moves; skips can
    differ (a stub where the client says undated), which is why only moves are compared.
13. **A schedule job's units** are the change, then each move; `Change::patch` turns a change
    into an `IssuePatch` against the issue as it stands when the unit runs, the same function
    the client's overlay uses. An FS link with lag is written as a metadata entry alone, the
    native link removed (§5.2). A unit with nothing to write counts as done. Bulk patches and
    schedules share the batch loop (`run_units`). A retried schedule runs every unit again;
    each is idempotent.
14. **The request checks** the change's issue is in the workspace and a linked predecessor is
    known; validates the change's patch as an inline edit (mapped dates, `DatesReversed`, a
    metadata entry only on a valid block) and one move's; and needs the requester's token, as
    a bulk edit does. `schedule_cycle` carries `{"path": [...]}`.
15. **The workspace timeline (step 4)** is `timeline` (pure: rows, brackets, links, the graph)
   and `views::timeline::TimelineView`, at `/{ws}/timeline`. A matched issue's ancestors show
   for its sake, as brackets over their shown descendants, even when they have no dates or
   don't match. Siblings sort by first day, then last day, then number. The graph holds every
   Project issue, so a push reaches issues off the view, which the plot's corner counts.
16. **The scale, links and closed issues** join `Display` as `scale` (`TimeScale`, a copy of
   metor-gpui's `Scale` so saved settings don't depend on the widget) and `links`; closed
   issues reuse `show_closed` and `completed`. The scale switch and Today sit right of the
   query bar.
17. **⌥←/⌥→ move the target a day**, not ⌥⇧ as §4.3 had it: the key table has one modifier per
   binding, and ⌥ alone is free in the Timeline scope.
18. **Apply sends one schedule job** (`WorkspaceState::schedule`), overlaid at once; a
    `schedule_stale` answer replaces the preview with the server's moves and keeps the bar open.
    New dates that move nothing else stay an ordinary inline edit, and a drawn link that moves
    nothing is written through the job at once.
19. **Charts (step 6) are the timeline view with a chart.** `Inputs.chart` swaps the query's
    rows for the members in the chart's order, nested under member parents; trees with no
    dates at all go under Unscheduled (`Timeline.unscheduled`), a section row with a sentinel
    id. Charts show their name, edited in place, in the query bar's place, with Add issues, the
    "…" menu (Rename, Add issues…, Delete chart) and Display beside it.
20. **Dropping before or after a row takes that row's parent**, not only at the top level: a
    row shows where it is dropped, so it joins the target's parent (or none). Into a row makes
    it the last child. Parent changes are inline edits; the order is a `ChartEdit::Place`.
21. **"Add to chart…"** (list, board, timeline and chart menus; the palette, which covers the
    issue view and peek) lists each chart twice, with sub-issues and under "Without
    sub-issues", plus "New chart", which creates one holding the issues and opens it. The
    chart's own Add issues is a picker of issues not on it, adding each with its sub-issues;
    it sits in the header rather than at the foot, where the Plan's plot is.
22. **The link menu** sets the kind with four checks and the lag with − and + (a day each)
    rather than a number field, since menus have no text input; Remove link writes an
    `Unlink`. Every change runs through the scheduler as drawing a link does.
23. **Row menu** gains Add predecessor… and Add successor… (an issue picker, then an FS link),
    Add to chart… and, on charts, Remove from chart (also ⌫).
24. **Bars draw as list pills** (metor 5eb09e92): a dim fill in the status color inside a
    brighter border; ghosts are faint filled bars, not dashed outlines; today is a faint line
    with a small "Today" tag in the ruler, and drop and link markers use the drop blue.
25. **Close links drop onto the successor** (metor 5dcaf65f): when a single vertical can't fit
    between the ends, as with back-to-back bars, the link runs down or up onto the successor's
    bar a stub inside its end, arrowhead pointing at the edge, instead of doubling back. Bends
    are rounded (4 px). Today's tag sits in the ruler's upper row, the line under its centre.
26. **A preview moves the bars** (metor 56dbb201): a ghosted row draws its bar, links and hit
    area at the ghost's days, dimmed, instead of a faint copy beside the live bar. A dropped
    bar stays where it was dropped, dimmed with everything it pushes, until Apply makes them
    solid or Cancel puts them back. The dragged bar is dimmed while it moves.
27. **Performance (step 7).** `timeline_at_fifty_thousand_items` (ignored; run with
    `--release --run-ignored only`): 50,000 items, 5,000 dated, 4,999 links. The first cut took
    54 ms. The timeline now looks only at the issues it can need (`relevant`: dated, linked and
    what they link to, pending, chart members, and their ancestors), found in two linear
    passes, with entries built through the replica's issue index (`layout::entries_for`), and
    sorts siblings with cached keys: about 14 ms, short of the 10 ms target. What is left is
    `BTreeMap` lookups by string id (three per kept issue); meeting the target means an index
    the replica keeps up to date, which is a client change for a later pass. A push down a
    5,000-issue chain takes under 1 ms. Workspace changes coalesce: a burst of notifications
    lays the rows out once, deferred to the end of the update.
28. **The confirm bar cancels** when the page is left, a property picker opens, or rows are
    reordered or removed (gap-fill 4).
29. **Not built:** "Set dates…" (both dates from one picker; the menu has Start date… and
    Target date…, since the date picker takes one day) and the "show stubs" toggle (a stub
    link's predecessor isn't in the Project, so it has no row to draw from). The browser pass
    (a 200-issue chain, a 2,000-row chart) is the user's.
30. **Motion.** Every relayout slides rows to their new places (metor's `Slide`), unless
    most rows changed, as a new query changes them; a fold always slides. A row moving more
    than 20 rows starts 20 away. Bars whose days change outside a drag glide there from
    where they were drawn (`Glide`): an Apply, a preview pushing successors, a Cancel, or
    another user's edit. A bar held by a gesture follows the pointer without easing.
31. **Live order.** While a drag or a push waits, the workspace timeline sorts its rows by
    the dates the ghosts show (`Inputs::proposed`), so a dragged bar's row slides past the
    rows it passes, and parent brackets span the proposed dates. The rows' own dates and the
    scheduling graph stay as they are. Apply writes before it clears the ghosts, so the
    rows don't step back first. A chart keeps its own order.
32. **Reorder like cards.** A chart row dragged by its label lifts and follows the pointer,
    and the rows it passes part to open a gap where it would land (metor's plan), replacing
    the drop line. A row's middle still aims a drop into it, making a sub-issue; the gap holds
    still meanwhile. Dropped back where it started, nothing is written. The gap above the
    Unscheduled section reads as after the row over it, since the section itself takes no drops.
