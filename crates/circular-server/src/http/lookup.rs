//! Picker lookups (plan 07 §3.1, D71): what GitHub has that the store doesn't mirror yet.
//!
//! Nothing here is stored. Choosing an item writes it, and the write's refetch mirrors it
//! (plan 05 §1). Labels, milestones, assignees and issues are read with the caller's own token,
//! so a picker offers what they can see and set; repos come from the installation, since only
//! those can hold Circular's issues.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::State;
use circular_auth::Operation;
use circular_github::queries::{
    InstallationRepos, LookupAssignees, LookupIssues, LookupLabels, LookupMilestones, RepoLookup,
    SearchVars,
};
use circular_github::queries::GhIssueState;
use http::Method;
use circular_types::api::{FoundIssue, FoundLabel, FoundMilestone, FoundRepo, FoundUser};
use circular_types::{RepoId, UserId, Workspace, WorkspaceId};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::AppState;
use super::extract::{Caller, Path, Query};
use crate::error::{Result, ServerError};
use crate::sync::store;

/// How long a lookup's answer is reused, so typing in a picker doesn't spend rate limit on
/// every keystroke.
const TTL: Duration = Duration::from_secs(60);
/// The most items one lookup returns.
const LIMIT: usize = 50;
/// The most installation repos read, in pages of 100.
const REPO_PAGES: u32 = 10;

type Answers = HashMap<(UserId, String), (Instant, Value)>;

/// Recent lookup answers, keyed by caller and lookup.
#[derive(Clone, Debug, Default)]
pub struct LookupCache(Arc<Mutex<Answers>>);

impl LookupCache {
    /// The cached answer for `key`, or `fetch`'s, cached.
    async fn get_or<T, F>(&self, user: &UserId, key: String, fetch: F) -> Result<Json<Value>>
    where
        T: serde::Serialize,
        F: Future<Output = Result<T>>,
    {
        let slot = (user.clone(), key);
        {
            let mut map = self.0.lock().expect("lookup cache lock");
            map.retain(|_, (at, _)| at.elapsed() < TTL);
            if let Some((_, v)) = map.get(&slot) {
                return Ok(Json(v.clone()));
            }
        }
        // Plain structs with string keys always serialize.
        let value = serde_json::to_value(fetch.await?).expect("lookup results serialize");
        self.0
            .lock()
            .expect("lookup cache lock")
            .insert(slot, (Instant::now(), value.clone()));
        Ok(Json(value))
    }
}

/// `?q=`: the text typed so far.
#[derive(Deserialize, Debug, Default)]
pub(super) struct LookupParams {
    #[serde(default)]
    q: String,
}

impl LookupParams {
    fn text(&self) -> Option<String> {
        let q = self.q.trim();
        (!q.is_empty()).then(|| q.to_owned())
    }
}

async fn workspace(s: &AppState, ws: &WorkspaceId) -> Result<Workspace> {
    let mut conn = s.pool.acquire().await?;
    let w = store::find::<Workspace>(&mut conn, ws).await?;
    w.map(|w| w.spec).ok_or_else(|| ServerError::NotFound {
        what: format!("workspace {ws}"),
    })
}

/// Runs a per-repo lookup with the caller's token and returns the repository node.
async fn repo_node<Q, T>(s: &AppState, user: &UserId, repo: &RepoId, q: Option<String>) -> Result<T>
where
    Q: circular_github::Query<Vars = RepoLookup, Data = circular_github::queries::NodeData<T>>,
    T: DeserializeOwned,
{
    let token = s.auth.user_token(user).await?;
    let vars = RepoLookup {
        id: repo.as_str().to_owned(),
        q,
    };
    let data = s.sync.github().graphql_as_user::<Q>(&token, &vars).await?;
    data.into_node("Repository")?.ok_or_else(|| ServerError::NotFound {
        what: format!("repo {repo}"),
    })
}

/// `GET …/lookup/repos?q=`.
pub(super) async fn repos(
    State(s): State<AppState>,
    caller: Caller,
    Path(ws): Path<WorkspaceId>,
    Query(p): Query<LookupParams>,
) -> Result<Json<Value>> {
    caller.check(&s, Operation::Read, &ws)?;
    let q = p.q.trim().to_lowercase();
    let key = format!("repos:{ws}:{q}");
    s.lookups
        .clone()
        .get_or(&caller.0.user, key, async {
            let installation = workspace(&s, &ws).await?.installation_id;
            let mut found = Vec::new();
            for page in 1..=REPO_PAGES {
                let path = format!("installation/repositories?per_page=100&page={page}");
                let r: InstallationRepos = s
                    .sync
                    .github()
                    .rest(installation, Method::GET, &path, None)
                    .await?;
                let done = r.repositories.len() < 100;
                found.extend(r.repositories.into_iter().filter(|r| {
                    !r.archived && format!("{}/{}", r.owner.login, r.name).to_lowercase().contains(&q)
                }));
                if done {
                    break;
                }
            }
            found.sort_by(|a, b| a.name.cmp(&b.name));
            found.truncate(LIMIT);
            Ok(found
                .into_iter()
                .map(|r| FoundRepo {
                    id: RepoId::from(r.node_id),
                    owner: r.owner.login,
                    name: r.name,
                    private: r.private,
                })
                .collect::<Vec<_>>())
        })
        .await
}

/// `GET …/lookup/repos/{repo}/labels?q=`.
pub(super) async fn labels(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, repo)): Path<(WorkspaceId, RepoId)>,
    Query(p): Query<LookupParams>,
) -> Result<Json<Value>> {
    caller.check(&s, Operation::Read, &ws)?;
    let user = caller.0.user.clone();
    let key = format!("labels:{repo}:{}", p.q);
    s.lookups
        .clone()
        .get_or(&user, key, async {
            let node: circular_github::queries::RepoLabels =
                repo_node::<LookupLabels, _>(&s, &user, &repo, p.text()).await?;
            Ok(node
                .labels
                .items()
                .map(|l| FoundLabel {
                    id: l.id.clone().into(),
                    name: l.name.clone(),
                    color: l.color.clone(),
                    description: l.description.clone(),
                })
                .collect::<Vec<_>>())
        })
        .await
}

/// `GET …/lookup/repos/{repo}/milestones?q=`.
pub(super) async fn milestones(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, repo)): Path<(WorkspaceId, RepoId)>,
    Query(p): Query<LookupParams>,
) -> Result<Json<Value>> {
    caller.check(&s, Operation::Read, &ws)?;
    let user = caller.0.user.clone();
    let key = format!("milestones:{repo}:{}", p.q);
    s.lookups
        .clone()
        .get_or(&user, key, async {
            let node: circular_github::queries::RepoMilestones =
                repo_node::<LookupMilestones, _>(&s, &user, &repo, p.text()).await?;
            Ok(node
                .milestones
                .items()
                .map(|m| FoundMilestone {
                    id: m.id.clone().into(),
                    number: m.number,
                    title: m.title.clone(),
                    due_on: m.due_on,
                })
                .collect::<Vec<_>>())
        })
        .await
}

/// `GET …/lookup/repos/{repo}/assignees?q=`.
pub(super) async fn assignees(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, repo)): Path<(WorkspaceId, RepoId)>,
    Query(p): Query<LookupParams>,
) -> Result<Json<Value>> {
    caller.check(&s, Operation::Read, &ws)?;
    let user = caller.0.user.clone();
    let key = format!("assignees:{repo}:{}", p.q);
    s.lookups
        .clone()
        .get_or(&user, key, async {
            let node: circular_github::queries::RepoAssignees =
                repo_node::<LookupAssignees, _>(&s, &user, &repo, p.text()).await?;
            Ok(node
                .assignable_users
                .items()
                .map(|u| FoundUser {
                    id: u.id.clone().into(),
                    login: u.login.clone(),
                    name: u.name.clone(),
                    avatar_url: u.avatar_url.clone(),
                })
                .collect::<Vec<_>>())
        })
        .await
}

/// `GET …/lookup/issues?q=`: open and closed issues in the Project's organization.
pub(super) async fn issues(
    State(s): State<AppState>,
    caller: Caller,
    Path(ws): Path<WorkspaceId>,
    Query(p): Query<LookupParams>,
) -> Result<Json<Value>> {
    caller.check(&s, Operation::Read, &ws)?;
    let user = caller.0.user.clone();
    let key = format!("issues:{ws}:{}", p.q);
    s.lookups
        .clone()
        .get_or(&user, key, async {
            let org = workspace(&s, &ws).await?.project.owner;
            let token = s.auth.user_token(&user).await?;
            let vars = SearchVars {
                q: format!("{} org:{org} is:issue", p.q.trim()),
            };
            let data = s
                .sync
                .github()
                .graphql_as_user::<LookupIssues>(&token, &vars)
                .await?;
            Ok(data
                .search
                .items()
                .map(|i| FoundIssue {
                    id: i.id.clone().into(),
                    owner: i.repository.owner.login.clone(),
                    repo: i.repository.name.clone(),
                    number: i.number,
                    title: i.title.clone(),
                    open: i.state == GhIssueState::Open,
                })
                .collect::<Vec<_>>())
        })
        .await
}
