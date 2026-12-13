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
    IssueId, IssuePatch, IssueState, Predecessor, SetEdit, Slug,
};
use gpui::{
    AnyElement, ClickEvent, ClipboardItem, Context, Entity, EntityId, Pixels, Point, EventEmitter, FocusHandle, IntoElement,
    KeyDownEvent, Render, SharedString, Subscription, Task, Window, div, prelude::*, px,
};
use metor_gpui::{
    Avatar, CONTROL_HEIGHT, CONTROL_RADIUS, Editor, Icon, StateTone,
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
    /// The live description (plan 13): every edit goes to the shared draft as it is typed.
    Body(Editor),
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
    /// Whether this view holds the live description (plan 13).
    joined: bool,
    /// The selection last shared with collaborators: focused, tail and caret.
    shared: Option<(bool, usize, usize)>,
    /// Repaints when a collaborator's name flag is due to go.
    flag_timer: Option<Task<()>>,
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
                move |view: &mut Self, cx| {
                    let joined = view.joined;
                    workspace.update(cx, |w, _| {
                        if joined {
                            w.leave_doc(&issue);
                        }
                        w.forget(&issue);
                    })
                }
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
            joined: false,
            shared: None,
            flag_timer: None,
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

    /// The description as shown: the live draft once joined, otherwise GitHub's.
    pub fn description(&self, cx: &gpui::App) -> Option<String> {
        let w = self.workspace.read(cx);
        if let Some(doc) = w.live_doc(&self.issue) {
            return Some(doc.text().to_owned());
        }
        w.pending.view(&w.replica, &self.issue).and_then(|v| v.prose)
    }

    /// Whether a text field in the view is being edited.
    pub fn is_editing(&self) -> bool {
        self.editing.is_some()
    }

    /// The sub-issue composer, while open.
    pub fn composer(&self) -> Option<&Entity<CreateModal>> {
        self.composer.as_ref()
    }

    /// Reads the history again when the issue changed, by anyone. Joins the description once
    /// it has a session, so a draft shows instead of GitHub's text, and brings an open editor
    /// up to the draft's text.
    fn workspace_changed(&mut self, cx: &mut Context<Self>) {
        if !self.joined {
            let w = self.workspace.read(cx);
            let live = w.replica.doc_of(&self.issue).is_some_and(|d| d.spec.session.is_some()) || w.has_offline_draft(&self.issue);
            let prose = w.pending.view(&w.replica, &self.issue).and_then(|v| v.prose);
            if live && let Some(prose) = prose {
                self.join(&prose, cx);
            }
        }
        self.follow(cx);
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
        // ⌘S saves the draft from anywhere in the view.
        if primary_modifier(&event.keystroke.modifiers) && event.keystroke.key == "s" && self.joined {
            self.save_description(cx);
            return true;
        }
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
    /// pressed, or at the end. It joins the live description first.
    fn edit_body_at(&mut self, at: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = self.description(cx) else {
            return;
        };
        if !self.can_type(cx) {
            Toasts::push(StateTone::Failure, "You can't edit this description on GitHub", cx);
            return;
        }
        self.join(&text, cx);
        let mut editor = Editor::new("Add description…", cx).with_scale(PROSE);
        editor.field.set_text(&text);
        let at = at.unwrap_or(text.len()).min(text.len());
        editor.field.press(at, 1, false);
        editor.field.release();
        self.start(Editing::Body(editor), window, cx);
    }

    /// Whether this client may type in the description: the server says so on its participant
    /// once joined (D131). Before that it may, and the server ignores a reader's edits.
    fn can_type(&self, cx: &gpui::App) -> bool {
        let w = self.workspace.read(cx);
        let Some(replica) = w.live_doc(&self.issue).and_then(|d| d.replica()) else {
            return true;
        };
        w.replica
            .doc_of(&self.issue)
            .and_then(|d| d.spec.session.as_ref())
            .and_then(|s| s.participants.iter().find(|p| p.replica == replica))
            .is_none_or(|p| p.writer)
    }

    /// Joins the live description, starting from `text`, if this view hasn't.
    fn join(&mut self, text: &str, cx: &mut Context<Self>) {
        if self.joined {
            return;
        }
        self.joined = true;
        let issue = self.issue.clone();
        self.workspace.update(cx, |w, _| w.join_doc(&issue, text));
    }

    /// Sends what was typed into the editor to the draft.
    fn send_edits(&mut self, cx: &mut Context<Self>) {
        let Some(Editing::Body(editor)) = &mut self.editing else {
            return;
        };
        let edits = editor.field.take_edits();
        if edits.is_empty() {
            return;
        }
        let edits: Vec<(std::ops::Range<usize>, &str)> = edits.iter().map(|e| (e.range.clone(), e.text.as_str())).collect();
        let issue = self.issue.clone();
        self.workspace.update(cx, |w, cx| w.live_edit(&issue, &edits, cx));
    }

    /// Brings the open editor up to the draft: others' edits, undo and the merge of a new
    /// session. The caret moves with the text around it.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let Some(Editing::Body(editor)) = &mut self.editing else {
            return;
        };
        let Some(text) = self.workspace.read(cx).live_doc(&self.issue).map(|d| d.text().to_owned()) else {
            return;
        };
        if editor.field.text == text {
            return;
        }
        let edits: Vec<metor_gpui::Edit> = circular_types::text::Change::between(&editor.field.text, &text)
            .into_iter()
            .map(|c| metor_gpui::Edit { range: c.range, text: c.text })
            .collect();
        editor.field.apply(&edits);
        cx.notify();
    }

    /// Collaborators in the description, one per person: login, avatar, color and whether they
    /// are in the editor.
    fn participants(&self, cx: &gpui::App) -> Vec<(String, String, gpui::Hsla, bool)> {
        let w = self.workspace.read(cx);
        let theme = theme(cx);
        let Some(session) = w.replica.doc_of(&self.issue).and_then(|d| d.spec.session.as_ref()) else {
            return Vec::new();
        };
        let doc = w.live_doc(&self.issue);
        let mut out: Vec<(String, String, gpui::Hsla, bool)> = Vec::new();
        for p in &session.participants {
            let Some(user) = w.replica.users.get(&p.user) else { continue };
            let mine = doc.and_then(|d| d.replica()) == Some(p.replica);
            let editing = match mine {
                true => matches!(self.editing, Some(Editing::Body(_))),
                false => doc.is_some_and(|d| d.presence.get(&p.replica).is_some_and(|pr| pr.focused)),
            };
            match out.iter_mut().find(|(login, ..)| *login == user.spec.login) {
                Some(entry) => entry.3 |= editing,
                None => out.push((
                    user.spec.login.clone(),
                    user.spec.avatar_url.clone(),
                    theme.line_colors[p.color as usize % theme.line_colors.len()],
                    editing,
                )),
            }
        }
        out
    }

    /// Collaborators' selections in the description, for the editor to draw. A name shows for
    /// three seconds after its owner types.
    fn remotes(&self, cx: &gpui::App) -> Vec<metor_gpui::Remote> {
        let w = self.workspace.read(cx);
        let theme = theme(cx);
        let Some(doc) = w.live_doc(&self.issue) else {
            return Vec::new();
        };
        let participants = w.replica.doc_of(&self.issue).and_then(|d| d.spec.session.as_ref()).map(|s| s.participants.clone()).unwrap_or_default();
        let now = platform::now();
        doc.remote()
            .into_iter()
            .filter(|(replica, ..)| Some(*replica) != doc.replica())
            .map(|(replica, range, caret)| {
                let p = participants.iter().find(|p| p.replica == replica);
                let color = theme.line_colors[p.map_or(0, |p| p.color as usize) % theme.line_colors.len()];
                let name = p
                    .and_then(|p| w.replica.users.get(&p.user))
                    .map_or_else(|| "someone".to_owned(), |u| u.spec.login.clone());
                let flag = w.typed_at(&self.issue, replica).is_some_and(|t| now - t < chrono::Duration::seconds(3));
                metor_gpui::Remote { range, caret, color, name: name.into(), flag }
            })
            .collect()
    }

    /// Shares this client's selection when it changed, or that it left the editor.
    fn share_presence(&mut self, cx: &mut Context<Self>) {
        if !self.workspace.read(cx).live_doc(&self.issue).is_some_and(|d| d.joined()) {
            return;
        }
        let now = match &self.editing {
            Some(Editing::Body(e)) => (true, e.field.mark, e.field.cursor),
            _ => (false, 0, 0),
        };
        if self.shared == Some(now) || (self.shared.is_none() && !now.0) {
            return;
        }
        self.shared = Some(now);
        let issue = self.issue.clone();
        self.workspace.update(cx, |w, _| w.live_presence(&issue, now.0, now.1, now.2));
    }

    /// Saves the description to GitHub (D129): what the header row's button and ⌘S do.
    pub fn save_description(&mut self, cx: &mut Context<Self>) {
        self.send_edits(cx);
        let issue = self.issue.clone();
        self.workspace.update(cx, |w, cx| w.save_doc(&issue, cx));
    }

    /// A press on the idle description: a task's box toggles, as an edit to the draft, and
    /// anywhere else starts editing there.
    fn press_description(&mut self, offset: usize, click_count: usize, window: &mut Window, cx: &mut Context<Self>) {
        let task = self.reader.highlight().task_at(offset).filter(|_| click_count == 1).cloned();
        let Some(task) = task else {
            self.edit_body_at(Some(offset), window, cx);
            return;
        };
        if !self.can_type(cx) {
            return;
        }
        let text = self.reader.field.text.clone();
        self.join(&text, cx);
        let (range, with) = task.toggle();
        let issue = self.issue.clone();
        self.workspace.update(cx, |w, cx| {
            w.live_break(&issue);
            w.live_edit(&issue, &[(range, with)], cx);
            w.live_break(&issue);
        });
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
            // The text is in the draft already; leaving never saves to GitHub (§5.4).
            Some(Editing::Body(_)) => {
                self.send_edits(cx);
                self.stop(window, cx);
            }
            None => {}
        }
    }

    fn on_edit_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        crate::views::common::hold_key(event, cx);
        let ks = &event.keystroke;
        let primary = primary_modifier(&ks.modifiers);
        match (&mut self.editing, ks.key.as_str()) {
            (Some(Editing::Title(_)), "enter") => self.commit(window, cx),
            (Some(Editing::Title(_)), "escape") => self.stop(window, cx),
            (Some(Editing::Body(_)), "s") if primary => self.save_description(cx),
            (Some(Editing::Body(_)), "enter") if primary => self.commit(window, cx),
            (Some(Editing::Body(_)), "escape") => self.commit(window, cx),
            (Some(Editing::Body(_)), "z") if primary => {
                self.send_edits(cx);
                let (issue, redo) = (self.issue.clone(), ks.modifiers.shift);
                self.workspace.update(cx, |w, cx| w.live_undo(&issue, redo, cx));
                self.follow(cx);
            }
            (Some(Editing::Title(field)), _) => {
                if field.handle_key_down(event, cx) {
                    cx.notify();
                }
            }
            (Some(Editing::Body(e)), _) => {
                let before = e.field.cursor;
                if e.handle_key_down(event, cx) {
                    // Moving the caret elsewhere ends the undo step.
                    let moved = e.field.take_edits();
                    let jumped = moved.is_empty() && e.field.cursor != before;
                    let edits: Vec<(std::ops::Range<usize>, &str)> = moved.iter().map(|e| (e.range.clone(), e.text.as_str())).collect();
                    let issue = self.issue.clone();
                    self.workspace.update(cx, |w, cx| {
                        if jumped {
                            w.live_break(&issue);
                        }
                        if !edits.is_empty() {
                            w.live_edit(&issue, &edits, cx);
                        }
                    });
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
        let participants = self.participants(cx);
        let dirty = self.workspace.read(cx).replica.doc_of(&self.issue).is_some_and(|d| d.spec.dirty());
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
            .child(div().flex_none().flex().flex_row().gap(px(4.0)).children(participants.into_iter().enumerate().map(
                |(ix, (login, url, color, editing))| {
                    let tip = SharedString::from(format!("{login}, {}", if editing { "editing" } else { "viewing" }));
                    div()
                        .id(("participant", ix))
                        .p(px(1.0))
                        .rounded(px(CONTROL_RADIUS))
                        .border_1()
                        .border_color(if editing { color } else { gpui::transparent_black() })
                        .tooltip(move |_, cx| TooltipText::build(tip.clone(), cx))
                        .child(Avatar::new(login).url(url).size(18.0))
                },
            )))
            .child(
                div()
                    .id("open-github")
                    .when(dirty, |link| {
                        link.tooltip(|_, cx| TooltipText::build("Unsaved changes aren't on GitHub yet".into(), cx))
                    })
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

    /// The draft's pill in the view's bottom-right corner (plan 13 §8, as the user chose over a
    /// header row): "Unsaved changes (⌘S)" while the draft is ahead of GitHub, a save in
    /// flight, or why the last one failed. A click saves, as ⌘S does.
    fn render_draft_pill(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = theme(cx);
        let w = self.workspace.read(cx);
        let session = w.replica.doc_of(&self.issue)?.spec.session.as_ref()?;
        let key = if metor_gpui::is_mac() { "⌘S" } else { "Ctrl+S" };
        let (text, color, save) = if let Some(saving) = &session.saving {
            let by = w.replica.users.get(&saving.by).map_or("someone".to_owned(), |u| u.spec.login.clone());
            (format!("Saving as {by}…"), theme.text_tertiary, false)
        } else if let Some(error) = &session.error {
            (format!("{} ({key} to retry)", error.message), theme.state_color(StateTone::Failure), true)
        } else if session.dirty_since.is_some() {
            (format!("Unsaved changes ({key})"), theme.text_secondary, true)
        } else {
            return None;
        };
        let names: Vec<String> = session
            .contributors
            .iter()
            .map(|u| w.replica.users.get(u).map_or("someone".to_owned(), |u| u.spec.login.clone()))
            .collect();
        let tip = match names.as_slice() {
            [] => None,
            [one] => Some(format!("Edits by {one}, not on GitHub yet")),
            [rest @ .., last] => Some(format!("Edits by {} and {last}, not on GitHub yet", rest.join(", "))),
        };
        let view = cx.entity().downgrade();
        let hover = theme.selection_bg;
        Some(
            div()
                .id("draft-pill")
                .absolute()
                .bottom(px(16.0))
                .right(px(16.0))
                .h(px(CONTROL_HEIGHT - 4.0))
                .px(px(8.0))
                .flex()
                .items_center()
                .rounded(px(metor_gpui::row::PILL_RADIUS))
                .border_1()
                .border_color(theme.border_primary)
                .bg(theme.bg_elevated)
                .text_size(px(SMALL))
                .text_color(color)
                .child(text)
                .when_some(tip, |pill, tip| {
                    let tip = SharedString::from(tip);
                    pill.tooltip(move |_, cx| TooltipText::build(tip.clone(), cx))
                })
                .when(save, |pill| {
                    pill.cursor_pointer().hover(move |s| s.bg(hover)).on_click(move |_, _, cx| {
                        let _ = view.update(cx, |view, cx| view.save_description(cx));
                    })
                })
                .into_any_element(),
        )
    }

    fn render_description(&self, prose: Option<&str>, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        if let Some(Editing::Body(editor)) = &self.editing {
            // Edited in place, as Linear: the text stays where it was read, as Markdown source.
            return release_outside(div(), &self.edit_focus)
                .id("body-editor")
                .cursor_text()
                .track_focus(&self.edit_focus)
                .on_key_down(cx.listener(Self::on_edit_key))
                .child(editor.input_element(&self.edit_focus, cx.entity().downgrade()))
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
            Editing::Body(e) => Some(&mut e.field),
        }
    }

    fn text_field_changed(&mut self, cx: &mut Context<Self>) {
        self.send_edits(cx);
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
        let prose = w.live_doc(&self.issue).map(|d| d.text().to_owned()).or(view.prose);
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
        // Collaborators' selections, and this client's, follow the text.
        let remote = self.remotes(cx);
        let flagged = remote.iter().any(|r| r.flag);
        self.reader.remote = remote.clone();
        if let Some(Editing::Body(e)) = &mut self.editing {
            e.remote = remote;
        }
        self.share_presence(cx);
        if flagged && self.flag_timer.is_none() {
            self.flag_timer = Some(cx.spawn(async move |view, cx| {
                cx.background_executor().timer(std::time::Duration::from_millis(3100)).await;
                let _ = view.update(cx, |view, cx| {
                    view.flag_timer = None;
                    cx.notify();
                });
            }));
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
            .children(self.render_draft_pill(cx))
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
