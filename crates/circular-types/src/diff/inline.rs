//! Intra-line highlights: which words changed inside a replaced block.

use std::ops::Range;

use super::{
    INLINE_MAX_BLOCK_LINES, INLINE_MAX_LINE_CHARS, INLINE_MIN_SIMILARITY, LineDiff, OpTag, Side,
    Text, Whitespace, engine,
};

/// The changed parts of one line inside a replaced block.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct InlineChange {
    /// [`Side::Left`] for an old line, [`Side::Right`] for a new one.
    pub side: Side,
    /// The line's 0-based index in its text.
    pub line: usize,
    /// Byte ranges of the changed text in [`Text::line`], sorted and disjoint.
    pub ranges: Vec<Range<usize>>,
}

/// One token of a replaced block: a byte range of one line.
#[derive(Clone, Copy, Debug)]
struct Token {
    line: usize,
    start: usize,
    end: usize,
}

impl LineDiff {
    /// Word-level highlights inside replaced blocks, with Unicode words as tokens.
    ///
    /// Blocks are skipped under the cutoffs of D156: over [`INLINE_MAX_BLOCK_LINES`] lines, a
    /// line over [`INLINE_MAX_LINE_CHARS`] characters, or a similarity under
    /// [`INLINE_MIN_SIMILARITY`]. A line with nothing to highlight has no entry.
    pub fn inline(&self, old: &Text, new: &Text) -> Vec<InlineChange> {
        self.inline_with(old, new, |_, _, line| words(line))
    }

    /// Like [`LineDiff::inline`], with the caller's tokens, such as the syntax highlighter's
    /// (plan 15). `tokens(side, line, text)` returns byte ranges of `text`; any bytes they leave
    /// out become tokens of their own.
    pub fn inline_with(
        &self,
        old: &Text,
        new: &Text,
        mut tokens: impl FnMut(Side, usize, &str) -> Vec<Range<usize>>,
    ) -> Vec<InlineChange> {
        let mut out = Vec::new();
        for op in self.ops.iter().filter(|op| op.tag == OpTag::Replace) {
            if op.old.len() > INLINE_MAX_BLOCK_LINES || op.new.len() > INLINE_MAX_BLOCK_LINES {
                continue;
            }
            let too_long = |text: &Text, lines: Range<usize>| {
                lines.map(|index| text.line(index)).any(|line| {
                    line.len() > INLINE_MAX_LINE_CHARS
                        && line.chars().count() > INLINE_MAX_LINE_CHARS
                })
            };
            if too_long(old, op.old.clone()) || too_long(new, op.new.clone()) {
                continue;
            }
            let old_tokens = tokenize(old, op.old.clone(), Side::Left, &mut tokens);
            let new_tokens = tokenize(new, op.new.clone(), Side::Right, &mut tokens);
            refine(
                old,
                &old_tokens,
                new,
                &new_tokens,
                self.whitespace,
                &mut out,
            );
        }
        out
    }
}

/// The tokens of `lines`, each line ending with a newline token so no token spans two lines.
fn tokenize(
    text: &Text,
    lines: Range<usize>,
    side: Side,
    tokens: &mut impl FnMut(Side, usize, &str) -> Vec<Range<usize>>,
) -> Vec<Token> {
    let mut out = Vec::new();
    for line in lines {
        let content = text.line(line);
        let mut ranges = tokens(side, line, content);
        ranges.retain(|r| r.start < r.end && r.end <= content.len());
        ranges.sort_by_key(|r| r.start);
        let mut at = 0;
        for range in ranges {
            if range.start < at
                || !content.is_char_boundary(range.start)
                || !content.is_char_boundary(range.end)
            {
                continue;
            }
            if at < range.start {
                out.push(Token {
                    line,
                    start: at,
                    end: range.start,
                });
            }
            out.push(Token {
                line,
                start: range.start,
                end: range.end,
            });
            at = range.end;
        }
        if at < content.len() {
            out.push(Token {
                line,
                start: at,
                end: content.len(),
            });
        }
        out.push(Token {
            line,
            start: content.len(),
            end: content.len(),
        });
    }
    out
}

/// The text a token compares as: its bytes, or `\n` for a line's end.
fn token_str<'t>(text: &'t Text, token: &Token) -> &'t str {
    if token.start == token.end {
        "\n"
    } else {
        &text.line(token.line)[token.start..token.end]
    }
}

fn is_blank(s: &str) -> bool {
    s.chars().all(char::is_whitespace)
}

/// Diffs one block's tokens and records the changed ranges per line.
fn refine(
    old: &Text,
    old_tokens: &[Token],
    new: &Text,
    new_tokens: &[Token],
    whitespace: Whitespace,
    out: &mut Vec<InlineChange>,
) {
    let old_strs: Vec<&str> = old_tokens.iter().map(|t| token_str(old, t)).collect();
    let new_strs: Vec<&str> = new_tokens.iter().map(|t| token_str(new, t)).collect();
    let diff = engine(Whitespace::Exact).diff_slices(&old_strs, &new_strs);
    let ops = diff.ops();

    // Similarity counts letters, digits and punctuation, not whitespace, so re-indented code
    // doesn't look alike for its indentation alone.
    let weight = |s: &str| s.chars().filter(|c| !c.is_whitespace()).count();
    let old_weight: usize = old_strs.iter().map(|s| weight(s)).sum();
    let new_weight: usize = new_strs.iter().map(|s| weight(s)).sum();
    let equal_weight: usize = ops
        .iter()
        .filter(|op| op.tag() == similar::DiffTag::Equal)
        .flat_map(|op| op.old_range())
        .map(|index| weight(old_strs[index]))
        .sum();
    if old_weight + new_weight == 0 {
        return;
    }
    let similarity = 2.0 * equal_weight as f32 / (old_weight + new_weight) as f32;
    if similarity < INLINE_MIN_SIMILARITY {
        return;
    }

    // Changed flags per token, then semantic cleanup: a short equal run between two changes
    // (a space, or one short token) joins them, so a highlight reads as one phrase.
    let mut old_changed = vec![true; old_tokens.len()];
    let mut new_changed = vec![true; new_tokens.len()];
    for op in ops.iter().filter(|op| op.tag() == similar::DiffTag::Equal) {
        old_changed[op.old_range()].fill(false);
        new_changed[op.new_range()].fill(false);
    }
    for (index, op) in ops.iter().enumerate() {
        let between = index > 0 && index + 1 < ops.len();
        if op.tag() != similar::DiffTag::Equal || !between {
            continue;
        }
        let run = &old_strs[op.old_range()];
        let short = run.iter().all(|s| is_blank(s) && *s != "\n")
            || (run.len() == 1 && run[0] != "\n" && run[0].chars().count() <= 1);
        if short {
            old_changed[op.old_range()].fill(true);
            new_changed[op.new_range()].fill(true);
        }
    }

    // Under a whitespace-insensitive mode, whitespace-only changes aren't highlighted either.
    let hide_blank = whitespace != Whitespace::Exact;
    collect(
        Side::Left,
        old_tokens,
        &old_strs,
        &old_changed,
        hide_blank,
        out,
    );
    collect(
        Side::Right,
        new_tokens,
        &new_strs,
        &new_changed,
        hide_blank,
        out,
    );
}

/// Merges the changed tokens of each line into ranges.
fn collect(
    side: Side,
    tokens: &[Token],
    strs: &[&str],
    changed: &[bool],
    hide_blank: bool,
    out: &mut Vec<InlineChange>,
) {
    let mut current: Option<InlineChange> = None;
    for ((token, s), changed) in tokens.iter().zip(strs).zip(changed) {
        if current.as_ref().is_some_and(|c| c.line != token.line) {
            out.extend(current.take().filter(|c| !c.ranges.is_empty()));
        }
        let entry = current.get_or_insert_with(|| InlineChange {
            side,
            line: token.line,
            ranges: Vec::new(),
        });
        if !changed || token.start == token.end || (hide_blank && is_blank(s)) {
            continue;
        }
        match entry.ranges.last_mut() {
            Some(last) if last.end == token.start => last.end = token.end,
            _ => entry.ranges.push(token.start..token.end),
        }
    }
    out.extend(current.filter(|c| !c.ranges.is_empty()));
}

/// Unicode words: runs of letters, digits and `_`, runs of whitespace, and each other character
/// alone.
fn words(line: &str) -> Vec<Range<usize>> {
    #[derive(PartialEq)]
    enum Class {
        Word,
        Space,
        Other,
    }
    let class = |c: char| {
        if c.is_alphanumeric() || c == '_' {
            Class::Word
        } else if c.is_whitespace() {
            Class::Space
        } else {
            Class::Other
        }
    };
    let mut out: Vec<Range<usize>> = Vec::new();
    let mut previous: Option<Class> = None;
    for (at, c) in line.char_indices() {
        let current = class(c);
        let end = at + c.len_utf8();
        match out.last_mut() {
            Some(last) if previous.as_ref() == Some(&current) && current != Class::Other => {
                last.end = end
            }
            _ => out.push(at..end),
        }
        previous = Some(current);
    }
    out
}
