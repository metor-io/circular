//! The sidebar (plan 07 §4.3): the workspace switcher, the workspace's views, then settings and
//! the account. Collapsed (`[`), it is a rail of icons.

use gpui::{Entity, IntoElement, SharedString, div, prelude::*, px};
use metor_gpui::{Avatar, CONTROL_HEIGHT, CONTROL_RADIUS, Icon, side_tab, side_tabs, theme};

use crate::app::{Root, navigate};
use crate::settings::Settings;
use crate::views::common::{SMALL, collapse_toggle, icon_action};
use crate::route::{MyTab, PullsTab, Route, Section, SettingsTab};
use crate::session::Session;
use crate::workspace::WorkspaceState;

/// The sidebar for `route`.
pub fn sidebar(
    route: &Route,
    workspace: Option<&Entity<WorkspaceState>>,
    compact: bool,
    cx: &mut gpui::Context<Root>,
) -> impl IntoElement + use<> {
    let theme = theme(cx);
    let session = Session::get(cx);
    let current = workspace.and_then(|w| session.workspace(&w.read(cx).id));
    let name = current.map_or("Circular".to_string(), |w| w.name.clone());
    let slug = current.map(|w| w.slug.clone());
    let section = route.section();
    let login = session.me.as_ref().map(|m| m.login.clone()).unwrap_or_default();
    let charts: Vec<(circular_types::ChartId, String)> = workspace
        .map(|w| w.read(cx).charts().into_iter().map(|(id, c)| (id, c.name)).collect())
        .unwrap_or_default();
    let docs_on = workspace.is_some_and(|w| w.read(cx).docs().is_some());
    // Pull requests (plan 17 §2.2), while review is on, with how many ask for your review.
    let requested = workspace.and_then(|w| {
        let w = w.read(cx);
        w.reviews().map(|_| crate::review::requested_count(&w.replica, &w.me))
    });
    let shown_chart = match route {
        Route::Chart { id, .. } => Some(id.clone()),
        _ => None,
    };

    let header = div()
        .id("workspace-switcher")
        .relative()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .rounded(px(CONTROL_RADIUS))
        // Collapsed, a square the size of the rail's tabs, the badge in its middle.
        .when(compact, |h| h.justify_center().size(px(CONTROL_HEIGHT)))
        .when(!compact, |h| h.h(px(32.0)).px(px(6.0)))
        .cursor_pointer()
        .hover(|s| s.bg(theme.selection_bg))
        .on_click(cx.listener(|root, e: &gpui::ClickEvent, window, cx| root.open_switcher(e.position(), window, cx)))
        .child(Avatar::new(name.clone()).size(20.0))
        .when(!compact, |h| {
            h.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_color(theme.text_primary)
                    .child(name),
            )
            .child(Icon::ChevronDown.svg(10.0, theme.text_tertiary))
        });
    let toggle = || {
        let (icon, label) = if compact {
            (Icon::ChevronRight, "Expand sidebar ([)")
        } else {
            (Icon::ChevronLeft, "Collapse sidebar ([)")
        };
        collapse_toggle("sidebar-toggle", icon, label, cx).on_click(|_, _, cx| toggle_sidebar(cx))
    };
    // Expanded, the toggle sits beside the switcher; collapsed, at the foot of the rail.
    let header = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .when(compact, |row| row.justify_center())
        .child(if compact { header } else { header.flex_1().min_w_0() })
        .when(!compact, |row| row.child(toggle()));

    let page = |id: &'static str, label: &'static str, icon: Icon, active: bool, to: Option<Route>| {
        side_tab(id, label)
            .icon(icon)
            .compact(compact)
            .active(active)
            .disabled(to.is_none())
            .on_click(move |_, _, cx| {
                if let Some(to) = to.clone() {
                    navigate(to, cx);
                }
            })
    };
    let ws_route = |f: fn(circular_types::Slug) -> Route| slug.clone().map(f);
    side_tabs(cx)
        .size_full()
        .child(header)
        .child(page(
            "my-issues",
            "My issues",
            Icon::Favorite,
            section == Section::MyIssues,
            ws_route(|ws| Route::MyIssues { ws, tab: MyTab::Assigned }),
        ))
        .child(page(
            "issues",
            "Issues",
            Icon::Outline,
            section == Section::Issues,
            ws_route(Route::issues),
        ))
        .when_some(requested, |tabs, n| {
            let tab = page(
                "pulls",
                "Pull requests",
                Icon::PullRequest,
                section == Section::Pulls,
                ws_route(|ws| Route::Pulls { ws, tab: PullsTab::Open, q: String::new() }),
            );
            tabs.child(if compact || n == 0 {
                tab
            } else {
                tab.end(div().text_size(px(SMALL)).text_color(theme.text_tertiary).child(n.to_string()))
            })
        })
        .child(page(
            "board",
            "Board",
            Icon::Dashboard,
            section == Section::Board,
            ws_route(|ws| Route::Board { ws, q: String::new() }),
        ))
        .child({
            let tab = page(
                "timeline",
                "Timeline",
                Icon::Chart,
                section == Section::Timeline && shown_chart.is_none(),
                ws_route(|ws| Route::Timeline { ws, q: String::new() }),
            );
            if compact || slug.is_none() {
                tab
            } else {
                tab.end(icon_action("new-chart", Icon::Add, "New chart", cx).on_click(cx.listener(|root, _, _, cx| {
                    cx.stop_propagation();
                    root.new_chart(cx);
                })))
            }
        })
        // Charts, by name, under the timeline (plan 10 §4.1).
        .children(charts.into_iter().filter(|_| !compact).map(|(id, name)| {
            let active = shown_chart.as_ref() == Some(&id);
            let to = slug.clone().map(|ws| Route::Chart { ws, id: id.clone() });
            side_tab(SharedString::from(format!("chart-{id}")), name)
                .indent(22.0)
                .active(active)
                .on_click(move |_, _, cx| {
                    if let Some(to) = to.clone() {
                        navigate(to, cx);
                    }
                })
        }))
        // Documents (plan 14), while they are on.
        .when(docs_on, |tabs| {
            tabs.child(page(
                "docs",
                "Docs",
                Icon::Folder,
                section == Section::Docs,
                ws_route(|ws| Route::Docs { ws, at: None }),
            ))
        })
        // Later plans' views, shown so the shape of the app is clear.
        .child(page("cycles", "Cycles", Icon::Loop, false, None))
        .child(div().flex_1())
        .child(page(
            "settings",
            "Settings",
            Icon::Setting,
            section == Section::Settings,
            ws_route(|ws| Route::WorkspaceSettings { ws, tab: SettingsTab::General }),
        ))
        .child(
            side_tab("account", login.clone())
                .lead(Avatar::new(login).size(16.0))
                .compact(compact)
                .active(section == Section::Account)
                .on_click(|_, _, cx| navigate(Route::Account, cx)),
        )
        .when(compact, |tabs| {
            tabs.child(div().flex().justify_center().pt(px(6.0)).child(toggle()))
        })
}

/// Collapses the sidebar to its rail of icons, or expands it again, and remembers the choice.
pub fn toggle_sidebar(cx: &mut gpui::App) {
    Settings::update(cx, |s| s.sidebar_collapsed = !s.sidebar_collapsed);
}
