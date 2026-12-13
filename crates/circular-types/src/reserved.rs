//! Kinds whose specs later plans define. They exist now so [`ObjectType`](crate::ObjectType)
//! and the database enum are complete from the first migration; each plan replaces its
//! placeholder.

use serde::{Deserialize, Serialize};

use crate::ids::{ViewId, WorkspaceId};
use crate::object::spec;

/// A saved list or board view. Defined by plans 07 and 08.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct View {
    pub workspace: WorkspaceId,
}
spec!(View, View, ViewId, scoped);
