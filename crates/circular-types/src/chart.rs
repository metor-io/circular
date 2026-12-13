//! Charts (D19, D119): named plans with explicit membership and their own row order (plan 10
//! §3).

use serde::{Deserialize, Serialize};

use crate::ids::{ChartId, IssueId, WorkspaceId};
use crate::object::spec;

/// A Gantt chart: chosen issues in a display order the user drags (D114).
///
/// `rows` is flat; the tree comes from sub-issues, so a member whose parent is a member draws
/// under it, in the order the children appear here. An issue that leaves the Project stays in
/// `rows` and is skipped when drawn, so returning it restores its place (plan 10 §3.2).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Chart {
    pub workspace: WorkspaceId,
    pub name: String,
    /// The members, in display order, each once.
    #[serde(default)]
    pub rows: Vec<IssueId>,
}
spec!(Chart, Chart, ChartId, scoped);

/// `POST /api/v1/workspaces/{ws}/charts`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct CreateChart {
    pub name: String,
    #[serde(default)]
    pub rows: Vec<IssueId>,
}

/// `PUT /api/v1/workspaces/{ws}/charts/{id}`: the chart replaced whole (D119).
///
/// Refused with `chart_stale` when the chart's version is no longer `base_version`; the error's
/// details hold the current chart, to replay the edit on.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct UpdateChart {
    /// The version of the chart this edit was made against.
    pub base_version: i64,
    pub name: String,
    pub rows: Vec<IssueId>,
}
