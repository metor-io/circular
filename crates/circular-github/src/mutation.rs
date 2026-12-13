//! GraphQL mutations, sent as one aliased document per batch (plan 05 §4, §6.1).
//!
//! GitHub runs a document's mutations in order and reports errors per alias, so one batch can
//! partly succeed. [`GitHub::mutate`] returns one result per mutation.

use serde_json::{Map, Value, json};

use crate::client::GitHub;
use crate::error::GitHubError;
use crate::secret::Secret;

/// Who a batch writes as (D41).
#[derive(Clone, Copy, Debug)]
pub enum Writer<'a> {
    /// The App's installation token: system writes.
    Installation(u64),
    /// A user's token: edits GitHub checks against their permissions.
    User(&'a Secret),
}

/// A Project field value, as `updateProjectV2ItemFieldValue` takes it.
#[derive(Clone, Debug, PartialEq)]
pub enum FieldInput {
    SingleSelect(String),
    Number(f64),
    /// `YYYY-MM-DD`.
    Date(String),
    Iteration(String),
    Text(String),
}

/// A field type `createProjectV2Field` can create.
#[derive(Clone, Debug, PartialEq)]
pub enum NewField {
    SingleSelect(Vec<String>),
    Number,
    Date,
    /// Iterations of `days` days starting on `start` (`YYYY-MM-DD`).
    Iteration { start: String, days: u32 },
}

/// One mutation. Node ids throughout.
#[derive(Clone, Debug, PartialEq)]
pub enum Mutation {
    UpdateIssue {
        id: String,
        title: Option<String>,
        body: Option<String>,
        assignees: Option<Vec<String>>,
        labels: Option<Vec<String>>,
        /// `Some(None)` clears the milestone.
        milestone: Option<Option<String>>,
    },
    /// `reason` is GitHub's `IssueClosedStateReason`: `COMPLETED`, `NOT_PLANNED`, `DUPLICATE`.
    CloseIssue { id: String, reason: &'static str },
    ReopenIssue { id: String },
    CreateIssue {
        repo: String,
        title: String,
        body: String,
        assignees: Vec<String>,
        labels: Vec<String>,
        milestone: Option<String>,
        parent: Option<String>,
    },
    AddSubIssue { parent: String, child: String },
    RemoveSubIssue { parent: String, child: String },
    AddBlockedBy { issue: String, blocker: String },
    RemoveBlockedBy { issue: String, blocker: String },
    SetField {
        project: String,
        item: String,
        field: String,
        value: FieldInput,
    },
    ClearField {
        project: String,
        item: String,
        field: String,
    },
    /// Sets, or with `None` clears, an issue field on an issue: how a Project field backed by
    /// one is written. A single select names the issue field's option.
    SetIssueField {
        issue: String,
        field: String,
        value: Option<FieldInput>,
    },
    /// Places the item after `after`, or first.
    MoveItem {
        project: String,
        item: String,
        after: Option<String>,
    },
    AddItem { project: String, content: String },
    AddComment { subject: String, body: String },
    UpdateComment { id: String, body: String },
    DeleteComment { id: String },
    CreateField {
        project: String,
        name: String,
        kind: NewField,
    },
    /// A branch named `name` at commit `oid`. Creates the review branch of a document
    /// (plan 14).
    CreateBranch { repo: String, name: String, oid: String },
    /// One commit on `branch` of `repo` (`owner/name`), refused unless the branch is still at
    /// `expected_head`. `additions` are paths and their new contents.
    Commit {
        repo: String,
        branch: String,
        expected_head: String,
        headline: String,
        body: String,
        additions: Vec<(String, String)>,
        deletions: Vec<String>,
    },
    /// A pull request from `head` into `base`.
    CreatePullRequest {
        repo: String,
        base: String,
        head: String,
        title: String,
        body: String,
        draft: bool,
    },
}

/// Why one mutation in a batch failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MutationError {
    /// GitHub's error `type`, such as `FORBIDDEN` or `NOT_FOUND`, if it gave one.
    pub kind: Option<String>,
    pub message: String,
}

impl MutationError {
    /// Whether GitHub refused a Project field write because an issue field backs the field.
    pub fn needs_issue_field(&self) -> bool {
        self.message.contains("updateIssueFieldValue")
    }

    /// Whether GitHub refused a commit because its branch moved past the expected head.
    pub fn is_stale_head(&self) -> bool {
        self.kind.as_deref() == Some("STALE_DATA")
            || self.message.contains("Expected branch to point to")
    }

    /// Whether GitHub refused for lack of permission.
    pub fn is_forbidden(&self) -> bool {
        matches!(self.kind.as_deref(), Some("FORBIDDEN" | "INSUFFICIENT_SCOPES"))
            || self.message.contains("does not have permission")
            || self.message.contains("Resource not accessible")
    }
}

/// What a successful mutation created, when it creates something.
pub type Created = Option<String>;

impl Mutation {
    /// The field name, input type and result selection.
    fn parts(&self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::UpdateIssue { .. } => ("updateIssue", "UpdateIssueInput", "issue { id }"),
            Self::CloseIssue { .. } => ("closeIssue", "CloseIssueInput", "issue { id }"),
            Self::ReopenIssue { .. } => ("reopenIssue", "ReopenIssueInput", "issue { id }"),
            Self::CreateIssue { .. } => ("createIssue", "CreateIssueInput", "issue { id }"),
            Self::AddSubIssue { .. } => ("addSubIssue", "AddSubIssueInput", "issue { id }"),
            Self::RemoveSubIssue { .. } => {
                ("removeSubIssue", "RemoveSubIssueInput", "issue { id }")
            }
            Self::AddBlockedBy { .. } => ("addBlockedBy", "AddBlockedByInput", "issue { id }"),
            Self::RemoveBlockedBy { .. } => {
                ("removeBlockedBy", "RemoveBlockedByInput", "issue { id }")
            }
            Self::SetField { .. } => (
                "updateProjectV2ItemFieldValue",
                "UpdateProjectV2ItemFieldValueInput",
                "projectV2Item { id }",
            ),
            Self::ClearField { .. } => (
                "clearProjectV2ItemFieldValue",
                "ClearProjectV2ItemFieldValueInput",
                "projectV2Item { id }",
            ),
            Self::SetIssueField { .. } => {
                ("setIssueFieldValue", "SetIssueFieldValueInput", "issue { id }")
            }
            Self::MoveItem { .. } => (
                "updateProjectV2ItemPosition",
                "UpdateProjectV2ItemPositionInput",
                "clientMutationId",
            ),
            Self::AddItem { .. } => (
                "addProjectV2ItemById",
                "AddProjectV2ItemByIdInput",
                "item { id }",
            ),
            Self::AddComment { .. } => (
                "addComment",
                "AddCommentInput",
                "commentEdge { node { id } }",
            ),
            Self::UpdateComment { .. } => (
                "updateIssueComment",
                "UpdateIssueCommentInput",
                "issueComment { id }",
            ),
            Self::DeleteComment { .. } => {
                ("deleteIssueComment", "DeleteIssueCommentInput", "clientMutationId")
            }
            Self::CreateField { .. } => (
                "createProjectV2Field",
                "CreateProjectV2FieldInput",
                "projectV2Field { ... on ProjectV2FieldCommon { id } }",
            ),
            Self::CreateBranch { .. } => ("createRef", "CreateRefInput", "ref { id }"),
            Self::Commit { .. } => (
                "createCommitOnBranch",
                "CreateCommitOnBranchInput",
                "commit { oid }",
            ),
            Self::CreatePullRequest { .. } => (
                "createPullRequest",
                "CreatePullRequestInput",
                "pullRequest { id }",
            ),
        }
    }

    /// The mutation's input object.
    fn input(&self) -> Value {
        let mut m = Map::new();
        let mut put = |k: &str, v: Value| {
            m.insert(k.into(), v);
        };
        match self {
            Self::UpdateIssue {
                id,
                title,
                body,
                assignees,
                labels,
                milestone,
            } => {
                put("id", json!(id));
                if let Some(t) = title {
                    put("title", json!(t));
                }
                if let Some(b) = body {
                    put("body", json!(b));
                }
                if let Some(a) = assignees {
                    put("assigneeIds", json!(a));
                }
                if let Some(l) = labels {
                    put("labelIds", json!(l));
                }
                if let Some(ms) = milestone {
                    put("milestoneId", json!(ms));
                }
            }
            Self::CloseIssue { id, reason } => {
                put("issueId", json!(id));
                put("stateReason", json!(reason));
            }
            Self::ReopenIssue { id } => put("issueId", json!(id)),
            Self::CreateIssue {
                repo,
                title,
                body,
                assignees,
                labels,
                milestone,
                parent,
            } => {
                put("repositoryId", json!(repo));
                put("title", json!(title));
                put("body", json!(body));
                put("assigneeIds", json!(assignees));
                put("labelIds", json!(labels));
                if let Some(ms) = milestone {
                    put("milestoneId", json!(ms));
                }
                if let Some(p) = parent {
                    put("parentIssueId", json!(p));
                }
            }
            Self::AddSubIssue { parent, child } => {
                put("issueId", json!(parent));
                put("subIssueId", json!(child));
                put("replaceParent", json!(true));
            }
            Self::RemoveSubIssue { parent, child } => {
                put("issueId", json!(parent));
                put("subIssueId", json!(child));
            }
            Self::AddBlockedBy { issue, blocker } | Self::RemoveBlockedBy { issue, blocker } => {
                put("issueId", json!(issue));
                put("blockingIssueId", json!(blocker));
            }
            Self::SetField {
                project,
                item,
                field,
                value,
            } => {
                put("projectId", json!(project));
                put("itemId", json!(item));
                put("fieldId", json!(field));
                put(
                    "value",
                    match value {
                        FieldInput::SingleSelect(o) => json!({"singleSelectOptionId": o}),
                        FieldInput::Number(n) => json!({"number": n}),
                        FieldInput::Date(d) => json!({"date": d}),
                        FieldInput::Iteration(i) => json!({"iterationId": i}),
                        FieldInput::Text(t) => json!({"text": t}),
                    },
                );
            }
            Self::ClearField {
                project,
                item,
                field,
            } => {
                put("projectId", json!(project));
                put("itemId", json!(item));
                put("fieldId", json!(field));
            }
            Self::SetIssueField { issue, field, value } => {
                put("issueId", json!(issue));
                let mut f = json!({"fieldId": field});
                let key = |v: &FieldInput| match v {
                    FieldInput::SingleSelect(o) => ("singleSelectOptionId", json!(o)),
                    FieldInput::Number(n) => ("numberValue", json!(n)),
                    FieldInput::Date(d) => ("dateValue", json!(d)),
                    // Issue fields have no iterations; a text value is the nearest.
                    FieldInput::Iteration(t) | FieldInput::Text(t) => ("textValue", json!(t)),
                };
                let (k, v) = match value {
                    Some(value) => key(value),
                    None => ("delete", json!(true)),
                };
                f[k] = v;
                put("issueFields", json!([f]));
            }
            Self::MoveItem {
                project,
                item,
                after,
            } => {
                put("projectId", json!(project));
                put("itemId", json!(item));
                put("afterId", json!(after));
            }
            Self::AddItem { project, content } => {
                put("projectId", json!(project));
                put("contentId", json!(content));
            }
            Self::AddComment { subject, body } => {
                put("subjectId", json!(subject));
                put("body", json!(body));
            }
            Self::UpdateComment { id, body } => {
                put("id", json!(id));
                put("body", json!(body));
            }
            Self::DeleteComment { id } => put("id", json!(id)),
            Self::CreateField {
                project,
                name,
                kind,
            } => {
                put("projectId", json!(project));
                put("name", json!(name));
                match kind {
                    NewField::SingleSelect(options) => {
                        put("dataType", json!("SINGLE_SELECT"));
                        let opts: Vec<Value> = options
                            .iter()
                            .map(|o| json!({"name": o, "color": "GRAY", "description": ""}))
                            .collect();
                        put("singleSelectOptions", json!(opts));
                    }
                    NewField::Number => put("dataType", json!("NUMBER")),
                    NewField::Date => put("dataType", json!("DATE")),
                    NewField::Iteration { start, days } => {
                        put("dataType", json!("ITERATION"));
                        put(
                            "iterationConfiguration",
                            json!({"startDate": start, "duration": days, "iterations": []}),
                        );
                    }
                }
            }
            Self::CreateBranch { repo, name, oid } => {
                put("repositoryId", json!(repo));
                put("name", json!(format!("refs/heads/{name}")));
                put("oid", json!(oid));
            }
            Self::Commit {
                repo,
                branch,
                expected_head,
                headline,
                body,
                additions,
                deletions,
            } => {
                use base64::Engine;
                let b64 = base64::engine::general_purpose::STANDARD;
                put(
                    "branch",
                    json!({"repositoryNameWithOwner": repo, "branchName": branch}),
                );
                put("expectedHeadOid", json!(expected_head));
                put("message", json!({"headline": headline, "body": body}));
                let additions: Vec<Value> = additions
                    .iter()
                    .map(|(path, contents)| json!({"path": path, "contents": b64.encode(contents)}))
                    .collect();
                let deletions: Vec<Value> = deletions.iter().map(|p| json!({"path": p})).collect();
                put(
                    "fileChanges",
                    json!({"additions": additions, "deletions": deletions}),
                );
            }
            Self::CreatePullRequest {
                repo,
                base,
                head,
                title,
                body,
                draft,
            } => {
                put("repositoryId", json!(repo));
                put("baseRefName", json!(base));
                put("headRefName", json!(head));
                put("title", json!(title));
                put("body", json!(body));
                put("draft", json!(draft));
            }
        }
        Value::Object(m)
    }

    /// The id a successful result names, from its selection.
    fn created(&self, data: &Value) -> Created {
        let pick = |path: &[&str]| {
            let mut v = data;
            for p in path {
                v = v.get(p)?;
            }
            v.as_str().map(str::to_owned)
        };
        match self {
            Self::CreateIssue { .. } => pick(&["issue", "id"]),
            Self::AddItem { .. } => pick(&["item", "id"]),
            Self::AddComment { .. } => pick(&["commentEdge", "node", "id"]),
            Self::CreateField { .. } => pick(&["projectV2Field", "id"]),
            Self::CreateBranch { .. } => pick(&["ref", "id"]),
            Self::Commit { .. } => pick(&["commit", "oid"]),
            Self::CreatePullRequest { .. } => pick(&["pullRequest", "id"]),
            _ => None,
        }
    }
}

/// The document and variables for `batch`: `m{i}: field(input: $v{i}) { selection }`.
pub fn document(batch: &[Mutation]) -> (String, Value) {
    let mut params = Vec::new();
    let mut fields = Vec::new();
    let mut vars = Map::new();
    for (i, m) in batch.iter().enumerate() {
        let (field, input, selection) = m.parts();
        params.push(format!("$v{i}: {input}!"));
        fields.push(format!("  m{i}: {field}(input: $v{i}) {{ {selection} }}"));
        vars.insert(format!("v{i}"), m.input());
    }
    let text = format!(
        "mutation Batch({}) {{\n{}\n}}",
        params.join(", "),
        fields.join("\n")
    );
    (text, Value::Object(vars))
}

impl GitHub {
    /// Sends `batch` as one document. The outer error is for the request as a whole (transport,
    /// HTTP, rate limits); each mutation then succeeded or failed on its own.
    pub async fn mutate(
        &self,
        writer: Writer<'_>,
        batch: &[Mutation],
    ) -> Result<Vec<Result<Created, MutationError>>, GitHubError> {
        if batch.is_empty() {
            return Ok(Vec::new());
        }
        let (text, vars) = document(batch);
        let body = json!({"query": text, "variables": vars, "operationName": "Batch"});
        let resp = self.post_graphql(writer, "Batch", &body).await?;
        let data = resp.get("data").cloned().unwrap_or(Value::Null);
        let errors = resp
            .get("errors")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if errors
            .iter()
            .any(|e| e.get("type").and_then(Value::as_str) == Some("RATE_LIMITED"))
        {
            return Err(GitHubError::RateLimited {
                what: "mutation batch".into(),
            });
        }
        let error_for = |alias: &str| {
            errors.iter().find_map(|e| {
                let at = e.get("path")?.as_array()?.first()?.as_str()?;
                (at == alias).then(|| MutationError {
                    kind: e.get("type").and_then(Value::as_str).map(str::to_owned),
                    message: e
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("mutation failed")
                        .to_owned(),
                })
            })
        };
        // Errors without a path apply to every mutation that has no data.
        let general = errors
            .iter()
            .find(|e| e.get("path").is_none())
            .map(|e| MutationError {
                kind: e.get("type").and_then(Value::as_str).map(str::to_owned),
                message: e
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("mutation failed")
                    .to_owned(),
            });
        Ok(batch
            .iter()
            .enumerate()
            .map(|(i, m)| {
                let alias = format!("m{i}");
                match data.get(&alias).filter(|v| !v.is_null()) {
                    Some(d) => Ok(m.created(d)),
                    None => Err(error_for(&alias).or_else(|| general.clone()).unwrap_or(
                        MutationError {
                            kind: None,
                            message: "GitHub returned no result".into(),
                        },
                    )),
                }
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issue_field_writes() {
        let set = Mutation::SetIssueField {
            issue: "I_1".into(),
            field: "IFSS_prio".into(),
            value: Some(FieldInput::SingleSelect("IFO_hi".into())),
        };
        let clear = Mutation::SetIssueField {
            issue: "I_1".into(),
            field: "IFD_start".into(),
            value: None,
        };
        let (text, vars) = document(&[set, clear]);
        assert!(text.contains("$v0: SetIssueFieldValueInput!"), "{text}");
        assert!(text.contains("m1: setIssueFieldValue(input: $v1) { issue { id } }"), "{text}");
        assert_eq!(
            vars,
            json!({
                "v0": {"issueId": "I_1",
                       "issueFields": [{"fieldId": "IFSS_prio", "singleSelectOptionId": "IFO_hi"}]},
                "v1": {"issueId": "I_1", "issueFields": [{"fieldId": "IFD_start", "delete": true}]},
            })
        );
    }
}
