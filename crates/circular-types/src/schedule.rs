//! The auto-scheduler (D17, D49, D116).
//!
//! A [`Graph`] holds every issue's dates and predecessor links as plain data, so the client's
//! replica and the server's store build the same graph and get the same answer. [`Graph::push`]
//! applies one [`Change`] and returns the moves it forces on successors, without writing
//! anything; the client shows them as a preview and the server runs the same push again before
//! it writes.
//!
//! Dates are inclusive calendar days (D20, D49). For predecessor `P`, successor `S` and lag `L`:
//!
//! | Kind | Constraint |
//! | --- | --- |
//! | FS | `S.start ≥ P.target + 1 + L` |
//! | SS | `S.start ≥ P.start + L` |
//! | FF | `S.target ≥ P.target + L` |
//! | SF | `S.target ≥ P.start + L` |
//!
//! Pushes only move issues forward and keep their duration. Closed issues and issues missing a
//! date are fixed: they are never moved, and a push stops at them. Links to issues outside the
//! graph are stubs (D39): they are kept for drawing but never constrain anything.

use std::collections::{HashMap, HashSet, VecDeque};

use chrono::{NaiveDate, TimeDelta};
use serde::{Deserialize, Serialize};

use crate::coded_diagnostic;
use crate::codes::Code;
use crate::ids::IssueId;
use crate::api::IssueHead;
use crate::issue::{IssueRef, IssueState};
use crate::meta::{LinkKind, Predecessor};
use crate::project::ProjectItem;
use crate::write::{IssuePatch, SetEdit};

/// One issue as the scheduler sees it.
///
/// The fields are the parts of an issue and its Project item that scheduling reads, so either
/// the replica or the store can fill them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Task {
    pub id: IssueId,
    /// The first day of work; a task missing it is fixed (D49).
    pub start: Option<NaiveDate>,
    /// The last day of work, included; a task missing it is fixed (D49).
    pub target: Option<NaiveDate>,
    /// Closed issues are fixed (D49): their dates still constrain successors, but they never
    /// move.
    pub closed: bool,
    /// The issue's native "blocked by" dependencies, each a finish-to-start link with no lag
    /// (D18).
    pub blocked_by: Vec<IssueId>,
    /// The predecessors of the issue's metadata block; empty unless the block is valid.
    pub predecessors: Vec<Predecessor>,
}

impl Task {
    /// The task for issue `id`, from its head and its Project item, as the replica and the
    /// store both hold them.
    pub fn new(id: IssueId, head: &IssueHead, item: &ProjectItem) -> Self {
        Self {
            id,
            start: item.start,
            target: item.target,
            closed: matches!(head.state, IssueState::Closed { .. }),
            blocked_by: head.blocked_by.clone(),
            predecessors: head
                .meta
                .meta()
                .map(|m| m.predecessors)
                .unwrap_or_default(),
        }
    }
}

/// A task's dates, both set. Both days are included (D49).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Span {
    /// The first day.
    pub start: NaiveDate,
    /// The last day, included.
    pub target: NaiveDate,
}

impl Span {
    /// The span moved `days` later, keeping its duration.
    fn shifted(self, days: i64) -> Self {
        Self {
            start: add_days(self.start, days),
            target: add_days(self.target, days),
        }
    }
}

/// An edit to push through the graph.
///
/// On the wire it is tagged by `type`: `dates`, `link` or `unlink`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Change {
    /// New dates for one issue.
    Dates {
        issue: IssueId,
        start: NaiveDate,
        target: NaiveDate,
    },
    /// A new link, or a new kind or lag for an existing one. It replaces every link the pair
    /// already has, since a pair carries one link in the editor.
    Link {
        successor: IssueId,
        predecessor: IssueId,
        kind: LinkKind,
        lag_days: i32,
    },
    /// Removes every link between the pair. Removing a constraint never moves anything.
    Unlink {
        successor: IssueId,
        predecessor: IssueId,
    },
}

impl Change {
    /// The issue the change is written to: the dated issue, or the link's successor, whose
    /// dependencies and metadata block hold its links (D18).
    pub fn issue(&self) -> &IssueId {
        match self {
            Self::Dates { issue, .. } => issue,
            Self::Link { successor, .. } | Self::Unlink { successor, .. } => successor,
        }
    }

    /// The edit that writes the change to [`Self::issue`], whose head is `head`.
    ///
    /// Dates set the Project's start and target. An FS link with no lag is a native "blocked
    /// by"; any other kind or lag is a metadata predecessor naming `predecessor_ref`, and
    /// writing either removes the other (D18). `resolve` matches the block's entries to the
    /// predecessor. An invalid block is left alone unless the link needs an entry; then the
    /// patch sets `predecessors` anyway, and validation refuses it (D40).
    ///
    /// Returns `None` when the link needs an entry and `predecessor_ref` is `None`. The patch is
    /// empty when the issue already holds the change.
    pub fn patch(
        &self,
        head: &IssueHead,
        predecessor_ref: Option<&IssueRef>,
        resolve: impl Fn(&IssueRef) -> Option<IssueId>,
    ) -> Option<IssuePatch> {
        let (predecessor, link) = match self {
            Self::Dates { start, target, .. } => {
                return Some(IssuePatch {
                    start: Some(Some(*start)),
                    target: Some(Some(*target)),
                    ..IssuePatch::default()
                });
            }
            Self::Link {
                predecessor,
                kind,
                lag_days,
                ..
            } => (predecessor, Some((*kind, *lag_days))),
            Self::Unlink { predecessor, .. } => (predecessor, None),
        };
        let native = link == Some((LinkKind::Fs, 0));
        let mut patch = IssuePatch::default();
        let blocked = head.blocked_by.contains(predecessor);
        if native && !blocked {
            patch.blocked_by = Some(SetEdit::Change {
                add: vec![predecessor.clone()],
                remove: Vec::new(),
            });
        } else if !native && blocked {
            patch.blocked_by = Some(SetEdit::Change {
                add: Vec::new(),
                remove: vec![predecessor.clone()],
            });
        }
        let entry = match link {
            Some((kind, lag_days)) if !native => Some(Predecessor {
                issue: predecessor_ref?.clone(),
                kind,
                lag_days,
            }),
            _ => None,
        };
        let names = |r: &IssueRef| {
            resolve(r).as_ref() == Some(predecessor)
                || predecessor_ref.is_some_and(|p| p.same_issue(r))
        };
        match head.meta.meta() {
            Some(meta) => {
                let mut preds: Vec<Predecessor> = meta
                    .predecessors
                    .iter()
                    .filter(|p| !names(&p.issue))
                    .cloned()
                    .collect();
                preds.extend(entry);
                if preds != meta.predecessors {
                    patch.predecessors = Some(preds);
                }
            }
            None => patch.predecessors = entry.map(|e| vec![e]),
        }
        Some(patch)
    }
}

impl Shift {
    /// The edit that writes the move: the Project's start and target.
    pub fn patch(&self) -> IssuePatch {
        IssuePatch {
            start: Some(Some(self.to.start)),
            target: Some(Some(self.to.target)),
            ..IssuePatch::default()
        }
    }
}

/// One issue a push moves.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Shift {
    pub issue: IssueId,
    /// The span before the push.
    pub from: Span,
    /// The span after it: later by the largest shortfall, with the same duration.
    pub to: Span,
}

/// Why a push left an issue it reached where it was.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Skip {
    /// The issue is closed (D49).
    Closed,
    /// The issue is missing its start or target date (D49).
    Undated,
    /// The issue isn't in the graph, such as one outside the Project (D39).
    Stub,
}

/// What a push would do. The `schedule_stale` error carries the server's as its details.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    /// Every issue that moves, each once with its final span, in topological order so writes
    /// land predecessors first. The changed issue's own new dates are not listed.
    pub shifts: Vec<Shift>,
    /// Fixed issues the push reached and couldn't move, in the order it reached them.
    pub skipped: Vec<(IssueId, Skip)>,
}

/// Whether a link's constraint holds, for drawing (plan 09 §6.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LinkState {
    /// The constraint holds, or a date it needs is missing.
    Met,
    /// The successor starts or finishes earlier than the link allows.
    Violated,
    /// The predecessor is outside the graph, so the link constrains nothing (D39).
    Stub,
}

/// The predecessor end of a [`Link`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkEnd<'a> {
    /// An issue in the graph.
    Task(&'a IssueId),
    /// An issue that resolved but isn't in the graph.
    Outside(&'a IssueId),
    /// A metadata reference that resolved to no issue.
    Unresolved(&'a IssueRef),
}

/// One link of the graph, as [`Graph::links`] yields it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Link<'a> {
    pub successor: &'a IssueId,
    pub predecessor: LinkEnd<'a>,
    pub kind: LinkKind,
    /// Days added to the constraint (D49); negative for a lead.
    pub lag_days: i32,
    /// Whether the constraint holds at the graph's dates.
    pub state: LinkState,
}

/// Why a push was refused.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ScheduleError {
    /// The new link would close a cycle. `path` runs along existing links from the successor to
    /// the predecessor; the new link would lead back to its start.
    #[error("the link would close a cycle through {} issues", path.len())]
    Cycle { path: Vec<IssueId> },
    /// The link's ends are the same issue.
    #[error("an issue can't be its own predecessor")]
    SelfLink,
}

coded_diagnostic!(ScheduleError, |e| match e {
    ScheduleError::Cycle { .. } => Code::ScheduleCycle,
    ScheduleError::SelfLink => Code::LinkSelf,
});

/// A link to a task in the graph, stored on its successor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Edge {
    from: usize,
    kind: LinkKind,
    lag: i32,
}

/// The far end of a stub link.
#[derive(Clone, Debug, PartialEq, Eq)]
enum StubEnd {
    Outside(IssueId),
    Unresolved(IssueRef),
}

#[derive(Clone, Debug)]
struct Node {
    id: IssueId,
    start: Option<NaiveDate>,
    target: Option<NaiveDate>,
    closed: bool,
    incoming: Vec<Edge>,
    /// Successor indexes, one per incoming edge they hold from this node.
    outgoing: Vec<usize>,
    stubs: Vec<(StubEnd, LinkKind, i32)>,
}

impl Node {
    /// Why this node can't move, if it can't.
    fn fixed(&self) -> Option<Skip> {
        if self.closed {
            return Some(Skip::Closed);
        }
        if self.start.is_none() || self.target.is_none() {
            return Some(Skip::Undated);
        }
        None
    }
}

/// The dependency graph of a workspace's issues.
///
/// Built once per replica or store change in O(tasks + links), then pushed any number of times;
/// a push costs O(reached issues + their links) and leaves the graph unchanged.
#[derive(Clone, Debug, Default)]
pub struct Graph {
    nodes: Vec<Node>,
    index: HashMap<IssueId, usize>,
}

/// A link changed by the push under way, overriding the graph's links for its pair.
#[derive(Clone, Copy)]
struct LinkEdit {
    successor: usize,
    predecessor: usize,
    kind: LinkKind,
    lag: i32,
}

impl Graph {
    /// Builds the graph from `tasks`, resolving metadata references with `resolve`.
    ///
    /// Each `blocked_by` entry is a finish-to-start link with no lag. A metadata FS entry for a
    /// pair that `blocked_by` also holds sets that link's lag rather than adding a second link
    /// (D18). A link whose predecessor isn't among `tasks`, or whose reference doesn't resolve,
    /// is a stub. Self links and repeated entries are dropped; the last lag given wins.
    pub fn new(
        tasks: impl IntoIterator<Item = Task>,
        resolve: impl Fn(&IssueRef) -> Option<IssueId>,
    ) -> Self {
        let tasks: Vec<Task> = tasks.into_iter().collect();
        let mut index = HashMap::with_capacity(tasks.len());
        for (i, t) in tasks.iter().enumerate() {
            index.insert(t.id.clone(), i);
        }

        let mut nodes: Vec<Node> = Vec::with_capacity(tasks.len());
        for task in tasks {
            // Links by resolved predecessor id, or by reference when it doesn't resolve.
            let mut links: Vec<(Result<IssueId, IssueRef>, LinkKind, i32)> = Vec::new();
            let mut put = |end: Result<IssueId, IssueRef>, kind: LinkKind, lag: i32| match links
                .iter_mut()
                .find(|(e, k, _)| *e == end && *k == kind)
            {
                Some(link) => link.2 = lag,
                None => links.push((end, kind, lag)),
            };
            for id in task.blocked_by {
                put(Ok(id), LinkKind::Fs, 0);
            }
            for p in task.predecessors {
                put(resolve(&p.issue).ok_or(p.issue), p.kind, p.lag_days);
            }

            let mut node = Node {
                id: task.id,
                start: task.start,
                target: task.target,
                closed: task.closed,
                incoming: Vec::new(),
                outgoing: Vec::new(),
                stubs: Vec::new(),
            };
            for (end, kind, lag) in links {
                match end {
                    Ok(id) if id == node.id => {}
                    Ok(id) => match index.get(&id) {
                        Some(&from) => node.incoming.push(Edge { from, kind, lag }),
                        None => node.stubs.push((StubEnd::Outside(id), kind, lag)),
                    },
                    Err(r) => node.stubs.push((StubEnd::Unresolved(r), kind, lag)),
                }
            }
            nodes.push(node);
        }

        for s in 0..nodes.len() {
            for e in 0..nodes[s].incoming.len() {
                let from = nodes[s].incoming[e].from;
                nodes[from].outgoing.push(s);
            }
        }
        Self { nodes, index }
    }

    /// Whether `issue` is a task in the graph.
    pub fn contains(&self, issue: &IssueId) -> bool {
        self.index.contains_key(issue)
    }

    /// The state of the links from `predecessor` to `successor`, or `None` when there are none.
    ///
    /// A pair with several links (such as a native FS link and an SS entry) is violated if any
    /// of them is.
    pub fn state(&self, successor: &IssueId, predecessor: &IssueId) -> Option<LinkState> {
        let node = &self.nodes[*self.index.get(successor)?];
        let Some(&p) = self.index.get(predecessor) else {
            return node
                .stubs
                .iter()
                .any(|(end, ..)| matches!(end, StubEnd::Outside(id) if id == predecessor))
                .then_some(LinkState::Stub);
        };
        let mut found = None;
        for e in node.incoming.iter().filter(|e| e.from == p) {
            match self.edge_state(e, node) {
                LinkState::Met => found = found.or(Some(LinkState::Met)),
                state => return Some(state),
            }
        }
        found
    }

    /// Every link in the graph, stubs included, grouped by successor.
    pub fn links(&self) -> impl Iterator<Item = Link<'_>> {
        self.nodes.iter().flat_map(move |node| {
            let tasks = node.incoming.iter().map(move |e| Link {
                successor: &node.id,
                predecessor: LinkEnd::Task(&self.nodes[e.from].id),
                kind: e.kind,
                lag_days: e.lag,
                state: self.edge_state(e, node),
            });
            let stubs = node.stubs.iter().map(move |(end, kind, lag)| Link {
                successor: &node.id,
                predecessor: match end {
                    StubEnd::Outside(id) => LinkEnd::Outside(id),
                    StubEnd::Unresolved(r) => LinkEnd::Unresolved(r),
                },
                kind: *kind,
                lag_days: *lag,
                state: LinkState::Stub,
            });
            tasks.chain(stubs)
        })
    }

    /// Works out the moves `change` forces, without changing the graph.
    ///
    /// The changed issue is taken at its new dates even when it is closed or undated, since the
    /// edit is the caller's own; its successors are then pushed from there. Its incoming links
    /// aren't enforced on it: a date edit that breaks them shows as a violated link. A new link
    /// that its dates break pushes its successor (D120), unless the successor is fixed. A change
    /// naming an issue that isn't in the graph moves nothing and lists that issue as a stub.
    ///
    /// # Errors
    ///
    /// A link whose ends are the same issue, or that would close a cycle.
    pub fn push(&self, change: &Change) -> Result<Outcome, ScheduleError> {
        let stub = |id: &IssueId| Outcome {
            shifts: Vec::new(),
            skipped: vec![(id.clone(), Skip::Stub)],
        };
        let mut spans = HashMap::new();
        let (from, edit) = match change {
            Change::Dates {
                issue,
                start,
                target,
            } => {
                let Some(&i) = self.index.get(issue) else {
                    return Ok(stub(issue));
                };
                spans.insert(
                    i,
                    Span {
                        start: *start,
                        target: *target,
                    },
                );
                (i, None)
            }
            Change::Link {
                successor,
                predecessor,
                kind,
                lag_days,
            } => {
                if successor == predecessor {
                    return Err(ScheduleError::SelfLink);
                }
                let Some(&s) = self.index.get(successor) else {
                    return Ok(stub(successor));
                };
                let Some(&p) = self.index.get(predecessor) else {
                    return Ok(stub(predecessor));
                };
                if let Some(path) = self.path(s, p) {
                    let path = path.into_iter().map(|i| self.nodes[i].id.clone()).collect();
                    return Err(ScheduleError::Cycle { path });
                }
                (
                    s,
                    Some(LinkEdit {
                        successor: s,
                        predecessor: p,
                        kind: *kind,
                        lag: *lag_days,
                    }),
                )
            }
            Change::Unlink { .. } => return Ok(Outcome::default()),
        };

        let order = self.order(from, edit);
        let mut changed: HashSet<usize> = HashSet::new();
        if edit.is_none() {
            changed.insert(from);
        }
        let mut outcome = Outcome::default();
        for v in order {
            if edit.is_none() && v == from {
                continue;
            }
            let link_target = edit.is_some() && v == from;
            if !link_target && !self.incoming(v, edit).any(|e| changed.contains(&e.from)) {
                continue;
            }
            let node = &self.nodes[v];
            if let Some(skip) = node.fixed() {
                outcome.skipped.push((node.id.clone(), skip));
                continue;
            }
            let (Some(start), Some(target)) = (node.start, node.target) else {
                continue;
            };
            let span = Span { start, target };
            let days = self
                .incoming(v, edit)
                .filter_map(|e| {
                    let (side, earliest) = self.earliest(e, &spans)?;
                    let current = match side {
                        Side::Start => span.start,
                        Side::Target => span.target,
                    };
                    Some(days_between(current, earliest))
                })
                .max()
                .unwrap_or(0);
            if days <= 0 {
                continue;
            }
            let to = span.shifted(days);
            spans.insert(v, to);
            changed.insert(v);
            outcome.shifts.push(Shift {
                issue: node.id.clone(),
                from: span,
                to,
            });
        }
        Ok(outcome)
    }

    /// The incoming edges of `v`, with `edit` replacing its pair's links.
    fn incoming(&self, v: usize, edit: Option<LinkEdit>) -> impl Iterator<Item = Edge> + '_ {
        let edit = edit.filter(|e| e.successor == v);
        let base = self.nodes[v].incoming.iter().copied();
        let base = base.filter(move |e| edit.is_none_or(|x| e.from != x.predecessor));
        base.chain(edit.map(|x| Edge {
            from: x.predecessor,
            kind: x.kind,
            lag: x.lag,
        }))
    }

    /// The successors of `u`, with `edit` replacing its pair's links.
    fn outgoing(&self, u: usize, edit: Option<LinkEdit>) -> impl Iterator<Item = usize> + '_ {
        let edit = edit.filter(|e| e.predecessor == u);
        let base = self.nodes[u].outgoing.iter().copied();
        let base = base.filter(move |&s| edit.is_none_or(|x| s != x.successor));
        base.chain(edit.map(|x| x.successor))
    }

    /// The issues a push from `from` can reach, in topological order, starting with `from`.
    ///
    /// The walk continues only through issues that can move. Links already in a cycle (made
    /// on GitHub, since Circular refuses them) are broken at the lowest-indexed waiting issue
    /// so the walk still ends.
    fn order(&self, from: usize, edit: Option<LinkEdit>) -> Vec<usize> {
        let expands = |u: usize| u == from || self.nodes[u].fixed().is_none();

        let mut reached = vec![from];
        let mut waiting: HashMap<usize, usize> = HashMap::new();
        let mut seen: HashSet<usize> = HashSet::from([from]);
        let mut i = 0;
        while i < reached.len() {
            let u = reached[i];
            i += 1;
            if !expands(u) {
                continue;
            }
            for s in self.outgoing(u, edit) {
                if s == from {
                    continue;
                }
                *waiting.entry(s).or_default() += 1;
                if seen.insert(s) {
                    reached.push(s);
                }
            }
        }

        let mut order = Vec::with_capacity(reached.len());
        let mut done: HashSet<usize> = HashSet::with_capacity(reached.len());
        let mut queue = VecDeque::from([from]);
        loop {
            while let Some(u) = queue.pop_front() {
                if !done.insert(u) {
                    continue;
                }
                order.push(u);
                if !expands(u) {
                    continue;
                }
                for s in self.outgoing(u, edit) {
                    let Some(n) = waiting.get_mut(&s) else {
                        continue;
                    };
                    *n = n.saturating_sub(1);
                    if *n == 0 && !done.contains(&s) {
                        queue.push_back(s);
                    }
                }
            }
            if order.len() == reached.len() {
                return order;
            }
            let stuck = reached.iter().copied().filter(|u| !done.contains(u)).min();
            queue.extend(stuck);
        }
    }

    /// A path of links from `from` to `to`, both included, if one exists.
    fn path(&self, from: usize, to: usize) -> Option<Vec<usize>> {
        let mut parent: HashMap<usize, usize> = HashMap::from([(from, from)]);
        let mut queue = VecDeque::from([from]);
        while let Some(u) = queue.pop_front() {
            if u == to {
                let mut path = vec![to];
                let mut v = to;
                while v != from {
                    v = parent[&v];
                    path.push(v);
                }
                path.reverse();
                return Some(path);
            }
            for &s in &self.nodes[u].outgoing {
                if let std::collections::hash_map::Entry::Vacant(e) = parent.entry(s) {
                    e.insert(u);
                    queue.push_back(s);
                }
            }
        }
        None
    }

    /// The side of its successor `e` constrains and the earliest day that side may fall on,
    /// with the predecessor at its span in `spans` if it has one there. `None` when the
    /// predecessor lacks the date the link needs.
    fn earliest(&self, e: Edge, spans: &HashMap<usize, Span>) -> Option<(Side, NaiveDate)> {
        let p = &self.nodes[e.from];
        let (start, target) = match spans.get(&e.from) {
            Some(span) => (Some(span.start), Some(span.target)),
            None => (p.start, p.target),
        };
        let lag = i64::from(e.lag);
        Some(match e.kind {
            LinkKind::Fs => (Side::Start, add_days(target?, 1 + lag)),
            LinkKind::Ss => (Side::Start, add_days(start?, lag)),
            LinkKind::Ff => (Side::Target, add_days(target?, lag)),
            LinkKind::Sf => (Side::Target, add_days(start?, lag)),
        })
    }

    /// Whether `e`, an incoming edge of `node`, holds at the graph's dates.
    fn edge_state(&self, e: &Edge, node: &Node) -> LinkState {
        let Some((side, earliest)) = self.earliest(*e, &HashMap::new()) else {
            return LinkState::Met;
        };
        let current = match side {
            Side::Start => node.start,
            Side::Target => node.target,
        };
        match current {
            Some(day) if day < earliest => LinkState::Violated,
            _ => LinkState::Met,
        }
    }
}

/// The date of a successor a link constrains.
#[derive(Clone, Copy)]
enum Side {
    Start,
    Target,
}

/// `date` moved by `days`, held at chrono's range ends rather than overflowing.
fn add_days(date: NaiveDate, days: i64) -> NaiveDate {
    TimeDelta::try_days(days)
        .and_then(|d| date.checked_add_signed(d))
        .unwrap_or(if days < 0 {
            NaiveDate::MIN
        } else {
            NaiveDate::MAX
        })
}

/// Days from `from` to `to`; negative when `to` is earlier.
fn days_between(from: NaiveDate, to: NaiveDate) -> i64 {
    to.signed_duration_since(from).num_days()
}
