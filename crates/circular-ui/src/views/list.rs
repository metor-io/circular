//! The issue list (plan 07 §5): a query field over grouped rows, with selection and the
//! property pickers that edit what is selected.
//!
//! Rows come from [`layout`], recomputed when the replica, the overlay, the query or the
//! display options change. They are drawn with `uniform_list`, so a large Project scrolls
//! without laying out every row.

use std::collections::{BTreeSet, HashMap};
use std::ops::Range;
use std::time::Duration;

use circular_types::query::{Query, QueryError, Resolved};
use circular_types::{
    IssueId, IssueState, Slug,
};
use gpui::{
    Anchor, AnyElement, App, ClipboardItem, Context, Entity, EntityId, EventEmitter, FocusHandle, Focusable,
    IntoElement, KeyDownEvent, Modifiers, MouseButton, MouseDownEvent, Pixels, Point, Render,
    Subscription, Task, UniformListScrollHandle, Window, div,
    prelude::*, px, uniform_list,
};
use metor_gpui::menu::{floating, menu_card, menu_item, menu_separator};
use metor_gpui::{
    Avatar, CONTROL_RADIUS, Icon, Table,
    StateTone, TextField, TextFieldHost, Theme, theme,
};

use crate::views::common::{SMALL, TEXT};
use crate::app::{History, navigate, navigate_with};
use crate::layout::{
    Display, GroupValue, Grouping, Inputs, ListStyle, Order, Prop, Row, Scope, layout, ordered_statuses,
};
use crate::keys::{self, Action};
use crate::platform;
use crate::route::{IssuePath, Route};
use crate::settings::Settings;
use crate::views::fields::{Field, open_for_issues};
use crate::views::menu::{self, Choice, Kind, Pick};
use crate::views::table::IssueRows;
use crate::views::common::{
    elbow, progress_pill,
    label_pill, option_color, priority_icon, short_date, status_icon,
};
use crate::workspace::{Status, WorkspaceState};

/// Every row's height (§5.1).
pub const ROW_HEIGHT: f32 = 36.0;
/// How far a nested card sits right of its parent in the card style.
const NEST_INDENT: f32 = 24.0;

/// How long typing pauses before text goes to the server's search (§5.4).
const SEARCH_AFTER: Duration = Duration::from_millis(250);

/// What a row menu item does.
type MenuAction = Box<dyn Fn(&mut IssueList, &mut Window, &mut Context<IssueList>)>;

/// What floats over the list.
enum Overlay {
    /// A property picker or the display options.
    Picker(menu::Overlay),
    /// The right-click menu, at a point in the window.
    Menu(Point<Pixels>),
}

/// The list page.
pub struct IssueList {
    pub workspace: Entity<WorkspaceState>,
    slug: Slug,
    scope: Scope,
    /// Where keys go back to when an overlay closes: the root's focus.
    home: FocusHandle,
    field: TextField,
    field_focus: FocusHandle,
    /// The last query that resolved, kept while the field's text has an error (§5.4).
    query: Option<Resolved>,
    error: Option<QueryError>,
    results: Option<Vec<IssueId>>,
    snippets: HashMap<IssueId, String>,
    /// Whether the server's search could use meaning, not just words.
    semantic: bool,
    search: Option<Task<()>>,
    rows: Vec<Row>,
    /// The longest shown key, in characters: the card style's key column fits it.
    key_chars: usize,
    focused: Option<IssueId>,
    marked: BTreeSet<IssueId>,
    /// Where a Shift range starts.
    anchor: Option<IssueId>,
    scroll: UniformListScrollHandle,
    /// The rows as metor-ci's table, for the Table style.
    table: Entity<Table<IssueRows>>,
    /// Whether the focus last moved by key, so the focused row is lit (see [`Self::lit`]).
    keyboard: bool,
    overlay: Option<Overlay>,
    _subscriptions: Vec<Subscription>,
}

/// What the list asks of its host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ListEvent {
    /// Show `issue` in the peek.
    Peek(IssueId),
}

impl EventEmitter<ListEvent> for IssueList {}

impl IssueList {
    pub fn new(
        workspace: Entity<WorkspaceState>,
        slug: Slug,
        scope: Scope,
        q: &str,
        home: FocusHandle,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut field = TextField::new("Filter: status:todo assignee:@me label:bug, or search…", cx);
        crate::views::common::fill(&mut field, q);
        let weak = cx.weak_entity();
        let subscriptions = vec![cx.observe(&workspace, |list, _, cx| {
            list.resolve(cx);
            list.relayout(cx);
        })];
        let mut list = Self {
            workspace,
            slug,
            scope,
            home,
            field,
            field_focus: cx.focus_handle(),
            query: None,
            error: None,
            results: None,
            snippets: HashMap::new(),
            semantic: true,
            search: None,
            rows: Vec::new(),
            key_chars: 0,
            focused: None,
            marked: BTreeSet::new(),
            anchor: None,
            scroll: UniformListScrollHandle::new(),
            table: cx.new(|_| Table::new(IssueRows::new(weak))),
            keyboard: false,
            overlay: None,
            _subscriptions: subscriptions,
        };
        list.requery(cx);
        list
    }

    /// Follows the route: another view or query of the same workspace.
    pub fn set_route(&mut self, scope: Scope, q: &str, cx: &mut Context<Self>) {
        let changed_scope = scope != self.scope;
        self.scope = scope;
        if self.field.text != q {
            self.field.set_text(q);
            self.requery(cx);
        } else if changed_scope {
            self.relayout(cx);
        }
    }

    pub fn slug(&self) -> &Slug {
        &self.slug
    }

    /// The display options' key: one per view.
    fn view_key(&self) -> String {
        self.scope.key()
    }

    fn display(&self, cx: &App) -> Display {
        Settings::get(cx)
            .displays
            .get(&self.view_key())
            .cloned()
            .unwrap_or_default()
    }

    fn folded(&self, cx: &App) -> BTreeSet<String> {
        Settings::get(cx)
            .folded
            .get(&self.view_key())
            .cloned()
            .unwrap_or_default()
    }

    /// Re-reads the field: parses, resolves, and searches when there is text.
    fn requery(&mut self, cx: &mut Context<Self>) {
        let text = self.field.text.clone();
        self.field.marks.clear();
        match Query::parse(&text) {
            Ok(q) => {
                self.error = None;
                if q.has_text() {
                    self.schedule_search(text, cx);
                } else {
                    self.search = None;
                    self.results = None;
                    self.snippets.clear();
                }
            }
            Err(e) => self.error = Some(e),
        }
        self.resolve(cx);
        self.relayout(cx);
    }

    /// Resolves the field's query against the replica, as it is now.
    fn resolve(&mut self, cx: &mut Context<Self>) {
        let Ok(q) = Query::parse(&self.field.text) else {
            self.mark_error();
            return;
        };
        let w = self.workspace.read(cx);
        let Some(ctx) = w.replica.context(Some(&w.me), platform::today()) else {
            return;
        };
        match q.resolve(&ctx) {
            Ok(r) => {
                self.query = Some(r);
                if self.error.is_some() {
                    self.error = None;
                }
            }
            Err(e) => self.error = Some(e),
        }
        self.mark_error();
    }

    fn mark_error(&mut self) {
        self.field.marks.clear();
        if let Some(e) = &self.error {
            let end = e.range.end.min(self.field.text.len());
            let start = e.range.start.min(end);
            self.field
                .marks
                .push((start..end, gpui::rgb(0xf85149).into()));
        }
    }

    fn schedule_search(&mut self, text: String, cx: &mut Context<Self>) {
        let (client, ws) = {
            let w = self.workspace.read(cx);
            (w.client.clone(), w.id.clone())
        };
        self.search = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SEARCH_AFTER).await;
            let found = client.search(&ws, &text, Some(200), None).await;
            let _ = this.update(cx, |list, cx| {
                // A stale answer for text the field no longer holds is dropped.
                if list.field.text != text {
                    return;
                }
                match found {
                    Ok(found) => {
                        list.semantic = found.semantic;
                        list.snippets = found
                            .hits
                            .iter()
                            .filter_map(|h| Some((h.issue.clone(), h.snippet.as_ref()?.text.clone())))
                            .collect();
                        list.results = Some(found.hits.into_iter().map(|h| h.issue).collect());
                    }
                    Err(e) => {
                        metor_gpui::Toasts::push(StateTone::Failure, format!("Search failed: {e}"), cx);
                    }
                }
                list.relayout(cx);
            });
        }));
    }

    fn relayout(&mut self, cx: &mut Context<Self>) {
        let display = self.display(cx);
        let folded = self.folded(cx);
        let w = self.workspace.read(cx);
        self.rows = layout(&Inputs {
            replica: &w.replica,
            pending: &w.pending,
            me: &w.me,
            scope: self.scope,
            query: self.query.as_ref(),
            results: self.results.as_deref(),
            display: &display,
            folded: &folded,
        });
        let w = self.workspace.read(cx);
        let key_chars = self
            .items()
            .filter_map(|(_, id)| {
                let v = w.pending.view(&w.replica, id)?;
                let repo = w.replica.repos.get(&v.issue.repo).map_or(1, |r| r.spec.name.chars().count());
                Some(repo + 1 + v.issue.number.to_string().len())
            })
            .max()
            .unwrap_or(0);
        self.key_chars = key_chars;
        let shown: BTreeSet<IssueId> = self.items().map(|(_, id)| id.clone()).collect();
        if self.focused.as_ref().is_none_or(|f| !shown.contains(f)) {
            let first = self.items().next().map(|(_, id)| id.clone());
            self.focused = first;
        }
        self.marked.retain(|m| shown.contains(m));
        cx.notify();
    }

    /// The item rows: their index and issue.
    fn items(&self) -> impl Iterator<Item = (usize, &IssueId)> {
        self.rows.iter().enumerate().filter_map(|(ix, r)| match r {
            Row::Item { issue, .. } => Some((ix, issue)),
            Row::Header { .. } => None,
        })
    }

    /// The issues an action applies to: the marked ones, else the focused one.
    pub fn targets(&self) -> Vec<IssueId> {
        if self.marked.is_empty() {
            self.focused.iter().cloned().collect()
        } else {
            self.marked.iter().cloned().collect()
        }
    }

    pub fn focused(&self) -> Option<&IssueId> {
        self.focused.as_ref()
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    pub fn marked(&self) -> &BTreeSet<IssueId> {
        &self.marked
    }

    /// Moves the focus `delta` items, and scrolls to it.
    pub fn step(&mut self, delta: isize, cx: &mut Context<Self>) {
        let items: Vec<(usize, IssueId)> = self.items().map(|(ix, id)| (ix, id.clone())).collect();
        if items.is_empty() {
            return;
        }
        let at = self
            .focused
            .as_ref()
            .and_then(|f| items.iter().position(|(_, id)| id == f))
            .unwrap_or(0);
        let to = at.saturating_add_signed(delta).min(items.len() - 1);
        self.focused = Some(items[to].1.clone());
        self.keyboard = true;
        match self.style(cx) {
            ListStyle::Table => self.table.update(cx, |t, _| t.scroll_to_row(items[to].0)),
            ListStyle::Cards => self.scroll.scroll_to_item(items[to].0, gpui::ScrollStrategy::Nearest),
        }
        cx.notify();
    }

    fn toggle_mark(&mut self, issue: IssueId, cx: &mut Context<Self>) {
        if !self.marked.remove(&issue) {
            self.marked.insert(issue.clone());
        }
        self.anchor = Some(issue);
        cx.notify();
    }

    /// Marks every item between the anchor and `issue`.
    fn mark_range(&mut self, issue: IssueId, cx: &mut Context<Self>) {
        let items: Vec<IssueId> = self.items().map(|(_, id)| id.clone()).collect();
        let anchor = self.anchor.clone().or_else(|| self.focused.clone());
        let a = anchor.and_then(|a| items.iter().position(|i| *i == a));
        let b = items.iter().position(|i| *i == issue);
        if let (Some(a), Some(b)) = (a, b) {
            let (lo, hi) = (a.min(b), a.max(b));
            self.marked.extend(items[lo..=hi].iter().cloned());
        } else {
            self.marked.insert(issue.clone());
        }
        self.focused = Some(issue);
        cx.notify();
    }

    fn fold(&mut self, key: String, cx: &mut Context<Self>) {
        let view = self.view_key();
        Settings::update(cx, |s| {
            let folded = s.folded.entry(view).or_default();
            if !folded.remove(&key) {
                folded.insert(key);
            }
        });
        self.relayout(cx);
    }

    fn click(&mut self, issue: IssueId, mods: Modifiers, cx: &mut Context<Self>) {
        // A draft isn't on GitHub yet: there is nothing to open, mark or edit.
        if self.workspace.read(cx).pending.is_draft(&issue) {
            return;
        }
        self.keyboard = false;
        if mods.shift {
            self.mark_range(issue, cx);
        } else if metor_gpui::primary_modifier(&mods) {
            self.toggle_mark(issue, cx);
        } else {
            self.focused = Some(issue.clone());
            self.anchor = Some(issue.clone());
            cx.emit(ListEvent::Peek(issue));
            cx.notify();
        }
    }

    /// Handles a key the root passed on. Returns whether it was the list's.
    pub fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        keys::action(keys::Scope::List, &event.keystroke).is_some_and(|a| self.act(a, window, cx))
    }

    /// Does `action`, from a key or the palette. Returns whether the list could.
    pub fn act(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match action {
            Action::Next => self.step(1, cx),
            Action::Previous => self.step(-1, cx),
            Action::Mark => {
                let Some(f) = self.focused.clone() else {
                    return false;
                };
                self.toggle_mark(f, cx);
            }
            Action::MarkRange => {
                let Some(f) = self.focused.clone() else {
                    return false;
                };
                self.mark_range(f, cx);
            }
            Action::MarkAll => {
                self.marked = self.items().map(|(_, id)| id.clone()).collect();
                cx.notify();
            }
            Action::ClearMarks => {
                if self.marked.is_empty() {
                    return false;
                }
                self.marked.clear();
                cx.notify();
            }
            Action::FocusQuery => self.field_focus.focus(window, cx),
            Action::Edit(field) => self.open(field, None, window, cx),
            Action::Peek => {
                let Some(f) = self.focused.clone().filter(|f| !self.workspace.read(cx).pending.is_draft(f)) else {
                    return false;
                };
                cx.emit(ListEvent::Peek(f));
            }
            Action::Open => {
                let Some(route) = self.focused.as_ref().and_then(|f| self.route_of(f, cx)) else {
                    return false;
                };
                navigate(route, cx);
            }
            _ => return false,
        }
        true
    }

    /// The issue page's route for `issue`.
    pub fn route_of(&self, issue: &IssueId, cx: &App) -> Option<Route> {
        issue_route(&self.slug, &self.workspace.read(cx).replica, issue)
    }

    /// Opens the picker for `field` over the targets: at `at` when a click opened it, otherwise
    /// centered.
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

    /// Closes the right-click menu and gives the keys back.
    fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.overlay = None;
        self.home.focus(window, cx);
        cx.notify();
    }

    /// Opens the display options (§5.3).
    pub fn open_display(&mut self, at: Option<Point<Pixels>>, window: &mut Window, cx: &mut Context<Self>) {
        // A pick can change others (one grouping at a time), so the choices follow the display.
        let list = cx.weak_entity();
        let mut shown: Option<Display> = None;
        let live: menu::Live = Box::new(move |cx| {
            let display = list.upgrade()?.read(cx).display(cx);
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
            let view = list.view_key();
            Settings::update(cx, |s| change_display(s.displays.entry(view).or_default(), &id));
            list.relayout(cx);
        };
        let menu = menu::open_live(live, menu::Spec { kind: Kind::Several, placeholder: "Display options…", at }, on_pick, Self::close, window, cx);
        self.overlay = Some(Overlay::Picker(menu::Overlay::Menu(menu)));
        cx.notify();
    }

    fn open_menu(&mut self, issue: IssueId, at: Point<Pixels>, cx: &mut Context<Self>) {
        if !self.marked.contains(&issue) {
            self.marked.clear();
        }
        self.focused = Some(issue);
        self.overlay = Some(Overlay::Menu(at));
        cx.notify();
    }

    fn menu(&self, at: Point<Pixels>, cx: &mut Context<Self>) -> AnyElement {
        let Some(issue) = self.focused.clone() else {
            return div().into_any_element();
        };
        let w = self.workspace.read(cx);
        let path = issue_path(&w.replica, &issue);
        let github = path
            .as_ref()
            .map(|p| format!("https://github.com/{}/{}/issues/{}", p.owner, p.repo, p.number));
        let link = self
            .route_of(&issue, cx)
            .map(|r| format!("{}{r}", platform::origin()));
        let key = path.as_ref().map(|p| format!("{}#{}", p.repo, p.number));
        let item = |ix: usize, label: &'static str, cx: &mut Context<Self>, f: MenuAction| {
            menu_item(ix, label, false, cx).on_click(cx.listener(move |list, _, window, cx| {
                f(list, window, cx);
            }))
        };
        let field = |f: Field| -> MenuAction {
            Box::new(move |list, window, cx| list.open(f, Some(at), window, cx))
        };
        let card = menu_card(cx)
            .id("row-menu")
            .occlude()
            .on_mouse_down_out(cx.listener(|list, _, window, cx| list.close_menu(window, cx)))
            .child(item(0, "Status…", cx, field(Field::Status)))
            .child(item(1, "Priority…", cx, field(Field::Priority)))
            .child(item(2, "Assignees…", cx, field(Field::Assignees)))
            .child(item(3, "Labels…", cx, field(Field::Labels)))
            .child(item(4, "Estimate…", cx, field(Field::Estimate)))
            .child(item(5, "Cycle…", cx, field(Field::Cycle)))
            .child(item(6, "Target date…", cx, field(Field::Target)))
            .child(menu_separator(cx))
            .child(item(
                7,
                "Open on GitHub",
                cx,
                Box::new(move |list, window, cx| {
                    if let Some(url) = &github {
                        platform::open_tab(url);
                    }
                    list.close_menu(window, cx);
                }),
            ))
            .child(item(
                8,
                "Copy link",
                cx,
                Box::new(move |list, window, cx| {
                    if let Some(link) = &link {
                        cx.write_to_clipboard(ClipboardItem::new_string(link.clone()));
                    }
                    list.close_menu(window, cx);
                }),
            ))
            .child(item(
                9,
                "Copy ID",
                cx,
                Box::new(move |list, window, cx| {
                    if let Some(key) = &key {
                        cx.write_to_clipboard(ClipboardItem::new_string(key.clone()));
                    }
                    list.close_menu(window, cx);
                }),
            ));
        floating("row-menu", Some(at), Anchor::TopLeft, card, cx)
    }

    /// The columns a row shows, in order, by the display options. The title always shows; the
    /// mark column only while some rows are marked.
    pub fn columns(&self, cx: &App) -> Vec<Col> {
        let display = self.display(cx);
        let shows = |p: Prop| display.shows(p);
        let mut cols = Vec::new();
        if !self.marked.is_empty() {
            cols.push(Col::Mark);
        }
        for (prop, col) in [
            (Prop::Priority, Col::Priority),
            (Prop::Key, Col::Key),
            (Prop::Status, Col::Status),
        ] {
            if shows(prop) {
                cols.push(col);
            }
        }
        cols.push(Col::Title);
        for (prop, col) in [
            (Prop::Labels, Col::Labels),
            (Prop::Cycle, Col::Cycle),
            (Prop::Target, Col::Target),
            (Prop::Estimate, Col::Estimate),
            (Prop::Assignees, Col::Assignees),
        ] {
            if shows(prop) {
                cols.push(col);
            }
        }
        cols
    }

    /// Whether row `ix` is lit as the focus: only when the keys put it there, so a row clicked
    /// to open its peek isn't left lit once the peek closes.
    pub fn lit(&self, id: &IssueId) -> bool {
        self.keyboard && self.focused.as_ref() == Some(id)
    }

    pub fn style(&self, cx: &App) -> ListStyle {
        self.display(cx).style
    }

    /// A group header's content: its fold chevron, icon, name and count.
    pub fn group_header(&self, ix: usize, cx: &App) -> Option<gpui::Div> {
        let theme = theme(cx);
        let Row::Header {
            label,
            count,
            folded,
            value,
            ..
        } = self.rows.get(ix)?
        else {
            return None;
        };
        let w = self.workspace.read(cx);
        let icon = match value {
            GroupValue::Status(n) => {
                let statuses = ordered_statuses(&w.replica);
                let found = n.and_then(|n| statuses.get(n)).and_then(|(id, c, _)| {
                    let ws = w.replica.workspace.as_ref()?;
                    let s = ws.spec.statuses.iter().find(|s| s.id.as_ref() == id)?;
                    Some((*c, option_color(&s.color)))
                });
                let (category, color) = found.map_or((None, theme.text_tertiary), |(c, col)| (Some(c), col));
                Some(status_icon(category, color, 14.0).into_any_element())
            }
            GroupValue::Priority(p) => Some(priority_icon(*p, &theme).into_any_element()),
            _ => None,
        };
        Some(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .text_size(px(TEXT))
                .text_color(theme.text_secondary)
                .child(
                    if *folded { Icon::ChevronRight } else { Icon::ChevronDown }
                        .svg(10.0, theme.text_tertiary),
                )
                .children(icon)
                .child(label.clone())
                .child(div().text_color(theme.text_tertiary).child(count.to_string())),
        )
    }

    /// Folds the group at row `ix`.
    pub fn fold_at(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(Row::Header { key, .. }) = self.rows.get(ix) {
            let key = key.clone();
            self.fold(key, cx);
        }
    }

    /// Clicks the issue at row `ix`, as a row click does.
    pub fn click_at(&mut self, ix: usize, mods: Modifiers, cx: &mut Context<Self>) {
        if let Some(Row::Item { issue, .. }) = self.rows.get(ix) {
            let issue = issue.clone();
            self.click(issue, mods, cx);
        }
    }

    /// Opens the row menu for the issue at row `ix`.
    pub fn menu_at(&mut self, ix: usize, at: Point<Pixels>, cx: &mut Context<Self>) {
        if let Some(Row::Item { issue, .. }) = self.rows.get(ix) {
            let issue = issue.clone();
            self.open_menu(issue, at, cx);
        }
    }

    /// One column of issue `id`'s row. `depth` indents the title for nested sub-issues.
    pub fn cell(&self, col: Col, id: &IssueId, depth: u8, cx: &App) -> AnyElement {
        let theme = theme(cx);
        let w = self.workspace.read(cx);
        let Some(view) = w.pending.view(&w.replica, id) else {
            return div().into_any_element();
        };
        let (issue, item) = (&view.issue, &view.item);
        let replica = &w.replica;
        let ws = replica.workspace.as_ref().map(|w| &w.spec);
        let muted = |text: String| div().flex_none().text_color(theme.text_tertiary).child(text).into_any_element();
        match col {
            Col::Mark => {
                let marked = self.marked.contains(id);
                div()
                    .flex_none()
                    .size(px(14.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(3.0))
                    .border_1()
                    .border_color(if marked { theme.control_active } else { theme.border_primary })
                    .when(marked, |m| {
                        m.bg(Theme::dim(theme.control_active, 0.25))
                            .child(Icon::Check.svg(10.0, theme.control_active))
                    })
                    .into_any_element()
            }
            Col::Priority => priority_icon(item.priority, &theme).into_any_element(),
            Col::Key => {
                let repo = replica.repos.get(&issue.repo).map_or("?", |r| r.spec.name.as_str());
                div()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_color(theme.text_tertiary)
                    .child(if w.pending.is_draft(id) {
                        format!("{repo}#…")
                    } else {
                        format!("{repo}#{}", issue.number)
                    })
                    .into_any_element()
            }
            Col::Status => {
                let status = item.status.as_ref().and_then(|s| ws?.status(s));
                let color = status.map_or(theme.text_tertiary, |s| option_color(&s.color));
                status_icon(status.map(|s| s.category), color, 14.0).into_any_element()
            }
            Col::Title => {
                let display = self.display(cx);
                // Cards indent whole rows (`render_row`); the table, with its fixed columns, indents
                // the title alone.
                let inset = if display.style == ListStyle::Table { depth } else { 0 };
                let open = issue.state == IssueState::Open;
                let done_subs = issue
                    .sub_issues
                    .iter()
                    .filter(|s| replica.issues.get(*s).is_some_and(|i| i.spec.state != IssueState::Open))
                    .count();
                // Flat, a sub-issue names its parent (gap-fill 8).
                let parent = issue
                    .parent
                    .as_ref()
                    .filter(|_| !display.nested)
                    .and_then(|p| issue_path(replica, p))
                    .map(|p| format!("↳ {}#{}", p.repo, p.number));
                div()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .pl(px(20.0 * f32::from(inset.saturating_sub(1)) + if inset > 0 { 4.0 } else { 0.0 }))
                    .overflow_hidden()
                    .when(inset > 0, |r| r.child(elbow(cx)))
                    .child(
                        div()
                            .flex_none()
                            .max_w(px(640.0))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_color(if open { theme.text_primary } else { theme.text_secondary })
                            .child(issue.title.clone()),
                    )
                    .children(parent.map(muted))
                    .when(display.shows(Prop::Progress) && !issue.sub_issues.is_empty(), |r| {
                        r.child(progress_pill(done_subs, issue.sub_issues.len(), cx))
                    })
                    .when_some(self.snippets.get(id).cloned(), |r, s| {
                        r.child(
                            div()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_color(theme.text_tertiary)
                                .child(s),
                        )
                    })
                    .into_any_element()
            }
            Col::Labels => div()
                .flex()
                .flex_row()
                .gap(px(4.0))
                .overflow_hidden()
                .children(
                    issue
                        .labels
                        .iter()
                        .filter_map(|l| replica.labels.get(l))
                        .take(3)
                        .map(|l| label_pill(&l.spec.name, &l.spec.color, cx)),
                )
                .into_any_element(),
            Col::Cycle => item
                .cycle
                .as_ref()
                .and_then(|c| ws?.iterations.iter().find(|it| &it.id == c))
                .map_or_else(|| div().into_any_element(), |it| muted(it.title.clone())),
            Col::Target => {
                let Some(t) = item.target else {
                    return div().into_any_element();
                };
                let today = platform::today();
                let overdue = issue.state == IssueState::Open && t < today;
                div()
                    .flex_none()
                    .text_color(if overdue { theme.state_color(StateTone::Failure) } else { theme.text_tertiary })
                    .child(short_date(t, today))
                    .into_any_element()
            }
            Col::Estimate => item
                .estimate
                .map(|e| ws.map_or(e.to_string(), |w| w.estimate_scale.label(e)))
                .map_or_else(|| div().into_any_element(), muted),
            Col::Assignees => div()
                .flex()
                .flex_row()
                .gap(px(2.0))
                .children(
                    issue
                        .assignees
                        .iter()
                        .filter_map(|u| replica.users.get(u))
                        .take(3)
                        .map(|u| Avatar::new(u.spec.login.clone()).url(u.spec.avatar_url.clone()).size(18.0)),
                )
                .into_any_element(),
        }
    }

    /// A row of the card list: a group header, or an issue as metor-ci's list card, tinted with
    /// its status's color, the lit one's border in the full color.
    fn render_row(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        if let Some(header) = self.group_header(ix, cx) {
            // Plain muted text, as metor-ci heads a list's sections: no fill or rule.
            return div()
                .id(("group", ix))
                .w_full()
                .h(px(ROW_HEIGHT))
                .px(px(16.0))
                .pb(px(6.0))
                .flex()
                .items_end()
                .cursor_pointer()
                .on_click(cx.listener(move |list, _, _, cx| list.fold_at(ix, cx)))
                .child(header)
                .into_any_element();
        }
        let Some(Row::Item { issue: id, depth }) = self.rows.get(ix) else {
            return div().h(px(ROW_HEIGHT)).into_any_element();
        };
        let status_color = {
            let w = self.workspace.read(cx);
            w.pending
                .view(&w.replica, id)
                .and_then(|v| {
                    let ws = w.replica.workspace.as_ref()?;
                    let s = ws.spec.status(v.item.status.as_ref()?)?;
                    Some(option_color(&s.color))
                })
                .unwrap_or(theme.text_tertiary)
        };
        let lit = self.lit(id);
        let cells = self.columns(cx).into_iter().map(|col| {
            let cell = self.cell(col, id, *depth, cx);
            match col {
                // As wide as the longest key, so keys line up without a gap after short ones. The
                // font is monospaced.
                Col::Key => div()
                    .flex_none()
                    .w(px(self.key_chars as f32 * TEXT * 0.6 + 2.0))
                    .child(cell)
                    .into_any_element(),
                Col::Title => div().flex_1().min_w_0().child(cell).into_any_element(),
                Col::Assignees => div().flex_none().w(px(60.0)).flex().justify_end().child(cell).into_any_element(),
                _ => cell,
            }
        });
        let rest = Theme::dim(status_color, 0.45);
        div()
            .id(("issue-row", ix))
            .w_full()
            .h(px(ROW_HEIGHT))
            .relative()
            .pl(px(16.0 + NEST_INDENT * f32::from(*depth)))
            .pr(px(16.0))
            .py(px(2.0))
            .cursor_pointer()
            .on_click(cx.listener(move |list, event: &gpui::ClickEvent, _, cx| {
                list.click_at(ix, event.modifiers(), cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |list, event: &MouseDownEvent, _, cx| list.menu_at(ix, event.position, cx)),
            )
            .child(
                div()
                    .size_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .px(px(10.0))
                    .rounded(px(CONTROL_RADIUS))
                    .border_1()
                    .bg(Theme::dim(status_color, if lit { 0.16 } else { 0.10 }))
                    .border_color(if lit { status_color } else { rest })
                    .hover(|s| s.border_color(status_color))
                    .children(cells),
            )
            // As Linear: a nested card hangs off its parent by an elbow from the row above.
            .when(*depth > 0, |row| {
                row.child(
                    div()
                        .absolute()
                        .top_0()
                        .left(px(16.0 + NEST_INDENT * f32::from(*depth - 1) + 12.0))
                        .w(px(NEST_INDENT - 12.0))
                        .h(px(ROW_HEIGHT / 2.0))
                        .border_l_1()
                        .border_b_1()
                        .rounded_bl(px(CONTROL_RADIUS))
                        .border_color(theme.border_primary),
                )
            })
            .into_any_element()
    }
}

/// A column of the list's rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Col {
    /// Whether the row is marked, shown while any are.
    Mark,
    Priority,
    Key,
    Status,
    Title,
    Labels,
    Cycle,
    Target,
    Estimate,
    Assignees,
}

impl Col {
    /// The table's header for the column, and its width; the title takes what's left.
    pub fn header(self) -> (&'static str, f32) {
        match self {
            Self::Mark => ("", 32.0),
            Self::Priority => ("", 32.0),
            Self::Key => ("ID", 96.0),
            Self::Status => ("", 32.0),
            Self::Title => ("Title", 320.0),
            Self::Labels => ("Labels", 180.0),
            Self::Cycle => ("Cycle", 110.0),
            Self::Target => ("Target", 90.0),
            Self::Estimate => ("Estimate", 80.0),
            Self::Assignees => ("Assignees", 100.0),
        }
    }
}

/// The issue page's route for `issue`.
pub fn issue_route(slug: &Slug, replica: &circular_client::Replica, issue: &IssueId) -> Option<Route> {
    Some(Route::Issue {
        ws: slug.clone(),
        issue: issue_path(replica, issue)?,
    })
}

/// `owner/repo#number` for `issue`.
pub fn issue_path(replica: &circular_client::Replica, issue: &IssueId) -> Option<IssuePath> {
    let head = replica.issues.get(issue)?;
    let repo = replica.repos.get(&head.spec.repo)?;
    Some(IssuePath {
        owner: repo.spec.owner.clone(),
        repo: repo.spec.name.clone(),
        number: head.spec.number,
    })
}

fn display_items(d: &Display) -> Vec<Choice> {
    let mut items: Vec<Choice> = Grouping::ALL
        .iter()
        .map(|g| {
            Choice::new(format!("group:{g:?}"), g.label())
                .section("Grouping")
                .checked(d.grouping == *g)
        })
        .collect();
    items.extend(Order::ALL.iter().map(|o| {
        Choice::new(format!("order:{o:?}"), o.label())
            .section("Ordering")
            .checked(d.order == *o)
    }));
    items.push(
        Choice::new("nested", "Show sub-issues nested")
            .section("Options")
            .checked(d.nested),
    );
    items.push(
        Choice::new("closed", "Show done and canceled in Active")
            .section("Options")
            .checked(d.show_closed),
    );
    items.extend(Prop::ALL.iter().map(|p| {
        Choice::new(format!("prop:{p:?}"), p.label())
            .section("Properties")
            .checked(d.shows(*p))
    }));
    items
}

fn change_display(d: &mut Display, id: &str) {
    if let Some(g) = id.strip_prefix("group:") {
        if let Some(g) = Grouping::ALL.iter().find(|x| format!("{x:?}") == g) {
            d.grouping = *g;
        }
    } else if let Some(o) = id.strip_prefix("order:") {
        if let Some(o) = Order::ALL.iter().find(|x| format!("{x:?}") == o) {
            d.order = *o;
        }
    } else if let Some(p) = id.strip_prefix("prop:") {
        if let Some(p) = Prop::ALL.iter().find(|x| format!("{x:?}") == p)
            && !d.hidden.remove(p)
        {
            d.hidden.insert(*p);
        }
    } else if id == "nested" {
        d.nested = !d.nested;
    } else if id == "closed" {
        d.show_closed = !d.show_closed;
    }
}

impl TextFieldHost for IssueList {
    fn text_field(&mut self) -> Option<&mut TextField> {
        Some(&mut self.field)
    }

    fn text_field_changed(&mut self, cx: &mut Context<Self>) {
        self.requery(cx);
        let route = match self.scope {
            Scope::View(view) => Route::Issues {
                ws: self.slug.clone(),
                view,
                q: self.field.text.clone(),
            },
            Scope::Mine(tab) => Route::MyIssues {
                ws: self.slug.clone(),
                tab,
            },
        };
        navigate_with(route, History::Replace, cx);
    }
}

impl Focusable for IssueList {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.field_focus.clone()
    }
}

impl Render for IssueList {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let w = self.workspace.read(cx);
        let loading = w.status == Status::Loading;
        let field_focused = self.field_focus.is_focused(window);
        let field = crate::views::common::release_outside(div(), &self.field_focus)
            .id("query-field")
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .h(px(32.0))
            .px(px(10.0))
            .mx(px(16.0))
            .mt(px(12.0))
            .rounded(px(4.0))
            .border_1()
            .border_color(if field_focused {
                theme.control_active
            } else {
                theme.border_primary
            })
            .bg(theme.bg_secondary)
            .track_focus(&self.field_focus)
            .on_key_down(cx.listener(|list, event: &KeyDownEvent, window, cx| {
                let before = list.field.text.clone();
                if event.keystroke.key == "escape" || event.keystroke.key == "enter" {
                    list.home.focus(window, cx);
                    cx.stop_propagation();
                    return;
                }
                if list.field.handle_key_down(event, cx) {
                    if list.field.text != before {
                        list.text_field_changed(cx);
                    }
                    cx.notify();
                }
                cx.stop_propagation();
            }))
            .on_click(cx.listener(|list, _, window, cx| list.field_focus.focus(window, cx)))
            .child(Icon::Search.svg(12.0, theme.text_tertiary))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(self.field.input_element(&self.field_focus, cx.entity().downgrade())),
            )
            .child(
                div()
                    .id("display-button")
                    .flex_none()
                    .px(px(8.0))
                    .h(px(22.0))
                    .flex()
                    .items_center()
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(theme.border_primary)
                    .text_size(px(SMALL))
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.selection_bg))
                    .on_click(cx.listener(|list, e: &gpui::ClickEvent, window, cx| list.open_display(Some(e.position()), window, cx)))
                    .child("Display"),
            );
        let note = match (&self.error, self.results.is_some() && !self.semantic) {
            (Some(e), _) => Some((e.message.clone(), theme.state_color(StateTone::Failure))),
            (None, true) => Some(("Matching words only: the server has no search model.".into(), theme.text_tertiary)),
            _ => None,
        };
        let count = self.rows.len();
        let body = if loading {
            crate::views::message("Loading…", cx)
        } else if count == 0 {
            crate::views::message(
                if self.field.text.is_empty() { "No issues here." } else { "No issues match." },
                cx,
            )
        } else if self.style(cx) == ListStyle::Table {
            // The table renders from the list, so it draws again whenever the list does.
            self.table.update(cx, |_, cx| cx.notify());
            self.table.clone().into_any_element()
        } else {
            uniform_list(
                "issue-rows",
                count,
                cx.processor(|list: &mut Self, range: Range<usize>, _window, cx| {
                    range.map(|ix| list.render_row(ix, cx)).collect::<Vec<_>>()
                }),
            )
            .track_scroll(&self.scroll)
            .size_full()
            .into_any_element()
        };
        let marked = self.marked.len();
        let overlay = match &self.overlay {
            Some(Overlay::Picker(o)) => Some(o.render(window)),
            Some(Overlay::Menu(at)) => Some(self.menu(*at, cx)),
            None => None,
        };
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.bg_primary)
            .child(field)
            .when_some(note, |page, (text, color)| {
                page.child(div().px(px(14.0)).pt(px(4.0)).text_size(px(SMALL)).text_color(color).child(text))
            })
            .when(marked > 0, |page| {
                page.child(
                    div()
                        .mx(px(12.0))
                        .mt(px(6.0))
                        .text_size(px(SMALL))
                        .text_color(theme.text_secondary)
                        .child(format!(
                            "{marked} selected · S status · P priority · A assign · L labels · Esc clear"
                        )),
                )
            })
            .child(div().mt(px(8.0)).flex_1().min_h_0().child(body))
            .children(overlay)
    }
}

/// The scope a route's list shows.
pub fn scope_of(route: &Route) -> Option<(Scope, &str)> {
    match route {
        Route::Issues { view, q, .. } => Some((Scope::View(*view), q.as_str())),
        Route::MyIssues { tab, .. } => Some((Scope::Mine(*tab), "")),
        _ => None,
    }
}

/// The issue at `path` in the replica. Owner and repo match without case, as GitHub's do.
pub fn find_issue(replica: &circular_client::Replica, path: &IssuePath) -> Option<IssueId> {
    replica
        .issues
        .values()
        .find(|i| {
            i.spec.number == path.number
                && replica.repos.get(&i.spec.repo).is_some_and(|r| {
                    r.spec.owner.eq_ignore_ascii_case(&path.owner)
                        && r.spec.name.eq_ignore_ascii_case(&path.repo)
                })
        })
        .map(|i| i.id.clone())
}
