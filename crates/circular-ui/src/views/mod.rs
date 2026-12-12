//! The pages and the pieces they share. The issue list, issue page, settings and setup are
//! later steps of plan 07; until then their routes show what the replica holds in plain form.

pub mod common;
pub mod create;
pub mod fields;
pub mod issue;
pub mod list;
pub mod palette;
pub mod sidebar;

use gpui::{AnyElement, App, ClickEvent, Entity, IntoElement, SharedString, Window, div, prelude::*, px};
use metor_gpui::{DialogButton, PageHeader, StateTone, Tab, Tabs, theme};

use crate::app::{History, navigate, navigate_with};
use crate::route::{IssuesView, MyTab, Route, SettingsTab};
use crate::session::Session;
use crate::workspace::{Status, WorkspaceState};

/// A centered line of text filling the page.
pub fn message(text: impl Into<SharedString>, cx: &App) -> AnyElement {
    centered(cx).child(text.into()).into_any_element()
}

/// A centered message with a Retry button.
pub fn retry(
    text: impl Into<SharedString>,
    on_retry: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    centered(cx)
        .child(text.into())
        .child(DialogButton::new("retry", "Retry", None).on_click(on_retry))
        .into_any_element()
}

fn centered(cx: &App) -> gpui::Div {
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(12.0))
        .text_color(theme(cx).text_secondary)
}

/// The sign-in page: one button, and why the last session ended if it did.
pub fn sign_in(notice: Option<String>, return_to: String, cx: &App) -> AnyElement {
    let theme = theme(cx);
    centered(cx)
        .child(
            div()
                .text_size(px(20.0))
                .text_color(theme.text_primary)
                .child("Circular"),
        )
        .child("Your GitHub issues, planned like a team.")
        .when_some(notice, |page, notice| {
            page.child(div().text_color(theme.state_color(StateTone::Failure)).child(notice))
        })
        .child(
            DialogButton::new("sign-in", "Sign in with GitHub", Some(StateTone::Active)).on_click(
                move |_, _, cx| {
                    let return_to = return_to.clone();
                    cx.update_global::<Session, _>(move |s, _| s.begin_sign_in(&return_to));
                },
            ),
        )
        .into_any_element()
}

/// The page for `route` in `workspace`. `body` is the page entity the root keeps for the
/// route, if any: the issue list, or the issue view.
pub fn page(
    route: &Route,
    workspace: Option<&Entity<WorkspaceState>>,
    body: Option<AnyElement>,
    cx: &App,
) -> AnyElement {
    let mut list = body;
    let mut body = || list.take().unwrap_or_else(|| message("Loading…", cx));
    match route {
        Route::Home => home(cx),
        Route::SignIn => message("Signing in…", cx),
        Route::Setup => message("Setting up a workspace in the browser isn't built yet.", cx),
        Route::Account => account(cx),
        Route::Issues { ws, view, q } => {
            let tabs = Tabs::new(
                "issues-view",
                IssuesView::ALL.iter().map(|v| Tab::new(v.label())).collect(),
                IssuesView::ALL.iter().position(|v| v == view).unwrap_or(0),
            )
            .on_select({
                let (ws, q) = (ws.clone(), q.clone());
                move |ix, _, cx| {
                    let route = Route::Issues {
                        ws: ws.clone(),
                        view: IssuesView::ALL[ix],
                        q: q.clone(),
                    };
                    navigate_with(route, History::Replace, cx);
                }
            });
            with_header("Issues", Some(tabs.into_any_element()), body(), cx)
        }
        Route::MyIssues { ws, tab } => {
            let tabs = Tabs::new(
                "my-issues-tab",
                vec![Tab::new("Assigned"), Tab::new("Created")],
                usize::from(*tab == MyTab::Created),
            )
            .on_select({
                let ws = ws.clone();
                move |ix, _, cx| {
                    let tab = if ix == 0 { MyTab::Assigned } else { MyTab::Created };
                    navigate_with(Route::MyIssues { ws: ws.clone(), tab }, History::Replace, cx);
                }
            });
            with_header(
                "My issues",
                Some(tabs.into_any_element()),
                body(),
                cx,
            )
        }
        Route::Issue { issue: path, .. } => {
            let Some(w) = workspace.map(|w| w.read(cx)) else {
                return message("Loading…", cx);
            };
            if let Some(view) = list.take() {
                return view;
            }
            if w.status == Status::Loading {
                return message("Loading…", cx);
            }
            message(
                format!("{}/{}#{} isn't in this workspace.", path.owner, path.repo, path.number),
                cx,
            )
        }
        Route::WorkspaceSettings { ws, tab } => {
            let tabs = Tabs::new(
                "settings-tab",
                SettingsTab::ALL.iter().map(|t| Tab::new(t.label())).collect(),
                SettingsTab::ALL.iter().position(|t| t == tab).unwrap_or(0),
            )
            .on_select({
                let ws = ws.clone();
                move |ix, _, cx| {
                    let route = Route::WorkspaceSettings {
                        ws: ws.clone(),
                        tab: SettingsTab::ALL[ix],
                    };
                    navigate(route, cx);
                }
            });
            with_header(
                "Settings",
                Some(tabs.into_any_element()),
                message("Workspace settings aren't built yet.", cx),
                cx,
            )
        }
        Route::NotFound(path) => centered(cx)
            .child(format!("Nothing at {path}"))
            .child(
                DialogButton::new("not-found-home", "Go home", None)
                    .on_click(|_, _, cx| navigate(Route::Home, cx)),
            )
            .into_any_element(),
    }
}

fn with_header(
    title: impl Into<SharedString>,
    tabs: Option<AnyElement>,
    body: AnyElement,
    cx: &App,
) -> AnyElement {
    div()
        .size_full()
        .flex()
        .flex_col()
        .bg(theme(cx).bg_primary)
        .child(PageHeader::new(title.into()).tabs(tabs))
        .child(div().flex_1().min_h_0().child(body))
        .into_any_element()
}

/// `/` with no workspace to open.
fn home(cx: &App) -> AnyElement {
    let admin = Session::get(cx).me.as_ref().is_some_and(|m| m.server_admin);
    if !admin {
        return message(
            "You aren't in a workspace yet. Ask a workspace admin to invite you.",
            cx,
        );
    }
    centered(cx)
        .child("There are no workspaces yet.")
        .child(
            DialogButton::new("setup", "Set up a workspace", Some(StateTone::Active))
                .on_click(|_, _, cx| navigate(Route::Setup, cx)),
        )
        .into_any_element()
}

fn account(cx: &App) -> AnyElement {
    let login = Session::get(cx)
        .me
        .as_ref()
        .map(|m| m.login.clone())
        .unwrap_or_default();
    let body = centered(cx)
        .child(format!("Signed in as {login}"))
        .child(DialogButton::new("sign-out", "Sign out", None).on_click(|_, _, cx| {
            let client = Session::get(cx).client().cloned();
            cx.update_global::<Session, _>(|s, _| s.sign_out());
            if let Some(client) = client {
                // Ends the session on the server too; the local token is gone either way.
                cx.spawn(async move |_| {
                    let _ = client.sign_out().await;
                })
                .detach();
            }
        }))
        .into_any_element();
    with_header("Settings", None, body, cx)
}


/// The `?` sheet: every binding, from the key table, by where it applies.
pub fn shortcuts(cx: &mut gpui::Context<crate::app::Root>) -> AnyElement {
    use crate::keys::{BINDINGS, Scope};
    let theme = theme(cx);
    let columns = Scope::ALL.into_iter().map(|scope| {
        let rows = BINDINGS.iter().filter(|b| b.scope == scope).map(|b| {
            div()
                .flex()
                .flex_row()
                .gap(px(12.0))
                .h(px(22.0))
                .items_center()
                .child(div().flex_1().text_color(theme.text_secondary).child(b.label))
                .child(
                    div()
                        .px(px(6.0))
                        .rounded(px(3.0))
                        .bg(theme.bg_elevated)
                        .text_color(theme.text_primary)
                        .child(b.display()),
                )
        });
        div()
            .w(px(230.0))
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(div().mb(px(6.0)).text_color(theme.text_primary).child(scope.label()))
            .children(rows)
    });
    metor_gpui::Modal::new("Keyboard shortcuts")
        .child(div().flex().flex_row().gap(px(24.0)).text_size(px(12.0)).children(columns))
        .on_dismiss(cx.listener(|root, _, _, cx| root.close_sheet(cx)))
        .into_any_element()
}
