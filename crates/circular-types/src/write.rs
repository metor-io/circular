//! Writes to GitHub (plan 05): the [`IssuePatch`] every edit is made of, the request bodies
//! that carry it, and the queued [`WriteJob`].
//!
//! One patch type serves the inline edit, the bulk job, the client's optimistic overlay and undo
//! (D87). [`IssuePatch::apply`] is the oracle for what a write should produce.

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

use crate::api::{ApiError, FieldRole, IssueHead, double_option};
use crate::coded_diagnostic;
use crate::codes::Code;
use crate::ids::{
    IssueId, IterationId, LabelId, MilestoneId, OptionId, ProjectItemId, RepoId, UserId,
    WorkspaceId, WriteJobId,
};
use crate::issue::{CloseReason, IssueRef, IssueState};
use crate::meta::{Meta, MetaError, MetaState, Predecessor};
use crate::object::{Object, spec};
use crate::project::{Priority, ProjectItem};
use crate::schedule::{Change, Shift};
use crate::workspace::Workspace;

/// A prose edit and the prose it was based on (D89). The server refuses it with
/// `edit_conflict` if GitHub's prose no longer equals `base`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct BodyEdit {
    pub base: String,
    pub prose: String,
}

/// Opening or closing an issue.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum StateChange {
    Open,
    Closed { reason: CloseReason },
}

/// A change to a set-valued field. `Change` lets a bulk edit add or remove members without
/// replacing the rest.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case", bound(deserialize = "T: Deserialize<'de>"))]
pub enum SetEdit<T> {
    Set(Vec<T>),
    Change {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        add: Vec<T>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        remove: Vec<T>,
    },
}

impl<T: Clone + PartialEq> SetEdit<T> {
    /// `current` with the edit applied. Added members go last, in the edit's order.
    pub fn applied(&self, current: &[T]) -> Vec<T> {
        match self {
            Self::Set(v) => v.clone(),
            Self::Change { add, remove } => {
                let mut out: Vec<T> = current
                    .iter()
                    .filter(|x| !remove.contains(x))
                    .cloned()
                    .collect();
                for a in add {
                    if !out.contains(a) {
                        out.push(a.clone());
                    }
                }
                out
            }
        }
    }

    /// Whether the edit adds or removes members rather than replacing the set.
    pub const fn is_change(&self) -> bool {
        matches!(self, Self::Change { .. })
    }

    /// Every member the edit adds or sets.
    pub fn added(&self) -> &[T] {
        match self {
            Self::Set(v) => v,
            Self::Change { add, .. } => add,
        }
    }
}

/// A board move: place the item right after `after`'s item, or at the top for `None` (D11).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Move {
    pub after: Option<IssueId>,
}

/// A partial update of one issue and its Project item in a workspace (D87). `None` leaves a
/// field alone; for clearable fields `Some(None)` clears it.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct IssuePatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<BodyEdit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<StateChange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignees: Option<SetEdit<UserId>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<SetEdit<LabelId>>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    pub milestone: Option<Option<MilestoneId>>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    pub parent: Option<Option<IssueId>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_by: Option<SetEdit<IssueId>>,
    /// The metadata block's links, replaced whole (D38).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub predecessors: Option<Vec<Predecessor>>,
    /// Drops an invalid metadata block before anything else applies (D40).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reset_meta: bool,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    pub status: Option<Option<OptionId>>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    pub priority: Option<Option<Priority>>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    pub estimate: Option<Option<f64>>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    pub start: Option<Option<NaiveDate>>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    pub target: Option<Option<NaiveDate>>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    pub cycle: Option<Option<IterationId>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<Move>,
}

/// Why a patch can't be written.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum PatchError {
    #[error("the patch changes nothing")]
    Empty,
    #[error("a title can't be blank")]
    BlankTitle,
    #[error("the workspace doesn't map a {field} field")]
    NotMapped { field: &'static str },
    #[error("{value} isn't a {field} option in this workspace")]
    UnknownOption { field: &'static str, value: String },
    #[error("{value} isn't on the workspace's estimate scale")]
    OffScale { value: f64 },
    #[error("the start date is after the target date")]
    DatesReversed,
    #[error("{field} can't be changed in a bulk edit")]
    NotInBulk { field: &'static str },
    #[error("an issue can't be its own {field}")]
    SelfReference { field: &'static str },
    #[error("the metadata block is invalid; reset it in the same edit to change predecessors")]
    MetaInvalid,
    #[error(transparent)]
    Meta(MetaError),
}

coded_diagnostic!(PatchError, |e| match e {
    PatchError::Meta(m) => crate::codes::Coded::code(m),
    _ => Code::PatchInvalid,
});

impl IssuePatch {
    /// Whether the patch changes nothing.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Whether writing the patch rewrites the issue body.
    pub fn touches_body(&self) -> bool {
        self.body.is_some() || self.predecessors.is_some() || self.reset_meta
    }

    /// Whether the patch changes the issue itself, not only its Project item.
    pub fn touches_issue(&self) -> bool {
        self.title.is_some()
            || self.touches_body()
            || self.state.is_some()
            || self.assignees.is_some()
            || self.labels.is_some()
            || self.milestone.is_some()
            || self.parent.is_some()
            || self.blocked_by.is_some()
    }

    /// Whether the patch changes the Project item.
    pub fn touches_item(&self) -> bool {
        self.status.is_some()
            || self.priority.is_some()
            || self.estimate.is_some()
            || self.start.is_some()
            || self.target.is_some()
            || self.cycle.is_some()
            || self.position.is_some()
    }

    /// Checks what can be checked without the database: mapped fields and options, the estimate
    /// scale, self-references, the metadata rules, and what a bulk edit may change. `own` is the
    /// issue being edited, if a single one; `meta` its current block.
    pub fn validate(
        &self,
        ws: &Workspace,
        own: Option<(&IssueId, &IssueRef, &MetaState)>,
        bulk: bool,
    ) -> Result<(), PatchError> {
        if self.is_empty() {
            return Err(PatchError::Empty);
        }
        if bulk {
            for (set, field) in [
                (self.title.is_some(), "title"),
                (self.body.is_some(), "the description"),
                (self.position.is_some(), "board position"),
            ] {
                if set {
                    return Err(PatchError::NotInBulk { field });
                }
            }
        }
        if self.title.as_deref().is_some_and(|t| t.trim().is_empty()) {
            return Err(PatchError::BlankTitle);
        }
        let m = &ws.mapping;
        let mapped = |set: bool, field: &Option<_>, name| match (set, field) {
            (true, None) => Err(PatchError::NotMapped { field: name }),
            _ => Ok(()),
        };
        mapped(self.status.is_some(), &m.status, "status")?;
        mapped(self.estimate.is_some(), &m.estimate, "estimate")?;
        mapped(self.start.is_some(), &m.start, "start")?;
        mapped(self.target.is_some(), &m.target, "target")?;
        mapped(self.cycle.is_some(), &m.cycle, "cycle")?;
        if let Some(Some(opt)) = &self.status
            && ws.status(opt).is_none()
        {
            return Err(PatchError::UnknownOption {
                field: "status",
                value: opt.to_string(),
            });
        }
        if let Some(p) = &self.priority {
            let Some(field) = &m.priority else {
                return Err(PatchError::NotMapped { field: "priority" });
            };
            if let Some(level) = p
                && !field.options.contains_key(level)
            {
                return Err(PatchError::UnknownOption {
                    field: "priority",
                    value: format!("{level:?}"),
                });
            }
        }
        if let Some(Some(v)) = self.estimate
            && !ws.estimate_scale.contains(v)
        {
            return Err(PatchError::OffScale { value: v });
        }
        if let Some(Some(c)) = &self.cycle
            && !ws.iterations.iter().any(|i| i.id == *c)
        {
            return Err(PatchError::UnknownOption {
                field: "cycle",
                value: c.to_string(),
            });
        }
        if let (Some(Some(s)), Some(Some(t))) = (self.start, self.target)
            && s > t
        {
            return Err(PatchError::DatesReversed);
        }
        let Some((id, own_ref, meta)) = own else {
            return Ok(());
        };
        if matches!(&self.parent, Some(Some(p)) if p == id) {
            return Err(PatchError::SelfReference { field: "parent" });
        }
        if self.blocked_by.as_ref().is_some_and(|b| b.added().contains(id)) {
            return Err(PatchError::SelfReference { field: "blocker" });
        }
        if let Some(preds) = &self.predecessors {
            if meta.meta().is_none() && !self.reset_meta {
                return Err(PatchError::MetaInvalid);
            }
            Meta {
                predecessors: preds.clone(),
            }
            .validate(Some(own_ref))
            .map_err(PatchError::Meta)?;
        }
        Ok(())
    }

    /// Applies the patch to an issue head and its item, as the write is expected to land.
    /// The body and position aren't in these types: the client's overlay handles both.
    pub fn apply(&self, issue: &mut IssueHead, item: &mut ProjectItem) {
        if let Some(t) = &self.title {
            issue.title.clone_from(t);
        }
        if let Some(s) = self.state {
            issue.state = match s {
                StateChange::Open => IssueState::Open,
                StateChange::Closed { reason } => IssueState::Closed { reason },
            };
        }
        if let Some(e) = &self.assignees {
            issue.assignees = e.applied(&issue.assignees);
        }
        if let Some(e) = &self.labels {
            issue.labels = e.applied(&issue.labels);
        }
        if let Some(m) = &self.milestone {
            issue.milestone.clone_from(m);
        }
        if let Some(p) = &self.parent {
            issue.parent.clone_from(p);
        }
        if let Some(e) = &self.blocked_by {
            issue.blocked_by = e.applied(&issue.blocked_by);
        }
        if self.reset_meta {
            issue.meta = MetaState::Absent;
        }
        if let Some(preds) = &self.predecessors {
            issue.meta = if preds.is_empty() {
                MetaState::Absent
            } else {
                MetaState::Valid(Meta {
                    predecessors: preds.clone(),
                })
            };
        }
        if let Some(s) = &self.status {
            item.status.clone_from(s);
        }
        if let Some(p) = self.priority {
            item.priority = p;
        }
        if let Some(e) = self.estimate {
            item.estimate = e;
        }
        if let Some(d) = self.start {
            item.start = d;
        }
        if let Some(d) = self.target {
            item.target = d;
        }
        if let Some(c) = &self.cycle {
            item.cycle.clone_from(c);
        }
    }

    /// The patch that undoes this one, from the state before it applied. Position and a metadata
    /// reset aren't inverted here: the client knows the item's old neighbour, and an invalid
    /// block can't be restored.
    pub fn inverse(&self, issue: &IssueHead, item: &ProjectItem) -> Self {
        let old_preds = || issue.meta.meta().map(|m| m.predecessors);
        Self {
            title: self.title.as_ref().map(|_| issue.title.clone()),
            body: self.body.as_ref().map(|b| BodyEdit {
                base: b.prose.clone(),
                prose: b.base.clone(),
            }),
            state: self.state.map(|_| match issue.state {
                IssueState::Open => StateChange::Open,
                IssueState::Closed { reason } => StateChange::Closed { reason },
            }),
            assignees: self
                .assignees
                .as_ref()
                .map(|_| SetEdit::Set(issue.assignees.clone())),
            labels: self
                .labels
                .as_ref()
                .map(|_| SetEdit::Set(issue.labels.clone())),
            milestone: self.milestone.as_ref().map(|_| issue.milestone.clone()),
            parent: self.parent.as_ref().map(|_| issue.parent.clone()),
            blocked_by: self
                .blocked_by
                .as_ref()
                .map(|_| SetEdit::Set(issue.blocked_by.clone())),
            predecessors: self.predecessors.as_ref().and_then(|_| old_preds()),
            reset_meta: false,
            status: self.status.as_ref().map(|_| item.status.clone()),
            priority: self.priority.map(|_| item.priority),
            estimate: self.estimate.map(|_| item.estimate),
            start: self.start.map(|_| item.start),
            target: self.target.map(|_| item.target),
            cycle: self.cycle.as_ref().map(|_| item.cycle.clone()),
            position: None,
        }
    }
}

/// `PATCH /api/v1/workspaces/{ws}/issues`: one patch for many issues, run as a job.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct BulkPatch {
    pub issues: Vec<IssueId>,
    pub patch: IssuePatch,
}

/// `POST /api/v1/workspaces/{ws}/schedule` (plan 10 §5.2, D116): a change and the moves the
/// client's push found for it. The server pushes again and refuses with `schedule_stale`, its
/// own [`Outcome`](crate::schedule::Outcome) in the details, when its moves differ; otherwise it
/// queues one [`JobKind::Schedule`].
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ScheduleRequest {
    pub change: Change,
    /// The client's moves, [`Outcome::shifts`](crate::schedule::Outcome::shifts). Compared
    /// without regard to order.
    #[serde(default)]
    pub expect: Vec<Shift>,
}

/// `POST /api/v1/workspaces/{ws}/issues`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct CreateIssue {
    pub repo: RepoId,
    pub title: String,
    #[serde(default)]
    pub prose: String,
    /// Fields set after creation; `title` and `body` must be absent.
    #[serde(default)]
    pub patch: IssuePatch,
}

/// The objects an inline write stored, after refetching them from GitHub.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct WriteResult {
    pub issue: Object<IssueHead>,
    pub item: Object<ProjectItem>,
}

impl WriteResult {
    /// The highest version among the stored objects: the replica has caught up with the write
    /// once it reaches this.
    pub fn version(&self) -> i64 {
        self.issue.version.max(self.item.version)
    }
}

/// A comment body, for creating or editing one.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct CommentBody {
    pub body: String,
}

/// `POST /api/v1/workspaces/{ws}/fields`: create Project fields for these roles (D30).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct CreateFields {
    pub roles: Vec<FieldRole>,
}

/// A GitHub Project workflow, listed so admins can see which may fight Circular (D43).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Workflow {
    pub name: String,
    pub enabled: bool,
}

/// A queued write to GitHub (D45, D92). Workspace-scoped, so members see it on their stream.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct WriteJob {
    pub workspace: WorkspaceId,
    /// Named `task`, not `kind`: snapshot lines and frames use `kind` as their tag.
    pub task: JobKind,
    /// `None` for system jobs, which use the installation token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_by: Option<UserId>,
    pub state: JobState,
    /// Units of work: issues for a bulk patch, fields for field creation, the change and each
    /// move for a schedule, else 1.
    pub total: u32,
    pub done: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<JobFailure>,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<DateTime<Utc>>,
}
spec!(WriteJob, WriteJob, WriteJobId, scoped);

impl WriteJob {
    /// A queued job of `kind`.
    pub fn new(workspace: WorkspaceId, task: JobKind, requested_by: Option<UserId>) -> Self {
        let total = match &task {
            JobKind::Patch { issues, .. } => issues.len(),
            JobKind::CreateFields { roles } => roles.len(),
            JobKind::Schedule { moves, .. } => moves.len() + 1,
            _ => 1,
        };
        Self {
            workspace,
            task,
            requested_by,
            state: JobState::Queued,
            total: u32::try_from(total).unwrap_or(u32::MAX),
            done: 0,
            failures: Vec::new(),
            attempts: 0,
            finished_at: None,
        }
    }

    /// Whether the job has stopped for good.
    pub fn is_finished(&self) -> bool {
        matches!(
            self.state,
            JobState::Done | JobState::Failed | JobState::Canceled
        )
    }
}

/// What a job writes.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum JobKind {
    /// A bulk edit, with the requester's token.
    Patch {
        issues: Vec<IssueId>,
        patch: Box<IssuePatch>,
    },
    /// Bringing status and open/closed back in line (D7, plan 05 §6.3).
    StatusSync {
        issue: IssueId,
        change: StatusSync,
    },
    /// Writing back a status a Project workflow overwrote (D43).
    Reassert {
        item: ProjectItemId,
        option: OptionId,
    },
    /// Adding a newly opened issue to the Project (D6).
    AutoAdd { issue: IssueId },
    /// Creating Project fields and mapping them (D30).
    CreateFields { roles: Vec<FieldRole> },
    /// An auto-scheduled edit (D116): the change, then each move's dates in order, with the
    /// requester's token.
    Schedule {
        change: Change,
        /// The moves the server's push found, predecessors first.
        moves: Vec<Shift>,
    },
}

/// The correction a status-sync job makes.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum StatusSync {
    Close { reason: CloseReason },
    Reopen,
    SetStatus { option: OptionId },
}

/// Where a job is.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Queued,
    Running,
    Done,
    Failed,
    Canceled,
}

/// One unit of a job that failed for good.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct JobFailure {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue: Option<IssueId>,
    pub error: ApiError,
}
