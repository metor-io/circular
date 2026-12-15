//! Completion for the search bars' filters (D186): the keys a page's kind has as a key is
//! typed, and after `key:` the values the replica holds for it.
//!
//! [`suggest`] is pure: the bar hands it the text, the caret and a [`Vocab`] read from the
//! replica, and shows what comes back in an Inspector under the caret.

use std::collections::BTreeSet;
use std::ops::Range;

use circular_client::Replica;
use circular_types::query::Key;

use crate::search::Scope;

/// The most suggestions shown at once.
const MOST: usize = 50;

/// The names the workspace holds that filters take.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Vocab {
    pub statuses: Vec<String>,
    /// Label names, each with its color as GitHub's hex.
    pub labels: Vec<(String, String)>,
    pub users: Vec<String>,
    pub repos: Vec<String>,
    pub milestones: Vec<String>,
    pub cycles: Vec<String>,
    pub types: Vec<String>,
}

impl Vocab {
    /// The replica's names, each once, sorted without case.
    pub fn of(replica: &Replica) -> Self {
        fn sorted(names: impl IntoIterator<Item = String>) -> Vec<String> {
            let set: BTreeSet<(String, String)> = names.into_iter().map(|n| (n.to_lowercase(), n)).collect();
            let mut out: Vec<String> = set.into_iter().map(|(_, n)| n).collect();
            out.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
            out
        }
        let ws = replica.workspace.as_ref().map(|w| &w.spec);
        let mut labels: Vec<(String, String)> = Vec::new();
        for l in replica.labels.values() {
            if !labels.iter().any(|(n, _)| n.eq_ignore_ascii_case(&l.spec.name)) {
                labels.push((l.spec.name.clone(), l.spec.color.clone()));
            }
        }
        labels.sort_by_key(|(n, _)| n.to_lowercase());
        // A repo goes by its name unless another owner has one of the same name.
        let repos = replica.repos.values().map(|r| {
            let shared = replica.repos.values().filter(|o| o.spec.name.eq_ignore_ascii_case(&r.spec.name)).count() > 1;
            if shared { format!("{}/{}", r.spec.owner, r.spec.name) } else { r.spec.name.clone() }
        });
        Self {
            statuses: sorted(ws.into_iter().flat_map(|w| w.statuses.iter().map(|s| s.name.clone()))),
            labels,
            users: sorted(replica.users.values().map(|u| u.spec.login.clone())),
            repos: sorted(repos),
            milestones: sorted(replica.milestones.values().map(|m| m.spec.title.clone())),
            cycles: sorted(ws.into_iter().flat_map(|w| w.iterations.iter().map(|i| i.title.clone()))),
            types: sorted(replica.issues.values().filter_map(|i| i.spec.issue_type.clone())),
        }
    }

    /// The names `key` takes from the workspace.
    fn names(&self, key: Key) -> Vec<String> {
        match key {
            Key::Status => self.statuses.clone(),
            Key::Label => self.labels.iter().map(|(n, _)| n.clone()).collect(),
            Key::Assignee | Key::Author | Key::Reviewer | Key::ReviewedBy | Key::Involves => self.users.clone(),
            Key::Repo => self.repos.clone(),
            Key::Milestone => self.milestones.clone(),
            Key::Cycle => self.cycles.clone(),
            Key::Type => self.types.clone(),
            _ => Vec::new(),
        }
    }

    /// A label's color, for its swatch.
    pub fn label_color(&self, name: &str) -> Option<&str> {
        self.labels.iter().find(|(n, _)| n == name).map(|(_, c)| c.as_str())
    }
}

/// Whether `key` means anything on a page of `scope`'s kind.
pub fn applies(key: Key, scope: Scope) -> bool {
    use Key::*;
    match scope {
        Scope::All => true,
        Scope::Docs => matches!(key, Repo),
        Scope::Issues => matches!(
            key,
            Status | Is | Assignee | Author | Repo | Label | Milestone | Priority | Estimate | Cycle | Start | Target | Has | Parent | Type | Involves
        ),
        Scope::Pulls => matches!(
            key,
            Is | Assignee | Author | Repo | Label | Milestone | State | Draft | Review | Reviewer | ReviewedBy | Involves | Checks | Queue | Stack | Viewed
        ),
    }
}

/// The `is:` words a page of `scope`'s kind takes.
fn is_words(scope: Scope) -> &'static [&'static str] {
    match scope {
        Scope::Issues => &["open", "closed", "blocked", "blocking", "parent", "child", "stale"],
        Scope::Pulls => &["open", "closed", "merged", "draft", "stale"],
        Scope::Docs => &[],
        Scope::All => Key::Is.keywords(),
    }
}

/// What a suggestion is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A filter key, `label:`.
    Key,
    /// A value for the key being typed.
    Value(Key),
}

/// One completion: `insert` replaces the text's `replace` range.
#[derive(Clone, Debug, PartialEq)]
pub struct Suggestion {
    pub label: String,
    pub kind: Kind,
    pub replace: Range<usize>,
    pub insert: String,
}

impl Suggestion {
    /// The text with the suggestion taken, and the caret after it.
    pub fn apply(&self, text: &str) -> (String, usize) {
        let mut out = String::with_capacity(text.len() + self.insert.len());
        out.push_str(&text[..self.replace.start]);
        out.push_str(&self.insert);
        let caret = out.len();
        let rest = &text[self.replace.end..];
        // A finished value is followed by one space, never two.
        match (self.insert.ends_with(' '), rest.strip_prefix(' ')) {
            (true, Some(rest)) => out.push_str(rest),
            _ => out.push_str(rest),
        }
        (out, caret)
    }
}

/// Where the term the caret ends starts, honoring quotes; `None` when the caret is inside a
/// word rather than at its end.
fn term_start(text: &str, caret: usize) -> Option<usize> {
    if text[caret..].chars().next().is_some_and(|c| !c.is_whitespace()) {
        return None;
    }
    let mut start = None;
    let mut quoted = false;
    for (i, c) in text[..caret].char_indices() {
        match c {
            '"' => {
                start.get_or_insert(i);
                quoted = !quoted;
            }
            c if c.is_whitespace() && !quoted => start = None,
            _ => {
                start.get_or_insert(i);
            }
        }
    }
    start
}

/// What to suggest for `text` with the caret at `caret` on a page of `scope`'s kind.
pub fn suggest(text: &str, caret: usize, scope: Scope, vocab: &Vocab) -> Vec<Suggestion> {
    let caret = caret.min(text.len());
    if !text.is_char_boundary(caret) {
        return Vec::new();
    }
    let Some(start) = term_start(text, caret) else {
        return Vec::new();
    };
    let term = &text[start..caret];
    let (start, term) = match term.strip_prefix('-') {
        Some(rest) => (start + 1, rest),
        None => (start, term),
    };
    let Some((key, value)) = term.split_once(':') else {
        return keys(term, start..caret, scope);
    };
    let Some(key) = Key::all().find(|k| k.name().eq_ignore_ascii_case(key)) else {
        return Vec::new();
    };
    if !applies(key, scope) {
        return Vec::new();
    }
    // The alternative being typed: after the last comma outside quotes, past a comparison.
    let value_start = start + key.name().len() + 1;
    let mut alt = value_start;
    let mut quoted = false;
    for (i, c) in value.char_indices() {
        match c {
            '"' => quoted = !quoted,
            ',' if !quoted => alt = value_start + i + 1,
            _ => {}
        }
    }
    let typed = &text[alt..caret];
    let cmp = typed.len() - typed.trim_start_matches(['<', '>', '=']).len();
    let alt = alt + cmp;
    let prefix = text[alt..caret].trim_start_matches('"').to_lowercase();
    let taken: Vec<String> = value
        .split(',')
        .map(|v| v.trim_matches(['"', '<', '>', '=']).to_lowercase())
        .collect();
    let words: &[&str] = if key == Key::Is { is_words(scope) } else { key.keywords() };
    let mut names: Vec<String> = words.iter().map(|w| (*w).to_owned()).collect();
    for n in vocab.names(key) {
        if !names.iter().any(|m| m.eq_ignore_ascii_case(&n)) {
            names.push(n);
        }
    }
    let starts: Vec<&String> = names.iter().filter(|n| n.to_lowercase().starts_with(&prefix)).collect();
    let found: Vec<&String> = if starts.is_empty() {
        names.iter().filter(|n| n.to_lowercase().contains(&prefix)).collect()
    } else {
        starts
    };
    // Typed in full and the only choice: there's nothing left to complete.
    if let [only] = found.as_slice()
        && only.to_lowercase() == prefix
    {
        return Vec::new();
    }
    found
        .into_iter()
        .filter(|n| !taken[..taken.len().saturating_sub(1)].contains(&n.to_lowercase()))
        .take(MOST)
        .map(|n| {
            let quoted = n.contains(char::is_whitespace) || n.contains(',');
            Suggestion {
                label: n.clone(),
                kind: Kind::Value(key),
                replace: alt..caret,
                insert: if quoted { format!("\"{n}\" ") } else { format!("{n} ") },
            }
        })
        .collect()
}

/// Keys of `scope`'s kind that start with `typed`, which must be a word.
fn keys(typed: &str, replace: Range<usize>, scope: Scope) -> Vec<Suggestion> {
    if typed.is_empty() || !typed.chars().all(|c| c.is_ascii_alphabetic() || c == '-') {
        return Vec::new();
    }
    let typed = typed.to_ascii_lowercase();
    Key::all()
        .filter(|k| applies(*k, scope) && k.name().starts_with(&typed))
        .map(|k| Suggestion {
            label: format!("{}:", k.name()),
            kind: Kind::Key,
            replace: replace.clone(),
            insert: format!("{}:", k.name()),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vocab() -> Vocab {
        Vocab {
            statuses: vec!["In Progress".into(), "Todo".into()],
            labels: vec![("bug".into(), "d73a4a".into()), ("good first issue".into(), "7057ff".into())],
            users: vec!["alice".into(), "bob".into()],
            repos: vec!["ci".into()],
            ..Vocab::default()
        }
    }

    fn labels(text: &str, scope: Scope) -> Vec<String> {
        suggest(text, text.len(), scope, &vocab()).into_iter().map(|s| s.label).collect()
    }

    #[test]
    fn keys_follow_the_page() {
        assert_eq!(labels("la", Scope::Issues), ["label:"]);
        assert_eq!(labels("st", Scope::Issues), ["status:", "start:"]);
        assert_eq!(labels("st", Scope::Pulls), ["state:", "stack:"]);
        assert_eq!(labels("re", Scope::Docs), ["repo:"]);
        assert_eq!(labels("sta", Scope::Docs), Vec::<String>::new());
        assert_eq!(labels("", Scope::Issues), Vec::<String>::new(), "nothing typed, nothing offered");
        assert_eq!(labels("sync 4", Scope::Issues), Vec::<String>::new());
    }

    #[test]
    fn values_come_from_the_replica() {
        assert_eq!(labels("label:", Scope::Issues), ["none", "bug", "good first issue"]);
        assert_eq!(labels("label:b", Scope::Issues), ["bug"]);
        assert_eq!(labels("-label:go", Scope::Issues), ["good first issue"]);
        assert_eq!(labels("assignee:", Scope::Issues), ["@me", "none", "alice", "bob"]);
        assert_eq!(labels("status:in", Scope::Issues), ["In Progress"]);
        assert_eq!(labels("is:", Scope::Pulls), ["open", "closed", "merged", "draft", "stale"]);
        assert_eq!(labels("priority:>=h", Scope::Issues), ["high"]);
        assert_eq!(labels("label:bug,", Scope::Issues), ["none", "good first issue"], "a value taken isn't offered again");
        assert_eq!(labels("label:bug", Scope::Issues), Vec::<String>::new(), "typed in full");
        assert_eq!(labels("status:todo", Scope::Pulls), Vec::<String>::new(), "not a pull request's key");
    }

    #[test]
    fn taking_a_suggestion_rewrites_the_term() {
        let take = |text: &str, label: &str| {
            let s = suggest(text, text.len(), Scope::Issues, &vocab()).into_iter().find(|s| s.label == label).unwrap();
            s.apply(text)
        };
        assert_eq!(take("sync la", "label:"), ("sync label:".to_owned(), 11));
        assert_eq!(take("label:go", "good first issue"), ("label:\"good first issue\" ".to_owned(), 25));
        assert_eq!(take("label:bug,g", "good first issue"), ("label:bug,\"good first issue\" ".to_owned(), 29));
        assert_eq!(take("priority:>h", "high"), ("priority:>high ".to_owned(), 15));
        // In the middle of the text, the rest stays after one space.
        let text = "label:b sync";
        let s = suggest(text, 7, Scope::Issues, &vocab()).remove(0);
        assert_eq!(s.apply(text), ("label:bug sync".to_owned(), 10));
        // Inside a word, nothing is offered.
        assert!(suggest(text, 3, Scope::Issues, &vocab()).is_empty());
    }
}
