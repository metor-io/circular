//! Sign-in, sessions, membership and user tokens against the fake GitHub (plan 03 §8). Each
//! test runs in its own database.

use circular_auth::{DataKey, Operation, Pkce, Resource, SessionKey};
use circular_github::fake::{self, FakeGitHub};
use circular_github::{OAuthApp, Secret};
use circular_server::auth::{Auth, AuthConfig, Principal};
use circular_server::db::{Tx, migrate};
use circular_server::error::ServerError;
use circular_server::sync::{SyncConfig, SyncEngine};
use circular_types::*;
use serde_json::{Value, json};
use sqlx::PgPool;
use url::Url;

type R = Result<(), Box<dyn std::error::Error + Send + Sync>>;

const ORG: &str = "metor-io";

struct Env {
    gh: FakeGitHub,
    sync: SyncEngine,
    auth: Auth,
    pool: PgPool,
    ws: WorkspaceId,
    members_team: String,
    admins_team: String,
    deliveries: u32,
}

/// What a sign-in came back with.
enum SignIn {
    Token(String),
    Refused(Url),
}

impl SignIn {
    fn token(self) -> String {
        match self {
            Self::Token(t) => t,
            Self::Refused(u) => panic!("refused: {u}"),
        }
    }
}

fn param(u: &Url, k: &str) -> Option<String> {
    u.query_pairs()
        .find(|(n, _)| n == k)
        .map(|(_, v)| v.into_owned())
}

impl Env {
    /// A workspace whose members team is `eng` and admins team `leads`, both synced, and an
    /// `Auth` whose only configured admin is `root`.
    async fn new(pool: PgPool) -> Self {
        migrate(&pool).await.unwrap();
        let gh = FakeGitHub::start().await;
        let project = gh.add_project(ORG, 1, "Roadmap", &["Todo", "Done"]);
        let members_team = gh.add_team(ORG, "eng");
        let admins_team = gh.add_team(ORG, "leads");
        let ws = WorkspaceId::from_ulid(ulid::Ulid::new());
        let spec = Workspace {
            name: "Metor".into(),
            slug: Default::default(),
            former_slugs: Vec::new(),
            project: ProjectRef {
                id: ProjectId::from(project.clone()),
                owner: ORG.into(),
                number: 1,
                title: "Roadmap".into(),
            },
            installation_id: fake::INSTALLATION,
            mapping: FieldMapping::default(),
            statuses: Vec::new(),
            default_done: None,
            iterations: Vec::new(),
            estimate_scale: EstimateScale::default(),
            auto_add_repos: Vec::new(),
            access: Access::default(),
            issue_fields: Default::default(),
            docs: None,
            reviews: None,
        };
        let mut tx = Tx::begin(&pool).await.unwrap();
        tx.insert(ws.clone(), &spec, &Provenance::new(FieldSource::Circular))
            .await
            .unwrap();
        tx.commit().await.unwrap();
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
        config.admins = vec!["Root".into()];
        let oauth = OAuthApp::new("Iv1.test", Secret::new("shh"), gh.url()).unwrap();
        let auth = Auth::new(
            pool.clone(),
            gh.client(),
            oauth,
            SessionKey::generate(),
            DataKey::generate(),
            config,
        );
        let env = Self {
            gh,
            sync,
            auth,
            pool,
            ws,
            members_team,
            admins_team,
            deliveries: 0,
        };
        let root = UserId::from("U_root".to_owned());
        env.auth
            .set_teams(&env.ws, Some("eng"), Some("leads"), &root)
            .await
            .unwrap();
        env.sync.drain().await.unwrap();
        env
    }

    /// Runs the whole flow for `user` (a fake user id) back to `return_to`.
    async fn sign_in(&self, user: &str, return_to: &str) -> Result<SignIn, ServerError> {
        let pkce = Pkce::default();
        let url = self.auth.begin(return_to, &pkce.challenge()).await?;
        let state = param(&url, "state").unwrap();
        let code = self.gh.authorize(user, &url);
        let back = self.auth.callback(&state, Some(&code)).await?;
        match param(&back, "code") {
            Some(code) => Ok(SignIn::Token(
                self.auth.exchange(&code, &pkce.verifier).await?,
            )),
            None => Ok(SignIn::Refused(back)),
        }
    }

    async fn deliver(&mut self, event: &str, mut payload: Value) {
        self.deliveries += 1;
        payload["installation"] = json!({"id": fake::INSTALLATION});
        if payload.get("sender").is_none() {
            payload["sender"] = json!({"node_id": "U_sender", "login": "sender"});
        }
        let id = format!("delivery-{}", self.deliveries);
        let (headers, body) = FakeGitHub::delivery(&id, event, &payload);
        assert_eq!(
            self.sync.receive(&headers, &body).await,
            http::StatusCode::ACCEPTED
        );
        self.sync.drain().await.unwrap();
    }

    async fn count(&self, ty: &str) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM objects WHERE type = $1::object_type")
            .bind(ty)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    async fn member(&self, user: &str) -> Option<Member> {
        sqlx::query_scalar::<_, Value>(
            "SELECT payload FROM objects WHERE type = 'member' AND payload->>'user' = $1",
        )
        .bind(user)
        .fetch_optional(&self.pool)
        .await
        .unwrap()
        .map(|v| serde_json::from_value(v).unwrap())
    }

    fn can(&self, p: &Principal, op: Operation) -> bool {
        match self
            .auth
            .authorize(p, op, Resource::Workspace, Some(&self.ws))
        {
            Ok(()) => true,
            Err(ServerError::Auth(circular_auth::AuthError::Forbidden { .. })) => false,
            Err(e) => panic!("{e}"),
        }
    }

    /// Sets a session's timestamps directly, as if time had passed.
    async fn age_session(&self, id: &SessionId, field: &str, to: chrono::DateTime<chrono::Utc>) {
        sqlx::query(
            "UPDATE objects SET payload = jsonb_set(payload, ARRAY[$2], to_jsonb($3::text))
             WHERE id = $1",
        )
        .bind(id.as_str())
        .bind(field)
        .bind(to.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        .execute(&self.pool)
        .await
        .unwrap();
        self.auth.clear_cache();
    }
}

#[sqlx::test(migrations = false)]
async fn db_auth_web_signin(pool: PgPool) -> R {
    let env = Env::new(pool).await;
    let alice = env.gh.add_user("alice");
    env.gh.add_team_member(&env.members_team, &alice);

    let pkce = Pkce::default();
    let url = env.auth.begin("/board", &pkce.challenge()).await?;
    assert!(
        url.as_str()
            .starts_with(&format!("{}login/oauth/authorize?", env.gh.url()))
    );
    assert_eq!(
        param(&url, "redirect_uri").as_deref(),
        Some("https://circular.test/auth/github/callback")
    );
    let code = env.gh.authorize(&alice, &url);
    let back = env
        .auth
        .callback(&param(&url, "state").unwrap(), Some(&code))
        .await?;
    assert!(
        back.as_str()
            .starts_with("https://circular.test/board?code="),
        "{back}"
    );
    let token = env
        .auth
        .exchange(&param(&back, "code").unwrap(), &pkce.verifier)
        .await?;

    let p = env.auth.authenticate(&token).await?;
    assert_eq!(p.user.as_str(), alice);
    assert_eq!(p.login, "alice");
    assert!(!p.server_admin);
    assert_eq!(p.roles, [(env.ws.clone(), Role::Member)]);
    assert!(env.can(&p, Operation::Write));
    assert!(!env.can(&p, Operation::Configure));
    let session: Session = serde_json::from_value(
        sqlx::query_scalar("SELECT payload FROM objects WHERE id = $1")
            .bind(p.session.as_str())
            .fetch_one(&env.pool)
            .await?,
    )?;
    assert_eq!(session.client, ClientKind::Web);

    // The user token is stored sealed: the raw token appears nowhere.
    let raw = env.auth.user_token(&p.user).await?;
    assert!(env.gh.token_is_live(raw.expose()));
    for sql in [
        "SELECT count(*) FROM objects WHERE payload::text LIKE '%' || $1 || '%'",
        "SELECT count(*) FROM events WHERE payload::text LIKE '%' || $1 || '%'",
        "SELECT count(*) FROM field_events WHERE coalesce(old::text, '') || coalesce(new::text, '') LIKE '%' || $1 || '%'",
    ] {
        let n: i64 = sqlx::query_scalar(sql)
            .bind(raw.expose())
            .fetch_one(&env.pool)
            .await?;
        assert_eq!(n, 0, "{sql}");
    }
    assert_eq!(env.count("user_token").await, 1);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_auth_loopback(pool: PgPool) -> R {
    let env = Env::new(pool).await;
    let alice = env.gh.add_user("alice");
    env.gh.add_team_member(&env.members_team, &alice);

    let pkce = Pkce::default();
    let url = env
        .auth
        .begin("http://127.0.0.1:5123/done", &pkce.challenge())
        .await?;
    let code = env.gh.authorize(&alice, &url);
    let back = env
        .auth
        .callback(&param(&url, "state").unwrap(), Some(&code))
        .await?;
    assert_eq!(
        (back.host_str(), back.port()),
        (Some("127.0.0.1"), Some(5123))
    );
    let one_time = param(&back, "code").unwrap();
    // A wrong verifier fails and burns the code.
    let wrong = Pkce::default();
    assert!(matches!(
        env.auth.exchange(&one_time, &wrong.verifier).await,
        Err(ServerError::SigninExpired)
    ));
    assert!(matches!(
        env.auth.exchange(&one_time, &pkce.verifier).await,
        Err(ServerError::SigninExpired)
    ));

    // A clean run works once.
    let token = env.sign_in(&alice, "http://[::1]:5123/").await?.token();
    let p = env.auth.authenticate(&token).await?;
    let sessions = env.auth.sessions(&p.user).await?;
    assert_eq!(sessions.len(), 2);
    assert!(sessions.iter().all(|s| s.spec.client == ClientKind::Native));
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_auth_replay(pool: PgPool) -> R {
    let env = Env::new(pool).await;
    let alice = env.gh.add_user("alice");
    env.gh.add_team_member(&env.members_team, &alice);

    let pkce = Pkce::default();
    let url = env.auth.begin("/", &pkce.challenge()).await?;
    let state = param(&url, "state").unwrap();
    let back = env
        .auth
        .callback(&state, Some(&env.gh.authorize(&alice, &url)))
        .await?;
    let code = param(&back, "code").unwrap();
    // The state is spent.
    let again = env.gh.authorize(&alice, &url);
    assert!(matches!(
        env.auth.callback(&state, Some(&again)).await,
        Err(ServerError::SigninExpired)
    ));
    env.auth.exchange(&code, &pkce.verifier).await?;
    assert!(matches!(
        env.auth.exchange(&code, &pkce.verifier).await,
        Err(ServerError::SigninExpired)
    ));

    // An expired code, and an expired attempt.
    let url = env.auth.begin("/", &pkce.challenge()).await?;
    let back = env
        .auth
        .callback(
            &param(&url, "state").unwrap(),
            Some(&env.gh.authorize(&alice, &url)),
        )
        .await?;
    sqlx::query("UPDATE signin_codes SET expires_at = now() - interval '1 second'")
        .execute(&env.pool)
        .await?;
    assert!(matches!(
        env.auth
            .exchange(&param(&back, "code").unwrap(), &pkce.verifier)
            .await,
        Err(ServerError::SigninExpired)
    ));
    let url = env.auth.begin("/", &pkce.challenge()).await?;
    sqlx::query("UPDATE signin_attempts SET created_at = now() - interval '11 minutes'")
        .execute(&env.pool)
        .await?;
    assert!(matches!(
        env.auth
            .callback(
                &param(&url, "state").unwrap(),
                Some(&env.gh.authorize(&alice, &url))
            )
            .await,
        Err(ServerError::SigninExpired)
    ));
    // GitHub reporting a refusal goes back to the client.
    let url = env.auth.begin("/", &pkce.challenge()).await?;
    let back = env
        .auth
        .callback(&param(&url, "state").unwrap(), None)
        .await?;
    assert_eq!(param(&back, "error").as_deref(), Some("CIR-2005"));
    // Bad input to begin.
    assert!(matches!(
        env.auth
            .begin("https://evil.example/", &pkce.challenge())
            .await,
        Err(ServerError::ReturnToInvalid(_))
    ));
    assert!(env.auth.begin("/", "short").await.is_err());
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_auth_refused(pool: PgPool) -> R {
    let env = Env::new(pool).await;
    let bob = env.gh.add_user("bob");
    let before = (env.count("user").await, env.count("session").await);
    let SignIn::Refused(back) = env.sign_in(&bob, "/").await? else {
        panic!("bob got in");
    };
    assert_eq!(param(&back, "error").as_deref(), Some("CIR-2006"));
    assert!(param(&back, "message").unwrap().contains("bob"));
    assert_eq!(
        (env.count("user").await, env.count("session").await),
        before
    );
    assert_eq!(env.count("user_token").await, 0);
    assert_eq!(env.count("member").await, 0);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_auth_admin_bootstrap(pool: PgPool) -> R {
    let env = Env::new(pool).await;
    let root = env.gh.add_user("root");
    let p = env
        .auth
        .authenticate(&env.sign_in(&root, "/").await?.token())
        .await?;
    assert!(p.server_admin);
    assert!(p.roles.is_empty());
    env.auth
        .authorize(&p, Operation::Configure, Resource::Server, None)?;
    assert!(env.can(&p, Operation::Configure));
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_auth_teams(pool: PgPool) -> R {
    let mut env = Env::new(pool).await;
    let alice = env.gh.add_user("alice");
    let carol = env.gh.add_user("carol");
    let dave = env.gh.add_user("dave");
    let erin = env.gh.add_user("erin");
    for u in [&alice, &carol, &dave, &erin] {
        env.gh.add_team_member(&env.members_team, u);
    }
    env.gh.add_team_member(&env.admins_team, &carol);

    // Sign-in grants the team's role, and the admins team wins.
    let pa = env
        .auth
        .authenticate(&env.sign_in(&alice, "/").await?.token())
        .await?;
    assert_eq!(pa.roles, [(env.ws.clone(), Role::Member)]);
    let pc = env
        .auth
        .authenticate(&env.sign_in(&carol, "/").await?.token())
        .await?;
    assert_eq!(pc.roles, [(env.ws.clone(), Role::Admin)]);
    assert!(env.can(&pc, Operation::Configure));
    let m = env.member(&carol).await.unwrap();
    assert!(m.sources.members_team && m.sources.admins_team);

    // An invite outlives the team.
    let root = UserId::from("U_root".to_owned());
    env.auth
        .invite(&env.ws, "erin", Role::Member, &root)
        .await?;
    assert_eq!(
        env.member(&erin).await.unwrap().sources.invited,
        Some(Role::Member)
    );

    // A webhook removal takes effect at the next request.
    let token = env.sign_in(&alice, "/").await?.token();
    env.gh.remove_team_member(&env.members_team, &alice);
    env.gh.remove_team_member(&env.members_team, &erin);
    let team = env.members_team.clone();
    env.deliver(
        "membership",
        json!({"action": "removed", "scope": "team", "team": {"node_id": team},
               "member": {"node_id": alice}}),
    )
    .await;
    assert!(env.member(&alice).await.is_none());
    let m = env.member(&erin).await.unwrap();
    assert_eq!((m.role, m.sources.members_team), (Role::Member, false));
    env.auth.clear_cache();
    let pa = env.auth.authenticate(&token).await?;
    assert!(!env.can(&pa, Operation::Read));

    // The hourly pass catches a removal whose webhook never came.
    env.gh.remove_team_member(&env.members_team, &dave);
    assert!(env.member(&dave).await.is_some());
    env.sync
        .incremental(&env.ws, FieldSource::Reconcile)
        .await?;
    env.sync.drain().await?;
    assert!(env.member(&dave).await.is_none());

    // Uninviting drops the last source.
    env.auth
        .uninvite(&env.ws, &UserId::from(erin.clone()), &root)
        .await?;
    assert!(env.member(&erin).await.is_none());

    // A deleted team reads as empty; the mapping stays.
    env.gh.delete_team(&env.admins_team);
    let admins = env.admins_team.clone();
    env.deliver(
        "team",
        json!({"action": "deleted", "team": {"node_id": admins}}),
    )
    .await;
    let m = env.member(&carol).await.unwrap();
    assert_eq!((m.role, m.sources.admins_team), (Role::Member, false));
    // Clearing the teams removes their sources from everyone.
    env.auth.set_teams(&env.ws, None, None, &root).await?;
    env.sync.drain().await?;
    assert_eq!(env.count("member").await, 0);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_auth_refresh(pool: PgPool) -> R {
    let env = Env::new(pool).await;
    let alice = env.gh.add_user("alice");
    env.gh.add_team_member(&env.members_team, &alice);
    let alice_id = UserId::from(alice.clone());

    // A token with a minute left is refreshed before use.
    env.gh.set_token_lifetime(Some(60));
    env.sign_in(&alice, "/").await?.token();
    env.gh.reset_calls();
    env.gh.set_token_lifetime(Some(8 * 3600));
    let (a, b) = tokio::join!(
        env.auth.user_token(&alice_id),
        env.auth.user_token(&alice_id)
    );
    let (a, b) = (a?, b?);
    assert_eq!(env.gh.calls("oauth:refresh"), 1);
    assert_eq!(a.expose(), b.expose());
    assert!(env.gh.token_is_live(a.expose()));
    // Fresh now: no further refresh.
    env.auth.user_token(&alice_id).await?;
    assert_eq!(env.gh.calls("oauth:refresh"), 1);

    // A refresh GitHub refuses ends the stored token.
    let carol = env.gh.add_user("carol");
    env.gh.add_team_member(&env.members_team, &carol);
    env.gh.set_token_lifetime(Some(60));
    env.sign_in(&carol, "/").await?.token();
    env.gh.revoke(&carol);
    assert!(matches!(
        env.auth.user_token(&UserId::from(carol)).await,
        Err(ServerError::UserTokenMissing { .. })
    ));
    assert_eq!(env.count("user_token").await, 1);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_auth_revoked(pool: PgPool) -> R {
    let mut env = Env::new(pool).await;
    let alice = env.gh.add_user("alice");
    env.gh.add_team_member(&env.members_team, &alice);
    let token = env.sign_in(&alice, "/").await?.token();
    env.sign_in(&alice, "/").await?.token();
    assert_eq!(env.count("session").await, 2);

    // Revocations carry no installation.
    env.deliveries += 1;
    let payload = json!({"action": "revoked", "sender": {"node_id": alice, "login": "alice"}});
    let (headers, body) = FakeGitHub::delivery("revoke-1", "github_app_authorization", &payload);
    env.sync.receive(&headers, &body).await;
    env.sync.drain().await?;
    assert_eq!(env.count("session").await, 0);
    assert_eq!(env.count("user_token").await, 0);
    env.auth.clear_cache();
    assert!(matches!(
        env.auth.authenticate(&token).await,
        Err(ServerError::SessionEnded)
    ));
    // Membership is GitHub's to say, so it stays.
    assert!(env.member(&alice).await.is_some());
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_auth_sessions(pool: PgPool) -> R {
    let env = Env::new(pool).await;
    let alice = env.gh.add_user("alice");
    env.gh.add_team_member(&env.members_team, &alice);
    let token = env.sign_in(&alice, "/").await?.token();
    let p = env.auth.authenticate(&token).await?;
    let read = async || -> Session {
        serde_json::from_value(
            sqlx::query_scalar("SELECT payload FROM objects WHERE id = $1")
                .bind(p.session.as_str())
                .fetch_one(&env.pool)
                .await
                .unwrap(),
        )
        .unwrap()
    };

    // Within the hour, use doesn't write; after it, the expiry slides.
    let first = read().await;
    env.auth.clear_cache();
    env.auth.authenticate(&token).await?;
    assert_eq!(read().await, first);
    let earlier = chrono::Utc::now() - chrono::TimeDelta::hours(2);
    env.age_session(&p.session, "last_seen_at", earlier).await;
    env.auth.authenticate(&token).await?;
    let slid = read().await;
    assert!(slid.expires_at > first.expires_at);
    assert!(slid.last_seen_at > earlier);

    // Past its expiry, the session has ended.
    env.age_session(
        &p.session,
        "expires_at",
        chrono::Utc::now() - chrono::TimeDelta::seconds(1),
    )
    .await;
    assert!(matches!(
        env.auth.authenticate(&token).await,
        Err(ServerError::SessionEnded)
    ));

    // Sign-out ends the session at once, through the cache.
    let token = env.sign_in(&alice, "/").await?.token();
    let p = env.auth.authenticate(&token).await?;
    env.auth.authenticate(&token).await?;
    env.auth.sign_out(&p).await?;
    assert!(matches!(
        env.auth.authenticate(&token).await,
        Err(ServerError::SessionEnded)
    ));
    // A token from another key is unauthenticated.
    let foreign = SessionKey::generate().mint(
        &circular_auth::SessionClaims {
            session: p.session.clone(),
            user: p.user.clone(),
        },
        std::time::SystemTime::now(),
    )?;
    assert!(matches!(
        env.auth.authenticate(&foreign).await,
        Err(ServerError::Auth(
            circular_auth::AuthError::Unauthenticated(_)
        ))
    ));
    Ok(())
}
