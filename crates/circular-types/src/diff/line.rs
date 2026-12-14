//! Line diffs, their hunks and moved blocks.

use std::ops::Range;

use super::{DiffOptions, MOVE_MIN_ALNUM, MOVE_MIN_LINES, Text, Whitespace, engine};

/// What an [`Op`] does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OpTag {
    /// The lines match (under the diff's [`Whitespace`] mode).
    Equal,
    /// Old lines removed; the new range is empty, at the position they were removed from.
    Delete,
    /// New lines added; the old range is empty, at the position they were added at.
    Insert,
    /// Old lines replaced by new ones.
    Replace,
}

/// One step of a line diff, over 0-based line ranges of each side.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Op {
    /// What the step does.
    pub tag: OpTag,
    /// The old lines it covers; empty for [`OpTag::Insert`].
    pub old: Range<usize>,
    /// The new lines it covers; empty for [`OpTag::Delete`].
    pub new: Range<usize>,
}

impl Op {
    /// True for anything but [`OpTag::Equal`].
    pub fn is_change(&self) -> bool {
        self.tag != OpTag::Equal
    }
}

impl From<&similar::DiffOp> for Op {
    fn from(op: &similar::DiffOp) -> Self {
        let (tag, old, new) = op.as_tag_tuple();
        let tag = match tag {
            similar::DiffTag::Equal => OpTag::Equal,
            similar::DiffTag::Delete => OpTag::Delete,
            similar::DiffTag::Insert => OpTag::Insert,
            similar::DiffTag::Replace => OpTag::Replace,
        };
        Self { tag, old, new }
    }
}

/// A line diff of two [`Text`]s: histogram with git's indent heuristic, no deadline.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LineDiff {
    /// The steps, covering both texts in order.
    pub ops: Vec<Op>,
    /// The whitespace mode the lines were compared under, which [`LineDiff::moves`] reuses.
    pub whitespace: Whitespace,
}

/// A run of changes with its surrounding context, as in a unified diff.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct DiffHunk {
    /// The old lines it covers, context included.
    pub old: Range<usize>,
    /// The new lines it covers, context included.
    pub new: Range<usize>,
    /// Its steps, starting and ending with context where there is any.
    pub ops: Vec<Op>,
}

/// A block of lines that moved, from [`LineDiff::moves`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Move {
    /// The removed lines on the old side.
    pub old: Range<usize>,
    /// The added lines on the new side.
    pub new: Range<usize>,
    /// The change in indentation, in columns (a tab counts 4): positive when indented further.
    pub indent: isize,
}

impl LineDiff {
    /// Diffs `old` against `new`.
    pub fn new(old: &Text, new: &Text, opts: &DiffOptions) -> Self {
        let diff = engine(opts.whitespace).diff_lines(old.as_str(), new.as_str());
        Self {
            ops: diff.ops().iter().map(Op::from).collect(),
            whitespace: opts.whitespace,
        }
    }

    /// True when nothing changed.
    pub fn is_empty(&self) -> bool {
        !self.ops.iter().any(Op::is_change)
    }

    /// Lines added and removed, as GitHub counts them: `(additions, deletions)`.
    pub fn stats(&self) -> (usize, usize) {
        self.ops
            .iter()
            .fold((0, 0), |(added, removed), op| match op.tag {
                OpTag::Equal => (added, removed),
                _ => (added + op.new.len(), removed + op.old.len()),
            })
    }

    /// Groups the changes into hunks with `context` unchanged lines around each. Changes closer
    /// than twice the context share a hunk.
    pub fn hunks(&self, context: u32) -> Vec<DiffHunk> {
        let ops = self
            .ops
            .iter()
            .map(|op| match op.tag {
                OpTag::Equal => similar::DiffOp::Equal {
                    old_index: op.old.start,
                    new_index: op.new.start,
                    len: op.old.len(),
                },
                OpTag::Delete => similar::DiffOp::Delete {
                    old_index: op.old.start,
                    old_len: op.old.len(),
                    new_index: op.new.start,
                },
                OpTag::Insert => similar::DiffOp::Insert {
                    old_index: op.old.start,
                    new_index: op.new.start,
                    new_len: op.new.len(),
                },
                OpTag::Replace => similar::DiffOp::Replace {
                    old_index: op.old.start,
                    old_len: op.old.len(),
                    new_index: op.new.start,
                    new_len: op.new.len(),
                },
            })
            .collect();
        similar::group_diff_ops(ops, context as usize)
            .into_iter()
            .filter_map(|group| {
                let ops: Vec<Op> = group.iter().map(Op::from).collect();
                let (first, last) = (ops.first()?, ops.last()?);
                Some(DiffHunk {
                    old: first.old.start..last.old.end,
                    new: first.new.start..last.new.end,
                    ops,
                })
            })
            .collect()
    }

    /// Blocks of lines that moved (`similar::EditScript`, BDiff), at least [`MOVE_MIN_LINES`]
    /// lines and [`MOVE_MIN_ALNUM`] letters and digits. Copies are ignored: on repetitive files
    /// they are mostly noise.
    ///
    /// `old` and `new` must be the texts this diff was made from.
    pub fn moves(&self, old: &Text, new: &Text) -> Vec<Move> {
        if self.is_empty() {
            return Vec::new();
        }
        let diff = engine(self.whitespace).diff_lines(old.as_str(), new.as_str());
        let script = similar::EditScriptConfig::new()
            .copies(false)
            .splits(false)
            .min_move_lines(MOVE_MIN_LINES)
            .build(&diff);
        script
            .iter()
            .filter_map(|action| match *action {
                similar::EditAction::Move {
                    old_index,
                    new_index,
                    len,
                    indent,
                } => Some(Move {
                    old: old_index..old_index + len,
                    new: new_index..new_index + len,
                    indent,
                }),
                _ => None,
            })
            .filter(|moved| {
                let alnum: usize = moved
                    .old
                    .clone()
                    .map(|index| {
                        old.line(index)
                            .chars()
                            .filter(|c| c.is_alphanumeric())
                            .count()
                    })
                    .sum();
                alnum >= MOVE_MIN_ALNUM
            })
            .collect()
    }
}
