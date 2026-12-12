//! Kinds whose specs later plans define. They exist now so [`ObjectType`](crate::ObjectType)
//! and the database enum are complete from the first migration; each plan replaces its
//! placeholder.

use serde::{Deserialize, Serialize};

use crate::ids::{ChartId, ViewId, WorkspaceId, WriteJobId};
use crate::object::spec;

/// A saved list or board view. Defined by plans 07 and 08.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct View {
    pub workspace: WorkspaceId,
}
spec!(View, View, ViewId, scoped);

/// A Gantt chart with explicit membership (D19). Defined by plan 10.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Chart {
    pub workspace: WorkspaceId,
}
spec!(Chart, Chart, ChartId, scoped);

/// A queued write to GitHub (D45). Defined by plan 05.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct WriteJob {
    pub workspace: WorkspaceId,
}
spec!(WriteJob, WriteJob, WriteJobId, scoped);
