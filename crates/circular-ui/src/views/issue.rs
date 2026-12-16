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
use circular_types::live::Target;
use circular_types::{
    IssueId, IssuePatch, IssueState, Predecessor, SetEdit, Slug,
};
use gpui::{
    AnyElement, ClickEvent, ClipboardItem, Context, Entity, EntityId, Pixels, Point, EventEmitter, FocusHandle, IntoElement,
    KeyDownEvent, Render, SharedString, Subscription, Task, Window, div, prelude::*, px,
};
use metor_gpui::{
    Avatar, CONTROL_RADIUS, Icon, StateTone,
    TextField, TextFieldHost, Theme, Toasts, TooltipText, primary_modifier, theme,
};

use crate::views::common::{HEADING, SMALL, TEXT, TITLE, TITLE_LINE};
use crate::keys::{self, Action};
use crate::platform;
use crate::route::{IssuePath, Route};
use crate::settings::Settings;
use crate::views::common::{fill, icon_action, release_outside, label_pill, option_color, priority_icon, status_icon};
use crate::views::create::{Closed, CreateModal};
use crate::views::fields::{Field, Values, open_for_issues, value_text};
use crate::views::menu::{self, Choice, Kind, Overlay, Pick};
use crate::views::list::{issue_path, issue_route};
use crate::views::live_text::{KeyOutcome, LiveText};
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
    Title(Box<TextField>),
    /// The live description (plan 13), whose editor [`LiveText`] holds.
    Body,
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
    /// The live description (plan 13).
    text: LiveText,
    edit_focus: FocusHandle,
    /// Saves the edit when the editor loses focus, while one is open.
    blur: Option<Subscription>,
    /// The sub-issue composer, while open: the create draft drawn inline.
    composer: Option<Entity<CreateModal>>,
    history: Vec<FieldEvent>,
    history_error: Option<String>,
    /// Pinned documents that link to the issue (plan 14 §6.3), read with the history.
    mentions: Vec<circular_types::DocumentId>,
    _mentions: Task<()>,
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
                    view.text.leave(cx);
                    workspace.update(cx, |w, _| w.forget(&issue));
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
        let target = Target::IssueBody { issue: issue.clone() };
        let spelling: metor_gpui::SpellHandler = {
            let view = cx.entity().downgrade();
            std::rc::Rc::new(move |misspelling, at, window, cx| {
                let _ = view.update(cx, |v, cx| v.open_spelling(misspelling, at, window, cx));
            })
        };
        // Links to issues and pull requests the replica holds open in Circular (plan 17 §2.3).
        let links = crate::views::pull::link_handler(&workspace, &slug);
        let text = LiveText::new(workspace.clone(), target, "Add description…", cx)
            .with_spelling(spelling)
            .with_links(links);
        let mut view = Self {
            workspace,
            slug,
            issue,
            mode,
            home,
            editing: None,
            text,
            edit_focus: cx.focus_handle(),
            blur: None,
            composer: None,
            history: Vec::new(),
            history_error: None,
            mentions: Vec::new(),
            _mentions: Task::ready(()),
            history_at,
            overlay: None,
            properties: Default::default(),
            _load: load,
            _subscriptions: subscriptions,
        };
        view.load_mentions(cx);
        view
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

    /// Reads which pinned documents mention the issue, while documents are on.
    fn load_mentions(&mut self, cx: &mut Context<Self>) {
        let w = self.workspace.read(cx);
        if w.docs().is_none() {
            return;
        }
        let (client, ws, issue) = (w.client.clone(), w.id.clone(), self.issue.clone());
        self._mentions = cx.spawn(async move |view, cx| {
            let Ok(found) = client.mentions(&ws, &issue).await else {
                return;
            };
            let _ = view.update(cx, |view, cx| {
                view.mentions = found;
                cx.notify();
            });
        });
    }

    /// The documents that mention the issue, by title.
    pub fn mentions(&self) -> &[circular_types::DocumentId] {
        &self.mentions
    }

    fn render_mentions(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        let w = self.workspace.read(cx);
        let mut docs: Vec<(String, String, Option<Route>)> = self
            .mentions
            .iter()
            .filter_map(|id| {
                let d = w.replica.documents.get(id)?;
                let route = crate::views::docs::document_route(&self.slug, &w.replica, id);
                Some((d.spec.title.clone(), d.spec.path.clone(), route))
            })
            .collect();
        if docs.is_empty() {
            return div().into_any_element();
        }
        docs.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
        let mut col = div().flex().flex_col().child(Self::section("Mentioned in", &theme));
        for (ix, (title, path, route)) in docs.into_iter().enumerate() {
            col = col.child(
                div()
                    .id(("mentioned", ix))
                    .h(px(28.0))
                    .px(px(6.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .rounded(px(CONTROL_RADIUS))
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.selection_bg))
                    .on_click(move |_, _, cx| {
                        if let Some(route) = route.clone() {
                            crate::app::navigate(route, cx);
                        }
                    })
                    .child(Icon::Outline.svg(12.0, theme.text_tertiary))
                    .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(theme.text_primary).child(title))
                    .child(div().flex_none().text_size(px(SMALL)).text_color(theme.text_tertiary).child(path)),
            );
        }
        col.into_any_element()
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// The description as shown: the live draft once joined, otherwise GitHub's.
    pub fn description(&self, cx: &gpui::App) -> Option<String> {
        let w = self.workspace.read(cx);
        if let Some(text) = self.text.text(cx) {
            return Some(text);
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
        let w = self.workspace.read(cx);
        let prose = w.pending.view(&w.replica, &self.issue).and_then(|v| v.prose);
        self.text.join_if_live(prose.as_deref(), cx);
        self.text.follow(cx);
        let version = self
            .workspace
            .read(cx)
            .replica
            .issues
            .get(&self.issue)
            .map_or(0, |i| i.version);
        if version > self.history_at {
            self.history_at = version;
            self.load_mentions(cx);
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
        if primary_modifier(&event.keystroke.modifiers) && event.keystroke.key == "s" && self.text.joined() {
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
        self.start(Editing::Title(Box::new(field)), window, cx);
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
        if self.text.start(&text, at, "You can't edit this description on GitHub", cx) {
            self.start(Editing::Body, window, cx);
        }
    }

    /// Saves the description to GitHub (D129): what the header row's button and ⌘S do.
    pub fn save_description(&mut self, cx: &mut Context<Self>) {
        self.text.save(cx);
    }

    /// A press on the idle description: a task's box toggles, as an edit to the draft, and
    /// anywhere else starts editing there.
    fn press_description(&mut self, offset: usize, click_count: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(at) = self.text.press(offset, click_count, cx) {
            self.edit_body_at(Some(at), window, cx);
        }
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
            Some(Editing::Body) => {
                self.text.stop(cx);
                self.stop(window, cx);
            }
            None => {}
        }
    }

    fn on_edit_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        crate::views::common::hold_key(event, cx);
        match (&mut self.editing, event.keystroke.key.as_str()) {
            (Some(Editing::Title(_)), "enter") => self.commit(window, cx),
            (Some(Editing::Title(_)), "escape") => self.stop(window, cx),
            (Some(Editing::Title(field)), _) => {
                if field.handle_key_down(event, cx) {
                    cx.notify();
                }
            }
            (Some(Editing::Body), _) => match self.text.on_key(event, cx) {
                KeyOutcome::Commit => self.commit(window, cx),
                KeyOutcome::Handled => cx.notify(),
                KeyOutcome::Ignored => {}
            },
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

    /// A misspelled word in the description's menu, at the right-click.
    fn open_spelling(&mut self, misspelling: metor_gpui::Misspelling, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let choices = LiveText::spelling_choices(&misspelling);
        let on_pick = move |view: &mut Self, pick: Pick, _: &mut Window, cx: &mut Context<Self>| {
            if let Pick::Chose(id) = pick {
                view.text.spelling_pick(&misspelling, &id, cx);
                cx.notify();
            }
        };
        let menu = menu::open(choices, menu::Spec { kind: Kind::One, placeholder: "Spelling…", at: Some(at) }, on_pick, Self::close, window, cx);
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
        let participants = self.text.participants(cx);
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
            .when(self.mode == Mode::Page, |h| h.bg(theme.bg_primary))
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
        let view = cx.entity().downgrade();
        self.text.draft_pill(
            move |cx| {
                let _ = view.update(cx, |view, cx| view.save_description(cx));
            },
            cx,
        )
    }

    fn render_description(&self, prose: Option<&str>, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        if let (Some(Editing::Body), Some(editor)) = (&self.editing, &self.text.editor) {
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
            .child(self.text.reader.idle_element(move |offset, event, window, cx| {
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

    /// The pull requests that close this issue (plan 17 §4.2), open first, shown while review is
    /// on and there are any.
    fn render_pulls(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = theme(cx);
        let w = self.workspace.read(cx);
        w.reviews()?;
        let pulls = crate::review::closing(&w.replica, &self.issue);
        if pulls.is_empty() {
            return None;
        }
        let rows = pulls.iter().enumerate().map(|(ix, p)| crate::views::pull::pull_row(&w.replica, p, ix, cx));
        Some(div().flex().flex_col().child(Self::section("Pull requests", &theme)).children(rows).into_any_element())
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
            Editing::Title(f) => Some(&mut **f),
            Editing::Body => self.text.editor.as_mut().map(|e| &mut e.field),
        }
    }

    fn text_field_changed(&mut self, cx: &mut Context<Self>) {
        self.text.send_edits(cx);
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
            .map(|p| format!("{}/{}/{}/issues/{}", crate::session::Session::github_url(cx), p.owner, p.repo, p.number));
        let link = issue_route(&self.slug, &w.replica, &self.issue).map(|r| format!("{}{r}", platform::origin()));
        let invalid_meta = matches!(view.issue.meta, circular_types::MetaState::Invalid { .. });
        let closed = view.issue.state != IssueState::Open;
        let prose = self.text.text(cx).or(view.prose);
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
        self.text.prepare(prose.as_deref(), cx);
        let description = self.render_description(prose.as_deref(), cx);
        let sub_issues = self.render_sub_issues(cx);
        let relations = self.render_relations(cx);
        let pulls = self.render_pulls(cx);
        let mentions = self.render_mentions(cx);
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
            .children(pulls)
            .child(mentions)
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
