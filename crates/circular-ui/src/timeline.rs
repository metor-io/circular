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
use circular_types::{Chart, IssueId, IssueRef, IssueState, OptionId, StatusCategory};

use crate::layout::{Display, Entry, entries_for, ordered_statuses};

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
    /// The chart shown, whose members and order replace the query's (plan 10 §3).
    pub chart: Option<&'a Chart>,
    /// Dates a drag or a waiting push would give, by issue. Rows sort and brackets span by
    /// them, so the order follows a bar as it is dragged; the rows' own dates stay as they are.
    pub proposed: Option<&'a HashMap<IssueId, (NaiveDate, NaiveDate)>>,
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
    /// On a chart, the first row of the Unscheduled section: members with no dates at all.
    pub unscheduled: Option<usize>,
}

impl Timeline {
    pub fn row(&self, issue: &IssueId) -> Option<&Row> {
        self.rows.iter().find(|r| r.issue == *issue)
    }

    /// Whether `row` is shown under `ancestor`: among the rows after it that are deeper.
    pub fn descends(&self, row: &IssueId, ancestor: &IssueId) -> bool {
        let Some(at) = self.rows.iter().position(|r| r.issue == *ancestor) else {
            return false;
        };
        let depth = self.rows[at].depth;
        self.rows[at + 1..].iter().take_while(|r| r.depth > depth).any(|r| r.issue == *row)
    }

    /// The shown parent of `row`: the nearest shallower row above it.
    pub fn parent_of(&self, row: &IssueId) -> Option<&IssueId> {
        let at = self.rows.iter().position(|r| r.issue == *row)?;
        let depth = self.rows[at].depth;
        self.rows[..at].iter().rev().find(|r| r.depth < depth).map(|r| &r.issue)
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

/// The issues the timeline can need, so the rest of a large Project is never looked at (plan 10
/// §7): the dated, the linked and what they link to, those with pending edits, the chart's
/// members, and every ancestor of these. An issue outside this set has no dates and no links, so
/// it neither shows nor moves in a push.
fn relevant<'a>(i: &Inputs<'a>, lookup: &HashMap<IssueRef, IssueId>) -> Vec<&'a IssueId> {
    let replica = i.replica;
    // Ids as the replica holds them, so the set borrows from it.
    let held = |id: &IssueId| replica.issues.get_key_value(id).map(|(k, _)| k);
    let mut keep: Vec<&'a IssueId> = Vec::new();
    for item in replica.items.values() {
        let s = &item.spec;
        if !s.archived && (s.start.is_some() || s.target.is_some() || i.pending.touches(&s.issue)) {
            keep.push(&s.issue);
        }
    }
    for (id, head) in &replica.issues {
        let predecessors = match &head.spec.meta {
            MetaState::Valid(meta) => meta.predecessors.as_slice(),
            _ => &[],
        };
        if head.spec.blocked_by.is_empty() && predecessors.is_empty() {
            continue;
        }
        keep.push(id);
        keep.extend(&head.spec.blocked_by);
        keep.extend(predecessors.iter().filter_map(|p| held(lookup.get(&p.issue)?)));
    }
    if let Some(chart) = i.chart {
        keep.extend(chart.rows.iter().filter_map(held));
    }
    keep.sort_unstable();
    keep.dedup();
    // A pending edit can link or reparent: what it names counts too. Then every ancestor.
    let mut more: Vec<&'a IssueId> = Vec::new();
    for &id in keep.iter().filter(|id| i.pending.touches(id)) {
        if let Some(view) = i.pending.view(replica, id) {
            more.extend(view.issue.blocked_by.iter().filter_map(held));
            more.extend(view.issue.parent.as_ref().and_then(held));
        }
    }
    for &id in keep.iter().chain(more.clone().iter()) {
        let mut at = id;
        while let Some(p) = replica.issues.get(at).and_then(|h| h.spec.parent.as_ref()) {
            if keep.binary_search(&p).is_ok() {
                break;
            }
            more.push(p);
            at = p;
        }
    }
    keep.extend(more);
    keep.sort_unstable();
    keep.dedup();
    keep
}

/// Each parent's shown children, in display order; `None` holds the top level.
type Children<'a> = HashMap<Option<&'a IssueId>, Vec<&'a IssueId>>;

/// An issue's extent: its own dates and every shown descendant's, for brackets and ordering.
fn extent<'a>(
    id: &'a IssueId,
    by_id: &HashMap<&'a IssueId, &Entry<'a>>,
    children: &Children<'a>,
    memo: &mut HashMap<&'a IssueId, Option<(NaiveDate, NaiveDate)>>,
    proposed: Option<&HashMap<IssueId, (NaiveDate, NaiveDate)>>,
) -> Option<(NaiveDate, NaiveDate)> {
    if let Some(done) = memo.get(id) {
        return *done;
    }
    // Marked first, so a loop in the data ends rather than recursing forever.
    memo.insert(id, None);
    let own = proposed.and_then(|p| p.get(id).copied()).or_else(|| by_id.get(id).and_then(|e| match (e.item.start, e.item.target) {
        (Some(s), Some(t)) => Some((s, t.max(s))),
        (Some(d), None) | (None, Some(d)) => Some((d, d)),
        (None, None) => None,
    }));
    let mut span = own;
    for c in children.get(&Some(id)).into_iter().flatten() {
        if let Some((s, t)) = extent(c, by_id, children, memo, proposed) {
            span = Some(span.map_or((s, t), |(a, b)| (a.min(s), b.max(t))));
        }
    }
    memo.insert(id, span);
    span
}

/// The rows for `roots` and their unfolded descendants, depth first.
fn emit<'a>(
    roots: &[&'a IssueId],
    children: &Children<'a>,
    by_id: &HashMap<&'a IssueId, &Entry<'a>>,
    memo: &HashMap<&'a IssueId, Option<(NaiveDate, NaiveDate)>>,
    folded: &BTreeSet<String>,
    statuses: &[(String, StatusCategory)],
) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut seen: HashSet<&IssueId> = HashSet::new();
    let mut stack: Vec<(&IssueId, u8)> = roots.iter().rev().map(|id| (*id, 0)).collect();
    while let Some((id, depth)) = stack.pop() {
        let Some(e) = by_id.get(id) else { continue };
        if !seen.insert(id) {
            continue;
        }
        let kids = children.get(&Some(id));
        let has_kids = kids.is_some_and(|k| !k.is_empty());
        let is_folded = has_kids && folded.contains(&Row::fold_key_for(id));
        rows.push(Row {
            issue: id.clone(),
            depth,
            start: e.item.start,
            target: e.item.target,
            summary: if has_kids { memo.get(id).copied().flatten() } else { None },
            folded: is_folded,
            closed: matches!(e.issue.state, IssueState::Closed { .. }),
            status: e.item.status.clone(),
            category: e.category(statuses),
        });
        if has_kids && !is_folded {
            for kid in kids.into_iter().flatten().rev() {
                stack.push((kid, depth.saturating_add(1)));
            }
        }
    }
    rows
}

/// A chart's rows (plan 10 §3.3): its members in the chart's order, each under its parent when
/// the parent is a member too. Trees with no dates at all sit under Unscheduled, whose first
/// row the second value gives.
fn chart_rows<'a>(
    i: &Inputs<'a>,
    chart: &'a Chart,
    by_id: &HashMap<&'a IssueId, &Entry<'a>>,
    statuses: &[(String, StatusCategory)],
) -> (Vec<Row>, Option<usize>) {
    let closed = |id: &IssueId| by_id.get(id).is_some_and(|e| matches!(e.issue.state, IssueState::Closed { .. }));
    let mut members: Vec<&IssueId> = Vec::new();
    for id in &chart.rows {
        // Members that left the Project are skipped, not dropped (plan 10 §3.2).
        if by_id.contains_key(id) && (i.display.show_closed || !closed(id)) && !members.contains(&id) {
            members.push(id);
        }
    }
    let on: HashSet<&IssueId> = members.iter().copied().collect();
    let mut children: Children = HashMap::new();
    for &id in &members {
        let parent = by_id.get(id).and_then(|e| e.issue.parent.as_ref()).filter(|p| on.contains(p));
        children.entry(parent).or_default().push(id);
    }
    let mut memo = HashMap::new();
    for &id in &members {
        extent(id, by_id, &children, &mut memo, i.proposed);
    }
    let roots = children.get(&None).cloned().unwrap_or_default();
    let (dated, undated): (Vec<&IssueId>, Vec<&IssueId>) =
        roots.into_iter().partition(|id| memo.get(id).copied().flatten().is_some());
    let mut rows = emit(&dated, &children, by_id, &memo, i.folded, statuses);
    let unscheduled = (!undated.is_empty()).then_some(rows.len());
    rows.extend(emit(&undated, &children, by_id, &memo, i.folded, statuses));
    (rows, unscheduled)
}

/// Builds the timeline (decision 4): open issues with a start or a target, and closed ones
/// that closed within the display's completed window when it shows closed issues, filtered by
/// the query. Each sits under its parent, which shows for its sake even when it has no dates
/// or doesn't match. Siblings are ordered by their first day, then their last, then key.
///
/// On a chart, its members show instead, in its order ([`chart_rows`]).
pub fn timeline(i: &Inputs) -> Timeline {
    let statuses: Vec<(String, StatusCategory)> =
        ordered_statuses(i.replica).into_iter().map(|(id, c, _)| (id, c)).collect();
    let lookup = refs(i.replica);
    let keep = relevant(i, &lookup);
    let all = entries_for(i.replica, i.pending, keep);
    let closed_of = |e: &Entry| matches!(e.issue.state, IssueState::Closed { .. });

    let graph = Graph::new(all.iter().map(|e| task(e, closed_of(e))), |r| lookup.get(r).cloned());
    let by_id: HashMap<&IssueId, &Entry> = all.iter().map(|e| (e.id, e)).collect();

    let (rows, unscheduled) = match i.chart {
        Some(chart) => chart_rows(i, chart, &by_id, &statuses),
        None => (workspace_rows(i, &all, &by_id, &statuses), None),
    };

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
    Timeline { rows, links, graph, unscheduled }
}

/// The workspace timeline's rows: the matched issues and their ancestors, siblings by date.
fn workspace_rows<'a>(
    i: &Inputs,
    all: &'a [Entry<'a>],
    by_id: &HashMap<&'a IssueId, &'a Entry<'a>>,
    statuses: &[(String, StatusCategory)],
) -> Vec<Row> {
    let since = i.display.completed.days().map(|d| i.now - Duration::days(d));
    let hits: Option<HashSet<&IssueId>> = i.results.map(|r| r.iter().collect());
    let dated = |e: &Entry| e.item.start.is_some() || e.item.target.is_some();
    let in_window = |e: &Entry| {
        if !matches!(e.issue.state, IssueState::Closed { .. }) {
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
    let mut shown: HashSet<&IssueId> = HashSet::new();
    let mut children: Children = HashMap::new();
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
    let mut memo = HashMap::new();
    for &id in &shown {
        extent(id, by_id, &children, &mut memo, i.proposed);
    }
    let number = |id: &IssueId| i.replica.issues.get(id).map_or(0, |h| h.spec.number);
    for list in children.values_mut() {
        list.sort_by_cached_key(|id| {
            let span = memo.get(id).copied().flatten();
            (span.map(|s| s.0), span.map(|s| s.1), number(id), *id)
        });
        list.dedup();
    }
    let roots = children.get(&None).cloned().unwrap_or_default();
    emit(&roots, &children, by_id, &memo, i.folded, statuses)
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
        chart: Option<Chart>,
        proposed: HashMap<IssueId, (NaiveDate, NaiveDate)>,
    }

    impl Fixture {
        fn new(issues: Vec<Issue_>) -> Self {
            Self { replica: replica(&issues), pending: Pending::default(), display: Display::timeline(), folded: BTreeSet::new(), chart: None, proposed: HashMap::new() }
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
                chart: self.chart.as_ref(),
                proposed: Some(&self.proposed),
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
    fn rows_sort_by_proposed_dates_but_keep_their_own() {
        let mut f = Fixture::new(vec![
            dated("a", "2026-12-02", "2026-12-04"),
            dated("b", "2026-12-06", "2026-12-08"),
            issue("p", Some("todo"), "a1"),
            Issue_ { parent: Some("p"), ..dated("c", "2026-12-03", "2026-12-05") },
        ]);
        assert_eq!(f.show(), ["a", "p [03..05]", ">c", "b"]);
        let day = |s: &str| NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap();
        f.proposed.insert(IssueId::from("a".to_owned()), (day("2026-12-10"), day("2026-12-12")));
        f.proposed.insert(IssueId::from("c".to_owned()), (day("2026-12-09"), day("2026-12-09")));
        assert_eq!(f.show(), ["b", "p [09..09]", ">c", "a"]);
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

    #[test]
    fn a_chart_shows_its_members_in_its_order_with_unscheduled_last() {
        let id = |s: &str| IssueId::from(s.to_owned());
        let mut f = Fixture::new(vec![
            dated("a", "2026-12-20", "2026-12-22"),
            dated("b", "2026-12-02", "2026-12-04"),
            issue("p", Some("todo"), "a1"),
            Issue_ { parent: Some("p"), ..dated("c", "2026-12-10", "2026-12-11") },
            Issue_ { parent: Some("p"), ..issue("d", Some("todo"), "a1") },
            issue("u", Some("todo"), "a1"),
            dated("off", "2026-12-01", "2026-12-02"),
        ]);
        f.chart = Some(Chart {
            workspace: f.replica.workspace.as_ref().unwrap().id.clone(),
            name: "Plan".into(),
            rows: ["u", "a", "d", "p", "b", "c", "gone"].map(id).to_vec(),
        });
        // The chart's order, not the dates'; children under a member parent; an undated
        // child stays in its tree; the undated root goes last; a non-member and an unknown
        // member don't show.
        assert_eq!(f.show(), ["a", "p [10..11]", ">d", ">c", "b", "u"]);
        assert_eq!(f.timeline().unscheduled, Some(5));
    }

    /// Plan 10 §7's measurement: the timeline on a 50,000-item Project with 5,000 dated issues and
    /// 5,000 links, under 10 ms natively. Run with `--release --run-ignored only`.
    #[test]
    #[ignore = "a timing, not a check"]
    fn timeline_at_fifty_thousand_items() {
        let id = |n: usize| -> &'static str { Box::leak(format!("I{n:05}").into_boxed_str()) };
        let day = |n: usize| -> &'static str { Box::leak(format!("2026-{:02}-{:02}", n % 12 + 1, n % 28 + 1).into_boxed_str()) };
        let issues: Vec<Issue_> = (0..50_000)
            .map(|n| {
                let dated = n % 10 == 0;
                Issue_ {
                    start: dated.then(|| day(n)),
                    target: dated.then(|| day(n + 3)),
                    // Each dated issue after the first follows the previous one.
                    blocked_by: if dated && n >= 10 { vec![id(n - 10)] } else { Vec::new() },
                    parent: (n % 100 == 50).then(|| id(n - 50)),
                    ..issue(id(n), Some("todo"), "a1")
                }
            })
            .collect();
        let f = Fixture::new(issues);
        let tl = f.timeline();
        assert_eq!(tl.links.len(), 4_999);
        let start = std::time::Instant::now();
        for _ in 0..5 {
            drop(f.timeline());
        }
        println!("timeline: {:.1} ms", start.elapsed().as_secs_f64() * 1000.0 / 5.0);
        let first = tl.rows[0].issue.clone();
        let (s, e) = tl.rows[0].days().unwrap();
        let change = circular_types::schedule::Change::Dates { issue: first, start: s + Duration::days(400), target: e + Duration::days(400) };
        let start = std::time::Instant::now();
        let outcome = tl.graph.push(&change).unwrap();
        println!("push down a 5,000 chain: {:.1} ms, {} moves", start.elapsed().as_secs_f64() * 1000.0, outcome.shifts.len());
    }
}
