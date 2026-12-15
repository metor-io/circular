//! The ⌘K palette's commands (plan 07 §7, D104), and its search (D185).
//!
//! The palette is metor-gpui's [`Inspector`](metor_gpui::Inspector), metor-panel's command
//! palette. Each command is a [`CommandRow`] under a section header. Typed words search issues,
//! pull requests and documents together with the bars' [`Search`]: the replica's matches at
//! once, the server's as they arrive. Text that names an issue as `repo#123` shows a jump to it
//! first.

use std::rc::Rc;
use std::sync::Arc;

use circular_client::Replica;
use circular_types::{DocumentId, IssueId, Slug};
use gpui::{AnyElement, App, Entity, Window};
use metor_gpui::fuzzy::FuzzyMatch;
use metor_gpui::inspector::rows::{CommandRow, HeaderRow, InspectorRow, RowAction};

use crate::review::{self, GithubLink};
use crate::route::{IssuesView, MyTab, PullView, PullsTab, Route, SettingsTab};
use crate::search::{Hit, Search};
use crate::session::Session;
use crate::views::fields::Field;
use crate::views::list::issue_path;
use crate::workspace::WorkspaceState;

/// What the search field shows before anything is typed.
const PLACEHOLDER: &str = "Type a command, or search issues, pull requests and docs…";

/// The most hits of each kind the palette lists.
const HITS: usize = 50;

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
    /// The search typed words go to, when a workspace is open.
    pub search: Option<&'a Entity<Search>>,
    pub session: &'a Session,
    /// Whether there is a selection or an open issue for the property commands.
    pub has_target: bool,
    /// Whether an issue view is open, for "Edit the description".
    pub has_issue: bool,
    /// Whether the Docs section shows, and with a file open, for the document commands.
    pub docs: Option<bool>,
}

/// One command as the palette lists it: its section, label and what it does.
type Entry = (&'static str, String, Command);

/// The palette's commands: actions on the selection, navigation, workspaces and create.
fn commands(c: &Context, cx: &App) -> Vec<Entry> {
    let mut out: Vec<Entry> = Vec::new();
    let mut add = |section: &'static str, cmd: Command, label: String| out.push((section, label, cmd));
    if c.has_target {
        for f in Field::ALL {
            add("Selection", Command::Edit(f), format!("Change {}…", f.label().to_lowercase()));
        }
        add("Selection", Command::AddToChart, "Add to chart…".into());
    }
    if c.has_issue {
        add("Selection", Command::EditDescription, "Edit the description".into());
    }
    if c.docs == Some(true) {
        add("Document", Command::MoveDocument, "Rename or move the document…".into());
        add("Document", Command::DeleteDocument, "Delete the document…".into());
    }
    let docs_on = c.workspace.is_some_and(|w| w.read(cx).docs().is_some());
    if let Some(slug) = c.slug {
        add("Create", Command::Create, "Create an issue".into());
        if docs_on {
            add("Create", Command::NewDocument, "New document…".into());
        }
        for view in IssuesView::ALL {
            let route = Route::Issues {
                ws: slug.clone(),
                view,
                q: String::new(),
            };
            add("Navigate", Command::Go(route), format!("Go to issues: {}", view.label()));
        }
        let mine = Route::MyIssues {
            ws: slug.clone(),
            tab: MyTab::Assigned,
        };
        add("Navigate", Command::Go(mine), "Go to my issues".into());
        if c.workspace.is_some_and(|w| w.read(cx).reviews().is_some()) {
            let pulls = Route::Pulls { ws: slug.clone(), tab: PullsTab::default(), q: String::new() };
            add("Navigate", Command::Go(pulls), "Go to pull requests".into());
        }
        if docs_on {
            add("Navigate", Command::Go(Route::docs(slug.clone())), "Go to docs".into());
        }
        let settings = Route::WorkspaceSettings {
            ws: slug.clone(),
            tab: SettingsTab::General,
        };
        add("Navigate", Command::Go(settings), "Go to workspace settings".into());
    }
    add("Navigate", Command::Go(Route::Account), "Go to account settings".into());
    add("Help", Command::Shortcuts, "Keyboard shortcuts".into());
    if let Some(me) = &c.session.me {
        for w in &me.workspaces {
            if Some(&w.slug) != c.slug {
                add("Workspaces", Command::Go(Route::issues(w.slug.clone())), format!("Switch to {}", w.name));
            }
        }
    }
    out
}

/// The palette's rows before anything is typed: its commands, each group under its header.
/// The first header searches what is typed.
pub fn rows(c: &Context, run: &Run, cx: &App) -> Vec<Box<dyn InspectorRow>> {
    let entries = Rc::new(commands(c, cx));
    let mut out: Vec<Box<dyn InspectorRow>> = Vec::new();
    let mut section: Option<&str> = None;
    for (name, label, cmd) in entries.iter() {
        if section != Some(*name) {
            section = Some(*name);
            let header: Box<dyn InspectorRow> = if out.is_empty() {
                Box::new(Section {
                    header: HeaderRow::new(*name),
                    jump: c.workspace.cloned().zip(c.slug.cloned()),
                    search: c.search.cloned(),
                    commands: entries.clone(),
                    run: run.clone(),
                })
            } else {
                Box::new(HeaderRow::new(*name))
            };
            out.push(header);
        }
        out.push(Box::new(command(label.clone(), cmd.clone(), run)));
    }
    out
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

/// The first section's header, which also sets the search's placeholder and answers what is
/// typed: a jump to the issue or pull request it names, the commands it matches, and the
/// search's issues, pull requests and documents.
struct Section {
    header: HeaderRow,
    jump: Option<(Entity<WorkspaceState>, Slug)>,
    search: Option<Entity<Search>>,
    commands: Rc<Vec<Entry>>,
    run: Run,
}

impl Section {
    /// The jump to what `query` names: a pasted GitHub link, or `repo#123`.
    fn jump_row(&self, query: &str, cx: &App) -> Option<CommandRow> {
        let (workspace, slug) = self.jump.as_ref()?;
        let run = &self.run;
        let github = crate::session::Session::github_url(cx).to_owned();
        let replica = &workspace.read(cx).replica;
        if let Some(link) = GithubLink::parse(query, &github) {
            // A pasted link opens in Circular when the replica holds it (plan 17 §2.3).
            let key = format!("{}/{}#{}", link.path.owner, link.path.repo, link.path.number);
            return Some(match link.route(slug, replica) {
                Some(route) => command(format!("Open {key}"), Command::Go(route), run),
                None => command(format!("Open {key} on GitHub"), Command::OpenUrl(link.url(&github)), run),
            });
        }
        if let Some((id, title)) = jump(query, replica) {
            return Some(command(format!("{} {title}", query.trim()), Command::Issue(id), run));
        }
        let (route, title) = jump_pull(query, slug, replica)?;
        Some(command(format!("{} {title}", query.trim()), Command::Go(route), run))
    }

    /// The search's hits as rows, a section per kind, each in the search's order.
    fn hit_rows(&self, cx: &App) -> Vec<Box<dyn InspectorRow>> {
        let (Some(search), Some((workspace, slug))) = (&self.search, &self.jump) else {
            return Vec::new();
        };
        let search = search.read(cx);
        let replica = &workspace.read(cx).replica;
        let run = &self.run;
        let mut issues = Vec::new();
        let mut pulls = Vec::new();
        let mut documents = Vec::new();
        for hit in search.hits() {
            match &hit {
                Hit::Issue(id) if issues.len() < HITS => {
                    let Some(path) = issue_path(replica, id) else { continue };
                    let Some(issue) = replica.issues.get(id) else { continue };
                    let key = format!("{}#{}", path.repo, path.number);
                    issues.push(command(issue.spec.title.clone(), Command::Issue(id.clone()), run).with_tag(key));
                }
                Hit::Pull(id) if pulls.len() < HITS => {
                    let Some(pull) = replica.pulls.get(id) else { continue };
                    let Some(route) = review::pull_route(slug, replica, id, PullView::Overview) else { continue };
                    let key = review::pull_key(replica, &pull.spec);
                    pulls.push(command(pull.spec.title.clone(), Command::Go(route), run).with_tag(key));
                }
                Hit::Doc(id) if documents.len() < HITS => {
                    let Some(doc) = replica.documents.get(id) else { continue };
                    let section = search.sections.get(id).copied();
                    let cmd = Command::Document(id.clone(), section);
                    documents.push(command(doc.spec.title.clone(), cmd, run).with_tag(doc.spec.path.clone()));
                }
                _ => {}
            }
        }
        let mut out: Vec<Box<dyn InspectorRow>> = Vec::new();
        for (name, rows) in [("Issues", issues), ("Pull requests", pulls), ("Documents", documents)] {
            if rows.is_empty() {
                continue;
            }
            out.push(Box::new(HeaderRow::new(name)));
            out.extend(rows.into_iter().map(|r| Box::new(r) as Box<dyn InspectorRow>));
        }
        out
    }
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

    fn query_revision(&self, cx: &App) -> u64 {
        self.search.as_ref().map_or(0, |s| s.read(cx).revision)
    }

    fn query_rows(&self, query: &str, _cursor: usize, cx: &mut App) -> Option<Vec<Box<dyn InspectorRow>>> {
        if let Some(search) = &self.search {
            search.update(cx, |s, cx| s.set_text(query, cx));
        }
        if query.trim().is_empty() {
            return None;
        }
        let mut out: Vec<Box<dyn InspectorRow>> = Vec::new();
        if let Some(row) = self.jump_row(query, cx) {
            out.push(Box::new(HeaderRow::new("Jump")));
            out.push(Box::new(row));
        }
        // Commands that hold the words go before the hits; looser matches after them.
        let lower = query.trim().to_lowercase();
        let mut matched: Vec<(bool, i32, &Entry)> = self
            .commands
            .iter()
            .filter_map(|e| FuzzyMatch::new(query, &e.1).map(|m| (e.1.to_lowercase().contains(&lower), m.score, e)))
            .collect();
        matched.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
        let rows = |close: bool| {
            matched
                .iter()
                .filter(move |(c, _, _)| *c == close)
                .map(|(_, _, (_, label, cmd))| Box::new(command(label.clone(), cmd.clone(), &self.run)) as Box<dyn InspectorRow>)
                .collect::<Vec<_>>()
        };
        let close = rows(true);
        if !close.is_empty() {
            out.push(Box::new(HeaderRow::new("Commands")));
            out.extend(close);
        }
        out.extend(self.hit_rows(cx));
        let loose = rows(false);
        if !loose.is_empty() {
            out.push(Box::new(HeaderRow::new("More commands")));
            out.extend(loose);
        }
        Some(out)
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
