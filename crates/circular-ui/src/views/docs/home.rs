//! The Docs home (D187, D188): the search bar, then the Pinned tab's documents by pinned
//! folder, or the Browse tab's column browser; the search's results in their place while the
//! bar has words.
//!
//! The browser is Finder's columns: the docs repos, then each folder down to the selection,
//! each its own column, scrolling sideways when the tree is deep. The arrows move through it,
//! and choosing a file opens it.

use circular_types::api::EntryKind;
use circular_types::RepoId;
use gpui::{AnyElement, App, Context, Focusable, KeyDownEvent, MouseButton, MouseDownEvent, SharedString, Window, div, prelude::*, px};
use metor_gpui::{CONTROL_RADIUS, Icon, StateTone, Theme, theme};

use super::{DocsView, Listing, Pending, draft_of, parent, pr_pill, stem, tree_url};
use crate::app::{History, navigate, navigate_with};
use crate::keys::{self, Action};
use crate::platform;
use crate::route::{DocPath, Route};
use crate::search::Hit;
use crate::views::common::{SMALL, TEXT, draft_mark, page_bar, selector};

/// The home's tabs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Pinned,
    Browse,
}

/// What a home row is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowKind {
    /// On the default branch, mirrored.
    Published,
    /// Only open pull requests have it (D180): it opens on the first.
    Proposed,
    /// Being created, shown at once (D103).
    Creating,
}

/// One document as the home lists it: by its title, with where it is.
#[derive(Clone, Debug, PartialEq)]
pub struct HomeRow {
    pub repo: RepoId,
    pub path: String,
    pub title: String,
    /// Where it is, shown muted: its path below the pinned folder, or in the repo.
    pub place: String,
    /// The open pull requests that have it, by number.
    pub pulls: Vec<u64>,
    pub kind: RowKind,
    /// What the server's search matched in it.
    pub snippet: Option<String>,
}

/// A pinned folder's documents.
#[derive(Clone, Debug, PartialEq)]
pub struct HomeSection {
    pub label: String,
    pub rows: Vec<HomeRow>,
}

/// The deepest of `folders` that holds `path`: where a document lists when pinned folders
/// nest.
pub fn pinned_folder<'a>(folders: &'a [String], path: &str) -> Option<&'a str> {
    folders
        .iter()
        .map(|f| f.trim_matches('/'))
        .filter(|f| f.is_empty() || path.strip_prefix(*f).is_some_and(|r| r.starts_with('/')))
        .max_by_key(|f| f.len())
}

/// `path` below `folder`.
pub fn within<'a>(folder: &str, path: &'a str) -> &'a str {
    let folder = folder.trim_matches('/');
    if folder.is_empty() {
        return path;
    }
    path.strip_prefix(folder).and_then(|r| r.strip_prefix('/')).unwrap_or(path)
}

/// The folders from the repo's root down to `path`'s, the root as the empty path, and `path`
/// itself when it is a folder.
pub fn chain(path: &str, is_folder: bool) -> Vec<String> {
    let mut out = vec![String::new()];
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    let keep = if is_folder { parts.len() } else { parts.len().saturating_sub(1) };
    let mut walked = String::new();
    for part in &parts[..keep] {
        walked = super::join(&walked, part);
        out.push(walked.clone());
    }
    out
}

/// One entry of a browser column.
struct Cell {
    /// What a click or Enter opens: the repo itself as the empty path.
    path: String,
    name: String,
    kind: EntryKind,
    /// On the way to the selection, or the selection itself.
    chosen: bool,
    pinned: bool,
}

/// A browser column: the repos, or a folder's entries as read.
enum Column {
    Repos(Vec<(RepoId, Cell)>),
    Folder { repo: RepoId, cells: Option<Result<Vec<Cell>, String>> },
}

impl DocsView {
    /// Follows the route: the home, the browser at a folder or a file, and the bar's text.
    pub fn set_route(&mut self, at: Option<DocPath>, q: &str, cx: &mut Context<Self>) {
        if self.bar.read(cx).text() != q {
            self.bar.update(cx, |bar, cx| bar.set_text(q, cx));
        }
        self.set_at(at, cx);
    }

    /// The home's search bar.
    pub fn bar(&self) -> &gpui::Entity<crate::views::query::QueryBar> {
        &self.bar
    }

    /// The tab the home shows.
    pub fn tab(&self) -> Tab {
        if self.at.is_some() { Tab::Browse } else { Tab::Pinned }
    }

    /// Puts the typed text in the route, keeping where the home is.
    pub(super) fn follow_text(&mut self, cx: &mut Context<Self>) {
        if self.page.is_some() {
            return;
        }
        let q = self.bar.read(cx).text().to_owned();
        navigate_with(Route::Docs { ws: self.slug.clone(), at: self.at.clone(), q }, History::Replace, cx);
    }

    /// Reads every folder from `repo`'s root down to `folder`, for the browser's columns.
    pub(super) fn open_folders(&mut self, repo: &RepoId, folder: &str, cx: &mut Context<Self>) {
        for f in chain(folder, true) {
            self.load(repo, &f, cx);
        }
    }

    /// Whether the home's bar has words, so the search's results show in place of the tab.
    fn searching(&self, cx: &App) -> bool {
        self.bar.read(cx).doc_hits.is_some()
    }

    /// The Pinned tab's sections: each pinned folder's documents by title, filtered by the bar.
    pub fn sections(&self, cx: &App) -> Vec<HomeSection> {
        let w = self.workspace.read(cx);
        let Some(docs) = w.docs() else {
            return Vec::new();
        };
        let replica = &w.replica;
        let filter = self.bar.read(cx).query.clone();
        let proposed = replica.pull_documents(docs);
        let mut repos: Vec<(&RepoId, &Vec<String>, String)> = docs
            .repos
            .iter()
            .filter_map(|(id, folders)| replica.repos.get(id).map(|r| (id, folders, format!("{}/{}", r.spec.owner, r.spec.name))))
            .collect();
        repos.sort_by(|a, b| a.2.cmp(&b.2));
        let several = repos.len() > 1;
        let mut out = Vec::new();
        for (repo, folders, name) in repos {
            if filter.as_ref().is_some_and(|f| !f.matches_document(repo)) {
                continue;
            }
            let mut folders = folders.clone();
            folders.sort();
            for folder in &folders {
                let here = |path: &str| pinned_folder(&folders, path) == Some(folder.trim_matches('/'));
                let mut rows: Vec<HomeRow> = replica
                    .documents
                    .values()
                    .filter(|d| &d.spec.repo == repo && here(&d.spec.path))
                    .map(|d| HomeRow {
                        repo: repo.clone(),
                        path: d.spec.path.clone(),
                        title: d.spec.title.clone(),
                        place: within(folder, &d.spec.path).to_owned(),
                        pulls: replica.doc_pulls(repo, &d.spec.path).iter().map(|p| p.spec.number).collect(),
                        kind: RowKind::Published,
                        snippet: None,
                    })
                    .collect();
                rows.extend(proposed.iter().filter(|d| &d.repo == repo && here(&d.path)).map(|d| HomeRow {
                    repo: repo.clone(),
                    path: d.path.clone(),
                    title: stem(&d.path).to_owned(),
                    place: within(folder, &d.path).to_owned(),
                    pulls: d.pulls.clone(),
                    kind: RowKind::Proposed,
                    snippet: None,
                }));
                rows.extend(self.pending.iter().filter_map(|p| match p {
                    Pending::Create { repo: r, folder: f, title } if r == repo && here(&super::join(f, "x.md")) => Some(HomeRow {
                        repo: repo.clone(),
                        path: String::new(),
                        title: title.clone(),
                        place: within(folder, f).to_owned(),
                        pulls: Vec::new(),
                        kind: RowKind::Creating,
                        snippet: None,
                    }),
                    _ => None,
                }));
                if rows.is_empty() {
                    continue;
                }
                rows.sort_by(|a, b| (a.title.to_lowercase(), &a.path).cmp(&(b.title.to_lowercase(), &b.path)));
                let folder = folder.trim_matches('/');
                let label = match (folder, several) {
                    ("", _) => name.clone(),
                    (f, true) => format!("{name} › {f}/"),
                    (f, false) => format!("{f}/"),
                };
                out.push(HomeSection { label, rows });
            }
        }
        out
    }

    /// The search's documents, local matches first, filtered by the bar.
    pub fn results(&self, cx: &App) -> Vec<HomeRow> {
        let bar = self.bar.read(cx);
        let Some(hits) = &bar.doc_hits else {
            return Vec::new();
        };
        let search = bar.search().read(cx);
        let replica = &self.workspace.read(cx).replica;
        hits.iter()
            .filter_map(|id| replica.documents.get(id))
            .filter(|d| bar.query.as_ref().is_none_or(|f| f.matches_document(&d.spec.repo)))
            .map(|d| HomeRow {
                repo: d.spec.repo.clone(),
                path: d.spec.path.clone(),
                title: d.spec.title.clone(),
                place: d.spec.path.clone(),
                pulls: replica.doc_pulls(&d.spec.repo, &d.spec.path).iter().map(|p| p.spec.number).collect(),
                kind: RowKind::Published,
                snippet: search.snippets.get(&Hit::Doc(d.id.clone())).cloned(),
            })
            .collect()
    }

    /// The rows the keys move through: the results while searching, else the pinned ones.
    fn home_items(&self, cx: &App) -> Vec<HomeRow> {
        if self.searching(cx) {
            return self.results(cx);
        }
        self.sections(cx).into_iter().flat_map(|s| s.rows).filter(|r| r.kind != RowKind::Creating).collect()
    }

    /// The home's rows as listed, by title and where each is: the results while searching,
    /// else the pinned ones.
    pub fn home_rows(&self, cx: &App) -> Vec<(String, String)> {
        self.home_items(cx).into_iter().map(|r| (r.title, r.place)).collect()
    }

    /// The route a home row opens.
    fn row_route(&self, row: &HomeRow, cx: &App) -> Option<Route> {
        let pr = (row.kind == RowKind::Proposed).then(|| row.pulls.first().copied()).flatten();
        self.route_to(&row.repo, &row.path, pr, cx)
    }

    /// Goes to the home's tab, keeping the bar's text.
    fn go_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        let q = self.bar.read(cx).text().to_owned();
        let at = match tab {
            Tab::Pinned => None,
            Tab::Browse => self.last_browse.clone().or_else(|| {
                let w = self.workspace.read(cx);
                let docs = w.docs()?;
                let mut repos: Vec<DocPath> = docs
                    .repos
                    .keys()
                    .filter_map(|id| w.replica.repos.get(id))
                    .map(|r| DocPath { owner: r.spec.owner.clone(), repo: r.spec.name.clone(), path: String::new(), pr: None })
                    .collect();
                repos.sort_by(|a, b| (&a.owner, &a.repo).cmp(&(&b.owner, &b.repo)));
                repos.into_iter().next()
            }),
        };
        navigate_with(Route::Docs { ws: self.slug.clone(), at, q }, History::Replace, cx);
    }

    /// Handles a key on the home. Returns whether it was the home's.
    pub(super) fn home_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(action) = keys::action(keys::Scope::Docs, &event.keystroke) else {
            return false;
        };
        let browsing = self.tab() == Tab::Browse && !self.searching(cx);
        match action {
            Action::FocusQuery => self.bar.focus_handle(cx).focus(window, cx),
            Action::Tab(0) => self.go_tab(Tab::Pinned, cx),
            Action::Tab(1) => self.go_tab(Tab::Browse, cx),
            Action::Next | Action::Previous if browsing => self.browse_step(if action == Action::Next { 1 } else { -1 }, cx),
            Action::Left if browsing => self.browse_out(cx),
            Action::Right if browsing => self.browse_in(cx),
            Action::Open if browsing => self.browse_open(cx),
            Action::Next | Action::Previous => {
                let count = self.home_items(cx).len();
                if count == 0 {
                    return false;
                }
                self.cursor = Some(match (self.cursor, action) {
                    (None, _) => 0,
                    (Some(c), Action::Next) => (c + 1).min(count - 1),
                    (Some(c), _) => c.saturating_sub(1),
                });
                cx.notify();
            }
            Action::Open => {
                let row = self.cursor.and_then(|c| self.home_items(cx).into_iter().nth(c));
                let Some(route) = row.and_then(|r| self.row_route(&r, cx)) else {
                    return false;
                };
                navigate(route, cx);
            }
            _ => return false,
        }
        true
    }

    // The browser.

    /// What `path` in `repo` is, as its folder's listing says; the repo itself is a folder.
    fn kind_of(&self, repo: &RepoId, path: &str) -> Option<EntryKind> {
        if path.is_empty() {
            return Some(EntryKind::Folder);
        }
        match self.listings.get(&(repo.clone(), parent(path).to_owned()))? {
            Listing::Read(entries) => entries.iter().find(|e| e.path == path).map(|e| e.kind),
            _ => None,
        }
    }

    /// The docs repos, by owner and name.
    fn browse_repos(&self, cx: &App) -> Vec<(RepoId, String)> {
        let w = self.workspace.read(cx);
        let Some(docs) = w.docs() else {
            return Vec::new();
        };
        let mut repos: Vec<(RepoId, String)> = docs
            .repos
            .keys()
            .filter_map(|id| w.replica.repos.get(id).map(|r| (id.clone(), format!("{}/{}", r.spec.owner, r.spec.name))))
            .collect();
        repos.sort_by(|a, b| a.1.cmp(&b.1));
        repos
    }

    /// The paths the selection's column lists, in order: the repos as their roots, or the
    /// entries of the selection's folder.
    fn siblings(&self, cx: &App) -> Option<(RepoId, Vec<(RepoId, String)>)> {
        let (repo, path) = self.selected.clone()?;
        if path.is_empty() {
            return Some((repo, self.browse_repos(cx).into_iter().map(|(id, _)| (id, String::new())).collect()));
        }
        let Listing::Read(entries) = self.listings.get(&(repo.clone(), parent(&path).to_owned()))? else {
            return None;
        };
        Some((repo.clone(), entries.iter().map(|e| (repo.clone(), e.path.clone())).collect()))
    }

    /// Selects `path` in `repo`: a folder goes in the route, so the browser opens there; a
    /// file is only selected.
    fn browse_select(&mut self, repo: RepoId, path: String, cx: &mut Context<Self>) {
        let folder = self.kind_of(&repo, &path) == Some(EntryKind::Folder);
        self.selected = Some((repo.clone(), path.clone()));
        if folder {
            self.load(&repo, &path, cx);
            if let Some(Route::Docs { ws, at, .. }) = self.route_to(&repo, &path, None, cx) {
                let q = self.bar.read(cx).text().to_owned();
                navigate_with(Route::Docs { ws, at, q }, History::Replace, cx);
            }
        }
        let columns = chain(&path, folder).len() + 1;
        self.columns.scroll_to_item(columns - 1);
        cx.notify();
    }

    /// Moves the selection `delta` places in its column.
    fn browse_step(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some((_, list)) = self.siblings(cx) else {
            return;
        };
        if list.is_empty() {
            return;
        }
        let at = self.selected.as_ref().and_then(|s| list.iter().position(|e| e == s));
        let to = match at {
            Some(at) => at.saturating_add_signed(delta).min(list.len() - 1),
            None => 0,
        };
        let (repo, path) = list[to].clone();
        self.browse_select(repo, path, cx);
    }

    /// Goes into the selected folder: its first entry.
    fn browse_in(&mut self, cx: &mut Context<Self>) {
        let Some((repo, path)) = self.selected.clone() else {
            return;
        };
        if self.kind_of(&repo, &path) != Some(EntryKind::Folder) {
            return;
        }
        let Some(Listing::Read(entries)) = self.listings.get(&(repo.clone(), path)) else {
            return;
        };
        if let Some(first) = entries.first().map(|e| e.path.clone()) {
            self.browse_select(repo, first, cx);
        }
    }

    /// Goes out to the folder holding the selection.
    fn browse_out(&mut self, cx: &mut Context<Self>) {
        let Some((repo, path)) = self.selected.clone() else {
            return;
        };
        if !path.is_empty() {
            self.browse_select(repo, parent(&path).to_owned(), cx);
        }
    }

    /// Opens the selection: a Markdown file here, another file on GitHub, a folder in place.
    fn browse_open(&mut self, cx: &mut Context<Self>) {
        let Some((repo, path)) = self.selected.clone() else {
            return;
        };
        self.open_entry(&repo, &path, self.kind_of(&repo, &path), cx);
    }

    fn open_entry(&mut self, repo: &RepoId, path: &str, kind: Option<EntryKind>, cx: &mut Context<Self>) {
        match kind {
            Some(EntryKind::Folder) => self.browse_in(cx),
            Some(EntryKind::Markdown) => {
                if let Some(route) = self.route_to(repo, path, None, cx) {
                    navigate(route, cx);
                }
            }
            Some(EntryKind::File) => {
                if let Some(r) = self.workspace.read(cx).replica.repos.get(repo) {
                    platform::open_tab(&tree_url(crate::session::Session::github_url(cx), &r.spec.owner, &r.spec.name, path));
                }
            }
            None => {}
        }
    }

    /// The browser's columns, as listed: each entry's name and whether it is on the way to the
    /// selection.
    pub fn browser(&self, cx: &App) -> Vec<Vec<(String, bool)>> {
        self.columns(cx)
            .into_iter()
            .map(|c| match c {
                Column::Repos(repos) => repos.into_iter().map(|(_, c)| (c.name, c.chosen)).collect(),
                Column::Folder { cells, .. } => cells.and_then(Result::ok).unwrap_or_default().into_iter().map(|c| (c.name, c.chosen)).collect(),
            })
            .collect()
    }

    fn columns(&self, cx: &App) -> Vec<Column> {
        let docs = self.workspace.read(cx).docs().cloned().unwrap_or_default();
        let selected = self.selected.clone();
        let on_way = |repo: &RepoId, path: &str| {
            selected.as_ref().is_some_and(|(r, s)| r == repo && (s == path || s.strip_prefix(path).is_some_and(|rest| rest.starts_with('/'))))
        };
        let repos = self
            .browse_repos(cx)
            .into_iter()
            .map(|(id, name)| {
                let chosen = selected.as_ref().is_some_and(|(r, _)| r == &id);
                let pinned = docs.repos.get(&id).is_some_and(|f| f.iter().any(|f| f.is_empty()));
                let cell = Cell { path: String::new(), name, kind: EntryKind::Folder, chosen, pinned };
                (id, cell)
            })
            .collect();
        let mut out = vec![Column::Repos(repos)];
        let Some((repo, path)) = selected.clone() else {
            return out;
        };
        let folder = self.kind_of(&repo, &path) == Some(EntryKind::Folder);
        for f in chain(&path, folder) {
            let cells = match self.listings.get(&(repo.clone(), f.clone())) {
                None | Some(Listing::Loading) => None,
                Some(Listing::Failed(e)) => Some(Err(e.clone())),
                Some(Listing::Read(entries)) => Some(Ok(entries
                    .iter()
                    .map(|e| Cell {
                        path: e.path.clone(),
                        name: e.name.clone(),
                        kind: e.kind,
                        chosen: on_way(&repo, &e.path),
                        pinned: e.kind == EntryKind::Folder && docs.repos.get(&repo).is_some_and(|fs| fs.iter().any(|x| x.trim_matches('/') == e.path)),
                    })
                    .collect())),
            };
            out.push(Column::Folder { repo: repo.clone(), cells });
        }
        out
    }

    // Rendering.

    pub(super) fn render_home(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        let w = self.workspace.read(cx);
        if w.docs().is_none() {
            let off = "Documents are off for this workspace. Turn them on in the workspace's settings.";
            return crate::views::message(off, cx);
        }
        let tab = self.tab();
        let tabs = selector("docs-tab", &["Pinned", "Browse"], Some(usize::from(tab == Tab::Browse)), {
            let view = cx.entity().downgrade();
            move |ix, _, cx| {
                let _ = view.update(cx, |v, cx| v.go_tab(if ix == 0 { Tab::Pinned } else { Tab::Browse }, cx));
            }
        }, cx);
        let heading = div().flex().flex_row().items_center().gap(px(16.0)).child("Docs").child(tabs);
        let place = self.folder(cx);
        let new = super::header_link("new-document", "New document".to_owned(), cx)
            .on_click(cx.listener(move |view, e: &gpui::ClickEvent, window, cx| {
                view.new_document(place.clone(), Some(e.position()), window, cx);
            }))
            .into_any_element();
        let note = self.bar.read(cx).note(cx);
        let body = if self.unresolved {
            crate::views::message("That repository isn't one of this workspace's docs repositories.", cx)
        } else if self.searching(cx) {
            self.render_results(cx)
        } else if tab == Tab::Browse {
            self.render_browser(cx)
        } else {
            self.render_pinned(cx)
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.bg_primary)
            .child(page_bar(heading, vec![new], cx))
            .child(self.bar.clone())
            .when_some(note, |page, (text, color)| {
                page.child(div().px(px(14.0)).pt(px(4.0)).text_size(px(SMALL)).text_color(color).child(text))
            })
            .child(div().mt(px(8.0)).flex_1().min_h_0().child(body))
            .into_any_element()
    }

    fn render_pinned(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        let sections = self.sections(cx);
        if sections.is_empty() {
            return crate::views::message("Nothing is pinned yet. Pin a folder from Browse.", cx);
        }
        let mut ix = 0;
        let mut col = div().id("docs-home").size_full().overflow_y_scroll().pb(px(16.0)).flex().flex_col();
        for section in sections {
            col = col.child(
                div()
                    .px(px(16.0))
                    .pt(px(12.0))
                    .pb(px(4.0))
                    .flex()
                    .flex_row()
                    .gap(px(6.0))
                    .text_size(px(TEXT))
                    .text_color(theme.text_secondary)
                    .child(section.label)
                    .child(div().text_color(theme.text_tertiary).child(section.rows.len().to_string())),
            );
            for row in section.rows {
                let keyed = row.kind != RowKind::Creating;
                col = col.child(self.render_row(ix, &row, keyed && self.cursor == Some(ix), cx));
                if keyed {
                    ix += 1;
                }
            }
        }
        col.into_any_element()
    }

    fn render_results(&self, cx: &mut Context<Self>) -> AnyElement {
        let rows = self.results(cx);
        if rows.is_empty() {
            let text = if self.bar.read(cx).search().read(cx).answered() { "No documents match." } else { "Searching…" };
            return crate::views::message(text, cx);
        }
        div()
            .id("docs-results")
            .size_full()
            .overflow_y_scroll()
            .pb(px(16.0))
            .flex()
            .flex_col()
            .children(rows.iter().enumerate().map(|(ix, row)| self.render_row(ix, row, self.cursor == Some(ix), cx)))
            .into_any_element()
    }

    /// A document's row: its title, where it is, muted, and its marks.
    fn render_row(&self, ix: usize, row: &HomeRow, lit: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        let replica = &self.workspace.read(cx).replica;
        let struck = self.deleted.contains(&(row.repo.clone(), row.path.clone()))
            || self.pending.iter().any(|p| matches!(p, Pending::Delete { repo, path } if *repo == row.repo && *path == row.path));
        let mark = draft_of(replica, &row.repo, &row.path).and_then(|doc| draft_mark(replica, doc, &theme));
        let route = self.row_route(row, cx);
        let creating = row.kind == RowKind::Creating;
        let muted = |text: String| {
            div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_size(px(SMALL)).text_color(theme.text_tertiary).child(text)
        };
        let id = SharedString::from(format!("doc-row-{}-{}-{ix}", row.repo, row.path));
        div()
            .id(id)
            .mx(px(8.0))
            .h(px(32.0))
            .px(px(8.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .rounded(px(CONTROL_RADIUS))
            .text_size(px(TEXT))
            .text_color(if creating { theme.text_tertiary } else { theme.text_primary })
            .when(lit, |r| r.bg(theme.selection_bg))
            .when(!creating, |r| {
                r.cursor_pointer().hover(|s| s.bg(theme.selection_bg)).on_click(move |_, _, cx| {
                    if let Some(route) = route.clone() {
                        navigate(route, cx);
                    }
                })
            })
            .child(div().flex_none().child(Icon::Outline.svg(12.0, theme.text_tertiary)))
            .child(
                div()
                    .min_w(px(80.0))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .when(struck, |t| t.line_through().text_color(theme.text_tertiary))
                    .child(row.title.clone()),
            )
            .child(muted(match &row.snippet {
                Some(s) => format!("{}  ·  {s}", row.place),
                None => row.place.clone(),
            }))
            .children(mark)
            .children(pr_pill(&row.pulls, cx))
            .into_any_element()
    }

    fn render_browser(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        let selected = self.selected.clone();
        let columns = self.columns(cx);
        let count = columns.len();
        let column = |ix: usize| {
            div()
                .id(("docs-column", ix))
                .flex_none()
                .min_w(px(200.0))
                .max_w(px(320.0))
                .h_full()
                .overflow_y_scroll()
                .border_r_1()
                .border_color(theme.border_primary)
                .p(px(4.0))
                .flex()
                .flex_col()
                .gap(px(1.0))
        };
        let note = |text: String| div().px(px(8.0)).h(px(26.0)).flex().items_center().text_size(px(SMALL)).text_color(theme.text_tertiary).child(text);
        let mut row = div().id("docs-columns").size_full().flex().flex_row().overflow_x_scroll().track_scroll(&self.columns).border_t_1().border_color(theme.border_primary);
        for (ix, c) in columns.into_iter().enumerate() {
            let last = ix + 1 == count;
            let el = match c {
                Column::Repos(repos) => column(ix).children(repos.into_iter().map(|(repo, cell)| {
                    let focus = selected.as_ref().is_some_and(|(r, p)| *r == repo && p.is_empty());
                    self.render_cell(&repo, cell, focus, cx)
                })),
                Column::Folder { repo, cells } => match cells {
                    None => column(ix).child(note("Loading…".into())),
                    Some(Err(e)) => column(ix).child(note(e).text_color(theme.state_color(StateTone::Failure))),
                    Some(Ok(cells)) if cells.is_empty() => column(ix).child(note("Empty".into())),
                    Some(Ok(cells)) => column(ix).children(cells.into_iter().map(|cell| {
                        let focus = selected.as_ref().is_some_and(|(r, p)| *r == repo && *p == cell.path);
                        self.render_cell(&repo, cell, focus, cx)
                    })),
                },
            };
            row = row.child(el.when(last, |c| c.flex_grow(1.0)));
        }
        row.into_any_element()
    }

    /// One entry of a browser column. A click selects it, opening a folder's column or the
    /// file; a right-click on a folder offers pinning it and a new document in it.
    fn render_cell(&self, repo: &RepoId, cell: Cell, focus: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        let (icon, muted) = match cell.kind {
            EntryKind::Folder if cell.path.is_empty() => (Icon::Folder, false),
            EntryKind::Folder => (Icon::Folder, false),
            EntryKind::Markdown => (Icon::Outline, false),
            EntryKind::File => (Icon::Entity, true),
        };
        let bg = if focus { Some(theme.selection_bg) } else if cell.chosen { Some(Theme::dim(theme.selection_bg, 0.5)) } else { None };
        let id = SharedString::from(format!("cell-{repo}-{}", cell.path));
        let (click, menu) = ((repo.clone(), cell.path.clone(), cell.kind), (repo.clone(), cell.path.clone()));
        let folder = cell.kind == EntryKind::Folder;
        div()
            .id(id)
            .h(px(26.0))
            .px(px(8.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .rounded(px(CONTROL_RADIUS))
            .text_size(px(TEXT))
            .text_color(if muted { theme.text_tertiary } else { theme.text_primary })
            .cursor_pointer()
            .when_some(bg, |r, bg| r.bg(bg))
            .hover(|s| s.bg(theme.selection_bg))
            .on_click(cx.listener(move |view, _, _, cx| {
                let (repo, path, kind) = click.clone();
                match kind {
                    EntryKind::Folder => view.browse_select(repo, path, cx),
                    _ => {
                        view.selected = Some((repo.clone(), path.clone()));
                        view.open_entry(&repo, &path, Some(kind), cx);
                    }
                }
            }))
            .when(folder, |r| {
                r.on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |view, e: &MouseDownEvent, window, cx| {
                        view.open_folder_actions(menu.0.clone(), menu.1.clone(), e.position, window, cx);
                    }),
                )
            })
            .child(div().flex_none().child(icon.svg(12.0, theme.text_tertiary)))
            .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(cell.name))
            .when(cell.pinned, |r| r.child(div().flex_none().text_size(px(SMALL)).text_color(theme.text_tertiary).child("Pinned")))
            .when(folder, |r| r.child(div().flex_none().child(Icon::ChevronRight.svg(10.0, theme.text_tertiary))))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn documents_list_under_their_deepest_pinned_folder() {
        let folders = vec!["docs".to_owned(), "docs/design".to_owned(), String::new()];
        assert_eq!(pinned_folder(&folders, "docs/design/sync.md"), Some("docs/design"));
        assert_eq!(pinned_folder(&folders, "docs/a.md"), Some("docs"));
        assert_eq!(pinned_folder(&folders, "README.md"), Some(""));
        assert_eq!(pinned_folder(&folders[..2], "README.md"), None);
        assert_eq!(pinned_folder(&folders[..1], "docsy/a.md"), None);
    }

    #[test]
    fn places_read_below_the_folder() {
        assert_eq!(within("docs", "docs/design/sync.md"), "design/sync.md");
        assert_eq!(within("", "README.md"), "README.md");
        assert_eq!(within("docs/", "docs/a.md"), "a.md");
    }

    #[test]
    fn columns_follow_the_selection() {
        assert_eq!(chain("", true), [""]);
        assert_eq!(chain("docs/design", true), ["", "docs", "docs/design"]);
        assert_eq!(chain("docs/design/sync.md", false), ["", "docs", "docs/design"]);
        assert_eq!(chain("README.md", false), [""]);
    }
}
