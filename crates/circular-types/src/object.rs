//! The object envelope shared by every stored kind.

use core::fmt::{Debug, Display};
use core::hash::Hash;

use chrono::{DateTime, Utc};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::ids::WorkspaceId;

/// The kinds of object stored in the `objects` table (D58, D59).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum ObjectType {
    // Mirrored from GitHub.
    Issue,
    ProjectItem,
    Comment,
    Repo,
    User,
    Label,
    Milestone,
    // Circular's own.
    Workspace,
    Member,
    View,
    Chart,
    Session,
    UserToken,
    WriteJob,
    Doc,
    // Mirrored, but keyed by Circular: a file has no stable node id.
    Document,
    // Pull requests and their reviews (plan 16), mirrored.
    PullRequest,
    PullReview,
    ReviewThread,
    ReviewComment,
    // Derived from GitHub but keyed by Circular.
    PullRevision,
    // One user's GitHub state on one pull request, delivered only to them (D150).
    PullViewer,
}

impl ObjectType {
    /// Every object type, in the order of the database enum.
    pub const ALL: [ObjectType; 22] = [
        Self::Issue,
        Self::ProjectItem,
        Self::Comment,
        Self::Repo,
        Self::User,
        Self::Label,
        Self::Milestone,
        Self::Workspace,
        Self::Member,
        Self::View,
        Self::Chart,
        Self::Session,
        Self::UserToken,
        Self::WriteJob,
        Self::Doc,
        Self::Document,
        Self::PullRequest,
        Self::PullReview,
        Self::ReviewThread,
        Self::ReviewComment,
        Self::PullRevision,
        Self::PullViewer,
    ];

    /// The database enum value, such as `"project_item"`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Issue => "issue",
            Self::ProjectItem => "project_item",
            Self::Comment => "comment",
            Self::Repo => "repo",
            Self::User => "user",
            Self::Label => "label",
            Self::Milestone => "milestone",
            Self::Workspace => "workspace",
            Self::Member => "member",
            Self::View => "view",
            Self::Chart => "chart",
            Self::Session => "session",
            Self::UserToken => "user_token",
            Self::WriteJob => "write_job",
            Self::Doc => "doc",
            Self::Document => "document",
            Self::PullRequest => "pull_request",
            Self::PullReview => "pull_review",
            Self::ReviewThread => "review_thread",
            Self::ReviewComment => "review_comment",
            Self::PullRevision => "pull_revision",
            Self::PullViewer => "pull_viewer",
        }
    }

    /// The type whose [`as_str`](Self::as_str) is `s`.
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.as_str() == s)
    }

    /// Returns `true` for kinds mirrored from GitHub, which only sync writes (plan 02).
    #[must_use]
    pub const fn is_mirror(self) -> bool {
        matches!(
            self,
            Self::Issue
                | Self::ProjectItem
                | Self::Comment
                | Self::Repo
                | Self::User
                | Self::Label
                | Self::Milestone
                | Self::Document
                | Self::PullRequest
                | Self::PullReview
                | Self::ReviewThread
                | Self::ReviewComment
                | Self::PullRevision
                | Self::PullViewer
        )
    }

    /// Returns `true` for kinds that belong to one workspace. Their `workspace` column is set;
    /// every other kind's is null.
    #[must_use]
    pub const fn is_scoped(self) -> bool {
        matches!(
            self,
            Self::ProjectItem | Self::Member | Self::View | Self::Chart | Self::WriteJob
        )
    }

    /// Returns `true` for kinds holding secrets. They are versioned like the rest, but their
    /// events carry no payload and they are never served.
    #[must_use]
    pub const fn is_private(self) -> bool {
        matches!(self, Self::Session | Self::UserToken)
    }
}

impl Display for ObjectType {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What [`Spec::derive`] needs from the server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeriveCtx {
    pub now: DateTime<Utc>,
}

/// The derived block of kinds that derive nothing. Serializes as `{}`.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NoDerived {}

/// A stored object's payload: the part of [`Object`] kept in `objects.payload`.
pub trait Spec:
    Serialize + DeserializeOwned + Clone + PartialEq + Debug + Send + Sync + 'static
{
    const TYPE: ObjectType;
    type Id: Clone
        + Eq
        + Ord
        + Hash
        + Debug
        + Display
        + Serialize
        + DeserializeOwned
        + AsRef<str>
        + From<String>
        + Send
        + Sync;
    /// Server-computed fields: filled on read and delivery, ignored on write, never stored.
    type Derived: Serialize + DeserializeOwned + Default + Clone + PartialEq + Debug + Send + Sync;

    /// The workspace this object belongs to: `Some` exactly when [`ObjectType::is_scoped`].
    fn workspace(&self) -> Option<&WorkspaceId>;

    fn derive(&self, ctx: &DeriveCtx) -> Self::Derived;
}

/// An object as it appears on the wire: the row columns with the spec flattened beside them.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(bound = "")]
pub struct Object<T: Spec> {
    pub id: T::Id,
    /// The global version from the shared sequence (D56).
    pub version: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default)]
    pub derived: T::Derived,
    #[serde(flatten)]
    pub spec: T,
}

impl<T: Spec> Object<T> {
    /// Recomputes `derived` for `ctx`.
    pub fn with_derived(mut self, ctx: &DeriveCtx) -> Self {
        self.derived = self.spec.derive(ctx);
        self
    }
}

/// Field names the envelope owns. A spec's fields must not collide with them, or flattening
/// would be ambiguous.
pub const ENVELOPE_FIELDS: &[&str] = &["id", "version", "created_at", "updated_at", "derived"];

/// Implements [`Spec`] for a kind that derives nothing.
macro_rules! spec {
    ($t:ty, $kind:ident, $id:ty, unscoped) => {
        impl $crate::object::Spec for $t {
            const TYPE: $crate::object::ObjectType = $crate::object::ObjectType::$kind;
            type Id = $id;
            type Derived = $crate::object::NoDerived;

            fn workspace(&self) -> Option<&$crate::ids::WorkspaceId> {
                None
            }

            fn derive(&self, _ctx: &$crate::object::DeriveCtx) -> Self::Derived {
                $crate::object::NoDerived {}
            }
        }
    };
    ($t:ty, $kind:ident, $id:ty, scoped) => {
        impl $crate::object::Spec for $t {
            const TYPE: $crate::object::ObjectType = $crate::object::ObjectType::$kind;
            type Id = $id;
            type Derived = $crate::object::NoDerived;

            fn workspace(&self) -> Option<&$crate::ids::WorkspaceId> {
                Some(&self.workspace)
            }

            fn derive(&self, _ctx: &$crate::object::DeriveCtx) -> Self::Derived {
                $crate::object::NoDerived {}
            }
        }
    };
}
pub(crate) use spec;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn as_str_round_trips_and_matches_serde() {
        for t in ObjectType::ALL {
            assert_eq!(ObjectType::parse(t.as_str()), Some(t));
            assert_eq!(
                serde_json::to_value(t).unwrap(),
                serde_json::Value::from(t.as_str())
            );
        }
        assert_eq!(ObjectType::parse("job"), None);
    }

    #[test]
    fn private_kinds_are_unscoped() {
        for t in ObjectType::ALL {
            if t.is_private() {
                assert!(!t.is_scoped() && !t.is_mirror(), "{t}");
            }
        }
    }
}
