//! The pages and the pieces they share. The issue list, issue page, settings and setup are
//! later steps of plan 07; until then their routes show what the replica holds in plain form.

pub mod account;
pub mod board;
pub mod changes;
pub mod common;
pub mod create;
pub mod fields;
pub mod form;
pub mod issue;
pub mod docs;
pub mod list;
pub mod live_text;
pub mod menu;
pub mod merge;
pub mod palette;
pub mod pull;
pub mod pulls;
pub mod query;
pub mod review_bar;
pub mod select;
pub mod setup;
pub mod sidebar;
pub mod table;
pub mod thread;
pub mod timeline;
pub mod workspace_settings;

use gpui::{AnyElement, App, ClickEvent, Entity, IntoElement, SharedString, Window, div, prelude::*, px};
use metor_gpui::{DialogButton, PageHeader, StateTone, theme};

use crate::app::{History, navigate, navigate_with};
use crate::route::{IssuesView, MyTab, PullsTab, Route, SettingsTab};
use crate::layout::{ListStyle, Scope};
use crate::session::Session;
use crate::settings::Settings;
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

/// The sign-in page: a bordered card with the GitHub sign-in button and any notice from the
/// previous session, matching metor-ci's login card.
pub fn sign_in(notice: Option<String>, return_to: String, cx: &App) -> AnyElement {
    let theme = theme(cx);
    centered(cx)
        .child(
            form::card(cx)
                .w(px(440.0))
                .max_w_full()
                .gap(px(12.0))
                .p(px(20.0))
                .child(
                    div()
                        .text_size(px(common::H2))
                        .text_color(theme.text_primary)
                        .child("Circular"),
                )
                .child(
                    div()
                        .text_color(theme.text_secondary)
                        .child("Your GitHub issues, planned like a team."),
                )
                .when_some(notice, |card, notice| {
                    card.child(div().text_color(theme.state_color(StateTone::Failure)).child(notice))
                })
                .child(
                    form::glyph_button("sign-in", "\u{f408}", "Sign in with GitHub", true, cx).on_click(
                        move |_, _, cx| {
                            let return_to = return_to.clone();
                            cx.update_global::<Session, _>(move |s, _| s.begin_sign_in(&return_to));
                        },
                    ),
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
        Route::Setup => with_header("Set up a workspace", None, Vec::new(), body(), cx),
        Route::Account => with_header("Account", None, Vec::new(), body(), cx),
        Route::Issues { ws, view, q } => {
            let labels: Vec<&str> = IssuesView::ALL.iter().map(|v| v.label()).collect();
            let chosen = IssuesView::ALL.iter().position(|v| v == view);
            let tabs = common::selector("issues-view", &labels, chosen, {
                let (ws, q) = (ws.clone(), q.clone());
                move |ix, _, cx| {
                    let route = Route::Issues {
                        ws: ws.clone(),
                        view: IssuesView::ALL[ix],
                        q: q.clone(),
                    };
                    navigate_with(route, History::Replace, cx);
                }
            }, cx);
            let style = style_selector(Scope::View(*view), cx);
            with_header("Issues", Some(tabs.into_any_element()), vec![style], body(), cx)
        }
        Route::Docs { .. } => body(),
        Route::Board { .. } => with_header("Board", None, Vec::new(), body(), cx),
        Route::Timeline { .. } | Route::Chart { .. } => with_header("Timeline", None, Vec::new(), body(), cx),
        Route::MyIssues { ws, tab } => {
            let tabs = common::selector(
                "my-issues-tab",
                &["Assigned", "Created"],
                Some(usize::from(*tab == MyTab::Created)),
                {
                    let ws = ws.clone();
                    move |ix, _, cx| {
                        let tab = if ix == 0 { MyTab::Assigned } else { MyTab::Created };
                        navigate_with(Route::MyIssues { ws: ws.clone(), tab }, History::Replace, cx);
                    }
                },
                cx,
            );
            let style = style_selector(Scope::Mine(*tab), cx);
            with_header("My issues", Some(tabs.into_any_element()), vec![style], body(), cx)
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
        Route::Pulls { ws, tab, q } => {
            let labels: Vec<&str> = PullsTab::ALL.iter().map(|t| t.label()).collect();
            let chosen = PullsTab::ALL.iter().position(|t| t == tab);
            let tabs = common::selector("pulls-tab", &labels, chosen, {
                let (ws, q) = (ws.clone(), q.clone());
                move |ix, _, cx| {
                    navigate_with(Route::Pulls { ws: ws.clone(), tab: PullsTab::ALL[ix], q: q.clone() }, History::Replace, cx);
                }
            }, cx);
            let heading = div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(12.0))
                .child(tabs)
                .when(*tab != PullsTab::ForMe, |row| row.child(pulls::chips(ws, *tab, q, cx)));
            with_header("Pull requests", Some(heading.into_any_element()), Vec::new(), body(), cx)
        }
        Route::Pull { pull: path, .. } => {
            let Some(w) = workspace.map(|w| w.read(cx)) else {
                return message("Loading…", cx);
            };
            if let Some(view) = list.take() {
                return view;
            }
            if w.status == Status::Loading {
                return message("Loading…", cx);
            }
            let url = format!("{}/{}/{}/pull/{}", crate::session::Session::github_url(cx), path.owner, path.repo, path.number);
            centered(cx)
                .child(format!(
                    "{}/{}#{} isn't in this workspace's review repos.",
                    path.owner, path.repo, path.number
                ))
                .child(DialogButton::new("pull-on-github", "Open on GitHub", None).on_click(move |_, _, _| {
                    crate::platform::open_tab(&url);
                }))
                .into_any_element()
        }
        Route::WorkspaceSettings { ws, tab } => {
            let labels: Vec<&str> = SettingsTab::ALL.iter().map(|t| t.label()).collect();
            let chosen = SettingsTab::ALL.iter().position(|t| t == tab);
            let tabs = common::selector("settings-tab", &labels, chosen, {
                let ws = ws.clone();
                move |ix, _, cx| {
                    let route = Route::WorkspaceSettings {
                        ws: ws.clone(),
                        tab: SettingsTab::ALL[ix],
                    };
                    navigate(route, cx);
                }
            }, cx);
            with_header("Settings", Some(tabs.into_any_element()), Vec::new(), body(), cx)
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

/// A list page's List/Table switch, saved with the view's other display options.
fn style_selector(scope: Scope, cx: &App) -> AnyElement {
    let key = scope.key();
    let style = Settings::get(cx).displays.get(&key).map(|d| d.style).unwrap_or_default();
    common::selector(
        "list-style",
        &["List", "Table"],
        Some(usize::from(style == ListStyle::Table)),
        move |ix, _, cx| {
            let style = if ix == 0 { ListStyle::Cards } else { ListStyle::Table };
            let key = key.clone();
            Settings::update(cx, move |s| s.displays.entry(key).or_default().style = style);
        },
        cx,
    )
    .into_any_element()
}

/// A page under metor-gpui's [`PageHeader`]: the title and `tabs` on the left, `controls` on the
/// right.
fn with_header(
    title: &'static str,
    tabs: Option<AnyElement>,
    controls: Vec<AnyElement>,
    body: AnyElement,
    _cx: &App,
) -> AnyElement {
    let mut header = PageHeader::new(title).actions(controls);
    if let Some(tabs) = tabs {
        header = header.after_title(tabs);
    }
    div()
        .size_full()
        .flex()
        .flex_col()
        .child(header)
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
        .child(div().flex().flex_row().gap(px(24.0)).text_size(px(common::TEXT)).children(columns))
        .on_dismiss(cx.listener(|root, _, _, cx| root.close_sheet(cx)))
        .into_any_element()
}

/// What a page of issues, the list or the board, asks of the root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PageEvent {
    /// Show `issue` in the peek.
    Peek(circular_types::IssueId),
}
