//! The HTTP and WebSocket wire types (plan 04 §3). Everything is JSON (D82).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::chart::Chart;
use crate::codes::Code;
use crate::event::Event;
use crate::github::{Comment, Label, Milestone, Repo, User};
use crate::ids::{
    CommentId, FieldId, IssueId, LabelId, MilestoneId, OptionId, PullId, RepoId, SessionId, UserId,
    WorkspaceId,
};
use crate::ids::DocId;
use crate::issue::{Issue, IssueState};
use crate::live::{Doc, DocClose, DocCursor, Presence, Target};
use crate::text::{Lamport, Op};
use crate::meta::MetaState;
use crate::object::{Object, spec};
use crate::project::ProjectItem;
use crate::pull::{PullHead, PullRequest, PullReview, PullRevision, PullViewer, ReviewComment, ReviewThread};
use crate::workspace::{
    EstimateScale, FieldMapping, Member, ProjectRef, Role, StatusOption, Workspace,
};
use crate::write::WriteJob;
use crate::{ClientKind, IssueRef, Slug};

/// The WebSocket subprotocol. Clients may also offer `bearer.<token>` to authenticate.
pub const SUBPROTOCOL: &str = "circular.v1";
/// Seconds between heartbeat frames on an idle watch.
pub const HEARTBEAT_SECS: u64 = 15;
/// Clients reconnect after this many seconds without any frame.
pub const CLIENT_SILENCE_SECS: u64 = 45;
/// The close code sent after `resync_required`.
pub const CLOSE_RESYNC: u16 = 4410;
/// The close code sent after a fatal `error` frame.
pub const CLOSE_ERROR: u16 = 4400;
/// How many issues and pull requests a stream may hold open at once (plan 04 §5.4).
pub const MAX_OPEN: usize = 20;

/// The body of every non-2xx response, and of `error` frames.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ApiError {
    /// `CIR-NNNN`.
    pub code: String,
    /// The code's name, such as `not_found`.
    pub name: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub details: Value,
}

impl ApiError {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            name: code.name().to_owned(),
            message: message.into(),
            details: Value::Null,
        }
    }

    #[must_use]
    pub fn with_details(mut self, details: Value) -> Self {
        self.details = details;
        self
    }

    /// The typed code, or [`Code::Unknown`] for one this build doesn't know.
    pub fn typed_code(&self) -> Code {
        Code::parse(&self.code).unwrap_or(Code::Unknown)
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}: {}", self.code, self.name, self.message)
    }
}

/// An issue without its body, as the replica holds it (plan 04 §3). Its JSON is an [`Issue`]'s
/// without `prose`; `meta` stays, since planning views need predecessors without bodies.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct IssueHead {
    pub repo: RepoId,
    pub number: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub former_refs: Vec<IssueRef>,
    pub title: String,
    pub meta: MetaState,
    pub state: IssueState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<UserId>,
    #[serde(default)]
    pub assignees: Vec<UserId>,
    #[serde(default)]
    pub labels: Vec<LabelId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub milestone: Option<MilestoneId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<IssueId>,
    #[serde(default)]
    pub sub_issues: Vec<IssueId>,
    #[serde(default)]
    pub blocked_by: Vec<IssueId>,
    pub comment_count: u32,
    pub github_created_at: DateTime<Utc>,
    pub github_updated_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_at: Option<DateTime<Utc>>,
}
spec!(IssueHead, Issue, IssueId, unscoped);

impl From<Issue> for IssueHead {
    fn from(i: Issue) -> Self {
        Self {
            repo: i.repo,
            number: i.number,
            former_refs: i.former_refs,
            title: i.title,
            meta: i.meta,
            state: i.state,
            author: i.author,
            assignees: i.assignees,
            labels: i.labels,
            milestone: i.milestone,
            issue_type: i.issue_type,
            parent: i.parent,
            sub_issues: i.sub_issues,
            blocked_by: i.blocked_by,
            comment_count: i.comment_count,
            github_created_at: i.github_created_at,
            github_updated_at: i.github_updated_at,
            closed_at: i.closed_at,
        }
    }
}

impl From<Object<Issue>> for Object<IssueHead> {
    fn from(o: Object<Issue>) -> Self {
        Self {
            id: o.id,
            version: o.version,
            created_at: o.created_at,
            updated_at: o.updated_at,
            derived: crate::NoDerived {},
            spec: o.spec.into(),
        }
    }
}

/// One line of a workspace snapshot (D84). A snapshot is a `header`, the objects grouped by kind
/// in this order, then `end`; one without `end` was cut short.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SnapshotLine {
    Header {
        /// The watch stream resumes after this version.
        version: i64,
        workspace: WorkspaceId,
    },
    Workspace(Object<Workspace>),
    Member(Object<Member>),
    ProjectItem(Object<ProjectItem>),
    Issue(Object<IssueHead>),
    Repo(Object<Repo>),
    User(Object<User>),
    Label(Object<Label>),
    Milestone(Object<Milestone>),
    /// A queued or recent write (D92).
    WriteJob(Object<WriteJob>),
    /// A chart (plan 10 §3).
    Chart(Object<Chart>),
    /// A live document of one of the replica's issues or document files (plan 13 §6.1).
    Doc(Object<Doc>),
    /// A document under one of the workspace's pinned folders (plan 14).
    Document(Object<crate::document::Document>),
    /// A pull request of the workspace's review repos or linked to its issues, without its
    /// body (plan 16 §6.1).
    PullRequest(Object<PullHead>),
    /// The kinds below never appear in a snapshot; fill-ins may carry them.
    PullReview(Object<PullReview>),
    ReviewThread(Object<ReviewThread>),
    ReviewComment(Object<ReviewComment>),
    PullRevision(Object<PullRevision>),
    /// The caller's own state on a pull request in the replica (D150).
    PullViewer(Object<PullViewer>),
    End {
        /// Object lines sent.
        count: u64,
    },
}

/// A change to one replica object, tagged by kind.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AnyEvent {
    Workspace(Event<Workspace>),
    Member(Event<Member>),
    ProjectItem(Event<ProjectItem>),
    /// An issue change for an issue that isn't open on the stream.
    Issue(Event<IssueHead>),
    /// An issue change for an open issue, body included (plan 04 §5.4).
    IssueFull(Event<Issue>),
    /// A comment on an open issue.
    Comment(Event<Comment>),
    Repo(Event<Repo>),
    User(Event<User>),
    Label(Event<Label>),
    Milestone(Event<Milestone>),
    WriteJob(Event<WriteJob>),
    Chart(Event<Chart>),
    Doc(Event<Doc>),
    Document(Event<crate::document::Document>),
    /// A pull request change for one that isn't open on the stream.
    PullRequest(Event<PullHead>),
    /// A pull request change for an open one, body included (plan 16 §6.2).
    PullRequestFull(Event<PullRequest>),
    /// A review of an open pull request.
    PullReview(Event<PullReview>),
    ReviewThread(Event<ReviewThread>),
    ReviewComment(Event<ReviewComment>),
    PullRevision(Event<PullRevision>),
    /// The caller's own state on a pull request, delivered only to its owner (D150).
    PullViewer(Event<PullViewer>),
}

impl AnyEvent {
    pub fn seq(&self) -> i64 {
        match self {
            Self::Workspace(e) => e.seq(),
            Self::Member(e) => e.seq(),
            Self::ProjectItem(e) => e.seq(),
            Self::Issue(e) => e.seq(),
            Self::IssueFull(e) => e.seq(),
            Self::Comment(e) => e.seq(),
            Self::Repo(e) => e.seq(),
            Self::User(e) => e.seq(),
            Self::Label(e) => e.seq(),
            Self::Milestone(e) => e.seq(),
            Self::WriteJob(e) => e.seq(),
            Self::Chart(e) => e.seq(),
            Self::Doc(e) => e.seq(),
            Self::Document(e) => e.seq(),
            Self::PullRequest(e) => e.seq(),
            Self::PullRequestFull(e) => e.seq(),
            Self::PullReview(e) => e.seq(),
            Self::ReviewThread(e) => e.seq(),
            Self::ReviewComment(e) => e.seq(),
            Self::PullRevision(e) => e.seq(),
            Self::PullViewer(e) => e.seq(),
        }
    }
}

/// Server-to-client watch frames. Within one connection, event seqs strictly increase.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "frame", rename_all = "snake_case")]
pub enum WatchFrame {
    /// Sent once the backlog after `since` has been replayed.
    CaughtUp { seq: i64 },
    Event { event: AnyEvent },
    /// An object the replica now references but the client may not hold, sent before the event
    /// that references it (plan 04 §5.3). It carries the object's current version and doesn't
    /// move the resume cursor.
    Fill { object: SnapshotLine },
    /// Sent every [`HEARTBEAT_SECS`] while idle; `seq` is safe to resume from.
    Heartbeat { seq: i64 },
    /// `since` is older than the kept events; the server closes with [`CLOSE_RESYNC`] and the
    /// client reloads the snapshot (D86).
    ResyncRequired { oldest_seq: i64 },
    /// Fatal; the server closes with [`CLOSE_ERROR`].
    Error { error: ApiError },
    /// A joined document's current epoch (plan 13 §3.3): its ops from seq `from` through `seq`,
    /// and the replica to edit as. `from` 0 is the whole epoch, to load afresh; otherwise the
    /// ops continue the client's copy.
    DocState {
        doc: DocId,
        target: Target,
        epoch: u32,
        replica: u16,
        from: i64,
        seq: i64,
        ops: Vec<Op>,
    },
    /// Another replica's ops, the last at `seq`. These frames don't move the event cursor.
    DocOps { doc: DocId, epoch: u32, seq: i64, ops: Vec<Op> },
    /// The client's ops through `through` are stored, the last at `seq`. `hash` is the
    /// server's text's hash every 100 ops, to catch divergence (§9).
    DocAck {
        doc: DocId,
        epoch: u32,
        seq: i64,
        through: Lamport,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hash: Option<u64>,
    },
    DocPresence { doc: DocId, replica: u16, presence: Presence },
    DocClosed { doc: DocId, epoch: u32, reason: DocClose },
}

/// Client-to-server watch frames.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "frame", rename_all = "snake_case")]
pub enum ClientFrame {
    /// Deliver this issue's body and comments until `close`.
    Open { issue: IssueId },
    Close { issue: IssueId },
    /// Deliver this pull request's body, reviews, threads, review comments, revisions and
    /// conversation until `close_pull` (plan 16 §6.2). Counts toward [`MAX_OPEN`] with issues.
    OpenPull { pull: PullId },
    ClosePull { pull: PullId },
    /// Join a target's document, or rejoin from where the client's copy stands.
    DocJoin {
        target: Target,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        since: Option<DocCursor>,
    },
    /// The client's ops, at most [`MAX_BATCH_BYTES`](crate::live::MAX_BATCH_BYTES).
    DocOps { doc: DocId, epoch: u32, ops: Vec<Op> },
    DocPresence { doc: DocId, epoch: u32, presence: Presence },
    DocLeave { doc: DocId },
}

/// `?since=` on the watch route.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WatchParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<i64>,
}

// --- Auth -------------------------------------------------------------------------------------

/// `GET /auth/github/login`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct LoginParams {
    pub return_to: String,
    /// The client's S256 PKCE challenge.
    pub challenge: String,
}

/// `POST /auth/exchange`.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct Exchange {
    pub code: String,
    pub verifier: String,
}

impl std::fmt::Debug for Exchange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Exchange(***)")
    }
}

/// A session token.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct TokenResponse {
    pub token: String,
}

impl std::fmt::Debug for TokenResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TokenResponse(***)")
    }
}

/// `GET /api/v1/me`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Me {
    pub user: UserId,
    pub login: String,
    pub server_admin: bool,
    pub workspaces: Vec<MeWorkspace>,
    /// GitHub's web origin, such as `https://github.com`, without a trailing slash: where
    /// links to issues and pull requests point.
    #[serde(default = "Me::default_github_url")]
    pub github_url: String,
}

impl Me {
    fn default_github_url() -> String {
        "https://github.com".to_owned()
    }
}

/// A workspace the caller can open, with their role. Server admins see every workspace, with
/// `role: admin`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct MeWorkspace {
    pub id: WorkspaceId,
    pub name: String,
    pub slug: Slug,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub former_slugs: Vec<Slug>,
    pub role: Role,
}

/// One of the caller's sessions.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct SessionInfo {
    pub id: SessionId,
    pub client: ClientKind,
    pub signed_in_at: DateTime<Utc>,
    pub last_seen_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    /// Whether this is the session making the request.
    pub current: bool,
}

// --- Workspace setup ----------------------------------------------------------------------------

/// `POST /api/v1/setup/projects`: an org Project by owner and number.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct FindProject {
    pub owner: String,
    pub number: u64,
}

/// A Project field as setup shows it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ProjectField {
    pub id: FieldId,
    pub name: String,
    /// GitHub's data type: `SINGLE_SELECT`, `NUMBER`, `DATE`, `ITERATION`, `TEXT` and so on.
    pub data_type: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<ProjectFieldOption>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ProjectFieldOption {
    pub id: OptionId,
    pub name: String,
}

/// The roles a workspace maps to Project fields (D30).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum FieldRole {
    Status,
    Priority,
    Estimate,
    Start,
    Target,
    Cycle,
}

/// What setup found in a Project, with suggestions (plan 04 §6).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ProjectCandidate {
    pub project: ProjectRef,
    pub installation_id: u64,
    pub fields: Vec<ProjectField>,
    /// The suggested mapping of existing fields.
    pub mapping: FieldMapping,
    /// The Status field's options with suggested categories.
    pub statuses: Vec<StatusOption>,
    pub default_done: Option<OptionId>,
    /// Roles with no suitable field; plan 05 creates them.
    pub missing: Vec<FieldRole>,
}

/// `POST /api/v1/workspaces`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct CreateWorkspace {
    pub name: String,
    /// Derived from the name when absent (D99).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<Slug>,
    pub project: FindProject,
    pub mapping: FieldMapping,
    #[serde(default)]
    pub statuses: Vec<StatusOption>,
    #[serde(default)]
    pub default_done: Option<OptionId>,
    #[serde(default)]
    pub estimate_scale: EstimateScale,
    #[serde(default)]
    pub auto_add_repos: Vec<RepoId>,
    /// Roles to create Project fields for once the workspace is stored (plan 05 §8).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub create_fields: Vec<FieldRole>,
}

/// `PATCH /api/v1/workspaces/{ws}`: absent fields are left alone.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct UpdateWorkspace {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// A new slug; the old one is kept in `former_slugs`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<Slug>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mapping: Option<FieldMapping>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub statuses: Option<Vec<StatusOption>>,
    /// `Some(None)` clears it.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "double_option"
    )]
    pub default_done: Option<Option<OptionId>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimate_scale: Option<EstimateScale>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_add_repos: Option<Vec<RepoId>>,
    /// Documents' repos and pinned folders (plan 14).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docs: Option<crate::document::DocsConfig>,
    /// Pull-request review (plan 16 §2.5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviews: Option<crate::pull::ReviewConfig>,
}

/// `PUT /api/v1/workspaces/{ws}/teams`: team slugs in the Project's org, `None` to clear.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct SetTeams {
    #[serde(default)]
    pub members_team: Option<String>,
    #[serde(default)]
    pub admins_team: Option<String>,
}

/// `POST /api/v1/workspaces/{ws}/invites`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Invite {
    pub login: String,
    pub role: Role,
}

/// Distinguishes an absent field from an explicit `null`.
pub(crate) mod double_option {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<T: Serialize, S: Serializer>(v: &Option<Option<T>>, s: S) -> Result<S::Ok, S::Error> {
        match v {
            Some(inner) => inner.serialize(s),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
        d: D,
    ) -> Result<Option<Option<T>>, D::Error> {
        Option::<T>::deserialize(d).map(Some)
    }
}

/// `GET /api/v1/workspaces/{ws}/search`'s answer (plan 06 §4).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SearchResults {
    pub hits: Vec<SearchHit>,
    /// Whether meaning-based results were possible: the server has a model.
    pub semantic: bool,
}

/// One issue or document found. Clients look it up in their replica.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SearchHit {
    #[serde(flatten)]
    pub target: HitTarget,
    /// The fused score; only the order means anything.
    pub score: f64,
    pub matched: MatchedBy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snippet: Option<Snippet>,
}

/// What a hit found (plan 14 §7.4).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HitTarget {
    Issue { issue: IssueId },
    /// A pull request (plan 16 §10).
    Pull { pull: crate::PullId },
    /// A document, at its best-matching section.
    Document {
        document: crate::DocumentId,
        section: Section,
    },
}

impl HitTarget {
    /// The issue found, if an issue was.
    pub fn issue(&self) -> Option<&IssueId> {
        match self {
            Self::Issue { issue } => Some(issue),
            Self::Pull { .. } | Self::Document { .. } => None,
        }
    }

    /// The pull request found, if one was.
    pub fn pull(&self) -> Option<&crate::PullId> {
        match self {
            Self::Pull { pull } => Some(pull),
            Self::Issue { .. } | Self::Document { .. } => None,
        }
    }
}

/// A document's section: where its heading starts and the headings above it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Section {
    /// The heading path, outermost first, such as `["Sync", "Webhooks"]`.
    pub headings: Vec<String>,
    /// The byte offset in the file, with `\n` line endings, where the section starts.
    pub offset: u32,
}

/// Why an issue is a hit.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MatchedBy {
    /// Its words matched.
    Text,
    /// Its meaning was near the query's.
    Meaning,
    Both,
    /// The query named it (`repo#123`).
    Reference,
    /// A filter-only query: it passed the filters.
    Filter,
}

/// Where a hit matched, with the matched words as byte ranges into `text` (gap-fill 3).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Snippet {
    pub source: SnippetSource,
    pub text: String,
    pub highlights: Vec<[u32; 2]>,
}

/// The part of an issue a snippet comes from.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "in", rename_all = "snake_case")]
pub enum SnippetSource {
    Title,
    Body,
    Comment { id: CommentId },
    /// A document's section.
    Section,
}

/// One entry of a repo folder, from `GET …/repos/{repo}/tree?path=` (plan 14 §2.4).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct TreeEntry {
    pub name: String,
    /// The path from the repo's root.
    pub path: String,
    pub kind: EntryKind,
    #[serde(default)]
    pub size: u64,
}

/// What a tree entry is.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    Folder,
    /// A Markdown file, which opens as a document.
    Markdown,
    File,
}

/// `GET …/repos/{repo}/files?path=&pr=`: a file's text as the default branch holds it, or as
/// pull request `pr`'s head does (D181).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct FileRead {
    /// Its mirror, if it is under a pinned folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document: Option<Object<crate::document::Document>>,
    /// The text with `\n` endings and no byte-order mark.
    pub text: String,
    pub blob: String,
    /// The branch read: the pull request's head, else the default branch.
    pub branch: String,
    /// The pull request read, by number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pull: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only: Option<crate::document::ReadOnly>,
}

/// `POST …/docs/pull`: opens the pull request a document is edited in, or answers its open
/// one (D179).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct OpenDocPull {
    pub repo: RepoId,
    pub path: String,
    /// The pull request's title, such as `Docs: Sync`.
    pub title: String,
}

/// A document's pull request, as a document command answers it (D179).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct DocPull {
    pub pull: PullId,
    pub number: u64,
    /// Its head branch, where the document is edited.
    pub branch: String,
}

/// `POST …/docs`: a new document, committed on a new review branch (D140).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct CreateDocument {
    pub repo: RepoId,
    /// The folder to create it in; empty for the repo's root.
    pub folder: String,
    pub title: String,
}

/// `POST …/docs/move`: renames or moves a document on its review branch.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct MoveDocument {
    pub repo: RepoId,
    pub from: String,
    pub to: String,
}

/// `POST …/docs/delete`: deletes a document on its review branch.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct DeleteDocument {
    pub repo: RepoId,
    pub path: String,
}

/// What a document command did: the file's live document on its pull request's branch.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct DocumentChanged {
    pub doc: Object<Doc>,
    /// The path the file has now.
    pub path: String,
    pub pull: DocPull,
}

/// A repository a picker offers (plan 07 §3.1): one the GitHub App's installation reaches.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct FoundRepo {
    pub id: RepoId,
    pub owner: String,
    pub name: String,
    pub private: bool,
}

/// A label a picker offers, from GitHub rather than the store (D71).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct FoundLabel {
    pub id: LabelId,
    pub name: String,
    pub color: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// An open milestone a picker offers.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct FoundMilestone {
    pub id: MilestoneId,
    pub number: u64,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due_on: Option<DateTime<Utc>>,
}

/// A user who can be assigned in a repository.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct FoundUser {
    pub id: UserId,
    pub login: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub avatar_url: String,
}

/// An issue a parent or relation picker offers, possibly outside the Project.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct FoundIssue {
    pub id: IssueId,
    pub owner: String,
    pub repo: String,
    pub number: u64,
    pub title: String,
    pub open: bool,
}

// --- Pull requests (plan 16) -------------------------------------------------------------------

/// `GET …/pulls/{id}/detail`: everything a pull request's page loads, in one response (plan 16
/// §6.3).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct PullDetail {
    /// The pull request, body included.
    pub pull: Object<PullRequest>,
    /// Submitted reviews, oldest first.
    pub reviews: Vec<Object<PullReview>>,
    pub threads: Vec<Object<ReviewThread>>,
    /// Review comments, oldest first.
    pub comments: Vec<Object<ReviewComment>>,
    /// Revisions, oldest first.
    pub revisions: Vec<Object<PullRevision>>,
    /// Conversation comments, oldest first.
    pub conversation: Vec<Object<Comment>>,
}

/// `GET …/pulls/{id}/checks`: the head commit's checks, read through from GitHub.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct PullChecks {
    /// The commit the checks ran on.
    pub head: String,
    pub checks: Vec<Check>,
}

/// `POST …/repos/{repo}/blobs`: blobs to read at once, for the first paint of a pull request
/// (plan 16 §6.3).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct BlobsRequest {
    /// Blob oids, at most [`BlobsRequest::MAX`].
    pub oids: Vec<String>,
}

impl BlobsRequest {
    /// The most oids one request may name.
    pub const MAX: usize = 500;
}

/// One line of the NDJSON `POST …/repos/{repo}/blobs` answers, in no particular order (gap-fill
/// 12).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct BlobText {
    pub oid: String,
    /// The size in bytes; 0 when `missing`.
    pub size: u64,
    pub binary: bool,
    /// The text, decoded as UTF-8 with invalid bytes replaced. `None` when the blob is binary,
    /// over [`READ_BYTES`](crate::diff::READ_BYTES), or missing; `GET …/blobs/{oid}` serves a
    /// binary blob's bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The repo holds no such blob.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub missing: bool,
}

/// `GET …/repos/{repo}/blob?commit=&path=`: the query.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct BlobPath {
    pub commit: String,
    pub path: String,
}

/// `GET …/repos/{repo}/blob?commit=&path=`: the blob a file had at a commit, for an outdated
/// thread's original file (plan 16 §6.3).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct BlobAt {
    pub oid: String,
    pub size: u64,
    pub binary: bool,
}

/// One check run or commit status context.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Check {
    pub kind: CheckKind,
    /// The check run's name or the status context.
    pub name: String,
    pub state: crate::live::CheckState,
    /// GitHub's own word: a check run's conclusion or status, or a context's state, such as
    /// `SUCCESS`, `SKIPPED` or `IN_PROGRESS`.
    pub outcome: String,
    /// Whether branch protection requires it.
    pub required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The details page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// The app that ran a check run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<DateTime<Utc>>,
}

/// Where a check comes from.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CheckKind {
    /// A Checks API run.
    Run,
    /// A legacy commit status context.
    Status,
}
