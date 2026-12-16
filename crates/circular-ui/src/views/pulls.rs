//! The Pull requests view (plan 17 §3, D164; plan 20, D189, D190): the For me inbox of whose
//! turn it is, every open pull request with the query bar and quick filters, and what merged,
//! by day.
//!
//! Rows come from [`review::rows`], recomputed when the replica, the query, the tab or the
//! display change, and are drawn with `uniform_list`, as the issue list's.

use std::collections::BTreeSet;
use std::ops::Range;

use circular_types::pull::{PullHead, Reviewer};
use circular_types::query::Query;
use circular_types::{Object, PullId, Slug};
use gpui::{
    AnyElement, App, Context, Entity, EntityId, FocusHandle, Focusable, IntoElement, KeyDownEvent,
    Pixels, Point, Render, SharedString, Subscription, UniformListScrollHandle, Window, div, prelude::*, px,
    uniform_list,
};
use metor_gpui::{Avatar, CONTROL_HEIGHT, CONTROL_RADIUS, DialogButton, Icon, Theme, TooltipText, theme};

use crate::app::{History, navigate, navigate_with};
use crate::keys::{self, Action};
use crate::platform;
use crate::review::{self, Chip, PullDisplay, PullGrouping, PullOrder, PullProp, PullRow, ReviewerState};
use crate::route::{PullView, PullsTab, Route, SettingsTab};
use crate::settings::Settings;
use crate::views::common::{SMALL, TEXT};
use crate::views::issue::ago;
use crate::views::list::ROW_HEIGHT;
use crate::views::menu::{self, Choice, Kind, Pick};
use crate::views::pull::{checks_badge, state_badge_of};
use crate::views::query::{OpenDisplay, QueryBar, QueryEvent};
use crate::workspace::{Status, WorkspaceState};

/// The Pull requests page.
pub struct PullList {
    workspace: Entity<WorkspaceState>,
    slug: Slug,
    tab: PullsTab,
    bar: Entity<QueryBar>,
    rows: Vec<PullRow>,
    /// The longest shown key, in characters, so keys line up.
    key_chars: usize,
    focused: Option<PullId>,
    /// Whether the focus last moved by key, so the focused row is lit, as the list's.
    keyboard: bool,
    scroll: UniformListScrollHandle,
    overlay: Option<menu::Overlay>,
    _subscriptions: Vec<Subscription>,
}

impl PullList {
    pub fn new(
        workspace: Entity<WorkspaceState>,
        slug: Slug,
        tab: PullsTab,
        q: &str,
        home: FocusHandle,
        cx: &mut Context<Self>,
    ) -> Self {
        let weak = cx.weak_entity();
        let display: OpenDisplay = std::rc::Rc::new(move |at, window, cx| {
            let _ = weak.update(cx, |list, cx| list.open_display(at, window, cx));
        });
        let placeholder = "Filter: reviewer:@me author:@me checks:failing, or words of a title…";
        let bar = cx.new(|cx| QueryBar::pulls(workspace.clone(), q, placeholder, home.clone(), cx).with_display(display));
        let subscriptions = vec![
            cx.subscribe(&bar, |list, _, event: &QueryEvent, cx| match event {
                QueryEvent::Changed => list.relayout(cx),
                QueryEvent::Edited => list.follow_text(cx),
            }),
            cx.observe_global::<Settings>(|list, cx| list.relayout(cx)),
        ];
        let mut list = Self {
            workspace,
            slug,
            tab,
            bar,
            rows: Vec::new(),
            key_chars: 0,
            focused: None,
            keyboard: false,
            scroll: UniformListScrollHandle::new(),
            overlay: None,
            _subscriptions: subscriptions,
        };
        list.relayout(cx);
        list
    }

    pub fn slug(&self) -> &Slug {
        &self.slug
    }

    pub fn tab(&self) -> PullsTab {
        self.tab
    }

    /// Follows the route: another tab or query.
    pub fn set_route(&mut self, tab: PullsTab, q: &str, cx: &mut Context<Self>) {
        let changed = tab != self.tab;
        self.tab = tab;
        if self.bar.read(cx).text() != q {
            self.bar.update(cx, |bar, cx| bar.set_text(q, cx));
        } else if changed {
            self.relayout(cx);
        }
    }

    pub fn rows(&self) -> &[PullRow] {
        &self.rows
    }

    pub fn focused(&self) -> Option<&PullId> {
        self.focused.as_ref()
    }

    fn relayout(&mut self, cx: &mut Context<Self>) {
        let display = Settings::get(cx).pull_display.clone();
        let folded = Settings::get(cx).folded.get(&review::folded_key(self.tab)).cloned().unwrap_or_default();
        let bar = self.bar.read(cx);
        let text = Query::parse(bar.text()).map(|q| q.text).unwrap_or_default();
        let w = self.workspace.read(cx);
        self.rows = review::rows(&review::Inputs {
            replica: &w.replica,
            me: &w.me,
            today: platform::today(),
            tab: self.tab,
            filter: bar.query.as_ref(),
            text: &text,
            hits: bar.pull_hits.as_deref(),
            display: &display,
            folded: &folded,
        });
        self.key_chars = self
            .items()
            .filter_map(|(_, id)| w.replica.pulls.get(id))
            .map(|p| review::pull_key(&w.replica, &p.spec).chars().count())
            .max()
            .unwrap_or(0);
        let shown: BTreeSet<&PullId> = self.items().map(|(_, id)| id).collect();
        if self.focused.as_ref().is_some_and(|f| !shown.contains(f)) {
            self.focused = None;
        }
        cx.notify();
    }

    fn items(&self) -> impl Iterator<Item = (usize, &PullId)> {
        self.rows.iter().enumerate().filter_map(|(ix, r)| match r {
            PullRow::Item { pull, .. } => Some((ix, pull)),
            PullRow::Header { .. } => None,
        })
    }

    /// Moves the focus `delta` rows, and scrolls to it.
    pub fn step(&mut self, delta: isize, cx: &mut Context<Self>) {
        let items: Vec<(usize, PullId)> = self.items().map(|(ix, id)| (ix, id.clone())).collect();
        if items.is_empty() {
            return;
        }
        let at = self.focused.as_ref().and_then(|f| items.iter().position(|(_, id)| id == f));
        let to = match at {
            Some(at) => at.saturating_add_signed(delta).min(items.len() - 1),
            None => 0,
        };
        self.focused = Some(items[to].1.clone());
        self.keyboard = true;
        self.scroll.scroll_to_item(items[to].0, gpui::ScrollStrategy::Nearest);
        cx.notify();
    }

    /// Handles a key the root passed on. Returns whether it was the page's.
    pub fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        keys::action(keys::Scope::Pulls, &event.keystroke).is_some_and(|a| self.act(a, window, cx))
    }

    /// Does `action`. Returns whether the page could.
    pub fn act(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match action {
            Action::Next => self.step(1, cx),
            Action::Previous => self.step(-1, cx),
            Action::FocusQuery => self.bar.focus_handle(cx).focus(window, cx),
            Action::Peek => {
                let Some(f) = self.focused.clone() else {
                    return false;
                };
                crate::app::peek_pull(f, cx);
            }
            Action::Open => {
                let route = self.focused.as_ref().and_then(|f| {
                    review::pull_route(&self.slug, &self.workspace.read(cx).replica, f, PullView::Overview)
                });
                let Some(route) = route else {
                    return false;
                };
                navigate(route, cx);
            }
            Action::Tab(ix) => {
                let Some(tab) = PullsTab::ALL.get(usize::from(ix)).copied() else {
                    return false;
                };
                let q = self.bar.read(cx).text().to_owned();
                navigate_with(Route::Pulls { ws: self.slug.clone(), tab, q }, History::Replace, cx);
            }
            _ => return false,
        }
        true
    }

    fn fold(&mut self, key: String, cx: &mut Context<Self>) {
        let view = review::folded_key(self.tab);
        Settings::update(cx, |s| {
            let folded = s.folded.entry(view).or_default();
            if !folded.remove(&key) {
                folded.insert(key);
            }
        });
        self.relayout(cx);
    }

    fn click(&mut self, pull: PullId, cx: &mut Context<Self>) {
        self.keyboard = false;
        self.focused = Some(pull.clone());
        crate::app::peek_pull(pull, cx);
        cx.notify();
    }

    /// Opens the display options: grouping, ordering and the columns.
    pub fn open_display(&mut self, at: Option<Point<Pixels>>, window: &mut Window, cx: &mut Context<Self>) {
        let mut shown: Option<PullDisplay> = None;
        let live: menu::Live = Box::new(move |cx| {
            let display = Settings::get(cx).pull_display.clone();
            if shown.as_ref() == Some(&display) {
                return None;
            }
            let choices = display_items(&display);
            shown = Some(display);
            Some(choices)
        });
        let on_pick = |list: &mut Self, pick: Pick, _: &mut Window, cx: &mut Context<Self>| {
            let Pick::Toggled(id, _) = pick else {
                return;
            };
            Settings::update(cx, |s| s.pull_display.change(&id));
            list.relayout(cx);
        };
        let spec = menu::Spec { kind: Kind::Several, placeholder: "Display options…", at };
        let menu = menu::open_live(live, spec, on_pick, Self::close, window, cx);
        self.overlay = Some(menu::Overlay::Menu(menu));
        cx.notify();
    }

    fn close(&mut self, id: EntityId, _window: &mut Window, cx: &mut Context<Self>) {
        if Overlay::is(&self.overlay, id) {
            self.overlay = None;
            cx.notify();
        }
    }

    /// Puts the typed query in the route.
    fn follow_text(&mut self, cx: &mut Context<Self>) {
        let q = self.bar.read(cx).text().to_owned();
        navigate_with(Route::Pulls { ws: self.slug.clone(), tab: self.tab, q }, History::Replace, cx);
    }

    fn render_row(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        match self.rows.get(ix) {
            Some(PullRow::Header { key, label, count, folded, hint }) => {
                let key = key.clone();
                div()
                    .id(("pull-group", ix))
                    .w_full()
                    .h(px(ROW_HEIGHT))
                    .px(px(16.0))
                    .pb(px(6.0))
                    .flex()
                    .flex_row()
                    .items_end()
                    .gap(px(6.0))
                    .cursor_pointer()
                    .text_size(px(TEXT))
                    .text_color(theme.text_secondary)
                    .on_click(cx.listener(move |list, _, _, cx| list.fold(key.clone(), cx)))
                    .child(div().pb(px(2.0)).child(if *folded { Icon::ChevronRight } else { Icon::ChevronDown }.svg(10.0, theme.text_tertiary)))
                    .child(label.clone())
                    .child(div().text_color(theme.text_tertiary).child(count.to_string()))
                    .child(div().flex_1())
                    .children(hint.map(|h| div().text_size(px(SMALL)).text_color(theme.text_tertiary).child(h)))
                    .into_any_element()
            }
            Some(PullRow::Item { pull, why }) => self.render_item(ix, pull, why.as_deref(), cx),
            None => div().h(px(ROW_HEIGHT)).into_any_element(),
        }
    }

    fn render_item(&self, ix: usize, id: &PullId, why: Option<&str>, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        let display = &Settings::get(cx).pull_display;
        let w = self.workspace.read(cx);
        let Some(pull) = w.replica.pulls.get(id) else {
            return div().h(px(ROW_HEIGHT)).into_any_element();
        };
        let lit = self.keyboard && self.focused.as_ref() == Some(id);
        let cells = row_cells(&w.replica, pull, why, display, self.key_chars, cx);
        let tint = theme.border_primary;
        let id = id.clone();
        div()
            .id(("pull-row", ix))
            .w_full()
            .h(px(ROW_HEIGHT))
            .px(px(16.0))
            .py(px(2.0))
            .cursor_pointer()
            .on_click(cx.listener(move |list, _, _, cx| list.click(id.clone(), cx)))
            .child(
                // The id keeps the card's hover state, so moving onto it redraws at once.
                div()
                    .id(("pull-card", ix))
                    .size_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .px(px(10.0))
                    .rounded(px(CONTROL_RADIUS))
                    .border_1()
                    .bg(if lit { theme.selection_bg } else { theme.bg_secondary })
                    .border_color(if lit { theme.control_active } else { tint })
                    .hover(|s| s.border_color(theme.text_tertiary))
                    .children(cells),
            )
            .into_any_element()
    }

    fn render_empty(&self, cx: &App) -> AnyElement {
        let w = self.workspace.read(cx);
        let filtered = !self.bar.read(cx).text().trim().is_empty();
        let text = match self.tab {
            _ if filtered => "No pull requests match.".to_owned(),
            PullsTab::ForMe => "Nothing is waiting on you.".to_owned(),
            PullsTab::Merged => "Nothing merged lately.".to_owned(),
            PullsTab::Open => {
                let repos: Vec<String> = w
                    .reviews()
                    .map(|r| r.repos.iter().filter_map(|id| w.replica.repos.get(id)).map(|r| r.spec.name.clone()).collect())
                    .unwrap_or_default();
                match repos.as_slice() {
                    [] => "No open pull requests.".to_owned(),
                    repos => format!("No open pull requests in {}.", repos.join(", ")),
                }
            }
        };
        crate::views::message(text, cx)
    }
}

/// The cells of a pull request's row, by the display's columns (plan 17 §3.1).
fn row_cells(
    replica: &circular_client::Replica,
    pull: &Object<PullHead>,
    why: Option<&str>,
    display: &PullDisplay,
    key_chars: usize,
    cx: &App,
) -> Vec<AnyElement> {
    let theme = theme(cx);
    let p = &pull.spec;
    let shows = |c: PullProp| display.shows(c);
    let muted = |text: String| div().flex_none().text_size(px(SMALL)).text_color(theme.text_tertiary).child(text);
    let mut cells: Vec<AnyElement> = Vec::new();
    if shows(PullProp::State) {
        cells.push(state_badge_of(p, 14.0, &theme).into_any_element());
    }
    if shows(PullProp::Key) {
        cells.push(
            div()
                .flex_none()
                .w(px(key_chars as f32 * TEXT * 0.6 + 2.0))
                .text_color(theme.text_tertiary)
                .child(review::pull_key(replica, p))
                .into_any_element(),
        );
    }
    // The title, then why For me shows it (D190), which the title's ellipsis gives way to.
    let title = div()
        .min_w_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis()
        .text_color(if p.draft { theme.text_secondary } else { theme.text_primary })
        .child(p.title.clone());
    cells.push(
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(title)
            .children(why.map(|w| muted(w.to_owned()).whitespace_nowrap()))
            .into_any_element(),
    );
    if shows(PullProp::Stack)
        && let Some(s) = &p.stack
    {
        cells.push(muted(format!("{}/{}", s.position, s.size)).into_any_element());
    }
    if shows(PullProp::Author) {
        let (login, url) = p
            .author
            .as_ref()
            .and_then(|a| replica.users.get(a))
            .map_or_else(|| ("ghost".to_owned(), String::new()), |u| (u.spec.login.clone(), u.spec.avatar_url.clone()));
        cells.push(
            div()
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .child(Avatar::new(login.clone()).url(url).size(16.0))
                .child(div().text_size(px(SMALL)).text_color(theme.text_secondary).child(login))
                .into_any_element(),
        );
    }
    if shows(PullProp::Size) {
        let (bucket, filled) = review::size_bucket(p.additions + p.deletions);
        let bar = (0..5).map(|n| {
            div().w(px(3.0)).h(px(8.0)).rounded(px(1.0)).bg(if n < filled {
                theme.text_secondary
            } else {
                Theme::dim(theme.text_tertiary, 0.35)
            })
        });
        let tip = SharedString::from(format!("{bucket}: {} files", p.changed_files));
        cells.push(
            div()
                .id(SharedString::from(format!("size-{}", pull.id)))
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .text_size(px(SMALL))
                .tooltip(move |_, cx| TooltipText::build(tip.clone(), cx))
                .child(div().text_color(theme.state_color(metor_gpui::StateTone::Success)).child(format!("+{}", p.additions)))
                .child(div().text_color(theme.state_color(metor_gpui::StateTone::Failure)).child(format!("−{}", p.deletions)))
                .child(div().flex().flex_row().items_center().gap(px(1.0)).children(bar))
                .into_any_element(),
        );
    }
    if shows(PullProp::Checks)
        && let Some(c) = p.checks
    {
        let count = if c.failing > 0 { format!("{}/{}", c.failing, c.total) } else { c.total.to_string() };
        cells.push(
            div()
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .children(checks_badge(Some(c), 14.0, &theme))
                .child(div().text_size(px(SMALL)).text_color(theme.text_tertiary).child(count))
                .into_any_element(),
        );
    }
    if shows(PullProp::Reviews) {
        let marks = review::reviewers(p).into_iter().take(4).filter_map(|(who, state)| {
            let Reviewer::User(u) = who else {
                return None;
            };
            let user = replica.users.get(&u)?;
            Some(reviewer_mark(&user.spec.login, &user.spec.avatar_url, state, &theme))
        });
        cells.push(div().flex_none().flex().flex_row().gap(px(3.0)).children(marks).into_any_element());
    }
    if shows(PullProp::Threads) && p.threads.unresolved > 0 {
        cells.push(
            div()
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(3.0))
                .child(Icon::Comment.svg(11.0, theme.text_tertiary))
                .child(muted(p.threads.unresolved.to_string()))
                .into_any_element(),
        );
    }
    // Known once the pull request has been opened, which reads the caller's marks.
    if shows(PullProp::Viewed)
        && let Some(progress) = crate::review::thread::Progress::of(replica.viewer_of(&pull.id).map(|v| &v.spec), p.changed_files as usize)
        && progress.viewed + progress.changed > 0
    {
        let amber = theme.state_color(metor_gpui::StateTone::Queued);
        let tip = SharedString::from(match progress.changed {
            0 => format!("{} viewed", progress.label()),
            n => format!("{} viewed; {n} changed since", progress.label()),
        });
        cells.push(
            div()
                .id(SharedString::from(format!("viewed-{}", pull.id)))
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(3.0))
                .tooltip(move |_, cx| metor_gpui::TooltipText::build(tip.clone(), cx))
                .child(crate::views::common::progress_pill(progress.viewed, progress.total, cx))
                .when(progress.changed > 0, |d| d.child(div().text_size(px(SMALL)).text_color(amber).child(progress.changed.to_string())))
                .into_any_element(),
        );
    }
    if shows(PullProp::Merge) {
        let text = if let Some(q) = &p.queue {
            Some(format!("Queued #{}", q.position))
        } else if p.auto_merge.is_some() {
            Some("Auto-merge".to_owned())
        } else if p.is_open() && !p.draft && p.merge_state == Some(circular_types::pull::MergeState::Clean) {
            Some("Ready".to_owned())
        } else {
            None
        };
        if let Some(text) = text {
            cells.push(muted(text).into_any_element());
        }
    }
    if shows(PullProp::Updated) {
        let at = p.merged_at.unwrap_or(p.github_updated_at);
        cells.push(muted(ago(at, platform::now())).into_any_element());
    }
    cells
}

/// A reviewer as a small avatar with a corner mark in their state's color (plan 17 §3.1).
fn reviewer_mark(login: &str, url: &str, state: ReviewerState, theme: &Theme) -> AnyElement {
    let tip = SharedString::from(format!("{login}: {}", state.label()));
    div()
        .id(SharedString::from(format!("reviewer-{login}")))
        .relative()
        .flex_none()
        .size(px(18.0))
        .tooltip(move |_, cx| TooltipText::build(tip.clone(), cx))
        .child(Avatar::new(login.to_owned()).url(url.to_owned()).size(16.0))
        .child(
            div()
                .absolute()
                .right(px(-1.0))
                .bottom(px(-1.0))
                .size(px(7.0))
                .rounded(px(2.0))
                .border_1()
                .border_color(theme.bg_primary)
                .bg(theme.state_color(state.tone())),
        )
        .into_any_element()
}

fn display_items(d: &PullDisplay) -> Vec<Choice> {
    let mut items: Vec<Choice> = PullGrouping::ALL
        .iter()
        .map(|g| Choice::new(format!("group:{g:?}"), g.label()).section("Grouping").checked(d.grouping == *g))
        .collect();
    items.extend(
        PullOrder::ALL
            .iter()
            .map(|o| Choice::new(format!("order:{o:?}"), o.label()).section("Ordering").checked(d.order == *o)),
    );
    items.extend(
        PullProp::ALL
            .iter()
            .map(|p| Choice::new(format!("prop:{p:?}"), p.label()).section("Properties").checked(d.shows(*p))),
    );
    items
}

use crate::views::menu::Overlay;

/// The Pull requests page's quick filters (plan 17 §3.2): chips that add their query to the
/// route's and show `✕` while set.
pub fn chips(ws: &Slug, tab: PullsTab, q: &str, cx: &App) -> AnyElement {
    let theme = theme(cx);
    let chips = Chip::ALL.into_iter().map(|chip| {
        let on = chip.active(q);
        let to = Route::Pulls { ws: ws.clone(), tab, q: chip.toggle(q) };
        div()
            .id(SharedString::from(format!("chip-{}", chip.label())))
            .flex_none()
            .h(px(CONTROL_HEIGHT - 4.0))
            .px(px(8.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .rounded(px(CONTROL_RADIUS))
            .border_1()
            .border_color(if on { theme.control_active } else { theme.border_primary })
            .when(on, |c| c.bg(theme.selection_bg))
            .text_size(px(TEXT))
            .text_color(if on { theme.text_primary } else { theme.text_secondary })
            .cursor_pointer()
            .hover(|s| s.bg(theme.selection_bg))
            .tooltip(move |_, cx| TooltipText::build(chip.query().into(), cx))
            .on_click(move |_, _, cx| navigate_with(to.clone(), History::Replace, cx))
            .child(chip.label())
            .when(on, |c| c.child(Icon::Close.svg(9.0, theme.text_tertiary)))
    });
    div().flex().flex_row().items_center().gap(px(4.0)).children(chips).into_any_element()
}

impl Focusable for PullList {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.bar.focus_handle(cx)
    }
}

impl Render for PullList {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let w = self.workspace.read(cx);
        let loading = w.status == Status::Loading;
        let off = !loading && w.reviews().is_none();
        let note = self.bar.read(cx).note(cx);
        let count = self.rows.len();
        let body = if loading {
            crate::views::message("Loading…", cx)
        } else if off {
            let ws = self.slug.clone();
            div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(12.0))
                .text_color(theme.text_secondary)
                .child("Pull request review is off for this workspace. A workspace admin can turn it on in Settings.")
                .child(DialogButton::new("review-settings", "Open settings", None).on_click(move |_, _, cx| {
                    navigate(Route::WorkspaceSettings { ws: ws.clone(), tab: SettingsTab::General }, cx)
                }))
                .into_any_element()
        } else if count == 0 {
            self.render_empty(cx)
        } else {
            uniform_list(
                "pull-rows",
                count,
                cx.processor(|list: &mut Self, range: Range<usize>, _window, cx| {
                    range.map(|ix| list.render_row(ix, cx)).collect::<Vec<_>>()
                }),
            )
            .track_scroll(&self.scroll)
            .size_full()
            .into_any_element()
        };
        let overlay = self.overlay.as_ref().map(|o| o.render(window, cx));
        let banner = crate::views::pull::token_banner(&self.workspace, cx);
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.bg_secondary)
            .child(self.bar.clone())
            .children(banner)
            .when_some(note, |page, (text, color)| {
                page.child(div().px(px(14.0)).pt(px(4.0)).text_size(px(SMALL)).text_color(color).child(text))
            })
            .child(div().mt(px(8.0)).flex_1().min_h_0().child(body))
            .children(overlay)
    }
}
