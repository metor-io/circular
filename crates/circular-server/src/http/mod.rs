//! The HTTP API (plan 04 §4): axum routes over `Auth`, `SyncEngine` and the watch hub.

mod blobs;
mod charts;
mod docs;
mod error;
mod extract;
mod files;
mod lookup;
mod me;
mod pulls;
mod reviews;
mod setup;
mod search;
mod signin;
mod watch;
mod workspaces;
mod writes;
mod web;

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderName, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::{delete, get, patch, post, put};
use serde_json::json;
use sqlx::PgPool;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tower_http::compression::CompressionLayer;
use tower_http::request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer};
use tower_http::sensitive_headers::SetSensitiveHeadersLayer;
use tower_http::trace::TraceLayer;

use tokio_util::task::TaskTracker;

use crate::auth::Auth;
use crate::config::{Limits, ServerConfig};
use crate::db;
use crate::error::Result;
use crate::hub::Hub;
use crate::search::Search;
use crate::sync::SyncEngine;

pub use extract::Caller;
pub use setup::backfill_slugs;
pub use web::WebAssets;

/// Everything a handler needs. Cheap to clone.
#[derive(Clone)]
pub struct AppState {
    pub pool: PgPool,
    pub auth: Arc<Auth>,
    pub sync: SyncEngine,
    pub hub: Hub,
    pub limits: Limits,
    pub search: Search,
    pub lookups: lookup::LookupCache,
    /// Where the GUI served at `/` comes from.
    pub web: WebAssets,
}

impl AppState {
    /// State over `auth` and `sync`, with the config file's default limits.
    pub fn new(pool: PgPool, auth: Auth, sync: SyncEngine) -> Self {
        let auth = Arc::new(auth);
        sync.attach_auth(auth.clone());
        Self {
            hub: Hub::new(pool.clone()),
            search: Search::new(pool.clone(), None),
            lookups: Default::default(),
            web: WebAssets::default(),
            pool,
            auth,
            sync,
            limits: Limits::default(),
        }
    }

    /// State from the config file. `SyncEngine` and `Auth` share one GitHub client, so one
    /// rate budget (plan 04 §2).
    pub fn from_config(pool: PgPool, config: &ServerConfig) -> Result<Self> {
        let sync = SyncEngine::from_config(pool.clone(), config.github.clone())?;
        let auth = Auth::from_config(pool.clone(), sync.github().clone(), config.auth.clone())?;
        let mut search = Search::from_config(pool.clone(), &config.search)?;
        if let Some(host) = config.auth.oauth_url.host_str() {
            search = search.with_github_host(host);
        }
        let live = crate::live::Live::new(pool.clone(), config.live.clone());
        let hub = Hub::new(pool.clone()).with_live(live);
        Ok(Self::new(pool, auth, sync)
            .with_hub(hub)
            .with_limits(config.limits())
            .with_search(search))
    }

    #[must_use]
    pub fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    /// Replaces search, to give it a model.
    #[must_use]
    pub fn with_search(mut self, search: Search) -> Self {
        self.search = search;
        self
    }

    /// Serves the GUI from `web`, such as a fixture bundle in tests.
    #[must_use]
    pub fn with_web(mut self, web: WebAssets) -> Self {
        self.web = web;
        self
    }

    /// Replaces the hub, for tests that shorten its heartbeat.
    #[must_use]
    pub fn with_hub(mut self, hub: Hub) -> Self {
        self.hub = hub;
        self
    }

    /// Starts the sync workers, the watch hub and event pruning, then serves HTTP on `listener`
    /// until `shutdown` fires. Watch streams then close with 1001, and the sync workers finish
    /// what they're doing before this returns.
    pub async fn run(self, listener: TcpListener, shutdown: CancellationToken) -> Result<()> {
        setup::backfill_slugs(&self.pool).await?;
        let tracker = TaskTracker::new();
        self.hub.start(shutdown.clone(), &tracker);
        self.hub.live().spawn(self.sync.clone(), self.auth.clone(), shutdown.clone(), &tracker);
        let workers = self.sync.spawn();
        let jobs = self.sync.spawn_jobs(self.auth.clone(), self.limits.jobs);
        tracker.spawn(self.search.clone().run(shutdown.clone()));
        tracker.spawn(prune_loop(
            self.pool.clone(),
            self.sync.clone(),
            self.limits.event_retention_days,
            shutdown.clone(),
        ));
        let app = router(self);
        let served = axum::serve(listener, app)
            .with_graceful_shutdown(shutdown.clone().cancelled_owned())
            .await;
        shutdown.cancel();
        jobs.shutdown().await;
        workers.shutdown().await;
        tracker.close();
        tracker.wait().await;
        Ok(served?)
    }
}

/// Prunes old events (D86) and finished jobs (gap-fill 10 of plan 05) hourly.
async fn prune_loop(pool: PgPool, sync: SyncEngine, days: u32, shutdown: CancellationToken) {
    let mut every = tokio::time::interval(Duration::from_secs(3600));
    loop {
        tokio::select! {
            () = shutdown.cancelled() => return,
            _ = every.tick() => match db::prune_events(&pool, days).await {
                Ok(0) => {}
                Ok(n) => tracing::info!(deleted = n, "pruned old events"),
                Err(e) => tracing::warn!(error = %e, "pruning events failed"),
            },
        }
        match sync.prune_jobs(days).await {
            Ok(0) => {}
            Ok(n) => tracing::info!(deleted = n, "pruned finished jobs"),
            Err(e) => tracing::warn!(error = %e, "pruning jobs failed"),
        }
    }
}

impl std::fmt::Debug for AppState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppState").finish_non_exhaustive()
    }
}

/// The router with every route and layer.
pub fn router(state: AppState) -> Router {
    let max_body_bytes = state.limits.max_body_bytes;
    let request_id = HeaderName::from_static("x-request-id");
    let api = Router::new()
        .route("/me", get(me::me))
        .route("/me/sessions", get(me::sessions))
        .route("/me/sessions/{id}", delete(me::end_session))
        .route("/me/sign-out", post(me::sign_out))
        .route("/setup/projects", post(setup::find_project))
        .route("/workspaces", post(setup::create))
        .route(
            "/workspaces/{ws}",
            get(workspaces::get).patch(setup::update).delete(setup::remove),
        )
        .route("/workspaces/{ws}/snapshot", get(workspaces::snapshot))
        .route("/workspaces/{ws}/search", get(search::search))
        .route("/workspaces/{ws}/lookup/repos", get(lookup::repos))
        .route("/workspaces/{ws}/lookup/repos/{repo}/labels", get(lookup::labels))
        .route(
            "/workspaces/{ws}/lookup/repos/{repo}/milestones",
            get(lookup::milestones),
        )
        .route(
            "/workspaces/{ws}/lookup/repos/{repo}/assignees",
            get(lookup::assignees),
        )
        .route("/workspaces/{ws}/lookup/issues", get(lookup::issues))
        .route("/workspaces/{ws}/watch", get(watch::watch))
        .route("/workspaces/{ws}/docs/{doc}/save", post(docs::save))
        .route("/workspaces/{ws}/docs", post(files::create))
        .route("/workspaces/{ws}/docs/move", post(files::relocate))
        .route("/workspaces/{ws}/docs/delete", post(files::delete))
        .route("/workspaces/{ws}/docs/pull", post(files::open_pull))
        .route("/workspaces/{ws}/repos/{repo}/tree", get(files::tree))
        .route("/workspaces/{ws}/repos/{repo}/files", get(files::read))
        .route("/workspaces/{ws}/repos/{repo}/blobs", post(blobs::batch))
        .route("/workspaces/{ws}/repos/{repo}/blobs/{oid}", get(blobs::blob))
        .route("/workspaces/{ws}/repos/{repo}/blob", get(blobs::at))
        .route("/workspaces/{ws}/issues/{id}/mentions", get(files::mentions))
        .route("/workspaces/{ws}/issues", post(writes::create).patch(writes::bulk))
        .route(
            "/workspaces/{ws}/issues/{id}",
            get(workspaces::issue).patch(writes::edit),
        )
        .route(
            "/workspaces/{ws}/issues/{id}/comments",
            get(workspaces::comments).post(writes::add_comment),
        )
        .route(
            "/workspaces/{ws}/issues/{id}/comments/{cid}",
            patch(writes::edit_comment).delete(writes::delete_comment),
        )
        .route("/workspaces/{ws}/pulls/{id}", get(pulls::pull).patch(reviews::edit_pull))
        .route("/workspaces/{ws}/pulls/{id}/viewer", get(reviews::viewer))
        .route("/workspaces/{ws}/pulls/{id}/viewed", put(reviews::mark_viewed))
        .route("/workspaces/{ws}/pulls/{id}/reviewers", post(reviews::reviewers))
        .route("/workspaces/{ws}/pulls/{id}/review", delete(reviews::discard))
        .route("/workspaces/{ws}/pulls/{id}/review/threads", post(reviews::add_thread))
        .route("/workspaces/{ws}/pulls/{id}/review/submit", post(reviews::submit))
        .route(
            "/workspaces/{ws}/pulls/{id}/review/comments/{comment}",
            patch(reviews::edit_comment).delete(reviews::delete_comment),
        )
        .route(
            "/workspaces/{ws}/pulls/{id}/threads/{thread}/replies",
            post(reviews::reply),
        )
        .route(
            "/workspaces/{ws}/pulls/{id}/threads/{thread}/resolve",
            post(reviews::resolve),
        )
        .route(
            "/workspaces/{ws}/pulls/{id}/threads/{thread}/unresolve",
            post(reviews::unresolve),
        )
        .route("/workspaces/{ws}/pulls/{id}/merge", post(reviews::merge))
        .route(
            "/workspaces/{ws}/pulls/{id}/enqueue",
            post(reviews::enqueue).delete(reviews::dequeue),
        )
        .route(
            "/workspaces/{ws}/pulls/{id}/auto-merge",
            put(reviews::enable_auto_merge).delete(reviews::disable_auto_merge),
        )
        .route(
            "/workspaces/{ws}/pulls/{id}/suggestions/apply",
            post(reviews::apply_suggestions),
        )
        .route("/workspaces/{ws}/pulls/{id}/detail", get(pulls::detail))
        .route("/workspaces/{ws}/pulls/{id}/checks", get(pulls::checks))
        .route(
            "/workspaces/{ws}/pulls/{id}/comments",
            get(pulls::comments).post(pulls::add_comment),
        )
        .route(
            "/workspaces/{ws}/pulls/{id}/comments/{cid}",
            patch(pulls::edit_comment).delete(pulls::delete_comment),
        )
        .route(
            "/workspaces/{ws}/jobs/{id}",
            get(writes::job).delete(writes::cancel_job),
        )
        .route("/workspaces/{ws}/jobs/{id}/retry", post(writes::retry_job))
        .route("/workspaces/{ws}/fields", get(setup::fields).post(writes::create_fields))
        .route("/workspaces/{ws}/schedule", post(writes::schedule))
        .route("/workspaces/{ws}/charts", post(charts::create))
        .route(
            "/workspaces/{ws}/charts/{id}",
            put(charts::update).delete(charts::remove),
        )
        .route("/workspaces/{ws}/workflows", get(writes::workflows))
        .route("/workspaces/{ws}/issues/{id}/history", get(workspaces::history))
        .route("/workspaces/{ws}/teams", put(setup::set_teams))
        .route("/workspaces/{ws}/invites", post(setup::invite))
        .route("/workspaces/{ws}/invites/{user}", delete(setup::uninvite))
        .fallback(error::not_found);
    Router::new()
        .nest("/api/v1", api)
        .route("/auth/github/login", get(signin::login))
        .route("/auth/github/callback", get(signin::callback))
        .route("/auth/exchange", post(signin::exchange))
        .route("/github/webhook", post(webhook))
        .route("/healthz", get(healthz))
        .fallback(web::serve)
        .layer(DefaultBodyLimit::max(max_body_bytes))
        .layer(CompressionLayer::new().gzip(true).zstd(true))
        .layer(SetSensitiveHeadersLayer::new([
            header::AUTHORIZATION,
            header::COOKIE,
            header::SEC_WEBSOCKET_PROTOCOL,
        ]))
        .layer(TraceLayer::new_for_http())
        .layer(PropagateRequestIdLayer::new(request_id.clone()))
        .layer(SetRequestIdLayer::new(request_id, MakeRequestUuid))
        .with_state(state)
}

async fn webhook(State(s): State<AppState>, headers: axum::http::HeaderMap, body: axum::body::Bytes) -> StatusCode {
    s.sync.receive(&headers, &body).await
}

/// Database reachability, the hub's state and each workspace's last syncs.
async fn healthz(State(s): State<AppState>) -> impl IntoResponse {
    let db = tokio::time::timeout(
        Duration::from_secs(2),
        sqlx::query_scalar::<_, i32>("SELECT 1").fetch_one(&s.pool),
    )
    .await
    .is_ok_and(|r| r.is_ok());
    type Stamp = Option<chrono::DateTime<chrono::Utc>>;
    let sync: Vec<(String, Stamp, Stamp)> =
        sqlx::query_as("SELECT workspace, last_incremental, last_full FROM sync_state ORDER BY workspace")
            .fetch_all(&s.pool)
            .await
            .unwrap_or_default();
    let ok = db && s.hub.listener_ok();
    let body = json!({
        "ok": ok,
        "database": db,
        "watch": {"head": s.hub.head(), "listener": s.hub.listener_ok(), "stalled": s.hub.stalled()},
        "sync": sync.into_iter().map(|(ws, inc, full)| json!({
            "workspace": ws, "last_incremental": inc, "last_full": full})).collect::<Vec<_>>(),
    });
    let status = if ok { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE };
    (status, axum::Json(body))
}
