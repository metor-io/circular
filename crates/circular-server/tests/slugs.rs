//! Workspace slugs (plan 07 §2, D99) over the API. They serve the API, so they share the serial
//! `db_api_` group.

mod support;

use circular_server::http::backfill_slugs;
use circular_types::api::{CreateWorkspace, FindProject, UpdateWorkspace};
use circular_types::codes::Code;
use circular_types::*;
use sqlx::PgPool;
use support::*;

fn slug(s: &str) -> Slug {
    s.parse().unwrap()
}

/// Creates a workspace for a new Project `number`, named `name`.
async fn create(env: &Env, number: u64, name: &str, wanted: Option<&str>) -> Result<Object<Workspace>, circular_client::Error> {
    env.gh.add_project(ORG, number, "Other", &["Todo", "Done"]);
    let find = FindProject {
        owner: ORG.into(),
        number,
    };
    let c = env.root.find_project(&find).await?;
    env.root
        .create_workspace(&CreateWorkspace {
            name: name.into(),
            slug: wanted.map(slug),
            project: find,
            mapping: c.mapping,
            statuses: c.statuses,
            default_done: c.default_done,
            estimate_scale: EstimateScale::default(),
            auto_add_repos: Vec::new(),
            create_fields: Vec::new(),
        })
        .await
}

async fn rename(env: &Env, ws: &WorkspaceId, to: &str) -> Result<Object<Workspace>, circular_client::Error> {
    let u = UpdateWorkspace {
        slug: Some(slug(to)),
        ..UpdateWorkspace::default()
    };
    env.root.update_workspace(ws, &u).await
}

#[sqlx::test(migrations = false)]
async fn db_api_slug_create_and_rename(pool: PgPool) -> R {
    let env = Env::new(pool).await;
    // Derived from the name, and listed in /me.
    let me = env.alice.me().await?;
    assert_eq!(me.workspaces[0].slug, slug("metor"));

    // The same name gets a suffix; a wanted slug that's taken is refused.
    let second = create(&env, 2, "Metor", None).await?;
    assert_eq!(second.spec.slug, slug("metor-2"));
    let err = create(&env, 3, "Third", Some("metor")).await.unwrap_err();
    assert_eq!(err.code(), Code::SlugTaken);
    let third = create(&env, 3, "Third", Some("ops")).await?;
    assert_eq!(third.spec.slug, slug("ops"));

    // Renaming keeps the old slug, newest first, and renaming back drops it from the list.
    let w = rename(&env, &env.ws, "core").await?;
    assert_eq!((w.spec.slug.as_str(), w.spec.former_slugs.clone()), ("core", vec![slug("metor")]));
    let w = rename(&env, &env.ws, "platform").await?;
    assert_eq!(w.spec.former_slugs, [slug("core"), slug("metor")]);
    let w = rename(&env, &env.ws, "metor").await?;
    assert_eq!(w.spec.former_slugs, [slug("platform"), slug("core")]);
    assert_eq!(rename(&env, &env.ws, "ops").await.unwrap_err().code(), Code::SlugTaken);

    // A derived slug avoids former slugs, but a wanted one takes it over.
    let fourth = create(&env, 4, "Core", None).await?;
    assert_eq!(fourth.spec.slug, slug("core-2"));
    let w = rename(&env, &fourth.id, "core").await?;
    assert_eq!(w.spec.slug, slug("core"));
    let me = env.root.me().await?;
    let first = me.workspaces.iter().find(|w| w.id == env.ws).unwrap();
    assert_eq!(first.former_slugs, [slug("platform")]);

    // Members can't rename.
    let u = UpdateWorkspace {
        slug: Some(slug("mine")),
        ..UpdateWorkspace::default()
    };
    assert!(env.alice.update_workspace(&env.ws, &u).await.is_err());
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_slug_backfill(pool: PgPool) -> R {
    let env = Env::new(pool).await;
    create(&env, 2, "Metor", Some("metor-io")).await?;
    // Workspaces from before slugs have none.
    sqlx::query("UPDATE objects SET payload = payload - 'slug' WHERE type = 'workspace'")
        .execute(&env.pool)
        .await?;
    let before: i64 = sqlx::query_scalar("SELECT max(version) FROM objects WHERE type = 'workspace'")
        .fetch_one(&env.pool)
        .await?;
    backfill_slugs(&env.pool).await?;
    let me = env.root.me().await?;
    let mut slugs: Vec<&str> = me.workspaces.iter().map(|w| w.slug.as_str()).collect();
    slugs.sort();
    assert_eq!(slugs, ["metor", "metor-2"]);
    // Written through Tx: new versions, so watches see them.
    let after: i64 = sqlx::query_scalar("SELECT min(version) FROM objects WHERE type = 'workspace'")
        .fetch_one(&env.pool)
        .await?;
    assert!(after > before);
    // Idempotent.
    backfill_slugs(&env.pool).await?;
    let again: i64 = sqlx::query_scalar("SELECT min(version) FROM objects WHERE type = 'workspace'")
        .fetch_one(&env.pool)
        .await?;
    assert_eq!(again, after);
    Ok(())
}
