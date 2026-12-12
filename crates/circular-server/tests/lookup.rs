//! Picker lookups against the fake (plan 07 §3.1). They serve the API, so they share the serial
//! `db_api_` group.

mod support;

use circular_types::codes::Code;
use circular_types::*;
use sqlx::PgPool;
use support::*;

#[sqlx::test(migrations = false)]
async fn db_api_lookup(pool: PgPool) -> R {
    let env = Env::new(pool).await;
    let ws = &env.ws;
    let repo = RepoId::from(env.repo.clone());
    let web = env.gh.add_repo(ORG, "web");

    // Repos come from the installation, sorted, filtered by owner/name.
    let names = |r: Vec<api::FoundRepo>| r.into_iter().map(|r| r.name).collect::<Vec<_>>();
    assert_eq!(names(env.alice.lookup_repos(ws, "").await?), ["ci", "web"]);
    let found = env.alice.lookup_repos(ws, "WE").await?;
    assert_eq!(found[0].id.as_str(), web);
    assert_eq!(found[0].owner, ORG);

    // Labels, milestones and assignees in one repo.
    env.gh.add_label(&env.repo, "bug", "ff0000");
    env.gh.add_label(&env.repo, "docs", "00ff00");
    let labels = env.alice.lookup_labels(ws, &repo, "bu").await?;
    assert_eq!(labels.iter().map(|l| l.name.as_str()).collect::<Vec<_>>(), ["bug"]);
    assert_eq!(labels[0].color, "ff0000");
    env.gh.add_milestone(&env.repo, 1, "v1");
    let ms = env.alice.lookup_milestones(ws, &repo, "").await?;
    assert_eq!((ms[0].number, ms[0].title.as_str()), (1, "v1"));
    let users = env.alice.lookup_assignees(ws, &repo, "ali").await?;
    assert_eq!(users.iter().map(|u| u.login.as_str()).collect::<Vec<_>>(), ["alice"]);

    // Issues by title, within the Project's organization.
    let issues = env.alice.lookup_issues(ws, "sec").await?;
    assert_eq!(issues.len(), 1);
    assert_eq!(
        (issues[0].id.as_str(), issues[0].repo.as_str(), issues[0].number, issues[0].open),
        (env.i2.0.as_str(), "ci", 2, true)
    );

    // Answers are reused for a minute, per query.
    let before = env.gh.calls("LookupLabels");
    env.alice.lookup_labels(ws, &repo, "bu").await?;
    assert_eq!(env.gh.calls("LookupLabels"), before);
    env.alice.lookup_labels(ws, &repo, "do").await?;
    assert_eq!(env.gh.calls("LookupLabels"), before + 1);

    // A node that isn't a repo is not found; outsiders can't look anything up.
    let err = env
        .alice
        .lookup_labels(ws, &RepoId::from(env.i1.0.clone()), "")
        .await
        .unwrap_err();
    assert_eq!(err.code(), Code::NotFound);
    assert!(env.mallory.lookup_repos(ws, "").await.is_err());
    Ok(())
}
