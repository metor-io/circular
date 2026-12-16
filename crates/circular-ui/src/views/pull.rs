//! One pull request, shown as its page or as the peek (plan 17 §4, D166): the header with the
//! Overview and Changes selector, a main column laid out as the issue page's, and the
//! properties column on the right.
//!
//! The title and description edit in place (D175), the properties have pickers, and the pending
//! review has its pill and submit card. Opening the view opens the pull request on the watch and reads its
//! detail; closing it lets both go.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use circular_client::{PullEdit, Replica};
use circular_types::codes::Code;
use circular_types::review::{PullPatch, PullStateChange, ReviewerSet, ReviewersEdit};
use circular_types::write::{BodyEdit, SetEdit};
use circular_types::{LabelId, MilestoneId, TeamId};
use circular_types::api::PullChecks;
use circular_types::live::CheckState;
use circular_types::pull::{CheckSummary, PullHead, PullState, ReviewState, Reviewer, ReviewerKind};
use circular_types::{IssueId, IssueState, Object, PullId, Slug, UserId};
use gpui::{
    AnyElement, App, ClipboardItem, Context, Entity, EventEmitter, FocusHandle, Hsla, IntoElement,
    KeyDownEvent, Render, SharedString, Subscription, Task, Window, div, prelude::*, px,
};
use metor_gpui::{
    Avatar, Banner, CONTROL_HEIGHT, CONTROL_RADIUS, DialogButton, Editor, Icon, Inspector, LinkHandler, StateTone,
    TextField, TextFieldHost, Theme, Toasts, TooltipText, primary_modifier, state_badge, theme,
};

use crate::app::{History, navigate, navigate_with};
use crate::keys::{self, Action};
use crate::platform;
use crate::review::thread::{self as rt, Fold};
use crate::review::{self, Activity, ReviewerState};
use crate::route::{PullView, Route};
use crate::settings::Settings;
use crate::views::account::AccountPage;
use crate::views::changes::Changes;
use crate::views::common::{
    Ease, HEADING, PROSE, SMALL, TEXT, TITLE, TITLE_LINE, hold_key, icon_action, label_pill, option_color,
    release_outside, selector, status_icon,
};
use crate::views::list::{issue_path, issue_route};
use crate::views::menu::{self, Choice, Kind, Leading, Pick};
use crate::views::merge::{MergeBar, MergeIssue};
use crate::views::review_bar::{ReviewBar, ReviewBarEvent};
use crate::workspace::WorkspaceState;

/// Where the view is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PullMode {
    /// A popup over a list (D101).
    Peek,
    /// The pull request's page.
    Page,
}

/// What the view asks of its host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PullEvent {
    /// Close the peek.
    Close,
    /// Show the page instead of the peek.
    Expand,
}

/// Where reading the detail stands.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Load {
    Loading,
    Loaded,
    Failed(String),
}

/// A pull request's view.
pub struct PullPage {
    workspace: Entity<WorkspaceState>,
    slug: Slug,
    pull: PullId,
    mode: PullMode,
    view: PullView,
    /// The root's focus, where keys go back to when the composer lets go.
    home: FocusHandle,
    /// The head as last shown, so a pull request that leaves the replica stays on screen.
    last: Option<Object<PullHead>>,
    detail: Load,
    checks: Option<Result<PullChecks, String>>,
    /// The description: its idle layout, and the editor while it is edited (D175).
    body: Editor,
    editing: Option<Editing>,
    edit_focus: FocusHandle,
    edit_blur: Option<Subscription>,
    /// A description save that met a change on GitHub.
    conflict: Option<Conflict>,
    menu: Option<Entity<Inspector>>,
    /// The pending review's pill and submit card.
    review_bar: Entity<ReviewBar>,
    /// The merge button in the page bar (D177).
    merge_bar: Entity<MergeBar>,
    /// Reviews' and comments' bodies, by object id, laid out as the body is.
    readers: HashMap<String, Editor>,
    links: LinkHandler,
    /// The conversation composer (plan 17 §4.1): idle it is its static layout.
    composer: Editor,
    composer_focus: FocusHandle,
    composing: bool,
    /// Posts what was typed when a click leaves the composer.
    blur: Option<Subscription>,
    /// Comments posted and not yet back from GitHub, shown at once (D103).
    sending: Vec<String>,
    /// The review threads' list is unfolded.
    threads_open: bool,
    /// Folded activity (D176) the reader opened, by review or comment id.
    unfolded: HashSet<String>,
    /// Changes, once shown: kept while the page is, so its blobs and diffs stay read.
    changes: Option<Entity<Changes>>,
    changes_properties: Ease,
    properties: Ease,
    _load: Task<()>,
    _checks: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PullEvent> for PullPage {}

impl PullPage {
    pub fn new(
        workspace: Entity<WorkspaceState>,
        slug: Slug,
        pull: PullId,
        view: PullView,
        mode: PullMode,
        home: FocusHandle,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut subscriptions = vec![
            cx.observe(&workspace, |_, _, cx| cx.notify()),
            cx.on_release({
                let (workspace, pull) = (workspace.clone(), pull.clone());
                move |_: &mut Self, cx| workspace.update(cx, |w, _| w.close_pull(&pull))
            }),
        ];
        let links = link_handler(&workspace, &slug);
        let mut body = Editor::new("No description.", cx).with_scale(PROSE);
        body.on_link(links.clone());
        let review_bar = cx.new(|cx| ReviewBar::new(workspace.clone(), pull.clone(), home.clone(), cx));
        let merge_bar = cx.new(|cx| MergeBar::new(workspace.clone(), slug.clone(), pull.clone(), cx));
        subscriptions.push(cx.subscribe(&review_bar, |page: &mut Self, _, event: &ReviewBarEvent, cx| {
            let ReviewBarEvent::Jump(draft) = event;
            page.go_to_draft(draft, cx);
        }));
        let mut page = Self {
            workspace,
            slug,
            pull,
            mode,
            view,
            home,
            last: None,
            detail: Load::Loading,
            checks: None,
            body,
            editing: None,
            edit_focus: cx.focus_handle(),
            edit_blur: None,
            conflict: None,
            menu: None,
            review_bar,
            merge_bar,
            readers: HashMap::new(),
            links,
            composer: Editor::new("Leave a comment…", cx).with_scale(PROSE),
            composer_focus: cx.focus_handle(),
            composing: false,
            blur: None,
            sending: Vec::new(),
            threads_open: false,
            unfolded: HashSet::new(),
            changes: None,
            changes_properties: Ease::default(),
            properties: Ease::default(),
            _load: Task::ready(()),
            _checks: Task::ready(()),
            _subscriptions: subscriptions,
        };
        page.load(cx);
        page.load_checks(cx);
        page.follow_changes(cx);
        page
    }

    /// Opens the pull request on the watch and reads its detail.
    fn load(&mut self, cx: &mut Context<Self>) {
        self.detail = Load::Loading;
        let pull = self.pull.clone();
        let task = self.workspace.update(cx, |w, cx| w.open_pull(&pull, cx));
        self._load = cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |view, cx| {
                view.detail = match result {
                    Ok(()) => Load::Loaded,
                    Err(e) => Load::Failed(e.to_string()),
                };
                cx.notify();
            });
        });
    }

    /// Reads the head commit's checks, which GitHub answers and the server keeps 30 s.
    fn load_checks(&mut self, cx: &mut Context<Self>) {
        let w = self.workspace.read(cx);
        let (client, ws, pull) = (w.client.clone(), w.id.clone(), self.pull.clone());
        self._checks = cx.spawn(async move |view, cx| {
            let result = client.pull_checks(&ws, &pull).await;
            let _ = view.update(cx, |view, cx| {
                view.checks = Some(result.map_err(|e| e.to_string()));
                cx.notify();
            });
        });
    }

    pub fn pull(&self) -> &PullId {
        &self.pull
    }

    pub fn mode(&self) -> PullMode {
        self.mode
    }

    /// Whether the detail has been read.
    pub fn loaded(&self) -> bool {
        self.detail == Load::Loaded
    }

    /// The view the route names, Overview or Changes.
    pub fn set_view(&mut self, view: PullView, cx: &mut Context<Self>) {
        if self.view != view {
            self.view = view;
            self.follow_changes(cx);
            cx.notify();
        }
    }

    /// Opens Changes at what the route names, or moves it there.
    fn follow_changes(&mut self, cx: &mut Context<Self>) {
        let PullView::Changes(at) = &self.view else {
            return;
        };
        if self.mode != PullMode::Page {
            return;
        }
        let at = at.clone();
        match &self.changes {
            Some(c) => c.update(cx, |c, cx| c.set_at(at, cx)),
            None => {
                let (workspace, slug, pull, home, links) =
                    (self.workspace.clone(), self.slug.clone(), self.pull.clone(), self.home.clone(), self.links.clone());
                self.changes = Some(cx.new(|cx| Changes::new(workspace, slug, pull, at, home, links, cx)));
            }
        }
    }

    /// Shows `draft`'s card in Changes: the thread itself, so a draft whose line the head no
    /// longer holds is found in its file's Outdated fold, and a second click goes again.
    fn go_to_draft(&mut self, draft: &crate::review::thread::DraftLine, cx: &mut Context<Self>) {
        let at = crate::route::ChangesAt { file: Some(draft.path.clone()), line: draft.line, ..Default::default() };
        let view = PullView::Changes(at.clone());
        let route = crate::review::pull_route(&self.slug, &self.workspace.read(cx).replica, &self.pull, view.clone());
        self.view = view;
        self.follow_changes(cx);
        if let Some(changes) = &self.changes {
            changes.update(cx, |c, cx| c.go_to_thread(at, draft.thread.clone(), cx));
        }
        if let Some(route) = route {
            navigate(route, cx);
        }
        cx.notify();
    }

    /// The pending review's pill and submit card.
    pub fn review_bar(&self) -> &Entity<ReviewBar> {
        &self.review_bar
    }

    /// The merge button in the page bar.
    pub fn merge_bar(&self) -> &Entity<MergeBar> {
        &self.merge_bar
    }

    /// Changes, once it has been shown.
    pub fn changes(&self) -> Option<&Entity<Changes>> {
        self.changes.as_ref()
    }

    /// Whether Changes' diff or file tree has the keys.
    pub fn holds_focus(&self, window: &Window, cx: &App) -> bool {
        matches!(self.view, PullView::Changes(_)) && self.changes.as_ref().is_some_and(|c| c.read(cx).holds_focus(window, cx))
    }

    pub fn view(&self) -> &PullView {
        &self.view
    }

    /// The composer's text.
    pub fn draft(&self) -> &str {
        &self.composer.field.text
    }

    /// Comments posted and not yet back.
    pub fn sending(&self) -> &[String] {
        &self.sending
    }

    /// Handles a key the root passed on. Returns whether it was the view's.
    pub fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if matches!(self.view, PullView::Changes(_))
            && self.mode == PullMode::Page
            && let Some(changes) = self.changes.clone()
            && changes.update(cx, |c, cx| c.key(event, window, cx))
        {
            return true;
        }
        keys::action(keys::Scope::Pull, &event.keystroke).is_some_and(|a| self.act(a, window, cx))
    }

    /// Does `action`. Returns whether the view could.
    pub fn act(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match action {
            Action::SubmitReview => self.review_bar.update(cx, |b, cx| b.toggle(window, cx)),
            Action::Reviewers => self.open_reviewers(None, window, cx),
            Action::MergeMenu if self.mode == PullMode::Page => self.merge_bar.update(cx, |b, cx| b.open_menu(None, window, cx)),
            Action::EditDescription if matches!(self.view, PullView::Overview) => self.edit_body(None, window, cx),
            Action::Edit(crate::views::fields::Field::Assignees) => self.open_field(PullField::Assignees, None, window, cx),
            Action::Edit(crate::views::fields::Field::Labels) => self.open_field(PullField::Labels, None, window, cx),
            Action::Tab(ix) => {
                let view = if ix == 0 { PullView::Overview } else { PullView::Changes(Default::default()) };
                self.show(view, cx);
            }
            Action::StackDown | Action::StackUp => {
                let by = if action == Action::StackUp { 1 } else { -1 };
                let w = self.workspace.read(cx);
                let route = review::stack_neighbour(&w.replica, &self.pull, by)
                    .and_then(|p| review::pull_route(&self.slug, &w.replica, &p, PullView::Overview));
                let Some(route) = route else {
                    return false;
                };
                navigate(route, cx);
            }
            Action::Open if self.mode == PullMode::Peek => cx.emit(PullEvent::Expand),
            Action::Close if self.mode == PullMode::Peek => cx.emit(PullEvent::Close),
            _ => return false,
        }
        true
    }

    /// Goes to `view` of this pull request's page. Switching views pushes history, so Back
    /// returns to Overview (plan 17 §2.1).
    fn show(&mut self, view: PullView, cx: &mut Context<Self>) {
        let route = review::pull_route(&self.slug, &self.workspace.read(cx).replica, &self.pull, view.clone());
        if self.mode == PullMode::Page {
            self.view = view;
            self.follow_changes(cx);
        }
        if let Some(route) = route {
            navigate(route, cx);
        }
    }

    fn start_composing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.composing {
            return;
        }
        self.composing = true;
        self.composer_focus.focus(window, cx);
        self.blur = Some(cx.on_blur(&self.composer_focus, window, |view, window, cx| {
            // A click elsewhere posts what was typed (plan 17 §6.2): Overview's comments
            // aren't drafts.
            view.stop_composing(window, cx);
            view.post(cx);
        }));
        cx.notify();
    }

    fn stop_composing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.composing = false;
        self.blur = None;
        if self.composer_focus.is_focused(window) {
            self.home.focus(window, cx);
        }
        cx.notify();
    }

    /// Posts the composer's text as a conversation comment. It shows at once; a failure puts
    /// the text back and says why.
    pub fn post(&mut self, cx: &mut Context<Self>) {
        let body = self.composer.field.text.trim().to_owned();
        if body.is_empty() {
            return;
        }
        self.composer.field.set_text("");
        self.sending.push(body.clone());
        let pull = self.pull.clone();
        let task = self.workspace.update(cx, |w, cx| w.comment_on_pull(&pull, body.clone(), cx));
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |view, cx| {
                if let Some(ix) = view.sending.iter().position(|s| *s == body) {
                    view.sending.remove(ix);
                }
                if let Err(Some(e)) = result {
                    if view.composer.field.text.is_empty() {
                        view.composer.field.set_text(body.clone());
                    }
                    Toasts::push(StateTone::Failure, format!("Couldn't post the comment: {e}"), cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn on_composer_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        hold_key(event, cx);
        let ks = &event.keystroke;
        if ks.key == "enter" && primary_modifier(&ks.modifiers) {
            self.stop_composing(window, cx);
            self.post(cx);
            return;
        }
        if ks.key == "escape" {
            // Leaving keeps what was typed, unposted.
            self.stop_composing(window, cx);
            return;
        }
        if self.composer.handle_key_down(event, cx) {
            cx.notify();
        }
    }

    fn render_header(&self, head: &Object<PullHead>, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        let on_changes = matches!(self.view, PullView::Changes(_)) && self.mode == PullMode::Page;
        let collapsed = match on_changes {
            true => Settings::get(cx).changes_properties_collapsed,
            false => Settings::get(cx).properties_collapsed,
        };
        let (path, key, link) = {
            let replica = &self.workspace.read(cx).replica;
            let link = review::pull_route(&self.slug, replica, &head.id, PullView::Overview)
                .map(|r| format!("{}{r}", platform::origin()));
            (review::pull_path(replica, &head.id), review::pull_key(replica, &head.spec), link)
        };
        let github = path
            .as_ref()
            .map(|p| format!("{}/{}/{}/pull/{}", crate::session::Session::github_url(cx), p.owner, p.repo, p.number));
        let place = match self.mode {
            PullMode::Page => {
                let slug = self.slug.clone();
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .min_w_0()
                    .child(
                        div()
                            .id("crumb-pulls")
                            .flex_none()
                            .text_color(theme.text_secondary)
                            .cursor_pointer()
                            .hover(|s| s.text_color(theme.text_primary))
                            .on_click(move |_, _, cx| {
                                navigate(Route::Pulls { ws: slug.clone(), tab: Default::default(), q: String::new() }, cx)
                            })
                            .child("Pull requests"),
                    )
                    .child(div().flex_none().text_color(theme.text_tertiary).child("›"))
                    .child(div().flex_none().text_color(theme.text_primary).child(key))
            }
            PullMode::Peek => div()
                .text_color(theme.text_secondary)
                .children(path.map(|p| format!("{}/{}#{}", p.owner, p.repo, p.number))),
        };
        let changes = format!("Changes {}", head.spec.changed_files);
        let chosen = usize::from(matches!(self.view, PullView::Changes(_)) && self.mode == PullMode::Page);
        let tabs = selector("pull-view", &["Overview", &changes], Some(chosen), {
            let view = cx.entity().downgrade();
            move |ix, _, cx| {
                let _ = view.update(cx, |v, cx| {
                    let to = if ix == 0 { PullView::Overview } else { PullView::Changes(Default::default()) };
                    v.show(to, cx);
                });
            }
        }, cx);
        div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .h(px(44.0))
            .px(px(16.0))
            .border_b_1()
            .border_color(theme.border_primary)
            .when(self.mode == PullMode::Page, |h| h.bg(theme.bg_primary))
            .child(place.flex_1().min_w_0().text_size(px(TEXT)))
            .child(tabs)
            .child(
                div()
                    .id("open-github")
                    .flex_none()
                    .px(px(8.0))
                    .h(px(22.0))
                    .flex()
                    .items_center()
                    .rounded(px(CONTROL_RADIUS))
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
            .child(icon_action("pull-more", Icon::VerticalChevrons, "More", cx).on_click(cx.listener(|v, e: &gpui::ClickEvent, window, cx| {
                v.open_more(Some(e.position()), window, cx)
            })))
            .child(icon_action("copy-link", Icon::Link, "Copy link", cx).on_click(move |_, _, cx| {
                if let Some(link) = &link {
                    cx.write_to_clipboard(ClipboardItem::new_string(link.clone()));
                    Toasts::push(StateTone::Success, "Copied the link", cx);
                }
            }))
            .when(self.mode == PullMode::Page, |row| row.child(self.merge_bar.clone()))
            .child(
                icon_action(
                    "toggle-properties",
                    Icon::RightSideBar,
                    if collapsed { "Show properties" } else { "Hide properties" },
                    cx,
                )
                .on_click(move |_, _, cx| {
                    Settings::update(cx, |s| match on_changes {
                        true => s.changes_properties_collapsed = !s.changes_properties_collapsed,
                        false => s.properties_collapsed = !s.properties_collapsed,
                    })
                }),
            )
            .when(self.mode == PullMode::Peek, |row| {
                row.child(
                    icon_action("expand", Icon::Maximize, "Open as a page (Enter)", cx)
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(PullEvent::Expand))),
                )
                .child(
                    icon_action("close-peek", Icon::Close, "Close (Esc)", cx)
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(PullEvent::Close))),
                )
            })
            .into_any_element()
    }

    /// The state badge, author and branches under the title.
    fn render_byline(&self, head: &PullHead, cx: &App) -> AnyElement {
        let theme = theme(cx);
        let replica = &self.workspace.read(cx).replica;
        let (login, url) = person(replica, head.author.as_ref());
        let head_branch = match (&head.head.repo, &head.head.owner) {
            (None, _) => "unknown repository".to_owned(),
            (Some(r), Some(owner)) if *r != head.repo => format!("{owner}:{}", head.head.name),
            _ => head.head.name.clone(),
        };
        let what = match head.state {
            PullState::Merged => {
                let by = head.merged_by.as_ref().map(|u| person(replica, Some(u)).0);
                let when = head.merged_at.map(|t| format!(" {}", AccountPage::when(t, cx))).unwrap_or_default();
                format!("merged into {}{}{when}", head.base.name, by.map(|b| format!(" by {b}")).unwrap_or_default())
            }
            PullState::Closed => format!("closed this, which was to merge into {}", head.base.name),
            PullState::Open => format!("wants to merge into {} from", head.base.name),
        };
        let branch = |id: &'static str, name: String| {
            let copy = name.clone();
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(2.0))
                .child(
                    div()
                        .px(px(4.0))
                        .rounded(px(CONTROL_RADIUS))
                        .bg(theme.bg_elevated)
                        .text_color(theme.text_primary)
                        .child(name),
                )
                .child(icon_action(id, Icon::Copy, "Copy the branch name", cx).on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                    Toasts::push(StateTone::Success, "Copied the branch name", cx);
                }))
        };
        div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .text_size(px(TEXT))
            .text_color(theme.text_secondary)
            .child(state_badge_of(head, 16.0, &theme))
            .child(div().text_color(theme.text_primary).child(state_label(head)))
            .child(Avatar::new(login.clone()).url(url).size(16.0))
            .child(div().text_color(theme.text_primary).child(login))
            .child(what)
            .when(head.state == PullState::Open, |row| row.child(branch("copy-head", head_branch)))
            .into_any_element()
    }

    /// Every layer of the stack the replica holds, this one outlined (plan 17 §4.1).
    fn render_stack(&self, head: &PullHead, cx: &App) -> Option<AnyElement> {
        let place = head.stack.as_ref()?;
        let theme = theme(cx);
        let replica = &self.workspace.read(cx).replica;
        let members = review::stack(replica, head);
        let mut row = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(4.0))
            .text_size(px(SMALL))
            .child(div().text_color(theme.text_tertiary).child(format!("Stack · {} layers", place.size)));
        for (ix, p) in members.into_iter().enumerate() {
            let here = p.id == self.pull;
            let route = review::pull_route(&self.slug, replica, &p.id, PullView::Overview);
            if ix > 0 {
                row = row.child(div().text_color(theme.text_tertiary).child("›"));
            }
            row = row.child(
                div()
                    .id(("stack", ix))
                    .h(px(CONTROL_HEIGHT - 6.0))
                    .px(px(6.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .rounded(px(CONTROL_RADIUS))
                    .border_1()
                    .border_color(if here { theme.control_active } else { theme.border_primary })
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.selection_bg))
                    .on_click(move |_, _, cx| {
                        if let Some(r) = &route {
                            navigate(r.clone(), cx);
                        }
                    })
                    .child(state_badge_of(&p.spec, 12.0, &theme))
                    .child(div().text_color(theme.text_primary).child(format!("#{}", p.spec.number)))
                    .children(checks_badge(p.spec.checks, 12.0, &theme)),
            );
        }
        Some(row.into_any_element())
    }

    fn render_merge_card(&self, head: &PullHead, cx: &App) -> AnyElement {
        let theme = theme(cx);
        let w = self.workspace.read(cx);
        let replica = &w.replica;
        let (mut headline, lines) = review::merge_status(replica, head);
        // A merge in flight shows at once (§7.2).
        if w.pending.merging(&self.pull) {
            headline = review::StatusLine { tone: StateTone::Active, text: "Merging…".to_owned() };
        }
        let issue = self.merge_bar.read(cx).issue().cloned();
        let line = |tone: StateTone, text: String, strong: bool| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(state_badge(tone, if strong { 18.0 } else { 14.0 }, &theme))
                .child(
                    div()
                        .text_size(px(if strong { HEADING } else { TEXT }))
                        .text_color(if strong { theme.text_primary } else { theme.text_secondary })
                        .child(text),
                )
        };
        div()
            .id("merge-status")
            .flex()
            .flex_col()
            .gap(px(6.0))
            .p(px(12.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(theme.border_primary)
            .bg(theme.bg_primary)
            .child(line(headline.tone, headline.text, true))
            .children(lines.into_iter().map(|l| line(l.tone, l.text, false).pl(px(4.0))))
            .children(issue.map(|issue| match issue {
                // "The PR changed while you looked" (§7.3): what changed, and the way on.
                MergeIssue::Moved { moved, .. } => div()
                    .mt(px(4.0))
                    .pt(px(8.0))
                    .border_t_1()
                    .border_color(theme.border_primary)
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(line(StateTone::Queued, moved.headline(), false))
                    .child(MergeBar::moved_body(&moved, &self.merge_bar, cx).pl(px(22.0))),
                MergeIssue::Refused(why) => line(StateTone::Failure, format!("GitHub refused: {why}"), false).pl(px(4.0)),
            }))
            .into_any_element()
    }

    fn render_threads(&self, head: &PullHead, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = theme(cx);
        let open = self.threads_open;
        let (total, unresolved, cards) = self.thread_cards(head, open, cx);
        if total == 0 {
            return None;
        }
        let summary = div()
            .id("threads-summary")
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .cursor_pointer()
            .on_click(cx.listener(|view, _, _, cx| {
                view.threads_open = !view.threads_open;
                cx.notify();
            }))
            .child(if open { Icon::ChevronDown } else { Icon::ChevronRight }.svg(10.0, theme.text_tertiary))
            .child(div().text_size(px(HEADING)).text_color(theme.text_primary).child("Review threads"))
            .child(div().text_color(theme.text_tertiary).child(format!("{unresolved} unresolved of {total}")));
        Some(div().flex().flex_col().gap(px(6.0)).child(summary).children(cards).into_any_element())
    }

    /// How many review threads there are and how many are unresolved, and, when `open`, a
    /// read-only card for each.
    fn thread_cards(&self, head: &PullHead, open: bool, cx: &App) -> (u32, u32, Vec<AnyElement>) {
        let theme = theme(cx);
        let replica = &self.workspace.read(cx).replica;
        let threads = replica.threads_on(&self.pull);
        let (total, unresolved) = if threads.is_empty() {
            (head.threads.total, head.threads.unresolved)
        } else {
            let s = circular_types::pull::ThreadSummary::of(threads.iter().map(|t| &t.spec));
            (s.total, s.unresolved)
        };
        let mut cards = Vec::new();
        if open {
            for (ix, t) in threads.iter().enumerate() {
                let first = t.spec.comments.first().and_then(|c| replica.review_comments.get(c));
                let (who, url) = person(replica, first.and_then(|c| c.spec.author.as_ref()));
                let kind = first.and_then(|c| c.spec.author.as_ref()).map_or(ReviewerKind::Human, |a| replica.reviewer_kind(a));
                let line = match &t.spec.subject {
                    circular_types::pull::ThreadSubject::Line { line, .. } => format!("{}:{line}", t.spec.path),
                    circular_types::pull::ThreadSubject::File => t.spec.path.clone(),
                };
                let words = first
                    .map(|c| c.spec.body.lines().next().unwrap_or_default().to_owned())
                    .unwrap_or_default();
                let state = if t.spec.resolved {
                    "Resolved"
                } else if t.spec.outdated {
                    "Outdated"
                } else {
                    ""
                };
                cards.push(
                    div()
                        .id(("thread", ix))
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .p(px(8.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(theme.border_primary)
                        .bg(theme.bg_primary)
                        .when(t.spec.resolved, |c| c.opacity(0.7))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .text_size(px(SMALL))
                                .child(Icon::Comment.svg(11.0, theme.text_tertiary))
                                .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(theme.text_secondary).child(line))
                                .child(div().text_color(theme.text_tertiary).child(state))
                                .child(div().text_color(theme.text_tertiary).child(format!("{}", t.spec.comments.len()))),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .child(Avatar::new(who.clone()).url(url).size(16.0))
                                .child(div().flex_none().text_color(theme.text_primary).child(who))
                                .children(rt::kind_pill(kind).map(|t| tag(t, &theme)))
                                .child(div().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(theme.text_secondary).child(words)),
                        )
                        .into_any_element(),
                );
            }
            if threads.is_empty() {
                cards.push(div().text_color(theme.text_tertiary).child("Loading…").into_any_element());
            }
        }
        (total, unresolved, cards)
    }

    fn render_activity(&mut self, head: &Object<PullHead>, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        let entries = review::activity(&self.workspace.read(cx).replica, head);
        let mut col = div().flex().flex_col().gap(px(8.0)).child(
            div().mt(px(8.0)).mb(px(4.0)).text_size(px(HEADING)).text_color(theme.text_primary).child("Activity"),
        );
        let line = |login: String, url: String, what: String, when: String| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .text_size(px(TEXT))
                .child(Avatar::new(login.clone()).url(url).size(16.0))
                .child(div().flex_none().text_color(theme.text_primary).child(login))
                .child(div().flex_1().min_w_0().text_color(theme.text_secondary).child(what))
                .child(div().flex_none().text_color(theme.text_tertiary).child(when))
        };
        let expanded = Settings::get(cx).ai_expanded;
        for entry in entries {
            let when = AccountPage::when(entry.at(), cx);
            let replica = &self.workspace.read(cx).replica;
            let el: AnyElement = match entry {
                Activity::Opened { by, .. } => {
                    let (l, u) = person(replica, by.as_ref());
                    line(l, u, "opened this pull request".into(), when).into_any_element()
                }
                Activity::Pushed { ordinal, kind, by, .. } => {
                    let (l, u) = person(replica, by.as_ref());
                    let how = match kind {
                        circular_types::pull::RevisionKind::ForcePush => " (force push)",
                        circular_types::pull::RevisionKind::BaseChanged => " (base changed)",
                        _ => "",
                    };
                    line(l, u, format!("pushed v{ordinal}{how}"), when).into_any_element()
                }
                Activity::Merged { by, .. } => {
                    let (l, u) = person(replica, by.as_ref());
                    line(l, u, format!("merged into {}", head.spec.base.name), when).into_any_element()
                }
                Activity::Closed { .. } => {
                    div().text_color(theme.text_secondary).child(format!("Closed · {when}")).into_any_element()
                }
                Activity::Review { id, .. } => {
                    let Some(r) = replica.reviews.get(&id).cloned() else {
                        continue;
                    };
                    let on_files = replica.review_comments.values().filter(|c| c.spec.review.as_ref() == Some(&id)).count();
                    let (l, u) = person(replica, r.spec.author.as_ref());
                    let verb = match r.spec.state {
                        ReviewState::Approved => "approved",
                        ReviewState::ChangesRequested => "requested changes",
                        ReviewState::Commented => "reviewed",
                        ReviewState::Dismissed => "reviewed (dismissed)",
                    };
                    let files = match on_files {
                        0 => String::new(),
                        1 => " · 1 comment on files".to_owned(),
                        n => format!(" · {n} comments on files"),
                    };
                    let tone = ReviewerState::from(r.spec.state).tone();
                    let kind = r.spec.author.as_ref().map_or(ReviewerKind::Human, |a| replica.reviewer_kind(a));
                    let fold = Fold::of_one(kind, None, expanded);
                    let key = id.to_string();
                    if !fold.is_open() && !self.unfolded.contains(&key) {
                        let words = rt::first_words(&r.spec.body);
                        let what = if words.is_empty() { format!("{verb}{files}") } else { format!("{verb}{files} · {words}") };
                        self.folded_entry(key, (l, u), what, kind, false, cx)
                    } else {
                        let header = line(l, u, format!("{verb}{files}"), when)
                            .children(rt::kind_pill(kind).map(|t| tag(t, &theme)))
                            .child(state_badge(tone, 14.0, &theme));
                        if r.spec.body.trim().is_empty() {
                            header.into_any_element()
                        } else {
                            let text = reader(&mut self.readers, &self.links, id.as_str(), &r.spec.body, cx);
                            card(&theme).child(header).child(text).into_any_element()
                        }
                    }
                }
                Activity::Comment { id, .. } => {
                    let Some(c) = replica.comments.get(&id).cloned() else {
                        continue;
                    };
                    let (l, u) = person(replica, c.spec.author.as_ref());
                    let kind = c.spec.author.as_ref().map_or(ReviewerKind::Human, |a| replica.reviewer_kind(a));
                    let fold = Fold::of_one(kind, c.spec.minimized.as_deref(), expanded);
                    let key = id.to_string();
                    if !fold.is_open() && !self.unfolded.contains(&key) {
                        let what = match &fold {
                            Fold::Minimized(why) => format!("commented · hidden as {}", why.replace('_', " ").to_lowercase()),
                            _ => format!("commented · {}", rt::first_words(&c.spec.body)),
                        };
                        self.folded_entry(key, (l, u), what, kind, true, cx)
                    } else {
                        let text = reader(&mut self.readers, &self.links, id.as_str(), &c.spec.body, cx);
                        let header = line(l, u, "commented".into(), when).children(rt::kind_pill(kind).map(|t| tag(t, &theme)));
                        let unfold = (!fold.is_open()).then(|| {
                            let key = key.clone();
                            icon_action(SharedString::from(format!("fold-{key}")), Icon::ChevronUp, "Fold", cx).on_click(cx.listener(
                                move |view, _, _, cx| {
                                    view.unfolded.remove(&key);
                                    cx.notify();
                                },
                            ))
                        });
                        card(&theme).child(header.children(unfold)).child(text).into_any_element()
                    }
                }
            };
            col = col.child(el);
        }
        let me = {
            let w = self.workspace.read(cx);
            person(&w.replica, Some(&w.me))
        };
        for (ix, body) in self.sending.clone().iter().enumerate() {
            let text = reader(&mut self.readers, &self.links, &format!("sending-{ix}"), body, cx);
            col = col.child(
                // Drawn as it will be once GitHub has it (D103): a comment from just now.
                card(&theme)
                    .child(line(me.0.clone(), me.1.clone(), "commented".into(), AccountPage::when(platform::now(), cx)))
                    .child(text),
            );
        }
        col.into_any_element()
    }

    /// A review or comment by a bot or an AI reviewer, or one GitHub hides, folded to one line
    /// (D176) that unfolds on a click.
    fn folded_entry(&self, key: String, (login, url): (String, String), what: String, kind: ReviewerKind, comment: bool, cx: &Context<Self>) -> AnyElement {
        let theme = theme(cx);
        div()
            .id(SharedString::from(format!("folded-{key}")))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .px(px(if comment { 10.0 } else { 0.0 }))
            .text_size(px(TEXT))
            .cursor_pointer()
            .hover(|s| s.bg(theme.selection_bg))
            .rounded(px(CONTROL_RADIUS))
            .on_click(cx.listener(move |view, _, _, cx| {
                view.unfolded.insert(key.clone());
                cx.notify();
            }))
            .child(Avatar::new(login.clone()).url(url).size(16.0))
            .child(div().flex_none().text_color(theme.text_secondary).child(login))
            .children(rt::kind_pill(kind).map(|t| tag(t, &theme)))
            .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(theme.text_tertiary).child(what))
            .child(Icon::ChevronDown.svg(11.0, theme.text_tertiary))
            .into_any_element()
    }

    fn render_composer(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        let editor: AnyElement = if self.composing {
            release_outside(div(), &self.composer_focus)
                .id("composer-editor")
                .cursor_text()
                .track_focus(&self.composer_focus)
                .on_key_down(cx.listener(Self::on_composer_key))
                .child(self.composer.input_element(&self.composer_focus, cx.entity().downgrade()))
                .into_any_element()
        } else {
            div()
                .id("composer")
                .cursor_text()
                .on_click(cx.listener(|view, _, window, cx| view.start_composing(window, cx)))
                .child(self.composer.static_element())
                .into_any_element()
        };
        card(&theme)
            .border_color(if self.composing { theme.control_active } else { theme.border_primary })
            .min_h(px(64.0))
            .child(editor)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .text_size(px(SMALL))
                    .text_color(theme.text_tertiary)
                    .child(if primary_is_cmd() { "⌘Enter posts" } else { "Ctrl+Enter posts" }),
            )
            .into_any_element()
    }

    /// The properties column: reviewers, checks, what it closes, assignees and labels.
    fn render_properties(&self, head: &PullHead, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        let can = self.can_update(cx);
        let h_reviewers = self.edit_heading("Reviewers", "edit-reviewers", None, true, cx);
        let h_assignees = self.edit_heading("Assignees", "edit-assignees", Some(PullField::Assignees), can, cx).mt(px(12.0));
        let h_labels = self.edit_heading("Labels", "edit-labels", Some(PullField::Labels), can, cx).mt(px(12.0));
        let h_milestone = self.edit_heading("Milestone", "edit-milestone", Some(PullField::Milestone), can, cx).mt(px(12.0));
        let replica = &self.workspace.read(cx).replica;
        let mut col = div().flex().flex_col().gap(px(2.0)).text_size(px(TEXT));

        col = col.child(h_reviewers);
        // People first; bots and AI reviewers under their own subheading, muted (§4.1).
        let (people, machines) = review::reviewer_groups(replica, head);
        if people.is_empty() && machines.is_empty() {
            col = col.child(muted_row("No reviewers", &theme));
        }
        let ai_heading = (!machines.is_empty()).then(|| {
            div().mt(px(6.0)).px(px(8.0)).text_size(px(SMALL)).text_color(theme.text_tertiary).child("AI")
        });
        let humans = people.len();
        let rows: Vec<AnyElement> = people
            .into_iter()
            .chain(machines)
            .enumerate()
            .map(|(ix, (who, state, kind))| {
                let (name, url) = match &who {
                    Reviewer::User(u) => person(replica, Some(u)),
                    Reviewer::Team { slug, .. } => (format!("@{slug}"), String::new()),
                };
                let machine = !kind.is_human();
                let words = match &who {
                    Reviewer::User(u) if machine => match review::comments_by(replica, &self.pull, u) {
                        0 => state.label().to_owned(),
                        n => format!("{n} comment{}", if n == 1 { "" } else { "s" }),
                    },
                    _ => state.label().to_owned(),
                };
                div()
                    .id(("reviewer", ix))
                    .h(px(28.0))
                    .px(px(8.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(Avatar::new(name.clone()).url(url).size(16.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_color(if machine { theme.text_secondary } else { theme.text_primary })
                            .child(name),
                    )
                    .children((kind == ReviewerKind::Bot).then(|| tag("bot", &theme)))
                    .child(state_badge(state.tone(), 14.0, &theme))
                    .child(div().flex_none().text_size(px(SMALL)).text_color(theme.text_tertiary).child(words))
                    .into_any_element()
            })
            .collect();
        let mut rows = rows.into_iter();
        col = col.children(rows.by_ref().take(humans)).children(ai_heading).children(rows);

        col = col.child(heading("Checks", &theme).mt(px(12.0)));
        col = col.child(
            div()
                .h(px(28.0))
                .px(px(8.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .children(checks_badge(head.checks, 14.0, &theme))
                .child(div().text_color(theme.text_secondary).child(checks_text(head.checks))),
        );
        match &self.checks {
            None if head.checks.is_some() => col = col.child(muted_row("Loading…", &theme)),
            Some(Err(e)) => {
                col = col.child(
                    div().px(px(8.0)).text_size(px(SMALL)).text_color(theme.state_color(StateTone::Failure)).child(format!("Couldn't read the checks: {e}")),
                )
            }
            Some(Ok(checks)) => {
                let mut runs: Vec<_> = checks.checks.iter().collect();
                // Failing first, then running, then the rest, each by name.
                runs.sort_by_key(|c| (check_rank(c.state), c.name.clone()));
                for (ix, c) in runs.into_iter().enumerate() {
                    let url = c.url.clone();
                    col = col.child(
                        div()
                            .id(("check", ix))
                            .h(px(26.0))
                            .px(px(8.0))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .rounded(px(CONTROL_RADIUS))
                            .when(url.is_some(), |r| r.cursor_pointer().hover(|s| s.bg(theme.selection_bg)))
                            .on_click(move |_, _, _| {
                                if let Some(url) = &url {
                                    platform::open_tab(url);
                                }
                            })
                            .child(state_badge(check_tone(c.state), 12.0, &theme))
                            .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(theme.text_secondary).child(c.name.clone()))
                            .when(c.required, |r| r.child(div().text_size(px(SMALL)).text_color(theme.text_tertiary).child("required"))),
                    );
                }
            }
            None => {}
        }

        if !head.closes.is_empty() {
            col = col.child(heading("Closes", &theme).mt(px(12.0)));
            for (ix, issue) in head.closes.iter().enumerate() {
                col = col.child(issue_row(&self.slug, replica, issue, ix, cx));
            }
        }

        col = col.child(h_assignees);
        if head.assignees.is_empty() {
            col = col.child(muted_row("No one", &theme));
        }
        for u in &head.assignees {
            let (login, url) = person(replica, Some(u));
            col = col.child(
                div()
                    .h(px(28.0))
                    .px(px(8.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(Avatar::new(login.clone()).url(url).size(16.0))
                    .child(div().text_color(theme.text_primary).child(login)),
            );
        }

        col = col.child(h_labels);
        let labels: Vec<AnyElement> = head
            .labels
            .iter()
            .filter_map(|l| replica.labels.get(l))
            .map(|l| label_pill(&l.spec.name, &l.spec.color, cx).into_any_element())
            .collect();
        if labels.is_empty() {
            col = col.child(muted_row("None", &theme));
        } else {
            col = col.child(div().flex().flex_row().flex_wrap().gap(px(4.0)).px(px(8.0)).children(labels));
        }
        col = col.child(h_milestone);
        col = match head.milestone.as_ref().and_then(|m| replica.milestones.get(m)) {
            Some(m) => col.child(div().px(px(8.0)).text_color(theme.text_primary).child(m.spec.title.clone())),
            None => col.child(muted_row("None", &theme)),
        };
        col.into_any_element()
    }

    /// The properties column, sliding with `open` (0 shut, 1 open).
    fn render_properties_column(&self, head: &PullHead, open: f32, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = theme(cx);
        let properties = (open > 0.0).then(|| self.render_properties(head, cx));
        properties.map(|properties| {
            let inner = div()
                .id("pull-properties")
                .w(px(280.0))
                .flex_none()
                .h_full()
                .overflow_y_scroll()
                .border_l_1()
                .border_color(theme.border_primary)
                .bg(theme.bg_secondary)
                .p(px(12.0))
                .child(properties);
            div().flex_none().h_full().w(px(280.0 * open)).overflow_hidden().child(inner).into_any_element()
        })
    }
}

impl TextFieldHost for PullPage {
    fn text_field(&mut self) -> Option<&mut TextField> {
        match &mut self.editing {
            Some(Editing::Title(field)) => Some(field),
            Some(Editing::Body { .. }) => Some(&mut self.body.field),
            None => self.composing.then_some(&mut self.composer.field),
        }
    }

    fn text_field_changed(&mut self, cx: &mut Context<Self>) {
        cx.notify();
    }
}

impl Render for PullPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let held = self.workspace.read(cx).replica.pulls.get(&self.pull).cloned();
        let gone = held.is_none();
        if let Some(h) = held {
            self.last = Some(h);
        }
        let Some(head) = self.last.clone() else {
            return div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(theme.text_tertiary)
                .child("This pull request isn't in the workspace's review repos.")
                .into_any_element();
        };
        // Writes in flight show at once (D103).
        let (head, shown_body) = match self.shown(cx) {
            Some((spec, body)) => (Object { spec, ..head }, body),
            None => (head, None),
        };
        let banner = self.render_token_banner(cx);
        let review_bar = (self.mode == PullMode::Page).then(|| self.review_bar.clone());
        let header = self.render_header(&head, cx);
        if matches!(self.view, PullView::Changes(_)) && self.mode == PullMode::Page {
            if self.changes.is_none() {
                self.follow_changes(cx);
            }
            let collapsed = Settings::get(cx).changes_properties_collapsed;
            let open = self.changes_properties.amount(!collapsed, window, cx);
            let properties = self.render_properties_column(&head.spec, open, cx);
            return div()
                .size_full()
                .flex()
                .flex_col()
                .relative()
                .child(header)
                .children(banner)
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .flex_row()
                        .child(div().flex_1().min_w_0().h_full().children(self.changes.clone()))
                        .children(properties),
                )
                .children(review_bar)
                .children(self.menu.clone())
                .into_any_element();
        }
        let body: AnyElement = match (&shown_body, &self.detail) {
            (Some(text), _) => self.render_body(text, cx),
            (None, Load::Failed(e)) => {
                let e = e.clone();
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .text_color(theme.state_color(StateTone::Failure))
                    .child(format!("Couldn't read the pull request: {e}"))
                    .child(DialogButton::new("retry-pull", "Retry", None).on_click(cx.listener(|view, _, _, cx| {
                        // The failed open still counts as a viewer; this one replaces it.
                        let pull = view.pull.clone();
                        view.workspace.update(cx, |w, _| w.close_pull(&pull));
                        view.load(cx);
                    })))
                    .into_any_element()
            }
            (None, _) => div().text_color(theme.text_tertiary).child("Loading…").into_any_element(),
        };
        let title = self.render_title(&head.spec, cx);
        let byline = self.render_byline(&head.spec, cx);
        let stack = self.render_stack(&head.spec, cx);
        let merge = self.render_merge_card(&head.spec, cx);
        let threads = self.render_threads(&head.spec, cx);
        let activity = self.render_activity(&head, cx);
        let composer = self.render_composer(cx);
        let content = div()
            .w_full()
            .max_w(px(760.0))
            .px(px(if self.mode == PullMode::Page { 48.0 } else { 32.0 }))
            .py(px(28.0))
            .flex()
            .flex_col()
            .gap(px(12.0))
            .when(gone, |col| {
                col.child(
                    div()
                        .text_size(px(TEXT))
                        .text_color(theme.state_color(StateTone::Queued))
                        .child("This pull request has left the workspace's review repos. It shows as it last was."),
                )
            })
            .child(title)
            .child(byline)
            .children(stack)
            .child(body)
            .child(merge)
            .children(threads)
            .child(div().mt(px(12.0)).border_t_1().border_color(theme.border_primary))
            .child(activity)
            .child(composer);
        let main = div()
            .id("pull-main")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .items_center()
            .child(content);
        let collapsed = Settings::get(cx).properties_collapsed;
        let open = self.properties.amount(!collapsed, window, cx);
        let properties = self.render_properties_column(&head.spec, open, cx);
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .child(header)
            .children(banner)
            .child(div().flex_1().min_h_0().flex().flex_row().child(main).children(properties))
            .children(review_bar)
            .children(self.menu.clone())
            .into_any_element()
    }
}

/// Follows links to issues and pull requests the replica holds in Circular; anything else
/// opens as a URL.
pub fn link_handler(workspace: &Entity<WorkspaceState>, slug: &Slug) -> LinkHandler {
    let (workspace, slug) = (workspace.downgrade(), slug.clone());
    Rc::new(move |url, _window, cx| {
        let Some(w) = workspace.upgrade() else {
            return false;
        };
        let Some(route) = review::github_route(&slug, &w.read(cx).replica, url, crate::session::Session::github_url(cx)) else {
            return false;
        };
        navigate_with(route, History::Push, cx);
        true
    })
}

/// A user's login and avatar, or GitHub's ghost for a deleted account.
fn person(replica: &Replica, user: Option<&UserId>) -> (String, String) {
    user.and_then(|u| replica.users.get(u))
        .map_or_else(|| ("ghost".to_owned(), String::new()), |u| (u.spec.login.clone(), u.spec.avatar_url.clone()))
}

/// "Open", "Draft", "Merged" or "Closed".
pub fn state_label(pull: &PullHead) -> &'static str {
    match pull.state {
        PullState::Open if pull.draft => "Draft",
        PullState::Open => "Open",
        PullState::Merged => "Merged",
        PullState::Closed => "Closed",
    }
}

/// A pull request's state as a rounded square in `status_icon`'s style (plan 17 §3.1): open,
/// a dashed draft, merged, closed, or queued to merge.
pub fn state_badge_of(pull: &PullHead, size: f32, theme: &Theme) -> gpui::Div {
    let badge = div()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(size))
        .rounded(px(size * 0.2));
    let (icon, color): (Icon, Hsla) = match pull.state {
        PullState::Open if pull.draft => {
            return badge
                .border_1()
                .border_dashed()
                .border_color(theme.text_tertiary)
                .child(Icon::PullDraft.svg(size * 0.6, theme.text_tertiary));
        }
        PullState::Open if pull.queue.is_some() => (Icon::Merge, theme.state_color(StateTone::Queued)),
        PullState::Open => (Icon::PullRequest, theme.state_color(StateTone::Success)),
        // GitHub's merged purple, as statuses use GitHub's option colors.
        PullState::Merged => (Icon::Merge, option_color("PURPLE")),
        PullState::Closed => (Icon::PullRequest, theme.state_color(StateTone::Failure)),
    };
    badge.bg(Theme::dim(color, 0.25)).child(icon.svg(size * 0.6, color))
}

fn check_tone(state: CheckState) -> StateTone {
    match state {
        CheckState::Passing => StateTone::Success,
        CheckState::Failing => StateTone::Failure,
        CheckState::Pending => StateTone::Queued,
    }
}

fn check_rank(state: CheckState) -> u8 {
    match state {
        CheckState::Failing => 0,
        CheckState::Pending => 1,
        CheckState::Passing => 2,
    }
}

/// The checks' rollup as a state badge, if the head has checks.
pub fn checks_badge(checks: Option<CheckSummary>, size: f32, theme: &Theme) -> Option<gpui::Div> {
    checks.map(|c| state_badge(check_tone(c.state), size, theme))
}

/// "1 / 12 failing", "3 pending", "12 passing" or "No checks".
pub fn checks_text(checks: Option<CheckSummary>) -> String {
    match checks {
        None => "No checks".to_owned(),
        Some(c) if c.failing > 0 => format!("{} / {} failing", c.failing, c.total),
        Some(c) if c.pending > 0 => format!("{} / {} pending", c.pending, c.total),
        Some(c) => format!("{} passing", c.total),
    }
}

fn card(theme: &Theme) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .p(px(10.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(theme.border_primary)
        .bg(theme.bg_primary)
}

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

fn muted_row(text: &'static str, theme: &Theme) -> gpui::Div {
    div().h(px(28.0)).px(px(8.0)).flex().items_center().text_color(theme.text_tertiary).child(text)
}

fn primary_is_cmd() -> bool {
    metor_gpui::is_mac()
}

/// An issue as a line: its status, key and title. A click opens its page.
fn issue_row(slug: &Slug, replica: &Replica, issue: &IssueId, ix: usize, cx: &App) -> AnyElement {
    let theme = theme(cx);
    let Some(head) = replica.issues.get(issue) else {
        return div().into_any_element();
    };
    let ws = replica.workspace.as_ref().map(|w| &w.spec);
    let status = replica.item_of(issue).and_then(|i| ws?.status(i.spec.status.as_ref()?));
    let color = status.map_or(theme.text_tertiary, |s| option_color(&s.color));
    let key = issue_path(replica, issue).map(|p| format!("{}#{}", p.repo, p.number));
    let route = issue_route(slug, replica, issue);
    div()
        .id(("closes", ix))
        .h(px(28.0))
        .px(px(8.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .rounded(px(CONTROL_RADIUS))
        .cursor_pointer()
        .hover(|s| s.bg(theme.selection_bg))
        .on_click(move |_, _, cx| {
            if let Some(r) = &route {
                navigate(r.clone(), cx);
            }
        })
        .child(status_icon(status.map(|s| s.category), color, 13.0))
        .child(div().flex_none().text_color(theme.text_tertiary).children(key))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_color(if head.spec.state == IssueState::Open { theme.text_primary } else { theme.text_secondary })
                .child(head.spec.title.clone()),
        )
        .into_any_element()
}

/// A pull request as a row on the issue page (plan 17 §4.2): state, key, title, checks and
/// review decision. Merged and closed ones are dimmed. A click peeks it.
pub fn pull_row(replica: &Replica, pull: &Object<PullHead>, ix: usize, cx: &App) -> AnyElement {
    let theme = theme(cx);
    let p = &pull.spec;
    let id = pull.id.clone();
    let decision = match p.review_decision {
        Some(circular_types::pull::ReviewDecision::Approved) => Some("Approved"),
        Some(circular_types::pull::ReviewDecision::ChangesRequested) => Some("Changes requested"),
        Some(circular_types::pull::ReviewDecision::ReviewRequired) => Some("Review required"),
        None => None,
    };
    div()
        .id(("pull-line", ix))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .h(px(30.0))
        .px(px(6.0))
        .rounded(px(CONTROL_RADIUS))
        .cursor_pointer()
        .hover(|s| s.bg(theme.selection_bg))
        .when(!p.is_open(), |r| r.opacity(0.6))
        .on_click(move |_, _, cx| crate::app::peek_pull(id.clone(), cx))
        .child(state_badge_of(p, 14.0, &theme))
        .child(div().flex_none().text_color(theme.text_tertiary).child(review::pull_key(replica, p)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_color(theme.text_primary)
                .child(p.title.clone()),
        )
        .children(checks_badge(p.checks, 14.0, &theme))
        .children(decision.map(|d| div().flex_none().text_size(px(SMALL)).text_color(theme.text_tertiary).child(d)))
        .into_any_element()
}

/// The PR chip on an issue's row or card (D173): the first open pull request that closes it,
/// its state and checks, and `+n` for more. A click peeks it.
pub fn pull_chip(replica: &Replica, issue: &IssueId, cx: &App) -> Option<AnyElement> {
    let open: Vec<&Object<PullHead>> = replica.pulls_closing(issue).into_iter().filter(|p| p.spec.is_open()).collect();
    let first = (*open.first()?).clone();
    let theme = theme(cx);
    let tip = SharedString::from(format!("{} · {}", review::pull_key(replica, &first.spec), first.spec.title));
    let id = first.id.clone();
    Some(
        div()
            .id(SharedString::from(format!("pull-chip-{issue}")))
            .flex_none()
            .h(px(CONTROL_HEIGHT - 8.0))
            .px(px(4.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(3.0))
            .rounded(px(metor_gpui::row::PILL_RADIUS))
            .border_1()
            .border_color(theme.border_primary)
            .text_size(px(SMALL))
            .text_color(theme.text_tertiary)
            .cursor_pointer()
            .hover(|s| s.bg(theme.selection_bg))
            .tooltip(move |_, cx| TooltipText::build(tip.clone(), cx))
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                crate::app::peek_pull(id.clone(), cx);
            })
            .child(state_badge_of(&first.spec, 12.0, &theme))
            .children(checks_badge(first.spec.checks, 10.0, &theme))
            .when(open.len() > 1, |c| c.child(format!("+{}", open.len() - 1)))
            .into_any_element(),
    )
}

/// The review or comment `key`'s text, laid out as Markdown from `readers`' cache, with links
/// followed in Circular.
fn reader(readers: &mut HashMap<String, Editor>, links: &LinkHandler, key: &str, text: &str, cx: &App) -> AnyElement {
    let reader = readers.entry(key.to_owned()).or_insert_with(|| {
        let mut e = Editor::new("", cx).with_scale(PROSE);
        e.on_link(links.clone());
        e
    });
    if reader.field.text != text {
        reader.field.set_text(text);
    }
    reader.idle_element(|_, _, _, _| {}).into_any_element()
}

/// What of the Overview is being edited in place (plan 17 §4, D175).
enum Editing {
    Title(Box<TextField>),
    /// The description, in `self.body`, with the text it was opened on.
    Body { base: String },
}

/// Editing the pull request (plan 17 §4): the title and description in place, its state, and
/// the properties' pickers. Every write shows at once and rolls back on failure (D103).
impl PullPage {
    /// The head and body as shown: the replica's with writes in flight applied.
    fn shown(&self, cx: &App) -> Option<(PullHead, Option<String>)> {
        let w = self.workspace.read(cx);
        w.pending.pull(&w.replica, &self.pull)
    }

    /// Whether the caller may edit the pull request; assumed until the viewer is read.
    fn can_update(&self, cx: &App) -> bool {
        self.workspace.read(cx).viewer(&self.pull).is_none_or(|v| v.can.update)
    }

    fn start_edit(&mut self, editing: Editing, window: &mut Window, cx: &mut Context<Self>) {
        self.editing = Some(editing);
        self.edit_focus.focus(window, cx);
        self.edit_blur = Some(cx.on_blur(&self.edit_focus, window, |view, window, cx| view.commit(window, cx)));
        cx.notify();
    }

    fn stop_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editing = None;
        self.edit_blur = None;
        if self.edit_focus.is_focused(window) {
            self.home.focus(window, cx);
        }
        cx.notify();
    }

    /// Edits the title in place.
    pub fn edit_title(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((head, _)) = self.shown(cx) else {
            return;
        };
        if !self.can_update(cx) {
            return;
        }
        // Multiline so a long title wraps as it does when shown; Enter still saves it.
        let mut field = TextField::new("Title", cx).font_size(px(TITLE)).multiline();
        crate::views::common::fill(&mut field, &head.title);
        self.start_edit(Editing::Title(Box::new(field)), window, cx);
    }

    /// `E`: edits the description in place, with the caret at `at` or the end. It is edited
    /// alone, from the text shown (D175).
    pub fn edit_body(&mut self, at: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_update(cx) || self.editing.is_some() {
            return;
        }
        let Some((_, Some(text))) = self.shown(cx) else {
            return;
        };
        if self.body.field.text != text {
            self.body.field.set_text(text.clone());
        }
        let at = at.unwrap_or(text.len());
        self.body.field.press(at, 1, false);
        self.body.field.release();
        self.start_edit(Editing::Body { base: text }, window, cx);
    }

    /// Ends the edit, saving what changed (CLAUDE.md: leaving keeps what was typed).
    fn commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editing) = self.editing.take() else {
            return;
        };
        self.stop_edit(window, cx);
        let shown = self.shown(cx);
        match editing {
            Editing::Title(field) => {
                let title = field.text.replace('\n', " ").trim().to_owned();
                if !title.is_empty() && shown.is_some_and(|(h, _)| h.title != title) {
                    self.patch(PullPatch { title: Some(title), ..Default::default() }, "save the title", cx);
                }
            }
            Editing::Body { base } => {
                let prose = self.body.field.text.clone();
                if prose != base {
                    self.save_body(base, prose, cx);
                }
            }
        }
    }

    /// Saves the description against `base`. GitHub's text having moved on since is a
    /// conflict: the editor opens again on what was typed, with GitHub's beside it.
    fn save_body(&mut self, base: String, prose: String, cx: &mut Context<Self>) {
        self.conflict = None;
        let pull = self.pull.clone();
        let edit = PullEdit::Patch(PullPatch { body: Some(BodyEdit { base, prose: prose.clone() }), ..Default::default() });
        let task = self.workspace.update(cx, |w, cx| w.pull_write(&pull, edit, cx));
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |view, cx| {
                let Err(Some(e)) = result else {
                    return;
                };
                let theirs = match &e {
                    circular_client::Error::Api { error, .. } if e.is(Code::EditConflict) => {
                        error.details.get("prose").and_then(|p| p.as_str()).map(str::to_owned)
                    }
                    _ => None,
                };
                match theirs {
                    Some(theirs) => {
                        view.conflict = Some(Conflict { theirs, mine: prose });
                        Toasts::push(StateTone::Queued, "The description changed on GitHub while you edited it", cx);
                    }
                    None => {
                        Toasts::push(StateTone::Failure, format!("Couldn't save the description: {e}"), cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Settles a conflict: keep what was typed over GitHub's text, or take GitHub's.
    fn settle_conflict(&mut self, mine: bool, cx: &mut Context<Self>) {
        let Some(c) = self.conflict.take() else {
            return;
        };
        if mine {
            self.save_body(c.theirs, c.mine, cx);
        }
        cx.notify();
    }

    fn patch(&mut self, patch: PullPatch, what: &'static str, cx: &mut Context<Self>) {
        let pull = self.pull.clone();
        self.workspace.update(cx, |w, cx| w.pull_edit(&pull, PullEdit::Patch(patch), what, cx));
    }

    fn on_edit_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        hold_key(event, cx);
        let ks = &event.keystroke;
        let title = matches!(self.editing, Some(Editing::Title(_)));
        if ks.key == "escape" || (ks.key == "enter" && (title || primary_modifier(&ks.modifiers))) {
            self.commit(window, cx);
            return;
        }
        let handled = match &mut self.editing {
            Some(Editing::Title(field)) => field.handle_key_down(event, cx),
            Some(Editing::Body { .. }) => self.body.handle_key_down(event, cx),
            None => false,
        };
        if handled {
            cx.notify();
        }
    }

    /// The header's "…": draft and ready, close and reopen, the branch, GitHub.
    fn open_more(&mut self, at: Option<gpui::Point<gpui::Pixels>>, window: &mut Window, cx: &mut Context<Self>) {
        let Some((head, _)) = self.shown(cx) else {
            return;
        };
        let can = self.can_update(cx);
        let mut choices = Vec::new();
        if can && head.state == PullState::Open {
            choices.push(match head.draft {
                true => Choice::new("ready", "Ready for review"),
                false => Choice::new("draft", "Convert to draft"),
            });
            choices.push(Choice::new("close", "Close pull request"));
        }
        if can && head.state == PullState::Closed {
            choices.push(Choice::new("reopen", "Reopen pull request"));
        }
        choices.push(Choice::new("branch", "Copy branch name"));
        choices.push(Choice::new("github", "Open on GitHub"));
        choices.push(Choice::new("ai", "Show AI comments expanded").checked(Settings::get(cx).ai_expanded));
        let spec = menu::Spec { kind: Kind::One, placeholder: "", at };
        let branch = head.head.name.clone();
        self.menu = Some(menu::open(
            choices,
            spec,
            move |view: &mut Self, pick, _, cx| {
                let Pick::Chose(id) = pick else {
                    return;
                };
                let patch = |p: PullPatch| Some(p);
                let (p, what) = match id.as_ref() {
                    "ready" => (patch(PullPatch { draft: Some(false), ..Default::default() }), "mark it ready for review"),
                    "draft" => (patch(PullPatch { draft: Some(true), ..Default::default() }), "convert it to a draft"),
                    "close" => (patch(PullPatch { state: Some(PullStateChange::Closed), ..Default::default() }), "close it"),
                    "reopen" => (patch(PullPatch { state: Some(PullStateChange::Open), ..Default::default() }), "reopen it"),
                    "branch" => {
                        cx.write_to_clipboard(ClipboardItem::new_string(branch.clone()));
                        Toasts::push(StateTone::Success, "Copied the branch name", cx);
                        (None, "")
                    }
                    "ai" => {
                        Settings::update(cx, |s| s.ai_expanded = !s.ai_expanded);
                        (None, "")
                    }
                    "github" => {
                        if let Some(p) = review::pull_path(&view.workspace.read(cx).replica, &view.pull) {
                            platform::open_tab(&format!("{}/{}/{}/pull/{}", crate::session::Session::github_url(cx), p.owner, p.repo, p.number));
                        }
                        (None, "")
                    }
                    _ => (None, ""),
                };
                if let Some(p) = p {
                    view.patch(p, what, cx);
                }
            },
            |view: &mut Self, id, _, cx| {
                if view.menu.as_ref().is_some_and(|m| m.entity_id() == id) {
                    view.menu = None;
                }
                cx.notify();
            },
            window,
            cx,
        ));
        cx.notify();
    }

    /// The reviewers picker (plan 17 §6.6): users and teams, requested ones checked.
    pub fn open_reviewers(&mut self, at: Option<gpui::Point<gpui::Pixels>>, window: &mut Window, cx: &mut Context<Self>) {
        let Some((head, _)) = self.shown(cx) else {
            return;
        };
        let w = self.workspace.read(cx);
        let requested: Vec<&Reviewer> = head.requests.iter().map(|r| &r.reviewer).collect();
        let mut users: Vec<_> = w.replica.users.values().filter(|u| head.author.as_ref() != Some(&u.id)).collect();
        users.sort_by(|a, b| a.spec.login.cmp(&b.spec.login));
        let mut choices: Vec<Choice> = users
            .into_iter()
            .map(|u| {
                let on = requested.iter().any(|r| matches!(r, Reviewer::User(id) if *id == u.id));
                Choice::new(format!("u:{}", u.id), u.spec.login.clone())
                    .section("People")
                    .leading(Leading::Avatar(Avatar::new(u.spec.login.clone()).url(u.spec.avatar_url.clone())))
                    .checked(on)
            })
            .collect();
        // Teams aren't mirrored: those the workspace names and those already asked anywhere.
        let mut teams: Vec<(TeamId, String)> = Vec::new();
        if let Some(access) = w.replica.workspace.as_ref().map(|ws| &ws.spec.access) {
            teams.extend([&access.members_team, &access.admins_team].into_iter().flatten().map(|t| (t.id.clone(), t.slug.clone())));
        }
        for p in w.replica.pulls.values() {
            for r in &p.spec.requests {
                if let Reviewer::Team { id, slug } = &r.reviewer {
                    teams.push((id.clone(), slug.clone()));
                }
            }
        }
        teams.sort_by(|a, b| a.1.cmp(&b.1));
        teams.dedup_by(|a, b| a.0 == b.0);
        choices.extend(teams.into_iter().map(|(id, slug)| {
            let on = requested.iter().any(|r| matches!(r, Reviewer::Team { id: t, .. } if *t == id));
            Choice::new(format!("t:{id}:{slug}"), format!("@{slug}")).section("Teams").checked(on)
        }));
        let spec = menu::Spec { kind: Kind::Several, placeholder: "Request a review…", at };
        self.menu = Some(menu::open(
            choices,
            spec,
            |view: &mut Self, pick, _, cx| {
                let Pick::Toggled(id, on) = pick else {
                    return;
                };
                let mut set = ReviewerSet::default();
                if let Some(u) = id.strip_prefix("u:") {
                    set.users.push(UserId::from(u.to_owned()));
                } else if let Some(t) = id.strip_prefix("t:") {
                    let team = t.split(':').next().unwrap_or_default();
                    set.teams.push(TeamId::from(team.to_owned()));
                }
                let edit = match on {
                    true => ReviewersEdit { add: set, remove: ReviewerSet::default() },
                    false => ReviewersEdit { add: ReviewerSet::default(), remove: set },
                };
                let pull = view.pull.clone();
                view.workspace.update(cx, |w, cx| w.pull_edit(&pull, PullEdit::Reviewers(edit), "change the reviewers", cx));
            },
            |view: &mut Self, id, _, cx| {
                if view.menu.as_ref().is_some_and(|m| m.entity_id() == id) {
                    view.menu = None;
                }
                cx.notify();
            },
            window,
            cx,
        ));
        cx.notify();
    }

    /// The assignees, labels or milestone picker, as the issue page's (plan 17 §4.2).
    pub fn open_field(&mut self, field: PullField, at: Option<gpui::Point<gpui::Pixels>>, window: &mut Window, cx: &mut Context<Self>) {
        let Some((head, _)) = self.shown(cx) else {
            return;
        };
        let w = self.workspace.read(cx);
        let (choices, kind, placeholder) = match field {
            PullField::Assignees => {
                let mut users: Vec<_> = w.replica.users.values().collect();
                users.sort_by(|a, b| a.spec.login.cmp(&b.spec.login));
                let choices = users
                    .into_iter()
                    .map(|u| {
                        Choice::new(u.id.to_string(), u.spec.login.clone())
                            .leading(Leading::Avatar(Avatar::new(u.spec.login.clone()).url(u.spec.avatar_url.clone())))
                            .checked(head.assignees.contains(&u.id))
                    })
                    .collect();
                (choices, Kind::Several, "Assign to…")
            }
            PullField::Labels => {
                let mut labels: Vec<_> = w.replica.labels.values().filter(|l| l.spec.repo == head.repo).collect();
                labels.sort_by_key(|l| l.spec.name.to_lowercase());
                let choices = labels
                    .into_iter()
                    .map(|l| {
                        Choice::new(l.id.to_string(), l.spec.name.clone())
                            .leading(Leading::Swatch(option_color(&l.spec.color)))
                            .checked(head.labels.contains(&l.id))
                    })
                    .collect();
                (choices, Kind::Several, "Add labels…")
            }
            PullField::Milestone => {
                let mut ms: Vec<_> = w.replica.milestones.values().filter(|m| m.spec.repo == head.repo).collect();
                ms.sort_by(|a, b| a.spec.title.cmp(&b.spec.title));
                let choices = std::iter::once(Choice::new("none", "No milestone").checked(head.milestone.is_none()))
                    .chain(ms.into_iter().map(|m| {
                        Choice::new(m.id.to_string(), m.spec.title.clone()).checked(head.milestone.as_ref() == Some(&m.id))
                    }))
                    .collect();
                (choices, Kind::One, "Set milestone…")
            }
        };
        let spec = menu::Spec { kind, placeholder, at };
        self.menu = Some(menu::open(
            choices,
            spec,
            move |view: &mut Self, pick, _, cx| {
                let (patch, what) = match (field, pick) {
                    (PullField::Assignees, Pick::Toggled(id, on)) => {
                        let user = vec![UserId::from(id.to_string())];
                        let edit = if on { SetEdit::Change { add: user, remove: vec![] } } else { SetEdit::Change { add: vec![], remove: user } };
                        (PullPatch { assignees: Some(edit), ..Default::default() }, "change the assignees")
                    }
                    (PullField::Labels, Pick::Toggled(id, on)) => {
                        let label = vec![LabelId::from(id.to_string())];
                        let edit = if on { SetEdit::Change { add: label, remove: vec![] } } else { SetEdit::Change { add: vec![], remove: label } };
                        (PullPatch { labels: Some(edit), ..Default::default() }, "change the labels")
                    }
                    (PullField::Milestone, Pick::Chose(id)) => {
                        let m = (id.as_ref() != "none").then(|| MilestoneId::from(id.to_string()));
                        (PullPatch { milestone: Some(m), ..Default::default() }, "set the milestone")
                    }
                    _ => return,
                };
                view.patch(patch, what, cx);
            },
            |view: &mut Self, id, _, cx| {
                if view.menu.as_ref().is_some_and(|m| m.entity_id() == id) {
                    view.menu = None;
                }
                cx.notify();
            },
            window,
            cx,
        ));
        cx.notify();
    }

    /// The title, edited in place: the same size, line height and wrapping as shown.
    fn render_title(&self, head: &PullHead, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        if let Some(Editing::Title(field)) = &self.editing {
            return release_outside(div(), &self.edit_focus)
                .id("title-editor")
                .cursor_text()
                .track_focus(&self.edit_focus)
                .on_key_down(cx.listener(Self::on_edit_key))
                .child(field.input_element(&self.edit_focus, cx.entity().downgrade()))
                .into_any_element();
        }
        let can = self.can_update(cx);
        div()
            .id("title")
            .text_size(px(TITLE))
            .line_height(px(TITLE_LINE))
            .text_color(if head.draft { theme.text_secondary } else { theme.text_primary })
            .when(can, |d| d.cursor_text().on_click(cx.listener(|view, _, window, cx| view.edit_title(window, cx))))
            .child(SharedString::from(head.title.clone()))
            .into_any_element()
    }

    /// The description: idle, a press edits it where pressed; while a conflict stands,
    /// GitHub's text sits beside what was typed.
    fn render_body(&mut self, text: &str, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        let editing = matches!(self.editing, Some(Editing::Body { .. }));
        if !editing && self.body.field.text != text {
            self.body.field.set_text(text.to_owned());
        }
        let body: AnyElement = if editing {
            release_outside(div(), &self.edit_focus)
                .id("pull-body")
                .cursor_text()
                .track_focus(&self.edit_focus)
                .on_key_down(cx.listener(Self::on_edit_key))
                .child(self.body.input_element(&self.edit_focus, cx.entity().downgrade()))
                .into_any_element()
        } else {
            let view = cx.entity().downgrade();
            let can = self.can_update(cx);
            div()
                .id("pull-body")
                .when(can, |d| d.cursor_text())
                .child(self.body.idle_element(move |offset, _, window, cx| {
                    if can {
                        let _ = view.update(cx, |v, cx| v.edit_body(Some(offset), window, cx));
                    }
                }))
                .into_any_element()
        };
        let Some(c) = &self.conflict else {
            return body;
        };
        let theirs = reader(&mut self.readers, &self.links, "conflict-theirs", &c.theirs.clone(), cx);
        let mine = reader(&mut self.readers, &self.links, "conflict-mine", &c.mine.clone(), cx);
        let side = |label: &'static str, content: AnyElement| {
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(div().text_size(px(SMALL)).text_color(theme.text_secondary).child(label))
                .child(content)
        };
        card(&theme)
            .border_color(theme.state_color(StateTone::Queued))
            .child(
                div()
                    .text_size(px(SMALL))
                    .text_color(theme.state_color(StateTone::Queued))
                    .child("The description changed on GitHub while you edited it. Yours isn't saved."),
            )
            .child(div().flex().flex_row().gap(px(16.0)).child(side("Yours", mine)).child(side("GitHub's", theirs)))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap(px(8.0))
                    .child(DialogButton::new("use-theirs", "Use GitHub's", None).on_click(cx.listener(|v, _, _, cx| v.settle_conflict(false, cx))))
                    .child(DialogButton::new("keep-mine", "Keep mine", Some(StateTone::Success)).on_click(cx.listener(|v, _, _, cx| v.settle_conflict(true, cx)))),
            )
            .into_any_element()
    }

    /// The banner shown once a write or read found no GitHub token for the caller.
    fn render_token_banner(&self, cx: &App) -> Option<AnyElement> {
        token_banner(&self.workspace, cx)
    }
}

/// What was typed and GitHub's text, when a description save met a change on GitHub.
struct Conflict {
    theirs: String,
    mine: String,
}

/// A property of a pull request with a picker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PullField {
    Assignees,
    Labels,
    Milestone,
}

/// "Sign in to GitHub again" (plan 17 §8): reviewing writes as the caller, and their token is
/// missing. `None` while it isn't known to be.
pub fn token_banner(workspace: &Entity<WorkspaceState>, cx: &App) -> Option<AnyElement> {
    if !workspace.read(cx).token_missing {
        return None;
    }
    Some(
        div()
            .id("token-banner")
            .flex_none()
            .cursor_pointer()
            .on_click(|_, _, cx| {
                cx.update_global::<crate::session::Session, _>(|s, _| s.begin_sign_in(&platform::location()));
            })
            .child(Banner::new(
                StateTone::Queued,
                "Reviewing needs your GitHub sign-in, which Circular no longer holds. Click to sign in again.",
            ))
            .into_any_element(),
    )
}

impl PullPage {
    /// A properties heading with a picker behind it, when `can`: the reviewers' when `field`
    /// is `None`.
    fn edit_heading(&self, text: &'static str, id: &'static str, field: Option<PullField>, can: bool, cx: &mut Context<Self>) -> gpui::Div {
        let theme = theme(cx);
        let row = div().flex().flex_row().items_end().child(heading(text, &theme).flex_1());
        if !can {
            return row;
        }
        row.child(icon_action(id, Icon::Add, "Edit", cx).on_click(cx.listener(move |v, e: &gpui::ClickEvent, window, cx| {
            let at = Some(e.position());
            match field {
                None => v.open_reviewers(at, window, cx),
                Some(f) => v.open_field(f, at, window, cx),
            }
        })))
    }
}

/// A small tag beside a name, such as "AI" or "bot" (plan 17 §6.1).
fn tag(text: &'static str, theme: &Theme) -> gpui::Div {
    div()
        .flex_none()
        .px(px(5.0))
        .rounded(px(metor_gpui::row::PILL_RADIUS))
        .border_1()
        .border_color(theme.border_primary)
        .text_size(px(SMALL))
        .text_color(theme.text_secondary)
        .child(text)
}
