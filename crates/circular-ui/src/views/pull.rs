//! One pull request, shown as its page or as the peek (plan 17 §4, D166): the header with the
//! Overview and Changes selector, a main column laid out as the issue page's, and the
//! properties column on the right.
//!
//! Phase A reads: the title, body and properties are shown, not edited, and the only write is
//! a conversation comment. Opening the view opens the pull request on the watch and reads its
//! detail; closing it lets both go.

use std::collections::HashMap;
use std::rc::Rc;

use circular_client::Replica;
use circular_types::api::PullChecks;
use circular_types::live::CheckState;
use circular_types::pull::{CheckSummary, PullHead, PullState, ReviewState, Reviewer};
use circular_types::{IssueId, IssueState, Object, PullId, Slug, UserId};
use gpui::{
    AnyElement, App, ClipboardItem, Context, Entity, EventEmitter, FocusHandle, Hsla, IntoElement,
    KeyDownEvent, Render, SharedString, Subscription, Task, Window, div, prelude::*, px,
};
use metor_gpui::{
    Avatar, CONTROL_HEIGHT, CONTROL_RADIUS, DialogButton, Editor, Icon, LinkHandler, StateTone,
    TextField, TextFieldHost, Theme, Toasts, TooltipText, primary_modifier, state_badge, theme,
};

use crate::app::{History, navigate, navigate_with};
use crate::keys::{self, Action};
use crate::platform;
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
    /// The body, read-only: the editor's idle layout (D175 makes it editable in phase C).
    body: Editor,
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
        let subscriptions = vec![
            cx.observe(&workspace, |_, _, cx| cx.notify()),
            cx.on_release({
                let (workspace, pull) = (workspace.clone(), pull.clone());
                move |_: &mut Self, cx| workspace.update(cx, |w, _| w.close_pull(&pull))
            }),
        ];
        let links = link_handler(&workspace, &slug);
        let mut body = Editor::new("No description.", cx).with_scale(PROSE);
        body.on_link(links.clone());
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
            readers: HashMap::new(),
            links,
            composer: Editor::new("Leave a comment…", cx).with_scale(PROSE),
            composer_focus: cx.focus_handle(),
            composing: false,
            blur: None,
            sending: Vec::new(),
            threads_open: false,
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
    pub fn act(&mut self, action: Action, _window: &mut Window, cx: &mut Context<Self>) -> bool {
        match action {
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
            .map(|p| format!("https://github.com/{}/{}/pull/{}", p.owner, p.repo, p.number));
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
                        .bg(theme.bg_secondary)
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
        let replica = &self.workspace.read(cx).replica;
        let (headline, lines) = review::merge_status(replica, head);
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
            .bg(theme.bg_secondary)
            .child(line(headline.tone, headline.text, true))
            .children(lines.into_iter().map(|l| line(l.tone, l.text, false).pl(px(4.0))))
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
                        .bg(theme.bg_secondary)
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
                    let header = line(l, u, format!("{verb}{files}"), when).child(state_badge(tone, 14.0, &theme));
                    if r.spec.body.trim().is_empty() {
                        header.into_any_element()
                    } else {
                        let text = reader(&mut self.readers, &self.links, id.as_str(), &r.spec.body, cx);
                        card(&theme).child(header).child(text).into_any_element()
                    }
                }
                Activity::Comment { id, .. } => {
                    let Some(c) = replica.comments.get(&id).cloned() else {
                        continue;
                    };
                    let (l, u) = person(replica, c.spec.author.as_ref());
                    let text = reader(&mut self.readers, &self.links, id.as_str(), &c.spec.body, cx);
                    card(&theme).child(line(l, u, "commented".into(), when)).child(text).into_any_element()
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
                card(&theme)
                    .opacity(0.7)
                    .child(line(me.0.clone(), me.1.clone(), "commented".into(), "Sending…".into()))
                    .child(text),
            );
        }
        col.into_any_element()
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
    fn render_properties(&self, head: &PullHead, cx: &App) -> AnyElement {
        let theme = theme(cx);
        let replica = &self.workspace.read(cx).replica;
        let mut col = div().flex().flex_col().gap(px(2.0)).text_size(px(TEXT));

        col = col.child(heading("Reviewers", &theme));
        let reviewers = review::reviewers(head);
        if reviewers.is_empty() {
            col = col.child(muted_row("No reviewers", &theme));
        }
        for (ix, (who, state)) in reviewers.into_iter().enumerate() {
            let (name, url) = match &who {
                Reviewer::User(u) => person(replica, Some(u)),
                Reviewer::Team { slug, .. } => (format!("@{slug}"), String::new()),
            };
            col = col.child(
                div()
                    .id(("reviewer", ix))
                    .h(px(28.0))
                    .px(px(8.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(Avatar::new(name.clone()).url(url).size(16.0))
                    .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(theme.text_primary).child(name))
                    .child(state_badge(state.tone(), 14.0, &theme))
                    .child(div().flex_none().text_size(px(SMALL)).text_color(theme.text_tertiary).child(state.label())),
            );
        }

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

        col = col.child(heading("Assignees", &theme).mt(px(12.0)));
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

        col = col.child(heading("Labels", &theme).mt(px(12.0)));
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
        if let Some(m) = head.milestone.as_ref().and_then(|m| replica.milestones.get(m)) {
            col = col
                .child(heading("Milestone", &theme).mt(px(12.0)))
                .child(div().px(px(8.0)).text_color(theme.text_primary).child(m.spec.title.clone()));
        }
        col.into_any_element()
    }

    /// The properties column, sliding with `open` (0 shut, 1 open).
    fn render_properties_column(&self, head: &PullHead, open: f32, cx: &App) -> Option<AnyElement> {
        let theme = theme(cx);
        (open > 0.0).then(|| {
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
                .child(self.render_properties(head, cx));
            div().flex_none().h_full().w(px(280.0 * open)).overflow_hidden().child(inner).into_any_element()
        })
    }
}

impl TextFieldHost for PullPage {
    fn text_field(&mut self) -> Option<&mut TextField> {
        self.composing.then_some(&mut self.composer.field)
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
                .child(header)
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .flex_row()
                        .child(div().flex_1().min_w_0().h_full().children(self.changes.clone()))
                        .children(properties),
                )
                .into_any_element();
        }
        let body_text = self.workspace.read(cx).replica.pull_bodies.get(&self.pull).map(|(_, b)| b.clone());
        let body: AnyElement = match (&body_text, &self.detail) {
            (Some(text), _) => {
                if self.body.field.text != *text {
                    self.body.field.set_text(text.clone());
                }
                div().id("pull-body").child(self.body.idle_element(|_, _, _, _| {})).into_any_element()
            }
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
        let title = div()
            .id("title")
            .text_size(px(TITLE))
            .line_height(px(TITLE_LINE))
            .text_color(if head.spec.draft { theme.text_secondary } else { theme.text_primary })
            .child(SharedString::from(head.spec.title.clone()));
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
            .child(div().flex_1().min_h_0().flex().flex_row().child(main).children(properties))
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
        let Some(route) = review::github_route(&slug, &w.read(cx).replica, url) else {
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
        .bg(theme.bg_secondary)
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
