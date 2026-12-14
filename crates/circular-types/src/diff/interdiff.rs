//! What the author changed between two revisions of a pull request (D155).

use std::collections::HashMap;
use std::ops::Range;

use super::{DiffOptions, LineDiff, Text, Whitespace, merge_engine};

/// One file's four blobs across two revisions. `None` is a file that doesn't exist there.
///
/// A file in only one revision's change list passes its merge-base blob as that revision's head,
/// which is what the reviewer saw then (plan 16 §5.2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sides<'a> {
    /// The file at the older revision's merge base.
    pub old_base: Option<&'a str>,
    /// The file at the older revision's head.
    pub old_head: Option<&'a str>,
    /// The file at the newer revision's merge base.
    pub new_base: Option<&'a str>,
    /// The file at the newer revision's head.
    pub new_head: Option<&'a str>,
}

/// How an [`Interdiff`] was made.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum InterdiffMode {
    /// The merge base didn't move: old head against new head.
    HeadToHead,
    /// The base moved: the old change re-applied onto the new base, against the new head.
    Rebased,
    /// The old change conflicts with the new base: old head against new head, with the lines
    /// the base change explains marked in [`Interdiff::rebase`].
    RebaseConflict,
}

/// Per file, what the author changed between two revisions, without the upstream changes a
/// rebase brought in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Interdiff {
    /// The diff of [`Interdiff::left`] against the new head.
    pub diff: LineDiff,
    /// The left side's text: the old head, or the old change re-applied onto the new base.
    pub left: String,
    /// New-head lines (0-based ranges) that the base change explains. Only set for
    /// [`InterdiffMode::RebaseConflict`]; the GUI may dim or hide them.
    pub rebase: Vec<Range<usize>>,
    /// How it was made.
    pub mode: InterdiffMode,
}

impl Interdiff {
    /// Compares two revisions of one file.
    ///
    /// 1. If the merge base didn't change, diffs old head against new head.
    /// 2. Otherwise three-way-merges `old_base → old_head` onto `new_base` and diffs the result
    ///    against the new head.
    /// 3. On a conflict, diffs old head against new head and marks the new-head lines that the
    ///    base change `old_base → new_base` explains.
    pub fn new(sides: &Sides, opts: &DiffOptions) -> Self {
        let old_head = sides.old_head.unwrap_or_default();
        let new_head = Text::new(sides.new_head.unwrap_or_default());
        let head_to_head = |mode, rebase| {
            let left = Text::new(old_head);
            Self {
                diff: LineDiff::new(&left, &new_head, opts),
                left: left.as_str().to_owned(),
                rebase,
                mode,
            }
        };
        if sides.old_base == sides.new_base {
            return head_to_head(InterdiffMode::HeadToHead, Vec::new());
        }

        let old_base = Text::new(sides.old_base.unwrap_or_default());
        let new_base = Text::new(sides.new_base.unwrap_or_default());
        let theirs = Text::new(old_head);
        match rebase(&old_base, &new_base, &theirs) {
            Some(left) => {
                let left_text = Text::new(&left);
                let diff = LineDiff::new(&left_text, &new_head, opts);
                Self {
                    diff,
                    left,
                    rebase: Vec::new(),
                    mode: InterdiffMode::Rebased,
                }
            }
            None => {
                let marks =
                    rebase_marks(&old_base, &new_base, &Text::new(old_head), &new_head, opts);
                head_to_head(InterdiffMode::RebaseConflict, marks)
            }
        }
    }
}

/// Re-applies `base → change` onto `onto`, or `None` on a conflict.
fn rebase(base: &Text, onto: &Text, change: &Text) -> Option<String> {
    let merge = merge_engine().merge_lines(base.as_str(), onto.as_str(), change.as_str());
    if merge.is_conflicted() {
        return None;
    }
    let mut out = String::with_capacity(onto.as_str().len());
    for region in merge.regions() {
        let lines: Vec<&str> = match region.resolution() {
            similar::MergeResolution::Theirs => region
                .theirs_range()
                .filter_map(|index| merge.theirs_line(index))
                .collect(),
            _ => region
                .ours_range()
                .filter_map(|index| merge.ours_line(index))
                .collect(),
        };
        for line in lines {
            // Only a file's last line lacks a newline; one that no longer ends the file gets one.
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(line);
        }
    }
    Some(out)
}

/// The new-head lines that the base change explains: lines of the interdiff's new side whose
/// text the base change added, matched once each.
fn rebase_marks(
    old_base: &Text,
    new_base: &Text,
    old_head: &Text,
    new_head: &Text,
    opts: &DiffOptions,
) -> Vec<Range<usize>> {
    let base_diff = LineDiff::new(
        old_base,
        new_base,
        &DiffOptions {
            whitespace: Whitespace::Exact,
            ..*opts
        },
    );
    let mut added: HashMap<&str, usize> = HashMap::new();
    for op in base_diff.ops.iter().filter(|op| op.is_change()) {
        for index in op.new.clone() {
            *added.entry(new_base.line(index)).or_default() += 1;
        }
    }
    let interdiff = LineDiff::new(old_head, new_head, opts);
    let mut marks: Vec<Range<usize>> = Vec::new();
    for op in interdiff.ops.iter().filter(|op| op.is_change()) {
        for index in op.new.clone() {
            let Some(count) = added
                .get_mut(new_head.line(index))
                .filter(|count| **count > 0)
            else {
                continue;
            };
            *count -= 1;
            match marks.last_mut() {
                Some(last) if last.end == index => last.end = index + 1,
                _ => marks.push(index..index + 1),
            }
        }
    }
    marks
}
