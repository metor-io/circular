//! Commenting and reviewing's pure core (plan 17 §6): where a new comment on the diff goes,
//! the thread cards as they show with drafts and edits in flight, the pending review's drafts
//! and pill, viewed progress, and suggestion fences.
//!
//! Plain data in, plain data out, so the composer's rules and the counts are tested without
//! a window.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use circular_client::{Pending, Replica};
use circular_types::diff::{Commentable, Side};
use circular_types::pull::{LineRef, PullViewer, ReviewThread, ThreadSubject, ViewedState};
use circular_types::{PullId, ThreadId, UserId};
use metor_gpui::diff::{DiffLine, LineKind};

use crate::route::LineAt;

/// The prefix of the ids of cards that stand for a draft thread, which GitHub's pending
/// review holds and the replica doesn't.
pub const DRAFT_PREFIX: &str = "draft:";

/// Where a comment on some lines of the diff can go.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommentAt {
    /// On these lines: GitHub takes a comment there.
    Lines(ThreadSubject),
    /// On the file: GitHub takes comments only near changes (plan 17 §5.9).
    File,
    /// Nowhere from this range: comments go on the latest revision (§5.6).
    NotHead,
}

/// How the diff shown relates to the head, which is where comments go (plan 16 §5.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mapping {
    /// The range ends at the latest revision.
    pub right_is_head: bool,
    /// The range starts at a revision rather than the base.
    pub interdiff: bool,
}

impl Mapping {
    /// Whether lines on `side` are the head's or its merge base's, where comments anchor.
    pub fn maps(self, side: Side) -> bool {
        match side {
            Side::Right => self.right_is_head,
            Side::Left => self.right_is_head && !self.interdiff,
        }
    }
}

/// The side and 1-based number a comment on `line` names: a removed line's old number, any
/// other line's new one.
pub fn line_ref(line: &DiffLine) -> Option<LineRef> {
    match (line.kind, line.old, line.new) {
        (LineKind::Removed, Some(old), _) => Some(LineRef { side: Side::Left, line: old }),
        (_, _, Some(new)) => Some(LineRef { side: Side::Right, line: new }),
        (_, Some(old), None) => Some(LineRef { side: Side::Left, line: old }),
        _ => None,
    }
}

/// Whether a comment may start on `line`: it maps to the head and lies in GitHub's hunks.
pub fn line_commentable(line: &DiffLine, commentable: &Commentable, mapping: Mapping) -> bool {
    line_ref(line).is_some_and(|r| mapping.maps(r.side) && commentable.line(r.side, r.line))
}

/// Where a comment on `lines`, the selected lines of one file in order, goes. One line is a
/// line comment; several are a range from the first to the last, which GitHub takes only
/// within one hunk of a side. Anything GitHub wouldn't take falls back to the file.
pub fn comment_at(lines: &[&DiffLine], commentable: &Commentable, mapping: Mapping) -> CommentAt {
    if !mapping.right_is_head {
        return CommentAt::NotHead;
    }
    let refs: Vec<LineRef> = lines.iter().filter_map(|l| line_ref(l)).collect();
    let (Some(first), Some(last)) = (refs.first().copied(), refs.last().copied()) else {
        return CommentAt::File;
    };
    if !mapping.maps(first.side) || !mapping.maps(last.side) {
        return CommentAt::File;
    }
    let single = first == last;
    let ok = match (single, first.side == last.side) {
        (true, _) => commentable.line(last.side, last.line),
        (false, true) => commentable.range(last.side, first.line, last.line),
        (false, false) => commentable.line(first.side, first.line) && commentable.line(last.side, last.line),
    };
    if !ok {
        return CommentAt::File;
    }
    CommentAt::Lines(ThreadSubject::Line {
        side: last.side,
        line: last.line,
        start: (!single).then_some(first),
    })
}

/// The text a "Suggest" inserts (plan 17 §6.2): a `suggestion` fence holding `lines`, and
/// the offset of the end of its last line, where the caret goes.
pub fn suggestion(lines: &[&str]) -> (String, usize) {
    let open = "```suggestion\n";
    let body = lines.join("\n");
    let caret = open.len() + body.len();
    (format!("{open}{body}\n```"), caret)
}

/// How many drafts the pending review holds: new threads and replies.
pub fn draft_count(viewer: Option<&PullViewer>) -> usize {
    viewer.and_then(|v| v.pending.as_ref()).map_or(0, |p| p.threads.len() + p.replies.len())
}

/// The pending-review pill's words (plan 17 §6.4).
pub fn pill_label(drafts: usize) -> String {
    match drafts {
        0 => "Review".to_owned(),
        1 => "Review · 1 comment".to_owned(),
        n => format!("Review · {n} comments"),
    }
}

/// One draft in the submit card's list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftLine {
    /// The draft comment's id.
    pub id: String,
    pub path: String,
    /// Where it sits, for the jump; `None` for a file comment.
    pub line: Option<LineAt>,
    /// `path:line`, or the path alone.
    pub place: String,
    /// The first words of its text.
    pub words: String,
}

/// The pending review's drafts, new threads first, then replies, each with where it sits.
pub fn draft_lines(viewer: &PullViewer, replica: &Replica) -> Vec<DraftLine> {
    let Some(pending) = &viewer.pending else {
        return Vec::new();
    };
    let words = |body: &str| {
        let first = body.lines().find(|l| !l.trim().is_empty()).unwrap_or_default().trim();
        match first.char_indices().nth(60) {
            Some((at, _)) => format!("{}…", &first[..at]),
            None => first.to_owned(),
        }
    };
    let at = |path: &str, subject: &ThreadSubject| match subject {
        ThreadSubject::Line { side, line, .. } => (Some(LineAt { side: *side, line: *line }), format!("{path}:{line}")),
        ThreadSubject::File => (None, path.to_owned()),
    };
    let threads = pending.threads.iter().map(|t| {
        let (line, place) = at(&t.path, &t.subject);
        DraftLine { id: t.id.clone(), path: t.path.clone(), line, place, words: words(&t.body) }
    });
    let replies = pending.replies.iter().filter_map(|r| {
        let thread = replica.threads.get(&r.thread)?;
        let (line, place) = at(&thread.spec.path, &thread.spec.subject);
        Some(DraftLine { id: r.id.clone(), path: thread.spec.path.clone(), line, place, words: words(&r.body) })
    });
    threads.chain(replies).collect()
}

/// Viewed progress over a pull request's files (plan 17 §5.11).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    pub viewed: usize,
    pub total: usize,
    /// Files viewed, then changed by a push: GitHub's `DISMISSED`, drawn amber.
    pub changed: usize,
}

impl Progress {
    /// `viewer`'s marks over `total` files; without a viewer nothing is known.
    pub fn of(viewer: Option<&PullViewer>, total: usize) -> Option<Self> {
        let v = viewer?;
        let count = |s: ViewedState| v.viewed.values().filter(|x| **x == s).count();
        Some(Self { viewed: count(ViewedState::Viewed), total: total.max(count(ViewedState::Viewed)), changed: count(ViewedState::Dismissed) })
    }

    /// `3/12`.
    pub fn label(self) -> String {
        format!("{}/{}", self.viewed, self.total)
    }
}

/// `path`'s viewed state in `viewer`; unviewed when it has none.
pub fn viewed_state(viewer: Option<&PullViewer>, path: &str) -> ViewedState {
    viewer.and_then(|v| v.viewed.get(path).copied()).unwrap_or(ViewedState::Unviewed)
}

/// The first file after `from` in `paths` that isn't viewed, wrapping round; `None` when
/// every other one is.
pub fn next_unviewed(paths: &[&str], viewer: Option<&PullViewer>, from: usize) -> Option<usize> {
    let n = paths.len();
    (1..n)
        .map(|k| (from + k) % n)
        .find(|&i| viewed_state(viewer, paths[i]) != ViewedState::Viewed)
}

/// The paths under `folder`, a compressed folder of the tree such as `crates/ui/src`.
pub fn paths_under<'a>(paths: &[&'a str], folder: &str) -> Vec<&'a str> {
    let prefix = format!("{}/", folder.trim_end_matches('/'));
    paths.iter().copied().filter(|p| p.starts_with(&prefix)).collect()
}

/// One comment of a card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CardComment {
    /// The comment's node id, or `pending_n` for one the overlay shows before GitHub has it.
    pub id: String,
    pub author: Option<UserId>,
    pub body: String,
    pub at: Option<DateTime<Utc>>,
    /// A draft in the caller's pending review.
    pub pending: bool,
    /// Posted and not back from GitHub yet.
    pub sending: bool,
    /// Edited on GitHub since it was written.
    pub edited: bool,
}

/// A thread's card, as the diff draws it (plan 17 §6.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Card {
    pub path: String,
    /// Where the thread sits; a draft's is where it was written.
    pub thread: ReviewThread,
    /// A new thread in the pending review, which can't be resolved or replied to yet.
    pub draft: bool,
    pub comments: Vec<CardComment>,
}

/// Comment edits and deletions sent and not yet back, which the cards show at once.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommentEdits {
    /// New text by comment id.
    pub edited: HashMap<String, String>,
    pub deleted: HashSet<String>,
}

/// Every card of `pull`: its threads, with resolves, drafts, replies in flight and comment
/// edits applied, then a card per draft thread, keyed `draft:{comment id}`.
pub fn cards(
    replica: &Replica,
    pending: &Pending,
    viewer: Option<&PullViewer>,
    edits: &CommentEdits,
    pull: &PullId,
    me: &UserId,
) -> Vec<(ThreadId, Card)> {
    let text = |id: &str, body: &str| edits.edited.get(id).cloned().unwrap_or_else(|| body.to_owned());
    let drafts = viewer.and_then(|v| v.pending.as_ref());
    let mut out = Vec::new();
    for t in replica.threads_on(pull) {
        let thread = pending.thread(replica, &t.id).unwrap_or_else(|| t.spec.clone());
        let mut comments: Vec<CardComment> = thread
            .comments
            .iter()
            .filter_map(|c| replica.review_comments.get(c))
            .filter(|c| !edits.deleted.contains(c.id.as_str()))
            .map(|c| CardComment {
                id: c.id.to_string(),
                author: c.spec.author.clone(),
                body: text(c.id.as_str(), &c.spec.body),
                at: Some(c.spec.github_created_at),
                pending: false,
                sending: false,
                edited: c.spec.github_updated_at > c.spec.github_created_at + chrono::Duration::seconds(1),
            })
            .collect();
        let replies = drafts.into_iter().flat_map(|p| p.replies.iter()).filter(|r| r.thread == t.id);
        comments.extend(replies.filter(|r| !edits.deleted.contains(&r.id)).map(|r| CardComment {
            id: r.id.clone(),
            author: Some(me.clone()),
            body: text(&r.id, &r.body),
            at: None,
            pending: true,
            sending: r.id.starts_with("pending_"),
            edited: false,
        }));
        comments.extend(pending.replies(&t.id).into_iter().enumerate().map(|(i, body)| CardComment {
            id: format!("sending_{}_{i}", t.id),
            author: Some(me.clone()),
            body: body.to_owned(),
            at: None,
            pending: false,
            sending: true,
            edited: false,
        }));
        if comments.is_empty() {
            continue;
        }
        out.push((t.id.clone(), Card { path: thread.path.clone(), thread, draft: false, comments }));
    }
    for d in drafts.into_iter().flat_map(|p| p.threads.iter()) {
        if edits.deleted.contains(&d.id) {
            continue;
        }
        let thread = ReviewThread {
            pull: pull.clone(),
            path: d.path.clone(),
            subject: d.subject.clone(),
            original: d.subject.clone(),
            original_commit: None,
            outdated: false,
            resolved: false,
            resolved_by: None,
            comments: Vec::new(),
        };
        let comment = CardComment {
            id: d.id.clone(),
            author: Some(me.clone()),
            body: text(&d.id, &d.body),
            at: None,
            pending: true,
            sending: d.id.starts_with("pending_"),
            edited: false,
        };
        out.push((ThreadId::from(format!("{DRAFT_PREFIX}{}", d.id)), Card { path: d.path.clone(), thread, draft: true, comments: vec![comment] }));
    }
    out
}

/// What the composer is writing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ComposerFor {
    /// A new thread on `path`: on lines, or on the file.
    Thread { path: String, subject: ThreadSubject },
    /// A reply in a thread.
    Reply { thread: ThreadId },
    /// A new text for one of the caller's comments, in the card `card`.
    Edit { card: ThreadId, comment: String },
}

impl ComposerFor {
    /// The key the composer's unsent text is kept under in `sessionStorage` (gap-fill 6).
    pub fn storage_key(&self, pull: &PullId) -> String {
        match self {
            Self::Thread { path, subject: ThreadSubject::Line { side, line, .. } } => {
                format!("circular.composer.{pull}.{path}.{side:?}{line}")
            }
            Self::Thread { path, subject: ThreadSubject::File } => format!("circular.composer.{pull}.{path}"),
            Self::Reply { thread } => format!("circular.composer.{pull}.reply.{thread}"),
            Self::Edit { comment, .. } => format!("circular.composer.{pull}.edit.{comment}"),
        }
    }
}

/// What leaving a composer sends, by how it was left (D170).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Send {
    /// Nothing was typed: the composer just closes.
    Nothing,
    /// A draft in the pending review.
    Draft,
    /// Posted at once: "Comment now".
    Now,
    /// An edit of a comment.
    Edit,
}

impl Send {
    /// What leaving a composer for `what` with `text` sends; `now` is "Comment now"
    /// (`⇧⌘Enter`). Every other way out adds to the review.
    pub fn of(what: &ComposerFor, text: &str, now: bool) -> Self {
        match what {
            ComposerFor::Edit { .. } => Self::Edit,
            _ if text.trim().is_empty() => Self::Nothing,
            _ if now => Self::Now,
            _ => Self::Draft,
        }
    }
}

#[cfg(test)]
mod tests {
    use circular_types::diff::Hunk;
    use circular_types::pull::{PendingReply, PendingReview, PendingThread, RepoPermission, ViewerCan};

    use super::*;

    fn line(kind: LineKind, old: Option<u32>, new: Option<u32>) -> DiffLine {
        DiffLine::new(kind, old, new, "x")
    }

    fn hunks() -> Commentable {
        // Old 10..=14 and new 10..=16; old 40..=42 and new 42..=45.
        let h = |old_start, old_lines, new_start, new_lines| Hunk { old_start, old_lines, new_start, new_lines };
        Commentable::new(Some(&[h(10, 5, 10, 7), h(40, 3, 42, 4)]))
    }

    const HEAD: Mapping = Mapping { right_is_head: true, interdiff: false };

    #[test]
    fn a_line_in_a_hunk_takes_a_line_comment() {
        let added = line(LineKind::Added, None, Some(12));
        assert_eq!(
            comment_at(&[&added], &hunks(), HEAD),
            CommentAt::Lines(ThreadSubject::Line { side: Side::Right, line: 12, start: None })
        );
        let removed = line(LineKind::Removed, Some(11), None);
        assert_eq!(
            comment_at(&[&removed], &hunks(), HEAD),
            CommentAt::Lines(ThreadSubject::Line { side: Side::Left, line: 11, start: None })
        );
    }

    #[test]
    fn a_range_within_one_hunk_keeps_its_start() {
        let (a, b) = (line(LineKind::Context, Some(10), Some(10)), line(LineKind::Added, None, Some(13)));
        assert_eq!(
            comment_at(&[&a, &b], &hunks(), HEAD),
            CommentAt::Lines(ThreadSubject::Line {
                side: Side::Right,
                line: 13,
                start: Some(LineRef { side: Side::Right, line: 10 }),
            })
        );
        // Across two hunks GitHub refuses it: the file takes it.
        let far = line(LineKind::Added, None, Some(43));
        assert_eq!(comment_at(&[&a, &far], &hunks(), HEAD), CommentAt::File);
    }

    #[test]
    fn lines_outside_the_hunks_offer_the_file() {
        let context = line(LineKind::Context, Some(30), Some(31));
        assert_eq!(comment_at(&[&context], &hunks(), HEAD), CommentAt::File);
        assert!(!line_commentable(&context, &hunks(), HEAD));
        assert!(line_commentable(&line(LineKind::Added, None, Some(44)), &hunks(), HEAD));
        // A file GitHub sent no patch for takes only file comments.
        let none = Commentable::new(None);
        assert_eq!(comment_at(&[&line(LineKind::Added, None, Some(12))], &none, HEAD), CommentAt::File);
    }

    #[test]
    fn an_interdiff_maps_only_the_heads_lines() {
        let inter = Mapping { right_is_head: true, interdiff: true };
        let added = line(LineKind::Added, None, Some(12));
        assert!(matches!(comment_at(&[&added], &hunks(), inter), CommentAt::Lines(_)));
        // The left side is the older revision, which comments can't anchor to.
        let removed = line(LineKind::Removed, Some(11), None);
        assert_eq!(comment_at(&[&removed], &hunks(), inter), CommentAt::File);
        assert!(!line_commentable(&removed, &hunks(), inter));
        // A range that doesn't end at the head takes no comments at all.
        let old = Mapping { right_is_head: false, interdiff: true };
        assert_eq!(comment_at(&[&added], &hunks(), old), CommentAt::NotHead);
        assert!(!line_commentable(&added, &hunks(), old));
    }

    #[test]
    fn suggestions_fence_the_lines_with_the_caret_inside() {
        let (text, caret) = suggestion(&["let a = 1;", "let b = 2;"]);
        assert_eq!(text, "```suggestion\nlet a = 1;\nlet b = 2;\n```");
        assert_eq!(&text[..caret], "```suggestion\nlet a = 1;\nlet b = 2;");
    }

    fn viewer(viewed: &[(&str, ViewedState)], threads: usize, replies: usize) -> PullViewer {
        let thread = |i: usize| PendingThread {
            id: format!("c{i}"),
            path: "src/lib.rs".into(),
            subject: ThreadSubject::Line { side: Side::Right, line: i as u32 + 1, start: None },
            body: format!("Draft {i}\nmore"),
        };
        let reply = |i: usize| PendingReply { id: format!("r{i}"), thread: ThreadId::from("t".to_owned()), body: "Reply".into() };
        PullViewer {
            owner: UserId::from("u".to_owned()),
            pull: PullId::from("p".to_owned()),
            viewed: viewed.iter().map(|(p, s)| ((*p).to_owned(), *s)).collect(),
            pending: (threads + replies > 0).then(|| PendingReview {
                id: "rev".into(),
                body: String::new(),
                commit: String::new(),
                threads: (0..threads).map(thread).collect(),
                replies: (0..replies).map(reply).collect(),
            }),
            can: ViewerCan::default(),
            permission: RepoPermission::Write,
            head: String::new(),
            read_at: DateTime::UNIX_EPOCH,
            opened_at: DateTime::UNIX_EPOCH,
        }
    }

    #[test]
    fn the_pill_counts_threads_and_replies() {
        assert_eq!(draft_count(None), 0);
        assert_eq!(pill_label(draft_count(Some(&viewer(&[], 0, 0)))), "Review");
        assert_eq!(pill_label(draft_count(Some(&viewer(&[], 1, 0)))), "Review · 1 comment");
        assert_eq!(pill_label(draft_count(Some(&viewer(&[], 2, 2)))), "Review · 4 comments");
    }

    #[test]
    fn draft_lines_say_where_each_draft_is() {
        let v = viewer(&[], 2, 1);
        let lines = draft_lines(&v, &Replica::default());
        // The reply's thread isn't in the replica, so only the threads list.
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1].place, "src/lib.rs:2");
        assert_eq!(lines[1].words, "Draft 1");
        assert_eq!(lines[1].line, Some(LineAt { side: Side::Right, line: 2 }));
    }

    #[test]
    fn progress_counts_viewed_and_changed_files() {
        let v = viewer(&[("a", ViewedState::Viewed), ("b", ViewedState::Dismissed), ("c", ViewedState::Unviewed)], 0, 0);
        assert_eq!(Progress::of(Some(&v), 4), Some(Progress { viewed: 1, total: 4, changed: 1 }));
        assert_eq!(Progress::of(None, 4), None);
        assert_eq!(Progress::of(Some(&v), 4).unwrap().label(), "1/4");
        let paths = ["a", "b", "c", "d"];
        assert_eq!(next_unviewed(&paths, Some(&v), 0), Some(1));
        assert_eq!(next_unviewed(&paths, Some(&v), 3), Some(1), "wraps past the viewed one");
        assert_eq!(paths_under(&["src/a.rs", "src/b/c.rs", "srcx/d.rs"], "src"), ["src/a.rs", "src/b/c.rs"]);
    }

    #[test]
    fn leaving_a_composer_adds_to_the_review() {
        let thread = ComposerFor::Thread { path: "a".into(), subject: ThreadSubject::File };
        assert_eq!(Send::of(&thread, "  ", false), Send::Nothing);
        assert_eq!(Send::of(&thread, "Looks off", false), Send::Draft);
        assert_eq!(Send::of(&thread, "Looks off", true), Send::Now);
        let edit = ComposerFor::Edit { card: ThreadId::from("t".to_owned()), comment: "c".into() };
        assert_eq!(Send::of(&edit, "", false), Send::Edit);
    }

    #[test]
    fn cards_show_drafts_and_edits_at_once() {
        let replica = Replica::default();
        let pending = Pending::default();
        let me = UserId::from("u".to_owned());
        let pull = PullId::from("p".to_owned());
        let v = viewer(&[], 2, 0);
        let mut edits = CommentEdits::default();
        edits.edited.insert("c0".into(), "Fixed".into());
        edits.deleted.insert("c1".into());
        let cards = cards(&replica, &pending, Some(&v), &edits, &pull, &me);
        assert_eq!(cards.len(), 1);
        let (id, card) = &cards[0];
        assert_eq!(id.as_str(), "draft:c0");
        assert!(card.draft);
        assert_eq!(card.comments[0].body, "Fixed");
        assert!(card.comments[0].pending);
    }
}
