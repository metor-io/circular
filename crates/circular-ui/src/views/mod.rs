//! The pages and the pieces they share. The issue list, issue page, settings and setup are
//! later steps of plan 07; until then their routes show what the replica holds in plain form.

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

/// The page for `route` in `workspace`.
pub fn page(route: &Route, workspace: Option<&Entity<WorkspaceState>>, cx: &App) -> AnyElement {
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
            with_header("Issues", Some(tabs.into_any_element()), issues(workspace, None, cx), cx)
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
                issues(workspace, Some(*tab), cx),
                cx,
            )
        }
        Route::Issue { issue: path, .. } => {
            let Some(w) = workspace.map(|w| w.read(cx)) else {
                return message("Loading…", cx);
            };
            let found = w.replica.issues.values().find(|i| {
                i.spec.number == path.number
                    && w.replica.repos.get(&i.spec.repo).is_some_and(|r| {
                        r.spec.owner.eq_ignore_ascii_case(&path.owner)
                            && r.spec.name.eq_ignore_ascii_case(&path.repo)
                    })
            });
            match found {
                Some(i) => with_header(
                    format!("{}#{}", path.repo, path.number),
                    None,
                    div()
                        .p(px(16.0))
                        .text_size(px(16.0))
                        .text_color(theme(cx).text_primary)
                        .child(i.spec.title.clone())
                        .into_any_element(),
                    cx,
                ),
                None if w.status == Status::Loading => message("Loading…", cx),
                None => message(
                    format!("{}/{}#{} isn't in this workspace.", path.owner, path.repo, path.number),
                    cx,
                ),
            }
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

/// Issue titles in the workspace, or the user's when `mine` says which. The list proper is
/// step 6.
fn issues(workspace: Option<&Entity<WorkspaceState>>, mine: Option<MyTab>, cx: &App) -> AnyElement {
    let Some(w) = workspace.map(|w| w.read(cx)) else {
        return message("Loading…", cx);
    };
    if w.status == Status::Loading {
        return message("Loading…", cx);
    }
    let theme = theme(cx);
    let mut rows: Vec<_> = w
        .replica
        .issues
        .values()
        .filter(|i| match mine {
            None => true,
            Some(MyTab::Assigned) => i.spec.assignees.contains(&w.me),
            Some(MyTab::Created) => i.spec.author.as_ref() == Some(&w.me),
        })
        .collect();
    rows.sort_by_key(|i| std::cmp::Reverse(i.updated_at));
    if rows.is_empty() {
        return message("No issues.", cx);
    }
    let count = rows.len();
    div()
        .id("issue-titles")
        .size_full()
        .overflow_y_scroll()
        .p(px(12.0))
        .child(
            div()
                .pb(px(8.0))
                .text_color(theme.text_tertiary)
                .child(format!("{count} issues")),
        )
        .children(rows.into_iter().take(500).map(|i| {
            let repo = w
                .replica
                .repos
                .get(&i.spec.repo)
                .map_or("?", |r| r.spec.name.as_str());
            div()
                .flex()
                .flex_row()
                .gap(px(12.0))
                .h(px(28.0))
                .items_center()
                .child(
                    div()
                        .w(px(120.0))
                        .text_color(theme.text_tertiary)
                        .child(format!("{repo}#{}", i.spec.number)),
                )
                .child(div().text_color(theme.text_primary).child(i.spec.title.clone()))
        }))
        .into_any_element()
}
