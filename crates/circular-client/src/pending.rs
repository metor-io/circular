//! [`Pending`]: edits shown before the server confirms them (plan 05 §7).
//!
//! The overlay sits beside the [`Replica`] rather than in it, so the replica only ever holds
//! what GitHub holds. A confirmed edit stays in the overlay until the replica has caught up with
//! the versions the server returned, so the view never flickers back to the old value.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use circular_types::api::IssueHead;
use circular_types::schedule::{Change, Graph, Shift, Task};
use circular_types::{
    Chart, ChartId, CreateIssue, IssueId, IssuePatch, IssueState, MetaState, Object, ProjectItem,
    UpdateChart, WorkspaceId, WriteResult, position,
};

use crate::{ChartEdit, Error, Replica};

mod pull;
pub use pull::PullEdit;

/// One pending edit's handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PendingId(u64);

/// An issue as the user should see it: the replica with every pending edit applied in order.
#[derive(Clone, Debug, PartialEq)]
pub struct IssueView {
    pub issue: IssueHead,
    pub item: ProjectItem,
    /// The description, if the replica holds it or a pending edit sets it.
    pub prose: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
struct Entry {
    id: PendingId,
    issue: IssueId,
    patch: IssuePatch,
    /// The patch that undoes this one, against the view it was applied to.
    inverse: IssuePatch,
    /// The issue and item versions the server answered with, once it has.
    landed: Option<(i64, i64)>,
    /// A move's board key, computed once against the keys shown when it was applied, so a card
    /// placed after another pending move lands where that card shows.
    key: Option<String>,
}

/// An issue being created, shown before GitHub has given it a number (D103).
#[derive(Clone, Debug, PartialEq)]
struct Draft {
    id: IssueId,
    issue: IssueHead,
    item: ProjectItem,
    /// The issue GitHub created, once the server has answered: the draft goes when the replica
    /// holds it.
    landed: Option<IssueId>,
}

/// A chart edit not yet confirmed.
#[derive(Clone, Debug, PartialEq)]
struct ChartEntry {
    id: PendingId,
    chart: ChartId,
    edit: ChartEdit,
    /// Whether the request in flight carries it.
    sent: bool,
}

/// Edits sent but not yet in the replica, and issues being created.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pending {
    next: u64,
    entries: Vec<Entry>,
    drafts: Vec<Draft>,
    /// Chart edits, oldest first (D119).
    chart_edits: Vec<ChartEntry>,
    /// Charts as the server last answered, until the replica catches up with them.
    chart_bases: BTreeMap<ChartId, Object<Chart>>,
    /// Charts with a request in flight: one at a time, so each is based on the last.
    chart_sending: BTreeSet<ChartId>,
    /// Deleted charts, and whether the server has confirmed it.
    chart_deletes: BTreeMap<ChartId, bool>,
    /// Pull request edits, oldest first (plan 16 §9).
    pull_entries: Vec<pull::PullEntry>,
}

impl Pending {
    /// Shows `patch` on `issue` at once. Returns `None` if the replica doesn't hold the issue.
    pub fn apply(
        &mut self,
        replica: &Replica,
        issue: &IssueId,
        patch: IssuePatch,
    ) -> Option<PendingId> {
        if self.is_draft(issue) {
            return None;
        }
        let before = self.view(replica, issue)?;
        let mut inverse = patch.inverse(&before.issue, &before.item);
        let mut key = None;
        if let Some(m) = &patch.position {
            let shown = self.keys(replica);
            // Undoing a move puts the card back after the card that showed before it.
            inverse.position = Some(circular_types::Move {
                after: preceding(&shown, &before.item.position),
            });
            key = Some(key_after(&shown, m.after.as_ref(), issue));
        }
        let id = PendingId(self.next);
        self.next += 1;
        self.entries.push(Entry {
            id,
            issue: issue.clone(),
            patch,
            inverse,
            landed: None,
            key,
        });
        Some(id)
    }

    /// Records the server's answer. A success stays shown until [`Self::settle`] sees the
    /// replica reach its versions; a failure is dropped, which rolls the view back.
    pub fn resolve<E>(&mut self, id: PendingId, result: Result<&WriteResult, E>) {
        match result {
            Ok(r) => {
                if let Some(e) = self.entries.iter_mut().find(|e| e.id == id) {
                    e.landed = Some((r.issue.version, r.item.version));
                }
            }
            Err(_) => self.entries.retain(|e| e.id != id),
        }
    }

    /// Drops confirmed edits the replica has caught up with. Call after applying frames.
    pub fn settle(&mut self, replica: &Replica) {
        self.settle_pulls(replica);
        self.chart_bases.retain(|id, base| {
            replica
                .charts
                .get(id)
                .is_none_or(|c| c.version < base.version)
        });
        self.chart_deletes
            .retain(|id, landed| !*landed || replica.charts.contains_key(id));
        self.drafts.retain(|d| {
            d.landed
                .as_ref()
                .is_none_or(|id| !(replica.issues.contains_key(id) && replica.item_of(id).is_some()))
        });
        self.entries.retain(|e| {
            let Some((issue_v, item_v)) = e.landed else {
                return true;
            };
            let issue = replica.issues.get(&e.issue).map(|o| o.version);
            let item = replica.item_of(&e.issue).map(|o| o.version);
            !(issue.is_some_and(|v| v >= issue_v) && item.is_some_and(|v| v >= item_v))
        });
    }

    /// The patch that undoes `id`, to send as a new edit. A description undo carries the
    /// edited prose as its base, so a later edit on GitHub makes it a conflict, not a silent
    /// overwrite.
    pub fn undo(&self, id: PendingId) -> Option<(IssueId, IssuePatch)> {
        self.entries
            .iter()
            .find(|e| e.id == id)
            .map(|e| (e.issue.clone(), e.inverse.clone()))
    }

    /// Shows `create` as a draft issue in `workspace` at once, and returns the draft's id. The
    /// draft has no number and takes no edits; [`Self::created`] records what became of it.
    pub fn draft(
        &mut self,
        replica: &Replica,
        create: &CreateIssue,
        workspace: &WorkspaceId,
        now: DateTime<Utc>,
    ) -> IssueId {
        let shown_first = self.keys(replica).into_values().min();
        let id = IssueId::from(format!("draft_{}", self.next));
        self.next += 1;
        let mut issue = IssueHead {
            repo: create.repo.clone(),
            number: 0,
            former_refs: Vec::new(),
            title: create.title.clone(),
            meta: MetaState::Absent,
            state: IssueState::Open,
            author: None,
            assignees: Vec::new(),
            labels: Vec::new(),
            milestone: None,
            issue_type: None,
            parent: None,
            sub_issues: Vec::new(),
            blocked_by: Vec::new(),
            comment_count: 0,
            github_created_at: now,
            github_updated_at: now,
            closed_at: None,
        };
        let mut item = ProjectItem {
            workspace: workspace.clone(),
            issue: id.clone(),
            status: None,
            priority: None,
            estimate: None,
            start: None,
            target: None,
            cycle: None,
            // Above every shown key: the server adds a created issue at the top of the Project.
            position: position::between(None, shown_first.as_deref()),
            fields: Default::default(),
            archived: false,
        };
        create.patch.apply(&mut issue, &mut item);
        self.drafts.push(Draft {
            id: id.clone(),
            issue,
            item,
            landed: None,
        });
        id
    }

    /// Records the server's answer to draft `id`. A created issue keeps the draft shown until
    /// [`Self::settle`] sees the real one in the replica; a failure drops it.
    pub fn created<E>(&mut self, id: &IssueId, result: Result<&WriteResult, E>) {
        match result {
            Ok(r) => {
                if let Some(d) = self.drafts.iter_mut().find(|d| d.id == *id) {
                    d.landed = Some(r.issue.id.clone());
                }
            }
            Err(_) => self.drafts.retain(|d| d.id != *id),
        }
    }

    /// Whether `id` is a draft, not yet an issue on GitHub.
    pub fn is_draft(&self, id: &IssueId) -> bool {
        self.drafts.iter().any(|d| d.id == *id)
    }

    /// The drafts, oldest first, with how they show.
    pub fn drafts(&self) -> impl Iterator<Item = (&IssueId, &IssueHead, &ProjectItem)> {
        self.drafts.iter().map(|d| (&d.id, &d.issue, &d.item))
    }

    /// Drops edit `id` from the view, as a failure does: a bulk edit's entries once its job
    /// has finished, since the replica then holds what the job wrote.
    pub fn discard(&mut self, id: PendingId) {
        self.entries.retain(|e| e.id != id);
    }

    /// Whether any edit to `issue` is still pending.
    pub fn touches(&self, issue: &IssueId) -> bool {
        self.entries.iter().any(|e| e.issue == *issue)
    }

    /// Whether no edit or draft is pending.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
            && self.drafts.is_empty()
            && self.chart_edits.is_empty()
            && self.chart_bases.is_empty()
            && self.chart_deletes.is_empty()
            && self.pull_entries.is_empty()
    }

    /// Every card's board key as shown: the replica's, with pending moves and drafts.
    fn keys(&self, replica: &Replica) -> BTreeMap<IssueId, String> {
        // Only well-formed keys: `between` refuses anything else.
        let mut shown: BTreeMap<IssueId, String> = replica
            .items
            .values()
            .filter(|o| position::is_valid(&o.spec.position))
            .map(|o| (o.spec.issue.clone(), o.spec.position.clone()))
            .collect();
        for e in &self.entries {
            if let Some(k) = &e.key {
                shown.insert(e.issue.clone(), k.clone());
            }
        }
        for d in &self.drafts {
            shown.insert(d.id.clone(), d.item.position.clone());
        }
        shown
    }

    /// `issue` from the replica with every pending edit applied in order.
    pub fn view(&self, replica: &Replica, issue: &IssueId) -> Option<IssueView> {
        if let Some(d) = self.drafts.iter().find(|d| d.id == *issue) {
            return Some(IssueView {
                issue: d.issue.clone(),
                item: d.item.clone(),
                prose: None,
            });
        }
        let mut view = IssueView {
            issue: replica.issues.get(issue)?.spec.clone(),
            item: replica.item_of(issue)?.spec.clone(),
            prose: replica.bodies.get(issue).map(|(_, p)| p.clone()),
        };
        for e in self.entries.iter().filter(|e| e.issue == *issue) {
            e.patch.apply(&mut view.issue, &mut view.item);
            if let Some(b) = &e.patch.body {
                view.prose = Some(b.prose.clone());
            }
            if let Some(k) = &e.key {
                view.item.position = k.clone();
            }
        }
        Some(view)
    }
}

/// Scheduling (plan 10 §5, D116).
impl Pending {
    /// Shows a schedule at once (D103): `change` on its issue, then each move's dates, as
    /// pending edits. Returns their ids, to discard once the schedule's job has finished, as a
    /// bulk edit's are. A link whose predecessor the replica doesn't hold isn't shown.
    pub fn schedule(&mut self, replica: &Replica, change: &Change, moves: &[Shift]) -> Vec<PendingId> {
        let mut shown = Vec::new();
        let predecessor = match change {
            Change::Dates { .. } => None,
            Change::Link { predecessor, .. } | Change::Unlink { predecessor, .. } => {
                replica.issue_ref(predecessor)
            }
        };
        let patch = self.view(replica, change.issue()).and_then(|v| {
            change.patch(&v.issue, predecessor.as_ref(), |r| replica.resolve(r))
        });
        if let Some(patch) = patch.filter(|p| !p.is_empty()) {
            shown.extend(self.apply(replica, change.issue(), patch));
        }
        for m in moves {
            shown.extend(self.apply(replica, &m.issue, m.patch()));
        }
        shown
    }

    /// The scheduling graph of the issues as shown: every Project issue in the replica with
    /// the pending edits applied, in id order, as the server builds its own.
    pub fn graph(&self, replica: &Replica) -> Graph {
        let touched: BTreeSet<&IssueId> = self.entries.iter().map(|e| &e.issue).collect();
        let tasks = replica.issues.iter().filter_map(|(id, head)| {
            if touched.contains(id) {
                let v = self.view(replica, id)?;
                return Some(Task::new(id.clone(), &v.issue, &v.item));
            }
            let item = replica.item_of(id)?;
            Some(Task::new(id.clone(), &head.spec, &item.spec))
        });
        Graph::new(tasks, |r| replica.resolve(r))
    }
}

/// Charts (plan 10 §3, D119). Edits are kept as operations and sent one request at a time per
/// chart, each against the version the last answer left, so a refusal as stale replays them on
/// the newer chart.
///
/// The loop a view runs: [`Self::edit_chart`], then while [`Self::chart_request`] gives a
/// request, send it with `PUT …/charts/{id}` and pass the answer to [`Self::chart_saved`].
impl Pending {
    /// The chart as the server last gave it: the replica's, or a newer answer.
    fn chart_base<'a>(&'a self, replica: &'a Replica, id: &ChartId) -> Option<&'a Object<Chart>> {
        let held = replica.charts.get(id);
        match (held, self.chart_bases.get(id)) {
            (Some(h), Some(b)) if b.version > h.version => Some(b),
            (Some(h), _) => Some(h),
            (None, b) => b,
        }
    }

    /// Chart `id` as the user should see it, or `None` if there is none or it is being
    /// deleted.
    pub fn chart(&self, replica: &Replica, id: &ChartId) -> Option<Chart> {
        if self.chart_deletes.contains_key(id) {
            return None;
        }
        let mut chart = self.chart_base(replica, id)?.spec.clone();
        for e in self.chart_edits.iter().filter(|e| e.chart == *id) {
            e.edit.apply(&mut chart);
        }
        Some(chart)
    }

    /// Every chart as the user should see it.
    pub fn charts(&self, replica: &Replica) -> BTreeMap<ChartId, Chart> {
        replica
            .charts
            .keys()
            .chain(self.chart_bases.keys())
            .filter_map(|id| Some((id.clone(), self.chart(replica, id)?)))
            .collect()
    }

    /// Shows `edit` on chart `id` at once. `None` if the chart isn't shown.
    pub fn edit_chart(&mut self, replica: &Replica, id: &ChartId, edit: ChartEdit) -> Option<PendingId> {
        self.chart(replica, id)?;
        let pending = PendingId(self.next);
        self.next += 1;
        self.chart_edits.push(ChartEntry {
            id: pending,
            chart: id.clone(),
            edit,
            sent: false,
        });
        Some(pending)
    }

    /// The request that saves chart `id`'s unsent edits, or `None` when there are none or a
    /// request for the chart is still in flight. Its edits count as sent until
    /// [`Self::chart_saved`].
    pub fn chart_request(&mut self, replica: &Replica, id: &ChartId) -> Option<UpdateChart> {
        if self.chart_sending.contains(id)
            || !self.chart_edits.iter().any(|e| e.chart == *id && !e.sent)
        {
            return None;
        }
        let base = self.chart_base(replica, id)?.version;
        let chart = self.chart(replica, id)?;
        for e in self.chart_edits.iter_mut().filter(|e| e.chart == *id) {
            e.sent = true;
        }
        self.chart_sending.insert(id.clone());
        Some(UpdateChart {
            base_version: base,
            name: chart.name,
            rows: chart.rows,
        })
    }

    /// Records the answer to chart `id`'s request, or a created chart, which then shows before
    /// the stream brings it. A saved chart becomes the base of later edits; one refused as
    /// `chart_stale` replays the edits on the chart the error carries; any other failure drops
    /// them, which rolls the view back. Returns whether another request is due.
    pub fn chart_saved(&mut self, id: &ChartId, result: Result<&Object<Chart>, &Error>) -> bool {
        self.chart_sending.remove(id);
        let base = match result {
            Ok(chart) => {
                self.chart_edits.retain(|e| !(e.chart == *id && e.sent));
                Some(chart.clone())
            }
            Err(e) => match e.stale_chart() {
                Some(current) => {
                    for e in self.chart_edits.iter_mut().filter(|e| e.chart == *id) {
                        e.sent = false;
                    }
                    Some(current)
                }
                None => {
                    self.chart_edits.retain(|e| !(e.chart == *id && e.sent));
                    None
                }
            },
        };
        if let Some(b) = base
            && self.chart_bases.get(id).is_none_or(|o| o.version < b.version)
        {
            self.chart_bases.insert(id.clone(), b);
        }
        self.chart_edits.iter().any(|e| e.chart == *id)
    }

    /// Hides chart `id` at once, while `DELETE …/charts/{id}` runs.
    pub fn delete_chart(&mut self, id: &ChartId) {
        self.chart_deletes.insert(id.clone(), false);
        self.chart_edits.retain(|e| e.chart != *id);
    }

    /// Records the answer to deleting chart `id`: a failure shows it again.
    pub fn chart_deleted(&mut self, id: &ChartId, result: Result<(), &Error>) {
        match result {
            Ok(()) => {
                self.chart_deletes.insert(id.clone(), true);
                self.chart_bases.remove(id);
            }
            Err(_) => {
                self.chart_deletes.remove(id);
            }
        }
    }
}

/// The issue whose card shows just before `key`.
fn preceding(shown: &BTreeMap<IssueId, String>, key: &str) -> Option<IssueId> {
    shown
        .iter()
        .filter(|(_, k)| k.as_str() < key)
        .max_by(|a, b| a.1.cmp(b.1))
        .map(|(i, _)| i.clone())
}

/// A board key just after `after`'s shown card, or first, skipping `own`.
fn key_after(shown: &BTreeMap<IssueId, String>, after: Option<&IssueId>, own: &IssueId) -> String {
    let lower = after.and_then(|a| shown.get(a));
    let upper = shown
        .iter()
        .filter(|(i, k)| *i != own && lower.is_none_or(|l| *k > l))
        .map(|(_, k)| k)
        .min();
    position::between(lower.map(String::as_str), upper.map(String::as_str))
}
