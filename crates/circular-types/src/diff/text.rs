//! A blob's text, split into lines once.

use std::borrow::Cow;

/// How a line ended in the original blob.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Ending {
    /// `\n`.
    Lf,
    /// `\r\n`, normalized to `\n` for diffing.
    CrLf,
    /// None: the last line of a file without a final newline.
    None,
}

/// A blob's text split into lines once, LF-normalized, with each line's original ending kept.
///
/// Line breaks are git's: only `\n` ends a line, so line numbers match GitHub's. A lone `\r`
/// inside a line shows as `␍` (U+240D), because the diff engine would otherwise split there.
/// `\r\n` becomes `\n`, so a change of line endings alone isn't a change; [`Text::ending`]
/// still tells them apart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Text<'a> {
    text: Cow<'a, str>,
    /// The byte offset of each line's start in `text`, plus `text.len()` at the end.
    starts: Vec<usize>,
    endings: Vec<Ending>,
}

impl<'a> Text<'a> {
    /// Splits `source` into lines. Borrows it when it has no `\r`.
    pub fn new(source: &'a str) -> Self {
        let text = if source.contains('\r') {
            Cow::Owned(normalize(source))
        } else {
            Cow::Borrowed(source)
        };
        let mut starts = vec![0];
        let mut endings = Vec::new();
        let mut crlf = source
            .match_indices('\n')
            .map(|(at, _)| at > 0 && source.as_bytes()[at - 1] == b'\r');
        for (at, _) in text.match_indices('\n') {
            starts.push(at + 1);
            endings.push(if crlf.next() == Some(true) {
                Ending::CrLf
            } else {
                Ending::Lf
            });
        }
        if *starts.last().expect("starts has the first line") < text.len() {
            starts.push(text.len());
            endings.push(Ending::None);
        }
        Self {
            text,
            starts,
            endings,
        }
    }

    /// The LF-normalized text.
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// The number of lines. A final newline doesn't start another line.
    pub fn len(&self) -> usize {
        self.endings.len()
    }

    /// True when the text is empty.
    pub fn is_empty(&self) -> bool {
        self.endings.is_empty()
    }

    /// Line `index` (0-based) without its ending.
    ///
    /// # Panics
    ///
    /// Panics if `index` is out of range.
    pub fn line(&self, index: usize) -> &str {
        let line = &self.text[self.starts[index]..self.starts[index + 1]];
        line.strip_suffix('\n').unwrap_or(line)
    }

    /// Line `index` (0-based) with its normalized ending, `\n` or none.
    ///
    /// # Panics
    ///
    /// Panics if `index` is out of range.
    pub fn line_with_ending(&self, index: usize) -> &str {
        &self.text[self.starts[index]..self.starts[index + 1]]
    }

    /// How line `index` (0-based) ended in the original blob.
    ///
    /// # Panics
    ///
    /// Panics if `index` is out of range.
    pub fn ending(&self, index: usize) -> Ending {
        self.endings[index]
    }

    /// The lines, without endings.
    pub fn lines(&self) -> impl ExactSizeIterator<Item = &str> + '_ {
        (0..self.len()).map(|index| self.line(index))
    }

    /// True when the last line ends with a newline, or the text is empty.
    pub fn ends_with_newline(&self) -> bool {
        self.endings
            .last()
            .is_none_or(|ending| *ending != Ending::None)
    }
}

impl<'a> From<&'a str> for Text<'a> {
    fn from(source: &'a str) -> Self {
        Self::new(source)
    }
}

/// `\r\n` to `\n`, and a lone `\r` to `␍`.
fn normalize(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut chars = source.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\r' {
            out.push(c);
        } else if chars.peek() != Some(&'\n') {
            out.push('\u{240D}');
        }
    }
    out
}
