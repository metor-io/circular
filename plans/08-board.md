# Plan 08: The board

Plan 08 builds the board (D24), a view of the same workspace replica the list reads (D80):

- the board page at `/{slug}/board`, with columns from the workspace's status options in
  category order, and the sidebar item and `G B` chord plan 07 left disabled
- swimlanes by assignee, priority, repo, parent or cycle
- cards with sub-issue progress, and optional nesting of sub-issues
- drag and drop between and within columns and lanes, written as a status change plus a
  Project position change (D11), shown at once (D103)
- inline quick-create at the top of each column
- the keyboard model (D48) on a two-dimensional page, multi-select and bulk moves
- the list's query field and display options, saved per view
- peek and open as on the list (D101)
- virtualization, so a 50,000-item Project stays smooth
- one generic `Board` widget and two small helpers in metor-gpui (D98)

Plan 05 already built every write the board makes, board moves included (D91). This plan adds
UI, with three exceptions it calls out: the overlay's handling of moves (§8.5), draft positions
(§9), and how the server records a move's position (decision 8).

## Decisions

Settled 2026-12-12: the user chose the recommendation for all eight (D105–D111). The options
are kept for the record.

1. **Where the board lives.**
   - (a) Its own page, `/{slug}/board?q=…`, with the sidebar item and `G B` that plan 07 §4.3
     and D48 already name. The query lives in its URL.
   - (b) A third layout of the Issues and My issues pages, beside List and Table
     (`/{slug}/issues?view=active&layout=board`), so every view and tab can be a board.
   - (c) Both: the page, plus a "Board" choice on the Issues page bar that opens it with the
     same query.

   **Recommendation: (a).** Plan 07 and D48 already assume it, and the board's columns already
   split by status, which the Active, Backlog and All tabs would otherwise do again.
   Under (b) the board takes its scope from the tab (§3 and §11 change) and `Route::Board` is not
   added. Under (c) the Issues page bar gains one button that carries `q`.

2. **Which columns show.**
   - (a) Every status is a column, always. Any column folds to a narrow rail, remembered per
     column. Canceled columns start folded. Done and canceled columns show only issues closed
     in the last 14 days, a display option (14 days, 30 days, all).
   - (b) The list's tabs on the board: Active shows the unstarted and started columns, Backlog
     the backlog columns, All every column.
   - (c) Every column, never folded and with no time window; a "Hidden columns" multi-select in
     the display options.

   **Recommendation: (a).** It is Linear's default: work flows left to right through every
   status, while closed history stays bounded without hiding the columns you drop into.
   Under (b) the page bar gains the tabs, and the route a `view`. Under (c) a busy Done
   column holds every closed issue the Project has.

3. **What nesting means on a card.** D24 makes nesting optional; this settles its look.
   - (a) As on the list: a sub-issue in the same column and lane as its parent sits under the
     parent's card, indented with the list's elbow. One in another cell is an ordinary card
     that names its parent. Off by default on the board.
   - (b) The parent's card expands to list its sub-issues (key, status icon, title), whatever
     their status, and the sub-issues no longer show as cards of their own.
   - (c) As Linear's toggle: sub-issues whose parent is on the board are shown as cards or
     hidden; no indentation.

   **Recommendation: (a), off by default.** It matches the list, keeps every issue a card you
   can drag, and keeps card heights uniform (decision 6). Columns are narrow, so the board
   starts flat. Under (b) the card's height varies and the drop rules for nested cards (§8.3)
   go away. Under (c) the toggle is a filter and §6.2 shrinks to a sentence.

4. **How a drag of several cards is written.** Plan 05 refuses `position` in bulk patches,
   because each move depends on the one before it.
   - (a) Chained inline edits: the client sends one `PATCH …/issues/{id}` per card, in order,
     each placed after the one before. All show at once (D103). No API change.
   - (b) One bulk job (D45) with the field changes only. The cards change column but keep their
     global positions, so they fall where those put them in the target column.
   - (c) A new durable job kind that writes the field changes and the positions in order on the
     server: an API change to plan 05 (`PATCH /issues` accepts a move list).

   **Recommendation: (a).** The cards land exactly where they were dropped and no wire format
   changes. Its cost is that a chain the user abandons by closing the tab stops part way;
   the cards already written stay moved. Under (b) multi-card drops lose their placement and
   §8.5 becomes one `edit_all`. Under (c) plan 05's `BulkPatch` and job worker change, and the
   chain becomes durable.

5. **What a drop into another lane does.**
   - (a) It writes the lane's value as well: the priority, the cycle, the parent
     (`addSubIssue` with `replaceParent`), or the assignee (the source lane's assignee is
     swapped for the target lane's, so other assignees stay). Repo lanes refuse cross-lane
     drops, since moving an issue between repos is a transfer.
   - (b) Lanes are fixed: a card can only be dropped within its own lane.
   - (c) As (a), but asks before writing a parent or assignee change.

   **Recommendation: (a).** It is how Linear's swimlanes behave, and every field it writes is
   one plan 05 already supports in the same request. Under (b) §8.2's lane patch goes and
   cross-lane slots aren't drop targets.

6. **Card size.**
   - (a) One fixed height per board: a key row, a title of at most two lines, and one chip
     row, which is left out (shrinking every card) when the display shows no chip properties.
   - (b) Variable height: the full title, with chips that wrap.
   - (c) A display option between (a) and (b).

   **Recommendation: (a).** Uniform heights make virtualization and drop-slot hit testing plain
   arithmetic across lanes, which matters at 50,000 items (§13). Linear's dense boards read
   much the same. Under (b) the board uses gpui's variable-height `list` per column, lanes are
   virtualized only per lane, and slots are found from measured bounds. (c) costs both.

7. **How the board's display is saved.**
   - (a) The list's `Display` gains the board's fields (`lanes`, `completed`), and the board
     saves its display under the key `board` in `Settings.displays`, and its folds under
     `board` in `Settings.folded`, as the list views do (plan 07 gap-fill 5).
   - (b) A separate `BoardDisplay` type in a new `Settings.boards` map.
   - (c) Server-side saved views (D9) now, for the list and the board together.

   **Recommendation: (a).** One type and one display menu serve both pages, and saved views
   can later adopt `Display` as it stands. Under (b) the display menu is duplicated. Under (c)
   this plan adds a `view` object kind, routes and wire tests, and is much larger.

8. **How the server records a move's position.** Today an inline edit with `position`
   ends with `refetch_order`, which pages the whole Project's item order (`ProjectItemIds`,
   100 items per page). A 50,000-item Project costs 500 requests per drop, inline, and the
   `reordered` webhook the move causes queues another full pass. A board can't work that way.
   - (a) Keep the full refetch, inline. Correct, and too slow beyond a few thousand items.
   - (b) After GitHub accepts the move, sync stores the moved item's key as
     `between(key of after, next key)` with source `circular`, and queues one coalesced `order`
     pass per workspace, at most every 10 minutes, to catch drift. `reordered` deliveries still
     start a pass, debounced by 30 s per workspace, so moves made on GitHub's own board still
     show within a minute and a burst of them costs one pass.
   - (c) As (b), and if a `reordered` delivery names the item it now follows, apply it as a
     single key change and skip the pass. Whether the payload carries that is not known yet:
     check a recorded delivery (plan 02 §5.4). Circular's own moves cause `reordered`
     deliveries too, so under (b) a burst of drags still costs one background pass, off the
     request path; only (c) removes it.

   **Recommendation: (b), with (c) checked during step 1.** The key is Circular's own encoding
   of an order GitHub has just confirmed, so storing it doesn't store anything GitHub doesn't
   hold; the coalesced pass still corrects it. This amends plan 05's implementation and the
   storage rule "writes never store what they sent", for `position` only, so it is recorded as
   a new decision. Under (a) §13's targets hold only for small Projects.

## 1. Shape

```
crates/
  circular-ui/src/
    board.rs          the board's pure core: cells, placement, navigation (unit-tested)
    views/board.rs    BoardView: the page, the Board widget's delegate, cards, drops
    views/query.rs    QueryBar: the query field, resolve and search, moved out of list.rs
    views/select.rs   Selection: focus, marks and the range anchor, moved out of list.rs
  circular-client/src/pending.rs   moves keyed against the overlay (§8.5), drafts on top (§9)
  circular-server/src/sync/edit.rs a move stores its key (decision 8)
```

The list and the board share the query bar, the selection, the display menu, the property
pickers (`views::fields`), the right-click menu and the create draft. Extracting the first two
from `views/list.rs` is step 3; the list's behaviour doesn't change.

### 1.1 metor-gpui additions (D98)

Built generically on `sphw/circular-widgets`, pinned by rev, each with a `web_gallery` page.
metor-gpui has gpui's drag and drop (`on_drag`, `drag_over`, `on_drop`, `on_drag_move`, used by
`Table`'s column reordering), horizontal scrolling (`overflow_x_scroll`, used by `Table` and
`PageHeader`) and virtualized lists (`Table` on `uniform_list`, `List` on gpui's
variable-height `list`). It has nothing that scrolls while dragging, no two-dimensional
virtualized layout, and no multi-line clamp.

| Widget | What it is |
| --- | --- |
| `board::Board<D: BoardDelegate>` | A kanban layout. Fixed-width columns with sticky headers, scrolled horizontally; optional lanes, each a header band over its cells. Cards have one height, given by the delegate, so only cards in view are built: per column with no lanes (each column scrolls on its own, as Linear's), and per visible cell range with lanes (the board scrolls as one). Folded columns draw as 36px rails. Cards drag singly or as the marked set, with a preview (the card, plus a count when several). While dragging it lifts the dragged cards out of their cells, which close up, computes the drop slot from the pointer, opens a gap there with the cards sliding aside, tints the target cell, and asks the delegate `can_drop`. It emits `Drop { cards, lane, column, slot }`, `Click` and `ContextMenu`. A per-cell prefix of known height holds the quick-create composer. `reveal(lane, column, ix)` scrolls a card into view. |
| `drag::EdgeScroll` | Scrolls a `ScrollHandle` or `UniformListScrollHandle` while a drag holds the pointer within 48px of an edge, faster nearer the edge, driven by `request_animation_frame`. `Board` uses it on both axes; `Table` and `List` can adopt it. |
| `ClampedText` | Text wrapped to at most n lines, the last ending in an ellipsis. gpui at the pinned rev has `text_ellipsis` for one line only. |

`Board` is generic in the way `Table` and `List` are: the delegate owns the data and draws
headers and cards. Escape during a drag cancels it through `App::stop_active_drag`.

## 2. Route and page

- **Route:** `Route::Board { ws, q }` at `/{slug}/board[?q=…]`, parsed and rendered as the
  others, with round-trip tests. Changing `q` replaces history.
- **Sidebar:** the Board item (`Icon::Dashboard`) is enabled. `G B` and the palette's "Go to
  board" open it.
- **Title:** "Board · {workspace}".
- **Page bar:** plan 07's 44px bar: "Board", the query field, and the Display button.
- **Root** holds a `BoardView` while the route shows it, as it holds `IssueList`. Its
  `ListEvent::Peek` becomes a shared `PageEvent::Peek`, and `follow_list` follows whichever
  page has focus.
- **Back from the issue page** rebuilds the board, as it does the list. `Root` keeps the
  board's focused card and scroll offsets for the session, so Back lands where the user was
  (gap-fill 1).

## 3. Columns

### 3.1 Order and categories

- One column per status option, in `layout::ordered_statuses` order: by category (backlog,
  unstarted, started, done, canceled), then as the Project orders them. This is the list's
  status group order.
- **No status** is a column only while it holds issues, first, with the backlog, as the list's
  group (plan 07 note 6). Dropping into it clears the status.
- **Category grouping:** columns of one category sit 8px apart, and categories 24px apart.
  Above the headers, a caption row in `SMALL`, `text_tertiary`, names each category over its
  columns (gap-fill 2).

### 3.2 Headers and folds

- **Header** (36px, sticky): the status icon (category shape, status color, as the list
  draws it), the name in `TEXT`, the count in `SMALL`, then on hover an `Icon::Add` button
  (quick-create, §9) and a fold button (`Icon::ChevronLeft`). Buttons are metor-gpui icon
  buttons at `CONTROL_HEIGHT`.
- **Width:** 300px per column (gap-fill 3).
- **Folded:** a 36px rail with the status icon, the count, and the name drawn top to bottom.
  A click unfolds it. A folded column is still a drop target (§8.2). Folds are saved per
  status id in `Settings.folded["board"]` as `status:{id}`, as the list folds groups.
- **Defaults (decision 2):** canceled columns start folded. Done and canceled columns show
  issues closed within `Display.completed` (14 days by default), by `IssueHead.closed_at`.
  Their count says so: "12 · past 14 days".
- **Archived items** never show, as on the list.

## 4. Swimlanes

`Display.lanes` is `Lanes::{None, Assignee, Priority, Repo, Parent, Cycle}` (D24); `None` is
the default.

- **Values** come from the list's `group_of`, extended with a parent value. An issue with
  several assignees sits in its first assignee's lane (by login), as the list groups it (plan
  07 note 6).
- **Order** is the list's group order: priority by level, cycles newest first, assignees and
  repos by name, parents by their own board position. "No …" lanes go last.
- **Parent lanes:** one per issue that has a shown sub-issue. Its header shows the parent's
  key, title and progress pill; a click peeks the parent. The parent's own card sits in
  whatever lane its own parent puts it, usually "No parent". Nesting is off inside parent
  lanes, since the lane already groups them (gap-fill 4).
- **Header band** (36px): the lane's icon (avatar, priority icon, repo, cycle) and name in
  `TEXT`, the count in `SMALL`, and a fold chevron. It sticks to the left edge when the board
  scrolls sideways. Folded lanes show only the band. Folds are saved as `lane:{key}`.
- **Empty lanes hide.** A lane is empty when no column has a shown card in it.
- **With lanes the board scrolls as one**, so cells line up under the sticky column headers.
  A lane's height is its tallest cell.

## 5. Cards

Every card has the same height (decision 6), computed from the display. Shapes and sizes are
metor's (D102, CLAUDE.md): rounded rectangles only.

| Part | What it shows | Size |
| --- | --- | --- |
| Frame | `surface_bg`, a 1px `border_primary` border, radius 6 (cards), 10px padding | 300px column less 8px gutters |
| Key row | the key `repo#123` in `SMALL`, `text_secondary`; on the right the first assignee's `Avatar` (a rounded square), and `+n` for more | 16px line |
| Title | `TEXT`, `text_primary`, `ClampedText` at two lines | 2 × the theme's 12px line height |
| Chip row | priority, sub-issue progress, up to two labels and `+n`, estimate, cycle, target date (red when overdue and open), as the list's properties | `CONTROL_HEIGHT - 4` (24px) chips, `PILL_RADIUS` |

- **Properties** follow `Display.hidden`, the list's `Prop` set. The board hides `Status` by
  default, since the column says it, and `Key` can be hidden too. With no chip property shown,
  the chip row goes and every card is shorter.
- **Height:** padding, the key row, two title lines and the chip row with their gaps: about
  104px with chips and 72px without. The exact figure comes from the theme's line height and
  is one constant per display, `card_height(&Display)`.
- **States:**
  - *hover:* `border_secondary`.
  - *focused, after keys moved it* (the list's `lit` rule): the border in `control_active`.
  - *marked:* a `selection_bg` fill and a check box in the key row's place. While any card is
    marked, every card shows its check box, as list rows do.
  - *dragged:* the source cards lift out and their cells close up; the target cell opens a
    gap at the drop slot, its cards sliding 150ms aside (gap-fill 10).
  - *draft* (D103): the key reads `repo#…` in `text_tertiary`; it can't be dragged, marked
    or peeked.
- **No status tint.** The list's card style tints by status. On the board the column already
  says the status, so cards are neutral (gap-fill 5).

## 6. Sub-issues on cards

### 6.1 Progress

A parent's card shows `common::progress_pill` (closed sub-issues over all of them, as the list
counts them) in its chip row. The ring is the one circle
allowed, since it draws data. `Prop::Progress` hides it.

### 6.2 Nesting (decision 3)

`Display.nested`, off by default on the board:
- A sub-issue whose parent is shown in the same cell sits directly under the parent's card,
  indented 16px with the list's elbow, recursively to depth 8 as the list caps it. The
  indented card is narrower, not shorter.
- A sub-issue in another cell is an ordinary card, with the parent's key after its own in the
  key row (the list's gap-fill 8).
- Drop rules for nested cards are in §8.3.

## 7. The pure core (`board.rs`)

As `layout` is for the list: one pure function, unit-tested natively, rerun when the replica,
the overlay, the query, the search results or the display change.

```rust
/// What the board shows.
pub struct Cells {
    pub columns: Vec<Column>,           // status id (None for No status), label, category, folded, count
    pub lanes: Vec<Lane>,               // empty when Lanes::None
    /// Cards per (lane, column), in display order, each with its nesting depth.
    pub cells: Vec<Vec<Vec<Card>>>,
}
pub struct Card { pub issue: IssueId, pub depth: u8 }

pub fn cells(i: &Inputs) -> Cells;
```

- It reuses `layout`'s `Entry` (the pending view, borrowed when nothing is pending), `in_scope`
  without the view tabs, the query filter and `compare`. Drafts join as there.
- **Order** within a cell is `Display.order`; `Manual` is the Project's position (D11), and
  the only order in which cards can be reordered (§8.2).
- **Search results** (a query with text) narrow the cards to the hits, in their cells and
  board order. The server's ranking doesn't apply on a board (gap-fill 6).
- `layout.rs` is split so both pages share `Entry`, `in_scope`, `group_of`, `group_rank`,
  `group_key`, `group_label` and `compare`; `Grouping` gains no `Parent` value, which is
  `Lanes`-only.

## 8. Drag and drop

### 8.1 Terms

- **Global order:** every non-archived item of the workspace's Project, ordered by
  `position` bytewise (D11), as the overlay shows it. One order, not one per view.
- **Cell:** a column in a lane, or the whole column without lanes. With `Order::Manual` a cell
  is the global order filtered to that status, that lane and the query. Columns and lanes are
  filtered views of one order; they don't have orders of their own.
- **Drop:** cards `D = [d1, …, dm]`, in their current global order, land in cell `T` at slot
  `k`. Slots are counted in `T' = [t0, …, tn-1]`, `T`'s shown cards with `D` removed; slot `k`
  is before `tk`, and slot `n` is the end.

### 8.2 Placement

`board::place(drop, &Cells, global) -> Vec<(IssueId, IssuePatch)>`, pure:

1. **Fields.** For each card, the patch sets what differs from the target:
   - `status`: `T`'s option, or `Some(None)` for No status.
   - the lane's field (decision 5): `priority`, `cycle`, `parent: Some(Some(p))` or
     `Some(None)`, or `assignees: SetEdit::Change { remove: [source lane's user], add:
     [target lane's user] }` (to "No assignee", `Set([])`).
2. **Position**, only when `Display.order` is `Manual`, `T`'s column isn't folded and `n > 0`:
   - `k ≥ 1`: `d1` goes after `t(k-1)`.
   - `k = 0`: `d1` goes after the item just before `t0` in the global order, skipping `D`, or
     to the top (`after: None`) when `t0` is first.
   - `d(i)` goes after `d(i-1)` for `i > 1`.
   - Otherwise no `position`: an empty cell, a folded column or another order changes fields
     only, and the cards fall where their positions put them.
3. **No-op.** A card whose fields are unchanged and whose predecessor would be its current
   one gets no patch. A drop that changes nothing writes nothing.

**Why this is right for every view.** After the write, `d1` sits immediately after `after` in
the global order, and each `d(i)` immediately after `d(i-1)`. Any filtered view that contains
`d1` shows it directly after the last of its members at or before `after`.
- In `T`, for `k ≥ 1`, that member is `t(k-1)`, so `D` shows between `t(k-1)` and `tk`.
- For `k = 0`, the item before `t0` isn't in `T'` (`t0` is `T'`'s first), so `D` shows
  first, directly above `t0`.

Placing after the visible predecessor, rather than at the global top, moves `D` as little as
possible in every other view: elsewhere `D` lands next to `t(k-1)` or `t0`. Items the query
hides keep their order relative to everything but `D`.

**Refused drops:** a cross-lane drop between repo lanes; a parent lane whose parent is one of
`D`, or a descendant of one (a cycle, D49); a draft. `can_drop` answers false, so the
`Board` opens no gap and the cursor shows `OperationNotAllowed`.

### 8.3 Nested cards

With nesting on, slots sit only between top-level groups: a top-level card followed by its
nested cards. `t(k-1)` is the group's top-level card, since children are drawn under their
parent whatever their own positions. A nested card dropped elsewhere in its own cell would
still draw under its parent, so those slots aren't offered for it; dropping it into another
cell works as for any card.

### 8.4 Writes

Each card's patch is one inline edit, `PATCH …/issues/{id}` (plan 05 §4). A patch with a status
and a position is one request (plan 05 gap-fill 4): the server maps `after` to that issue's
item, then sends `updateProjectV2ItemFieldValue` and `updateProjectV2ItemPosition(afterId)` as
one aliased mutation document, with the user's token. A move to a `done` or `canceled` column
closes the issue through plan 05's status rules (§6.3 there), as any status edit does.

`afterId: null` moving an item to the top is how plan 05 reads the API. The live write suite
(`live_writes.rs`) gains a move with and without `afterId` to confirm it against the order
`ProjectItemIds` then returns.

This plan relies on plan 02's unverified gap-fill 7, that `items(orderBy: POSITION)` returns
the board's manual order. Step 1 runs `live_position_order_matches_board` against a real
Project. If it fails, `order` passes must stop rekeying from GitHub, and only Circular's own
moves set positions (plan 02 §5.4's fallback); decision 8's option (b) is then the only
source of keys.

### 8.5 Optimistic display (D103)

`WorkspaceState::move_cards(Vec<(IssueId, IssuePatch)>)`:
1. Applies every patch to `Pending` at once, so the whole drop shows in one frame.
2. Sends them one at a time, in order (decision 4), each after the previous answers.
3. On a failure, drops that card's entry and every later one (they were placed after it),
   which rolls them back, and toasts "Couldn't move repo#12: …". Earlier cards stay moved.
4. Each success settles when the replica reaches its versions, as every inline edit does.

`Pending` needs two changes in `circular-client`, each with unit tests:
- **Keys against the overlay.** Today a move's key is recomputed in every `view()` call from
  the replica's positions alone, so a card placed after another card with a pending move
  lands where that card was, not where it shows; and the scan is O(items) per call. Instead
  `apply` computes the key once, `between(after's shown key, the next shown key)` through the
  overlay, and the entry keeps it. `view()` reads it. The undo's `after` also comes from the
  overlay.
- **Settling a move** waits for the item's version as now. Under decision 8 (b) the inline
  response carries the item with its new key, so a move settles like any field edit.

The list follows the same overlay, so a board move shows at once in an open list too.

### 8.6 During the drag

- The pointer drives a slot. Nothing is written until the drop, and `cells` doesn't rerun for
  pointer moves.
- A replica change mid-drag relayouts as usual; the slot is read at the drop from the layout
  then.
- `EdgeScroll` scrolls the column (or the board, with lanes) vertically and the board
  sideways near the edges.
- Escape cancels. A drop outside the board does nothing.
- Dragging a marked card drags every marked card (§10.3); dragging an unmarked card drags
  only it and leaves the marks.

## 9. Quick-create

- **Opening:** the column header's `+`; in a lane, a `+` on hover at the top of each cell;
  `C` on the board (§10.1).
- **The composer** is `CreateModal::inline` (plan 07's sub-issue composer) in a new compact
  form: the title field at `TEXT`, then chips for repo, priority, assignees and labels; the
  description and other properties behind "…". It sits at the top of its cell as the
  `Board`'s cell prefix, so cards shift down beneath it. Its height is fixed while open.
- **Starting values:** the column's status, the lane's value (assignee, priority, cycle,
  parent, or repo), and the repo last used unless a repo lane sets it.
- **Keys:** Enter creates and clears the title for the next, with the chips kept, so a column
  fills quickly. Escape, or a click outside with an empty title, closes it. ⌘Enter creates
  and closes.
- **Where the issue lands:** plan 05 puts a created issue at the top of the Project
  (`after: None`), so the top of its column. The draft row shows there too: `Pending::draft`
  gives drafts `between(None, first key)` instead of `"~"`, which sorted them last while the
  server put them first. The list's drafts move to the top with it.
- Failures toast with the title, as plan 07's create does.

## 10. Keyboard, selection and menus

### 10.1 Keys (D48)

A new `keys::Scope::Board`, in `keys::BINDINGS`, so the `?` sheet and the palette list it.
`Mod` gains `Alt`.

| Key | Action |
| --- | --- |
| `J` / `↓`, `K` / `↑` | Next or previous card in the cell; past a cell's end, the same column in the next or previous lane |
| `←`, `→` | The neighbouring unfolded column, at the same index or the last |
| `⌥↑`, `⌥↓` | Move the focused card up or down past its neighbour (a position write, §8.2) |
| `⌥←`, `⌥→` | Move the focused card to the neighbouring column (status only; it lands by its position) |
| `X`, `⇧X`, `⌘A`, `Esc` | Mark, mark a range in the cell, mark every shown card, clear |
| `Space`, `Enter` | Peek, open (§12) |
| `S`, `P`, `A`, `L`, `E`, `⇧C`, `⇧D`, `⇧S` | The list's property pickers on the marked cards, else the focused one |
| `C` | Quick-create in the focused card's cell, else the first unfolded column |
| `/` | Focus the query field |

`H` and `L` aren't used for columns because `L` is labels (D48). After a status change by key
the focus follows the card into its new column, and `Board::reveal` scrolls to it.
Navigation is a pure function, `board::step(&Cells, focus, Direction) -> Option<Focus>`,
unit-tested.

### 10.2 Menus

Right-click on a card opens the list's menu (plan 07 §5.5): the property actions, "Open on
GitHub", "Copy link" and "Copy `repo#123`", plus "Move to top" and "Move to bottom" of the
cell (placement with `k = 0` or `k = n`). The property pickers are `views::fields`'
Inspector menus, opened at the click (plan 07's third browser pass).

### 10.3 Multi-select and bulk changes

- Selection is the list's `Selection`: the focused card, the marked set, a range anchor.
  Shift-click marks a range within one cell; ⌘-click toggles; a click without modifiers
  peeks.
- **Pickers** on several marked cards are one `edit_all` (a bulk job), as on the list; cards
  that change status move columns by their positions.
- **Dragging** several marked cards is §8.2 with `m > 1`, written as decision 4 says.

## 11. Filtering and display

- **Query:** the list's `QueryBar`, plan 06's language, filtering the replica per keystroke
  (D94). Text goes to the server's search after 250ms; the board shows the hits (§7).
- **Display menu:** the list's display menu (`views::menu::open_live`) with the board's
  items:

| Item | Values | Board default |
| --- | --- | --- |
| Swimlanes | None, Assignee, Priority, Repository, Parent, Cycle | None |
| Order | Manual, Priority, Last updated, Created, Target date, Estimate | Manual |
| Completed issues | Past 14 days, Past 30 days, All | Past 14 days |
| Nest sub-issues | on or off | off |
| Properties | the list's `Prop` toggles | all but Status |

- With an order other than Manual, a hint under the menu's Order says "Drag to reorder needs
  Manual order", and in-cell slots aren't offered.
- **Saved** (decision 7): `Display` gains `lanes: Lanes` and `completed: Completed`, both
  `#[serde(default)]`, so saved list displays read unchanged. The list ignores them; the board
  ignores `grouping`, `style` and `show_closed`. The board reads `Settings.displays["board"]`,
  falling back to `Display::board()`, and folds from `Settings.folded["board"]`.

## 12. Peek and open

As the list (D101):
- A click on a card, or `Space`, opens the peek over the board. `Space` on the same card closes
  it. A click that becomes a drag doesn't open it: gpui starts a drag only after the pointer
  moves past its threshold.
- In the peek, `J`/`K` and `←`/`→` move the board's focus and the peek follows.
- `Enter`, or the peek's expand button, opens the issue page. Back returns to the board with
  focus and scroll kept (§2).
- An edit in the peek that changes status or a lane value moves the card behind it at once.

## 13. Performance

Targets: a 50,000-item Project (GitHub's limit) with 10,000 open issues, on the web build.
- **Drawing** is virtualized on both axes by `Board` (§1.1): only cards in view, plus a margin,
  are built. Uniform heights (decision 6) make a card's place `ix × (height + 8)`.
- **Layout:** `cells` is O(items), plus a sort per cell, which `Order::Manual` can skip by
  reading `Replica::column(status)`, already in board order (a `BTreeSet`), and merging the
  few issues the overlay touches. Without filters it touches each item once.
- **Coalescing:** a burst of watch frames reruns `cells` once per frame (`cx.on_next_frame`),
  not once per frame received.
- **Drags** compute slots from pointer arithmetic against the current `Cells`; no relayout.
- **Placement** for `k = 0` scans the global order once per drop (about 50,000 string
  compares).
- **Overlay:** with §8.5's stored keys, `Pending::view` is O(pending edits) rather than
  O(items) per moved card.
- **Measure:** the implementation notes record `cells` time for a synthetic 50,000-item
  replica, natively and in the browser, and scrolling frame times in the manual pass.

## 14. Gap-fills (flag any you disagree with)

1. **Back restores focus and scroll** from state `Root` keeps for the session, not from
   settings.
2. **A category caption row** sits above the column headers, and categories are spaced
   wider than columns.
3. **Columns are 300px.** Not resizable yet.
4. **Nesting is off inside parent lanes.**
5. **Board cards aren't tinted by status.**
6. **Search results keep board order,** not the server's ranking.
7. **Keyboard moves:** `⌥↑`/`⌥↓` reorder and `⌥←`/`⌥→` change column. D48 names no keys for
   these.
8. **`C` on the board opens the column's composer.** ⌘K "Create issue" still opens the modal.
9. **A drop on a folded column or an empty cell writes no position.**
10. **Cards make room for a drag,** as Linear's do (the user's call, replacing an insertion
    line over dimmed sources): the sources lift out and close up, the target opens a gap,
    and cards slide 150ms to their places. Slots are read against the closed-up stack, so the
    gap doesn't move under a still pointer.
11. **Assignee lanes use the first assignee,** as the list's assignee groups do.

## 15. Tests

- **Pure (`circular-ui`):**
  - `cells`: column order by category; No status only when non-empty; each lane kind; empty
    lanes hidden; folds; the completed window; nesting; the query filter; search hits keep
    board order; drafts on top.
  - `place`: a middle slot; `k = 0` with hidden items before `t0` (lands directly above it,
    not at the global top); `k = 0` when `t0` is first (`after: None`); an empty cell (no
    position); a folded column; another order (fields only); a no-op; a chain of three; lane
    patches for each lane kind, assignee swaps keeping other assignees; repo lanes and parent
    cycles refused; nested slots.
  - `step`: each direction, cell ends, lanes, folded columns skipped.
  - `Route::Board` round trips. The key table's shadowing test covers `Scope::Board`.
- **Client (`circular-client`):** a chain of moves shows in order through the overlay; an undo
  after an overlaid move; a failed middle move drops the later ones; drafts on top.
- **metor-gpui:** slot from pointer position, the visible index range with and without lanes,
  `EdgeScroll` speed, `ClampedText` line counts.
- **Server:** `db_api_write_move_key` checks a move stores the key between its neighbours
  without paging the order (requests counted on `FakeGitHub`), and that the coalesced `order`
  pass later agrees (decision 8). `live_writes` gains the `afterId` move (§8.4).
- **GUI (`db_ui_board_*`, serial):** `tests/support`'s fixture gains enough issues across
  statuses, assignees and priorities, and `FakeGitHub` exposes a Project's order for asserts.
  - `db_ui_board_columns_and_lanes`: `G B` opens it; columns follow the statuses; a webhook
    change moves a card; lanes by assignee and by priority; a folded column stays folded after
    a reload; the query filters.
  - `db_ui_board_drag`: a card dragged between two cards of another column shows there at once,
    then the fake's status and order match and `pending` is empty; a drop at the top of a
    column with hidden items lands above the first visible card; a cross-lane drop sets the
    priority; a refused write rolls back with a toast. The drag is simulated with
    `VisualTestContext::simulate_mouse_down/move/up` at bounds `Board` reports; if that proves
    unreliable, the test calls `BoardView::drop` and the mouse path is left to the browser
    pass.
  - `db_ui_board_bulk_move`: two marked cards dragged together land in order; a picker on
    marked cards is one job.
  - `db_ui_board_quick_create`: `+` in a column, a title, Enter: the draft shows at the top,
    then the issue, with the column's status; in an assignee lane the assignee is set.
  - `db_ui_board_keys_and_peek`: J/K and ←/→ focus; `S` moves the card and the focus follows;
    `⌥↓` reorders; Space peeks and J follows; Enter opens the page; Back keeps the focus.
- **Browser:** a manual pass closes the plan: drag feel, edge scrolling, a large Project's
  scrolling, recorded in the implementation notes.

## 16. Implementation steps

1. **Order and moves on the server.** Run `live_position_order_matches_board` (plan 02
   gap-fill 7) and the new `afterId` live test, and check a `reordered` delivery's payload
   (decision 8 (c)). Then decision 8's server change, with `db_api_write_move_key`.
2. **`Pending`** (§8.5, §9): keys against the overlay, failed chains, drafts on top.
3. **metor-gpui** `sphw/circular-widgets`: `Board`, `EdgeScroll`, `ClampedText`, each in the
   gallery. Pin the rev.
4. **Shared pieces:** `QueryBar` and `Selection` out of `views/list.rs`, the `layout.rs`
   split, `PageEvent`. The list's tests still pass unchanged.
5. **The page:** `Route::Board`, the sidebar item, `G B`, `cells`, `BoardView` with columns,
   folds, lanes, cards, progress and nesting, and the display menu.
6. **Drag and drop:** `place`, `move_cards`, refused targets, edge scrolling, bulk drags.
7. **Keys, menus and peek:** `Scope::Board`, `step`, the right-click menu, keyboard moves.
8. **Quick-create:** the compact composer and cell prefixes.
9. **Tests, measurement and docs:** the `db_ui_board_*` suite, the performance figures (§13),
   the browser pass, implementation notes, and CLAUDE.md's layout table (`board`,
   `views::board`).

## 17. Acceptance criteria

- `G B` shows every status as a column in category order, with cards in the Project's order.
- Dragging a card to another column, or within one, shows at once, and GitHub's Project
  shows the same status and order afterwards. Dragging several keeps their order. A refused
  write rolls back with a message.
- A move made on GitHub's own board appears in an open Circular board without a reload.
- Swimlanes by each of the five fields work, and cross-lane drops write the lane's value.
- Quick-create in a column makes an issue with that column's status at its top.
- The keyboard alone can move focus, change status and reorder.
- A 50,000-item Project scrolls smoothly, and a drop's write does no work proportional to the
  Project's size.
- `just check` and `just test` pass.

## Implementation notes

- **Steps 1 and 2 (2026-12-12).**
  - A successful move stores its key with `SyncEngine::store_move`. The key goes between the
    new neighbour's and the next stored key, compared bytewise (`COLLATE "C"`) as the client
    sorts.
  - The move then queues one `order` target due in 10 minutes (`ORDER_CHECK`). Targets
    coalesce to the earliest due time, so a burst costs one pass. A refused move queues the
    pass at once.
  - Webhook `reordered` signals queue the pass after 30 s (`ORDER_DEBOUNCE`).
  - `db_api_write_inline` checks the key and that no `ProjectItemIds` page was read.
  - `Pending` keeps each move's key from `apply`, computed against the shown keys: the
    replica's, with pending moves and drafts. It skips malformed keys, which `between` refuses.
    Undo's `after` reads the same shown order. `moves_chain_against_the_overlay` tests it.
  - Drafts sit above the first shown key. `Pending::draft` now takes the replica.
  - **Still to do from step 1:** the live checks, `live_position_order_matches_board`, the
    `afterId` live move and a recorded `reordered` payload. They need the `CIRCULAR_LIVE_*`
    credentials.
- **Step 4 (2026-12-12).**
  - `views::query::QueryBar` is an entity that owns the field. It resolves the query on every
    replica change, searches, and draws the bar with an optional Display button. It emits
    `Edited` (the page puts the text in its route) and `Changed` (the page lays out again).
    The list no longer observes the workspace itself.
  - `views::select::Selection` is plain data: focus, marks and anchor, with `focus`, `toggle`,
    `range`, `retain` and `targets`.
  - `views::PageEvent` replaces `ListEvent`.
  - `layout`'s `Entry`, `in_scope`, `group_*` and `compare` are crate-visible. They still take
    the list's `Inputs`; reshaping them for the board waits for `board.rs` in step 5.

- **Steps 3, 5 to 7 (2026-12-12).**
  - **metor-gpui `7c70075f`** (`sphw/circular-widgets`): `board::Board`, `drag::EdgeScroll`
    and `ClampedText`, each with a gallery page. The pinned gpui already clamps to n lines
    (`line_clamp` with `text_ellipsis`), so `ClampedText` is thin. The widget's `can_drop`
    gets no slot, so `board::can_drop` is pure over `Cells` (which carries parents and
    drafts), and a drop on a slot inside a nested group lands after the group (§8.3).
  - **`views::board::BoardView`** owns a `QueryBar`, a `Selection` and the widget. Its
    delegate, `Cards`, keeps the laid-out `Cells`, the display and a copy of the selection.
    `Root` keeps the view for the workspace's session, so Back returns to its focus and
    scroll (gap-fill 1). The sidebar item, `G B`, the keys, the right-click menu (with Move
    to top and bottom) and the display menu are wired.
  - **Moves by key:** `⌥↑`/`⌥↓` are drops one slot over. `⌥←`/`⌥→` are drops whose positions
    are stripped, so the card keeps its place.
  - **Not done yet** at this step: the caption row, quick-create and `C` came with steps 8
    and 9 (below).
  - `db_ui_board_moves_and_keys`: `G B`, a move by key, a drop that writes status and
    position in one request, a reorder by key, a refused move rolling back, and Space.
- **Step 8 (2026-12-12).** `CreateModal::compact` is the inline composer with the title at
  `TEXT`, the repo, priority, assignee and label chips, and the rest behind "…", at a fixed
  `COMPACT_HEIGHT`. Enter creates and keeps it open, ⌘Enter creates and closes, Escape or
  a click elsewhere with an empty title closes it. It is the widget's cell prefix. The
  column header's `+` opens it in the first lane; a `+` per cell in lanes isn't drawn yet.
  `C` on the board opens it in the focused card's cell, else the first unfolded column. In
  the No status column the draft starts in the first unstarted status, as the modal does.
  `db_ui_board_moves_and_keys` covers C, Enter, the issue landing on top in Todo, and
  Escape.

- **Dragging on the web (2026-12-12).**
  - **metor-gpui `8cdd5840`:** gpui draws a drag preview as its own root, so it inherited no
    font and fell back to `.SystemUIFont`, which the web lacks. Resolving it panicked
    mid-frame, and since wasm can't unwind, gpui's borrow stayed held and every later input
    failed. The card preview and the table's drag chip now set `font_family`.
    `db_ui_board_mouse_drag` drives a real mouse drag (it can't catch the font, which exists
    natively).
  - **metor-gpui `6501755c`:** cards make room for a drag (gap-fill 10). Each card's slide is
    keyed by card and cell and kept for the cards drawn last frame only; a card new to its
    cell, such as one just dropped, appears at its place at once.

- **Step 9 (2026-12-12).**
  - **metor-gpui `219fbe44`:** `BoardDelegate::column_space`, `caption` and
    `render_cell_action`. The board spaces categories 24px apart (16px beyond the gutters'
    8), names each over its first column in a 24px caption row (No status shares the
    backlog's), and shows a `+` in a hovered lane cell's top right corner, which opens the
    composer there. Without lanes the header's `+` does that, so cells show none.
  - **Tests:** `db_ui_board_columns_and_lanes` (a GitHub-side move arriving live, assignee
    lanes, the query, quick-create in a lane setting the assignee, a cross-lane drop, a fold
    surviving a round trip), `db_ui_board_bulk_move` (two marked cards dragged by mouse keep
    their order in the fake's Project, then one bulk status job) and
    `db_ui_board_keys_and_peek` (J/K, ←/→, S with the focus following, ⌥↓, peek following J,
    Enter, and Back keeping the focus). `BoardView::change_display` serves the display menu
    and the tests.
  - **Measurement** (`board::tests::cells_at_fifty_thousand_items`, ignored; release,
    native): 50,000 items, 10,000 open, in three statuses and three assignees.

    | | before | after |
    | --- | --- | --- |
    | `cells`, all 40,000 closed in the Done window | 42 ms | 24 ms |
    | `cells`, the closed ones past the window | | 16 ms |
    | `cells`, lanes by assignee | 60 ms | 34 ms |
    | `place`, any drop | 21 ms | 1 ms |

    `layout::Entry` held two `Cow`s, 592 bytes, since a `Cow` is as large as its owned
    value; `Shown` boxes the owned case, so an entry is 40 bytes, and the list gains too.
    `place` sorted every entry and built two 50,000-entry maps per drop; it now sorts
    borrowed keys and builds entries for the dragged cards only. `cells` builds its issue map
    only for parent lanes and works out each card's lane once. What remains is mostly the
    replica's 50,000 `BTreeMap` lookups and the per-cell sorts, run once per change (watch
    frames are coalesced), never while scrolling or dragging. Browser timings and
    scrolling frame times wait for the manual pass.

- **Board and create design pass (2026-12-12).** After a look at the web build.
  - **Drop targets** (metor-gpui `08a2fbad`, `sphw/board-design`): a cell or folded column that takes
    the drag is outlined, not tinted: a 1px line in `Theme::drop_outline()` (the
    `text_selection` hue at full strength, a muted blue in Dark) round a faint
    `Theme::drop_fill()` (the same hue at 12%), at the card radius, 6. `theme.drop_target`
    is unchanged, since metor-panel's outline, pivot and value strip use it.
  - **Lanes are cards.** Each lane is a card (radius 6, `border_primary` hairline,
    `bg_elevated` at half strength) holding its band and its row of cells, 8px from the next
    (`LANE_GAP`), with a 4px foot under its cells so an outline clears its edge. The columns
    sit a gutter in from the board's edge with lanes, so the first and last cells clear the
    card's sides. The band has no fill or rule: its content is drawn as the list heads its
    groups (chevron 10px `text_tertiary`, the icon, the name in `TEXT` `text_secondary`, the
    count `text_tertiary`, 6px apart), and still holds to the viewport's left edge.
  - **Folded columns with lanes:** the rail sits once in the header row, a header tall, with
    the status icon and the count; it names the column on hover and unfolds on a click. Each
    lane shows the column as a plain `bg_secondary` strip, so nothing crosses the lanes'
    cards and no text is cut. Without lanes the rail is as before.
  - **The create modal** is the sub-issue composer's card, 640px wide (never wider than the
    window less 24px each side), over the scrim: the repo chip and "New issue" head it, then
    the status and a borderless `HEADING` title, the description (at least 96px), the
    property chips, and a footer with Create more (metor's switch), Cancel and "Create issue
    ⌘↵". It no longer uses metor's `Modal`, whose 520px cap the 620px fields overflowed.
    The board's quick-create card shares its parts and draws its border in
    `Theme::focus_ring()` instead of `control_active`.
11. **Second design pass, after the browser look.** With lanes, a folded column's header is its
    icon over its count with no box until hovered, and its strip in each lane is faint. Each
    column's `+` moves from the header into every lane's band, at the column's right edge. A
    folded column is 44 px: its 36 px rail and a gutter either side. The quick-create card's
    chips are icons only, named in tooltips, since the card is a column wide.
