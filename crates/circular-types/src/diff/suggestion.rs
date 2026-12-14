//! Suggested changes in review comments (plan 16 §5.4, D160).

use crate::coded_diagnostic;
use crate::codes::Code;

use super::Side;

/// A suggested change: the text of a ```` ```suggestion ```` fence in a review comment, which
/// replaces the lines the comment is on.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Suggestion {
    /// The replacement lines, each ending with `\n`. Empty deletes the lines; one blank line is
    /// `"\n"`.
    pub text: String,
}

/// A review thread to apply, as [`Suggestion::apply`] needs it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SuggestionThread<'a> {
    /// The first line the thread covers, 1-based; equal to `line` for a one-line thread.
    pub start: u32,
    /// The last line the thread covers, 1-based.
    pub line: u32,
    /// The side the thread is on; suggestions apply only to [`Side::Right`].
    pub side: Side,
    /// True when the head moved under the thread, so its lines may no longer be the ones it
    /// was written on.
    pub outdated: bool,
    /// The comment holding the suggestion.
    pub body: &'a str,
}

/// Why suggestions couldn't be applied. `thread` is an index into the threads passed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SuggestionError {
    /// The comment holds no suggestion.
    #[error("thread {thread} has no suggestion")]
    Missing { thread: usize },
    /// The comment holds more than one suggestion, so which to apply is unclear.
    #[error("thread {thread} has more than one suggestion")]
    Multiple { thread: usize },
    /// The thread is on the old side, which a commit can't change.
    #[error("thread {thread} is on the old side of the diff")]
    LeftSide { thread: usize },
    /// The thread's lines changed since it was written.
    #[error("thread {thread} is outdated")]
    Outdated { thread: usize },
    /// The thread's lines aren't in the file.
    #[error("thread {thread} covers lines {start} to {end}, outside the file's {lines} lines")]
    OutOfRange {
        thread: usize,
        start: u32,
        end: u32,
        lines: usize,
    },
    /// Two threads change the same lines.
    #[error("threads {first} and {second} change overlapping lines")]
    Overlap { first: usize, second: usize },
}

coded_diagnostic!(SuggestionError, |e| match e {
    SuggestionError::Missing { .. } => Code::SuggestionMissing,
    SuggestionError::Multiple { .. } => Code::SuggestionAmbiguous,
    SuggestionError::LeftSide { .. } => Code::SuggestionLeftSide,
    SuggestionError::Outdated { .. } => Code::ThreadOutdated,
    SuggestionError::OutOfRange { .. } => Code::SuggestionOutOfRange,
    SuggestionError::Overlap { .. } => Code::SuggestionInvalid,
});

impl Suggestion {
    /// The suggestions in a comment body: every ```` ```suggestion ```` fence, in order. An
    /// unclosed fence runs to the end of the body, as in GitHub's Markdown.
    pub fn parse(body: &str) -> Vec<Suggestion> {
        let mut out = Vec::new();
        let mut open: Option<(char, usize, Vec<&str>)> = None;
        for line in body.lines() {
            let line = line.strip_suffix('\r').unwrap_or(line);
            if let Some((fence, len, lines)) = &mut open {
                if is_close(line, *fence, *len) {
                    out.push(Suggestion {
                        text: lines.iter().map(|line| format!("{line}\n")).collect(),
                    });
                    open = None;
                } else {
                    lines.push(line);
                }
                continue;
            }
            if let Some((fence, len, info)) = opening(line)
                && info.split_whitespace().next() == Some("suggestion")
            {
                open = Some((fence, len, Vec::new()));
            }
        }
        if let Some((_, _, lines)) = open {
            out.push(Suggestion {
                text: lines.iter().map(|line| format!("{line}\n")).collect(),
            });
        }
        out
    }

    /// Applies each thread's suggestion to `head`, replacing its `start..=line` on the new side,
    /// and returns the new text. Refuses outdated threads and overlapping ones rather than
    /// guess. Replacement lines take the line ending of the last line they replace.
    pub fn apply(head: &str, threads: &[SuggestionThread]) -> Result<String, SuggestionError> {
        let lines: Vec<&str> = head.split_inclusive('\n').collect();
        let mut edits = Vec::with_capacity(threads.len());
        for (thread, t) in threads.iter().enumerate() {
            if t.side != Side::Right {
                return Err(SuggestionError::LeftSide { thread });
            }
            if t.outdated {
                return Err(SuggestionError::Outdated { thread });
            }
            let mut suggestions = Suggestion::parse(t.body);
            let suggestion = match suggestions.len() {
                0 => return Err(SuggestionError::Missing { thread }),
                1 => suggestions.remove(0),
                _ => return Err(SuggestionError::Multiple { thread }),
            };
            if t.start == 0 || t.start > t.line || t.line as usize > lines.len() {
                return Err(SuggestionError::OutOfRange {
                    thread,
                    start: t.start,
                    end: t.line,
                    lines: lines.len(),
                });
            }
            edits.push((thread, t.start as usize - 1..t.line as usize, suggestion));
        }
        edits.sort_by_key(|(_, range, _)| range.start);
        for pair in edits.windows(2) {
            if pair[1].1.start < pair[0].1.end {
                let (a, b) = (pair[0].0, pair[1].0);
                return Err(SuggestionError::Overlap {
                    first: a.min(b),
                    second: a.max(b),
                });
            }
        }

        let mut out = String::with_capacity(head.len());
        let mut at = 0;
        for (_, range, suggestion) in edits {
            lines[at..range.start]
                .iter()
                .for_each(|line| out.push_str(line));
            let last = lines[range.end - 1];
            let ending = if last.ends_with("\r\n") {
                "\r\n"
            } else if last.ends_with('\n') {
                "\n"
            } else {
                ""
            };
            let between = if ending.is_empty() { "\n" } else { ending };
            let mut replacement = suggestion.text.lines().peekable();
            while let Some(line) = replacement.next() {
                out.push_str(line);
                out.push_str(if replacement.peek().is_some() {
                    between
                } else {
                    ending
                });
            }
            at = range.end;
        }
        lines[at..].iter().for_each(|line| out.push_str(line));
        Ok(out)
    }
}

/// A fence opening: its character, its length and its info string. Up to three spaces of
/// indentation, as CommonMark allows.
fn opening(line: &str) -> Option<(char, usize, &str)> {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    let fence = trimmed.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let len = trimmed.chars().take_while(|c| *c == fence).count();
    let info = &trimmed[len..];
    (len >= 3 && !(fence == '`' && info.contains('`'))).then_some((fence, len, info.trim()))
}

/// True when `line` closes a fence of `fence` at least `len` long.
fn is_close(line: &str, fence: char, len: usize) -> bool {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return false;
    }
    let run = trimmed.chars().take_while(|c| *c == fence).count();
    run >= len && trimmed[run..].trim().is_empty()
}
