//! URLs and the pages they name (plan 07 §4.4).
//!
//! A [`Route`] parses from a path and query (`From<&str>`) and renders back (`Display`), so a
//! page's state that belongs in the URL survives reloads and can be shared. Workspace pages
//! start with the workspace's slug (D99). Issue paths always carry the owner, so they stay
//! unambiguous when two repos share a name.

use std::fmt;

use circular_types::{ChartId, Slug};
use url::form_urlencoded;

/// Which issues `/{slug}/issues` lists.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum IssuesView {
    /// Started and unstarted work: what a team is doing.
    #[default]
    Active,
    Backlog,
    All,
}

impl IssuesView {
    pub const ALL: [Self; 3] = [Self::Active, Self::Backlog, Self::All];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Backlog => "backlog",
            Self::All => "all",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Active => "Active",
            Self::Backlog => "Backlog",
            Self::All => "All issues",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|v| v.as_str() == s)
    }
}

/// The tabs of `/{slug}/my-issues`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MyTab {
    #[default]
    Assigned,
    Created,
}

impl MyTab {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Assigned => "assigned",
            Self::Created => "created",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        [Self::Assigned, Self::Created]
            .into_iter()
            .find(|t| t.as_str() == s)
    }
}

/// The tabs of `/{slug}/settings`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SettingsTab {
    #[default]
    General,
    Members,
    Statuses,
    Fields,
}

impl SettingsTab {
    pub const ALL: [Self; 4] = [Self::General, Self::Members, Self::Statuses, Self::Fields];

    /// The path segment after `settings`, empty for the general tab.
    fn segment(self) -> &'static str {
        match self {
            Self::General => "",
            Self::Members => "members",
            Self::Statuses => "statuses",
            Self::Fields => "fields",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Members => "Members",
            Self::Statuses => "Statuses",
            Self::Fields => "Fields",
        }
    }
}

/// An issue's place in GitHub: `owner/repo#number`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct IssuePath {
    pub owner: String,
    pub repo: String,
    pub number: u64,
}

/// A file or folder in a docs repo (plan 14 §6.1): `owner/repo` and the path from its root.
/// An empty path is the repo itself.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct DocPath {
    pub owner: String,
    pub repo: String,
    pub path: String,
}

impl DocPath {
    /// Whether the path names a Markdown file rather than a folder.
    pub fn is_file(&self) -> bool {
        circular_types::Document::is_markdown(&self.path)
    }
}

/// A page of the app.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Route {
    /// `/`: the last workspace used, else setup or "no workspace".
    Home,
    SignIn,
    /// Create a workspace (server admins).
    Setup,
    /// The account's settings: theme and sessions.
    Account,
    Issues {
        ws: Slug,
        view: IssuesView,
        /// The query field's text (plan 06's language).
        q: String,
    },
    MyIssues {
        ws: Slug,
        tab: MyTab,
    },
    /// The board (plan 08): the Project's columns by status.
    Board {
        ws: Slug,
        q: String,
    },
    /// The workspace timeline (plan 10, D113): dated issues on a calendar.
    Timeline {
        ws: Slug,
        q: String,
    },
    /// A named chart (plan 10 §3): chosen issues in an order the user drags.
    Chart {
        ws: Slug,
        id: ChartId,
    },
    Issue {
        ws: Slug,
        issue: IssuePath,
    },
    WorkspaceSettings {
        ws: Slug,
        tab: SettingsTab,
    },
    /// The Docs section (plan 14): the pinned tree, and the file or folder `at` names.
    Docs {
        ws: Slug,
        at: Option<DocPath>,
    },
    /// Nothing is at this path.
    NotFound(String),
}

/// The sidebar entry a route belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    MyIssues,
    Issues,
    Board,
    Timeline,
    Docs,
    Settings,
    Account,
    None,
}

impl Route {
    /// All issues in `ws`, with the default view.
    pub fn issues(ws: Slug) -> Self {
        Self::Issues {
            ws,
            view: IssuesView::default(),
            q: String::new(),
        }
    }

    /// The workspace slug the route is in, if it's a workspace page.
    pub fn workspace(&self) -> Option<&Slug> {
        match self {
            Self::Issues { ws, .. }
            | Self::MyIssues { ws, .. }
            | Self::Board { ws, .. }
            | Self::Timeline { ws, .. }
            | Self::Chart { ws, .. }
            | Self::Issue { ws, .. }
            | Self::Docs { ws, .. }
            | Self::WorkspaceSettings { ws, .. } => Some(ws),
            _ => None,
        }
    }

    /// The same page in the workspace now called `slug`, for redirects from a former slug.
    #[must_use]
    pub fn in_workspace(mut self, slug: Slug) -> Self {
        match &mut self {
            Self::Issues { ws, .. }
            | Self::MyIssues { ws, .. }
            | Self::Board { ws, .. }
            | Self::Timeline { ws, .. }
            | Self::Chart { ws, .. }
            | Self::Issue { ws, .. }
            | Self::Docs { ws, .. }
            | Self::WorkspaceSettings { ws, .. } => *ws = slug,
            _ => {}
        }
        self
    }

    pub fn section(&self) -> Section {
        match self {
            Self::Issues { .. } | Self::Issue { .. } => Section::Issues,
            Self::MyIssues { .. } => Section::MyIssues,
            Self::Board { .. } => Section::Board,
            Self::Timeline { .. } | Self::Chart { .. } => Section::Timeline,
            Self::WorkspaceSettings { .. } => Section::Settings,
            Self::Docs { .. } => Section::Docs,
            Self::Account => Section::Account,
            _ => Section::None,
        }
    }

    /// The browser tab's title, before the workspace's name.
    pub fn title(&self) -> String {
        match self {
            Self::Home => "Circular".into(),
            Self::SignIn => "Sign in".into(),
            Self::Setup => "Set up a workspace".into(),
            Self::Account => "Settings".into(),
            Self::Issues { .. } => "Issues".into(),
            Self::MyIssues { .. } => "My issues".into(),
            Self::Board { .. } => "Board".into(),
            Self::Timeline { .. } => "Timeline".into(),
            Self::Chart { .. } => "Chart".into(),
            Self::Issue { issue, .. } => format!("{}#{}", issue.repo, issue.number),
            Self::WorkspaceSettings { tab, .. } => format!("{} settings", tab.label()),
            Self::Docs { at: None, .. } => "Docs".into(),
            Self::Docs { at: Some(at), .. } => match at.path.rsplit('/').next() {
                Some(name) if !name.is_empty() => name.to_owned(),
                _ => at.repo.clone(),
            },
            Self::NotFound(_) => "Not found".into(),
        }
    }

    fn parse(location: &str) -> Self {
        let (path, query) = location.split_once('?').unwrap_or((location, ""));
        let params: Vec<(String, String)> = form_urlencoded::parse(query.as_bytes())
            .into_owned()
            .collect();
        let param = |key: &str| {
            params
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.as_str())
        };
        let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        let not_found = || Self::NotFound(path.to_string());
        match segments.as_slice() {
            [] => return Self::Home,
            ["sign-in"] => return Self::SignIn,
            ["setup"] => return Self::Setup,
            ["settings"] => return Self::Account,
            _ => {}
        }
        let Some(ws) = segments.first().and_then(|s| s.parse::<Slug>().ok()) else {
            return not_found();
        };
        match &segments[1..] {
            ["issues"] => Self::Issues {
                ws,
                view: param("view")
                    .and_then(IssuesView::parse)
                    .unwrap_or_default(),
                q: param("q").unwrap_or_default().to_string(),
            },
            ["my-issues"] => Self::MyIssues {
                ws,
                tab: param("tab").and_then(MyTab::parse).unwrap_or_default(),
            },
            ["board"] => Self::Board {
                ws,
                q: param("q").unwrap_or_default().to_string(),
            },
            ["timeline"] => Self::Timeline {
                ws,
                q: param("q").unwrap_or_default().to_string(),
            },
            ["chart", id] => match ChartId::parse(id) {
                Ok(id) => Self::Chart { ws, id },
                Err(_) => not_found(),
            },
            ["issue", owner, repo, number] => match number.parse() {
                Ok(number) if number > 0 => Self::Issue {
                    ws,
                    issue: IssuePath {
                        owner: (*owner).to_string(),
                        repo: (*repo).to_string(),
                        number,
                    },
                },
                _ => not_found(),
            },
            ["docs"] => Self::Docs { ws, at: None },
            ["docs", owner, repo, rest @ ..] => Self::Docs {
                ws,
                at: Some(DocPath {
                    owner: (*owner).to_string(),
                    repo: (*repo).to_string(),
                    path: rest
                        .iter()
                        .map(|s| form_urlencoded::parse(format!("x={s}").as_bytes()).next().map_or_else(|| (*s).to_owned(), |(_, v)| v.into_owned()))
                        .collect::<Vec<_>>()
                        .join("/"),
                }),
            },
            ["settings"] => Self::WorkspaceSettings {
                ws,
                tab: SettingsTab::General,
            },
            ["settings", tab] => SettingsTab::ALL
                .into_iter()
                .find(|t| !t.segment().is_empty() && t.segment() == *tab)
                .map_or_else(not_found, |tab| Self::WorkspaceSettings { ws, tab }),
            _ => not_found(),
        }
    }
}

impl From<&str> for Route {
    fn from(location: &str) -> Self {
        Self::parse(location)
    }
}

impl fmt::Display for Route {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Home => f.write_str("/"),
            Self::SignIn => f.write_str("/sign-in"),
            Self::Setup => f.write_str("/setup"),
            Self::Account => f.write_str("/settings"),
            Self::Issues { ws, view, q } => {
                write!(f, "/{ws}/issues")?;
                let mut query = form_urlencoded::Serializer::new(String::new());
                if *view != IssuesView::default() {
                    query.append_pair("view", view.as_str());
                }
                if !q.is_empty() {
                    query.append_pair("q", q);
                }
                let query = query.finish();
                if query.is_empty() {
                    Ok(())
                } else {
                    write!(f, "?{query}")
                }
            }
            Self::MyIssues { ws, tab } => match tab {
                MyTab::Assigned => write!(f, "/{ws}/my-issues"),
                tab => write!(f, "/{ws}/my-issues?tab={}", tab.as_str()),
            },
            Self::Board { ws, q } if q.is_empty() => write!(f, "/{ws}/board"),
            Self::Board { ws, q } => {
                let query = form_urlencoded::Serializer::new(String::new()).append_pair("q", q).finish();
                write!(f, "/{ws}/board?{query}")
            }
            Self::Timeline { ws, q } if q.is_empty() => write!(f, "/{ws}/timeline"),
            Self::Timeline { ws, q } => {
                let query = form_urlencoded::Serializer::new(String::new()).append_pair("q", q).finish();
                write!(f, "/{ws}/timeline?{query}")
            }
            Self::Chart { ws, id } => write!(f, "/{ws}/chart/{id}"),
            Self::Issue { ws, issue } => write!(
                f,
                "/{ws}/issue/{}/{}/{}",
                issue.owner, issue.repo, issue.number
            ),
            Self::WorkspaceSettings { ws, tab } => match tab.segment() {
                "" => write!(f, "/{ws}/settings"),
                s => write!(f, "/{ws}/settings/{s}"),
            },
            Self::Docs { ws, at: None } => write!(f, "/{ws}/docs"),
            Self::Docs { ws, at: Some(at) } => {
                write!(f, "/{ws}/docs/{}/{}", at.owner, at.repo)?;
                for part in at.path.split('/').filter(|p| !p.is_empty()) {
                    let enc: String = form_urlencoded::byte_serialize(part.as_bytes()).collect();
                    write!(f, "/{}", enc.replace('+', "%20"))?;
                }
                Ok(())
            }
            Self::NotFound(path) => f.write_str(path),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slug(s: &str) -> Slug {
        s.parse().unwrap()
    }

    #[test]
    fn round_trips() {
        let ws = slug("metor");
        let routes = [
            Route::Home,
            Route::SignIn,
            Route::Setup,
            Route::Account,
            Route::issues(ws.clone()),
            Route::Issues {
                ws: ws.clone(),
                view: IssuesView::Backlog,
                q: "status:todo label:\"good first\" & more".into(),
            },
            Route::MyIssues {
                ws: ws.clone(),
                tab: MyTab::Assigned,
            },
            Route::MyIssues {
                ws: ws.clone(),
                tab: MyTab::Created,
            },
            Route::Board {
                ws: ws.clone(),
                q: String::new(),
            },
            Route::Board {
                ws: ws.clone(),
                q: "assignee:@me & more".into(),
            },
            Route::Timeline {
                ws: ws.clone(),
                q: String::new(),
            },
            Route::Timeline {
                ws: ws.clone(),
                q: "label:ui".into(),
            },
            Route::Chart {
                ws: ws.clone(),
                id: ChartId::parse("chart_01M9NENMH02WFTXTPVX3XY7YXT").unwrap(),
            },
            Route::Issue {
                ws: ws.clone(),
                issue: IssuePath {
                    owner: "metor-io".into(),
                    repo: "ci".into(),
                    number: 123,
                },
            },
            Route::WorkspaceSettings {
                ws: ws.clone(),
                tab: SettingsTab::General,
            },
            Route::WorkspaceSettings {
                ws: ws.clone(),
                tab: SettingsTab::Statuses,
            },
            Route::Docs { ws: ws.clone(), at: None },
            Route::Docs {
                ws: ws.clone(),
                at: Some(DocPath { owner: "metor-io".into(), repo: "ci".into(), path: String::new() }),
            },
            Route::Docs {
                ws,
                at: Some(DocPath { owner: "metor-io".into(), repo: "ci".into(), path: "docs/design notes/sync.md".into() }),
            },
        ];
        for route in routes {
            let path = route.to_string();
            assert_eq!(Route::from(path.as_str()), route, "{path}");
        }
    }

    #[test]
    fn parses_paths() {
        assert_eq!(Route::from("/metor/issues").to_string(), "/metor/issues");
        assert_eq!(
            Route::from("/metor/issues?view=all&q=a+b").to_string(),
            "/metor/issues?view=all&q=a+b"
        );
        // Unknown views fall back; trailing slashes don't matter.
        assert_eq!(Route::from("/metor/issues/?view=nope").to_string(), "/metor/issues");
        assert_eq!(Route::from("/metor/settings/members").to_string(), "/metor/settings/members");
        for missing in [
            "/metor",
            "/metor/issue/metor-io/ci/0",
            "/metor/issue/metor-io/ci/x",
            "/metor/issue/ci/1",
            "/metor/settings/general",
            "/api/issues",
            "/Bad Slug/issues",
        ] {
            assert!(matches!(Route::from(missing), Route::NotFound(_)), "{missing}");
        }
    }

    #[test]
    fn moves_to_another_slug() {
        let route = Route::from("/old/issue/o/r/7").in_workspace(slug("new"));
        assert_eq!(route.to_string(), "/new/issue/o/r/7");
        assert_eq!(route.workspace(), Some(&slug("new")));
        assert_eq!(Route::Account.in_workspace(slug("new")), Route::Account);
    }
}
