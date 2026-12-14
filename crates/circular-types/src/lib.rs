//! Shared domain types and pure logic for Circular.
//!
//! This crate holds the serde models of every stored object, the issue-body metadata block and
//! its codec ([`meta`]), the field-change log rules ([`history`]), the auto-scheduler
//! ([`schedule`]) and the global error-code registry ([`codes`]). It is wasm-safe: no I/O, no
//! clock, no randomness and no async.
#![forbid(unsafe_code)]

#[doc(hidden)]
pub use miette as __miette;

pub mod api;
pub mod auth;
pub mod chart;
pub mod diff;
pub mod codes;
pub mod event;
pub mod github;
pub mod history;
pub mod ids;
pub mod document;
pub mod issue;
pub mod live;
pub mod meta;
pub mod object;
pub mod position;
pub mod project;
pub mod pull;
pub mod query;
pub mod reserved;
pub mod review;
pub mod schedule;
pub mod slug;
pub mod text;
pub mod workspace;
pub mod write;

pub use auth::{ClientKind, Sealed, Session, UserToken};
pub use codes::{Code, Coded};
pub use document::{Document, DocsConfig};
pub use event::Event;
pub use github::{Comment, Label, Milestone, Repo, User};
pub use history::{FieldChange, FieldEvent, FieldSource, Provenance};
pub use ids::{
    BadLocalId, ChartId, CommentId, DocId, DocumentId, EmptyNodeId, FieldId, IssueId, IterationId, LabelId, MemberId,
    MilestoneId, OptionId, ProjectId, ProjectItemId, PullId, PullReviewId, RepoId, ReviewCommentId,
    RevisionId, SessionId, TeamId, ThreadId, UserId, UserTokenId, ViewId, ViewerId, WorkspaceId,
    WriteJobId,
};
pub use issue::{BadIssueRef, CloseReason, Issue, IssueRef, IssueState};
pub use meta::{LinkKind, META_VERSION, Meta, MetaError, MetaState, Predecessor};
pub use object::{DeriveCtx, NoDerived, Object, ObjectType, Spec};
pub use project::{FieldValue, Priority, ProjectItem};
pub use pull::{
    CommentSubject, PullHead, PullRequest, PullReview, PullRevision, PullState, PullViewer, ReviewComment,
    ReviewConfig, ReviewThread,
};
pub use chart::{Chart, CreateChart, UpdateChart};
pub use reserved::View;
pub use review::{PullPatch, PullWriteResult};
pub use slug::{Slug, SlugError};
pub use write::{
    BodyEdit, BulkPatch, CommentBody, CreateFields, CreateIssue, IssuePatch, JobFailure, JobKind,
    JobState, Move, PatchError, ScheduleRequest, SetEdit, StateChange, StatusSync, Workflow, WriteJob,
    WriteResult,
};
pub use workspace::{
    Access, EstimateScale, FieldMapping, IssueFieldRef, Iteration, Member, MemberSources, PriorityField,
    ProjectRef, Role, StatusCategory, StatusOption, TeamRef, Workspace,
};
