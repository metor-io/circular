//! Instant search (D184, D185): the one search the Issues, Pull requests and Docs bars and the
//! ⌘K palette share.
//!
//! Every keystroke matches the words against the replica at once ([`local`]): titles, keys
//! such as `ci#12`, and document paths. The same words go to the server's search with no
//! delay, which finds body text, document text and meaning. Its hits slot in below the local
//! ones when they arrive ([`merge`]), so what the user is looking at never reshuffles: local
//! hits keep their places and the server's only add rows after them. A request for words the
//! field no longer holds is cancelled, and its answer, if any, dropped.

use std::collections::{HashMap, HashSet};

use circular_client::Replica;
use circular_types::api::HitTarget;
use circular_types::query::Query;
use chrono::{DateTime, Utc};
use circular_types::issue::IssueState;
use circular_types::pull::PullState;
use circular_types::{DocumentId, IssueId, PullId};
use gpui::{Context, Entity, Subscription, Task};

use crate::workspace::WorkspaceState;

/// Which kinds a search finds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Scope {
    /// The Issues page: `is:issue`.
    Issues,
    /// The Pull requests page: `is:pr`.
    Pulls,
    /// The Docs home: `is:doc`.
    Docs,
    /// The palette: all three together.
    All,
}

impl Scope {
    /// The filter that keeps the server's search to this scope.
    pub fn filter(self) -> &'static str {
        match self {
            Self::Issues => "is:issue",
            Self::Pulls => "is:pr",
            Self::Docs => "is:doc",
            Self::All => "",
        }
    }

    fn has(self, other: Scope) -> bool {
        self == Self::All || self == other
    }
}

/// One thing a search found.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Hit {
    Issue(IssueId),
    Pull(PullId),
    Doc(DocumentId),
}

impl Hit {
    fn of(target: &HitTarget) -> Self {
        match target {
            HitTarget::Issue { issue } => Self::Issue(issue.clone()),
            HitTarget::Pull { pull } => Self::Pull(pull.clone()),
            HitTarget::Document { document, .. } => Self::Doc(document.clone()),
        }
    }

    fn scope(&self) -> Scope {
        match self {
            Self::Issue(_) => Scope::Issues,
            Self::Pull(_) => Scope::Pulls,
            Self::Doc(_) => Scope::Docs,
        }
    }
}

/// The words of `text` a search matches: every term that isn't a filter, lowercased and
/// unquoted. Text that doesn't parse searches as typed, so a half-typed filter still finds.
pub fn words(text: &str) -> Vec<String> {
    let text = Query::parse(text).map_or_else(|_| text.to_owned(), |q| q.text);
    text.split_whitespace()
        .map(|w| w.trim_matches('"').to_lowercase())
        .filter(|w| !w.is_empty())
        .collect()
}

/// How well `words` match a candidate, or `None` when one doesn't: every word must start a
/// word of the title or path, or be the key (`ci#12`, `#12`) exactly. Higher is better. A
/// word inside another ("hook" in "webhooks") doesn't count: local hits always sit above the
/// server's, so a weak one would outrank its body and meaning matches (D192).
pub fn score(words: &[String], title: &str, key: &str, path: &str) -> Option<u32> {
    if words.is_empty() {
        return None;
    }
    let title = title.to_lowercase();
    let key = key.to_lowercase();
    let path = path.to_lowercase();
    let starts: Vec<&str> = title
        .split(|c: char| !c.is_alphanumeric())
        .chain(path.split(|c: char| !c.is_alphanumeric()))
        .filter(|t| !t.is_empty())
        .collect();
    let mut total = 0;
    for (ix, w) in words.iter().enumerate() {
        let points = if !key.is_empty() && (*w == key || (w.starts_with('#') && key.ends_with(w.as_str()))) {
            100
        } else if ix == 0 && title.starts_with(w.as_str()) {
            12
        } else if starts.iter().any(|t| t.starts_with(w.as_str())) {
            8
        } else {
            return None;
        };
        total += points;
    }
    Some(total)
}

/// The replica's matches for `words` in `scope`, best first; ties go to open over closed,
/// then the most recently updated, then the alphabetically first title.
pub fn local(replica: &Replica, scope: Scope, words: &[String]) -> Vec<Hit> {
    if words.is_empty() {
        return Vec::new();
    }
    let repo_name = |id| replica.repos.get(id).map_or("", |r| r.spec.name.as_str());
    let mut found: Vec<(u32, bool, DateTime<Utc>, String, Hit)> = Vec::new();
    let mut push = |s: Option<u32>, open: bool, updated: DateTime<Utc>, title: &str, hit: Hit| {
        if let Some(s) = s {
            found.push((s, open, updated, title.to_lowercase(), hit));
        }
    };
    if scope.has(Scope::Issues) {
        for item in replica.items.values().filter(|i| !i.spec.archived) {
            let Some(issue) = replica.issues.get(&item.spec.issue) else { continue };
            let key = format!("{}#{}", repo_name(&issue.spec.repo), issue.spec.number);
            let open = issue.spec.state == IssueState::Open;
            let s = score(words, &issue.spec.title, &key, "");
            push(s, open, issue.spec.github_updated_at, &issue.spec.title, Hit::Issue(issue.id.clone()));
        }
    }
    if scope.has(Scope::Pulls) {
        for pull in replica.pulls.values() {
            let key = format!("{}#{}", repo_name(&pull.spec.repo), pull.spec.number);
            let open = pull.spec.state == PullState::Open;
            let s = score(words, &pull.spec.title, &key, "");
            push(s, open, pull.spec.github_updated_at, &pull.spec.title, Hit::Pull(pull.id.clone()));
        }
    }
    if scope.has(Scope::Docs) {
        for doc in replica.documents.values() {
            let s = score(words, &doc.spec.title, "", &doc.spec.path);
            push(s, true, doc.updated_at, &doc.spec.title, Hit::Doc(doc.id.clone()));
        }
    }
    found.sort_by(|a, b| (b.0, b.1, b.2).cmp(&(a.0, a.1, a.2)).then_with(|| a.3.cmp(&b.3)));
    found.into_iter().map(|(.., hit)| hit).collect()
}

/// The local hits in their order, then the server's that aren't among them, in its order.
pub fn merge(local: &[Hit], server: &[Hit]) -> Vec<Hit> {
    let seen: HashSet<&Hit> = local.iter().collect();
    local.iter().chain(server.iter().filter(|h| !seen.contains(h))).cloned().collect()
}

/// A search over one workspace, shared by a bar or the palette: the words, the replica's
/// hits for them, and the server's latest answer.
pub struct Search {
    workspace: Entity<WorkspaceState>,
    scope: Scope,
    words: Vec<String>,
    local: Vec<Hit>,
    /// The server's hits for the words it last answered, kept until the next answer so the
    /// rows below the local ones don't blink on every key.
    server: Vec<Hit>,
    /// Whether the server has answered for the words shown.
    answered: bool,
    /// One-line snippets of what the server matched, by hit.
    pub snippets: HashMap<Hit, String>,
    /// Where in each document the server's best section starts.
    pub sections: HashMap<DocumentId, usize>,
    /// Whether the server's search could use meaning, not just words.
    pub semantic: bool,
    /// Why the server's last search failed, shown quietly under the bar rather than as a
    /// toast: typing produces many requests, and one failing is no reason to interrupt.
    pub failed: Option<String>,
    /// Counts changes, for the palette's rows to follow.
    pub revision: u64,
    request: Option<Task<()>>,
    _subscription: Subscription,
}

impl Search {
    pub fn new(workspace: Entity<WorkspaceState>, scope: Scope, cx: &mut Context<Self>) -> Self {
        // The replica changing changes what matches locally.
        let subscription = cx.observe(&workspace, |search, _, cx| {
            if search.words.is_empty() {
                return;
            }
            search.local = local(&search.workspace.read(cx).replica, search.scope, &search.words);
            search.revision += 1;
            cx.notify();
        });
        Self {
            workspace,
            scope,
            words: Vec::new(),
            local: Vec::new(),
            server: Vec::new(),
            answered: false,
            snippets: HashMap::new(),
            sections: HashMap::new(),
            semantic: true,
            failed: None,
            revision: 0,
            request: None,
            _subscription: subscription,
        }
    }

    /// Whether there are words to search.
    pub fn active(&self) -> bool {
        !self.words.is_empty()
    }

    /// Whether the server has answered for the words searched.
    pub fn answered(&self) -> bool {
        self.answered
    }

    /// Every hit: the local ones at once, then the server's.
    pub fn hits(&self) -> Vec<Hit> {
        if self.words.is_empty() {
            return Vec::new();
        }
        merge(&self.local, &self.server)
    }

    /// Searches the words of `text`: the replica at once, and the server right away.
    pub fn set_text(&mut self, text: &str, cx: &mut Context<Self>) {
        let words = words(text);
        if words == self.words {
            return;
        }
        self.words = words;
        self.local = local(&self.workspace.read(cx).replica, self.scope, &self.words);
        self.answered = false;
        self.revision += 1;
        if self.words.is_empty() {
            // Dropping the task cancels the request in flight.
            self.request = None;
            self.failed = None;
            self.server.clear();
            self.snippets.clear();
            self.sections.clear();
        } else {
            self.ask(cx);
        }
        cx.notify();
    }

    fn ask(&mut self, cx: &mut Context<Self>) {
        let (client, ws) = {
            let w = self.workspace.read(cx);
            (w.client.clone(), w.id.clone())
        };
        let asked = self.words.clone();
        // Words holding `:` are half-typed filters, which the server would refuse; the replica
        // still matches them.
        let plain: Vec<&str> = asked.iter().map(String::as_str).filter(|w| !w.contains(':')).collect();
        if plain.is_empty() {
            self.request = None;
            return;
        }
        let q = format!("{} {}", self.scope.filter(), plain.join(" "));
        let scope = self.scope;
        self.request = Some(cx.spawn(async move |this, cx| {
            let found = client.search(&ws, q.trim(), Some(200), None).await;
            let _ = this.update(cx, |search, cx| {
                // An answer for words the field no longer holds is dropped.
                if search.words != asked {
                    return;
                }
                match found {
                    Ok(found) => {
                        search.semantic = found.semantic;
                        search.failed = None;
                        let hits: Vec<(Hit, &circular_types::api::SearchHit)> = found
                            .hits
                            .iter()
                            .map(|h| (Hit::of(&h.target), h))
                            .filter(|(hit, _)| scope.has(hit.scope()))
                            .collect();
                        search.snippets = hits
                            .iter()
                            .filter_map(|(hit, h)| {
                                // One line: a snippet's breaks would spill out of the row.
                                let text = h.snippet.as_ref()?.text.split_whitespace().collect::<Vec<_>>().join(" ");
                                Some((hit.clone(), text))
                            })
                            .collect();
                        search.sections = found
                            .hits
                            .iter()
                            .filter_map(|h| match &h.target {
                                HitTarget::Document { document, section } => Some((document.clone(), section.offset as usize)),
                                _ => None,
                            })
                            .collect();
                        search.server = hits.into_iter().map(|(hit, _)| hit).collect();
                        search.answered = true;
                        search.revision += 1;
                        cx.notify();
                    }
                    Err(e) => {
                        search.failed = Some(format!("Search failed: {e}"));
                        cx.notify();
                    }
                }
            });
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: &str) -> Vec<String> {
        words(s)
    }

    #[test]
    fn words_drop_filters_and_quotes() {
        assert_eq!(w("label:bug Sync \"web hooks\""), ["sync", "web", "hooks"]);
        assert_eq!(w("status:todo"), Vec::<String>::new());
        // A half-typed filter that doesn't parse still searches its words.
        assert_eq!(w("nope:x sync"), ["nope:x", "sync"]);
    }

    #[test]
    fn scores_prefer_title_starts_then_word_starts() {
        let s = |q: &str, title: &str| score(&w(q), title, "ci#12", "");
        assert!(s("sync", "Sync the webhooks") > s("sync", "Fix the sync loop"));
        assert!(s("web", "Sync the webhooks").is_some());
        assert_eq!(s("hook", "Sync the webhooks"), None, "a word inside another doesn't match");
        assert_eq!(s("sync zzz", "Sync the webhooks"), None, "every word must match");
        assert_eq!(s("#12", "Anything"), Some(100));
        assert_eq!(s("ci#12", "Anything"), Some(100));
        assert_eq!(s("#1", "Anything"), None, "a key matches whole");
        assert_eq!(s("", "Anything"), None);
        // Documents match their paths too.
        assert!(score(&w("design"), "Sync", "", "docs/design/sync.md").is_some());
    }

    #[test]
    fn merging_keeps_local_hits_in_place() {
        let issue = |n: &str| Hit::Issue(IssueId::from(n.to_owned()));
        let local = [issue("a"), issue("b")];
        let server = [issue("c"), issue("b"), issue("d")];
        assert_eq!(merge(&local, &server), [issue("a"), issue("b"), issue("c"), issue("d")]);
        assert_eq!(merge(&[], &server), server);
    }
}
