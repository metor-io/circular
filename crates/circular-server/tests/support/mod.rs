//! The served API over a fake GitHub, shared by the API and write tests.

#![allow(dead_code)]

use std::time::Duration;

use circular_auth::{DataKey, Pkce, SessionKey};
use circular_client::{Client, Replica, WatchEvent};
use circular_github::fake::{self, Content, FakeGitHub};
use circular_github::{OAuthApp, Secret};
use circular_server::auth::{Auth, AuthConfig};
use circular_server::db::migrate;
use circular_server::http::{AppState, router};
use circular_server::hub::Hub;
use circular_server::search::{Embedder, Search};
use circular_server::sync::{SyncConfig, SyncEngine};
use circular_types::api::{AnyEvent, CreateWorkspace, FindProject, Invite, SetTeams, WatchFrame};

use circular_types::*;
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio_util::sync::{CancellationToken, DropGuard};
use tokio_util::task::TaskTracker;
use url::Url;

pub type R = Result<(), Box<dyn std::error::Error + Send + Sync>>;

pub const ORG: &str = "metor-io";
pub const WAIT: Duration = Duration::from_secs(10);

pub struct Env {
    pub gh: FakeGitHub,
    pub sync: SyncEngine,
    pub auth: std::sync::Arc<Auth>,
    /// Search with the hash embedder (D95); tests index with `index_now`.
    pub search: Search,
    /// Live documents, whose workers tests run by hand with `tick`.
    pub live: circular_server::live::Live,
    pub hub: Hub,
    pub pool: PgPool,
    pub base: Url,
    pub project: String,
    pub repo: String,
    pub members_team: String,
    /// Two issues on the board, with their items.
    pub i1: (String, String),
    pub i2: (String, String),
    pub ws: WorkspaceId,
    /// A server admin.
    pub root: Client,
    /// A member through the members team.
    pub alice: Client,
    pub alice_id: String,
    /// Signed in, but a member of nothing.
    pub mallory: Client,
    pub deliveries: u32,
    pub _stop: DropGuard,
}

pub fn param(u: &Url, k: &str) -> Option<String> {
    u.query_pairs()
        .find(|(n, _)| n == k)
        .map(|(_, v)| v.into_owned())
}

pub fn location(r: &reqwest::Response) -> Url {
    let l = r.headers()["location"].to_str().unwrap();
    Url::parse(l).unwrap()
}

impl Env {
    /// A served API, a Project with Todo, In Progress and Done and two issues on it, and a
    /// workspace created through the API whose members team is `eng`.
    pub async fn new(pool: PgPool) -> Self {
        Self::start(pool, false).await
    }

    /// As [`Self::new`], in token mode (D112): the server calls GitHub with the fake's server
    /// token, and no App is involved.
    pub async fn with_token(pool: PgPool) -> Self {
        Self::start(pool, true).await
    }

    async fn start(pool: PgPool, token: bool) -> Self {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
            .with_test_writer()
            .try_init();
        migrate(&pool).await.unwrap();
        let gh = FakeGitHub::start().await;
        let repo = gh.add_repo(ORG, "ci");
        let project = gh.add_project(ORG, 1, "Roadmap", &["Todo", "In Progress", "Done"]);
        let members_team = gh.add_team(ORG, "eng");
        gh.add_team(ORG, "leads");
        let on_board = |n, title| {
            let issue = gh.add_issue(&repo, n, title, "Body");
            let item = gh.add_item(&project, Content::Issue(issue.clone()));
            (issue, item)
        };
        let i1 = on_board(1, "First");
        let i2 = on_board(2, "Second");

        let (config, client) = if token {
            (SyncConfig::with_token("unused".into()), gh.token_client())
        } else {
            let config = SyncConfig::new(fake::APP_ID, "unused".into(), "unused".into());
            (config, gh.client())
        };
        let sync = SyncEngine::new(pool.clone(), client.clone(), FakeGitHub::secret(), config);
        let mut config = AuthConfig::new(
            "https://circular.test".parse().unwrap(),
            "Iv1.test",
            "unused".into(),
            "unused".into(),
            "unused".into(),
        );
        config.oauth_url = gh.url();
        config.admins = vec!["root".into()];
        let mut oauth = OAuthApp::new("Iv1.test", Secret::new("shh"), gh.url()).unwrap();
        if token {
            oauth = oauth.with_scopes(circular_server::auth::TOKEN_MODE_SCOPES);
        }
        let auth = Auth::new(
            pool.clone(),
            client,
            oauth,
            SessionKey::generate(),
            DataKey::generate(),
            config,
        );
        let hub = Hub::new(pool.clone()).with_heartbeat(Duration::from_millis(300));
        let search = Search::new(pool.clone(), Some(Embedder::Hash));
        let state = AppState::new(pool.clone(), auth, sync.clone())
            .with_hub(hub.clone())
            .with_search(search.clone());
        let auth = state.auth.clone();
        let stop = CancellationToken::new();
        let tracker = TaskTracker::new();
        hub.start(stop.clone(), &tracker);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base: Url = format!("http://{}/", listener.local_addr().unwrap())
            .parse()
            .unwrap();
        let app = router(state);
        let s = stop.clone();
        tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(s.cancelled_owned())
                .await
                .unwrap();
        });
        hub.ready().await.unwrap();

        let root_id = gh.add_user("root");
        let alice_id = gh.add_user("alice");
        gh.add_team_member(&members_team, &alice_id);
        let mallory_id = gh.add_user("mallory");
        let root = sign_in(&gh, &base, &root_id).await;

        // Setup through the API.
        let find = FindProject {
            owner: ORG.into(),
            number: 1,
        };
        let c = root.find_project(&find).await.unwrap();
        let created = root
            .create_workspace(&CreateWorkspace {
                name: "Metor".into(),
                slug: None,
                project: find,
                mapping: c.mapping,
                statuses: c.statuses,
                default_done: c.default_done,
                estimate_scale: EstimateScale::default(),
                auto_add_repos: Vec::new(),
                create_fields: Vec::new(),
            })
            .await
            .unwrap();
        let ws = created.id;
        let mut env = Self {
            alice: root.clone(),
            mallory: root.clone(),
            gh,
            sync,
            auth,
            search,
            live: hub.live().clone(),
            hub,
            pool,
            base,
            project,
            repo,
            members_team,
            i1,
            i2,
            ws,
            root,
            alice_id: alice_id.clone(),
            deliveries: 0,
            _stop: stop.drop_guard(),
        };
        env.bootstrapped(&env.ws.clone()).await;
        env.root
            .set_teams(
                &env.ws,
                &SetTeams {
                    members_team: Some("eng".into()),
                    admins_team: Some("leads".into()),
                },
            )
            .await
            .unwrap();
        env.sync.drain().await.unwrap();
        env.alice = sign_in(&env.gh, &env.base, &alice_id).await;
        // Sign-in admits only members, so mallory is invited, signs in, and is uninvited.
        let invite = Invite {
            login: "mallory".into(),
            role: Role::Member,
        };
        let mallory = env.root.invite(&env.ws, &invite).await.unwrap();
        env.mallory = sign_in(&env.gh, &env.base, &mallory_id).await;
        env.root.uninvite(&env.ws, &mallory).await.unwrap();
        env.settled().await;
        env
    }

    /// Waits until the hub's head covers every committed event. The horizon is cluster-wide,
    /// so another test's database (a transaction it holds, or one being dropped) can stall it
    /// for a moment; a snapshot or watch taken meanwhile starts behind what the test wrote.
    pub async fn settled(&self) {
        self.wait_for(async |e| {
            let last: i64 = sqlx::query_scalar("SELECT COALESCE(max(seq), 0) FROM events")
                .fetch_one(&e.pool)
                .await
                .unwrap();
            e.hub.head() >= last
        })
        .await;
    }

    pub async fn wait_for(&self, f: impl AsyncFn(&Self) -> bool) {
        let deadline = tokio::time::Instant::now() + WAIT;
        while !f(self).await {
            assert!(tokio::time::Instant::now() < deadline, "timed out waiting");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Waits for a new workspace's background bootstrap to finish, so the test's own drains
    /// don't race it.
    pub async fn bootstrapped(&self, ws: &WorkspaceId) {
        self.wait_for(async |e| {
            let done: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM sync_state WHERE workspace = $1 AND last_full IS NOT NULL)
                   AND NOT EXISTS (SELECT 1 FROM sync_targets)",
            )
            .bind(ws.as_str())
            .fetch_one(&e.pool)
            .await
            .unwrap();
            done
        })
        .await;
        self.settled().await;
    }

    pub async fn count(&self, ty: &str) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM objects WHERE type = $1::object_type")
            .bind(ty)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    pub async fn deliver(&mut self, event: &str, mut payload: Value) {
        self.deliveries += 1;
        payload["installation"] = json!({"id": fake::INSTALLATION});
        if payload.get("sender").is_none() {
            payload["sender"] = json!({"node_id": "U_sender", "login": "sender"});
        }
        let (headers, body) =
            FakeGitHub::delivery(&format!("d-{}", self.deliveries), event, &payload);
        let status = self.sync.receive(&headers, &body).await;
        assert_eq!(status, http::StatusCode::ACCEPTED);
        self.sync.drain().await.unwrap();
    }

    pub async fn edit_issue(&mut self, issue: &str) {
        self.deliver(
            "issues",
            json!({"action": "edited", "issue": {"node_id": issue}}),
        )
        .await;
    }

    pub async fn item_event(&mut self, action: &str, item: &str) {
        let project = self.project.clone();
        self.deliver(
            "projects_v2_item",
            json!({"action": action, "projects_v2_item": {
                "node_id": item, "project_node_id": project, "content_type": "Issue"}}),
        )
        .await;
    }

    /// `c`'s replica, once the hub holds everything written so far: a watch from its version
    /// then starts after the test's own writes.
    pub async fn replica(&self, c: &Client) -> Replica {
        self.settled().await;
        Replica::load(c.snapshot(&self.ws).await.unwrap()).unwrap()
    }
}

/// Signs `user` in over HTTP: login 302, callback 302 with a code, exchange.
pub async fn sign_in(gh: &FakeGitHub, base: &Url, user: &str) -> Client {
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let pkce = Pkce::default();
    let mut login = base.join("auth/github/login").unwrap();
    login
        .query_pairs_mut()
        .append_pair("return_to", "/board")
        .append_pair("challenge", &pkce.challenge());
    let r = http.get(login).send().await.unwrap();
    assert!(r.status().is_redirection(), "{}", r.status());
    let authorize = location(&r);
    let code = gh.authorize(user, &authorize);
    let mut callback = base.join("auth/github/callback").unwrap();
    callback
        .query_pairs_mut()
        .append_pair("state", &param(&authorize, "state").unwrap())
        .append_pair("code", &code);
    let r = http.get(callback).send().await.unwrap();
    assert!(r.status().is_redirection(), "{}", r.status());
    let back = location(&r);
    assert!(
        back.as_str()
            .starts_with("https://circular.test/board?code="),
        "{back}"
    );
    let client = Client::new(base.clone());
    let token = client
        .exchange(&circular_types::api::Exchange {
            code: param(&back, "code").unwrap(),
            verifier: pkce.verifier.clone(),
        })
        .await
        .unwrap()
        .token;
    client.with_token(token)
}

/// Reads watch frames until `done` holds for one, returning all of them. Heartbeats and
/// `caught_up` are dropped.
pub async fn frames_until(
    w: &mut circular_client::Watch,
    mut done: impl FnMut(&WatchFrame) -> bool,
) -> Vec<WatchFrame> {
    let mut out = Vec::new();
    tokio::time::timeout(WAIT, async {
        loop {
            match w.next().await.expect("watch ended").expect("watch failed") {
                WatchEvent::Frame(f) => {
                    let f = *f;
                    let stop = done(&f);
                    if !matches!(
                        f,
                        WatchFrame::Heartbeat { .. } | WatchFrame::CaughtUp { .. }
                    ) {
                        out.push(f);
                    }
                    if stop {
                        return;
                    }
                }
                WatchEvent::Reconnecting { reason } => panic!("reconnecting: {reason}"),
                WatchEvent::Resync { .. } => panic!("resync"),
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out; got {out:#?}"));
    out
}

pub fn caught_up(f: &WatchFrame) -> bool {
    matches!(f, WatchFrame::CaughtUp { .. })
}

pub fn heartbeat(f: &WatchFrame) -> bool {
    matches!(f, WatchFrame::Heartbeat { .. })
}

pub fn issue_event(f: &WatchFrame, id: &str) -> bool {
    match f {
        WatchFrame::Event {
            event: AnyEvent::Issue(e),
        } => e.id().as_str() == id,
        WatchFrame::Event {
            event: AnyEvent::IssueFull(e),
        } => e.id().as_str() == id,
        _ => false,
    }
}
