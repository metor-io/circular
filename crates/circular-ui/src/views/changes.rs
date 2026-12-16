//! A pull request's Changes (plan 17 §5): the revision strip and display controls, the file
//! tree, and the diff of every file in one scroll.
//!
//! Rows draw as soon as they can. Headers come from the revision at once; a file's blobs are
//! read by the batch route, files near the view first; its diff is computed when both sides
//! are in, and its highlighting after that, each in slices of the foreground executor short
//! enough that wasm's one thread keeps drawing (§5.8). Threads sit in place as cards (§5.7);
//! a new comment is a draft in the pending review unless it is posted at once (D170), and viewed
//! marks fold files as the review goes (§5.11).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

use circular_types::api::BlobText;
use circular_types::diff::{
    self as cdiff, COLLAPSE_LINES, DiffOptions, DiffRows, FileDiff, Fold, Interdiff, InterdiffMode, LineDiff, Moved, Row,
    Side, Text, Whitespace,
};
use circular_client::PullEdit;
use circular_types::diff::Commentable;
use circular_types::pull::{PullRevision, PullViewer, ReviewThread, ThreadSubject, ViewedState};
use circular_types::review::{ApplySuggestions, MarkViewed, NewReply, NewThread, ReviewEvent, SubmitReview};
use circular_types::ReviewCommentId;
use metor_gpui::inspector::rows::{CommandRow, HeaderRow, InspectorRow, TextRow};
use std::sync::Arc;
use circular_types::codes::Code;
use circular_types::{PullId, RepoId, Slug, ThreadId, UserId};
use gpui::{
    AnyElement, App, AppContext, ClipboardItem, Context, Entity, EntityId, FocusHandle, Focusable, Hsla, IntoElement,
    KeyDownEvent, Pixels, Point, Render, SharedString, Subscription, Task, WeakEntity, Window, div, prelude::*, px,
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
use crate::review::changes::{Body, BlobRef, FileInput, NoticeAction, Place, RangeFile, RevRange, RowRef, Shown, SideText, Sides};
use crate::review::thread::{self as rt, Card, CommentAt, ComposerFor, Mapping};
use crate::review::suggest;
use crate::route::{ChangesAt, LineAt, PullView, Rev};
use crate::settings::Settings;
use crate::views::common::{PROSE, SMALL, TEXT, hold_key, icon_action, selector};
use crate::views::menu::{self, Choice, Kind, Pick};
use crate::views::thread::{Composer, ComposerEvent};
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

/// Files with more lines than this are diffed and highlighted across slices.
const STAGE_LINES: usize = 3_000;
/// Moved blocks need a second diff, skipped for files longer than this.
const MOVES_MAX_LINES: usize = 5_000;
/// Diff steps word-diffed per step of a staged diff.
const INLINE_STEPS: usize = 256;
/// Lines highlighted per step of a staged highlight; a step ends at an unindented line.
const HIGHLIGHT_CHUNK: usize = 300;
/// The blob cache's cap, in bytes of text.
const BLOB_BYTES: usize = 64 << 20;
/// The diff cache's cap, in diffs.
const DIFF_COUNT: usize = 256;
/// The highlight cache's cap, in lines.
const SPAN_LINES: usize = 500_000;

/// A large file's diff or highlight, carried across slices so the web build never blocks
/// a frame on one file (§5.8).
enum Staged {
    Diff(Box<StagedDiff>),
    Highlight(StagedHighlight),
}

struct StagedDiff {
    f: usize,
    key: String,
    old: Rc<str>,
    new: Rc<str>,
    old_key: Option<String>,
    new_key: Option<String>,
    /// The line diff, once its step has run.
    line: Option<LineDiff>,
    inline: Vec<cdiff::InlineChange>,
    /// The first diff step not yet word-diffed.
    next: usize,
    moves: bool,
}

struct StagedHighlight {
    f: usize,
    key: String,
    language: &'static str,
    text: Rc<str>,
    /// The byte offset highlighted up to, at a line start.
    at: usize,
    done: Vec<Spans>,
}

/// Where a highlight step from `at` ends: after about `lines` lines, at the start of the
/// next unindented line, so a step rarely splits a construct the highlighter needs whole.
fn chunk_end(text: &str, at: usize, lines: usize) -> usize {
    let rest = &text[at..];
    let mut offset = 0;
    for (n, line) in rest.split_inclusive('\n').enumerate() {
        let starts_item = line.chars().next().is_some_and(|c| !c.is_whitespace() && c != '}' && c != ')' && c != ']');
        if n >= lines && starts_item {
            return at + offset;
        }
        // Give up on a boundary after twice the lines: some files never unindent.
        if n >= lines * 2 {
            return at + offset;
        }
        offset += line.len();
    }
    text.len()
}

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
    /// A caveat over the lines: an interdiff whose rebase conflicted compares head to head.
    note: Option<&'static str>,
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

/// The diff's rows, which [`DiffView`] draws, with what its cards and headers show.
pub struct Rows {
    rows: Vec<DiffRow>,
    refs: Vec<RowRef>,
    /// Each file's first row, and the row count at the end.
    starts: Vec<usize>,
    cards: HashMap<ThreadId, Card>,
    /// Resolved threads unfolded.
    open: HashSet<ThreadId>,
    /// Unresolved threads per file, drafts included.
    counts: Vec<u32>,
    /// Each file's viewed mark; `None` before the viewer is known.
    viewed: Vec<Option<ViewedState>>,
    readers: HashMap<String, Editor>,
    links: LinkHandler,
    /// Logins and avatars of the cards' authors.
    people: HashMap<UserId, (String, String)>,
    me: UserId,
    /// The composer, wherever it is: a new thread's row, a card's reply or an edit.
    composer: Option<Entity<Composer>>,
    host: WeakEntity<Changes>,
    /// Threads by bots and AI reviewers show in full (D176).
    ai_expanded: bool,
    /// Outdated threads' original lines, numbered, read from the commit they were written on.
    originals: HashMap<ThreadId, Vec<(u32, String)>>,
    /// Each suggestion's box in the batch (plan 17 §6.3): checked, or why it can't be.
    /// Empty when the caller can't apply suggestions.
    marks: std::collections::BTreeMap<String, (bool, Option<suggest::Refusal>)>,
}

impl Rows {
    pub fn rows(&self) -> &[DiffRow] {
        &self.rows
    }

    pub fn refs(&self) -> &[RowRef] {
        &self.refs
    }

    /// The cards shown, by thread.
    pub fn cards(&self) -> &HashMap<ThreadId, Card> {
        &self.cards
    }

    fn person(&self, user: Option<&UserId>) -> (String, String) {
        user.and_then(|u| self.people.get(u)).cloned().unwrap_or_else(|| ("ghost".to_owned(), String::new()))
    }

    /// A comment's text, laid out as Markdown from the readers' cache.
    fn reader(&mut self, key: &str, text: &str, placeholder: &str, cx: &App) -> &Editor {
        let links = self.links.clone();
        let reader = self.readers.entry(key.to_owned()).or_insert_with(|| {
            let mut e = Editor::new(placeholder, cx).with_scale(PROSE);
            e.on_link(links);
            e
        });
        if reader.field.text != text {
            reader.field.set_text(text);
        }
        reader
    }

    /// A thread's card (plan 17 §6.1): each comment with its author, pills and menu, its text
    /// editable in place when it is the caller's; then "Reply…" and Resolve.
    fn render_card(&mut self, ix: usize, id: &ThreadId, cx: &mut Context<DiffView<Self>>) -> AnyElement {
        let Some(card) = self.cards.get(id).cloned() else {
            return div().into_any_element();
        };
        let theme = theme(cx);
        let resolved = card.thread.resolved;
        // Resolved threads, and those a bot or an AI reviewer started or GitHub hides, fold to
        // one line until clicked (D176).
        let fold = rt::Fold::of(&card.comments, self.ai_expanded);
        let open = (!resolved && fold.is_open()) || self.open.contains(id);
        let editing = self.composer.as_ref().map(|c| (c.clone(), c.read(cx).what.clone()));
        let toggle = {
            let id = id.clone();
            cx.listener(move |view: &mut DiffView<Rows>, _, _, cx| {
                let rows = view.delegate_mut();
                if !rows.open.remove(&id) {
                    rows.open.insert(id.clone());
                }
                view.remeasure(ix, cx);
            })
        };
        let mut col = crate::views::thread::card_frame(cx).id(("thread-card", ix));
        let mut head = div().flex().flex_row().items_center().gap(px(6.0)).text_size(px(SMALL)).text_color(theme.text_tertiary);
        let mut has_head = false;
        if card.thread.outdated {
            let s = &card.thread;
            let lines = match &s.original {
                ThreadSubject::File => "the file".to_owned(),
                ThreadSubject::Line { line, start: Some(start), .. } if start.line != *line => format!("lines {}–{line}", start.line),
                ThreadSubject::Line { line, .. } => format!("line {line}"),
            };
            let commit = s.original_commit.as_deref().map(|c| format!(" of {}", core::short(c))).unwrap_or_default();
            head = head
                .child(Icon::Comment.svg(11.0, theme.text_tertiary))
                .child(format!("{} · {lines}{commit}", s.path))
                .child(pill("Outdated", theme.text_secondary, &theme));
            has_head = true;
        }
        let folds = resolved || !fold.is_open();
        if folds {
            let first = card.comments.first();
            let words = if resolved {
                let by = self.person(card.thread.resolved_by.as_ref()).0;
                let n = card.comments.len();
                format!("Resolved by {by} · {n} comment{}", if n == 1 { "" } else { "s" })
            } else {
                fold.line(&self.person(first.and_then(|c| c.author.as_ref())).0, &card.comments)
            };
            let tag = first.and_then(rt::CardComment::pill).filter(|_| !resolved);
            // The whole line unfolds it, as Linear's folded rows do.
            head = head.child(
                div()
                    .id(("thread-fold", ix))
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .cursor_pointer()
                    .on_click(toggle)
                    .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(words))
                    .children(tag.map(|t| pill(t, theme.text_secondary, &theme)))
                    .child(if open { Icon::ChevronUp } else { Icon::ChevronDown }.svg(11.0, theme.text_secondary)),
            );
            has_head = true;
        }
        if has_head {
            col = col.child(head);
        }
        if !open {
            return col.into_any_element();
        }
        // An outdated thread shows the lines it was written on, read from its commit (§5.7).
        if card.thread.outdated
            && let Some(lines) = self.originals.get(id)
        {
            col = col.child(original_lines(lines, &theme));
        }
        let host = self.host.clone();
        for (k, c) in card.comments.iter().enumerate() {
            let (login, avatar) = self.person(c.author.as_ref());
            let mine = c.author.as_ref() == Some(&self.me);
            // A comment on its way is drawn as it will be once GitHub has it (D103): one posted
            // at once is from just now, and its menu waits, inert, until it has an id.
            let at = c.at.or((c.sending && !c.pending).then(platform::now));
            let when = at.map(|at| crate::views::issue::ago(at, platform::now()));
            let sending = c.sending;
            let menu = {
                let (host, card, comment) = (host.clone(), id.clone(), c.id.clone());
                icon_action(("comment-menu", ix * 1000 + k), Icon::VerticalChevrons, "More", cx).on_click(move |e, window, cx| {
                    cx.stop_propagation();
                    if sending {
                        return;
                    }
                    let at = e.position();
                    let _ = host.update(cx, |h, cx| h.open_comment_menu(card.clone(), comment.clone(), at, window, cx));
                })
            };
            let byline = div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(Avatar::new(login.clone()).url(avatar).size(16.0))
                .child(div().text_color(theme.text_primary).child(login))
                .children(c.pill().map(|t| pill(t, theme.text_secondary, &theme)))
                .when(c.pending, |r| r.child(pill("Pending", theme.state_color(StateTone::Queued), &theme)))
                .children(when.map(|w| div().text_size(px(SMALL)).text_color(theme.text_tertiary).child(w)))
                .when(c.edited, |r| r.child(div().text_size(px(SMALL)).text_color(theme.text_tertiary).child("edited")))
                .child(div().flex_1())
                .children(self.marks.get(&c.id).map(|(checked, refusal)| {
                    let (host, comment) = (host.clone(), c.id.clone());
                    batch_box(("batch", ix * 1000 + k), *checked, *refusal, &theme).on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        let _ = host.update(cx, |h, cx| h.toggle_batch(&comment, cx));
                    })
                }))
                .child(menu);
            let body: AnyElement = match &editing {
                Some((composer, ComposerFor::Edit { comment, .. })) if *comment == c.id => composer.clone().into_any_element(),
                _ => {
                    let editable = mine && !c.sending;
                    let (host, card, comment) = (host.clone(), id.clone(), c.id.clone());
                    let reader = self.reader(&c.id, &c.body, "", cx);
                    div()
                        .when(editable, |d| d.cursor_text())
                        .child(reader.idle_element(move |_, _, window, cx| {
                            if editable {
                                let _ = host.update(cx, |h, cx| h.start_edit(card.clone(), comment.clone(), window, cx));
                            }
                        }))
                        .into_any_element()
                }
            };
            col = col.child(div().flex().flex_col().gap(px(4.0)).child(byline).child(body));
        }
        if card.draft {
            return col.into_any_element();
        }
        let footer: AnyElement = match &editing {
            Some((composer, ComposerFor::Reply { thread })) if thread == id => composer.clone().into_any_element(),
            _ => {
                let placeholder = self.reader("reply-placeholder", "", "Reply…", cx).static_element();
                let (reply_host, resolve_host, reply_id, resolve_id) = (host.clone(), host.clone(), id.clone(), id.clone());
                let hover = theme.selection_bg;
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .id(("reply", ix))
                            .flex_1()
                            .min_w_0()
                            .cursor_text()
                            .child(placeholder)
                            .on_click(move |_, window, cx| {
                                let _ = reply_host.update(cx, |h, cx| h.start_reply(reply_id.clone(), window, cx));
                            }),
                    )
                    .child(
                        div()
                            .id(("resolve", ix))
                            .flex_none()
                            .h(px(CONTROL_HEIGHT - 4.0))
                            .px(px(8.0))
                            .flex()
                            .items_center()
                            .rounded(px(metor_gpui::CONTROL_RADIUS))
                            .border_1()
                            .border_color(theme.border_primary)
                            .bg(theme.bg_elevated)
                            .text_size(px(SMALL))
                            .text_color(theme.text_secondary)
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover))
                            .tooltip(|_, cx| TooltipText::build("Resolve or unresolve (X)".into(), cx))
                            .child(if resolved { "Unresolve" } else { "Resolve" })
                            .on_click(move |_, _, cx| {
                                let _ = resolve_host.update(cx, |h, cx| h.resolve(resolve_id.clone(), cx));
                            }),
                    )
                    .into_any_element()
            }
        };
        col.child(footer).into_any_element()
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
        match self.refs.get(ix).cloned() {
            Some(RowRef::Composer(_)) => match &self.composer {
                Some(c) => crate::views::thread::card_frame(cx).child(c.clone()).into_any_element(),
                None => div().into_any_element(),
            },
            Some(RowRef::Thread { thread, .. }) => self.render_card(ix, &thread, cx),
            _ => div().into_any_element(),
        }
    }

    fn render_header_end(&mut self, ix: usize, _window: &mut Window, cx: &mut Context<DiffView<Self>>) -> Option<AnyElement> {
        let RowRef::File(f) = self.refs.get(ix)? else {
            return None;
        };
        let f = *f;
        let n = self.counts.get(f).copied().unwrap_or(0);
        let theme = theme(cx);
        let state = self.viewed.get(f).copied().flatten();
        let host = self.host.clone();
        let viewed = viewed_box(("viewed", ix), state, "Viewed", &theme).on_click(move |_, _, cx| {
            cx.stop_propagation();
            let _ = host.update(cx, |h, cx| h.toggle_viewed(f, cx));
        });
        Some(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .text_size(px(SMALL))
                .text_color(theme.text_secondary)
                .when(n > 0, |d| {
                    d.child(div().flex().flex_row().items_center().gap(px(3.0)).child(Icon::Comment.svg(11.0, theme.text_secondary)).child(n.to_string()))
                })
                .child(viewed)
                .into_any_element(),
        )
    }
}

/// A file's viewed mark (plan 17 §5.11): an empty box, a checked one, or an amber one for a
/// file that changed since it was viewed, with `label` after it. The caller adds the click.
fn viewed_box(id: impl Into<gpui::ElementId>, state: Option<ViewedState>, label: &'static str, theme: &metor_gpui::Theme) -> gpui::Stateful<gpui::Div> {
    let amber = theme.state_color(StateTone::Queued);
    let (fill, border, tip) = match state {
        Some(ViewedState::Viewed) => (Some(theme.control_active), theme.control_active, "Viewed (V)"),
        Some(ViewedState::Dismissed) => (None, amber, "Changed since you viewed it (V)"),
        _ => (None, theme.text_tertiary, "Mark viewed (V)"),
    };
    let check = div()
        .flex_none()
        .size(px(12.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(3.0))
        .border_1()
        .border_color(border)
        .when_some(fill, |d, f| d.bg(f).child(Icon::Check.svg(9.0, theme.bg_primary)));
    div()
        .id(id)
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .cursor_pointer()
        .tooltip(move |_, cx| TooltipText::build(tip.into(), cx))
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(check)
        .when(!label.is_empty(), |d| {
            d.child(div().text_color(if state == Some(ViewedState::Dismissed) { amber } else { theme.text_secondary }).child(label))
        })
}

/// A suggestion's box in the batch to apply (plan 17 §6.3): checked, empty, or dimmed with
/// why it can't join.
fn batch_box(id: impl Into<gpui::ElementId>, checked: bool, refusal: Option<suggest::Refusal>, theme: &metor_gpui::Theme) -> gpui::Stateful<gpui::Div> {
    let tip: SharedString = match refusal {
        Some(r) => r.label().into(),
        None if checked => "In the batch to apply".into(),
        None => "Add to the batch to apply".into(),
    };
    let border = if checked { theme.control_active } else { theme.text_tertiary };
    let check = div()
        .flex_none()
        .size(px(12.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(3.0))
        .border_1()
        .border_color(border)
        .when(checked, |d| d.bg(theme.control_active).child(Icon::Check.svg(9.0, theme.bg_primary)));
    div()
        .id(id)
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .text_size(px(SMALL))
        .text_color(theme.text_secondary)
        .when(refusal.is_some(), |d| d.opacity(0.5))
        .when(refusal.is_none(), |d| d.cursor_pointer())
        .tooltip(move |_, cx| TooltipText::build(tip.clone(), cx))
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(check)
        .child("Apply")
}

/// A small tag in the card's header.
fn pill(text: &'static str, color: Hsla, theme: &metor_gpui::Theme) -> gpui::Div {
    div()
        .px(px(5.0))
        .rounded(px(metor_gpui::row::PILL_RADIUS))
        .border_1()
        .border_color(theme.border_primary)
        .text_size(px(SMALL))
        .text_color(color)
        .child(text)
}

/// An outdated thread's original lines, numbered, in the diff's code font: what the comment
/// was written on.
fn original_lines(lines: &[(u32, String)], theme: &metor_gpui::Theme) -> gpui::Div {
    let width = lines.iter().map(|(n, _)| n.to_string().len()).max().unwrap_or(1);
    div()
        .flex()
        .flex_col()
        .p(px(6.0))
        .rounded(px(metor_gpui::CONTROL_RADIUS))
        .border_1()
        .border_color(theme.border_primary)
        .bg(theme.bg_secondary)
        .text_size(px(SMALL))
        .children(lines.iter().map(|(n, text)| {
            div()
                .flex()
                .flex_row()
                .gap(px(8.0))
                .whitespace_nowrap()
                .overflow_hidden()
                .child(div().flex_none().text_color(theme.text_tertiary).child(format!("{n:>width$}")))
                .child(div().text_color(theme.text_secondary).child(core::Tabs::new(text).text(text)))
        }))
}

/// One file of the tree.
#[derive(Clone, Default)]
struct TreeFile {
    status: Option<metor_gpui::diff::FileStatus>,
    stats: Option<(u32, u32)>,
    threads: u32,
    dimmed: bool,
    viewed: Option<ViewedState>,
}

/// The file tree's rows beside their names.
pub struct Tree {
    files: Vec<TreeFile>,
    host: WeakEntity<Changes>,
}

impl PathTreeDelegate for Tree {
    fn leading(&mut self, item: &TreeItem, _window: &mut Window, cx: &mut Context<PathTree<Self>>) -> Option<AnyElement> {
        let TreeItem::File(ix) = item else {
            return None;
        };
        let f = *ix;
        let state = self.files.get(f)?.viewed;
        let theme = theme(cx);
        let host = self.host.clone();
        Some(
            viewed_box(("tree-viewed", f), state, "", &theme)
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    let _ = host.update(cx, |h, cx| h.toggle_viewed(f, cx));
                })
                .into_any_element(),
        )
    }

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
    /// Each cache's keys, oldest first, to trim them to their caps.
    blob_order: std::collections::VecDeque<String>,
    diff_order: std::collections::VecDeque<String>,
    span_order: std::collections::VecDeque<String>,
    /// A large file's diff or highlight under way.
    staged: Option<Staged>,
    /// The cards as last built, to notice a change.
    cards: Vec<(ThreadId, Card)>,
    /// Outdated threads whose original lines have been asked for.
    originals_asked: HashSet<ThreadId>,
    /// Suggestions picked to apply in one commit, by comment id in the order picked.
    batch: Vec<String>,
    /// Why the last apply failed, shown in the tray until the batch changes.
    batch_error: Option<String>,
    /// The viewed marks as last shown, to notice a change.
    viewed_seen: Option<std::collections::BTreeMap<String, ViewedState>>,
    /// Whether files viewed when the range showed have been folded, once the viewer is known.
    folded_viewed: bool,
    /// The composer, while one is open, and where a new thread's sits.
    composer: Option<Entity<Composer>>,
    composer_at: Option<(usize, Place)>,
    focus_composer: bool,
    _composer: Option<Subscription>,
    /// A folder's menu to open, asked for where no window was at hand.
    pending_folder: Option<(SharedString, Point<Pixels>)>,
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
    /// A thread whose card the goal is, rather than its line: a draft the review card jumps to.
    goal_thread: Option<ThreadId>,
    menu: Option<Entity<Inspector>>,
    /// A file header's menu to open, asked for where no window was at hand.
    pending_menu: Option<(usize, Point<Pixels>)>,
    /// Files whose rows wait to be rebuilt.
    dirty: BTreeSet<usize>,
    loading: bool,
    working: bool,
    refocus: bool,
    /// Gives the keys back to the diff once the composer has closed.
    refocus_diff: bool,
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
            viewed: Vec::new(),
            readers: HashMap::new(),
            links,
            people: HashMap::new(),
            me: me.clone(),
            composer: None,
            host: cx.weak_entity(),
            ai_expanded: Settings::get(cx).ai_expanded,
            originals: HashMap::new(),
            marks: Default::default(),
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
        let host = cx.weak_entity();
        let tree = cx.new(|cx| PathTree::new(Vec::new(), Tree { files: Vec::new(), host }, cx));
        let find = cx.new(FindBar::new);
        let subscriptions = vec![
            cx.observe(&workspace, |this, _, cx| this.refresh(cx)),
            cx.subscribe(&diff, |this, _, event: &DiffEvent, cx| this.on_diff(event, cx)),
            cx.subscribe(&tree, |this, _, event: &PathTreeEvent, cx| this.on_tree(event, cx)),
            cx.subscribe(&find, |this, _, event: &FindEvent, cx| this.on_find(event, cx)),
            // Overview's "Show AI comments expanded" reaches the cards here too.
            cx.observe_global::<Settings>(|this, cx| {
                let on = Settings::get(cx).ai_expanded;
                if this.diff.read(cx).delegate().ai_expanded != on {
                    this.set_ai_expanded(on, cx);
                }
            }),
        ];
        let mut view = Self {
            workspace,
            slug,
            pull,
            repo,
            me,
            home,
            goal: (at.file.is_some() || at.line.is_some()).then(|| at.clone()),
            goal_thread: None,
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
            blob_order: Default::default(),
            diff_order: Default::default(),
            span_order: Default::default(),
            staged: None,
            cards: Vec::new(),
            originals_asked: HashSet::new(),
            batch: Vec::new(),
            batch_error: None,
            viewed_seen: None,
            folded_viewed: false,
            composer: None,
            composer_at: None,
            focus_composer: false,
            _composer: None,
            pending_folder: None,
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
            refocus_diff: false,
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
        if self.rebuild_cards(cx) {
            let n = self.slots.len();
            self.apply(0..n, cx);
        }
        self.follow_viewer(cx);
        cx.notify();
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
        self.close_composer(cx);
        self.folded_viewed = false;
        self.viewed_seen = None;
        self.fold_viewed(cx);
        self.rebuild_cards(cx);
        // An interdiff's unchanged files sit apart, folded, under one folder (§5.3).
        let unchanged = match range.from {
            Rev::V(v) if self.slots.iter().any(|s| s.file.unchanged) => Some(format!("Unchanged since v{v}/")),
            _ => None,
        };
        let paths: Vec<SharedString> = self
            .slots
            .iter()
            .map(|s| match (&unchanged, s.file.unchanged) {
                (Some(folder), true) => SharedString::from(format!("{folder}{}", s.file.path)),
                _ => SharedString::from(s.file.path.clone()),
            })
            .collect();
        let tree_files = self.tree_files(cx);
        self.tree.update(cx, |t, cx| {
            t.set_paths(paths, cx);
            // The tree may join the folder with a lone folder inside it.
            let top = unchanged.and_then(|u| {
                t.rows().iter().find_map(|r| match &r.item {
                    TreeItem::Folder(f) if r.depth == 0 && f.starts_with(u.as_str()) => Some(f.clone()),
                    _ => None,
                })
            });
            if let Some(folder) = top {
                t.set_folded(folder, true, cx);
            }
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
        let mut note = None;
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
                if inter.mode == InterdiffMode::RebaseConflict {
                    note = Some("The rebase conflicted here: head against head, with the base's changes marked");
                }
                (left, nh.clone(), diff, left_key, key(new_head))
            }
        };
        let empty = diff.diff.is_empty().then(|| self.empty_note(&slot.file, &old, &new));
        Some(Computed { old, new, diff, old_key, new_key, empty, note })
    }

    /// Highlights the blobs a file's diff borrows, once each. A long blob starts a staged
    /// highlight instead, returned for the slices to run; the file is marked done once
    /// every blob it borrows is in.
    fn highlight(&mut self, f: usize) -> Option<Staged> {
        let state = self.slots[f].state.as_ref()?;
        let c = state.computed.clone();
        let path = self.slots[f].file.path.clone();
        for (key, text) in [(&c.old_key, &c.old), (&c.new_key, &c.new)] {
            let Some(key) = key else {
                continue;
            };
            if self.spans.contains_key(key) {
                continue;
            }
            let t = Text::new(text);
            match metor_gpui::Token::language_for_path(&path) {
                Some(language) if t.len() > STAGE_LINES && t.len() <= core::HIGHLIGHT_MAX_LINES => {
                    let done = Vec::with_capacity(t.len() + 1);
                    return Some(Staged::Highlight(StagedHighlight { f, key: key.clone(), language, text: text.clone(), at: 0, done }));
                }
                _ => self.cache_spans(key.clone(), core::highlight(&path, &t)),
            }
        }
        if let Some(state) = self.slots[f].state.as_mut() {
            state.highlighted = true;
        }
        None
    }


    /// Starts a large file's diff across slices, or `None` to diff it at once: a small file,
    /// or an interdiff, whose rebase runs whole.
    fn stage_diff(&self, f: usize, key: &str) -> Option<Staged> {
        let slot = &self.slots[f];
        let Sides::Plain { left, right } = &slot.file.sides else {
            return None;
        };
        let (SideState::Ready(old, a), SideState::Ready(new, b)) = (self.side(left), self.side(right)) else {
            return None;
        };
        if a.max(b) <= STAGE_LINES {
            return None;
        }
        let oid = |r: &Option<BlobRef>| -> Option<String> {
            match r.as_ref()? {
                BlobRef::Oid(o) => Some(o.clone()),
                at @ BlobRef::At { .. } => self.resolved.get(&at.key()).cloned().flatten(),
            }
        };
        Some(Staged::Diff(Box::new(StagedDiff {
            f,
            key: key.to_owned(),
            old,
            new,
            old_key: oid(left),
            new_key: oid(right),
            line: None,
            inline: Vec::new(),
            next: 0,
            moves: !slot.file.generated && a.max(b) <= MOVES_MAX_LINES,
        })))
    }

    /// Runs the staged job until it is done, giving the file it finished, or until the
    /// slice that began at `start` is spent.
    fn advance(&mut self, start: web_time::Instant) -> Option<usize> {
        loop {
            match self.staged.as_mut()? {
                Staged::Diff(d) => {
                    let (o, n) = (Text::new(&d.old), Text::new(&d.new));
                    match &d.line {
                        None => {
                            let opts = DiffOptions { whitespace: self.whitespace, context: 3 };
                            d.line = Some(LineDiff::new(&o, &n, &opts));
                        }
                        Some(line) if d.next < line.ops.len() => {
                            // Word diffs a run of steps at a time: each step's lines index
                            // the whole texts, so a run diffs as the whole would.
                            let end = (d.next + INLINE_STEPS).min(line.ops.len());
                            let part = LineDiff { ops: line.ops[d.next..end].to_vec(), whitespace: line.whitespace };
                            d.inline.extend(part.inline(&o, &n));
                            d.next = end;
                        }
                        Some(_) => {
                            drop((o, n));
                            let Some(Staged::Diff(d)) = self.staged.take() else {
                                return None;
                            };
                            let (o, n) = (Text::new(&d.old), Text::new(&d.new));
                            let line = d.line.expect("diffed");
                            let moves = if d.moves { line.moves(&o, &n) } else { Vec::new() };
                            let rows = DiffRows::new(&line, &d.inline, &moves, 3);
                            let diff = FileDiff { diff: line, inline: d.inline, moves, rows };
                            let empty = diff.diff.is_empty().then(|| self.slots.get(d.f).map_or("No changes", |s| self.empty_note(&s.file, &d.old, &d.new)));
                            let c = Rc::new(Computed { old: d.old, new: d.new, diff, old_key: d.old_key, new_key: d.new_key, empty, note: None });
                            self.cache_diff(d.key.clone(), c.clone());
                            // The range may have changed under the job: only the file it was for
                            // takes it.
                            if self.slots.get(d.f).is_some_and(|s| self.diff_key(&s.file) == d.key) {
                                let highlighted = [&c.old_key, &c.new_key].iter().all(|k| k.as_ref().is_none_or(|k| self.spans.contains_key(k)));
                                self.slots[d.f].state = Some(FileState { rows: c.diff.rows.clone(), computed: c, highlighted, stale: false });
                            }
                            return Some(d.f);
                        }
                    }
                }
                Staged::Highlight(h) => {
                    if h.at < h.text.len() {
                        let end = chunk_end(&h.text, h.at, HIGHLIGHT_CHUNK);
                        let mut lines = metor_gpui::Token::lines(h.language, &h.text[h.at..end]);
                        // A chunk ending in a line break has an empty last entry, which the
                        // next chunk's first line replaces.
                        if end < h.text.len() {
                            lines.pop();
                        }
                        h.done.extend(lines);
                        h.at = end;
                    } else {
                        let Some(Staged::Highlight(h)) = self.staged.take() else {
                            return None;
                        };
                        let spans: Rc<[Spans]> = h.done.into();
                        self.cache_spans(h.key, Some(spans));
                        return Some(h.f);
                    }
                }
            }
            if start.elapsed() >= SLICE {
                return None;
            }
        }
    }

    /// What a file with no changes says instead.
    fn empty_note(&self, file: &RangeFile, old: &str, new: &str) -> &'static str {
        if old != new && self.whitespace != Whitespace::Exact {
            "Only whitespace changed"
        } else if file.status == cdiff::FileStatus::Renamed {
            "Renamed without changes"
        } else if matches!(file.sides, Sides::Inter { .. }) {
            "No changes between these revisions"
        } else {
            "No changes"
        }
    }

    fn cache_diff(&mut self, key: String, c: Rc<Computed>) {
        if self.diffs.insert(key.clone(), c).is_none() {
            self.diff_order.push_back(key);
        }
    }

    fn cache_spans(&mut self, key: String, spans: Option<Rc<[Spans]>>) {
        if self.spans.insert(key.clone(), spans).is_none() {
            self.span_order.push_back(key);
        }
    }

    /// Keeps the caches under their caps, dropping the oldest entries the range doesn't
    /// show (gap-fill): a long review across many revisions would otherwise hold every blob.
    fn trim_caches(&mut self) {
        let shown: HashSet<String> = self
            .slots
            .iter()
            .flat_map(|s| Self::sides_of(&s.file))
            .flatten()
            .filter_map(|r| match r {
                BlobRef::Oid(o) => Some(o.clone()),
                at => self.resolved.get(&at.key()).cloned().flatten(),
            })
            .collect();
        let size = |b: &BlobState| match b {
            BlobState::Ready(b) => b.text.as_ref().map_or(0, |t| t.len()),
            _ => 0,
        };
        let mut bytes: usize = self.blobs.values().map(size).sum();
        let mut keep = std::collections::VecDeque::new();
        while bytes > BLOB_BYTES
            && let Some(oid) = self.blob_order.pop_front()
        {
            match self.blobs.get(&oid) {
                Some(b @ BlobState::Ready(_)) if !shown.contains(&oid) => {
                    bytes -= size(b);
                    self.blobs.remove(&oid);
                }
                Some(_) => keep.push_back(oid),
                None => {}
            }
        }
        keep.append(&mut self.blob_order);
        self.blob_order = keep;
        // A diff or a highlight a file shows is held by its state too.
        let mut keep = std::collections::VecDeque::new();
        while self.diffs.len() > DIFF_COUNT
            && let Some(key) = self.diff_order.pop_front()
        {
            match self.diffs.get(&key) {
                Some(c) if Rc::strong_count(c) == 1 => {
                    self.diffs.remove(&key);
                }
                Some(_) => keep.push_back(key),
                None => {}
            }
        }
        keep.append(&mut self.diff_order);
        self.diff_order = keep;
        let shown_spans: HashSet<&str> = self
            .slots
            .iter()
            .filter_map(|s| s.state.as_ref())
            .flat_map(|s| [s.computed.old_key.as_deref(), s.computed.new_key.as_deref()])
            .flatten()
            .collect();
        let lines = |s: &Option<Rc<[Spans]>>| s.as_ref().map_or(1, |s| s.len());
        let mut total: usize = self.spans.values().map(lines).sum();
        let mut keep = std::collections::VecDeque::new();
        let mut drop = Vec::new();
        while total > SPAN_LINES
            && let Some(key) = self.span_order.pop_front()
        {
            match self.spans.get(&key) {
                Some(s) if !shown_spans.contains(key.as_str()) => {
                    total -= lines(s);
                    drop.push(key);
                }
                Some(_) => keep.push_back(key),
                None => {}
            }
        }
        for key in drop {
            self.spans.remove(&key);
        }
        keep.append(&mut self.span_order);
        self.span_order = keep;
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
        self.blob_order.push_back(oid.clone());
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
    /// files in priority order until the slice is spent. A large file's diff or highlight
    /// runs in steps across slices. Returns whether work remains.
    fn slice(&mut self, cx: &mut Context<Self>) -> bool {
        let start = web_time::Instant::now();
        let mut changed = std::mem::take(&mut self.dirty);
        loop {
            if self.staged.is_some() {
                match self.advance(start) {
                    Some(f) => {
                        changed.insert(f);
                    }
                    None => break,
                }
                if start.elapsed() >= SLICE {
                    break;
                }
                continue;
            }
            let Some((f, diff)) = self.next_job() else {
                break;
            };
            if diff {
                let key = self.diff_key(&self.slots[f].file);
                let computed = match self.diffs.get(&key) {
                    Some(c) => Some(c.clone()),
                    None => {
                        if let Some(staged) = self.stage_diff(f, &key) {
                            self.staged = Some(staged);
                            continue;
                        }
                        self.compute(&self.slots[f]).map(Rc::new)
                    }
                };
                let Some(c) = computed else {
                    break;
                };
                self.cache_diff(key, c.clone());
                let highlighted = [&c.old_key, &c.new_key].iter().all(|k| k.as_ref().is_none_or(|k| self.spans.contains_key(k)));
                self.slots[f].state = Some(FileState { rows: c.diff.rows.clone(), computed: c, highlighted, stale: false });
            } else if let Some(staged) = self.highlight(f) {
                self.staged = Some(staged);
                continue;
            }
            changed.insert(f);
            if start.elapsed() >= SLICE {
                break;
            }
        }
        changed.retain(|&f| f < self.slots.len());
        if let (Some(first), Some(last)) = (changed.first().copied(), changed.last().copied()) {
            self.apply(first..last + 1, cx);
            self.trim_caches();
        }
        self.staged.is_some() || self.next_job().is_some() || !self.dirty.is_empty()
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
        let mut threads: HashMap<&str, Vec<(ThreadId, &ReviewThread)>> = HashMap::new();
        for (id, card) in &self.cards {
            threads.entry(card.path.as_str()).or_default().push((id.clone(), &card.thread));
        }
        let mapping = self.mapping();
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
                        note: c.note,
                    })
                }
                _ => Body::Loading,
            };
            let none = Vec::new();
            let commentable = Commentable::new(slot.file.hunks.as_deref());
            let input = FileInput {
                index: f,
                header,
                body,
                threads: threads.get(slot.file.path.as_str()).unwrap_or(&none),
                interdiff: range.is_interdiff(),
                right_is_head: range.to == latest,
                aside_open: slot.aside_open,
                composer: self.composer_at.filter(|(at, _)| *at == f).map(|(_, p)| p),
                commentable: mapping.right_is_head.then_some((&commentable, mapping)),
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
        let counts = self.thread_counts();
        self.diff.update(cx, |d, cx| {
            let r = d.delegate_mut();
            r.counts = counts;
            let (start, end) = (r.starts[files.start], r.starts[files.end]);
            // Only the rows that differ are handed to the list: one spliced over the row at the
            // top would move the scroll there, so a new card would jump the view.
            let same = |a: (&DiffRow, &RowRef), b: (&DiffRow, &RowRef)| a == b;
            let old = || r.rows[start..end].iter().zip(&r.refs[start..end]);
            let new = || rows.iter().zip(&refs);
            let prefix = old().zip(new()).take_while(|(a, b)| same(*a, *b)).count();
            let room = (end - start).min(rows.len()) - prefix;
            let suffix = old().rev().zip(new().rev()).take(room).take_while(|(a, b)| same(*a, *b)).count();
            let added = rows.len();
            r.rows.splice(start..end, rows);
            r.refs.splice(start..end, refs);
            let changed = start + prefix..end - suffix;
            let changed_added = added - prefix - suffix;
            let mut at = start;
            for (i, len) in lens.iter().enumerate() {
                r.starts[files.start + i] = at;
                at += len;
            }
            let shift = at as isize - end as isize;
            for s in &mut r.starts[files.end..] {
                *s = (*s as isize + shift) as usize;
            }
            d.splice(changed, changed_added, cx);
        });
        let tree_files = self.tree_files(cx);
        self.tree.update(cx, |t, cx| t.delegate_mut(cx).files = tree_files);
        self.refind(cx);
        self.reach_goal(cx);
        cx.notify();
    }

    /// Unresolved threads per file, drafts included.
    fn thread_counts(&self) -> Vec<u32> {
        let mut by_path: HashMap<&str, u32> = HashMap::new();
        for (_, c) in &self.cards {
            if !c.thread.resolved {
                *by_path.entry(c.path.as_str()).or_default() += 1;
            }
        }
        self.slots.iter().map(|s| by_path.get(s.file.path.as_str()).copied().unwrap_or(0)).collect()
    }

    fn tree_files(&self, cx: &App) -> Vec<TreeFile> {
        let counts = self.thread_counts();
        let viewer = self.workspace.read(cx).viewer(&self.pull);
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
                    viewed: viewer.as_ref().map(|v| rt::viewed_state(Some(v), &s.file.path)),
                }
            })
            .collect()
    }

    /// Builds the cards again from the replica, the overlay and the caller's drafts, and hands
    /// them to the rows. Returns whether they changed, which moves rows.
    fn rebuild_cards(&mut self, cx: &mut Context<Self>) -> bool {
        let (cards, people) = {
            let w = self.workspace.read(cx);
            let viewer = w.viewer(&self.pull);
            let cards = rt::cards(&w.replica, &w.pending, viewer.as_ref(), &w.comment_edits, &self.pull, &self.me);
            let people: HashMap<UserId, (String, String)> = cards
                .iter()
                .flat_map(|(_, c)| c.comments.iter().filter_map(|c| c.author.clone()).chain(c.thread.resolved_by.clone()))
                .filter_map(|u| w.replica.users.get(&u).map(|o| (u, (o.spec.login.clone(), o.spec.avatar_url.clone()))))
                .collect();
            (cards, people)
        };
        if cards == self.cards {
            self.sync_batch(cx);
            return false;
        }
        // A card that kept its thread keeps its row, so only its height can change.
        let changed: Vec<ThreadId> = cards
            .iter()
            .filter(|(t, c)| self.cards.iter().any(|(o, old)| o == t && old != c))
            .map(|(t, _)| t.clone())
            .collect();
        self.cards = cards;
        let counts = self.thread_counts();
        let map: HashMap<ThreadId, Card> = self.cards.iter().cloned().collect();
        self.diff.update(cx, |d, cx| {
            let r = d.delegate_mut();
            r.cards = map;
            r.counts = counts;
            r.people.extend(people);
            let rows: Vec<usize> = r
                .refs
                .iter()
                .enumerate()
                .filter(|(_, x)| matches!(x, RowRef::Thread { thread, .. } if changed.contains(thread)))
                .map(|(i, _)| i)
                .collect();
            for row in rows {
                d.remeasure(row, cx);
            }
            cx.notify();
        });
        let files = self.tree_files(cx);
        self.tree.update(cx, |t, cx| t.delegate_mut(cx).files = files);
        self.read_originals(cx);
        self.sync_batch(cx);
        true
    }

    /// The suggestions the batch can take, and the boxes on their comments.
    fn sync_batch(&mut self, cx: &mut Context<Self>) {
        let can = self.workspace.read(cx).viewer(&self.pull).is_some_and(|v| v.can.apply_suggestions);
        let offers = suggest::offers(&self.cards);
        let before = self.batch.len();
        self.batch.retain(|c| offers.iter().any(|(o, r)| o.comment == *c && r.is_none()));
        if self.batch.len() != before {
            cx.notify();
        }
        let marks = if can { suggest::marks(&offers, &self.batch) } else { Default::default() };
        self.diff.update(cx, |d, cx| {
            if d.delegate().marks != marks {
                d.delegate_mut().marks = marks;
                cx.notify();
            }
        });
    }

    /// A click on a suggestion's box: adds it to the batch, or takes it out.
    pub fn toggle_batch(&mut self, comment: &str, cx: &mut Context<Self>) {
        let offers = suggest::offers(&self.cards);
        if suggest::toggle(&offers, &mut self.batch, comment) {
            self.batch_error = None;
            self.sync_batch(cx);
            cx.notify();
        }
    }

    /// The head's text of each file in the batch, once read.
    fn batch_heads(&self) -> HashMap<String, Option<Rc<str>>> {
        let Some(latest) = self.revisions.last() else {
            return HashMap::new();
        };
        let offers = suggest::offers(&self.cards);
        self.batch
            .iter()
            .filter_map(|c| offers.iter().find(|(o, _)| o.comment == *c))
            .filter_map(|(o, _)| {
                let oid = latest.files.iter().find(|f| f.path == o.path)?.head_blob.clone()?;
                let text = match self.blobs.get(&oid) {
                    Some(BlobState::Ready(b)) => b.text.clone(),
                    _ => None,
                };
                Some((o.path.clone(), text))
            })
            .collect()
    }

    /// "Apply": reads the head blobs the preview needs, then opens the commit page.
    pub fn open_apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.batch.is_empty() || self.workspace.read(cx).pending.applying(&self.pull) {
            return;
        }
        let missing: Vec<String> = {
            let Some(latest) = self.revisions.last() else {
                return;
            };
            let heads = self.batch_heads();
            heads
                .iter()
                .filter(|(_, t)| t.is_none())
                .filter_map(|(p, _)| latest.files.iter().find(|f| f.path == *p)?.head_blob.clone())
                .filter(|oid| !matches!(self.blobs.get(oid), Some(BlobState::Failed(_))))
                .collect()
        };
        if missing.is_empty() {
            self.open_apply_page(window, cx);
            return;
        }
        let (client, ws, repo) = {
            let w = self.workspace.read(cx);
            (w.client.clone(), w.id.clone(), self.repo.clone())
        };
        let window_handle = window.window_handle();
        cx.spawn(async move |view, cx| {
            let mut got = Vec::new();
            let result = client.blobs_each(&ws, &repo, &missing, |b: BlobText| got.push(b)).await;
            let _ = cx.update_window(window_handle, |_, window, cx| {
                let _ = view.update(cx, |v, cx| {
                    for b in got {
                        let lines = b.text.as_deref().map_or(0, |t| Text::new(t).len());
                        let blob = Blob { missing: false, lines, text: b.text.map(Rc::from) };
                        v.blob_order.push_back(b.oid.clone());
                        v.blobs.insert(b.oid, BlobState::Ready(Rc::new(blob)));
                    }
                    if let Err(e) = result {
                        Toasts::push(StateTone::Failure, format!("Couldn't read the files to preview: {e}"), cx);
                        return;
                    }
                    v.open_apply_page(window, cx);
                });
            });
        })
        .detach();
    }

    /// The commit page (plan 17 §6.3): the message, each file's preview from applying the
    /// batch to its head here, and "Commit to {branch}".
    #[expect(clippy::arc_with_non_send_sync, reason = "inspector rows take an Arc, on gpui's one thread")]
    fn open_apply_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let heads = self.batch_heads();
        let offers = suggest::offers(&self.cards);
        let preview = suggest::preview(&offers, &self.batch, |p| heads.get(p).and_then(|t| t.as_deref()));
        let (branch, expected) = {
            let w = self.workspace.read(cx);
            match w.pending.pull(&w.replica, &self.pull) {
                Some((h, _)) => (h.head.name.clone(), h.head.oid.clone()),
                None => return,
            }
        };
        let n = self.batch.len();
        let message = Rc::new(std::cell::RefCell::new(String::new()));
        let m1 = message.clone();
        let mut rows: Vec<Box<dyn InspectorRow>> = vec![
            Box::new(HeaderRow::new(format!("Apply {n} suggestion{}", if n == 1 { "" } else { "s" }))),
            Box::new(TextRow::new(
                "Commit message".into(),
                SharedString::new_static(ApplySuggestions::HEADLINE),
                Arc::new(move |text, _, _| *m1.borrow_mut() = text),
            )),
        ];
        let mut ok = true;
        for f in &preview {
            let what = match &f.result {
                Some(Ok((add, del))) => format!("+{add} −{del} · {}", f.suggestions),
                Some(Err(e)) => {
                    ok = false;
                    e.clone()
                }
                None => {
                    ok = false;
                    "Couldn't read the file".to_owned()
                }
            };
            rows.push(Box::new(TextRow::readonly(f.path.clone().into(), what.into())));
        }
        if ok {
            let view = cx.entity().downgrade();
            rows.push(Box::new(CommandRow::new(
                format!("Commit to {branch}"),
                Arc::new(move |window: &mut Window, cx: &mut App| {
                    let (view, expected, message) = (view.clone(), expected.clone(), message.clone());
                    window.defer(cx, move |_, cx| {
                        let text = message.borrow().trim().to_owned();
                        let _ = view.update(cx, |v, cx| v.apply_batch(expected, Some(text).filter(|t| !t.is_empty()), cx));
                    });
                }),
            )));
        }
        let on_close = |v: &mut Self, id: gpui::EntityId, _: &mut Window, cx: &mut Context<Self>| {
            if v.menu.as_ref().is_some_and(|m| m.entity_id() == id) {
                v.menu = None;
            }
            cx.notify();
        };
        self.menu = Some(crate::views::menu::open_rows(rows, None, on_close, window, cx));
        cx.notify();
    }

    /// Commits the batch to the head branch as the caller. "Applying…" shows at once; a
    /// branch the caller can't push to, an outdated thread or a moved head shows in the tray.
    fn apply_batch(&mut self, expected: String, message: Option<String>, cx: &mut Context<Self>) {
        let comments: Vec<ReviewCommentId> = self.batch.iter().map(|c| ReviewCommentId::from(c.clone())).collect();
        let n = comments.len();
        let edit = PullEdit::ApplySuggestions(ApplySuggestions { comments, expected_head: expected, message });
        let pull = self.pull.clone();
        self.batch_error = None;
        let task = self.workspace.update(cx, |w, cx| w.pull_write(&pull, edit, cx));
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |v, cx| {
                match result {
                    Ok(_) => {
                        v.batch.clear();
                        Toasts::push(StateTone::Success, format!("Applied {n} suggestion{}", if n == 1 { "" } else { "s" }), cx);
                    }
                    Err(Some(e)) => {
                        let details = match &e {
                            circular_client::Error::Api { error, .. } => error.details.clone(),
                            _ => serde_json::Value::Null,
                        };
                        v.batch_error = Some(if e.is(Code::HeadNotWritable) {
                            let branch = details.get("branch").and_then(|b| b.as_str()).unwrap_or("the branch");
                            format!("You can't push to {branch}")
                        } else if e.is(Code::ThreadOutdated) {
                            "A thread went outdated: pick again".to_owned()
                        } else if e.is(Code::PullHeadMoved) {
                            "The branch moved since the preview: apply again".to_owned()
                        } else {
                            format!("Couldn't apply: {e}")
                        });
                    }
                    Err(None) => {}
                }
                v.sync_batch(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// The toolbar's tray: "N suggestions · Apply", "Applying…", or why the last apply failed.
    fn render_tray(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let applying = self.workspace.read(cx).pending.applying(&self.pull);
        if self.batch.is_empty() && !applying {
            return None;
        }
        let theme = theme(cx);
        let n = self.batch.len();
        let label = if applying { "Applying…".to_owned() } else { format!("{n} suggestion{} · Apply", if n == 1 { "" } else { "s" }) };
        let error = self.batch_error.clone().map(|e| {
            div().text_size(px(SMALL)).text_color(theme.state_color(StateTone::Failure)).child(e)
        });
        let hover = theme.selection_bg;
        Some(
            div()
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .children(error)
                .child(
                    div()
                        .id("suggestion-tray")
                        .h(px(CONTROL_HEIGHT - 4.0))
                        .px(px(8.0))
                        .flex()
                        .items_center()
                        .rounded(px(metor_gpui::CONTROL_RADIUS))
                        .border_1()
                        .border_color(theme.border_primary)
                        .bg(theme.bg_elevated)
                        .text_size(px(SMALL))
                        .text_color(theme.text_primary)
                        .when(!applying, |d| {
                            d.cursor_pointer().hover(move |s| s.bg(hover)).on_click(cx.listener(|v, _, window, cx| v.open_apply(window, cx)))
                        })
                        .child(label),
                )
                .when(!applying, |d| {
                    d.child(icon_action("suggestion-tray-clear", Icon::Close, "Clear the batch", cx).on_click(cx.listener(|v, _, _, cx| {
                        v.batch.clear();
                        v.batch_error = None;
                        v.sync_batch(cx);
                        cx.notify();
                    })))
                })
                .into_any_element(),
        )
    }

    /// Reads the lines outdated threads were written on, from their commits, once each.
    fn read_originals(&mut self, cx: &mut Context<Self>) {
        let want: Vec<(ThreadId, String, String, ThreadSubject)> = self
            .cards
            .iter()
            .filter(|(id, c)| c.thread.outdated && !self.originals_asked.contains(id))
            .filter_map(|(id, c)| Some((id.clone(), c.thread.original_commit.clone()?, c.path.clone(), c.thread.original.clone())))
            .collect();
        if want.is_empty() {
            return;
        }
        self.originals_asked.extend(want.iter().map(|w| w.0.clone()));
        let (client, ws, repo) = {
            let w = self.workspace.read(cx);
            (w.client.clone(), w.id.clone(), self.repo.clone())
        };
        cx.spawn(async move |this, cx| {
            for (id, commit, path, subject) in want {
                let Ok(at) = client.blob_at(&ws, &repo, &commit, &path).await else {
                    continue;
                };
                let mut text = None;
                if at.binary || client.blobs_each(&ws, &repo, std::slice::from_ref(&at.oid), |b| text = b.text).await.is_err() {
                    continue;
                }
                let lines = rt::original_lines(&subject, text.as_deref().unwrap_or_default());
                if lines.is_empty() {
                    continue;
                }
                let _ = this.update(cx, |v, cx| {
                    v.diff.update(cx, |d, _| d.delegate_mut().originals.insert(id, lines));
                    if let Some(f) = v.slots.iter().position(|s| s.file.path == path) {
                        v.apply(f..f + 1, cx);
                    }
                });
            }
        })
        .detach();
    }

    /// Follows the caller's viewed marks: the headers' boxes, the tree's and the progress.
    fn follow_viewer(&mut self, cx: &mut Context<Self>) {
        let viewer = self.workspace.read(cx).viewer(&self.pull);
        let marks = viewer.as_ref().map(|v| v.viewed.clone());
        if marks == self.viewed_seen {
            return;
        }
        self.viewed_seen = marks;
        self.fold_viewed(cx);
        let viewed: Vec<Option<ViewedState>> =
            self.slots.iter().map(|s| viewer.as_ref().map(|v| rt::viewed_state(Some(v), &s.file.path))).collect();
        self.diff.update(cx, |d, cx| {
            d.delegate_mut().viewed = viewed;
            cx.notify();
        });
        let files = self.tree_files(cx);
        self.tree.update(cx, |t, cx| t.delegate_mut(cx).files = files);
    }

    /// Folds the files viewed when the range first showed, once the viewer is known (gap-fill
    /// 1): the scroll shortens as a review goes.
    fn fold_viewed(&mut self, cx: &mut Context<Self>) {
        if self.folded_viewed || self.slots.is_empty() {
            return;
        }
        let Some(viewer) = self.workspace.read(cx).viewer(&self.pull) else {
            return;
        };
        self.folded_viewed = true;
        let mut changed = Vec::new();
        for (f, s) in self.slots.iter_mut().enumerate() {
            if rt::viewed_state(Some(&viewer), &s.file.path) == ViewedState::Viewed && !s.folded {
                s.folded = true;
                changed.push(f);
            }
        }
        // Before the first build the rows come out folded anyway.
        if self.diff.read(cx).delegate().starts.len() == self.slots.len() + 1 {
            for f in changed {
                self.apply(f..f + 1, cx);
            }
        }
    }

    /// The caller's state on the pull request, with writes in flight.
    fn viewer(&self, cx: &App) -> Option<PullViewer> {
        self.workspace.read(cx).viewer(&self.pull)
    }

    /// How the range maps to the head, where comments go.
    fn mapping(&self) -> Mapping {
        let latest = self.revisions.last().map_or(0, |r| r.ordinal);
        let range = self.range.unwrap_or(RevRange { from: Rev::Base, to: latest });
        Mapping { right_is_head: range.to == latest, interdiff: range.is_interdiff() }
    }

    /// Goes to `thread`'s card in `at`'s file, opening the file's fold of threads aside when
    /// the card is in it. Goes again when `at` is where Changes already is.
    pub fn go_to_thread(&mut self, at: ChangesAt, thread: ThreadId, cx: &mut Context<Self>) {
        self.set_at(at.clone(), cx);
        self.goal = Some(at);
        self.goal_thread = Some(thread);
        self.reach_goal(cx);
    }

    /// The row at the top of the diff.
    pub fn top_row(&self, cx: &App) -> Option<usize> {
        self.diff.read(cx).top_row()
    }

    /// The row of `thread`'s card, if it is in the rows.
    pub fn thread_row(&self, thread: &ThreadId, cx: &App) -> Option<usize> {
        let refs = &self.diff.read(cx).delegate().refs;
        refs.iter().position(|r| matches!(r, RowRef::Thread { thread: t, .. } if t == thread))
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
            self.goal_thread = None;
            return;
        };
        if let Some(thread) = self.goal_thread.clone() {
            if self.slots[f].folded {
                self.slots[f].folded = false;
                self.apply(f..f + 1, cx);
            }
            if self.slots[f].state.is_none() {
                // Not diffed yet: the header now, the card when it is.
                if self.top != f {
                    self.scroll_to_file(f, cx);
                }
                return;
            }
            let mut row = self.thread_row(&thread, cx);
            if row.is_none() && !self.slots[f].aside_open {
                self.slots[f].aside_open = true;
                self.apply(f..f + 1, cx);
                row = self.thread_row(&thread, cx);
            }
            self.goal_thread = None;
            if let Some(row) = row {
                self.goal = None;
                self.diff.update(cx, |d, cx| {
                    d.scroll_to(row, cx);
                    d.set_cursor(row, cx);
                });
                return;
            }
        }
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
            DiffEvent::Comment { rows } => self.comment_on(rows.clone(), cx),
            DiffEvent::TopFile(None) => {}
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
        match event {
            PathTreeEvent::Select(ix) => self.go_to_file(*ix, true, cx),
            PathTreeEvent::ContextMenu { item: TreeItem::Folder(folder), position } => {
                self.pending_folder = Some((folder.clone(), *position));
                cx.notify();
            }
            _ => {}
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
            Action::Viewed => self.viewed_and_next(cx),
            Action::Resolve => self.resolve_at_cursor(cx),
            Action::Comment => {
                let Some(sel) = self.diff.read(cx).selection() else {
                    return false;
                };
                self.comment_on(sel.rows(), cx);
            }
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
            Choice::new("ai", "Show AI comments expanded").checked(s.ai_expanded),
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
                    "ai" => this.set_ai_expanded(on, cx),
                    _ => {}
                }
            },
            Self::menu_closed,
            window,
            cx,
        ));
        cx.notify();
    }

    /// "Show AI comments expanded" (D176): remembered, and every card measured again.
    pub fn set_ai_expanded(&mut self, on: bool, cx: &mut Context<Self>) {
        Settings::update(cx, |s| s.ai_expanded = on);
        self.diff.update(cx, |d, _| d.delegate_mut().ai_expanded = on);
        let n = self.slots.len();
        self.apply(0..n, cx);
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
                            platform::open_tab(&format!("{}/{}/{}/blob/{head}/{path}", crate::session::Session::github_url(cx), p.owner, p.repo));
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
        let progress = self.progress(cx).map(|p| {
            let amber = theme.state_color(StateTone::Queued);
            div()
                .id("viewed-progress")
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .tooltip(move |_, cx| TooltipText::build("Files you marked viewed (V)".into(), cx))
                .child(crate::views::common::progress_pill(p.viewed, p.total, cx))
                .when(p.changed > 0, |d| {
                    d.child(div().text_size(px(SMALL)).text_color(amber).child(format!("{} changed", p.changed)))
                })
        });
        let note = (!self.mapping().right_is_head).then(|| {
            let latest = self.revisions.last().map_or(0, |r| r.ordinal);
            div()
                .id("comments-note")
                .flex_none()
                .text_size(px(SMALL))
                .text_color(theme.text_tertiary)
                .cursor_pointer()
                .child(format!("Comments go on the latest revision · Show v{latest}"))
                .on_click(cx.listener(move |v, _, _, cx| v.pick_range(RevRange { from: Rev::Base, to: latest }, cx)))
        });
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
            .children(note)
            .children(self.render_tray(cx))
            .child(whitespace)
            .child(mode)
            .children(progress)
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
        if let Some((folder, at)) = self.pending_folder.take() {
            self.open_folder_menu(folder, at, window, cx);
        }
        if self.focus_composer {
            self.focus_composer = false;
            if let Some(c) = self.composer.clone() {
                c.update(cx, |c, cx| c.focus(window, cx));
            }
        } else if self.refocus_diff {
            self.refocus_diff = false;
            // Only when nothing took the keys: a click that left the composer keeps them.
            if window.focused(cx).is_none() {
                self.diff.focus_handle(cx).focus(window, cx);
            }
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

/// Reviewing (plan 17 §6): viewed marks, the composer and what leaving it sends, resolving,
/// and the menus of comments and folders.
impl Changes {
    /// Marks file `f` viewed, or unmarks it, at once (D103). A viewed file folds to its
    /// header. Returns whether it is now viewed.
    pub fn toggle_viewed(&mut self, f: usize, cx: &mut Context<Self>) -> bool {
        let Some(path) = self.slots.get(f).map(|s| s.file.path.clone()) else {
            return false;
        };
        let viewed = rt::viewed_state(self.viewer(cx).as_ref(), &path) != ViewedState::Viewed;
        self.mark_viewed(vec![path], viewed, cx);
        if self.slots[f].folded != viewed {
            self.slots[f].folded = viewed;
            self.apply(f..f + 1, cx);
            self.kick(cx);
        }
        viewed
    }

    /// Marks `paths` viewed or not, as one write.
    fn mark_viewed(&mut self, paths: Vec<String>, viewed: bool, cx: &mut Context<Self>) {
        let what = if viewed { "mark viewed" } else { "unmark viewed" };
        let pull = self.pull.clone();
        let edit = PullEdit::Viewed(MarkViewed { paths, viewed });
        self.workspace.update(cx, |w, cx| w.pull_edit(&pull, edit, what, cx));
        self.follow_viewer(cx);
    }

    /// `V`: marks the file at the cursor viewed and moves on to the next unviewed one, or
    /// unmarks a viewed one (plan 17 §5.11).
    fn viewed_and_next(&mut self, cx: &mut Context<Self>) {
        let cursor = self.diff.read(cx).selection().map(|s| s.head);
        let f = cursor.and_then(|r| self.diff.read(cx).delegate().refs.get(r).map(RowRef::file)).unwrap_or(self.top);
        if !self.toggle_viewed(f, cx) {
            return;
        }
        let viewer = self.viewer(cx);
        let paths: Vec<&str> = self.slots.iter().map(|s| s.file.path.as_str()).collect();
        let next = rt::next_unviewed(&paths, viewer.as_ref(), f).filter(|&n| !self.slots[n].file.unchanged);
        if let Some(n) = next {
            self.go_to_file(n, true, cx);
        }
    }

    /// The file and lines of the diff's rows `rows`, keeping the lines of the last row's file.
    fn lines_of(&self, rows: std::ops::RangeInclusive<usize>, cx: &App) -> Option<(usize, Vec<metor_gpui::diff::DiffLine>)> {
        let d = self.diff.read(cx).delegate();
        let file = d.refs.get(*rows.end())?.file();
        let lines = rows
            .filter_map(|r| match (d.refs.get(r), d.rows.get(r)) {
                (Some(RowRef::Line { file: f, .. }), Some(DiffRow::Line(l))) if *f == file => Some(l.clone()),
                _ => None,
            })
            .collect();
        Some((file, lines))
    }

    /// `Enter`, or a line's `+`: comments on the rows, or replies on a card (plan 17 §6.2).
    fn comment_on(&mut self, rows: std::ops::RangeInclusive<usize>, cx: &mut Context<Self>) {
        let at = self.diff.read(cx).delegate().refs.get(*rows.end()).cloned();
        match at {
            Some(RowRef::Thread { thread, .. }) => return self.open_reply(thread, cx),
            Some(RowRef::File(f)) => {
                let path = self.slots[f].file.path.clone();
                return self.open_composer(ComposerFor::Thread { path, subject: ThreadSubject::File }, Some((f, Place::File)), String::new(), None, cx);
            }
            Some(RowRef::Line { .. }) => {}
            _ => return,
        }
        let Some((f, lines)) = self.lines_of(rows, cx) else {
            return;
        };
        let file = &self.slots[f].file;
        let commentable = Commentable::new(file.hunks.as_deref());
        let refs: Vec<&metor_gpui::diff::DiffLine> = lines.iter().collect();
        let path = file.path.clone();
        match rt::comment_at(&refs, &commentable, self.mapping()) {
            CommentAt::NotHead => {
                let latest = self.revisions.last().map_or(0, |r| r.ordinal);
                Toasts::push(StateTone::Queued, format!("Comments go on the latest revision: show v{latest} to comment"), cx);
            }
            CommentAt::File => {
                let note = "GitHub takes comments only near changes: this one is on the file.";
                self.open_composer(ComposerFor::Thread { path, subject: ThreadSubject::File }, Some((f, Place::File)), String::new(), Some(note), cx);
            }
            CommentAt::Lines(subject) => {
                let place = match subject {
                    ThreadSubject::Line { side, line, .. } => Place::Line { side, line: line as usize - 1 },
                    ThreadSubject::File => Place::File,
                };
                // Suggest fences the head's text of the lines, when they are the head's.
                let head: Vec<String> = match subject {
                    ThreadSubject::Line { side: Side::Right, .. } => lines
                        .iter()
                        .filter(|l| l.kind != metor_gpui::diff::LineKind::Removed)
                        .map(|l| l.text.to_string())
                        .collect(),
                    _ => Vec::new(),
                };
                self.open_composer_with(ComposerFor::Thread { path, subject }, Some((f, place)), String::new(), None, head, cx);
            }
        }
    }

    /// Opens a reply in `thread`'s card.
    fn open_reply(&mut self, thread: ThreadId, cx: &mut Context<Self>) {
        let Some(card) = self.cards.iter().find(|(id, _)| *id == thread).map(|(_, c)| c.clone()) else {
            return;
        };
        if card.draft {
            return;
        }
        // Suggest in a reply fences the thread's lines, as in a new thread.
        let lines = self.head_lines(&card.thread);
        self.open_composer_with(ComposerFor::Reply { thread }, None, String::new(), None, lines, cx);
    }

    /// The head's text of the lines `thread` is on, when the diff shows the head and the
    /// thread is on its side: what a suggestion in it replaces.
    fn head_lines(&self, thread: &ReviewThread) -> Vec<String> {
        let ThreadSubject::Line { side: Side::Right, line, start } = &thread.subject else {
            return Vec::new();
        };
        if thread.outdated || !self.mapping().right_is_head {
            return Vec::new();
        }
        let Some(state) = self.slots.iter().find(|s| s.file.path == thread.path).and_then(|s| s.state.as_ref()) else {
            return Vec::new();
        };
        let text = Text::new(&state.computed.new);
        let first = start.filter(|s| s.side == Side::Right).map_or(*line, |s| s.line);
        (first..=*line)
            .filter_map(|n| (n as usize).checked_sub(1).filter(|&i| i < text.len()))
            .map(|i| text.line(i).to_owned())
            .collect()
    }

    /// A click on "Reply…".
    pub fn start_reply(&mut self, thread: ThreadId, _window: &mut Window, cx: &mut Context<Self>) {
        self.open_reply(thread, cx);
    }

    /// A click on the caller's own comment: edits it in place.
    pub fn start_edit(&mut self, card: ThreadId, comment: String, _window: &mut Window, cx: &mut Context<Self>) {
        let body = self
            .cards
            .iter()
            .find(|(id, _)| *id == card)
            .and_then(|(_, c)| c.comments.iter().find(|c| c.id == comment))
            .map(|c| c.body.clone());
        if let Some(body) = body {
            self.open_composer(ComposerFor::Edit { card, comment }, None, body, None, cx);
        }
    }

    fn open_composer(&mut self, what: ComposerFor, at: Option<(usize, Place)>, text: String, note: Option<&'static str>, cx: &mut Context<Self>) {
        self.open_composer_with(what, at, text, note, Vec::new(), cx);
    }

    /// Opens the composer for `what`, focused. One that is open already is left first, which
    /// adds what it holds to the review.
    fn open_composer_with(
        &mut self,
        what: ComposerFor,
        at: Option<(usize, Place)>,
        text: String,
        note: Option<&'static str>,
        lines: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        if let Some(c) = &self.composer
            && c.read(cx).what == what
        {
            self.focus_composer = true;
            cx.notify();
            return;
        }
        self.leave_composer(false, cx);
        let pending = rt::draft_count(self.viewer(cx).as_ref()) > 0;
        let now = match &what {
            ComposerFor::Reply { .. } => true,
            // GitHub posts a lone thread only by submitting a review, which would take the
            // drafts with it.
            ComposerFor::Thread { .. } => !pending,
            ComposerFor::Edit { .. } => false,
        };
        let key = what.storage_key(&self.pull);
        let composer = cx.new(|cx| {
            let c = Composer::new(what.clone(), text, key, cx).with_now(now).with_lines(lines);
            match note {
                Some(n) => c.with_note(n),
                None => c,
            }
        });
        self._composer = Some(cx.subscribe(&composer, |this, c, event: &ComposerEvent, cx| {
            // A composer already left may still report its blur.
            if this.composer.as_ref() != Some(&c) {
                return;
            }
            match event {
                ComposerEvent::Leave { now } => this.leave_composer(*now, cx),
                ComposerEvent::Resized => this.remeasure_composer(cx),
            }
        }));
        self.composer = Some(composer.clone());
        self.composer_at = at.filter(|_| matches!(what, ComposerFor::Thread { .. }));
        self.diff.update(cx, |d, _| d.delegate_mut().composer = Some(composer));
        self.place_composer(&what, cx);
        self.focus_composer = true;
        cx.notify();
    }

    /// Rebuilds the rows of the file the composer for `what` sits in.
    fn place_composer(&mut self, what: &ComposerFor, cx: &mut Context<Self>) {
        let path = match what {
            ComposerFor::Thread { path, .. } => Some(path.clone()),
            ComposerFor::Reply { thread: card } | ComposerFor::Edit { card, .. } => {
                self.cards.iter().find(|(id, _)| id == card).map(|(_, c)| c.path.clone())
            }
        };
        if let Some(f) = path.and_then(|p| self.slots.iter().position(|s| s.file.path == p)) {
            self.apply(f..f + 1, cx);
        }
    }

    /// The composer's row measures again as its text grows or shrinks.
    fn remeasure_composer(&mut self, cx: &mut Context<Self>) {
        let Some(what) = self.composer.as_ref().map(|c| c.read(cx).what.clone()) else {
            return;
        };
        let row = {
            let refs = &self.diff.read(cx).delegate().refs;
            refs.iter().position(|r| match (r, &what) {
                (RowRef::Composer(_), ComposerFor::Thread { .. }) => true,
                (RowRef::Thread { thread, .. }, ComposerFor::Reply { thread: t }) => thread == t,
                (RowRef::Thread { thread, .. }, ComposerFor::Edit { card, .. }) => thread == card,
                _ => false,
            })
        };
        if let Some(row) = row {
            self.diff.update(cx, |d, cx| d.remeasure(row, cx));
        }
    }

    /// Drops the composer without sending, as when the range changes; what it held stays in
    /// `sessionStorage`.
    fn close_composer(&mut self, cx: &mut Context<Self>) {
        if self.composer.take().is_none() {
            return;
        }
        self._composer = None;
        self.composer_at = None;
        self.diff.update(cx, |d, _| d.delegate_mut().composer = None);
    }

    /// Leaves the composer, sending what it holds (D170): to the review unless `now`.
    fn leave_composer(&mut self, now: bool, cx: &mut Context<Self>) {
        let Some(composer) = self.composer.clone() else {
            return;
        };
        let (what, text) = {
            let c = composer.read(cx);
            (c.what.clone(), c.text().trim_end().to_owned())
        };
        let at = self.composer_at;
        self.close_composer(cx);
        self.place_composer(&what, cx);
        self.refocus_diff = true;
        cx.notify();
        let key = what.storage_key(&self.pull);
        match rt::Send::of(&what, &text, now) {
            rt::Send::Nothing => Composer::forget(&key),
            rt::Send::Edit => self.send_edit(what, text, cx),
            rt::Send::Draft => self.send(what, at, text, false, cx),
            rt::Send::Now => self.send(what, at, text, true, cx),
        }
    }

    /// Sends a new thread or a reply. It shows at once; a failure brings the composer back
    /// with the text and the error (plan 17 §8).
    fn send(&mut self, what: ComposerFor, at: Option<(usize, Place)>, body: String, now: bool, cx: &mut Context<Self>) {
        let pull = self.pull.clone();
        let edit = match &what {
            ComposerFor::Thread { path, subject } => {
                PullEdit::DraftThread(NewThread { path: path.clone(), subject: subject.clone(), body: body.clone() })
            }
            ComposerFor::Reply { thread } => {
                PullEdit::Reply { thread: thread.clone(), reply: NewReply { body: body.clone(), pending: !now } }
            }
            ComposerFor::Edit { .. } => return,
        };
        let lone = now && matches!(what, ComposerFor::Thread { .. });
        let task = self.workspace.update(cx, |w, cx| w.pull_write(&pull, edit, cx));
        let workspace = self.workspace.clone();
        cx.spawn(async move |this, cx| {
            let mut result = task.await.map(drop);
            // A thread posted at once is a review of that thread alone.
            if lone && result.is_ok() {
                let submit = PullEdit::Submit(SubmitReview { event: ReviewEvent::Comment, body: String::new() });
                let task = workspace.update(cx, |w, cx| w.pull_write(&pull, submit, cx));
                result = task.await.map(drop);
            }
            let _ = this.update(cx, |this, cx| match result {
                Ok(()) => Composer::forget(&what.storage_key(&this.pull)),
                Err(e) => this.unsent(what, at, body, e, cx),
            });
        })
        .detach();
    }

    /// Saves an edit of one of the caller's comments; a failure reopens it with the text.
    fn send_edit(&mut self, what: ComposerFor, body: String, cx: &mut Context<Self>) {
        let ComposerFor::Edit { card, comment } = &what else {
            return;
        };
        let unchanged = self
            .cards
            .iter()
            .find(|(id, _)| id == card)
            .and_then(|(_, c)| c.comments.iter().find(|c| c.id == *comment))
            .is_some_and(|c| c.body.trim_end() == body);
        if unchanged || body.trim().is_empty() {
            Composer::forget(&what.storage_key(&self.pull));
            return;
        }
        let pull = self.pull.clone();
        let task = self.workspace.update(cx, |w, cx| w.edit_review_comment(&pull, comment, body.clone(), cx));
        cx.spawn(async move |this, cx| {
            let result = task.await.map(drop);
            let _ = this.update(cx, |this, cx| match result {
                Ok(()) => Composer::forget(&what.storage_key(&this.pull)),
                Err(e) => this.unsent(what, None, body, e, cx),
            });
        })
        .detach();
    }

    /// A send failed: the composer comes back with the text and why, or, if another is open
    /// now, a toast says so and the text stays kept.
    fn unsent(&mut self, what: ComposerFor, at: Option<(usize, Place)>, body: String, e: Option<circular_client::Error>, cx: &mut Context<Self>) {
        let why = match &e {
            Some(e) => e.to_string(),
            None if self.workspace.read(cx).token_missing => "sign in again to review".to_owned(),
            None => return,
        };
        if self.composer.is_some() {
            Toasts::push(StateTone::Failure, format!("Couldn't send the comment: {why}"), cx);
            return;
        }
        // A line GitHub refused becomes a file comment, keeping the text.
        let line_refused = e.as_ref().is_some_and(|e| e.is(circular_types::codes::Code::LineNotCommentable));
        let (what, at, note) = match (what, line_refused) {
            (ComposerFor::Thread { path, .. }, true) => {
                let f = at.map(|(f, _)| f);
                (
                    ComposerFor::Thread { path, subject: ThreadSubject::File },
                    f.map(|f| (f, Place::File)),
                    Some("GitHub takes comments only near changes: this one is on the file."),
                )
            }
            (what, _) => (what, at, None),
        };
        self.open_composer(what, at, body, note, cx);
        if let Some(c) = &self.composer {
            c.update(cx, |c, cx| {
                c.error = Some(why);
                cx.notify();
            });
        }
    }

    /// Resolves or unresolves `thread` (plan 17 §6.5); its card folds at once.
    pub fn resolve(&mut self, thread: ThreadId, cx: &mut Context<Self>) {
        let Some((_, card)) = self.cards.iter().find(|(id, _)| *id == thread) else {
            return;
        };
        if card.draft {
            return;
        }
        let resolved = !card.thread.resolved;
        let what = if resolved { "resolve the thread" } else { "unresolve the thread" };
        let pull = self.pull.clone();
        self.diff.update(cx, |d, _| {
            d.delegate_mut().open.remove(&thread);
        });
        self.workspace.update(cx, |w, cx| w.pull_edit(&pull, PullEdit::Resolve { thread, resolved }, what, cx));
    }

    /// `X`: resolves the thread at the cursor, or the first one after it in its file.
    fn resolve_at_cursor(&mut self, cx: &mut Context<Self>) {
        let Some(row) = self.diff.read(cx).selection().map(|s| s.head) else {
            return;
        };
        let thread = {
            let refs = &self.diff.read(cx).delegate().refs;
            let file = refs.get(row).map(RowRef::file);
            refs[row..]
                .iter()
                .take_while(|r| Some(r.file()) == file)
                .find_map(|r| match r {
                    RowRef::Thread { thread, .. } => Some(thread.clone()),
                    _ => None,
                })
        };
        if let Some(thread) = thread {
            self.resolve(thread, cx);
        }
    }

    /// A comment's "…": edit and delete for the caller's own, copy a link, open on GitHub.
    pub fn open_comment_menu(&mut self, card: ThreadId, comment: String, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(c) = self
            .cards
            .iter()
            .find(|(id, _)| *id == card)
            .and_then(|(_, c)| c.comments.iter().find(|c| c.id == comment))
            .cloned()
        else {
            return;
        };
        let mine = c.author.as_ref() == Some(&self.me) && !c.sending;
        let mut choices = Vec::new();
        if mine {
            choices.push(Choice::new("edit", "Edit"));
            choices.push(Choice::new("delete", if c.pending { "Delete draft" } else { "Delete" }));
        }
        choices.push(Choice::new("copy", "Copy link"));
        choices.push(Choice::new("github", "Open on GitHub"));
        let spec = menu::Spec { kind: Kind::One, placeholder: "", at: Some(at) };
        self.menu = Some(menu::open(
            choices,
            spec,
            move |this: &mut Self, pick, window, cx| {
                let Pick::Chose(id) = pick else {
                    return;
                };
                match id.as_ref() {
                    "edit" => this.start_edit(card.clone(), comment.clone(), window, cx),
                    "delete" => {
                        let pull = this.pull.clone();
                        let task = this.workspace.update(cx, |w, cx| w.delete_review_comment(&pull, &comment, cx));
                        cx.spawn(async move |_, cx| {
                            if let Err(Some(e)) = task.await {
                                cx.update(|cx| Toasts::push(StateTone::Failure, format!("Couldn't delete the comment: {e}"), cx));
                            }
                        })
                        .detach();
                    }
                    "copy" => {
                        let path = this.cards.iter().find(|(id, _)| *id == card).map(|(_, c)| c.path.clone());
                        let w = this.workspace.read(cx);
                        let at = ChangesAt { file: path, ..this.at.clone() };
                        if let Some(route) = review::pull_route(&this.slug, &w.replica, &this.pull, PullView::Changes(at)) {
                            cx.write_to_clipboard(ClipboardItem::new_string(format!("{}{route}", platform::origin())));
                            Toasts::push(StateTone::Success, "Copied the link", cx);
                        }
                    }
                    "github" => {
                        if let Some(p) = review::pull_path(&this.workspace.read(cx).replica, &this.pull) {
                            platform::open_tab(&format!("{}/{}/{}/pull/{}/files", crate::session::Session::github_url(cx), p.owner, p.repo, p.number));
                        }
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

    /// A folder's menu (plan 17 §5.3): mark every file under it viewed, or unmark them.
    fn open_folder_menu(&mut self, folder: SharedString, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let choices = vec![Choice::new("viewed", "Mark folder viewed"), Choice::new("unviewed", "Unmark folder")];
        let spec = menu::Spec { kind: Kind::One, placeholder: "", at: Some(at) };
        self.menu = Some(menu::open(
            choices,
            spec,
            move |this: &mut Self, pick, _, cx| {
                let Pick::Chose(id) = pick else {
                    return;
                };
                let viewed = id.as_ref() == "viewed";
                let paths: Vec<String> = {
                    let all: Vec<&str> = this.slots.iter().filter(|s| !s.file.unchanged).map(|s| s.file.path.as_str()).collect();
                    rt::paths_under(&all, &folder).into_iter().map(str::to_owned).collect()
                };
                if paths.is_empty() {
                    return;
                }
                let files: Vec<usize> =
                    this.slots.iter().enumerate().filter(|(_, s)| paths.contains(&s.file.path)).map(|(i, _)| i).collect();
                this.mark_viewed(paths, viewed, cx);
                for f in files {
                    if this.slots[f].folded != viewed {
                        this.slots[f].folded = viewed;
                        this.apply(f..f + 1, cx);
                    }
                }
                this.kick(cx);
            },
            Self::menu_closed,
            window,
            cx,
        ));
        cx.notify();
    }

    /// Viewed progress over the pull request's files, for the toolbar.
    fn progress(&self, cx: &App) -> Option<rt::Progress> {
        let w = self.workspace.read(cx);
        let total = w.replica.pulls.get(&self.pull).map_or(0, |p| p.spec.changed_files as usize);
        rt::Progress::of(w.viewer(&self.pull).as_ref(), total)
    }

    /// The composer, while one is open.
    pub fn composer(&self) -> Option<&Entity<Composer>> {
        self.composer.as_ref()
    }

    /// Whether a composer holds text not yet sent, which the review pill counts.
    pub fn composing(&self, cx: &App) -> bool {
        self.composer.as_ref().is_some_and(|c| !c.read(cx).text().trim().is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlight_steps_end_at_unindented_lines_and_match_the_whole() {
        let mut text = String::new();
        for i in 0..40 {
            text.push_str(&format!("/// Item {i}.\nfn f{i}() {{\n    let s = \"{i}\";\n}}\n"));
        }
        let first = chunk_end(&text, 0, 10);
        assert!(text[..first].ends_with("}\n"));
        assert!(text[first..].starts_with("/// Item"));
        // Highlighted in steps, the lines come out as highlighted whole.
        let mut steps = Vec::new();
        let mut at = 0;
        while at < text.len() {
            let end = chunk_end(&text, at, 10);
            let mut lines = metor_gpui::Token::lines("rust", &text[at..end]);
            if end < text.len() {
                lines.pop();
            }
            steps.extend(lines);
            at = end;
        }
        let whole = metor_gpui::Token::lines("rust", &text);
        assert_eq!(steps.len(), whole.len());
        assert!(steps.iter().zip(&whole).all(|(a, b)| a.as_ref() == b.as_ref()));
        // A file that never unindents still ends its steps.
        let flat = "    x\n".repeat(50);
        assert_eq!(chunk_end(&flat, 0, 10), 6 * 20);
    }
}
