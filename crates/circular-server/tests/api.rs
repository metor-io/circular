//! The HTTP API against the fake GitHub, driven by `circular-client` (plan 04 §9). Each test
//! serves the real router on an ephemeral port over its own database.

use std::time::Duration;

use circular_auth::{DataKey, Pkce, SessionKey};
use circular_client::{Client, Error, Replica, WatchEvent};
use circular_github::fake::{self, Content, FakeGitHub};
use circular_github::{OAuthApp, Secret};
use circular_server::auth::{Auth, AuthConfig};
use circular_server::db::{Tx, migrate, prune_events};
use circular_server::http::{AppState, router};
use circular_server::hub::Hub;
use circular_server::sync::{SyncConfig, SyncEngine};
use circular_types::api::{
    AnyEvent, CreateWorkspace, FindProject, Invite, SetTeams, SnapshotLine, UpdateWorkspace,
    WatchFrame,
};
use circular_types::codes::Code;
use circular_types::*;
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio_util::sync::{CancellationToken, DropGuard};
use tokio_util::task::TaskTracker;
use url::Url;

type R = Result<(), Box<dyn std::error::Error + Send + Sync>>;

const ORG: &str = "metor-io";
const WAIT: Duration = Duration::from_secs(10);

struct Env {
    gh: FakeGitHub,
    sync: SyncEngine,
    pool: PgPool,
    base: Url,
    project: String,
    repo: String,
    members_team: String,
    /// Two issues on the board, with their items.
    i1: (String, String),
    i2: (String, String),
    ws: WorkspaceId,
    /// A server admin.
    root: Client,
    /// A member through the members team.
    alice: Client,
    alice_id: String,
    /// Signed in, but a member of nothing.
    mallory: Client,
    deliveries: u32,
    _stop: DropGuard,
}

fn param(u: &Url, k: &str) -> Option<String> {
    u.query_pairs()
        .find(|(n, _)| n == k)
        .map(|(_, v)| v.into_owned())
}

fn location(r: &reqwest::Response) -> Url {
    let l = r.headers()["location"].to_str().unwrap();
    Url::parse(l).unwrap()
}

impl Env {
    /// A served API, a Project with Todo, In Progress and Done and two issues on it, and a
    /// workspace created through the API whose members team is `eng`.
    async fn new(pool: PgPool) -> Self {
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

        let config = SyncConfig::new(fake::APP_ID, "unused".into(), "unused".into());
        let sync = SyncEngine::new(pool.clone(), gh.client(), FakeGitHub::secret(), config);
        let mut config = AuthConfig::new(
            "https://circular.test".parse().unwrap(),
            "Iv1.test",
            "unused".into(),
            "unused".into(),
            "unused".into(),
        );
        config.oauth_url = gh.url();
        config.admins = vec!["root".into()];
        let oauth = OAuthApp::new("Iv1.test", Secret::new("shh"), gh.url()).unwrap();
        let auth = Auth::new(
            pool.clone(),
            gh.client(),
            oauth,
            SessionKey::generate(),
            DataKey::generate(),
            config,
        );
        let hub = Hub::new(pool.clone()).with_heartbeat(Duration::from_millis(300));
        let state = AppState::new(pool.clone(), auth, sync.clone()).with_hub(hub.clone());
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
                project: find,
                mapping: c.mapping,
                statuses: c.statuses,
                default_done: c.default_done,
                estimate_scale: EstimateScale::default(),
                auto_add_repos: Vec::new(),
            })
            .await
            .unwrap();
        let ws = created.id;
        let mut env = Self {
            alice: root.clone(),
            mallory: root.clone(),
            gh,
            sync,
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
        env
    }

    async fn wait_for(&self, f: impl AsyncFn(&Self) -> bool) {
        let deadline = tokio::time::Instant::now() + WAIT;
        while !f(self).await {
            assert!(tokio::time::Instant::now() < deadline, "timed out waiting");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Waits for a new workspace's background bootstrap to finish, so the test's own drains
    /// don't race it.
    async fn bootstrapped(&self, ws: &WorkspaceId) {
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
    }

    async fn count(&self, ty: &str) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM objects WHERE type = $1::object_type")
            .bind(ty)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    async fn deliver(&mut self, event: &str, mut payload: Value) {
        self.deliveries += 1;
        payload["installation"] = json!({"id": fake::INSTALLATION});
        if payload.get("sender").is_none() {
            payload["sender"] = json!({"node_id": "U_sender", "login": "sender"});
        }
        let (headers, body) = FakeGitHub::delivery(&format!("d-{}", self.deliveries), event, &payload);
        let status = self.sync.receive(&headers, &body).await;
        assert_eq!(status, http::StatusCode::ACCEPTED);
        self.sync.drain().await.unwrap();
    }

    async fn edit_issue(&mut self, issue: &str) {
        self.deliver("issues", json!({"action": "edited", "issue": {"node_id": issue}}))
            .await;
    }

    async fn item_event(&mut self, action: &str, item: &str) {
        let project = self.project.clone();
        self.deliver(
            "projects_v2_item",
            json!({"action": action, "projects_v2_item": {
                "node_id": item, "project_node_id": project, "content_type": "Issue"}}),
        )
        .await;
    }

    async fn replica(&self, c: &Client) -> Replica {
        Replica::load(c.snapshot(&self.ws).await.unwrap()).unwrap()
    }
}

/// Signs `user` in over HTTP: login 302, callback 302 with a code, exchange.
async fn sign_in(gh: &FakeGitHub, base: &Url, user: &str) -> Client {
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
    assert!(back.as_str().starts_with("https://circular.test/board?code="), "{back}");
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
async fn frames_until(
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
                    if !matches!(f, WatchFrame::Heartbeat { .. } | WatchFrame::CaughtUp { .. }) {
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

fn caught_up(f: &WatchFrame) -> bool {
    matches!(f, WatchFrame::CaughtUp { .. })
}

fn heartbeat(f: &WatchFrame) -> bool {
    matches!(f, WatchFrame::Heartbeat { .. })
}

fn issue_event(f: &WatchFrame, id: &str) -> bool {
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

#[sqlx::test(migrations = false)]
async fn db_api_signin_and_me(pool: PgPool) -> R {
    let env = Env::new(pool).await;
    let me = env.alice.me().await?;
    assert_eq!(me.login, "alice");
    assert!(!me.server_admin);
    assert_eq!(me.workspaces.len(), 1);
    assert_eq!(me.workspaces[0].role, Role::Member);
    let root = env.root.me().await?;
    assert!(root.server_admin);
    assert_eq!(root.workspaces[0].role, Role::Admin);

    let sessions = env.alice.sessions().await?;
    assert_eq!(sessions.len(), 1);
    assert!(sessions[0].current);
    env.alice.sign_out().await?;
    let e = env.alice.me().await.unwrap_err();
    assert!(e.is(Code::SessionEnded) || e.is(Code::Unauthenticated), "{e}");
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_setup(pool: PgPool) -> R {
    let env = Env::new(pool).await;
    // The candidate maps Status by name and lists what's missing.
    let c = env
        .root
        .find_project(&FindProject {
            owner: ORG.into(),
            number: 1,
        })
        .await?;
    assert_eq!(c.mapping.status.as_ref().map(FieldId::as_str), Some(env.gh.field(&env.project, "Status").as_str()));
    assert_eq!(c.statuses.len(), 3);
    assert!(c.default_done.is_some());
    assert!(!c.missing.is_empty());
    let e = env
        .root
        .find_project(&FindProject {
            owner: ORG.into(),
            number: 9,
        })
        .await
        .unwrap_err();
    assert!(e.is(Code::ProjectNotFound), "{e}");
    let e = env
        .root
        .find_project(&FindProject {
            owner: "nobody".into(),
            number: 1,
        })
        .await
        .unwrap_err();
    assert!(e.is(Code::AppNotInstalled), "{e}");

    // One workspace per Project.
    let e = env
        .root
        .create_workspace(&CreateWorkspace {
            name: "Again".into(),
            project: FindProject {
                owner: ORG.into(),
                number: 1,
            },
            mapping: c.mapping.clone(),
            statuses: Vec::new(),
            default_done: None,
            estimate_scale: EstimateScale::default(),
            auto_add_repos: Vec::new(),
        })
        .await
        .unwrap_err();
    assert!(e.is(Code::BadRequest), "{e}");

    // Members can't create or configure.
    let e = env.alice.find_project(&FindProject { owner: ORG.into(), number: 1 }).await.unwrap_err();
    assert!(e.is(Code::Forbidden), "{e}");
    let rename = UpdateWorkspace {
        name: Some("Renamed".into()),
        ..UpdateWorkspace::default()
    };
    let e = env.alice.update_workspace(&env.ws, &rename).await.unwrap_err();
    assert!(e.is(Code::Forbidden), "{e}");

    // A bad mapping is refused.
    let mut bad = c.mapping.clone();
    bad.estimate = bad.status.clone();
    let e = env
        .root
        .update_workspace(
            &env.ws,
            &UpdateWorkspace {
                mapping: Some(bad),
                ..UpdateWorkspace::default()
            },
        )
        .await
        .unwrap_err();
    assert!(e.is(Code::MappingInvalid), "{e}");

    // Mapping a new Priority field re-reads item values.
    let priority = env.gh.add_select_field(&env.project, "Priority", &["Urgent", "High", "Medium", "Low"]);
    let high = env.gh.option(&env.project, "Priority", "High");
    env.gh.set_select(&env.i1.1, &priority, &high);
    let c = env.root.find_project(&FindProject { owner: ORG.into(), number: 1 }).await?;
    let p = c.mapping.priority.clone().expect("priority guessed");
    assert_eq!(p.options.len(), 4);
    let ws = env
        .root
        .update_workspace(
            &env.ws,
            &UpdateWorkspace {
                name: Some("Renamed".into()),
                mapping: Some(c.mapping),
                ..UpdateWorkspace::default()
            },
        )
        .await?;
    assert_eq!(ws.spec.name, "Renamed");
    env.wait_for(async |e| {
        let r = e.replica(&e.root).await;
        r.items
            .get(&ProjectItemId::from(e.i1.1.clone()))
            .is_some_and(|i| i.spec.priority == Some(Priority::High))
    })
    .await;
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_snapshot(pool: PgPool) -> R {
    let mut env = Env::new(pool).await;
    // Labels, users and a milestone on i1.
    let bug = env.gh.add_label(&env.repo, "bug", "ff0000");
    let ms = env.gh.add_milestone(&env.repo, 1, "v1");
    let bob = env.gh.add_user("bob");
    env.gh.set_people_and_labels(&env.i1.0, Some(&bob), &[&env.alice_id], &[&bug], Some(&ms));
    let i1 = env.i1.0.clone();
    env.edit_issue(&i1).await;

    // A second workspace shares i1 and has i3 of its own.
    let p2 = env.gh.add_project(ORG, 2, "Other", &["Todo"]);
    env.gh.add_item(&p2, Content::Issue(env.i1.0.clone()));
    let i3 = env.gh.add_issue(&env.repo, 3, "Third", "Body");
    env.gh.add_item(&p2, Content::Issue(i3.clone()));
    let c = env.root.find_project(&FindProject { owner: ORG.into(), number: 2 }).await?;
    let ws2 = env
        .root
        .create_workspace(&CreateWorkspace {
            name: "Other".into(),
            project: FindProject { owner: ORG.into(), number: 2 },
            mapping: c.mapping,
            statuses: c.statuses,
            default_done: c.default_done,
            estimate_scale: EstimateScale::default(),
            auto_add_repos: Vec::new(),
        })
        .await?
        .id;
    env.bootstrapped(&ws2).await;

    let lines = env.alice.snapshot(&env.ws).await?;
    let SnapshotLine::Header { version, workspace } = &lines[0] else {
        panic!("no header")
    };
    assert_eq!(workspace, &env.ws);
    assert!(*version > 0);
    let r = Replica::load(lines)?;
    let ids = |t: &[String]| t.iter().cloned().collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        r.issues.keys().map(|i| i.as_str().to_owned()).collect::<std::collections::BTreeSet<_>>(),
        ids(&[env.i1.0.clone(), env.i2.0.clone()])
    );
    assert_eq!(r.items.len(), 2);
    assert_eq!(r.repos.len(), 1);
    assert_eq!(r.labels.len(), 1);
    assert_eq!(r.milestones.len(), 1);
    // bob (author), alice (assignee and member).
    let users: Vec<_> = r.users.values().map(|u| u.spec.login.clone()).collect();
    assert!(users.contains(&"bob".to_owned()) && users.contains(&"alice".to_owned()), "{users:?}");
    assert!(r.members.values().all(|m| m.spec.workspace == env.ws));
    assert!(r.issues.values().all(|i| i.version > 0));

    // The shared issue is in both; i3 only in the second.
    let r2 = env.replica_of(&env.root, &ws2).await;
    assert!(r2.issues.contains_key(&IssueId::from(env.i1.0.clone())));
    assert!(r2.issues.contains_key(&IssueId::from(i3.clone())));
    assert!(!r.issues.contains_key(&IssueId::from(i3)));

    // A body comes from the issue route, not the snapshot.
    let full = env.alice.issue(&env.ws, &IssueId::from(env.i1.0.clone())).await?;
    assert_eq!(full.spec.prose, "Body");
    let e = env.alice.issue(&env.ws, &IssueId::from("I_nope".to_owned())).await.unwrap_err();
    assert!(e.is(Code::NotFound), "{e}");
    let history = env.alice.history(&env.ws, &IssueId::from(env.i1.0.clone()), None, None).await?;
    assert!(!history.is_empty());
    Ok(())
}

impl Env {
    async fn replica_of(&self, c: &Client, ws: &WorkspaceId) -> Replica {
        Replica::load(c.snapshot(ws).await.unwrap()).unwrap()
    }
}

#[sqlx::test(migrations = false)]
async fn db_api_watch(pool: PgPool) -> R {
    let mut env = Env::new(pool).await;
    let mut r = env.replica(&env.alice).await;
    let version = r.version;

    // A change made after the snapshot arrives, as backlog or live depending on how far the
    // hub's head had got when the watch started.
    let (i1, i2) = (env.i1.0.clone(), env.i2.0.clone());
    env.gh.edit_issue(&i1, "First, edited", "New body");
    env.edit_issue(&i1).await;
    let mut w = env.alice.watch(&env.ws, Some(version));
    let frames = frames_until(&mut w, |f| issue_event(f, &i1)).await;
    for f in &frames {
        r.apply(f);
    }
    let head = &r.issues[&IssueId::from(i1.clone())];
    assert_eq!(head.spec.title, "First, edited");
    // Re-applying is a no-op: duplicates drop by version.
    for f in &frames {
        assert!(!r.apply(f));
    }

    // Live: a new label arrives as a fill before the issue that uses it.
    let bug = env.gh.add_label(&env.repo, "bug", "ff0000");
    env.gh.set_people_and_labels(&i2, None, &[], &[&bug], None);
    env.edit_issue(&i2).await;
    let frames = frames_until(&mut w, |f| issue_event(f, &i2)).await;
    let fill = frames
        .iter()
        .position(|f| matches!(f, WatchFrame::Fill { object: SnapshotLine::Label(l) } if l.id.as_str() == bug))
        .unwrap_or_else(|| panic!("no label fill: {frames:#?}"));
    assert!(fill < frames.len() - 1);
    for f in &frames {
        r.apply(f);
    }
    assert!(r.labels.contains_key(&LabelId::from(bug.clone())));

    // An open issue gets its body and comments; a closed one doesn't.
    w.open(IssueId::from(i1.clone())).await?;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let c = env.gh.add_comment(&i1, Some(&env.alice_id), "Hello");
    env.deliver("issue_comment", json!({"action": "created", "issue": {"node_id": i1}, "comment": {"node_id": c}}))
        .await;
    let c2 = env.gh.add_comment(&i2, Some(&env.alice_id), "Elsewhere");
    env.deliver("issue_comment", json!({"action": "created", "issue": {"node_id": i2}, "comment": {"node_id": c2}}))
        .await;
    let frames = frames_until(&mut w, |f| issue_event(f, &i2)).await;
    let comments: Vec<_> = frames
        .iter()
        .filter_map(|f| match f {
            WatchFrame::Event { event: AnyEvent::Comment(e) } => Some(e.id().as_str().to_owned()),
            _ => None,
        })
        .collect();
    assert_eq!(comments, vec![c.clone()]);
    assert!(frames.iter().any(|f| matches!(f, WatchFrame::Event { event: AnyEvent::IssueFull(e) } if e.id().as_str() == i1)));
    assert!(frames.iter().any(|f| matches!(f, WatchFrame::Event { event: AnyEvent::Issue(e) } if e.id().as_str() == i2)));
    for f in &frames {
        r.apply(f);
    }
    assert_eq!(r.comments_on(&IssueId::from(i1.clone())).len(), 1);
    assert_eq!(r.bodies[&IssueId::from(i1.clone())].1, "New body");

    // An item delete takes the issue out of the replica.
    let it2 = env.i2.1.clone();
    env.gh.delete_item(&it2);
    env.item_event("deleted", &it2).await;
    let frames = frames_until(&mut w, |f| {
        matches!(f, WatchFrame::Event { event: AnyEvent::ProjectItem(Event::Delete { .. }) })
    })
    .await;
    for f in &frames {
        r.apply(f);
    }
    assert!(!r.issues.contains_key(&IssueId::from(i2.clone())));
    // Its issue's later changes aren't delivered.
    env.gh.edit_issue(&i2, "Gone", "x");
    env.edit_issue(&i2).await;
    env.gh.edit_issue(&i1, "Still here", "x");
    env.edit_issue(&i1).await;
    let frames = frames_until(&mut w, |f| issue_event(f, &i1)).await;
    assert!(!frames.iter().any(|f| issue_event(f, &i2)), "{frames:#?}");

    // The replica now matches a fresh snapshot, objects and versions alike.
    for f in &frames {
        r.apply(f);
    }
    frames_until(&mut w, heartbeat).await;
    let fresh = env.replica(&env.alice).await;
    assert_eq!(r.items, fresh.items);
    assert_eq!(r.issues, fresh.issues);
    assert_eq!(r.members, fresh.members);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_watch_resume_after_snapshot(pool: PgPool) -> R {
    let mut env = Env::new(pool).await;
    let mut r = env.replica(&env.alice).await;
    // Changes after the snapshot, with no watch running.
    let i1 = env.i1.0.clone();
    for n in 0..3 {
        env.gh.edit_issue(&i1, &format!("Edit {n}"), "Body");
        env.edit_issue(&i1).await;
    }
    let mut w = env.alice.watch(&env.ws, Some(r.version));
    let frames = frames_until(&mut w, caught_up).await;
    let seqs: Vec<i64> = frames
        .iter()
        .filter_map(|f| match f {
            WatchFrame::Event { event } => Some(event.seq()),
            _ => None,
        })
        .collect();
    assert!(seqs.windows(2).all(|w| w[0] < w[1]), "{seqs:?}");
    assert!(seqs.iter().all(|s| *s > r.version));
    for f in &frames {
        r.apply(f);
    }
    assert_eq!(r.issues[&IssueId::from(i1)].spec.title, "Edit 2");
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_horizon(pool: PgPool) -> R {
    let env = Env::new(pool).await;
    let mut w = env.root.watch(&env.ws, None);
    frames_until(&mut w, caught_up).await;
    let member = |login: &str| {
        Member::new(
            env.ws.clone(),
            UserId::from(format!("U_{login}")),
            MemberSources {
                invited: Some(Role::Member),
                ..MemberSources::default()
            },
        )
        .unwrap()
    };
    let by = Provenance::new(FieldSource::Circular);
    // A takes the lower seq and stays open while B commits.
    let mut a = Tx::begin(&env.pool).await?;
    let ma = a.insert(MemberId::from_ulid(ulid::Ulid::new()), &member("a"), &by).await?;
    let mut b = Tx::begin(&env.pool).await?;
    let mb = b.insert(MemberId::from_ulid(ulid::Ulid::new()), &member("b"), &by).await?;
    assert!(ma.version < mb.version);
    b.commit().await?;
    // B is held back behind A: only heartbeats arrive.
    let ours = |f: &WatchFrame| match f {
        WatchFrame::Event {
            event: AnyEvent::Member(e),
        } => *e.id() == ma.id || *e.id() == mb.id,
        _ => false,
    };
    let held = frames_until(&mut w, heartbeat).await;
    let held = [held, frames_until(&mut w, heartbeat).await].concat();
    assert!(!held.iter().any(ours), "{held:#?}");
    a.commit().await?;
    let mut got = Vec::new();
    while got.len() < 2 {
        for f in frames_until(&mut w, |f| matches!(f, WatchFrame::Event { .. })).await {
            if ours(&f)
                && let WatchFrame::Event { event: AnyEvent::Member(e) } = f
            {
                got.push(e.seq());
            }
        }
    }
    assert_eq!(got, vec![ma.version, mb.version]);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_access(pool: PgPool) -> R {
    let mut env = Env::new(pool).await;
    // Without a token every route is 401.
    let anon = Client::new(env.base.clone());
    let i = IssueId::from(env.i1.0.clone());
    let errs = vec![
        anon.me().await.map(drop).unwrap_err(),
        anon.sessions().await.map(drop).unwrap_err(),
        anon.workspace(&env.ws).await.map(drop).unwrap_err(),
        anon.snapshot(&env.ws).await.map(drop).unwrap_err(),
        anon.issue(&env.ws, &i).await.map(drop).unwrap_err(),
        anon.comments(&env.ws, &i).await.map(drop).unwrap_err(),
        anon.history(&env.ws, &i, None, None).await.map(drop).unwrap_err(),
        anon.find_project(&FindProject { owner: ORG.into(), number: 1 }).await.map(drop).unwrap_err(),
        anon.delete_workspace(&env.ws).await.unwrap_err(),
    ];
    for e in errs {
        assert!(matches!(e, Error::Api { status: 401, .. }), "{e}");
    }
    // A non-member is 403 on every workspace route.
    let m = &env.mallory;
    let errs = vec![
        m.workspace(&env.ws).await.map(drop).unwrap_err(),
        m.snapshot(&env.ws).await.map(drop).unwrap_err(),
        m.issue(&env.ws, &i).await.map(drop).unwrap_err(),
        m.comments(&env.ws, &i).await.map(drop).unwrap_err(),
        m.history(&env.ws, &i, None, None).await.map(drop).unwrap_err(),
        m.invite(&env.ws, &Invite { login: "x".into(), role: Role::Member }).await.map(drop).unwrap_err(),
        m.delete_workspace(&env.ws).await.unwrap_err(),
        m.set_teams(&env.ws, &SetTeams::default()).await.unwrap_err(),
    ];
    for e in errs {
        assert!(matches!(e, Error::Api { status: 403, .. }), "{e}");
    }
    let mut w = env.mallory.watch(&env.ws, None);
    let e = w.next().await.unwrap().unwrap_err();
    assert!(e.is(Code::Forbidden), "{e}");

    // Leaving the members team ends alice's stream with CIR-2003.
    let mut w = env.alice.watch(&env.ws, None);
    frames_until(&mut w, caught_up).await;
    env.gh.remove_team_member(&env.members_team, &env.alice_id);
    let (team, alice) = (env.members_team.clone(), env.alice_id.clone());
    env.deliver(
        "membership",
        json!({"action": "removed", "scope": "team", "team": {"node_id": team}, "member": {"node_id": alice}}),
    )
    .await;
    let end = tokio::time::timeout(WAIT, async {
        loop {
            match w.next().await {
                Some(Ok(_)) => {}
                Some(Err(e)) => return e,
                None => panic!("ended without an error"),
            }
        }
    })
    .await?;
    assert!(end.is(Code::Forbidden), "{end}");
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_retention(pool: PgPool) -> R {
    let mut env = Env::new(pool).await;
    let r = env.replica(&env.alice).await;
    let i1 = env.i1.0.clone();
    env.gh.edit_issue(&i1, "Edited", "Body");
    env.edit_issue(&i1).await;
    sqlx::query("UPDATE events SET created_at = now() - interval '30 days'")
        .execute(&env.pool)
        .await?;
    assert!(prune_events(&env.pool, 7).await? > 0);
    let mut w = env.alice.watch(&env.ws, Some(r.version));
    match w.next().await.unwrap()? {
        WatchEvent::Resync { oldest_seq } => assert!(oldest_seq > r.version),
        other => panic!("expected resync, got {other:?}"),
    }
    assert!(w.next().await.is_none());

    // A fresh snapshot resumes fine.
    let fresh = env.replica(&env.alice).await;
    let mut w = env.alice.watch(&env.ws, Some(fresh.version));
    frames_until(&mut w, caught_up).await;
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_errors(pool: PgPool) -> R {
    let env = Env::new(pool).await;
    let http = reqwest::Client::new();
    // Unknown routes, bad ids and bad bodies are ApiErrors whose status matches the code.
    let cases = [
        (http.get(env.base.join("api/v1/nope")?), 404),
        (http.get(env.base.join("nope")?), 404),
        (http.post(env.base.join("auth/exchange")?).body("{"), 400),
        (http.get(env.base.join("auth/github/login?return_to=//evil")?), 400),
    ];
    for (req, status) in cases {
        let r = req.send().await?;
        assert_eq!(r.status().as_u16(), status);
        let e: circular_types::api::ApiError = r.json().await?;
        assert_eq!(e.typed_code().http_status(), status, "{e}");
    }
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_delete_workspace(pool: PgPool) -> R {
    let env = Env::new(pool).await;
    let mut w = env.alice.watch(&env.ws, None);
    frames_until(&mut w, caught_up).await;
    env.root.delete_workspace(&env.ws).await?;
    let end = tokio::time::timeout(WAIT, async {
        loop {
            match w.next().await {
                Some(Ok(_)) => {}
                Some(Err(e)) => return e,
                None => panic!("ended without an error"),
            }
        }
    })
    .await?;
    assert!(end.is(Code::NotFound) || end.is(Code::Forbidden), "{end}");
    assert_eq!(env.count("project_item").await, 0);
    assert_eq!(env.count("workspace").await, 0);
    Ok(())
}
