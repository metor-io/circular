//! The root view (plan 07 §4): sign-in, the frame of sidebar, banner and page, navigation and
//! the workspace the route names.

use std::sync::Arc;

use futures_util::StreamExt;
use gpui::{
    AnyElement, App, AppContext, Context, Entity, EntityId, Pixels, Point, FocusHandle, Focusable, Global, IntoElement,
    KeyDownEvent, MouseButton, MouseMoveEvent, Render, Subscription, Task, WeakEntity, Window,
    div, prelude::*, px, relative,
};
use metor_gpui::chord::{ChordNode, Transient};
use metor_gpui::{
    Banner, Inspector, InspectorMode, Leading, SIDE_RAIL_WIDTH, StateTone, Toasts, font_family, theme,
};

use crate::platform;
use crate::route::Route;
use crate::session::{Handoff, Session};
use crate::settings::{SIDEBAR_WIDTH, Settings};
use crate::views;
use crate::keys::{self, Action, Scope};
use crate::search::{self, Search};
use crate::views::palette::{self, Command};
use crate::views::menu::{self, Choice, Kind, Pick};
use crate::views::account::AccountPage;
use crate::views::setup::SetupPage;
use crate::views::workspace_settings::WorkspaceSettingsPage;
use crate::views::create::{Closed, CreateModal};
use crate::views::fields::Values;
use crate::views::common::{Ease, Leaving, fade_in, fade_out};
use crate::views::issue::{IssueEvent, IssueView, Mode};
use crate::views::PageEvent;
use crate::views::docs::DocsView;
use crate::views::board::BoardView;
use crate::views::timeline::TimelineView;
use crate::views::list::{IssueList, find_issue, scope_of};
use crate::views::pull::{PullEvent, PullMode, PullPage};
use crate::views::pulls::PullList;
use crate::review;
use crate::workspace::WorkspaceState;

/// The peek popup's widest (D101).
const PEEK_WIDTH: f32 = 960.0;
/// The peek popup's share of the window's height.
const PEEK_HEIGHT: f32 = 0.86;

/// How a navigation changes the history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum History {
    /// A new entry, for moving to another page.
    Push,
    /// Replace the current entry, for refinements such as typing a query, and redirects.
    Replace,
}

/// Opens `route` as a new history entry.
pub fn navigate(route: Route, cx: &mut App) {
    navigate_with(route, History::Push, cx);
}

/// Opens `route`, changing the history as `history` says.
pub fn navigate_with(route: Route, history: History, cx: &mut App) {
    let Some(root) = cx.try_global::<RootHandle>().map(|r| r.0.clone()) else {
        return;
    };
    // Deferred, since the caller is usually inside an update of a view this may replace.
    cx.defer(move |cx| {
        if let Some(root) = root.upgrade() {
            root.update(cx, |root, cx| root.open(route, history, cx));
        }
    });
}

/// Opens a pinned document of the workspace showing, scrolled to `section`'s offset when
/// given, as a search hit opens at its section.
pub fn open_document(id: circular_types::DocumentId, section: Option<usize>, cx: &mut App) {
    let Some(root) = cx.try_global::<RootHandle>().map(|r| r.0.clone()) else {
        return;
    };
    cx.defer(move |cx| {
        if let Some(root) = root.upgrade() {
            root.update(cx, |root, cx| root.open_document(id, section, cx));
        }
    });
}

/// Peeks at pull request `pull` over the page (plan 17 §4.6), or closes the peek if it shows it.
pub fn peek_pull(pull: circular_types::PullId, cx: &mut App) {
    let Some(root) = cx.try_global::<RootHandle>().map(|r| r.0.clone()) else {
        return;
    };
    cx.defer(move |cx| {
        if let Some(root) = root.upgrade() {
            root.update(cx, |root, cx| root.open_pull_peek(pull, cx));
        }
    });
}

/// Reads `/me` again, after a change to the caller's workspaces such as a new slug or a
/// new workspace.
pub fn refresh_me(cx: &mut App) {
    let Some(root) = cx.try_global::<RootHandle>().map(|r| r.0.clone()) else {
        return;
    };
    cx.defer(move |cx| {
        if let Some(root) = root.upgrade() {
            root.update(cx, |root, cx| root.load_me(cx));
        }
    });
}

/// A page of settings, which keeps its unsaved edits while it is shown.
enum FormPage {
    Account(Entity<AccountPage>),
    Workspace(Entity<WorkspaceSettingsPage>),
    Setup(Entity<SetupPage>),
}

impl FormPage {
    fn element(&self) -> AnyElement {
        match self {
            Self::Account(p) => p.clone().into_any_element(),
            Self::Workspace(p) => p.clone().into_any_element(),
            Self::Setup(p) => p.clone().into_any_element(),
        }
    }
}

/// The root view, for [`navigate`].
struct RootHandle(WeakEntity<Root>);

impl Global for RootHandle {}

/// The window's root view.
pub struct Root {
    route: Route,
    /// The workspace the route names, live.
    workspace: Option<Entity<WorkspaceState>>,
    /// The issue list, while the route shows one.
    list: Option<Entity<IssueList>>,
    /// The board, kept while the workspace is, so Back returns to its focus and scroll
    /// (plan 08 gap-fill 1).
    board: Option<Entity<BoardView>>,
    /// The timeline, kept while the workspace is, as the board is.
    timeline: Option<Entity<TimelineView>>,
    /// The Docs section, kept while the workspace is, as the board is.
    docs: Option<Entity<DocsView>>,
    /// A chart just created, whose name opens for editing when its page does.
    new_chart: Option<circular_types::ChartId>,
    /// The issue over the list, while peeked.
    peek: Option<Entity<IssueView>>,
    /// The issue page, while the route is one.
    issue: Option<Entity<IssueView>>,
    /// The Pull requests view, while the route shows it.
    pulls: Option<Entity<PullList>>,
    /// The pull request's page, while the route is one.
    pull: Option<Entity<PullPage>>,
    /// The pull request over the page, while peeked.
    pull_peek: Option<Entity<PullPage>>,
    /// The create modal, while open.
    create: Option<Entity<CreateModal>>,
    /// The account, workspace settings or setup page, while the route is one.
    form_page: Option<FormPage>,
    /// The ⌘K palette, while open.
    palette: Option<Entity<Inspector>>,
    /// The `G` chord, while open.
    chord: Option<Entity<Transient>>,
    /// Whether the `?` sheet is open.
    sheet: bool,
    /// The peek, the create modal and the shortcut sheet, fading out once they close.
    leaving_peek: Leaving<Entity<IssueView>>,
    leaving_pull_peek: Leaving<Entity<PullPage>>,
    leaving_create: Leaving<Entity<CreateModal>>,
    leaving_sheet: Leaving<()>,
    /// The sidebar sliding between its full width and the rail.
    sidebar_open: Ease,
    focus: FocusHandle,
    /// The workspace switcher, while open.
    switcher: Option<Entity<Inspector>>,
    /// The sidebar width while its edge is dragged.
    resizing: Option<f32>,
    /// Why `/me` couldn't be loaded, shown with a retry.
    me_error: Option<String>,
    me_task: Option<Task<()>>,
    handoff_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
    _pops: Task<()>,
}

impl Root {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.set_global(RootHandle(cx.entity().downgrade()));
        let mut pops = platform::pops();
        let pops = cx.spawn(async move |this, cx| {
            while let Some(location) = pops.next().await {
                if this.update(cx, |root, cx| root.show(&location, cx)).is_err() {
                    return;
                }
            }
        });
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let mut root = Self {
            route: Route::Home,
            workspace: None,
            list: None,
            board: None,
            timeline: None,
            docs: None,
            new_chart: None,
            peek: None,
            issue: None,
            pulls: None,
            pull: None,
            pull_peek: None,
            create: None,
            form_page: None,
            palette: None,
            chord: None,
            sheet: false,
            leaving_peek: Leaving::default(),
            leaving_pull_peek: Leaving::default(),
            leaving_create: Leaving::default(),
            leaving_sheet: Leaving::default(),
            sidebar_open: Ease::default(),
            focus,
            switcher: None,
            resizing: None,
            me_error: None,
            me_task: None,
            handoff_task: None,
            _subscriptions: vec![cx.observe_global::<Session>(|root, cx| root.session_changed(cx))],
            _pops: pops,
        };
        let mut location = platform::location();
        if let Some((handoff, clean)) = Handoff::take(&location) {
            platform::replace(&clean);
            location = clean;
            root.hand_off(handoff, cx);
        }
        root.show(&location, cx);
        root.session_changed(cx);
        root
    }

    /// The page showing now.
    pub fn route(&self) -> &Route {
        &self.route
    }

    /// The open workspace.
    pub fn workspace(&self) -> Option<&Entity<WorkspaceState>> {
        self.workspace.as_ref()
    }

    /// The issue list, while one is shown.
    pub fn list(&self) -> Option<&Entity<IssueList>> {
        self.list.as_ref()
    }

    pub fn board(&self) -> Option<&Entity<BoardView>> {
        self.board.as_ref()
    }

    /// The timeline, while the route shows it.
    pub fn shown_timeline(&self) -> Option<&Entity<TimelineView>> {
        self.timeline.as_ref().filter(|_| matches!(self.route, Route::Timeline { .. } | Route::Chart { .. }))
    }

    /// The board, while the route shows it.
    fn shown_board(&self) -> Option<&Entity<BoardView>> {
        self.board.as_ref().filter(|_| matches!(self.route, Route::Board { .. }))
    }

    /// The peeked issue's view, while one is open.
    pub fn peek(&self) -> Option<&Entity<IssueView>> {
        self.peek.as_ref()
    }

    /// The issue page's view, while the route is one.
    pub fn issue(&self) -> Option<&Entity<IssueView>> {
        self.issue.as_ref()
    }

    /// The Pull requests view, while the route shows it.
    pub fn pulls(&self) -> Option<&Entity<PullList>> {
        self.pulls.as_ref()
    }

    /// The pull request's page, while the route is one.
    pub fn pull(&self) -> Option<&Entity<PullPage>> {
        self.pull.as_ref()
    }

    /// The peeked pull request, while one is open.
    pub fn pull_peek(&self) -> Option<&Entity<PullPage>> {
        self.pull_peek.as_ref()
    }

    /// Keeps the Pull requests view in step with the route, as the issue list is.
    fn sync_pulls(&mut self, cx: &mut Context<Self>) {
        let (Some(workspace), Route::Pulls { ws, tab, q }) = (self.workspace.clone(), &self.route) else {
            self.pulls = None;
            return;
        };
        if let Some(pulls) = &self.pulls
            && pulls.read(cx).slug() == ws
        {
            let (tab, q) = (*tab, q.clone());
            pulls.update(cx, |p, cx| p.set_route(tab, &q, cx));
            return;
        }
        let (slug, tab, q, home) = (ws.clone(), *tab, q.clone(), self.focus.clone());
        self.pulls = Some(cx.new(|cx| PullList::new(workspace, slug, tab, &q, home, cx)));
    }

    /// Keeps the pull request's page in step with the route and the replica, which may not
    /// hold the pull request yet when the route arrives.
    fn sync_pull(&mut self, cx: &mut Context<Self>) {
        let (Some(workspace), Route::Pull { ws, pull: path, view }) = (self.workspace.clone(), &self.route) else {
            self.pull = None;
            return;
        };
        let Some(id) = review::find_pull(&workspace.read(cx).replica, path) else {
            // Kept while the replica holds it no more, so it reads on with a banner.
            if self.pull.as_ref().is_some_and(|p| review::pull_path(&workspace.read(cx).replica, p.read(cx).pull()).is_some()) {
                self.pull = None;
            }
            return;
        };
        if let Some(page) = &self.pull
            && page.read(cx).pull() == &id
        {
            let view = view.clone();
            page.update(cx, |p, cx| p.set_view(view, cx));
            return;
        }
        let (slug, view, home) = (ws.clone(), view.clone(), self.focus.clone());
        self.pull = Some(cx.new(|cx| PullPage::new(workspace, slug, id, view, PullMode::Page, home, cx)));
        cx.notify();
    }

    /// Sends a route to the wrong kind on to the right one: an issue's number that the replica
    /// holds as a pull request, or the other way round (plan 17 §2.1).
    fn redirect_kind(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(workspace) = &self.workspace else {
            return false;
        };
        let Some(route) = review::redirect(&self.route, &workspace.read(cx).replica) else {
            return false;
        };
        self.open(route, History::Replace, cx);
        true
    }

    /// Peeks at `pull`, or closes the peek if it already shows it. One peek shows at a time.
    fn open_pull_peek(&mut self, pull: circular_types::PullId, cx: &mut Context<Self>) {
        let (Some(workspace), Some(slug)) = (self.workspace.clone(), self.route.workspace().cloned()) else {
            return;
        };
        self.peek = None;
        if self.pull_peek.as_ref().is_some_and(|p| p.read(cx).pull() == &pull) {
            self.pull_peek = None;
            cx.notify();
            return;
        }
        let home = self.focus.clone();
        let view = cx.new(|cx| PullPage::new(workspace, slug, pull, Default::default(), PullMode::Peek, home, cx));
        cx.subscribe(&view, |root, view, event: &PullEvent, cx| {
            if *event == PullEvent::Expand {
                let route = root.workspace.as_ref().and_then(|w| {
                    let slug = root.route.workspace()?;
                    review::pull_route(slug, &w.read(cx).replica, view.read(cx).pull(), Default::default())
                });
                if let Some(route) = route {
                    navigate(route, cx);
                }
            }
            root.pull_peek = None;
            cx.notify();
        })
        .detach();
        self.pull_peek = Some(view);
        cx.notify();
    }

    /// Finishes a sign-in the server sent the browser back from.
    fn hand_off(&mut self, handoff: Handoff, cx: &mut Context<Self>) {
        let code = match handoff {
            Handoff::Code(code) => code,
            Handoff::Refused { code, message } => {
                cx.update_global::<Session, _>(|s, _| {
                    s.notice = Some(format!("Sign-in failed: {message} ({code})"));
                });
                return;
            }
        };
        let Some(verifier) = Session::take_verifier() else {
            cx.update_global::<Session, _>(|s, _| {
                s.notice = Some("That sign-in was started in another tab. Sign in again.".into());
            });
            return;
        };
        let client = Session::get(cx).anonymous().clone();
        self.handoff_task = Some(cx.spawn(async move |_, cx| {
            let exchange = circular_types::api::Exchange { code, verifier };
            let result = client.exchange(&exchange).await;
            cx.update_global::<Session, _>(|s, _| match result {
                Ok(t) => s.sign_in(t.token),
                Err(e) => s.notice = Some(format!("Sign-in failed: {e}")),
            });
        }));
    }

    fn session_changed(&mut self, cx: &mut Context<Self>) {
        let session = Session::get(cx);
        if !session.is_signed_in() {
            self.workspace = None;
            self.list = None;
            self.board = None;
            self.timeline = None;
            self.me_task = None;
            self.switcher = None;
            self.pulls = None;
            self.pull = None;
            self.pull_peek = None;
        } else if session.me.is_none() && self.me_task.is_none() {
            self.load_me(cx);
        }
        self.resolve(cx);
        cx.notify();
    }

    fn load_me(&mut self, cx: &mut Context<Self>) {
        let session = Session::get(cx);
        let Some(client) = session.client().cloned() else {
            return;
        };
        let generation = session.generation();
        self.me_error = None;
        self.me_task = Some(cx.spawn(async move |this, cx| {
            let result = client.me().await;
            let _ = this.update(cx, |root, cx| {
                root.me_task = None;
                match result {
                    Ok(me) => cx.update_global::<Session, _>(|s, _| {
                        if s.generation() == generation {
                            s.me = Some(me);
                        }
                    }),
                    Err(e) => {
                        if !Session::expire(&e, cx) {
                            root.me_error = Some(e.to_string());
                            cx.notify();
                        }
                    }
                }
            });
        }));
    }

    /// Shows the page at `location` without touching the history, as after back or forward.
    fn show(&mut self, location: &str, cx: &mut Context<Self>) {
        self.route = Route::from(location);
        self.pull_peek = None;
        self.resolve(cx);
        cx.notify();
    }

    fn open(&mut self, route: Route, history: History, cx: &mut Context<Self>) {
        let location = route.to_string();
        if location != platform::location() {
            match history {
                History::Push => platform::push(&location),
                History::Replace => platform::replace(&location),
            }
        }
        self.route = route;
        self.switcher = None;
        self.pull_peek = None;
        self.resolve(cx);
        cx.notify();
    }

    /// Settles the route against `/me`: picks the workspace for `/`, follows a former slug,
    /// opens the workspace the route names, and sets the title.
    fn resolve(&mut self, cx: &mut Context<Self>) {
        self.resolve_route(cx);
        self.sync_page(cx);
    }

    /// Applies redirects, sets the title and opens the workspace the route names.
    fn resolve_route(&mut self, cx: &mut Context<Self>) {
        let session = Session::get(cx);
        let Some(me) = session.me.as_ref() else {
            platform::set_title(&self.route.title());
            return;
        };
        let redirect = match &self.route {
            Route::SignIn => Some(Route::Home),
            Route::Home => {
                let last = Settings::get(cx).last_workspace.as_ref();
                me.workspaces
                    .iter()
                    .find(|w| Some(&w.id) == last)
                    .or(me.workspaces.first())
                    .map(|w| Route::issues(w.slug.clone()))
            }
            route => route.workspace().and_then(|slug| {
                session
                    .workspace_by_slug(slug)
                    .filter(|(_, former)| *former)
                    .map(|(w, _)| route.clone().in_workspace(w.slug.clone()))
            }),
        };
        if let Some(route) = redirect {
            platform::replace(&route.to_string());
            self.route = route;
            if self.route == Route::Home {
                // Signed in with no workspace.
                platform::set_title("Circular");
                return;
            }
        }
        let current = self
            .route
            .workspace()
            .and_then(|slug| session.workspace_by_slug(slug))
            .map(|(w, _)| (w.id.clone(), w.name.clone()));
        let title = match &current {
            Some((_, name)) => format!("{} · {name}", self.route.title()),
            None => self.route.title(),
        };
        platform::set_title(&title);
        let Some((id, _)) = current else {
            self.workspace = None;
            self.list = None;
            self.board = None;
            self.timeline = None;
            self.docs = None;
            self.pulls = None;
            self.pull = None;
            self.pull_peek = None;
            self.peek = None;
            self.issue = None;
            return;
        };
        if self.workspace.as_ref().is_some_and(|w| w.read(cx).id == id) {
            self.sync_list(cx);
            self.sync_board(cx);
            self.sync_timeline(cx);
            self.sync_docs(cx);
            self.sync_issue(cx);
            self.sync_pulls(cx);
            self.sync_pull(cx);
            self.redirect_kind(cx);
            return;
        }
        let (Some(client), user) = (session.client().cloned(), me.user.clone()) else {
            return;
        };
        let workspace = cx.new(|cx| WorkspaceState::new(client, id.clone(), user, cx));
        cx.observe(&workspace, |root, _, cx| {
            if !root.redirect_kind(cx) {
                root.sync_issue(cx);
                root.sync_pull(cx);
            }
            cx.notify();
        })
        .detach();
        self.workspace = Some(workspace);
        self.list = None;
        self.board = None;
        self.timeline = None;
        self.docs = None;
        self.pulls = None;
        self.pull = None;
        self.pull_peek = None;
        self.peek = None;
        self.issue = None;
        self.sync_list(cx);
        self.sync_board(cx);
        self.sync_timeline(cx);
        self.sync_docs(cx);
        self.sync_issue(cx);
        self.sync_pulls(cx);
        self.sync_pull(cx);
        Settings::update(cx, |s| s.last_workspace = Some(id));
    }

    /// Opens the create modal (§8).
    pub fn open_create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.clone() else {
            return;
        };
        let modal = cx.new(|cx| CreateModal::new(workspace, Values::default(), None, window, cx));
        cx.subscribe_in(&modal, window, |root, _, _: &Closed, window, cx| {
            root.create = None;
            root.focus.focus(window, cx);
            cx.notify();
        })
        .detach();
        self.create = Some(modal);
        cx.notify();
    }

    /// The create modal, while open.
    pub fn create_modal(&self) -> Option<&Entity<CreateModal>> {
        self.create.as_ref()
    }

    /// Keeps the settings or setup page in step with the route.
    fn sync_page(&mut self, cx: &mut Context<Self>) {
        self.form_page = match (&self.route, self.form_page.take()) {
            (Route::Account, Some(p @ FormPage::Account(_))) => Some(p),
            (Route::Account, _) => Some(FormPage::Account(cx.new(AccountPage::new))),
            (Route::Setup, Some(p @ FormPage::Setup(_))) => Some(p),
            (Route::Setup, _) => Some(FormPage::Setup(cx.new(SetupPage::new))),
            (Route::WorkspaceSettings { ws, tab }, previous) => {
                let (ws, tab) = (ws.clone(), *tab);
                match (previous, self.workspace.clone()) {
                    (Some(FormPage::Workspace(p)), _) if p.read(cx).slug() == &ws => {
                        p.update(cx, |p, cx| p.set_tab(tab, cx));
                        Some(FormPage::Workspace(p))
                    }
                    (_, Some(workspace)) => Some(FormPage::Workspace(
                        cx.new(|cx| WorkspaceSettingsPage::new(workspace, ws, tab, cx)),
                    )),
                    (_, None) => None,
                }
            }
            _ => None,
        };
    }

    /// The workspace settings page, while the route is one.
    pub fn settings_page(&self) -> Option<&Entity<WorkspaceSettingsPage>> {
        match &self.form_page {
            Some(FormPage::Workspace(p)) => Some(p),
            _ => None,
        }
    }

    /// The setup page, while the route is `/setup`.
    pub fn setup_page(&self) -> Option<&Entity<SetupPage>> {
        match &self.form_page {
            Some(FormPage::Setup(p)) => Some(p),
            _ => None,
        }
    }

    /// Keeps the issue page in step with the route and the replica, which may not hold the
    /// issue yet when the route arrives.
    fn sync_issue(&mut self, cx: &mut Context<Self>) {
        let (Some(workspace), Route::Issue { ws, issue: path }) = (self.workspace.clone(), &self.route) else {
            self.issue = None;
            return;
        };
        let Some(id) = find_issue(&workspace.read(cx).replica, path) else {
            self.issue = None;
            return;
        };
        if self.issue.as_ref().is_some_and(|v| v.read(cx).issue() == &id) {
            return;
        }
        let (slug, home) = (ws.clone(), self.focus.clone());
        let view = cx.new(|cx| IssueView::new(workspace, slug, id, Mode::Page, home, cx));
        self.issue = Some(view);
        cx.notify();
    }

    /// Peeks at `issue` over the list, or closes the peek if it already shows it, so Space
    /// toggles it.
    fn open_peek(&mut self, issue: circular_types::IssueId, cx: &mut Context<Self>) {
        let (Some(workspace), Some(slug)) = (self.workspace.clone(), self.route.workspace().cloned()) else {
            return;
        };
        if self.peek.as_ref().is_some_and(|p| p.read(cx).issue() == &issue) {
            self.peek = None;
            cx.notify();
            return;
        }
        self.pull_peek = None;
        let home = self.focus.clone();
        let view = cx.new(|cx| IssueView::new(workspace, slug, issue, Mode::Peek, home, cx));
        cx.subscribe(&view, |root, view, event: &IssueEvent, cx| {
            match event {
                IssueEvent::Close => {}
                IssueEvent::Expand => {
                    let route = root
                        .list
                        .as_ref()
                        .and_then(|l| l.read(cx).route_of(view.read(cx).issue(), cx));
                    if let Some(route) = route {
                        navigate(route, cx);
                    }
                }
            }
            root.peek = None;
            cx.notify();
        })
        .detach();
        self.peek = Some(view);
        cx.notify();
    }

    /// Keeps the list in step with the route: created for a list route, told of a new view or
    /// query, dropped elsewhere.
    fn sync_list(&mut self, cx: &mut Context<Self>) {
        let (Some(workspace), Some((scope, q))) = (self.workspace.clone(), scope_of(&self.route)) else {
            self.list = None;
            self.peek = None;
            return;
        };
        let Some(slug) = self.route.workspace().cloned() else {
            return;
        };
        if let Some(list) = &self.list
            && list.read(cx).slug() == &slug
        {
            let q = q.to_string();
            list.update(cx, |l, cx| l.set_route(scope, &q, cx));
            return;
        }
        let home = self.focus.clone();
        let q = q.to_string();
        let list = cx.new(|cx| IssueList::new(workspace, slug, scope, &q, home, cx));
        cx.subscribe(&list, |root, _, event: &PageEvent, cx| match event {
            PageEvent::Peek(issue) => root.open_peek(issue.clone(), cx),
        })
        .detach();
        self.list = Some(list);
    }

    /// Keeps the board in step with the route: made the first time the route shows it, then
    /// kept for the workspace's session and told of a new query.
    fn sync_board(&mut self, cx: &mut Context<Self>) {
        let (Some(workspace), Route::Board { ws, q }) = (self.workspace.clone(), &self.route) else {
            return;
        };
        if let Some(board) = &self.board
            && board.read(cx).slug() == ws
        {
            let q = q.clone();
            board.update(cx, |b, cx| b.set_query(&q, cx));
            return;
        }
        let (slug, q, home) = (ws.clone(), q.clone(), self.focus.clone());
        let board = cx.new(|cx| BoardView::new(workspace, slug, &q, home, cx));
        cx.subscribe(&board, |root, _, event: &PageEvent, cx| match event {
            PageEvent::Peek(issue) => root.open_peek(issue.clone(), cx),
        })
        .detach();
        self.board = Some(board);
    }

    /// Keeps the Docs section in step with the route, as [`sync_board`](Self::sync_board) does
    /// the board.
    fn sync_docs(&mut self, cx: &mut Context<Self>) {
        let (Some(workspace), Route::Docs { ws, at, q }) = (self.workspace.clone(), &self.route) else {
            return;
        };
        if let Some(docs) = &self.docs
            && docs.read(cx).slug() == ws
        {
            let (at, q) = (at.clone(), q.clone());
            docs.update(cx, |d, cx| d.set_route(at, &q, cx));
            return;
        }
        let (slug, at, q, home) = (ws.clone(), at.clone(), q.clone(), self.focus.clone());
        self.docs = Some(cx.new(|cx| DocsView::new(workspace, slug, at, &q, home, cx)));
    }

    /// Opens a pinned document, then scrolls it to `section`'s offset.
    fn open_document(&mut self, id: circular_types::DocumentId, section: Option<usize>, cx: &mut Context<Self>) {
        let route = self.workspace.as_ref().and_then(|w| {
            let slug = self.route.workspace()?;
            views::docs::document_route(slug, &w.read(cx).replica, &id)
        });
        let Some(route) = route else {
            return;
        };
        self.open(route, History::Push, cx);
        if let (Some(docs), Some(offset)) = (self.docs.clone(), section) {
            docs.update(cx, |d, cx| d.scroll_to(offset, cx));
        }
    }

    /// The Docs section, while the route shows it.
    pub fn docs(&self) -> Option<&Entity<DocsView>> {
        self.docs.as_ref().filter(|_| matches!(self.route, Route::Docs { .. }))
    }

    /// Keeps the timeline in step with the route, as [`sync_board`](Self::sync_board) does the
    /// board.
    fn sync_timeline(&mut self, cx: &mut Context<Self>) {
        // The workspace timeline and each chart are their own view, with their own folds and
        // display.
        let (ws, q, chart) = match &self.route {
            Route::Timeline { ws, q } => (ws, q.clone(), None),
            Route::Chart { ws, id } => (ws, String::new(), Some(id.clone())),
            _ => {
                // Leaving the page drops a waiting push (gap-fill 4).
                if let Some(t) = self.timeline.clone() {
                    t.update(cx, |t, cx| t.cancel_preview(cx));
                }
                return;
            }
        };
        let Some(workspace) = self.workspace.clone() else {
            return;
        };
        if let Some(timeline) = &self.timeline
            && timeline.read(cx).slug() == ws
            && timeline.read(cx).chart() == chart.as_ref()
        {
            timeline.update(cx, |t, cx| t.set_query(&q, cx));
            return;
        }
        let (slug, home) = (ws.clone(), self.focus.clone());
        let rename = chart.is_some() && self.new_chart.as_ref() == chart.as_ref();
        if rename {
            self.new_chart = None;
        }
        let timeline = cx.new(|cx| {
            let mut t = TimelineView::new(workspace, slug, &q, chart, home, cx);
            t.rename_on_open = rename;
            t
        });
        cx.subscribe(&timeline, |root, _, event: &PageEvent, cx| match event {
            PageEvent::Peek(issue) => root.open_peek(issue.clone(), cx),
        })
        .detach();
        self.timeline = Some(timeline);
    }

    /// Creates "Untitled chart" and opens it with its name in edit (plan 10 §4.1).
    pub fn new_chart(&mut self, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.clone() else {
            return;
        };
        let Some(ws) = Session::get(cx).workspace(&workspace.read(cx).id).map(|w| w.slug.clone()) else {
            return;
        };
        let task = workspace.update(cx, |w, cx| w.create_chart("Untitled chart".into(), Vec::new(), cx));
        cx.spawn(async move |root, cx| {
            let Some(id) = task.await else {
                return;
            };
            let _ = root.update(cx, |root, cx| {
                root.new_chart = Some(id.clone());
                navigate(Route::Chart { ws, id }, cx);
            });
        })
        .detach();
    }

    /// Opens the workspace switcher at `at`, as metor-panel's right-click menus.
    pub fn open_switcher(&mut self, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let session = Session::get(cx);
        let Some(me) = session.me.as_ref() else {
            return;
        };
        let current = self.workspace.as_ref().map(|w| w.read(cx).id.clone());
        let mut items: Vec<Choice> = me
            .workspaces
            .iter()
            .map(|w| {
                Choice::new(w.slug.to_string(), w.name.clone())
                    .leading(Leading::Avatar(metor_gpui::Avatar::new(w.name.clone())))
                    .hint(w.slug.to_string())
                    .checked(Some(&w.id) == current.as_ref())
            })
            .collect();
        if me.server_admin {
            items.push(Choice::new("", "Create a workspace…").section("Admin"));
        }
        let on_pick = |_: &mut Self, pick: Pick, _: &mut Window, cx: &mut Context<Self>| match pick {
            Pick::Chose(slug) if slug.is_empty() => navigate(Route::Setup, cx),
            Pick::Chose(slug) => {
                if let Ok(slug) = slug.parse() {
                    navigate(Route::issues(slug), cx);
                }
            }
            Pick::Toggled(..) => {}
        };
        let on_close = |root: &mut Self, id: EntityId, _: &mut Window, cx: &mut Context<Self>| {
            if root.switcher.as_ref().is_some_and(|s| s.entity_id() == id) {
                root.switcher = None;
                cx.notify();
            }
        };
        let switcher = menu::open(items, menu::Spec { kind: Kind::One, placeholder: "Switch workspace…", at: Some(at) }, on_pick, on_close, window, cx);
        self.switcher = Some(switcher);
        cx.notify();
    }

    /// Dispatches a key in §7's order: a focused field or overlay keeps its keys (they never
    /// reach here), then the global bindings, then the page's.
    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // A press on the timeline focuses its plot, which takes no keys of its own but Escape
        // during a drag: the page's keys still apply there, as Enter on a waiting push.
        let timeline = self.shown_timeline().cloned();
        let in_plot = timeline.as_ref().is_some_and(|t| t.read(cx).plan().focus_handle(cx).is_focused(window));
        // Changes' diff and file tree take arrows and Enter themselves; other keys go on to the
        // shortcuts, as from the root.
        let in_changes = self.pull.as_ref().is_some_and(|p| p.read(cx).holds_focus(window, cx));
        if !self.focus.is_focused(window) && !in_plot && !in_changes {
            return;
        }
        // A waiting push takes Enter and Escape before anything else, the peek included.
        if let Some(t) = &timeline
            && t.read(cx).preview().is_some()
            && matches!(event.keystroke.key.as_str(), "enter" | "escape")
            && event.keystroke.modifiers.number_of_modifiers() == 0
        {
            t.update(cx, |t, cx| t.key(event, window, cx));
            cx.stop_propagation();
            return;
        }
        if self.sheet {
            if event.keystroke.key == "escape" || keys::action(Scope::Global, &event.keystroke) == Some(Action::Shortcuts) {
                self.sheet = false;
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }
        // ⇧[ folds Changes' file tree. Natively it arrives as `[` with shift, which the global
        // `[` would take as shifted punctuation, so Changes sees it first.
        if keys::action(Scope::Changes, &event.keystroke) == Some(Action::ToggleTree)
            && let Some(view) = self.pull.clone()
            && view.update(cx, |v, cx| v.key(event, window, cx))
        {
            cx.stop_propagation();
            return;
        }
        let signed_in = Session::get(cx).me.is_some();
        if signed_in && let Some(action) = keys::action(Scope::Global, &event.keystroke) {
            cx.stop_propagation();
            match action {
                Action::Palette => self.open_palette(window, cx),
                Action::Create if let Some(board) = self.shown_board().cloned() => {
                    board.update(cx, |b, cx| b.create_here(window, cx));
                }
                Action::Create if self.workspace.is_some() => self.open_create(window, cx),
                Action::GoTo => self.open_chord(window, cx),
                Action::ToggleSidebar => views::sidebar::toggle_sidebar(cx),
                Action::Shortcuts => {
                    self.sheet = true;
                    cx.notify();
                }
                _ => {}
            }
            return;
        }
        if let Some(view) = self.pull_peek.clone()
            && view.update(cx, |v, cx| v.key(event, window, cx))
        {
            cx.stop_propagation();
            return;
        }
        if let Some(view) = self.peek.clone().or_else(|| self.issue.clone())
            && view.update(cx, |v, cx| v.key(event, window, cx))
        {
            cx.stop_propagation();
            return;
        }
        if let Some(view) = self.pull.clone()
            && view.update(cx, |v, cx| v.key(event, window, cx))
        {
            cx.stop_propagation();
            return;
        }
        if let Some(pulls) = self.pulls.clone()
            && pulls.update(cx, |p, cx| p.key(event, window, cx))
        {
            cx.stop_propagation();
            // J and K page the peek through the list, as the issue list's do.
            let focused = pulls.read(cx).focused().cloned();
            if let (Some(peek), Some(focused)) = (&self.pull_peek, focused)
                && peek.read(cx).pull() != &focused
            {
                self.open_pull_peek(focused, cx);
            }
            return;
        }
        if let Some(docs) = self.docs().cloned()
            && docs.update(cx, |d, cx| d.key(event, window, cx))
        {
            cx.stop_propagation();
            return;
        }
        if let Some(list) = self.list.clone()
            && list.update(cx, |l, cx| l.key(event, window, cx))
        {
            cx.stop_propagation();
            self.follow_list(cx);
        } else if let Some(board) = self.board.clone().filter(|_| matches!(self.route, Route::Board { .. }))
            && board.update(cx, |b, cx| b.key(event, window, cx))
        {
            cx.stop_propagation();
            self.follow_list(cx);
        } else if let Some(timeline) = self.shown_timeline().cloned()
            && timeline.update(cx, |t, cx| t.key(event, window, cx))
        {
            cx.stop_propagation();
            self.follow_list(cx);
        }
    }

    /// Moves the peek to the page's focused issue, so J and K page through the peek (§6).
    fn follow_list(&mut self, cx: &mut Context<Self>) {
        let focused = match (&self.list, &self.board) {
            (Some(list), _) => list.read(cx).focused().cloned(),
            (None, Some(board)) if matches!(self.route, Route::Board { .. }) => board.read(cx).focused().cloned(),
            _ if let Some(t) = self.shown_timeline() => t.read(cx).focused().cloned(),
            _ => return,
        };
        if let (Some(peek), Some(focused)) = (&self.peek, focused)
            && peek.read(cx).issue() != &focused
        {
            self.open_peek(focused, cx);
        }
    }

    /// Opens the ⌘K palette: metor-gpui's inspector, metor-panel's palette (D104).
    pub fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let has_target = self.peek.is_some()
            || self.issue.is_some()
            || self.list.as_ref().is_some_and(|l| !l.read(cx).targets().is_empty())
            || self.shown_board().is_some_and(|b| !b.read(cx).targets().is_empty())
            || self.shown_timeline().is_some_and(|t| !t.read(cx).targets().is_empty());
        let root = cx.weak_entity();
        let run: palette::Run = Arc::new(move |command, window, cx| {
            root.update(cx, |root, cx| root.run(command, window, cx)).ok();
        });
        let search = self.workspace.clone().map(|w| cx.new(|cx| Search::new(w, search::Scope::All, cx)));
        let rows = palette::rows(
            &palette::Context {
                slug: self.route.workspace(),
                workspace: self.workspace.as_ref(),
                search: search.as_ref(),
                session: Session::get(cx),
                has_target,
                has_issue: self.peek.is_some() || self.issue.is_some(),
                docs: self.docs().map(|d| d.read(cx).file().is_some()),
            },
            &run,
            cx,
        );
        let focus = self.focus.clone();
        let inspector = cx.new(|cx| {
            let mut inspector = Inspector::new(rows, InspectorMode::Centered, cx);
            inspector.set_parent_focus(focus);
            inspector
        });
        // Closed comes after the fade, so the palette fades out before it goes.
        cx.subscribe(&inspector, |root, _, _: &metor_gpui::motion::Closed, cx| {
            root.palette = None;
            cx.notify();
        })
        .detach();
        inspector.focus_handle(cx).focus(window, cx);
        self.palette = Some(inspector);
        cx.notify();
    }

    /// Runs a palette command.
    pub fn run(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        match command {
            Command::Edit(field) => {
                let action = Action::Edit(field);
                if let Some(view) = self.peek.clone().or_else(|| self.issue.clone()) {
                    view.update(cx, |v, cx| v.act(action, window, cx));
                } else if let Some(list) = self.list.clone() {
                    list.update(cx, |l, cx| l.act(action, window, cx));
                } else if let Some(board) = self.shown_board().cloned() {
                    board.update(cx, |b, cx| b.act(action, window, cx));
                } else if let Some(timeline) = self.shown_timeline().cloned() {
                    timeline.update(cx, |t, cx| t.act(action, window, cx));
                }
            }
            Command::EditDescription => {
                if let Some(view) = self.peek.clone().or_else(|| self.issue.clone()) {
                    view.update(cx, |v, cx| v.act(Action::EditDescription, window, cx));
                }
            }
            Command::AddToChart => {
                if let Some(view) = self.peek.clone().or_else(|| self.issue.clone()) {
                    view.update(cx, |v, cx| v.open_add_to_chart(None, window, cx));
                } else if let Some(list) = self.list.clone() {
                    list.update(cx, |l, cx| l.open_add_to_chart(None, window, cx));
                } else if let Some(board) = self.shown_board().cloned() {
                    board.update(cx, |b, cx| b.open_add_to_chart(None, window, cx));
                } else if let Some(timeline) = self.shown_timeline().cloned() {
                    timeline.update(cx, |t, cx| t.open_add_to_chart(None, window, cx));
                }
            }
            Command::Create => self.open_create(window, cx),
            Command::Shortcuts => {
                self.sheet = true;
                cx.notify();
            }
            Command::Go(route) => navigate(route, cx),
            Command::OpenUrl(url) => crate::platform::open_tab(&url),
            Command::Document(id, section) => self.open_document(id, section, cx),
            Command::NewDocument => {
                if self.docs().is_none() {
                    let Some(slug) = self.route.workspace().cloned() else {
                        return;
                    };
                    navigate(Route::docs(slug), cx);
                }
                if let Some(docs) = self.docs.clone() {
                    docs.update(cx, |d, cx| d.new_document(None, None, window, cx));
                }
            }
            Command::MoveDocument => {
                if let Some(docs) = self.docs().cloned() {
                    docs.update(cx, |d, cx| d.move_document(None, window, cx));
                }
            }
            Command::DeleteDocument => {
                if let Some(docs) = self.docs().cloned() {
                    docs.update(cx, |d, cx| d.delete_document(None, window, cx));
                }
            }
            Command::Issue(id) => {
                let route = self.workspace.as_ref().and_then(|w| {
                    let slug = self.route.workspace()?;
                    views::list::issue_route(slug, &w.read(cx).replica, &id)
                });
                if let Some(route) = route {
                    navigate(route, cx);
                }
            }
        }
    }

    /// Opens the `G` chord: a key for each place to go (§7).
    pub fn open_chord(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(slug) = self.route.workspace().cloned() else {
            return;
        };
        let go = |key: &'static str, label: &'static str, route: Route| {
            ChordNode::command(key, label, move |_, cx| navigate(route.clone(), cx))
        };
        let nodes = vec![
            go("i", "Issues", Route::issues(slug.clone())),
            go(
                "b",
                "Board",
                Route::Board {
                    ws: slug.clone(),
                    q: String::new(),
                },
            ),
            go(
                "t",
                "Timeline",
                Route::Timeline {
                    ws: slug.clone(),
                    q: String::new(),
                },
            ),
            go("d", "Docs", Route::docs(slug.clone())),
            go(
                "p",
                "Pull requests",
                Route::Pulls {
                    ws: slug.clone(),
                    tab: crate::route::PullsTab::ForMe,
                    q: String::new(),
                },
            ),
            go(
                "m",
                "My issues",
                Route::MyIssues {
                    ws: slug.clone(),
                    tab: crate::route::MyTab::Assigned,
                },
            ),
            go(
                "s",
                "Settings",
                Route::WorkspaceSettings {
                    ws: slug.clone(),
                    tab: crate::route::SettingsTab::General,
                },
            ),
            go("a", "Account", Route::Account),
            ChordNode::submenu("w", "Switch workspace", |cx| {
                let Some(me) = &Session::get(cx).me else {
                    return Vec::new();
                };
                me.workspaces
                    .iter()
                    .take(9)
                    .enumerate()
                    .map(|(n, w)| {
                        let route = Route::issues(w.slug.clone());
                        ChordNode::command((n + 1).to_string(), w.name.clone(), move |_, cx| {
                            navigate(route.clone(), cx)
                        })
                    })
                    .collect()
            }),
        ];
        let focus = self.focus.clone();
        let chord = cx.new(|cx| {
            let mut t = Transient::new("G".into(), nodes, cx);
            t.set_parent_focus(focus);
            t
        });
        cx.subscribe(&chord, |root, _, _: &metor_gpui::motion::Closed, cx| {
            root.chord = None;
            cx.notify();
        })
        .detach();
        chord.read(cx).focus_handle(cx).focus(window, cx);
        self.chord = Some(chord);
        cx.notify();
    }

    /// The palette, while open.
    pub fn palette(&self) -> Option<&Entity<Inspector>> {
        self.palette.as_ref()
    }

    /// Whether the `?` sheet is open.
    pub fn sheet_open(&self) -> bool {
        self.sheet
    }

    pub fn close_sheet(&mut self, cx: &mut Context<Self>) {
        self.sheet = false;
        cx.notify();
    }

    fn page(&self, cx: &mut Context<Self>) -> AnyElement {
        let session = Session::get(cx);
        let slug = self.route.workspace();
        if let Some(slug) = slug
            && session.workspace_by_slug(slug).is_none()
        {
            return views::message(
                format!("There's no workspace at /{slug}, or you aren't a member of it."),
                cx,
            );
        }
        let body = match &self.route {
            Route::Issue { .. } => self.issue.clone().map(IntoElement::into_any_element),
            Route::Pulls { .. } => self.pulls.clone().map(IntoElement::into_any_element),
            Route::Pull { .. } => self.pull.clone().map(IntoElement::into_any_element),
            Route::Board { .. } => self.board.clone().map(IntoElement::into_any_element),
            Route::Timeline { .. } | Route::Chart { .. } => self.timeline.clone().map(IntoElement::into_any_element),
            Route::Docs { .. } => self.docs.clone().map(IntoElement::into_any_element),
            Route::Account | Route::Setup | Route::WorkspaceSettings { .. } => {
                self.form_page.as_ref().map(FormPage::element)
            }
            _ => self.list.clone().map(IntoElement::into_any_element),
        };
        views::page(&self.route, self.workspace.as_ref(), body, cx)
    }
}

impl Focusable for Root {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Root {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        self.leaving_peek.track(self.peek.as_ref(), cx);
        self.leaving_pull_peek.track(self.pull_peek.as_ref(), cx);
        self.leaving_create.track(self.create.as_ref(), cx);
        self.leaving_sheet.track(self.sheet.then_some(&()), cx);
        // Each fills the window, so a wrapper that fills it too can fade it without moving it.
        let layer = || div().absolute().inset_0();
        let peek = self.peek.clone().map(|p| fade_in(("peek", p.entity_id()), layer().child(peek_popup(p, cx)), cx));
        let peek_out = self.leaving_peek.leaving(window).map(|(p, fade)| fade_out(fade, layer().child(peek_popup(p, cx))));
        let pull_peek = self.pull_peek.clone().map(|p| fade_in(("pull-peek", p.entity_id()), layer().child(peek_popup(p, cx)), cx));
        let pull_peek_out = self.leaving_pull_peek.leaving(window).map(|(p, fade)| fade_out(fade, layer().child(peek_popup(p, cx))));
        let create = self.create.clone().map(|m| fade_in(("create", m.entity_id()), layer().child(m), cx));
        let create_out = self.leaving_create.leaving(window).map(|(m, fade)| fade_out(fade, layer().child(m)));
        let sheet = self.sheet.then(|| fade_in("sheet", layer().child(views::shortcuts(cx)), cx));
        let sheet_out = self.leaving_sheet.leaving(window).map(|((), fade)| fade_out(fade, layer().child(views::shortcuts(cx))));
        let root = div()
            .id("root")
            .key_context("Root")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            // After an input lets go of focus, a click anywhere brings the shortcuts back.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|root, _, window, cx| {
                    if window.focused(cx).is_none() {
                        window.focus(&root.focus, cx);
                    }
                }),
            )
            .relative()
            .size_full()
            .flex()
            .flex_row()
            .font_family(font_family(cx))
            // The base every surface sits on: headers, selections and cards are raised to
            // `bg_primary` above it, matching metor-ci and metor-panel.
            .bg(theme.bg_secondary)
            .text_color(theme.text_secondary)
            .text_size(px(views::common::TEXT));
        let session = Session::get(cx);
        if !session.is_signed_in() {
            let return_to = match &self.route {
                Route::SignIn => "/".to_string(),
                route => route.to_string(),
            };
            return root
                .child(views::sign_in(session.notice.clone(), return_to, cx))
                .children(Toasts::render(window, cx));
        }
        if session.me.is_none() {
            let body = match &self.me_error {
                Some(e) => views::retry(
                    format!("Couldn't reach the server: {e}"),
                    cx.listener(|root, _, _, cx| root.load_me(cx)),
                    cx,
                ),
                None => views::message("Loading…", cx),
            };
            return root.child(body);
        }
        let settings = Settings::get(cx);
        let collapsed = settings.sidebar_collapsed;
        // The sidebar slides between the rail and its full width, drawn full over the slide
        // and clipped, and turns into the rail once it is shut.
        let full = self.resizing.unwrap_or(settings.sidebar_width);
        let open = self.sidebar_open.amount(!collapsed, window, cx);
        let compact = open == 0.0;
        let width = SIDE_RAIL_WIDTH + (full - SIDE_RAIL_WIDTH) * open;
        let banner = self
            .workspace
            .as_ref()
            .and_then(|w| w.read(cx).banner())
            .map(|text| Banner::new(StateTone::Queued, text));
        let sidebar = views::sidebar::sidebar(
            &self.route,
            self.workspace.as_ref(),
            compact,
            cx,
        );
        root.on_mouse_move(cx.listener(|root, event: &MouseMoveEvent, _, cx| {
            if root.resizing.is_some() {
                let x = f32::from(event.position.x);
                root.resizing = Some(x.clamp(*SIDEBAR_WIDTH.start(), *SIDEBAR_WIDTH.end()));
                cx.notify();
            }
        }))
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|root, _, _, cx| {
                if let Some(width) = root.resizing.take() {
                    Settings::update(cx, |s| s.sidebar_width = width);
                }
            }),
        )
        .child(
            div()
                .relative()
                .flex_none()
                .w(px(width))
                .h_full()
                .child(
                    div()
                        .size_full()
                        .overflow_hidden()
                        .border_r_1()
                        .border_color(theme.border_primary)
                        // Less the border, as wide as the sidebar is when open.
                        .child(div().h_full().w(px(if compact { SIDE_RAIL_WIDTH } else { full } - 1.0)).child(sidebar)),
                )
                .when(!collapsed, |column| {
                    column.child(
                        div()
                            .id("sidebar-edge")
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .right(px(-3.0))
                            .w(px(6.0))
                            .cursor_col_resize()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |root, _, _, cx| {
                                    root.resizing = Some(width);
                                    cx.stop_propagation();
                                }),
                            ),
                    )
                }),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .flex_col()
                .children(banner)
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .child(self.page(cx)),
                ),
        )
        .children(peek_out)
        .children(peek)
        .children(pull_peek_out)
        .children(pull_peek)
        .children(create_out)
        .children(create)
        .children(self.palette.clone())
        .children(self.switcher.clone())
        .children(self.chord.clone())
        .children(sheet_out)
        .children(sheet)
        .children(Toasts::render(window, cx))
    }
}

/// The peek as a popup (D101): centered over a scrim, which closes it on a click, in metor-ci's
/// dialog surface.
fn peek_popup<V: Render>(peek: Entity<V>, cx: &mut Context<Root>) -> impl IntoElement + use<V> {
    let theme = theme(cx);
    div()
        .id("peek-scrim")
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .p(px(24.0))
        .bg(theme.scrim())
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|root, _, _, cx| {
                root.peek = None;
                root.pull_peek = None;
                cx.notify();
            }),
        )
        .child(
            div()
                .id("peek")
                .w(px(PEEK_WIDTH))
                .max_w_full()
                .h(relative(PEEK_HEIGHT))
                .rounded(px(6.0))
                .overflow_hidden()
                .border_1()
                .border_color(theme.border_primary)
                .bg(theme.surface_bg())
                .shadow_lg()
                // Clicks inside stay inside.
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(peek),
        )
}
