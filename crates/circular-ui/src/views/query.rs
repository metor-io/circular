//! The search bar the Issues, Pull requests and Docs pages share (D184–D186), and the list's
//! board and timeline with them: the field, the query resolved against the replica per
//! keystroke, the instant [`Search`] for its words, and completion of its filters.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use circular_types::query::{Query, QueryError, Resolved};
use circular_types::{DocumentId, IssueId, PullId};
use gpui::{
    App, Context, Entity, EventEmitter, FocusHandle, Focusable, KeyDownEvent, Pixels, Point, Render,
    Subscription, Window, div, prelude::*, px,
};
use metor_gpui::inspector::rows::{CommandRow, InspectorRow, RowAction};
use metor_gpui::{CONTROL_RADIUS, Icon, Inspector, InspectorMode, Leading, TextField, TextFieldHost, theme};

use crate::complete::{self, Kind, Suggestion, Vocab};
use crate::platform;
use crate::search::{Hit, Scope, Search};
use crate::views::common::{SMALL, fill, hex_color, hold_key, release_outside};
use crate::workspace::WorkspaceState;

/// Opens the page's display options at a point.
pub type OpenDisplay = Rc<dyn Fn(Option<Point<Pixels>>, &mut Window, &mut App)>;

/// Rows waiting for the suggestions' menu to take them on its next render.
type NextRows = Rc<RefCell<Option<Vec<Box<dyn InspectorRow>>>>>;

/// How far an Inspector row's text sits from the menu's left edge.
const COMPLETION_INSET: f32 = 12.0;

/// The suggestions open under the caret (D186).
struct Completion {
    menu: Entity<Inspector>,
    /// Rows waiting for the menu to take them on its next render.
    next: NextRows,
    shown: Vec<Suggestion>,
    /// The text and caret the suggestions are for.
    at: (String, usize),
    /// Whether the arrows moved the selection, which lets Enter take a key.
    moved: bool,
}

/// The query field over a page, and what its text currently means.
pub struct QueryBar {
    workspace: Entity<WorkspaceState>,
    /// Where Escape and Enter send the keys: the root's focus.
    home: FocusHandle,
    pub field: TextField,
    focus: FocusHandle,
    scope: Scope,
    search: Entity<Search>,
    /// The last query that resolved, kept while the text has an error (plan 07 §5.4).
    pub query: Option<Resolved>,
    pub error: Option<QueryError>,
    /// The issues the words find, local hits first, while there are words.
    pub results: Option<Vec<IssueId>>,
    pub snippets: HashMap<IssueId, String>,
    /// The pull requests the words find, while there are words.
    pub pull_hits: Option<Vec<PullId>>,
    /// The documents the words find, local hits first, while there are words.
    pub doc_hits: Option<Vec<DocumentId>>,
    display: Option<OpenDisplay>,
    completion: Option<Completion>,
    /// The text and caret Escape closed the suggestions at; they stay shut until either moves.
    shut_at: Option<(String, usize)>,
    /// The bar's bounds as last drawn: suggestions open just below them.
    drawn: Rc<Cell<gpui::Bounds<Pixels>>>,
    _subscriptions: Vec<Subscription>,
}

/// What the bar tells its page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueryEvent {
    /// The text was typed: the page puts it in its route.
    Edited,
    /// What the query matches changed: the page lays out again.
    Changed,
}

impl EventEmitter<QueryEvent> for QueryBar {}

impl QueryBar {
    /// A bar over issues: the list's, the board's and the timeline's.
    pub fn new(workspace: Entity<WorkspaceState>, q: &str, home: FocusHandle, cx: &mut Context<Self>) -> Self {
        let placeholder = "Search, or filter: status:todo assignee:@me label:bug…";
        Self::with_scope(workspace, q, placeholder, Scope::Issues, home, cx)
    }

    /// A bar over pull requests (plan 17 §9): its words search pull requests only.
    pub fn pulls(
        workspace: Entity<WorkspaceState>,
        q: &str,
        placeholder: &str,
        home: FocusHandle,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_scope(workspace, q, placeholder, Scope::Pulls, home, cx)
    }

    /// A bar over `scope`'s kind, saying `placeholder` while empty.
    pub fn with_scope(
        workspace: Entity<WorkspaceState>,
        q: &str,
        placeholder: &str,
        scope: Scope,
        home: FocusHandle,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut field = TextField::new(placeholder, cx);
        fill(&mut field, q);
        let search = cx.new(|cx| Search::new(workspace.clone(), scope, cx));
        let subscriptions = vec![
            cx.observe(&workspace, |bar, _, cx| {
                bar.resolve(cx);
                cx.emit(QueryEvent::Changed);
            }),
            cx.observe(&search, |bar, _, cx| {
                bar.collect(cx);
                cx.emit(QueryEvent::Changed);
                cx.notify();
            }),
        ];
        let mut bar = Self {
            workspace,
            home,
            field,
            focus: cx.focus_handle(),
            scope,
            search,
            query: None,
            error: None,
            results: None,
            snippets: HashMap::new(),
            pull_hits: None,
            doc_hits: None,
            display: None,
            completion: None,
            shut_at: None,
            drawn: Rc::default(),
            _subscriptions: subscriptions,
        };
        bar.requery(cx);
        bar
    }

    /// Shows a Display button in the bar that calls `open`.
    pub fn with_display(mut self, open: OpenDisplay) -> Self {
        self.display = Some(open);
        self
    }

    /// The field's text.
    pub fn text(&self) -> &str {
        &self.field.text
    }

    /// The search behind the bar, for its snippets and sections.
    pub fn search(&self) -> &Entity<Search> {
        &self.search
    }

    /// Follows the route's query, if it differs from the field's.
    pub fn set_text(&mut self, q: &str, cx: &mut Context<Self>) {
        if self.field.text != q {
            self.field.set_text(q);
            self.requery(cx);
        }
    }

    /// Re-reads the field: parses and resolves it, and searches its words at once.
    fn requery(&mut self, cx: &mut Context<Self>) {
        let text = self.field.text.clone();
        self.field.marks.clear();
        self.error = Query::parse(&text).err();
        // The words search even while a filter is half typed (D184).
        self.search.update(cx, |s, cx| s.set_text(&text, cx));
        self.collect(cx);
        self.resolve(cx);
        cx.emit(QueryEvent::Changed);
        cx.notify();
    }

    /// Reads the search's hits into what the pages take.
    fn collect(&mut self, cx: &App) {
        let search = self.search.read(cx);
        if !search.active() {
            self.results = None;
            self.pull_hits = None;
            self.doc_hits = None;
            self.snippets.clear();
            return;
        }
        let hits = search.hits();
        match self.scope {
            Scope::Issues => {
                self.results = Some(hits.iter().filter_map(|h| if let Hit::Issue(i) = h { Some(i.clone()) } else { None }).collect());
            }
            Scope::Pulls => {
                self.pull_hits = Some(hits.iter().filter_map(|h| if let Hit::Pull(p) = h { Some(p.clone()) } else { None }).collect());
            }
            Scope::Docs => {
                self.doc_hits = Some(hits.iter().filter_map(|h| if let Hit::Doc(d) = h { Some(d.clone()) } else { None }).collect());
            }
            Scope::All => {}
        }
        self.snippets = search
            .snippets
            .iter()
            .filter_map(|(h, s)| if let Hit::Issue(i) = h { Some((i.clone(), s.clone())) } else { None })
            .collect();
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
                self.error = None;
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
            self.field.marks.push((start..end, gpui::rgb(0xf85149).into()));
        }
    }

    /// The line under the bar, if any: the query's error, or that search only matched words.
    pub fn note(&self, cx: &App) -> Option<(String, gpui::Hsla)> {
        let theme = theme(cx);
        let search = self.search.read(cx);
        // Muted: the field marks the error's range in red, and half-typed filters are normal.
        match (&self.error, search.answered() && !search.semantic) {
            (Some(e), _) => Some((e.message.clone(), theme.text_tertiary)),
            (None, _) if search.failed.is_some() => search.failed.clone().map(|f| (f, theme.text_tertiary)),
            (None, true) => Some(("Matching words only: the server has no search model.".into(), theme.text_tertiary)),
            _ => None,
        }
    }

    /// The suggestions shown under the caret, by label.
    pub fn suggestions(&self) -> Vec<String> {
        self.completion.as_ref().map_or_else(Vec::new, |c| c.shown.iter().map(|s| s.label.clone()).collect())
    }

    /// Takes the suggestion labelled `label`, as a click on it does.
    pub fn take_suggestion(&mut self, label: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(s) = self.completion.as_ref().and_then(|c| c.shown.iter().find(|s| s.label == label)).cloned() else {
            return false;
        };
        self.accept(&s, window, cx);
        true
    }

    /// Puts a suggestion in the text, the caret after it, and searches again.
    fn accept(&mut self, s: &Suggestion, window: &mut Window, cx: &mut Context<Self>) {
        let (text, caret) = s.apply(&self.field.text);
        self.field.set_text(text);
        self.field.cursor = caret;
        self.field.mark = caret;
        self.text_field_changed(cx);
        self.focus.focus(window, cx);
        cx.notify();
    }

    /// Takes the suggestion the menu has selected. Returns whether there was one.
    fn accept_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(c) = &self.completion else {
            return false;
        };
        let label = c.menu.read(cx).selected_label().map(str::to_owned);
        let Some(s) = label.and_then(|l| c.shown.iter().find(|s| s.label == l).cloned()) else {
            return false;
        };
        self.accept(&s, window, cx);
        true
    }

    /// Keeps the suggestions in step with the text and caret: opened under the caret when there
    /// are some for the term it ends, changed in place while that term is typed, and closed
    /// when there are none or the field lets go of the keys.
    fn sync_completion(&mut self, focused: bool, cx: &mut Context<Self>) {
        let at = (self.field.text.clone(), self.field.cursor);
        if !focused || self.field.has_selection() {
            self.completion = None;
            return;
        }
        if self.completion.as_ref().is_some_and(|c| c.at == at) {
            return;
        }
        if self.shut_at.as_ref() == Some(&at) {
            self.completion = None;
            return;
        }
        self.shut_at = None;
        let vocab = Vocab::of(&self.workspace.read(cx).replica);
        let found = complete::suggest(&at.0, at.1, self.scope, &vocab);
        let Some(first) = found.first() else {
            self.completion = None;
            return;
        };
        let rows = self.rows(&found, &vocab, cx);
        match &mut self.completion {
            // The same term: the menu stays where it opened.
            Some(c) if c.shown.first().is_some_and(|s| s.replace.start == first.replace.start) => {
                *c.next.borrow_mut() = Some(rows);
                c.shown = found;
                c.at = at;
                c.menu.update(cx, |_, cx| cx.notify());
            }
            _ => {
                let next: NextRows = Rc::default();
                let follow = next.clone();
                // Below the bar, the rows' text in line with the start of the term they complete.
                let bar = self.drawn.get();
                let anchor = match self.field.position_for_offset(first.replace.start) {
                    Some(at) => gpui::point(at.x - px(COMPLETION_INSET), bar.bottom() + px(4.0)),
                    None => self.field.caret_position(),
                };
                let menu = cx.new(|cx| {
                    let mut menu = Inspector::new(rows, InspectorMode::Anchored(anchor), cx);
                    menu.set_completion();
                    menu.follow(Box::new(move |_| follow.borrow_mut().take()));
                    menu
                });
                self.completion = Some(Completion { menu, next, shown: found, at, moved: false });
            }
        }
    }

    /// The menu's rows for `found`: a label's swatch beside it, and a click takes it.
    fn rows(&self, found: &[Suggestion], vocab: &Vocab, cx: &mut Context<Self>) -> Vec<Box<dyn InspectorRow>> {
        let theme = theme(cx);
        found
            .iter()
            .map(|s| {
                let bar = cx.weak_entity();
                let taken = s.clone();
                let row = CommandRow::action(
                    s.label.clone(),
                    Arc::new(move |window: &mut Window, cx: &mut App| {
                        let (bar, taken) = (bar.clone(), taken.clone());
                        // After the click's own handling, which lets go of the field.
                        window.defer(cx, move |window, cx| {
                            let _ = bar.update(cx, |bar, cx| bar.accept(&taken, window, cx));
                        });
                        RowAction::Handled
                    }),
                );
                let row = match s.kind {
                    Kind::Value(circular_types::query::Key::Label) => match vocab.label_color(&s.label) {
                        Some(color) => row.with_leading(Leading::Swatch(hex_color(color))),
                        None => row,
                    },
                    Kind::Value(key) => row.with_tag(format!("{}:", key.name())),
                    Kind::Key => row.with_leading(Leading::Icon(Icon::Search, theme.text_tertiary)),
                };
                Box::new(row) as Box<dyn InspectorRow>
            })
            .collect()
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        if let Some(c) = &mut self.completion {
            let value = c.shown.first().is_some_and(|s| matches!(s.kind, Kind::Value(_)));
            match key {
                "up" | "down" => {
                    c.moved = true;
                    c.menu.update(cx, |m, cx| m.handle_key_down(event, window, cx));
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                // Enter takes a value, or a key the arrows chose; a key half typed is a word
                // to search until then.
                "tab" | "enter" if key == "tab" || value || c.moved => {
                    if self.accept_selected(window, cx) {
                        cx.stop_propagation();
                        return;
                    }
                }
                "escape" => {
                    self.shut_at = Some(c.at.clone());
                    self.completion = None;
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                _ => {}
            }
        }
        if key == "escape" || key == "enter" {
            self.home.focus(window, cx);
            cx.stop_propagation();
            return;
        }
        let before = self.field.text.clone();
        if self.field.handle_key_down(event, cx) {
            if self.field.text != before {
                self.text_field_changed(cx);
            }
            cx.notify();
        }
        hold_key(event, cx);
    }
}

impl TextFieldHost for QueryBar {
    fn text_field(&mut self) -> Option<&mut TextField> {
        Some(&mut self.field)
    }

    fn text_field_changed(&mut self, cx: &mut Context<Self>) {
        self.requery(cx);
        cx.emit(QueryEvent::Edited);
    }
}

impl Focusable for QueryBar {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for QueryBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let focused = self.focus.is_focused(window);
        self.sync_completion(focused, cx);
        release_outside(div(), &self.focus)
            .id("query-field")
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .h(px(32.0))
            .px(px(10.0))
            .mx(px(16.0))
            .mt(px(12.0))
            .rounded(px(CONTROL_RADIUS))
            .border_1()
            .border_color(if focused { theme.control_active } else { theme.border_primary })
            .bg(theme.bg_secondary)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|bar, event: &KeyDownEvent, window, cx| bar.on_key(event, window, cx)))
            .on_click(cx.listener(|bar, _, window, cx| bar.focus.focus(window, cx)))
            .child({
                let drawn = self.drawn.clone();
                gpui::canvas(move |bounds, _, _| drawn.set(bounds), |_, _, _, _| {}).absolute().size_full()
            })
            .child(Icon::Search.svg(12.0, theme.text_tertiary))
            .child(
                div().flex_1().min_w_0().child(if focused {
                    self.field.input_element(&self.focus, cx.entity().downgrade()).into_any_element()
                } else {
                    self.field.static_element().into_any_element()
                }),
            )
            .when_some(self.display.clone(), |bar, open| {
                bar.child(
                    div()
                        .id("display-button")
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
                        .on_click(move |e: &gpui::ClickEvent, window, cx| open(Some(e.position()), window, cx))
                        .child("Display"),
                )
            })
            .children(self.completion.as_ref().map(|c| c.menu.clone()))
    }
}
