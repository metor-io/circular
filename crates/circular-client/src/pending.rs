//! [`Pending`]: edits shown before the server confirms them (plan 05 §7).
//!
//! The overlay sits beside the [`Replica`] rather than in it, so the replica only ever holds
//! what GitHub holds. A confirmed edit stays in the overlay until the replica has caught up with
//! the versions the server returned, so the view never flickers back to the old value.

use circular_types::api::IssueHead;
use circular_types::{IssueId, IssuePatch, ProjectItem, WriteResult, position};

use crate::Replica;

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
}

/// Edits sent but not yet in the replica.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pending {
    next: u64,
    entries: Vec<Entry>,
}

impl Pending {
    /// Shows `patch` on `issue` at once. Returns `None` if the replica doesn't hold the issue.
    pub fn apply(
        &mut self,
        replica: &Replica,
        issue: &IssueId,
        patch: IssuePatch,
    ) -> Option<PendingId> {
        let before = self.view(replica, issue)?;
        let mut inverse = patch.inverse(&before.issue, &before.item);
        if patch.position.is_some() {
            // Undoing a move puts the card back after the item that preceded it.
            inverse.position = Some(circular_types::Move {
                after: preceding(replica, &before.item),
            });
        }
        let id = PendingId(self.next);
        self.next += 1;
        self.entries.push(Entry {
            id,
            issue: issue.clone(),
            patch,
            inverse,
            landed: None,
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

    /// Whether any edit to `issue` is still pending.
    pub fn touches(&self, issue: &IssueId) -> bool {
        self.entries.iter().any(|e| e.issue == *issue)
    }

    /// Whether no edit is pending.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// `issue` from the replica with every pending edit applied in order.
    pub fn view(&self, replica: &Replica, issue: &IssueId) -> Option<IssueView> {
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
            if let Some(m) = &e.patch.position {
                view.item.position = position_after(replica, m.after.as_ref(), issue);
            }
        }
        Some(view)
    }
}

/// The issue whose item comes just before `item` in board order.
fn preceding(replica: &Replica, item: &ProjectItem) -> Option<IssueId> {
    replica
        .items
        .values()
        .filter(|o| o.spec.position < item.position)
        .max_by(|a, b| a.spec.position.cmp(&b.spec.position))
        .map(|o| o.spec.issue.clone())
}

/// A board key just after `after`'s item, or first, skipping `own`.
fn position_after(replica: &Replica, after: Option<&IssueId>, own: &IssueId) -> String {
    let lower = after
        .and_then(|a| replica.item_of(a))
        .map(|o| o.spec.position.clone());
    let upper = replica
        .items
        .values()
        .filter(|o| o.spec.issue != *own)
        .filter(|o| lower.as_ref().is_none_or(|l| o.spec.position > *l))
        .map(|o| o.spec.position.clone())
        .min();
    position::between(lower.as_deref(), upper.as_deref())
}
