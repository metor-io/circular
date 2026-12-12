//! One issue, shown as the peek over the list or as the issue page (plan 07 §6, D22).
//!
//! Both layouts are this view. It reads the description and field history when it opens,
//! and drops the description again when it closes, since a snapshot holds only issue heads.

use std::rc::Rc;

use chrono::{DateTime, Utc};
use circular_client::Replica;
use circular_types::history::{FieldEvent, FieldSource};
use circular_types::{
    BodyEdit, CreateIssue, IssueId, IssuePatch, IssueState, Predecessor, SetEdit, Slug,
};
use gpui::{
    AnyElement, ClipboardItem, Focusable, Context, Entity, EventEmitter, FocusHandle, IntoElement,
    KeyDownEvent, Render, SharedString, Subscription, Task, Window, div, prelude::*, px,
};
use metor_gpui::{
    Icon, Markdown, Palette, Picker, PickerEvent, PickerItem, StateTone, TextField, TextFieldHost,
    Theme, Toasts, primary_modifier, theme,
};

use crate::platform;
use crate::views::common::{fill, option_color, status_icon};
use crate::views::fields::{Field, FieldOverlay, Values, open_for_issues, value_text};
use crate::views::list::{issue_path, issue_route};
use crate::workspace::WorkspaceState;

/// Where the view is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// A panel over the right of the list.
    Peek,
    /// The issue page.
    Page,
}

/// What the view asks of its host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IssueEvent {
    /// Close the peek.
    Close,
    /// Show the issue page instead of the peek.
    Expand,
}

/// The text being edited. One at a time, so the view hosts one [`TextField`].
enum Editing {
    Title(TextField),
    Body(BodyEditor),
    /// A new sub-issue's title.
    SubIssue(TextField),
}

/// The description editor's state (D23: in one place, for a richer editor to replace).
struct BodyEditor {
    field: TextField,
    /// The prose the edit started from, sent as the base so the server can tell whether GitHub
    /// changed it meanwhile.
    base: String,
    /// GitHub's text after a conflict, shown beside yours to merge by hand.
    theirs: Option<String>,
    /// Esc was pressed once with changes: a second discards them.
    discarding: bool,
    saving: bool,
}

/// What floats over the view.
enum Overlay {
    Field(FieldOverlay),
    /// A picker of issues for a relation.
    Relation(Entity<Picker>),
}

/// An issue's view.
pub struct IssueView {
    workspace: Entity<WorkspaceState>,
    slug: Slug,
    issue: IssueId,
    mode: Mode,
    /// The root's focus, where keys go back to when editing ends.
    home: FocusHandle,
    editing: Option<Editing>,
    edit_focus: FocusHandle,
    history: Vec<FieldEvent>,
    history_error: Option<String>,
    /// The issue's version the history was read at, to read it again after a change.
    history_at: i64,
    overlay: Option<Overlay>,
    _load: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<IssueEvent> for IssueView {}

impl IssueView {
    pub fn new(
        workspace: Entity<WorkspaceState>,
        slug: Slug,
        issue: IssueId,
        mode: Mode,
        home: FocusHandle,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscriptions = vec![
            cx.observe(&workspace, |view, _, cx| view.workspace_changed(cx)),
            cx.on_release({
                let (workspace, issue) = (workspace.clone(), issue.clone());
                move |_, cx| workspace.update(cx, |w, _| w.forget(&issue))
            }),
        ];
        let history_at = workspace
            .read(cx)
            .replica
            .issues
            .get(&issue)
            .map_or(0, |i| i.version);
        let load = Self::load(&workspace, &issue, cx);
        Self {
            workspace,
            slug,
            issue,
            mode,
            home,
            editing: None,
            edit_focus: cx.focus_handle(),
            history: Vec::new(),
            history_error: None,
            history_at,
            overlay: None,
            _load: load,
            _subscriptions: subscriptions,
        }
    }

    fn load(workspace: &Entity<WorkspaceState>, issue: &IssueId, cx: &mut Context<Self>) -> Task<()> {
        let load = workspace.update(cx, |w, cx| w.load_issue(issue, cx));
        cx.spawn(async move |view, cx| {
            let result = load.await;
            let _ = view.update(cx, |view, cx| {
                match result {
                    Ok(history) => {
                        view.history = history;
                        view.history_error = None;
                    }
                    Err(e) => view.history_error = Some(e.to_string()),
                }
                cx.notify();
            });
        })
    }

    pub fn issue(&self) -> &IssueId {
        &self.issue
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// GitHub's description after a save found it changed, while the editor shows it.
    pub fn conflict(&self) -> Option<&str> {
        match &self.editing {
            Some(Editing::Body(e)) => e.theirs.as_deref(),
            _ => None,
        }
    }

    /// Whether a text field in the view is being edited.
    pub fn is_editing(&self) -> bool {
        self.editing.is_some()
    }

    /// Reads the history again when the issue changed, by anyone.
    fn workspace_changed(&mut self, cx: &mut Context<Self>) {
        let version = self
            .workspace
            .read(cx)
            .replica
            .issues
            .get(&self.issue)
            .map_or(0, |i| i.version);
        if version > self.history_at {
            self.history_at = version;
            let (client, ws, issue) = {
                let w = self.workspace.read(cx);
                (w.client.clone(), w.id.clone(), self.issue.clone())
            };
            self._load = cx.spawn(async move |view, cx| {
                let history = client.history(&ws, &issue, None, Some(50)).await;
                let _ = view.update(cx, |view, cx| {
                    if let Ok(h) = history {
                        view.history = h;
                    }
                    cx.notify();
                });
            });
        }
        cx.notify();
    }

    /// Handles a key the root passed on. Returns whether it was the view's.
    pub fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let ks = &event.keystroke;
        if primary_modifier(&ks.modifiers) || ks.modifiers.alt {
            return false;
        }
        let field = match (ks.key.as_str(), ks.modifiers.shift) {
            ("e", false) => {
                self.edit_body(window, cx);
                return true;
            }
            ("escape", _) if self.mode == Mode::Peek => {
                cx.emit(IssueEvent::Close);
                return true;
            }
            ("s", false) => Field::Status,
            ("p", false) => Field::Priority,
            ("a", false) => Field::Assignees,
            ("l", false) => Field::Labels,
            ("c", true) => Field::Cycle,
            ("d", true) => Field::Target,
            ("s", true) => Field::Start,
            _ => return false,
        };
        self.open(field, window, cx);
        true
    }

    fn open(&mut self, field: Field, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.workspace.clone();
        if let Some(o) = open_for_issues(field, &workspace, vec![self.issue.clone()], Self::close, window, cx) {
            self.overlay = Some(Overlay::Field(o));
            cx.notify();
        }
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.overlay = None;
        self.home.focus(window, cx);
        cx.notify();
    }

    fn save(&mut self, patch: IssuePatch, cx: &mut Context<Self>) {
        let issue = self.issue.clone();
        self.workspace.update(cx, |w, cx| w.edit(&issue, patch, cx));
    }

    fn start(&mut self, editing: Editing, window: &mut Window, cx: &mut Context<Self>) {
        self.editing = Some(editing);
        self.edit_focus.focus(window, cx);
        cx.notify();
    }

    fn stop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editing = None;
        self.home.focus(window, cx);
        cx.notify();
    }

    fn edit_title(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let w = self.workspace.read(cx);
        let Some(v) = w.pending.view(&w.replica, &self.issue) else {
            return;
        };
        let mut field = TextField::new("Title", cx);
        fill(&mut field, &v.issue.title);
        self.start(Editing::Title(field), window, cx);
    }

    /// Opens the description editor over the prose, once it has loaded.
    pub fn edit_body(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let w = self.workspace.read(cx);
        let Some(prose) = w.pending.view(&w.replica, &self.issue).and_then(|v| v.prose) else {
            return;
        };
        let mut field = TextField::new("Add a description…", cx).multiline();
        fill(&mut field, &prose);
        let editor = BodyEditor {
            field,
            base: prose,
            theirs: None,
            discarding: false,
            saving: false,
        };
        self.start(Editing::Body(editor), window, cx);
    }

    fn add_sub_issue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let field = TextField::new("Sub-issue title, then Enter", cx);
        self.start(Editing::SubIssue(field), window, cx);
    }

    /// Saves the description with its base, keeping the text when GitHub changed it meanwhile
    /// (plan 05 §4.2).
    fn save_body(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Editing::Body(editor)) = &mut self.editing else {
            return;
        };
        if editor.saving {
            return;
        }
        editor.saving = true;
        let patch = IssuePatch {
            body: Some(BodyEdit {
                base: editor.base.clone(),
                prose: editor.field.text.clone(),
            }),
            ..Default::default()
        };
        let issue = self.issue.clone();
        let save = self.workspace.update(cx, |w, cx| w.save(&issue, patch, cx));
        cx.spawn_in(window, async move |view, cx| {
            let result = save.await;
            let _ = view.update_in(cx, |view, window, cx| {
                let Some(Editing::Body(editor)) = &mut view.editing else {
                    return;
                };
                editor.saving = false;
                match result {
                    Ok(()) => view.stop(window, cx),
                    Err(Some(circular_client::Error::Api { status: 409, error }))
                        if error.details.get("prose").is_some_and(|p| p.is_string()) =>
                    {
                        let theirs = error.details["prose"].as_str().unwrap_or_default().to_owned();
                        editor.base.clone_from(&theirs);
                        editor.theirs = Some(theirs);
                    }
                    Err(Some(e)) => {
                        Toasts::push(StateTone::Failure, format!("Couldn't save: {e}"), cx);
                    }
                    Err(None) => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn create_sub_issue(&mut self, title: String, cx: &mut Context<Self>) {
        let w = self.workspace.read(cx);
        let Some(head) = w.replica.issues.get(&self.issue) else {
            return;
        };
        let create = CreateIssue {
            repo: head.spec.repo.clone(),
            title,
            prose: String::new(),
            patch: IssuePatch {
                parent: Some(Some(self.issue.clone())),
                ..Default::default()
            },
        };
        let task = self.workspace.update(cx, |w, cx| w.create(create, cx));
        cx.spawn(async move |_, cx| {
            if let Err(Some(e)) = task.await {
                cx.update(|cx| Toasts::push(StateTone::Failure, format!("Couldn't create the sub-issue: {e}"), cx));
            }
        })
        .detach();
    }

    fn on_edit_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let ks = &event.keystroke;
        let primary = primary_modifier(&ks.modifiers);
        match (&mut self.editing, ks.key.as_str()) {
            (Some(Editing::Title(f)), "enter") => {
                let title = f.text.trim().to_owned();
                self.stop(window, cx);
                if !title.is_empty() {
                    self.save(
                        IssuePatch {
                            title: Some(title),
                            ..Default::default()
                        },
                        cx,
                    );
                }
            }
            (Some(Editing::SubIssue(f)), "enter") => {
                let title = f.text.trim().to_owned();
                if title.is_empty() {
                    self.stop(window, cx);
                } else {
                    f.clear();
                    self.create_sub_issue(title, cx);
                    cx.notify();
                }
            }
            (Some(Editing::Title(_) | Editing::SubIssue(_)), "escape") => self.stop(window, cx),
            (Some(Editing::Body(_)), "enter") if primary => self.save_body(window, cx),
            (Some(Editing::Body(e)), "escape") => {
                if e.field.text == e.base || e.discarding {
                    self.stop(window, cx);
                } else {
                    e.discarding = true;
                    cx.notify();
                }
            }
            (Some(editing), _) => {
                let field = match editing {
                    Editing::Title(f) | Editing::SubIssue(f) => f,
                    Editing::Body(e) => {
                        e.discarding = false;
                        &mut e.field
                    }
                };
                if field.handle_key_down(event, cx) {
                    cx.notify();
                }
            }
            (None, _) => {}
        }
    }

    /// Opens a picker of issues to add as blocking this one.
    fn add_blocker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let w = self.workspace.read(cx);
        let Some(view) = w.pending.view(&w.replica, &self.issue) else {
            return;
        };
        let mut items: Vec<PickerItem> = w
            .replica
            .issues
            .values()
            .filter(|i| i.id != self.issue && !view.issue.blocked_by.contains(&i.id))
            .filter_map(|i| {
                let path = issue_path(&w.replica, &i.id)?;
                Some(
                    PickerItem::new(i.id.to_string(), i.spec.title.clone())
                        .hint(format!("{}#{}", path.repo, path.number)),
                )
            })
            .collect();
        items.sort_by(|a, b| a.label.cmp(&b.label));
        let picker = cx.new(|cx| Picker::new("Blocked by…", items, cx).width(480.0));
        cx.subscribe_in(&picker, window, |view, _, event: &PickerEvent, window, cx| match event {
            PickerEvent::Picked(id) => {
                view.save(
                    IssuePatch {
                        blocked_by: Some(SetEdit::Change {
                            add: vec![IssueId::from(id.to_string())],
                            remove: Vec::new(),
                        }),
                        ..Default::default()
                    },
                    cx,
                );
                view.close(window, cx);
            }
            PickerEvent::Dismissed => view.close(window, cx),
            _ => {}
        })
        .detach();
        picker.read(cx).focus_handle(cx).focus(window, cx);
        self.overlay = Some(Overlay::Relation(picker));
        cx.notify();
    }

    fn render_header(
        &self,
        path: Option<String>,
        github: Option<String>,
        link: Option<String>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = theme(cx);
        let button = |id: &'static str, label: &'static str| {
            div()
                .id(id)
                .px(px(8.0))
                .h(px(24.0))
                .flex()
                .items_center()
                .rounded(px(4.0))
                .text_size(px(12.0))
                .text_color(theme.text_secondary)
                .cursor_pointer()
                .hover(|s| s.bg(theme.selection_bg).text_color(theme.text_primary))
                .child(label)
        };
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .h(px(40.0))
            .px(px(16.0))
            .border_b_1()
            .border_color(theme.border_primary)
            .child(div().flex_1().text_color(theme.text_tertiary).children(path))
            .child(button("open-github", "Open on GitHub").on_click(move |_, _, _| {
                if let Some(url) = &github {
                    platform::open_tab(url);
                }
            }))
            .child(button("copy-link", "Copy link").on_click(move |_, _, cx| {
                if let Some(link) = &link {
                    cx.write_to_clipboard(ClipboardItem::new_string(link.clone()));
                    Toasts::push(StateTone::Success, "Copied the link", cx);
                }
            }))
            .when(self.mode == Mode::Peek, |row| {
                row.child(
                    button("expand", "Expand")
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(IssueEvent::Expand))),
                )
                .child(
                    div()
                        .id("close-peek")
                        .size(px(24.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(4.0))
                        .cursor_pointer()
                        .hover(|s| s.bg(theme.selection_bg))
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(IssueEvent::Close)))
                        .child(Icon::Close.svg(12.0, theme.text_secondary)),
                )
            })
    }

    fn render_properties(&self, values: &Values, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        let texts: Vec<Option<String>> = {
            let replica = &self.workspace.read(cx).replica;
            Field::ALL.iter().map(|f| value_text(*f, values, replica)).collect()
        };
        let rows = Field::ALL.into_iter().zip(texts).enumerate().map(|(ix, (field, value))| {
            div()
                .id(("property", ix))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .h(px(28.0))
                .px(px(6.0))
                .rounded(px(4.0))
                .cursor_pointer()
                .hover(|s| s.bg(theme.selection_bg))
                .on_click(cx.listener(move |view, _, window, cx| view.open(field, window, cx)))
                .child(div().w(px(90.0)).flex_none().text_color(theme.text_tertiary).child(field.label()))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_color(if value.is_some() { theme.text_primary } else { theme.text_tertiary })
                        .child(value.unwrap_or_else(|| "—".into())),
                )
        });
        div().flex().flex_col().text_size(px(12.0)).children(rows).into_any_element()
    }

    fn render_description(&self, prose: Option<&str>, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        if let Some(Editing::Body(editor)) = &self.editing {
            let hint = if editor.saving {
                "Saving…"
            } else if editor.discarding {
                "Press Esc again to discard your changes"
            } else {
                "⌘Enter to save · Esc to cancel"
            };
            return div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .when_some(editor.theirs.as_ref(), |col, theirs| {
                    col.child(
                        div()
                            .p(px(10.0))
                            .rounded(px(4.0))
                            .border_1()
                            .border_color(theme.state_color(StateTone::Queued))
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_color(theme.state_color(StateTone::Queued))
                                    .child("The description changed on GitHub while you edited. Merge its text into yours, then save again. GitHub's version:"),
                            )
                            .child(Markdown::parse(theirs).render("theirs", cx)),
                    )
                })
                .child(
                    div()
                        .id("body-editor")
                        .min_h(px(160.0))
                        .p(px(10.0))
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(theme.control_active)
                        .bg(theme.bg_secondary)
                        .track_focus(&self.edit_focus)
                        .on_key_down(cx.listener(Self::on_edit_key))
                        .child(editor.field.input_element(&self.edit_focus, cx.entity().downgrade())),
                )
                .child(div().text_size(px(11.0)).text_color(theme.text_tertiary).child(hint))
                .into_any_element();
        }
        let body: AnyElement = match prose {
            None => div().text_color(theme.text_tertiary).child("Loading the description…").into_any_element(),
            Some(p) if p.trim().is_empty() => div()
                .id("empty-description")
                .text_color(theme.text_tertiary)
                .cursor_pointer()
                .on_click(cx.listener(|view, _, window, cx| view.edit_body(window, cx)))
                .child("Add a description…")
                .into_any_element(),
            Some(p) => Markdown::parse(p).render(format!("description-{}", self.issue), cx).into_any_element(),
        };
        div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(body)
            .when(prose.is_some_and(|p| !p.trim().is_empty()), |col| {
                col.child(
                    div()
                        .id("edit-description")
                        .text_size(px(11.0))
                        .text_color(theme.text_tertiary)
                        .cursor_pointer()
                        .hover(|s| s.text_color(theme.text_primary))
                        .on_click(cx.listener(|view, _, window, cx| view.edit_body(window, cx)))
                        .child("Edit description (E)"),
                )
            })
            .into_any_element()
    }

    fn section(title: &str, theme: &Theme) -> gpui::Div {
        div()
            .mt(px(20.0))
            .mb(px(6.0))
            .text_size(px(12.0))
            .text_color(theme.text_secondary)
            .child(title.to_string())
    }

    fn issue_line(&self, ix: usize, id: &IssueId, remove: Option<IssuePatch>, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        let w = self.workspace.read(cx);
        let Some(v) = w.pending.view(&w.replica, id) else {
            return div().into_any_element();
        };
        let ws = w.replica.workspace.as_ref().map(|w| &w.spec);
        let status = v.item.status.as_ref().and_then(|s| ws?.status(s));
        let color = status.map_or(theme.text_tertiary, |s| option_color(&s.color));
        let category = status.map(|s| s.category);
        let key = issue_path(&w.replica, id).map(|p| format!("{}#{}", p.repo, p.number));
        let route = issue_route(&self.slug, &w.replica, id);
        let closed = v.issue.state != IssueState::Open;
        let title = v.issue.title;
        div()
            .id(("issue-line", ix))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .h(px(30.0))
            .px(px(6.0))
            .rounded(px(4.0))
            .cursor_pointer()
            .hover(|s| s.bg(theme.selection_bg))
            .on_click(move |_, _, cx| {
                if let Some(r) = &route {
                    crate::app::navigate(r.clone(), cx);
                }
            })
            .child(status_icon(category, color, 13.0))
            .child(div().flex_none().text_color(theme.text_tertiary).children(key))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_color(if closed { theme.text_secondary } else { theme.text_primary })
                    .child(title),
            )
            .when_some(remove, |row, patch| {
                let patch = Rc::new(patch);
                row.child(
                    div()
                        .id(("remove-relation", ix))
                        .px(px(4.0))
                        .text_color(theme.text_tertiary)
                        .hover(|s| s.text_color(theme.text_primary))
                        .on_click(cx.listener(move |view, _, _, cx| {
                            cx.stop_propagation();
                            view.save((*patch).clone(), cx);
                        }))
                        .child("Remove"),
                )
            })
            .into_any_element()
    }

    fn render_relations(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        let (blocked_by, blocking, predecessors) = {
            let w = self.workspace.read(cx);
            let Some(v) = w.pending.view(&w.replica, &self.issue) else {
                return div().into_any_element();
            };
            let blocking: Vec<IssueId> = w.replica.blocking(&self.issue).cloned().collect();
            let predecessors: Vec<Predecessor> = v.issue.meta.meta().map(|m| m.predecessors).unwrap_or_default();
            (v.issue.blocked_by, blocking, predecessors)
        };
        let mut col = div().flex().flex_col();
        col = col.child(
            Self::section("Relations", &theme).flex().flex_row().gap(px(8.0)).child(
                div()
                    .id("add-blocker")
                    .text_color(theme.text_tertiary)
                    .cursor_pointer()
                    .hover(|s| s.text_color(theme.text_primary))
                    .on_click(cx.listener(|view, _, window, cx| view.add_blocker(window, cx)))
                    .child("+ Blocked by"),
            ),
        );
        for (ix, b) in blocked_by.iter().enumerate() {
            let remove = IssuePatch {
                blocked_by: Some(SetEdit::Change {
                    add: Vec::new(),
                    remove: vec![b.clone()],
                }),
                ..Default::default()
            };
            if ix == 0 {
                col = col.child(div().text_size(px(11.0)).text_color(theme.text_tertiary).child("Blocked by"));
            }
            col = col.child(self.issue_line(100 + ix, b, Some(remove), cx));
        }
        for (n, b) in blocking.iter().enumerate() {
            if n == 0 {
                col = col.child(div().text_size(px(11.0)).text_color(theme.text_tertiary).child("Blocking"));
            }
            col = col.child(self.issue_line(200 + n, b, None, cx));
        }
        for (n, p) in predecessors.iter().enumerate() {
            let rest: Vec<Predecessor> = predecessors.iter().filter(|q| *q != p).cloned().collect();
            let lag = match p.lag_days {
                0 => String::new(),
                d if d > 0 => format!(" +{d}d"),
                d => format!(" {d}d"),
            };
            let theme = theme.clone();
            col = col.child(
                div()
                    .id(("predecessor", n))
                    .flex()
                    .flex_row()
                    .gap(px(8.0))
                    .h(px(28.0))
                    .items_center()
                    .px(px(6.0))
                    .child(div().text_color(theme.text_tertiary).child(format!("After ({}{lag})", p.kind.as_str().to_uppercase())))
                    .child(div().flex_1().child(p.issue.to_string()))
                    .child(
                        div()
                            .id(("remove-predecessor", n))
                            .text_color(theme.text_tertiary)
                            .cursor_pointer()
                            .hover(|s| s.text_color(theme.text_primary))
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.save(
                                    IssuePatch {
                                        predecessors: Some(rest.clone()),
                                        ..Default::default()
                                    },
                                    cx,
                                );
                            }))
                            .child("Remove"),
                    ),
            );
        }
        if blocked_by.is_empty() && blocking.is_empty() && predecessors.is_empty() {
            col = col.child(div().text_size(px(12.0)).text_color(theme.text_tertiary).child("None."));
        }
        col.into_any_element()
    }

    fn render_sub_issues(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        let (subs, done) = {
            let w = self.workspace.read(cx);
            let subs: Vec<IssueId> = w
                .replica
                .issues
                .get(&self.issue)
                .map(|i| i.spec.sub_issues.clone())
                .unwrap_or_default();
            let done = subs
                .iter()
                .filter(|s| w.replica.issues.get(*s).is_some_and(|i| i.spec.state != IssueState::Open))
                .count();
            (subs, done)
        };
        let title = if subs.is_empty() {
            "Sub-issues".to_string()
        } else {
            format!("Sub-issues  {done}/{}", subs.len())
        };
        let mut col = div().flex().flex_col().child(Self::section(&title, &theme));
        for (n, s) in subs.iter().enumerate() {
            col = col.child(self.issue_line(n, s, None, cx));
        }
        if let Some(Editing::SubIssue(field)) = &self.editing {
            col = col.child(
                div()
                    .id("sub-issue-field")
                    .h(px(30.0))
                    .px(px(8.0))
                    .flex()
                    .items_center()
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(theme.control_active)
                    .track_focus(&self.edit_focus)
                    .on_key_down(cx.listener(Self::on_edit_key))
                    .child(field.input_element(&self.edit_focus, cx.entity().downgrade())),
            );
        } else {
            col = col.child(
                div()
                    .id("add-sub-issue")
                    .h(px(28.0))
                    .px(px(6.0))
                    .flex()
                    .items_center()
                    .text_size(px(12.0))
                    .text_color(theme.text_tertiary)
                    .cursor_pointer()
                    .hover(|s| s.text_color(theme.text_primary))
                    .on_click(cx.listener(|view, _, window, cx| view.add_sub_issue(window, cx)))
                    .child("+ Add sub-issue"),
            );
        }
        col.into_any_element()
    }

    fn render_activity(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        let replica = &self.workspace.read(cx).replica;
        let mut col = div().flex().flex_col().gap(px(4.0)).child(Self::section("Activity", &theme));
        if let Some(e) = &self.history_error {
            col = col.child(div().text_size(px(12.0)).text_color(theme.state_color(StateTone::Failure)).child(format!("Couldn't read the history: {e}")));
        }
        let now = platform::now();
        for e in self.history.iter().filter(|e| e.field != "position") {
            let who = e
                .actor
                .as_ref()
                .and_then(|u| replica.users.get(u))
                .map_or("GitHub".to_string(), |u| u.spec.login.clone());
            let what = describe(e, replica);
            let source = match e.source {
                FieldSource::Circular => "in Circular",
                _ => "on GitHub",
            };
            col = col.child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(6.0))
                    .text_size(px(12.0))
                    .child(div().text_color(theme.text_primary).child(who))
                    .child(div().flex_1().min_w_0().text_color(theme.text_secondary).child(what))
                    .child(
                        div()
                            .flex_none()
                            .text_color(theme.text_tertiary)
                            .child(format!("{source} · {}", ago(e.github_at.unwrap_or(e.observed_at), now))),
                    ),
            );
        }
        if self.history.is_empty() && self.history_error.is_none() {
            col = col.child(div().text_size(px(12.0)).text_color(theme.text_tertiary).child("No changes yet."));
        }
        col.into_any_element()
    }
}

/// "set status to Todo" and the like, for one field change.
fn describe(e: &FieldEvent, replica: &Replica) -> String {
    let field = e.field.replace('_', " ");
    let value = e.new.as_ref().and_then(|v| match v {
        serde_json::Value::String(s) if e.field == "status" => replica
            .workspace
            .as_ref()
            .and_then(|w| w.spec.statuses.iter().find(|o| o.id.as_ref() == s.as_str()))
            .map(|o| o.name.clone()),
        serde_json::Value::String(s) if s.len() <= 40 && e.field != "body" => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Bool(b) => Some(b.to_string()),
        _ => None,
    });
    match (e.new.as_ref(), value) {
        (None | Some(serde_json::Value::Null), _) => format!("cleared {field}"),
        (_, Some(v)) => format!("set {field} to {v}"),
        _ => format!("changed {field}"),
    }
}

/// "3m ago", "2h ago", "5d ago", or the date past a month.
pub fn ago(at: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let s = (now - at).num_seconds().max(0);
    match s {
        0..60 => "just now".into(),
        60..3600 => format!("{}m ago", s / 60),
        3600..86_400 => format!("{}h ago", s / 3600),
        86_400..2_592_000 => format!("{}d ago", s / 86_400),
        _ => at.format("%b %-d, %Y").to_string(),
    }
}

impl TextFieldHost for IssueView {
    fn text_field(&mut self) -> Option<&mut TextField> {
        match self.editing.as_mut()? {
            Editing::Title(f) | Editing::SubIssue(f) => Some(f),
            Editing::Body(e) => Some(&mut e.field),
        }
    }

    fn text_field_changed(&mut self, cx: &mut Context<Self>) {
        cx.notify();
    }
}

impl Render for IssueView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let w = self.workspace.read(cx);
        let Some(view) = w.pending.view(&w.replica, &self.issue) else {
            return div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(theme.text_tertiary)
                .child("This issue is no longer in the workspace.")
                .into_any_element();
        };
        let values = Values::of(&w.replica, &w.pending, &self.issue).unwrap_or_default();
        let path = issue_path(&w.replica, &self.issue);
        let key = path.as_ref().map(|p| format!("{}/{}#{}", p.owner, p.repo, p.number));
        let github = path
            .as_ref()
            .map(|p| format!("https://github.com/{}/{}/issues/{}", p.owner, p.repo, p.number));
        let link = issue_route(&self.slug, &w.replica, &self.issue).map(|r| format!("{}{r}", platform::origin()));
        let invalid_meta = matches!(view.issue.meta, circular_types::MetaState::Invalid { .. });
        let closed = view.issue.state != IssueState::Open;
        let prose = view.prose;
        let issue_title = view.issue.title;
        let title: AnyElement = match &self.editing {
            Some(Editing::Title(field)) => div()
                .id("title-editor")
                .px(px(6.0))
                .py(px(4.0))
                .rounded(px(4.0))
                .border_1()
                .border_color(theme.control_active)
                .text_size(px(20.0))
                .track_focus(&self.edit_focus)
                .on_key_down(cx.listener(Self::on_edit_key))
                .child(field.input_element(&self.edit_focus, cx.entity().downgrade()))
                .into_any_element(),
            _ => div()
                .id("title")
                .text_size(px(20.0))
                .text_color(theme.text_primary)
                .cursor_text()
                .on_click(cx.listener(|view, _, window, cx| view.edit_title(window, cx)))
                .child(SharedString::from(issue_title))
                .into_any_element(),
        };
        let properties = self.render_properties(&values, cx);
        let description = self.render_description(prose.as_deref(), cx);
        let sub_issues = self.render_sub_issues(cx);
        let relations = self.render_relations(cx);
        let activity = self.render_activity(cx);
        let main = div()
            .id("issue-main")
            .flex_1()
            .min_w_0()
            .overflow_y_scroll()
            .p(px(20.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(title)
            .when(closed, |col| {
                col.child(div().text_size(px(12.0)).text_color(theme.text_tertiary).child("Closed"))
            })
            .when(invalid_meta, |col| {
                col.child(
                    div()
                        .text_size(px(12.0))
                        .text_color(theme.state_color(StateTone::Queued))
                        .child("This issue's Circular metadata block doesn't parse. Fix it on GitHub, or edit a relation here to replace it."),
                )
            })
            .when(self.mode == Mode::Peek, |col| col.child(properties).child(div().h(px(12.0))))
            .child(description)
            .child(sub_issues)
            .child(relations)
            .child(activity);
        let body = if self.mode == Mode::Page {
            let properties = self.render_properties(&values, cx);
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_row()
                .child(main)
                .child(
                    div()
                        .w(px(260.0))
                        .flex_none()
                        .border_l_1()
                        .border_color(theme.border_primary)
                        .p(px(12.0))
                        .child(properties),
                )
        } else {
            div().flex_1().min_h_0().flex().flex_col().child(main)
        };
        let overlay = match &self.overlay {
            Some(Overlay::Field(o)) => Some(o.render(cx)),
            Some(Overlay::Relation(p)) => Some(Palette::new(p.clone()).into_any_element()),
            None => None,
        };
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.bg_primary)
            .child(self.render_header(key, github, link, cx))
            .child(body)
            .children(overlay)
            .into_any_element()
    }
}
