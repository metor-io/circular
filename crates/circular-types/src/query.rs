//! The search query language (plan 06 §2, D94): structured filters plus free text.
//!
//! [`Query::parse`] reads the text a user typed. [`Query::resolve`] turns names into the
//! workspace's ids, and [`Resolved::matches`] tests one issue. The GUI runs this over its
//! replica on every keystroke; the server runs the same code over ranked text results, so a
//! query means the same thing on both sides.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use chrono::{Duration, NaiveDate};

use crate::api::IssueHead;
use crate::codes::Code;
use crate::ids::{IssueId, IterationId, LabelId, MilestoneId, OptionId, RepoId, UserId};
use crate::issue::{IssueRef, IssueState};
use crate::object::{Object, Spec};
use crate::project::{Priority, ProjectItem};
use crate::workspace::{StatusCategory, Workspace};
use crate::{Label, Milestone, Repo, User};

/// Objects by id, as the client's replica and the server's snapshot read hold them.
pub type Map<T> = BTreeMap<<T as Spec>::Id, Object<T>>;

/// How long without an update makes an issue `is:stale` (gap-fill 4).
const STALE_DAYS: i64 = 30;

/// A filter key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    Status,
    Is,
    Assignee,
    Author,
    Repo,
    Label,
    Milestone,
    Priority,
    Estimate,
    Cycle,
    Start,
    Target,
    Has,
    Parent,
    Type,
}

impl Key {
    const ALL: [(&'static str, Key); 15] = [
        ("status", Self::Status),
        ("is", Self::Is),
        ("assignee", Self::Assignee),
        ("author", Self::Author),
        ("repo", Self::Repo),
        ("label", Self::Label),
        ("milestone", Self::Milestone),
        ("priority", Self::Priority),
        ("estimate", Self::Estimate),
        ("cycle", Self::Cycle),
        ("start", Self::Start),
        ("target", Self::Target),
        ("has", Self::Has),
        ("parent", Self::Parent),
        ("type", Self::Type),
    ];

    fn parse(s: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .find_map(|(n, k)| n.eq_ignore_ascii_case(s).then_some(*k))
    }

    /// The key as written.
    pub fn name(self) -> &'static str {
        Self::ALL
            .iter()
            .find_map(|(n, k)| (*k == self).then_some(*n))
            .unwrap_or_default()
    }

    /// Whether values may carry a comparison (`>=high`, `<2027-02-01`).
    fn ordered(self) -> bool {
        matches!(
            self,
            Self::Priority | Self::Estimate | Self::Start | Self::Target
        )
    }
}

/// A comparison on an ordered value. Plain values are `Eq`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cmp {
    Eq,
    Lt,
    Le,
    Gt,
    Ge,
}

impl Cmp {
    fn split(s: &str) -> (Self, &str) {
        for (p, c) in [
            (">=", Self::Ge),
            ("<=", Self::Le),
            (">", Self::Gt),
            ("<", Self::Lt),
            ("=", Self::Eq),
        ] {
            if let Some(rest) = s.strip_prefix(p) {
                return (c, rest);
            }
        }
        (Self::Eq, s)
    }

    fn holds<T: PartialOrd>(self, a: &T, b: &T) -> bool {
        match self {
            Self::Eq => a == b,
            Self::Lt => a < b,
            Self::Le => a <= b,
            Self::Gt => a > b,
            Self::Ge => a >= b,
        }
    }
}

/// One value of a filter, as typed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Value {
    pub cmp: Cmp,
    pub text: String,
}

/// One `key:value,value` term. Values are alternatives; a query's filters must all hold.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Filter {
    pub negated: bool,
    pub key: Key,
    pub values: Vec<Value>,
    /// The term's byte range in the query, for errors.
    pub range: Range<usize>,
}

/// An issue reference written as text: `#12`, `repo#12` or `owner/repo#12`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RefTerm {
    Number(u64),
    InRepo { repo: String, number: u64 },
    Full(IssueRef),
}

impl RefTerm {
    fn parse(s: &str) -> Option<Self> {
        let (before, number) = s.rsplit_once('#')?;
        let number: u64 = number.parse().ok()?;
        if before.is_empty() {
            return Some(Self::Number(number));
        }
        if before.contains('/') {
            return IssueRef::parse(s).ok().map(Self::Full);
        }
        let word = |c: char| c.is_alphanumeric() || matches!(c, '-' | '_' | '.');
        before.chars().all(word).then(|| Self::InRepo {
            repo: before.to_owned(),
            number,
        })
    }
}

/// A parsed query.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query {
    pub filters: Vec<Filter>,
    /// Every term that isn't a filter, joined by spaces, quotes kept.
    pub text: String,
    /// Issue references among the text terms.
    pub refs: Vec<RefTerm>,
}

/// Why a query can't be used.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct QueryError {
    pub message: String,
    /// The offending term's byte range.
    pub range: Range<usize>,
}

crate::coded_diagnostic!(QueryError, |_e| Code::QueryInvalid);

impl QueryError {
    fn new(range: Range<usize>, message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            range,
        }
    }
}

/// Splits `s` into terms with their byte ranges. Double quotes group spaces.
fn terms(s: &str) -> Result<Vec<(Range<usize>, &str)>, QueryError> {
    let mut out = Vec::new();
    let mut start = None;
    let mut quoted = false;
    for (i, c) in s.char_indices() {
        match c {
            '"' => {
                start.get_or_insert(i);
                quoted = !quoted;
            }
            c if c.is_whitespace() && !quoted => {
                if let Some(st) = start.take() {
                    out.push((st..i, &s[st..i]));
                }
            }
            _ => {
                start.get_or_insert(i);
            }
        }
    }
    if let Some(st) = start {
        if quoted {
            return Err(QueryError::new(st..s.len(), "a quote isn't closed"));
        }
        out.push((st..s.len(), &s[st..]));
    }
    Ok(out)
}

/// Splits a filter's values on commas outside quotes, unquoting each.
fn values(key: Key, s: &str) -> Vec<Value> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut push = |cur: &mut String| {
        let raw = std::mem::take(cur);
        let (cmp, text) = if key.ordered() {
            let (c, t) = Cmp::split(&raw);
            (c, t.to_owned())
        } else {
            (Cmp::Eq, raw)
        };
        out.push(Value { cmp, text });
    };
    for c in s.chars() {
        match c {
            '"' => quoted = !quoted,
            ',' if !quoted => push(&mut cur),
            c => cur.push(c),
        }
    }
    push(&mut cur);
    out
}

impl Query {
    /// Parses a query. Fails on an unclosed quote, an unknown key, or an empty value.
    pub fn parse(s: &str) -> Result<Self, QueryError> {
        let mut q = Self::default();
        let mut text = Vec::new();
        for (range, term) in terms(s)? {
            let (negated, body) = match term.strip_prefix('-') {
                Some(rest) if rest.contains(':') => (true, rest),
                _ => (false, term),
            };
            let filter = body
                .split_once(':')
                .filter(|(k, _)| !k.is_empty() && k.chars().all(|c| c.is_ascii_alphabetic()));
            let Some((key, value)) = filter else {
                if let Some(r) = RefTerm::parse(term) {
                    q.refs.push(r);
                }
                text.push(term);
                continue;
            };
            let Some(key) = Key::parse(key) else {
                // URLs and the like stay text; a word-like unknown key is a mistake.
                if value.starts_with('/') || value.is_empty() {
                    text.push(term);
                    continue;
                }
                return Err(QueryError::new(
                    range,
                    format!("there's no `{key}:` filter"),
                ));
            };
            let values = values(key, value);
            if values.iter().any(|v| v.text.is_empty()) {
                return Err(QueryError::new(
                    range,
                    format!("`{}:` needs a value", key.name()),
                ));
            }
            q.filters.push(Filter {
                negated,
                key,
                values,
                range,
            });
        }
        q.text = text.join(" ");
        Ok(q)
    }

    /// Resolves every name against `ctx`. Fails on names the workspace doesn't have.
    pub fn resolve(&self, ctx: &Context) -> Result<Resolved, QueryError> {
        let mut r = Resolved {
            filters: Vec::new(),
            refs: Vec::new(),
            blocked: BTreeSet::new(),
            blocking: BTreeSet::new(),
        };
        for f in &self.filters {
            let mut any_of = Vec::new();
            for v in &f.values {
                any_of.push(ctx.predicate(f, v)?);
            }
            if any_of.iter().any(|p| matches!(p, Pred::Blocked)) {
                r.blocked = ctx.blocked();
            }
            if any_of.iter().any(|p| matches!(p, Pred::Blocking)) {
                r.blocking = ctx.blocking();
            }
            r.filters.push((f.negated, any_of));
        }
        r.refs = self.refs.iter().filter_map(|t| ctx.find_ref(t)).collect();
        Ok(r)
    }

    /// Whether the query has text to rank, beyond filters.
    pub fn has_text(&self) -> bool {
        !self.text.trim().is_empty()
    }
}

/// What resolution and matching read: the workspace and the objects its issues refer to.
#[derive(Clone, Copy, Debug)]
pub struct Context<'a> {
    pub workspace: &'a Workspace,
    pub issues: &'a Map<IssueHead>,
    pub items: &'a Map<ProjectItem>,
    pub repos: &'a Map<Repo>,
    pub users: &'a Map<User>,
    pub labels: &'a Map<Label>,
    pub milestones: &'a Map<Milestone>,
    /// The caller, for `@me`.
    pub me: Option<&'a UserId>,
    pub today: NaiveDate,
}

/// One resolved alternative of a filter.
#[derive(Clone, Debug, PartialEq)]
enum Pred {
    Status(BTreeSet<OptionId>),
    StatusNone,
    Open(bool),
    Blocked,
    Blocking,
    Parent,
    Child,
    Stale(NaiveDate),
    Assignee(Option<UserId>),
    Author(UserId),
    Repo(RepoId),
    Label(Option<BTreeSet<LabelId>>),
    Milestone(Option<BTreeSet<MilestoneId>>),
    Priority(Cmp, Option<Priority>),
    Estimate(Cmp, Option<f64>),
    Cycle(Option<BTreeSet<IterationId>>),
    Start(Cmp, Option<NaiveDate>),
    Target(Cmp, Option<NaiveDate>),
    Has(Has),
    ParentIs(IssueId),
    Type(String),
    /// `is:doc` (true) or `is:issue` (false), plan 14 §7.4.
    Doc(bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Has {
    Estimate,
    Start,
    Target,
    Cycle,
    Parent,
    Predecessors,
    Assignee,
    Label,
}

/// A query resolved against one workspace, ready to test issues.
#[derive(Clone, Debug, PartialEq)]
pub struct Resolved {
    filters: Vec<(bool, Vec<Pred>)>,
    /// Issues the text references exactly, in the order written.
    pub refs: Vec<IssueId>,
    blocked: BTreeSet<IssueId>,
    blocking: BTreeSet<IssueId>,
}

/// Urgency as a number, so `>=high` reads as "high or more urgent".
fn urgency(p: Priority) -> u8 {
    match p {
        Priority::Urgent => 4,
        Priority::High => 3,
        Priority::Medium => 2,
        Priority::Low => 1,
    }
}

impl Resolved {
    /// Whether the issue `id`, with `issue` and `item`, passes every filter.
    pub fn matches(&self, id: &IssueId, issue: &IssueHead, item: &ProjectItem) -> bool {
        self.filters.iter().all(|(negated, any_of)| {
            any_of.iter().any(|p| self.test(p, id, issue, item)) != *negated
        })
    }

    /// Whether a document in `repo` passes every filter. Filters only issues have exclude
    /// documents, negated or not (plan 14 §7.4).
    pub fn matches_document(&self, repo: &RepoId) -> bool {
        self.filters.iter().all(|(negated, any_of)| {
            let applies = any_of.iter().all(|p| matches!(p, Pred::Doc(_) | Pred::Repo(_)));
            let holds = any_of.iter().any(|p| match p {
                Pred::Doc(doc) => *doc,
                Pred::Repo(r) => r == repo,
                _ => false,
            });
            applies && holds != *negated
        })
    }

    /// Whether the query asks for documents only, with `is:doc`.
    pub fn documents_only(&self) -> bool {
        self.filters
            .iter()
            .any(|(negated, any_of)| !negated && any_of.iter().all(|p| *p == Pred::Doc(true)))
    }

    /// Whether the query has no filters.
    pub fn is_unfiltered(&self) -> bool {
        self.filters.is_empty()
    }

    fn test(&self, p: &Pred, id: &IssueId, i: &IssueHead, item: &ProjectItem) -> bool {
        let date = |cmp: Cmp, want: &Option<NaiveDate>, have: Option<NaiveDate>| match (want, have)
        {
            (None, have) => have.is_none(),
            (Some(w), Some(h)) => cmp.holds(&h, w),
            (Some(_), None) => false,
        };
        match p {
            Pred::Status(set) => item.status.as_ref().is_some_and(|s| set.contains(s)),
            Pred::StatusNone => item.status.is_none(),
            Pred::Open(open) => (i.state == IssueState::Open) == *open,
            Pred::Blocked => self.blocked.contains(id),
            Pred::Blocking => self.blocking.contains(id),
            Pred::Parent => !i.sub_issues.is_empty(),
            Pred::Child => i.parent.is_some(),
            Pred::Stale(cutoff) => i.github_updated_at.date_naive() < *cutoff,
            Pred::Assignee(None) => i.assignees.is_empty(),
            Pred::Assignee(Some(u)) => i.assignees.contains(u),
            Pred::Author(u) => i.author.as_ref() == Some(u),
            Pred::Repo(r) => i.repo == *r,
            Pred::Label(None) => i.labels.is_empty(),
            Pred::Label(Some(set)) => i.labels.iter().any(|l| set.contains(l)),
            Pred::Milestone(None) => i.milestone.is_none(),
            Pred::Milestone(Some(set)) => i.milestone.as_ref().is_some_and(|m| set.contains(m)),
            Pred::Priority(_, None) => item.priority.is_none(),
            Pred::Priority(cmp, Some(want)) => item
                .priority
                .is_some_and(|have| cmp.holds(&urgency(have), &urgency(*want))),
            Pred::Estimate(_, None) => item.estimate.is_none(),
            Pred::Estimate(cmp, Some(want)) => item.estimate.is_some_and(|h| cmp.holds(&h, want)),
            Pred::Cycle(None) => item.cycle.is_none(),
            Pred::Cycle(Some(set)) => item.cycle.as_ref().is_some_and(|c| set.contains(c)),
            Pred::Start(cmp, want) => date(*cmp, want, item.start),
            Pred::Target(cmp, want) => date(*cmp, want, item.target),
            Pred::Has(h) => match h {
                Has::Estimate => item.estimate.is_some(),
                Has::Start => item.start.is_some(),
                Has::Target => item.target.is_some(),
                Has::Cycle => item.cycle.is_some(),
                Has::Parent => i.parent.is_some(),
                Has::Predecessors => i.meta.meta().is_some_and(|m| !m.predecessors.is_empty()),
                Has::Assignee => !i.assignees.is_empty(),
                Has::Label => !i.labels.is_empty(),
            },
            Pred::ParentIs(p) => i.parent.as_ref() == Some(p),
            Pred::Doc(doc) => !doc,
            Pred::Type(t) => i
                .issue_type
                .as_deref()
                .is_some_and(|have| have.eq_ignore_ascii_case(t)),
        }
    }
}

impl Context<'_> {
    fn predicate(&self, f: &Filter, v: &Value) -> Result<Pred, QueryError> {
        let unknown = |what: &str| {
            QueryError::new(
                f.range.clone(),
                format!("no {what} `{}` in this workspace", v.text),
            )
        };
        let bad = |expected: &str| {
            QueryError::new(
                f.range.clone(),
                format!(
                    "`{}:{}` isn't valid: expected {expected}",
                    f.key.name(),
                    v.text
                ),
            )
        };
        let t = v.text.as_str();
        let none = t.eq_ignore_ascii_case("none");
        Ok(match f.key {
            Key::Status => {
                if none {
                    return Ok(Pred::StatusNone);
                }
                let ws = self.workspace;
                let by_category = StatusCategory::ALL
                    .iter()
                    .find(|c| c.as_str().eq_ignore_ascii_case(t))
                    .map(|c| {
                        ws.statuses
                            .iter()
                            .filter(|s| s.category == *c)
                            .map(|s| s.id.clone())
                            .collect::<BTreeSet<_>>()
                    });
                let set = by_category.unwrap_or_else(|| {
                    ws.statuses
                        .iter()
                        .filter(|s| s.name.eq_ignore_ascii_case(t))
                        .map(|s| s.id.clone())
                        .collect()
                });
                if set.is_empty()
                    && !StatusCategory::ALL
                        .iter()
                        .any(|c| c.as_str().eq_ignore_ascii_case(t))
                {
                    return Err(unknown("status"));
                }
                Pred::Status(set)
            }
            Key::Is => match t.to_ascii_lowercase().as_str() {
                "open" => Pred::Open(true),
                "closed" => Pred::Open(false),
                "blocked" => Pred::Blocked,
                "blocking" => Pred::Blocking,
                "parent" => Pred::Parent,
                "child" => Pred::Child,
                "stale" => Pred::Stale(self.today - Duration::days(STALE_DAYS)),
                "doc" => Pred::Doc(true),
                "issue" => Pred::Doc(false),
                _ => {
                    return Err(bad(
                        "open, closed, blocked, blocking, parent, child, stale, doc or issue",
                    ));
                }
            },
            Key::Assignee if none => Pred::Assignee(None),
            Key::Assignee => Pred::Assignee(Some(self.user(t).ok_or_else(|| unknown("user"))?)),
            Key::Author => Pred::Author(self.user(t).ok_or_else(|| unknown("user"))?),
            Key::Repo => {
                let found: Vec<&RepoId> = self
                    .repos
                    .iter()
                    .filter(|(_, r)| match t.split_once('/') {
                        Some((o, n)) => {
                            r.spec.owner.eq_ignore_ascii_case(o)
                                && r.spec.name.eq_ignore_ascii_case(n)
                        }
                        None => r.spec.name.eq_ignore_ascii_case(t),
                    })
                    .map(|(id, _)| id)
                    .collect();
                match found.as_slice() {
                    [one] => Pred::Repo((*one).clone()),
                    [] => return Err(unknown("repo")),
                    _ => return Err(bad("owner/name, since several repos have that name")),
                }
            }
            Key::Label if none => Pred::Label(None),
            Key::Label => {
                let set: BTreeSet<LabelId> = self
                    .labels
                    .iter()
                    .filter(|(_, l)| l.spec.name.eq_ignore_ascii_case(t))
                    .map(|(id, _)| id.clone())
                    .collect();
                if set.is_empty() {
                    return Err(unknown("label"));
                }
                Pred::Label(Some(set))
            }
            Key::Milestone if none => Pred::Milestone(None),
            Key::Milestone => {
                let set: BTreeSet<MilestoneId> = self
                    .milestones
                    .iter()
                    .filter(|(_, m)| m.spec.title.eq_ignore_ascii_case(t))
                    .map(|(id, _)| id.clone())
                    .collect();
                if set.is_empty() {
                    return Err(unknown("milestone"));
                }
                Pred::Milestone(Some(set))
            }
            Key::Priority if none => Pred::Priority(Cmp::Eq, None),
            Key::Priority => {
                let p = Priority::ALL
                    .into_iter()
                    .find(|p| format!("{p:?}").eq_ignore_ascii_case(t))
                    .ok_or_else(|| bad("urgent, high, medium, low or none"))?;
                Pred::Priority(v.cmp, Some(p))
            }
            Key::Estimate if none => Pred::Estimate(Cmp::Eq, None),
            Key::Estimate => {
                let scale = self.workspace.estimate_scale;
                let n = t.parse::<f64>().ok().or_else(|| {
                    scale
                        .values()
                        .iter()
                        .copied()
                        .find(|x| scale.label(*x).eq_ignore_ascii_case(t))
                });
                Pred::Estimate(v.cmp, Some(n.ok_or_else(|| bad("a number or a size"))?))
            }
            Key::Cycle if none => Pred::Cycle(None),
            Key::Cycle => Pred::Cycle(Some(self.cycles(t).ok_or_else(|| unknown("cycle"))?)),
            Key::Start | Key::Target => {
                let d = if none {
                    None
                } else if t.eq_ignore_ascii_case("today") {
                    Some(self.today)
                } else {
                    Some(
                        t.parse::<NaiveDate>()
                            .map_err(|_| bad("a date like 2027-01-31, today or none"))?,
                    )
                };
                if f.key == Key::Start {
                    Pred::Start(v.cmp, d)
                } else {
                    Pred::Target(v.cmp, d)
                }
            }
            Key::Has => Pred::Has(match t.to_ascii_lowercase().as_str() {
                "estimate" => Has::Estimate,
                "start" => Has::Start,
                "target" => Has::Target,
                "cycle" => Has::Cycle,
                "parent" => Has::Parent,
                "predecessors" => Has::Predecessors,
                "assignee" => Has::Assignee,
                "label" => Has::Label,
                _ => {
                    return Err(bad(
                        "estimate, start, target, cycle, parent, predecessors, assignee or label",
                    ));
                }
            }),
            Key::Parent => {
                let r = RefTerm::parse(t).ok_or_else(|| bad("an issue like repo#12"))?;
                Pred::ParentIs(self.find_ref(&r).ok_or_else(|| unknown("issue"))?)
            }
            Key::Type => Pred::Type(t.to_owned()),
        })
    }

    fn user(&self, login: &str) -> Option<UserId> {
        if login == "@me" {
            return self.me.cloned();
        }
        let login = login.strip_prefix('@').unwrap_or(login);
        self.users
            .iter()
            .find(|(_, u)| u.spec.login.eq_ignore_ascii_case(login))
            .map(|(id, _)| id.clone())
    }

    /// Iterations a `cycle:` value names: `current`, `next`, `previous`, or titles.
    fn cycles(&self, t: &str) -> Option<BTreeSet<IterationId>> {
        let its = &self.workspace.iterations;
        let end =
            |i: &crate::workspace::Iteration| i.start + Duration::days(i64::from(i.duration_days));
        let today = self.today;
        let one = match t.to_ascii_lowercase().as_str() {
            "current" => its.iter().find(|i| i.start <= today && today < end(i)),
            "next" => its
                .iter()
                .filter(|i| i.start > today)
                .min_by_key(|i| i.start),
            "previous" => its
                .iter()
                .filter(|i| end(i) <= today)
                .max_by_key(|i| i.start),
            _ => {
                let set: BTreeSet<IterationId> = its
                    .iter()
                    .filter(|i| i.title.eq_ignore_ascii_case(t))
                    .map(|i| i.id.clone())
                    .collect();
                return (!set.is_empty()).then_some(set);
            }
        };
        // A relative cycle that doesn't exist matches nothing rather than failing.
        Some(one.map(|i| i.id.clone()).into_iter().collect())
    }

    /// The workspace issue a reference names. A short form must be unambiguous.
    fn find_ref(&self, r: &RefTerm) -> Option<IssueId> {
        let repo_matches = |repo: &RepoId, owner: Option<&str>, name: Option<&str>| {
            self.repos.get(repo).is_some_and(|o| {
                owner.is_none_or(|w| o.spec.owner.eq_ignore_ascii_case(w))
                    && name.is_none_or(|n| o.spec.name.eq_ignore_ascii_case(n))
            })
        };
        let (owner, name, number) = match r {
            RefTerm::Number(n) => (None, None, *n),
            RefTerm::InRepo { repo, number } => (None, Some(repo.as_str()), *number),
            RefTerm::Full(f) => (Some(f.owner.as_str()), Some(f.repo.as_str()), f.number),
        };
        let mut found = self.items.values().filter_map(|item| {
            let issue = self.issues.get(&item.spec.issue)?;
            (issue.spec.number == number && repo_matches(&issue.spec.repo, owner, name))
                .then(|| item.spec.issue.clone())
        });
        let first = found.next()?;
        found.next().is_none().then_some(first)
    }

    /// Workspace issues with a blocker that is open or unknown.
    fn blocked(&self) -> BTreeSet<IssueId> {
        self.issues
            .iter()
            .filter(|(_, i)| {
                i.spec.blocked_by.iter().any(|b| {
                    self.issues
                        .get(b)
                        .is_none_or(|bi| bi.spec.state == IssueState::Open)
                })
            })
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Issues that an open issue lists as a blocker.
    fn blocking(&self) -> BTreeSet<IssueId> {
        self.issues
            .values()
            .filter(|i| i.spec.state == IssueState::Open)
            .flat_map(|i| i.spec.blocked_by.iter().cloned())
            .collect()
    }
}
