//! The query bar the list and the board share (plan 07 §5.4, plan 08 §11): the field, the query
//! resolved against the replica per keystroke, and the server's search for its text.

use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use circular_types::IssueId;
use circular_types::query::{Query, QueryError, Resolved};
use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FocusHandle, Focusable, KeyDownEvent, Pixels, Point, Render,
    Subscription, Task, Window, div, prelude::*, px,
};
use metor_gpui::{CONTROL_RADIUS, Icon, StateTone, TextField, TextFieldHost, theme};

use crate::platform;
use crate::views::common::{SMALL, fill, release_outside};
use crate::workspace::WorkspaceState;

/// How long typing pauses before the text goes to the server's search (D94).
const SEARCH_AFTER: Duration = Duration::from_millis(250);

/// Opens the page's display options at a point.
pub type OpenDisplay = Rc<dyn Fn(Option<Point<Pixels>>, &mut Window, &mut App)>;

/// The query field over a page, and what its text currently means.
pub struct QueryBar {
    workspace: Entity<WorkspaceState>,
    /// Where Escape and Enter send the keys: the root's focus.
    home: FocusHandle,
    pub field: TextField,
    focus: FocusHandle,
    /// The last query that resolved, kept while the text has an error (plan 07 §5.4).
    pub query: Option<Resolved>,
    pub error: Option<QueryError>,
    /// The search's hits for the text, best first, once it has answered.
    pub results: Option<Vec<IssueId>>,
    pub snippets: HashMap<IssueId, String>,
    /// Documents among the hits, best first (plan 14 §7.4).
    pub documents: Vec<DocumentHit>,
    /// Whether the server's search could use meaning, not just words.
    pub semantic: bool,
    search: Option<Task<()>>,
    /// Whether the bar is over pull requests: its words search them, with `is:pr`.
    pulls: bool,
    /// The pull requests the search found for the words, once it has answered.
    pub pull_hits: Option<std::collections::HashSet<circular_types::PullId>>,
    display: Option<OpenDisplay>,
    _subscriptions: Vec<Subscription>,
}

/// A document the search found, at its best section.
#[derive(Clone, Debug, PartialEq)]
pub struct DocumentHit {
    pub document: circular_types::DocumentId,
    pub section: circular_types::api::Section,
    pub snippet: Option<String>,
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
    pub fn new(workspace: Entity<WorkspaceState>, q: &str, home: FocusHandle, cx: &mut Context<Self>) -> Self {
        Self::build(workspace, q, "Filter: status:todo assignee:@me label:bug, or search…", false, home, cx)
    }

    /// A bar over pull requests (plan 17 §9): its words search pull requests only.
    pub fn pulls(
        workspace: Entity<WorkspaceState>,
        q: &str,
        placeholder: &str,
        home: FocusHandle,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build(workspace, q, placeholder, true, home, cx)
    }

    fn build(
        workspace: Entity<WorkspaceState>,
        q: &str,
        placeholder: &str,
        pulls: bool,
        home: FocusHandle,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut field = TextField::new(placeholder, cx);
        fill(&mut field, q);
        let subscriptions = vec![cx.observe(&workspace, |bar, _, cx| {
            bar.resolve(cx);
            cx.emit(QueryEvent::Changed);
        })];
        let mut bar = Self {
            workspace,
            home,
            field,
            focus: cx.focus_handle(),
            query: None,
            error: None,
            results: None,
            snippets: HashMap::new(),
            documents: Vec::new(),
            semantic: true,
            search: None,
            pulls,
            pull_hits: None,
            display: None,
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

    /// Follows the route's query, if it differs from the field's.
    pub fn set_text(&mut self, q: &str, cx: &mut Context<Self>) {
        if self.field.text != q {
            self.field.set_text(q);
            self.requery(cx);
        }
    }

    /// Re-reads the field: parses, resolves, and searches when there is text.
    fn requery(&mut self, cx: &mut Context<Self>) {
        let text = self.field.text.clone();
        self.field.marks.clear();
        match Query::parse(&text) {
            Ok(q) => {
                self.error = None;
                if q.has_text() && self.pulls {
                    // Only the words: the page applies the filters itself.
                    self.schedule_search(format!("is:pr {}", q.text), cx);
                } else if q.has_text() {
                    self.schedule_search(text, cx);
                } else {
                    self.search = None;
                    self.results = None;
                    self.pull_hits = None;
                    self.documents.clear();
                    self.snippets.clear();
                }
            }
            Err(e) => self.error = Some(e),
        }
        self.resolve(cx);
        cx.emit(QueryEvent::Changed);
        cx.notify();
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

    fn schedule_search(&mut self, text: String, cx: &mut Context<Self>) {
        let (client, ws) = {
            let w = self.workspace.read(cx);
            (w.client.clone(), w.id.clone())
        };
        let asked = self.field.text.clone();
        self.search = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SEARCH_AFTER).await;
            let found = client.search(&ws, &text, Some(200), None).await;
            let _ = this.update(cx, |bar, cx| {
                // A stale answer for text the field no longer holds is dropped.
                if bar.field.text != asked {
                    return;
                }
                match found {
                    Ok(found) => {
                        bar.semantic = found.semantic;
                        bar.snippets = found
                            .hits
                            .iter()
                            .filter_map(|h| Some((h.target.issue()?.clone(), h.snippet.as_ref()?.text.clone())))
                            .collect();
                        bar.documents = found
                            .hits
                            .iter()
                            .filter_map(|h| match &h.target {
                                circular_types::api::HitTarget::Document { document, section } => Some(DocumentHit {
                                    document: document.clone(),
                                    section: section.clone(),
                                    snippet: h.snippet.as_ref().map(|s| s.text.clone()),
                                }),
                                circular_types::api::HitTarget::Issue { .. }
                                | circular_types::api::HitTarget::Pull { .. } => None,
                            })
                            .collect();
                        if bar.pulls {
                            bar.pull_hits = Some(found.hits.iter().filter_map(|h| h.target.pull().cloned()).collect());
                            cx.emit(QueryEvent::Changed);
                            return;
                        }
                        bar.results = Some(found.hits.into_iter().filter_map(|h| h.target.issue().cloned()).collect());
                    }
                    Err(e) => {
                        metor_gpui::Toasts::push(StateTone::Failure, format!("Search failed: {e}"), cx);
                    }
                }
                cx.emit(QueryEvent::Changed);
            });
        }));
    }

    /// The documents the search found, as a short list under the bar: each opens at its
    /// section.
    pub fn documents(&self, cx: &App) -> Option<AnyElement> {
        if self.documents.is_empty() || self.results.is_none() {
            return None;
        }
        let theme = theme(cx);
        let replica = &self.workspace.read(cx).replica;
        let rows = self.documents.iter().take(5).enumerate().filter_map(|(ix, hit)| {
            let d = replica.documents.get(&hit.document)?;
            let place = match hit.section.headings.last() {
                Some(h) => format!("{} › {h}", d.spec.title),
                None => d.spec.title.clone(),
            };
            let (id, offset) = (hit.document.clone(), hit.section.offset as usize);
            Some(
                div()
                    .id(("doc-hit", ix))
                    .h(px(26.0))
                    .px(px(8.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .rounded(px(CONTROL_RADIUS))
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.selection_bg))
                    .on_click(move |_, _, cx| crate::app::open_document(id.clone(), Some(offset), cx))
                    .child(Icon::Outline.svg(12.0, theme.text_tertiary))
                    .child(div().flex_none().text_color(theme.text_primary).child(place))
                    .children(hit.snippet.clone().map(|s| {
                        div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_size(px(SMALL)).text_color(theme.text_tertiary).child(s)
                    })),
            )
        });
        Some(div().mx(px(12.0)).mt(px(6.0)).flex().flex_col().children(rows).into_any_element())
    }

    /// The line under the bar, if any: the query's error, or that search only matched words.
    pub fn note(&self, cx: &App) -> Option<(String, gpui::Hsla)> {
        let theme = theme(cx);
        match (&self.error, self.results.is_some() && !self.semantic) {
            (Some(e), _) => Some((e.message.clone(), theme.state_color(StateTone::Failure))),
            (None, true) => Some(("Matching words only: the server has no search model.".into(), theme.text_tertiary)),
            _ => None,
        }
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
            .on_key_down(cx.listener(|bar, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" || event.keystroke.key == "enter" {
                    bar.home.focus(window, cx);
                    cx.stop_propagation();
                    return;
                }
                let before = bar.field.text.clone();
                if bar.field.handle_key_down(event, cx) {
                    if bar.field.text != before {
                        bar.text_field_changed(cx);
                    }
                    cx.notify();
                }
                cx.stop_propagation();
            }))
            .on_click(cx.listener(|bar, _, window, cx| bar.focus.focus(window, cx)))
            .child(Icon::Search.svg(12.0, theme.text_tertiary))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(self.field.input_element(&self.focus, cx.entity().downgrade())),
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
    }
}
