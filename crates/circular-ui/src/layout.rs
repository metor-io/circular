//! The issue list's pure core (plan 07 §5.2): which issues show, how they group, and in what
//! order, as a flat list of rows that `uniform_list` indexes directly.
//!
//! [`layout`] reads the replica through the pending overlay, so an edit moves its row at once.
//! It reruns whenever the replica, the overlay, the query or the display options change.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashSet};

use circular_client::{Pending, Replica};
use circular_types::api::IssueHead;
use circular_types::query::Resolved;
use circular_types::{IssueId, IssueState, Priority, ProjectItem, StatusCategory, UserId};
use serde::{Deserialize, Serialize};

use crate::route::{IssuesView, MyTab};

/// What the rows group by.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Grouping {
    #[default]
    Status,
    Assignee,
    Priority,
    Repo,
    Cycle,
    Label,
    None,
}

impl Grouping {
    pub const ALL: [Self; 7] = [
        Self::Status,
        Self::Assignee,
        Self::Priority,
        Self::Repo,
        Self::Cycle,
        Self::Label,
        Self::None,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Status => "Status",
            Self::Assignee => "Assignee",
            Self::Priority => "Priority",
            Self::Repo => "Repository",
            Self::Cycle => "Cycle",
            Self::Label => "Label",
            Self::None => "No grouping",
        }
    }
}

/// The order within a group.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Order {
    /// The Project's position, as the board shows it.
    #[default]
    Manual,
    Priority,
    Updated,
    Created,
    Target,
    Estimate,
}

impl Order {
    pub const ALL: [Self; 6] = [
        Self::Manual,
        Self::Priority,
        Self::Updated,
        Self::Created,
        Self::Target,
        Self::Estimate,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Manual => "Manual",
            Self::Priority => "Priority",
            Self::Updated => "Last updated",
            Self::Created => "Created",
            Self::Target => "Target date",
            Self::Estimate => "Estimate",
        }
    }
}

/// A property a row can show.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Prop {
    Priority,
    Key,
    Status,
    Progress,
    Labels,
    Cycle,
    Target,
    Estimate,
    Assignees,
    /// The chip for the open pull requests that close the issue (D173).
    Pull,
}

impl Prop {
    pub const ALL: [Self; 10] = [
        Self::Priority,
        Self::Key,
        Self::Status,
        Self::Progress,
        Self::Labels,
        Self::Cycle,
        Self::Target,
        Self::Estimate,
        Self::Assignees,
        Self::Pull,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Priority => "Priority",
            Self::Key => "ID",
            Self::Status => "Status",
            Self::Progress => "Sub-issue progress",
            Self::Labels => "Labels",
            Self::Cycle => "Cycle",
            Self::Target => "Target date",
            Self::Estimate => "Estimate",
            Self::Assignees => "Assignees",
            Self::Pull => "Pull requests",
        }
    }
}

/// How a list shows its issues (§5.3), kept per view in `localStorage`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(default)]
pub struct Display {
    pub grouping: Grouping,
    pub order: Order,
    /// Sub-issues sit under their parent rather than in their own group (gap-fill 8). Stored
    /// under a new key since nesting became the default, so a display saved flat before then
    /// nests.
    #[serde(rename = "nest")]
    pub nested: bool,
    /// The Active view also shows done and canceled issues, grouped last.
    pub show_closed: bool,
    /// Properties the rows leave out.
    pub hidden: BTreeSet<Prop>,
    /// Cards or table rows, picked with the page's List/Table switch.
    pub style: ListStyle,
    /// The board's swimlanes (plan 08 §4). The list ignores it.
    pub lanes: Lanes,
    /// How far back the board's done and canceled columns reach. The list ignores it.
    pub completed: Completed,
    /// The timeline's scale (plan 10 §4.2). Other pages ignore it.
    pub scale: TimeScale,
    /// The timeline draws links between rows.
    pub links: bool,
}

/// How many days the timeline fits across (plan 09 decision 2): metor-gpui's `plan::Scale`,
/// kept here so the saved display doesn't depend on the widget's types.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum TimeScale {
    Week,
    #[default]
    Month,
    Quarter,
    Year,
}

/// What the board's swimlanes split cards by (D24).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Lanes {
    #[default]
    None,
    Assignee,
    Priority,
    Repo,
    Parent,
    Cycle,
}

impl Lanes {
    pub const ALL: [Self; 6] = [Self::None, Self::Assignee, Self::Priority, Self::Repo, Self::Parent, Self::Cycle];

    pub fn label(self) -> &'static str {
        match self {
            Self::None => "No swimlanes",
            Self::Assignee => "Assignee",
            Self::Priority => "Priority",
            Self::Repo => "Repository",
            Self::Parent => "Parent issue",
            Self::Cycle => "Cycle",
        }
    }

    /// The list's grouping that splits issues the same way, for every lane kind but `Parent`.
    pub fn grouping(self) -> Option<Grouping> {
        match self {
            Self::Assignee => Some(Grouping::Assignee),
            Self::Priority => Some(Grouping::Priority),
            Self::Repo => Some(Grouping::Repo),
            Self::Cycle => Some(Grouping::Cycle),
            Self::None | Self::Parent => None,
        }
    }
}

/// Which closed issues the board's done and canceled columns show, by when they closed.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Completed {
    #[default]
    Days14,
    Days30,
    All,
}

impl Completed {
    pub const ALL: [Self; 3] = [Self::Days14, Self::Days30, Self::All];

    pub fn label(self) -> &'static str {
        match self {
            Self::Days14 => "Past 14 days",
            Self::Days30 => "Past 30 days",
            Self::All => "All",
        }
    }

    /// How many days back it reaches, or `None` for all time.
    pub fn days(self) -> Option<i64> {
        match self {
            Self::Days14 => Some(14),
            Self::Days30 => Some(30),
            Self::All => None,
        }
    }
}

/// How a list draws its rows, metor-ci's two list modes.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ListStyle {
    /// Each issue a bordered card tinted with its status color.
    Cards,
    /// Flat rows with dividers, the focused one highlighted across.
    #[default]
    Table,
}

impl Default for Display {
    fn default() -> Self {
        Self {
            grouping: Grouping::Status,
            order: Order::Manual,
            nested: true,
            show_closed: false,
            hidden: BTreeSet::new(),
            style: ListStyle::Table,
            lanes: Lanes::None,
            completed: Completed::Days14,
            scale: TimeScale::Month,
            links: true,
        }
    }
}

impl Display {
    /// The board's defaults (plan 08 §11): manual order, flat, no lanes, the status left off
    /// cards since the column says it.
    pub fn board() -> Self {
        Self {
            nested: false,
            hidden: BTreeSet::from([Prop::Status]),
            ..Self::default()
        }
    }

    /// The timeline's defaults: closed issues within the completed window show, faint.
    pub fn timeline() -> Self {
        Self { show_closed: true, ..Self::default() }
    }

    pub fn shows(&self, prop: Prop) -> bool {
        !self.hidden.contains(&prop)
    }
}

/// Which issues a list is about, before the query narrows them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    View(IssuesView),
    Mine(MyTab),
}

impl Scope {
    /// The key a list's display options and folded groups are saved under: one per view.
    pub fn key(self) -> String {
        match self {
            Self::View(v) => format!("issues:{}", v.as_str()),
            Self::Mine(t) => format!("my-issues:{}", t.as_str()),
        }
    }
}

/// One line of the list.
#[derive(Clone, Debug, PartialEq)]
pub enum Row {
    Header {
        /// What folding remembers the group by.
        key: String,
        label: String,
        count: usize,
        folded: bool,
        /// The group's status, priority or other value, for drawing its icon.
        value: GroupValue,
    },
    Item {
        issue: IssueId,
        /// How deep it nests under a parent, when sub-issues nest.
        depth: u8,
    },
}

/// A group's value.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum GroupValue {
    /// A status by its index in the workspace's ordered list; `None` is "No status".
    Status(Option<usize>),
    Assignee(Option<String>),
    Priority(Option<Priority>),
    Repo(String),
    Cycle(Option<usize>),
    Label(Option<String>),
    /// A board lane's parent issue; `None` is "No parent". The list never groups by it.
    Parent(Option<IssueId>),
    Results,
    All,
}

/// An issue as the list sees it: the pending view, borrowed when nothing is pending.
pub(crate) struct Entry<'a> {
    pub id: &'a IssueId,
    pub issue: Shown<'a, IssueHead>,
    pub item: Shown<'a, ProjectItem>,
}

/// A value as shown: borrowed, or the pending overlay's own where an edit changes it. Unlike
/// `Cow`, the owned value is boxed, so an [`Entry`] is 40 bytes rather than 600, which matters
/// when a board lays out 50,000 of them (plan 08 §13).
pub(crate) enum Shown<'a, T> {
    Borrowed(&'a T),
    Owned(Box<T>),
}

impl<T> std::ops::Deref for Shown<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        match self {
            Self::Borrowed(t) => t,
            Self::Owned(t) => t,
        }
    }
}

impl<'a> Entry<'a> {
    /// The entry for `issue`, a draft or an unarchived item, as the overlay shows it.
    pub(crate) fn of(replica: &'a Replica, pending: &'a Pending, issue: &IssueId) -> Option<Self> {
        if let Some((id, issue, item)) = pending.drafts().find(|(id, ..)| *id == issue) {
            return Some(Entry { id, issue: Shown::Borrowed(issue), item: Shown::Borrowed(item) });
        }
        replica.item_of(issue).filter(|item| !item.spec.archived).and_then(|item| Self::of_item(replica, pending, item))
    }

    fn of_item(replica: &'a Replica, pending: &'a Pending, item: &'a circular_types::Object<ProjectItem>) -> Option<Self> {
        let id = &item.spec.issue;
        let head = replica.issues.get(id)?;
        if !pending.touches(id) {
            return Some(Entry { id, issue: Shown::Borrowed(&head.spec), item: Shown::Borrowed(&item.spec) });
        }
        let view = pending.view(replica, id)?;
        Some(Entry { id, issue: Shown::Owned(Box::new(view.issue)), item: Shown::Owned(Box::new(view.item)) })
    }
}

impl Entry<'_> {
    pub(crate) fn category(&self, statuses: &[(String, StatusCategory)]) -> StatusCategory {
        let found = self
            .item
            .status
            .as_ref()
            .and_then(|s| statuses.iter().find(|(id, _)| id == s.as_ref()));
        match found {
            Some((_, c)) => *c,
            // No status: closed issues count as done, open ones as backlog.
            None if matches!(self.issue.state, IssueState::Closed { .. }) => StatusCategory::Done,
            None => StatusCategory::Backlog,
        }
    }
}

/// What [`layout`] reads.
pub struct Inputs<'a> {
    pub replica: &'a Replica,
    pub pending: &'a Pending,
    pub me: &'a UserId,
    pub scope: Scope,
    /// The query, resolved. `None` filters nothing.
    pub query: Option<&'a Resolved>,
    /// Text search results in the server's order: one "Results" group, still filtered here.
    pub results: Option<&'a [IssueId]>,
    pub display: &'a Display,
    /// Header keys the user folded.
    pub folded: &'a BTreeSet<String>,
}

/// The workspace's statuses in list order: by category, then as the Project orders them.
pub fn ordered_statuses(replica: &Replica) -> Vec<(String, StatusCategory, String)> {
    let Some(ws) = replica.workspace.as_ref() else {
        return Vec::new();
    };
    let mut statuses: Vec<_> = ws
        .spec
        .statuses
        .iter()
        .map(|s| (s.id.to_string(), s.category, s.name.clone()))
        .collect();
    statuses.sort_by_key(|(_, c, _)| category_rank(*c));
    statuses
}

fn category_rank(c: StatusCategory) -> usize {
    StatusCategory::ALL.iter().position(|x| *x == c).unwrap_or(0)
}

/// The rows to show.
pub fn layout(i: &Inputs) -> Vec<Row> {
    let statuses = ordered_statuses(i.replica);
    let by_id: Vec<(String, StatusCategory)> =
        statuses.iter().map(|(id, c, _)| (id.clone(), *c)).collect();
    let entries: Vec<Entry> = entries(i.replica, i.pending)
        .into_iter()
        .filter(|e| in_scope(e, i, &by_id))
        .filter(|e| i.query.is_none_or(|q| q.matches(e.id, &e.issue, &e.item)))
        .collect();

    if let Some(results) = i.results {
        let index: BTreeMap<&IssueId, &Entry> = entries.iter().map(|e| (e.id, e)).collect();
        let shown: Vec<&IssueId> = results.iter().filter(|id| index.contains_key(id)).collect();
        let key = "results".to_string();
        let folded = i.folded.contains(&key);
        let mut rows = vec![Row::Header {
            key,
            label: "Results".into(),
            count: shown.len(),
            folded,
            value: GroupValue::Results,
        }];
        if !folded {
            rows.extend(shown.into_iter().map(|id| Row::Item {
                issue: id.clone(),
                depth: 0,
            }));
        }
        return rows;
    }

    // With nesting, a sub-issue whose parent is shown sits under it instead of in a group.
    let visible: HashSet<&IssueId> = entries.iter().map(|e| e.id).collect();
    let nested_under = |e: &Entry| {
        i.display.nested && e.issue.parent.as_ref().is_some_and(|p| visible.contains(p))
    };
    let mut groups: BTreeMap<(usize, GroupValue), Vec<&Entry>> = BTreeMap::new();
    for e in entries.iter().filter(|e| !nested_under(e)) {
        let value = group_of(e, i.display.grouping, i.replica, &statuses);
        groups.entry((group_rank(&value, i.replica), value)).or_default().push(e);
    }
    let by_issue: BTreeMap<&IssueId, &Entry> = entries.iter().map(|e| (e.id, e)).collect();
    let mut rows = Vec::new();
    for ((_, value), mut members) in groups {
        members.sort_by(|a, b| compare(a, b, i.display.order));
        let mut items = Vec::new();
        for e in members {
            push_nested(e, 0, i, &by_issue, &mut items);
        }
        if i.display.grouping == Grouping::None {
            rows.extend(items);
            continue;
        }
        let key = group_key(&value, i.replica, &statuses);
        let folded = i.folded.contains(&key);
        rows.push(Row::Header {
            label: group_label(&value, i.replica, &statuses),
            key,
            count: items.len(),
            folded,
            value,
        });
        if !folded {
            rows.extend(items);
        }
    }
    rows
}

/// Every non-archived item's issue through the overlay, then the drafts (D103).
pub(crate) fn entries<'a>(replica: &'a Replica, pending: &'a Pending) -> Vec<Entry<'a>> {
    replica
        .items
        .values()
        .filter(|item| !item.spec.archived)
        .filter_map(|item| Entry::of_item(replica, pending, item))
        .chain(pending.drafts().map(|(id, issue, item)| Entry {
            id,
            issue: Shown::Borrowed(issue),
            item: Shown::Borrowed(item),
        }))
        .collect()
}

/// As [`entries`], for `issues` only (found through the replica's index), and every draft.
pub(crate) fn entries_for<'a>(
    replica: &'a Replica,
    pending: &'a Pending,
    issues: impl IntoIterator<Item = &'a IssueId>,
) -> Vec<Entry<'a>> {
    issues
        .into_iter()
        .filter_map(|id| replica.item_of(id))
        .filter(|item| !item.spec.archived)
        .filter_map(|item| Entry::of_item(replica, pending, item))
        .chain(pending.drafts().map(|(id, issue, item)| Entry {
            id,
            issue: Shown::Borrowed(issue),
            item: Shown::Borrowed(item),
        }))
        .collect()
}

/// `e`'s row, then its shown sub-issues' rows beneath it when nesting.
fn push_nested(
    e: &Entry,
    depth: u8,
    i: &Inputs,
    by_issue: &BTreeMap<&IssueId, &Entry>,
    out: &mut Vec<Row>,
) {
    out.push(Row::Item {
        issue: e.id.clone(),
        depth,
    });
    if !i.display.nested || depth >= 8 {
        return;
    }
    let mut children: Vec<&Entry> = e
        .issue
        .sub_issues
        .iter()
        .filter_map(|c| by_issue.get(c).copied())
        .collect();
    children.sort_by(|a, b| compare(a, b, i.display.order));
    for c in children {
        push_nested(c, depth + 1, i, by_issue, out);
    }
}

pub(crate) fn in_scope(e: &Entry, i: &Inputs, statuses: &[(String, StatusCategory)]) -> bool {
    let category = e.category(statuses);
    match i.scope {
        Scope::View(IssuesView::All) => true,
        Scope::View(IssuesView::Backlog) => category == StatusCategory::Backlog,
        Scope::View(IssuesView::Active) => match category {
            StatusCategory::Unstarted | StatusCategory::Started => true,
            StatusCategory::Done | StatusCategory::Canceled => i.display.show_closed,
            StatusCategory::Backlog => false,
        },
        Scope::Mine(MyTab::Assigned) => e.issue.assignees.contains(i.me),
        Scope::Mine(MyTab::Created) => e.issue.author.as_ref() == Some(i.me),
    }
}

pub(crate) fn group_of(
    e: &Entry,
    grouping: Grouping,
    replica: &Replica,
    statuses: &[(String, StatusCategory, String)],
) -> GroupValue {
    match grouping {
        Grouping::Status => GroupValue::Status(
            e.item
                .status
                .as_ref()
                .and_then(|s| statuses.iter().position(|(id, ..)| id == s.as_ref())),
        ),
        Grouping::Assignee => GroupValue::Assignee(
            e.issue
                .assignees
                .iter()
                .filter_map(|u| replica.users.get(u).map(|u| u.spec.login.clone()))
                .min(),
        ),
        Grouping::Priority => GroupValue::Priority(e.item.priority),
        Grouping::Repo => GroupValue::Repo(
            replica
                .repos
                .get(&e.issue.repo)
                .map_or_else(String::new, |r| r.spec.name.clone()),
        ),
        Grouping::Cycle => GroupValue::Cycle(e.item.cycle.as_ref().and_then(|c| {
            let ws = replica.workspace.as_ref()?;
            ws.spec.iterations.iter().position(|it| &it.id == c)
        })),
        Grouping::Label => GroupValue::Label(
            e.issue
                .labels
                .iter()
                .filter_map(|l| replica.labels.get(l).map(|l| l.spec.name.clone()))
                .min(),
        ),
        Grouping::None => GroupValue::All,
    }
}

/// Where a group goes: "none" groups go last, except "No status", which sits with the backlog.
pub(crate) fn group_rank(value: &GroupValue, replica: &Replica) -> usize {
    match value {
        GroupValue::Status(None) => 0,
        GroupValue::Status(Some(n)) => n + 1,
        GroupValue::Priority(Some(p)) => Priority::ALL.iter().position(|x| x == p).unwrap_or(0),
        GroupValue::Cycle(Some(n)) => {
            // Newest cycle first: current and upcoming work above the past.
            let len = replica
                .workspace
                .as_ref()
                .map_or(0, |w| w.spec.iterations.len());
            len.saturating_sub(*n)
        }
        GroupValue::Priority(None)
        | GroupValue::Parent(None)
        | GroupValue::Cycle(None)
        | GroupValue::Assignee(None)
        | GroupValue::Label(None) => usize::MAX,
        _ => 1,
    }
}

/// What folding remembers a group by: stable across status reorderings.
pub(crate) fn group_key(value: &GroupValue, replica: &Replica, statuses: &[(String, StatusCategory, String)]) -> String {
    match value {
        GroupValue::Status(Some(n)) => format!("status:{}", statuses[*n].0),
        GroupValue::Cycle(Some(n)) => {
            let ws = replica.workspace.as_ref();
            let id = ws.and_then(|w| w.spec.iterations.get(*n)).map(|it| it.id.to_string());
            format!("cycle:{}", id.unwrap_or_default())
        }
        GroupValue::Parent(Some(p)) => format!("parent:{p}"),
        other => format!("{other:?}"),
    }
}

pub(crate) fn group_label(value: &GroupValue, replica: &Replica, statuses: &[(String, StatusCategory, String)]) -> String {
    match value {
        GroupValue::Status(Some(n)) => statuses[*n].2.clone(),
        GroupValue::Status(None) => "No status".into(),
        GroupValue::Assignee(Some(login)) => login.clone(),
        GroupValue::Assignee(None) => "No assignee".into(),
        GroupValue::Priority(Some(p)) => priority_label(*p).into(),
        GroupValue::Priority(None) => "No priority".into(),
        GroupValue::Repo(name) => name.clone(),
        GroupValue::Cycle(Some(n)) => replica
            .workspace
            .as_ref()
            .and_then(|w| w.spec.iterations.get(*n))
            .map_or_else(String::new, |it| it.title.clone()),
        GroupValue::Cycle(None) => "No cycle".into(),
        GroupValue::Label(Some(name)) => name.clone(),
        GroupValue::Label(None) => "No label".into(),
        GroupValue::Parent(Some(p)) => replica.issues.get(p).map_or_else(String::new, |i| i.spec.title.clone()),
        GroupValue::Parent(None) => "No parent".into(),
        GroupValue::Results => "Results".into(),
        GroupValue::All => String::new(),
    }
}

/// A priority's name.
pub fn priority_label(p: Priority) -> &'static str {
    match p {
        Priority::Urgent => "Urgent",
        Priority::High => "High",
        Priority::Medium => "Medium",
        Priority::Low => "Low",
    }
}

/// Orders two issues by `order`, falling back to the Project's position so ties keep the board's
/// order. Missing values sort last.
pub(crate) fn compare(a: &Entry, b: &Entry, order: Order) -> Ordering {
    fn last<T: Ord>(a: Option<T>, b: Option<T>) -> Ordering {
        match (a, b) {
            (Some(a), Some(b)) => a.cmp(&b),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        }
    }
    let rank = |p: Option<Priority>| p.map(|p| Priority::ALL.iter().position(|x| *x == p));
    let first = match order {
        Order::Manual => Ordering::Equal,
        Order::Priority => last(rank(a.item.priority), rank(b.item.priority)),
        Order::Updated => b.issue.github_updated_at.cmp(&a.issue.github_updated_at),
        Order::Created => b.issue.github_created_at.cmp(&a.issue.github_created_at),
        Order::Target => last(a.item.target, b.item.target),
        // Biggest first.
        Order::Estimate => last(
            b.item.estimate.map(|e| -(e * 1000.0) as i64).map(std::cmp::Reverse),
            a.item.estimate.map(|e| -(e * 1000.0) as i64).map(std::cmp::Reverse),
        )
        .reverse(),
    };
    first.then_with(|| a.item.position.cmp(&b.item.position))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use chrono::{DateTime, Utc};
    use circular_types::api::SnapshotLine;
    use circular_types::*;

    pub(crate) fn t(h: u32) -> DateTime<Utc> {
        format!("2026-12-12T{h:02}:00:00Z").parse().unwrap()
    }

    fn obj<T: Spec>(id: T::Id, spec: T) -> Object<T> {
        Object {
            id,
            version: 1,
            created_at: t(0),
            updated_at: t(0),
            derived: Default::default(),
            spec,
        }
    }

    fn ws() -> WorkspaceId {
        WorkspaceId::from("ws_1".to_owned())
    }

    fn workspace() -> Object<Workspace> {
        let spec: Workspace = serde_json::from_value(serde_json::json!({
            "name": "Metor",
            "project": {"id": "PVT_1", "owner": "metor-io", "number": 1, "title": "Roadmap"},
            "installation_id": 1,
            "mapping": {},
            "statuses": [
                {"id": "done", "name": "Done", "color": "GREEN", "category": "done"},
                {"id": "todo", "name": "Todo", "color": "GRAY", "category": "unstarted"},
                {"id": "doing", "name": "In Progress", "color": "YELLOW", "category": "started"},
                {"id": "later", "name": "Backlog", "color": "GRAY", "category": "backlog"},
            ],
            "estimate_scale": "fibonacci",
        }))
        .unwrap();
        obj(ws(), spec)
    }

    pub(crate) struct Issue_ {
        pub id: &'static str,
        pub status: Option<&'static str>,
        pub priority: Option<Priority>,
        pub position: &'static str,
        pub assignee: Option<&'static str>,
        pub parent: Option<&'static str>,
        pub updated: u32,
        /// The hour of 2026-12-12 it closed, if it did.
        pub closed: Option<u32>,
        /// The Project's start and target dates, as `YYYY-MM-DD`.
        pub start: Option<&'static str>,
        pub target: Option<&'static str>,
        /// Native "blocked by" dependencies, by id.
        pub blocked_by: Vec<&'static str>,
    }

    pub(crate) fn issue(id: &'static str, status: Option<&'static str>, position: &'static str) -> Issue_ {
        Issue_ {
            id,
            status,
            priority: None,
            position,
            assignee: None,
            parent: None,
            updated: 0,
            closed: None,
            start: None,
            target: None,
            blocked_by: Vec::new(),
        }
    }

    pub(crate) fn replica(issues: &[Issue_]) -> Replica {
        let mut lines = vec![
            SnapshotLine::Header {
                version: 1,
                workspace: ws(),
            },
            SnapshotLine::Workspace(workspace()),
        ];
        for u in ["alice", "bob"] {
            lines.push(SnapshotLine::User(obj(
                UserId::from(format!("U_{u}")),
                User {
                    login: u.into(),
                    name: None,
                    avatar_url: String::new(),
                    bot: false,
                    reviewer: circular_types::pull::ReviewerKind::Human,
                },
            )));
        }
        // Indexed first, so a large replica (the board's timing test) builds in linear time.
        let mut subs_of: std::collections::HashMap<&str, Vec<IssueId>> = Default::default();
        for c in issues {
            if let Some(p) = c.parent {
                subs_of.entry(p).or_default().push(IssueId::from(c.id.to_owned()));
            }
        }
        for x in issues {
            let id = IssueId::from(x.id.to_owned());
            let subs = subs_of.remove(x.id).unwrap_or_default();
            let head: IssueHead = serde_json::from_value(serde_json::json!({
                "repo": "R_1",
                "number": 1,
                "title": x.id,
                "meta": {"state": "absent"},
                "state": match x.closed {
                    Some(_) => serde_json::json!({"state": "closed", "reason": "completed"}),
                    None => serde_json::json!({"state": "open"}),
                },
                "closed_at": x.closed.map(t),
                "assignees": x.assignee.map(|a| vec![format!("U_{a}")]).unwrap_or_default(),
                "parent": x.parent,
                "sub_issues": subs,
                "blocked_by": x.blocked_by,
                "github_created_at": t(0),
                "github_updated_at": t(x.updated),
                "comment_count": 0,
            }))
            .unwrap_or_else(|e| panic!("{e}"));
            lines.push(SnapshotLine::Issue(obj(id.clone(), head)));
            lines.push(SnapshotLine::ProjectItem(obj(
                ProjectItemId::from(format!("PVTI_{}", x.id)),
                ProjectItem {
                    workspace: ws(),
                    issue: id,
                    status: x.status.map(|s| OptionId::from(s.to_owned())),
                    priority: x.priority,
                    estimate: None,
                    start: x.start.map(|d| d.parse().unwrap()),
                    target: x.target.map(|d| d.parse().unwrap()),
                    cycle: None,
                    position: x.position.into(),
                    fields: Default::default(),
                    archived: false,
                },
            )));
        }
        let count = lines.len() as u64 - 1;
        lines.push(SnapshotLine::End { count });
        Replica::load(lines).unwrap()
    }

    fn show(rows: &[Row]) -> Vec<String> {
        rows.iter()
            .map(|r| match r {
                Row::Header { label, count, folded, .. } => {
                    format!("# {label} {count}{}", if *folded { " folded" } else { "" })
                }
                Row::Item { issue, depth } => format!("{}{issue}", "  ".repeat(*depth as usize)),
            })
            .collect()
    }

    fn run(replica: &Replica, scope: Scope, display: &Display, folded: &[&str]) -> Vec<String> {
        let folded: BTreeSet<String> = folded.iter().map(|s| s.to_string()).collect();
        show(&layout(&Inputs {
            replica,
            pending: &Pending::default(),
            me: &UserId::from("U_alice".to_owned()),
            scope,
            query: None,
            results: None,
            display,
            folded: &folded,
        }))
    }

    fn sample() -> Replica {
        replica(&[
            issue("I_a", Some("todo"), "c"),
            issue("I_b", Some("todo"), "a"),
            issue("I_c", Some("doing"), "b"),
            issue("I_d", Some("done"), "d"),
            issue("I_e", Some("later"), "e"),
            issue("I_f", None, "f"),
        ])
    }

    #[test]
    fn views_and_status_groups() {
        let r = sample();
        let d = Display::default();
        // Unstarted before started, whatever the Project's option order; manual order within.
        assert_eq!(
            run(&r, Scope::View(IssuesView::Active), &d, &[]),
            ["# Todo 2", "I_b", "I_a", "# In Progress 1", "I_c"]
        );
        assert_eq!(
            run(&r, Scope::View(IssuesView::Backlog), &d, &[]),
            ["# No status 1", "I_f", "# Backlog 1", "I_e"]
        );
        assert_eq!(
            run(&r, Scope::View(IssuesView::All), &d, &[]),
            [
                "# No status 1", "I_f", "# Backlog 1", "I_e", "# Todo 2", "I_b", "I_a",
                "# In Progress 1", "I_c", "# Done 1", "I_d"
            ]
        );
        let closed = Display {
            show_closed: true,
            ..Display::default()
        };
        assert_eq!(run(&r, Scope::View(IssuesView::Active), &closed, &[]).last().unwrap(), "I_d");
    }

    #[test]
    fn folding_and_no_grouping() {
        let r = sample();
        let folded = run(&r, Scope::View(IssuesView::Active), &Display::default(), &["status:todo"]);
        assert_eq!(folded, ["# Todo 2 folded", "# In Progress 1", "I_c"]);
        let flat = Display {
            grouping: Grouping::None,
            ..Display::default()
        };
        assert_eq!(run(&r, Scope::View(IssuesView::Active), &flat, &[]), ["I_b", "I_c", "I_a"]);
    }

    #[test]
    fn other_groupings_and_orders() {
        let mut a = issue("I_a", Some("todo"), "a");
        a.priority = Some(Priority::Low);
        a.assignee = Some("bob");
        a.updated = 3;
        let mut b = issue("I_b", Some("todo"), "b");
        b.priority = Some(Priority::Urgent);
        b.assignee = Some("alice");
        b.updated = 1;
        let mut c = issue("I_c", Some("todo"), "c");
        c.updated = 2;
        let r = replica(&[a, b, c]);
        let by = |grouping, order| Display {
            grouping,
            order,
            ..Display::default()
        };
        let active = Scope::View(IssuesView::Active);
        assert_eq!(
            run(&r, active, &by(Grouping::Priority, Order::Manual), &[]),
            ["# Urgent 1", "I_b", "# Low 1", "I_a", "# No priority 1", "I_c"]
        );
        assert_eq!(
            run(&r, active, &by(Grouping::Assignee, Order::Manual), &[]),
            ["# alice 1", "I_b", "# bob 1", "I_a", "# No assignee 1", "I_c"]
        );
        assert_eq!(run(&r, active, &by(Grouping::None, Order::Priority), &[]), ["I_b", "I_a", "I_c"]);
        assert_eq!(run(&r, active, &by(Grouping::None, Order::Updated), &[]), ["I_a", "I_c", "I_b"]);
        // My issues: assigned to alice.
        assert_eq!(
            run(&r, Scope::Mine(MyTab::Assigned), &by(Grouping::None, Order::Manual), &[]),
            ["I_b"]
        );
    }

    #[test]
    fn nesting_and_results() {
        let mut child = issue("I_child", Some("doing"), "z");
        child.parent = Some("I_parent");
        let r = replica(&[issue("I_parent", Some("todo"), "a"), child, issue("I_other", Some("todo"), "b")]);
        let active = Scope::View(IssuesView::Active);
        let flat = Display {
            nested: false,
            ..Display::default()
        };
        assert_eq!(
            run(&r, active, &flat, &[]),
            ["# Todo 2", "I_parent", "I_other", "# In Progress 1", "I_child"]
        );
        // Nested is the default, as Linear's.
        let nested = Display::default();
        assert_eq!(
            run(&r, active, &nested, &[]),
            ["# Todo 3", "I_parent", "  I_child", "I_other"]
        );
        // Results keep the server's order and drop what the scope excludes.
        let results = [
            IssueId::from("I_other".to_owned()),
            IssueId::from("I_gone".to_owned()),
            IssueId::from("I_parent".to_owned()),
        ];
        let rows = layout(&Inputs {
            replica: &r,
            pending: &Pending::default(),
            me: &UserId::from("U_alice".to_owned()),
            scope: active,
            query: None,
            results: Some(&results),
            display: &Display::default(),
            folded: &BTreeSet::new(),
        });
        assert_eq!(show(&rows), ["# Results 2", "I_other", "I_parent"]);
    }
}
