//! The GraphQL operations sync runs (plan 02 §3.3), with their response shapes.
//!
//! Every operation looks its subject up with `node(id:)`, so a deleted subject reads as a null
//! node rather than an error.

use std::marker::PhantomData;

use chrono::{DateTime, NaiveDate, Utc};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::client::Query;
use crate::error::GitHubError;

/// Pastes the shared fragments after an operation. A macro, because `concat!` takes only
/// literals.
macro_rules! concat_query {
    ($op:literal, ISSUE_FULL) => {
        concat!(
            $op,
            "
fragment Actor on Actor { __typename login avatarUrl ... on Node { id } }
fragment IssueFull on Issue {
  id number title body state stateReason createdAt updatedAt closedAt
  repository { id name owner { login } isPrivate isArchived }
  author { ...Actor }
  assignees(first: 20) { totalCount nodes { id login name avatarUrl } }
  labels(first: 50) { totalCount nodes { id name color description } }
  milestone { id number title dueOn state }
  issueType { name }
  parent { id }
  subIssues(first: 50) { totalCount nodes { id } }
  blockedBy(first: 50) { totalCount nodes { id } }
  comments { totalCount }
  projectItems(first: 20, includeArchived: true) { nodes { id project { id } } }
  closedByPullRequestsReferences(first: 10, includeClosedPrs: true) { nodes { id } }
}"
        )
    };
    ($op:literal, ITEM_FULL) => {
        concat!(
            $op,
            "
fragment ItemFull on ProjectV2Item {
  id type isArchived updatedAt
  project { id }
  content { __typename ... on Issue { id } }
  fieldValues(first: 50) { nodes { __typename
    ... on ProjectV2ItemFieldTextValue { text field { ... on ProjectV2FieldCommon { id } } }
    ... on ProjectV2ItemFieldNumberValue { number field { ... on ProjectV2FieldCommon { id } } }
    ... on ProjectV2ItemFieldDateValue { date field { ... on ProjectV2FieldCommon { id } } }
    ... on ProjectV2ItemFieldSingleSelectValue { optionId field { ... on ProjectV2FieldCommon { id } } }
    ... on ProjectV2ItemFieldIterationValue { iterationId field { ... on ProjectV2FieldCommon { id } } }
    ... on ProjectV2ItemIssueFieldValue { field { ... on ProjectV2FieldCommon { id } } # issue-fields
      issueFieldValue { __typename # issue-fields
        ... on IssueFieldTextValue { text: value } # issue-fields
        ... on IssueFieldNumberValue { number: value } # issue-fields
        ... on IssueFieldDateValue { date: value } # issue-fields
        ... on IssueFieldSingleSelectValue { optionId } } } # issue-fields
  } }
}"
        )
    };
}

/// One issue with everything sync stores.
pub struct IssueQuery;
impl Query for IssueQuery {
    const NAME: &'static str = "Issue";
    const TEXT: &'static str = concat_query!(
        "query Issue($id: ID!) { node(id: $id) { __typename ... on Issue { ...IssueFull } } }",
        ISSUE_FULL
    );
    type Vars = ById;
    type Data = NodeData<GhIssue>;
}

/// One page of a connection.
#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Connection<T> {
    #[serde(default)]
    pub total_count: Option<u32>,
    #[serde(default)]
    pub page_info: Option<PageInfo>,
    /// GitHub may return null entries for nodes the token can't see.
    #[serde(default = "Vec::new")]
    pub nodes: Vec<Option<T>>,
}

impl<T> Connection<T> {
    /// The non-null nodes.
    pub fn items(&self) -> impl Iterator<Item = &T> {
        self.nodes.iter().flatten()
    }

    /// The cursor for the next page, if there is one.
    pub fn next(&self) -> Option<&str> {
        let p = self.page_info.as_ref()?;
        if p.has_next_page {
            p.end_cursor.as_deref()
        } else {
            None
        }
    }

    /// Whether the first page holds everything.
    pub fn is_complete(&self) -> bool {
        self.next().is_none()
            && self
                .total_count
                .is_none_or(|t| t as usize <= self.nodes.len())
    }
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PageInfo {
    pub has_next_page: bool,
    pub end_cursor: Option<String>,
}

/// Something identified only by its node id.
#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Node {
    pub id: String,
}

#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Login {
    pub login: String,
}

#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Count {
    pub total_count: u32,
}

/// `{ node }`, the shape of every lookup here.
///
/// `node(id:)` returns null for a deleted id and `{"__typename": ..}` alone for a node of
/// another type, such as a pull request's id given to an issue query. [`Self::into_node`]
/// reads both as `None`.
#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(bound = "")]
pub struct NodeData<T> {
    node: Option<Value>,
    #[serde(skip)]
    _type: PhantomData<fn() -> T>,
}

impl<T: DeserializeOwned> NodeData<T> {
    /// The node if it is one of `typenames`, parsed.
    pub fn into_node_of(self, typenames: &[&str]) -> Result<Option<T>, GitHubError> {
        let found = self
            .node
            .as_ref()
            .and_then(|n| n.get("__typename")?.as_str())
            .filter(|t| typenames.contains(t))
            .map(str::to_owned);
        match found {
            Some(t) => self.into_node(&t),
            None => Ok(None),
        }
    }

    /// The node if it is a `typename`, parsed.
    pub fn into_node(self, typename: &str) -> Result<Option<T>, GitHubError> {
        let Some(node) = self.node else {
            return Ok(None);
        };
        if node.get("__typename").and_then(Value::as_str) != Some(typename) {
            return Ok(None);
        }
        serde_json::from_value(node)
            .map(Some)
            .map_err(|e| GitHubError::Unexpected {
                what: typename.into(),
                message: e.to_string(),
            })
    }
}

/// Variables of a lookup by id, with an optional page cursor.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct ById {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
}

impl ById {
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            after: None,
        }
    }

    pub fn page(id: impl Into<String>, after: Option<&str>) -> Self {
        Self {
            id: id.into(),
            after: after.map(str::to_owned),
        }
    }
}

// --- Issues ------------------------------------------------------------------------------------

/// An issue as `IssueFull` returns it.
#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GhIssue {
    pub id: String,
    pub number: u64,
    pub title: String,
    pub body: String,
    pub state: GhIssueState,
    pub state_reason: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub closed_at: Option<DateTime<Utc>>,
    pub repository: GhRepo,
    pub author: Option<GhActor>,
    pub assignees: Connection<GhUser>,
    pub labels: Option<Connection<GhLabel>>,
    pub milestone: Option<GhMilestone>,
    pub issue_type: Option<GhIssueType>,
    pub parent: Option<Node>,
    pub sub_issues: Connection<Node>,
    pub blocked_by: Connection<Node>,
    pub comments: Count,
    pub project_items: Connection<GhIssueItem>,
    /// Pull requests that close it on merge, the "Development" sidebar's links included
    /// (plan 16 §4.1).
    #[serde(default)]
    pub closed_by_pull_requests_references: Option<Connection<Node>>,
}

#[derive(Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum GhIssueState {
    Open,
    Closed,
}

#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GhRepo {
    pub id: String,
    pub name: String,
    pub owner: Login,
    pub is_private: bool,
    pub is_archived: bool,
}

/// An issue's or comment's author: a user, bot, mannequin or organization.
#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GhActor {
    #[serde(rename = "__typename")]
    pub typename: String,
    pub login: String,
    pub avatar_url: String,
    pub id: Option<String>,
}

#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GhUser {
    pub id: String,
    pub login: String,
    pub name: Option<String>,
    pub avatar_url: String,
}

#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct GhLabel {
    pub id: String,
    pub name: String,
    pub color: String,
    pub description: Option<String>,
}

#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GhMilestone {
    pub id: String,
    pub number: u64,
    pub title: String,
    pub due_on: Option<DateTime<Utc>>,
    pub state: GhIssueState,
}

#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct GhIssueType {
    pub name: String,
}

#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct GhIssueItem {
    pub id: String,
    pub project: Node,
}

/// Variables of [`IssuesQuery`].
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct ByIds {
    pub ids: Vec<String>,
}

/// `{ nodes }`, the shape of a batch lookup. Entries for deleted ids are null.
#[derive(Deserialize, Clone, Debug, PartialEq)]
pub struct NodesData {
    pub nodes: Vec<Option<Value>>,
}

/// Issues by id, up to [`IssuesQuery::BATCH`] at a time, for the sweep.
pub struct IssuesQuery;
impl IssuesQuery {
    /// Ids per call. Each issue asks for about 200 nested nodes, far under GitHub's limits.
    pub const BATCH: usize = 25;
}
impl Query for IssuesQuery {
    const NAME: &'static str = "Issues";
    const TEXT: &'static str = concat_query!(
        "query Issues($ids: [ID!]!) { nodes(ids: $ids) { __typename ... on Issue { ...IssueFull } } }",
        ISSUE_FULL
    );
    type Vars = ByIds;
    type Data = NodesData;
}

/// Variables of [`IssueByRefQuery`].
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct ByRef {
    pub owner: String,
    pub name: String,
    pub number: u64,
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
pub struct RepoIssue {
    pub repository: Option<IssueSlot>,
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
pub struct IssueSlot {
    pub issue: Option<GhIssue>,
}

/// An issue by `owner/repo#N`, for a predecessor outside every workspace (D71).
pub struct IssueByRefQuery;
impl Query for IssueByRefQuery {
    const NAME: &'static str = "IssueByRef";
    const TEXT: &'static str = concat_query!(
        "query IssueByRef($owner: String!, $name: String!, $number: Int!) {
  repository(owner: $owner, name: $name) { issue(number: $number) { ...IssueFull } } }",
        ISSUE_FULL
    );
    type Vars = ByRef;
    type Data = RepoIssue;
}

/// The next page of one of an issue's capped connections.
macro_rules! issue_page {
    ($ty:ident, $name:literal, $conn:literal, $fields:literal, $node:ty) => {
        #[doc = concat!("The next page of an issue's `", $conn, "`.")]
        pub struct $ty;
        impl Query for $ty {
            const NAME: &'static str = $name;
            const TEXT: &'static str = concat!(
                "query ", $name, "($id: ID!, $after: String) { node(id: $id) { __typename ... on Issue { ",
                $conn, "(first: 100, after: $after) { totalCount pageInfo { hasNextPage endCursor } nodes { ",
                $fields, " } } } } }"
            );
            type Vars = ById;
            type Data = NodeData<IssuePage<$node>>;
        }
    };
}

/// One page of an issue connection, under whichever field the query asked for.
#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IssuePage<T> {
    #[serde(
        alias = "assignees",
        alias = "labels",
        alias = "subIssues",
        alias = "blockedBy"
    )]
    pub page: Connection<T>,
}

issue_page!(
    IssueAssigneesPage,
    "IssueAssigneesPage",
    "assignees",
    "id login name avatarUrl",
    GhUser
);
issue_page!(
    IssueLabelsPage,
    "IssueLabelsPage",
    "labels",
    "id name color description",
    GhLabel
);
issue_page!(
    IssueSubIssuesPage,
    "IssueSubIssuesPage",
    "subIssues",
    "id",
    Node
);
issue_page!(
    IssueBlockedByPage,
    "IssueBlockedByPage",
    "blockedBy",
    "id",
    Node
);

/// An issue comment.
#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GhComment {
    pub id: String,
    pub body: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub author: Option<GhActor>,
    pub issue: Node,
    /// Set when the comment is on a pull request's conversation (D163).
    #[serde(default)]
    pub pull_request: Option<Node>,
    /// Whether a maintainer hid it, and why (D158).
    #[serde(default)]
    pub is_minimized: bool,
    #[serde(default)]
    pub minimized_reason: Option<String>,
}

/// An issue's or pull request's conversation comments, 100 at a time (D163).
pub struct IssueCommentsQuery;
impl Query for IssueCommentsQuery {
    const NAME: &'static str = "IssueComments";
    const TEXT: &'static str = "query IssueComments($id: ID!, $after: String) {
  node(id: $id) { __typename
    ... on Issue { comments(first: 100, after: $after) { ...Comments } }
    ... on PullRequest { comments(first: 100, after: $after) { ...Comments } } } }
fragment Comments on IssueCommentConnection {
  totalCount pageInfo { hasNextPage endCursor }
  nodes { id body createdAt updatedAt author { __typename login avatarUrl ... on Node { id } } issue { id } pullRequest { id } isMinimized minimizedReason }
}";
    type Vars = ById;
    type Data = NodeData<IssueComments>;
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
pub struct IssueComments {
    pub comments: Connection<GhComment>,
}

/// One comment.
pub struct CommentQuery;
impl Query for CommentQuery {
    const NAME: &'static str = "Comment";
    const TEXT: &'static str =
        "query Comment($id: ID!) { node(id: $id) { __typename ... on IssueComment {
  id body createdAt updatedAt author { __typename login avatarUrl ... on Node { id } } issue { id } pullRequest { id } isMinimized minimizedReason
} } }";
    type Vars = ById;
    type Data = NodeData<GhComment>;
}

// --- Projects ----------------------------------------------------------------------------------

/// A Project item with its field values.
#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GhItem {
    pub id: String,
    /// `ISSUE`, `PULL_REQUEST`, `DRAFT_ISSUE` or `REDACTED`.
    #[serde(rename = "type")]
    pub kind: String,
    pub is_archived: bool,
    pub updated_at: DateTime<Utc>,
    pub project: Node,
    pub content: Option<GhContent>,
    pub field_values: Connection<GhFieldValue>,
}

impl GhItem {
    /// The issue this item holds, if it holds one (D69).
    pub fn issue(&self) -> Option<&str> {
        match &self.content {
            Some(GhContent::Issue { id }) if self.kind == "ISSUE" => Some(id),
            _ => None,
        }
    }
}

/// What an item holds. Only issues carry an id here.
#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "__typename")]
pub enum GhContent {
    Issue {
        id: String,
    },
    #[serde(other)]
    Other,
}

/// A field id inside a value.
#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct FieldRef {
    pub id: Option<String>,
}

/// One field value. Built-in fields (assignees, labels and so on) read as `Other`.
#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "__typename")]
pub enum GhFieldValue {
    #[serde(rename = "ProjectV2ItemFieldTextValue")]
    Text {
        text: Option<String>,
        field: FieldRef,
    },
    #[serde(rename = "ProjectV2ItemFieldNumberValue")]
    Number {
        number: Option<f64>,
        field: FieldRef,
    },
    #[serde(rename = "ProjectV2ItemFieldDateValue")]
    Date {
        date: Option<NaiveDate>,
        field: FieldRef,
    },
    #[serde(rename = "ProjectV2ItemFieldSingleSelectValue")]
    SingleSelect {
        #[serde(rename = "optionId")]
        option_id: Option<String>,
        field: FieldRef,
    },
    #[serde(rename = "ProjectV2ItemFieldIterationValue")]
    Iteration {
        #[serde(rename = "iterationId")]
        iteration_id: Option<String>,
        field: FieldRef,
    },
    /// A value of a field backed by an issue field. A single select's option is the issue
    /// field's, not the Project's.
    #[serde(rename = "ProjectV2ItemIssueFieldValue")]
    Issue {
        field: FieldRef,
        #[serde(rename = "issueFieldValue")]
        value: Option<GhIssueFieldValue>,
    },
    #[serde(other)]
    Other,
}

/// An issue field's value.
#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "__typename")]
pub enum GhIssueFieldValue {
    #[serde(rename = "IssueFieldTextValue")]
    Text { text: String },
    #[serde(rename = "IssueFieldNumberValue")]
    Number { number: f64 },
    #[serde(rename = "IssueFieldDateValue")]
    Date { date: NaiveDate },
    #[serde(rename = "IssueFieldSingleSelectValue")]
    SingleSelect {
        #[serde(rename = "optionId")]
        option_id: Option<String>,
    },
    #[serde(other)]
    Other,
}

/// A Project's items in board order, with field values (plan 02 §5.4).
pub struct ProjectItemsQuery;
impl Query for ProjectItemsQuery {
    const NAME: &'static str = "ProjectItems";
    const TEXT: &'static str = concat_query!(
        "query ProjectItems($id: ID!, $after: String) { node(id: $id) { __typename ... on ProjectV2 {
  items(first: 100, after: $after, orderBy: {field: POSITION, direction: ASC}) {
    totalCount pageInfo { hasNextPage endCursor } nodes { ...ItemFull } } } } }",
        ITEM_FULL
    );
    type Vars = ById;
    type Data = NodeData<ProjectItems<GhItem>>;
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
pub struct ProjectItems<T> {
    pub items: Connection<T>,
}

/// An item's identity and freshness, for the incremental pass and ordering.
#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GhItemStub {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub updated_at: DateTime<Utc>,
    pub content: Option<GhContent>,
}

impl GhItemStub {
    /// The issue this item holds, if it holds one.
    pub fn issue(&self) -> Option<&str> {
        match &self.content {
            Some(GhContent::Issue { id }) if self.kind == "ISSUE" => Some(id),
            _ => None,
        }
    }
}

/// A Project's item ids in board order.
pub struct ProjectItemIdsQuery;
impl Query for ProjectItemIdsQuery {
    const NAME: &'static str = "ProjectItemIds";
    const TEXT: &'static str = "query ProjectItemIds($id: ID!, $after: String) { node(id: $id) { __typename ... on ProjectV2 {
  items(first: 100, after: $after, orderBy: {field: POSITION, direction: ASC}) {
    totalCount pageInfo { hasNextPage endCursor }
    nodes { id type updatedAt content { __typename ... on Issue { id } } } } } } }";
    type Vars = ById;
    type Data = NodeData<ProjectItems<GhItemStub>>;
}

/// One item.
pub struct ProjectItemQuery;
impl Query for ProjectItemQuery {
    const NAME: &'static str = "ProjectItem";
    const TEXT: &'static str = concat_query!(
        "query ProjectItem($id: ID!) { node(id: $id) { __typename ... on ProjectV2Item { ...ItemFull } } }",
        ITEM_FULL
    );
    type Vars = ById;
    type Data = NodeData<GhItem>;
}

/// A Project's definition: its fields, options, iterations and workflows.
#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GhProject {
    pub id: String,
    pub title: String,
    pub number: u64,
    pub owner: Option<Login>,
    pub fields: Connection<GhField>,
    pub workflows: Connection<GhWorkflow>,
}

/// A Project field definition.
#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "__typename")]
pub enum GhField {
    #[serde(rename = "ProjectV2Field")]
    Plain {
        id: String,
        name: String,
        #[serde(rename = "dataType")]
        data_type: String,
        #[serde(rename = "issueField", default)]
        issue_field: Option<GhIssueField>,
    },
    #[serde(rename = "ProjectV2SingleSelectField")]
    SingleSelect {
        id: String,
        name: String,
        options: Vec<GhOption>,
        #[serde(rename = "issueField", default)]
        issue_field: Option<GhIssueField>,
    },
    #[serde(rename = "ProjectV2IterationField")]
    Iteration {
        id: String,
        name: String,
        configuration: GhIterationConfig,
    },
    #[serde(other)]
    Other,
}

impl GhField {
    /// The field's id, if it's a kind sync knows.
    pub fn id(&self) -> Option<&str> {
        match self {
            Self::Plain { id, .. } | Self::SingleSelect { id, .. } | Self::Iteration { id, .. } => {
                Some(id)
            }
            Self::Other => None,
        }
    }
}

/// The organization issue field behind a Project field.
#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct GhIssueField {
    pub id: String,
    /// A single select's options.
    #[serde(default)]
    pub options: Vec<GhIssueFieldOption>,
}

#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct GhIssueFieldOption {
    pub id: String,
    pub name: String,
}

#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct GhOption {
    pub id: String,
    pub name: String,
    pub color: String,
}

#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GhIterationConfig {
    pub iterations: Vec<GhIteration>,
    pub completed_iterations: Vec<GhIteration>,
}

#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GhIteration {
    pub id: String,
    pub title: String,
    pub start_date: NaiveDate,
    pub duration: u32,
}

#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct GhWorkflow {
    pub name: String,
    pub enabled: bool,
}

/// A Project's definition.
pub struct ProjectDefinitionQuery;
impl Query for ProjectDefinitionQuery {
    const NAME: &'static str = "ProjectDefinition";
    const TEXT: &'static str =
        "query ProjectDefinition($id: ID!) { node(id: $id) { __typename ... on ProjectV2 {
  id title number owner { ... on Organization { login } }
  fields(first: 50) { nodes { __typename
    ... on ProjectV2Field { id name dataType
      issueField { ... on Node { id } } # issue-fields
    }
    ... on ProjectV2SingleSelectField { id name options { id name color }
      issueField { ... on Node { id } ... on IssueFieldSingleSelect { options { id name } } } # issue-fields
    }
    ... on ProjectV2IterationField { id name configuration {
      iterations { id title startDate duration }
      completedIterations { id title startDate duration } } }
  } }
  workflows(first: 20) { nodes { name enabled } }
} } }";
    type Vars = ById;
    type Data = NodeData<GhProject>;
}


/// Variables of [`ProjectByNumberQuery`].
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct OrgProject {
    pub org: String,
    pub number: u64,
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct OrgProjectData {
    pub organization: Option<OrgProjectOrg>,
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct OrgProjectOrg {
    pub project_v2: Option<Node>,
}

/// An organization Project's node id by number, for workspace setup.
pub struct ProjectByNumberQuery;
impl Query for ProjectByNumberQuery {
    const NAME: &'static str = "ProjectByNumber";
    const TEXT: &'static str = "query ProjectByNumber($org: String!, $number: Int!) {
  organization(login: $org) { projectV2(number: $number) { id } } }";
    type Vars = OrgProject;
    type Data = OrgProjectData;
}
// --- Repos -------------------------------------------------------------------------------------

/// A repository.
pub struct RepoQuery;
impl Query for RepoQuery {
    const NAME: &'static str = "Repo";
    const TEXT: &'static str =
        "query Repo($id: ID!) { node(id: $id) { __typename ... on Repository {
  id name owner { login } isPrivate isArchived } } }";
    type Vars = ById;
    type Data = NodeData<GhRepo>;
}

/// Variables of [`RepoIssuesSinceQuery`].
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct IssuesSince {
    pub id: String,
    pub since: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GhIssueStamp {
    pub id: String,
    pub updated_at: DateTime<Utc>,
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
pub struct RepoIssues {
    pub issues: Connection<GhIssueStamp>,
}

/// A repository's issues updated since a time, oldest update first (plan 02 §6.1).
pub struct RepoIssuesSinceQuery;
impl Query for RepoIssuesSinceQuery {
    const NAME: &'static str = "RepoIssuesSince";
    const TEXT: &'static str = "query RepoIssuesSince($id: ID!, $since: DateTime!, $after: String) {
  node(id: $id) { __typename ... on Repository {
    issues(first: 100, after: $after, filterBy: {since: $since}, orderBy: {field: UPDATED_AT, direction: ASC}) {
      totalCount pageInfo { hasNextPage endCursor } nodes { id updatedAt } } } } }";
    type Vars = IssuesSince;
    type Data = NodeData<RepoIssues>;
}

// --- Teams and users (plan 03 §4) ----------------------------------------------------------------

/// A team with one page of its members. Membership includes child teams' members, as GitHub's
/// team permissions do.
#[derive(Deserialize, Clone, Debug, PartialEq)]
pub struct GhTeam {
    pub id: String,
    pub slug: String,
    pub organization: GhLogin,
    pub members: Connection<GhUser>,
}

#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct GhLogin {
    pub login: String,
}

/// A team and a page of its members, by node id, so a renamed team is still found.
pub struct TeamQuery;
impl Query for TeamQuery {
    const NAME: &'static str = "Team";
    const TEXT: &'static str =
        "query Team($id: ID!, $after: String) { node(id: $id) { __typename ... on Team {
  id slug organization { login }
  members(first: 100, after: $after) { totalCount pageInfo { hasNextPage endCursor }
    nodes { id login name avatarUrl } } } } }";
    type Vars = ById;
    type Data = NodeData<GhTeam>;
}

/// Variables of [`TeamBySlugQuery`].
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct OrgTeam {
    pub org: String,
    pub slug: String,
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
pub struct OrgTeamData {
    pub organization: Option<OrgTeamOrg>,
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
pub struct OrgTeamOrg {
    pub team: Option<GhTeamRef>,
}

#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct GhTeamRef {
    pub id: String,
    pub slug: String,
}

/// Resolves a team slug in an organization, for configuring a workspace's teams.
pub struct TeamBySlugQuery;
impl Query for TeamBySlugQuery {
    const NAME: &'static str = "TeamBySlug";
    const TEXT: &'static str = "query TeamBySlug($org: String!, $slug: String!) {
  organization(login: $org) { team(slug: $slug) { id slug } } }";
    type Vars = OrgTeam;
    type Data = OrgTeamData;
}

/// A user as REST's `GET /user` and `GET /users/{login}` return them.
#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct GhViewer {
    #[serde(rename = "node_id")]
    pub id: String,
    pub login: String,
    pub name: Option<String>,
    pub avatar_url: String,
}

impl From<GhViewer> for GhUser {
    fn from(v: GhViewer) -> Self {
        Self {
            id: v.id,
            login: v.login,
            name: v.name,
            avatar_url: v.avatar_url,
        }
    }
}

/// `GET /orgs/{org}/teams/{slug}/memberships/{login}`.
#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct GhTeamMembership {
    /// `active`, or `pending` for an invitation not yet accepted.
    pub state: String,
}
// --- Picker lookups (plan 07 §3.1, D71) ------------------------------------------------------

/// Variables of the per-repo lookups: the repo's node id and the text typed so far.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct RepoLookup {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub q: Option<String>,
}

/// A repository's labels, as a picker lists them.
#[derive(Deserialize, Clone, Debug, PartialEq)]
pub struct RepoLabels {
    pub labels: Connection<GhLabel>,
}

/// A repository's open milestones.
#[derive(Deserialize, Clone, Debug, PartialEq)]
pub struct RepoMilestones {
    pub milestones: Connection<GhMilestone>,
}

/// The users who can be assigned in a repository.
#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RepoAssignees {
    pub assignable_users: Connection<GhUser>,
}

macro_rules! repo_lookup {
    ($ty:ident, $name:literal, $body:literal, $data:ty) => {
        #[doc = concat!("`", $name, "`: up to 50 matches in one repository, by node id.")]
        pub struct $ty;
        impl Query for $ty {
            const NAME: &'static str = $name;
            const TEXT: &'static str = concat!(
                "query ", $name, "($id: ID!, $q: String) { node(id: $id) { __typename ... on Repository { ",
                $body, " } } }"
            );
            type Vars = RepoLookup;
            type Data = NodeData<$data>;
        }
    };
}

repo_lookup!(
    LookupLabels,
    "LookupLabels",
    "labels(first: 50, query: $q, orderBy: {field: NAME, direction: ASC}) { nodes { id name color description } }",
    RepoLabels
);
repo_lookup!(
    LookupMilestones,
    "LookupMilestones",
    "milestones(first: 50, query: $q, states: [OPEN], orderBy: {field: DUE_DATE, direction: ASC}) { nodes { id number title dueOn state } }",
    RepoMilestones
);
repo_lookup!(
    LookupAssignees,
    "LookupAssignees",
    "assignableUsers(first: 50, query: $q) { nodes { id login name avatarUrl } }",
    RepoAssignees
);

/// Variables of [`LookupIssues`]: a GitHub search string.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct SearchVars {
    pub q: String,
}

/// An issue as a search lists it.
#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct GhFoundIssue {
    pub id: String,
    pub number: u64,
    pub title: String,
    pub state: GhIssueState,
    pub repository: GhRepo,
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
pub struct FoundIssues {
    pub search: Connection<GhFoundIssue>,
}

/// Issues matching a GitHub search, for parent and relation pickers.
pub struct LookupIssues;
impl Query for LookupIssues {
    const NAME: &'static str = "LookupIssues";
    const TEXT: &'static str = "query LookupIssues($q: String!) { search(type: ISSUE, query: $q, first: 50) {
  nodes { ... on Issue { id number title state repository { id name owner { login } isPrivate isArchived } } } } }";
    type Vars = SearchVars;
    type Data = FoundIssues;
}

/// One page of `GET /installation/repositories`.
#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct InstallationRepos {
    pub total_count: u32,
    pub repositories: Vec<RestRepo>,
}

/// A repository as REST returns it.
#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct RestRepo {
    pub node_id: String,
    pub name: String,
    pub owner: RestOwner,
    pub private: bool,
    pub archived: bool,
}

#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct RestOwner {
    pub login: String,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// Every operation names itself as its Query::NAME and closes its braces.
    #[test]
    fn texts_are_well_formed() {
        fn check<Q: Query>() {
            assert!(
                Q::TEXT.starts_with(&format!("query {}(", Q::NAME)),
                "{}",
                Q::NAME
            );
            for text in [Q::TEXT.into(), crate::Features::from_iter([]).strip(Q::TEXT)] {
                let open = text.matches('{').count();
                let close = text.matches('}').count();
                assert_eq!(open, close, "{}: {text}", Q::NAME);
            }
        }
        check::<IssueQuery>();
        check::<IssuesQuery>();
        check::<IssueByRefQuery>();
        check::<LookupLabels>();
        check::<LookupMilestones>();
        check::<LookupAssignees>();
        check::<LookupIssues>();
        check::<IssueAssigneesPage>();
        check::<IssueLabelsPage>();
        check::<IssueSubIssuesPage>();
        check::<IssueBlockedByPage>();
        check::<IssueCommentsQuery>();
        check::<CommentQuery>();
        check::<ProjectItemsQuery>();
        check::<ProjectItemIdsQuery>();
        check::<ProjectItemQuery>();
        check::<ProjectDefinitionQuery>();
        check::<RepoQuery>();
        check::<RepoIssuesSinceQuery>();
        check::<TeamQuery>();
        check::<TeamBySlugQuery>();
        check::<ProjectByNumberQuery>();
        check::<crate::pulls::PullHeadQuery>();
    }

    #[test]
    fn field_values_decode_by_typename() {
        let v: Vec<GhFieldValue> = serde_json::from_value(json!([
            {"__typename": "ProjectV2ItemFieldSingleSelectValue", "optionId": "o1", "field": {"id": "F1"}},
            {"__typename": "ProjectV2ItemFieldDateValue", "date": "2027-01-04", "field": {"id": "F2"}},
            {"__typename": "ProjectV2ItemFieldLabelValue"},
        ]))
        .unwrap();
        assert!(
            matches!(&v[0], GhFieldValue::SingleSelect { option_id: Some(o), .. } if o == "o1")
        );
        assert!(matches!(&v[1], GhFieldValue::Date { date: Some(_), .. }));
        assert_eq!(v[2], GhFieldValue::Other);
    }

    #[test]
    fn items_holding_prs_or_drafts_have_no_issue() {
        let item = |kind: &str, content: serde_json::Value| -> GhItemStub {
            serde_json::from_value(json!({"id": "PVTI", "type": kind,
                "updatedAt": "2026-12-12T00:00:00Z", "content": content}))
            .unwrap()
        };
        assert_eq!(
            item("ISSUE", json!({"__typename": "Issue", "id": "I_1"})).issue(),
            Some("I_1")
        );
        assert_eq!(
            item("PULL_REQUEST", json!({"__typename": "PullRequest"})).issue(),
            None
        );
        assert_eq!(
            item("DRAFT_ISSUE", json!({"__typename": "DraftIssue"})).issue(),
            None
        );
        assert_eq!(item("REDACTED", json!(null)).issue(), None);
    }

    #[test]
    fn connection_completeness() {
        let c: Connection<Node> = serde_json::from_value(json!({
            "totalCount": 2, "nodes": [{"id": "a"}, null]
        }))
        .unwrap();
        assert!(c.is_complete());
        assert_eq!(c.items().count(), 1);
        let c: Connection<Node> = serde_json::from_value(json!({
            "totalCount": 60, "pageInfo": {"hasNextPage": true, "endCursor": "x"}, "nodes": []
        }))
        .unwrap();
        assert_eq!(c.next(), Some("x"));
        assert!(!c.is_complete());
    }
}

/// Whether the token's user may edit an issue: who may type in its live description (plan 13,
/// D131).
pub struct CanUpdateIssueQuery;
impl Query for CanUpdateIssueQuery {
    const NAME: &'static str = "CanUpdateIssue";
    const TEXT: &'static str =
        "query CanUpdateIssue($id: ID!) { node(id: $id) { __typename ... on Issue { viewerCanUpdate } } }";
    type Vars = ById;
    type Data = NodeData<GhCanUpdate>;
}

/// [`CanUpdateIssueQuery`]'s issue.
#[derive(Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GhCanUpdate {
    pub viewer_can_update: bool,
}
