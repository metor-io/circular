//! The board page (plan 08): status columns of cards, optionally split into swimlanes, laid out
//! by [`board::cells`](crate::board::cells) and drawn by metor-gpui's `Board`.
//!
//! This module draws the parts: cards (§5), column headers and folded rails (§3.2) and lane
//! bands (§4). Every card has one height per display, so the board virtualizes on both axes.

use std::collections::BTreeSet;

use circular_types::{IssueId, IssueState, Slug, StatusCategory};
use gpui::{
    AnyElement, App, ClipboardItem, Context, ElementId, Div, Entity, EntityId, EventEmitter, FocusHandle, Focusable,
    KeyDownEvent, Pixels, Point, Render, Stateful, Subscription, WeakEntity, Window, div, prelude::*, px,
};
use metor_gpui::board::{Board, BoardDelegate, BoardEvent};
use metor_gpui::menu::{menu_card, menu_item, menu_separator};
use metor_gpui::{Avatar, ClampedText, CONTROL_HEIGHT, Icon, StateTone, Theme, TooltipText, theme};

use crate::app::{History, navigate, navigate_with};
use crate::board::{Card, Cells, Column, Direction, Drop, Focus, Inputs, Lane, cells, default_folds, place};
use crate::keys::{self, Action};
use crate::layout::{Completed, Display, GroupValue, Lanes, Order, Prop};
use crate::route::Route;
use crate::settings::Settings;
use crate::views::PageEvent;
use crate::views::create::{Closed as CreateClosed, CreateModal};
use crate::views::fields::{Field, Values, category_label, open_for_issues};
use crate::views::list::{change_display, issue_path, issue_route};
use crate::views::menu::{self, Choice, Kind, Pick};
use crate::views::query::{OpenDisplay, QueryBar, QueryEvent};
use crate::views::select::Selection;
use crate::platform;
use crate::views::common::{
    Leaving, float_menu,
    SMALL, TEXT, icon_action, label_pill, option_color, priority_icon, progress_pill, short_date, status_icon,
};
use crate::workspace::{Status, WorkspaceState};

/// A column's width (gap-fill 3).
pub const COLUMN_WIDTH: f32 = 300.0;
/// A folded column's rail.
pub const RAIL_WIDTH: f32 = 36.0;
/// Space between columns of one category, which the board's gutters make, and between
/// categories (gap-fill 2).
pub const COLUMN_GAP: f32 = 8.0;
pub const CATEGORY_GAP: f32 = 24.0;
/// The column headers' and lane bands' height.
pub const HEADER_HEIGHT: f32 = 36.0;
/// Space between cards.
pub const CARD_GAP: f32 = 8.0;
/// How far a nested card sits right of its parent (§6.2).
pub const NEST_INDENT: f32 = 16.0;

const PAD: f32 = 10.0;
const KEY_ROW: f32 = 16.0;
const ROW_GAP: f32 = 6.0;
/// The theme's line height for `TEXT`.
const TITLE_LINE: f32 = TEXT * 4.0 / 3.0;
const CHIP: f32 = CONTROL_HEIGHT - 4.0;

/// Properties drawn in a card's chip row.
const CHIP_PROPS: [Prop; 6] = [Prop::Priority, Prop::Progress, Prop::Labels, Prop::Estimate, Prop::Cycle, Prop::Target];

/// Whether cards under `display` have a chip row.
fn has_chips(display: &Display) -> bool {
    CHIP_PROPS.iter().any(|p| display.shows(*p))
}

/// Every card's height under `display` (decision 6): about 104px with chips, 72px without.
pub fn card_height(display: &Display) -> f32 {
    let base = PAD * 2.0 + KEY_ROW + ROW_GAP + TITLE_LINE * 2.0;
    if has_chips(display) { base + ROW_GAP + CHIP } else { base }
}

/// How a card draws, beyond its issue.
#[derive(Clone, Copy, Debug, Default)]
pub struct CardState {
    pub depth: u8,
    /// Focused after a key moved the focus (the list's `lit` rule).
    pub lit: bool,
    pub marked: bool,
    /// Whether any card is marked, so every card shows its check box.
    pub marking: bool,
}

/// One card (§5). Fills its slot's width less the nesting indent.
pub fn card(w: &WorkspaceState, id: &IssueId, display: &Display, state: CardState, cx: &App) -> AnyElement {
    let theme = theme(cx);
    let Some(view) = w.pending.view(&w.replica, id) else {
        return div().into_any_element();
    };
    let (issue, item) = (&view.issue, &view.item);
    let replica = &w.replica;
    let ws = replica.workspace.as_ref().map(|w| &w.spec);
    let draft = w.pending.is_draft(id);
    let open = issue.state == IssueState::Open;

    let repo = replica.repos.get(&issue.repo).map_or("?", |r| r.spec.name.as_str());
    let key = if draft { format!("{repo}#…") } else { format!("{repo}#{}", issue.number) };
    // A sub-issue not nested under its parent names it after its own key (gap-fill 8).
    let parent = issue
        .parent
        .as_ref()
        .filter(|_| state.depth == 0)
        .and_then(|p| crate::views::list::issue_path(replica, p))
        .map(|p| format!("↳ {}#{}", p.repo, p.number));
    let assignees: Vec<_> = issue.assignees.iter().filter_map(|u| replica.users.get(u)).collect();
    let key_row = div()
        .h(px(KEY_ROW))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .text_size(px(SMALL))
        .when(state.marking, |r| r.child(check(state.marked, &theme)))
        .when(display.shows(Prop::Key), |r| {
            r.child(
                div()
                    .flex_none()
                    .text_color(if draft { theme.text_tertiary } else { theme.text_secondary })
                    .child(key),
            )
        })
        .children(parent.map(|p| div().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(theme.text_tertiary).child(p)))
        .when(display.shows(Prop::Pull), |r| r.children(crate::views::pull::pull_chip(replica, id, cx)))
        .child(div().flex_1())
        .when(display.shows(Prop::Assignees), |r| {
            r.children(assignees.first().map(|u| Avatar::new(u.spec.login.clone()).url(u.spec.avatar_url.clone()).size(KEY_ROW)))
                .when(assignees.len() > 1, |r| {
                    r.child(div().text_color(theme.text_tertiary).child(format!("+{}", assignees.len() - 1)))
                })
        });

    let title = ClampedText::new(issue.title.clone(), 2)
        .line_height(TITLE_LINE)
        .reserve()
        .text_size(px(TEXT))
        .text_color(if open { theme.text_primary } else { theme.text_secondary });

    let chips = has_chips(display).then(|| {
        let muted = |text: String| chip(&theme).text_color(theme.text_secondary).child(text);
        let done_subs = issue
            .sub_issues
            .iter()
            .filter(|s| replica.issues.get(*s).is_some_and(|i| i.spec.state != IssueState::Open))
            .count();
        let labels: Vec<_> = issue.labels.iter().filter_map(|l| replica.labels.get(l)).collect();
        let today = platform::today();
        div()
            .h(px(CHIP))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .overflow_hidden()
            .text_size(px(SMALL))
            .when(display.shows(Prop::Priority) && item.priority.is_some(), |r| {
                r.child(chip(&theme).child(priority_icon(item.priority, &theme)))
            })
            .when(display.shows(Prop::Progress) && !issue.sub_issues.is_empty(), |r| {
                r.child(progress_pill(done_subs, issue.sub_issues.len(), cx))
            })
            .when(display.shows(Prop::Labels), |r| {
                r.children(labels.iter().take(2).map(|l| label_pill(&l.spec.name, &l.spec.color, cx)))
                    .when(labels.len() > 2, |r| r.child(muted(format!("+{}", labels.len() - 2))))
            })
            .when_some(item.estimate.filter(|_| display.shows(Prop::Estimate)), |r, e| {
                r.child(muted(ws.map_or(e.to_string(), |w| w.estimate_scale.label(e))))
            })
            .when_some(
                item.cycle
                    .as_ref()
                    .filter(|_| display.shows(Prop::Cycle))
                    .and_then(|c| ws?.iterations.iter().find(|it| &it.id == c)),
                |r, it| r.child(muted(it.title.clone())),
            )
            .when_some(item.target.filter(|_| display.shows(Prop::Target)), |r, t| {
                let overdue = open && t < today;
                r.child(
                    chip(&theme)
                        .text_color(if overdue { theme.state_color(StateTone::Failure) } else { theme.text_secondary })
                        .child(short_date(t, today)),
                )
            })
    });

    // The id keeps the card's hover state, so moving onto it redraws at once.
    div()
        .id(gpui::SharedString::from(format!("card-{id}")))
        .debug_selector(|| format!("card {id}"))
        .ml(px(NEST_INDENT * f32::from(state.depth)))
        .h(px(card_height(display)))
        .p(px(PAD))
        .flex()
        .flex_col()
        .gap(px(ROW_GAP))
        .rounded(px(6.0))
        .border_1()
        .bg(if state.marked { theme.selection_bg } else { theme.surface_bg() })
        .border_color(if state.lit { theme.control_active } else { theme.border_primary })
        .hover(|s| s.border_color(theme.text_tertiary))
        .cursor_pointer()
        .child(key_row)
        .child(title)
        .children(chips)
        .into_any_element()
}

/// A chip's frame (D102): a rounded rectangle at metor's chip height.
fn chip(theme: &Theme) -> Div {
    div()
        .flex_none()
        .h(px(CHIP))
        .px(px(6.0))
        .flex()
        .items_center()
        .gap(px(4.0))
        .rounded(px(metor_gpui::row::PILL_RADIUS))
        .border_1()
        .border_color(theme.border_primary)
}

/// A card's check box, shown while any card is marked.
fn check(marked: bool, theme: &Theme) -> Div {
    div()
        .flex_none()
        .size(px(14.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(3.0))
        .border_1()
        .border_color(if marked { theme.control_active } else { theme.border_primary })
        .when(marked, |m| m.bg(Theme::dim(theme.control_active, 0.25)).child(Icon::Check.svg(10.0, theme.control_active)))
}

/// A column's status icon, as the list draws it.
fn column_icon(w: &WorkspaceState, column: &Column, theme: &Theme) -> Div {
    let color = column
        .status
        .as_ref()
        .and_then(|s| w.replica.workspace.as_ref()?.spec.status(s))
        .map_or(theme.text_tertiary, |s| option_color(&s.color));
    status_icon(column.status.as_ref().map(|_| column.category), color, 14.0)
}

/// What a column's count says: done and canceled columns name their window (decision 2).
fn count_label(column: &Column, display: &Display) -> String {
    let finished = matches!(column.category, StatusCategory::Done | StatusCategory::Canceled);
    match display.completed.days() {
        Some(days) if finished => format!("{} · past {days} days", column.count),
        _ => column.count.to_string(),
    }
}

/// A column's header (§3.2): its icon, name and count. The hover buttons are the caller's,
/// since they need the view.
pub fn column_header(w: &WorkspaceState, column: &Column, display: &Display, buttons: Vec<AnyElement>, cx: &App) -> Div {
    let theme = theme(cx);
    div()
        .group("column-header")
        .h(px(HEADER_HEIGHT))
        .px(px(4.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(column_icon(w, column, &theme))
        .child(div().flex_none().text_size(px(TEXT)).text_color(theme.text_primary).child(column.label.clone()))
        .child(div().flex_none().text_size(px(SMALL)).text_color(theme.text_tertiary).child(count_label(column, display)))
        .child(div().flex_1())
        .child(
            div()
                .flex()
                .flex_row()
                .gap(px(2.0))
                .invisible()
                .group_hover("column-header", |s| s.visible())
                .children(buttons),
        )
}

/// A folded column (§3.2): a rail with the icon, the count and the name top to bottom. With
/// lanes the rail is a header tall, in the header row, so it holds the icon and the count and
/// names the column on hover; each lane shows the column as a plain strip under it.
pub fn rail(w: &WorkspaceState, ix: usize, column: &Column, lanes: bool, cx: &App) -> Stateful<Div> {
    let theme = theme(cx);
    let base = div()
        .id(("rail", ix))
        .w(px(RAIL_WIDTH))
        .h_full()
        .flex()
        .flex_col()
        .items_center()
        .rounded(px(6.0))
        .bg(theme.bg_primary)
        .cursor_pointer()
        .hover(|s| s.bg(theme.selection_bg))
        .child(column_icon(w, column, &theme));
    let count = div().text_size(px(SMALL)).text_color(theme.text_tertiary).child(column.count.to_string());
    if lanes {
        // In the header row, beside the unfolded columns' headers: no box until hovered, and
        // centred in the row as their titles are.
        let name = gpui::SharedString::from(column.label.clone());
        return base
            .bg(gpui::transparent_black())
            .justify_center()
            .gap(px(3.0))
            .tooltip(move |_, cx| TooltipText::build(name.clone(), cx))
            .child(count);
    }
    base.pt(px(10.0)).gap(px(8.0)).child(count).child(
        div()
            .flex()
            .flex_col()
            .items_center()
            .text_size(px(TEXT))
            .line_height(px(TEXT + 2.0))
            .text_color(theme.text_secondary)
            .children(column.label.chars().map(|c| div().child(c.to_string()))),
    )
}

/// A lane's header band (§4): its fold chevron, icon, name and count, drawn as the list heads
/// its groups (`IssueList::group_header`), so lanes and groups read as one design. It sits at the
/// top of the lane's card, which the board draws.
pub fn lane_header(w: &WorkspaceState, lane: &Lane, cx: &App) -> Div {
    let theme = theme(cx);
    let replica = &w.replica;
    let icon: Option<AnyElement> = match &lane.value {
        GroupValue::Assignee(Some(login)) => replica
            .users
            .values()
            .find(|u| &u.spec.login == login)
            .map(|u| Avatar::new(login.clone()).url(u.spec.avatar_url.clone()).size(14.0).into_any_element()),
        GroupValue::Priority(p) => Some(priority_icon(*p, &theme).into_any_element()),
        GroupValue::Parent(Some(p)) => {
            let head = replica.issues.get(p);
            let key = crate::views::list::issue_path(replica, p).map(|p| format!("{}#{}", p.repo, p.number));
            let progress = head.filter(|h| !h.spec.sub_issues.is_empty()).map(|h| {
                let done = h
                    .spec
                    .sub_issues
                    .iter()
                    .filter(|s| replica.issues.get(*s).is_some_and(|i| i.spec.state != IssueState::Open))
                    .count();
                progress_pill(done, h.spec.sub_issues.len(), cx)
            });
            Some(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .children(progress)
                    .children(key.map(|k| div().text_size(px(SMALL)).text_color(theme.text_tertiary).child(k)))
                    .into_any_element(),
            )
        }
        _ => None,
    };
    div()
        .h(px(HEADER_HEIGHT))
        .px(px(12.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .text_size(px(TEXT))
        .text_color(theme.text_secondary)
        .cursor_pointer()
        .child((if lane.folded { Icon::ChevronRight } else { Icon::ChevronDown }).svg(10.0, theme.text_tertiary))
        .children(icon)
        .child(div().flex_none().child(lane.label.clone()))
        .child(div().flex_none().text_color(theme.text_tertiary).child(lane.count.to_string()))
}

/// The board widget's delegate: the laid-out cells and what drawing them needs.
pub struct Cards {
    view: WeakEntity<BoardView>,
    workspace: Entity<WorkspaceState>,
    cells: Cells,
    display: Display,
    sel: Selection,
    /// Whether the focus last moved by key, so the focused card is lit.
    keyboard: bool,
    /// The quick-create card, at the top of its lane and column (§9).
    composer: Option<(usize, usize, Entity<CreateModal>)>,
}

impl Cards {
    pub fn cells(&self) -> &Cells {
        &self.cells
    }

    /// Whether `column` is the first of its category, counting No status with the backlog.
    fn starts_category(&self, column: usize) -> bool {
        let category = |c: usize| self.cells.columns.get(c).map(|c| if c.status.is_none() { StatusCategory::Backlog } else { c.category });
        column == 0 || category(column) != category(column - 1)
    }

    fn as_drop(cards: &[Card], lane: usize, column: usize, slot: usize) -> Drop {
        Drop { cards: cards.iter().map(|c| c.issue.clone()).collect(), lane, column, slot }
    }
}

impl BoardDelegate for Cards {
    type Card = Card;

    fn columns_count(&self) -> usize {
        self.cells.columns.len()
    }

    fn lanes_count(&self) -> usize {
        self.cells.lanes.len()
    }

    fn cell(&self, lane: usize, column: usize) -> &[Card] {
        self.cells.cell(lane, column)
    }

    fn card_height(&self) -> Pixels {
        px(card_height(&self.display))
    }

    fn column_width(&self) -> Pixels {
        px(COLUMN_WIDTH)
    }

    fn column_folded(&self, column: usize) -> bool {
        self.cells.columns.get(column).is_some_and(|c| c.folded)
    }

    fn lane_folded(&self, lane: usize) -> bool {
        self.cells.lanes.get(lane).is_some_and(|l| l.folded)
    }

    /// Columns of one category sit 8px apart, the gutters' width, and categories 24px (§3.1).
    fn column_space(&self, column: usize) -> Pixels {
        px(if column > 0 && self.starts_category(column) { CATEGORY_GAP - COLUMN_GAP } else { 0.0 })
    }

    /// The first column of each category names it (gap-fill 2). No status shares the
    /// backlog's caption, as it shares its place.
    fn caption(&self, column: usize) -> Option<gpui::SharedString> {
        let c = self.cells.columns.get(column)?;
        self.starts_category(column).then(|| category_label(c.category).into())
    }

    /// In lanes, a hovered cell shows a `+` that opens its composer (§9). Without lanes the
    /// column header's does.
    fn render_cell_action(&mut self, lane: usize, column: usize, _window: &mut Window, cx: &mut Context<Board<Self>>) -> Option<AnyElement> {
        if self.cells.lanes.is_empty() || self.composer.as_ref().is_some_and(|(l, c, _)| (*l, *c) == (lane, column)) {
            return None;
        }
        let view = self.view.clone();
        let add = icon_action(("cell-add", lane * self.cells.columns.len() + column), Icon::Add, "Create an issue", cx)
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                let _ = view.update(cx, |v, cx| v.quick_create(lane, column, window, cx));
            });
        Some(add.into_any_element())
    }

    fn prefix_height(&self, lane: usize, column: usize) -> Pixels {
        match &self.composer {
            Some((l, c, _)) if (*l, *c) == (lane, column) => px(CreateModal::COMPACT_HEIGHT + CARD_GAP),
            _ => px(0.0),
        }
    }

    fn render_prefix(&mut self, lane: usize, column: usize, _window: &mut Window, _cx: &mut Context<Board<Self>>) -> Option<AnyElement> {
        let (_, _, composer) = self.composer.as_ref().filter(|(l, c, _)| (*l, *c) == (lane, column))?;
        Some(div().pb(px(CARD_GAP)).child(composer.clone()).into_any_element())
    }

    fn render_card(&mut self, card: &Card, _window: &mut Window, cx: &mut Context<Board<Self>>) -> AnyElement {
        let state = CardState {
            depth: card.depth,
            lit: self.keyboard && self.sel.focused.as_ref() == Some(&card.issue),
            marked: self.sel.marked.contains(&card.issue),
            marking: !self.sel.marked.is_empty(),
        };
        let w = self.workspace.read(cx);
        self::card(w, &card.issue, &self.display, state, cx)
    }

    fn render_header(&mut self, column: usize, folded: bool, _window: &mut Window, cx: &mut Context<Board<Self>>) -> AnyElement {
        let Some(c) = self.cells.columns.get(column) else {
            return div().into_any_element();
        };
        let key = c.fold_key();
        let view = self.view.clone();
        let fold = move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
            let _ = view.update(cx, |v, cx| v.fold(key.clone(), cx));
        };
        let view = self.view.clone();
        let add = icon_action(("add", column), Icon::Add, "Create an issue", cx)
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                let _ = view.update(cx, |v, cx| v.quick_create(0, column, window, cx));
            })
            .into_any_element();
        let w = self.workspace.read(cx);
        if folded {
            return rail(w, column, c, !self.cells.lanes.is_empty(), cx).on_click(fold).into_any_element();
        }
        let button = icon_action(("fold", column), Icon::ChevronLeft, "Fold", cx)
            .on_click(move |e, window, cx| {
                cx.stop_propagation();
                fold(e, window, cx);
            })
            .into_any_element();
        // With lanes, each lane's band carries the column's add button instead (`render_cell_action`).
        let actions = if self.cells.lanes.is_empty() { vec![add, button] } else { vec![button] };
        column_header(w, c, &self.display, actions, cx).into_any_element()
    }

    fn render_lane(&mut self, lane: usize, _window: &mut Window, cx: &mut Context<Board<Self>>) -> AnyElement {
        let Some(l) = self.cells.lanes.get(lane) else {
            return div().into_any_element();
        };
        let key = l.key.clone();
        let view = self.view.clone();
        let w = self.workspace.read(cx);
        lane_header(w, l, cx)
            .id(("lane", lane))
            .on_click(move |_, _, cx| {
                let _ = view.update(cx, |v, cx| v.fold(key.clone(), cx));
            })
            .into_any_element()
    }

    fn can_drag(&self, card: &Card) -> bool {
        !self.cells.drafts.contains(&card.issue)
    }

    /// A marked card drags every marked card, in board order; an unmarked one only itself.
    fn drag_set(&self, card: &Card) -> Vec<Card> {
        if !self.sel.marked.contains(&card.issue) {
            return vec![card.clone()];
        }
        self.cells
            .cells
            .iter()
            .flatten()
            .flatten()
            .filter(|c| self.sel.marked.contains(&c.issue))
            .cloned()
            .collect()
    }

    fn can_drop(&self, cards: &[Card], lane: usize, column: usize) -> bool {
        // The slot isn't known here; mid-group slots land after the group (§8.3).
        crate::board::can_drop(&self.cells, &Self::as_drop(cards, lane, column, usize::MAX))
    }
}

/// What floats over the board.
enum Overlay {
    Picker(menu::Overlay),
    Menu(Point<Pixels>),
}

/// The board page.
pub struct BoardView {
    pub workspace: Entity<WorkspaceState>,
    slug: Slug,
    /// Where keys go back to when an overlay closes: the root's focus.
    home: FocusHandle,
    bar: Entity<QueryBar>,
    board: Entity<Board<Cards>>,
    sel: Selection,
    keyboard: bool,
    overlay: Option<Overlay>,
    /// The context menu fading out once it closes.
    menus: Leaving<Point<Pixels>>,
    _subscriptions: Vec<Subscription>,
}

/// The key the board's display and folds are saved under.
const VIEW_KEY: &str = "board";

impl EventEmitter<PageEvent> for BoardView {}

impl BoardView {
    pub fn new(workspace: Entity<WorkspaceState>, slug: Slug, q: &str, home: FocusHandle, cx: &mut Context<Self>) -> Self {
        let weak = cx.weak_entity();
        let display: OpenDisplay = {
            let weak = weak.clone();
            std::rc::Rc::new(move |at, window, cx| {
                let _ = weak.update(cx, |b, cx| b.open_display(at, window, cx));
            })
        };
        let bar = cx.new(|cx| QueryBar::new(workspace.clone(), q, home.clone(), cx).with_display(display));
        let board = cx.new(|_| {
            Board::new(Cards {
                view: weak,
                workspace: workspace.clone(),
                cells: Cells::default(),
                display: Display::board(),
                sel: Selection::default(),
                keyboard: false,
                composer: None,
            })
        });
        let subscriptions = vec![
            cx.subscribe(&bar, |b, _, event: &QueryEvent, cx| match event {
                QueryEvent::Changed => b.relayout(cx),
                QueryEvent::Edited => b.follow_text(cx),
            }),
            cx.subscribe(&board, |b, _, event: &BoardEvent<Card>, cx| b.on_board(event, cx)),
        ];
        let mut view = Self {
            workspace,
            slug,
            home,
            bar,
            board,
            sel: Selection::default(),
            keyboard: false,
            overlay: None,
            menus: Leaving::default(),
            _subscriptions: subscriptions,
        };
        view.relayout(cx);
        view
    }

    pub fn slug(&self) -> &Slug {
        &self.slug
    }

    /// Follows the route's query.
    pub fn set_query(&mut self, q: &str, cx: &mut Context<Self>) {
        self.bar.update(cx, |bar, cx| bar.set_text(q, cx));
    }

    fn follow_text(&mut self, cx: &mut Context<Self>) {
        let q = self.bar.read(cx).text().to_owned();
        navigate_with(Route::Board { ws: self.slug.clone(), q }, History::Replace, cx);
    }

    fn display(cx: &App) -> Display {
        Settings::get(cx).displays.get(VIEW_KEY).cloned().unwrap_or_else(Display::board)
    }

    fn folded(&self, cx: &App) -> BTreeSet<String> {
        Settings::get(cx)
            .folded
            .get(VIEW_KEY)
            .cloned()
            .unwrap_or_else(|| default_folds(&self.workspace.read(cx).replica))
    }

    /// Applies a display menu choice by its id, such as `lanes:Assignee`, and saves it.
    pub fn change_display(&mut self, id: &str, cx: &mut Context<Self>) {
        Settings::update(cx, |s| change_display(s.displays.entry(VIEW_KEY.into()).or_insert_with(Display::board), id));
        self.relayout(cx);
    }

    /// Folds or unfolds a column or lane by its key.
    pub fn fold(&mut self, key: String, cx: &mut Context<Self>) {
        let mut folded = self.folded(cx);
        if !folded.remove(&key) {
            folded.insert(key);
        }
        Settings::update(cx, |s| {
            s.folded.insert(VIEW_KEY.into(), folded);
        });
        self.relayout(cx);
    }

    /// Runs `f` with the inputs [`cells`] reads.
    fn with_inputs<R>(&self, cx: &App, f: impl FnOnce(&Inputs) -> R) -> R {
        let display = Self::display(cx);
        let folded = self.folded(cx);
        let bar = self.bar.read(cx);
        let w = self.workspace.read(cx);
        f(&Inputs {
            replica: &w.replica,
            pending: &w.pending,
            query: bar.query.as_ref(),
            results: bar.results.as_deref(),
            display: &display,
            folded: &folded,
            now: platform::now(),
        })
    }

    fn relayout(&mut self, cx: &mut Context<Self>) {
        let cells = self.with_inputs(cx, cells);
        let shown: BTreeSet<IssueId> = cells.issues().cloned().collect();
        let first = cells.first().and_then(|f| cells.card(f)).cloned();
        self.sel.retain(&shown, first.as_ref());
        let display = Self::display(cx);
        self.board.update(cx, |b, cx| {
            let d = b.delegate_mut();
            d.cells = cells;
            d.display = display;
            cx.notify();
        });
        self.push(cx);
    }

    /// Hands the selection to the delegate, which draws it.
    fn push(&mut self, cx: &mut Context<Self>) {
        let (sel, keyboard) = (self.sel.clone(), self.keyboard);
        self.board.update(cx, |b, cx| {
            let d = b.delegate_mut();
            d.sel = sel;
            d.keyboard = keyboard;
            cx.notify();
        });
        cx.notify();
    }

    /// What the board shows now.
    pub fn cells<'a>(&self, cx: &'a App) -> &'a Cells {
        self.board.read(cx).delegate().cells()
    }

    pub fn focused(&self) -> Option<&IssueId> {
        self.sel.focused.as_ref()
    }

    pub fn targets(&self) -> Vec<IssueId> {
        self.sel.targets()
    }

    fn on_board(&mut self, event: &BoardEvent<Card>, cx: &mut Context<Self>) {
        match event {
            BoardEvent::Drop { cards, lane, column, slot } => {
                let drop = Cards::as_drop(cards, *lane, *column, *slot);
                self.drop(&drop, false, cx);
            }
            BoardEvent::Click { card, lane, column, modifiers, .. } => {
                let issue = card.issue.clone();
                self.keyboard = false;
                if modifiers.shift {
                    let items: Vec<IssueId> = self.cells(cx).cell(*lane, *column).iter().map(|c| c.issue.clone()).collect();
                    self.sel.range(issue, &items);
                } else if metor_gpui::primary_modifier(modifiers) {
                    self.sel.toggle(issue);
                } else {
                    self.sel.focus(issue.clone());
                    cx.emit(PageEvent::Peek(issue));
                }
                self.push(cx);
            }
            BoardEvent::ContextMenu { card, position, .. } => {
                if !self.sel.marked.contains(&card.issue) {
                    self.sel.marked.clear();
                }
                self.sel.focused = Some(card.issue.clone());
                self.overlay = Some(Overlay::Menu(*position));
                self.push(cx);
            }
        }
    }

    /// Opens the quick-create card at the top of a cell (§9), starting with the column's status
    /// and the lane's value.
    pub fn quick_create(&mut self, lane: usize, column: usize, window: &mut Window, cx: &mut Context<Self>) {
        let cells = self.cells(cx);
        let Some(c) = cells.columns.get(column) else {
            return;
        };
        let mut values = Values { status: c.status.clone(), ..Values::default() };
        let mut parent = None;
        let replica = &self.workspace.read(cx).replica;
        match cells.lanes.get(lane).map(|l| &l.value) {
            Some(GroupValue::Assignee(Some(login))) => {
                values.assignees = replica.users.iter().filter(|(_, u)| &u.spec.login == login).map(|(id, _)| id.clone()).collect();
            }
            Some(GroupValue::Priority(p)) => values.priority = *p,
            Some(GroupValue::Cycle(Some(n))) => {
                values.cycle = replica.workspace.as_ref().and_then(|w| Some(w.spec.iterations.get(*n)?.id.clone()));
            }
            Some(GroupValue::Repo(name)) => {
                values.repo = replica.repos.values().find(|r| &r.spec.name == name).map(|r| r.id.clone());
            }
            Some(GroupValue::Parent(p)) => parent = p.clone(),
            _ => {}
        }
        let workspace = self.workspace.clone();
        let composer = cx.new(|cx| CreateModal::new(workspace, values, parent, window, cx).compact(cx));
        cx.subscribe_in(&composer, window, |b, _, _: &CreateClosed, window, cx| {
            b.board.update(cx, |board, cx| {
                board.delegate_mut().composer = None;
                cx.notify();
            });
            b.home.focus(window, cx);
        })
        .detach();
        self.board.update(cx, |b, cx| {
            b.delegate_mut().composer = Some((lane, column, composer));
            b.reveal(lane, column, 0, cx);
        });
    }

    /// Whether cards are being dragged.
    pub fn dragging(&self, cx: &App) -> bool {
        self.board.read(cx).dragging().is_some()
    }

    /// The quick-create card, while one is open.
    pub fn composer(&self, cx: &App) -> Option<Entity<CreateModal>> {
        self.board.read(cx).delegate().composer.as_ref().map(|(_, _, c)| c.clone())
    }

    /// `C` on the board (gap-fill 8): quick-create in the focused card's cell, else the first
    /// unfolded column.
    pub fn create_here(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cells = self.cells(cx);
        let at = self.sel.focused.as_ref().and_then(|f| cells.find(f)).map(|f| (f.lane, f.column));
        let first = || cells.columns.iter().position(|c| !c.folded).map(|c| (0, c));
        if let Some((lane, column)) = at.or_else(first) {
            self.quick_create(lane, column, window, cx);
        }
    }

    /// Writes a drop (§8.2). `fields_only` leaves positions alone, for moves between columns
    /// by key, which land by their position.
    pub fn drop(&mut self, drop: &Drop, fields_only: bool, cx: &mut Context<Self>) {
        let mut moves = self.with_inputs(cx, |i| {
            let cells = self.cells(cx);
            if crate::board::can_drop(cells, drop) { place(i, cells, drop) } else { Vec::new() }
        });
        if fields_only {
            for (_, p) in &mut moves {
                p.position = None;
            }
            moves.retain(|(_, p)| *p != Default::default());
        }
        if moves.is_empty() {
            return;
        }
        self.workspace.update(cx, |w, cx| w.move_cards(moves, cx));
        self.reveal_focus(cx);
    }

    /// Scrolls the focused card into view, wherever it now shows.
    fn reveal_focus(&mut self, cx: &mut Context<Self>) {
        let Some(at) = self.sel.focused.as_ref().and_then(|f| self.cells(cx).find(f)) else {
            return;
        };
        self.board.update(cx, |b, cx| b.reveal(at.lane, at.column, at.ix, cx));
    }

    fn focus_at(&self, cx: &App) -> Option<Focus> {
        let cells = self.cells(cx);
        self.sel.focused.as_ref().and_then(|f| cells.find(f)).or_else(|| cells.first())
    }

    fn step(&mut self, dir: Direction, cx: &mut Context<Self>) -> bool {
        let Some(at) = self.focus_at(cx) else {
            return false;
        };
        let cells = self.cells(cx);
        let Some(to) = cells.step(at, dir) else {
            return true;
        };
        let Some(issue) = cells.card(to).cloned() else {
            return true;
        };
        self.sel.focus(issue);
        self.keyboard = true;
        self.board.update(cx, |b, cx| b.reveal(to.lane, to.column, to.ix, cx));
        self.push(cx);
        true
    }

    /// Moves the focused card by key (gap-fill 7): past its neighbour, or to the next column.
    fn shift(&mut self, dir: Direction, cx: &mut Context<Self>) -> bool {
        let (Some(issue), Some(at)) = (self.sel.focused.clone(), self.focus_at(cx)) else {
            return false;
        };
        let cells = self.cells(cx);
        let drop = match dir {
            Direction::Up if at.ix > 0 => Drop { cards: vec![issue], lane: at.lane, column: at.column, slot: at.ix - 1 },
            Direction::Down if at.ix + 1 < cells.cell(at.lane, at.column).len() => {
                Drop { cards: vec![issue], lane: at.lane, column: at.column, slot: at.ix + 1 }
            }
            Direction::Left if at.column > 0 => Drop { cards: vec![issue], lane: at.lane, column: at.column - 1, slot: 0 },
            Direction::Right if at.column + 1 < cells.columns.len() => {
                Drop { cards: vec![issue], lane: at.lane, column: at.column + 1, slot: 0 }
            }
            _ => return true,
        };
        self.keyboard = true;
        self.drop(&drop, matches!(dir, Direction::Left | Direction::Right), cx);
        true
    }

    /// Handles a key the root passed on. Returns whether it was the board's.
    pub fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        keys::action(keys::Scope::Board, &event.keystroke).is_some_and(|a| self.act(a, window, cx))
    }

    pub fn act(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match action {
            Action::Next => self.step(Direction::Down, cx),
            Action::Previous => self.step(Direction::Up, cx),
            Action::Left => self.step(Direction::Left, cx),
            Action::Right => self.step(Direction::Right, cx),
            Action::MoveUp => self.shift(Direction::Up, cx),
            Action::MoveDown => self.shift(Direction::Down, cx),
            Action::MoveLeft => self.shift(Direction::Left, cx),
            Action::MoveRight => self.shift(Direction::Right, cx),
            Action::Mark => {
                let Some(f) = self.sel.focused.clone() else {
                    return false;
                };
                self.sel.toggle(f);
                self.push(cx);
                true
            }
            Action::MarkRange => {
                let (Some(f), Some(at)) = (self.sel.focused.clone(), self.focus_at(cx)) else {
                    return false;
                };
                let items: Vec<IssueId> = self.cells(cx).cell(at.lane, at.column).iter().map(|c| c.issue.clone()).collect();
                self.sel.range(f, &items);
                self.push(cx);
                true
            }
            Action::MarkAll => {
                self.sel.marked = self.cells(cx).issues().cloned().collect();
                self.push(cx);
                true
            }
            Action::ClearMarks => {
                if self.sel.marked.is_empty() {
                    return false;
                }
                self.sel.marked.clear();
                self.push(cx);
                true
            }
            Action::FocusQuery => {
                self.bar.focus_handle(cx).focus(window, cx);
                true
            }
            Action::Edit(field) => {
                self.open(field, None, window, cx);
                true
            }
            Action::Peek => {
                let Some(f) = self.sel.focused.clone().filter(|f| !self.cells(cx).drafts.contains(f)) else {
                    return false;
                };
                cx.emit(PageEvent::Peek(f));
                true
            }
            Action::Open => {
                let Some(route) = self.sel.focused.as_ref().and_then(|f| self.route_of(f, cx)) else {
                    return false;
                };
                navigate(route, cx);
                true
            }
            _ => false,
        }
    }

    pub fn route_of(&self, issue: &IssueId, cx: &App) -> Option<Route> {
        issue_route(&self.slug, &self.workspace.read(cx).replica, issue)
    }

    /// Opens the picker for `field` over the marked cards, else the focused one.
    /// Opens "Add to chart…" for the targets.
    pub fn open_add_to_chart(&mut self, at: Option<Point<Pixels>>, window: &mut Window, cx: &mut Context<Self>) {
        let targets = self.targets();
        if let Some(o) = crate::views::timeline::open_add_to_chart(&self.workspace.clone(), targets, at, Self::close, window, cx) {
            self.overlay = Some(Overlay::Picker(o));
            cx.notify();
        }
    }

    pub fn open(&mut self, field: Field, at: Option<Point<Pixels>>, window: &mut Window, cx: &mut Context<Self>) {
        let targets = self.targets();
        if let Some(o) = open_for_issues(field, &self.workspace.clone(), targets, at, Self::close, window, cx) {
            self.overlay = Some(Overlay::Picker(o));
            cx.notify();
        }
    }

    fn close(&mut self, id: EntityId, _window: &mut Window, cx: &mut Context<Self>) {
        if matches!(&self.overlay, Some(Overlay::Picker(o)) if o.id() == id) {
            self.overlay = None;
            cx.notify();
        }
    }

    fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.overlay = None;
        self.home.focus(window, cx);
        cx.notify();
    }

    /// Opens the board's display options (§11).
    pub fn open_display(&mut self, at: Option<Point<Pixels>>, window: &mut Window, cx: &mut Context<Self>) {
        let mut shown: Option<Display> = None;
        let live: menu::Live = Box::new(move |cx| {
            let display = Self::display(cx);
            if shown.as_ref() == Some(&display) {
                return None;
            }
            let choices = display_items(&display);
            shown = Some(display);
            Some(choices)
        });
        let on_pick = |b: &mut Self, pick: Pick, _: &mut Window, cx: &mut Context<Self>| {
            let Pick::Toggled(id, _) = pick else {
                return;
            };
            b.change_display(&id, cx);
        };
        let menu = menu::open_live(live, menu::Spec { kind: Kind::Several, placeholder: "Display options…", at }, on_pick, Self::close, window, cx);
        self.overlay = Some(Overlay::Picker(menu::Overlay::Menu(menu)));
        cx.notify();
    }

    /// The right-click menu (§10.2): the list's, plus moving to the cell's top or bottom.
    fn menu(&self, at: Point<Pixels>, leaving: Option<ElementId>, cx: &mut Context<Self>) -> AnyElement {
        let Some(issue) = self.sel.focused.clone() else {
            return div().into_any_element();
        };
        let w = self.workspace.read(cx);
        let path = issue_path(&w.replica, &issue);
        let github = path.as_ref().map(|p| format!("{}/{}/{}/issues/{}", crate::session::Session::github_url(cx), p.owner, p.repo, p.number));
        let link = self.route_of(&issue, cx).map(|r| format!("{}{r}", platform::origin()));
        let key = path.as_ref().map(|p| format!("{}#{}", p.repo, p.number));
        type MenuAction = Box<dyn Fn(&mut BoardView, &mut Window, &mut Context<BoardView>)>;
        let item = |ix: usize, label: &'static str, cx: &mut Context<Self>, f: MenuAction| {
            menu_item(ix, label, false, cx).on_click(cx.listener(move |b, _, window, cx| f(b, window, cx)))
        };
        let field = |f: Field| -> MenuAction { Box::new(move |b, window, cx| b.open(f, Some(at), window, cx)) };
        let to_end = |top: bool| -> MenuAction {
            Box::new(move |b, window, cx| {
                if let Some(at) = b.focus_at(cx) {
                    let targets = b.targets();
                    let n = b.cells(cx).cell(at.lane, at.column).iter().filter(|c| !targets.contains(&c.issue)).count();
                    let drop = Drop { cards: targets, lane: at.lane, column: at.column, slot: if top { 0 } else { n } };
                    b.drop(&drop, false, cx);
                }
                b.close_menu(window, cx);
            })
        };
        let card = menu_card(cx)
            .id("card-menu")
            .occlude()
            .on_mouse_down_out(cx.listener(|b, _, window, cx| b.close_menu(window, cx)))
            .child(item(0, "Status…", cx, field(Field::Status)))
            .child(item(1, "Priority…", cx, field(Field::Priority)))
            .child(item(2, "Assignees…", cx, field(Field::Assignees)))
            .child(item(3, "Labels…", cx, field(Field::Labels)))
            .child(item(4, "Estimate…", cx, field(Field::Estimate)))
            .child(item(5, "Cycle…", cx, field(Field::Cycle)))
            .child(item(6, "Target date…", cx, field(Field::Target)))
            .child(item(
                20,
                "Add to chart…",
                cx,
                Box::new(move |v, window, cx| v.open_add_to_chart(Some(at), window, cx)),
            ))
            .child(menu_separator(cx))
            .child(item(7, "Move to top", cx, to_end(true)))
            .child(item(8, "Move to bottom", cx, to_end(false)))
            .child(menu_separator(cx))
            .child(item(
                9,
                "Open on GitHub",
                cx,
                Box::new(move |b, window, cx| {
                    if let Some(url) = &github {
                        platform::open_tab(url);
                    }
                    b.close_menu(window, cx);
                }),
            ))
            .child(item(
                10,
                "Copy link",
                cx,
                Box::new(move |b, window, cx| {
                    if let Some(link) = &link {
                        cx.write_to_clipboard(ClipboardItem::new_string(link.clone()));
                    }
                    b.close_menu(window, cx);
                }),
            ))
            .child(item(
                11,
                "Copy ID",
                cx,
                Box::new(move |b, window, cx| {
                    if let Some(key) = &key {
                        cx.write_to_clipboard(ClipboardItem::new_string(key.clone()));
                    }
                    b.close_menu(window, cx);
                }),
            ));
        float_menu("card-menu", at, card, leaving, cx)
    }
}

/// The board's display options (§11).
fn display_items(d: &Display) -> Vec<Choice> {
    let mut items: Vec<Choice> = Lanes::ALL
        .iter()
        .map(|l| Choice::new(format!("lanes:{l:?}"), l.label()).section("Swimlanes").checked(d.lanes == *l))
        .collect();
    items.extend(Order::ALL.iter().map(|o| {
        let choice = Choice::new(format!("order:{o:?}"), o.label()).section("Ordering").checked(d.order == *o);
        if *o == Order::Manual && d.order != Order::Manual {
            choice.hint("Drag to reorder needs Manual order")
        } else {
            choice
        }
    }));
    items.extend(Completed::ALL.iter().map(|c| {
        Choice::new(format!("completed:{c:?}"), c.label()).section("Completed issues").checked(d.completed == *c)
    }));
    items.push(Choice::new("nested", "Show sub-issues nested").section("Options").checked(d.nested));
    items.extend(
        Prop::ALL
            .iter()
            .map(|p| Choice::new(format!("prop:{p:?}"), p.label()).section("Properties").checked(d.shows(*p))),
    );
    items
}

impl Focusable for BoardView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.bar.focus_handle(cx)
    }
}

impl Render for BoardView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let loading = self.workspace.read(cx).status == Status::Loading;
        let note = self.bar.read(cx).note(cx);
        let marked = self.sel.marked.len();
        let overlay = match &self.overlay {
            Some(Overlay::Picker(o)) => Some(o.render(window, cx)),
            Some(Overlay::Menu(at)) => Some(self.menu(*at, None, cx)),
            None => None,
        };
        let shown = match &self.overlay {
            Some(Overlay::Menu(at)) => Some(*at),
            _ => None,
        };
        self.menus.track(shown.as_ref(), cx);
        let leaving = self.menus.leaving(window).map(|(at, fade)| self.menu(at, Some(fade), cx));
        let body = if loading {
            crate::views::message("Loading…", cx)
        } else {
            div().flex_1().min_h_0().px(px(16.0)).pt(px(12.0)).child(self.board.clone()).into_any_element()
        };
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.bg_secondary)
            .child(self.bar.clone())
            .when_some(note, |page, (text, color)| {
                page.child(div().px(px(14.0)).pt(px(4.0)).text_size(px(SMALL)).text_color(color).child(text))
            })
            .when(marked > 0, |page| {
                page.child(
                    div()
                        .mx(px(16.0))
                        .mt(px(6.0))
                        .text_size(px(SMALL))
                        .text_color(theme.text_secondary)
                        .child(format!("{marked} selected")),
                )
            })
            .child(body)
            .children(leaving)
            .children(overlay)
    }
}
