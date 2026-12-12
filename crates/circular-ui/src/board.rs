//! The board's pure core (plan 08 §7, §8.2, §10.1): which cards show in which cell, what a drop
//! writes, and where the keys move the focus.
//!
//! As [`layout`](crate::layout) is for the list, [`cells`] reads the replica through the pending
//! overlay and reruns whenever the replica, the overlay, the query, the search results or the
//! display change. Nothing here touches gpui, so it is tested natively.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use chrono::{DateTime, Duration, Utc};
use circular_client::{Pending, Replica};
use circular_types::query::Resolved;
use circular_types::{
    IssueId, IssuePatch, IssueState, Move, OptionId, SetEdit, StatusCategory, UserId,
};

use crate::layout::{
    Display, Entry, GroupValue, Lanes, Order, compare, entries, group_key, group_label, group_of,
    group_rank, ordered_statuses,
};

/// How deep nested cards go, as the list caps it.
const MAX_DEPTH: u8 = 8;

/// What [`cells`] reads.
pub struct Inputs<'a> {
    pub replica: &'a Replica,
    pub pending: &'a Pending,
    /// The query, resolved. `None` filters nothing.
    pub query: Option<&'a Resolved>,
    /// The search's hits: only these show, in board order (gap-fill 6).
    pub results: Option<&'a [IssueId]>,
    pub display: &'a Display,
    /// Fold keys: `status:{id}` (`status:none` for No status) and `lane:{key}`.
    pub folded: &'a BTreeSet<String>,
    /// Now, for the done and canceled columns' window.
    pub now: DateTime<Utc>,
}

/// A status column.
#[derive(Clone, Debug, PartialEq)]
pub struct Column {
    /// The status option, or `None` for No status.
    pub status: Option<OptionId>,
    pub label: String,
    pub category: StatusCategory,
    pub folded: bool,
    /// The cards it shows across every lane, folded or not.
    pub count: usize,
}

impl Column {
    /// The key a fold of this column is saved under.
    pub fn fold_key(&self) -> String {
        Self::key_for(self.status.as_ref())
    }

    fn key_for(status: Option<&OptionId>) -> String {
        match status {
            Some(s) => format!("status:{s}"),
            None => "status:none".into(),
        }
    }
}

/// A swimlane.
#[derive(Clone, Debug, PartialEq)]
pub struct Lane {
    /// The key a fold of this lane is saved under.
    pub key: String,
    pub label: String,
    pub value: GroupValue,
    pub folded: bool,
    pub count: usize,
}

/// A card in a cell.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Card {
    pub issue: IssueId,
    /// How deep it nests under a parent in the same cell.
    pub depth: u8,
}

/// What the board shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cells {
    pub columns: Vec<Column>,
    /// Empty without lanes.
    pub lanes: Vec<Lane>,
    /// Cards per lane and column, in display order. Without lanes there is one row. A folded
    /// column or lane holds no cards; its count says how many it hides.
    pub cells: Vec<Vec<Vec<Card>>>,
    /// Every issue's parent, shown or not, so a drop can refuse a cycle (D49).
    pub parents: BTreeMap<IssueId, IssueId>,
    /// Issues being created, which can't be dragged yet.
    pub drafts: BTreeSet<IssueId>,
}

/// A card's place on the board.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Focus {
    pub lane: usize,
    pub column: usize,
    pub ix: usize,
}

/// Where the keys move the focus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Up,
    Down,
    Left,
    Right,
}

/// Cards dropped into a cell. `slot` counts the cell's cards without the dropped ones: slot `k`
/// is before the `k`th of them, and their count is the end (§8.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Drop {
    pub cards: Vec<IssueId>,
    pub lane: usize,
    pub column: usize,
    pub slot: usize,
}

impl Cells {
    /// The cards in a lane's column, empty when there are none.
    pub fn cell(&self, lane: usize, column: usize) -> &[Card] {
        self.cells
            .get(lane)
            .and_then(|l| l.get(column))
            .map_or(&[], Vec::as_slice)
    }

    pub fn card(&self, at: Focus) -> Option<&IssueId> {
        self.cell(at.lane, at.column).get(at.ix).map(|c| &c.issue)
    }

    /// Where `issue` shows.
    pub fn find(&self, issue: &IssueId) -> Option<Focus> {
        self.cells.iter().enumerate().find_map(|(lane, cols)| {
            cols.iter().enumerate().find_map(|(column, cards)| {
                let ix = cards.iter().position(|c| c.issue == *issue)?;
                Some(Focus { lane, column, ix })
            })
        })
    }

    /// Every shown card, lane by lane and column by column.
    pub fn issues(&self) -> impl Iterator<Item = &IssueId> {
        self.cells.iter().flatten().flatten().map(|c| &c.issue)
    }

    /// Where the focus goes from `at` (§10.1). `None` when nothing is that way.
    pub fn step(&self, at: Focus, dir: Direction) -> Option<Focus> {
        match dir {
            Direction::Down => {
                if at.ix + 1 < self.cell(at.lane, at.column).len() {
                    return Some(Focus { ix: at.ix + 1, ..at });
                }
                (at.lane + 1..self.cells.len())
                    .find(|l| !self.cell(*l, at.column).is_empty())
                    .map(|lane| Focus { lane, column: at.column, ix: 0 })
            }
            Direction::Up => {
                if at.ix > 0 {
                    return Some(Focus { ix: at.ix - 1, ..at });
                }
                (0..at.lane).rev().find_map(|lane| {
                    let n = self.cell(lane, at.column).len();
                    (n > 0).then(|| Focus { lane, column: at.column, ix: n - 1 })
                })
            }
            Direction::Left | Direction::Right => {
                let columns: Vec<usize> = if dir == Direction::Left {
                    (0..at.column).rev().collect()
                } else {
                    (at.column + 1..self.columns.len()).collect()
                };
                columns.into_iter().find_map(|column| {
                    let n = self.cell(at.lane, column).len();
                    (n > 0).then(|| Focus { lane: at.lane, column, ix: at.ix.min(n - 1) })
                })
            }
        }
    }

    /// The first card, for a focus that has nowhere else to be.
    pub fn first(&self) -> Option<Focus> {
        self.cells.iter().enumerate().find_map(|(lane, cols)| {
            let column = cols.iter().position(|c| !c.is_empty())?;
            Some(Focus { lane, column, ix: 0 })
        })
    }
}

/// The columns a board starts with folded: the canceled ones (decision 2).
pub fn default_folds(replica: &Replica) -> BTreeSet<String> {
    ordered_statuses(replica)
        .into_iter()
        .filter(|(_, c, _)| *c == StatusCategory::Canceled)
        .map(|(id, ..)| Column::key_for(Some(&OptionId::from(id))))
        .collect()
}

/// What the board shows.
pub fn cells(i: &Inputs) -> Cells {
    let statuses = ordered_statuses(i.replica);
    let by_id: Vec<(String, StatusCategory)> = statuses.iter().map(|(id, c, _)| (id.clone(), *c)).collect();
    let since = i.display.completed.days().map(|d| i.now - Duration::days(d));
    let hits: Option<HashSet<&IssueId>> = i.results.map(|r| r.iter().collect());
    let all = entries(i.replica, i.pending);
    let parents = all
        .iter()
        .filter_map(|e| Some((e.id.clone(), e.issue.parent.clone()?)))
        .collect();
    let drafts = i.pending.drafts().map(|(id, ..)| id.clone()).collect();
    let shown: Vec<Entry> = all
        .into_iter()
        .filter(|e| i.query.is_none_or(|q| q.matches(e.id, &e.issue, &e.item)))
        .filter(|e| hits.as_ref().is_none_or(|h| h.contains(e.id)))
        .filter(|e| {
            let finished = matches!(e.category(&by_id), StatusCategory::Done | StatusCategory::Canceled);
            let closed_at = match e.issue.state {
                IssueState::Closed { .. } => e.issue.closed_at,
                IssueState::Open => None,
            };
            !finished || since.zip(closed_at).is_none_or(|(since, at)| at >= since)
        })
        .collect();

    let column_of = |e: &Entry| -> Option<usize> {
        e.item
            .status
            .as_ref()
            .and_then(|s| statuses.iter().position(|(id, ..)| id == s.as_ref()))
    };
    // No status is a column only while it holds cards, first, with the backlog.
    let no_status = shown.iter().any(|e| column_of(e).is_none());
    let mut columns: Vec<Column> = Vec::new();
    if no_status {
        columns.push(Column {
            status: None,
            label: "No status".into(),
            category: StatusCategory::Backlog,
            folded: i.folded.contains(&Column::key_for(None)),
            count: 0,
        });
    }
    let offset = usize::from(no_status);
    for (id, category, name) in &statuses {
        let status = OptionId::from(id.clone());
        columns.push(Column {
            folded: i.folded.contains(&Column::key_for(Some(&status))),
            status: Some(status),
            label: name.clone(),
            category: *category,
            count: 0,
        });
    }

    // Lanes, in the list's group order; parents by their own board position. Only parent
    // lanes need the map, which at 50,000 items is worth skipping (§13).
    let by_issue: BTreeMap<&IssueId, &Entry> = match i.display.lanes {
        Lanes::Parent => shown.iter().map(|e| (e.id, e)).collect(),
        _ => BTreeMap::new(),
    };
    let lane_of = |e: &Entry| -> Option<GroupValue> {
        match i.display.lanes {
            Lanes::None => None,
            Lanes::Parent => Some(GroupValue::Parent(
                e.issue.parent.clone().filter(|p| by_issue.contains_key(p)),
            )),
            lanes => Some(group_of(e, lanes.grouping()?, i.replica, &statuses)),
        }
    };
    let lane_sort = |v: &GroupValue| {
        let position = match v {
            GroupValue::Parent(Some(p)) => by_issue.get(p).map(|e| e.item.position.to_string()),
            _ => None,
        };
        (group_rank(v, i.replica), position, v.clone())
    };
    // Each card's lane value, worked out once.
    let values: Vec<Option<GroupValue>> = shown.iter().map(lane_of).collect();
    let mut lane_values: Vec<GroupValue> = values.iter().flatten().cloned().collect::<BTreeSet<_>>().into_iter().collect();
    lane_values.sort_by_cached_key(lane_sort);
    let lane_ix: BTreeMap<&GroupValue, usize> = lane_values.iter().enumerate().map(|(ix, v)| (v, ix)).collect();
    let mut lanes: Vec<Lane> = lane_values
        .iter()
        .map(|v| {
            let key = format!("lane:{}", group_key(v, i.replica, &statuses));
            Lane {
                folded: i.folded.contains(&key),
                key,
                label: group_label(v, i.replica, &statuses),
                value: v.clone(),
                count: 0,
            }
        })
        .collect();

    // Fill each cell, then order and nest it.
    let mut grid: Vec<Vec<Vec<&Entry>>> = vec![vec![Vec::new(); columns.len()]; lanes.len().max(1)];
    for (e, value) in shown.iter().zip(&values) {
        let column = column_of(e).map_or(0, |c| c + offset);
        let lane = value.as_ref().map_or(0, |v| lane_ix[v]);
        grid[lane][column].push(e);
    }
    let nested = i.display.nested && i.display.lanes != Lanes::Parent;
    let cells = grid
        .into_iter()
        .enumerate()
        .map(|(lane, row)| {
            row.into_iter()
                .enumerate()
                .map(|(column, members)| {
                    columns[column].count += members.len();
                    if let Some(l) = lanes.get_mut(lane) {
                        l.count += members.len();
                    }
                    let hidden = columns[column].folded || lanes.get(lane).is_some_and(|l| l.folded);
                    if hidden {
                        Vec::new()
                    } else {
                        arrange(members, nested, i.display.order)
                    }
                })
                .collect()
        })
        .collect();
    Cells { columns, lanes, cells, parents, drafts }
}

/// A cell's cards in display order. With nesting, a card whose parent is in the same cell sits
/// under it.
fn arrange(mut members: Vec<&Entry>, nested: bool, order: Order) -> Vec<Card> {
    members.sort_by(|a, b| compare(a, b, order));
    if !nested {
        return members.into_iter().map(|e| Card { issue: e.id.clone(), depth: 0 }).collect();
    }
    let here: HashSet<&IssueId> = members.iter().map(|e| e.id).collect();
    let mut children: BTreeMap<&IssueId, Vec<&Entry>> = BTreeMap::new();
    let mut roots = Vec::new();
    for e in &members {
        match e.issue.parent.as_ref().filter(|p| here.contains(p)) {
            Some(p) => children.entry(p).or_default().push(e),
            None => roots.push(*e),
        }
    }
    fn push(e: &Entry, depth: u8, children: &BTreeMap<&IssueId, Vec<&Entry>>, out: &mut Vec<Card>) {
        out.push(Card { issue: e.id.clone(), depth });
        if depth >= MAX_DEPTH {
            return;
        }
        for c in children.get(e.id).into_iter().flatten() {
            push(c, depth + 1, children, out);
        }
    }
    let mut out = Vec::with_capacity(members.len());
    for r in roots {
        push(r, 0, &children, &mut out);
    }
    out
}

/// Whether `drop` may land (§8.2's refused drops, §8.3's nested slots).
pub fn can_drop(cells: &Cells, drop: &Drop) -> bool {
    if drop.cards.is_empty() || drop.cards.iter().any(|c| cells.drafts.contains(c)) {
        return false;
    }
    let lane = cells.lanes.get(drop.lane).map(|l| &l.value);
    match lane {
        // Repos can't change by a drop.
        Some(GroupValue::Repo(_)) => {
            let from: BTreeSet<usize> = drop.cards.iter().filter_map(|c| Some(cells.find(c)?.lane)).collect();
            if from.iter().any(|l| *l != drop.lane) {
                return false;
            }
        }
        // A card can't become its own ancestor (D49).
        Some(GroupValue::Parent(Some(p))) => {
            let dragged: HashSet<&IssueId> = drop.cards.iter().collect();
            let mut at = Some(p);
            let mut steps = 0;
            while let Some(x) = at {
                if dragged.contains(x) || steps > 64 {
                    return false;
                }
                at = cells.parents.get(x);
                steps += 1;
            }
        }
        _ => {}
    }
    // With nesting, slots sit only between top-level groups.
    let rest = remaining(cells, drop);
    rest.get(drop.slot).is_none_or(|c| c.depth == 0)
}

/// The target cell's cards without the dropped ones.
fn remaining<'a>(cells: &'a Cells, drop: &Drop) -> Vec<&'a Card> {
    let dragged: HashSet<&IssueId> = drop.cards.iter().collect();
    cells
        .cell(drop.lane, drop.column)
        .iter()
        .filter(|c| !dragged.contains(&c.issue))
        .collect()
}

/// What a drop writes, card by card, in the order to send it (§8.2). A card the drop doesn't
/// change gets no patch.
pub fn place(i: &Inputs, cells: &Cells, drop: &Drop) -> Vec<(IssueId, IssuePatch)> {
    let Some(column) = cells.columns.get(drop.column) else {
        return Vec::new();
    };
    // The global order is every card's key, sorted; only the dragged cards need whole
    // entries. At 50,000 items this is one sort of borrowed keys (§13).
    let overlaid: Vec<Entry> = i
        .replica
        .items
        .values()
        .filter(|item| i.pending.touches(&item.spec.issue))
        .filter_map(|item| Entry::of(i.replica, i.pending, &item.spec.issue))
        .chain(i.pending.drafts().filter_map(|(id, ..)| Entry::of(i.replica, i.pending, id)))
        .collect();
    let mut global: Vec<(&str, &IssueId)> = i
        .replica
        .items
        .values()
        .filter(|item| !item.spec.archived && !i.pending.touches(&item.spec.issue))
        .map(|item| (item.spec.position.as_str(), &item.spec.issue))
        .chain(overlaid.iter().map(|e| (e.item.position.as_str(), e.id)))
        .collect();
    global.sort_unstable();
    let rank = |e: &Entry| global.binary_search(&(e.item.position.as_str(), e.id)).ok();
    let mut dragged: Vec<Entry> = drop
        .cards
        .iter()
        .filter_map(|c| Entry::of(i.replica, i.pending, c))
        .filter(|e| rank(e).is_some())
        .collect();
    dragged.sort_by_key(rank);
    let dragged_set: HashSet<&IssueId> = dragged.iter().map(|e| e.id).collect();

    // Where the first card goes; `None` inside means the top.
    let rest = remaining(cells, drop);
    let positioned = i.display.order == Order::Manual && !column.folded && !rest.is_empty();
    let first_after: Option<Option<&IssueId>> = positioned.then(|| {
        if drop.slot == 0 {
            let t0 = Entry::of(i.replica, i.pending, &rest[0].issue).and_then(|e| rank(&e)).unwrap_or(0);
            global[..t0].iter().rev().map(|(_, id)| *id).find(|id| !dragged_set.contains(id))
        } else {
            // A nested card's group starts at its top-level card.
            let before = rest[..drop.slot.min(rest.len())].iter().rev().find(|c| c.depth == 0);
            before.map(|c| &c.issue)
        }
    });

    let lane = cells.lanes.get(drop.lane).map(|l| &l.value);
    let mut out = Vec::new();
    let mut after = first_after;
    // Once one card moves, those after it in the chain follow, even where they already sat
    // behind their predecessor: it is no longer there.
    let mut moved = false;
    for e in &dragged {
        let card = e.id;
        let mut patch = IssuePatch::default();
        if e.item.status.as_ref() != column.status.as_ref() {
            patch.status = Some(column.status.clone());
        }
        if let Some(value) = lane {
            lane_patch(i, e, value, &mut patch);
        }
        if let Some(target) = after {
            let current = rank(e).and_then(|r| r.checked_sub(1)).map(|ix| global[ix].1);
            if moved || current != target {
                patch.position = Some(Move { after: target.cloned() });
                moved = true;
            }
            after = Some(Some(card));
        }
        if patch != IssuePatch::default() {
            out.push((card.clone(), patch));
        }
    }
    out
}

/// Sets the field a lane stands for (decision 5).
fn lane_patch(i: &Inputs, e: &Entry, value: &GroupValue, patch: &mut IssuePatch) {
    match value {
        GroupValue::Priority(p) => {
            if e.item.priority != *p {
                patch.priority = Some(*p);
            }
        }
        GroupValue::Cycle(n) => {
            let cycle = n.and_then(|n| {
                let ws = i.replica.workspace.as_ref()?;
                Some(ws.spec.iterations.get(n)?.id.clone())
            });
            if e.item.cycle != cycle {
                patch.cycle = Some(cycle);
            }
        }
        GroupValue::Parent(p) => {
            if e.issue.parent != *p {
                patch.parent = Some(p.clone());
            }
        }
        GroupValue::Assignee(login) => {
            let user = |login: &str| -> Option<UserId> {
                i.replica.users.iter().find(|(_, u)| u.spec.login == login).map(|(id, _)| id.clone())
            };
            // The card's own lane is its first assignee by login, as `group_of` puts it.
            let from = e
                .issue
                .assignees
                .iter()
                .filter_map(|u| Some((i.replica.users.get(u)?.spec.login.clone(), u.clone())))
                .min();
            match (login, from) {
                (None, Some(_)) => patch.assignees = Some(SetEdit::Set(Vec::new())),
                (Some(to), from) if from.as_ref().map(|(l, _)| l) != Some(to) => {
                    if let Some(add) = user(to) {
                        patch.assignees = Some(SetEdit::Change {
                            add: vec![add],
                            remove: from.map(|(_, u)| u).into_iter().collect(),
                        });
                    }
                }
                _ => {}
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::tests::{Issue_, issue, replica, t};
    use circular_types::Priority;

    fn id(s: &str) -> IssueId {
        IssueId::from(s.to_owned())
    }

    struct Board {
        replica: Replica,
        pending: Pending,
        display: Display,
        folded: BTreeSet<String>,
    }

    impl Board {
        fn new(issues: &[Issue_]) -> Self {
            Self {
                replica: replica(issues),
                pending: Pending::default(),
                display: Display::board(),
                folded: BTreeSet::new(),
            }
        }

        fn inputs(&self) -> Inputs<'_> {
            Inputs {
                replica: &self.replica,
                pending: &self.pending,
                query: None,
                results: None,
                display: &self.display,
                folded: &self.folded,
                now: t(23),
            }
        }

        fn cells(&self) -> Cells {
            cells(&self.inputs())
        }

        /// Each column as `Label: a b c`, lanes separated by `|`.
        fn show(&self) -> Vec<String> {
            let c = self.cells();
            c.columns
                .iter()
                .enumerate()
                .map(|(col, column)| {
                    let lanes: Vec<String> = (0..c.cells.len())
                        .map(|lane| {
                            c.cell(lane, col)
                                .iter()
                                .map(|card| format!("{}{}", ">".repeat(card.depth as usize), card.issue))
                                .collect::<Vec<_>>()
                                .join(" ")
                        })
                        .collect();
                    let fold = if column.folded { " folded" } else { "" };
                    format!("{} {}{fold}: {}", column.label, column.count, lanes.join(" | "))
                })
                .collect()
        }

        fn place(&self, cards: &[&str], lane: usize, column: usize, slot: usize) -> Vec<(IssueId, IssuePatch)> {
            let drop = Drop { cards: cards.iter().map(|c| id(c)).collect(), lane, column, slot };
            place(&self.inputs(), &self.cells(), &drop)
        }
    }

    fn after(a: Option<&str>) -> Option<Move> {
        Some(Move { after: a.map(id) })
    }

    fn sample() -> Board {
        Board::new(&[
            issue("a", Some("todo"), "a1"),
            issue("b", Some("doing"), "a2"),
            issue("c", Some("todo"), "a3"),
            issue("d", Some("todo"), "a4"),
            issue("e", Some("later"), "a5"),
        ])
    }

    #[test]
    fn columns_follow_categories() {
        let mut b = sample();
        assert_eq!(b.show(), ["Backlog 1: e", "Todo 3: a c d", "In Progress 1: b", "Done 0: "]);
        b = Board::new(&[issue("a", None, "a1"), issue("b", Some("todo"), "a2")]);
        assert_eq!(b.show()[0], "No status 1: a");
    }

    #[test]
    fn folds_hide_cards_but_count_them() {
        let mut b = sample();
        b.folded.insert("status:todo".into());
        assert_eq!(b.show()[1], "Todo 3 folded: ");
        assert_eq!(default_folds(&b.replica), BTreeSet::new());
    }

    #[test]
    fn completed_window() {
        let mut old = issue("old", Some("done"), "a1");
        old.closed = Some(0);
        let mut new = issue("new", Some("done"), "a2");
        new.closed = Some(22);
        let mut b = Board::new(&[old, new, issue("open", Some("done"), "a3")]);
        // Fourteen days back from 23:00 reaches 23:00 thirteen days before: both closed today.
        assert_eq!(b.show()[3], "Done 3: old new open");
        b.display.completed = crate::layout::Completed::Days14;
        let mut inputs = b.inputs();
        inputs.now = t(0) + Duration::days(14) + Duration::hours(1);
        let c = cells(&inputs);
        let done: Vec<_> = c.cell(0, 3).iter().map(|c| c.issue.to_string()).collect();
        assert_eq!(done, ["new", "open"]);
    }

    #[test]
    fn lanes_by_priority_hide_empty_ones() {
        let mut b = sample();
        b.replica = replica(&[
            Issue_ { priority: Some(Priority::High), ..issue("a", Some("todo"), "a1") },
            issue("b", Some("doing"), "a2"),
            Issue_ { priority: Some(Priority::Urgent), ..issue("c", Some("todo"), "a3") },
        ]);
        b.display.lanes = Lanes::Priority;
        let c = b.cells();
        let lanes: Vec<_> = c.lanes.iter().map(|l| format!("{} {}", l.label, l.count)).collect();
        assert_eq!(lanes, ["Urgent 1", "High 1", "No priority 1"]);
        assert_eq!(b.show()[1], "Todo 2: c | a | ");
    }

    #[test]
    fn parent_lanes_and_nesting() {
        let mut b = Board::new(&[
            issue("p", Some("todo"), "a1"),
            Issue_ { parent: Some("p"), ..issue("c1", Some("todo"), "a2") },
            Issue_ { parent: Some("c1"), ..issue("c2", Some("todo"), "a3") },
            issue("q", Some("todo"), "a4"),
        ]);
        assert_eq!(b.show()[1], "Todo 4: p c1 c2 q");
        b.display.nested = true;
        assert_eq!(b.show()[1], "Todo 4: p >c1 >>c2 q");
        b.display.lanes = Lanes::Parent;
        let c = b.cells();
        let lanes: Vec<_> = c.lanes.iter().map(|l| l.label.clone()).collect();
        assert_eq!(lanes, ["p", "c1", "No parent"]);
        // Nesting is off inside parent lanes (gap-fill 4).
        assert_eq!(b.show()[1], "Todo 4: c1 | c2 | p q");
    }

    #[test]
    fn query_results_keep_board_order() {
        let b = sample();
        let hits = [id("d"), id("a")];
        let mut inputs = b.inputs();
        inputs.results = Some(&hits);
        let c = cells(&inputs);
        assert_eq!(c.cell(0, 1).iter().map(|c| c.issue.to_string()).collect::<Vec<_>>(), ["a", "d"]);
    }

    #[test]
    fn place_middle_top_and_end() {
        let b = sample();
        // Into Todo [a c d] between c and d.
        assert_eq!(
            b.place(&["b"], 0, 1, 2),
            [(id("b"), IssuePatch { status: Some(Some(OptionId::from("todo".to_owned()))), position: after(Some("c")), ..Default::default() })]
        );
        // Between a and c: `b` already follows `a` globally, so only its status changes.
        assert_eq!(
            b.place(&["b"], 0, 1, 1),
            [(id("b"), IssuePatch { status: Some(Some(OptionId::from("todo".to_owned()))), ..Default::default() })]
        );
        // At the top of Todo: after the item before `a` globally, and `a` is first: the top.
        assert_eq!(b.place(&["d"], 0, 1, 0), [(id("d"), IssuePatch { position: after(None), ..Default::default() })]);
        // To the end of its own cell.
        assert_eq!(b.place(&["a"], 0, 1, 2), [(id("a"), IssuePatch { position: after(Some("d")), ..Default::default() })]);
    }

    #[test]
    fn place_at_top_lands_above_the_first_shown() {
        // `b` is hidden between `a`'s and `c`'s positions; Todo shows [c d] with a filtered out.
        let b = Board::new(&[
            issue("x", Some("later"), "a1"),
            issue("b", Some("doing"), "a2"),
            issue("c", Some("todo"), "a3"),
            issue("d", Some("todo"), "a4"),
        ]);
        // `d` to Todo's top: after `b`, the item just before `c`, not the global top.
        assert_eq!(b.place(&["d"], 0, 1, 0), [(id("d"), IssuePatch { position: after(Some("b")), ..Default::default() })]);
    }

    #[test]
    fn place_fields_only() {
        let mut b = sample();
        // An empty cell: Done, no position.
        assert_eq!(
            b.place(&["a"], 0, 3, 0),
            [(id("a"), IssuePatch { status: Some(Some(OptionId::from("done".to_owned()))), ..Default::default() })]
        );
        // A folded column.
        b.folded.insert("status:doing".into());
        assert_eq!(
            b.place(&["a"], 0, 2, 0),
            [(id("a"), IssuePatch { status: Some(Some(OptionId::from("doing".to_owned()))), ..Default::default() })]
        );
        // Another order.
        b.folded.clear();
        b.display.order = Order::Priority;
        assert_eq!(
            b.place(&["a"], 0, 2, 0),
            [(id("a"), IssuePatch { status: Some(Some(OptionId::from("doing".to_owned()))), ..Default::default() })]
        );
    }

    #[test]
    fn place_noop_and_chain() {
        let b = sample();
        // `d` back after `c`, where it is.
        assert!(b.place(&["d"], 0, 1, 2).is_empty());
        // `e`, `b` and `d` to Todo's top, in global order: b, d, e.
        assert_eq!(
            b.place(&["e", "d", "b"], 0, 1, 0),
            [
                (id("b"), IssuePatch { status: Some(Some(OptionId::from("todo".to_owned()))), position: after(None), ..Default::default() }),
                (id("d"), IssuePatch { position: after(Some("b")), ..Default::default() }),
                (id("e"), IssuePatch { status: Some(Some(OptionId::from("todo".to_owned()))), position: after(Some("d")), ..Default::default() }),
            ]
        );
    }

    #[test]
    fn place_lane_fields() {
        let mut b = Board::new(&[
            Issue_ { assignee: Some("alice"), priority: Some(Priority::High), ..issue("a", Some("todo"), "a1") },
            Issue_ { assignee: Some("bob"), ..issue("b", Some("todo"), "a2") },
        ]);
        b.display.lanes = Lanes::Assignee;
        // Lanes: alice, bob. `a` into bob's lane swaps alice for bob.
        let patches = b.place(&["a"], 1, 0, 1);
        assert_eq!(
            patches[0].1.assignees,
            Some(SetEdit::Change { add: vec![UserId::from("U_bob".to_owned())], remove: vec![UserId::from("U_alice".to_owned())] })
        );
        b.display.lanes = Lanes::Priority;
        // Lanes: High, No priority. `a` into No priority clears it.
        assert_eq!(b.place(&["a"], 1, 0, 0)[0].1.priority, Some(None));
    }

    #[test]
    fn refused_drops() {
        let mut b = Board::new(&[
            issue("p", Some("todo"), "a1"),
            Issue_ { parent: Some("p"), ..issue("c", Some("todo"), "a2") },
            issue("q", Some("doing"), "a3"),
        ]);
        b.display.lanes = Lanes::Parent;
        let c = b.cells();
        // Lanes: p, No parent. `p` into its own lane would parent it to itself.
        let drop = |cards: &[&str], lane| Drop { cards: cards.iter().map(|c| id(c)).collect(), lane, column: 1, slot: 0 };
        assert!(!can_drop(&c, &drop(&["p"], 0)));
        assert!(can_drop(&c, &drop(&["q"], 0)));
        // A nested card's group can't be split.
        b.display.lanes = Lanes::None;
        b.display.nested = true;
        let c = b.cells();
        assert!(!can_drop(&c, &drop(&["q"], 0).with_slot(1)));
        assert!(can_drop(&c, &drop(&["q"], 0).with_slot(2)));
        // Dropped after a group, `q` goes after the group's top card.
        assert_eq!(b.place(&["q"], 0, 1, 2)[0].1.position, after(Some("p")));
    }

    impl Drop {
        fn with_slot(self, slot: usize) -> Self {
            Self { slot, ..self }
        }
    }

    #[test]
    fn steps() {
        let mut b = sample();
        b.display.lanes = Lanes::None;
        let c = b.cells();
        let at = |column, ix| Focus { lane: 0, column, ix };
        assert_eq!(c.step(at(1, 0), Direction::Down), Some(at(1, 1)));
        assert_eq!(c.step(at(1, 2), Direction::Down), None);
        assert_eq!(c.step(at(1, 2), Direction::Right), Some(at(2, 0)));
        // Done is empty: nothing further right.
        assert_eq!(c.step(at(2, 0), Direction::Right), None);
        assert_eq!(c.step(at(1, 1), Direction::Left), Some(at(0, 0)));
        assert_eq!(c.first(), Some(at(0, 0)));
        assert_eq!(c.find(&id("d")), Some(at(1, 2)));
    }

    #[test]
    fn steps_cross_lanes() {
        let mut b = Board::new(&[
            Issue_ { priority: Some(Priority::High), ..issue("a", Some("todo"), "a1") },
            issue("b", Some("todo"), "a2"),
        ]);
        b.display.lanes = Lanes::Priority;
        let c = b.cells();
        let down = c.step(Focus { lane: 0, column: 1, ix: 0 }, Direction::Down);
        assert_eq!(down, Some(Focus { lane: 1, column: 1, ix: 0 }));
        assert_eq!(c.step(down.unwrap(), Direction::Up), Some(Focus { lane: 0, column: 1, ix: 0 }));
    }

    /// Plan 08 §13's measurement: `cells` and a drop's `place` on a 50,000-item Project,
    /// 10,000 of them open. Run with `--release --run-ignored only` and read the output.
    #[test]
    #[ignore = "a timing, not a check"]
    fn cells_at_fifty_thousand_items() {
        let statuses = ["later", "todo", "doing"];
        let issues: Vec<Issue_> = (0..50_000)
            .map(|n| {
                let id: &'static str = Box::leak(format!("I{n:05}").into_boxed_str());
                let position: &'static str = Box::leak(format!("a{n:05}").into_boxed_str());
                let open = n % 5 == 0;
                Issue_ {
                    status: Some(if open { statuses[n / 5 % 3] } else { "done" }),
                    assignee: [Some("alice"), Some("bob"), None][n % 3],
                    closed: (!open).then_some(1),
                    ..issue(id, None, position)
                }
            })
            .collect();
        let mut b = Board::new(&issues);
        let time = |what: &str, f: &mut dyn FnMut()| {
            f();
            let start = std::time::Instant::now();
            for _ in 0..5 {
                f();
            }
            println!("{what}: {:.1} ms", start.elapsed().as_secs_f64() * 1000.0 / 5.0);
        };
        time("cells, no lanes, all 40,000 closed in the Done window", &mut || drop(b.cells()));
        let later = Inputs { now: t(23) + Duration::days(30), ..b.inputs() };
        time("cells, no lanes, the closed ones past the window", &mut || drop(cells(&later)));
        let cells = b.cells();
        let todo = cells.columns.iter().position(|c| c.label == "Todo").unwrap();
        let first = cells.cell(0, todo)[0].issue.clone();
        let card = cells.cell(0, 0)[3].issue.clone();
        // A drop at a column's top scans the global order for the item before it.
        let top = Drop { cards: vec![card.clone()], lane: 0, column: todo, slot: 0 };
        time("place, top of a column", &mut || drop(place(&b.inputs(), &cells, &top)));
        let mid = Drop { cards: vec![card], lane: 0, column: todo, slot: 500 };
        time("place, middle of a column", &mut || drop(place(&b.inputs(), &cells, &mid)));
        assert!(!place(&b.inputs(), &cells, &top).is_empty(), "{first} moved past");
        b.display.lanes = Lanes::Assignee;
        time("cells, lanes by assignee, all in the window", &mut || drop(b.cells()));
    }
}
