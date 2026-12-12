# Plan 09: The planning Gantt (metor-gpui)

Plan 09 builds the widget plan 10's timeline and charts draw with (D21). It lives in
metor-gpui on the `sphw/circular-widgets` branch, is pinned by rev (D98), and gets a gallery
page. It knows nothing about issues: rows, dates and links come from a delegate, and edits come
back as events, as `Board` works (plan 08).

- a day-granular time axis with discrete scales, a ruler and a today line
- rows in a tree the delegate supplies, virtualized, with a label column the delegate draws
- bars dragged to move, and resized from either end, snapping to days
- summary brackets for parent rows, and rows without dates that take a drawn bar
- the four link kinds drawn as routed arrows; links drawn by dragging from one bar end to
  another; links shown as violated or as stubs
- ghost bars the owner sets while a drag is under way (D115's preview)
- rows reordered and reparented by dragging their labels

metor-ci's read-only `Gantt` stays as it is.

## Decisions

Settled 2026-12-12: the user chose the recommendation for all three. Decision 1 is D117, which
amends D21's wording. The options are kept for the record.

1. **Widget shape.** D21 says to extend `Gantt`. That widget draws CI runs: microsecond
   times, continuous zoom, one canvas, a fixed label gutter of plain text and FS arrows only,
   and metor-ci uses it in two places.
   - (a) A new widget, `plan::Plan<D: PlanDelegate>`, sharing `timeline`'s `Interval` and tick
     arithmetic with `Gantt`. `Gantt` is untouched.
   - (b) Extend `Gantt` with an editable mode, as D21 reads: its model gains dates, link
     kinds, a row tree and per-row content, behind a mode flag.
   - (c) As (a), then port metor-ci's two uses to `Plan` and remove `Gantt`.

   **Recommendation: (a).** The two differ in nearly everything but the axis: days against
   microseconds, delegate-drawn rows against plain labels, editing against hover readouts.
   A mode flag would make every `Gantt` path branch, and metor-ci would carry code it never
   uses. Sharing `timeline` keeps the axis maths in one place. This amends D21's wording, not
   its intent, so it is recorded as a decision. Under (b) §1 becomes a list of `GanttModel`
   additions and metor-ci's rev bump must be checked against them. (c) adds a metor-ci
   change to this plan.

2. **Time scale.**
   - (a) Discrete scales, as Linear's: Week, Month, Quarter and Year, a fixed width per day
     at each (48, 16, 6 and 2 px). ⌘-wheel and the owner's keys step between them around the
     pointer or the selection; plain wheel scrolls rows, shift-wheel and drag on the ruler pan.
   - (b) Continuous zoom, as `Gantt` has, with the ruler choosing its units.
   - (c) Discrete scales, with continuous zoom between them on ⌘-wheel.

   **Recommendation: (a).** Day snapping and the ruler stay legible at every scale, a scale is
   a setting the owner can save, and bars don't shimmer as widths change. Under (b) the ruler
   reuses `tick_step`, and the owner saves a pixels-per-day value instead.

3. **Drawing a link.**
   - (a) From a bar's end. Hovering a bar shows a small handle past each end; dragging one onto
     another bar's end makes the link those ends imply: finish to start FS, start to start SS,
     finish to finish FF, start to finish SF, with no lag. The link runs from the bar dragged
     from (the predecessor) to the bar dropped on.
   - (b) Always FS from a bar's finish to the bar dropped on; the kind and lag are changed in the
     link's menu.
   - (c) No drawing: links are added from a menu ("Add predecessor…") only.

   **Recommendation: (a).** It is the common Gantt gesture, and each kind is one drag. Lags
   are rare enough for the link's menu (plan 10). Under (b) the handles exist only past the
   finish. Under (c) §6.2 goes.

## 1. Shape

```rust
pub struct Plan<D: PlanDelegate> { /* scroll, scale, gesture, ghosts, layout */ }

pub trait PlanDelegate: 'static + Sized {
    type Row: Clone + Eq + Hash + 'static;   // the owner's id, such as an issue id

    fn rows(&self) -> &[PlanRow<Self::Row>];  // in display order, collapsed rows left out
    fn links(&self) -> &[PlanLink<Self::Row>];
    fn render_label(&mut self, row: &PlanRow<Self::Row>, selected: bool, window: &mut Window,
                    cx: &mut Context<Plan<Self>>) -> AnyElement;
    fn can_reorder(&self, rows: &[Self::Row], target: RowTarget<Self::Row>) -> bool { true }
    fn before_render(&mut self, _cx: &mut Context<Plan<Self>>) {}
}

pub struct PlanRow<R> {
    pub id: R,
    pub depth: u8,
    pub span: Span,          // Bar, Summary, Undated, or a section header
    pub color: Hsla,         // the bar's fill; the owner picks it, such as a status color
    pub faint: bool,         // drawn at reduced opacity, such as a closed issue
    pub fixed: bool,         // shown but not editable, such as a stub (D39)
}

pub enum Span {
    Bar { start: Date, end: Date },        // inclusive days (D49)
    Summary { start: Date, end: Date },    // a bracket; not dragged
    Undated,                               // a bar can be drawn across the row
    Section(SharedString),                 // a header row, such as "Unscheduled"
}

pub struct PlanLink<R> {
    pub id: u64,
    pub from: R,                 // the predecessor
    pub to: R,                   // the successor
    pub kind: LinkKind,          // Fs | Ss | Ff | Sf
    pub lag_days: i32,
    pub state: LinkState,        // Met | Violated | Stub
}
```

Dates are `jiff::civil::Date`, as metor-gpui's `DatePicker` uses. `LinkKind` is the widget's
own enum; Circular maps its meta `LinkKind` onto it.

**Methods:** `new(delegate)`, `delegate()`/`delegate_mut()`, `set_scale(Scale)`, `scale()`,
`set_ghosts(Vec<Ghost<R>>)` and `clear_ghosts()`, `select(Option<R>)`, `selected()`,
`reveal(row)` (scrolls it and its bar into view), `scroll_to(Date)`, `today()` (scrolls to
today), and `gesture()` (what is being dragged, if anything).

**Events (`PlanEvent<R>`):**

| Event | When |
| --- | --- |
| `Moving { row, start, end }` | a move or resize reaches a new day, and when it starts |
| `Moved { row, start, end }` | the pointer is released with the bar on new days |
| `Drawn { row, start, end }` | a bar is drawn across an undated row |
| `Canceled` | Escape during a gesture, or the bar released where it began |
| `Linking { from, from_end, to: Option<(R, End)> }` | a link drag is over a bar end, or none |
| `Linked { from, from_end, to, to_end }` | a link drag is released on a bar end |
| `Reordered { rows, target: RowTarget<R> }` | labels dropped among other rows |
| `Click { row, modifiers }`, `DoubleClick { row }` | a label or bar clicked |
| `ContextMenu { target: MenuTarget<R>, position }` | right-click on a row, bar or link |

The owner turns `Moving` into ghosts (plan 10 §5) and `Moved` into a write. The widget never
moves a bar on its own beyond the gesture: after `Moved` it draws the row where the delegate
says, so an owner that previews and waits for confirmation keeps the old bar in place.

## 2. Time axis

- **Scales** (decision 2): `Scale::{Week, Month, Quarter, Year}`, 48, 16, 6 and 2 px per day
  at UI scale 1, times `ui_scale`. A day's x is `(date - origin).days * px_per_day`, so all
  hit testing is arithmetic.
- **Extent:** the plot spans from 8 weeks before the earliest bar to 26 weeks after the latest,
  or to today ± 26 weeks when there are none, and grows as bars are dragged past its edge.
- **Ruler** (two rows, 40 px): the upper row names the larger unit (months at Week and Month,
  quarters at Quarter, years at Year), the lower row the smaller (days at Week, weeks at Month,
  months at Quarter and Year). Text in `LABEL_SIZE` and the secondary text color.
- **Today** is a 1 px line in `control_active` down the plot, with its date in the ruler. The
  owner passes the date with `set_today`, so tests aren't tied to the clock.
- **Gridlines:** faint verticals at the lower ruler's units; weekends are not shaded, since
  durations count every day (D20).

## 3. Rows

- **Height:** 32 px per row (`CONTROL_HEIGHT` + 4), uniform, so rows are virtualized by
  arithmetic as the board's cards are; only rows in view, plus a margin, are built.
- **Label column:** a 280 px column on the left, resizable by dragging its edge (180–480 px),
  sticky while the plot scrolls sideways. The delegate draws each label; the widget indents it
  by `depth` × 16 px and draws the selection fill (`selection_bg`) across label and plot.
- **Sections:** a `Section` row draws its text in the label column and a rule across the plot.
- **Reordering:** dragging a label moves the selected rows (or the dragged one). While over
  another row, the upper or lower quarter means before or after it, and the middle means into
  it as its last child; the widget draws a 2 px line or tints the row. `RowTarget` is
  `Before(r)`, `After(r)` or `Into(r)`; `can_reorder` refuses a target, which then shows
  nothing and drops nothing. Edge scrolling uses `drag::EdgeScroll`.

## 4. Bars

- **Bar:** from the start day's left edge to the end day's right edge, 20 px tall, centred in
  the row, `CONTROL_RADIUS` corners, filled with `color` at 85% (40% when `faint`). Hover
  lightens it; the selected row's bar has a 1 px `control_active` border.
- **Summary:** a bracket over the same span: a 4 px bar with 6 px downward ends, in the text
  color at 60%. Not draggable.
- **Undated:** nothing until hovered, when a faint 1-day bar follows the pointer; dragging
  across the row draws a bar (`Drawn`).
- **Ghost:** a dashed outline (1 px, `control_active`) at a ghost's days on its row, over the
  row's own bar. A ghost for a row not in view is counted in the corner of the plot ("3 more
  below"); the owner passes counts for rows not on the chart.
- **Shapes** are rounded rectangles only (D102), handles included.

## 5. Editing

- **Move:** drag a bar's body. **Resize:** drag within 6 px of either end; the cursor shows
  `ResizeLeftRight`. Both snap to whole days, keep at least one day, and start after gpui's
  drag threshold.
- **During the gesture** the bar follows the pointer, and the widget emits `Moving` each time
  the day changes. The plot edge-scrolls when the pointer nears it.
- **Release** emits `Moved` or `Canceled`; Escape cancels. Ghosts stay until the owner clears
  them, so a preview can outlive the gesture (D115).
- **`fixed` rows** show a not-allowed cursor and don't drag.
- **Keys** are the owner's: it calls `select`, `reveal`, and `nudge(row, start_days,
  end_days)`, which runs the same `Moving` and `Moved` path as a drag.

## 6. Links

### 6.1 Drawing

- **Routes:** from the predecessor's finish (FS, FF) or start (SS, SF) to the successor's start
  (FS, SS) or finish (FF, SF), as orthogonal elbows: out 8 px from the anchor, along the row
  gap, then into the target with an arrowhead. Lags shift nothing; the arrow joins the bars
  where they are.
- **States:** `Met` in the secondary text color, `Violated` in the danger color, `Stub`
  dashed (D39).
- Only links touching a row in view, or crossing it, are drawn: links are indexed by their
  row range once per layout.
- **Hover** thickens a link; a right-click opens the owner's menu (`MenuTarget::Link(id)`).

### 6.2 Creating (decision 3)

Hovering a bar shows an 8 px rounded square handle 4 px past each end. Dragging one draws a
line to the pointer; over another bar its nearer end highlights and the widget emits
`Linking`. Release over an end emits `Linked`, and anywhere else cancels. The owner decides
whether the link is allowed (plan 10 refuses cycles) and draws it once it exists.

## 7. Performance

Up to 5,000 rows and 10,000 links stay smooth: rows by arithmetic, links by row range, and the
ruler built per visible unit. `Moving` fires per day, not per pointer move, so the owner's
preview runs at most a few times a second.

## 8. Gallery and tests

- **Gallery:** a "Plan" page with 200 rows in a three-level tree, an Unscheduled section, links
  of every kind (one violated, one stub), the scale switcher, and ghosts computed by a toy
  rule (pushing FS successors) so the preview can be tried.
- **Unit tests (`plan::geometry`):** day ↔ x at each scale, the visible row range, the label
  drop target from y, link routes for each kind, the extent growing past the edge.
- **Gpui tests:** a move and a resize snap to days and emit `Moving` once per day; Escape
  cancels; drawing a bar on an undated row; a link drawn from finish to start emits `Linked`
  with FS ends; a reorder drop emits `Reordered` with `Into`; a refused reorder drops nothing;
  ghosts survive the gesture until cleared.

## 9. Implementation steps

1. `plan::geometry`: scales, extent, row and link layout, with its unit tests.
2. The widget: axis, ruler, today, rows, labels, bars, summaries, sections, virtualization.
3. Editing: move, resize, draw, ghosts, `nudge`, events.
4. Links: routes, states, creation.
5. Reordering rows.
6. The gallery page and gpui tests. Pin the rev in Circular.

## 10. Acceptance criteria

- The gallery's Plan page scrolls 200 rows and 10 links per row smoothly on the web build.
- Bars move and resize by whole days; every kind of link can be drawn by dragging.
- Ghosts show and stay until cleared; Escape restores the bar.
- metor-ci builds against the new rev unchanged.
- `cargo clippy -D warnings` and the metor-gpui tests pass, natively and for wasm32.

## Gap-fills (flag any you disagree with)

1. **Rows are 32 px** and the label column starts at 280 px, resizable.
2. **Weekends aren't shaded**, since every day counts (D20).
3. **The extent** reaches 8 weeks before the first bar and 26 weeks after the last.
4. **Ghosts for rows not shown** are only counted, by the owner, in the plot's corner.
5. **A link dropped on its own bar** cancels.

## Implementation notes

Built in metor `a545339c` (`libs/metor-gpui/src/plan/`), pinned in Circular.

1. **Scrolling is the widget's own.** It keeps `left`, a fractional day at the plot's left edge,
   and `top` in pixels, rather than using a scroll container. Rows are one height and days one
   width, so every hit test is arithmetic. The view is clamped to the extent in gap-fill 3.
2. **A press becomes a drag after 4 px.** While a drag is under way the widget listens at the
   window for moves, the release and Escape, so a drag that leaves the plot keeps going. Bar drags
   scroll at the left and right edges, label drags at the top and bottom, and link drags at all
   four, using `EdgeScroll::speed`.
3. **Moves snap by the day under the pointer; resizes by the nearest day boundary.** A drawn bar
   runs from the day pressed to the day under the pointer. `Moving` fires as the drag starts and
   again each time the days change, so an owner recomputes ghosts once per day, not per frame.
4. **Link handles** are 8 px squares 4 px past each end of a hovered bar. A link drag snaps to
   whichever end of the bar under the pointer is nearer, and a drop on the bar it started from
   cancels (gap-fill 5).
5. **Reordering asks `can_reorder` for each target.** A refused target draws nothing and shows
   the not-allowed cursor. A row is dropped Before, After or Into another by the upper, lower or
   middle third of its height.
6. **The wheel**: horizontal travel, or vertical with Shift, pans; with ⌘ or Ctrl, every 40 px
   steps the scale, keeping the day under the pointer in place; otherwise it scrolls rows.
7. **Not yet measured:** gallery page (28 tasks in four epics) hasn't been timed at 200 rows in a
   browser. That's for the browser pass with plan 10's first screen.
