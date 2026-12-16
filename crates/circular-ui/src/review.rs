//! The pull-request pages' pure core (plan 17 §1): the Pull requests view's rows, its For me
//! sections and quick filters, and what a pull request's page reads from its head: paths and
//! links, the stack, reviewers, the merge status and the activity.
//!
//! Plain data in, plain rows out, so the views draw what these return and tests need no
//! window, as [`layout`](crate::layout) is to the issue list.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashSet};

use chrono::{DateTime, NaiveDate, Utc};
use circular_client::Replica;
use circular_types::pull::attention::{ReviewWhy, Turn};
use circular_types::pull::{
    Mergeable, MergeState, PullHead, PullState, ReviewDecision, ReviewState, Reviewer, ReviewerKind, RevisionKind,
};
use circular_types::query::{Query, Resolved};
use circular_types::{CommentId, IssueId, Object, PullId, PullReviewId, Slug, UserId};
use circular_types::live::CheckState;
use metor_gpui::StateTone;
use serde::{Deserialize, Serialize};

use crate::route::{IssuePath, PullView, PullsTab, Route};

pub mod changes;
pub mod merge;
pub mod suggest;
pub mod thread;

/// What the Open tab's rows group by (plan 17 §3.2).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum PullGrouping {
    #[default]
    Repo,
    Author,
    Review,
    Checks,
    Stack,
    None,
}

impl PullGrouping {
    pub const ALL: [Self; 6] = [Self::Repo, Self::Author, Self::Review, Self::Checks, Self::Stack, Self::None];

    pub fn label(self) -> &'static str {
        match self {
            Self::Repo => "Repository",
            Self::Author => "Author",
            Self::Review => "Review state",
            Self::Checks => "Checks",
            Self::Stack => "Stack",
            Self::None => "No grouping",
        }
    }
}

/// The order within a group of the Open tab.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum PullOrder {
    #[default]
    Updated,
    Created,
    /// Most changed lines first.
    Size,
    /// The longest-waiting review request first.
    OldestRequest,
}

impl PullOrder {
    pub const ALL: [Self; 4] = [Self::Updated, Self::Created, Self::Size, Self::OldestRequest];

    pub fn label(self) -> &'static str {
        match self {
            Self::Updated => "Last updated",
            Self::Created => "Created",
            Self::Size => "Size",
            Self::OldestRequest => "Oldest request",
        }
    }
}

/// A column of a pull request's row (plan 17 §3.1), each one the display can hide. The title
/// always shows.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "snake_case")]
pub enum PullProp {
    State,
    Key,
    Stack,
    Author,
    Size,
    Checks,
    Reviews,
    Threads,
    /// How many files the caller marked viewed, amber when some changed since.
    Viewed,
    Merge,
    Updated,
}

impl PullProp {
    pub const ALL: [Self; 11] = [
        Self::State,
        Self::Key,
        Self::Stack,
        Self::Author,
        Self::Size,
        Self::Checks,
        Self::Reviews,
        Self::Threads,
        Self::Viewed,
        Self::Merge,
        Self::Updated,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::State => "State",
            Self::Key => "ID",
            Self::Stack => "Stack",
            Self::Author => "Author",
            Self::Size => "Size",
            Self::Checks => "Checks",
            Self::Reviews => "Reviews",
            Self::Threads => "Unresolved threads",
            Self::Viewed => "Viewed",
            Self::Merge => "Merge",
            Self::Updated => "Updated",
        }
    }
}

/// How the Pull requests view shows its rows, kept in `localStorage` with the other display
/// options.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct PullDisplay {
    pub grouping: PullGrouping,
    pub order: PullOrder,
    pub hidden: BTreeSet<PullProp>,
}

impl PullDisplay {
    pub fn shows(&self, p: PullProp) -> bool {
        !self.hidden.contains(&p)
    }

    /// Applies a pick from the display menu: `group:…`, `order:…` or `prop:…`.
    pub fn change(&mut self, id: &str) {
        if let Some(g) = id.strip_prefix("group:") {
            if let Some(g) = PullGrouping::ALL.iter().find(|x| format!("{x:?}") == g) {
                self.grouping = *g;
            }
        } else if let Some(o) = id.strip_prefix("order:") {
            if let Some(o) = PullOrder::ALL.iter().find(|x| format!("{x:?}") == o) {
                self.order = *o;
            }
        } else if let Some(p) = id.strip_prefix("prop:")
            && let Some(p) = PullProp::ALL.iter().find(|x| format!("{x:?}") == p)
            && !self.hidden.remove(p)
        {
            self.hidden.insert(*p);
        }
    }
}

/// A quick filter beside the tabs (plan 17 §3.2): a toggle that adds its query to the bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chip {
    Requested,
    Mine,
    Reviewed,
    Drafts,
}

impl Chip {
    pub const ALL: [Self; 4] = [Self::Requested, Self::Mine, Self::Reviewed, Self::Drafts];

    pub fn label(self) -> &'static str {
        match self {
            Self::Requested => "Requested",
            Self::Mine => "Mine",
            Self::Reviewed => "Reviewed",
            Self::Drafts => "Drafts",
        }
    }

    /// The query it adds. "Requested" is `reviewer:` alone: a pull request's requests already
    /// drop a reviewer once they review, and `review:requested` reads GitHub's review
    /// decision, which repos without required reviews never set.
    pub fn query(self) -> &'static str {
        match self {
            Self::Requested => "reviewer:@me",
            Self::Mine => "author:@me",
            Self::Reviewed => "reviewed-by:@me",
            Self::Drafts => "draft:true",
        }
    }

    /// Whether `q` holds the chip's query as a term.
    pub fn active(self, q: &str) -> bool {
        q.split_whitespace().any(|t| t == self.query())
    }

    /// `q` with the chip's query added, or taken out when it was there.
    pub fn toggle(self, q: &str) -> String {
        if self.active(q) {
            q.split_whitespace().filter(|t| *t != self.query()).collect::<Vec<_>>().join(" ")
        } else if q.trim().is_empty() {
            self.query().to_owned()
        } else {
            format!("{} {}", q.trim_end(), self.query())
        }
    }
}

/// How a For me section orders its pull requests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SectionOrder {
    /// The longest since it became the user's turn first.
    Waited,
    OldestFirst,
    Updated,
    MergedNewest,
}

/// A section of For me (D190): a case of [`Turn`], or the pull requests merged lately.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Section {
    pub key: &'static str,
    pub title: &'static str,
    /// What it holds, in a few words, shown at the right of its header.
    pub hint: &'static str,
    order: SectionOrder,
    /// Folded until unfolded, as Recently merged is.
    folded_by_default: bool,
}

/// For me's sections, in order. Each pull request has one turn, so it shows in one section.
pub const SECTIONS: [Section; 6] = [
    Section {
        key: "review",
        title: "Needs your review",
        hint: "requested, or new since your review",
        order: SectionOrder::Waited,
        folded_by_default: false,
    },
    Section {
        key: "returned",
        title: "Returned to you",
        hint: "reviewers answered since your last push or reply",
        order: SectionOrder::Waited,
        folded_by_default: false,
    },
    Section {
        key: "ready",
        title: "Ready to merge",
        hint: "approved, checks not failing",
        order: SectionOrder::Updated,
        folded_by_default: false,
    },
    Section {
        key: "waiting",
        title: "Waiting on others",
        hint: "on reviewers, or on the author",
        order: SectionOrder::OldestFirst,
        folded_by_default: false,
    },
    Section {
        key: "drafts",
        title: "Drafts",
        hint: "yours",
        order: SectionOrder::Updated,
        folded_by_default: false,
    },
    Section {
        key: "merged",
        title: "Recently merged",
        hint: "involving you",
        order: SectionOrder::MergedNewest,
        folded_by_default: true,
    },
];

/// Recently merged's query.
const MERGED: &str = "is:pr state:merged involves:@me";

/// The index in [`SECTIONS`] of the section holding a pull request with `turn`.
fn section_of(turn: &Turn) -> Option<usize> {
    Some(match turn {
        Turn::Review { .. } => 0,
        Turn::Returned { .. } => 1,
        Turn::Ready => 2,
        Turn::Waiting => 3,
        Turn::Draft => 4,
        Turn::Uninvolved => return None,
    })
}

/// Whose turn `pull` is for `me`. Only people's comments hand a pull request back.
pub fn turn(replica: &Replica, pull: &PullHead, me: &UserId) -> Turn {
    Turn::of(pull, me, |u| replica.reviewer_kind(u).is_human())
}

/// Why a pull request needs `me`'s review or came back to them, in a few words for its row:
/// "new commits since your review", "changes requested by bo, cy commented".
pub fn why(replica: &Replica, pull: &PullHead, turn: &Turn) -> Option<String> {
    let login = |u: &UserId| replica.users.get(u).map_or_else(|| "someone".to_owned(), |u| u.spec.login.clone());
    match turn {
        Turn::Review { why: ReviewWhy::Requested, .. } => Some("review requested".to_owned()),
        Turn::Review { why: ReviewWhy::Again { commits, replied }, .. } => {
            let author = pull.author.as_ref().map_or_else(|| "the author".to_owned(), login);
            Some(match (commits, replied) {
                (true, true) => format!("new commits, {author} replied"),
                (true, false) => "new commits since your review".to_owned(),
                _ => format!("{author} replied"),
            })
        }
        Turn::Returned { by, .. } => {
            let names = |changes: bool| by.iter().filter(|a| a.changes == changes).map(|a| login(&a.user)).collect::<Vec<_>>();
            let (changes, commented) = (names(true), names(false));
            let mut parts = Vec::new();
            if !changes.is_empty() {
                parts.push(format!("changes requested by {}", and_list(&changes)));
            }
            if !commented.is_empty() {
                parts.push(format!("{} commented", and_list(&commented)));
            }
            Some(parts.join(", "))
        }
        _ => None,
    }
}

/// `a`, `a and b`, or `a, b and c`.
fn and_list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// One row of the Pull requests view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PullRow {
    Header {
        /// What folding it remembers.
        key: String,
        label: String,
        count: usize,
        folded: bool,
        /// A For me section's hint, shown at the header's right.
        hint: Option<&'static str>,
    },
    Item {
        pull: PullId,
        /// Why it is in For me's first two sections, in muted text after its title.
        why: Option<String>,
    },
}

/// What [`rows`] reads.
pub struct Inputs<'a> {
    pub replica: &'a Replica,
    pub me: &'a UserId,
    pub today: NaiveDate,
    pub tab: PullsTab,
    /// The bar's query, resolved; `None` filters nothing.
    pub filter: Option<&'a Resolved>,
    /// The bar's words that aren't filters, matched against keys and titles until the
    /// server's search answers.
    pub text: &'a str,
    /// The search's pull requests for the words, best first (plan 17 §9): local matches,
    /// then the server's. While there are any, the tab shows one Results list in this order.
    pub hits: Option<&'a [PullId]>,
    pub display: &'a PullDisplay,
    /// Folded headers, by key, for the tab shown. A section folded by default is listed when
    /// unfolded instead.
    pub folded: &'a BTreeSet<String>,
}

/// The folded set's key for a tab.
pub fn folded_key(tab: PullsTab) -> String {
    format!("pulls:{}", tab.as_str())
}

/// The rows the tab shows.
pub fn rows(i: &Inputs) -> Vec<PullRow> {
    let Some(ctx) = i.replica.context(Some(i.me), i.today) else {
        return Vec::new();
    };
    let resolve = |q: &str| Query::parse(q).ok()?.resolve(&ctx).ok();
    if let Some(hits) = i.hits {
        return results(i, &ctx, hits);
    }
    let passes = |p: &Object<PullHead>| {
        i.filter.is_none_or(|f| f.matches_pull(&p.spec)) && matches_text(i.replica, &p.spec, i.text)
    };
    match i.tab {
        PullsTab::ForMe => {
            // Each section's pull requests with their turns.
            let mut found: [Vec<(&Object<PullHead>, Turn)>; SECTIONS.len()] = Default::default();
            for p in i.replica.pulls.values().filter(|p| passes(p)) {
                let t = turn(i.replica, &p.spec, i.me);
                if let Some(ix) = section_of(&t) {
                    found[ix].push((p, t));
                }
            }
            if let Some(q) = resolve(MERGED) {
                let merged = i.replica.pulls.values().filter(|p| q.matches_pull(&p.spec) && passes(p));
                found[SECTIONS.len() - 1].extend(merged.map(|p| (p, Turn::Uninvolved)));
            }
            let mut out = Vec::new();
            for (s, mut found) in SECTIONS.into_iter().zip(found) {
                if found.is_empty() {
                    continue;
                }
                match s.order {
                    SectionOrder::Waited => found.sort_by_key(|(p, t)| (t.since(), p.spec.number)),
                    SectionOrder::OldestFirst => found.sort_by_key(|(p, _)| (p.spec.github_created_at, p.spec.number)),
                    SectionOrder::Updated => found.sort_by_key(|(p, _)| Reverse(p.spec.github_updated_at)),
                    SectionOrder::MergedNewest => found.sort_by_key(|(p, _)| Reverse(p.spec.merged_at)),
                }
                let folded = i.folded.contains(s.key) != s.folded_by_default;
                out.push(PullRow::Header {
                    key: s.key.to_owned(),
                    label: s.title.to_owned(),
                    count: found.len(),
                    folded,
                    hint: Some(s.hint),
                });
                if !folded {
                    out.extend(found.into_iter().map(|(p, t)| PullRow::Item {
                        pull: p.id.clone(),
                        why: why(i.replica, &p.spec, &t),
                    }));
                }
            }
            out
        }
        PullsTab::Open | PullsTab::Merged => {
            let merged = i.tab == PullsTab::Merged;
            let Some(base) = resolve(if merged { "is:pr state:merged" } else { "is:pr state:open" }) else {
                return Vec::new();
            };
            let mut found: Vec<&Object<PullHead>> =
                i.replica.pulls.values().filter(|p| base.matches_pull(&p.spec) && passes(p)).collect();
            if merged {
                found.sort_by_key(|p| Reverse(p.spec.merged_at));
            } else {
                order(&mut found, i.display.order, i.me);
            }
            // By rank: each group's label and members.
            type Group<'a> = (String, Vec<&'a Object<PullHead>>);
            let mut groups: BTreeMap<(u8, String), Group> = BTreeMap::new();
            let mut flat = Vec::new();
            for p in found {
                let key = if merged {
                    let day = p.spec.merged_at.map(|t| t.date_naive());
                    // Newest day first: keyed by days before 9999-12-31.
                    let rank = day.map_or(String::new(), |d| format!("{:08}", (NaiveDate::MAX - d).num_days()));
                    let label = day.map_or_else(|| "Unknown".to_owned(), |d| crate::views::common::short_date(d, i.today));
                    Some(((0, rank), label))
                } else {
                    group_of(i.replica, &p.spec, i.display.grouping)
                };
                match key {
                    Some((k, label)) => groups.entry(k).or_insert_with(|| (label, Vec::new())).1.push(p),
                    None => flat.push(p),
                }
            }
            if groups.is_empty() {
                return flat.into_iter().map(|p| PullRow::Item { pull: p.id.clone(), why: None }).collect();
            }
            let mut out = Vec::new();
            for ((rank, key), (label, members)) in groups {
                let key = format!("{rank}:{key}");
                let folded = i.folded.contains(&key);
                out.push(PullRow::Header { key, label, count: members.len(), folded, hint: None });
                if !folded {
                    out.extend(members.into_iter().map(|p| PullRow::Item { pull: p.id.clone(), why: None }));
                }
            }
            out
        }
    }
}

/// The tab's pull requests that the search found, as one Results list in its order, so
/// what is shown first stays first as the server's hits arrive below (D191). A `repo#12`
/// key the search didn't return comes last.
fn results(i: &Inputs, ctx: &circular_types::query::Context, hits: &[PullId]) -> Vec<PullRow> {
    let resolve = |q: &str| Query::parse(q).ok()?.resolve(ctx).ok();
    let base = match i.tab {
        PullsTab::ForMe => None,
        PullsTab::Open => resolve("is:pr state:open"),
        PullsTab::Merged => resolve("is:pr state:merged"),
    };
    let merged = resolve(MERGED);
    // Whether the tab holds `p`, and For me's reason for it.
    let held = |p: &Object<PullHead>| -> Option<Option<String>> {
        if !i.filter.is_none_or(|f| f.matches_pull(&p.spec)) {
            return None;
        }
        match i.tab {
            PullsTab::ForMe => {
                let t = turn(i.replica, &p.spec, i.me);
                if section_of(&t).is_some() {
                    Some(why(i.replica, &p.spec, &t))
                } else {
                    merged.as_ref().is_some_and(|q| q.matches_pull(&p.spec)).then_some(None)
                }
            }
            _ => base.as_ref().is_some_and(|q| q.matches_pull(&p.spec)).then_some(None),
        }
    };
    let seen: HashSet<&PullId> = hits.iter().collect();
    let keyed = i
        .replica
        .pulls
        .values()
        .filter(|p| !seen.contains(&p.id) && matches_key(i.replica, &p.spec, i.text));
    let found: Vec<PullRow> = hits
        .iter()
        .filter_map(|id| i.replica.pulls.get(id))
        .chain(keyed)
        .filter_map(|p| held(p).map(|why| PullRow::Item { pull: p.id.clone(), why }))
        .collect();
    let key = "results".to_owned();
    let folded = i.folded.contains(&key);
    let mut out = vec![PullRow::Header { key, label: "Results".into(), count: found.len(), folded, hint: None }];
    if !folded {
        out.extend(found);
    }
    out
}

/// Sorts `pulls` by `order`, most recently updated breaking ties.
fn order(pulls: &mut [&Object<PullHead>], order: PullOrder, me: &UserId) {
    pulls.sort_by_key(|p| Reverse(p.spec.github_updated_at));
    match order {
        PullOrder::Updated => {}
        PullOrder::Created => pulls.sort_by_key(|p| Reverse(p.spec.github_created_at)),
        PullOrder::Size => pulls.sort_by_key(|p| Reverse(p.spec.additions + p.spec.deletions)),
        PullOrder::OldestRequest => pulls.sort_by_key(|p| oldest_request(&p.spec, me)),
    }
}

/// When `me` was asked to review `pull`; requests without a date sort last.
fn requested_at(pull: &PullHead, me: &UserId) -> (bool, Option<DateTime<Utc>>) {
    let at = pull
        .requests
        .iter()
        .find(|r| matches!(&r.reviewer, Reviewer::User(u) if u == me))
        .and_then(|r| r.requested_at);
    (at.is_none(), at)
}

/// The oldest dated request on `pull`, preferring `me`'s; none sorts last.
fn oldest_request(pull: &PullHead, me: &UserId) -> (bool, Option<DateTime<Utc>>) {
    let mine = requested_at(pull, me);
    if mine.1.is_some() {
        return mine;
    }
    let at = pull.requests.iter().filter_map(|r| r.requested_at).min();
    (at.is_none(), at)
}

/// The group `pull` falls in: a rank and key that sort the groups, and the header's label.
/// `None` under no grouping.
fn group_of(replica: &Replica, pull: &PullHead, g: PullGrouping) -> Option<((u8, String), String)> {
    Some(match g {
        PullGrouping::None => return None,
        PullGrouping::Repo => {
            let name = replica.repos.get(&pull.repo).map_or_else(|| "Unknown repo".to_owned(), |r| r.spec.name.clone());
            ((0, name.to_lowercase()), name)
        }
        PullGrouping::Author => match pull.author.as_ref().and_then(|a| replica.users.get(a)) {
            Some(u) => ((0, u.spec.login.to_lowercase()), u.spec.login.clone()),
            None => ((1, String::new()), "No author".to_owned()),
        },
        PullGrouping::Review => {
            let (rank, label) = match pull.review_decision {
                Some(ReviewDecision::ChangesRequested) => (0, "Changes requested"),
                Some(ReviewDecision::ReviewRequired) => (1, "Review required"),
                Some(ReviewDecision::Approved) => (2, "Approved"),
                None => (3, "No review decision"),
            };
            ((rank, String::new()), label.to_owned())
        }
        PullGrouping::Checks => {
            let (rank, label) = match pull.checks.map(|c| c.state) {
                Some(CheckState::Failing) => (0, "Failing"),
                Some(CheckState::Pending) => (1, "Pending"),
                Some(CheckState::Passing) => (2, "Passing"),
                None => (3, "No checks"),
            };
            ((rank, String::new()), label.to_owned())
        }
        PullGrouping::Stack => match &pull.stack {
            Some(s) => ((0, s.stack.clone()), format!("Stack of {}", s.size)),
            None => ((1, String::new()), "Not stacked".to_owned()),
        },
    })
}

/// Whether every word of `text` is in `pull`'s key (`repo#12`) or title, ignoring case.
pub fn matches_text(replica: &Replica, pull: &PullHead, text: &str) -> bool {
    let text = text.trim();
    if text.is_empty() {
        return true;
    }
    let repo = replica.repos.get(&pull.repo).map_or("", |r| r.spec.name.as_str());
    let hay = format!("{repo}#{} {}", pull.number, pull.title).to_lowercase();
    text.split_whitespace()
        .map(|w| w.trim_matches('"').to_lowercase())
        .all(|w| hay.contains(&w))
}

/// Whether `text` is `pull`'s key, `repo#12` or `#12`, which the search doesn't index.
pub fn matches_key(replica: &Replica, pull: &PullHead, text: &str) -> bool {
    let Some((repo, number)) = text.trim().split_once('#') else {
        return false;
    };
    let name = replica.repos.get(&pull.repo).map_or("", |r| r.spec.name.as_str());
    number.parse() == Ok(pull.number) && (repo.is_empty() || repo.eq_ignore_ascii_case(name))
}

/// How many open pull requests need `me`'s review: the sidebar's count and For me's first
/// section, before the bar's filter (gap-fill 10, D190).
pub fn review_count(replica: &Replica, me: &UserId) -> usize {
    replica
        .pulls
        .values()
        .filter(|p| matches!(turn(replica, &p.spec, me), Turn::Review { .. }))
        .count()
}

/// A size bucket by changed lines, XS to XL, and how many of five cells it fills.
pub fn size_bucket(changed: u32) -> (&'static str, usize) {
    match changed {
        0..10 => ("XS", 1),
        10..100 => ("S", 2),
        100..500 => ("M", 3),
        500..1000 => ("L", 4),
        _ => ("XL", 5),
    }
}

// Paths and links.

/// `owner/repo#number` for `pull`.
pub fn pull_path(replica: &Replica, pull: &PullId) -> Option<IssuePath> {
    let head = replica.pulls.get(pull)?;
    let repo = replica.repos.get(&head.spec.repo)?;
    Some(IssuePath { owner: repo.spec.owner.clone(), repo: repo.spec.name.clone(), number: head.spec.number })
}

/// `repo#number` for `pull`, as rows and chips show it.
pub fn pull_key(replica: &Replica, pull: &PullHead) -> String {
    let repo = replica.repos.get(&pull.repo).map_or("?", |r| r.spec.name.as_str());
    format!("{repo}#{}", pull.number)
}

/// The pull request at `path`. Owner and repo match without case, as GitHub's do.
pub fn find_pull(replica: &Replica, path: &IssuePath) -> Option<PullId> {
    replica
        .pulls
        .values()
        .find(|p| {
            p.spec.number == path.number
                && replica.repos.get(&p.spec.repo).is_some_and(|r| {
                    r.spec.owner.eq_ignore_ascii_case(&path.owner) && r.spec.name.eq_ignore_ascii_case(&path.repo)
                })
        })
        .map(|p| p.id.clone())
}

/// The page of `pull` showing `view`.
pub fn pull_route(slug: &Slug, replica: &Replica, pull: &PullId, view: PullView) -> Option<Route> {
    Some(Route::Pull { ws: slug.clone(), pull: pull_path(replica, pull)?, view })
}

/// The page a route to the wrong kind should be (plan 17 §2.1): an issue route naming a pull
/// request the replica holds goes to the pull request, and the other way round.
pub fn redirect(route: &Route, replica: &Replica) -> Option<Route> {
    match route {
        Route::Issue { ws, issue } => {
            if crate::views::list::find_issue(replica, issue).is_some() {
                return None;
            }
            find_pull(replica, issue)?;
            Some(Route::Pull { ws: ws.clone(), pull: issue.clone(), view: PullView::Overview })
        }
        Route::Pull { ws, pull, .. } => {
            if find_pull(replica, pull).is_some() {
                return None;
            }
            crate::views::list::find_issue(replica, pull)?;
            Some(Route::Issue { ws: ws.clone(), issue: pull.clone() })
        }
        _ => None,
    }
}

/// A link to an issue or a pull request on github.com.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GithubLink {
    pub path: IssuePath,
    /// Whether it named a pull request (`/pull/12`) rather than an issue.
    pub pull: bool,
    /// Whether it named the pull request's files (`/files`, `/changes`, `/commits`).
    pub changes: bool,
}

impl GithubLink {
    /// Reads `{github}/{owner}/{repo}/{issues|pull}/{n}[/…][#…]`, where `github` is GitHub's
    /// web origin, such as `https://github.com`.
    pub fn parse(url: &str, github: &str) -> Option<Self> {
        let rest = url.trim().strip_prefix(github.trim_end_matches('/'))?.strip_prefix('/')?;
        let rest = rest.split(['#', '?']).next()?;
        let mut parts = rest.split('/');
        let (owner, repo, kind, number) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
        let pull = match kind {
            "pull" => true,
            "issues" => false,
            _ => return None,
        };
        let number: u64 = number.parse().ok().filter(|n| *n > 0)?;
        let changes = pull && matches!(parts.next(), Some("files" | "changes" | "commits"));
        Some(Self { path: IssuePath { owner: owner.to_owned(), repo: repo.to_owned(), number }, pull, changes })
    }

    /// The page in Circular for the link, whichever kind the replica holds at its number.
    pub fn route(&self, slug: &Slug, replica: &Replica) -> Option<Route> {
        if find_pull(replica, &self.path).is_some() {
            let view = if self.changes { PullView::Changes(Default::default()) } else { PullView::Overview };
            return Some(Route::Pull { ws: slug.clone(), pull: self.path.clone(), view });
        }
        crate::views::list::find_issue(replica, &self.path)?;
        Some(Route::Issue { ws: slug.clone(), issue: self.path.clone() })
    }

    /// The link on GitHub, whose web origin is `github`.
    pub fn url(&self, github: &str) -> String {
        let kind = if self.pull { "pull" } else { "issues" };
        let github = github.trim_end_matches('/');
        format!("{github}/{}/{}/{kind}/{}", self.path.owner, self.path.repo, self.path.number)
    }
}

/// The page in Circular a link in Markdown names, if it names an issue or pull request the
/// replica holds: what descriptions, documents and pull request bodies follow.
pub fn github_route(slug: &Slug, replica: &Replica, url: &str, github: &str) -> Option<Route> {
    GithubLink::parse(url, github)?.route(slug, replica)
}

// A pull request's page.

/// The pull requests of `pull`'s stack the replica holds, bottom first. Empty when it isn't
/// stacked.
pub fn stack<'a>(replica: &'a Replica, pull: &PullHead) -> Vec<&'a Object<PullHead>> {
    let Some(place) = &pull.stack else {
        return Vec::new();
    };
    let mut v: Vec<_> = replica
        .pulls
        .values()
        .filter(|p| p.spec.stack.as_ref().is_some_and(|s| s.stack == place.stack))
        .collect();
    v.sort_by_key(|p| p.spec.stack.as_ref().map(|s| s.position));
    v
}

/// The pull request `by` layers away in `pull`'s stack: 1 is the one above.
pub fn stack_neighbour(replica: &Replica, pull: &PullId, by: i32) -> Option<PullId> {
    let head = replica.pulls.get(pull)?;
    let members = stack(replica, &head.spec);
    let at = members.iter().position(|p| p.id == *pull)?;
    let to = at.checked_add_signed(by as isize)?;
    members.get(to).map(|p| p.id.clone())
}

/// Where a reviewer stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewerState {
    Requested,
    Approved,
    ChangesRequested,
    Commented,
    Dismissed,
}

impl ReviewerState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Requested => "Requested",
            Self::Approved => "Approved",
            Self::ChangesRequested => "Changes requested",
            Self::Commented => "Commented",
            Self::Dismissed => "Dismissed",
        }
    }

    pub fn tone(self) -> StateTone {
        match self {
            Self::Requested => StateTone::Queued,
            Self::Approved => StateTone::Success,
            Self::ChangesRequested => StateTone::Failure,
            Self::Commented => StateTone::Idle,
            Self::Dismissed => StateTone::Cancelled,
        }
    }
}

impl From<ReviewState> for ReviewerState {
    fn from(s: ReviewState) -> Self {
        match s {
            ReviewState::Approved => Self::Approved,
            ReviewState::ChangesRequested => Self::ChangesRequested,
            ReviewState::Commented => Self::Commented,
            ReviewState::Dismissed => Self::Dismissed,
        }
    }
}

/// Everyone asked for a review, then everyone who gave one and wasn't asked again, each with
/// where they stand.
pub fn reviewers(pull: &PullHead) -> Vec<(Reviewer, ReviewerState)> {
    let mut out: Vec<(Reviewer, ReviewerState)> =
        pull.requests.iter().map(|r| (r.reviewer.clone(), ReviewerState::Requested)).collect();
    for r in &pull.latest_reviews {
        let who = Reviewer::User(r.author.clone());
        if !out.iter().any(|(x, _)| *x == who) {
            out.push((who, r.state.into()));
        }
    }
    out
}

/// A reviewer, where they stand, and whether a person, a bot or an AI reviewer.
pub type ReviewerRow = (Reviewer, ReviewerState, ReviewerKind);

/// [`reviewers`] split for the properties column (plan 17 §4.1): people and teams, then bots
/// and AI reviewers, which sit under their own subheading. Each carries its kind (D158).
pub fn reviewer_groups(replica: &Replica, pull: &PullHead) -> (Vec<ReviewerRow>, Vec<ReviewerRow>) {
    reviewers(pull)
        .into_iter()
        .map(|(who, state)| {
            let kind = match &who {
                Reviewer::User(u) => replica.reviewer_kind(u),
                Reviewer::Team { .. } => ReviewerKind::Human,
            };
            (who, state, kind)
        })
        .partition(|(_, _, kind)| kind.is_human())
}

/// How many review comments `user` left on `pull` in what the replica holds of it.
pub fn comments_by(replica: &Replica, pull: &PullId, user: &UserId) -> usize {
    replica
        .review_comments
        .values()
        .filter(|c| c.spec.pull == *pull && c.spec.author.as_ref() == Some(user))
        .count()
}

/// One line of the merge-status card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusLine {
    pub tone: StateTone,
    pub text: String,
}

impl StatusLine {
    fn new(tone: StateTone, text: impl Into<String>) -> Self {
        Self { tone, text: text.into() }
    }
}

/// The merge-status card (plan 17 §4.1): a headline, then one line per blocker or fact, in
/// the plan's order.
pub fn merge_status(replica: &Replica, pull: &PullHead) -> (StatusLine, Vec<StatusLine>) {
    let login = |u: &UserId| replica.users.get(u).map_or_else(|| "someone".to_owned(), |u| u.spec.login.clone());
    match pull.state {
        PullState::Merged => {
            let by = pull.merged_by.as_ref().map(|u| format!(" by {}", login(u))).unwrap_or_default();
            return (StatusLine::new(StateTone::Success, format!("Merged into {}{by}", pull.base.name)), Vec::new());
        }
        PullState::Closed => return (StatusLine::new(StateTone::Cancelled, "Closed without merging"), Vec::new()),
        PullState::Open => {}
    }
    let base = &pull.base.name;
    let mut lines = Vec::new();
    match pull.mergeable {
        Mergeable::Conflicting => lines.push(StatusLine::new(StateTone::Failure, format!("Conflicts with {base}"))),
        Mergeable::Mergeable => lines.push(StatusLine::new(StateTone::Success, format!("No conflicts with {base}"))),
        Mergeable::Unknown => lines.push(StatusLine::new(StateTone::Queued, "Checking for conflicts…")),
    }
    if let Some(c) = pull.checks {
        let s = |n: u32| if n == 1 { "" } else { "s" };
        if c.required_failing > 0 {
            let n = c.required_failing;
            lines.push(StatusLine::new(StateTone::Failure, format!("{n} required check{} failing", s(n))));
        } else if c.failing > 0 {
            lines.push(StatusLine::new(StateTone::Failure, format!("{} of {} checks failing", c.failing, c.total)));
        } else if c.pending > 0 {
            let n = c.pending;
            lines.push(StatusLine::new(StateTone::Queued, format!("{n} check{} pending", s(n))));
        } else if c.total > 0 {
            lines.push(StatusLine::new(StateTone::Success, format!("All {} checks passing", c.total)));
        }
    }
    match pull.review_decision {
        Some(ReviewDecision::ChangesRequested) => lines.push(StatusLine::new(StateTone::Failure, "Changes requested")),
        Some(ReviewDecision::ReviewRequired) => lines.push(StatusLine::new(StateTone::Queued, "Review required")),
        Some(ReviewDecision::Approved) => lines.push(StatusLine::new(StateTone::Success, "Approved")),
        None => {}
    }
    match pull.merge_state {
        Some(MergeState::Behind) => lines.push(StatusLine::new(StateTone::Queued, format!("Behind {base}"))),
        Some(MergeState::Draft) => lines.push(StatusLine::new(StateTone::Idle, "A draft: not ready for review")),
        _ => {}
    }
    if let Some(q) = &pull.queue {
        let eta = q.eta_secs.map(|s| format!(", about {}m to go", s.div_ceil(60))).unwrap_or_default();
        lines.push(StatusLine::new(StateTone::Active, format!("In the merge queue, {} in line{eta}", ordinal(q.position))));
    }
    if let Some(a) = &pull.auto_merge {
        let by = a.enabled_by.as_ref().map(|u| format!(" by {}", login(u))).unwrap_or_default();
        let how = match a.method {
            circular_types::pull::MergeMethod::Merge => "merge commit",
            circular_types::pull::MergeMethod::Squash => "squash",
            circular_types::pull::MergeMethod::Rebase => "rebase",
        };
        lines.push(StatusLine::new(StateTone::Active, format!("Auto-merge ({how}) enabled{by}")));
    }
    let ready = !pull.draft && matches!(pull.merge_state, Some(MergeState::Clean | MergeState::HasHooks));
    let headline = if ready {
        StatusLine::new(StateTone::Success, "Ready to merge")
    } else if lines.iter().any(|l| l.tone == StateTone::Failure) {
        StatusLine::new(StateTone::Failure, "Not ready to merge")
    } else {
        StatusLine::new(StateTone::Queued, "Not ready to merge yet")
    };
    (headline, lines)
}

/// "1st", "2nd", "3rd", "4th".
fn ordinal(n: u32) -> String {
    let suffix = match (n % 10, n % 100) {
        (_, 11..=13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{n}{suffix}")
}

/// One entry of a pull request's Activity, oldest first (plan 17 §4.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Activity {
    Opened { at: DateTime<Utc>, by: Option<UserId> },
    /// A revision after the first: "pushed v3 (force push)".
    Pushed { ordinal: u32, kind: RevisionKind, at: DateTime<Utc>, by: Option<UserId> },
    Review { id: PullReviewId, at: DateTime<Utc> },
    Comment { id: CommentId, at: DateTime<Utc> },
    Merged { at: DateTime<Utc>, by: Option<UserId> },
    Closed { at: DateTime<Utc> },
}

impl Activity {
    pub fn at(&self) -> DateTime<Utc> {
        match self {
            Self::Opened { at, .. }
            | Self::Pushed { at, .. }
            | Self::Review { at, .. }
            | Self::Comment { at, .. }
            | Self::Merged { at, .. }
            | Self::Closed { at } => *at,
        }
    }
}

/// `pull`'s activity from what the replica holds of it: its head, and the reviews, revisions
/// and conversation its detail read.
pub fn activity(replica: &Replica, pull: &Object<PullHead>) -> Vec<Activity> {
    let head = &pull.spec;
    let mut out = vec![Activity::Opened { at: head.github_created_at, by: head.author.clone() }];
    out.extend(
        replica
            .revisions
            .values()
            .filter(|r| r.spec.pull == pull.id && r.spec.ordinal > 1)
            .map(|r| Activity::Pushed {
                ordinal: r.spec.ordinal,
                kind: r.spec.kind,
                at: r.spec.observed_at,
                by: r.spec.pushed_by.clone(),
            }),
    );
    out.extend(
        replica
            .reviews
            .values()
            .filter(|r| r.spec.pull == pull.id)
            .map(|r| Activity::Review { id: r.id.clone(), at: r.spec.submitted_at }),
    );
    out.extend(
        replica
            .comments_on_pull(&pull.id)
            .into_iter()
            .map(|c| Activity::Comment { id: c.id.clone(), at: c.spec.github_created_at }),
    );
    match (head.state, head.merged_at, head.closed_at) {
        (PullState::Merged, Some(at), _) => out.push(Activity::Merged { at, by: head.merged_by.clone() }),
        (PullState::Closed, _, Some(at)) => out.push(Activity::Closed { at }),
        _ => {}
    }
    // Stable, so a review and its comment at one instant keep the order above.
    out.sort_by_key(Activity::at);
    out
}

/// The open pull requests that close `issue`, then the rest, each newest first: the issue
/// page's Pull requests section and the PR chip read it.
pub fn closing(replica: &Replica, issue: &IssueId) -> Vec<Object<PullHead>> {
    let mut v: Vec<Object<PullHead>> = replica.pulls_closing(issue).into_iter().cloned().collect();
    v.sort_by_key(|p| (!p.spec.is_open(), Reverse(p.spec.github_created_at)));
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::tests::{issue, replica, t};
    use circular_types::pull::{CheckSummary, ReviewRequest, ReviewSummary, Said, StackPlace};
    use circular_types::{Repo, RepoId, User};

    fn me() -> UserId {
        UserId::from("U_alice".to_owned())
    }

    fn bob() -> UserId {
        UserId::from("U_bob".to_owned())
    }

    fn head(number: u64, author: &UserId) -> PullHead {
        serde_json::from_value(serde_json::json!({
            "repo": "R_1",
            "number": number,
            "title": format!("Pull {number}"),
            "state": "open",
            "draft": false,
            "author": author,
            "base": {"name": "main", "oid": "b"},
            "head": {"name": format!("topic-{number}"), "oid": "h"},
            "changed_files": 1,
            "additions": 10,
            "deletions": 2,
            "mergeable": "mergeable",
            "comment_count": 0,
            "github_created_at": t(1),
            "github_updated_at": t(1),
        }))
        .unwrap()
    }

    fn with(r: &mut Replica, pulls: Vec<PullHead>) {
        r.repos.insert(
            RepoId::from("R_1".to_owned()),
            Object {
                id: RepoId::from("R_1".to_owned()),
                version: 1,
                created_at: t(0),
                updated_at: t(0),
                derived: Default::default(),
                spec: Repo { owner: "metor-io".into(), name: "ci".into(), former_names: Vec::new(), private: false, archived: false },
            },
        );
        for login in ["alice", "bob"] {
            let id = UserId::from(format!("U_{login}"));
            let spec = User { login: login.into(), name: None, avatar_url: String::new(), bot: false, reviewer: Default::default() };
            r.users.insert(id.clone(), Object { id, version: 1, created_at: t(0), updated_at: t(0), derived: Default::default(), spec });
        }
        for p in pulls {
            let id = PullId::from(format!("PR_{}", p.number));
            r.pulls.insert(id.clone(), Object { id, version: 1, created_at: t(0), updated_at: t(0), derived: Default::default(), spec: p });
        }
    }

    fn request(user: &UserId, h: u32) -> ReviewRequest {
        ReviewRequest { reviewer: Reviewer::User(user.clone()), requested_at: Some(t(h)), by: None }
    }

    /// `user`'s review in `state` at hour `h`, on commit `on`.
    fn review_at(user: &UserId, state: ReviewState, h: u32, on: &str) -> ReviewSummary {
        ReviewSummary {
            review: PullReviewId::from(format!("PRR_{user}_{h}")),
            author: user.clone(),
            state,
            commit: Some(on.to_owned()),
            submitted_at: t(h),
        }
    }

    fn review(user: &UserId, state: ReviewState) -> ReviewSummary {
        review_at(user, state, 2, "h")
    }

    fn said(user: &UserId, h: u32) -> Said {
        Said { user: user.clone(), at: t(h) }
    }

    /// Rows as `# label count`, `PR_n`, or `PR_n · why`.
    fn show(rows: &[PullRow]) -> Vec<String> {
        rows.iter()
            .map(|r| match r {
                PullRow::Header { label, count, folded, .. } => {
                    format!("# {label} {count}{}", if *folded { " folded" } else { "" })
                }
                PullRow::Item { pull, why: None } => pull.to_string(),
                PullRow::Item { pull, why: Some(why) } => format!("{pull} · {why}"),
            })
            .collect()
    }

    fn run(r: &Replica, tab: PullsTab, q: &str, folded: &BTreeSet<String>) -> Vec<String> {
        let me = me();
        let today = NaiveDate::from_ymd_opt(2026, 12, 12).unwrap();
        let parsed = Query::parse(q).unwrap();
        let ctx = r.context(Some(&me), today).unwrap();
        let filter = parsed.resolve(&ctx).unwrap();
        show(&rows(&Inputs {
            replica: r,
            me: &me,
            today,
            tab,
            filter: Some(&filter),
            text: &parsed.text,
            hits: None,
            display: &PullDisplay::default(),
            folded,
        }))
    }

    /// A replica with pull requests in each For me section, and one in none.
    fn inbox() -> Replica {
        let (me, bob) = (me(), bob());
        let mut r = replica(&[issue("I_1", Some("todo"), "a")]);
        let mut requested_old = head(1, &bob);
        requested_old.requests = vec![request(&me, 1)];
        requested_old.review_decision = Some(ReviewDecision::ReviewRequired);
        let mut requested_new = head(2, &bob);
        requested_new.requests = vec![request(&me, 5)];
        let mut changes = head(3, &me);
        changes.pushed_at = Some(t(0));
        changes.latest_reviews = vec![review(&bob, ReviewState::ChangesRequested)];
        let mut approved = head(4, &me);
        approved.review_decision = Some(ReviewDecision::Approved);
        approved.pushed_at = Some(t(3));
        approved.latest_reviews = vec![review(&bob, ReviewState::Approved)];
        let waiting = head(5, &me);
        // Reviewed on an older commit, pushed since: your turn again.
        let mut pushed = head(6, &bob);
        pushed.latest_reviews = vec![review_at(&me, ReviewState::Commented, 2, "h0")];
        pushed.pushed_at = Some(t(3));
        let mut draft = head(7, &me);
        draft.draft = true;
        let mut merged = head(8, &bob);
        merged.state = PullState::Merged;
        merged.merged_at = Some(t(3));
        merged.assignees = vec![me.clone()];
        let other = head(9, &bob);
        // Reviewed, and the author hasn't answered: their turn.
        let mut reviewed = head(10, &bob);
        reviewed.latest_reviews = vec![review(&me, ReviewState::Commented)];
        reviewed.said = vec![said(&bob, 1)];
        // Reviewed, and the author replied since: your turn again.
        let mut replied = head(11, &bob);
        replied.latest_reviews = vec![review(&me, ReviewState::ChangesRequested)];
        replied.said = vec![said(&bob, 4)];
        with(&mut r, vec![requested_old, requested_new, changes, approved, waiting, pushed, draft, merged, other, reviewed, replied]);
        r
    }

    #[test]
    fn for_me_sections_hold_each_pull_once() {
        let r = inbox();
        assert_eq!(
            run(&r, PullsTab::ForMe, "", &BTreeSet::new()),
            [
                "# Needs your review 4",
                "PR_1 · review requested",
                "PR_6 · new commits since your review",
                "PR_11 · bob replied",
                "PR_2 · review requested",
                "# Returned to you 1",
                "PR_3 · changes requested by bob",
                "# Ready to merge 1",
                "PR_4",
                "# Waiting on others 2",
                "PR_5",
                "PR_10",
                "# Drafts 1",
                "PR_7",
                "# Recently merged 1 folded",
            ]
        );
        // Unfolding the merged section lists it; folding another hides its rows.
        let folded: BTreeSet<String> = ["merged".to_owned(), "review".to_owned()].into();
        let rows = run(&r, PullsTab::ForMe, "", &folded);
        assert_eq!(rows[0], "# Needs your review 4 folded");
        assert_eq!(rows.last().map(String::as_str), Some("PR_8"));
        // The bar's filter and words narrow every section; empty sections hide.
        assert_eq!(run(&r, PullsTab::ForMe, "Pull 2", &BTreeSet::new()), ["# Needs your review 1", "PR_2 · review requested"]);
        assert_eq!(review_count(&r, &me()), 4);
    }

/// While searching, the tab is one Results list in the search's order (D191): the tab
    /// still decides membership, and For me's rows still say why.
    #[test]
    fn searching_lists_results_in_search_order() {
        let r = inbox();
        let me = me();
        let today = NaiveDate::from_ymd_opt(2026, 12, 12).unwrap();
        let hits: Vec<PullId> = [9, 3, 1, 8].iter().map(|n| PullId::from(format!("PR_{n}"))).collect();
        let search = |tab, text: &str| {
            show(&rows(&Inputs {
                replica: &r,
                me: &me,
                today,
                tab,
                filter: None,
                text,
                hits: Some(&hits),
                display: &PullDisplay::default(),
                folded: &BTreeSet::new(),
            }))
        };
        // PR_9 involves no one, so For me leaves it out; PR_8 is merged and assigned to me.
        assert_eq!(
            search(PullsTab::ForMe, "x"),
            ["# Results 3", "PR_3 · changes requested by bob", "PR_1 · review requested", "PR_8"]
        );
        assert_eq!(search(PullsTab::Open, "x"), ["# Results 3", "PR_9", "PR_3", "PR_1"]);
        // A key the search didn't return comes after its hits.
        assert_eq!(search(PullsTab::Open, "#5"), ["# Results 4", "PR_9", "PR_3", "PR_1", "PR_5"]);
    }

    /// One pull request through a review: it moves between sections as the turn passes.
    #[test]
    fn for_me_follows_the_turn() {
        let (me, bob) = (me(), bob());
        let mut r = replica(&[issue("I_1", Some("todo"), "a")]);
        // Bob's, asking Alice.
        let mut p = head(1, &bob);
        p.pushed_at = Some(t(0));
        p.requests = vec![request(&me, 1)];
        with(&mut r, vec![p.clone()]);
        let sections = |r: &Replica| run(r, PullsTab::ForMe, "", &BTreeSet::new());
        assert_eq!(sections(&r), ["# Needs your review 1", "PR_1 · review requested"]);
        // Alice comments: Bob's turn.
        p.requests.clear();
        p.latest_reviews = vec![review_at(&me, ReviewState::Commented, 2, "h")];
        with(&mut r, vec![p.clone()]);
        assert_eq!(sections(&r), ["# Waiting on others 1", "PR_1"]);
        // Bob pushes and replies: Alice's again, for both.
        p.head.oid = "h2".into();
        p.pushed_at = Some(t(3));
        p.said = vec![said(&bob, 4)];
        with(&mut r, vec![p.clone()]);
        assert_eq!(sections(&r), ["# Needs your review 1", "PR_1 · new commits, bob replied"]);
        // From Bob's side, Alice's comment returned it until he pushed.
        p.head.oid = "h".into();
        p.pushed_at = Some(t(0));
        p.said.clear();
        with(&mut r, vec![p.clone()]);
        let as_bob = |r: &Replica| {
            let today = NaiveDate::from_ymd_opt(2026, 12, 12).unwrap();
            show(&rows(&Inputs {
                replica: r,
                me: &bob,
                today,
                tab: PullsTab::ForMe,
                filter: None,
                text: "",
                hits: None,
                display: &PullDisplay::default(),
                folded: &BTreeSet::new(),
            }))
        };
        assert_eq!(as_bob(&r), ["# Returned to you 1", "PR_1 · alice commented"]);
        p.pushed_at = Some(t(3));
        with(&mut r, vec![p]);
        assert_eq!(as_bob(&r), ["# Waiting on others 1", "PR_1"]);
    }

    #[test]
    fn open_and_merged_tabs_group() {
        let r = inbox();
        let open = run(&r, PullsTab::Open, "", &BTreeSet::new());
        assert_eq!(open[0], "# ci 10");
        assert!(!open.contains(&"PR_8".to_owned()), "merged pulls aren't open");
        assert_eq!(run(&r, PullsTab::Merged, "", &BTreeSet::new()), ["# Dec 12 1", "PR_8"]);
        // Quick filters are plain queries.
        let q = Chip::Drafts.toggle("");
        assert_eq!(run(&r, PullsTab::Open, &q, &BTreeSet::new()), ["# ci 1", "PR_7"]);
        let q = Chip::Requested.toggle(&Chip::Mine.toggle(""));
        assert_eq!(q, "author:@me reviewer:@me");
        assert_eq!(run(&r, PullsTab::Open, &Chip::Requested.toggle(""), &BTreeSet::new()), ["# ci 2", "PR_1", "PR_2"]);
    }

    #[test]
    fn chips_toggle_their_terms() {
        assert!(Chip::Mine.active("label:x author:@me"));
        assert!(!Chip::Mine.active("author:@meh"));
        assert_eq!(Chip::Mine.toggle("label:x author:@me draft:true"), "label:x draft:true");
        assert_eq!(Chip::Reviewed.toggle("label:x "), "label:x reviewed-by:@me");
        assert_eq!(Chip::Drafts.toggle("  "), "draft:true");
    }

    #[test]
    fn display_picks_change_it() {
        let mut d = PullDisplay::default();
        d.change("group:Author");
        d.change("order:Size");
        d.change("prop:Checks");
        assert_eq!((d.grouping, d.order), (PullGrouping::Author, PullOrder::Size));
        assert!(!d.shows(PullProp::Checks));
        d.change("prop:Checks");
        assert!(d.shows(PullProp::Checks));
    }

    const GH: &str = "https://github.com";

    #[test]
    fn links_and_redirects() {
        let r = inbox();
        let slug: Slug = "metor".parse().unwrap();
        let link = GithubLink::parse("https://github.com/metor-io/ci/pull/4/files#diff-abcR12", GH).unwrap();
        assert!(link.pull && link.changes);
        assert_eq!(
            link.route(&slug, &r).map(|r| r.to_string()).as_deref(),
            Some("/metor/pull/metor-io/ci/4/changes")
        );
        // One sequence: an issues URL to a pull request's number opens the pull request.
        assert_eq!(
            github_route(&slug, &r, "https://github.com/Metor-IO/CI/issues/4", GH).map(|r| r.to_string()).as_deref(),
            Some("/metor/pull/Metor-IO/CI/4")
        );
        assert_eq!(github_route(&slug, &r, "https://github.com/metor-io/ci/pull/99", GH), None);
        assert_eq!(GithubLink::parse("https://github.com/metor-io/ci/tree/main", GH), None);
        assert_eq!(GithubLink::parse("https://example.com/metor-io/ci/pull/4", GH), None);
        let ghe = GithubLink::parse("https://ghe.example/metor-io/ci/issues/7", "https://ghe.example/").unwrap();
        assert_eq!(ghe.url("https://ghe.example"), "https://ghe.example/metor-io/ci/issues/7");
        assert_eq!(GithubLink::parse("https://ghe.example.org/metor-io/ci/issues/7", "https://ghe.example"), None);

        let issue_route = Route::from("/metor/issue/metor-io/ci/4");
        assert_eq!(redirect(&issue_route, &r).map(|r| r.to_string()).as_deref(), Some("/metor/pull/metor-io/ci/4"));
        // The replica's issue I_1 is ci#1, which a pull request shares in this fixture: the
        // issue wins, as both routes name what they say.
        assert_eq!(redirect(&Route::from("/metor/issue/metor-io/ci/1"), &r), None);
        assert_eq!(redirect(&Route::from("/metor/pull/metor-io/ci/4"), &r), None);
        assert_eq!(redirect(&Route::from("/metor/pull/metor-io/ci/77"), &r), None);
    }

    #[test]
    fn stacks_reviewers_and_status() {
        let mut r = inbox();
        for (n, pos) in [(3u64, 2u32), (4, 1), (5, 3)] {
            let p = r.pulls.get_mut(&PullId::from(format!("PR_{n}"))).unwrap();
            p.spec.stack = Some(StackPlace { stack: "S".into(), position: pos, size: 3 });
        }
        let p3 = r.pulls[&PullId::from("PR_3".to_owned())].spec.clone();
        let order: Vec<u64> = stack(&r, &p3).iter().map(|p| p.spec.number).collect();
        assert_eq!(order, [4, 3, 5]);
        assert_eq!(stack_neighbour(&r, &PullId::from("PR_3".to_owned()), 1), Some(PullId::from("PR_5".to_owned())));
        assert_eq!(stack_neighbour(&r, &PullId::from("PR_4".to_owned()), -1), None);

        let mut p = head(20, &bob());
        p.requests = vec![request(&me(), 1)];
        p.latest_reviews = vec![review(&me(), ReviewState::Commented), review(&bob(), ReviewState::Approved)];
        let states: Vec<ReviewerState> = reviewers(&p).into_iter().map(|(_, s)| s).collect();
        assert_eq!(states, [ReviewerState::Requested, ReviewerState::Approved]);

        p.mergeable = Mergeable::Conflicting;
        p.checks = Some(CheckSummary { state: CheckState::Failing, total: 12, failing: 1, pending: 0, required_failing: 1 });
        p.review_decision = Some(ReviewDecision::ReviewRequired);
        let (headline, lines) = merge_status(&r, &p);
        assert_eq!(headline.text, "Not ready to merge");
        let texts: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, ["Conflicts with main", "1 required check failing", "Review required"]);
        p.state = PullState::Merged;
        p.merged_by = Some(bob());
        assert_eq!(merge_status(&r, &p).0.text, "Merged into main by bob");
        assert_eq!(ordinal(2), "2nd");
        assert_eq!(ordinal(12), "12th");
    }

    #[test]
    fn sizes() {
        assert_eq!(size_bucket(0), ("XS", 1));
        assert_eq!(size_bucket(120), ("M", 3));
        assert_eq!(size_bucket(5000), ("XL", 5));
    }
}
