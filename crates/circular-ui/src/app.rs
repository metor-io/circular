//! The root view (plan 07 §4): sign-in, the frame of sidebar, banner and page, navigation and
//! the workspace the route names.

use futures_util::StreamExt;
use gpui::{
    AnyElement, App, AppContext, Context, Entity, FocusHandle, Focusable, Global, IntoElement,
    KeyDownEvent, MouseButton, MouseMoveEvent, Render, Subscription, Task, WeakEntity, Window,
    div, prelude::*, px,
};
use metor_gpui::{
    Banner, Leading, Picker, PickerEvent, PickerItem, SIDE_RAIL_WIDTH, StateTone, Toasts,
    font_family, theme,
};

use crate::platform;
use crate::route::Route;
use crate::session::{Handoff, Session};
use crate::settings::{SIDEBAR_WIDTH, Settings};
use crate::views;
use crate::views::list::{IssueList, ListEvent, scope_of};
use crate::workspace::WorkspaceState;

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
    focus: FocusHandle,
    /// The workspace switcher, while open.
    switcher: Option<Entity<Picker>>,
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
            self.me_task = None;
            self.switcher = None;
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
        self.resolve(cx);
        cx.notify();
    }

    /// Settles the route against `/me`: picks the workspace for `/`, follows a former slug,
    /// opens the workspace the route names, and sets the title.
    fn resolve(&mut self, cx: &mut Context<Self>) {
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
            return;
        };
        if self.workspace.as_ref().is_some_and(|w| w.read(cx).id == id) {
            self.sync_list(cx);
            return;
        }
        let (Some(client), user) = (session.client().cloned(), me.user.clone()) else {
            return;
        };
        let workspace = cx.new(|cx| WorkspaceState::new(client, id.clone(), user, cx));
        cx.observe(&workspace, |_, _, cx| cx.notify()).detach();
        self.workspace = Some(workspace);
        self.list = None;
        self.sync_list(cx);
        Settings::update(cx, |s| s.last_workspace = Some(id));
    }

    /// Keeps the list in step with the route: created for a list route, told of a new view or
    /// query, dropped elsewhere.
    fn sync_list(&mut self, cx: &mut Context<Self>) {
        let (Some(workspace), Some((scope, q))) = (self.workspace.clone(), scope_of(&self.route)) else {
            self.list = None;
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
        cx.subscribe(&list, |_, list, event: &ListEvent, cx| match event {
            ListEvent::Peek(issue) => {
                if let Some(route) = list.read(cx).route_of(issue, cx) {
                    navigate(route, cx);
                }
            }
        })
        .detach();
        self.list = Some(list);
    }

    /// Opens the workspace switcher under the sidebar's header.
    pub fn open_switcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let session = Session::get(cx);
        let Some(me) = session.me.as_ref() else {
            return;
        };
        let current = self.workspace.as_ref().map(|w| w.read(cx).id.clone());
        let mut items: Vec<PickerItem> = me
            .workspaces
            .iter()
            .map(|w| {
                PickerItem::new(w.slug.to_string(), w.name.clone())
                    .leading(Leading::Avatar(metor_gpui::Avatar::new(w.name.clone())))
                    .hint(w.slug.to_string())
                    .checked(Some(&w.id) == current.as_ref())
            })
            .collect();
        if me.server_admin {
            items.push(PickerItem::new("", "Create a workspace…").section("Admin"));
        }
        let picker = cx.new(|cx| Picker::new("Switch workspace…", items, cx));
        cx.subscribe(&picker, |root, _, event: &PickerEvent, cx| {
            match event {
                PickerEvent::Picked(slug) if slug.is_empty() => navigate(Route::Setup, cx),
                PickerEvent::Picked(slug) => {
                    if let Ok(slug) = slug.parse() {
                        navigate(Route::issues(slug), cx);
                    }
                }
                PickerEvent::Dismissed => {}
                _ => return,
            }
            root.switcher = None;
            cx.notify();
        })
        .detach();
        picker.read(cx).focus_handle(cx).focus(window, cx);
        self.switcher = Some(picker);
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // Keys typed into a field or an overlay stay there (§7).
        if !self.focus.is_focused(window) {
            return;
        }
        if let Some(list) = self.list.clone()
            && list.update(cx, |l, cx| l.key(event, window, cx))
        {
            cx.stop_propagation();
            return;
        }
        let mods = &event.keystroke.modifiers;
        if mods.control || mods.platform || mods.alt {
            return;
        }
        if event.keystroke.key == "[" && Session::get(cx).me.is_some() {
            Settings::update(cx, |s| s.sidebar_collapsed = !s.sidebar_collapsed);
        }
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
        let list = self.list.clone().map(IntoElement::into_any_element);
        views::page(&self.route, self.workspace.as_ref(), list, cx)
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
            .bg(theme.bg_secondary)
            .text_color(theme.text_secondary)
            .text_size(px(12.0));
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
        let width = if collapsed {
            SIDE_RAIL_WIDTH
        } else {
            self.resizing.unwrap_or(settings.sidebar_width)
        };
        let banner = self
            .workspace
            .as_ref()
            .and_then(|w| w.read(cx).banner())
            .map(|text| Banner::new(StateTone::Queued, text));
        let sidebar = views::sidebar::sidebar(
            &self.route,
            self.workspace.as_ref(),
            collapsed,
            self.switcher.clone(),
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
                .border_r_1()
                .border_color(theme.border_primary)
                .child(sidebar)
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
                .child(div().flex_1().min_h_0().child(self.page(cx))),
        )
        .children(Toasts::render(window, cx))
    }
}
