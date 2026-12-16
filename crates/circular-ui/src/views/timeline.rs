//! The timeline page (plan 10 §4): dated issues on a calendar, drawn by metor-gpui's `Plan`
//! from what [`timeline`](crate::timeline::timeline) lays out.
//!
//! Dragging a bar previews every issue its links would push as ghosts (D115). Letting go writes
//! at once when nothing else moves; otherwise a confirm bar at the foot of the page asks first.

use std::collections::{BTreeSet, HashMap};

use chrono::{Datelike, NaiveDate};
use circular_types::schedule::{Change, Outcome, Skip};
use circular_client::ChartEdit;
use circular_types::meta::LinkKind;
use circular_types::{Chart, ChartId, IssueId, IssuePatch, Slug};
use gpui::{
    AnyElement, App, ClipboardItem, Context, ElementId, Entity, EntityId, EventEmitter, FocusHandle, Focusable,
    KeyDownEvent, Pixels, Point, Render, SharedString, Subscription, WeakEntity, Window, div, prelude::*, px,
};
use metor_gpui::menu::{menu_card, menu_heading, menu_item, menu_separator};
use metor_gpui::plan::{
    Ghost, LinkKind as PlanKind, LinkState as PlanState, MenuTarget, Plan, PlanDelegate, PlanEvent, PlanLink, PlanRow,
    RowTarget, Scale, Span,
};
use metor_gpui::{Avatar, CONTROL_HEIGHT, CONTROL_RADIUS, Icon, StateTone, TextField, TextFieldHost, Theme, Toasts, theme};

use crate::app::{History, navigate, navigate_with};
use crate::keys::{self, Action};
use crate::layout::{Completed, Display, TimeScale};
use crate::platform;
use crate::route::Route;
use crate::settings::Settings;
use crate::timeline::{Inputs, Row, Timeline, timeline};
use crate::views::PageEvent;
use crate::session::Session;
use crate::views::common::{HEADING, Leaving, SMALL, TEXT, fill, float_menu, icon_action, option_color, release_outside, status_icon};
use crate::views::fields::{Field, open_for_issues};
use crate::views::list::{change_display, issue_path, issue_route};
use crate::views::menu::{self, Choice, Kind, Pick};
use crate::views::query::{OpenDisplay, QueryBar, QueryEvent};
use crate::views::select::Selection;
use crate::workspace::{Status, WorkspaceState};

/// The key a view's display and folds are saved under: the timeline's, or one per chart.
fn view_key(chart: Option<&ChartId>) -> String {
    chart.map_or_else(|| "timeline".to_owned(), |c| format!("chart:{c}"))
}

fn display_of(key: &str, cx: &App) -> Display {
    Settings::get(cx).displays.get(key).cloned().unwrap_or_else(Display::timeline)
}

/// The id of the Unscheduled section's row, which no issue has.
fn unscheduled_row() -> IssueId {
    IssueId::from("unscheduled".to_owned())
}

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
    /// Whether the rows are a chart's, which the user orders (plan 10 §3.3).
    chart: bool,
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
        let mut rows: Vec<PlanRow<IssueId>> = timeline
            .rows
            .iter()
            .map(|row| {
                let span = match (row.summary, row.days()) {
                    (Some((s, e)), _) => Span::Summary { start: to_jiff(s), end: to_jiff(e) },
                    (None, Some((s, e))) => Span::Bar { start: to_jiff(s), end: to_jiff(e) },
                    (None, None) => Span::Undated,
                };
                // An undated open row is drawn on to give it dates (D114).
                let fixed = if matches!(span, Span::Undated) { row.closed } else { !row.draggable() };
                PlanRow {
                    id: row.issue.clone(),
                    depth: row.depth,
                    span,
                    color: color(row),
                    faint: row.closed,
                    fixed,
                }
            })
            .collect();
        if let Some(at) = timeline.unscheduled {
            let section = PlanRow {
                id: unscheduled_row(),
                depth: 0,
                span: Span::Section("Unscheduled".into()),
                color: tertiary,
                faint: false,
                fixed: true,
            };
            rows.insert(at, section);
        }
        self.rows = rows;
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

    /// The marked rows, in their order, when the drag starts on one of them.
    fn drag_rows(&self, row: &IssueId) -> Vec<IssueId> {
        if !self.sel.marked.contains(row) {
            return vec![row.clone()];
        }
        self.timeline.rows.iter().filter(|r| self.sel.marked.contains(&r.issue)).map(|r| r.issue.clone()).collect()
    }

    /// Only a chart's rows are ordered by hand; the workspace timeline's order comes from
    /// dates (plan 10 §3.3). A row can't go into itself or its own sub-issues, nor next to
    /// the Unscheduled header.
    fn can_reorder(&self, rows: &[IssueId], target: &RowTarget<IssueId>) -> bool {
        let (RowTarget::Before(t) | RowTarget::After(t) | RowTarget::Into(t)) = target;
        if !self.chart || *t == unscheduled_row() || rows.contains(t) {
            return false;
        }
        !rows.iter().any(|r| self.timeline.descends(t, r))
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
    /// A link's menu: its kind, lag and removal (plan 10 §4.4).
    Link(u64, Point<Pixels>),
    /// The chart's own menu: rename and delete.
    Chart(Point<Pixels>),
}

/// Which context menu is shown, to fade it out where it was once it closes.
#[derive(Clone, Copy, PartialEq)]
enum Shown {
    Row(Point<Pixels>),
    Link(u64, Point<Pixels>),
    Chart(Point<Pixels>),
}

/// The timeline page.
pub struct TimelineView {
    pub workspace: Entity<WorkspaceState>,
    slug: Slug,
    /// The chart shown, or `None` for the workspace timeline.
    chart: Option<ChartId>,
    /// Whether a relayout is already queued for the workspace's latest change.
    relayout_due: bool,
    /// Whether the next relayout comes from a fold, which slides however many rows it moves.
    folding: bool,
    /// The dates the ghosts show, by issue, which the rows sort by while a drag or push waits.
    proposed: HashMap<IssueId, (NaiveDate, NaiveDate)>,
    /// Whether to start editing the name once shown, as a new chart does.
    pub rename_on_open: bool,
    /// The chart's name, while it is edited in place.
    name: Option<TextField>,
    name_focus: FocusHandle,
    name_blur: Option<Subscription>,
    home: FocusHandle,
    bar: Entity<QueryBar>,
    plan: Entity<Plan<Rows>>,
    sel: Selection,
    overlay: Option<Overlay>,
    menus: Leaving<Shown>,
    preview: Option<Preview>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PageEvent> for TimelineView {}

impl TimelineView {
    pub fn new(
        workspace: Entity<WorkspaceState>,
        slug: Slug,
        q: &str,
        chart: Option<ChartId>,
        home: FocusHandle,
        cx: &mut Context<Self>,
    ) -> Self {
        let key = view_key(chart.as_ref());
        let weak = cx.weak_entity();
        let display: OpenDisplay = {
            let weak = weak.clone();
            std::rc::Rc::new(move |at, window, cx| {
                let _ = weak.update(cx, |t, cx| t.open_display(at, window, cx));
            })
        };
        let bar = cx.new(|cx| QueryBar::new(workspace.clone(), q, home.clone(), cx).with_display(display));
        let scale = display_of(&key, cx).scale;
        let plan = cx.new(|cx| {
            let mut plan = Plan::new(
                Rows {
                    view: weak,
                    workspace: workspace.clone(),
                    chart: chart.is_some(),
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
            // Changes coalesce: a burst of events and edits lays the rows out once (plan 10 §7).
            cx.observe(&workspace, |t, _, cx| {
                if !t.relayout_due {
                    t.relayout_due = true;
                    let this = cx.weak_entity();
                    cx.defer(move |cx| {
                        let _ = this.update(cx, |t, cx| {
                            t.relayout_due = false;
                            t.relayout(cx);
                        });
                    });
                }
            }),
        ];
        let mut view = Self {
            workspace,
            slug,
            chart,
            rename_on_open: false,
            relayout_due: false,
            folding: false,
            proposed: HashMap::new(),
            name: None,
            name_focus: cx.focus_handle(),
            name_blur: None,
            home,
            bar,
            plan,
            sel: Selection::default(),
            overlay: None,
            menus: Leaving::default(),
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

    fn settings_key(&self) -> String {
        view_key(self.chart.as_ref())
    }

    fn display(&self, cx: &App) -> Display {
        display_of(&self.settings_key(), cx)
    }

    fn folded(&self, cx: &App) -> BTreeSet<String> {
        Settings::get(cx).folded.get(&self.settings_key()).cloned().unwrap_or_default()
    }

    /// Applies a display menu choice by its id and saves it.
    pub fn change_display(&mut self, id: &str, cx: &mut Context<Self>) {
        let key = self.settings_key();
        Settings::update(cx, |s| {
            let d = s.displays.entry(key).or_insert_with(Display::timeline);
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
        let key = self.settings_key();
        Settings::update(cx, |s| {
            s.displays.entry(key).or_insert_with(Display::timeline).scale = scale.into();
        });
        self.plan.update(cx, |p, cx| p.set_scale(scale, cx));
        cx.notify();
    }

    /// Folds or unfolds a parent's sub-issues.
    pub fn fold(&mut self, key: String, cx: &mut Context<Self>) {
        let mut folded = self.folded(cx);
        if !folded.remove(&key) {
            folded.insert(key);
        }
        let view = self.settings_key();
        Settings::update(cx, |s| {
            s.folded.insert(view, folded);
        });
        self.folding = true;
        self.relayout(cx);
    }

    fn relayout(&mut self, cx: &mut Context<Self>) {
        // Rows slide to their new places rather than jump, unless most of them changed, as a new
        // query changes them. A fold always slides: it opens or shuts under its parent.
        let folding = std::mem::take(&mut self.folding);
        let before: Vec<_> = self.plan.read(cx).delegate().rows().iter().map(|r| r.id.clone()).collect();
        let display = self.display(cx);
        let folded = self.folded(cx);
        let laid = {
            let bar = self.bar.read(cx);
            let w = self.workspace.read(cx);
            let chart = self.chart.as_ref().map(|id| w.chart(id).unwrap_or_else(|| Chart {
                workspace: w.id.clone(),
                name: String::new(),
                rows: Vec::new(),
            }));
            timeline(&Inputs {
                replica: &w.replica,
                pending: &w.pending,
                query: bar.query.as_ref(),
                results: bar.results.as_deref(),
                display: &display,
                folded: &folded,
                now: platform::now(),
                chart: chart.as_ref(),
                proposed: Some(&self.proposed),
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
            let after: Vec<_> = p.delegate().rows().iter().map(|r| r.id.clone()).collect();
            if folding || !metor_gpui::Slide::replaces_most(&before, &after) {
                p.slide_from(&before);
            }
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
        let note = (off > 0).then(|| SharedString::from(format!("{off} more not on {}", self.place())));
        self.plan.update(cx, |p, cx| p.set_ghosts(ghosts, note, cx));
        let mut proposed: HashMap<IssueId, (NaiveDate, NaiveDate)> =
            preview.outcome.shifts.iter().map(|s| (s.issue.clone(), (s.to.start, s.to.target))).collect();
        if let Change::Dates { issue, start, target } = &preview.change {
            proposed.insert(issue.clone(), (*start, *target));
        }
        self.propose_order(proposed, cx);
    }

    /// Clears the ghosts, so every bar shows, and sorts, where it is.
    fn clear_ghosts(&mut self, cx: &mut Context<Self>) {
        self.plan.update(cx, |p, cx| p.clear_ghosts(cx));
        self.propose_order(HashMap::new(), cx);
    }

    /// Sorts the rows by `proposed` dates where they have them, sliding them to their places
    /// as a dragged bar passes others.
    fn propose_order(&mut self, proposed: HashMap<IssueId, (NaiveDate, NaiveDate)>, cx: &mut Context<Self>) {
        if proposed != self.proposed {
            self.proposed = proposed;
            self.relayout(cx);
        }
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
                    self.clear_ghosts(cx);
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
            PlanEvent::ContextMenu { target: MenuTarget::Link(id), position } => {
                self.overlay = Some(Overlay::Link(*id, *position));
                cx.notify();
            }
            PlanEvent::Reordered { rows, target } => self.reorder(rows, target, cx),
            PlanEvent::Linking { .. } => {}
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
        self.clear_ghosts(cx);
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
                self.clear_ghosts(cx);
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
        let (change, moves) = (preview.change.clone(), preview.outcome.shifts.clone());
        let task = self.workspace.update(cx, |w, cx| w.schedule(change, moves, cx));
        // After the write shows, so the rows sort by the new dates without stepping back first.
        self.clear_ghosts(cx);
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
            self.clear_ghosts(cx);
            cx.notify();
        }
    }

    /// The chart shown, if this is a chart.
    pub fn chart(&self) -> Option<&ChartId> {
        self.chart.as_ref()
    }

    /// What the view is called in counts of issues off it.
    fn place(&self) -> &'static str {
        if self.chart.is_some() { "this chart" } else { "the timeline" }
    }

    /// Moves dragged rows on a chart (plan 10 §3.3). Before or after a row puts them beside it
    /// under that row's parent; into a row makes them its last sub-issues. A row whose parent
    /// changes is written as an inline edit, shown at once (D103); the order is the chart's.
    fn reorder(&mut self, rows: &[IssueId], target: &RowTarget<IssueId>, cx: &mut Context<Self>) {
        self.cancel_preview(cx);
        let Some(id) = self.chart.clone() else {
            return;
        };
        let Some(chart) = self.workspace.read(cx).chart(&id) else {
            return;
        };
        let tl = self.timeline(cx);
        let (parent, after) = match target {
            RowTarget::Into(t) => {
                // After its last child on the chart, or the row itself when it has none.
                let last = chart
                    .rows
                    .iter()
                    .rev()
                    .find(|r| !rows.contains(r) && tl.parent_of(r) == Some(t))
                    .cloned();
                (Some(t.clone()), Some(last.unwrap_or_else(|| t.clone())))
            }
            RowTarget::Before(t) | RowTarget::After(t) => {
                let order: Vec<&IssueId> = chart.rows.iter().filter(|r| !rows.contains(r)).collect();
                let at = order.iter().position(|r| *r == t).unwrap_or(order.len());
                let after = match target {
                    RowTarget::After(_) => Some(t.clone()),
                    _ => at.checked_sub(1).map(|i| order[i].clone()),
                };
                (tl.parent_of(t).cloned(), after)
            }
        };
        let moves: Vec<(IssueId, IssuePatch)> = rows
            .iter()
            .filter(|r| tl.parent_of(r) != parent.as_ref())
            .map(|r| (r.clone(), IssuePatch { parent: Some(parent.clone()), ..IssuePatch::default() }))
            .collect();
        let edit = ChartEdit::Place { issues: rows.to_vec(), after };
        self.workspace.update(cx, |w, cx| {
            w.edit_chart(&id, edit, cx);
            for (issue, patch) in moves {
                w.edit(&issue, patch, cx);
            }
        });
    }

    /// Takes `issues` off the chart. Their sub-issues stay, moving up to the top level.
    pub fn remove(&mut self, issues: Vec<IssueId>, cx: &mut Context<Self>) {
        self.cancel_preview(cx);
        let Some(id) = self.chart.clone() else {
            return;
        };
        self.workspace.update(cx, |w, cx| w.edit_chart(&id, ChartEdit::Remove(issues), cx));
    }

    /// Opens the workspace's issues not on the chart; a pick adds it with its sub-issues.
    pub fn open_add_issues(&mut self, at: Option<Point<Pixels>>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.chart.clone() else {
            return;
        };
        let items = {
            let w = self.workspace.read(cx);
            let on: BTreeSet<IssueId> = w.chart(&id).map(|c| c.rows.into_iter().collect()).unwrap_or_default();
            issue_choices(&w.replica, |i| !on.contains(i))
        };
        let on_pick = move |t: &mut Self, pick: Pick, _: &mut Window, cx: &mut Context<Self>| {
            let Pick::Chose(issue) = pick else {
                return;
            };
            let issues = with_subtree(&t.workspace.read(cx).replica, &IssueId::from(issue.to_string()));
            t.workspace.update(cx, |w, cx| w.edit_chart(&id, ChartEdit::Append(issues), cx));
        };
        let spec = menu::Spec { kind: Kind::One, placeholder: "Add an issue and its sub-issues…", at };
        let menu = menu::open(items, spec, on_pick, Self::close, window, cx);
        self.overlay = Some(Overlay::Picker(menu::Overlay::Menu(menu)));
        cx.notify();
    }

    /// Opens an issue picker; the pick is linked before (`predecessor`) or after the focused
    /// issue, finish to start, through the scheduler (decision 5).
    pub fn open_link_to(&mut self, predecessor: bool, at: Option<Point<Pixels>>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(focused) = self.sel.focused.clone() else {
            return;
        };
        let items = issue_choices(&self.workspace.read(cx).replica, |i| *i != focused);
        let on_pick = move |t: &mut Self, pick: Pick, _: &mut Window, cx: &mut Context<Self>| {
            let Pick::Chose(other) = pick else {
                return;
            };
            let other = IssueId::from(other.to_string());
            let (p, s) = if predecessor { (other, focused.clone()) } else { (focused.clone(), other) };
            t.link(p, s, LinkKind::Fs, cx);
        };
        let placeholder = if predecessor { "Add predecessor…" } else { "Add successor…" };
        let menu = menu::open(items, menu::Spec { kind: Kind::One, placeholder, at }, on_pick, Self::close, window, cx);
        self.overlay = Some(Overlay::Picker(menu::Overlay::Menu(menu)));
        cx.notify();
    }

    /// Changes a link's kind or lag, through the scheduler as a new link is (plan 10 §4.4).
    fn relink(&mut self, link: u64, kind: LinkKind, lag_days: i32, cx: &mut Context<Self>) {
        let Some(l) = self.timeline(cx).links.get(link as usize).cloned() else {
            return;
        };
        if l.kind == kind && l.lag_days == lag_days {
            return;
        }
        self.clear_ghosts(cx);
        let change = Change::Link { successor: l.successor, predecessor: l.predecessor, kind, lag_days };
        if let Some(outcome) = self.push(&change, cx) {
            self.propose(Preview { change, outcome }, cx);
        }
    }

    /// Removes a link. Nothing moves, so it is written at once.
    fn unlink(&mut self, link: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(l) = self.timeline(cx).links.get(link as usize).cloned() else {
            return;
        };
        let change = Change::Unlink { successor: l.successor, predecessor: l.predecessor };
        self.close_menu(window, cx);
        if let Some(outcome) = self.push(&change, cx) {
            self.propose(Preview { change, outcome }, cx);
        }
    }

    /// A link's menu: its four kinds, its lag in days (negative for a lead), and Remove.
    fn link_menu(&self, link: u64, at: Point<Pixels>, leaving: Option<ElementId>, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        let Some(l) = self.timeline(cx).links.get(link as usize).cloned() else {
            return div().into_any_element();
        };
        let (from, to) = {
            let w = self.workspace.read(cx);
            (w.key_of(&l.predecessor).unwrap_or_default(), w.key_of(&l.successor).unwrap_or_default())
        };
        let kinds = [
            (LinkKind::Fs, "Finish to start"),
            (LinkKind::Ss, "Start to start"),
            (LinkKind::Ff, "Finish to finish"),
            (LinkKind::Sf, "Start to finish"),
        ];
        let lag = l.lag_days;
        let step = |id: &'static str, icon: Icon, tip: &'static str, by: i32, cx: &mut Context<Self>| {
            icon_action(id, icon, tip, cx).on_click(cx.listener(move |t, _, _, cx| {
                if let Some(l) = t.timeline(cx).links.get(link as usize).cloned() {
                    t.relink(link, l.kind, l.lag_days + by, cx);
                }
            }))
        };
        let lag_text = match lag {
            0 => "No lag".to_owned(),
            1 | -1 => format!("{lag:+} day"),
            _ => format!("{lag:+} days"),
        };
        let lag_row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .px(px(12.0))
            .h(px(CONTROL_HEIGHT))
            .child(div().flex_1().text_size(px(TEXT)).text_color(theme.text_secondary).child("Lag"))
            .child(step("link-lag-less", Icon::Subtract, "A day less", -1, cx))
            .child(
                div()
                    .min_w(px(56.0))
                    .flex()
                    .justify_center()
                    .text_size(px(TEXT))
                    .text_color(theme.text_primary)
                    .child(lag_text),
            )
            .child(step("link-lag-more", Icon::Add, "A day more", 1, cx));
        let mut card = menu_card(cx)
            .id("link-menu")
            .occlude()
            .on_mouse_down_out(cx.listener(|t, _, window, cx| t.close_menu(window, cx)))
            .child(menu_heading(format!("{from} → {to}"), cx));
        for (ix, (kind, label)) in kinds.into_iter().enumerate() {
            card = card.child(menu_item(ix, label, l.kind == kind, cx).on_click(cx.listener(move |t, _, window, cx| {
                t.close_menu(window, cx);
                t.relink(link, kind, lag, cx);
            })));
        }
        let card = card
            .child(menu_separator(cx))
            .child(lag_row)
            .child(menu_separator(cx))
            .child(menu_item(4, "Remove link", false, cx).on_click(cx.listener(move |t, _, window, cx| t.unlink(link, window, cx))));
        float_menu("link-menu", at, card, leaving, cx)
    }

    /// Opens "Add to chart…" for the marked or focused issues.
    pub fn open_add_to_chart(&mut self, at: Option<Point<Pixels>>, window: &mut Window, cx: &mut Context<Self>) {
        let targets = self.targets();
        if let Some(o) = open_add_to_chart(&self.workspace.clone(), targets, at, Self::close, window, cx) {
            self.overlay = Some(Overlay::Picker(o));
            cx.notify();
        }
    }

    /// Starts editing the chart's name in place.
    pub fn edit_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(chart) = self.chart.as_ref().and_then(|id| self.workspace.read(cx).chart(id)) else {
            return;
        };
        let mut field = TextField::new("Untitled chart", cx).font_size(px(HEADING));
        fill(&mut field, &chart.name);
        self.name = Some(field);
        self.overlay = None;
        self.name_focus.focus(window, cx);
        // As Linear: leaving the editor keeps what was typed.
        self.name_blur = Some(cx.on_blur(&self.name_focus, window, |t, window, cx| t.commit_name(window, cx)));
        cx.notify();
    }

    /// Ends the name edit, saving a changed, non-blank name.
    fn commit_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(field) = self.name.take() else {
            return;
        };
        self.name_blur = None;
        self.home.focus(window, cx);
        let name = field.text.trim().to_owned();
        if let Some(id) = self.chart.clone() {
            let old = self.workspace.read(cx).chart(&id).map(|c| c.name);
            if !name.is_empty() && old.as_deref() != Some(name.as_str()) {
                self.workspace.update(cx, |w, cx| w.edit_chart(&id, ChartEdit::Rename(name), cx));
            }
        }
        cx.notify();
    }

    fn on_name_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        crate::views::common::hold_key(event, cx);
        match event.keystroke.key.as_str() {
            "enter" | "escape" => self.commit_name(window, cx),
            _ => {
                if let Some(field) = &mut self.name
                    && field.handle_key_down(event, cx)
                {
                    cx.notify();
                }
            }
        }
    }

    /// Deletes the chart and goes back to the timeline.
    pub fn delete_chart(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.chart.clone() else {
            return;
        };
        self.workspace.update(cx, |w, cx| w.delete_chart(&id, cx));
        navigate(Route::Timeline { ws: self.slug.clone(), q: String::new() }, cx);
    }

    /// The chart's "…" menu: rename and delete.
    fn chart_menu(&self, at: Point<Pixels>, leaving: Option<ElementId>, cx: &mut Context<Self>) -> AnyElement {
        let card = menu_card(cx)
            .id("chart-menu")
            .occlude()
            .on_mouse_down_out(cx.listener(|t, _, window, cx| t.close_menu(window, cx)))
            .child(menu_item(0, "Rename", false, cx).on_click(cx.listener(|t, _, window, cx| t.edit_name(window, cx))))
            .child(menu_item(1, "Add issues…", false, cx).on_click(cx.listener(move |t, _, window, cx| {
                t.overlay = None;
                t.open_add_issues(Some(at), window, cx);
            })))
            .child(menu_separator(cx))
            .child(menu_item(2, "Delete chart", false, cx).on_click(cx.listener(|t, _, window, cx| {
                t.close_menu(window, cx);
                t.delete_chart(cx);
            })));
        float_menu("chart-menu", at, card, leaving, cx)
    }

    /// The chart's header: its name, edited in place, and its menu.
    fn chart_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        let name = self
            .chart
            .as_ref()
            .and_then(|id| self.workspace.read(cx).chart(id))
            .map(|c| c.name)
            .unwrap_or_default();
        let title: AnyElement = match &self.name {
            Some(field) => release_outside(div(), &self.name_focus)
                .id("chart-name-editor")
                .min_w(px(160.0))
                .cursor_text()
                .track_focus(&self.name_focus)
                .on_key_down(cx.listener(Self::on_name_key))
                .child(field.input_element(&self.name_focus, cx.entity().downgrade()))
                .into_any_element(),
            None => div()
                .id("chart-name")
                .text_size(px(HEADING))
                .text_color(theme.text_primary)
                .cursor_text()
                .on_click(cx.listener(|t, _, window, cx| t.edit_name(window, cx)))
                .child(SharedString::from(name))
                .into_any_element(),
        };
        let more = icon_action("chart-more", Icon::ChevronDown, "Chart options", cx)
            .on_click(cx.listener(|t, e: &gpui::ClickEvent, _, cx| {
                t.overlay = Some(Overlay::Chart(e.position()));
                cx.notify();
            }));
        let add = icon_action("chart-add", Icon::Add, "Add issues", cx)
            .on_click(cx.listener(|t, e: &gpui::ClickEvent, window, cx| t.open_add_issues(Some(e.position()), window, cx)));
        // As the query bar's Display button.
        let display = div()
            .id("chart-display")
            .flex_none()
            .px(px(8.0))
            .h(px(22.0))
            .flex()
            .items_center()
            .rounded(px(CONTROL_RADIUS))
            .border_1()
            .border_color(theme.border_primary)
            .text_size(px(SMALL))
            .cursor_pointer()
            .hover(|s| s.bg(theme.selection_bg))
            .on_click(cx.listener(|t, e: &gpui::ClickEvent, window, cx| t.open_display(Some(e.position()), window, cx)))
            .child("Display");
        div()
            .h(px(44.0))
            .px(px(16.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .child(title)
            .child(more)
            .child(div().flex_1())
            .child(add)
            .child(display)
            .into_any_element()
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
            Action::RemoveFromChart => {
                let targets = self.targets();
                if self.chart.is_none() || targets.is_empty() {
                    return false;
                }
                self.remove(targets, cx);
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
        // Any other edit drops a waiting push (gap-fill 4).
        self.cancel_preview(cx);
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
        let key = self.settings_key();
        let live: menu::Live = Box::new(move |cx| {
            let display = display_of(&key, cx);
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
    fn menu(&self, at: Point<Pixels>, leaving: Option<ElementId>, cx: &mut Context<Self>) -> AnyElement {
        let Some(issue) = self.sel.focused.clone() else {
            return div().into_any_element();
        };
        let w = self.workspace.read(cx);
        let path = issue_path(&w.replica, &issue);
        let github = path.as_ref().map(|p| format!("{}/{}/{}/issues/{}", crate::session::Session::github_url(cx), p.owner, p.repo, p.number));
        let link = self.route_of(&issue, cx).map(|r| format!("{}{r}", platform::origin()));
        type MenuAction = Box<dyn Fn(&mut TimelineView, &mut Window, &mut Context<TimelineView>)>;
        let item = |ix: usize, label: &'static str, cx: &mut Context<Self>, f: MenuAction| {
            menu_item(ix, label, false, cx).on_click(cx.listener(move |t, _, window, cx| f(t, window, cx)))
        };
        let field = |f: Field| -> MenuAction { Box::new(move |t, window, cx| t.open(f, Some(at), window, cx)) };
        let on_chart = self.chart.is_some();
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
            .child(item(6, "Add predecessor…", cx, Box::new(move |t, window, cx| t.open_link_to(true, Some(at), window, cx))))
            .child(item(7, "Add successor…", cx, Box::new(move |t, window, cx| t.open_link_to(false, Some(at), window, cx))))
            .child(menu_separator(cx))
            .child(item(8, "Add to chart…", cx, Box::new(move |t, window, cx| t.open_add_to_chart(Some(at), window, cx))))
            .when(on_chart, |card| {
                card.child(item(
                    9,
                    "Remove from chart",
                    cx,
                    Box::new(|t, window, cx| {
                        let targets = t.targets();
                        t.close_menu(window, cx);
                        t.remove(targets, cx);
                    }),
                ))
            })
            .child(menu_separator(cx))
            .child(item(
                10,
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
                11,
                "Copy link",
                cx,
                Box::new(move |t, window, cx| {
                    if let Some(link) = &link {
                        cx.write_to_clipboard(ClipboardItem::new_string(link.clone()));
                    }
                    t.close_menu(window, cx);
                }),
            ));
        float_menu("timeline-menu", at, card, leaving, cx)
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
            text.push_str(&format!(" · {off} not on {}", self.place()));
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
            let active = theme.state_color(StateTone::Active);
            div()
                .id(id)
                .h(px(CONTROL_HEIGHT - 4.0))
                .px(px(10.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .rounded(px(CONTROL_RADIUS))
                .text_size(px(TEXT))
                .text_color(theme.text_primary)
                .cursor_pointer()
                .when(primary, |b| b.border_1().border_color(active).bg(Theme::dim(active, 0.25)))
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
        if self.rename_on_open {
            self.rename_on_open = false;
            let this = cx.entity();
            window.defer(cx, move |window, cx| this.update(cx, |t, cx| t.edit_name(window, cx)));
        }
        let theme: std::sync::Arc<Theme> = theme(cx);
        let loading = self.workspace.read(cx).status == Status::Loading;
        let note = self.bar.read(cx).note(cx);
        let empty = self.timeline(cx).rows.is_empty();
        let overlay = match &self.overlay {
            Some(Overlay::Picker(o)) => Some(o.render(window, cx)),
            Some(Overlay::Menu(at)) => Some(self.menu(*at, None, cx)),
            Some(Overlay::Link(link, at)) => Some(self.link_menu(*link, *at, None, cx)),
            Some(Overlay::Chart(at)) => Some(self.chart_menu(*at, None, cx)),
            None => None,
        };
        let shown = match &self.overlay {
            Some(Overlay::Menu(at)) => Some(Shown::Row(*at)),
            Some(Overlay::Link(link, at)) => Some(Shown::Link(*link, *at)),
            Some(Overlay::Chart(at)) => Some(Shown::Chart(*at)),
            _ => None,
        };
        self.menus.track(shown.as_ref(), cx);
        let leaving = self.menus.leaving(window).map(|(menu, fade)| match menu {
            Shown::Row(at) => self.menu(at, Some(fade), cx),
            Shown::Link(link, at) => self.link_menu(link, at, Some(fade), cx),
            Shown::Chart(at) => self.chart_menu(at, Some(fade), cx),
        });
        let confirm = self.preview.clone().map(|p| self.confirm_bar(&p, cx));
        let body = if loading {
            crate::views::message("Loading…", cx)
        } else if empty && self.chart.is_some() {
            crate::views::message("No issues on this chart yet. Add some with + above, or Add to chart… on any issue.", cx)
        } else if empty {
            crate::views::message("No issues with dates match. Set a start or target date to see one here.", cx)
        } else {
            div().flex_1().min_h_0().child(self.plan.clone()).into_any_element()
        };
        let tools = self.tools(cx);
        let header = match self.chart {
            Some(_) => {
                let header = self.chart_header(cx);
                div().flex().flex_row().items_center().pr(px(12.0)).child(div().flex_1().min_w_0().child(header)).child(tools)
            }
            None => div()
                .flex()
                .flex_row()
                .items_start()
                .pr(px(12.0))
                .child(div().flex_1().min_w_0().child(self.bar.clone()))
                // Level with the query bar, which sits 12px down and is 32px tall.
                .child(div().mt(px(12.0)).h(px(32.0)).flex().items_center().child(tools)),
        };
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.bg_secondary)
            .child(header)
            .when_some(note.filter(|_| self.chart.is_none()), |page, (text, color)| {
                page.child(div().px(px(14.0)).pt(px(4.0)).text_size(px(SMALL)).text_color(color).child(text))
            })
            .child(body)
            .children(confirm)
            .children(leaving)
            .children(overlay)
    }
}

/// The workspace's issues that `keep` accepts, as picker choices by title, keyed by id.
pub fn issue_choices(replica: &circular_client::Replica, keep: impl Fn(&IssueId) -> bool) -> Vec<Choice> {
    let mut items: Vec<Choice> = replica
        .issues
        .values()
        .filter(|i| keep(&i.id))
        .filter_map(|i| {
            let path = issue_path(replica, &i.id)?;
            Some(Choice::new(i.id.to_string(), i.spec.title.clone()).hint(format!("{}#{}", path.repo, path.number)))
        })
        .collect();
    items.sort_by(|a, b| a.label.cmp(&b.label));
    items
}

/// `issue` and every sub-issue under it, depth first, siblings by number: what adding a parent
/// to a chart adds (decision 3).
pub fn with_subtree(replica: &circular_client::Replica, issue: &IssueId) -> Vec<IssueId> {
    let mut children: std::collections::HashMap<&IssueId, Vec<(u64, &IssueId)>> = std::collections::HashMap::new();
    for (id, head) in &replica.issues {
        if let Some(p) = &head.spec.parent {
            children.entry(p).or_default().push((head.spec.number, id));
        }
    }
    let mut out = Vec::new();
    let mut stack = vec![issue];
    while let Some(at) = stack.pop() {
        if out.contains(at) {
            continue;
        }
        out.push(at.clone());
        let mut kids = children.get(at).cloned().unwrap_or_default();
        kids.sort();
        stack.extend(kids.into_iter().rev().map(|(_, id)| id));
    }
    out
}

/// Opens "Add to chart…" for `issues` (decision 3): each chart, with the issues' sub-issues or
/// without them, or a new chart holding them, which opens.
pub fn open_add_to_chart<T: 'static>(
    workspace: &Entity<WorkspaceState>,
    issues: Vec<IssueId>,
    at: Option<Point<Pixels>>,
    close: fn(&mut T, EntityId, &mut Window, &mut Context<T>),
    window: &mut Window,
    cx: &mut Context<T>,
) -> Option<menu::Overlay> {
    if issues.is_empty() {
        return None;
    }
    let charts = workspace.read(cx).charts();
    let mut items = vec![Choice::new("new", "New chart").section("Add to")];
    items.extend(charts.iter().map(|(id, c)| Choice::new(format!("with:{id}"), c.name.clone()).section("Add to")));
    items.extend(
        charts.iter().map(|(id, c)| Choice::new(format!("alone:{id}"), c.name.clone()).section("Without sub-issues")),
    );
    let workspace = workspace.clone();
    let on_pick = move |_: &mut T, pick: Pick, _: &mut Window, cx: &mut Context<T>| {
        let Pick::Chose(choice) = pick else {
            return;
        };
        let (how, id) = choice.split_once(':').unwrap_or((choice.as_ref(), ""));
        let all = || {
            let replica = &workspace.read(cx).replica;
            let mut all: Vec<IssueId> = Vec::new();
            for i in &issues {
                for s in with_subtree(replica, i) {
                    if !all.contains(&s) {
                        all.push(s);
                    }
                }
            }
            all
        };
        match how {
            "new" => {
                let rows = all();
                let task = workspace.update(cx, |w, cx| w.create_chart("Untitled chart".into(), rows, cx));
                let slug = Session::get(cx).workspace(&workspace.read(cx).id).map(|w| w.slug.clone());
                cx.spawn(async move |_, cx| {
                    if let (Some(id), Some(ws)) = (task.await, slug) {
                        cx.update(|cx| navigate(Route::Chart { ws, id }, cx));
                    }
                })
                .detach();
            }
            "with" | "alone" => {
                let Ok(id) = ChartId::parse(id) else {
                    return;
                };
                let rows = if how == "with" { all() } else { issues.clone() };
                let n = rows.len();
                workspace.update(cx, |w, cx| w.edit_chart(&id, ChartEdit::Append(rows), cx));
                let name = workspace.read(cx).chart(&id).map(|c| c.name).unwrap_or_default();
                let what = if n == 1 { "1 issue".to_owned() } else { format!("{n} issues") };
                Toasts::push(StateTone::Success, format!("Added {what} to {name}"), cx);
            }
            _ => {}
        }
    };
    let spec = menu::Spec { kind: Kind::One, placeholder: "Add to chart…", at };
    Some(menu::Overlay::Menu(menu::open(items, spec, on_pick, close, window, cx)))
}

impl TextFieldHost for TimelineView {
    fn text_field(&mut self) -> Option<&mut TextField> {
        self.name.as_mut()
    }

    fn text_field_changed(&mut self, cx: &mut Context<Self>) {
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::tests::{Issue_, issue, replica};

    #[test]
    fn a_parent_comes_with_its_whole_subtree_depth_first() {
        let r = replica(&[
            issue("p", Some("todo"), "a1"),
            Issue_ { parent: Some("p"), ..issue("b", Some("todo"), "a1") },
            Issue_ { parent: Some("p"), ..issue("a", Some("todo"), "a1") },
            Issue_ { parent: Some("a"), ..issue("a1", Some("todo"), "a1") },
            issue("other", Some("todo"), "a1"),
        ]);
        let ids: Vec<String> = with_subtree(&r, &IssueId::from("p".to_owned())).iter().map(|i| i.to_string()).collect();
        // The parent first, each sub-issue followed by its own, and nothing outside the tree.
        assert_eq!(ids.len(), 4);
        assert_eq!(ids[0], "p");
        let a = ids.iter().position(|i| i == "a").unwrap();
        assert_eq!(ids[a + 1], "a1");
        assert!(ids.contains(&"b".to_owned()) && !ids.contains(&"other".to_owned()));
    }
}
