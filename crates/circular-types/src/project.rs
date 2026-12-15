//! Project items: one issue's membership in one workspace's Project (D55).

use std::collections::BTreeMap;

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

use crate::ids::{FieldId, IssueId, IterationId, OptionId, ProjectItemId, WorkspaceId};
use crate::object::spec;

/// An issue's item in a workspace's Project, holding that Project's field values.
///
/// The typed fields are the values of the fields Circular maps (D30), resolved by sync through
/// the workspace's [`FieldMapping`](crate::FieldMapping). They are stored, not derived, so SQL
/// filters and sorts can use them; a mapping change recomputes them from [`fields`](Self::fields).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ProjectItem {
    pub workspace: WorkspaceId,
    pub issue: IssueId,
    /// The Status option (D7).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<OptionId>,
    /// `None` is "No priority" (D36).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<Priority>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimate: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<NaiveDate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<NaiveDate>,
    /// The iteration of the mapped cycle field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cycle: Option<IterationId>,
    /// The board order key (D11): a fractional index that sorts as text (plan 01 §3.4).
    pub position: String,
    /// Every custom field value as GitHub reports it, mapped or not.
    #[serde(default)]
    pub fields: BTreeMap<FieldId, FieldValue>,
    #[serde(default)]
    pub archived: bool,
}
spec!(ProjectItem, ProjectItem, ProjectItemId, scoped);

impl ProjectItem {
    /// The option the item holds for the single-select `field`, mapped or not.
    pub fn option(&self, field: &FieldId) -> Option<&OptionId> {
        match self.fields.get(field)? {
            FieldValue::SingleSelect { option } => Some(option),
            _ => None,
        }
    }
}

/// Linear's priority levels (D36). An absent priority is "No priority".
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    Urgent,
    High,
    Medium,
    Low,
}

impl Priority {
    /// Every level, most urgent first.
    pub const ALL: [Priority; 4] = [Self::Urgent, Self::High, Self::Medium, Self::Low];
}

/// One custom field's value on an item. Built-in fields (assignees, labels, milestone, repo)
/// live on the [`Issue`](crate::Issue) instead.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FieldValue {
    Text { text: String },
    Number { number: f64 },
    Date { date: NaiveDate },
    SingleSelect { option: OptionId },
    Iteration { iteration: IterationId },
}
