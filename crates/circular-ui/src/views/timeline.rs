//! The timeline page (plan 10 §4): dated issues on a calendar, drawn by metor-gpui's `Plan`
//! from what [`timeline`](crate::timeline::timeline) lays out.
//!
//! Dragging a bar previews every issue its links would push as ghosts (D115). Letting go writes
//! at once when nothing else moves; otherwise a confirm bar at the foot of the page asks first.

use std::collections::BTreeSet;

use chrono::{Datelike, NaiveDate};
use circular_types::schedule::{Change, Outcome, Skip};
use circular_types::{IssueId, IssuePatch, Slug};
use gpui::{
    Anchor, AnyElement, App, ClipboardItem, Context, Entity, EntityId, EventEmitter, FocusHandle, Focusable,
    KeyDownEvent, Pixels, Point, Render, SharedString, Subscription, WeakEntity, Window, div, prelude::*, px,
};
use metor_gpui::menu::{floating, menu_card, menu_item, menu_separator};
use metor_gpui::plan::{
    Ghost, LinkKind as PlanKind, LinkState as PlanState, MenuTarget, Plan, PlanDelegate, PlanEvent, PlanLink, PlanRow,
    Scale, Span,
};
use metor_gpui::{Avatar, CONTROL_HEIGHT, CONTROL_RADIUS, Icon, StateTone, Theme, Toasts, theme};

use crate::app::{History, navigate, navigate_with};
use crate::keys::{self, Action};
use crate::layout::{Completed, Display, TimeScale};
use crate::platform;
use crate::route::Route;
use crate::settings::Settings;
use crate::timeline::{Inputs, Row, Timeline, timeline};
use crate::views::PageEvent;
use crate::views::common::{SMALL, TEXT, icon_action, option_color, status_icon};
use crate::views::fields::{Field, open_for_issues};
use crate::views::list::{change_display, issue_path, issue_route};
use crate::views::menu::{self, Choice, Kind, Pick};
use crate::views::query::{OpenDisplay, QueryBar, QueryEvent};
use crate::views::select::Selection;
use crate::workspace::{Status, WorkspaceState};

/// The key the timeline's display and folds are saved under.
const VIEW_KEY: &str = "timeline";

/// A day as the widget counts them.
fn to_jiff(d: NaiveDate) -> jiff::civil::Date {
    jiff::civil::date(d.year() as i16, d.month() as i8, d.day() as i8)
}

fn from_jiff(d: jiff::civil::Date) -> NaiveDate {
    NaiveDate::from_ymd_opt(i32::from(d.year()), d.month() as u32, d.day() as u32).unwrap_or_default()
}

impl From<TimeScale> for Scale {
    fn from(s: TimeScale) -> Self {
        match s {
            TimeScale::Week => Self::Week,
            TimeScale::Month => Self::Month,
            TimeScale::Quarter => Self::Quarter,
            TimeScale::Year => Self::Year,
        }
    }
}

impl From<Scale> for TimeScale {
    fn from(s: Scale) -> Self {
        match s {
            Scale::Week => Self::Week,
            Scale::Month => Self::Month,
            Scale::Quarter => Self::Quarter,
            Scale::Year => Self::Year,
        }
    }
}

/// The link kind a drawn link's ends name, as Circular stores it.
fn meta_kind(k: PlanKind) -> circular_types::meta::LinkKind {
    use circular_types::meta::LinkKind as K;
    match k {
        PlanKind::Fs => K::Fs,
        PlanKind::Ss => K::Ss,
        PlanKind::Ff => K::Ff,
        PlanKind::Sf => K::Sf,
    }
}

fn plan_kind(k: circular_types::meta::LinkKind) -> PlanKind {
    use circular_types::meta::LinkKind as K;
    match k {
        K::Fs => PlanKind::Fs,
        K::Ss => PlanKind::Ss,
        K::Ff => PlanKind::Ff,
        K::Sf => PlanKind::Sf,
    }
}

/// The plan's delegate: the laid-out timeline, and the rows and links drawn from it.
pub struct Rows {
    view: WeakEntity<TimelineView>,
    workspace: Entity<WorkspaceState>,
    timeline: Timeline,
    rows: Vec<PlanRow<IssueId>>,
    links: Vec<PlanLink<IssueId>>,
    sel: Selection,
}

impl Rows {
    pub fn timeline(&self) -> &Timeline {
        &self.timeline
    }

    /// Draws `timeline` as the widget's rows and links, bars in their status's color.
    fn set(&mut self, timeline: Timeline, display: &Display, cx: &App) {
        let w = self.workspace.read(cx);
        let tertiary = theme(cx).text_tertiary;
        let color = |row: &Row| {
            row.status
                .as_ref()
                .and_then(|s| w.replica.workspace.as_ref()?.spec.status(s))
                .map_or(tertiary, |s| option_color(&s.color))
        };
        self.rows = timeline
            .rows
            .iter()
            .map(|row| {
                let span = match (row.summary, row.days()) {
                    (Some((s, e)), _) => Span::Summary { start: to_jiff(s), end: to_jiff(e) },
                    (None, Some((s, e))) => Span::Bar { start: to_jiff(s), end: to_jiff(e) },
                    (None, None) => Span::Undated,
                };
                PlanRow {
                    id: row.issue.clone(),
                    depth: row.depth,
                    span,
                    color: color(row),
                    faint: row.closed,
                    fixed: !row.draggable(),
                }
            })
            .collect();
        self.links = if display.links {
            timeline
                .links
                .iter()
                .enumerate()
                .map(|(ix, l)| PlanLink {
                    id: ix as u64,
                    from: l.predecessor.clone(),
                    to: l.successor.clone(),
                    kind: plan_kind(l.kind),
                    lag_days: l.lag_days,
                    state: match l.state {
                        circular_types::schedule::LinkState::Met => PlanState::Met,
                        circular_types::schedule::LinkState::Violated => PlanState::Violated,
                        circular_types::schedule::LinkState::Stub => PlanState::Stub,
                    },
                })
                .collect()
        } else {
            Vec::new()
        };
        self.timeline = timeline;
    }
}

impl PlanDelegate for Rows {
    type Row = IssueId;

    fn rows(&self) -> &[PlanRow<IssueId>] {
        &self.rows
    }

    fn links(&self) -> &[PlanLink<IssueId>] {
        &self.links
    }

    fn render_label(
        &mut self,
        row: &PlanRow<IssueId>,
        selected: bool,
        _window: &mut Window,
        cx: &mut Context<Plan<Self>>,
    ) -> AnyElement {
        let theme = theme(cx);
        let w = self.workspace.read(cx);
        let Some(t) = self.timeline.row(&row.id) else {
            return div().into_any_element();
        };
        let title = w.replica.issues.get(&row.id).map(|h| h.spec.title.clone()).unwrap_or_default();
        let key = issue_path(&w.replica, &row.id).map(|p| format!("{}#{}", p.repo, p.number)).unwrap_or_default();
        let status_color = t
            .status
            .as_ref()
            .and_then(|s| w.replica.workspace.as_ref()?.spec.status(s))
            .map_or(theme.text_tertiary, |s| option_color(&s.color));
        let assignee = w
            .replica
            .issues
            .get(&row.id)
            .and_then(|h| h.spec.assignees.first())
            .and_then(|u| w.replica.users.get(u))
            .map(|u| Avatar::new(u.spec.login.clone()).url(u.spec.avatar_url.clone()).size(16.0));
        let marked = self.sel.marked.contains(&row.id);
        // A parent's chevron folds its sub-issues; it keeps the press from selecting the row.
        let chevron = t.summary.map(|_| {
            let (key, view) = (t.fold_key(), self.view.clone());
            div()
                .id(SharedString::from(format!("fold {}", row.id)))
                .flex_none()
                .size(px(16.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(CONTROL_RADIUS))
                .cursor_pointer()
                .hover(|s| s.bg(theme.selection_bg))
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, _, cx| {
                    let key = key.clone();
                    let _ = view.update(cx, |v, cx| v.fold(key, cx));
                })
                .child(
                    (if t.folded { Icon::ChevronRight } else { Icon::ChevronDown }).svg(10.0, theme.text_tertiary),
                )
        });
        div()
            .size_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .when(marked && !selected, |d| d.text_color(theme.text_primary))
            .child(div().flex_none().w(px(16.0)).children(chevron))
            .child(status_icon(Some(t.category), status_color, 14.0))
            .child(div().flex_none().text_size(px(SMALL)).text_color(theme.text_tertiary).child(key))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(TEXT))
                    .text_color(if t.closed { theme.text_secondary } else { theme.text_primary })
                    .child(title),
            )
            .children(assignee)
            .into_any_element()
    }

    fn drag_rows(&self, row: &IssueId) -> Vec<IssueId> {
        vec![row.clone()]
    }

    /// The workspace timeline's order comes from dates, so its rows aren't reordered (charts'
    /// are, plan 10 §3.3).
    fn can_reorder(&self, _rows: &[IssueId], _target: &metor_gpui::plan::RowTarget<IssueId>) -> bool {
        false
    }
}

/// A push waiting for Apply (D115): the change and everything it moves.
#[derive(Clone, Debug)]
pub struct Preview {
    pub change: Change,
    pub outcome: Outcome,
}

enum Overlay {
    Picker(menu::Overlay),
    Menu(Point<Pixels>),
}

/// The timeline page.
pub struct TimelineView {
    pub workspace: Entity<WorkspaceState>,
    slug: Slug,
    home: FocusHandle,
    bar: Entity<QueryBar>,
    plan: Entity<Plan<Rows>>,
    sel: Selection,
    overlay: Option<Overlay>,
    preview: Option<Preview>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PageEvent> for TimelineView {}

impl TimelineView {
    pub fn new(workspace: Entity<WorkspaceState>, slug: Slug, q: &str, home: FocusHandle, cx: &mut Context<Self>) -> Self {
        let weak = cx.weak_entity();
        let display: OpenDisplay = {
            let weak = weak.clone();
            std::rc::Rc::new(move |at, window, cx| {
                let _ = weak.update(cx, |t, cx| t.open_display(at, window, cx));
            })
        };
        let bar = cx.new(|cx| QueryBar::new(workspace.clone(), q, home.clone(), cx).with_display(display));
        let scale = Self::display(cx).scale;
        let plan = cx.new(|cx| {
            let mut plan = Plan::new(
                Rows {
                    view: weak,
                    workspace: workspace.clone(),
                    timeline: Timeline::default(),
                    rows: Vec::new(),
                    links: Vec::new(),
                    sel: Selection::default(),
                },
                cx,
            );
            plan.set_scale(scale.into(), cx);
            plan
        });
        let subscriptions = vec![
            cx.subscribe(&bar, |t, _, event: &QueryEvent, cx| match event {
                QueryEvent::Changed => t.relayout(cx),
                QueryEvent::Edited => t.follow_text(cx),
            }),
            cx.subscribe(&plan, |t, _, event: &PlanEvent<IssueId>, cx| t.on_plan(event, cx)),
            cx.observe(&workspace, |t, _, cx| t.relayout(cx)),
        ];
        let mut view = Self {
            workspace,
            slug,
            home,
            bar,
            plan,
            sel: Selection::default(),
            overlay: None,
            preview: None,
            _subscriptions: subscriptions,
        };
        view.relayout(cx);
        view
    }

    pub fn slug(&self) -> &Slug {
        &self.slug
    }

    pub fn plan(&self) -> &Entity<Plan<Rows>> {
        &self.plan
    }

    /// The push waiting for Apply, if any.
    pub fn preview(&self) -> Option<&Preview> {
        self.preview.as_ref()
    }

    /// Follows the route's query.
    pub fn set_query(&mut self, q: &str, cx: &mut Context<Self>) {
        self.bar.update(cx, |bar, cx| bar.set_text(q, cx));
    }

    fn follow_text(&mut self, cx: &mut Context<Self>) {
        let q = self.bar.read(cx).text().to_owned();
        navigate_with(Route::Timeline { ws: self.slug.clone(), q }, History::Replace, cx);
    }

    fn display(cx: &App) -> Display {
        Settings::get(cx).displays.get(VIEW_KEY).cloned().unwrap_or_else(Display::timeline)
    }

    fn folded(cx: &App) -> BTreeSet<String> {
        Settings::get(cx).folded.get(VIEW_KEY).cloned().unwrap_or_default()
    }

    /// Applies a display menu choice by its id and saves it.
    pub fn change_display(&mut self, id: &str, cx: &mut Context<Self>) {
        Settings::update(cx, |s| {
            let d = s.displays.entry(VIEW_KEY.into()).or_insert_with(Display::timeline);
            match id {
                "links" => d.links = !d.links,
                "closed" => d.show_closed = !d.show_closed,
                _ => change_display(d, id),
            }
        });
        self.relayout(cx);
    }

    /// Sets the scale and saves it.
    pub fn set_scale(&mut self, scale: Scale, cx: &mut Context<Self>) {
        Settings::update(cx, |s| {
            s.displays.entry(VIEW_KEY.into()).or_insert_with(Display::timeline).scale = scale.into();
        });
        self.plan.update(cx, |p, cx| p.set_scale(scale, cx));
        cx.notify();
    }

    /// Folds or unfolds a parent's sub-issues.
    pub fn fold(&mut self, key: String, cx: &mut Context<Self>) {
        let mut folded = Self::folded(cx);
        if !folded.remove(&key) {
            folded.insert(key);
        }
        Settings::update(cx, |s| {
            s.folded.insert(VIEW_KEY.into(), folded);
        });
        self.relayout(cx);
    }

    fn relayout(&mut self, cx: &mut Context<Self>) {
        let display = Self::display(cx);
        let folded = Self::folded(cx);
        let laid = {
            let bar = self.bar.read(cx);
            let w = self.workspace.read(cx);
            timeline(&Inputs {
                replica: &w.replica,
                pending: &w.pending,
                query: bar.query.as_ref(),
                results: bar.results.as_deref(),
                display: &display,
                folded: &folded,
                now: platform::now(),
            })
        };
        let shown: BTreeSet<IssueId> = laid.rows.iter().map(|r| r.issue.clone()).collect();
        let first = laid.rows.first().map(|r| r.issue.clone());
        self.sel.retain(&shown, first.as_ref());
        let sel = self.sel.clone();
        self.plan.update(cx, |p, cx| {
            let d = p.delegate_mut();
            d.set(laid, &display, cx);
            d.sel = sel;
            cx.notify();
        });
        self.push_selection(cx);
    }

    /// Hands the selection to the plan and the delegate.
    fn push_selection(&mut self, cx: &mut Context<Self>) {
        let (sel, focused) = (self.sel.clone(), self.sel.focused.clone());
        self.plan.update(cx, |p, cx| {
            p.delegate_mut().sel = sel;
            p.select(focused, cx);
        });
        cx.notify();
    }

    /// What the timeline shows now.
    pub fn timeline<'a>(&self, cx: &'a App) -> &'a Timeline {
        self.plan.read(cx).delegate().timeline()
    }

    pub fn focused(&self) -> Option<&IssueId> {
        self.sel.focused.as_ref()
    }

    pub fn targets(&self) -> Vec<IssueId> {
        self.sel.targets()
    }

    /// The push a date change would make, with the moves as ghosts and those off the
    /// timeline counted in the corner.
    fn ghosts(&mut self, preview: &Preview, cx: &mut Context<Self>) {
        let tl = self.timeline(cx);
        let mut ghosts = Vec::new();
        if let Change::Dates { issue, start, target } = &preview.change {
            ghosts.push(Ghost { row: issue.clone(), start: to_jiff(*start), end: to_jiff(*target) });
        }
        let mut off = 0;
        for s in &preview.outcome.shifts {
            if tl.shows(&s.issue) {
                ghosts.push(Ghost { row: s.issue.clone(), start: to_jiff(s.to.start), end: to_jiff(s.to.target) });
            } else {
                off += 1;
            }
        }
        let note = (off > 0).then(|| SharedString::from(format!("{off} more not on the timeline")));
        self.plan.update(cx, |p, cx| p.set_ghosts(ghosts, note, cx));
    }

    /// Runs `change` through the scheduler: the outcome, or a toast when it's refused.
    fn push(&self, change: &Change, cx: &mut Context<Self>) -> Option<Outcome> {
        match self.timeline(cx).graph.push(change) {
            Ok(outcome) => Some(outcome),
            Err(e) => {
                Toasts::push(StateTone::Failure, format!("Can't link: {e}"), cx);
                None
            }
        }
    }

    fn on_plan(&mut self, event: &PlanEvent<IssueId>, cx: &mut Context<Self>) {
        match event {
            PlanEvent::Moving { row, start, end } => {
                self.preview = None;
                let change = Change::Dates { issue: row.clone(), start: from_jiff(*start), target: from_jiff(*end) };
                if let Some(outcome) = self.push(&change, cx) {
                    self.ghosts(&Preview { change, outcome }, cx);
                }
            }
            PlanEvent::Moved { row, start, end } | PlanEvent::Drawn { row, start, end } => {
                let change = Change::Dates { issue: row.clone(), start: from_jiff(*start), target: from_jiff(*end) };
                let Some(outcome) = self.push(&change, cx) else {
                    return;
                };
                self.propose(Preview { change, outcome }, cx);
            }
            PlanEvent::Linked { from, from_end, to, to_end } => {
                self.link(from.clone(), to.clone(), meta_kind(PlanKind::of(*from_end, *to_end)), cx);
            }
            PlanEvent::Canceled => {
                if self.preview.is_none() {
                    self.plan.update(cx, |p, cx| p.clear_ghosts(cx));
                }
            }
            PlanEvent::Click { row, modifiers } => {
                self.cancel_preview(cx);
                if metor_gpui::primary_modifier(modifiers) {
                    self.sel.toggle(row.clone());
                } else {
                    self.sel.focus(row.clone());
                    cx.emit(PageEvent::Peek(row.clone()));
                }
                self.push_selection(cx);
            }
            PlanEvent::DoubleClick { row } => {
                if let Some(route) = self.route_of(row, cx) {
                    navigate(route, cx);
                }
            }
            PlanEvent::ContextMenu { target: MenuTarget::Row(row), position } => {
                if !self.sel.marked.contains(row) {
                    self.sel.marked.clear();
                }
                self.sel.focused = Some(row.clone());
                self.overlay = Some(Overlay::Menu(*position));
                self.push_selection(cx);
            }
            PlanEvent::ContextMenu { .. }
            | PlanEvent::Linking { .. }
            | PlanEvent::Reordered { .. } => {}
        }
    }

    /// Links `successor` after `predecessor` (decision 5): refused with a toast when it would
    /// close a loop, written at once when its dates already hold, and otherwise previewed with
    /// the successors it pushes.
    pub fn link(
        &mut self,
        predecessor: IssueId,
        successor: IssueId,
        kind: circular_types::meta::LinkKind,
        cx: &mut Context<Self>,
    ) {
        self.plan.update(cx, |p, cx| p.clear_ghosts(cx));
        let change = Change::Link { successor, predecessor, kind, lag_days: 0 };
        if let Some(outcome) = self.push(&change, cx) {
            self.propose(Preview { change, outcome }, cx);
        }
    }

    /// Writes `preview` at once when it moves nothing else; otherwise shows it and waits for
    /// Apply (D115).
    fn propose(&mut self, preview: Preview, cx: &mut Context<Self>) {
        if preview.outcome.shifts.is_empty() {
            // New dates alone are an ordinary inline edit; a link still goes through the job,
            // which knows how to write each kind.
            if let Change::Dates { issue, start, target } = &preview.change {
                self.plan.update(cx, |p, cx| p.clear_ghosts(cx));
                let patch = IssuePatch { start: Some(Some(*start)), target: Some(Some(*target)), ..IssuePatch::default() };
                self.workspace.update(cx, |w, cx| w.edit(issue, patch, cx));
                return;
            }
            self.preview = Some(preview);
            self.apply(cx);
        } else {
            self.ghosts(&preview, cx);
            self.preview = Some(preview);
            cx.notify();
        }
    }

    /// Writes the waiting push as one job: its change and every move, shown at once (D103).
    /// When the server's push differs, its moves replace the preview and the bar stays open.
    pub fn apply(&mut self, cx: &mut Context<Self>) {
        let Some(preview) = self.preview.take() else {
            return;
        };
        self.plan.update(cx, |p, cx| p.clear_ghosts(cx));
        let (change, moves) = (preview.change.clone(), preview.outcome.shifts.clone());
        let task = self.workspace.update(cx, |w, cx| w.schedule(change, moves, cx));
        cx.spawn(async move |view, cx| {
            let Some(outcome) = task.await else {
                return;
            };
            let _ = view.update(cx, |v, cx| {
                let preview = Preview { change: preview.change, outcome };
                v.ghosts(&preview, cx);
                v.preview = Some(preview);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Drops the waiting push, so every bar shows where it is.
    pub fn cancel_preview(&mut self, cx: &mut Context<Self>) {
        if self.preview.take().is_some() {
            self.plan.update(cx, |p, cx| p.clear_ghosts(cx));
            cx.notify();
        }
    }

    /// Handles a key the root passed on. Returns whether it was the timeline's.
    pub fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.preview.is_some() {
            match event.keystroke.key.as_str() {
                "enter" => {
                    self.apply(cx);
                    return true;
                }
                "escape" => {
                    self.cancel_preview(cx);
                    return true;
                }
                _ => {}
            }
        }
        keys::action(keys::Scope::Timeline, &event.keystroke).is_some_and(|a| self.act(a, window, cx))
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) -> bool {
        let rows: Vec<IssueId> = self.timeline(cx).rows.iter().map(|r| r.issue.clone()).collect();
        if rows.is_empty() {
            return false;
        }
        let at = self.sel.focused.as_ref().and_then(|f| rows.iter().position(|r| r == f));
        let next = match at {
            Some(i) => (i as isize + by).clamp(0, rows.len() as isize - 1) as usize,
            None => 0,
        };
        let issue = rows[next].clone();
        self.sel.focus(issue.clone());
        self.plan.update(cx, |p, cx| p.reveal(&issue, cx));
        self.push_selection(cx);
        true
    }

    pub fn act(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match action {
            Action::Next => self.step(1, cx),
            Action::Previous => self.step(-1, cx),
            Action::Mark => {
                let Some(f) = self.sel.focused.clone() else {
                    return false;
                };
                self.sel.toggle(f);
                self.push_selection(cx);
                true
            }
            Action::MarkAll => {
                self.sel.marked = self.timeline(cx).rows.iter().map(|r| r.issue.clone()).collect();
                self.push_selection(cx);
                true
            }
            Action::ClearMarks => {
                if self.sel.marked.is_empty() {
                    return false;
                }
                self.sel.marked.clear();
                self.push_selection(cx);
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
                let Some(f) = self.sel.focused.clone() else {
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
            Action::Nudge { start, end } => {
                let Some(f) = self.sel.focused.clone() else {
                    return false;
                };
                self.plan.update(cx, |p, cx| p.nudge(&f, i32::from(start), i32::from(end), cx));
                true
            }
            Action::Today => {
                self.plan.update(cx, |p, cx| p.show_today(cx));
                true
            }
            Action::ScaleOut | Action::ScaleIn => {
                let scale = self.plan.read(cx).scale().step(action == Action::ScaleOut);
                self.set_scale(scale, cx);
                true
            }
            _ => false,
        }
    }

    pub fn route_of(&self, issue: &IssueId, cx: &App) -> Option<Route> {
        issue_route(&self.slug, &self.workspace.read(cx).replica, issue)
    }

    /// Opens the picker for `field` over the marked rows, else the focused one.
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

    /// Opens the display options: links, closed issues and how far back they reach.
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
        let on_pick = |t: &mut Self, pick: Pick, _: &mut Window, cx: &mut Context<Self>| {
            let Pick::Toggled(id, _) = pick else {
                return;
            };
            t.change_display(&id, cx);
        };
        let spec = menu::Spec { kind: Kind::Several, placeholder: "Display options…", at };
        let menu = menu::open_live(live, spec, on_pick, Self::close, window, cx);
        self.overlay = Some(Overlay::Picker(menu::Overlay::Menu(menu)));
        cx.notify();
    }

    /// The right-click menu: the issue's properties, its dates, and its links out.
    fn menu(&self, at: Point<Pixels>, cx: &mut Context<Self>) -> AnyElement {
        let Some(issue) = self.sel.focused.clone() else {
            return div().into_any_element();
        };
        let w = self.workspace.read(cx);
        let path = issue_path(&w.replica, &issue);
        let github = path.as_ref().map(|p| format!("https://github.com/{}/{}/issues/{}", p.owner, p.repo, p.number));
        let link = self.route_of(&issue, cx).map(|r| format!("{}{r}", platform::origin()));
        type MenuAction = Box<dyn Fn(&mut TimelineView, &mut Window, &mut Context<TimelineView>)>;
        let item = |ix: usize, label: &'static str, cx: &mut Context<Self>, f: MenuAction| {
            menu_item(ix, label, false, cx).on_click(cx.listener(move |t, _, window, cx| f(t, window, cx)))
        };
        let field = |f: Field| -> MenuAction { Box::new(move |t, window, cx| t.open(f, Some(at), window, cx)) };
        let card = menu_card(cx)
            .id("timeline-menu")
            .occlude()
            .on_mouse_down_out(cx.listener(|t, _, window, cx| t.close_menu(window, cx)))
            .child(item(0, "Status…", cx, field(Field::Status)))
            .child(item(1, "Priority…", cx, field(Field::Priority)))
            .child(item(2, "Assignees…", cx, field(Field::Assignees)))
            .child(item(3, "Labels…", cx, field(Field::Labels)))
            .child(menu_separator(cx))
            .child(item(4, "Start date…", cx, field(Field::Start)))
            .child(item(5, "Target date…", cx, field(Field::Target)))
            .child(menu_separator(cx))
            .child(item(
                6,
                "Open on GitHub",
                cx,
                Box::new(move |t, window, cx| {
                    if let Some(url) = &github {
                        platform::open_tab(url);
                    }
                    t.close_menu(window, cx);
                }),
            ))
            .child(item(
                7,
                "Copy link",
                cx,
                Box::new(move |t, window, cx| {
                    if let Some(link) = &link {
                        cx.write_to_clipboard(ClipboardItem::new_string(link.clone()));
                    }
                    t.close_menu(window, cx);
                }),
            ));
        floating("timeline-menu", Some(at), Anchor::TopLeft, card, cx)
    }

    /// The confirm bar (D115): what the push moves, with Apply and Cancel.
    fn confirm_bar(&self, preview: &Preview, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        let tl = self.timeline(cx);
        let moves = preview.outcome.shifts.len();
        let off = preview.outcome.shifts.iter().filter(|s| !tl.shows(&s.issue)).count();
        let skipped = preview.outcome.skipped.len();
        let mut text = format!("Moves {moves} issue{}", if moves == 1 { "" } else { "s" });
        if off > 0 {
            text.push_str(&format!(" · {off} not on the timeline"));
        }
        if skipped > 0 {
            text.push_str(&format!(" · {skipped} skipped"));
        }
        let why = {
            let w = self.workspace.read(cx);
            preview
                .outcome
                .skipped
                .iter()
                .map(|(id, skip)| {
                    let key = w.key_of(id).unwrap_or_else(|| id.to_string());
                    let reason = match skip {
                        Skip::Closed => "closed",
                        Skip::Undated => "missing a date",
                        Skip::Stub => "not in the Project",
                    };
                    format!("{key}: {reason}")
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        let button = |id: &'static str, label: &'static str, hint: &'static str, primary: bool| {
            let hover = theme.selection_bg;
            div()
                .id(id)
                .h(px(CONTROL_HEIGHT))
                .px(px(12.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .rounded(px(CONTROL_RADIUS))
                .text_size(px(TEXT))
                .text_color(theme.text_primary)
                .cursor_pointer()
                .when(primary, |b| b.border_1().border_color(theme.border_primary).bg(theme.bg_secondary))
                .hover(move |s| s.bg(hover))
                .child(label)
                .child(div().text_size(px(SMALL)).text_color(theme.text_tertiary).child(hint))
        };
        div()
            .absolute()
            .bottom(px(16.0))
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .id("timeline-confirm")
                    .occlude()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .pl(px(14.0))
                    .pr(px(6.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(theme.border_primary)
                    .bg(theme.bg_elevated)
                    .shadow_lg()
                    .child(
                        div()
                            .id("timeline-confirm-text")
                            .text_size(px(TEXT))
                            .text_color(theme.text_secondary)
                            .when(skipped > 0, |d| {
                                let why = SharedString::from(why.clone());
                                d.tooltip(move |_, cx| metor_gpui::TooltipText::build(why.clone(), cx))
                            })
                            .child(text),
                    )
                    .child(
                        button("timeline-cancel", "Cancel", "Esc", false)
                            .on_click(cx.listener(|t, _, _, cx| t.cancel_preview(cx))),
                    )
                    .child(button("timeline-apply", "Apply", "↵", true).on_click(cx.listener(|t, _, _, cx| t.apply(cx)))),
            )
            .into_any_element()
    }

    /// The scale switch and Today, beside the query.
    fn tools(&self, cx: &mut Context<Self>) -> AnyElement {
        let scale = self.plan.read(cx).scale();
        let labels: Vec<&str> = Scale::ALL.iter().map(|s| s.label()).collect();
        let chosen = Scale::ALL.iter().position(|s| *s == scale);
        let weak = cx.weak_entity();
        let switch = crate::views::common::selector(
            "timeline-scale",
            &labels,
            chosen,
            move |ix, _, cx| {
                let _ = weak.update(cx, |t, cx| t.set_scale(Scale::ALL[ix], cx));
            },
            cx,
        );
        let today = icon_action("timeline-today", Icon::JumpToStart, "Today (T)", cx)
            .on_click(cx.listener(|t, _, _, cx| t.plan.update(cx, |p, cx| p.show_today(cx))));
        div().flex().flex_row().items_center().gap(px(8.0)).child(switch).child(today).into_any_element()
    }
}

/// The timeline's display options.
fn display_items(d: &Display) -> Vec<Choice> {
    let mut items = vec![
        Choice::new("links", "Show links").section("Options").checked(d.links),
        Choice::new("closed", "Show closed issues").section("Options").checked(d.show_closed),
    ];
    items.extend(Completed::ALL.iter().map(|c| {
        Choice::new(format!("completed:{c:?}"), c.label()).section("Closed issues").checked(d.completed == *c)
    }));
    items
}

impl Focusable for TimelineView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.bar.focus_handle(cx)
    }
}

impl Render for TimelineView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme: std::sync::Arc<Theme> = theme(cx);
        let loading = self.workspace.read(cx).status == Status::Loading;
        let note = self.bar.read(cx).note(cx);
        let empty = self.timeline(cx).rows.is_empty();
        let overlay = match &self.overlay {
            Some(Overlay::Picker(o)) => Some(o.render(window)),
            Some(Overlay::Menu(at)) => Some(self.menu(*at, cx)),
            None => None,
        };
        let confirm = self.preview.clone().map(|p| self.confirm_bar(&p, cx));
        let body = if loading {
            crate::views::message("Loading…", cx)
        } else if empty {
            crate::views::message("No issues with dates match. Set a start or target date to see one here.", cx)
        } else {
            div().flex_1().min_h_0().child(self.plan.clone()).into_any_element()
        };
        let tools = self.tools(cx);
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.bg_primary)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .pr(px(12.0))
                    .child(div().flex_1().min_w_0().child(self.bar.clone()))
                    .child(tools),
            )
            .when_some(note, |page, (text, color)| {
                page.child(div().px(px(14.0)).pt(px(4.0)).text_size(px(SMALL)).text_color(color).child(text))
            })
            .child(body)
            .children(confirm)
            .children(overlay)
    }
}
