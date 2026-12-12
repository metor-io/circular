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
    IssueId, IssuePatch, IssueState, IterationId, LabelId, OptionId, Priority, SetEdit, Slug,
    StatusCategory, UserId,
};
use gpui::{
    Anchor, AnyElement, App, ClipboardItem, Context, Entity, EventEmitter, FocusHandle, Focusable,
    IntoElement, KeyDownEvent, Modifiers, MouseButton, MouseDownEvent, Pixels, Point, Render,
    Subscription, Task, UniformListScrollHandle, Window, div,
    prelude::*, px, uniform_list,
};
use metor_gpui::menu::{floating, menu_card, menu_item, menu_separator};
use metor_gpui::{
    Avatar, DatePicker, DatePickerEvent, Icon, Leading, Palette, Picker, PickerEvent, PickerItem,
    StateTone, TextField, TextFieldHost, Theme, theme,
};

use crate::app::{History, navigate, navigate_with};
use crate::layout::{
    Display, GroupValue, Grouping, Inputs, Order, Prop, Row, Scope, layout, ordered_statuses,
    priority_label,
};
use crate::platform;
use crate::route::{IssuePath, Route};
use crate::settings::Settings;
use crate::views::common::{
    from_jiff, label_pill, option_color, priority_icon, short_date, status_icon, to_jiff,
};
use crate::workspace::{Status, WorkspaceState};

/// Every row's height (§5.1).
pub const ROW_HEIGHT: f32 = 36.0;

/// How long typing pauses before text goes to the server's search (§5.4).
const SEARCH_AFTER: Duration = Duration::from_millis(250);

/// A property a picker edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Status,
    Priority,
    Assignees,
    Labels,
    Estimate,
    Cycle,
    Target,
    Start,
}

/// What a row menu item does.
type MenuAction = Box<dyn Fn(&mut IssueList, &mut Window, &mut Context<IssueList>)>;

/// What floats over the list.
enum Overlay {
    Picker(Entity<Picker>),
    Date(Entity<DatePicker>),
    Display(Entity<Picker>),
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
    focused: Option<IssueId>,
    marked: BTreeSet<IssueId>,
    /// Where a Shift range starts.
    anchor: Option<IssueId>,
    scroll: UniformListScrollHandle,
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
        field.set_text(q);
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
            focused: None,
            marked: BTreeSet::new(),
            anchor: None,
            scroll: UniformListScrollHandle::new(),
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
        match self.scope {
            Scope::View(v) => format!("issues:{}", v.as_str()),
            Scope::Mine(t) => format!("my-issues:{}", t.as_str()),
        }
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
        self.scroll
            .scroll_to_item(items[to].0, gpui::ScrollStrategy::Nearest);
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
        let ks = &event.keystroke;
        let shift = ks.modifiers.shift;
        if metor_gpui::primary_modifier(&ks.modifiers) {
            if ks.key == "a" {
                self.marked = self.items().map(|(_, id)| id.clone()).collect();
                cx.notify();
                return true;
            }
            return false;
        }
        match (ks.key.as_str(), shift) {
            ("j" | "down", _) => self.step(1, cx),
            ("k" | "up", _) => self.step(-1, cx),
            ("x", false) => {
                if let Some(f) = self.focused.clone() {
                    self.toggle_mark(f, cx);
                }
            }
            ("x", true) => {
                if let Some(f) = self.focused.clone() {
                    self.mark_range(f, cx);
                }
            }
            ("escape", _) if !self.marked.is_empty() => {
                self.marked.clear();
                cx.notify();
            }
            ("/", _) => self.field_focus.focus(window, cx),
            ("s", false) => self.open(Field::Status, window, cx),
            ("p", false) => self.open(Field::Priority, window, cx),
            ("a", false) => self.open(Field::Assignees, window, cx),
            ("l", false) => self.open(Field::Labels, window, cx),
            ("e", false) => self.open(Field::Estimate, window, cx),
            ("c", true) => self.open(Field::Cycle, window, cx),
            ("d", true) => self.open(Field::Target, window, cx),
            ("s", true) => self.open(Field::Start, window, cx),
            ("space", false) => {
                let Some(f) = self.focused.clone() else {
                    return false;
                };
                cx.emit(ListEvent::Peek(f));
            }
            ("enter", false) => {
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

    /// Opens the picker for `field` over the targets.
    pub fn open(&mut self, field: Field, window: &mut Window, cx: &mut Context<Self>) {
        let targets = self.targets();
        if targets.is_empty() {
            return;
        }
        match field {
            Field::Target | Field::Start => {
                let w = self.workspace.read(cx);
                let first = w.pending.view(&w.replica, &targets[0]);
                let value = first.and_then(|v| match field {
                    Field::Target => v.item.target,
                    _ => v.item.start,
                });
                let picker = cx.new(|cx| DatePicker::new(value.map(to_jiff), cx));
                cx.subscribe_in(&picker, window, move |list, _, event: &DatePickerEvent, window, cx| {
                    if let DatePickerEvent::Picked(date) = event {
                        let patch = match field {
                            Field::Target => IssuePatch {
                                target: Some(date.map(from_jiff)),
                                ..Default::default()
                            },
                            _ => IssuePatch {
                                start: Some(date.map(from_jiff)),
                                ..Default::default()
                            },
                        };
                        list.apply(patch, cx);
                    }
                    list.close(window, cx);
                })
                .detach();
                picker.read(cx).focus_handle(cx).focus(window, cx);
                self.overlay = Some(Overlay::Date(picker));
            }
            field => {
                let items = picker_items(field, &self.workspace.read(cx).replica, &self.workspace.read(cx).pending, &targets);
                let multi = matches!(field, Field::Assignees | Field::Labels);
                let placeholder = match field {
                    Field::Status => "Change status…",
                    Field::Priority => "Set priority…",
                    Field::Assignees => "Assign to…",
                    Field::Labels => "Change labels…",
                    Field::Estimate => "Set estimate…",
                    _ => "Set cycle…",
                };
                let picker = cx.new(|cx| {
                    let p = Picker::new(placeholder, items, cx).width(360.0);
                    if multi { p.multiple() } else { p }
                });
                cx.subscribe_in(&picker, window, move |list, _, event: &PickerEvent, window, cx| {
                    match event {
                        PickerEvent::Picked(id) => {
                            if let Some(patch) = patch_for(field, id) {
                                list.apply(patch, cx);
                            }
                            list.close(window, cx);
                        }
                        PickerEvent::Toggled { id, checked } => {
                            if let Some(patch) = toggle_patch(field, id, *checked) {
                                list.apply(patch, cx);
                            }
                        }
                        PickerEvent::Dismissed => list.close(window, cx),
                        PickerEvent::QueryChanged(_) => {}
                    }
                })
                .detach();
                picker.read(cx).focus_handle(cx).focus(window, cx);
                self.overlay = Some(Overlay::Picker(picker));
            }
        }
        cx.notify();
    }

    /// Writes `patch` to the targets.
    fn apply(&mut self, patch: IssuePatch, cx: &mut Context<Self>) {
        let targets = self.targets();
        self.workspace
            .update(cx, |w, cx| w.edit_all(targets, patch, cx));
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.overlay = None;
        self.home.focus(window, cx);
        cx.notify();
    }

    /// Opens the display options (§5.3).
    pub fn open_display(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picker = cx.new(|cx| {
            Picker::new("Display options…", display_items(&self.display(cx)), cx)
                .multiple()
                .width(300.0)
        });
        cx.subscribe_in(&picker, window, |list, picker, event: &PickerEvent, window, cx| match event {
            PickerEvent::Toggled { id, .. } => {
                let view = list.view_key();
                Settings::update(cx, |s| {
                    let d = s.displays.entry(view).or_default();
                    change_display(d, id);
                });
                let items = display_items(&list.display(cx));
                picker.update(cx, |p, cx| p.set_items(items, cx));
                list.relayout(cx);
            }
            PickerEvent::Dismissed | PickerEvent::Picked(_) => list.close(window, cx),
            PickerEvent::QueryChanged(_) => {}
        })
        .detach();
        picker.read(cx).focus_handle(cx).focus(window, cx);
        self.overlay = Some(Overlay::Display(picker));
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
            Box::new(move |list, window, cx| list.open(f, window, cx))
        };
        let card = menu_card(cx)
            .id("row-menu")
            .occlude()
            .on_mouse_down_out(cx.listener(|list, _, window, cx| list.close(window, cx)))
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
                    list.close(window, cx);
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
                    list.close(window, cx);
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
                    list.close(window, cx);
                }),
            ));
        floating("row-menu", Some(at), Anchor::TopLeft, card, cx)
    }

    fn render_row(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        match &self.rows[ix] {
            Row::Header {
                key,
                label,
                count,
                folded,
                value,
            } => {
                let key = key.clone();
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
                div()
                    .id(("group", ix))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .h(px(ROW_HEIGHT))
                    .px(px(12.0))
                    .bg(theme.bg_secondary)
                    .border_b_1()
                    .border_color(theme.border_primary)
                    .cursor_pointer()
                    .on_click(cx.listener(move |list, _, _, cx| list.fold(key.clone(), cx)))
                    .child(
                        if *folded { Icon::ChevronRight } else { Icon::ChevronDown }
                            .svg(10.0, theme.text_tertiary),
                    )
                    .children(icon)
                    .child(div().text_color(theme.text_primary).child(label.clone()))
                    .child(div().text_color(theme.text_tertiary).child(count.to_string()))
                    .into_any_element()
            }
            Row::Item { issue, depth } => self.render_item(ix, issue, *depth, cx),
        }
    }

    fn render_item(&self, ix: usize, id: &IssueId, depth: u8, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        let display = self.display(cx);
        let w = self.workspace.read(cx);
        let Some(view) = w.pending.view(&w.replica, id) else {
            return div().h(px(ROW_HEIGHT)).into_any_element();
        };
        let (issue, item) = (&view.issue, &view.item);
        let replica = &w.replica;
        let ws = replica.workspace.as_ref().map(|w| &w.spec);
        let status = item
            .status
            .as_ref()
            .and_then(|s| ws.and_then(|w| w.status(s)));
        let open = issue.state == IssueState::Open;
        let today = platform::today();
        let repo = replica.repos.get(&issue.repo).map_or("?", |r| r.spec.name.as_str());
        let focused = self.focused.as_ref() == Some(id);
        let marked = self.marked.contains(id);
        let shows = |p: Prop| display.shows(p);
        let done_subs = issue
            .sub_issues
            .iter()
            .filter(|s| {
                replica
                    .issues
                    .get(*s)
                    .is_some_and(|i| i.spec.state != IssueState::Open)
            })
            .count();
        let labels: Vec<_> = issue
            .labels
            .iter()
            .filter_map(|l| replica.labels.get(l))
            .take(3)
            .map(|l| label_pill(&l.spec.name, &l.spec.color, cx).into_any_element())
            .collect();
        let cycle = item
            .cycle
            .as_ref()
            .and_then(|c| ws?.iterations.iter().find(|it| &it.id == c))
            .map(|it| it.title.clone());
        let avatars: Vec<_> = issue
            .assignees
            .iter()
            .filter_map(|u| replica.users.get(u))
            .take(3)
            .map(|u| Avatar::new(u.spec.login.clone()).url(u.spec.avatar_url.clone()).size(18.0))
            .collect();
        let estimate = item
            .estimate
            .map(|e| ws.map_or(e.to_string(), |w| w.estimate_scale.label(e)));
        let snippet = self.snippets.get(id).cloned();
        let bg = if marked {
            theme.selection_bg
        } else if focused {
            Theme::dim(theme.selection_bg, 0.5)
        } else {
            theme.bg_primary
        };
        let id_click = id.clone();
        let id_menu = id.clone();
        div()
            .id(("issue-row", ix))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.0))
            .h(px(ROW_HEIGHT))
            .pl(px(12.0 + 20.0 * f32::from(depth)))
            .pr(px(12.0))
            .bg(bg)
            .border_b_1()
            .border_color(Theme::dim(theme.border_primary, 0.5))
            .when(focused, |r| r.border_l_2().border_color(theme.control_active))
            .cursor_pointer()
            .hover(|s| s.bg(Theme::dim(theme.selection_bg, 0.7)))
            .on_click(cx.listener(move |list, event: &gpui::ClickEvent, _, cx| {
                list.click(id_click.clone(), event.modifiers(), cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |list, event: &MouseDownEvent, _, cx| {
                    list.open_menu(id_menu.clone(), event.position, cx);
                }),
            )
            .when(shows(Prop::Priority), |r| r.child(priority_icon(item.priority, &theme)))
            .when(shows(Prop::Key), |r| {
                r.child(
                    div()
                        .flex_none()
                        .w(px(84.0))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_color(theme.text_tertiary)
                        .child(format!("{repo}#{}", issue.number)),
                )
            })
            .when(shows(Prop::Status), |r| {
                let color = status.map_or(theme.text_tertiary, |s| option_color(&s.color));
                r.child(status_icon(status.map(|s| s.category), color, 14.0))
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .overflow_hidden()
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
                    .when(shows(Prop::Progress) && !issue.sub_issues.is_empty(), |r| {
                        r.child(
                            div()
                                .flex_none()
                                .text_color(theme.text_tertiary)
                                .child(format!("{done_subs}/{}", issue.sub_issues.len())),
                        )
                    })
                    .when_some(snippet, |r, s| {
                        r.child(
                            div()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_color(theme.text_tertiary)
                                .child(s),
                        )
                    }),
            )
            .when(shows(Prop::Labels), |r| r.children(labels))
            .when_some(cycle.filter(|_| shows(Prop::Cycle)), |r, c| {
                r.child(div().flex_none().text_color(theme.text_tertiary).child(c))
            })
            .when_some(item.target.filter(|_| shows(Prop::Target)), |r, t| {
                let overdue = open && t < today;
                r.child(
                    div()
                        .flex_none()
                        .text_color(if overdue {
                            theme.state_color(StateTone::Failure)
                        } else {
                            theme.text_tertiary
                        })
                        .child(short_date(t, today)),
                )
            })
            .when_some(estimate.filter(|_| shows(Prop::Estimate)), |r, e| {
                r.child(
                    div()
                        .flex_none()
                        .min_w(px(18.0))
                        .text_color(theme.text_tertiary)
                        .child(e),
                )
            })
            .when(shows(Prop::Assignees), |r| {
                r.child(
                    div()
                        .flex_none()
                        .flex()
                        .flex_row()
                        .w(px(60.0))
                        .justify_end()
                        .gap(px(-4.0))
                        .children(avatars),
                )
            })
            .into_any_element()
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

/// The choices for `field`, checked where every target already has them.
pub fn picker_items(
    field: Field,
    replica: &circular_client::Replica,
    pending: &circular_client::Pending,
    targets: &[IssueId],
) -> Vec<PickerItem> {
    let views: Vec<_> = targets
        .iter()
        .filter_map(|t| pending.view(replica, t))
        .collect();
    let all = |f: &dyn Fn(&circular_client::IssueView) -> bool| !views.is_empty() && views.iter().all(f);
    let ws = replica.workspace.as_ref().map(|w| &w.spec);
    match field {
        Field::Status => ordered_statuses(replica)
            .into_iter()
            .map(|(id, category, name)| {
                let color = ws
                    .and_then(|w| w.statuses.iter().find(|s| s.id.as_ref() == id))
                    .map_or(gpui::rgb(0x8b949e).into(), |s| option_color(&s.color));
                let checked = all(&|v| v.item.status.as_ref().is_some_and(|s| s.as_ref() == id));
                PickerItem::new(id.clone(), name)
                    .leading(Leading::Swatch(color))
                    .hint(category_label(category))
                    .checked(checked)
            })
            .collect(),
        Field::Priority => std::iter::once(None)
            .chain(Priority::ALL.into_iter().map(Some))
            .map(|p| {
                let id = p.map_or("none".to_string(), |p| priority_label(p).to_lowercase());
                let label = p.map_or("No priority", priority_label);
                PickerItem::new(id, label).checked(all(&|v| v.item.priority == p))
            })
            .collect(),
        Field::Assignees => {
            let mut users: Vec<_> = replica
                .members
                .values()
                .filter_map(|m| replica.users.get(&m.spec.user))
                .chain(
                    views
                        .iter()
                        .flat_map(|v| v.issue.assignees.iter())
                        .filter_map(|u| replica.users.get(u)),
                )
                .collect();
            users.sort_by(|a, b| a.spec.login.cmp(&b.spec.login));
            users.dedup_by(|a, b| a.id == b.id);
            users
                .into_iter()
                .map(|u| {
                    PickerItem::new(u.id.to_string(), u.spec.login.clone())
                        .leading(Leading::Avatar(
                            Avatar::new(u.spec.login.clone()).url(u.spec.avatar_url.clone()),
                        ))
                        .checked(all(&|v| v.issue.assignees.contains(&u.id)))
                })
                .collect()
        }
        Field::Labels => {
            // Labels belong to a repo; the focused issue's repo's are offered.
            let repo = views.first().map(|v| v.issue.repo.clone());
            let mut labels: Vec<_> = replica
                .labels
                .values()
                .filter(|l| Some(&l.spec.repo) == repo.as_ref())
                .collect();
            labels.sort_by_key(|l| l.spec.name.to_lowercase());
            labels
                .into_iter()
                .map(|l| {
                    PickerItem::new(l.id.to_string(), l.spec.name.clone())
                        .leading(Leading::Swatch(crate::views::common::hex_color(&l.spec.color)))
                        .checked(all(&|v| v.issue.labels.contains(&l.id)))
                })
                .collect()
        }
        Field::Estimate => {
            let scale = ws.map(|w| w.estimate_scale).unwrap_or_default();
            std::iter::once(PickerItem::new("none", "No estimate").checked(all(&|v| v.item.estimate.is_none())))
                .chain(scale.values().iter().map(|e| {
                    PickerItem::new(e.to_string(), scale.label(*e))
                        .checked(all(&|v| v.item.estimate == Some(*e)))
                }))
                .collect()
        }
        Field::Cycle => {
            let iterations = ws.map(|w| w.iterations.as_slice()).unwrap_or_default();
            std::iter::once(PickerItem::new("none", "No cycle").checked(all(&|v| v.item.cycle.is_none())))
                .chain(iterations.iter().rev().map(|it| {
                    PickerItem::new(it.id.to_string(), it.title.clone())
                        .hint(it.start.format("%b %-d").to_string())
                        .checked(all(&|v| v.item.cycle.as_ref() == Some(&it.id)))
                }))
                .collect()
        }
        Field::Target | Field::Start => Vec::new(),
    }
}

fn category_label(c: StatusCategory) -> &'static str {
    match c {
        StatusCategory::Backlog => "Backlog",
        StatusCategory::Unstarted => "Unstarted",
        StatusCategory::Started => "Started",
        StatusCategory::Done => "Done",
        StatusCategory::Canceled => "Canceled",
    }
}

/// The edit a single-choice pick makes.
pub fn patch_for(field: Field, id: &str) -> Option<IssuePatch> {
    let none = id == "none";
    Some(match field {
        Field::Status => IssuePatch {
            status: Some(Some(OptionId::from(id.to_owned()))),
            ..Default::default()
        },
        Field::Priority => IssuePatch {
            priority: Some(if none {
                None
            } else {
                Some(*Priority::ALL.iter().find(|p| priority_label(**p).to_lowercase() == id)?)
            }),
            ..Default::default()
        },
        Field::Estimate => IssuePatch {
            estimate: Some(if none { None } else { Some(id.parse().ok()?) }),
            ..Default::default()
        },
        Field::Cycle => IssuePatch {
            cycle: Some((!none).then(|| IterationId::from(id.to_owned()))),
            ..Default::default()
        },
        _ => return None,
    })
}

/// The edit checking or unchecking a multiple-choice item makes.
pub fn toggle_patch(field: Field, id: &str, checked: bool) -> Option<IssuePatch> {
    fn change<T: Clone>(v: T, checked: bool) -> SetEdit<T> {
        if checked {
            SetEdit::Change {
                add: vec![v],
                remove: Vec::new(),
            }
        } else {
            SetEdit::Change {
                add: Vec::new(),
                remove: vec![v],
            }
        }
    }
    Some(match field {
        Field::Assignees => IssuePatch {
            assignees: Some(change(UserId::from(id.to_owned()), checked)),
            ..Default::default()
        },
        Field::Labels => IssuePatch {
            labels: Some(change(LabelId::from(id.to_owned()), checked)),
            ..Default::default()
        },
        _ => return None,
    })
}

fn display_items(d: &Display) -> Vec<PickerItem> {
    let mut items: Vec<PickerItem> = Grouping::ALL
        .iter()
        .map(|g| {
            PickerItem::new(format!("group:{g:?}"), g.label())
                .section("Grouping")
                .checked(d.grouping == *g)
        })
        .collect();
    items.extend(Order::ALL.iter().map(|o| {
        PickerItem::new(format!("order:{o:?}"), o.label())
            .section("Ordering")
            .checked(d.order == *o)
    }));
    items.push(
        PickerItem::new("nested", "Show sub-issues nested")
            .section("Options")
            .checked(d.nested),
    );
    items.push(
        PickerItem::new("closed", "Show done and canceled in Active")
            .section("Options")
            .checked(d.show_closed),
    );
    items.extend(Prop::ALL.iter().map(|p| {
        PickerItem::new(format!("prop:{p:?}"), p.label())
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
        let field = div()
            .id("query-field")
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .h(px(32.0))
            .px(px(10.0))
            .mx(px(12.0))
            .mt(px(8.0))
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
                    .text_size(px(11.0))
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.selection_bg))
                    .on_click(cx.listener(|list, _, window, cx| list.open_display(window, cx)))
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
            Some(Overlay::Picker(p) | Overlay::Display(p)) => Some(Palette::new(p.clone()).into_any_element()),
            Some(Overlay::Date(p)) => Some(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .justify_center()
                    .pt(px(120.0))
                    .bg(theme.scrim())
                    .child(p.clone())
                    .into_any_element(),
            ),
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
                page.child(div().px(px(14.0)).pt(px(4.0)).text_size(px(11.0)).text_color(color).child(text))
            })
            .when(marked > 0, |page| {
                page.child(
                    div()
                        .mx(px(12.0))
                        .mt(px(6.0))
                        .text_size(px(11.0))
                        .text_color(theme.text_secondary)
                        .child(format!(
                            "{marked} selected · S status · P priority · A assign · L labels · Esc clear"
                        )),
                )
            })
            .child(div().mt(px(8.0)).flex_1().min_h_0().border_t_1().border_color(theme.border_primary).child(body))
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
