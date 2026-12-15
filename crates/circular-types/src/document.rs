//! Documents (plan 14): Markdown files in a workspace's repos. Those under a pinned folder are
//! mirrored as [`Document`] objects from their repo's default branch, so they list, search and
//! link; any Markdown file in a workspace repo can be opened and edited live (D136).
//!
//! The text is never in the object: it is read from GitHub when a page opens, and saving it
//! makes a commit on the document's review branch (D137).

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::{DocumentId, RepoId, UserId};
use crate::object::spec;

/// The most bytes a document may hold. Larger files show read-only (§3).
pub const MAX_FILE_BYTES: usize = 1024 * 1024;

/// The branch prefix Circular's review branches share (D137).
pub const REVIEW_PREFIX: &str = "circular/docs/";

/// A Markdown file under a pinned folder, mirrored from its repo's default branch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Document {
    pub repo: RepoId,
    /// The path in the repo, such as `docs/design/sync.md`.
    pub path: String,
    /// The first heading, else the file name without its extension (D139).
    pub title: String,
    /// The git blob and commit the mirror last read.
    pub blob: String,
    pub commit: String,
    pub size: u64,
    /// How the file ends its lines, restored on write.
    #[serde(default)]
    pub style: TextStyle,
    /// Why the file can't be edited, if it can't.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only: Option<ReadOnly>,
    /// Who pushed the commit that last changed it, when GitHub knows them as a user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_by: Option<UserId>,
    /// When the mirror last saw it change. Not `updated_at`, which the object envelope has.
    pub changed_at: DateTime<Utc>,
}
spec!(Document, Document, DocumentId, unscoped);

/// Why a document can't be edited.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadOnly {
    /// The file isn't UTF-8 text.
    Binary,
    /// The file is over [`MAX_FILE_BYTES`].
    TooLarge,
}

/// A file's line endings, byte-order mark and final newline. A session edits text with `\n`
/// endings and no mark; saving puts the file's own style back.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextStyle {
    #[serde(default)]
    pub crlf: bool,
    #[serde(default)]
    pub bom: bool,
    #[serde(default = "yes")]
    pub final_newline: bool,
}

fn yes() -> bool {
    true
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            crlf: false,
            bom: false,
            final_newline: true,
        }
    }
}

impl TextStyle {
    /// The style of `raw`, and `raw` normalized: `\n` endings, no mark, no final newline.
    pub fn split(raw: &str) -> (Self, String) {
        let bom = raw.starts_with('\u{feff}');
        let body = raw.strip_prefix('\u{feff}').unwrap_or(raw);
        let crlf = body.contains("\r\n");
        let mut text = body.replace("\r\n", "\n");
        let final_newline = text.ends_with('\n') || text.is_empty();
        if text.ends_with('\n') {
            text.pop();
        }
        (
            Self {
                crlf,
                bom,
                final_newline,
            },
            text,
        )
    }

    /// `text` as the file holds it: the inverse of [`split`](Self::split).
    pub fn join(&self, text: &str) -> String {
        let mut out = String::with_capacity(text.len() + 8);
        if self.bom {
            out.push('\u{feff}');
        }
        out.push_str(text);
        if self.final_newline && !text.is_empty() {
            out.push('\n');
        }
        if self.crlf {
            out = out.replace('\n', "\r\n");
        }
        out
    }
}

impl Document {
    /// Whether `path` names a Markdown file.
    pub fn is_markdown(path: &str) -> bool {
        let lower = path.to_ascii_lowercase();
        lower.ends_with(".md") || lower.ends_with(".markdown")
    }

    /// A document's title: its first ATX heading outside code, else its file name without the
    /// extension (D139).
    pub fn title_of(text: &str, path: &str) -> String {
        if let Some(h) = Heading::all(text).into_iter().find(|h| !h.text.is_empty()) {
            return h.text;
        }
        let name = path.rsplit('/').next().unwrap_or(path);
        let stem = name
            .rsplit_once('.')
            .filter(|(s, _)| !s.is_empty())
            .map_or(name, |(s, _)| s);
        stem.to_owned()
    }

    /// The file name a new document titled `title` gets: its slug, then `.md`.
    pub fn file_name(title: &str) -> String {
        let mut slug = String::new();
        for c in title.trim().chars() {
            if c.is_alphanumeric() {
                slug.extend(c.to_lowercase());
            } else if !slug.ends_with('-') && !slug.is_empty() {
                slug.push('-');
            }
        }
        let slug = slug.trim_end_matches('-');
        match slug.is_empty() {
            true => "untitled.md".to_owned(),
            false => format!("{slug}.md"),
        }
    }

    /// The review branch for a document at `path`: [`REVIEW_PREFIX`] and the path, made safe
    /// for a ref name.
    pub fn review_branch(path: &str) -> String {
        let mut name = String::new();
        for c in path.trim_end_matches(".md").trim_end_matches(".markdown").chars() {
            match c {
                c if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '/' => name.push(c),
                _ => name.push('-'),
            }
        }
        format!("{REVIEW_PREFIX}{}", name.trim_matches('/'))
    }
}

/// A workspace's documents (D136): the repos its Docs section browses, and the folders in each
/// that it pins. Off unless `enabled`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocsConfig {
    pub enabled: bool,
    /// Pinned folders by repo, such as `docs`. A repo with none is browsed but not mirrored.
    #[serde(default)]
    pub repos: BTreeMap<RepoId, Vec<String>>,
}

impl DocsConfig {
    /// Whether the file at `path` in `repo` is under a pinned folder.
    pub fn pinned(&self, repo: &RepoId, path: &str) -> bool {
        self.enabled
            && self.repos.get(repo).is_some_and(|folders| {
                folders.iter().any(|f| {
                    let f = f.trim_matches('/');
                    f.is_empty() || path.strip_prefix(f).is_some_and(|r| r.starts_with('/'))
                })
            })
    }

    /// Whether the Docs section covers `repo`.
    pub fn covers(&self, repo: &RepoId) -> bool {
        self.enabled && self.repos.contains_key(repo)
    }

    /// Whether `pull` belongs in the replica for the Docs section at `now` (plan 18): it
    /// edits documents in a covered repo, and is open or ended within
    /// [`CLOSED_DAYS`](crate::pull::CLOSED_DAYS), so a merged document's page still links it.
    pub fn includes(&self, pull: &crate::pull::PullHead, now: DateTime<Utc>) -> bool {
        let window = chrono::Duration::days(i64::from(crate::pull::CLOSED_DAYS));
        self.covers(&pull.repo) && pull.edits_docs() && pull.ended_at().is_none_or(|t| now - t <= window)
    }
}


/// One ATX heading outside code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Heading {
    pub level: u8,
    pub text: String,
    /// The byte offset of the heading's line.
    pub offset: usize,
}

/// A run of a document that is searched and embedded on its own (plan 14 §7.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SectionText {
    /// The heading path, outermost first.
    pub headings: Vec<String>,
    pub range: std::ops::Range<usize>,
}

/// Something a document's text points at: an issue, by `#N` (in the document's repo),
/// `owner/repo#N` or URL, or another Markdown file by relative link.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reference {
    Issue {
        /// `owner` and `repo`, or `None` for the document's own repo.
        repo: Option<(String, String)>,
        number: u64,
    },
    /// The linked file's path in the repo, resolved against the document's folder.
    File(String),
}

/// Sections aim for this many tokens, and split at paragraphs past it.
const SECTION_TOKENS: usize = 400;
/// A split section repeats a trailing paragraph this short.
const OVERLAP_TOKENS: usize = 50;
/// Sections shorter than this merge into the next.
const MIN_TOKENS: usize = 40;

/// About how many model tokens `text` is: words and a third again for word pieces.
fn tokens(text: &str) -> usize {
    text.split_whitespace().count() * 4 / 3
}

/// Lines with their byte offsets and whether each is inside a code fence (fence lines count
/// as inside).
fn lines(text: &str) -> Vec<(usize, &str, bool)> {
    let mut out = Vec::new();
    let mut fence: Option<&str> = None;
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        let fenced = match fence {
            Some(open) => {
                if trimmed.starts_with(open) {
                    fence = None;
                }
                true
            }
            None if trimmed.starts_with("```") || trimmed.starts_with("~~~") => {
                fence = Some(&trimmed[..3]);
                true
            }
            None => false,
        };
        out.push((at, line.trim_end_matches(['\n', '\r']), fenced));
        at += line.len();
    }
    out
}

impl Heading {
    /// The heading a line is, if it is one.
    fn parse(line: &str, offset: usize) -> Option<Self> {
        let trimmed = line.trim_start();
        if line.len() - trimmed.len() >= 4 {
            return None;
        }
        let hashes = trimmed.bytes().take_while(|b| *b == b'#').count();
        let rest = &trimmed[hashes..];
        if !(1..=6).contains(&hashes) || !(rest.is_empty() || rest.starts_with([' ', '\t'])) {
            return None;
        }
        Some(Self {
            level: hashes as u8,
            text: rest.trim().trim_end_matches('#').trim().to_owned(),
            offset,
        })
    }

    /// Every heading of `text` outside code, in order: the outline (D138).
    pub fn all(text: &str) -> Vec<Self> {
        lines(text)
            .into_iter()
            .filter(|(_, _, fenced)| !fenced)
            .filter_map(|(at, line, _)| Self::parse(line, at))
            .collect()
    }
}

impl SectionText {
    /// Splits `text` into sections at its headings (plan 14 §7.1). Long sections split again
    /// at paragraphs, never inside a code fence, and short ones merge into the next.
    pub fn split(text: &str) -> Vec<Self> {
        let lines = lines(text);
        // At headings first, each with its heading path.
        let mut raw: Vec<Self> = Vec::new();
        let mut path: Vec<(u8, String)> = Vec::new();
        let mut start = 0;
        let mut current: Vec<String> = Vec::new();
        for (at, line, fenced) in &lines {
            let Some(h) = (!fenced).then(|| Heading::parse(line, *at)).flatten() else {
                continue;
            };
            if *at > start {
                raw.push(Self { headings: current.clone(), range: start..*at });
            }
            path.retain(|(level, _)| *level < h.level);
            path.push((h.level, h.text));
            current = path.iter().map(|(_, t)| t.clone()).collect();
            start = *at;
        }
        if text.len() > start {
            raw.push(Self { headings: current, range: start..text.len() });
        }
        raw.retain(|s| !text[s.range.clone()].trim().is_empty());

        // Long sections split at paragraphs.
        let mut split = Vec::new();
        for s in raw {
            if tokens(&text[s.range.clone()]) <= SECTION_TOKENS {
                split.push(s);
                continue;
            }
            let paragraphs = Self::paragraphs(&lines, s.range.clone());
            let mut chunk = s.range.start..s.range.start;
            let mut last: Option<std::ops::Range<usize>> = None;
            for p in paragraphs {
                if chunk.end > chunk.start && tokens(&text[chunk.start..p.end]) > SECTION_TOKENS {
                    split.push(Self { headings: s.headings.clone(), range: chunk.clone() });
                    chunk = match last.take().filter(|l| tokens(&text[l.clone()]) <= OVERLAP_TOKENS) {
                        Some(l) => l.start..l.end,
                        None => p.start..p.start,
                    };
                }
                chunk.end = p.end;
                last = Some(p);
            }
            if chunk.end > chunk.start {
                split.push(Self { headings: s.headings, range: chunk });
            }
        }

        // Short sections merge into the next; a short last one into the one before.
        let mut out: Vec<Self> = Vec::new();
        let mut carry: Option<usize> = None;
        for s in split {
            let start = carry.take().unwrap_or(s.range.start).min(s.range.start);
            let s = Self { range: start..s.range.end, ..s };
            if tokens(&text[s.range.clone()]) < MIN_TOKENS {
                carry = Some(s.range.start);
                continue;
            }
            out.push(s);
        }
        if let Some(start) = carry {
            match out.last_mut() {
                Some(prev) => prev.range.end = text.len(),
                None => {
                    let headings = Heading::all(text).into_iter().take(1).map(|h| h.text).collect();
                    out.push(Self { headings, range: start..text.len() });
                }
            }
        }
        out
    }

    /// The paragraphs of `range`: runs between blank lines, a code fence whole.
    fn paragraphs(lines: &[(usize, &str, bool)], range: std::ops::Range<usize>) -> Vec<std::ops::Range<usize>> {
        let mut out = Vec::new();
        let mut open: Option<std::ops::Range<usize>> = None;
        for (i, (at, line, fenced)) in lines.iter().enumerate() {
            if *at < range.start || *at >= range.end {
                continue;
            }
            let end = lines.get(i + 1).map_or(range.end, |(next, _, _)| *next).min(range.end);
            if line.trim().is_empty() && !fenced {
                if let Some(p) = open.take() {
                    out.push(p);
                }
                continue;
            }
            match &mut open {
                Some(p) => p.end = end,
                None => open = Some(*at..end),
            }
        }
        out.extend(open);
        out
    }
}

impl Reference {
    /// Every issue and file `text`, at `path`, points at, without repeats, outside code fences.
    /// Issue links count when they are on `github_host`, such as `github.com`.
    pub fn all(text: &str, path: &str, github_host: &str) -> Vec<Self> {
        let mut out = std::collections::BTreeSet::new();
        for (_, line, fenced) in lines(text) {
            if fenced {
                continue;
            }
            Self::issues(line, github_host, &mut out);
            Self::links(line, path, &mut out);
        }
        out.into_iter().collect()
    }

    fn issues(line: &str, github_host: &str, out: &mut std::collections::BTreeSet<Self>) {
        let bytes = line.as_bytes();
        for (i, _) in line.match_indices('#') {
            let digits: String = line[i + 1..].chars().take_while(char::is_ascii_digit).collect();
            let Ok(number) = digits.parse::<u64>() else { continue };
            if digits.starts_with('0') || line[i + 1 + digits.len()..].starts_with(|c: char| c.is_alphanumeric()) {
                continue;
            }
            // What precedes: nothing word-like for `#N`, else `owner/repo`.
            let before = &line[..i];
            let word = before
                .rfind(|c: char| !(c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | '/')))
                .map_or(before, |at| &before[at + 1..]);
            if word.is_empty() {
                if i == 0 || !bytes[i - 1].is_ascii_alphanumeric() {
                    out.insert(Self::Issue { repo: None, number });
                }
                continue;
            }
            if let Ok(r) = crate::IssueRef::parse(&format!("{word}#{number}")) {
                out.insert(Self::Issue { repo: Some((r.owner, r.repo)), number });
            }
        }
        let prefix = format!("{github_host}/");
        for (i, _) in line.match_indices(&prefix) {
            let rest = &line[i + prefix.len()..];
            let mut parts = rest.splitn(5, '/');
            let (Some(owner), Some(repo), Some(kind), Some(n)) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
                continue;
            };
            let digits: String = n.chars().take_while(char::is_ascii_digit).collect();
            if !matches!(kind, "issues" | "pull") {
                continue;
            }
            if let Ok(r) = crate::IssueRef::parse(&format!("{owner}/{repo}#{digits}")) {
                out.insert(Self::Issue { repo: Some((r.owner, r.repo)), number: r.number });
            }
        }
    }

    fn links(line: &str, path: &str, out: &mut std::collections::BTreeSet<Self>) {
        for (i, _) in line.match_indices("](") {
            let rest = &line[i + 2..];
            let Some(end) = rest.find(')') else { continue };
            let target = rest[..end].split_whitespace().next().unwrap_or_default();
            let target = target.split('#').next().unwrap_or_default();
            if target.is_empty() || target.contains("://") || target.starts_with("mailto:") || !Document::is_markdown(target) {
                continue;
            }
            if let Some(resolved) = Self::resolve(path, target) {
                out.insert(Self::File(resolved));
            }
        }
    }

    /// `target` resolved against the folder of `from`, or from the repo's root when it starts
    /// with `/`. `None` if it climbs out of the repo.
    pub fn resolve(from: &str, target: &str) -> Option<String> {
        let mut parts: Vec<&str> = match target.strip_prefix('/') {
            Some(_) => Vec::new(),
            None => from.split('/').collect(),
        };
        if target.strip_prefix('/').is_none() {
            parts.pop();
        }
        for p in target.trim_start_matches('/').split('/') {
            match p {
                "" | "." => {}
                ".." => {
                    parts.pop()?;
                }
                p => parts.push(p),
            }
        }
        Some(parts.join("/"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sections_split_at_headings() {
        let words = |n: usize| vec!["word"; n].join(" ");
        let text = format!(
            "# Sync\n\n## Webhooks\n\n{}\n\n```\n# not a heading\n```\n\n### Retries\n\n{}\n",
            words(60),
            words(60)
        );
        let s = SectionText::split(&text);
        let heads: Vec<Vec<String>> = s.iter().map(|s| s.headings.clone()).collect();
        // `# Sync` alone is short, so it merges into Webhooks.
        assert_eq!(heads, vec![vec!["Sync".to_owned(), "Webhooks".into()], vec!["Sync".into(), "Webhooks".into(), "Retries".into()]]);
        assert_eq!(s[0].range.start, 0);
        assert_eq!(s[1].range.end, text.len());
        let outline: Vec<String> = Heading::all(&text).into_iter().map(|h| h.text).collect();
        assert_eq!(outline, ["Sync", "Webhooks", "Retries"]);
    }

    #[test]
    fn long_sections_split_at_paragraphs_with_overlap() {
        let para = |n: usize| vec!["w"; n].join(" ");
        let text = format!("# A\n\n{}\n\n{}\n\n{}\n", para(200), para(20), para(200));
        let s = SectionText::split(&text);
        assert_eq!(s.len(), 2);
        // The short middle paragraph ends the first and starts the second.
        assert!(s[1].range.start < s[0].range.end);
        assert!(s.iter().all(|s| s.headings == ["A"]));
    }

    #[test]
    fn references_find_issues_and_files() {
        let text = "See #12 and acme/web#3, not a#4 or #0x.\n\
            Also https://github.com/acme/api/issues/9 and [spec](../spec/sync.md#retries).\n\
            [ext](https://x.example/a.md) [img](pic.png)\n```\n#99\n```\n";
        let refs = Reference::all(text, "docs/design/a.md", "github.com");
        assert_eq!(
            refs,
            vec![
                Reference::Issue { repo: None, number: 12 },
                Reference::Issue { repo: Some(("acme".into(), "api".into())), number: 9 },
                Reference::Issue { repo: Some(("acme".into(), "web".into())), number: 3 },
                Reference::File("docs/spec/sync.md".into()),
            ]
        );
        let ghe = Reference::all("https://ghe.example/acme/api/pull/5 https://github.com/acme/api/issues/9", "a.md", "ghe.example");
        assert_eq!(ghe, vec![Reference::Issue { repo: Some(("acme".into(), "api".into())), number: 5 }]);
        assert_eq!(Reference::resolve("a.md", "../b.md"), None);
        assert_eq!(Reference::resolve("docs/a.md", "/README.md").as_deref(), Some("README.md"));
    }

    #[test]
    fn styles_round_trip() {
        for raw in [
            "# A\r\nb\r\n",
            "\u{feff}# A\nb",
            "# A\nb\n",
            "",
            "x",
            "a\r\n\r\nb\r\n",
        ] {
            let (style, text) = TextStyle::split(raw);
            assert!(!text.contains('\r') && !text.starts_with('\u{feff}'));
            assert_eq!(style.join(&text), raw, "{raw:?}");
        }
    }

    #[test]
    fn titles_and_names() {
        assert_eq!(Document::title_of("intro\n# Sync design #\n", "a/b.md"), "Sync design");
        assert_eq!(Document::title_of("```\n# not\n```\n## Real", "x.md"), "Real");
        assert_eq!(Document::title_of("no heading", "docs/run-book.md"), "run-book");
        assert_eq!(Document::title_of("    # code", "x.md"), "x");
        assert_eq!(Document::file_name("Sync: the design!"), "sync-the-design.md");
        assert_eq!(Document::file_name("  "), "untitled.md");
        assert_eq!(
            Document::review_branch("docs/My Plan.md"),
            "circular/docs/docs/My-Plan"
        );
    }

    #[test]
    fn pinned_folders() {
        let repo = RepoId::from("R_1".to_owned());
        let config = DocsConfig {
            enabled: true,
            repos: BTreeMap::from([(repo.clone(), vec!["docs".to_owned()])]),
        };
        assert!(config.pinned(&repo, "docs/a.md"));
        assert!(config.pinned(&repo, "docs/x/a.md"));
        assert!(!config.pinned(&repo, "docsy/a.md"));
        assert!(!config.pinned(&repo, "README.md"));
        assert!(config.covers(&repo));
    }
}
