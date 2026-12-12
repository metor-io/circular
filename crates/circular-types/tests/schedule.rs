//! The auto-scheduler's rules (plan 10 §2, D49).

use std::collections::{HashMap, HashSet};

use chrono::NaiveDate;
use circular_types::schedule::{
    Change, Graph, LinkEnd, LinkState, Outcome, ScheduleError, Shift, Skip, Span, Task,
};
use circular_types::{Code, Coded, IssueId, IssueRef, LinkKind, Predecessor};
use proptest::prelude::*;

fn id(n: usize) -> IssueId {
    IssueId::new(format!("I_{n}")).unwrap()
}

/// Day `n` of a fixed month-long-enough calendar.
fn day(n: i64) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 1, 1).unwrap() + chrono::TimeDelta::days(n)
}

fn issue_ref(n: usize) -> IssueRef {
    IssueRef {
        owner: "o".into(),
        repo: "r".into(),
        number: n as u64,
    }
}

/// Resolves `o/r#n` to `I_n`, except numbers from 900 up, which resolve to nothing.
fn resolve(r: &IssueRef) -> Option<IssueId> {
    (r.number < 900).then(|| id(r.number as usize))
}

fn task(n: usize, start: i64, target: i64) -> Task {
    Task {
        id: id(n),
        start: Some(day(start)),
        target: Some(day(target)),
        closed: false,
        blocked_by: Vec::new(),
        predecessors: Vec::new(),
    }
}

fn after(mut t: Task, p: usize, kind: LinkKind, lag_days: i32) -> Task {
    t.predecessors.push(Predecessor {
        issue: issue_ref(p),
        kind,
        lag_days,
    });
    t
}

fn blocked(mut t: Task, p: usize) -> Task {
    t.blocked_by.push(id(p));
    t
}

fn dates(n: usize, start: i64, target: i64) -> Change {
    Change::Dates {
        issue: id(n),
        start: day(start),
        target: day(target),
    }
}

fn span(start: i64, target: i64) -> Span {
    Span {
        start: day(start),
        target: day(target),
    }
}

fn shift(n: usize, from: (i64, i64), to: (i64, i64)) -> Shift {
    Shift {
        issue: id(n),
        from: span(from.0, from.1),
        to: span(to.0, to.1),
    }
}

fn push(tasks: Vec<Task>, change: Change) -> Outcome {
    Graph::new(tasks, resolve).push(&change).unwrap()
}

#[test]
fn fs_with_lag_and_lead() {
    // P is days 0–4; S, days 5–7, starts the day after P ends with no lag.
    let base = |lag| vec![task(0, 0, 4), after(task(1, 5, 7), 0, LinkKind::Fs, lag)];
    // P ends on day 6: S must start on day 7 + 2.
    let out = push(base(2), dates(0, 2, 6));
    assert_eq!(out.shifts, vec![shift(1, (5, 7), (9, 11))]);
    // A lead of 1 lets S start on day 6, the day P ends.
    let out = push(base(-1), dates(0, 2, 6));
    assert_eq!(out.shifts, vec![shift(1, (5, 7), (6, 8))]);
}

#[test]
fn ss_with_lag_and_lead() {
    let base = |lag| vec![task(0, 0, 4), after(task(1, 3, 5), 0, LinkKind::Ss, lag)];
    let out = push(base(3), dates(0, 2, 6));
    assert_eq!(out.shifts, vec![shift(1, (3, 5), (5, 7))]);
    let out = push(base(-2), dates(0, 6, 8));
    assert_eq!(out.shifts, vec![shift(1, (3, 5), (4, 6))]);
}

#[test]
fn ff_with_lag_and_lead() {
    let base = |lag| vec![task(0, 0, 4), after(task(1, 2, 6), 0, LinkKind::Ff, lag)];
    let out = push(base(2), dates(0, 0, 6));
    assert_eq!(out.shifts, vec![shift(1, (2, 6), (4, 8))]);
    let out = push(base(-1), dates(0, 0, 9));
    assert_eq!(out.shifts, vec![shift(1, (2, 6), (4, 8))]);
}

#[test]
fn sf_with_lag_and_lead() {
    let base = |lag| vec![task(0, 0, 4), after(task(1, 0, 3), 0, LinkKind::Sf, lag)];
    let out = push(base(1), dates(0, 5, 9));
    assert_eq!(out.shifts, vec![shift(1, (0, 3), (3, 6))]);
    let out = push(base(-2), dates(0, 7, 9));
    assert_eq!(out.shifts, vec![shift(1, (0, 3), (2, 5))]);
}

#[test]
fn chain_in_topological_order() {
    // Listed out of order on purpose: shifts follow the links, not the input.
    let tasks = vec![
        blocked(task(2, 10, 12), 1),
        blocked(task(1, 5, 9), 0),
        task(0, 0, 4),
        blocked(task(3, 13, 13), 2),
    ];
    let out = push(tasks, dates(0, 3, 7));
    assert_eq!(
        out.shifts,
        vec![
            shift(1, (5, 9), (8, 12)),
            shift(2, (10, 12), (13, 15)),
            shift(3, (13, 13), (16, 16))
        ]
    );
    assert!(out.skipped.is_empty());
}

#[test]
fn diamond_takes_the_largest_shortfall() {
    // 0 → 1 → 3 and 0 → 2 → 3; 2 is longer, so it sets 3's start.
    let tasks = vec![
        task(0, 0, 1),
        blocked(task(1, 2, 3), 0),
        blocked(task(2, 2, 8), 0),
        blocked(blocked(task(3, 9, 10), 1), 2),
    ];
    let out = push(tasks, dates(0, 2, 3));
    assert_eq!(
        out.shifts,
        vec![
            shift(1, (2, 3), (4, 5)),
            shift(2, (2, 8), (4, 10)),
            shift(3, (9, 10), (11, 12))
        ]
    );
}

#[test]
fn nothing_moves_earlier() {
    // S already starts well after P; moving P later but not past S leaves S alone.
    let tasks = vec![
        task(0, 0, 4),
        blocked(task(1, 20, 25), 0),
        blocked(task(2, 26, 27), 1),
    ];
    let out = push(tasks.clone(), dates(0, 5, 10));
    assert_eq!(out, Outcome::default());
    // Pulling P earlier pulls nothing.
    let out = push(tasks, dates(0, -10, -5));
    assert_eq!(out, Outcome::default());
}

#[test]
fn durations_kept() {
    let tasks = vec![task(0, 0, 0), blocked(task(1, 1, 30), 0)];
    let out = push(tasks, dates(0, 0, 5));
    let s = &out.shifts[0];
    assert_eq!(s.to.target - s.to.start, s.from.target - s.from.start);
    assert_eq!(s.to.start, day(6));
}

#[test]
fn fixed_nodes_skipped_and_not_propagated_through() {
    let mut closed = blocked(task(1, 5, 6), 0);
    closed.closed = true;
    let mut undated = blocked(task(2, 5, 6), 0);
    undated.target = None;
    let tasks = vec![
        task(0, 0, 4),
        closed,
        undated,
        blocked(task(3, 7, 8), 1),
        blocked(task(4, 7, 8), 2),
        blocked(task(5, 5, 6), 0),
    ];
    let out = push(tasks, dates(0, 0, 10));
    assert_eq!(out.shifts, vec![shift(5, (5, 6), (11, 12))]);
    assert_eq!(
        out.skipped,
        vec![(id(1), Skip::Closed), (id(2), Skip::Undated)]
    );
}

#[test]
fn stubs_never_constrain() {
    // 7 isn't a task; 901 doesn't resolve.
    let t = after(
        after(blocked(task(1, 0, 1), 7), 901, LinkKind::Ss, 0),
        0,
        LinkKind::Fs,
        3,
    );
    let graph = Graph::new(vec![task(0, 0, 4), t], resolve);
    let links: Vec<_> = graph.links().collect();
    assert_eq!(links.len(), 3);
    assert_eq!(graph.state(&id(1), &id(7)), Some(LinkState::Stub));
    assert_eq!(graph.state(&id(1), &id(0)), Some(LinkState::Violated));
    assert!(links.iter().any(
        |l| l.predecessor == LinkEnd::Unresolved(&issue_ref(901)) && l.state == LinkState::Stub
    ));
    assert!(
        links
            .iter()
            .any(|l| l.predecessor == LinkEnd::Outside(&id(7)))
    );

    // Dates on, or a link to, an issue outside the graph move nothing.
    let out = graph.push(&dates(7, 50, 60)).unwrap();
    assert_eq!(out.skipped, vec![(id(7), Skip::Stub)]);
    let link = Change::Link {
        successor: id(1),
        predecessor: id(8),
        kind: LinkKind::Fs,
        lag_days: 0,
    };
    let out = graph.push(&link).unwrap();
    assert_eq!(
        out,
        Outcome {
            shifts: vec![],
            skipped: vec![(id(8), Skip::Stub)]
        }
    );
}

#[test]
fn cycle_refused_with_path() {
    let tasks = vec![
        task(0, 0, 1),
        blocked(task(1, 2, 3), 0),
        blocked(task(2, 4, 5), 1),
    ];
    let graph = Graph::new(tasks, resolve);
    let link = Change::Link {
        successor: id(0),
        predecessor: id(2),
        kind: LinkKind::Ss,
        lag_days: 0,
    };
    let err = graph.push(&link).unwrap_err();
    assert_eq!(
        err,
        ScheduleError::Cycle {
            path: vec![id(0), id(1), id(2)]
        }
    );
    assert_eq!(err.code(), Code::ScheduleCycle);
    assert_eq!(
        err.to_string(),
        "the link would close a cycle through 3 issues"
    );
}

#[test]
fn self_link_refused() {
    let graph = Graph::new(vec![task(0, 0, 1)], resolve);
    let link = Change::Link {
        successor: id(0),
        predecessor: id(0),
        kind: LinkKind::Fs,
        lag_days: 1,
    };
    let err = graph.push(&link).unwrap_err();
    assert_eq!(err, ScheduleError::SelfLink);
    assert_eq!(err.code(), Code::LinkSelf);
}

#[test]
fn fs_entry_sets_the_native_links_lag() {
    let s = after(blocked(task(1, 5, 6), 0), 0, LinkKind::Fs, 4);
    let graph = Graph::new(vec![task(0, 0, 4), s], resolve);
    let links: Vec<_> = graph.links().collect();
    assert_eq!(links.len(), 1, "one edge, not two");
    assert_eq!(links[0].lag_days, 4);
    assert_eq!(links[0].state, LinkState::Violated);
    let out = graph.push(&dates(0, 0, 5)).unwrap();
    assert_eq!(out.shifts, vec![shift(1, (5, 6), (10, 11))]);
}

#[test]
fn new_link_pushes_its_successor() {
    let tasks = vec![task(0, 0, 4), task(1, 2, 3), blocked(task(2, 4, 4), 1)];
    let graph = Graph::new(tasks, resolve);
    let link = Change::Link {
        successor: id(1),
        predecessor: id(0),
        kind: LinkKind::Fs,
        lag_days: 0,
    };
    let out = graph.push(&link).unwrap();
    assert_eq!(
        out.shifts,
        vec![shift(1, (2, 3), (5, 6)), shift(2, (4, 4), (7, 7))]
    );
    // A changed kind replaces the pair's link: SS with lag 1 needs only day 1.
    let s = blocked(task(1, 5, 6), 0);
    let graph = Graph::new(vec![task(0, 0, 4), s], resolve);
    let link = Change::Link {
        successor: id(1),
        predecessor: id(0),
        kind: LinkKind::Ss,
        lag_days: 1,
    };
    assert_eq!(graph.push(&link).unwrap(), Outcome::default());
}

#[test]
fn unlink_shifts_nothing() {
    let tasks = vec![task(0, 0, 9), blocked(task(1, 2, 3), 0)];
    let graph = Graph::new(tasks, resolve);
    let unlink = Change::Unlink {
        successor: id(1),
        predecessor: id(0),
    };
    assert_eq!(graph.push(&unlink).unwrap(), Outcome::default());
}

#[test]
fn closed_issue_edit_still_pushes() {
    // The edit is the caller's own, so its successors are pushed from the new dates.
    let mut p = task(0, 0, 4);
    p.closed = true;
    let out = push(vec![p, blocked(task(1, 5, 6), 0)], dates(0, 0, 6));
    assert_eq!(out.shifts, vec![shift(1, (5, 6), (7, 8))]);
}

#[test]
fn existing_cycles_still_end() {
    // A cycle made on GitHub: the push must finish.
    let tasks = vec![
        blocked(task(0, 0, 1), 2),
        blocked(task(1, 2, 3), 0),
        blocked(task(2, 4, 5), 1),
    ];
    let out = push(tasks, dates(1, 3, 4));
    assert_eq!(out.shifts.first(), Some(&shift(2, (4, 5), (5, 6))));
}

/// A random DAG: edges only run from lower to higher indexes.
#[derive(Debug, Clone)]
struct Case {
    tasks: Vec<Task>,
    change: Change,
}

const KINDS: [LinkKind; 4] = [LinkKind::Fs, LinkKind::Ss, LinkKind::Ff, LinkKind::Sf];

fn case() -> impl Strategy<Value = Case> {
    (2usize..14).prop_flat_map(|n| {
        let nodes = proptest::collection::vec((0i64..30, 0i64..8, 0u8..10), n);
        let links =
            proptest::collection::vec((0..n, 0..n, 0usize..4, -4i32..5, any::<bool>()), 0..n * 2);
        let change = (
            0..n,
            0..n,
            0i64..40,
            0i64..8,
            0usize..4,
            -4i32..5,
            any::<bool>(),
        );
        (nodes, links, change).prop_map(move |(nodes, links, change)| {
            let mut tasks: Vec<Task> = nodes
                .iter()
                .enumerate()
                .map(|(i, &(start, len, kind))| {
                    let mut t = task(i, start, start + len);
                    t.closed = kind == 0;
                    if kind == 1 {
                        t.start = None;
                    }
                    t
                })
                .collect();
            for (a, b, k, lag, native) in links {
                let (p, s) = (a.min(b), a.max(b));
                if p == s {
                    continue;
                }
                if native {
                    tasks[s].blocked_by.push(id(p));
                } else {
                    tasks[s].predecessors.push(Predecessor {
                        issue: issue_ref(p),
                        kind: KINDS[k],
                        lag_days: lag,
                    });
                }
            }
            let (a, b, start, len, k, lag, link) = change;
            let change = if link && a != b {
                Change::Link {
                    successor: id(b),
                    predecessor: id(a),
                    kind: KINDS[k],
                    lag_days: lag,
                }
            } else {
                Change::Dates {
                    issue: id(a),
                    start: day(start),
                    target: day(start + len),
                }
            };
            Case { tasks, change }
        })
    })
}

/// The earliest day a link allows its successor's constrained side, and whether that side is
/// the start; written out independently of the scheduler.
fn needs(
    kind: LinkKind,
    lag: i64,
    start: Option<NaiveDate>,
    target: Option<NaiveDate>,
) -> Option<(bool, NaiveDate)> {
    let at = |d: NaiveDate, n: i64| d + chrono::TimeDelta::days(n);
    Some(match kind {
        LinkKind::Fs => (true, at(target?, 1 + lag)),
        LinkKind::Ss => (true, at(start?, lag)),
        LinkKind::Ff => (false, at(target?, lag)),
        LinkKind::Sf => (false, at(start?, lag)),
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]

    #[test]
    fn push_leaves_no_violations_on_moved_paths(case in case()) {
        let graph = Graph::new(case.tasks.clone(), resolve);
        let out = match graph.push(&case.change) {
            Ok(out) => out,
            Err(ScheduleError::Cycle { path }) => {
                // Only a link from a later to an earlier index can close a cycle; the path
                // must follow real links from its successor to its predecessor.
                let Change::Link { successor, predecessor, .. } = &case.change else { panic!() };
                prop_assert_eq!(path.first(), Some(successor));
                prop_assert_eq!(path.last(), Some(predecessor));
                for w in path.windows(2) {
                    prop_assert!(graph.links().any(|l| l.successor == &w[1]
                        && l.predecessor == LinkEnd::Task(&w[0])));
                }
                return Ok(());
            }
            Err(e) => panic!("{e}"),
        };

        // Each task's dates after the push, and the links after it.
        let mut spans: HashMap<IssueId, (Option<NaiveDate>, Option<NaiveDate>)> =
            case.tasks.iter().map(|t| (t.id.clone(), (t.start, t.target))).collect();
        let mut links: Vec<(IssueId, IssueId, LinkKind, i64)> = graph
            .links()
            .filter_map(|l| match l.predecessor {
                LinkEnd::Task(p) => Some((l.successor.clone(), p.clone(), l.kind, i64::from(l.lag_days))),
                _ => None,
            })
            .collect();
        let mut changed: HashSet<IssueId> = HashSet::new();
        match &case.change {
            Change::Dates { issue, start, target } => {
                spans.insert(issue.clone(), (Some(*start), Some(*target)));
                changed.insert(issue.clone());
            }
            Change::Link { successor, predecessor, kind, lag_days } => {
                links.retain(|(s, p, ..)| !(s == successor && p == predecessor));
                links.push((successor.clone(), predecessor.clone(), *kind, i64::from(*lag_days)));
            }
            Change::Unlink { .. } => unreachable!(),
        }

        let open: HashMap<&IssueId, bool> = case
            .tasks
            .iter()
            .map(|t| (&t.id, !t.closed && t.start.is_some() && t.target.is_some()))
            .collect();
        let mut seen = HashSet::new();
        for s in &out.shifts {
            prop_assert!(seen.insert(s.issue.clone()), "listed once");
            prop_assert!(open[&s.issue], "only open, dated issues move");
            prop_assert!(s.to.start > s.from.start, "forward only");
            prop_assert_eq!(s.to.target - s.to.start, s.from.target - s.from.start);
            prop_assert_eq!(spans[&s.issue], (Some(s.from.start), Some(s.from.target)));
            spans.insert(s.issue.clone(), (Some(s.to.start), Some(s.to.target)));
            changed.insert(s.issue.clone());
        }
        // Topological: a shifted issue's shifted predecessors come before it.
        let rank: HashMap<&IssueId, usize> =
            out.shifts.iter().enumerate().map(|(i, s)| (&s.issue, i)).collect();
        for (s, p, ..) in &links {
            if let (Some(rs), Some(rp)) = (rank.get(s), rank.get(p)) {
                prop_assert!(rp < rs, "topological order");
            }
        }

        // No link into a moved issue, or out of a changed one into an open dated issue, is
        // violated; a new link's open, dated successor is satisfied too.
        let new_link = match &case.change {
            Change::Link { successor, .. } => Some(successor.clone()),
            _ => None,
        };
        for (s, p, kind, lag) in &links {
            let into_moved = rank.contains_key(s);
            let from_changed = changed.contains(p) && !changed.contains(s) && open[s];
            let new = new_link.as_ref() == Some(s) && open[s];
            if !(into_moved || from_changed || new) {
                continue;
            }
            // An undated predecessor constrains only through the date it has.
            let (ps, pt) = spans[p];
            let Some((is_start, earliest)) = needs(*kind, *lag, ps, pt) else { continue };
            let (ss, st) = spans[s];
            let day = if is_start { ss } else { st }.unwrap();
            prop_assert!(day >= earliest, "{p} -> {s} ({kind:?} {lag}) violated");
        }
    }
}
