//! The board page (plan 08): status columns of cards, optionally split into swimlanes, laid out
//! by [`board::cells`](crate::board::cells) and drawn by metor-gpui's `Board`.
//!
//! This module draws the parts: cards (§5), column headers and folded rails (§3.2) and lane
//! bands (§4). Every card has one height per display, so the board virtualizes on both axes.

use circular_types::{IssueId, IssueState, StatusCategory};
use gpui::{AnyElement, App, Div, div, prelude::*, px};
use metor_gpui::{Avatar, CONTROL_HEIGHT, CONTROL_RADIUS, Icon, StateTone, Theme, theme};

use crate::board::{Column, Lane};
use crate::layout::{Display, GroupValue, Prop};
use crate::platform;
use crate::views::common::{
    SMALL, TEXT, label_pill, option_color, priority_icon, progress_pill, short_date, status_icon,
};
use crate::workspace::WorkspaceState;

/// A column's width (gap-fill 3).
pub const COLUMN_WIDTH: f32 = 300.0;
/// A folded column's rail.
pub const RAIL_WIDTH: f32 = 36.0;
/// Space between columns of one category, and between categories (gap-fill 2).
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
    /// Being dragged: drawn dimmed in place.
    pub dragging: bool,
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
        .child(div().flex_1())
        .when(display.shows(Prop::Assignees), |r| {
            r.children(assignees.first().map(|u| Avatar::new(u.spec.login.clone()).url(u.spec.avatar_url.clone()).size(KEY_ROW)))
                .when(assignees.len() > 1, |r| {
                    r.child(div().text_color(theme.text_tertiary).child(format!("+{}", assignees.len() - 1)))
                })
        });

    let title = div()
        .h(px(TITLE_LINE * 2.0))
        .line_height(px(TITLE_LINE))
        .overflow_hidden()
        .text_size(px(TEXT))
        .text_color(if open { theme.text_primary } else { theme.text_secondary })
        .child(issue.title.clone());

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

    div()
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
        .when(state.dragging, |c| c.opacity(0.4))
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

/// A folded column (§3.2): a rail with the icon, the count and the name top to bottom.
pub fn rail(w: &WorkspaceState, column: &Column, cx: &App) -> Div {
    let theme = theme(cx);
    div()
        .w(px(RAIL_WIDTH))
        .h_full()
        .pt(px(10.0))
        .flex()
        .flex_col()
        .items_center()
        .gap(px(8.0))
        .rounded(px(6.0))
        .bg(theme.bg_secondary)
        .cursor_pointer()
        .hover(|s| s.bg(theme.selection_bg))
        .child(column_icon(w, column, &theme))
        .child(div().text_size(px(SMALL)).text_color(theme.text_tertiary).child(column.count.to_string()))
        .child(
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

/// A lane's header band (§4): its icon, name, count and fold chevron.
pub fn lane_header(w: &WorkspaceState, lane: &Lane, cx: &App) -> Div {
    let theme = theme(cx);
    let replica = &w.replica;
    let icon: Option<AnyElement> = match &lane.value {
        GroupValue::Assignee(Some(login)) => replica
            .users
            .values()
            .find(|u| &u.spec.login == login)
            .map(|u| Avatar::new(login.clone()).url(u.spec.avatar_url.clone()).size(18.0).into_any_element()),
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
        .px(px(8.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .cursor_pointer()
        .child(
            (if lane.folded { Icon::ChevronRight } else { Icon::ChevronDown }).svg(12.0, theme.text_tertiary),
        )
        .children(icon)
        .child(div().flex_none().text_size(px(TEXT)).text_color(theme.text_primary).child(lane.label.clone()))
        .child(div().flex_none().text_size(px(SMALL)).text_color(theme.text_tertiary).child(lane.count.to_string()))
        .rounded(px(CONTROL_RADIUS))
}
