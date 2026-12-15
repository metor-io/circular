//! The GitHub client: installation tokens or the server token (D112), GraphQL and REST, and
//! rate limits (D66).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use reqwest::header::{ACCEPT, HeaderMap, RETRY_AFTER, USER_AGENT};
use reqwest::{Method, RequestBuilder, Response, StatusCode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;

use crate::auth::{Credentials, InstallationToken, TokenCache};
use crate::error::GitHubError;
use crate::features::Features;
use crate::secret::Secret;

/// Retries after the first attempt, for rate limits and server errors.
const MAX_RETRIES: u32 = 3;
/// Calls wait for the reset once fewer than this many remain.
const RATE_FLOOR: u32 = 100;
/// The longest any single wait lasts, unless [`GitHub::with_max_wait`] lowers it.
const MAX_WAIT: Duration = Duration::from_secs(3600);
const API_VERSION: &str = "2022-11-28";
/// The first pause after GitHub rejects the server token; each rejection in a row doubles it,
/// up to [`MAX_WAIT`].
const REJECTED_PAUSE: Duration = Duration::from_secs(30);

/// The installation id token mode stands every org in for (D112). Workspaces and sync targets
/// still carry an installation id; in token mode it is this one, and the client ignores it.
pub const TOKEN_INSTALLATION: u64 = 0;

/// A hand-written GraphQL operation: its name, text, variables and response shape.
///
/// Each operation is a unit struct implementing this; the client sends `NAME` as
/// `operationName`, which the fake GitHub matches on.
pub trait Query {
    const NAME: &'static str;
    const TEXT: &'static str;
    type Vars: Serialize + Sync;
    type Data: DeserializeOwned;
}

/// A client for the REST and GraphQL APIs, as a GitHub App or with a server token. Clones share
/// the token cache, the rate budget and the server token's rejections, so every part of the
/// server draws on one view of the limits.
#[derive(Clone, Debug)]
pub struct GitHub {
    http: reqwest::Client,
    api: Url,
    /// `{api}graphql` on github.com; GHES serves REST at `/api/v3/` and GraphQL at `/api/graphql`.
    graphql: Url,
    features: Features,
    creds: Credentials,
    tokens: Arc<TokenCache>,
    budget: Arc<RateBudget>,
    rejections: Arc<Rejections>,
    max_wait: Duration,
}

#[derive(Deserialize)]
struct GraphQlResponse<D> {
    data: Option<D>,
    #[serde(default)]
    errors: Vec<GraphQlError>,
}

#[derive(Deserialize)]
struct GraphQlError {
    #[serde(rename = "type")]
    kind: Option<String>,
    message: String,
    /// Where in the response it applies: field names and list indexes.
    #[serde(default)]
    path: Vec<serde_json::Value>,
}

impl GraphQlError {
    /// A refusal to read an issue field, which an App without the organization's issue fields
    /// permission gets for each one. GitHub nulls the field and returns the rest, so the
    /// response reads as if no issue field backed it.
    fn issue_field_refused(&self) -> bool {
        (self.kind.as_deref() == Some("FORBIDDEN") || self.message.contains("Resource not accessible"))
            && self
                .path
                .last()
                .and_then(|p| p.as_str())
                .is_some_and(|p| p == "issueField" || p == "issueFieldValue")
    }

    /// A refusal to read a pull request's checks or merge queue entry, which an App without
    /// the Checks, Commit statuses or Merge queues permission gets (D161). GitHub nulls the field;
    /// the pull request reads as having none, and review settings say why.
    fn review_field_refused(&self) -> bool {
        (self.kind.as_deref() == Some("FORBIDDEN") || self.message.contains("Resource not accessible"))
            && self.path.iter().any(|p| {
                p.as_str()
                    .is_some_and(|p| p == "statusCheckRollup" || p == "mergeQueueEntry")
            })
    }
}

#[derive(Deserialize)]
struct TokenResponse {
    token: String,
    expires_at: DateTime<Utc>,
}

impl GitHub {
    /// A client for the API at `api_url` (`https://api.github.com` for github.com), acting as
    /// `creds` names: a GitHub App, or a server token.
    pub fn new(api_url: Url, creds: impl Into<Credentials>) -> Result<Self, GitHubError> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|source| GitHubError::Transport {
                what: "client setup".into(),
                source,
            })?;
        let mut api = api_url;
        if !api.path().ends_with('/') {
            api.set_path(&format!("{}/", api.path()));
        }
        let graphql = match api.path().strip_suffix("/api/v3/") {
            Some(base) => {
                let mut u = api.clone();
                u.set_path(&format!("{base}/api/graphql"));
                u
            }
            None => api.join("graphql").expect("a relative URL"),
        };
        Ok(Self {
            http,
            api,
            graphql,
            features: Features::default(),
            creds: creds.into(),
            tokens: Arc::default(),
            budget: Arc::default(),
            rejections: Arc::default(),
            max_wait: MAX_WAIT,
        })
    }

    /// Caps every wait (rate limits, backoff) at `max`. Tests use this to keep retries fast;
    /// a wait that is cut short simply retries sooner.
    #[must_use]
    pub fn with_max_wait(mut self, max: Duration) -> Self {
        self.max_wait = max;
        self
    }

    /// Sends only the selections `features` allows.
    #[must_use]
    pub fn with_features(mut self, features: Features) -> Self {
        self.features = features;
        self
    }

    /// The schema features the client's queries select.
    pub fn features(&self) -> Features {
        self.features
    }

    /// The domain of GitHub's noreply commit addresses: `users.noreply.github.com` for
    /// `api.github.com`, else `users.noreply.{host}` as GHES uses.
    pub fn noreply_domain(&self) -> String {
        match self.api.host_str() {
            None | Some("api.github.com") => "users.noreply.github.com".to_owned(),
            Some(host) => format!("users.noreply.{host}"),
        }
    }

    /// The App's id, or `None` in token mode.
    pub fn app_id(&self) -> Option<u64> {
        match &self.creds {
            Credentials::App(app) => Some(app.app_id),
            Credentials::Token(_) => None,
        }
    }

    /// Whether the client runs in token mode (D112), with no App behind it.
    pub fn is_token_mode(&self) -> bool {
        matches!(self.creds, Credentials::Token(_))
    }

    /// Runs `Q` as `installation`.
    ///
    /// Errors of type NOT_FOUND are dropped, so a `node(id:)` lookup of something deleted
    /// returns its data with the node null. Any other GraphQL error fails the call.
    pub async fn graphql<Q: Query>(
        &self,
        installation: u64,
        vars: &Q::Vars,
    ) -> Result<Q::Data, GitHubError> {
        let url = self.graphql.clone();
        let body = json!({ "query": self.features.strip(Q::TEXT), "variables": vars, "operationName": Q::NAME });
        let resp = self
            .authed(installation, Q::NAME, Resource::GraphQl, |token| {
                self.http.post(url.clone()).bearer_auth(token).json(&body)
            })
            .await?;
        graphql_data::<Q::Data>(Q::NAME, resp).await
    }

    /// Runs a document built at run time, such as an aliased batch, as `installation`, with
    /// [`Self::graphql`]'s error handling. `name` is its `operationName`.
    pub async fn graphql_text<T: DeserializeOwned>(
        &self,
        installation: u64,
        name: &'static str,
        text: &str,
        vars: &Value,
    ) -> Result<T, GitHubError> {
        let url = self.graphql.clone();
        let body = json!({ "query": self.features.strip(text), "variables": vars, "operationName": name });
        let resp = self
            .authed(installation, name, Resource::GraphQl, |token| {
                self.http.post(url.clone()).bearer_auth(token).json(&body)
            })
            .await?;
        graphql_data::<T>(name, resp).await
    }

    /// Calls a REST endpoint as `installation`. `path` is relative to the API root, such as
    /// `repos/o/r/issues/1/dependencies/blocked_by`.
    pub async fn rest<T: DeserializeOwned>(
        &self,
        installation: u64,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<T, GitHubError> {
        let url = self.url(path);
        let resp = self
            .authed(installation, path, Resource::Core, |token| {
                let req = self
                    .http
                    .request(method.clone(), url.clone())
                    .bearer_auth(token);
                match body {
                    Some(b) => req.json(b),
                    None => req,
                }
            })
            .await?;
        decode(path, resp).await
    }

    /// Runs `Q` with a user's token (D41). User-authored writes use this, so GitHub records the
    /// user and enforces their permissions. A rejected token is `Http { status: 401 }`.
    pub async fn graphql_as_user<Q: Query>(
        &self,
        token: &Secret,
        vars: &Q::Vars,
    ) -> Result<Q::Data, GitHubError> {
        let url = self.graphql.clone();
        let body = json!({ "query": self.features.strip(Q::TEXT), "variables": vars, "operationName": Q::NAME });
        let key = (Actor::user(token), Resource::GraphQl);
        let resp = self
            .send(Q::NAME, key, || {
                self.http
                    .post(url.clone())
                    .bearer_auth(token.expose())
                    .json(&body)
            })
            .await?;
        graphql_data::<Q::Data>(Q::NAME, check(Q::NAME, resp).await?).await
    }

    /// Posts a GraphQL body as `writer` and returns the raw response, `data` and `errors` both.
    pub(crate) async fn post_graphql(
        &self,
        writer: crate::mutation::Writer<'_>,
        what: &str,
        body: &Value,
    ) -> Result<Value, GitHubError> {
        let url = self.graphql.clone();
        let resp = match writer {
            crate::mutation::Writer::Installation(installation) => {
                self.authed(installation, what, Resource::GraphQl, |token| {
                    self.http.post(url.clone()).bearer_auth(token).json(body)
                })
                .await?
            }
            crate::mutation::Writer::User(token) => {
                let key = (Actor::user(token), Resource::GraphQl);
                let resp = self
                    .send(what, key, || {
                        self.http
                            .post(url.clone())
                            .bearer_auth(token.expose())
                            .json(body)
                    })
                    .await?;
                check(what, resp).await?
            }
        };
        decode(what, resp).await
    }

    /// Calls a REST endpoint with a user's token.
    pub async fn rest_as_user<T: DeserializeOwned>(
        &self,
        token: &Secret,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<T, GitHubError> {
        let url = self.url(path);
        let key = (Actor::user(token), Resource::Core);
        let resp = self
            .send(path, key, || {
                let req = self
                    .http
                    .request(method.clone(), url.clone())
                    .bearer_auth(token.expose());
                match body {
                    Some(b) => req.json(b),
                    None => req,
                }
            })
            .await?;
        decode(path, check(path, resp).await?).await
    }

    /// The user a token belongs to: `GET /user`.
    pub async fn viewer(&self, token: &Secret) -> Result<crate::queries::GhViewer, GitHubError> {
        self.rest_as_user(token, Method::GET, "user", None).await
    }

    /// Whether `login` is an active member of the team `org/slug`, checked as `installation`.
    /// A pending invitation isn't membership.
    pub async fn team_member(
        &self,
        installation: u64,
        org: &str,
        slug: &str,
        login: &str,
    ) -> Result<bool, GitHubError> {
        let path = format!("orgs/{org}/teams/{slug}/memberships/{login}");
        match self
            .rest::<crate::queries::GhTeamMembership>(installation, Method::GET, &path, None)
            .await
        {
            Ok(m) => Ok(m.state == "active"),
            Err(e) if e.is_not_found() => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// A user by login, as `installation`; `None` if there is no such user.
    pub async fn user(
        &self,
        installation: u64,
        login: &str,
    ) -> Result<Option<crate::queries::GhViewer>, GitHubError> {
        match self
            .rest(installation, Method::GET, &format!("users/{login}"), None)
            .await
        {
            Ok(u) => Ok(Some(u)),
            Err(e) if e.is_not_found() => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// The App's installation on the organization `org`, or `None` if it isn't installed there.
    /// Uses the App JWT: `GET /orgs/{org}/installation`.
    ///
    /// In token mode every org is [`TOKEN_INSTALLATION`], with no call to GitHub: whether the
    /// token reaches the org shows in the first read, as a Project that isn't found.
    pub async fn installation_for_org(&self, org: &str) -> Result<Option<u64>, GitHubError> {
        #[derive(Deserialize)]
        struct Installation {
            id: u64,
        }
        let app = match &self.creds {
            Credentials::App(app) => app,
            Credentials::Token(_) => return Ok(Some(TOKEN_INSTALLATION)),
        };
        let jwt = app.jwt(Utc::now())?;
        let url = self.url(&format!("orgs/{org}/installation"));
        let what = format!("installation for {org}");
        let resp = self
            .send(&what, (Actor::App, Resource::Core), || {
                self.http.get(url.clone()).bearer_auth(&jwt)
            })
            .await?;
        if resp.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let i: Installation = decode(&what, check(&what, resp).await?).await?;
        Ok(Some(i.id))
    }

    /// One page (from 1) of up to 100 repositories the server can reach in `org`: the
    /// installation's repositories, or in token mode the org's repositories the token sees.
    pub async fn repositories(
        &self,
        installation: u64,
        org: &str,
        page: u32,
    ) -> Result<Vec<crate::queries::RestRepo>, GitHubError> {
        if self.is_token_mode() {
            let path = format!("orgs/{org}/repos?per_page=100&page={page}");
            return self.rest(installation, Method::GET, &path, None).await;
        }
        let path = format!("installation/repositories?per_page=100&page={page}");
        let r: crate::queries::InstallationRepos =
            self.rest(installation, Method::GET, &path, None).await?;
        Ok(r.repositories)
    }

    fn url(&self, path: &str) -> Url {
        self.api.join(path).expect("API paths are relative URLs")
    }

    /// Sends a request with the server's credentials. As an App, that is `installation`'s
    /// token, minted again once if GitHub rejects the cached one. In token mode it is the
    /// server token, unless GitHub rejected it lately (see [`Rejections`]).
    async fn authed(
        &self,
        installation: u64,
        what: &str,
        resource: Resource,
        build: impl Fn(&str) -> RequestBuilder,
    ) -> Result<Response, GitHubError> {
        let app = match &self.creds {
            Credentials::App(app) => app,
            Credentials::Token(token) => {
                return self.token_authed(token, what, resource, build).await;
            }
        };
        for fresh in [false, true] {
            let token = self.installation_token(app, installation).await?;
            let key = (Actor::Installation(installation), resource);
            let resp = self.send(what, key, || build(token.expose())).await?;
            if resp.status() == StatusCode::UNAUTHORIZED && !fresh {
                self.tokens.forget(installation).await;
                continue;
            }
            return check(what, resp).await;
        }
        unreachable!("the second attempt always returns")
    }

    /// Sends a request with the server token. Its budget is keyed by the token, as a user
    /// token's is.
    async fn token_authed(
        &self,
        token: &Secret,
        what: &str,
        resource: Resource,
        build: impl Fn(&str) -> RequestBuilder,
    ) -> Result<Response, GitHubError> {
        let rejected = || GitHubError::TokenRejected { what: what.into() };
        if self.rejections.pausing(Instant::now()) {
            return Err(rejected());
        }
        let key = (Actor::user(token), resource);
        let resp = self.send(what, key, || build(token.expose())).await?;
        if resp.status() == StatusCode::UNAUTHORIZED {
            self.rejections.reject(what, Instant::now());
            return Err(rejected());
        }
        self.rejections.accept();
        check(what, resp).await
    }

    async fn installation_token(
        &self,
        app: &crate::auth::AppCredentials,
        installation: u64,
    ) -> Result<Secret, GitHubError> {
        let now = Utc::now();
        self.tokens
            .get(installation, now, || async move {
                let jwt = app.jwt(now)?;
                let url = self.url(&format!("app/installations/{installation}/access_tokens"));
                let what = format!("installation {installation} token");
                let resp = self
                    .send(&what, (Actor::App, Resource::Core), || {
                        self.http.post(url.clone()).bearer_auth(&jwt)
                    })
                    .await?;
                if matches!(resp.status().as_u16(), 401 | 403 | 404) {
                    let body = resp.text().await.unwrap_or_default();
                    return Err(GitHubError::Auth(format!("{what}: {body}")));
                }
                let t: TokenResponse = decode(&what, check(&what, resp).await?).await?;
                Ok(InstallationToken {
                    token: Secret::new(t.token),
                    expires_at: t.expires_at,
                })
            })
            .await
    }

    /// Sends a request, waiting out rate limits and retrying server errors.
    async fn send(
        &self,
        what: &str,
        key: BudgetKey,
        build: impl Fn() -> RequestBuilder,
    ) -> Result<Response, GitHubError> {
        for attempt in 0..=MAX_RETRIES {
            self.budget.wait(key, self.max_wait).await;
            let last = attempt == MAX_RETRIES;
            let req = build()
                .header(USER_AGENT, "circular")
                .header(ACCEPT, "application/vnd.github+json")
                .header("x-github-api-version", API_VERSION);
            let resp = match req.send().await {
                Ok(r) => r,
                Err(source) if last => {
                    return Err(GitHubError::Transport {
                        what: what.into(),
                        source,
                    });
                }
                Err(_) => {
                    tokio::time::sleep(backoff(attempt).min(self.max_wait)).await;
                    continue;
                }
            };
            self.budget.observe(key.0, resp.headers());
            let status = resp.status();
            if matches!(status.as_u16(), 403 | 429)
                && let Some(wait) = limit_wait(resp.headers())
            {
                if last {
                    return Err(GitHubError::RateLimited { what: what.into() });
                }
                tracing::warn!(what, ?wait, "GitHub rate limit; waiting");
                tokio::time::sleep(wait.min(self.max_wait)).await;
                continue;
            }
            if status.is_server_error() && !last {
                tokio::time::sleep(backoff(attempt).min(self.max_wait)).await;
                continue;
            }
            return Ok(resp);
        }
        unreachable!("the last attempt always returns")
    }
}

/// Reads a GraphQL response. Errors of type NOT_FOUND are dropped, so a `node(id:)` lookup of
/// something deleted returns its data with the node null; any other error fails the call.
async fn graphql_data<T: DeserializeOwned>(name: &'static str, resp: Response) -> Result<T, GitHubError> {
    let parsed: GraphQlResponse<T> = decode(name, resp).await?;
    if let Some(e) = parsed.errors.iter().find(|e| e.issue_field_refused()) {
        tracing::warn!(
            operation = name,
            message = %e.message,
            "GitHub refused to read issue fields; the App needs the organization's issue fields permission"
        );
    }
    if let Some(e) = parsed.errors.iter().find(|e| e.review_field_refused()) {
        tracing::warn!(
            operation = name,
            message = %e.message,
            "GitHub refused to read checks or the merge queue; the App needs the Checks, Commit statuses and Merge queues permissions (D161)"
        );
    }
    let errors: Vec<_> = parsed
        .errors
        .into_iter()
        .filter(|e| {
            e.kind.as_deref() != Some("NOT_FOUND") && !e.issue_field_refused() && !e.review_field_refused()
        })
        .collect();
    if errors
        .iter()
        .any(|e| e.kind.as_deref() == Some("RATE_LIMITED"))
    {
        return Err(GitHubError::RateLimited {
            what: name.into(),
        });
    }
    if !errors.is_empty() {
        return Err(GitHubError::GraphQl {
            operation: name,
            messages: errors.into_iter().map(|e| e.message).collect(),
        });
    }
    parsed.data.ok_or_else(|| GitHubError::Unexpected {
        what: name.into(),
        message: "no data".into(),
    })
}

/// Fails non-success responses with their body as the message.
async fn check(what: &str, resp: Response) -> Result<Response, GitHubError> {
    if resp.status().is_success() {
        return Ok(resp);
    }
    let status = resp.status().as_u16();
    let body = resp.text().await.unwrap_or_default();
    let message = serde_json::from_str::<Value>(&body)
        .ok()
        .and_then(|v| v.get("message")?.as_str().map(str::to_owned))
        .unwrap_or(body);
    Err(GitHubError::Http {
        status,
        what: what.into(),
        message,
    })
}

async fn decode<T: DeserializeOwned>(what: &str, resp: Response) -> Result<T, GitHubError> {
    let bytes = resp
        .bytes()
        .await
        .map_err(|source| GitHubError::Transport {
            what: what.into(),
            source,
        })?;
    serde_json::from_slice(&bytes).map_err(|e| GitHubError::Unexpected {
        what: what.into(),
        message: e.to_string(),
    })
}

/// Exponential backoff with jitter: about 1, 2, 4 seconds.
fn backoff(attempt: u32) -> Duration {
    let base = 1000u64 << attempt.min(5);
    Duration::from_millis(base + rand::random_range(0..base / 2))
}

/// How long a 403 or 429 asks to wait, if it is a rate limit at all: `retry-after` for
/// secondary limits, the reset time when the primary limit is spent.
fn limit_wait(headers: &HeaderMap) -> Option<Duration> {
    if let Some(secs) = header_num::<u64>(headers, RETRY_AFTER.as_str()) {
        return Some(Duration::from_secs(secs));
    }
    if header_num::<u32>(headers, "x-ratelimit-remaining") == Some(0) {
        let reset = header_num::<i64>(headers, "x-ratelimit-reset")?;
        return Some(until(reset, Utc::now()));
    }
    None
}

fn until(reset_epoch: i64, now: DateTime<Utc>) -> Duration {
    let secs = (reset_epoch - now.timestamp()).max(1) as u64;
    Duration::from_secs(secs)
}

fn header_num<T: std::str::FromStr>(headers: &HeaderMap, name: &str) -> Option<T> {
    headers.get(name)?.to_str().ok()?.parse().ok()
}

/// Which rate limit a call draws on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Resource {
    Core,
    GraphQl,
}

impl Resource {
    fn from_header(s: &str) -> Option<Self> {
        match s {
            "core" => Some(Self::Core),
            "graphql" => Some(Self::GraphQl),
            _ => None,
        }
    }
}

/// Whose rate limit a call draws on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Actor {
    /// The App itself, with its JWT.
    App,
    Installation(u64),
    /// A user token, by a hash of the token: GitHub budgets per user.
    User(u64),
}

impl Actor {
    fn user(token: &Secret) -> Self {
        use std::hash::{Hash, Hasher};
        let mut h = std::hash::DefaultHasher::new();
        token.expose().hash(&mut h);
        Self::User(h.finish())
    }
}

/// The server token's current failure streak (D112). After GitHub rejects the token, calls fail
/// at once with [`GitHubError::TokenRejected`] for a pause that doubles with each rejection in
/// a row, then one call tries again. The streak is logged once, when it starts, and again when
/// it ends.
#[derive(Debug, Default)]
struct Rejections {
    streak: Mutex<Option<Streak>>,
}

#[derive(Clone, Copy, Debug)]
struct Streak {
    rejections: u32,
    until: Instant,
}

impl Rejections {
    /// Whether calls should fail without trying GitHub, because the pause after the last
    /// rejection hasn't passed.
    fn pausing(&self, now: Instant) -> bool {
        let streak = self.streak.lock().expect("rejections lock");
        streak.is_some_and(|s| now < s.until)
    }

    /// Records a rejection and starts or extends the pause.
    fn reject(&self, what: &str, now: Instant) {
        let mut streak = self.streak.lock().expect("rejections lock");
        let rejections = streak.map_or(0, |s| s.rejections) + 1;
        let pause = REJECTED_PAUSE
            .saturating_mul(1 << (rejections - 1).min(10))
            .min(MAX_WAIT);
        if streak.is_none() {
            let code = circular_types::codes::Code::GithubTokenRejected;
            tracing::error!(
                code = code.as_str(),
                what,
                "GitHub rejected the server token: it is invalid or revoked. Server calls to \
                 GitHub pause, then retry with backoff; replace the token at token_path"
            );
        }
        tracing::debug!(rejections, ?pause, "server token rejected; pausing");
        *streak = Some(Streak {
            rejections,
            until: now + pause,
        });
    }

    /// Ends a streak, after GitHub accepted the token.
    fn accept(&self) {
        if self.streak.lock().expect("rejections lock").take().is_some() {
            tracing::info!("GitHub accepts the server token again");
        }
    }
}

/// An actor and the limit a call draws on.
type BudgetKey = (Actor, Resource);

/// What GitHub last reported about each rate limit.
#[derive(Debug, Default)]
struct RateBudget {
    seen: Mutex<HashMap<BudgetKey, (u32, i64)>>,
}

impl RateBudget {
    /// Waits for the reset if the last response left fewer than [`RATE_FLOOR`] calls.
    async fn wait(&self, key: BudgetKey, max: Duration) {
        let wait = {
            let seen = self.seen.lock().expect("budget lock");
            seen.get(&key).and_then(|&(remaining, reset)| {
                let now = Utc::now();
                (remaining < RATE_FLOOR && reset > now.timestamp()).then(|| until(reset, now))
            })
        };
        if let Some(wait) = wait {
            tracing::warn!(?key, ?wait, "GitHub rate budget low; waiting for reset");
            tokio::time::sleep(wait.min(max)).await;
            self.seen.lock().expect("budget lock").remove(&key);
        }
    }

    fn observe(&self, actor: Actor, headers: &HeaderMap) {
        let resource = headers
            .get("x-ratelimit-resource")
            .and_then(|v| v.to_str().ok())
            .and_then(Resource::from_header);
        let remaining = header_num::<u32>(headers, "x-ratelimit-remaining");
        let reset = header_num::<i64>(headers, "x-ratelimit-reset");
        if let (Some(resource), Some(remaining), Some(reset)) = (resource, remaining, reset) {
            self.seen
                .lock()
                .expect("budget lock")
                .insert((actor, resource), (remaining, reset));
        }
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeDelta;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::auth::AppCredentials;

    #[test]
    fn graphql_url_follows_the_api_root() {
        let graphql = |api: &str| {
            let creds = Credentials::Token(Secret::new("t"));
            GitHub::new(api.parse().unwrap(), creds).unwrap().graphql.to_string()
        };
        assert_eq!(graphql("https://api.github.com"), "https://api.github.com/graphql");
        assert_eq!(graphql("https://ghe.example/api/v3"), "https://ghe.example/api/graphql");
        assert_eq!(graphql("https://ghe.example/api/v3/"), "https://ghe.example/api/graphql");
        assert_eq!(graphql("http://127.0.0.1:9/"), "http://127.0.0.1:9/graphql");
    }

    #[test]
    fn noreply_domain_follows_the_host() {
        let noreply = |api: &str| {
            let creds = Credentials::Token(Secret::new("t"));
            GitHub::new(api.parse().unwrap(), creds).unwrap().noreply_domain()
        };
        assert_eq!(noreply("https://api.github.com"), "users.noreply.github.com");
        assert_eq!(noreply("https://ghe.example/api/v3"), "users.noreply.ghe.example");
    }

    const KEY: &[u8] = include_bytes!("../tests/fixtures/test-app-key.pem");

    struct Viewer;
    impl Query for Viewer {
        const NAME: &'static str = "Viewer";
        const TEXT: &'static str = "query Viewer { viewer { login } }";
        type Vars = Value;
        type Data = Value;
    }

    async fn server() -> (MockServer, GitHub) {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/app/installations/7/access_tokens"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({
                "token": "ghs_test", "expires_at": (Utc::now() + TimeDelta::hours(1)).to_rfc3339()
            })))
            .mount(&server)
            .await;
        let gh = GitHub::new(
            server.uri().parse().unwrap(),
            AppCredentials::from_pem(1, KEY).unwrap(),
        )
        .unwrap()
        .with_max_wait(Duration::from_millis(5));
        (server, gh)
    }

    async fn graphql_calls(server: &MockServer) -> usize {
        let reqs = server.received_requests().await.unwrap();
        reqs.iter().filter(|r| r.url.path() == "/graphql").count()
    }

    fn ok(data: Value) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({ "data": data }))
    }

    #[tokio::test]
    async fn graphql_sends_token_and_operation_name() {
        let (server, gh) = server().await;
        Mock::given(method("POST"))
            .and(path("/graphql"))
            .and(wiremock::matchers::header(
                "authorization",
                "Bearer ghs_test",
            ))
            .and(wiremock::matchers::body_partial_json(
                json!({"operationName": "Viewer"}),
            ))
            .respond_with(ok(json!({"viewer": {"login": "x"}})))
            .mount(&server)
            .await;
        let data = gh.graphql::<Viewer>(7, &json!({})).await.unwrap();
        assert_eq!(data, json!({"viewer": {"login": "x"}}));
        // The token is minted once and reused.
        gh.graphql::<Viewer>(7, &json!({})).await.unwrap();
        let mints = server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.url.path().ends_with("access_tokens"))
            .count();
        assert_eq!(mints, 1);
    }

    #[tokio::test]
    async fn refused_issue_fields_read_as_absent() {
        let (server, gh) = server().await;
        Mock::given(method("POST"))
            .and(path("/graphql"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": {"node": {"fields": {"nodes": [{"id": "F", "issueField": null}]}}},
                "errors": [{"type": "FORBIDDEN", "message": "Resource not accessible by integration",
                            "path": ["node", "fields", "nodes", 0, "issueField"]}]
            })))
            .mount(&server)
            .await;
        let data = gh.graphql::<Viewer>(7, &json!({})).await.unwrap();
        assert_eq!(data["node"]["fields"]["nodes"][0]["issueField"], json!(null));
    }

    #[tokio::test]
    async fn not_found_errors_are_dropped_others_fail() {
        let (server, gh) = server().await;
        Mock::given(method("POST"))
            .and(path("/graphql"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": {"node": null},
                "errors": [{"type": "NOT_FOUND", "message": "gone"}]
            })))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        let data = gh.graphql::<Viewer>(7, &json!({})).await.unwrap();
        assert_eq!(data, json!({"node": null}));

        Mock::given(method("POST"))
            .and(path("/graphql"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": null, "errors": [{"type": "INTERNAL", "message": "boom"}]
            })))
            .mount(&server)
            .await;
        let err = gh.graphql::<Viewer>(7, &json!({})).await.unwrap_err();
        assert!(matches!(err, GitHubError::GraphQl { ref messages, .. } if messages == &["boom"]));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn secondary_limit_waits_and_retries() {
        let (server, gh) = server().await;
        Mock::given(method("POST"))
            .and(path("/graphql"))
            .respond_with(ResponseTemplate::new(403).insert_header("retry-after", "30"))
            .up_to_n_times(2)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/graphql"))
            .respond_with(ok(json!({"ok": true})))
            .mount(&server)
            .await;
        gh.graphql::<Viewer>(7, &json!({})).await.unwrap();
        assert_eq!(graphql_calls(&server).await, 3);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn persistent_rate_limit_gives_up() {
        let (server, gh) = server().await;
        Mock::given(method("POST"))
            .and(path("/graphql"))
            .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "5"))
            .mount(&server)
            .await;
        let err = gh.graphql::<Viewer>(7, &json!({})).await.unwrap_err();
        assert!(matches!(err, GitHubError::RateLimited { .. }));
        assert_eq!(graphql_calls(&server).await, 1 + MAX_RETRIES as usize);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn server_errors_retry_then_surface() {
        let (server, gh) = server().await;
        Mock::given(method("POST"))
            .and(path("/graphql"))
            .respond_with(ResponseTemplate::new(502))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/graphql"))
            .respond_with(ok(json!({})))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        gh.graphql::<Viewer>(7, &json!({})).await.unwrap();
        Mock::given(method("POST"))
            .and(path("/graphql"))
            .respond_with(ResponseTemplate::new(500).set_body_json(json!({"message": "oops"})))
            .mount(&server)
            .await;
        let err = gh.graphql::<Viewer>(7, &json!({})).await.unwrap_err();
        assert!(
            matches!(err, GitHubError::Http { status: 500, ref message, .. } if message == "oops")
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn low_budget_waits_for_reset() {
        let (server, gh) = server().await;
        let reset = Utc::now().timestamp() + 120;
        Mock::given(method("POST"))
            .and(path("/graphql"))
            .respond_with(
                ok(json!({}))
                    .insert_header("x-ratelimit-resource", "graphql")
                    .insert_header("x-ratelimit-remaining", "5")
                    .insert_header("x-ratelimit-reset", reset.to_string().as_str()),
            )
            .mount(&server)
            .await;
        gh.graphql::<Viewer>(7, &json!({})).await.unwrap();
        gh.graphql::<Viewer>(7, &json!({})).await.unwrap();
        // The second call waited on the budget, then went through.
        assert_eq!(graphql_calls(&server).await, 2);
    }

    #[tokio::test]
    async fn rejected_token_is_reminted_once() {
        let (server, gh) = server().await;
        Mock::given(method("POST"))
            .and(path("/graphql"))
            .respond_with(ResponseTemplate::new(401))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/graphql"))
            .respond_with(ok(json!({})))
            .mount(&server)
            .await;
        gh.graphql::<Viewer>(7, &json!({})).await.unwrap();
    }

    #[tokio::test]
    async fn unknown_installation_is_an_auth_error() {
        let (_server, gh) = server().await;
        let err = gh.graphql::<Viewer>(8, &json!({})).await.unwrap_err();
        assert!(matches!(err, GitHubError::Auth(_)), "{err:?}");
    }

    async fn token_server() -> (MockServer, GitHub) {
        let server = MockServer::start().await;
        let gh = GitHub::new(
            server.uri().parse().unwrap(),
            Credentials::Token(Secret::new("ghp_server")),
        )
        .unwrap()
        .with_max_wait(Duration::from_millis(5));
        (server, gh)
    }

    #[tokio::test]
    async fn token_mode_sends_the_token_and_mints_no_jwt() {
        let (server, gh) = token_server().await;
        assert!(gh.is_token_mode());
        assert_eq!(gh.app_id(), None);
        Mock::given(method("POST"))
            .and(path("/graphql"))
            .and(wiremock::matchers::header(
                "authorization",
                "Bearer ghp_server",
            ))
            .respond_with(ok(json!({"viewer": {"login": "bot"}})))
            .mount(&server)
            .await;
        // Any installation id stands for the server token.
        gh.graphql::<Viewer>(7, &json!({})).await.unwrap();
        gh.graphql::<Viewer>(TOKEN_INSTALLATION, &json!({}))
            .await
            .unwrap();
        // Every org maps to the token, without asking GitHub.
        assert_eq!(
            gh.installation_for_org("anyone").await.unwrap(),
            Some(TOKEN_INSTALLATION)
        );
        let reqs = server.received_requests().await.unwrap();
        assert_eq!(reqs.len(), 2);
        assert!(reqs.iter().all(|r| r.url.path() == "/graphql"));
    }

    #[tokio::test]
    async fn rejected_server_token_pauses_calls() {
        let (server, gh) = token_server().await;
        Mock::given(method("POST"))
            .and(path("/graphql"))
            .respond_with(
                ResponseTemplate::new(401).set_body_json(json!({"message": "Bad credentials"})),
            )
            .mount(&server)
            .await;
        let err = gh.graphql::<Viewer>(0, &json!({})).await.unwrap_err();
        assert!(err.is_token_rejected(), "{err:?}");
        // The next call fails without reaching GitHub, inside the pause.
        let err = gh.graphql::<Viewer>(0, &json!({})).await.unwrap_err();
        assert!(err.is_token_rejected(), "{err:?}");
        assert_eq!(graphql_calls(&server).await, 1);
    }

    #[test]
    fn rejection_pauses_double_and_end_on_success() {
        let r = Rejections::default();
        let now = Instant::now();
        assert!(!r.pausing(now));
        r.reject("a", now);
        assert!(r.pausing(now + REJECTED_PAUSE - Duration::from_secs(1)));
        assert!(!r.pausing(now + REJECTED_PAUSE));
        // A second rejection in a row pauses twice as long.
        let later = now + REJECTED_PAUSE;
        r.reject("a", later);
        assert!(r.pausing(later + REJECTED_PAUSE));
        assert!(!r.pausing(later + REJECTED_PAUSE * 2));
        // Pauses never exceed MAX_WAIT.
        for _ in 0..20 {
            r.reject("a", later);
        }
        assert!(!r.pausing(later + MAX_WAIT));
        r.accept();
        assert!(!r.pausing(later));
    }
}
