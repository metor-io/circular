//! Kinds whose specs later plans define. They exist now so [`ObjectType`](crate::ObjectType)
//! and the database enum are complete from the first migration; each plan replaces its
//! placeholder.

use serde::{Deserialize, Serialize};

use crate::ids::{ChartId, SessionId, UserTokenId, ViewId, WorkspaceId, WriteJobId};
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

/// A sign-in session. Private (plan 01 §3.1). Defined by plan 03.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct Session {}
spec!(Session, Session, SessionId, unscoped);

/// A user's stored GitHub token, encrypted (D41). Private. Defined by plan 03.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct UserToken {}
spec!(UserToken, UserToken, UserTokenId, unscoped);
