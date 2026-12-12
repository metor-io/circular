//! Token mode (D112) against the fake: no App, a server token for sync and system writes, user
//! tokens for edits, and polling. It serves the API, so it shares the serial `db_api_` group.

mod support;

use circular_github::TOKEN_INSTALLATION;
use circular_types::codes::Code;
use circular_types::*;
use sqlx::PgPool;
use support::*;

fn id<T: From<String>>(s: &str) -> T {
    T::from(s.to_owned())
}

async fn stored_title(env: &Env, issue: &str) -> String {
    sqlx::query_scalar("SELECT payload->>'title' FROM objects WHERE id = $1")
        .bind(issue)
        .fetch_one(&env.pool)
        .await
        .unwrap()
}

#[sqlx::test(migrations = false)]
async fn db_api_token_mode(pool: PgPool) -> R {
    // Setup, bootstrap, sign-in with team checks and invites all ran in token mode.
    let env = Env::with_token(pool).await;
    assert_eq!(env.gh.app_requests().await, 0, "token mode minted a JWT");
    let installation: i64 = sqlx::query_scalar(
        "SELECT (payload->>'installation_id')::bigint FROM objects WHERE id = $1",
    )
    .bind(env.ws.as_str())
    .fetch_one(&env.pool)
    .await?;
    assert_eq!(installation, TOKEN_INSTALLATION as i64);
    assert_eq!(env.alice.me().await?.workspaces.len(), 1);

    // A change made on GitHub arrives through the polling pass.
    let (i1, i2) = (env.i1.0.clone(), env.i2.0.clone());
    env.gh.edit_issue(&i2, "Polled", "Body");
    env.sync.incremental(&env.ws, FieldSource::Poll).await?;
    env.sync.drain().await?;
    assert_eq!(stored_title(&env, &i2).await, "Polled");

    // The repo picker lists the org's repos the token sees.
    let repos = env.alice.lookup_repos(&env.ws, "").await?;
    assert_eq!(repos.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["ci"]);

    // Users still write as themselves.
    let patch = IssuePatch {
        title: Some("Renamed".into()),
        ..IssuePatch::default()
    };
    let r = env.alice.edit_issue(&env.ws, &id(&i1), &patch).await?;
    assert_eq!(r.issue.spec.title, "Renamed");
    assert!(env.gh.writes().iter().all(|(_, actor)| *actor == env.alice_id));

    // A revoked server token fails with its own code, then pauses without calling GitHub.
    env.gh.reject_server_token(true);
    let e = env
        .sync
        .incremental(&env.ws, FieldSource::Poll)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Code::GithubTokenRejected, "{e}");
    let before = env.gh.server().received_requests().await.unwrap().len();
    let e = env
        .sync
        .incremental(&env.ws, FieldSource::Poll)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Code::GithubTokenRejected, "{e}");
    let after = env.gh.server().received_requests().await.unwrap().len();
    assert_eq!(before, after);
    Ok(())
}
