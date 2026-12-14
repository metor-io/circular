//! Object ids.
//!
//! Mirrored GitHub objects are keyed by their GraphQL node id (D54). Circular's own objects get a
//! kind prefix and a ULID, such as `ws_01JF8ZQK3V7W9X2Y4Z6A8B0C1D`. Node ids are unique across
//! GitHub's types and local ids carry their kind, so every id is unique in the `objects` table on
//! its own.
//!
//! Deserialization and [`From<String>`] don't check the format: rows read back from the database
//! are trusted, as in metor-ci. [`FromStr`] and the `new`/`parse` constructors do check.

use core::fmt;
use core::str::FromStr;

use serde::{Deserialize, Serialize};
use ulid::Ulid;

use crate::coded_diagnostic;
use crate::codes::Code;

/// The rejected input of a node id constructor: node ids must be non-empty.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("empty node id")]
pub struct EmptyNodeId;
coded_diagnostic!(EmptyNodeId, |_e| Code::EmptyNodeId);

/// The rejected input of a local id constructor.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid {kind} id {value:?}: expected {prefix}_ and a ULID")]
pub struct BadLocalId {
    pub kind: &'static str,
    pub prefix: &'static str,
    pub value: String,
}
coded_diagnostic!(BadLocalId, |_e| Code::BadLocalId);

/// The string plumbing every id type shares.
macro_rules! string_id {
    ($n:ident) => {
        impl $n {
            /// The id as a string slice.
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl From<String> for $n {
            /// Wraps `s` without checking it; for trusted input such as database rows.
            fn from(s: String) -> Self {
                Self(s)
            }
        }

        impl From<$n> for String {
            fn from(v: $n) -> Self {
                v.0
            }
        }

        impl AsRef<str> for $n {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $n {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

macro_rules! node_id {
    ($(#[$m:meta])* $n:ident) => {
        $(#[$m])*
        #[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        #[serde(transparent)]
        pub struct $n(String);

        string_id!($n);

        impl $n {
            /// Wraps a GitHub node id, which is opaque beyond being non-empty.
            pub fn new(s: impl Into<String>) -> Result<Self, EmptyNodeId> {
                let s = s.into();
                if s.is_empty() { Err(EmptyNodeId) } else { Ok(Self(s)) }
            }
        }

        impl FromStr for $n {
            type Err = EmptyNodeId;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                Self::new(s)
            }
        }
    };
}

macro_rules! local_id {
    ($(#[$m:meta])* $n:ident, $kind:literal, $prefix:literal) => {
        $(#[$m])*
        #[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        #[serde(transparent)]
        pub struct $n(String);

        string_id!($n);

        impl $n {
            /// The prefix before the underscore.
            pub const PREFIX: &'static str = $prefix;

            /// Builds the id for `ulid`. The server generates ULIDs; this crate has no randomness.
            pub fn from_ulid(ulid: Ulid) -> Self {
                Self(format!("{}_{ulid}", $prefix))
            }

            /// Checks the prefix and the ULID and wraps `s`.
            pub fn parse(s: &str) -> Result<Self, BadLocalId> {
                let ulid = s
                    .strip_prefix($prefix)
                    .and_then(|r| r.strip_prefix('_'))
                    .and_then(|u| Ulid::from_string(u).ok());
                match ulid {
                    // Canonical form only, so equal ids are equal strings.
                    Some(u) => Ok(Self::from_ulid(u)),
                    None => Err(BadLocalId { kind: $kind, prefix: $prefix, value: s.to_owned() }),
                }
            }
        }

        impl FromStr for $n {
            type Err = BadLocalId;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                Self::parse(s)
            }
        }
    };
}

/// A GitHub-assigned key that isn't a node id, such as a single-select option's id. Opaque.
macro_rules! github_key {
    ($(#[$m:meta])* $n:ident) => {
        $(#[$m])*
        #[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        #[serde(transparent)]
        pub struct $n(String);

        string_id!($n);
    };
}

node_id!(
    /// The node id of an [`Issue`](crate::Issue), such as `I_kwDOAbc123`.
    IssueId
);
node_id!(
    /// The node id of a [`ProjectItem`](crate::ProjectItem), such as `PVTI_lADO…`.
    ProjectItemId
);
node_id!(
    /// The node id of an issue [`Comment`](crate::Comment), such as `IC_kwDO…`.
    CommentId
);
node_id!(
    /// The node id of a [`Repo`](crate::Repo), such as `R_kgDO…`.
    RepoId
);
node_id!(
    /// The node id of a GitHub [`User`](crate::User) or bot, such as `U_kgDO…`.
    UserId
);
node_id!(
    /// The node id of a [`Label`](crate::Label), such as `LA_kwDO…`.
    LabelId
);
node_id!(
    /// The node id of a [`Milestone`](crate::Milestone), such as `MI_kwDO…`.
    MilestoneId
);
node_id!(
    /// The node id of a [`PullRequest`](crate::pull::PullRequest), such as `PR_kwDO…`.
    PullId
);
node_id!(
    /// The node id of a submitted [`PullReview`](crate::pull::PullReview), such as `PRR_kwDO…`.
    PullReviewId
);
node_id!(
    /// The node id of a [`ReviewThread`](crate::pull::ReviewThread), such as `PRRT_kwDO…`.
    ThreadId
);
node_id!(
    /// The node id of a [`ReviewComment`](crate::pull::ReviewComment), such as `PRRC_kwDO…`.
    ReviewCommentId
);
node_id!(
    /// The node id of a GitHub Project (v2), such as `PVT_kwDO…`.
    ProjectId
);
node_id!(
    /// The node id of a GitHub team, such as `T_kwDO…`.
    TeamId
);
node_id!(
    /// The node id of a Project field, such as `PVTSSF_lADO…`.
    FieldId
);

github_key!(
    /// The id of a single-select option within its field, such as `f75ad846`.
    OptionId
);
github_key!(
    /// The id of an iteration within its field, such as `cfc16e4d`.
    IterationId
);

local_id!(
    /// The id of a [`Workspace`](crate::Workspace).
    WorkspaceId, "workspace", "ws"
);
local_id!(
    /// The id of a workspace [`Member`](crate::Member).
    MemberId, "member", "mem"
);
local_id!(
    /// The id of a saved [`View`](crate::View).
    ViewId, "view", "view"
);
local_id!(
    /// The id of a Gantt [`Chart`](crate::Chart).
    ChartId, "chart", "chart"
);
local_id!(
    /// The id of a sign-in [`Session`](crate::Session).
    SessionId, "session", "ses"
);
local_id!(
    /// The id of a stored GitHub [`UserToken`](crate::UserToken).
    UserTokenId, "user token", "tok"
);
local_id!(
    /// The id of a queued [`WriteJob`](crate::WriteJob).
    WriteJobId, "write job", "wj"
);
local_id!(
    /// The id of a live [`Doc`](crate::live::Doc).
    DocId, "doc", "doc"
);
local_id!(
    /// The id of a mirrored [`Document`](crate::document::Document). A blob's node id changes
    /// with every edit, so documents get their own.
    DocumentId, "document", "docf"
);
local_id!(
    /// The id of a [`PullRevision`](crate::pull::PullRevision): one head of a pull request as
    /// Circular saw it. Revisions are Circular's own record, so they get Circular's ids.
    RevisionId, "revision", "prv"
);
local_id!(
    /// The id of a [`PullViewer`](crate::pull::PullViewer): one user's GitHub state on one
    /// pull request.
    ViewerId, "pull viewer", "pvw"
);

#[cfg(test)]
mod tests {
    use super::*;

    const ULID: &str = "01JF8ZQK3V7W9X2Y4Z6A8B0C1D";

    #[test]
    fn local_id_round_trip() {
        let u = Ulid::from_string(ULID).unwrap();
        let id = WorkspaceId::from_ulid(u);
        assert_eq!(id.as_str(), format!("ws_{ULID}"));
        assert_eq!(WorkspaceId::parse(id.as_str()), Ok(id.clone()));
        assert_eq!(id.as_str().parse::<WorkspaceId>(), Ok(id));
    }

    #[test]
    fn local_id_prefix_per_kind() {
        let u = Ulid::from_string(ULID).unwrap();
        assert!(MemberId::from_ulid(u).as_str().starts_with("mem_"));
        assert!(ViewId::from_ulid(u).as_str().starts_with("view_"));
        assert!(ChartId::from_ulid(u).as_str().starts_with("chart_"));
        assert!(SessionId::from_ulid(u).as_str().starts_with("ses_"));
        assert!(UserTokenId::from_ulid(u).as_str().starts_with("tok_"));
        assert!(WriteJobId::from_ulid(u).as_str().starts_with("wj_"));
    }

    #[test]
    fn local_id_rejects_wrong_prefix_and_bad_ulid() {
        assert!(WorkspaceId::parse(&format!("chart_{ULID}")).is_err());
        assert!(WorkspaceId::parse(&format!("ws{ULID}")).is_err());
        assert!(WorkspaceId::parse("ws_nope").is_err());
        assert!(WorkspaceId::parse("").is_err());
        let e = ChartId::parse("x").unwrap_err();
        assert_eq!(e.prefix, "chart");
    }

    #[test]
    fn local_id_parse_canonicalizes_case() {
        let lower = format!("ws_{}", ULID.to_ascii_lowercase());
        assert_eq!(
            WorkspaceId::parse(&lower).unwrap().as_str(),
            format!("ws_{ULID}")
        );
    }

    #[test]
    fn node_id_rejects_empty() {
        assert_eq!(IssueId::new(""), Err(EmptyNodeId));
        assert_eq!(IssueId::new("I_kw").unwrap().as_str(), "I_kw");
    }

    #[test]
    fn ids_serialize_as_strings() {
        let id = IssueId::new("I_kwDOAbc").unwrap();
        assert_eq!(serde_json::to_string(&id).unwrap(), "\"I_kwDOAbc\"");
    }
}
