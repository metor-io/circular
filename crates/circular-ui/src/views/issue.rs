//! One issue, shown as the peek popup over the list or as the issue page (plan 07 §6, D22,
//! D101). Both lay it out as Linear does: the title, description, sub-issues, relations and
//! activity in a main column, and the properties in a column on the right that folds away.
//!
//! Both layouts are this view. It reads the description and field history when it opens,
//! and drops the description again when it closes, since a snapshot holds only issue heads.

use std::rc::Rc;

use chrono::{DateTime, Utc};
use circular_client::Replica;
use circular_types::history::{FieldEvent, FieldSource};
use circular_types::{
    BodyEdit, IssueId, IssuePatch, IssueState, Predecessor, SetEdit, Slug,
};
use gpui::{
    AnyElement, ClickEvent, ClipboardItem, Context, Entity, EntityId, Pixels, Point, EventEmitter, FocusHandle, IntoElement,
    KeyDownEvent, Render, SharedString, Subscription, Task, Window, div, prelude::*, px,
};
use metor_gpui::{
    Avatar, CONTROL_RADIUS, Editor, Icon, Markdown, StateTone,
    TextField, TextFieldHost, Theme, Toasts, TooltipText, primary_modifier, theme,
};

use crate::views::common::{HEADING, PROSE, SMALL, TEXT, TITLE, TITLE_LINE};
use crate::keys::{self, Action};
use crate::platform;
use crate::route::{IssuePath, Route};
use crate::settings::Settings;
use crate::views::common::{fill, icon_action, release_outside, label_pill, option_color, priority_icon, status_icon};
use crate::views::create::{Closed, CreateModal};
use crate::views::fields::{Field, Values, open_for_issues, value_text};
use crate::views::menu::{self, Choice, Kind, Overlay, Pick};
use crate::views::list::{issue_path, issue_route};
use crate::workspace::WorkspaceState;

/// Where the view is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// A popup over the list (D101).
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
}

/// The description editor's state (D23: in one place, for a richer editor to replace).
struct BodyEditor {
    editor: Editor,
    /// The prose the edit started from, sent as the base so the server can tell whether GitHub
    /// changed it meanwhile.
    base: String,
    /// GitHub's text after a conflict, shown beside yours to merge by hand.
    theirs: Option<String>,
}

/// What floats over the view.
/// An issue's view.
pub struct IssueView {
    workspace: Entity<WorkspaceState>,
    slug: Slug,
    issue: IssueId,
    mode: Mode,
    /// The root's focus, where keys go back to when editing ends.
    home: FocusHandle,
    editing: Option<Editing>,
    /// The description while nobody edits it: the same layout the editor draws (D123).
    reader: Editor,
    edit_focus: FocusHandle,
    /// Saves the edit when the editor loses focus, while one is open.
    blur: Option<Subscription>,
    /// The sub-issue composer, while open: the create draft drawn inline.
    composer: Option<Entity<CreateModal>>,
    history: Vec<FieldEvent>,
    history_error: Option<String>,
    /// The issue's version the history was read at, to read it again after a change.
    history_at: i64,
    overlay: Option<Overlay>,
    /// The properties column sliding open or shut.
    properties: crate::views::common::Ease,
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
            reader: Editor::new("Add description…", cx).with_scale(PROSE),
            edit_focus: cx.focus_handle(),
            blur: None,
            composer: None,
            history: Vec::new(),
            history_error: None,
            history_at,
            overlay: None,
            properties: Default::default(),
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

    /// The sub-issue composer, while open.
    pub fn composer(&self) -> Option<&Entity<CreateModal>> {
        self.composer.as_ref()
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
        keys::action(keys::Scope::Issue, &event.keystroke).is_some_and(|a| self.act(a, window, cx))
    }

    /// Does `action`, from a key or the palette. Returns whether the view could.
    pub fn act(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match action {
            Action::EditDescription => self.edit_body(window, cx),
            Action::Close if self.mode == Mode::Peek => cx.emit(IssueEvent::Close),
            Action::Edit(field) => self.open(field, None, window, cx),
            _ => return false,
        }
        true
    }

    /// Opens "Add to chart…" for this issue.
    pub fn open_add_to_chart(&mut self, at: Option<Point<Pixels>>, window: &mut Window, cx: &mut Context<Self>) {
        let issues = vec![self.issue.clone()];
        if let Some(o) = crate::views::timeline::open_add_to_chart(&self.workspace.clone(), issues, at, Self::close, window, cx) {
            self.overlay = Some(o);
            cx.notify();
        }
    }

    /// Opens the picker for `field`: at `at` when a click opened it, otherwise centered.
    pub fn open(&mut self, field: Field, at: Option<Point<Pixels>>, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.workspace.clone();
        if let Some(o) = open_for_issues(field, &workspace, vec![self.issue.clone()], at, Self::close, window, cx) {
            self.overlay = Some(o);
            cx.notify();
        }
    }

    fn close(&mut self, id: EntityId, _window: &mut Window, cx: &mut Context<Self>) {
        if Overlay::is(&self.overlay, id) {
            self.overlay = None;
            cx.notify();
        }
    }

    fn save(&mut self, patch: IssuePatch, cx: &mut Context<Self>) {
        let issue = self.issue.clone();
        self.workspace.update(cx, |w, cx| w.edit(&issue, patch, cx));
    }

    fn start(&mut self, editing: Editing, window: &mut Window, cx: &mut Context<Self>) {
        self.editing = Some(editing);
        self.edit_focus.focus(window, cx);
        // As Linear: leaving an editor keeps what was typed.
        self.blur = Some(cx.on_blur(&self.edit_focus, window, |view, window, cx| view.commit(window, cx)));
        cx.notify();
    }

    fn stop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editing = None;
        self.blur = None;
        self.home.focus(window, cx);
        cx.notify();
    }

    fn edit_title(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let w = self.workspace.read(cx);
        let Some(v) = w.pending.view(&w.replica, &self.issue) else {
            return;
        };
        // Multiline so a long title wraps as it does when shown; Enter still saves it.
        let mut field = TextField::new("Title", cx).font_size(px(TITLE)).multiline();
        fill(&mut field, &v.issue.title);
        self.start(Editing::Title(field), window, cx);
    }

    /// Opens the description editor over the prose, once it has loaded, with the cursor at
    /// the end.
    pub fn edit_body(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.edit_body_at(None, window, cx);
    }

    /// Opens the description editor with the cursor at `at`, where the idle description was
    /// pressed, or at the end.
    fn edit_body_at(&mut self, at: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let w = self.workspace.read(cx);
        let Some(prose) = w.pending.view(&w.replica, &self.issue).and_then(|v| v.prose) else {
            return;
        };
        let editor = BodyEditor {
            editor: Self::body_editor(&prose, at, cx),
            base: prose,
            theirs: None,
        };
        self.start(Editing::Body(editor), window, cx);
    }

    /// An editor over `text` with the cursor at `at`, or at the end.
    fn body_editor(text: &str, at: Option<usize>, cx: &gpui::App) -> Editor {
        let mut editor = Editor::new("Add description…", cx).with_scale(PROSE);
        editor.field.set_text(text);
        let at = at.unwrap_or(text.len()).min(text.len());
        editor.field.press(at, 1, false);
        editor.field.release();
        editor
    }

    /// A press on the idle description: a task's box toggles and saves at once, and anywhere
    /// else starts editing there.
    fn press_description(&mut self, offset: usize, click_count: usize, window: &mut Window, cx: &mut Context<Self>) {
        let task = self.reader.highlight().task_at(offset).filter(|_| click_count == 1).cloned();
        let Some(task) = task else {
            self.edit_body_at(Some(offset), window, cx);
            return;
        };
        let base = self.reader.field.text.clone();
        let (range, with) = task.toggle();
        let mut prose = base.clone();
        prose.replace_range(range, with);
        self.save(
            IssuePatch {
                body: Some(BodyEdit { base, prose }),
                ..Default::default()
            },
            cx,
        );
    }

    /// Opens the sub-issue composer, in the parent's repo.
    pub fn add_sub_issue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.composer.is_some() {
            return;
        }
        let repo = self.workspace.read(cx).replica.issues.get(&self.issue).map(|i| i.spec.repo.clone());
        let values = Values {
            repo,
            ..Values::default()
        };
        let (workspace, parent) = (self.workspace.clone(), self.issue.clone());
        let composer = cx.new(|cx| CreateModal::new(workspace, values, Some(parent), window, cx).inline());
        cx.subscribe_in(&composer, window, |view, _, _: &Closed, window, cx| {
            view.composer = None;
            view.home.focus(window, cx);
            cx.notify();
        })
        .detach();
        self.composer = Some(composer);
        cx.notify();
    }

    /// Saves the description with its base (plan 05 §4.2). It closes at once and shows the new
    /// text through the overlay (D103); if GitHub changed it meanwhile, the editor opens again
    /// with your text, GitHub's beside it to merge.
    fn save_body(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Editing::Body(editor)) = &self.editing else {
            return;
        };
        let mine = editor.editor.field.text.clone();
        let patch = IssuePatch {
            body: Some(BodyEdit {
                base: editor.base.clone(),
                prose: mine.clone(),
            }),
            ..Default::default()
        };
        let issue = self.issue.clone();
        let save = self.workspace.update(cx, |w, cx| w.save(&issue, patch, cx));
        self.stop(window, cx);
        cx.spawn_in(window, async move |view, cx| {
            let result = save.await;
            let _ = view.update_in(cx, |view, window, cx| match result {
                Ok(()) | Err(None) => {}
                Err(Some(circular_client::Error::Api { status: 409, error }))
                    if error.details.get("prose").is_some_and(|p| p.is_string()) =>
                {
                    let theirs = error.details["prose"].as_str().unwrap_or_default().to_owned();
                    Toasts::push(StateTone::Queued, "The description changed on GitHub: merge and save again", cx);
                    let editor = BodyEditor {
                        editor: Self::body_editor(&mine, None, cx),
                        base: theirs.clone(),
                        theirs: Some(theirs),
                                            };
                    view.start(Editing::Body(editor), window, cx);
                }
                Err(Some(e)) => {
                    Toasts::push(StateTone::Failure, format!("Couldn't save the description: {e}"), cx);
                }
            });
        })
        .detach();
    }

    /// Ends the edit, saving what changed: a blank title is left as it was.
    fn commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match &self.editing {
            Some(Editing::Title(f)) => {
                let title = f.text.replace('\n', " ").trim().to_owned();
                let w = self.workspace.read(cx);
                let old = w.pending.view(&w.replica, &self.issue).map(|v| v.issue.title.clone());
                self.stop(window, cx);
                if !title.is_empty() && old.as_deref() != Some(title.as_str()) {
                    self.save(
                        IssuePatch {
                            title: Some(title),
                            ..Default::default()
                        },
                        cx,
                    );
                }
            }
            Some(Editing::Body(e)) if e.editor.field.text == e.base && e.theirs.is_none() => self.stop(window, cx),
            Some(Editing::Body(_)) => self.save_body(window, cx),
            None => {}
        }
    }

    fn on_edit_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let ks = &event.keystroke;
        let primary = primary_modifier(&ks.modifiers);
        match (&mut self.editing, ks.key.as_str()) {
            (Some(Editing::Title(_)), "enter") => self.commit(window, cx),
            (Some(Editing::Title(_)), "escape") => self.stop(window, cx),
            (Some(Editing::Body(_)), "enter" | "s") if primary => self.commit(window, cx),
            (Some(Editing::Body(_)), "escape") => self.commit(window, cx),
            (Some(Editing::Title(field)), _) => {
                if field.handle_key_down(event, cx) {
                    cx.notify();
                }
            }
            (Some(Editing::Body(e)), _) => {
                if e.editor.handle_key_down(event, cx) {
                    cx.notify();
                }
            }
            (None, _) => {}
        }
    }

    /// Opens a picker of issues to add as blocking this one.
    fn add_blocker(&mut self, at: Option<Point<Pixels>>, window: &mut Window, cx: &mut Context<Self>) {
        let w = self.workspace.read(cx);
        let Some(view) = w.pending.view(&w.replica, &self.issue) else {
            return;
        };
        let mut items: Vec<Choice> = w
            .replica
            .issues
            .values()
            .filter(|i| i.id != self.issue && !view.issue.blocked_by.contains(&i.id))
            .filter_map(|i| {
                let path = issue_path(&w.replica, &i.id)?;
                Some(
                    Choice::new(i.id.to_string(), i.spec.title.clone())
                        .hint(format!("{}#{}", path.repo, path.number)),
                )
            })
            .collect();
        items.sort_by(|a, b| a.label.cmp(&b.label));
        let on_pick = |view: &mut Self, pick: Pick, _: &mut Window, cx: &mut Context<Self>| {
            let Pick::Chose(id) = pick else {
                return;
            };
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
        };
        let menu = menu::open(items, menu::Spec { kind: Kind::One, placeholder: "Blocked by…", at }, on_pick, Self::close, window, cx);
        self.overlay = Some(Overlay::Menu(menu));
        cx.notify();
    }

    /// The bar over the view: where the issue is, then its actions as icons. The page names
    /// its place under Issues; the peek names the issue and can grow into the page or close.
    fn render_header(
        &self,
        path: Option<IssuePath>,
        title: String,
        github: Option<String>,
        link: Option<String>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = theme(cx);
        let collapsed = Settings::get(cx).properties_collapsed;
        let key = path.as_ref().map(|p| format!("{}#{}", p.repo, p.number));
        let place = match self.mode {
            Mode::Page => {
                let slug = self.slug.clone();
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .min_w_0()
                    .child(
                        div()
                            .id("crumb-issues")
                            .flex_none()
                            .text_color(theme.text_secondary)
                            .cursor_pointer()
                            .hover(|s| s.text_color(theme.text_primary))
                            .on_click(move |_, _, cx| crate::app::navigate(Route::issues(slug.clone()), cx))
                            .child("Issues"),
                    )
                    .child(div().flex_none().text_color(theme.text_tertiary).child("›"))
                    .child(div().flex_none().text_color(theme.text_primary).children(key))
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_color(theme.text_secondary)
                            .child(title),
                    )
            }
            Mode::Peek => div()
                .text_color(theme.text_secondary)
                .children(path.map(|p| format!("{}/{}#{}", p.owner, p.repo, p.number))),
        };
        div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .h(px(44.0))
            .px(px(16.0))
            .border_b_1()
            .border_color(theme.border_primary)
            .child(place.flex_1().min_w_0().text_size(px(TEXT)))
            .child(
                div()
                    .id("open-github")
                    .flex_none()
                    .px(px(8.0))
                    .h(px(22.0))
                    .flex()
                    .items_center()
                    .rounded(px(4.0))
                    .text_size(px(SMALL))
                    .text_color(theme.text_secondary)
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.selection_bg).text_color(theme.text_primary))
                    .on_click(move |_, _, _| {
                        if let Some(url) = &github {
                            platform::open_tab(url);
                        }
                    })
                    .child("GitHub"),
            )
            .child(icon_action("copy-link", Icon::Link, "Copy link", cx).on_click(move |_, _, cx| {
                if let Some(link) = &link {
                    cx.write_to_clipboard(ClipboardItem::new_string(link.clone()));
                    Toasts::push(StateTone::Success, "Copied the link", cx);
                }
            }))
            .child(
                icon_action(
                    "toggle-properties",
                    Icon::RightSideBar,
                    if collapsed { "Show properties" } else { "Hide properties" },
                    cx,
                )
                .on_click(|_, _, cx| Settings::update(cx, |s| s.properties_collapsed = !s.properties_collapsed)),
            )
            .when(self.mode == Mode::Peek, |row| {
                row.child(
                    icon_action("expand", Icon::Maximize, "Open as a page (Enter)", cx)
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(IssueEvent::Expand))),
                )
                .child(
                    icon_action("close-peek", Icon::Close, "Close (Esc)", cx)
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(IssueEvent::Close))),
                )
            })
    }

    /// The properties column, as Linear lays it out: each property its icon and value, or what
    /// setting it would do, and the labels as pills under their own heading.
    fn render_properties(&self, values: &Values, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        let w = self.workspace.read(cx);
        let replica = &w.replica;
        let ws = replica.workspace.as_ref().map(|w| &w.spec);
        let status = values
            .status
            .as_ref()
            .and_then(|s| ws?.status(s))
            .map(|s| (s.category, option_color(&s.color)));
        let assignees: Vec<(String, String)> = values
            .assignees
            .iter()
            .filter_map(|u| replica.users.get(u))
            .map(|u| (u.spec.login.clone(), u.spec.avatar_url.clone()))
            .collect();
        let labels: Vec<AnyElement> = values
            .labels
            .iter()
            .filter_map(|l| replica.labels.get(l))
            .map(|l| label_pill(&l.spec.name, &l.spec.color, cx).into_any_element())
            .collect();
        let texts: Vec<(Field, Option<String>)> =
            Field::ALL.iter().map(|f| (*f, value_text(*f, values, replica))).collect();
        let icon_box = || div().flex_none().w(px(16.0)).flex().items_center().justify_center();
        let row = |field: Field, lead: AnyElement, text: Option<String>, cx: &mut Context<Self>| {
            let set = text.is_some();
            div()
                .id(SharedString::from(format!("property-{}", field.label())))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .h(px(30.0))
                .px(px(8.0))
                .rounded(px(CONTROL_RADIUS))
                .cursor_pointer()
                .hover(|s| s.bg(theme.selection_bg))
                .tooltip(move |_, cx| TooltipText::build(field.label().into(), cx))
                .on_click(cx.listener(move |view, e: &ClickEvent, window, cx| view.open(field, Some(e.position()), window, cx)))
                .child(lead)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_color(if set { theme.text_primary } else { theme.text_tertiary })
                        .child(text.unwrap_or_else(|| unset(field).to_string())),
                )
        };
        let mut properties = div().flex().flex_col().child(heading("Properties", &theme));
        for (field, text) in texts {
            let lead = match field {
                Field::Labels => continue,
                Field::Status => status_icon(
                    status.map(|(c, _)| c),
                    status.map_or(theme.text_tertiary, |(_, color)| color),
                    14.0,
                )
                .into_any_element(),
                Field::Priority => priority_icon(values.priority, &theme).into_any_element(),
                Field::Assignees => match assignees.first() {
                    Some((login, url)) => Avatar::new(login.clone()).url(url.clone()).size(16.0).into_any_element(),
                    None => Icon::Entity.svg(13.0, theme.text_tertiary).into_any_element(),
                },
                Field::Estimate => Icon::Gauge.svg(13.0, theme.text_tertiary).into_any_element(),
                Field::Cycle => Icon::Loop.svg(13.0, theme.text_tertiary).into_any_element(),
                Field::Start => Icon::JumpToStart.svg(13.0, theme.text_tertiary).into_any_element(),
                Field::Target => Icon::JumpToEnd.svg(13.0, theme.text_tertiary).into_any_element(),
            };
            properties = properties.child(row(field, icon_box().child(lead).into_any_element(), text, cx));
        }
        let labels = div()
            .flex()
            .flex_col()
            .mt(px(16.0))
            .child(heading("Labels", &theme))
            .when(!labels.is_empty(), |col| {
                col.child(div().flex().flex_row().flex_wrap().gap(px(4.0)).px(px(8.0)).pb(px(4.0)).children(labels))
            })
            .child(row(
                Field::Labels,
                icon_box().child(Icon::Label.svg(13.0, theme.text_tertiary)).into_any_element(),
                None,
                cx,
            ));
        div()
            .flex()
            .flex_col()
            .text_size(px(TEXT))
            .child(properties)
            .child(labels)
            .into_any_element()
    }

    fn render_description(&self, prose: Option<&str>, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        if let Some(Editing::Body(editor)) = &self.editing {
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
                // Edited in place, as Linear: the text stays where it was read, as Markdown source.
                .child(
                    release_outside(div(), &self.edit_focus)
                        .id("body-editor")
                        .cursor_text()
                        .track_focus(&self.edit_focus)
                        .on_key_down(cx.listener(Self::on_edit_key))
                        .child(editor.editor.input_element(&self.edit_focus, cx.entity().downgrade())),
                )
                .into_any_element();
        }
        if prose.is_none() {
            return div().text_color(theme.text_tertiary).child("Loading the description…").into_any_element();
        }
        // A press anywhere in the prose edits it there (E does too), in the same layout.
        let view = cx.entity().downgrade();
        div()
            .id("description")
            .child(self.reader.idle_element(move |offset, event, window, cx| {
                let clicks = event.click_count;
                let _ = view.update(cx, |view, cx| view.press_description(offset, clicks, window, cx));
            }))
            .into_any_element()
    }

    fn section(title: &str, theme: &Theme) -> gpui::Div {
        div()
            .mt(px(8.0))
            .mb(px(4.0))
            .text_size(px(TEXT))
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
        let any = !(blocked_by.is_empty() && blocking.is_empty() && predecessors.is_empty());
        let mut col = div().flex().flex_col().when(any, |col| col.child(Self::section("Relations", &theme)));
        for (ix, b) in blocked_by.iter().enumerate() {
            let remove = IssuePatch {
                blocked_by: Some(SetEdit::Change {
                    add: Vec::new(),
                    remove: vec![b.clone()],
                }),
                ..Default::default()
            };
            if ix == 0 {
                col = col.child(div().text_size(px(SMALL)).text_color(theme.text_tertiary).child("Blocked by"));
            }
            col = col.child(self.issue_line(100 + ix, b, Some(remove), cx));
        }
        for (n, b) in blocking.iter().enumerate() {
            if n == 0 {
                col = col.child(div().text_size(px(SMALL)).text_color(theme.text_tertiary).child("Blocking"));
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
        col = col.child(
            add_button("add-blocker", "Add blocked by", &theme)
                .on_click(cx.listener(|view, e: &ClickEvent, window, cx| view.add_blocker(Some(e.position()), window, cx))),
        );
        col.into_any_element()
    }

    fn render_sub_issues(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        let (subs, done) = {
            let w = self.workspace.read(cx);
            let mut subs: Vec<IssueId> = w
                .replica
                .issues
                .get(&self.issue)
                .map(|i| i.spec.sub_issues.clone())
                .unwrap_or_default();
            // Sub-issues being created show at once (D103).
            subs.extend(
                w.pending
                    .drafts()
                    .filter(|(_, i, _)| i.parent.as_ref() == Some(&self.issue))
                    .map(|(id, _, _)| id.clone()),
            );
            let done = subs
                .iter()
                .filter(|s| w.replica.issues.get(*s).is_some_and(|i| i.spec.state != IssueState::Open))
                .count();
            (subs, done)
        };
        let mut col = div()
            .flex()
            .flex_col()
            .when(!subs.is_empty(), |col| {
                col.child(Self::section(&format!("Sub-issues  {done}/{}", subs.len()), &theme))
            });
        for (n, s) in subs.iter().enumerate() {
            col = col.child(self.issue_line(n, s, None, cx));
        }
        if let Some(composer) = &self.composer {
            col = col.child(composer.clone());
        } else {
            col = col.child(
                add_button("add-sub-issue", "Add sub-issues", &theme)
                    .on_click(cx.listener(|view, _, window, cx| view.add_sub_issue(window, cx))),
            );
        }
        col.into_any_element()
    }

    fn render_activity(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        let replica = &self.workspace.read(cx).replica;
        let mut col = div().flex().flex_col().gap(px(6.0)).child(
            div().mt(px(8.0)).mb(px(4.0)).text_size(px(HEADING)).text_color(theme.text_primary).child("Activity"),
        );
        if let Some(e) = &self.history_error {
            col = col.child(div().text_size(px(TEXT)).text_color(theme.state_color(StateTone::Failure)).child(format!("Couldn't read the history: {e}")));
        }
        for e in self.history.iter().filter(|e| e.field != "position") {
            let actor = e.actor.as_ref().and_then(|u| replica.users.get(u));
            let who = actor.map_or("GitHub".to_string(), |u| u.spec.login.clone());
            let avatar = Avatar::new(who.clone())
                .when_some(actor, |a, u| a.url(u.spec.avatar_url.clone()))
                .size(16.0);
            let what = describe(e, replica);
            let source = match e.source {
                FieldSource::Circular => "in Circular",
                _ => "on GitHub",
            };
            col = col.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .text_size(px(TEXT))
                    .child(avatar)
                    .child(div().text_color(theme.text_primary).child(who))
                    .child(div().flex_1().min_w_0().text_color(theme.text_secondary).child(what))
                    .child(
                        div()
                            .flex_none()
                            .text_color(theme.text_tertiary)
                            .child(format!("{source} · {}", crate::views::account::AccountPage::when(e.github_at.unwrap_or(e.observed_at), cx))),
                    ),
            );
        }
        if self.history.is_empty() && self.history_error.is_none() {
            col = col.child(div().text_size(px(TEXT)).text_color(theme.text_tertiary).child("No changes yet."));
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
            Editing::Title(f) => Some(f),
            Editing::Body(e) => Some(&mut e.editor.field),
        }
    }

    fn text_field_changed(&mut self, cx: &mut Context<Self>) {
        cx.notify();
    }
}

impl Render for IssueView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
        let github = path
            .as_ref()
            .map(|p| format!("https://github.com/{}/{}/issues/{}", p.owner, p.repo, p.number));
        let link = issue_route(&self.slug, &w.replica, &self.issue).map(|r| format!("{}{r}", platform::origin()));
        let invalid_meta = matches!(view.issue.meta, circular_types::MetaState::Invalid { .. });
        let closed = view.issue.state != IssueState::Open;
        let prose = view.prose;
        let issue_title = view.issue.title;
        let title: AnyElement = match &self.editing {
            // Edited in place, as the description is: same size, line height and wrapping.
            Some(Editing::Title(field)) => release_outside(div(), &self.edit_focus)
                .id("title-editor")
                .cursor_text()
                .track_focus(&self.edit_focus)
                .on_key_down(cx.listener(Self::on_edit_key))
                .child(field.input_element(&self.edit_focus, cx.entity().downgrade()))
                .into_any_element(),
            _ => div()
                .id("title")
                .text_size(px(TITLE))
                .line_height(px(TITLE_LINE))
                .text_color(theme.text_primary)
                .cursor_text()
                .on_click(cx.listener(|view, _, window, cx| view.edit_title(window, cx)))
                .child(SharedString::from(issue_title.clone()))
                .into_any_element(),
        };
        if let Some(p) = prose.as_deref()
            && self.reader.field.text != p
        {
            self.reader.field.set_text(p);
        }
        let description = self.render_description(prose.as_deref(), cx);
        let sub_issues = self.render_sub_issues(cx);
        let relations = self.render_relations(cx);
        let activity = self.render_activity(cx);
        let collapsed = Settings::get(cx).properties_collapsed;
        let content = div()
            .w_full()
            .max_w(px(760.0))
            .px(px(if self.mode == Mode::Page { 48.0 } else { 32.0 }))
            .py(px(28.0))
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(title)
            .when(closed, |col| {
                col.child(div().text_size(px(TEXT)).text_color(theme.text_tertiary).child("Closed"))
            })
            .when(invalid_meta, |col| {
                col.child(
                    div()
                        .text_size(px(TEXT))
                        .text_color(theme.state_color(StateTone::Queued))
                        .child("This issue's Circular metadata block doesn't parse. Fix it on GitHub, or edit a relation here to replace it."),
                )
            })
            .child(description)
            .child(sub_issues)
            .child(relations)
            .child(div().mt(px(12.0)).border_t_1().border_color(theme.border_primary))
            .child(activity);
        let main = div()
            .id("issue-main")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .items_center()
            .child(content);
        // The column slides: it narrows over its contents, which keep their width.
        let open = self.properties.amount(!collapsed, window, cx);
        let properties = (open > 0.0).then(|| {
            let inner = div()
                .id("issue-properties")
                .w(px(280.0))
                .flex_none()
                .h_full()
                .overflow_y_scroll()
                .border_l_1()
                .border_color(theme.border_primary)
                .bg(theme.bg_secondary)
                .p(px(12.0))
                .child(self.render_properties(&values, cx));
            div().flex_none().h_full().w(px(280.0 * open)).overflow_hidden().child(inner)
        });
        let overlay = self.overlay.as_ref().map(|o| o.render(window, cx));
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .child(self.render_header(path, issue_title, github, link, cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_row()
                    .child(main)
                    .children(properties),
            )
            .children(overlay)
            .into_any_element()
    }
}

/// What a property's row says while it is unset.
fn unset(field: Field) -> &'static str {
    match field {
        Field::Status => "Set status",
        Field::Priority => "Set priority",
        Field::Assignees => "Assign",
        Field::Labels => "Add label",
        Field::Estimate => "Set estimate",
        Field::Cycle => "Add to cycle",
        Field::Start => "Set start date",
        Field::Target => "Set target date",
    }
}

/// A muted heading over a group of rows, as metor-ci heads its side lists.
fn heading(text: &'static str, theme: &Theme) -> gpui::Div {
    div()
        .h(px(24.0))
        .px(px(8.0))
        .flex()
        .items_end()
        .pb(px(4.0))
        .text_size(px(SMALL))
        .text_color(theme.text_tertiary)
        .child(text)
}

/// A quiet "+ label" row that adds something, as Linear's "Add sub-issues". The caller adds
/// the click.
fn add_button(id: &'static str, label: &'static str, theme: &Theme) -> gpui::Stateful<gpui::Div> {
    let hover = theme.text_primary;
    div()
        .id(id)
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .h(px(28.0))
        .px(px(4.0))
        .text_size(px(TEXT))
        .text_color(theme.text_tertiary)
        .cursor_pointer()
        .hover(move |s| s.text_color(hover))
        .child(Icon::Add.svg(11.0, theme.text_tertiary))
        .child(label)
}
