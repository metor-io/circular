//! The ⌘K palette's commands (plan 07 §7, D104).
//!
//! The palette is metor-gpui's [`Inspector`](metor_gpui::Inspector), metor-panel's command
//! palette. Each command is a [`CommandRow`] under a section header. Typing filters them all,
//! the replica's issue titles included; text that names an issue as `repo#123` shows a jump to
//! it in their place.

use std::sync::Arc;

use circular_client::Replica;
use circular_types::{DocumentId, IssueId, Slug};
use gpui::{AnyElement, App, Entity, Window};
use metor_gpui::inspector::rows::{CommandRow, HeaderRow, InspectorRow, RowAction};

use crate::review::{self, GithubLink};
use crate::route::{IssuesView, MyTab, PullView, PullsTab, Route, SettingsTab};
use crate::session::Session;
use crate::views::fields::Field;
use crate::views::list::issue_path;
use crate::workspace::WorkspaceState;

/// What the search field shows before anything is typed.
const PLACEHOLDER: &str = "Type a command or search issues…";

/// What a palette item does.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    /// Opens the picker for a property of the selection or the open issue.
    Edit(Field),
    EditDescription,
    /// Adds the selection or the open issue to a chart.
    AddToChart,
    Create,
    Shortcuts,
    Go(Route),
    Issue(IssueId),
    /// Opens a pinned document, scrolled to a section's offset when one is given.
    Document(DocumentId, Option<usize>),
    NewDocument,
    /// Renames or moves the open document.
    MoveDocument,
    DeleteDocument,
    /// Opens a URL in a new tab: a pasted link to something the replica doesn't hold.
    OpenUrl(String),
}

/// Runs a picked command. The palette has closed by the time it runs.
pub type Run = Arc<dyn Fn(Command, &mut Window, &mut App)>;

/// What the palette knows about where it was opened.
pub struct Context<'a> {
    pub slug: Option<&'a Slug>,
    pub workspace: Option<&'a Entity<WorkspaceState>>,
    pub session: &'a Session,
    /// Whether there is a selection or an open issue for the property commands.
    pub has_target: bool,
    /// Whether an issue view is open, for "Edit the description".
    pub has_issue: bool,
    /// Whether the Docs section shows, and with a file open, for the document commands.
    pub docs: Option<bool>,
}

/// The palette's rows: actions on the selection, navigation, workspaces, create, then the
/// replica's issues, each group under its header.
pub fn rows(c: &Context, run: &Run, cx: &App) -> Vec<Box<dyn InspectorRow>> {
    let mut sections: Vec<(&str, Vec<CommandRow>)> = Vec::new();
    let mut add = |section: &'static str, row: CommandRow| match sections.last_mut() {
        Some((name, rows)) if *name == section => rows.push(row),
        _ => sections.push((section, vec![row])),
    };
    let item = |cmd: Command, label: String| command(label, cmd, run);
    if c.has_target {
        for f in Field::ALL {
            add("Selection", item(Command::Edit(f), format!("Change {}…", f.label().to_lowercase())));
        }
    }
    if c.has_target {
        add("Selection", item(Command::AddToChart, "Add to chart…".into()));
    }
    if c.has_issue {
        add("Selection", item(Command::EditDescription, "Edit the description".into()));
    }
    if c.docs == Some(true) {
        add("Document", item(Command::MoveDocument, "Rename or move the document…".into()));
        add("Document", item(Command::DeleteDocument, "Delete the document…".into()));
    }
    let docs_on = c.workspace.is_some_and(|w| w.read(cx).docs().is_some());
    if let Some(slug) = c.slug {
        add("Create", item(Command::Create, "Create an issue".into()));
        if docs_on {
            add("Create", item(Command::NewDocument, "New document…".into()));
        }
        for view in IssuesView::ALL {
            let route = Route::Issues {
                ws: slug.clone(),
                view,
                q: String::new(),
            };
            add("Navigate", item(Command::Go(route), format!("Go to issues: {}", view.label())));
        }
        let mine = Route::MyIssues {
            ws: slug.clone(),
            tab: MyTab::Assigned,
        };
        add("Navigate", item(Command::Go(mine), "Go to my issues".into()));
        if c.workspace.is_some_and(|w| w.read(cx).reviews().is_some()) {
            let pulls = Route::Pulls { ws: slug.clone(), tab: PullsTab::Open, q: String::new() };
            add("Navigate", item(Command::Go(pulls), "Go to pull requests".into()));
        }
        if docs_on {
            add("Navigate", item(Command::Go(Route::Docs { ws: slug.clone(), at: None }), "Go to docs".into()));
        }
        let settings = Route::WorkspaceSettings {
            ws: slug.clone(),
            tab: SettingsTab::General,
        };
        add("Navigate", item(Command::Go(settings), "Go to workspace settings".into()));
    }
    add("Navigate", item(Command::Go(Route::Account), "Go to account settings".into()));
    add("Help", item(Command::Shortcuts, "Keyboard shortcuts".into()));
    if let Some(me) = &c.session.me {
        for w in &me.workspaces {
            if Some(&w.slug) != c.slug {
                add("Workspaces", item(Command::Go(Route::issues(w.slug.clone())), format!("Switch to {}", w.name)));
            }
        }
    }
    if let Some(workspace) = c.workspace {
        let replica = &workspace.read(cx).replica;
        let mut issues: Vec<(String, IssueId, String)> = replica
            .issues
            .values()
            .filter_map(|i| {
                let path = issue_path(replica, &i.id)?;
                Some((format!("{}#{}", path.repo, path.number), i.id.clone(), i.spec.title.clone()))
            })
            .collect();
        issues.sort();
        for (key, id, title) in issues {
            add("Issues", item(Command::Issue(id), title).with_tag(key));
        }
        // Pull requests by title, as issues are (plan 17 §2.3): those the replica holds, open
        // ones and those closed within the window.
        if let Some(slug) = c.slug {
            let mut pulls: Vec<(String, Route, String)> = replica
                .pulls
                .values()
                .filter_map(|p| {
                    let route = review::pull_route(slug, replica, &p.id, PullView::Overview)?;
                    let repo = replica.repos.get(&p.spec.repo)?;
                    Some((format!("{}#{}", repo.spec.name, p.spec.number), route, p.spec.title.clone()))
                })
                .collect();
            pulls.sort_by(|a, b| a.0.cmp(&b.0));
            for (key, route, title) in pulls {
                add("Pull requests", item(Command::Go(route), title).with_tag(key));
            }
        }
        // Pinned documents by title, as issues are (plan 14 §7.4).
        let mut documents: Vec<(String, DocumentId, String)> =
            replica.documents.values().map(|d| (d.spec.path.clone(), d.id.clone(), d.spec.title.clone())).collect();
        documents.sort();
        for (path, id, title) in documents {
            add("Documents", item(Command::Document(id, None), title).with_tag(path));
        }
    }
    let workspace = c.workspace.cloned();
    sections
        .into_iter()
        .flat_map(|(name, rows)| {
            let header = Section {
                header: HeaderRow::new(name),
                jump: workspace.clone().zip(c.slug.cloned()).map(|(w, s)| (w, s, run.clone())),
            };
            std::iter::once(Box::new(header) as Box<dyn InspectorRow>)
                .chain(rows.into_iter().map(|r| Box::new(r) as Box<dyn InspectorRow>))
        })
        .collect()
}

/// A row that closes the palette and then runs `cmd`. The run waits a frame, so the palette's
/// dismissal hands focus back to the root before the command takes it.
#[expect(clippy::arc_with_non_send_sync, reason = "CommandRow takes an Arc, on gpui's one thread")]
fn command(label: String, cmd: Command, run: &Run) -> CommandRow {
    let run = run.clone();
    CommandRow::new(
        label,
        Arc::new(move |window: &mut Window, cx: &mut App| {
            let (cmd, run) = (cmd.clone(), run.clone());
            window.defer(cx, move |window, cx| run(cmd, window, cx));
        }),
    )
}

/// A section header that also sets the search's placeholder and, given the workspace, offers
/// the jump to an issue the query names.
struct Section {
    header: HeaderRow,
    jump: Option<(Entity<WorkspaceState>, Slug, Run)>,
}

impl InspectorRow for Section {
    fn label(&self) -> &str {
        self.header.label()
    }

    fn is_header(&self) -> bool {
        true
    }

    fn query_placeholder(&self) -> Option<&str> {
        Some(PLACEHOLDER)
    }

    fn render_row(&self, row_ix: usize, selected: bool, window: &mut Window, cx: &mut App) -> AnyElement {
        self.header.render_row(row_ix, selected, window, cx)
    }

    fn activate(&mut self, _window: &mut Window, _cx: &mut App) -> RowAction {
        RowAction::Handled
    }

    fn query_rows(&self, query: &str, _cursor: usize, cx: &mut App) -> Option<Vec<Box<dyn InspectorRow>>> {
        let (workspace, slug, run) = self.jump.as_ref()?;
        let github = crate::session::Session::github_url(cx).to_owned();
        let replica = &workspace.read(cx).replica;
        let row = if let Some(link) = GithubLink::parse(query, &github) {
            // A pasted link opens in Circular when the replica holds it (plan 17 §2.3).
            let key = format!("{}/{}#{}", link.path.owner, link.path.repo, link.path.number);
            match link.route(slug, replica) {
                Some(route) => command(format!("Open {key}"), Command::Go(route), run),
                None => command(format!("Open {key} on GitHub"), Command::OpenUrl(link.url(&github)), run),
            }
        } else if let Some((id, title)) = jump(query, replica) {
            command(format!("{} {title}", query.trim()), Command::Issue(id), run)
        } else {
            let (route, title) = jump_pull(query, slug, replica)?;
            command(format!("{} {title}", query.trim()), Command::Go(route), run)
        };
        Some(vec![Box::new(HeaderRow::new("Jump")), Box::new(row)])
    }
}

/// The issue `query` names as `repo#123` or `owner/repo#123`, if the replica holds it, with its
/// title.
pub fn jump(query: &str, replica: &Replica) -> Option<(IssueId, String)> {
    let (repo, number) = query.trim().split_once('#')?;
    let number: u64 = number.parse().ok()?;
    let (owner, repo) = match repo.split_once('/') {
        Some((o, r)) => (Some(o), r),
        None => (None, repo),
    };
    let issue = replica.issues.values().find(|i| {
        i.spec.number == number
            && replica.repos.get(&i.spec.repo).is_some_and(|r| {
                r.spec.name.eq_ignore_ascii_case(repo)
                    && owner.is_none_or(|o| r.spec.owner.eq_ignore_ascii_case(o))
            })
    })?;
    Some((issue.id.clone(), issue.spec.title.clone()))
}

/// The pull request `query` names as `repo#123` or `owner/repo#123`, if the replica holds it,
/// as its page's route and its title.
pub fn jump_pull(query: &str, slug: &Slug, replica: &Replica) -> Option<(Route, String)> {
    let (repo, number) = query.trim().split_once('#')?;
    let number: u64 = number.parse().ok()?;
    let (owner, repo) = match repo.split_once('/') {
        Some((o, r)) => (Some(o), r),
        None => (None, repo),
    };
    let pull = replica.pulls.values().find(|p| {
        p.spec.number == number
            && replica.repos.get(&p.spec.repo).is_some_and(|r| {
                r.spec.name.eq_ignore_ascii_case(repo) && owner.is_none_or(|o| r.spec.owner.eq_ignore_ascii_case(o))
            })
    })?;
    let route = review::pull_route(slug, replica, &pull.id, PullView::Overview)?;
    Some((route, pull.spec.title.clone()))
}
