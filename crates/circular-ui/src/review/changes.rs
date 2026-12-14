//! Changes' pure core (plan 17 §5): which revisions a range compares, which files it shows and
//! with which blobs, the rows each file draws (lines, folds of context, notices, threads in
//! place), and how the keys move through them.
//!
//! The view fetches blobs and computes diffs; this module turns what it has into
//! [`DiffRow`]s, with a [`RowRef`] beside each row saying what the row stands for, so clicks
//! and keys know what they act on. Lines here are 0-based, as `circular_types::diff`'s; the
//! threads' lines are GitHub's 1-based ones.

use std::collections::{BTreeMap, HashSet};
use std::ops::Range;
use std::rc::Rc;

use circular_types::ThreadId;
use circular_types::diff::{Commentable, DiffRows, FileStatus, Fold, Hunk, LineKind, LineRow, Moved, Row, Side, Text};
use circular_types::pull::{PullHead, PullRevision, ReviewThread, RevisionFile, RevisionKind, ThreadSubject};
use circular_types::UserId;
use gpui::SharedString;
use metor_gpui::diff::{self as view, DiffLine, DiffRow, FileHeader, FindMatch, MoveMark, Notice};
use metor_gpui::markdown::syntax::Spans;

use crate::route::{ChangesAt, Rev};

/// Context lines a fold's arrow reveals.
pub const EXPAND_STEP: usize = 20;
/// Files with more lines than this are never highlighted (plan 17 §5.5).
pub const HIGHLIGHT_MAX_LINES: usize = 20_000;
/// Columns a tab takes, since the diff draws text with tabs expanded.
pub const TAB_WIDTH: usize = 4;

/// The revisions shown: from the merge base or a revision, to a revision (plan 17 §5.6).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RevRange {
    pub from: Rev,
    /// The newer revision's ordinal.
    pub to: u32,
}

impl RevRange {
    /// Where Changes opens: since your latest review when you reviewed an earlier revision,
    /// otherwise every change. `revisions` are sorted by ordinal; `None` when there are none.
    pub fn default_for(revisions: &[&PullRevision], pull: &PullHead, me: &UserId) -> Option<Self> {
        let latest = revisions.last()?.ordinal;
        let reviewed = pull
            .latest_reviews
            .iter()
            .filter(|r| &r.author == me)
            .find_map(|r| r.commit.as_deref());
        let from = reviewed
            .and_then(|commit| revisions.iter().find(|r| r.head == commit))
            .filter(|r| r.ordinal < latest)
            .map_or(Rev::Base, |r| Rev::V(r.ordinal));
        Some(Self { from, to: latest })
    }

    /// The range a route names, its unset or unknown ends filled in from the default.
    pub fn resolve(at: &ChangesAt, revisions: &[&PullRevision], pull: &PullHead, me: &UserId) -> Option<Self> {
        let default = Self::default_for(revisions, pull, me)?;
        let known = |n: u32| revisions.iter().any(|r| r.ordinal == n);
        let to = match at.to {
            Some(Rev::V(n)) if known(n) => n,
            _ => default.to,
        };
        let from = match at.from {
            Some(Rev::V(n)) if known(n) && n < to => Rev::V(n),
            Some(Rev::Base) => Rev::Base,
            _ => match default.from {
                Rev::V(n) if n < to => Rev::V(n),
                _ => Rev::Base,
            },
        };
        Some(Self { from, to })
    }

    /// Whether the range compares two revisions rather than a revision with its merge base.
    pub fn is_interdiff(&self) -> bool {
        matches!(self.from, Rev::V(_))
    }

    /// What the strip's label says the range is.
    pub fn label(&self, default: Option<Self>, latest: u32) -> String {
        let span = match self.from {
            Rev::Base => format!("base → v{}", self.to),
            Rev::V(n) => format!("v{n} → v{}", self.to),
        };
        if self.from == Rev::Base && self.to == latest {
            return "All changes".to_owned();
        }
        if Some(*self) == default {
            return format!("Since your review ({span})");
        }
        span
    }

    /// The range's ends as strip positions: `base` is 0 and `v{n}` is the revision's place
    /// after it.
    pub fn positions(&self, revisions: &[&PullRevision]) -> (usize, usize) {
        let at = |n: u32| revisions.iter().position(|r| r.ordinal == n).map_or(0, |p| p + 1);
        let from = match self.from {
            Rev::Base => 0,
            Rev::V(n) => at(n),
        };
        (from, at(self.to))
    }

    /// The range at strip positions `(left, right)`.
    pub fn from_positions(revisions: &[&PullRevision], (left, right): (usize, usize)) -> Option<Self> {
        let to = revisions.get(right.checked_sub(1)?)?.ordinal;
        let from = match left {
            0 => Rev::Base,
            n => Rev::V(revisions.get(n - 1)?.ordinal),
        };
        Some(Self { from, to })
    }
}

/// What a revision chip's tooltip says: how it came about and when.
pub fn revision_tip(r: &PullRevision, pusher: Option<&str>) -> String {
    let kind = match r.kind {
        RevisionKind::Opened => "Opened",
        RevisionKind::Push => "Pushed",
        RevisionKind::ForcePush => "Force push",
        RevisionKind::BaseChanged => "Base changed",
        RevisionKind::Reconstructed => "Reconstructed",
    };
    let who = pusher.map(|p| format!(" by {p}")).unwrap_or_default();
    format!("v{}: {kind}{who}, {} · {}", r.ordinal, r.observed_at.format("%b %-d %H:%M"), short(&r.head))
}

/// A commit's short form.
pub fn short(oid: &str) -> &str {
    &oid[..oid.len().min(7)]
}

/// A blob a side of a file is read from.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum BlobRef {
    /// Known by its oid.
    Oid(String),
    /// The blob `path` has at `commit`, for a file one revision of an interdiff doesn't list
    /// when the merge bases differ (plan 16 §5.2).
    At { commit: String, path: String },
}

impl BlobRef {
    /// A key for caches.
    pub fn key(&self) -> String {
        match self {
            Self::Oid(oid) => oid.clone(),
            Self::At { commit, path } => format!("{commit}:{path}"),
        }
    }
}

/// The blobs a file is read from. `None` is a side where the file doesn't exist.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Sides {
    /// A revision against its merge base.
    Plain { left: Option<BlobRef>, right: Option<BlobRef> },
    /// Two revisions, each with its merge base (D155).
    Inter {
        old_base: Option<BlobRef>,
        old_head: Option<BlobRef>,
        new_base: Option<BlobRef>,
        new_head: Option<BlobRef>,
    },
}

impl Sides {
    /// Every blob named, once each, in order.
    pub fn blobs(&self) -> Vec<&BlobRef> {
        let all: Vec<&Option<BlobRef>> = match self {
            Self::Plain { left, right } => vec![left, right],
            Self::Inter { old_base, old_head, new_base, new_head } => vec![old_base, old_head, new_base, new_head],
        };
        let mut out: Vec<&BlobRef> = Vec::new();
        for b in all.into_iter().flatten() {
            if !out.contains(&b) {
                out.push(b);
            }
        }
        out
    }
}

/// One file of the range.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RangeFile {
    pub path: String,
    pub previous_path: Option<String>,
    pub status: FileStatus,
    pub sides: Sides,
    /// GitHub's counts, for a revision against its merge base; an interdiff's come from the
    /// computed diff.
    pub stats: Option<(u32, u32)>,
    /// The larger side's size in bytes.
    pub size: u64,
    pub binary: bool,
    pub generated: bool,
    /// Listed by both revisions of an interdiff with the same blobs: shown dimmed in the tree
    /// and left out of the diff.
    pub unchanged: bool,
    /// GitHub's hunks of the newer revision against its merge base, the lines it takes
    /// comments on; `None` when GitHub sent no patch.
    pub hunks: Option<Vec<Hunk>>,
}

impl RangeFile {
    /// How the file first shows, `lines` being the longer side's once read.
    pub fn fold(&self, lines: Option<usize>) -> Fold {
        Fold::new(self.size, lines, self.binary, self.generated)
    }

    /// The header the diff draws for it, with the computed diff's counts when there are no
    /// others.
    pub fn header(&self, computed: Option<(usize, usize)>, folded: bool) -> FileHeader {
        let status = match self.status {
            FileStatus::Added => view::FileStatus::Added,
            FileStatus::Removed => view::FileStatus::Removed,
            FileStatus::Renamed => view::FileStatus::Renamed,
            FileStatus::Copied => view::FileStatus::Copied,
            FileStatus::Modified | FileStatus::Changed | FileStatus::Unchanged => view::FileStatus::Modified,
        };
        let tag = if self.binary {
            Some("binary")
        } else if self.generated {
            Some("generated")
        } else {
            None
        };
        let (additions, deletions) = match (self.stats, computed) {
            (Some(s), _) => s,
            (None, Some((a, d))) => (a as u32, d as u32),
            (None, None) => (0, 0),
        };
        FileHeader {
            path: self.path.clone().into(),
            old_path: self.previous_path.clone().filter(|_| self.status == FileStatus::Renamed).map(Into::into),
            status,
            tag: tag.map(SharedString::new_static),
            additions,
            deletions,
            folded,
        }
    }
}

/// The files `range` shows, in the file tree's order (folders first, then by name), so the
/// diff and the tree read the same way. `revisions` are sorted by ordinal.
pub fn range_files(revisions: &[&PullRevision], range: RevRange) -> Vec<RangeFile> {
    let Some(new) = revisions.iter().find(|r| r.ordinal == range.to) else {
        return Vec::new();
    };
    let oid = |o: &Option<String>| o.clone().map(BlobRef::Oid);
    let files: Vec<RangeFile> = match range.from {
        Rev::Base => new
            .files
            .iter()
            .map(|f| RangeFile {
                path: f.path.clone(),
                previous_path: f.previous_path.clone(),
                status: f.status,
                sides: Sides::Plain { left: oid(&f.base_blob), right: oid(&f.head_blob) },
                stats: Some((f.additions, f.deletions)),
                size: f.size,
                binary: f.binary,
                generated: f.generated,
                unchanged: false,
                hunks: f.hunks.clone(),
            })
            .collect(),
        Rev::V(n) => {
            let Some(old) = revisions.iter().find(|r| r.ordinal == n) else {
                return Vec::new();
            };
            interdiff_files(old, new)
        }
    };
    let paths: Vec<String> = files.iter().map(|f| f.path.clone()).collect();
    let order = tree_order(&paths);
    let mut slots: Vec<Option<RangeFile>> = files.into_iter().map(Some).collect();
    order.into_iter().filter_map(|ix| slots[ix].take()).collect()
}

/// The union of two revisions' files, each with its four blobs. A file only one revision
/// lists stands at that revision's merge base there (plan 16 §5.2).
fn interdiff_files(old: &PullRevision, new: &PullRevision) -> Vec<RangeFile> {
    let same_base = old.merge_base == new.merge_base;
    let by_path = |r: &PullRevision| -> BTreeMap<String, RevisionFile> {
        r.files.iter().map(|f| (f.path.clone(), f.clone())).collect()
    };
    let (olds, news) = (by_path(old), by_path(new));
    let mut paths: Vec<&String> = news.keys().chain(olds.keys()).collect();
    paths.sort();
    paths.dedup();
    let oid = |o: &Option<String>| o.clone().map(BlobRef::Oid);
    // The blob of `path` at a revision's merge base, from the other revision's base side when
    // the bases agree.
    let at_base = |r: &PullRevision, path: &str, other: &RevisionFile| {
        if same_base {
            oid(&other.base_blob)
        } else {
            Some(BlobRef::At { commit: r.merge_base.clone(), path: other.previous_path.clone().unwrap_or_else(|| path.to_owned()) })
        }
    };
    paths
        .into_iter()
        .map(|path| {
            let (o, n) = (olds.get(path), news.get(path));
            let (old_base, old_head) = match (o, n) {
                (Some(o), _) => (oid(&o.base_blob), oid(&o.head_blob)),
                (None, Some(n)) => {
                    let b = at_base(old, path, n);
                    (b.clone(), b)
                }
                (None, None) => (None, None),
            };
            let (new_base, new_head) = match (n, o) {
                (Some(n), _) => (oid(&n.base_blob), oid(&n.head_blob)),
                (None, Some(o)) => {
                    let b = at_base(new, path, o);
                    (b.clone(), b)
                }
                (None, None) => (None, None),
            };
            let unchanged = o.is_some() && n.is_some() && old_head == new_head && old_base == new_base;
            let either = n.or(o).expect("a path comes from one of the revisions");
            let status = match (o, n) {
                (_, Some(n)) => n.status,
                _ => FileStatus::Modified,
            };
            RangeFile {
                path: path.clone(),
                previous_path: either.previous_path.clone(),
                status,
                sides: Sides::Inter { old_base, old_head, new_base, new_head },
                stats: None,
                size: o.map_or(0, |f| f.size).max(n.map_or(0, |f| f.size)),
                binary: o.is_some_and(|f| f.binary) || n.is_some_and(|f| f.binary),
                generated: either.generated,
                unchanged,
                hunks: n.and_then(|f| f.hunks.clone()),
            }
        })
        .collect()
}

/// The order the file tree shows `paths` in: folders first at each level, then by name.
pub fn tree_order(paths: &[String]) -> Vec<usize> {
    let nodes = metor_gpui::path_tree::PathNodes::new(paths.iter().map(|p| SharedString::from(p.clone())).collect());
    nodes
        .rows(&HashSet::new(), "")
        .into_iter()
        .filter_map(|r| match r.item {
            metor_gpui::path_tree::TreeItem::File(ix) => Some(ix),
            metor_gpui::path_tree::TreeItem::Folder(_) => None,
        })
        .collect()
}

/// Where a thread sits in the diff (plan 17 §5.7).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// Under the file's header: a comment on the whole file.
    File,
    /// After this 0-based line on `side`, the last line of a range.
    Line { side: Side, line: usize },
    /// In the file's fold of threads not on shown lines: outdated, or on a side the range
    /// doesn't show.
    Aside,
}

impl Place {
    /// Where `thread` sits when the range's right side is the head (`right_is_head`) and it
    /// is or isn't an interdiff. Threads anchor to the head and its merge base, so a range
    /// that shows other blobs can't place their lines.
    pub fn of(thread: &ReviewThread, interdiff: bool, right_is_head: bool) -> Self {
        if thread.outdated {
            return Self::Aside;
        }
        match thread.subject {
            ThreadSubject::File => Self::File,
            ThreadSubject::Line { side, line, .. } => {
                let shown = match side {
                    Side::Right => right_is_head,
                    Side::Left => right_is_head && !interdiff,
                };
                match (shown, line.checked_sub(1)) {
                    (true, Some(line)) => Self::Line { side, line: line as usize },
                    _ => Self::Aside,
                }
            }
        }
    }
}

/// What a row of the diff stands for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowRef {
    /// File `n`'s header.
    File(usize),
    /// A notice of file `n`, and what its button does.
    Notice(usize, Option<NoticeAction>),
    /// A fold of context: `index` of the file's [`DiffRows`].
    Gap { file: usize, index: usize },
    /// A line: `index` of the file's [`DiffRows`].
    Line { file: usize, index: usize },
    /// A thread's card.
    Thread { file: usize, thread: ThreadId },
    /// The composer of a new thread on file `n`.
    Composer(usize),
}

impl RowRef {
    /// The file the row belongs to.
    pub fn file(&self) -> usize {
        match self {
            Self::File(f) | Self::Notice(f, _) | Self::Composer(f) => *f,
            Self::Gap { file, .. } | Self::Line { file, .. } | Self::Thread { file, .. } => *file,
        }
    }
}

/// What a notice's button does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeAction {
    /// Diff a large or generated file.
    LoadDiff,
    /// Read the file's blobs again.
    Retry,
    /// Show or hide the threads not on shown lines.
    ToggleAside,
}

/// One side's text and its highlighting.
#[derive(Clone, Copy)]
pub struct SideText<'a> {
    pub text: &'a Text<'a>,
    /// Each line's tokens, from `Token::lines`; `None` draws plain.
    pub spans: Option<&'a [Spans]>,
}

/// A computed diff, ready to draw.
pub struct Shown<'a> {
    pub rows: &'a DiffRows,
    pub old: SideText<'a>,
    pub new: SideText<'a>,
    /// Whether moved blocks are marked.
    pub moves: bool,
    /// Why nothing changed, when nothing did: drawn as a notice.
    pub empty: Option<&'static str>,
    /// A caveat drawn above the lines, such as an interdiff whose rebase conflicted.
    pub note: Option<&'static str>,
}

/// What a file's body is.
pub enum Body<'a> {
    /// Waiting for its blobs or its diff.
    Loading,
    /// Its blobs couldn't be read.
    Failed(&'a str),
    /// Not diffed: binary, too large, or large or generated until asked.
    Folded(Fold, Option<usize>),
    /// Diffed.
    Diff(Shown<'a>),
}

/// Which lines take a comment, and how the range shown maps to the head.
pub type CommentableAt<'a> = (&'a Commentable, crate::review::thread::Mapping);

/// What a file's rows are built from.
pub struct FileInput<'a> {
    pub index: usize,
    pub header: FileHeader,
    pub body: Body<'a>,
    /// The file's threads, in order.
    pub threads: &'a [(ThreadId, &'a ReviewThread)],
    pub interdiff: bool,
    pub right_is_head: bool,
    /// Whether the fold of threads not on shown lines is open.
    pub aside_open: bool,
    /// Where a new thread's composer sits while one is open on this file: under the header,
    /// or after a shown line.
    pub composer: Option<Place>,
    /// The lines GitHub takes comments on, when the range maps to the head: they show a `+`.
    pub commentable: Option<CommentableAt<'a>>,
}

/// A file's rows and what each stands for. A folded file is its header alone.
pub fn file_rows(input: &FileInput) -> (Vec<DiffRow>, Vec<RowRef>) {
    let f = input.index;
    let mut rows = vec![DiffRow::File(input.header.clone())];
    let mut refs = vec![RowRef::File(f)];
    if input.header.folded {
        return (rows, refs);
    }
    let notice = |rows: &mut Vec<DiffRow>, refs: &mut Vec<RowRef>, text: String, action: Option<(NoticeAction, &'static str)>| {
        rows.push(DiffRow::Notice(Notice { text: text.into(), action: action.map(|(_, label)| label.into()) }));
        refs.push(RowRef::Notice(f, action.map(|(a, _)| a)));
    };
    // Where each thread goes, given the lines shown.
    let shown = match &input.body {
        Body::Diff(s) => shown_lines(s.rows),
        _ => HashSet::new(),
    };
    let mut on_file = Vec::new();
    let mut aside = Vec::new();
    let mut on_line: BTreeMap<(Side, usize), Vec<&ThreadId>> = BTreeMap::new();
    for (id, t) in input.threads {
        match Place::of(t, input.interdiff, input.right_is_head) {
            Place::File => on_file.push(id),
            Place::Line { side, line } if shown.contains(&(side, line)) => on_line.entry((side, line)).or_default().push(id),
            _ => aside.push((id, *t)),
        }
    }
    for id in on_file {
        rows.push(DiffRow::Block { side: None });
        refs.push(RowRef::Thread { file: f, thread: id.clone() });
    }
    // A composer on a line that isn't shown sits under the header too, so its text never
    // leaves the view.
    let composer_line = match input.composer {
        Some(Place::Line { side, line }) if shown.contains(&(side, line)) => Some((side, line)),
        _ => None,
    };
    if input.composer.is_some() && composer_line.is_none() {
        rows.push(DiffRow::Block { side: None });
        refs.push(RowRef::Composer(f));
    }
    if !aside.is_empty() {
        let outdated = aside.iter().filter(|(_, t)| t.outdated).count();
        let text = match (outdated, aside.len()) {
            (o, n) if o == n => format!("Outdated · {n}"),
            (0, n) => format!("Not on the lines shown · {n}"),
            (o, n) => format!("Outdated · {o}, not on the lines shown · {}", n - o),
        };
        let label = if input.aside_open { "Hide" } else { "Show" };
        notice(&mut rows, &mut refs, text, Some((NoticeAction::ToggleAside, label)));
        if input.aside_open {
            for (id, t) in &aside {
                let side = match t.subject {
                    ThreadSubject::Line { side: Side::Left, .. } => Some(view::Side::Left),
                    _ => None,
                };
                rows.push(DiffRow::Block { side });
                refs.push(RowRef::Thread { file: f, thread: (*id).clone() });
            }
        }
    }
    match &input.body {
        Body::Loading => notice(&mut rows, &mut refs, "Loading…".to_owned(), None),
        Body::Failed(e) => notice(&mut rows, &mut refs, format!("Couldn't read the file: {e}"), Some((NoticeAction::Retry, "Retry"))),
        Body::Folded(fold, lines) => {
            let (text, action) = folded_notice(*fold, *lines);
            notice(&mut rows, &mut refs, text, action.then_some((NoticeAction::LoadDiff, "Load diff")));
        }
        Body::Diff(s) => match s.empty {
            Some(why) => notice(&mut rows, &mut refs, why.to_owned(), None),
            None => {
                if let Some(note) = s.note {
                    notice(&mut rows, &mut refs, note.to_owned(), None);
                }
                push_lines(f, s, &on_line, (composer_line, input.commentable), &mut rows, &mut refs)
            }
        },
    }
    (rows, refs)
}

/// What a file that isn't diffed says, and whether "Load diff" diffs it.
fn folded_notice(fold: Fold, lines: Option<usize>) -> (String, bool) {
    match fold {
        Fold::Binary => ("Binary file not shown".to_owned(), false),
        Fold::TooLarge => ("Over 10 MiB: comment on the file only".to_owned(), false),
        Fold::Large => (
            match lines {
                Some(n) => format!("Large diff · {} lines", thousands(n)),
                None => "Large diff".to_owned(),
            },
            true,
        ),
        Fold::Generated => ("Generated".to_owned(), true),
        Fold::Open => (String::new(), false),
    }
}

/// `24000` as `24,000`.
pub fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// The 0-based lines of each side a diff shows.
fn shown_lines(rows: &DiffRows) -> HashSet<(Side, usize)> {
    let mut out = HashSet::new();
    for row in &rows.rows {
        if let Row::Line(l) = row {
            if let Some(n) = l.new {
                out.insert((Side::Right, n));
            }
            if let Some(o) = l.old {
                out.insert((Side::Left, o));
            }
        }
    }
    out
}

/// Pushes a diff's lines and folds, each line followed by the threads that end on it.
fn push_lines(
    f: usize,
    s: &Shown,
    on_line: &BTreeMap<(Side, usize), Vec<&ThreadId>>,
    (composer, commentable): (Option<(Side, usize)>, Option<CommentableAt<'_>>),
    rows: &mut Vec<DiffRow>,
    refs: &mut Vec<RowRef>,
) {
    let last = s.rows.rows.len().saturating_sub(1);
    let mut previous: Option<Moved> = None;
    for (index, row) in s.rows.rows.iter().enumerate() {
        match row {
            Row::Gap(gap) => {
                previous = None;
                let up = index < last;
                rows.push(DiffRow::Fold(view::Fold {
                    hidden: gap.len() as u32,
                    up,
                    down: index > 0,
                    scope: up.then(|| scope(s.new.text, gap.new.end)).flatten().map(Into::into),
                }));
                refs.push(RowRef::Gap { file: f, index });
            }
            Row::Line(l) => {
                let moved = l.moved.filter(|_| s.moves);
                let first = match (previous, moved) {
                    (_, None) => false,
                    (Some(Moved::To(a)), Some(Moved::To(b))) | (Some(Moved::From(a)), Some(Moved::From(b))) => b != a + 1,
                    _ => true,
                };
                previous = moved;
                let mut line = line_row(l, s, moved, first);
                line.commentable = commentable.is_some_and(|(c, m)| crate::review::thread::line_commentable(&line, c, m));
                rows.push(DiffRow::Line(line));
                refs.push(RowRef::Line { file: f, index });
                for key in [l.new.map(|n| (Side::Right, n)), l.old.map(|o| (Side::Left, o))].into_iter().flatten() {
                    for id in on_line.get(&key).into_iter().flatten() {
                        rows.push(DiffRow::Block { side: Some(view_side(key.0)) });
                        refs.push(RowRef::Thread { file: f, thread: (*id).clone() });
                    }
                }
                // A new thread's composer sits after the threads already on its line.
                let on = |side: Side, n: Option<usize>| n.is_some_and(|n| composer == Some((side, n)));
                let here = match l.kind {
                    LineKind::Removed => on(Side::Left, l.old),
                    _ => on(Side::Right, l.new),
                };
                if here {
                    rows.push(DiffRow::Block { side: None });
                    refs.push(RowRef::Composer(f));
                }
            }
        }
    }
}

fn view_side(side: Side) -> view::Side {
    match side {
        Side::Left => view::Side::Left,
        Side::Right => view::Side::Right,
    }
}

/// One line's row: its text from its side, tokens, changed words, move mark and rebase mark.
fn line_row(l: &LineRow, s: &Shown, moved: Option<Moved>, first: bool) -> DiffLine {
    let (side, at) = match (l.kind, l.old, l.new) {
        (LineKind::Removed, Some(o), _) => (&s.old, o),
        (_, _, Some(n)) => (&s.new, n),
        (_, Some(o), None) => (&s.old, o),
        _ => (&s.new, 0),
    };
    let text = side.text.line(at);
    let spans = side.spans.and_then(|spans| spans.get(at)).cloned();
    let kind = match l.kind {
        LineKind::Context => view::LineKind::Context,
        LineKind::Added => view::LineKind::Added,
        LineKind::Removed => view::LineKind::Removed,
    };
    let mut line = DiffLine::new(kind, l.old.map(|o| o as u32 + 1), l.new.map(|n| n as u32 + 1), "");
    let tabs = Tabs::new(text);
    line.text = tabs.text(text).into();
    if let Some(spans) = spans {
        line.tokens = match tabs.is_identity() {
            true => spans,
            false => spans.iter().map(|(r, t)| (tabs.range(r), *t)).collect::<Vec<_>>().into(),
        };
    }
    line.changed = l.inline.iter().map(|r| tabs.range(r)).collect();
    line.moved = moved.map(|m| MoveMark {
        label: first.then(|| match m {
            Moved::From(o) => format!("moved from line {} ↗", o + 1).into(),
            Moved::To(n) => format!("moved to line {} ↗", n + 1).into(),
        }),
    });
    line.rebase = l.rebase;
    line
}

/// The scope a hunk starting at 0-based `line` is in, as git finds a hunk's function name: the
/// nearest line above it that starts with a letter, `_` or `$`.
pub fn scope(text: &Text, line: usize) -> Option<String> {
    let start = line.min(text.len());
    (start.saturating_sub(1000)..start).rev().map(|i| text.line(i)).find_map(|l| {
        let first = l.chars().next()?;
        (first.is_alphabetic() || first == '_' || first == '$').then(|| {
            let trimmed = l.trim_end().trim_end_matches('{').trim_end();
            match trimmed.char_indices().nth(60) {
                Some((at, _)) => format!("{}…", &trimmed[..at]),
                None => trimmed.to_owned(),
            }
        })
    })
}

/// A line's tabs expanded to [`TAB_WIDTH`] columns, with its byte offsets mapped across.
pub struct Tabs {
    /// The new offset of each old byte offset, and one past the end; empty when the line has
    /// no tabs.
    map: Vec<usize>,
}

impl Tabs {
    pub fn new(line: &str) -> Self {
        if !line.contains('\t') {
            return Self { map: Vec::new() };
        }
        let mut map = Vec::with_capacity(line.len() + 1);
        let (mut at, mut column) = (0, 0);
        for (i, c) in line.char_indices() {
            while map.len() < i {
                map.push(at);
            }
            map.push(at);
            if c == '\t' {
                let n = TAB_WIDTH - column % TAB_WIDTH;
                at += n;
                column += n;
            } else {
                at += c.len_utf8();
                column += 1;
            }
        }
        while map.len() <= line.len() {
            map.push(at);
        }
        Self { map }
    }

    pub fn is_identity(&self) -> bool {
        self.map.is_empty()
    }

    /// The line with its tabs expanded.
    pub fn text(&self, line: &str) -> String {
        if self.is_identity() {
            return line.to_owned();
        }
        let mut out = String::with_capacity(line.len() + 8);
        let mut column = 0;
        for c in line.chars() {
            if c == '\t' {
                let n = TAB_WIDTH - column % TAB_WIDTH;
                out.extend(std::iter::repeat_n(' ', n));
                column += n;
            } else {
                out.push(c);
                column += 1;
            }
        }
        out
    }

    /// `r` of the old line, in the expanded line.
    pub fn range(&self, r: &Range<usize>) -> Range<usize> {
        if self.is_identity() {
            return r.clone();
        }
        let at = |i: usize| self.map.get(i).copied().unwrap_or_else(|| self.map.last().copied().unwrap_or(0));
        at(r.start)..at(r.end)
    }
}

/// Whether row `ix` is a changed line.
fn is_change(rows: &[DiffRow], ix: usize) -> bool {
    matches!(rows.get(ix), Some(DiffRow::Line(l)) if l.kind != view::LineKind::Context)
}

/// The first row of the next (or, backward, the previous) run of changed lines from `from`,
/// across files: `J` and `K`. With no cursor, forward starts at the top.
pub fn next_change(rows: &[DiffRow], from: Option<usize>, forward: bool) -> Option<usize> {
    let starts = |i: usize| is_change(rows, i) && (i == 0 || !is_change(rows, i - 1));
    match (forward, from) {
        (true, None) => (0..rows.len()).find(|&i| starts(i)),
        (true, Some(at)) => (at + 1..rows.len()).find(|&i| starts(i)),
        (false, None) => (0..rows.len()).rev().find(|&i| starts(i)),
        (false, Some(at)) => (0..at).rev().find(|&i| starts(i)),
    }
}

/// The header row of the next or previous file from `from`: `N` and `P`. Backward from inside
/// a file goes to the file before it, not its own header.
pub fn next_file(refs: &[RowRef], from: Option<usize>, forward: bool) -> Option<usize> {
    let header = |i: usize| matches!(refs.get(i), Some(RowRef::File(_)));
    match (forward, from) {
        (true, None) => (0..refs.len()).find(|&i| header(i)),
        (true, Some(at)) => (at + 1..refs.len()).find(|&i| header(i)),
        (false, None) => (0..refs.len()).rev().find(|&i| header(i)),
        (false, Some(at)) => {
            let own = (0..=at.min(refs.len().saturating_sub(1))).rev().find(|&i| header(i))?;
            (0..own).rev().find(|&i| header(i))
        }
    }
}

/// The next or previous card of a thread `open` says is unresolved: `⇧N` and `⇧P`.
pub fn next_thread(refs: &[RowRef], from: Option<usize>, forward: bool, open: impl Fn(&ThreadId) -> bool) -> Option<usize> {
    let hit = |i: usize| matches!(&refs[i], RowRef::Thread { thread, .. } if open(thread));
    match (forward, from) {
        (true, None) => (0..refs.len()).find(|&i| hit(i)),
        (true, Some(at)) => (at + 1..refs.len()).find(|&i| hit(i)),
        (false, None) => (0..refs.len()).rev().find(|&i| hit(i)),
        (false, Some(at)) => (0..at.min(refs.len())).rev().find(|&i| hit(i)),
    }
}

/// The row of a 1-based `line` on `side` of file `file`, when shown.
pub fn row_of_line(rows: &[DiffRow], refs: &[RowRef], file: usize, side: Side, line: u32) -> Option<usize> {
    refs.iter().enumerate().find_map(|(i, r)| match (r, &rows[i]) {
        (RowRef::Line { file: f, .. }, DiffRow::Line(l)) if *f == file => {
            let n = match side {
                Side::Left => l.old,
                Side::Right => l.new,
            };
            (n == Some(line)).then_some(i)
        }
        _ => None,
    })
}

/// The index of the gap of `rows` hiding 0-based `line` on `side`.
pub fn gap_holding(rows: &DiffRows, side: Side, line: usize) -> Option<usize> {
    rows.rows.iter().position(|r| match r {
        Row::Gap(g) => match side {
            Side::Left => g.old.contains(&line),
            Side::Right => g.new.contains(&line),
        },
        Row::Line(_) => false,
    })
}

/// Every place `query` occurs in the lines' text, in row order. Without `case_sensitive`,
/// ASCII letters match either case.
pub fn find(rows: &[DiffRow], query: &str, case_sensitive: bool) -> Vec<FindMatch> {
    if query.is_empty() {
        return Vec::new();
    }
    let fold = |s: &str| if case_sensitive { s.to_owned() } else { s.to_ascii_lowercase() };
    let needle = fold(query);
    let mut out = Vec::new();
    for (row, r) in rows.iter().enumerate() {
        let DiffRow::Line(l) = r else {
            continue;
        };
        let hay = fold(&l.text);
        let mut at = 0;
        while let Some(i) = hay[at..].find(&needle) {
            let start = at + i;
            out.push(FindMatch { row, range: start..start + needle.len() });
            at = start + needle.len().max(1);
        }
    }
    out
}

/// The tokens of each line of `text`, highlighted whole, or `None` for a language without a
/// grammar or a file too long to highlight (plan 17 §5.5).
pub fn highlight(path: &str, text: &Text) -> Option<Rc<[Spans]>> {
    let language = metor_gpui::Token::language_for_path(path)?;
    if text.len() > HIGHLIGHT_MAX_LINES {
        return None;
    }
    Some(metor_gpui::Token::lines(language, text.as_str()).into())
}

#[cfg(test)]
mod tests;
