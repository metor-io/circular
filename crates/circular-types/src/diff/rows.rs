//! A file diff flattened into the rows a unified view draws.

use std::collections::HashMap;
use std::ops::Range;

use super::{DiffOptions, InlineChange, LineDiff, Move, OpTag, Side, Text};

/// What a row shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LineKind {
    /// Unchanged, on both sides.
    Context,
    /// Only on the new side.
    Added,
    /// Only on the old side.
    Removed,
}

/// Where a moved line went, or came from, as a 0-based line on the other side.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Moved {
    /// A removed line that moved to this new line.
    To(usize),
    /// An added line that moved from this old line.
    From(usize),
}

/// One line of a unified diff.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct LineRow {
    /// What the row shows.
    pub kind: LineKind,
    /// The 0-based old line; `None` for an added line. The gutter shows it plus one.
    pub old: Option<usize>,
    /// The 0-based new line; `None` for a removed line. The gutter shows it plus one.
    pub new: Option<usize>,
    /// Byte ranges of the changed words in the line's text ([`LineDiff::inline`]).
    pub inline: Vec<Range<usize>>,
    /// Set when the line is part of a moved block ([`LineDiff::moves`]).
    pub moved: Option<Moved>,
    /// True for a new line that a rebase explains ([`super::Interdiff::rebase`]).
    pub rebase: bool,
}

/// Unchanged lines collapsed between hunks, which "expand context" reveals. Both ranges have
/// the same length.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Gap {
    /// The 0-based old lines hidden.
    pub old: Range<usize>,
    /// The 0-based new lines hidden.
    pub new: Range<usize>,
}

impl Gap {
    /// The number of lines hidden.
    pub fn len(&self) -> usize {
        self.new.len()
    }

    /// True when nothing is hidden.
    pub fn is_empty(&self) -> bool {
        self.new.is_empty()
    }
}

/// A row of a unified diff.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Row {
    /// A line.
    Line(LineRow),
    /// Collapsed unchanged lines.
    Gap(Gap),
}

/// How much of a [`Gap`] to reveal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Expand {
    /// All of it.
    All,
    /// This many lines from its top, below the hunk before it.
    Start(usize),
    /// This many lines from its bottom, above the hunk after it.
    End(usize),
}

/// A file diff as the rows a unified view draws, with unchanged lines beyond the context
/// collapsed into [`Gap`]s. A side-by-side view pairs each run of removed rows with the added
/// rows after it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiffRows {
    /// The rows, top to bottom.
    pub rows: Vec<Row>,
}

impl DiffRows {
    /// Flattens a diff, keeping `context` unchanged lines around each change.
    pub fn new(diff: &LineDiff, inline: &[InlineChange], moves: &[Move], context: u32) -> Self {
        let context = context as usize;
        let mut highlights: HashMap<(Side, usize), &[Range<usize>]> = HashMap::new();
        for change in inline {
            highlights.insert((change.side, change.line), &change.ranges);
        }
        let mut moved: HashMap<(Side, usize), Moved> = HashMap::new();
        for block in moves {
            for (old, new) in block.old.clone().zip(block.new.clone()) {
                moved.insert((Side::Left, old), Moved::To(new));
                moved.insert((Side::Right, new), Moved::From(old));
            }
        }
        let changed = |kind: LineKind, side: Side, line: usize| {
            let (old, new) = match side {
                Side::Left => (Some(line), None),
                Side::Right => (None, Some(line)),
            };
            Row::Line(LineRow {
                kind,
                old,
                new,
                inline: highlights
                    .get(&(side, line))
                    .map(|r| r.to_vec())
                    .unwrap_or_default(),
                moved: moved.get(&(side, line)).copied(),
                rebase: false,
            })
        };

        let mut rows = Vec::new();
        let last = diff.ops.len().saturating_sub(1);
        for (index, op) in diff.ops.iter().enumerate() {
            match op.tag {
                OpTag::Equal => {
                    let len = op.old.len();
                    let head = if index > 0 { context.min(len) } else { 0 };
                    let tail = if index < last { context.min(len) } else { 0 };
                    if head + tail >= len {
                        push_context(&mut rows, op.old.start, op.new.start, len);
                        continue;
                    }
                    push_context(&mut rows, op.old.start, op.new.start, head);
                    rows.push(Row::Gap(Gap {
                        old: op.old.start + head..op.old.end - tail,
                        new: op.new.start + head..op.new.end - tail,
                    }));
                    push_context(&mut rows, op.old.end - tail, op.new.end - tail, tail);
                }
                _ => {
                    rows.extend(
                        op.old
                            .clone()
                            .map(|line| changed(LineKind::Removed, Side::Left, line)),
                    );
                    rows.extend(
                        op.new
                            .clone()
                            .map(|line| changed(LineKind::Added, Side::Right, line)),
                    );
                }
            }
        }
        Self { rows }
    }

    /// Marks the added lines in `ranges` (0-based new lines) as explained by a rebase.
    pub fn mark_rebase(&mut self, ranges: &[Range<usize>]) {
        for row in &mut self.rows {
            if let Row::Line(line) = row
                && line.kind == LineKind::Added
                && line
                    .new
                    .is_some_and(|new| ranges.iter().any(|r| r.contains(&new)))
            {
                line.rebase = true;
            }
        }
    }

    /// Reveals part of the gap at row `index`. Returns false, changing nothing, when that row
    /// isn't a gap.
    pub fn expand(&mut self, index: usize, how: Expand) -> bool {
        let Some(Row::Gap(gap)) = self.rows.get(index).cloned() else {
            return false;
        };
        let len = gap.len();
        let (before, after) = match how {
            Expand::All => (len, 0),
            Expand::Start(n) => (n.min(len), 0),
            Expand::End(n) => (0, n.min(len)),
        };
        let mut replacement = Vec::new();
        push_context(&mut replacement, gap.old.start, gap.new.start, before);
        if before + after < len {
            replacement.push(Row::Gap(Gap {
                old: gap.old.start + before..gap.old.end - after,
                new: gap.new.start + before..gap.new.end - after,
            }));
        }
        push_context(
            &mut replacement,
            gap.old.end - after,
            gap.new.end - after,
            after,
        );
        self.rows.splice(index..index + 1, replacement);
        true
    }
}

/// Pushes `len` context rows starting at `old` and `new`.
fn push_context(rows: &mut Vec<Row>, old: usize, new: usize, len: usize) {
    rows.extend((0..len).map(|offset| {
        Row::Line(LineRow {
            kind: LineKind::Context,
            old: Some(old + offset),
            new: Some(new + offset),
            inline: Vec::new(),
            moved: None,
            rebase: false,
        })
    }));
}

/// Everything the review view draws for one file: the diff, its highlights, its moved blocks
/// and its rows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileDiff {
    /// The line diff.
    pub diff: LineDiff,
    /// Changed words inside replaced blocks.
    pub inline: Vec<InlineChange>,
    /// Moved blocks.
    pub moves: Vec<Move>,
    /// The rows to draw.
    pub rows: DiffRows,
}

impl FileDiff {
    /// Diffs `old` against `new` and flattens the result.
    pub fn new(old: &Text, new: &Text, opts: &DiffOptions) -> Self {
        Self::with_diff(LineDiff::new(old, new, opts), old, new, opts.context)
    }

    /// Flattens a diff already made from `old` and `new`, such as an
    /// [`Interdiff`](super::Interdiff)'s.
    pub fn with_diff(diff: LineDiff, old: &Text, new: &Text, context: u32) -> Self {
        let inline = diff.inline(old, new);
        let moves = diff.moves(old, new);
        let rows = DiffRows::new(&diff, &inline, &moves, context);
        Self {
            diff,
            inline,
            moves,
            rows,
        }
    }
}
