//! Diffs for pull-request review (plan 16 §5).
//!
//! One module, built for wasm and native: the client renders with it and the server applies
//! suggestions with it, so both see the same lines. It wraps `similar` (D154) and never exposes
//! it, so the traps the investigation found can't be reached:
//!
//! - **Only histogram,** with git's indent heuristic. `similar`'s Myers and Patience give worse
//!   hunks on real code (`plans/investigations/diff-algorithms.md`).
//! - **No deadline.** A wall-clock deadline makes output depend on the machine, and
//!   `Instant::now()` panics on `wasm32-unknown-unknown`. `similar` is built without `std`, so
//!   its deadline type is `()`, and `clippy.toml` bans the constructors that default to Myers.
//!
//! Two numbering schemes meet here. Everything this module computes ([`Op`], [`Move`],
//! [`InlineChange`], [`Row`], rebase marks) counts lines as 0-based indexes into a [`Text`].
//! Everything GitHub sends or accepts ([`Hunk`], [`Commentable`], [`SuggestionThread`]) counts
//! 1-based line numbers, as GitHub does.

use serde::{Deserialize, Serialize};

mod generated;
mod github;
mod inline;
mod interdiff;
mod line;
mod rows;
mod suggestion;
mod text;

#[cfg(test)]
mod tests;

pub use generated::Generated;
pub use github::{Commentable, FileStatus, Hunk, Side};
pub use inline::InlineChange;
pub use interdiff::{Interdiff, InterdiffMode, Sides};
pub use line::{DiffHunk, LineDiff, Move, Op, OpTag};
pub use rows::{DiffRows, Expand, FileDiff, Gap, LineKind, LineRow, Moved, Row};
pub use suggestion::{Suggestion, SuggestionError, SuggestionThread};
pub use text::{Ending, Text};

/// Bytes read from the start of a blob when looking for a NUL (D156).
pub const BINARY_SNIFF_BYTES: usize = 8 * 1024;
/// A file larger than this shows collapsed behind "Load diff" (D156).
pub const COLLAPSE_BYTES: u64 = 1024 * 1024;
/// A file with more lines than this shows collapsed behind "Load diff" (D156).
pub const COLLAPSE_LINES: usize = 20_000;
/// The largest blob the server keeps in `git_blobs`; larger ones are read through (D156).
pub const STORE_BYTES: u64 = 1024 * 1024;
/// A blob larger than this is never read: the file takes file-level comments only (D156).
pub const READ_BYTES: u64 = 10 * 1024 * 1024;
/// Intra-line highlights are skipped for a block whose old and new text are less alike (D156).
pub const INLINE_MIN_SIMILARITY: f32 = 0.5;
/// Intra-line highlights are skipped for a block with a line longer than this, in characters,
/// such as minified code (D156).
pub const INLINE_MAX_LINE_CHARS: usize = 1_000;
/// Intra-line highlights are skipped for a block with more lines than this on either side (D156).
pub const INLINE_MAX_BLOCK_LINES: usize = 200;
/// A moved block needs at least this many lines with a letter or digit (D156).
pub const MOVE_MIN_LINES: usize = 3;
/// A moved block needs at least this many letters and digits, as git's `--color-moved` (D156).
pub const MOVE_MIN_ALNUM: usize = 20;

/// Line diff options.
///
/// There is no algorithm choice: histogram with git's indent heuristic and never a deadline, so
/// client and server produce identical diffs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiffOptions {
    /// How whitespace compares.
    pub whitespace: Whitespace,
    /// Unchanged lines shown around each change before the rest collapse into a [`Gap`].
    pub context: u32,
}

impl Default for DiffOptions {
    /// Exact whitespace and three lines of context, as git's default.
    fn default() -> Self {
        Self {
            whitespace: Whitespace::Exact,
            context: 3,
        }
    }
}

/// How whitespace compares when matching lines.
///
/// Only equality changes: lines keep their real text and numbers, so comments still anchor to
/// the head blob's lines.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Whitespace {
    /// Every byte counts.
    #[default]
    Exact,
    /// Runs of whitespace compare as one space and trailing whitespace is ignored, as git's `-b`.
    IgnoreChange,
    /// All whitespace is ignored, as git's `-w`.
    IgnoreAll,
}

impl Whitespace {
    fn mode(self) -> similar::WhitespaceMode {
        match self {
            Self::Exact => similar::WhitespaceMode::Exact,
            Self::IgnoreChange => similar::WhitespaceMode::IgnoreChanges,
            Self::IgnoreAll => similar::WhitespaceMode::IgnoreAll,
        }
    }
}

/// True when `bytes` looks binary: a NUL byte in its first [`BINARY_SNIFF_BYTES`], as git
/// decides. GitHub's own `isBinary` flag is the other signal (D156).
pub fn is_binary(bytes: &[u8]) -> bool {
    bytes[..bytes.len().min(BINARY_SNIFF_BYTES)].contains(&0)
}

/// How a file first shows in a review, before the reviewer asks for more (D156).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Fold {
    /// Diffed and shown.
    Open,
    /// Binary: no line diff, file-level comments only.
    Binary,
    /// Over [`COLLAPSE_BYTES`] or [`COLLAPSE_LINES`]: collapsed behind "Load diff".
    Large,
    /// Generated or a lockfile ([`Generated`]): collapsed behind "Load diff".
    Generated,
    /// Over [`READ_BYTES`]: never read, file-level comments only.
    TooLarge,
}

impl Fold {
    /// Decides from a file's facts. `bytes` is the larger side's size; `lines` is the larger
    /// side's line count when the text has been read.
    pub fn new(bytes: u64, lines: Option<usize>, binary: bool, generated: bool) -> Self {
        if bytes > READ_BYTES {
            return Self::TooLarge;
        }
        if binary {
            return Self::Binary;
        }
        if bytes > COLLAPSE_BYTES || lines.is_some_and(|n| n > COLLAPSE_LINES) {
            return Self::Large;
        }
        if generated {
            return Self::Generated;
        }
        Self::Open
    }

    /// True when the file's diff is shown without the reviewer asking.
    pub fn is_open(self) -> bool {
        self == Self::Open
    }
}

/// The one place `similar`'s diff configuration is built: histogram, the indent heuristic and no
/// deadline. Every line and token diff goes through it.
#[allow(
    clippy::disallowed_methods,
    reason = "the single histogram construction site"
)]
fn engine(whitespace: Whitespace) -> similar::TextDiffConfig {
    let mut config = similar::TextDiffConfig::new();
    config
        .algorithm(similar::Algorithm::Histogram)
        .indent_heuristic(true)
        .whitespace_mode(whitespace.mode());
    config
}

/// The one place `similar`'s three-way merge is configured: histogram, exact whitespace.
#[allow(
    clippy::disallowed_methods,
    reason = "the single histogram construction site"
)]
fn merge_engine() -> similar::TextMergeConfig {
    let mut config = similar::TextMergeConfig::new();
    config.algorithm(similar::Algorithm::Histogram);
    config
}
