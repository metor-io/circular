//! GitHub sync (plan 02): the webhook inbox, the refetch queue, the writers that mirror GitHub
//! into objects, and reconciliation.
//!
//! Sync only reads GitHub. A webhook delivery is a signal (D67): it names things to refetch,
//! and the refetch, not the payload, decides what is stored.

mod docs;
pub(crate) use docs::by_path as docs_by_path;
mod map;
mod merge;
mod pulls;
mod review;
pub(crate) mod viewer;
mod reconcile;
pub(crate) mod revisions;
mod blobs;
pub use blobs::Blob;
mod edit;
mod fields;
mod jobs;
mod schedule;
mod setup;
mod status;
pub(crate) mod store;
mod team;
mod write;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use circular_github::queries::GhUser;
use circular_github::{
    AppCredentials, Credentials, Delivery, GitHub, GitHubError, Secret, Signal, TOKEN_INSTALLATION,
    WebhookSecret,
};
use circular_types::{FieldSource, IssueId, IssueRef, Provenance, TeamId, UserId, WorkspaceId};
use http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, PgPool};
use tokio::sync::Notify;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::error::Result;
pub use review::Acting;
pub use store::{Kind, SyncState, Target};
pub use jobs::JobConfig;
pub use setup::FoundProject;

/// How long a new signal waits before it is refetched, so a burst becomes one refetch
/// (gap-fill 2).
const COALESCE: Duration = Duration::from_secs(2);
/// How long a `reordered` delivery waits before the order pass it starts: a burst of moves,
/// Circular's own included, then costs one pass (D111).
const ORDER_DEBOUNCE: Duration = Duration::from_secs(30);
/// How often idle workers look for work they weren't woken for.
const IDLE_POLL: Duration = Duration::from_millis(500);

/// `[server.github]` (plan 02 §2). Either `app_id` and `private_key_path` for the GitHub App, or
/// `token_path` for token mode (D112).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SyncConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<u64>,
    /// The App's PEM private key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private_key_path: Option<PathBuf>,
    /// A file holding a personal access token, fine-grained or classic, that sync and system
    /// writes use in place of the App (token mode, D112).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_path: Option<PathBuf>,
    /// Required with the App. In token mode no App delivers webhooks, so without it the server
    /// refuses every delivery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook_secret_path: Option<PathBuf>,
    /// GHES's REST root is `https://{host}/api/v3`; its GraphQL URL follows from it.
    #[serde(default = "default_api_url")]
    pub api_url: Url,
    /// The schema features GitHub has, all of them unless set. GHES 3.20 has neither, so it
    /// takes `features = []`.
    #[serde(default = "default_features")]
    pub features: Vec<circular_github::Feature>,
    /// Webhooks with the App, polling in token mode, unless set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<SyncMode>,
    #[serde(default = "default_poll")]
    pub poll_interval_secs: u64,
    #[serde(default = "default_reconcile")]
    pub reconcile_interval_mins: u64,
    #[serde(default = "default_sweep")]
    pub full_sweep_hours: u64,
    #[serde(default = "default_retention")]
    pub inbox_retention_days: u32,
    /// Refetches running at once (plan 02 §5.6).
    #[serde(default = "default_workers")]
    pub workers: usize,
}

fn default_features() -> Vec<circular_github::Feature> {
    circular_github::Feature::ALL.to_vec()
}
fn default_api_url() -> Url {
    Url::parse("https://api.github.com").expect("valid URL")
}
const fn default_poll() -> u64 {
    60
}
const fn default_reconcile() -> u64 {
    60
}
const fn default_sweep() -> u64 {
    24
}
const fn default_retention() -> u32 {
    7
}
const fn default_workers() -> usize {
    4
}

impl SyncConfig {
    /// A config with every default, for the App `app_id` with its secrets at these paths.
    pub fn new(app_id: u64, private_key_path: PathBuf, webhook_secret_path: PathBuf) -> Self {
        Self {
            app_id: Some(app_id),
            private_key_path: Some(private_key_path),
            ..Self::with_paths(None, Some(webhook_secret_path))
        }
    }

    /// A token-mode config (D112) with every default, its token in the file `token_path`.
    pub fn with_token(token_path: PathBuf) -> Self {
        Self::with_paths(Some(token_path), None)
    }

    fn with_paths(token_path: Option<PathBuf>, webhook_secret_path: Option<PathBuf>) -> Self {
        Self {
            app_id: None,
            private_key_path: None,
            token_path,
            webhook_secret_path,
            api_url: default_api_url(),
            features: default_features(),
            mode: None,
            poll_interval_secs: default_poll(),
            reconcile_interval_mins: default_reconcile(),
            full_sweep_hours: default_sweep(),
            inbox_retention_days: default_retention(),
            workers: default_workers(),
        }
    }

    /// Whether the config runs token mode (D112): a `token_path` and no App.
    pub fn is_token_mode(&self) -> bool {
        self.token_path.is_some() && self.app_id.is_none() && self.private_key_path.is_none()
    }

    /// How sync learns of changes: `mode` if set, else webhooks with the App and polling in
    /// token mode.
    pub fn mode(&self) -> SyncMode {
        self.mode.unwrap_or(if self.is_token_mode() {
            SyncMode::Polling
        } else {
            SyncMode::Webhooks
        })
    }

    /// Reads the credentials the config names: the App's private key, or the server token.
    pub fn credentials(&self) -> Result<Credentials> {
        let bad = |m: &str| GitHubError::Config(m.into());
        match (&self.app_id, &self.private_key_path, &self.token_path) {
            (Some(app_id), Some(key), None) => {
                Ok(AppCredentials::from_pem(*app_id, &read(key)?)?.into())
            }
            (None, None, Some(path)) => {
                let token = String::from_utf8(read(path)?)
                    .map_err(|_| bad("the server token isn't UTF-8"))?;
                let token = token.trim();
                if token.is_empty() {
                    return Err(bad(&format!("{}: the file is empty", path.display())).into());
                }
                Ok(Credentials::Token(Secret::new(token)))
            }
            (_, _, Some(_)) => Err(bad(
                "set either app_id and private_key_path for the GitHub App, or token_path, not both",
            )
            .into()),
            _ => Err(bad(
                "set app_id and private_key_path for the GitHub App, or token_path for token mode",
            )
            .into()),
        }
    }

    /// Reads the webhook secret. It is required with the App; in token mode, without one, a
    /// random secret makes the server refuse every delivery.
    fn webhook_secret(&self) -> Result<WebhookSecret> {
        let Some(path) = &self.webhook_secret_path else {
            if self.is_token_mode() {
                return Ok(WebhookSecret::new(circular_auth::random_token()));
            }
            return Err(GitHubError::Config("webhook_secret_path is required with the GitHub App".into()).into());
        };
        let secret = String::from_utf8(read(path)?)
            .map_err(|_| GitHubError::Config("webhook secret isn't UTF-8".into()))?;
        Ok(WebhookSecret::new(secret))
    }

    /// How often the incremental pass runs, and the source it records.
    fn incremental(&self) -> (Duration, FieldSource) {
        match self.mode() {
            SyncMode::Webhooks => (
                Duration::from_secs(self.reconcile_interval_mins * 60),
                FieldSource::Reconcile,
            ),
            SyncMode::Polling => (
                Duration::from_secs(self.poll_interval_secs),
                FieldSource::Poll,
            ),
        }
    }
}

/// Reads a file `[server.github]` names.
fn read(path: &Path) -> std::result::Result<Vec<u8>, GitHubError> {
    std::fs::read(path).map_err(|e| GitHubError::Config(format!("{}: {e}", path.display())))
}

/// How sync learns of changes (D46).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SyncMode {
    /// Webhook deliveries, with hourly reconciliation behind them.
    #[default]
    Webhooks,
    /// No webhooks: the incremental pass runs every `poll_interval_secs`, for local
    /// development without a public URL and for token mode (D112).
    Polling,
}

/// The sync engine. Cheap to clone; clones share everything.
#[derive(Clone)]
pub struct SyncEngine {
    inner: Arc<Inner>,
}

struct Inner {
    pool: PgPool,
    github: GitHub,
    secret: WebhookSecret,
    config: SyncConfig,
    /// Woken when a delivery or target arrives.
    wake: Notify,
    /// Woken when a write job is queued.
    job_wake: Notify,
    /// Live documents, which a docs refetch brings up to GitHub. Set once the live workers
    /// start.
    live: std::sync::OnceLock<crate::live::Live>,
    /// Pull requests' checks as last read, for 30 s (plan 16 §6.3).
    checks: pulls::ChecksCache,
    /// Sign-in, for the user tokens per-user reads and writes run with. Set once the server
    /// starts.
    auth: std::sync::OnceLock<std::sync::Arc<crate::auth::Auth>>,
    /// When the viewer poll last ran (plan 16 §8).
    viewer_poll: std::sync::Mutex<Option<std::time::Instant>>,
}

impl std::fmt::Debug for SyncEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SyncEngine")
            .field("config", &self.inner.config)
            .finish_non_exhaustive()
    }
}

/// The running workers. Dropping it leaves them running; call [`Self::shutdown`].
#[derive(Debug)]
pub struct SyncHandle {
    cancel: CancellationToken,
    tasks: JoinSet<()>,
}

impl SyncHandle {
    /// Stops the workers and waits for them. A refetch in progress finishes first.
    pub async fn shutdown(mut self) {
        self.cancel.cancel();
        while self.tasks.join_next().await.is_some() {}
    }
}

impl SyncEngine {
    /// A sync engine over `pool`, calling GitHub through `github`.
    pub fn new(pool: PgPool, github: GitHub, secret: WebhookSecret, config: SyncConfig) -> Self {
        Self {
            inner: Arc::new(Inner {
                pool,
                github,
                secret,
                config,
                wake: Notify::new(),
                job_wake: Notify::new(),
                live: std::sync::OnceLock::new(),
                checks: std::sync::Mutex::default(),
                auth: std::sync::OnceLock::new(),
                viewer_poll: std::sync::Mutex::default(),
            }),
        }
    }

    /// Reads the credentials and webhook secret from the files `config` names: the App's
    /// private key, or in token mode the server token (D112).
    pub fn from_config(pool: PgPool, config: SyncConfig) -> Result<Self> {
        let secret = config.webhook_secret()?;
        let github = GitHub::new(config.api_url.clone(), config.credentials()?)?
            .with_features(config.features.iter().copied().collect());
        if github.is_token_mode() {
            tracing::info!(
                mode = ?config.mode(),
                "token mode (D112): sync and system writes use the server token"
            );
        }
        Ok(Self::new(pool, github, secret, config))
    }

    pub fn pool(&self) -> &PgPool {
        &self.inner.pool
    }

    /// Hands sync the live documents, whose file drafts a docs refetch refreshes.
    pub fn attach_live(&self, live: crate::live::Live) {
        let _ = self.inner.live.set(live);
    }

    /// Hands sync the sign-in state, whose user tokens per-user reads run with (plan 16 §8).
    pub fn attach_auth(&self, auth: std::sync::Arc<crate::auth::Auth>) {
        let _ = self.inner.auth.set(auth);
    }

    fn live(&self) -> Option<&crate::live::Live> {
        self.inner.live.get()
    }

    /// The GitHub client sync reads with.
    pub fn github(&self) -> &GitHub {
        &self.inner.github
    }

    /// Handles `POST /github/webhook` (plan 02 §5.1): verifies the signature and records the
    /// delivery for the inbox worker. Answers 401 for a bad signature, 400 for a malformed
    /// delivery and 202 otherwise, duplicates included.
    pub async fn receive(&self, headers: &HeaderMap, body: &[u8]) -> StatusCode {
        let header = |n: &str| headers.get(n).and_then(|v| v.to_str().ok()).unwrap_or("");
        if let Err(e) = self
            .inner
            .secret
            .verify(header("x-hub-signature-256"), body)
        {
            tracing::warn!(error = %e, "rejected webhook delivery");
            return StatusCode::UNAUTHORIZED;
        }
        let delivery =
            match Delivery::new(header("x-github-delivery"), header("x-github-event"), body) {
                Ok(d) => d,
                Err(e) => {
                    tracing::warn!(error = %e, "malformed webhook delivery");
                    return StatusCode::BAD_REQUEST;
                }
            };
        let stored = store::insert_delivery(
            self.pool(),
            &delivery.id,
            &delivery.event,
            delivery.action(),
            delivery.installation(),
            &delivery.payload,
        )
        .await;
        match stored {
            Ok(_) => {
                self.inner.wake.notify_waiters();
                StatusCode::ACCEPTED
            }
            Err(e) => {
                tracing::error!(error = %e, "couldn't record webhook delivery");
                StatusCode::SERVICE_UNAVAILABLE
            }
        }
    }

    /// Starts the inbox worker, the refetch workers and the reconciliation scheduler.
    pub fn spawn(&self) -> SyncHandle {
        let cancel = CancellationToken::new();
        let mut tasks = JoinSet::new();
        let s = self.clone();
        let c = cancel.clone();
        tasks.spawn(async move { s.inbox_loop(c).await });
        for _ in 0..self.inner.config.workers.max(1) {
            let s = self.clone();
            let c = cancel.clone();
            tasks.spawn(async move { s.target_loop(c).await });
        }
        let s = self.clone();
        let c = cancel.clone();
        tasks.spawn(async move { s.schedule_loop(c).await });
        SyncHandle { cancel, tasks }
    }

    /// A workspace's first full sync, run inline (plan 02 §5.6), followed by everything it
    /// queued. Plan 04 calls it after creating a workspace.
    pub async fn bootstrap(&self, ws: &WorkspaceId) -> Result<()> {
        self.sweep_workspace(ws).await?;
        self.drain().await
    }

    /// Processes every pending delivery and queued target now, ignoring the coalescing delay,
    /// until none are left. Returns the first refetch error, after recording every failure on
    /// its target. Tests and [`Self::bootstrap`] use it in place of the workers.
    pub async fn drain(&self) -> Result<()> {
        let mut first = None;
        loop {
            while self.process_delivery().await? {}
            let Some(t) = store::claim(self.pool(), true).await? else {
                break;
            };
            if let Err(e) = self.run(&t).await {
                first.get_or_insert(e);
            }
        }
        first.map_or(Ok(()), Err)
    }

    /// Turns every pending delivery into queued targets without running them, so a test can
    /// see what a burst of deliveries queues.
    pub async fn drain_inbox(&self) -> Result<()> {
        while self.process_delivery().await? {}
        Ok(())
    }

    /// Finds the issue `r` names: by current repo name, then by a repo's former names, then by
    /// an issue's former references (plan 02 §5.5).
    pub async fn resolve(&self, r: &IssueRef) -> Result<Option<IssueId>> {
        let mut conn = self.pool().acquire().await?;
        resolve(&mut conn, r).await
    }

    async fn inbox_loop(&self, cancel: CancellationToken) {
        let mut last_prune = None;
        loop {
            loop {
                match self.process_delivery().await {
                    Ok(true) => {}
                    Ok(false) => break,
                    Err(e) => {
                        tracing::error!(error = %e, "inbox worker");
                        break;
                    }
                }
            }
            if last_prune
                .is_none_or(|t: tokio::time::Instant| t.elapsed() > Duration::from_secs(3600))
            {
                let days = self.inner.config.inbox_retention_days;
                match store::prune_deliveries(self.pool(), days).await {
                    Ok(n) if n > 0 => tracing::debug!(n, "pruned webhook deliveries"),
                    Ok(_) => {}
                    Err(e) => tracing::error!(error = %e, "pruning webhook deliveries"),
                }
                match crate::auth::prune(self.pool()).await {
                    Ok(n) if n > 0 => {
                        tracing::debug!(n, "pruned sign-in state and expired sessions")
                    }
                    Ok(_) => {}
                    Err(e) => tracing::error!(error = %e, "pruning sign-in state"),
                }
                last_prune = Some(tokio::time::Instant::now());
            }
            tokio::select! {
                () = cancel.cancelled() => return,
                () = self.inner.wake.notified() => {}
                () = tokio::time::sleep(IDLE_POLL) => {}
            }
        }
    }

    async fn target_loop(&self, cancel: CancellationToken) {
        loop {
            if cancel.is_cancelled() {
                return;
            }
            match store::claim(self.pool(), false).await {
                Ok(Some(t)) => {
                    // Errors are recorded on the target.
                    let _ = self.run(&t).await;
                    continue;
                }
                Ok(None) => {}
                Err(e) => tracing::error!(error = %e, "claiming sync target"),
            }
            tokio::select! {
                () = cancel.cancelled() => return,
                () = self.inner.wake.notified() => {}
                () = tokio::time::sleep(IDLE_POLL) => {}
            }
        }
    }

    /// Runs one leased target and records the outcome on it.
    async fn run(&self, t: &Target) -> Result<()> {
        let result = self.refetch(t).await;
        match &result {
            Ok(()) => store::finish(self.pool(), t).await?,
            Err(e) => {
                if e.is_token_rejected() {
                    // The client logged the rejected server token once for the streak.
                    tracing::debug!(kind = t.kind.as_str(), node = %t.node_id, error = %e, "refetch paused");
                } else {
                    tracing::warn!(kind = t.kind.as_str(), node = %t.node_id, attempts = t.attempts, error = %e, "refetch failed");
                }
                store::fail(self.pool(), t, &e.to_string()).await?;
            }
        }
        result
    }

    /// Turns the oldest pending delivery into targets and marks it processed, in one
    /// transaction. Returns whether there was one.
    async fn process_delivery(&self) -> Result<bool> {
        let mut txn = self.pool().begin().await?;
        let Some(row) = store::next_delivery(&mut txn).await? else {
            return Ok(false);
        };
        let id = row.id.clone();
        match self.signal_targets(&mut txn, row).await {
            Ok(()) => {
                store::delivery_processed(&mut txn, &id).await?;
                txn.commit().await?;
                self.inner.wake.notify_waiters();
            }
            Err(e) => {
                drop(txn);
                tracing::warn!(delivery = %id, error = %e, "webhook delivery failed");
                store::delivery_failed(self.pool(), &id, &e.to_string()).await?;
            }
        }
        Ok(true)
    }

    /// Enqueues what a delivery signals (plan 02 §5.2).
    async fn signal_targets(&self, conn: &mut PgConnection, row: store::DeliveryRow) -> Result<()> {
        let delivery = Delivery {
            id: row.id,
            event: row.event,
            payload: row.payload,
        };
        let signals = delivery.signals();
        if signals.is_empty() {
            tracing::debug!(event = %delivery.event, action = ?delivery.action(), "delivery ignored");
            return Ok(());
        }
        // Revocations come from the App, not an installation. In token mode, deliveries from
        // a hook someone set up by hand carry none either, and the server token reads them all.
        let revocations_only = signals
            .iter()
            .all(|s| matches!(s, Signal::AuthorizationRevoked(_)));
        let fallback = if self.github().is_token_mode() {
            Some(TOKEN_INSTALLATION)
        } else {
            revocations_only.then_some(0)
        };
        let Some(installation) = delivery.installation().or(fallback) else {
            tracing::debug!(event = %delivery.event, "delivery has no installation; ignored");
            return Ok(());
        };
        let provenance = Provenance {
            source: FieldSource::Webhook,
            actor: delivery.sender().map(|s| UserId::from(s.to_owned())),
            github_at: Some(row.received_at),
        };
        let target = |kind, id: &str| Target::new(kind, id, installation, provenance.clone());
        let mut targets = Vec::new();
        // Pull request signals count only for repos some workspace reviews, or for pull
        // requests already stored, such as ones linked to an issue (plan 16 §4.1).
        let mut scope: Option<pulls::ReviewScope> = None;
        let mut checked = Vec::new();
        for s in signals {
            match s {
                Signal::Issue(id) => targets.push(target(Kind::Issue, &id)),
                Signal::Transferred { old, new } => {
                    targets.push(target(Kind::Issue, &new).with_previous(old));
                }
                Signal::Comment(id) => targets.push(target(Kind::Comment, &id)),
                Signal::Comments(issue) => targets.push(target(Kind::Comments, &issue)),
                Signal::Repo(id) => targets.push(target(Kind::Repo, &id)),
                Signal::Item { item, project } => {
                    if let Some(ws) = store::workspace_for_project(conn, &project).await? {
                        targets.push(target(Kind::Item, &item).with_workspace(&ws.id));
                    }
                }
                Signal::Project(project) => {
                    if let Some(ws) = store::workspace_for_project(conn, &project).await? {
                        targets.push(target(Kind::Project, &project).with_workspace(&ws.id));
                    }
                }
                Signal::Order(project) => {
                    if let Some(ws) = store::workspace_for_project(conn, &project).await? {
                        targets.push(target(Kind::Order, &project).with_workspace(&ws.id));
                    }
                }
                Signal::Label(id) => {
                    const SQL: &str = "SELECT id FROM objects WHERE type = 'issue'
                         AND payload->'labels' @> jsonb_build_array($1::text)";
                    for issue in sqlx::query_scalar::<_, String>(SQL)
                        .bind(&id)
                        .fetch_all(&mut *conn)
                        .await?
                    {
                        targets.push(target(Kind::Issue, &issue));
                    }
                }
                Signal::Team(id) => targets.push(target(Kind::Team, &id)),
                Signal::OrgMember(_) => {
                    let all = store::workspaces(conn).await?;
                    for (team, _) in team::teams_of(&all, Some(installation)) {
                        targets.push(target(Kind::Team, team.as_str()));
                    }
                }
                Signal::AuthorizationRevoked(user) => targets.push(target(Kind::Revoked, &user)),
                Signal::Docs(repo) => targets.push(target(Kind::Docs, &repo)),
                Signal::Pull { pull, repo } => {
                    if pulls::in_scope(conn, &mut scope, &pull, &repo).await? {
                        targets.push(target(Kind::Pull, &pull));
                    }
                }
                Signal::PullThreads { pull, repo } => {
                    if pulls::in_scope(conn, &mut scope, &pull, &repo).await? {
                        targets.push(target(Kind::PullThreads, &pull));
                    }
                }
                Signal::Checks { repo, numbers, sha } => {
                    for id in SyncEngine::pulls_checked(conn, &repo, &numbers, sha.as_deref()).await? {
                        checked.push(target(Kind::Pull, &id));
                    }
                }
                Signal::Revision { pull, repo, head, cause } => {
                    if pulls::in_scope(conn, &mut scope, &pull, &repo).await? {
                        if matches!(cause, circular_github::RevisionCause::Push { .. }) {
                            viewer::after_push(conn, &circular_types::PullId::from(pull.clone())).await?;
                        }
                        let cause = revisions::RevisionCause::from(cause);
                        targets.push(revisions::target(&pull, &head, &cause, installation, &provenance));
                    }
                }
                Signal::MergeQueue { repo, branch } => {
                    if pulls::scope(conn, &mut scope).await?.covers(&circular_types::RepoId::from(repo.clone())) {
                        targets.push(target(Kind::MergeQueue, &format!("{repo}:{branch}")));
                    }
                }
                Signal::Milestone(id) => {
                    const SQL: &str = "SELECT id FROM objects WHERE type = 'issue' AND payload->>'milestone' = $1";
                    for issue in sqlx::query_scalar::<_, String>(SQL)
                        .bind(&id)
                        .fetch_all(&mut *conn)
                        .await?
                    {
                        targets.push(target(Kind::Issue, &issue));
                    }
                }
            }
        }
        for t in &targets {
            let delay = if t.kind == Kind::Order { ORDER_DEBOUNCE } else { COALESCE };
            store::enqueue(conn, t, delay).await?;
        }
        for t in &checked {
            store::enqueue(conn, t, pulls::CHECKS_COALESCE).await?;
        }
        Ok(())
    }

    async fn schedule_loop(&self, cancel: CancellationToken) {
        let (interval, _) = self.inner.config.incremental();
        let tick = interval.min(Duration::from_secs(60));
        // Project definitions first, so a field change made while the server was down (such as
        // GitHub backing a field with an issue field) applies before the next sweep.
        if let Err(e) = self.refetch_definitions().await {
            tracing::error!(error = %e, "refreshing Project definitions");
        }
        loop {
            if let Err(e) = self.reconcile_due().await {
                tracing::error!(error = %e, "reconciliation");
            }
            if let Err(e) = self.poll_viewers_due().await {
                tracing::error!(error = %e, "polling pull request viewers");
            }
            tokio::select! {
                () = cancel.cancelled() => return,
                () = tokio::time::sleep(tick) => {}
            }
        }
    }
}

/// See [`SyncEngine::resolve`].
pub(crate) async fn resolve(conn: &mut PgConnection, r: &IssueRef) -> Result<Option<IssueId>> {
    const BY_NAME: &str = "SELECT i.id FROM objects r JOIN objects i
           ON i.type = 'issue' AND i.payload->>'repo' = r.id AND (i.payload->>'number')::bigint = $3
         WHERE r.type = 'repo' AND lower(r.payload->>'owner') = lower($1) AND lower(r.payload->>'name') = lower($2)";
    const BY_FORMER_NAME: &str = "SELECT i.id FROM objects r JOIN objects i
           ON i.type = 'issue' AND i.payload->>'repo' = r.id AND (i.payload->>'number')::bigint = $2
         WHERE r.type = 'repo' AND EXISTS (
           SELECT 1 FROM jsonb_array_elements_text(r.payload->'former_names') f WHERE lower(f) = lower($1))
         LIMIT 1";
    const BY_FORMER_REF: &str = "SELECT id FROM objects WHERE type = 'issue'
         AND payload->'former_refs' @> jsonb_build_array($1::text) LIMIT 1";
    let number = i64::try_from(r.number).unwrap_or(i64::MAX);
    if let Some(id) = sqlx::query_scalar::<_, String>(BY_NAME)
        .bind(&r.owner)
        .bind(&r.repo)
        .bind(number)
        .fetch_optional(&mut *conn)
        .await?
    {
        return Ok(Some(IssueId::from(id)));
    }
    if let Some(id) = sqlx::query_scalar::<_, String>(BY_FORMER_NAME)
        .bind(format!("{}/{}", r.owner, r.repo))
        .bind(number)
        .fetch_optional(&mut *conn)
        .await?
    {
        return Ok(Some(IssueId::from(id)));
    }
    let id = sqlx::query_scalar::<_, String>(BY_FORMER_REF)
        .bind(r.to_string())
        .fetch_optional(&mut *conn)
        .await?;
    Ok(id.map(IssueId::from))
}

/// Queues the team `team` for an immediate member sync.
pub(crate) async fn enqueue_team(
    conn: &mut PgConnection,
    team: &TeamId,
    installation: u64,
    p: &Provenance,
) -> Result<()> {
    let t = Target::new(Kind::Team, team.as_str(), installation, p.clone());
    store::enqueue(conn, &t, Duration::ZERO).await
}

/// Inserts or refreshes the user `u`, as sync stores users, and returns their id.
pub(crate) async fn upsert_user(
    tx: &mut crate::db::Tx,
    u: &GhUser,
    p: &Provenance,
) -> Result<UserId> {
    let (id, user) = map::user(u);
    write::write_user(tx, id.clone(), user, p).await?;
    Ok(id)
}
