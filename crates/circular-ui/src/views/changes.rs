//! A pull request's Changes (plan 17 §5): the revision strip and display controls, the file
//! tree, and the diff of every file in one scroll.
//!
//! Rows draw as soon as they can. Headers come from the revision at once; a file's blobs are
//! read by the batch route, files near the view first; its diff is computed when both sides
//! are in, and its highlighting after that, each in slices of the foreground executor short
//! enough that wasm's one thread keeps drawing (§5.8). Comments are read-only here: threads
//! sit in place as cards (§5.7), and writing them comes in phase C.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

use chrono::Utc;
use circular_types::api::BlobText;
use circular_types::diff::{
    self as cdiff, COLLAPSE_LINES, DiffOptions, DiffRows, FileDiff, Fold, Interdiff, InterdiffMode, LineDiff, Moved, Row,
    Side, Text, Whitespace,
};
use circular_types::pull::{PullRevision, ReviewThread, ThreadSubject};
use circular_types::{PullId, RepoId, Slug, ThreadId, UserId};
use gpui::{
    AnyElement, App, AppContext, ClipboardItem, Context, Entity, EntityId, FocusHandle, Focusable, Hsla, IntoElement,
    KeyDownEvent, Pixels, Point, Render, SharedString, Subscription, Task, Window, div, prelude::*, px,
};
use metor_gpui::diff::{DiffMode, DiffRow, FindMatch};
use metor_gpui::markdown::syntax::Spans;
use metor_gpui::path_tree::TreeItem;
use metor_gpui::{
    Avatar, CONTROL_HEIGHT, DiffDelegate, DiffEvent, DiffView, Editor, FindBar, FindEvent, Icon, Inspector, LinkHandler,
    PathTree, PathTreeDelegate, PathTreeEvent, RangeChip, RangeStrip, StateTone, TextField, TextFieldHost, Toasts,
    TooltipText, theme,
};

use crate::app::{History, navigate_with};
use crate::keys::{self, Action};
use crate::platform;
use crate::review::{self, changes as core};
use crate::review::changes::{Body, BlobRef, FileInput, NoticeAction, RangeFile, RevRange, RowRef, Shown, SideText, Sides};
use crate::route::{ChangesAt, LineAt, PullView, Rev};
use crate::settings::Settings;
use crate::views::common::{PROSE, SMALL, TEXT, hold_key, icon_action, selector};
use crate::views::menu::{self, Choice, Kind, Pick};
use crate::workspace::WorkspaceState;

/// The file tree's width.
const TREE_WIDTH: f32 = 260.0;
/// The toolbar's height.
const TOOLBAR_HEIGHT: f32 = 36.0;
/// How long one slice of diffing or highlighting may run before the view draws (§5.8).
const SLICE: Duration = Duration::from_millis(8);
/// Blobs asked for at a time once the files on screen have theirs.
const BATCH: usize = 50;
/// Files counted as on screen around the one at the top, for the first batch and for
/// highlighting.
const NEAR: usize = 8;
/// The whitespace modes in the selector's order.
const WHITESPACE: [Whitespace; 3] = [Whitespace::Exact, Whitespace::IgnoreChange, Whitespace::IgnoreAll];

/// A blob as read.
struct Blob {
    /// `None` when binary, over the read limit, or missing.
    text: Option<Rc<str>>,
    missing: bool,
    /// Lines in the text.
    lines: usize,
}

enum BlobState {
    Pending,
    Ready(Rc<Blob>),
    Failed(String),
}

/// One side's blob, as far as it has come.
enum SideState {
    Ready(Rc<str>, usize),
    Waiting,
    /// Binary, or too large to read as text.
    Binary,
    Failed(String),
}

/// A file's diff, computed once per pair of blobs and whitespace mode.
struct Computed {
    old: Rc<str>,
    new: Rc<str>,
    diff: FileDiff,
    /// The blobs whose highlighting each side borrows; `None` draws plain, as the left side
    /// of a rebased interdiff, which no blob holds.
    old_key: Option<String>,
    new_key: Option<String>,
    empty: Option<&'static str>,
}

/// A computed diff as a file shows it: its rows expand as the reviewer asks.
struct FileState {
    computed: Rc<Computed>,
    rows: DiffRows,
    highlighted: bool,
    /// Computed under another whitespace mode, shown until the new one is in.
    stale: bool,
}

/// One file of the range.
struct Slot {
    file: RangeFile,
    folded: bool,
    /// "Load diff" was pressed.
    load: bool,
    /// The fold of threads not on shown lines is open.
    aside_open: bool,
    state: Option<FileState>,
}

/// What a file's body is waiting on.
enum Readiness {
    Folded(Fold, Option<usize>),
    Loading,
    Failed(String),
    Ready,
}

/// A thread's card, as the diff draws it.
#[derive(Clone)]
struct Card {
    /// Where it was written, for one that isn't on its line.
    place: String,
    outdated: bool,
    resolved: Option<String>,
    comments: Vec<CardComment>,
}

#[derive(Clone)]
struct CardComment {
    id: String,
    login: String,
    avatar: String,
    body: String,
    at: chrono::DateTime<Utc>,
}

/// The diff's rows, which [`DiffView`] draws.
pub struct Rows {
    rows: Vec<DiffRow>,
    refs: Vec<RowRef>,
    /// Each file's first row, and the row count at the end.
    starts: Vec<usize>,
    cards: HashMap<ThreadId, Card>,
    /// Resolved threads unfolded.
    open: HashSet<ThreadId>,
    /// Unresolved threads per file.
    counts: Vec<u32>,
    readers: HashMap<String, Editor>,
    links: LinkHandler,
}

impl Rows {
    pub fn rows(&self) -> &[DiffRow] {
        &self.rows
    }

    pub fn refs(&self) -> &[RowRef] {
        &self.refs
    }
}

impl DiffDelegate for Rows {
    fn rows_count(&self) -> usize {
        self.rows.len()
    }

    fn row(&self, ix: usize) -> &DiffRow {
        &self.rows[ix]
    }

    fn render_block(&mut self, ix: usize, _window: &mut Window, cx: &mut Context<DiffView<Self>>) -> AnyElement {
        let Some(RowRef::Thread { thread, .. }) = self.refs.get(ix).cloned() else {
            return div().into_any_element();
        };
        let Some(card) = self.cards.get(&thread).cloned() else {
            return div().into_any_element();
        };
        let theme = theme(cx);
        let open = card.resolved.is_none() || self.open.contains(&thread);
        let toggle = {
            let thread = thread.clone();
            cx.listener(move |view: &mut DiffView<Rows>, _, _, cx| {
                let rows = view.delegate_mut();
                if !rows.open.remove(&thread) {
                    rows.open.insert(thread.clone());
                }
                view.remeasure(ix, cx);
            })
        };
        let mut col = div()
            .id(("thread-card", ix))
            .mx(px(8.0))
            .my(px(6.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .p(px(10.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(theme.border_primary)
            .bg(theme.bg_secondary)
            .text_size(px(TEXT))
            .text_color(theme.text_primary);
        let mut head = div().flex().flex_row().items_center().gap(px(6.0)).text_size(px(SMALL)).text_color(theme.text_tertiary);
        if !card.place.is_empty() {
            head = head.child(Icon::Comment.svg(11.0, theme.text_tertiary)).child(card.place.clone());
        }
        if card.outdated {
            head = head.child(pill("Outdated", theme.text_secondary, &theme));
        }
        if let Some(by) = &card.resolved {
            let n = card.comments.len();
            let words = format!("Resolved by {by} · {n} comment{}", if n == 1 { "" } else { "s" });
            head = head
                .child(div().flex_1().child(words))
                .child(
                    div()
                        .id(("thread-fold", ix))
                        .cursor_pointer()
                        .child(if open { Icon::ChevronUp } else { Icon::ChevronDown }.svg(11.0, theme.text_secondary))
                        .on_click(toggle),
                );
        }
        let has_head = !card.place.is_empty() || card.outdated || card.resolved.is_some();
        if has_head {
            col = col.child(head);
        }
        if open {
            for c in &card.comments {
                let reader = self.readers.entry(c.id.clone()).or_insert_with(|| {
                    let mut e = Editor::new("", cx).with_scale(PROSE);
                    e.on_link(self.links.clone());
                    e
                });
                if reader.field.text != c.body {
                    reader.field.set_text(c.body.clone());
                }
                col = col.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .child(Avatar::new(c.login.clone()).url(c.avatar.clone()).size(16.0))
                                .child(div().text_color(theme.text_primary).child(c.login.clone()))
                                .child(
                                    div()
                                        .text_size(px(SMALL))
                                        .text_color(theme.text_tertiary)
                                        .child(crate::views::issue::ago(c.at, platform::now())),
                                ),
                        )
                        .child(div().child(reader.idle_element(|_, _, _, _| {}))),
                );
            }
        }
        col.into_any_element()
    }

    fn render_header_end(&mut self, ix: usize, _window: &mut Window, cx: &mut Context<DiffView<Self>>) -> Option<AnyElement> {
        let RowRef::File(f) = self.refs.get(ix)? else {
            return None;
        };
        let n = *self.counts.get(*f)?;
        let theme = theme(cx);
        (n > 0).then(|| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(3.0))
                .text_size(px(SMALL))
                .text_color(theme.text_secondary)
                .child(Icon::Comment.svg(11.0, theme.text_secondary))
                .child(n.to_string())
                .into_any_element()
        })
    }
}

/// A small tag in the card's header.
fn pill(text: &'static str, color: Hsla, theme: &metor_gpui::Theme) -> gpui::Div {
    div()
        .px(px(5.0))
        .rounded(px(metor_gpui::row::PILL_RADIUS))
        .border_1()
        .border_color(theme.border_primary)
        .text_color(color)
        .child(text)
}

/// One file of the tree.
#[derive(Clone, Default)]
struct TreeFile {
    status: Option<metor_gpui::diff::FileStatus>,
    stats: Option<(u32, u32)>,
    threads: u32,
    dimmed: bool,
}

/// The file tree's rows beside their names.
pub struct Tree {
    files: Vec<TreeFile>,
}

impl PathTreeDelegate for Tree {
    fn trailing(&mut self, item: &TreeItem, _window: &mut Window, cx: &mut Context<PathTree<Self>>) -> Option<AnyElement> {
        let TreeItem::File(ix) = item else {
            return None;
        };
        let f = self.files.get(*ix)?;
        let theme = theme(cx);
        let syntax = theme.syntax_colors();
        let mut row = div().flex_none().flex().flex_row().items_center().gap(px(6.0)).text_size(px(SMALL));
        if f.threads > 0 {
            row = row.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(2.0))
                    .text_color(theme.text_secondary)
                    .child(Icon::Comment.svg(10.0, theme.text_secondary))
                    .child(f.threads.to_string()),
            );
        }
        if let Some((a, d)) = f.stats {
            if a > 0 {
                row = row.child(div().text_color(syntax.inserted).child(format!("+{a}")));
            }
            if d > 0 {
                row = row.child(div().text_color(syntax.deleted).child(format!("−{d}")));
            }
        }
        if let Some(status) = f.status {
            row = row.child(div().w(px(8.0)).text_color(status.color(&theme)).child(status.letter()));
        }
        Some(row.into_any_element())
    }

    fn dimmed(&self, ix: usize) -> bool {
        self.files.get(ix).is_some_and(|f| f.dimmed)
    }
}

/// A pull request's Changes.
pub struct Changes {
    workspace: Entity<WorkspaceState>,
    slug: Slug,
    pull: PullId,
    repo: RepoId,
    me: UserId,
    /// The root's focus, given back when find closes.
    home: FocusHandle,
    /// Where the route says to be.
    at: ChangesAt,
    revisions: Vec<PullRevision>,
    /// The revisions' ids and versions, to notice a change.
    revisions_seen: Vec<(String, i64)>,
    /// The newest ordinal when the view opened; later ones are new.
    first_latest: Option<u32>,
    range: Option<RevRange>,
    default: Option<RevRange>,
    whitespace: Whitespace,
    slots: Vec<Slot>,
    /// Blobs by oid.
    blobs: HashMap<String, BlobState>,
    /// What `commit:path` blobs resolved to: `None` when the file isn't there.
    resolved: HashMap<String, Option<String>>,
    /// Each blob's tokens by line, or `None` when it isn't highlighted.
    spans: HashMap<String, Option<Rc<[Spans]>>>,
    /// Diffs by blobs and whitespace mode, so a range change reuses what it can.
    diffs: HashMap<String, Rc<Computed>>,
    /// The threads' ids and versions, to notice a change.
    threads_seen: Vec<(ThreadId, i64)>,
    diff: Entity<DiffView<Rows>>,
    tree: Entity<PathTree<Tree>>,
    find: Entity<FindBar>,
    finding: bool,
    matches: Vec<FindMatch>,
    current: Option<usize>,
    find_query: (String, bool),
    filter: TextField,
    filter_focus: FocusHandle,
    filtering: bool,
    /// The file at the top of the diff.
    top: usize,
    /// A file or line the route asked for, waiting for its rows.
    goal: Option<ChangesAt>,
    menu: Option<Entity<Inspector>>,
    /// A file header's menu to open, asked for where no window was at hand.
    pending_menu: Option<(usize, Point<Pixels>)>,
    /// Files whose rows wait to be rebuilt.
    dirty: BTreeSet<usize>,
    loading: bool,
    working: bool,
    refocus: bool,
    _load: Task<()>,
    _work: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl Changes {
    pub fn new(
        workspace: Entity<WorkspaceState>,
        slug: Slug,
        pull: PullId,
        at: ChangesAt,
        home: FocusHandle,
        links: LinkHandler,
        cx: &mut Context<Self>,
    ) -> Self {
        let (repo, me) = {
            let w = workspace.read(cx);
            let repo = w.replica.pulls.get(&pull).map(|p| p.spec.repo.clone());
            (repo, w.me.clone())
        };
        let repo = repo.unwrap_or_else(|| RepoId::new("unknown").expect("a literal id"));
        let rows = Rows {
            rows: Vec::new(),
            refs: Vec::new(),
            starts: vec![0],
            cards: HashMap::new(),
            open: HashSet::new(),
            counts: Vec::new(),
            readers: HashMap::new(),
            links,
        };
        let settings = Settings::get(cx).clone();
        let diff = cx.new(|cx| {
            let mut d = DiffView::new(rows, cx);
            if settings.diff_split {
                d.set_mode(DiffMode::Split, cx);
            }
            d.set_wrap(settings.diff_wrap, cx);
            d
        });
        let tree = cx.new(|cx| PathTree::new(Vec::new(), Tree { files: Vec::new() }, cx));
        let find = cx.new(FindBar::new);
        let subscriptions = vec![
            cx.observe(&workspace, |this, _, cx| this.refresh(cx)),
            cx.subscribe(&diff, |this, _, event: &DiffEvent, cx| this.on_diff(event, cx)),
            cx.subscribe(&tree, |this, _, event: &PathTreeEvent, cx| this.on_tree(event, cx)),
            cx.subscribe(&find, |this, _, event: &FindEvent, cx| this.on_find(event, cx)),
        ];
        let mut view = Self {
            workspace,
            slug,
            pull,
            repo,
            me,
            home,
            goal: (at.file.is_some() || at.line.is_some()).then(|| at.clone()),
            at,
            revisions: Vec::new(),
            revisions_seen: Vec::new(),
            first_latest: None,
            range: None,
            default: None,
            whitespace: Whitespace::Exact,
            slots: Vec::new(),
            blobs: HashMap::new(),
            resolved: HashMap::new(),
            spans: HashMap::new(),
            diffs: HashMap::new(),
            threads_seen: Vec::new(),
            diff,
            tree,
            find,
            finding: false,
            matches: Vec::new(),
            current: None,
            find_query: (String::new(), false),
            filter: TextField::new("Filter files…", cx),
            filter_focus: cx.focus_handle(),
            filtering: false,
            top: 0,
            menu: None,
            pending_menu: None,
            dirty: BTreeSet::new(),
            loading: false,
            working: false,
            refocus: false,
            _load: Task::ready(()),
            _work: Task::ready(()),
            _subscriptions: subscriptions,
        };
        view.refresh(cx);
        view
    }

    /// The diff's rows.
    pub fn rows<'a>(&self, cx: &'a App) -> &'a Rows {
        self.diff.read(cx).delegate()
    }

    /// The range shown, once the revisions are in.
    pub fn range(&self) -> Option<RevRange> {
        self.range
    }

    /// The files shown, in order.
    pub fn paths(&self) -> Vec<&str> {
        self.slots.iter().map(|s| s.file.path.as_str()).collect()
    }

    /// Whether the diff or the tree has the keys, which then reach the root's shortcuts.
    pub fn holds_focus(&self, window: &Window, cx: &App) -> bool {
        self.diff.focus_handle(cx).is_focused(window) || self.tree.focus_handle(cx).is_focused(window)
    }

    /// Follows the route: a new range rebuilds, a file or line scrolls there.
    pub fn set_at(&mut self, at: ChangesAt, cx: &mut Context<Self>) {
        if at == self.at {
            return;
        }
        let range_moved = at.from != self.at.from || at.to != self.at.to;
        self.at = at.clone();
        if at.file.is_some() || at.line.is_some() {
            self.goal = Some(at.clone());
        }
        if range_moved {
            self.range = None;
        }
        self.refresh(cx);
        self.reach_goal(cx);
    }

    /// Reads what changed in the replica: revisions (which may resolve or move the range) and
    /// threads (which move cards).
    fn refresh(&mut self, cx: &mut Context<Self>) {
        let (seen, head) = {
            let w = self.workspace.read(cx);
            let mut seen: Vec<(String, i64, u32)> = w
                .replica
                .revisions
                .values()
                .filter(|r| r.spec.pull == self.pull)
                .map(|r| (r.id.to_string(), r.version, r.spec.ordinal))
                .collect();
            seen.sort_by_key(|s| s.2);
            (seen, w.replica.pulls.get(&self.pull).map(|p| p.spec.clone()))
        };
        let seen: Vec<(String, i64)> = seen.into_iter().map(|(id, v, _)| (id, v)).collect();
        if seen != self.revisions_seen {
            self.revisions_seen = seen;
            let w = self.workspace.read(cx);
            let mut revs: Vec<PullRevision> =
                w.replica.revisions.values().filter(|r| r.spec.pull == self.pull).map(|r| r.spec.clone()).collect();
            revs.sort_by_key(|r| r.ordinal);
            // A revision in the range that changed in place, as a base change rewrites one,
            // rebuilds it.
            let shown = |r: &PullRevision| {
                self.range.is_some_and(|range| range.to == r.ordinal || range.from == Rev::V(r.ordinal))
            };
            let moved = revs.iter().filter(|r| shown(r)).ne(self.revisions.iter().filter(|r| shown(r)));
            self.revisions = revs;
            if self.first_latest.is_none() {
                self.first_latest = self.revisions.last().map(|r| r.ordinal);
            }
            if moved {
                self.range = None;
            }
        }
        if self.range.is_none()
            && let Some(head) = &head
        {
            let refs: Vec<&PullRevision> = self.revisions.iter().collect();
            self.default = RevRange::default_for(&refs, head, &self.me);
            if let Some(range) = RevRange::resolve(&self.at, &refs, head, &self.me) {
                self.show_range(range, cx);
                return;
            }
        }
        let threads = self.thread_signature(cx);
        if threads != self.threads_seen {
            self.threads_seen = threads;
            self.rebuild_cards(cx);
            let n = self.slots.len();
            self.apply(0..n, cx);
        }
        cx.notify();
    }

    fn thread_signature(&self, cx: &App) -> Vec<(ThreadId, i64)> {
        let w = self.workspace.read(cx);
        let mut v: Vec<(ThreadId, i64)> = w
            .replica
            .threads
            .values()
            .filter(|t| t.spec.pull == self.pull)
            .map(|t| (t.id.clone(), t.version))
            .collect();
        // A comment's arrival changes the card as much as the thread's does.
        v.extend(
            w.replica
                .review_comments
                .values()
                .filter(|c| c.spec.pull == self.pull)
                .map(|c| (c.spec.thread.clone(), c.version)),
        );
        v.sort();
        v
    }

    /// Shows `range`: the files it compares, each with what is already known of it.
    fn show_range(&mut self, range: RevRange, cx: &mut Context<Self>) {
        self.range = Some(range);
        let refs: Vec<&PullRevision> = self.revisions.iter().collect();
        let files = core::range_files(&refs, range);
        self.slots = files
            .into_iter()
            .map(|file| {
                let state = self.diffs.get(&self.diff_key(&file)).map(|c| FileState {
                    rows: c.diff.rows.clone(),
                    computed: c.clone(),
                    highlighted: false,
                    stale: false,
                });
                Slot { folded: false, load: false, aside_open: false, state, file }
            })
            .collect();
        self.top = 0;
        self.threads_seen = self.thread_signature(cx);
        self.rebuild_cards(cx);
        let paths: Vec<SharedString> = self.slots.iter().map(|s| SharedString::from(s.file.path.clone())).collect();
        let tree_files = self.tree_files(cx);
        self.tree.update(cx, |t, cx| {
            t.set_paths(paths, cx);
            t.delegate_mut(cx).files = tree_files;
        });
        let n = self.slots.len();
        let (rows, refs, lens) = self.build(0..n, cx);
        self.diff.update(cx, |d, cx| {
            let r = d.delegate_mut();
            r.rows = rows;
            r.refs = refs;
            r.starts = starts_of(&lens);
            d.reset(cx);
        });
        self.refind(cx);
        self.reach_goal(cx);
        self.kick(cx);
        cx.notify();
    }

    /// The cache key of a file's diff: its blobs and the whitespace mode.
    fn diff_key(&self, file: &RangeFile) -> String {
        let blobs: Vec<String> = match &file.sides {
            Sides::Plain { left, right } => [left, right].iter().map(|b| b.as_ref().map(BlobRef::key).unwrap_or_default()).collect(),
            Sides::Inter { old_base, old_head, new_base, new_head } => [old_base, old_head, new_base, new_head]
                .iter()
                .map(|b| b.as_ref().map(BlobRef::key).unwrap_or_default())
                .collect(),
        };
        format!("{}|{:?}", blobs.join("|"), self.whitespace)
    }

    fn side(&self, r: &Option<BlobRef>) -> SideState {
        let Some(r) = r else {
            return SideState::Ready(Rc::from(""), 0);
        };
        let oid = match r {
            BlobRef::Oid(oid) => oid.clone(),
            BlobRef::At { .. } => match self.resolved.get(&r.key()) {
                None => return SideState::Waiting,
                Some(None) => return SideState::Ready(Rc::from(""), 0),
                Some(Some(oid)) => oid.clone(),
            },
        };
        match self.blobs.get(&oid) {
            None | Some(BlobState::Pending) => SideState::Waiting,
            Some(BlobState::Failed(e)) => SideState::Failed(e.clone()),
            Some(BlobState::Ready(b)) if b.missing => SideState::Failed("the repository no longer has it".to_owned()),
            Some(BlobState::Ready(b)) => match &b.text {
                Some(text) => SideState::Ready(text.clone(), b.lines),
                None => SideState::Binary,
            },
        }
    }

    fn sides_of(file: &RangeFile) -> Vec<&Option<BlobRef>> {
        match &file.sides {
            Sides::Plain { left, right } => vec![left, right],
            Sides::Inter { old_base, old_head, new_base, new_head } => vec![old_base, old_head, new_base, new_head],
        }
    }

    /// What a file's body waits on, or that it is ready to diff.
    fn readiness(&self, slot: &Slot) -> Readiness {
        let fold = slot.file.fold(None);
        match fold {
            Fold::Binary | Fold::TooLarge => return Readiness::Folded(fold, None),
            Fold::Large | Fold::Generated if !slot.load => return Readiness::Folded(fold, None),
            _ => {}
        }
        let mut waiting = false;
        let mut lines = 0;
        for side in Self::sides_of(&slot.file) {
            match self.side(side) {
                SideState::Failed(e) => return Readiness::Failed(e),
                SideState::Binary => return Readiness::Folded(Fold::Binary, None),
                SideState::Waiting => waiting = true,
                SideState::Ready(_, n) => lines = lines.max(n),
            }
        }
        if waiting {
            return Readiness::Loading;
        }
        if lines > COLLAPSE_LINES && !slot.load {
            return Readiness::Folded(Fold::Large, Some(lines));
        }
        Readiness::Ready
    }

    /// Whether the slot only lacks its diff to show it.
    fn needs_diff(&self, slot: &Slot) -> bool {
        !slot.file.unchanged
            && !slot.folded
            && slot.state.as_ref().is_none_or(|s| s.stale)
            && matches!(self.readiness(slot), Readiness::Ready)
    }

    fn needs_highlight(slot: &Slot) -> bool {
        !slot.folded
            && slot.state.as_ref().is_some_and(|s| !s.highlighted && !s.stale)
            && metor_gpui::Token::language_for_path(&slot.file.path).is_some()
    }

    /// Diffs a file whose blobs are in.
    fn compute(&self, slot: &Slot) -> Option<Computed> {
        let opts = DiffOptions { whitespace: self.whitespace, context: 3 };
        let text = |r: &Option<BlobRef>| match self.side(r) {
            SideState::Ready(t, _) => Some(t),
            _ => None,
        };
        let key = |r: &Option<BlobRef>| -> Option<String> {
            match r.as_ref()? {
                BlobRef::Oid(o) => Some(o.clone()),
                at @ BlobRef::At { .. } => self.resolved.get(&at.key()).cloned().flatten(),
            }
        };
        let (old, new, diff, old_key, new_key) = match &slot.file.sides {
            Sides::Plain { left, right } => {
                let (old, new) = (text(left)?, text(right)?);
                let (o, n) = (Text::new(&old), Text::new(&new));
                let line = LineDiff::new(&o, &n, &opts);
                let inline = line.inline(&o, &n);
                let moves = if slot.file.generated { Vec::new() } else { line.moves(&o, &n) };
                let rows = DiffRows::new(&line, &inline, &moves, opts.context);
                let diff = FileDiff { diff: line, inline, moves, rows };
                (old.clone(), new.clone(), diff, key(left), key(right))
            }
            Sides::Inter { old_base, old_head, new_base, new_head } => {
                let (ob, oh, nb, nh) = (text(old_base)?, text(old_head)?, text(new_base)?, text(new_head)?);
                fn present<'a>(r: &Option<BlobRef>, t: &'a Rc<str>) -> Option<&'a str> {
                    r.as_ref().map(|_| t.as_ref())
                }
                let sides = cdiff::Sides {
                    old_base: present(old_base, &ob),
                    old_head: present(old_head, &oh),
                    new_base: present(new_base, &nb),
                    new_head: present(new_head, &nh),
                };
                let inter = Interdiff::new(&sides, &opts);
                let left: Rc<str> = Rc::from(inter.left.as_str());
                let (l, n) = (Text::new(&left), Text::new(&nh));
                let mut diff = FileDiff::with_diff(inter.diff, &l, &n, opts.context);
                diff.rows.mark_rebase(&inter.rebase);
                let left_key = (inter.mode != InterdiffMode::Rebased).then(|| key(old_head)).flatten();
                (left, nh.clone(), diff, left_key, key(new_head))
            }
        };
        let empty = diff.diff.is_empty().then(|| {
            if old.as_ref() != new.as_ref() && self.whitespace != Whitespace::Exact {
                "Only whitespace changed"
            } else if slot.file.status == cdiff::FileStatus::Renamed {
                "Renamed without changes"
            } else if matches!(slot.file.sides, Sides::Inter { .. }) {
                "No changes between these revisions"
            } else {
                "No changes"
            }
        });
        Some(Computed { old, new, diff, old_key, new_key, empty })
    }

    /// Highlights the blobs a file's diff borrows, once each.
    fn highlight(&mut self, f: usize) {
        let Some(state) = self.slots[f].state.as_mut() else {
            return;
        };
        state.highlighted = true;
        let c = state.computed.clone();
        let path = self.slots[f].file.path.clone();
        for (key, text) in [(&c.old_key, &c.old), (&c.new_key, &c.new)] {
            if let Some(key) = key
                && !self.spans.contains_key(key)
            {
                self.spans.insert(key.clone(), core::highlight(&path, &Text::new(text)));
            }
        }
    }

    /// The order files get blobs, diffs and highlighting in: the one at the top, then those
    /// below it, then those above.
    fn priority(&self) -> Vec<usize> {
        let mut order: Vec<usize> = (0..self.slots.len()).collect();
        let top = self.top.min(self.slots.len().saturating_sub(1));
        order.sort_by_key(|&f| if f >= top { (f - top) * 2 } else { (top - f) * 2 + 1 });
        order
    }

    /// Starts reading blobs and computing diffs, if they aren't running.
    fn kick(&mut self, cx: &mut Context<Self>) {
        if !self.loading {
            self.loading = true;
            self._load = cx.spawn(async move |this, cx| {
                loop {
                    let Ok(Some((ats, oids, client, ws, repo))) = this.update(cx, |v, cx| {
                        let (ats, oids) = v.next_batch();
                        if ats.is_empty() && oids.is_empty() {
                            v.loading = false;
                            return None;
                        }
                        let w = v.workspace.read(cx);
                        Some((ats, oids, w.client.clone(), w.id.clone(), v.repo.clone()))
                    }) else {
                        return;
                    };
                    for (key, commit, path) in ats {
                        let found = client.blob_at(&ws, &repo, &commit, &path).await;
                        let _ = this.update(cx, |v, cx| {
                            v.resolved.insert(key, found.ok().map(|b| b.oid));
                            v.touch_all(cx);
                        });
                    }
                    if oids.is_empty() {
                        continue;
                    }
                    let result = client
                        .blobs_each(&ws, &repo, &oids, |blob| {
                            let _ = this.update(cx, |v, cx| v.arrived(blob, cx));
                        })
                        .await;
                    let error = result.err().map(|e| e.to_string());
                    let _ = this.update(cx, |v, cx| {
                        // Blobs the stream didn't answer failed with it.
                        let why = error.unwrap_or_else(|| "GitHub didn't send it".to_owned());
                        for oid in &oids {
                            if matches!(v.blobs.get(oid), Some(BlobState::Pending)) {
                                v.blobs.insert(oid.clone(), BlobState::Failed(why.clone()));
                            }
                        }
                        v.touch_all(cx);
                    });
                }
            });
        }
        if !self.working {
            self.working = true;
            self._work = cx.spawn(async move |this, cx| {
                loop {
                    let more = this.update(cx, |v, cx| v.slice(cx)).unwrap_or(false);
                    if !more {
                        let _ = this.update(cx, |v, _| v.working = false);
                        return;
                    }
                    // A timer, not a wake, so the browser draws between slices.
                    cx.background_executor().timer(Duration::from_millis(1)).await;
                }
            });
        }
    }

    /// The next blobs to read: `commit:path` lookups, and oids, marked pending. The first
    /// batch holds only the files on screen.
    fn next_batch(&mut self) -> (Vec<(String, String, String)>, Vec<String>) {
        let first = self.blobs.is_empty();
        let limit = if first { NEAR * 2 } else { BATCH };
        let mut ats = Vec::new();
        let mut oids: Vec<String> = Vec::new();
        for (n, f) in self.priority().into_iter().enumerate() {
            if first && n >= NEAR {
                break;
            }
            let slot = &self.slots[f];
            if slot.file.unchanged || slot.folded {
                continue;
            }
            if let Readiness::Folded(..) = self.readiness(slot)
                && !slot.load
            {
                continue;
            }
            for side in Self::sides_of(&slot.file).into_iter().flatten() {
                let oid = match side {
                    BlobRef::Oid(o) => o.clone(),
                    BlobRef::At { commit, path } => match self.resolved.get(&side.key()) {
                        Some(Some(o)) => o.clone(),
                        Some(None) => continue,
                        None => {
                            if !ats.iter().any(|(k, _, _)| *k == side.key()) {
                                ats.push((side.key(), commit.clone(), path.clone()));
                            }
                            continue;
                        }
                    },
                };
                if !self.blobs.contains_key(&oid) && !oids.contains(&oid) {
                    oids.push(oid);
                }
            }
            if oids.len() >= limit || ats.len() >= limit {
                break;
            }
        }
        for oid in &oids {
            self.blobs.insert(oid.clone(), BlobState::Pending);
        }
        (ats, oids)
    }

    /// A blob arrived: the files that read it may draw now.
    fn arrived(&mut self, blob: BlobText, cx: &mut Context<Self>) {
        let lines = blob.text.as_deref().map_or(0, |t| t.lines().count());
        let oid = blob.oid.clone();
        self.blobs.insert(
            oid.clone(),
            BlobState::Ready(Rc::new(Blob { text: blob.text.map(Rc::from), missing: blob.missing, lines })),
        );
        for (f, slot) in self.slots.iter().enumerate() {
            let uses = Self::sides_of(&slot.file).into_iter().flatten().any(|r| match r {
                BlobRef::Oid(o) => *o == oid,
                at => self.resolved.get(&at.key()).is_some_and(|o| o.as_deref() == Some(oid.as_str())),
            });
            if uses {
                self.dirty.insert(f);
            }
        }
        self.kick(cx);
    }

    /// Every file may have moved on, as after a failed batch or a resolved lookup.
    fn touch_all(&mut self, cx: &mut Context<Self>) {
        self.dirty.extend(0..self.slots.len());
        self.kick(cx);
    }

    /// One slice of work: rebuilds files whose blobs moved on, then diffs and highlights
    /// files in priority order until the slice is spent. Returns whether work remains.
    fn slice(&mut self, cx: &mut Context<Self>) -> bool {
        let start = web_time::Instant::now();
        let mut changed = std::mem::take(&mut self.dirty);
        while let Some((f, diff)) = self.next_job() {
            if diff {
                let key = self.diff_key(&self.slots[f].file);
                let computed = match self.diffs.get(&key) {
                    Some(c) => Some(c.clone()),
                    None => self.compute(&self.slots[f]).map(Rc::new),
                };
                if let Some(c) = computed {
                    self.diffs.insert(key, c.clone());
                    let highlighted = [&c.old_key, &c.new_key].iter().all(|k| k.as_ref().is_none_or(|k| self.spans.contains_key(k)));
                    self.slots[f].state = Some(FileState { rows: c.diff.rows.clone(), computed: c, highlighted, stale: false });
                } else {
                    break;
                }
            } else {
                self.highlight(f);
            }
            changed.insert(f);
            if start.elapsed() >= SLICE {
                break;
            }
        }
        if let (Some(first), Some(last)) = (changed.first().copied(), changed.last().copied()) {
            self.apply(first..last + 1, cx);
        }
        self.next_job().is_some() || !self.dirty.is_empty()
    }

    /// The next file to diff (`true`) or highlight (`false`): files near the view first,
    /// diffs before colour; files further away are diffed but not highlighted until the
    /// view nears them.
    fn next_job(&self) -> Option<(usize, bool)> {
        let order = self.priority();
        let near = &order[..order.len().min(NEAR)];
        near.iter()
            .find(|&&f| self.needs_diff(&self.slots[f]))
            .map(|&f| (f, true))
            .or_else(|| near.iter().find(|&&f| Self::needs_highlight(&self.slots[f])).map(|&f| (f, false)))
            .or_else(|| order.iter().find(|&&f| self.needs_diff(&self.slots[f])).map(|&f| (f, true)))
    }

    /// Builds the rows of `files`, and each file's row count.
    fn build(&self, files: Range<usize>, cx: &App) -> (Vec<DiffRow>, Vec<RowRef>, Vec<usize>) {
        let w = self.workspace.read(cx);
        let mut threads: HashMap<&str, Vec<(ThreadId, &ReviewThread)>> = HashMap::new();
        for t in w.replica.threads_on(&self.pull) {
            threads.entry(t.spec.path.as_str()).or_default().push((t.id.clone(), &t.spec));
        }
        let range = self.range.unwrap_or(RevRange { from: Rev::Base, to: 0 });
        let latest = self.revisions.last().map_or(0, |r| r.ordinal);
        let moves = Settings::get(cx).diff_moves;
        let (mut rows, mut refs, mut lens) = (Vec::new(), Vec::new(), Vec::new());
        for f in files {
            let slot = &self.slots[f];
            if slot.file.unchanged {
                lens.push(0);
                continue;
            }
            let computed = slot.state.as_ref().map(|s| s.computed.diff.diff.stats());
            let header = slot.file.header(computed, slot.folded);
            let (old_text, new_text);
            let readiness = self.readiness(slot);
            let body = match (&readiness, &slot.state) {
                (Readiness::Folded(fold, lines), _) => Body::Folded(*fold, *lines),
                (Readiness::Failed(e), _) => Body::Failed(e),
                (_, Some(state)) => {
                    let c = &state.computed;
                    old_text = Text::new(&c.old);
                    new_text = Text::new(&c.new);
                    let spans = |k: &Option<String>| k.as_ref().and_then(|k| self.spans.get(k)).and_then(|s| s.as_deref());
                    Body::Diff(Shown {
                        rows: &state.rows,
                        old: SideText { text: &old_text, spans: spans(&c.old_key) },
                        new: SideText { text: &new_text, spans: spans(&c.new_key) },
                        moves,
                        empty: c.empty,
                    })
                }
                _ => Body::Loading,
            };
            let none = Vec::new();
            let input = FileInput {
                index: f,
                header,
                body,
                threads: threads.get(slot.file.path.as_str()).unwrap_or(&none),
                interdiff: range.is_interdiff(),
                right_is_head: range.to == latest,
                aside_open: slot.aside_open,
            };
            let (r, x) = core::file_rows(&input);
            lens.push(r.len());
            rows.extend(r);
            refs.extend(x);
        }
        (rows, refs, lens)
    }

    /// Rebuilds the rows of `files` and splices them in, keeping the scroll.
    fn apply(&mut self, files: Range<usize>, cx: &mut Context<Self>) {
        if files.is_empty() || files.end > self.slots.len() {
            return;
        }
        let (rows, refs, lens) = self.build(files.clone(), cx);
        let counts = self.thread_counts(cx);
        self.diff.update(cx, |d, cx| {
            let r = d.delegate_mut();
            r.counts = counts;
            let (start, end) = (r.starts[files.start], r.starts[files.end]);
            let added = rows.len();
            r.rows.splice(start..end, rows);
            r.refs.splice(start..end, refs);
            let mut at = start;
            for (i, len) in lens.iter().enumerate() {
                r.starts[files.start + i] = at;
                at += len;
            }
            let shift = at as isize - end as isize;
            for s in &mut r.starts[files.end..] {
                *s = (*s as isize + shift) as usize;
            }
            d.splice(start..end, added, cx);
        });
        let tree_files = self.tree_files(cx);
        self.tree.update(cx, |t, cx| t.delegate_mut(cx).files = tree_files);
        self.refind(cx);
        self.reach_goal(cx);
        cx.notify();
    }

    /// Unresolved threads per file.
    fn thread_counts(&self, cx: &App) -> Vec<u32> {
        let w = self.workspace.read(cx);
        let mut by_path: HashMap<&str, u32> = HashMap::new();
        for t in w.replica.threads_on(&self.pull) {
            if !t.spec.resolved {
                *by_path.entry(t.spec.path.as_str()).or_default() += 1;
            }
        }
        self.slots.iter().map(|s| by_path.get(s.file.path.as_str()).copied().unwrap_or(0)).collect()
    }

    fn tree_files(&self, cx: &App) -> Vec<TreeFile> {
        let counts = self.thread_counts(cx);
        self.slots
            .iter()
            .zip(counts)
            .map(|(s, threads)| {
                let header = s.file.header(s.state.as_ref().map(|st| st.computed.diff.diff.stats()), false);
                TreeFile {
                    status: Some(header.status),
                    stats: (header.additions + header.deletions > 0).then_some((header.additions, header.deletions)),
                    threads,
                    dimmed: s.file.unchanged,
                }
            })
            .collect()
    }

    /// The cards of every thread, from the replica.
    fn rebuild_cards(&mut self, cx: &mut Context<Self>) {
        let cards = {
            let w = self.workspace.read(cx);
            let r = &w.replica;
            let person = |u: Option<&UserId>| {
                u.and_then(|u| r.users.get(u))
                    .map_or_else(|| ("ghost".to_owned(), String::new()), |u| (u.spec.login.clone(), u.spec.avatar_url.clone()))
            };
            r.threads_on(&self.pull)
                .into_iter()
                .map(|t| {
                    let s = &t.spec;
                    let lines = |subject: &ThreadSubject| match subject {
                        ThreadSubject::File => "the file".to_owned(),
                        ThreadSubject::Line { line, start: Some(start), .. } if start.line != *line => {
                            format!("lines {}–{line}", start.line)
                        }
                        ThreadSubject::Line { line, .. } => format!("line {line}"),
                    };
                    let place = if s.outdated {
                        let commit = s.original_commit.as_deref().map(|c| format!(" of {}", core::short(c))).unwrap_or_default();
                        format!("{} · {}{commit}", s.path, lines(&s.original))
                    } else {
                        String::new()
                    };
                    let comments = s
                        .comments
                        .iter()
                        .filter_map(|c| r.review_comments.get(c))
                        .map(|c| {
                            let (login, avatar) = person(c.spec.author.as_ref());
                            CardComment { id: c.id.to_string(), login, avatar, body: c.spec.body.clone(), at: c.spec.github_created_at }
                        })
                        .collect();
                    let card = Card {
                        place,
                        outdated: s.outdated,
                        resolved: s.resolved.then(|| person(s.resolved_by.as_ref()).0),
                        comments,
                    };
                    (t.id.clone(), card)
                })
                .collect::<HashMap<_, _>>()
        };
        let counts = self.thread_counts(cx);
        self.diff.update(cx, |d, _| {
            let r = d.delegate_mut();
            r.cards = cards;
            r.counts = counts.clone();
        });
        let files = self.tree_files(cx);
        self.tree.update(cx, |t, cx| t.delegate_mut(cx).files = files);
    }

    /// Goes to the file and line the route asked for, once their rows are in.
    fn reach_goal(&mut self, cx: &mut Context<Self>) {
        let Some(goal) = self.goal.clone() else {
            return;
        };
        if self.range.is_none() {
            return;
        }
        let file = match &goal.file {
            Some(path) => self.slots.iter().position(|s| &s.file.path == path),
            None => goal.line.map(|_| self.top),
        };
        let Some(f) = file else {
            self.goal = None;
            return;
        };
        let Some(line) = goal.line else {
            self.goal = None;
            self.go_to_file(f, false, cx);
            return;
        };
        if self.slots[f].folded {
            self.slots[f].folded = false;
            self.apply(f..f + 1, cx);
        }
        let Some(state) = self.slots[f].state.as_mut() else {
            // Not diffed yet: the header now, the line when it is.
            if self.top != f {
                self.scroll_to_file(f, cx);
            }
            return;
        };
        self.goal = None;
        let found = {
            let rows = self.diff.read(cx).delegate();
            core::row_of_line(&rows.rows, &rows.refs, f, line.side, line.line)
        };
        let row = match found {
            Some(row) => Some(row),
            None => {
                let gap = core::gap_holding(&state.rows, line.side, line.line.saturating_sub(1) as usize);
                if let Some(gap) = gap {
                    state.rows.expand(gap, cdiff::Expand::All);
                    self.apply(f..f + 1, cx);
                }
                let rows = self.diff.read(cx).delegate();
                core::row_of_line(&rows.rows, &rows.refs, f, line.side, line.line)
            }
        };
        match row {
            Some(row) => self.diff.update(cx, |d, cx| {
                d.scroll_to(row, cx);
                d.set_cursor(row, cx);
            }),
            None => self.scroll_to_file(f, cx),
        }
    }

    fn scroll_to_file(&mut self, f: usize, cx: &mut Context<Self>) {
        let row = self.diff.read(cx).delegate().starts.get(f).copied();
        if let Some(row) = row {
            self.diff.update(cx, |d, cx| d.scroll_to(row, cx));
        }
        self.set_top(f, cx);
    }

    /// Shows file `f` at the top with the cursor on its header, and says so in the route
    /// when `note`.
    fn go_to_file(&mut self, f: usize, note: bool, cx: &mut Context<Self>) {
        if self.slots.get(f).is_none_or(|s| s.file.unchanged) {
            return;
        }
        self.scroll_to_file(f, cx);
        let row = self.diff.read(cx).delegate().starts[f];
        self.diff.update(cx, |d, cx| d.set_cursor(row, cx));
        if note {
            let path = self.slots[f].file.path.clone();
            self.note(|at| {
                at.file = Some(path);
                at.line = None;
            }, cx);
        }
    }

    fn set_top(&mut self, f: usize, cx: &mut Context<Self>) {
        if self.top != f {
            self.top = f;
            self.kick(cx);
        }
        self.tree.update(cx, |t, cx| t.set_current(Some(f), cx));
    }

    /// Changes where the route says the view is, replacing history (plan 17 §2.1).
    fn note(&mut self, change: impl FnOnce(&mut ChangesAt), cx: &mut Context<Self>) {
        let mut at = self.at.clone();
        change(&mut at);
        if at == self.at {
            return;
        }
        self.at = at.clone();
        let route = review::pull_route(&self.slug, &self.workspace.read(cx).replica, &self.pull, PullView::Changes(at));
        if let Some(route) = route {
            navigate_with(route, History::Replace, cx);
        }
    }

    /// Shows a new range and writes it into the route.
    fn pick_range(&mut self, range: RevRange, cx: &mut Context<Self>) {
        if Some(range) == self.range {
            return;
        }
        self.note(|at| {
            at.from = Some(range.from);
            at.to = Some(Rev::V(range.to));
            at.file = None;
            at.line = None;
        }, cx);
        self.show_range(range, cx);
    }

    fn on_diff(&mut self, event: &DiffEvent, cx: &mut Context<Self>) {
        let refs_at = |this: &Self, row: usize, cx: &App| this.diff.read(cx).delegate().refs.get(row).cloned();
        match event {
            DiffEvent::ToggleFile { row } => {
                if let Some(RowRef::File(f)) = refs_at(self, *row, cx) {
                    self.slots[f].folded = !self.slots[f].folded;
                    self.apply(f..f + 1, cx);
                    self.kick(cx);
                }
            }
            DiffEvent::Expand { row, direction } => {
                if let Some(RowRef::Gap { file, index }) = refs_at(self, *row, cx)
                    && let Some(state) = self.slots[file].state.as_mut()
                {
                    let how = match direction {
                        metor_gpui::diff::Expand::Up => cdiff::Expand::End(core::EXPAND_STEP),
                        metor_gpui::diff::Expand::Down => cdiff::Expand::Start(core::EXPAND_STEP),
                        metor_gpui::diff::Expand::All => cdiff::Expand::All,
                    };
                    if state.rows.expand(index, how) {
                        self.apply(file..file + 1, cx);
                    }
                }
            }
            DiffEvent::Action { row } => {
                let Some(RowRef::Notice(f, Some(action))) = refs_at(self, *row, cx) else {
                    return;
                };
                match action {
                    NoticeAction::LoadDiff => self.slots[f].load = true,
                    NoticeAction::ToggleAside => self.slots[f].aside_open = !self.slots[f].aside_open,
                    NoticeAction::Retry => {
                        let keys: Vec<String> = Self::sides_of(&self.slots[f].file)
                            .into_iter()
                            .flatten()
                            .filter_map(|r| match r {
                                BlobRef::Oid(o) => Some(o.clone()),
                                at => self.resolved.get(&at.key()).cloned().flatten(),
                            })
                            .collect();
                        for k in keys {
                            if matches!(self.blobs.get(&k), Some(BlobState::Failed(_)) | Some(BlobState::Ready(_))) {
                                self.blobs.remove(&k);
                            }
                        }
                    }
                }
                self.apply(f..f + 1, cx);
                self.kick(cx);
            }
            DiffEvent::Moved { row } => self.follow_move(*row, cx),
            DiffEvent::Selection(Some(sel)) => self.note_cursor(sel.head, cx),
            DiffEvent::Selection(None) => self.note(|at| at.line = None, cx),
            DiffEvent::TopFile(Some(row)) => {
                if let Some(r) = refs_at(self, *row, cx) {
                    self.set_top(r.file(), cx);
                }
            }
            DiffEvent::FileMenu { row, position } => {
                if let Some(RowRef::File(f)) = refs_at(self, *row, cx) {
                    self.pending_menu = Some((f, *position));
                    cx.notify();
                }
            }
            DiffEvent::TopFile(None) | DiffEvent::Comment { .. } => {}
        }
    }

    /// Writes the cursor's line into the route.
    fn note_cursor(&mut self, row: usize, cx: &mut Context<Self>) {
        let (file, line) = {
            let rows = self.diff.read(cx).delegate();
            match (rows.refs.get(row), rows.rows.get(row)) {
                (Some(RowRef::Line { file, .. }), Some(DiffRow::Line(l))) => {
                    let line = match (l.new, l.old) {
                        (Some(n), _) => LineAt { side: Side::Right, line: n },
                        (None, Some(o)) => LineAt { side: Side::Left, line: o },
                        _ => return,
                    };
                    (*file, Some(line))
                }
                (Some(r), _) => (r.file(), None),
                _ => return,
            }
        };
        let path = self.slots.get(file).map(|s| s.file.path.clone());
        self.note(|at| {
            at.file = path;
            at.line = line;
        }, cx);
    }

    /// Scrolls from a moved line to where it moved from or to.
    fn follow_move(&mut self, row: usize, cx: &mut Context<Self>) {
        let target = {
            let rows = self.diff.read(cx).delegate();
            let Some(RowRef::Line { file, index }) = rows.refs.get(row) else {
                return;
            };
            let Some(state) = self.slots[*file].state.as_ref() else {
                return;
            };
            let Some(Row::Line(l)) = state.rows.rows.get(*index) else {
                return;
            };
            let (side, line) = match l.moved {
                Some(Moved::From(o)) => (Side::Left, o as u32 + 1),
                Some(Moved::To(n)) => (Side::Right, n as u32 + 1),
                None => return,
            };
            // The other end of a move is a changed line: removed on the left, added on the right.
            rows.refs.iter().enumerate().find_map(|(i, r)| match (r, &rows.rows[i]) {
                (RowRef::Line { file: f, .. }, DiffRow::Line(x)) if f == file => {
                    let hit = match side {
                        Side::Left => x.kind == metor_gpui::diff::LineKind::Removed && x.old == Some(line),
                        Side::Right => x.kind == metor_gpui::diff::LineKind::Added && x.new == Some(line),
                    };
                    hit.then_some(i)
                }
                _ => None,
            })
        };
        if let Some(target) = target {
            self.diff.update(cx, |d, cx| {
                d.scroll_to(target, cx);
                d.set_cursor(target, cx);
            });
        }
    }

    fn on_tree(&mut self, event: &PathTreeEvent, cx: &mut Context<Self>) {
        if let PathTreeEvent::Select(ix) = event {
            self.go_to_file(*ix, true, cx);
        }
    }

    fn on_find(&mut self, event: &FindEvent, cx: &mut Context<Self>) {
        match event {
            FindEvent::Changed { query, case_sensitive } => {
                self.find_query = (query.clone(), *case_sensitive);
                self.current = None;
                self.refind(cx);
                self.step_find(true, cx);
            }
            FindEvent::Next => self.step_find(true, cx),
            FindEvent::Previous => self.step_find(false, cx),
            FindEvent::Close => {
                self.finding = false;
                self.matches.clear();
                self.current = None;
                self.diff.update(cx, |d, cx| d.set_find(Vec::new(), None, cx));
                self.refocus = true;
                cx.notify();
            }
        }
    }

    /// Searches the rows again, as after they change.
    fn refind(&mut self, cx: &mut Context<Self>) {
        if !self.finding {
            return;
        }
        let (query, case) = self.find_query.clone();
        let matches = core::find(&self.diff.read(cx).delegate().rows, &query, case);
        self.current = self.current.filter(|c| *c < matches.len());
        self.matches = matches.clone();
        let (current, total) = (self.current, self.matches.len());
        self.diff.update(cx, |d, cx| d.set_find(matches, current, cx));
        self.find.update(cx, |f, cx| f.set_count((!query.is_empty()).then_some((current, total)), cx));
    }

    /// Moves to the next or previous match and shows it.
    fn step_find(&mut self, forward: bool, cx: &mut Context<Self>) {
        let total = self.matches.len();
        if total == 0 {
            self.find.update(cx, |f, cx| f.set_count(Some((None, 0)), cx));
            return;
        }
        let next = match (self.current, forward) {
            (None, _) => {
                // From the cursor, or the top of the view.
                let from = self.diff.read(cx).selection().map(|s| s.head).unwrap_or_else(|| {
                    self.diff.read(cx).delegate().starts.get(self.top).copied().unwrap_or(0)
                });
                self.matches.iter().position(|m| m.row >= from).unwrap_or(0)
            }
            (Some(c), true) => (c + 1) % total,
            (Some(c), false) => (c + total - 1) % total,
        };
        self.current = Some(next);
        let (matches, row) = (self.matches.clone(), self.matches[next].row);
        self.diff.update(cx, |d, cx| {
            d.set_find(matches, Some(next), cx);
            d.reveal(row, cx);
        });
        self.find.update(cx, |f, cx| f.set_count(Some((Some(next), total)), cx));
    }

    /// Handles a key the page passed on. Returns whether it was Changes'.
    pub fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        keys::action(keys::Scope::Changes, &event.keystroke).is_some_and(|a| self.act(a, window, cx))
    }

    /// Does `action`. Returns whether Changes could.
    pub fn act(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let cursor = self.diff.read(cx).selection().map(|s| s.head);
        let jump = |this: &mut Self, row: Option<usize>, cx: &mut Context<Self>| {
            if let Some(row) = row {
                this.diff.update(cx, |d, cx| d.set_cursor(row, cx));
                this.note_cursor(row, cx);
            }
        };
        match action {
            Action::Line { down, extend } => {
                self.diff.update(cx, |d, cx| d.move_cursor(if down { 1 } else { -1 }, extend, cx));
            }
            Action::Change { forward } => {
                let row = core::next_change(&self.diff.read(cx).delegate().rows, cursor, forward);
                jump(self, row, cx);
            }
            Action::File { forward } => {
                let row = core::next_file(&self.diff.read(cx).delegate().refs, cursor, forward);
                if let Some(row) = row {
                    self.diff.update(cx, |d, cx| {
                        d.scroll_to(row, cx);
                        d.set_cursor(row, cx);
                    });
                    self.note_cursor(row, cx);
                }
            }
            Action::Thread { forward } => {
                let open: HashSet<ThreadId> = {
                    let w = self.workspace.read(cx);
                    w.replica.threads_on(&self.pull).into_iter().filter(|t| !t.spec.resolved).map(|t| t.id.clone()).collect()
                };
                let row = core::next_thread(&self.diff.read(cx).delegate().refs, cursor, forward, |t| open.contains(t));
                jump(self, row, cx);
            }
            Action::FoldFile => {
                let row = cursor.or_else(|| self.diff.read(cx).delegate().starts.get(self.top).copied());
                let file = row.and_then(|r| self.diff.read(cx).delegate().refs.get(r).map(RowRef::file));
                if let Some(f) = file {
                    self.slots[f].folded = !self.slots[f].folded;
                    self.apply(f..f + 1, cx);
                    let header = self.diff.read(cx).delegate().starts[f];
                    self.diff.update(cx, |d, cx| d.set_cursor(header, cx));
                    self.kick(cx);
                }
            }
            Action::Split => self.toggle_split(cx),
            Action::Whitespace => {
                let at = WHITESPACE.iter().position(|w| *w == self.whitespace).unwrap_or(0);
                self.set_whitespace(WHITESPACE[(at + 1) % WHITESPACE.len()], cx);
            }
            Action::ToggleTree => Settings::update(cx, |s| s.changes_tree_collapsed = !s.changes_tree_collapsed),
            Action::Find => self.open_find(window, cx),
            Action::GoToFile => self.open_go_to_file(window, cx),
            Action::Revisions => self.open_revisions(None, window, cx),
            Action::Close => {
                if self.finding {
                    self.on_find(&FindEvent::Close, cx);
                } else if cursor.is_some() {
                    self.diff.update(cx, |d, cx| d.set_selection(None, cx));
                    self.note(|at| at.line = None, cx);
                } else {
                    return false;
                }
            }
            _ => return false,
        }
        true
    }

    fn toggle_split(&mut self, cx: &mut Context<Self>) {
        let split = !Settings::get(cx).diff_split;
        Settings::update(cx, |s| s.diff_split = split);
        let mode = if split { DiffMode::Split } else { DiffMode::Unified };
        self.diff.update(cx, |d, cx| d.set_mode(mode, cx));
    }

    fn set_whitespace(&mut self, whitespace: Whitespace, cx: &mut Context<Self>) {
        if whitespace == self.whitespace {
            return;
        }
        self.whitespace = whitespace;
        for slot in &mut self.slots {
            if let Some(s) = slot.state.as_mut() {
                s.stale = true;
            }
        }
        self.kick(cx);
        cx.notify();
    }

    fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finding = true;
        let selected = self.diff.read(cx).selected_text().filter(|t| !t.contains('\n') && !t.is_empty());
        if let Some(text) = selected {
            self.find.update(cx, |f, cx| f.set_query(&text, cx));
            self.find_query.0 = text;
        }
        self.find.focus_handle(cx).focus(window, cx);
        self.refind(cx);
        cx.notify();
    }

    /// "Go to file" (`T`): the paths in a centered menu.
    fn open_go_to_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let choices: Vec<Choice> = self
            .slots
            .iter()
            .enumerate()
            .filter(|(_, s)| !s.file.unchanged)
            .map(|(i, s)| Choice::new(i.to_string(), s.file.path.clone()).checked(i == self.top))
            .collect();
        let spec = menu::Spec { kind: Kind::One, placeholder: "Go to file…", at: None };
        self.menu = Some(menu::open(
            choices,
            spec,
            |this: &mut Self, pick, _, cx| {
                if let Pick::Chose(ix) = pick
                    && let Ok(ix) = ix.parse()
                {
                    this.go_to_file(ix, true, cx);
                }
            },
            Self::menu_closed,
            window,
            cx,
        ));
        cx.notify();
    }

    /// The revision menu (`⇧V`, plan 17 §5.6): since your review, all changes, then each
    /// range ending at the head and each push, newest first.
    fn open_revisions(&mut self, at: Option<Point<Pixels>>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(latest) = self.revisions.last().map(|r| r.ordinal) else {
            return;
        };
        let mut ranges: Vec<(RevRange, String)> = Vec::new();
        if let Some(d) = self.default.filter(|d| d.is_interdiff()) {
            ranges.push((d, d.label(self.default, latest)));
        }
        let all = RevRange { from: Rev::Base, to: latest };
        ranges.push((all, "All changes".to_owned()));
        let ordinals: Vec<u32> = self.revisions.iter().map(|r| r.ordinal).collect();
        for &k in ordinals.iter().rev().skip(1) {
            ranges.push((RevRange { from: Rev::V(k), to: latest }, format!("v{k} → v{latest}")));
        }
        for pair in ordinals.windows(2).rev().skip(1) {
            ranges.push((RevRange { from: Rev::V(pair[0]), to: pair[1] }, format!("v{} → v{}", pair[0], pair[1])));
        }
        for &k in ordinals.iter().rev().skip(1) {
            ranges.push((RevRange { from: Rev::Base, to: k }, format!("base → v{k}")));
        }
        let mut seen = HashSet::new();
        ranges.retain(|(r, _)| seen.insert(*r));
        let choices: Vec<Choice> = ranges
            .iter()
            .enumerate()
            .map(|(i, (r, label))| Choice::new(i.to_string(), label.clone()).checked(Some(*r) == self.range))
            .collect();
        let spec = menu::Spec { kind: Kind::One, placeholder: "Show changes…", at };
        self.menu = Some(menu::open(
            choices,
            spec,
            move |this: &mut Self, pick, _, cx| {
                if let Pick::Chose(ix) = pick
                    && let Some((range, _)) = ix.parse::<usize>().ok().and_then(|i| ranges.get(i))
                {
                    this.pick_range(*range, cx);
                }
            },
            Self::menu_closed,
            window,
            cx,
        ));
        cx.notify();
    }

    /// The display menu: wrapping and moved code.
    fn open_display(&mut self, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let s = Settings::get(cx);
        let choices = vec![
            Choice::new("wrap", "Wrap lines").checked(s.diff_wrap),
            Choice::new("moves", "Show moved code").checked(s.diff_moves),
        ];
        let spec = menu::Spec { kind: Kind::Several, placeholder: "", at: Some(at) };
        self.menu = Some(menu::open(
            choices,
            spec,
            |this: &mut Self, pick, _, cx| {
                let Pick::Toggled(id, on) = pick else {
                    return;
                };
                match id.as_ref() {
                    "wrap" => {
                        Settings::update(cx, |s| s.diff_wrap = on);
                        this.diff.update(cx, |d, cx| d.set_wrap(on, cx));
                    }
                    "moves" => {
                        Settings::update(cx, |s| s.diff_moves = on);
                        let n = this.slots.len();
                        this.apply(0..n, cx);
                    }
                    _ => {}
                }
            },
            Self::menu_closed,
            window,
            cx,
        ));
        cx.notify();
    }

    /// A file header's menu.
    fn open_file_menu(&mut self, f: usize, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let choices = vec![
            Choice::new("copy", "Copy path"),
            Choice::new("github", "Open file on GitHub"),
            Choice::new("others", "Collapse all others"),
        ];
        let spec = menu::Spec { kind: Kind::One, placeholder: "", at: Some(at) };
        self.menu = Some(menu::open(
            choices,
            spec,
            move |this: &mut Self, pick, _, cx| {
                let Pick::Chose(id) = pick else {
                    return;
                };
                let Some(path) = this.slots.get(f).map(|s| s.file.path.clone()) else {
                    return;
                };
                match id.as_ref() {
                    "copy" => {
                        cx.write_to_clipboard(ClipboardItem::new_string(path));
                        Toasts::push(StateTone::Success, "Copied the path", cx);
                    }
                    "github" => {
                        let w = this.workspace.read(cx);
                        let head = w.replica.pulls.get(&this.pull).map(|p| p.spec.head.oid.clone());
                        if let (Some(p), Some(head)) = (review::pull_path(&w.replica, &this.pull), head) {
                            platform::open_tab(&format!("https://github.com/{}/{}/blob/{head}/{path}", p.owner, p.repo));
                        }
                    }
                    "others" => {
                        for (i, s) in this.slots.iter_mut().enumerate() {
                            s.folded = i != f;
                        }
                        let n = this.slots.len();
                        this.apply(0..n, cx);
                    }
                    _ => {}
                }
            },
            Self::menu_closed,
            window,
            cx,
        ));
        cx.notify();
    }

    fn menu_closed(this: &mut Self, id: EntityId, _: &mut Window, cx: &mut Context<Self>) {
        if this.menu.as_ref().is_some_and(|m| m.entity_id() == id) {
            this.menu = None;
            cx.notify();
        }
    }

    fn on_filter_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        hold_key(event, cx);
        let ks = &event.keystroke;
        if ks.key == "escape" || ks.key == "enter" {
            self.filtering = false;
            self.home.focus(window, cx);
            cx.notify();
            return;
        }
        if self.filter.handle_key_down(event, cx) {
            self.filter_changed(cx);
        }
    }

    fn filter_changed(&mut self, cx: &mut Context<Self>) {
        let text = self.filter.text.clone();
        self.tree.update(cx, |t, cx| t.set_filter(&text, cx));
        cx.notify();
    }

    fn render_toolbar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        let refs: Vec<&PullRevision> = self.revisions.iter().collect();
        let latest = self.revisions.last().map_or(0, |r| r.ordinal);
        let users = &self.workspace.read(cx).replica.users;
        let mut chips = vec![RangeChip::new("base").tooltip("The merge base")];
        for r in &self.revisions {
            let pusher = r.pushed_by.as_ref().and_then(|u| users.get(u)).map(|u| u.spec.login.clone());
            let fresh = self.first_latest.is_some_and(|f| r.ordinal > f);
            chips.push(RangeChip::new(format!("v{}", r.ordinal)).tooltip(core::revision_tip(r, pusher.as_deref())).fresh(fresh));
        }
        let range = self.range.unwrap_or(RevRange { from: Rev::Base, to: latest });
        let strip = RangeStrip::new("revisions", chips, range.positions(&refs)).on_pick({
            let view = cx.entity().downgrade();
            move |positions, _, cx| {
                let _ = view.update(cx, |v, cx| {
                    let refs: Vec<&PullRevision> = v.revisions.iter().collect();
                    if let Some(range) = RevRange::from_positions(&refs, positions) {
                        v.pick_range(range, cx);
                    }
                });
            }
        });
        let shown = self.slots.iter().filter(|s| !s.file.unchanged).count();
        let label = format!(
            "{} · {} file{}",
            range.label(self.default, latest),
            shown,
            if shown == 1 { "" } else { "s" }
        );
        let fresh = (latest > range.to).then(|| {
            div()
                .id("new-revision")
                .flex_none()
                .px(px(6.0))
                .h(px(CONTROL_HEIGHT - 6.0))
                .flex()
                .items_center()
                .rounded(px(metor_gpui::CONTROL_RADIUS))
                .text_size(px(SMALL))
                .text_color(theme.line_color)
                .cursor_pointer()
                .hover(|s| s.bg(theme.selection_bg))
                .child(format!("New: v{latest} · Show"))
                .on_click(cx.listener(move |v, _, _, cx| v.pick_range(RevRange { from: range.from, to: latest }, cx)))
        });
        let ws_at = WHITESPACE.iter().position(|w| *w == self.whitespace);
        let whitespace = selector("whitespace", &["Exact", "-b", "-w"], ws_at, {
            let view = cx.entity().downgrade();
            move |ix, _, cx| {
                let _ = view.update(cx, |v, cx| v.set_whitespace(WHITESPACE[ix], cx));
            }
        }, cx)
        .tooltip(|_, cx| TooltipText::build("Whitespace: exact, ignore changes, ignore all (W)".into(), cx));
        let split = Settings::get(cx).diff_split;
        let mode = selector("diff-mode", &["Unified", "Split"], Some(usize::from(split)), {
            let view = cx.entity().downgrade();
            move |ix, _, cx| {
                let _ = view.update(cx, |v, cx| {
                    if (ix == 1) != Settings::get(cx).diff_split {
                        v.toggle_split(cx);
                    }
                });
            }
        }, cx);
        let _ = window;
        div()
            .flex_none()
            .h(px(TOOLBAR_HEIGHT))
            .px(px(12.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.0))
            .border_b_1()
            .border_color(theme.border_primary)
            .child(
                icon_action("toggle-tree", Icon::LeftSideBar, "File tree ({)", cx)
                    .on_click(|_, _, cx| Settings::update(cx, |s| s.changes_tree_collapsed = !s.changes_tree_collapsed)),
            )
            .child(strip)
            .child(
                div()
                    .id("range-label")
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(SMALL))
                    .text_color(theme.text_secondary)
                    .cursor_pointer()
                    .child(label)
                    .on_click(cx.listener(|v, e: &gpui::ClickEvent, window, cx| {
                        let at = e.position();
                        v.open_revisions(Some(at), window, cx);
                    })),
            )
            .children(fresh)
            .child(whitespace)
            .child(mode)
            .child(icon_action("find", Icon::Search, "Find (⌘F)", cx).on_click(cx.listener(|v, _, window, cx| v.open_find(window, cx))))
            .child(icon_action("display", Icon::Setting, "Display", cx).on_click(cx.listener(|v, e: &gpui::ClickEvent, window, cx| {
                v.open_display(e.position(), window, cx)
            })))
            .into_any_element()
    }

    fn render_tree(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        let focused = self.filter_focus.is_focused(window);
        if self.filtering && !focused {
            self.filtering = false;
        }
        let field = if self.filtering {
            self.filter.input_element(&self.filter_focus, cx.entity().downgrade()).into_any_element()
        } else {
            self.filter.static_element().into_any_element()
        };
        let shown = self.slots.iter().filter(|s| !s.file.unchanged).count();
        let unchanged = self.slots.len() - shown;
        let footer = match unchanged {
            0 => format!("{shown} file{}", if shown == 1 { "" } else { "s" }),
            n => format!("{shown} changed · {n} unchanged since v{}", match self.range.map(|r| r.from) {
                Some(Rev::V(v)) => v,
                _ => 0,
            }),
        };
        let truncated = self.range.and_then(|r| self.revisions.iter().find(|x| x.ordinal == r.to)).is_some_and(|r| r.truncated);
        div()
            .w(px(TREE_WIDTH))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .border_r_1()
            .border_color(theme.border_primary)
            .child(
                div()
                    .id("filter-files")
                    .key_context("FilterFiles")
                    .track_focus(&self.filter_focus)
                    .on_key_down(cx.listener(Self::on_filter_key))
                    .flex_none()
                    .m(px(8.0))
                    .h(px(CONTROL_HEIGHT))
                    .px(px(8.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .rounded(px(metor_gpui::CONTROL_RADIUS))
                    .border_1()
                    .border_color(theme.border_primary)
                    .text_size(px(TEXT))
                    .cursor_text()
                    .child(Icon::Search.svg(12.0, theme.text_tertiary))
                    .child(div().flex_1().min_w_0().child(field))
                    .on_click(cx.listener(|v, _, window, cx| {
                        v.filtering = true;
                        v.filter_focus.focus(window, cx);
                        cx.notify();
                    })),
            )
            .child(div().flex_1().min_h_0().child(self.tree.clone()))
            .child(
                div()
                    .flex_none()
                    .px(px(12.0))
                    .py(px(8.0))
                    .border_t_1()
                    .border_color(theme.border_primary)
                    .text_size(px(SMALL))
                    .text_color(theme.text_tertiary)
                    .child(footer)
                    .when(truncated, |d| d.child("GitHub lists at most 3,000 files")),
            )
            .into_any_element()
    }
}

/// Each file's first row from the files' row counts, with the total at the end.
fn starts_of(lens: &[usize]) -> Vec<usize> {
    let mut out = Vec::with_capacity(lens.len() + 1);
    let mut at = 0;
    out.push(0);
    for len in lens {
        at += len;
        out.push(at);
    }
    out
}

impl TextFieldHost for Changes {
    fn text_field(&mut self) -> Option<&mut TextField> {
        self.filtering.then_some(&mut self.filter)
    }

    fn text_field_changed(&mut self, cx: &mut Context<Self>) {
        self.filter_changed(cx);
    }
}

impl Render for Changes {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        if self.refocus {
            self.refocus = false;
            self.home.focus(window, cx);
        }
        if let Some((f, at)) = self.pending_menu.take() {
            self.open_file_menu(f, at, window, cx);
        }
        if self.range.is_none() {
            let head = self.workspace.read(cx).replica.pulls.get(&self.pull).map(|p| p.spec.revisions);
            let text = match head {
                Some(0) => "Circular hasn't recorded this pull request's revisions yet.",
                _ => "Loading…",
            };
            return div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(theme.text_tertiary)
                .child(text)
                .into_any_element();
        }
        let toolbar = self.render_toolbar(window, cx);
        let collapsed = Settings::get(cx).changes_tree_collapsed;
        let tree = (!collapsed).then(|| self.render_tree(window, cx));
        let empty = self.slots.iter().all(|s| s.file.unchanged);
        let body: AnyElement = if empty {
            let label = match self.range {
                Some(RevRange { from: Rev::V(n), to }) => format!("v{n} and v{to} are the same"),
                _ => "No changes".to_owned(),
            };
            div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(8.0))
                .text_color(theme.text_secondary)
                .child(label)
                .child(
                    div()
                        .id("show-all")
                        .text_color(theme.line_color)
                        .cursor_pointer()
                        .child("Show all changes")
                        .on_click(cx.listener(|v, _, _, cx| {
                            if let Some(to) = v.revisions.last().map(|r| r.ordinal) {
                                v.pick_range(RevRange { from: Rev::Base, to }, cx);
                            }
                        })),
                )
                .into_any_element()
        } else {
            div().size_full().child(self.diff.clone()).into_any_element()
        };
        let find = self.finding.then(|| div().absolute().top(px(8.0)).right(px(20.0)).child(self.find.clone()));
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(toolbar)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_row()
                    .children(tree)
                    .child(div().relative().flex_1().min_w_0().h_full().child(body).children(find)),
            )
            .children(self.menu.clone())
            .into_any_element()
    }
}
