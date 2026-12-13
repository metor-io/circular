//! Repository files for documents (plan 14): branch heads, trees, file reads and folder
//! listings over REST, and the GraphQL a document's repo and review need.

use base64::Engine;
use reqwest::Method;
use serde::{Deserialize, Serialize};

use crate::client::{GitHub, Query};
use crate::error::GitHubError;
use crate::queries::{ById, NodeData};
use crate::secret::Secret;

/// One entry of a recursive tree.
#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct GhTreeEntry {
    pub path: String,
    /// `blob`, `tree` or `commit` (a submodule).
    #[serde(rename = "type")]
    pub kind: String,
    pub sha: String,
    #[serde(default)]
    pub size: u64,
}

/// `GET …/git/trees/{sha}?recursive=1`.
#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct GhTree {
    pub sha: String,
    /// GitHub cut the listing short: the repo has over 100,000 entries.
    #[serde(default)]
    pub truncated: bool,
    pub tree: Vec<GhTreeEntry>,
}

/// One entry of a folder, from the contents API.
#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct GhDirEntry {
    pub name: String,
    pub path: String,
    /// `file`, `dir`, `symlink` or `submodule`.
    #[serde(rename = "type")]
    pub kind: String,
    pub sha: String,
    #[serde(default)]
    pub size: u64,
}

/// A file read at a commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GhFile {
    /// Its blob.
    pub sha: String,
    pub size: u64,
    /// Its bytes; `None` when GitHub serves none, for files over 1 MB.
    pub bytes: Option<Vec<u8>>,
}

#[derive(Deserialize)]
struct RawFile {
    sha: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    encoding: String,
    #[serde(default)]
    content: String,
}

#[derive(Deserialize)]
struct RawRef {
    object: RefObject,
}

#[derive(Deserialize)]
struct RefObject {
    sha: String,
}

/// A path's segments percent-encoded for a URL.
pub fn encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for b in path.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn not_found(e: &GitHubError) -> bool {
    matches!(e, GitHubError::Http { status: 404 | 409, .. })
}

impl GitHub {
    /// The commit `branch` points at, or `None` if there is no such branch.
    pub async fn branch_head(
        &self,
        installation: u64,
        repo: &str,
        branch: &str,
    ) -> Result<Option<String>, GitHubError> {
        let path = format!("repos/{repo}/git/ref/heads/{}", encode_path(branch));
        match self.rest::<RawRef>(installation, Method::GET, &path, None).await {
            Ok(r) => Ok(Some(r.object.sha)),
            Err(e) if not_found(&e) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Every entry under `commit`, recursively. `repo` is `owner/name`.
    pub async fn tree(
        &self,
        installation: u64,
        repo: &str,
        commit: &str,
    ) -> Result<GhTree, GitHubError> {
        let path = format!("repos/{repo}/git/trees/{commit}?recursive=1");
        self.rest(installation, Method::GET, &path, None).await
    }

    /// The file at `path` as of `reference` (a branch or commit), or `None` if there is none.
    pub async fn read_file(
        &self,
        installation: u64,
        repo: &str,
        reference: &str,
        path: &str,
    ) -> Result<Option<GhFile>, GitHubError> {
        let url = format!(
            "repos/{repo}/contents/{}?ref={}",
            encode_path(path),
            encode_path(reference)
        );
        let raw = match self.rest::<serde_json::Value>(installation, Method::GET, &url, None).await {
            Ok(v) => v,
            Err(e) if not_found(&e) => return Ok(None),
            Err(e) => return Err(e),
        };
        // A folder answers with a list.
        let Ok(raw) = serde_json::from_value::<RawFile>(raw) else {
            return Ok(None);
        };
        let bytes = match raw.encoding.as_str() {
            "base64" => {
                let clean: String = raw.content.split_whitespace().collect();
                Some(
                    base64::engine::general_purpose::STANDARD
                        .decode(clean)
                        .map_err(|e| GitHubError::Unexpected {
                            what: url.clone(),
                            message: e.to_string(),
                        })?,
                )
            }
            _ => None,
        };
        Ok(Some(GhFile {
            sha: raw.sha,
            size: raw.size,
            bytes,
        }))
    }

    /// The entries of the folder at `path` (empty for the root) as of `reference`. A path that
    /// is no folder lists nothing.
    pub async fn list_folder(
        &self,
        installation: u64,
        repo: &str,
        reference: &str,
        path: &str,
    ) -> Result<Vec<GhDirEntry>, GitHubError> {
        let url = format!(
            "repos/{repo}/contents/{}?ref={}",
            encode_path(path.trim_matches('/')),
            encode_path(reference)
        );
        match self.rest::<serde_json::Value>(installation, Method::GET, &url, None).await {
            Ok(v) => Ok(serde_json::from_value(v).unwrap_or_default()),
            Err(e) if not_found(&e) => Ok(Vec::new()),
            Err(e) => Err(e),
        }
    }

    /// Whether `token`'s user may push to the repo `id` (D131 for files): their permission
    /// is `WRITE`, `MAINTAIN` or `ADMIN`.
    pub async fn can_push(&self, token: &Secret, id: &str) -> Result<bool, GitHubError> {
        let vars = ById {
            id: id.to_owned(),
            after: None,
        };
        let data = self.graphql_as_user::<ViewerPermissionQuery>(token, &vars).await?;
        Ok(data.into_node("Repository")?.is_some_and(|r| {
            matches!(
                r.viewer_permission.as_deref(),
                Some("WRITE" | "MAINTAIN" | "ADMIN")
            )
        }))
    }
}

/// A repository's name and default branch.
pub struct RepoDefaultQuery;
impl Query for RepoDefaultQuery {
    const NAME: &'static str = "RepoDefault";
    const TEXT: &'static str = "query RepoDefault($id: ID!) { node(id: $id) { __typename ... on Repository { nameWithOwner defaultBranchRef { name target { oid } } } } }";
    type Vars = ById;
    type Data = NodeData<GhRepoDefault>;
}

/// [`RepoDefaultQuery`]'s repository.
#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GhRepoDefault {
    pub name_with_owner: String,
    pub default_branch_ref: Option<GhBranchRef>,
}

/// A branch and the commit it points at.
#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct GhBranchRef {
    pub name: String,
    pub target: GhOid,
}

/// A git object's id.
#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct GhOid {
    pub oid: String,
}

/// The token's user's permission on a repository.
pub struct ViewerPermissionQuery;
impl Query for ViewerPermissionQuery {
    const NAME: &'static str = "ViewerPermission";
    const TEXT: &'static str = "query ViewerPermission($id: ID!) { node(id: $id) { __typename ... on Repository { viewerPermission } } }";
    type Vars = ById;
    type Data = NodeData<GhViewerPermission>;
}

/// [`ViewerPermissionQuery`]'s repository.
#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GhViewerPermission {
    pub viewer_permission: Option<String>,
}

/// A pull request's state, for a document's review.
pub struct PullRequestQuery;
impl Query for PullRequestQuery {
    const NAME: &'static str = "PullRequest";
    const TEXT: &'static str = "query PullRequest($id: ID!) { node(id: $id) { __typename ... on PullRequest { id number url state isDraft mergeable reviewDecision headRefName commits(last: 1) { nodes { commit { statusCheckRollup { state } } } } } } }";
    type Vars = ById;
    type Data = NodeData<GhPullRequest>;
}

/// [`PullRequestQuery`]'s pull request.
#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GhPullRequest {
    pub id: String,
    pub number: u64,
    pub url: String,
    /// `OPEN`, `CLOSED` or `MERGED`.
    pub state: String,
    pub is_draft: bool,
    /// `MERGEABLE`, `CONFLICTING` or `UNKNOWN`.
    pub mergeable: String,
    /// `APPROVED`, `CHANGES_REQUESTED`, `REVIEW_REQUIRED`, or none.
    #[serde(default)]
    pub review_decision: Option<String>,
    pub head_ref_name: String,
    #[serde(default)]
    pub commits: Option<GhLastCommits>,
}

/// The head commit of a pull request.
#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Eq)]
pub struct GhLastCommits {
    pub nodes: Vec<GhCommitNode>,
}

/// A commit node.
#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Eq)]
pub struct GhCommitNode {
    pub commit: GhCommitChecks,
}

/// A commit's checks.
#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GhCommitChecks {
    #[serde(default)]
    pub status_check_rollup: Option<GhRollup>,
}

/// A commit's checks rolled up: `SUCCESS`, `FAILURE`, `ERROR`, `PENDING` or `EXPECTED`.
#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Eq)]
pub struct GhRollup {
    pub state: String,
}

impl GhPullRequest {
    /// The head's checks, rolled up.
    pub fn checks(&self) -> Option<&str> {
        self.commits
            .as_ref()?
            .nodes
            .first()?
            .commit
            .status_check_rollup
            .as_ref()
            .map(|r| r.state.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_encode() {
        assert_eq!(encode_path("docs/My Plan.md"), "docs/My%20Plan.md");
        assert_eq!(encode_path("circular/docs/a"), "circular/docs/a");
        assert_eq!(encode_path("é"), "%C3%A9");
    }
}
