//! The timeline's pure core (plan 10 §4): which issues show, nested by sub-issue and ordered by
//! date, the links drawn between them, and the scheduling graph a drag pushes through.
//!
//! [`TimelineView`](crate::views::timeline::TimelineView) draws what [`timeline`] returns with
//! metor-gpui's `Plan`. Everything here reads the replica with the pending overlay applied, so
//! an edit shows on the timeline as soon as it is made (D103).

use std::collections::{BTreeSet, HashMap, HashSet};

use chrono::{DateTime, Duration, NaiveDate, Utc};
use circular_client::{Pending, Replica};
use circular_types::meta::{LinkKind, MetaState};
use circular_types::query::Resolved;
use circular_types::schedule::{Graph, LinkEnd, LinkState, Task};
use circular_types::{IssueId, IssueRef, IssueState, OptionId, StatusCategory};

use crate::layout::{Display, Entry, entries, ordered_statuses};

/// What [`timeline`] reads.
pub struct Inputs<'a> {
    pub replica: &'a Replica,
    pub pending: &'a Pending,
    /// The query, resolved. `None` filters nothing.
    pub query: Option<&'a Resolved>,
    /// The search's hits: only these show.
    pub results: Option<&'a [IssueId]>,
    pub display: &'a Display,
    /// Fold keys, `issue:{id}`, of parents whose sub-issues are hidden.
    pub folded: &'a BTreeSet<String>,
    /// Now, for the window closed issues show within.
    pub now: DateTime<Utc>,
}

/// One row: an issue, at its depth in the tree.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub issue: IssueId,
    pub depth: u8,
    pub start: Option<NaiveDate>,
    pub target: Option<NaiveDate>,
    /// The span of the issue and every shown descendant, when it has shown sub-issues (D118):
    /// drawn as a bracket rather than a bar.
    pub summary: Option<(NaiveDate, NaiveDate)>,
    /// Whether its sub-issues are folded away.
    pub folded: bool,
    pub closed: bool,
    pub status: Option<OptionId>,
    pub category: StatusCategory,
}

impl Row {
    /// The days a bar covers: both dates, or a one-day bar on the one there is (gap-fill 1).
    pub fn days(&self) -> Option<(NaiveDate, NaiveDate)> {
        match (self.start, self.target) {
            (Some(s), Some(t)) => Some((s, t.max(s))),
            (Some(d), None) | (None, Some(d)) => Some((d, d)),
            (None, None) => None,
        }
    }

    /// Whether dragging may change its dates: open, with both dates, and no sub-issues shown
    /// (a parent's bracket isn't dragged, D118). Closed and one-date issues are fixed (D49).
    pub fn draggable(&self) -> bool {
        !self.closed && self.start.is_some() && self.target.is_some() && self.summary.is_none()
    }

    /// The key [`Inputs::folded`] holds while its sub-issues are hidden.
    pub fn fold_key(&self) -> String {
        Self::fold_key_for(&self.issue)
    }

    pub fn fold_key_for(issue: &IssueId) -> String {
        format!("issue:{issue}")
    }
}

/// A link drawn between two shown rows.
#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    pub predecessor: IssueId,
    pub successor: IssueId,
    pub kind: LinkKind,
    pub lag_days: i32,
    pub state: LinkState,
}

/// What the timeline shows, and the graph its edits push through.
#[derive(Clone, Debug, Default)]
pub struct Timeline {
    pub rows: Vec<Row>,
    pub links: Vec<Link>,
    /// Every issue in the Project, not only those shown, so a push reaches issues off the view.
    pub graph: Graph,
}

impl Timeline {
    pub fn row(&self, issue: &IssueId) -> Option<&Row> {
        self.rows.iter().find(|r| r.issue == *issue)
    }

    /// Whether `issue` is a row.
    pub fn shows(&self, issue: &IssueId) -> bool {
        self.rows.iter().any(|r| r.issue == *issue)
    }
}

/// The scheduler's view of an entry.
fn task(e: &Entry, closed: bool) -> Task {
    Task {
        id: e.id.clone(),
        start: e.item.start,
        target: e.item.target,
        closed,
        blocked_by: e.issue.blocked_by.clone(),
        predecessors: match &e.issue.meta {
            MetaState::Valid(meta) => meta.predecessors.clone(),
            _ => Vec::new(),
        },
    }
}

/// Every issue's references, current and former (D60), for resolving metadata links.
fn refs(replica: &Replica) -> HashMap<IssueRef, IssueId> {
    let mut out = HashMap::new();
    for (id, head) in &replica.issues {
        if let Some(repo) = replica.repos.get(&head.spec.repo) {
            let r = IssueRef { owner: repo.spec.owner.clone(), repo: repo.spec.name.clone(), number: head.spec.number };
            out.insert(r, id.clone());
        }
        for former in &head.spec.former_refs {
            out.entry(former.clone()).or_insert_with(|| id.clone());
        }
    }
    out
}

/// Builds the timeline (decision 4): open issues with a start or a target, and closed ones
/// that closed within the display's completed window when it shows closed issues, filtered by
/// the query. Each sits under its parent, which shows for its sake even when it has no dates
/// or doesn't match. Siblings are ordered by their first day, then their last, then key.
pub fn timeline(i: &Inputs) -> Timeline {
    let statuses: Vec<(String, StatusCategory)> =
        ordered_statuses(i.replica).into_iter().map(|(id, c, _)| (id, c)).collect();
    let since = i.display.completed.days().map(|d| i.now - Duration::days(d));
    let hits: Option<HashSet<&IssueId>> = i.results.map(|r| r.iter().collect());
    let all = entries(i.replica, i.pending);
    let closed_of = |e: &Entry| matches!(e.issue.state, IssueState::Closed { .. });

    let lookup = refs(i.replica);
    let graph = Graph::new(all.iter().map(|e| task(e, closed_of(e))), |r| lookup.get(r).cloned());

    let by_id: HashMap<&IssueId, &Entry> = all.iter().map(|e| (e.id, e)).collect();
    let dated = |e: &Entry| e.item.start.is_some() || e.item.target.is_some();
    let in_window = |e: &Entry| {
        if !closed_of(e) {
            return true;
        }
        i.display.show_closed && since.zip(e.issue.closed_at).is_none_or(|(since, at)| at >= since)
    };
    let matched: Vec<&IssueId> = all
        .iter()
        .filter(|e| dated(e) && in_window(e))
        .filter(|e| i.query.is_none_or(|q| q.matches(e.id, &e.issue, &e.item)))
        .filter(|e| hits.as_ref().is_none_or(|h| h.contains(e.id)))
        .map(|e| e.id)
        .collect();

    // The matched issues and their ancestors, as a tree.
    let mut shown: HashSet<&IssueId> = HashSet::new();
    let mut children: HashMap<Option<&IssueId>, Vec<&IssueId>> = HashMap::new();
    for &id in &matched {
        let mut at = id;
        while shown.insert(at) {
            let parent = by_id.get(at).and_then(|e| e.issue.parent.as_ref()).filter(|p| by_id.contains_key(p));
            children.entry(parent).or_default().push(at);
            match parent {
                Some(p) => at = p,
                None => break,
            }
        }
    }

    // Each issue's extent, its own dates and its descendants', for brackets and ordering.
    fn extent<'a>(
        id: &'a IssueId,
        by_id: &HashMap<&'a IssueId, &Entry<'a>>,
        children: &HashMap<Option<&'a IssueId>, Vec<&'a IssueId>>,
        memo: &mut HashMap<&'a IssueId, Option<(NaiveDate, NaiveDate)>>,
    ) -> Option<(NaiveDate, NaiveDate)> {
        if let Some(done) = memo.get(id) {
            return *done;
        }
        let own = by_id.get(id).and_then(|e| match (e.item.start, e.item.target) {
            (Some(s), Some(t)) => Some((s, t.max(s))),
            (Some(d), None) | (None, Some(d)) => Some((d, d)),
            (None, None) => None,
        });
        let mut span = own;
        for c in children.get(&Some(id)).into_iter().flatten() {
            if let Some((s, t)) = extent(c, by_id, children, memo) {
                span = Some(span.map_or((s, t), |(a, b)| (a.min(s), b.max(t))));
            }
        }
        memo.insert(id, span);
        span
    }
    let mut memo = HashMap::new();
    for &id in &shown {
        extent(id, &by_id, &children, &mut memo);
    }
    let number = |id: &IssueId| i.replica.issues.get(id).map_or(0, |h| h.spec.number);
    for list in children.values_mut() {
        list.sort_by_key(|id| {
            let span = memo.get(id).copied().flatten();
            (span.map(|s| s.0), span.map(|s| s.1), number(id), (*id).clone())
        });
        list.dedup();
    }

    let mut rows = Vec::with_capacity(shown.len());
    let mut stack: Vec<(&IssueId, u8)> = children.get(&None).into_iter().flatten().rev().map(|id| (*id, 0)).collect();
    while let Some((id, depth)) = stack.pop() {
        let Some(e) = by_id.get(id) else { continue };
        let kids = children.get(&Some(id));
        let has_kids = kids.is_some_and(|k| !k.is_empty());
        let folded = has_kids && i.folded.contains(&Row::fold_key_for(id));
        rows.push(Row {
            issue: id.clone(),
            depth,
            start: e.item.start,
            target: e.item.target,
            summary: if has_kids { memo.get(id).copied().flatten() } else { None },
            folded,
            closed: closed_of(e),
            status: e.item.status.clone(),
            category: e.category(&statuses),
        });
        if has_kids && !folded {
            for kid in kids.into_iter().flatten().rev() {
                stack.push((kid, depth.saturating_add(1)));
            }
        }
    }

    let on_rows: HashSet<&IssueId> = rows.iter().map(|r| &r.issue).collect();
    let links = graph
        .links()
        .filter_map(|l| {
            let LinkEnd::Task(p) = l.predecessor else { return None };
            (on_rows.contains(p) && on_rows.contains(l.successor)).then(|| Link {
                predecessor: p.clone(),
                successor: l.successor.clone(),
                kind: l.kind,
                lag_days: l.lag_days,
                state: l.state,
            })
        })
        .collect();
    Timeline { rows, links, graph }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::tests::{Issue_, issue, replica, t};

    struct Fixture {
        replica: Replica,
        pending: Pending,
        display: Display,
        folded: BTreeSet<String>,
    }

    impl Fixture {
        fn new(issues: Vec<Issue_>) -> Self {
            Self { replica: replica(&issues), pending: Pending::default(), display: Display::timeline(), folded: BTreeSet::new() }
        }

        fn timeline(&self) -> Timeline {
            timeline(&Inputs {
                replica: &self.replica,
                pending: &self.pending,
                query: None,
                results: None,
                display: &self.display,
                folded: &self.folded,
                now: t(23),
            })
        }

        /// Each row as `>>id`, depth by `>`, with `[a..b]` for a bracket.
        fn show(&self) -> Vec<String> {
            self.timeline()
                .rows
                .iter()
                .map(|r| {
                    let bracket = r.summary.map(|(a, b)| format!(" [{}..{}]", a.format("%d"), b.format("%d"))).unwrap_or_default();
                    format!("{}{}{bracket}", ">".repeat(r.depth as usize), r.issue)
                })
                .collect()
        }
    }

    fn dated(id: &'static str, start: &'static str, target: &'static str) -> Issue_ {
        Issue_ { start: Some(start), target: Some(target), ..issue(id, Some("todo"), "a1") }
    }

    #[test]
    fn dated_issues_show_by_start_under_their_parents() {
        let f = Fixture::new(vec![
            dated("late", "2026-12-20", "2026-12-22"),
            dated("early", "2026-12-02", "2026-12-04"),
            issue("undated", Some("todo"), "a1"),
            issue("p", Some("todo"), "a1"),
            Issue_ { parent: Some("p"), ..dated("c2", "2026-12-15", "2026-12-16") },
            Issue_ { parent: Some("p"), ..dated("c1", "2026-12-10", "2026-12-18") },
        ]);
        assert_eq!(f.show(), ["early", "p [10..18]", ">c1", ">c2", "late"]);
    }

    #[test]
    fn a_folded_parent_keeps_its_bracket() {
        let mut f = Fixture::new(vec![
            issue("p", Some("todo"), "a1"),
            Issue_ { parent: Some("p"), ..dated("c", "2026-12-10", "2026-12-11") },
        ]);
        f.folded.insert(Row::fold_key_for(&IssueId::from("p".to_owned())));
        assert_eq!(f.show(), ["p [10..11]"]);
        assert!(f.timeline().rows[0].folded);
    }

    #[test]
    fn closed_issues_show_within_the_window_when_asked() {
        let mut f = Fixture::new(vec![
            dated("open", "2026-12-01", "2026-12-02"),
            Issue_ { closed: Some(20), ..dated("closed", "2026-12-03", "2026-12-04") },
        ]);
        assert_eq!(f.show(), ["open", "closed"]);
        let row = f.timeline().rows[1].clone();
        assert!(row.closed && !row.draggable());
        f.display.show_closed = false;
        assert_eq!(f.show(), ["open"]);
    }

    #[test]
    fn links_between_shown_rows_carry_their_state() {
        let f = Fixture::new(vec![
            dated("a", "2026-12-01", "2026-12-05"),
            Issue_ { blocked_by: vec!["a"], ..dated("b", "2026-12-03", "2026-12-08") },
            Issue_ { blocked_by: vec!["a"], ..dated("c", "2026-12-09", "2026-12-10") },
            Issue_ { blocked_by: vec!["undated"], ..dated("d", "2026-12-09", "2026-12-10") },
            issue("undated", Some("todo"), "a1"),
        ]);
        let tl = f.timeline();
        let states: Vec<(String, LinkState)> =
            tl.links.iter().map(|l| (format!("{}>{}", l.predecessor, l.successor), l.state)).collect();
        assert_eq!(states.len(), 2);
        assert!(states.contains(&("a>b".into(), LinkState::Violated)));
        assert!(states.contains(&("a>c".into(), LinkState::Met)));
        // The graph holds the undated issue, so a push can reach issues off the view.
        assert!(tl.graph.contains(&IssueId::from("undated".to_owned())));
    }

    #[test]
    fn one_date_issues_draw_a_fixed_day() {
        let f = Fixture::new(vec![Issue_ { target: Some("2026-12-09"), ..issue("t", Some("todo"), "a1") }]);
        let row = f.timeline().rows[0].clone();
        let d: NaiveDate = "2026-12-09".parse().unwrap();
        assert_eq!(row.days(), Some((d, d)));
        assert!(!row.draggable());
    }
}
