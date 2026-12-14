//! The Docs section (plan 14 §6, plan 18): the pinned tree and the browser on the left, and
//! the open document, with its outline and linked issues on the right.
//!
//! A document is a Markdown file in one of the workspace's docs repos. Only those under a
//! pinned folder are mirrored, listed by title and searched (D139); any other opens from the
//! browser. A document reads as published, on the default branch, or as an open pull request
//! has it (D181). It is edited live only inside a pull request: Edit opens one first, and
//! saving, creating, moving and deleting all commit on its branch (D179, D140).

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use circular_client::Replica;
use circular_types::api::{EntryKind, FileRead, TreeEntry};
use circular_types::document::{Heading, REVIEW_PREFIX, Reference};
use circular_types::live::{CheckState, Target};
use circular_types::pull::{Mergeable, PullHead, PullState, ReviewDecision};
use circular_types::{DocsConfig, Document, DocumentId, IssueId, RepoId, Role, Slug};
use gpui::{
    AnyElement, App, Context, Entity, EntityId, FocusHandle, Focusable, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, Pixels, Point,
    ScrollHandle, SharedString, Subscription, Task, Window, div, point, prelude::*, px,
};
use metor_gpui::inspector::rows::{CommandRow, HeaderRow, InspectorRow, RowAction};
use metor_gpui::{
    Avatar, CONTROL_RADIUS, Icon, Inspector, InspectorMode, LinkHandler, Misspelling, SpellHandler, StateTone,
    TextField, TextFieldHost, Toasts, TooltipText, primary_modifier, theme,
};

use crate::app::{History, navigate, navigate_with};
use crate::platform;
use crate::route::{DocPath, IssuePath, PullView, Route};
use crate::session::Session;
use crate::settings::{DOCS_TREE_WIDTH, Settings};
use crate::views::common::{Ease, SMALL, TEXT, draft_mark, icon_action, page_bar, release_outside};
use crate::views::list::{issue_path, issue_route};
use crate::views::live_text::{KeyOutcome, LiveText};
use crate::views::menu::{self, Choice, Kind, Pick};
use crate::workspace::WorkspaceState;

/// The width of the outline column.
const OUTLINE_WIDTH: f32 = 240.0;

/// A folder of a docs repo as the browser read it.
enum Listing {
    Loading,
    Read(Vec<TreeEntry>),
    Failed(String),
}

/// A document command sent and not yet answered, shown at once (D103) and dropped when it
/// answers: by then the replica shows what it did, or a toast says why it didn't.
#[derive(Clone, Debug, PartialEq)]
enum Pending {
    Create { repo: RepoId, folder: String, title: String },
    Move { repo: RepoId, from: String, to: String },
    Delete { repo: RepoId, path: String },
}

/// Where the editor opens once a page's text is read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditAt {
    /// At the end, as Edit does.
    End,
    /// After the heading's line, where a new document's body starts.
    AfterHeading,
}

/// The open file.
struct Page {
    repo: RepoId,
    path: String,
    /// The pull request whose text the page shows, by number; `None` is the published text.
    pr: Option<u64>,
    /// The file as read, or why it couldn't be.
    read: Option<Result<FileRead, String>>,
    /// The mirror's version the read follows, to read again when a push changes it.
    read_at: i64,
    text: LiveText,
    editing: bool,
    edit_focus: FocusHandle,
    /// Ends the edit when the editor loses focus.
    blur: Option<Subscription>,
    scroll: ScrollHandle,
    /// Where to scroll once the text is laid out: a byte offset, as a search hit's section.
    scroll_to: Option<usize>,
    /// Opens the editor once the text is read, and where.
    edit_on_read: Option<EditAt>,
    _load: Task<()>,
}

/// The Docs section's view.
pub struct DocsView {
    workspace: Entity<WorkspaceState>,
    slug: Slug,
    /// The root's focus, where keys go back to when editing ends.
    home: FocusHandle,
    at: Option<DocPath>,
    /// The route names a repo the replica doesn't list yet: a pasted URL arrives before the
    /// first snapshot, so the route is followed again when the workspace changes.
    unresolved: bool,
    listings: HashMap<(RepoId, String), Listing>,
    /// Folders open in the browser, a repo's root as the empty path.
    open: HashSet<(RepoId, String)>,
    page: Option<Page>,
    pending: Vec<Pending>,
    /// Files deleted in a pull request, listed struck through until it merges.
    deleted: HashSet<(RepoId, String)>,
    overlay: Option<Entity<Inspector>>,
    /// A file just created or given a pull request, which opens editing once the route
    /// reaches it.
    edit_next: Option<(RepoId, String, EditAt)>,
    /// The file whose pull request is being opened for an edit (D179), shown at once.
    opening: Option<(RepoId, String)>,
    /// The outline column sliding open or shut, with the issue's properties column.
    outline: Ease,
    /// The pinned tree sliding open or shut.
    tree_open: Ease,
    /// While the tree's edge is dragged: its width and the pointer's x when the drag began,
    /// and its width now.
    tree_drag: Option<(f32, f32, f32)>,
    _subscriptions: Vec<Subscription>,
}

impl DocsView {
    pub fn new(workspace: Entity<WorkspaceState>, slug: Slug, at: Option<DocPath>, home: FocusHandle, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![
            cx.observe(&workspace, |view, _, cx| view.workspace_changed(cx)),
            cx.on_release(|view: &mut Self, cx| {
                if let Some(page) = &mut view.page {
                    page.text.leave(cx);
                }
            }),
        ];
        let mut view = Self {
            workspace,
            slug,
            home,
            at: None,
            unresolved: false,
            listings: HashMap::new(),
            open: HashSet::new(),
            page: None,
            pending: Vec::new(),
            deleted: HashSet::new(),
            overlay: None,
            edit_next: None,
            opening: None,
            outline: Ease::default(),
            tree_open: Ease::default(),
            tree_drag: None,
            _subscriptions: subscriptions,
        };
        view.set_at(at, cx);
        view
    }

    pub fn slug(&self) -> &Slug {
        &self.slug
    }

    /// The open file's repo and path.
    pub fn file(&self) -> Option<(&RepoId, &str)> {
        self.page.as_ref().map(|p| (&p.repo, p.path.as_str()))
    }

    /// The pull request whose text the open file shows, by number; `None` is the published
    /// text (D181).
    pub fn pr(&self) -> Option<u64> {
        self.page.as_ref().and_then(|p| p.pr)
    }

    /// The pinned tree's documents, as it lists them: each title, or a file name for one only
    /// pull requests have (D180), with the open pull requests its pill counts.
    pub fn listed(&self, cx: &App) -> Vec<(String, Vec<u64>)> {
        let w = self.workspace.read(cx);
        let Some(docs) = w.docs() else {
            return Vec::new();
        };
        let replica = &w.replica;
        let mut rows: Vec<(String, Vec<u64>)> = replica
            .documents
            .values()
            .filter(|d| docs.covers(&d.spec.repo))
            .map(|d| (d.spec.title.clone(), replica.doc_pulls(&d.spec.repo, &d.spec.path).iter().map(|p| p.spec.number).collect()))
            .collect();
        rows.extend(replica.pull_documents(docs).into_iter().map(|d| (stem(&d.path).to_owned(), d.pulls)));
        rows.sort();
        rows
    }

    /// The open file's text as shown: the live draft once joined, else as read.
    pub fn text(&self, cx: &App) -> Option<String> {
        let page = self.page.as_ref()?;
        page.text.text(cx).or_else(|| page.read.as_ref()?.as_ref().ok().map(|r| r.text.clone()))
    }

    /// The open file's live text, as its page draws it.
    pub fn live_text(&self) -> Option<&LiveText> {
        self.page.as_ref().map(|p| &p.text)
    }

    /// Whether the open file is being edited.
    pub fn is_editing(&self) -> bool {
        self.page.as_ref().is_some_and(|p| p.editing)
    }

    /// The folder the route shows, or the open file's.
    fn folder(&self, cx: &App) -> Option<(RepoId, String)> {
        if let Some(page) = &self.page {
            return Some((page.repo.clone(), parent(&page.path).to_owned()));
        }
        let at = self.at.as_ref()?;
        let repo = repo_id(&self.workspace.read(cx).replica, &at.owner, &at.repo)?;
        Some((repo, at.path.clone()))
    }

    /// Follows the route to a file or folder.
    pub fn set_at(&mut self, at: Option<DocPath>, cx: &mut Context<Self>) {
        if self.at == at && (self.page.is_some() || !at.as_ref().is_some_and(DocPath::is_file)) {
            return;
        }
        self.at = at.clone();
        self.unresolved = at.as_ref().is_some_and(|at| repo_id(&self.workspace.read(cx).replica, &at.owner, &at.repo).is_none());
        let file = at.filter(DocPath::is_file).and_then(|at| {
            let repo = repo_id(&self.workspace.read(cx).replica, &at.owner, &at.repo)?;
            Some((repo, at.path, at.pr))
        });
        if self.page.as_ref().map(|p| (&p.repo, &p.path, p.pr)) != file.as_ref().map(|(r, p, n)| (r, p, *n)) {
            if let Some(mut page) = self.page.take() {
                page.text.leave(cx);
            }
            self.page = file.map(|(repo, path, pr)| self.open_page(repo, path, pr, cx));
        }
        if let Some((repo, folder)) = self.folder(cx) {
            self.load(&repo, &folder, cx);
            self.open.insert((repo.clone(), String::new()));
            // The browser opens down to the folder shown.
            let mut walked = String::new();
            for part in folder.split('/').filter(|p| !p.is_empty()) {
                walked = join(&walked, part);
                self.open.insert((repo.clone(), walked.clone()));
                self.load(&repo, &walked, cx);
            }
        }
        cx.notify();
    }

    /// Scrolls the open file to `offset` once it is laid out: a search hit's section.
    pub fn scroll_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        if let Some(page) = &mut self.page {
            page.scroll_to = Some(offset);
            cx.notify();
        }
    }

    fn open_page(&mut self, repo: RepoId, path: String, pr: Option<u64>, cx: &mut Context<Self>) -> Page {
        // A pull request's branch is known before the read when the replica has it.
        let branch = pr
            .and_then(|n| self.workspace.read(cx).replica.pull_numbered(&repo, n))
            .map(|p| p.spec.head.name.clone())
            .unwrap_or_default();
        let target = Target::RepoFile { repo: repo.clone(), branch, path: path.clone() };
        let links: LinkHandler = {
            let view = cx.entity().downgrade();
            Rc::new(move |url, window, cx| view.update(cx, |v, cx| v.follow_link(url, window, cx)).unwrap_or(false))
        };
        let spelling: SpellHandler = {
            let view = cx.entity().downgrade();
            Rc::new(move |misspelling, at, window, cx| {
                let _ = view.update(cx, |v, cx| v.open_spelling(misspelling, at, window, cx));
            })
        };
        let text = LiveText::new(self.workspace.clone(), target, "Write something…", cx)
            .with_links(links)
            .with_spelling(spelling);
        let read_at = self.read_version(&repo, &path, pr, cx);
        let edit_on_read = self.edit_next.take_if(|(r, p, _)| r == &repo && p == &path && pr.is_some()).map(|(_, _, at)| at);
        Page {
            _load: self.read_file(&repo, &path, pr, cx),
            repo,
            path,
            pr,
            read: None,
            read_at,
            text,
            editing: false,
            edit_focus: cx.focus_handle(),
            blur: None,
            scroll: ScrollHandle::new(),
            scroll_to: None,
            edit_on_read,
        }
    }

    /// What the page's read follows, to read again when it changes: the mirror's version for
    /// the published text, the pull request's version for its text.
    fn read_version(&self, repo: &RepoId, path: &str, pr: Option<u64>, cx: &App) -> i64 {
        match pr {
            Some(n) => self.workspace.read(cx).replica.pull_numbered(repo, n).map_or(0, |p| p.version),
            None => self.mirror(repo, path, cx).map_or(0, |d| d.version),
        }
    }

    fn read_file(&self, repo: &RepoId, path: &str, pr: Option<u64>, cx: &mut Context<Self>) -> Task<()> {
        let (client, ws) = {
            let w = self.workspace.read(cx);
            (w.client.clone(), w.id.clone())
        };
        let (repo, path) = (repo.clone(), path.to_owned());
        cx.spawn(async move |view, cx| {
            let read = client.read_file(&ws, &repo, &path, pr).await;
            if let Err(e) = &read
                && cx.update(|cx| Session::expire(e, cx))
            {
                return;
            }
            let _ = view.update(cx, |view, cx| view.file_read(&repo, &path, pr, read.map_err(|e| e.to_string()), cx));
        })
    }

    fn file_read(&mut self, repo: &RepoId, path: &str, pr: Option<u64>, read: Result<FileRead, String>, cx: &mut Context<Self>) {
        if !self.page.as_ref().is_some_and(|p| &p.repo == repo && p.path == path && p.pr == pr) {
            return;
        }
        // A document only pull requests have opens on the first of them (D181).
        if pr.is_none() && read.is_err() {
            let first = self.workspace.read(cx).replica.doc_pulls(repo, path).first().map(|p| p.spec.number);
            if let Some(route) = first.and_then(|n| self.route_to(repo, path, Some(n), cx)) {
                navigate_with(route, History::Replace, cx);
                return;
            }
        }
        let Some(page) = self.page.as_mut() else { return };
        if let Ok(read) = &read {
            page.text.target = Target::RepoFile { repo: repo.clone(), branch: read.branch.clone(), path: path.to_owned() };
            // The published text is never edited, so only a pull request's draft is joined.
            if pr.is_some() {
                page.text.join_if_live(Some(&read.text), cx);
            }
        }
        let start = page.edit_on_read.take().filter(|_| read.as_ref().is_ok_and(|r| r.read_only.is_none()));
        let text = read.as_ref().ok().map(|r| r.text.clone());
        page.read = Some(read);
        if let (Some(at), Some(text)) = (start, text) {
            let at = match at {
                EditAt::End => text.len(),
                // After the heading's line, where a new document's body starts.
                EditAt::AfterHeading => text.find('\n').map_or(text.len(), |n| n + 1),
            };
            self.start_editing(Some(at), cx);
        }
        cx.notify();
    }

    /// Reads a folder for the browser, once.
    fn load(&mut self, repo: &RepoId, folder: &str, cx: &mut Context<Self>) {
        let key = (repo.clone(), folder.to_owned());
        if self.listings.contains_key(&key) {
            return;
        }
        self.listings.insert(key.clone(), Listing::Loading);
        let (client, ws) = {
            let w = self.workspace.read(cx);
            (w.client.clone(), w.id.clone())
        };
        cx.spawn(async move |view, cx| {
            let read = client.repo_tree(&ws, &key.0, &key.1).await;
            if let Err(e) = &read
                && cx.update(|cx| Session::expire(e, cx))
            {
                return;
            }
            let _ = view.update(cx, |view, cx| {
                let listing = match read {
                    Ok(mut entries) => {
                        // Folders first, then by name, as GitHub lists them.
                        entries.sort_by(|a, b| (a.kind != EntryKind::Folder, &a.name).cmp(&(b.kind != EntryKind::Folder, &b.name)));
                        Listing::Read(entries)
                    }
                    Err(e) => Listing::Failed(e.to_string()),
                };
                view.listings.insert(key, listing);
                cx.notify();
            });
        })
        .detach();
    }

    /// Reads the open file again when a push changed what it shows and nobody has joined it,
    /// and brings an open editor up to the draft.
    fn workspace_changed(&mut self, cx: &mut Context<Self>) {
        if self.unresolved {
            let at = self.at.take();
            self.set_at(at, cx);
        }
        let Some(page) = &self.page else {
            cx.notify();
            return;
        };
        let version = self.read_version(&page.repo, &page.path, page.pr, cx);
        let page = self.page.as_mut().expect("checked above");
        page.text.follow(cx);
        if let (Some(_), Some(Ok(read))) = (page.pr, &page.read) {
            let text = read.text.clone();
            page.text.join_if_live(Some(&text), cx);
        }
        if version > page.read_at && !page.text.joined() {
            page.read_at = version;
            let (repo, path, pr) = (page.repo.clone(), page.path.clone(), page.pr);
            let load = self.read_file(&repo, &path, pr, cx);
            if let Some(page) = &mut self.page {
                page._load = load;
            }
        }
        cx.notify();
    }

    /// The mirror of `path` in `repo`, if it is pinned.
    fn mirror<'a>(&self, repo: &RepoId, path: &str, cx: &'a App) -> Option<&'a circular_types::Object<Document>> {
        self.workspace.read(cx).replica.documents.values().find(|d| &d.spec.repo == repo && d.spec.path == path)
    }

    /// Opens a clicked link: a relative link to Markdown opens it here, one to another repo
    /// file opens on GitHub, an issue's URL opens the issue, and `#anchor` scrolls to its
    /// heading. Any other link is the editor's to open.
    pub fn follow_link(&mut self, url: &str, _window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(page) = &self.page else {
            return false;
        };
        let (path, anchor) = url.split_once('#').unwrap_or((url, ""));
        if path.is_empty() {
            let text = self.text(cx).unwrap_or_default();
            let heading = Heading::all(&text).into_iter().find(|h| anchor_of(&h.text) == anchor);
            if let Some(h) = heading {
                self.scroll_to(h.offset, cx);
            }
            return true;
        }
        let replica = &self.workspace.read(cx).replica;
        if url.contains("://") || url.starts_with("mailto:") {
            // Issues and pull requests the replica holds open in Circular (plan 17 §2.3).
            let github = crate::session::Session::github_url(cx);
            let route = crate::review::github_route(&self.slug, replica, url, github);
            return match route {
                Some(route) => {
                    navigate(route, cx);
                    true
                }
                None => false,
            };
        }
        let Some(target) = Reference::resolve(&page.path, path) else {
            return false;
        };
        let Some(repo) = replica.repos.get(&page.repo) else {
            return false;
        };
        if Document::is_markdown(&target) {
            if let Some(route) = self.route_to(&page.repo, &target, None, cx) {
                navigate(route, cx);
            }
        } else {
            platform::open_tab(&blob_url(crate::session::Session::github_url(cx), &repo.spec.owner, &repo.spec.name, &self.branch(cx), &target));
        }
        true
    }

    /// The branch the open file was read from: its pull request's head, else the default.
    fn branch(&self, cx: &App) -> String {
        let Some(page) = &self.page else {
            return String::new();
        };
        if let Some(Target::RepoFile { branch, .. }) = page.text.doc(cx).map(|d| &d.spec.target)
            && !branch.is_empty()
        {
            return branch.clone();
        }
        match &page.read {
            Some(Ok(read)) => read.branch.clone(),
            _ => String::new(),
        }
    }

    /// Handles a key the root passed on: ⌘S saves the draft, and E, or typing on the published
    /// text, edits (D179). Returns whether it was the view's.
    pub fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(page) = &mut self.page else {
            return false;
        };
        let ks = &event.keystroke;
        if primary_modifier(&ks.modifiers) && ks.key == "s" && page.text.joined() {
            page.text.save(cx);
            return true;
        }
        let plain = ks.modifiers.number_of_modifiers() == 0 || (ks.modifiers.shift && ks.modifiers.number_of_modifiers() == 1);
        let printable = ks.key_char.as_ref().is_some_and(|c| c.chars().count() == 1 && !c.chars().any(char::is_control));
        let typed = page.pr.is_none() && plain && printable;
        if (ks.key == "e" && ks.modifiers.number_of_modifiers() == 0) || typed {
            self.edit(None, window, cx);
            return true;
        }
        false
    }

    /// Edits the open file at `at`, or the end: in place on a pull request's text, and on the
    /// published text by opening, or going to, the document's pull request first (D179).
    pub fn edit(&mut self, at: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.begin_edit(at, None, window, cx);
    }

    /// [`Self::edit`], with the pull request's prompt anchored at `anchor`, as a click's.
    fn begin_edit(&mut self, at: Option<usize>, anchor: Option<Point<Pixels>>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(page) = &self.page else {
            return;
        };
        if page.pr.is_some() {
            if self.start_editing(at, cx)
                && let Some(page) = &self.page
            {
                page.edit_focus.focus(window, cx);
            }
            return;
        }
        if !page.read.as_ref().is_some_and(|r| r.as_ref().is_ok_and(|r| r.read_only.is_none())) || self.opening.is_some() {
            return;
        }
        let (repo, path) = (page.repo.clone(), page.path.clone());
        // One pull request per document: one Circular opened goes straight to editing.
        let ours = self
            .workspace
            .read(cx)
            .replica
            .doc_pulls(&repo, &path)
            .into_iter()
            .find(|p| p.spec.head.name.starts_with(REVIEW_PREFIX))
            .map(|p| p.spec.number);
        if let Some(route) = ours.and_then(|n| self.route_to(&repo, &path, Some(n), cx)) {
            self.edit_next = Some((repo, path, EditAt::End));
            navigate(route, cx);
            return;
        }
        let title = self.mirror(&repo, &path, cx).map_or_else(|| stem(&path).to_owned(), |d| d.spec.title.clone());
        let view = cx.entity().downgrade();
        let submit = move |title: String, cx: &mut App| {
            let (repo, path) = (repo.clone(), path.clone());
            let _ = view.update(cx, |v, cx| v.open_pull(repo, path, title, cx));
        };
        let header = "Open a pull request to edit".to_owned();
        self.prompt(header, "Pull request title…", "Open pull request", format!("Docs: {title}"), submit, anchor, window, cx);
    }

    /// Opens the pull request `path` is edited in, titled `title`, then edits it there. The
    /// header says so at once (D103).
    fn open_pull(&mut self, repo: RepoId, path: String, title: String, cx: &mut Context<Self>) {
        self.opening = Some((repo.clone(), path.clone()));
        let task = self.workspace.update(cx, |w, cx| w.open_doc_pull(repo.clone(), path.clone(), title, cx));
        cx.spawn(async move |view, cx| {
            let pull = task.await;
            let _ = view.update(cx, |view, cx| {
                view.opening = None;
                if let Some(pull) = pull
                    && let Some(route) = view.route_to(&repo, &path, Some(pull.number), cx)
                {
                    view.edit_next = Some((repo, path, EditAt::End));
                    navigate(route, cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Opens the editor on a pull request's text without focusing it yet, as when it waits
    /// on the read. Returns whether it opened.
    fn start_editing(&mut self, at: Option<usize>, cx: &mut Context<Self>) -> bool {
        let shown = self.text(cx);
        let ended = self.page.as_ref().and_then(|p| Some(self.workspace.read(cx).replica.pull_numbered(&p.repo, p.pr?)?.spec.is_open())) == Some(false);
        let Some(page) = &mut self.page else {
            return false;
        };
        let Some(Ok(read)) = &page.read else {
            return false;
        };
        if read.read_only.is_some() || page.pr.is_none() {
            return false;
        }
        if ended {
            Toasts::push(StateTone::Failure, "This pull request has ended, so it can't be edited", cx);
            return false;
        }
        let text = shown.unwrap_or_default();
        if !page.text.start(&text, at, "You can't push to this pull request's branch on GitHub", cx) {
            return false;
        }
        page.editing = true;
        cx.notify();
        true
    }

    fn stop_editing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(page) = &mut self.page else {
            return;
        };
        page.text.stop(cx);
        page.editing = false;
        page.blur = None;
        self.home.focus(window, cx);
        cx.notify();
    }

    fn on_edit_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        crate::views::common::hold_key(event, cx);
        let Some(page) = &mut self.page else {
            return;
        };
        match page.text.on_key(event, cx) {
            KeyOutcome::Commit => self.stop_editing(window, cx),
            KeyOutcome::Handled => cx.notify(),
            KeyOutcome::Ignored => {}
        }
    }

    /// A press on a pull request's idle text: a task's box toggles, anywhere else edits there.
    /// The published text is static until Edit (D179).
    fn press(&mut self, offset: usize, clicks: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(page) = self.page.as_mut().filter(|p| p.pr.is_some()) else {
            return;
        };
        if let Some(at) = page.text.press(offset, clicks, cx) {
            self.edit(Some(at), window, cx);
        }
    }

    /// Saves the draft: what ⌘S and the pill do.
    pub fn save(&mut self, cx: &mut Context<Self>) {
        if let Some(page) = &mut self.page {
            page.text.save(cx);
        }
    }

    /// Whether this member may pin folders: as for changing workspace settings (gap-fill 5).
    fn can_pin(&self, cx: &App) -> bool {
        let session = Session::get(cx);
        let Some(me) = &session.me else {
            return false;
        };
        let id = &self.workspace.read(cx).id;
        me.server_admin || me.workspaces.iter().any(|w| &w.id == id && w.role == Role::Admin)
    }

    /// Pins `folder` of `repo`, or unpins it.
    fn toggle_pin(&mut self, repo: &RepoId, folder: &str, cx: &mut Context<Self>) {
        let Some(mut docs) = self.workspace.read(cx).docs().cloned() else {
            return;
        };
        let folders = docs.repos.entry(repo.clone()).or_default();
        match folders.iter().position(|f| f == folder) {
            Some(ix) => {
                folders.remove(ix);
            }
            None => folders.push(folder.to_owned()),
        }
        self.workspace.update(cx, |w, cx| w.set_docs(docs, cx));
    }

    /// Asks for a title, then creates a document in `folder` of `repo` and opens it after its
    /// heading.
    pub fn new_document(&mut self, place: Option<(RepoId, String)>, at: Option<Point<Pixels>>, window: &mut Window, cx: &mut Context<Self>) {
        let place = place.or_else(|| self.folder(cx)).or_else(|| {
            let docs = self.workspace.read(cx).docs()?;
            let (repo, folders) = docs.repos.iter().next()?;
            Some((repo.clone(), folders.first().cloned().unwrap_or_default()))
        });
        let Some((repo, folder)) = place else {
            Toasts::push(StateTone::Failure, "Turn on documents and add a repository first", cx);
            return;
        };
        let header = match folder.as_str() {
            "" => "New document".to_owned(),
            f => format!("New document in {f}/"),
        };
        let view = cx.entity().downgrade();
        let submit = move |title: String, cx: &mut App| {
            let (repo, folder) = (repo.clone(), folder.clone());
            let _ = view.update(cx, |v, cx| v.create(repo, folder, title, cx));
        };
        self.prompt(header, "Title…", "Create", String::new(), submit, at, window, cx);
    }

    fn create(&mut self, repo: RepoId, folder: String, title: String, cx: &mut Context<Self>) {
        let pending = Pending::Create { repo: repo.clone(), folder: folder.clone(), title: title.clone() };
        self.pending.push(pending.clone());
        let task = self.workspace.update(cx, |w, cx| w.create_document(repo.clone(), folder, title, cx));
        cx.spawn(async move |view, cx| {
            let changed = task.await;
            let _ = view.update(cx, |view, cx| {
                view.pending.retain(|p| *p != pending);
                if let Some(changed) = changed
                    && let Some(route) = view.route_to(&repo, &changed.path, Some(changed.pull.number), cx)
                {
                    view.edit_next = Some((repo.clone(), changed.path, EditAt::AfterHeading));
                    navigate(route, cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Asks for a new path for the open file, then moves it there.
    pub fn move_document(&mut self, at: Option<Point<Pixels>>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(page) = &self.page else {
            return;
        };
        let (repo, from) = (page.repo.clone(), page.path.clone());
        let view = cx.entity().downgrade();
        let submit = move |to: String, cx: &mut App| {
            let (repo, from) = (repo.clone(), from.clone());
            let _ = view.update(cx, |v, cx| v.relocate(repo, from, to, cx));
        };
        let current = page.path.clone();
        self.prompt("Rename or move".to_owned(), &current.clone(), "Move to", current, submit, at, window, cx);
    }

    fn relocate(&mut self, repo: RepoId, from: String, to: String, cx: &mut Context<Self>) {
        let to = to.trim().trim_matches('/').to_owned();
        if to == from || to.is_empty() {
            return;
        }
        let pending = Pending::Move { repo: repo.clone(), from: from.clone(), to: to.clone() };
        self.pending.push(pending.clone());
        // The page goes to the new path at once, and back if the move fails.
        let pr = self.page.as_ref().and_then(|p| p.pr);
        if let Some(route) = self.route_to(&repo, &to, pr, cx) {
            navigate_with(route, History::Replace, cx);
        }
        let task = self.workspace.update(cx, |w, cx| w.move_document(repo.clone(), from.clone(), to, cx));
        cx.spawn(async move |view, cx| {
            let changed = task.await;
            let _ = view.update(cx, |view, cx| {
                view.pending.retain(|p| *p != pending);
                let (path, pr) = changed.map_or((from, pr), |c| (c.path, Some(c.pull.number)));
                if let Some(route) = view.route_to(&repo, &path, pr, cx) {
                    navigate_with(route, History::Replace, cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Asks once, then deletes the open file in its pull request.
    pub fn delete_document(&mut self, at: Option<Point<Pixels>>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(page) = &self.page else {
            return;
        };
        let (repo, path) = (page.repo.clone(), page.path.clone());
        let label = format!("Delete {}", file_name(&path));
        let choices = vec![Choice::new("delete", label).hint("in its pull request")];
        let on_pick = move |view: &mut Self, pick: Pick, _: &mut Window, cx: &mut Context<Self>| {
            if pick == Pick::Chose("delete".into()) {
                view.remove(repo.clone(), path.clone(), cx);
            }
        };
        let menu = menu::open(choices, menu::Spec { kind: Kind::One, placeholder: "Delete this document?", at }, on_pick, Self::close, window, cx);
        self.overlay = Some(menu);
        cx.notify();
    }

    fn remove(&mut self, repo: RepoId, path: String, cx: &mut Context<Self>) {
        let pending = Pending::Delete { repo: repo.clone(), path: path.clone() };
        self.pending.push(pending.clone());
        let folder = parent(&path).to_owned();
        if let Some(route) = self.route_to(&repo, &folder, None, cx) {
            navigate(route, cx);
        }
        let task = self.workspace.update(cx, |w, cx| w.delete_document(repo.clone(), path.clone(), cx));
        cx.spawn(async move |view, cx| {
            let changed = task.await;
            let _ = view.update(cx, |view, cx| {
                view.pending.retain(|p| *p != pending);
                if changed.is_some() {
                    view.deleted.insert((repo, path));
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// The route to `path` in `repo`, as pull request `pr` has it or as published.
    fn route_to(&self, repo: &RepoId, path: &str, pr: Option<u64>, cx: &App) -> Option<Route> {
        let r = self.workspace.read(cx).replica.repos.get(repo)?;
        let at = DocPath { owner: r.spec.owner.clone(), repo: r.spec.name.clone(), path: path.to_owned(), pr };
        Some(Route::Docs { ws: self.slug.clone(), at: Some(at) })
    }

    /// Opens an Inspector that asks for text: typing offers `action` on what was typed, and
    /// picking it hands the text to `submit`.
    #[allow(clippy::too_many_arguments)]
    fn prompt(
        &mut self,
        header: String,
        placeholder: &str,
        action: &'static str,
        initial: String,
        submit: impl Fn(String, &mut App) + 'static,
        at: Option<Point<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let row = Prompt { header: HeaderRow::new(header), action, submit: Rc::new(submit) };
        let parent = window.focused(cx);
        let placeholder = placeholder.to_owned();
        let menu = cx.new(|cx| {
            let mode = at.map_or(InspectorMode::Centered, InspectorMode::Anchored);
            let mut menu = Inspector::new(vec![Box::new(row) as Box<dyn InspectorRow>], mode, cx);
            menu.set_placeholder(&placeholder);
            if let Some(parent) = parent {
                menu.set_parent_focus(parent);
            }
            if !initial.is_empty() {
                menu.set_query(initial, cx);
            }
            menu
        });
        cx.subscribe_in(&menu, window, |view, menu, _: &metor_gpui::motion::Closed, window, cx| {
            view.close(menu.entity_id(), window, cx);
        })
        .detach();
        menu.focus_handle(cx).focus(window, cx);
        self.overlay = Some(menu);
        cx.notify();
    }

    fn close(&mut self, id: EntityId, _window: &mut Window, cx: &mut Context<Self>) {
        if self.overlay.as_ref().is_some_and(|m| m.entity_id() == id) {
            self.overlay = None;
            cx.notify();
        }
    }

    /// A misspelled word's menu, at the right-click.
    fn open_spelling(&mut self, misspelling: Misspelling, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let mut choices = LiveText::spelling_choices(&misspelling);
        // The published text takes no fixes; it is edited only in a pull request (D179).
        if self.page.as_ref().is_some_and(|p| p.pr.is_none()) {
            choices.retain(|c| c.id == "add");
        }
        let on_pick = move |view: &mut Self, pick: Pick, _: &mut Window, cx: &mut Context<Self>| {
            if let Pick::Chose(id) = pick {
                view.spelling_pick(&misspelling, &id, cx);
            }
        };
        let menu = menu::open(choices, menu::Spec { kind: Kind::One, placeholder: "Spelling…", at: Some(at) }, on_pick, Self::close, window, cx);
        self.overlay = Some(menu);
        cx.notify();
    }

    /// Does what the pick `id` in a misspelling's menu says: a fix, or adding the word. The
    /// published text takes no fixes (D179).
    pub fn spelling_pick(&mut self, misspelling: &Misspelling, id: &str, cx: &mut Context<Self>) {
        if let Some(page) = self.page.as_mut().filter(|p| p.pr.is_some() || id == "add") {
            page.text.spelling_pick(misspelling, id, cx);
        }
        cx.notify();
    }

    /// The open file's actions, at the click.
    fn open_actions(&mut self, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let mut choices = vec![
            Choice::new("new", "New document…"),
            Choice::new("move", "Rename or move…"),
            Choice::new("delete", "Delete…"),
        ];
        if let Some(page) = &self.page
            && self.can_pin(cx)
        {
            let folder = parent(&page.path);
            let pinned = self.workspace.read(cx).docs().is_some_and(|d| d.repos.get(&page.repo).is_some_and(|f| f.iter().any(|f| f == folder)));
            let label = match (pinned, folder) {
                (true, _) => format!("Unpin {}/", folder),
                (false, "") => "Pin the repository's root".to_owned(),
                (false, _) => format!("Pin {}/", folder),
            };
            choices.push(Choice::new("pin", label));
        }
        let on_pick = move |view: &mut Self, pick: Pick, window: &mut Window, cx: &mut Context<Self>| {
            let Pick::Chose(id) = pick else {
                return;
            };
            // The menu closes first, so the next one opens centered where it was.
            match id.as_ref() {
                "new" => view.new_document(None, Some(at), window, cx),
                "move" => view.move_document(Some(at), window, cx),
                "delete" => view.delete_document(Some(at), window, cx),
                "pin" => {
                    if let Some(page) = &view.page {
                        let (repo, folder) = (page.repo.clone(), parent(&page.path).to_owned());
                        view.toggle_pin(&repo, &folder, cx);
                    }
                }
                _ => {}
            }
        };
        let menu = menu::open(choices, menu::Spec { kind: Kind::One, placeholder: "Document…", at: Some(at) }, on_pick, Self::close, window, cx);
        self.overlay = Some(menu);
        cx.notify();
    }

    /// A browsed folder's actions, at the click: a new document in it, and pinning it.
    fn open_folder_actions(&mut self, repo: RepoId, folder: String, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let mut choices = vec![Choice::new("new", "New document here…")];
        if self.can_pin(cx) {
            let pinned = self.workspace.read(cx).docs().is_some_and(|d| d.repos.get(&repo).is_some_and(|f| f.contains(&folder)));
            choices.push(Choice::new("pin", if pinned { "Unpin this folder" } else { "Pin this folder" }));
        }
        let on_pick = move |view: &mut Self, pick: Pick, window: &mut Window, cx: &mut Context<Self>| {
            let Pick::Chose(id) = pick else {
                return;
            };
            match id.as_ref() {
                "new" => view.new_document(Some((repo.clone(), folder.clone())), Some(at), window, cx),
                "pin" => view.toggle_pin(&repo, &folder, cx),
                _ => {}
            }
        };
        let menu = menu::open(choices, menu::Spec { kind: Kind::One, placeholder: "Folder…", at: Some(at) }, on_pick, Self::close, window, cx);
        self.overlay = Some(menu);
        cx.notify();
    }

    /// The switcher's menu, at the click: the published text, then each open pull request
    /// that has the file (D181).
    fn open_switcher(&mut self, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(page) = &self.page else {
            return;
        };
        let (repo, path, shown) = (page.repo.clone(), page.path.clone(), page.pr);
        let replica = &self.workspace.read(cx).replica;
        let mut choices = vec![Choice::new("published", "Published").hint("default branch").checked(shown.is_none())];
        let mut numbers: Vec<u64> = Vec::new();
        for pull in replica.doc_pulls(&repo, &path) {
            let n = pull.spec.number;
            numbers.push(n);
            let hint = if pull.spec.draft { "draft" } else { "open" };
            choices.push(Choice::new(format!("pr-{n}"), format!("#{n} {}", pull.spec.title)).hint(hint).checked(shown == Some(n)));
        }
        // A pull request that ended still lists while its page is open.
        if let Some(n) = shown.filter(|n| !numbers.contains(n)) {
            choices.push(Choice::new(format!("pr-{n}"), format!("#{n}")).checked(true));
        }
        let on_pick = move |view: &mut Self, pick: Pick, _: &mut Window, cx: &mut Context<Self>| {
            let Pick::Chose(id) = pick else {
                return;
            };
            let pr = id.strip_prefix("pr-").and_then(|n| n.parse().ok());
            if let Some(route) = view.route_to(&repo, &path, pr, cx) {
                navigate(route, cx);
            }
        };
        let menu = menu::open(choices, menu::Spec { kind: Kind::One, placeholder: "Show…", at: Some(at) }, on_pick, Self::close, window, cx);
        self.overlay = Some(menu);
        cx.notify();
    }

    /// Scrolls the page so the text at `offset` sits at the top, once it has been painted.
    fn apply_scroll(&mut self) {
        let Some(page) = &mut self.page else {
            return;
        };
        let Some(offset) = page.scroll_to else {
            return;
        };
        let editor = page.text.editor.as_ref().unwrap_or(&page.text.reader);
        let Some(at) = editor.point_of(offset) else {
            return;
        };
        let bounds = page.scroll.bounds();
        if bounds.size.height <= px(0.0) {
            return;
        }
        page.scroll_to = None;
        let current = page.scroll.offset();
        let delta = at.y - bounds.origin.y - px(24.0);
        page.scroll.set_offset(point(current.x, (current.y - delta).min(px(0.0))));
    }

    // Rendering.

    /// The pinned tree, slid open by `open` and as wide as the settings or a drag say, with
    /// the edge that resizes it.
    fn render_tree_column(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let settings = Settings::get(cx);
        let collapsed = settings.docs_tree_collapsed;
        let full = self.tree_drag.map_or(settings.docs_tree_width, |(_, _, w)| w);
        let open = self.tree_open.amount(!collapsed, window, cx);
        if open == 0.0 {
            return div().into_any_element();
        }
        let tree = self.render_tree(full, cx);
        div()
            .relative()
            .flex_none()
            .h_full()
            .w(px(full * open))
            .child(div().size_full().overflow_hidden().child(tree))
            .when(!collapsed, |column| {
                column.child(
                    div()
                        .id("docs-tree-edge")
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .right(px(-3.0))
                        .w(px(6.0))
                        .cursor_col_resize()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |view, e: &MouseDownEvent, _, cx| {
                                view.tree_drag = Some((full, f32::from(e.position.x), full));
                                cx.stop_propagation();
                            }),
                        ),
                )
            })
            .into_any_element()
    }

    fn render_tree(&self, width: f32, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        let w = self.workspace.read(cx);
        let replica = &w.replica;
        let Some(docs) = w.docs().cloned() else {
            return div().into_any_element();
        };
        let open_path = self.page.as_ref().map(|p| (p.repo.clone(), p.path.clone()));
        let mut col = div()
            .id("docs-tree")
            .flex_none()
            .w(px(width))
            .h_full()
            .overflow_y_scroll()
            .border_r_1()
            .border_color(theme.border_primary)
            .bg(theme.bg_secondary)
            .p(px(8.0))
            .flex()
            .flex_col()
            .gap(px(1.0))
            .child(group_heading("Pinned", cx));

        // Pinned: repos, then pinned folders, then documents by title (D139), then those only
        // open pull requests have (D180).
        let proposed = replica.pull_documents(&docs);
        let mut any = false;
        for (repo, folders) in &docs.repos {
            let Some(r) = replica.repos.get(repo) else { continue };
            let mut documents: Vec<&circular_types::Object<Document>> =
                replica.documents.values().filter(|d| &d.spec.repo == repo).collect();
            let proposed: Vec<&circular_client::PullDocument> = proposed.iter().filter(|d| &d.repo == repo).collect();
            let creating: Vec<&Pending> = self.pending.iter().filter(|p| matches!(p, Pending::Create { repo: r, .. } if r == repo)).collect();
            if documents.is_empty() && creating.is_empty() && proposed.is_empty() {
                continue;
            }
            any = true;
            col = col.child(tree_label(format!("{}/{}", r.spec.owner, r.spec.name), 0, cx));
            let mut folders = folders.clone();
            folders.sort();
            documents.sort_by_key(|d| d.spec.title.to_lowercase());
            for folder in folders {
                let inside = |path: &str| folder.is_empty() || path.starts_with(&format!("{folder}/"));
                let docs_here: Vec<_> = documents.iter().filter(|d| inside(&d.spec.path)).collect();
                let proposed_here: Vec<_> = proposed.iter().filter(|d| inside(&d.path)).collect();
                let new_here: Vec<_> = creating.iter().filter(|p| matches!(p, Pending::Create { folder: f, .. } if inside(&format!("{f}/x")))).collect();
                if docs_here.is_empty() && new_here.is_empty() && proposed_here.is_empty() {
                    continue;
                }
                let name = if folder.is_empty() { "/".to_owned() } else { format!("{folder}/") };
                col = col.child(tree_label(name, 1, cx));
                for d in docs_here {
                    let key = (repo.clone(), d.spec.path.clone());
                    let active = open_path.as_ref() == Some(&key);
                    let struck = self.deleted.contains(&key) || self.pending.iter().any(|p| matches!(p, Pending::Delete { repo: r, path } if r == repo && path == &d.spec.path));
                    let mark = draft_of(replica, repo, &d.spec.path).and_then(|doc| draft_mark(replica, doc, &theme));
                    let pulls: Vec<u64> = replica.doc_pulls(repo, &d.spec.path).iter().map(|p| p.spec.number).collect();
                    let route = self.route_to(repo, &d.spec.path, None, cx);
                    let id = SharedString::from(format!("pinned-{}", d.id));
                    col = col.child(
                        tree_row(id, 2, Icon::Outline, d.spec.title.clone(), active, cx)
                            .when(struck, |row| row.line_through().text_color(theme.text_tertiary))
                            .children(mark)
                            .children(pr_pill(&pulls, cx))
                            .on_click(move |_, _, cx| {
                                if let Some(route) = route.clone() {
                                    navigate(route, cx);
                                }
                            }),
                    );
                }
                for d in proposed_here {
                    let active = open_path.as_ref().is_some_and(|(r, p)| r == repo && p == &d.path);
                    let mark = draft_of(replica, repo, &d.path).and_then(|doc| draft_mark(replica, doc, &theme));
                    let route = self.route_to(repo, &d.path, d.pulls.first().copied(), cx);
                    let id = SharedString::from(format!("proposed-{repo}-{}", d.path));
                    col = col.child(
                        tree_row(id, 2, Icon::Outline, stem(&d.path).to_owned(), active, cx)
                            .children(mark)
                            .children(pr_pill(&d.pulls, cx))
                            .on_click(move |_, _, cx| {
                                if let Some(route) = route.clone() {
                                    navigate(route, cx);
                                }
                            }),
                    );
                }
                for p in new_here {
                    if let Pending::Create { title, .. } = p {
                        let id = SharedString::from(format!("creating-{title}"));
                        col = col.child(tree_row(id, 2, Icon::Outline, title.clone(), false, cx).text_color(theme.text_tertiary));
                    }
                }
            }
        }
        if !any {
            col = col.child(
                div()
                    .px(px(8.0))
                    .py(px(4.0))
                    .text_size(px(SMALL))
                    .text_color(theme.text_tertiary)
                    .child("Nothing is pinned yet. Pin a folder from Browse."),
            );
        }

        // Browse: each docs repo, a folder at a time (D139).
        col = col.child(div().h(px(12.0))).child(group_heading("Browse", cx));
        let mut repos: Vec<(&RepoId, String, String)> = docs
            .repos
            .keys()
            .filter_map(|id| replica.repos.get(id).map(|r| (id, r.spec.owner.clone(), r.spec.name.clone())))
            .collect();
        repos.sort_by(|a, b| (&a.1, &a.2).cmp(&(&b.1, &b.2)));
        for (repo, owner, name) in repos {
            col = self.browse(col, repo, &format!("{owner}/{name}"), "", 0, &docs, open_path.as_ref(), cx);
        }
        col.into_any_element()
    }

    /// The browser's row for `folder` of `repo` and, while it is open, its entries.
    #[allow(clippy::too_many_arguments)]
    fn browse(
        &self,
        mut col: gpui::Stateful<gpui::Div>,
        repo: &RepoId,
        label: &str,
        folder: &str,
        depth: usize,
        docs: &DocsConfig,
        open_path: Option<&(RepoId, String)>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let theme = theme(cx);
        let key = (repo.clone(), folder.to_owned());
        let open = self.open.contains(&key);
        let pinned = docs.repos.get(repo).is_some_and(|f| f.iter().any(|f| f == folder));
        let id = SharedString::from(format!("browse-{repo}-{folder}"));
        let toggle = key.clone();
        let actions = key.clone();
        let icon = if open { Icon::ChevronDown } else { Icon::ChevronRight };
        col = col.child(
            tree_row(id, depth, icon, label.to_owned(), false, cx)
                .when(pinned, |row| row.child(div().flex_none().text_size(px(SMALL)).text_color(theme.text_tertiary).child("Pinned")))
                .on_click(cx.listener(move |view, _, _, cx| {
                    if !view.open.remove(&toggle) {
                        view.open.insert(toggle.clone());
                        view.load(&toggle.0, &toggle.1, cx);
                    }
                    cx.notify();
                }))
                .on_mouse_down(
                    gpui::MouseButton::Right,
                    cx.listener(move |view, e: &gpui::MouseDownEvent, window, cx| {
                        view.open_folder_actions(actions.0.clone(), actions.1.clone(), e.position, window, cx);
                    }),
                ),
        );
        if !open {
            return col;
        }
        match self.listings.get(&key) {
            None | Some(Listing::Loading) => col.child(tree_note("Loading…", depth + 1, cx)),
            Some(Listing::Failed(e)) => col.child(tree_note(e, depth + 1, cx)),
            Some(Listing::Read(entries)) => {
                for entry in entries {
                    col = match entry.kind {
                        EntryKind::Folder => self.browse(col, repo, &entry.name, &entry.path, depth + 1, docs, open_path, cx),
                        EntryKind::Markdown => {
                            let active = open_path.is_some_and(|(r, p)| r == repo && p == &entry.path);
                            let route = self.route_to(repo, &entry.path, None, cx);
                            let id = SharedString::from(format!("browse-{repo}-{}", entry.path));
                            col.child(tree_row(id, depth + 1, Icon::Outline, entry.name.clone(), active, cx).on_click(move |_, _, cx| {
                                if let Some(route) = route.clone() {
                                    navigate(route, cx);
                                }
                            }))
                        }
                        EntryKind::File => {
                            // Other files open on GitHub.
                            let r = self.workspace.read(cx).replica.repos.get(repo);
                            let url = r.map(|r| tree_url(crate::session::Session::github_url(cx), &r.spec.owner, &r.spec.name, &entry.path));
                            let id = SharedString::from(format!("browse-{repo}-{}", entry.path));
                            col.child(
                                tree_row(id, depth + 1, Icon::Entity, entry.name.clone(), false, cx)
                                    .text_color(theme.text_tertiary)
                                    .on_click(move |_, _, _| {
                                        if let Some(url) = &url {
                                            platform::open_tab(url);
                                        }
                                    }),
                            )
                        }
                    };
                }
                if entries.is_empty() {
                    col = col.child(tree_note("Empty", depth + 1, cx));
                }
                col
            }
        }
    }

    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        let w = self.workspace.read(cx);
        let collapsed = Settings::get(cx).docs_tree_collapsed;
        let toggle = icon_action("toggle-docs-tree", Icon::LeftSideBar, if collapsed { "Show the tree" } else { "Hide the tree" }, cx)
            .on_click(|_, _, cx| Settings::update(cx, |s| s.docs_tree_collapsed = !s.docs_tree_collapsed));
        let Some(at) = &self.at else {
            let title = div().flex().flex_row().items_center().gap(px(6.0)).child(toggle).child("Docs");
            return page_bar(title, Vec::new(), cx).into_any_element();
        };
        // The path, each folder a link to it.
        let mut crumbs: Vec<AnyElement> = Vec::new();
        let mut walked = String::new();
        let parts: Vec<&str> = std::iter::once("").chain(at.path.split('/').filter(|p| !p.is_empty())).collect();
        for (ix, part) in parts.iter().enumerate() {
            walked = join(&walked, part);
            let last = ix + 1 == parts.len();
            let label = if part.is_empty() { format!("{}/{}", at.owner, at.repo) } else { (*part).to_owned() };
            let to = DocPath { path: walked.clone(), pr: None, ..at.clone() };
            let ws = self.slug.clone();
            if ix > 0 {
                crumbs.push(div().flex_none().text_color(theme.text_tertiary).child("/").into_any_element());
            }
            crumbs.push(
                div()
                    .id(("crumb", ix))
                    .flex_none()
                    .text_color(if last { theme.text_primary } else { theme.text_secondary })
                    .when(!last, |c| {
                        c.cursor_pointer()
                            .hover(|s| s.text_color(theme.text_primary))
                            .on_click(move |_, _, cx| navigate(Route::Docs { ws: ws.clone(), at: Some(to.clone()) }, cx))
                    })
                    .child(label)
                    .into_any_element(),
            );
        }
        let title = div().flex().flex_row().items_center().gap(px(6.0)).min_w_0().text_size(px(TEXT)).child(toggle).children(crumbs);
        let mut controls: Vec<AnyElement> = Vec::new();
        if let Some(page) = &self.page {
            let participants = page.text.participants(cx);
            controls.push(
                div()
                    .flex_none()
                    .flex()
                    .flex_row()
                    .gap(px(4.0))
                    .children(participants.into_iter().enumerate().map(|(ix, (login, url, color, editing))| {
                        let tip = SharedString::from(format!("{login}, {}", if editing { "editing" } else { "viewing" }));
                        div()
                            .id(("participant", ix))
                            .p(px(1.0))
                            .rounded(px(CONTROL_RADIUS))
                            .border_1()
                            .border_color(if editing { color } else { gpui::transparent_black() })
                            .tooltip(move |_, cx| TooltipText::build(tip.clone(), cx))
                            .child(Avatar::new(login).url(url).size(18.0))
                    }))
                    .into_any_element(),
            );
            // The pull request shown: its state, which opens its page there (D182).
            let repo = w.replica.repos.get(&page.repo);
            let shown = page.pr.and_then(|n| w.replica.pull_numbered(&page.repo, n));
            if let (Some(pull), Some(r)) = (shown, repo) {
                let (text, tone) = pull_status(&pull.spec);
                let route = Route::Pull {
                    ws: self.slug.clone(),
                    pull: IssuePath { owner: r.spec.owner.clone(), repo: r.spec.name.clone(), number: pull.spec.number },
                    view: PullView::Overview,
                };
                controls.push(
                    header_link("review", text, cx)
                        .when_some(tone, |l, tone| l.text_color(theme.state_color(tone)))
                        .on_click(move |_, _, cx| navigate(route.clone(), cx))
                        .into_any_element(),
                );
            }
            // The switcher between the published text and each open pull request's (D181).
            let pulls = w.replica.doc_pulls(&page.repo, &page.path).len();
            if pulls > 0 || page.pr.is_some() {
                let label = match page.pr {
                    Some(n) => format!("#{n} ▾"),
                    None if pulls == 1 => "1 open PR ▾".to_owned(),
                    None => format!("{pulls} open PRs ▾"),
                };
                controls.push(
                    header_link("doc-pulls", label, cx)
                        .on_click(cx.listener(|view, e: &gpui::ClickEvent, window, cx| view.open_switcher(e.position(), window, cx)))
                        .into_any_element(),
                );
            }
            let readable = page.read.as_ref().is_some_and(|r| r.as_ref().is_ok_and(|r| r.read_only.is_none()));
            if readable {
                let opening = self.opening.as_ref().is_some_and(|(r, p)| r == &page.repo && p == &page.path);
                let label = if opening { "Opening a pull request…" } else { "Edit" };
                controls.push(
                    header_link("edit-doc", label.to_owned(), cx)
                        .when(page.editing || opening, |l| l.text_color(theme.text_tertiary))
                        .on_click(cx.listener(|view, e: &gpui::ClickEvent, window, cx| {
                            view.begin_edit(None, Some(e.position()), window, cx);
                        }))
                        .into_any_element(),
                );
            }
            let url = w.replica.repos.get(&page.repo).map(|r| blob_url(crate::session::Session::github_url(cx), &r.spec.owner, &r.spec.name, &self.branch(cx), &page.path));
            let dirty = page.text.doc(cx).is_some_and(|d| d.spec.dirty());
            controls.push(
                header_link("open-github", "GitHub".to_owned(), cx)
                    .when(dirty, |link| link.tooltip(|_, cx| TooltipText::build("Unsaved changes aren't on GitHub yet".into(), cx)))
                    .on_click(move |_, _, _| {
                        if let Some(url) = &url {
                            platform::open_tab(url);
                        }
                    })
                    .into_any_element(),
            );
            controls.push(
                icon_action("doc-actions", Icon::VerticalChevrons, "Document actions", cx)
                    .on_click(cx.listener(|view, e: &gpui::ClickEvent, window, cx| view.open_actions(e.position(), window, cx)))
                    .into_any_element(),
            );
            let collapsed = Settings::get(cx).properties_collapsed;
            controls.push(
                icon_action("toggle-outline", Icon::RightSideBar, if collapsed { "Show the outline" } else { "Hide the outline" }, cx)
                    .on_click(|_, _, cx| Settings::update(cx, |s| s.properties_collapsed = !s.properties_collapsed))
                    .into_any_element(),
            );
        } else if let Some((repo, folder)) = self.folder(cx) {
            controls.push(
                header_link("new-document", "New document".to_owned(), cx)
                    .on_click(cx.listener(move |view, e: &gpui::ClickEvent, window, cx| {
                        view.new_document(Some((repo.clone(), folder.clone())), Some(e.position()), window, cx);
                    }))
                    .into_any_element(),
            );
        }
        page_bar(title, controls, cx).into_any_element()
    }

    /// A folder's page: its entries, as the browser lists them.
    fn render_folder(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        let Some((repo, folder)) = self.folder(cx) else {
            return crate::views::message("That repository isn't one of this workspace's docs repositories.", cx);
        };
        let rows: Vec<AnyElement> = match self.listings.get(&(repo.clone(), folder.clone())) {
            None | Some(Listing::Loading) => vec![div().text_color(theme.text_tertiary).child("Loading…").into_any_element()],
            Some(Listing::Failed(e)) => vec![div().text_color(theme.state_color(StateTone::Failure)).child(e.clone()).into_any_element()],
            Some(Listing::Read(entries)) if entries.is_empty() => {
                vec![div().text_color(theme.text_tertiary).child("This folder is empty.").into_any_element()]
            }
            Some(Listing::Read(entries)) => entries
                .iter()
                .map(|entry| {
                    let id = SharedString::from(format!("entry-{}", entry.path));
                    let (icon, muted) = match entry.kind {
                        EntryKind::Folder => (Icon::Folder, false),
                        EntryKind::Markdown => (Icon::Outline, false),
                        EntryKind::File => (Icon::Entity, true),
                    };
                    let route = self.route_to(&repo, &entry.path, None, cx);
                    let url = self.workspace.read(cx).replica.repos.get(&repo).map(|r| tree_url(crate::session::Session::github_url(cx), &r.spec.owner, &r.spec.name, &entry.path));
                    let kind = entry.kind;
                    tree_row(id, 0, icon, entry.name.clone(), false, cx)
                        .when(muted, |r| r.text_color(theme.text_tertiary))
                        .on_click(move |_, _, cx| match (kind, &route, &url) {
                            (EntryKind::File, _, Some(url)) => platform::open_tab(url),
                            (_, Some(route), _) => navigate(route.clone(), cx),
                            _ => {}
                        })
                        .into_any_element()
                })
                .collect(),
        };
        div()
            .id("docs-folder")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .items_center()
            .child(div().w_full().max_w(px(760.0)).px(px(48.0)).py(px(28.0)).flex().flex_col().gap(px(1.0)).children(rows))
            .into_any_element()
    }

    fn render_page(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        let shown = self.text(cx);
        let docs = self.workspace.read(cx).docs().cloned();
        let can_pin = self.can_pin(cx);
        let Some(page) = &mut self.page else {
            return div().into_any_element();
        };
        page.text.prepare(shown.as_deref(), cx);
        let (repo, path) = (page.repo.clone(), page.path.clone());
        let pinned = docs.as_ref().is_some_and(|d| d.pinned(&repo, &path));
        let notes: Vec<AnyElement> = match &page.read {
            Some(Ok(read)) => {
                let mut notes = Vec::new();
                if let Some(why) = read.read_only {
                    let why = match why {
                        circular_types::document::ReadOnly::Binary => "This file isn't text, so it can't be edited here.",
                        circular_types::document::ReadOnly::TooLarge => "This file is too large to edit here.",
                    };
                    notes.push(note(why, cx));
                }
                if !pinned {
                    let folder = parent(&path).to_owned();
                    let pin = can_pin.then(|| {
                        let (repo, folder) = (repo.clone(), folder.clone());
                        div()
                            .id("pin-folder")
                            .flex_none()
                            .text_color(theme.text_secondary)
                            .cursor_pointer()
                            .hover(|s| s.text_color(theme.text_primary))
                            .on_click(cx.listener(move |view, _, _, cx| view.toggle_pin(&repo, &folder, cx)))
                            .child("Pin folder")
                    });
                    notes.push(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(8.0))
                            .child(note("This file isn't in a pinned folder, so it isn't searched or listed.", cx))
                            .children(pin)
                            .into_any_element(),
                    );
                }
                notes
            }
            Some(Err(e)) => vec![div().text_color(theme.state_color(StateTone::Failure)).child(format!("Couldn't read the file: {e}")).into_any_element()],
            None => vec![div().text_color(theme.text_tertiary).child("Loading…").into_any_element()],
        };
        let page = self.page.as_ref().expect("checked above");
        let body = if page.read.as_ref().is_some_and(|r| r.is_ok()) {
            let view = cx.entity().downgrade();
            let text = page.text.element(&page.edit_focus, view.clone(), move |offset, event, window, cx| {
                let clicks = event.click_count;
                let _ = view.update(cx, |view, cx| view.press(offset, clicks, window, cx));
            });
            if page.editing {
                release_outside(div(), &page.edit_focus)
                    .id("doc-editor")
                    .cursor_text()
                    .track_focus(&page.edit_focus)
                    .on_key_down(cx.listener(Self::on_edit_key))
                    .child(text)
                    .into_any_element()
            } else {
                div().id("doc-text").child(text).into_any_element()
            }
        } else {
            div().into_any_element()
        };
        let content = div().w_full().max_w(px(760.0)).px(px(48.0)).py(px(28.0)).flex().flex_col().gap(px(12.0)).children(notes).child(body);
        let main = div()
            .id("doc-main")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .track_scroll(&page.scroll)
            .flex()
            .flex_col()
            .items_center()
            .child(content);
        let collapsed = Settings::get(cx).properties_collapsed;
        let open = self.outline.amount(!collapsed, window, cx);
        let outline = (open > 0.0).then(|| {
            let inner = self.render_outline(shown.as_deref().unwrap_or_default(), &repo, &path, cx);
            div().flex_none().h_full().w(px(OUTLINE_WIDTH * open)).overflow_hidden().child(inner)
        });
        div().flex_1().min_w_0().h_full().flex().flex_row().child(main).children(outline).into_any_element()
    }

    /// The outline: the headings, which scroll the page to themselves, then the issues the
    /// text references (D141).
    fn render_outline(&self, text: &str, repo: &RepoId, path: &str, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        let headings = Heading::all(text);
        let github = crate::session::Session::github_url(cx);
        let host = github.split_once("://").map_or(github, |(_, h)| h).to_owned();
        let replica = &self.workspace.read(cx).replica;
        let mut issues: Vec<IssueId> = Vec::new();
        for r in Reference::all(text, path, &host) {
            let Reference::Issue { repo: named, number } = r else { continue };
            let in_repo = match &named {
                Some((owner, name)) => repo_id(replica, owner, name),
                None => Some(repo.clone()),
            };
            if let Some(id) = in_repo.and_then(|repo| find_issue(replica, &repo, number))
                && !issues.contains(&id)
            {
                issues.push(id);
            }
        }
        let top = headings.iter().map(|h| h.level).min().unwrap_or(1);
        let mut col = div()
            .id("doc-outline")
            .w(px(OUTLINE_WIDTH))
            .flex_none()
            .h_full()
            .overflow_y_scroll()
            .border_l_1()
            .border_color(theme.border_primary)
            .bg(theme.bg_secondary)
            .p(px(12.0))
            .flex()
            .flex_col()
            .gap(px(1.0))
            .child(group_heading("Outline", cx));
        if headings.is_empty() {
            col = col.child(tree_note("No headings", 0, cx));
        }
        for (ix, h) in headings.into_iter().enumerate() {
            let offset = h.offset;
            let depth = usize::from(h.level.saturating_sub(top));
            col = col.child(
                tree_row(("heading", ix), depth, Icon::Dot, h.text, false, cx)
                    .on_click(cx.listener(move |view, _, _, cx| view.scroll_to(offset, cx))),
            );
        }
        if !issues.is_empty() {
            col = col.child(div().h(px(12.0))).child(group_heading("Linked issues", cx));
            for (ix, id) in issues.into_iter().enumerate() {
                let Some(issue) = replica.issues.get(&id) else { continue };
                let route = issue_route(&self.slug, replica, &id);
                let key = issue_path(replica, &id).map(|p| format!("{}#{}", p.repo, p.number));
                col = col.child(
                    tree_row(("linked", ix), 0, Icon::Dot, issue.spec.title.clone(), false, cx)
                        .children(key.map(|k| div().flex_none().text_size(px(SMALL)).text_color(theme.text_tertiary).child(k)))
                        .on_click(move |_, _, cx| {
                            if let Some(route) = route.clone() {
                                navigate(route, cx);
                            }
                        }),
                );
            }
        }
        col.into_any_element()
    }

    fn render_body(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let w = self.workspace.read(cx);
        if w.docs().is_none() {
            let off = "Documents are off for this workspace. Turn them on in the workspace's settings.";
            return crate::views::message(off, cx);
        }
        match &self.at {
            None => crate::views::message("Open a document from the pinned tree, or browse a repository.", cx),
            Some(at) if at.is_file() => self.render_page(window, cx),
            Some(_) => self.render_folder(cx),
        }
    }
}

impl TextFieldHost for DocsView {
    fn text_field(&mut self) -> Option<&mut TextField> {
        self.page.as_mut()?.text.editor.as_mut().map(|e| &mut e.field)
    }

    fn text_field_changed(&mut self, cx: &mut Context<Self>) {
        if let Some(page) = &mut self.page {
            page.text.send_edits(cx);
        }
        cx.notify();
    }
}

impl Render for DocsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // An edit ends when the editor loses focus, keeping what was typed.
        if let Some(page) = &mut self.page
            && page.editing
            && page.blur.is_none()
        {
            page.edit_focus.focus(window, cx);
            page.blur = Some(cx.on_blur(&page.edit_focus, window, |view, window, cx| view.stop_editing(window, cx)));
        }
        self.apply_scroll();
        if self.page.as_ref().is_some_and(|p| p.scroll_to.is_some()) {
            // The text lays out this frame; scroll on the next.
            cx.on_next_frame(window, |view, _, cx| {
                view.apply_scroll();
                cx.notify();
            });
        }
        let header = self.render_header(cx);
        let tree = self.render_tree_column(window, cx);
        let body = self.render_body(window, cx);
        let pill = self.page.as_ref().and_then(|page| {
            let view = cx.entity().downgrade();
            page.text.draft_pill(
                move |cx| {
                    let _ = view.update(cx, |view, cx| view.save(cx));
                },
                cx,
            )
        });
        let overlay = self.overlay.clone().map(IntoElement::into_any_element);
        div()
            .relative()
            .size_full()
            .flex()
            .flex_row()
            .on_mouse_move(cx.listener(|view, e: &MouseMoveEvent, _, cx| {
                if let Some((width, from, _)) = view.tree_drag {
                    let now = (width + f32::from(e.position.x) - from).clamp(*DOCS_TREE_WIDTH.start(), *DOCS_TREE_WIDTH.end());
                    view.tree_drag = Some((width, from, now));
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|view, _, _, cx| {
                    if let Some((_, _, width)) = view.tree_drag.take() {
                        Settings::update(cx, |s| s.docs_tree_width = width);
                    }
                }),
            )
            .child(tree)
            .child(div().flex_1().min_w_0().h_full().flex().flex_col().child(header).child(div().flex_1().min_h_0().flex().flex_row().child(body)))
            .children(pill)
            .children(overlay)
    }
}

/// What a prompt does with the text typed.
type Submit = Rc<dyn Fn(String, &mut App)>;

/// An Inspector row that asks for text: typing offers one row, `action` and the text, which
/// hands it to `submit`.
struct Prompt {
    header: HeaderRow,
    action: &'static str,
    submit: Submit,
}

impl InspectorRow for Prompt {
    fn label(&self) -> &str {
        self.header.label()
    }

    fn is_header(&self) -> bool {
        true
    }

    fn render_row(&self, row_ix: usize, selected: bool, window: &mut Window, cx: &mut App) -> AnyElement {
        self.header.render_row(row_ix, selected, window, cx)
    }

    fn activate(&mut self, _window: &mut Window, _cx: &mut App) -> RowAction {
        RowAction::Handled
    }

    #[expect(clippy::arc_with_non_send_sync, reason = "CommandRow takes an Arc, on gpui's one thread")]
    fn query_rows(&self, query: &str, _cursor: usize, _cx: &mut App) -> Option<Vec<Box<dyn InspectorRow>>> {
        let text = query.trim().to_owned();
        if text.is_empty() {
            return None;
        }
        let submit = self.submit.clone();
        let label = format!("{} “{text}”", self.action);
        let row = CommandRow::new(
            label,
            Arc::new(move |window: &mut Window, cx: &mut App| {
                let (submit, text) = (submit.clone(), text.clone());
                // After the Inspector closes, so the page it opens takes the focus.
                window.defer(cx, move |_, cx| submit(text, cx));
            }),
        );
        Some(vec![Box::new(HeaderRow::new(self.header.label().to_owned())), Box::new(row)])
    }
}

/// What a document's pull request says in its header (plan 14 §6.1, D182), and its tone when
/// it is a problem or done.
fn pull_status(p: &PullHead) -> (String, Option<StateTone>) {
    let n = p.number;
    let failing = p.checks.as_ref().is_some_and(|c| c.state == CheckState::Failing);
    match p.state {
        PullState::Merged => (format!("Merged in #{n}"), Some(StateTone::Success)),
        PullState::Closed => (format!("#{n} was closed"), None),
        PullState::Open if p.mergeable == Mergeable::Conflicting => ("Has conflicts".to_owned(), Some(StateTone::Failure)),
        PullState::Open if failing => ("Checks failing".to_owned(), Some(StateTone::Failure)),
        PullState::Open if p.review_decision == Some(ReviewDecision::Approved) => ("Approved".to_owned(), Some(StateTone::Success)),
        PullState::Open if p.draft => (format!("Draft PR #{n}"), None),
        PullState::Open => (format!("In review #{n}"), None),
    }
}

/// A file's name without its folder or extension: how a document only a pull request has
/// is listed before it is mirrored.
fn stem(path: &str) -> &str {
    let name = file_name(path);
    name.rsplit_once('.').map_or(name, |(stem, _)| stem)
}

/// A live draft of `path` in `repo` with unsaved edits, on whichever branch.
fn draft_of<'a>(replica: &'a Replica, repo: &RepoId, path: &str) -> Option<&'a circular_types::Object<circular_types::live::Doc>> {
    replica.docs.values().find(|d| d.spec.dirty() && matches!(&d.spec.target, Target::RepoFile { repo: r, path: p, .. } if r == repo && p == path))
}

/// The id of `owner/name` among the replica's repos.
fn repo_id(replica: &Replica, owner: &str, name: &str) -> Option<RepoId> {
    replica
        .repos
        .values()
        .find(|r| r.spec.owner.eq_ignore_ascii_case(owner) && r.spec.name.eq_ignore_ascii_case(name))
        .map(|r| r.id.clone())
}

/// The issue numbered `number` in `repo`, if the replica holds it.
fn find_issue(replica: &Replica, repo: &RepoId, number: u64) -> Option<IssueId> {
    replica.issues.values().find(|i| &i.spec.repo == repo && i.spec.number == number).map(|i| i.id.clone())
}

/// The route to a mirrored document.
pub fn document_route(slug: &Slug, replica: &Replica, id: &DocumentId) -> Option<Route> {
    let d = replica.documents.get(id)?;
    let r = replica.repos.get(&d.spec.repo)?;
    let at = DocPath { owner: r.spec.owner.clone(), repo: r.spec.name.clone(), path: d.spec.path.clone(), pr: None };
    Some(Route::Docs { ws: slug.clone(), at: Some(at) })
}

/// The folder `path` is in; empty for the repo's root.
fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(folder, _)| folder)
}

fn file_name(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

fn join(folder: &str, name: &str) -> String {
    match (folder, name) {
        ("", n) => n.to_owned(),
        (f, "") => f.to_owned(),
        (f, n) => format!("{f}/{n}"),
    }
}

/// GitHub's anchor for a heading: lowercase, spaces as hyphens, punctuation dropped.
fn anchor_of(heading: &str) -> String {
    heading
        .trim()
        .to_lowercase()
        .chars()
        .filter_map(|c| match c {
            ' ' => Some('-'),
            c if c.is_alphanumeric() || c == '-' || c == '_' => Some(c),
            _ => None,
        })
        .collect()
}

fn encode_path(path: &str) -> String {
    path.split('/').map(|p| url::form_urlencoded::byte_serialize(p.as_bytes()).collect::<String>().replace('+', "%20")).collect::<Vec<_>>().join("/")
}

/// A file on GitHub, whose web origin is `github`, as `branch` holds it.
fn blob_url(github: &str, owner: &str, name: &str, branch: &str, path: &str) -> String {
    let branch = if branch.is_empty() { "HEAD" } else { branch };
    format!("{github}/{owner}/{name}/blob/{}/{}", encode_path(branch), encode_path(path))
}

/// A file on GitHub on the default branch.
fn tree_url(github: &str, owner: &str, name: &str, path: &str) -> String {
    blob_url(github, owner, name, "", path)
}

// Shared pieces of the tree and outline.

fn group_heading(text: &'static str, cx: &App) -> gpui::Div {
    let theme = theme(cx);
    div().px(px(8.0)).pt(px(4.0)).pb(px(2.0)).text_size(px(SMALL)).text_color(theme.text_tertiary).child(text)
}

fn tree_label(text: String, depth: usize, cx: &App) -> gpui::Div {
    let theme = theme(cx);
    div()
        .pl(px(8.0 + 12.0 * depth as f32))
        .pr(px(8.0))
        .h(px(24.0))
        .flex()
        .items_center()
        .text_size(px(SMALL))
        .text_color(theme.text_secondary)
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis()
        .child(text)
}

fn tree_note(text: &str, depth: usize, cx: &App) -> gpui::Div {
    let theme = theme(cx);
    div()
        .pl(px(8.0 + 12.0 * depth as f32))
        .h(px(24.0))
        .flex()
        .items_center()
        .text_size(px(SMALL))
        .text_color(theme.text_tertiary)
        .child(text.to_owned())
}

fn tree_row(id: impl Into<gpui::ElementId>, depth: usize, icon: Icon, label: String, active: bool, cx: &App) -> gpui::Stateful<gpui::Div> {
    let theme = theme(cx);
    div()
        .id(id)
        .pl(px(8.0 + 12.0 * depth as f32))
        .pr(px(6.0))
        .h(px(26.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .rounded(px(CONTROL_RADIUS))
        .text_color(theme.text_primary)
        .cursor_pointer()
        .when(active, |row| row.bg(theme.selection_bg))
        .hover(|s| s.bg(theme.selection_bg))
        .child(div().flex_none().child(icon.svg(12.0, theme.text_tertiary)))
        .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(label))
}

/// The open pull requests a document is in, as a small pill: `In #12`, or how many.
fn pr_pill(numbers: &[u64], cx: &App) -> Option<AnyElement> {
    let text = match numbers {
        [] => return None,
        [n] => format!("In #{n}"),
        many => format!("In {} PRs", many.len()),
    };
    let theme = theme(cx);
    Some(
        div()
            .flex_none()
            .px(px(4.0))
            .rounded(px(metor_gpui::row::PILL_RADIUS))
            .border_1()
            .border_color(theme.border_primary)
            .text_size(px(SMALL))
            .text_color(theme.text_secondary)
            .child(text)
            .into_any_element(),
    )
}

fn header_link(id: &'static str, text: String, cx: &App) -> gpui::Stateful<gpui::Div> {
    let theme = theme(cx);
    div()
        .id(id)
        .flex_none()
        .px(px(8.0))
        .h(px(22.0))
        .flex()
        .items_center()
        .rounded(px(CONTROL_RADIUS))
        .text_size(px(SMALL))
        .text_color(theme.text_secondary)
        .cursor_pointer()
        .hover(|s| s.bg(theme.selection_bg).text_color(theme.text_primary))
        .child(text)
}

fn note(text: &str, cx: &App) -> AnyElement {
    let theme = theme(cx);
    div().text_size(px(SMALL)).text_color(theme.text_tertiary).child(text.to_owned()).into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_split_and_join() {
        assert_eq!(parent("docs/design/a.md"), "docs/design");
        assert_eq!(parent("a.md"), "");
        assert_eq!(file_name("docs/a.md"), "a.md");
        assert_eq!(join("", "docs"), "docs");
        assert_eq!(join("docs", "a.md"), "docs/a.md");
    }

    #[test]
    fn anchors_follow_github() {
        assert_eq!(anchor_of("Sync & the Queue"), "sync--the-queue");
        assert_eq!(anchor_of("Plan 14: Docs"), "plan-14-docs");
    }

    #[test]
    fn blob_urls_encode_each_part() {
        assert_eq!(
            blob_url("https://github.com", "o", "r", "circular/docs/a", "docs/design notes.md"),
            "https://github.com/o/r/blob/circular/docs/a/docs/design%20notes.md"
        );
        assert_eq!(tree_url("https://ghe.example", "o", "r", "x.png"), "https://ghe.example/o/r/blob/HEAD/x.png");
    }

    #[test]
    fn pull_requests_read_as_the_plan_says() {
        let mut p: PullHead = serde_json::from_value(serde_json::json!({
            "repo": "R_1", "number": 12, "title": "Docs: Sync", "state": "open", "draft": true,
            "author": "u", "assignees": [], "labels": [],
            "base": {"name": "main", "oid": "b"}, "head": {"name": "circular/docs/a", "oid": "h"},
            "revisions": 1, "changed_files": 1, "additions": 1, "deletions": 0,
            "mergeable": "mergeable", "requests": [], "latest_reviews": [],
            "threads": {"total": 0, "unresolved": 0}, "closes": [], "comment_count": 0,
            "github_created_at": "2026-01-01T00:00:00Z", "github_updated_at": "2026-01-01T00:00:00Z"
        }))
        .expect("a pull head");
        assert_eq!(pull_status(&p).0, "Draft PR #12");
        p.draft = false;
        assert_eq!(pull_status(&p).0, "In review #12");
        p.review_decision = Some(ReviewDecision::Approved);
        assert_eq!(pull_status(&p).0, "Approved");
        p.checks = Some(circular_types::pull::CheckSummary { state: CheckState::Failing, total: 1, failing: 1, pending: 0, required_failing: 0 });
        assert_eq!(pull_status(&p).0, "Checks failing");
        p.mergeable = Mergeable::Conflicting;
        assert_eq!(pull_status(&p).0, "Has conflicts");
        p.state = PullState::Merged;
        assert_eq!(pull_status(&p).0, "Merged in #12");
        p.state = PullState::Closed;
        assert_eq!(pull_status(&p).0, "#12 was closed");
    }

    #[test]
    fn pills_count_pull_requests() {
        assert_eq!(stem("docs/design/sync.md"), "sync");
        assert_eq!(stem("README"), "README");
    }
}
