//! What GitHub says about a file's diff: its status, its hunks and the lines it accepts
//! comments on.

use std::ops::RangeInclusive;

use serde::{Deserialize, Serialize};

/// A side of a diff, as GitHub's `LEFT` and `RIGHT`.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    /// The old side: the merge base, or the older revision.
    Left,
    /// The new side: the head.
    Right,
}

/// How a file changed in a pull request, as GitHub's `pulls/{n}/files` reports it.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum FileStatus {
    /// New in the head.
    Added,
    /// Changed in place.
    Modified,
    /// Gone from the head.
    Removed,
    /// Moved from `previous_path`, possibly with changes.
    Renamed,
    /// Copied from `previous_path`, possibly with changes.
    Copied,
    /// Only the mode changed.
    Changed,
    /// Listed without a change.
    Unchanged,
}

/// A hunk header of GitHub's patch, `@@ -old_start,old_lines +new_start,new_lines @@`.
///
/// Line numbers are 1-based. A side with no lines has its start on the line before the hunk,
/// or 0 at the top of the file, as in any unified diff.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Hunk {
    /// The first old line.
    pub old_start: u32,
    /// The number of old lines, context included.
    pub old_lines: u32,
    /// The first new line.
    pub new_start: u32,
    /// The number of new lines, context included.
    pub new_lines: u32,
}

impl Hunk {
    /// The hunks of a unified-diff patch, such as the `patch` GitHub sends per file. Lines that
    /// aren't well-formed hunk headers are skipped.
    pub fn parse_patch(patch: &str) -> Vec<Hunk> {
        patch.lines().filter_map(Hunk::parse_header).collect()
    }

    /// Parses one `@@ -a,b +c,d @@` header line. A count left out is 1, as in git.
    pub fn parse_header(line: &str) -> Option<Hunk> {
        let rest = line.strip_prefix("@@ -")?;
        let (ranges, _) = rest.split_once(" @@")?;
        let (old, new) = ranges.split_once(" +")?;
        let range = |s: &str| -> Option<(u32, u32)> {
            match s.split_once(',') {
                Some((start, lines)) => Some((start.parse().ok()?, lines.parse().ok()?)),
                None => Some((s.parse().ok()?, 1)),
            }
        };
        let (old_start, old_lines) = range(old)?;
        let (new_start, new_lines) = range(new)?;
        Some(Hunk {
            old_start,
            old_lines,
            new_start,
            new_lines,
        })
    }

    /// The 1-based lines the hunk covers on `side`, or `None` when it has none there.
    pub fn lines(&self, side: Side) -> Option<RangeInclusive<u32>> {
        let (start, count) = match side {
            Side::Left => (self.old_start, self.old_lines),
            Side::Right => (self.new_start, self.new_lines),
        };
        (count > 0).then(|| start..=start + count - 1)
    }
}

/// The lines GitHub accepts a line comment on: those inside its own hunks of the file.
///
/// Our histogram hunks may differ slightly from GitHub's, so GitHub's (stored on the revision)
/// stay the map (plan 16 §5.3). Lines are 1-based.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Commentable {
    hunks: Vec<Hunk>,
}

impl Commentable {
    /// From the revision's hunks. `None`, when GitHub sent no patch (binary or too large),
    /// leaves only file-level comments.
    pub fn new(hunks: Option<&[Hunk]>) -> Self {
        Self {
            hunks: hunks.map(<[Hunk]>::to_vec).unwrap_or_default(),
        }
    }

    /// True when `line` on `side` lies inside one of GitHub's hunks.
    pub fn line(&self, side: Side, line: u32) -> bool {
        self.range(side, line, line)
    }

    /// True when `start..=end` on `side` lies inside a single hunk, as GitHub requires of a
    /// multi-line comment.
    pub fn range(&self, side: Side, start: u32, end: u32) -> bool {
        start <= end
            && self
                .hunks
                .iter()
                .filter_map(|hunk| hunk.lines(side))
                .any(|lines| lines.contains(&start) && lines.contains(&end))
    }

    /// True when no line takes a comment, only the file.
    pub fn is_file_only(&self) -> bool {
        self.hunks.is_empty()
    }
}
