//! Live documents (plan 13): the `doc` object, which names what a draft is of and who is in it,
//! and the payloads of the watch frames that carry its edits.
//!
//! The text itself is never in the object. It lives in the edit log, `doc_ops`, as
//! [`text::Op`](crate::text::Op)s, and reaches `objects` only through a save and sync's refetch.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::api::ApiError;
use crate::ids::{DocId, IssueId, RepoId, UserId};
use crate::object::spec;
use crate::text::{Anchor, Lamport, Version};

/// What a document is the draft of.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Target {
    /// An issue's description: its prose, without the metadata block (§7.4).
    IssueBody { issue: IssueId },
    /// A Markdown file (plan 14). `branch` is where the draft is saved: the default branch
    /// until the document's first save, then its review branch (D137). The document is the
    /// file's on every branch.
    RepoFile {
        repo: RepoId,
        branch: String,
        path: String,
    },
}

impl Target {
    /// The key a target's document is found by, unique among documents.
    pub fn key(&self) -> String {
        match self {
            Target::IssueBody { issue } => format!("issue_body:{issue}"),
            Target::RepoFile { repo, path, .. } => format!("repo_file:{repo}:{path}"),
        }
    }

    /// The issue whose description this is, if it is one.
    pub fn issue(&self) -> Option<&IssueId> {
        match self {
            Target::IssueBody { issue } => Some(issue),
            Target::RepoFile { .. } => None,
        }
    }

    /// The repo and path of the file this is, if it is one.
    pub fn file(&self) -> Option<(&RepoId, &str)> {
        match self {
            Target::IssueBody { .. } => None,
            Target::RepoFile { repo, path, .. } => Some((repo, path)),
        }
    }
}

/// What GitHub holds for a target. Only the target's sink looks inside.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GithubVersion {
    /// The hex SHA-256 of the prose. `updatedAt` also moves on label and title changes, so it
    /// can't stand in for the body.
    IssueBody { prose_sha256: String },
    RepoFile { commit: String, blob: String },
}

/// A document: one per target, kept after its sessions so its saves keep naming who wrote what.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Doc {
    pub target: Target,
    /// [`Target::key`], which a unique index finds the document by.
    pub doc_key: String,
    /// The last epoch used, so a new session never reuses one.
    #[serde(default)]
    pub epochs: u32,
    /// The current session: present while anyone is in it or anything is unsaved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<Session>,
    /// The latest saves, newest first, at most [`MAX_SAVES`].
    #[serde(default)]
    pub saves: Vec<Save>,
    /// A file's pull request: the open one its saves go to, or the last one, merged or closed
    /// (D137).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<Review>,
}
spec!(Doc, Doc, DocId, unscoped);

/// How many saves a document keeps.
pub const MAX_SAVES: usize = 50;

impl Doc {
    /// A new document for `target`, with no session.
    pub fn new(target: Target) -> Self {
        Self {
            doc_key: target.key(),
            epochs: 0,
            target,
            session: None,
            saves: Vec::new(),
            review: None,
        }
    }

    /// Whether the draft holds edits GitHub doesn't have yet.
    pub fn dirty(&self) -> bool {
        self.session.as_ref().is_some_and(|s| s.dirty_since.is_some())
    }
}

/// A file's pull request (D137). Circular opens it as a draft and never merges it: that
/// happens on GitHub.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Review {
    pub branch: String,
    /// The pull request's node id.
    pub id: String,
    pub number: u64,
    pub url: String,
    pub state: ReviewState,
    /// GitHub's answer; `None` while it computes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mergeable: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks: Option<CheckState>,
    #[serde(default)]
    pub approved: bool,
    pub opened_by: UserId,
}

impl Review {
    /// Whether saves still go to it.
    pub fn open(&self) -> bool {
        matches!(self.state, ReviewState::Draft | ReviewState::Open)
    }
}

/// Where a review stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewState {
    Draft,
    Open,
    Merged,
    Closed,
}

/// The review head's checks, rolled up.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckState {
    Pending,
    Passing,
    Failing,
}

/// A document's current run of editing.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Session {
    /// The log's current epoch. A snapshot starts the next one (§6.3).
    pub epoch: u32,
    /// What GitHub held when last read or written.
    pub synced: GithubVersion,
    /// The version whose text is GitHub's.
    pub synced_at: Version,
    /// Set by the first edit after a save, cleared by a save that covers everything.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dirty_since: Option<DateTime<Utc>>,
    /// Who has unsaved edits, in order of their first: what names the draft.
    #[serde(default)]
    pub contributors: Vec<UserId>,
    /// When the last participant left, which starts the autosave and linger clocks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub participants: Vec<Participant>,
    /// The last replica handed out this epoch. Replicas are never reused within one, since
    /// an id names one edit for good.
    #[serde(default)]
    pub replicas: u16,
    /// A save in flight: the lease (§7.2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saving: Option<Saving>,
    /// The last failed save, shown to everyone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ApiError>,
}

/// Someone in a session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Participant {
    pub replica: u16,
    pub user: UserId,
    /// Whether they may type: they may edit the issue on GitHub (D131).
    pub writer: bool,
    /// Their index in the theme's categorical palette.
    pub color: u8,
    /// The server instance their stream is on, for the stale-participant sweep.
    pub instance: String,
}

/// A save in flight.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Saving {
    pub by: UserId,
    pub autosave: bool,
    pub since: DateTime<Utc>,
    /// The hex SHA-256 of the text being written, so the refetch that follows isn't taken for
    /// an edit made on GitHub.
    pub sha256: String,
}

/// One save to GitHub.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Save {
    pub epoch: u32,
    pub seq: i64,
    /// Whose token wrote it: the presser, or the autosave's contributor.
    pub by: UserId,
    /// Everyone with edits in it.
    pub contributors: Vec<UserId>,
    pub autosave: bool,
    pub at: DateTime<Utc>,
    pub version: GithubVersion,
}

/// Where a client's copy of a document stands, sent on rejoin.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocCursor {
    pub doc: DocId,
    pub epoch: u32,
    /// The last seq applied.
    pub seq: i64,
    /// The replica the client edits as, kept within an epoch.
    pub replica: u16,
}

/// What a participant is looking at. Relayed, never stored; each replica's newest wins.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Presence {
    pub focused: bool,
    /// Selections as (start, end) anchors; a caret has equal ends.
    #[serde(default)]
    pub selections: Vec<(Anchor, Anchor)>,
    /// Orders a replica's presence frames.
    pub lamport: Lamport,
}

/// Why the server closed a document on a stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocClose {
    /// The session ended.
    Ended,
    /// A snapshot started a new epoch: rejoin (§3.3).
    Snapshot,
    /// The caller may not see the target.
    Forbidden,
    /// An edit would make the document larger than its target allows.
    TooLarge,
    /// The client's text stopped matching the server's: rejoin.
    Diverged,
}

/// `POST /api/v1/workspaces/{ws}/docs/{doc}/save`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveRequest {
    pub epoch: u32,
    /// The seq whose text to save: what the presser saw.
    pub through: i64,
}

/// The largest batch of ops one frame may carry, as JSON.
pub const MAX_BATCH_BYTES: usize = 64 * 1024;

/// The most characters a body holds on GitHub, metadata block included.
pub const MAX_BODY_CHARS: usize = 65_536;

