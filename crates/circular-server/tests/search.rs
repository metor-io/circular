//! Search against the fake, with the hash embedder (plan 06 §8, D95). They serve the API, so
//! they share the serial `db_api_` group.

mod support;

use circular_github::fake::Content;
use circular_server::search::{Embedder, Search};
use circular_types::api::{MatchedBy, SearchResults, SnippetSource, UpdateWorkspace};
use circular_types::codes::Code;
use circular_types::*;
use serde_json::json;
use sqlx::PgPool;
use support::*;

/// Adds an issue to the repo and the board, synced.
async fn on_board(env: &mut Env, number: u64, title: &str, body: &str) -> String {
    let issue = env.gh.add_issue(&env.repo, number, title, body);
    let item = env.gh.add_item(&env.project, Content::Issue(issue.clone()));
    env.item_event("created", &item).await;
    issue
}

async fn search(env: &Env, q: &str) -> SearchResults {
    env.alice.search(&env.ws, q, None, None).await.unwrap()
}

fn ids(r: &SearchResults) -> Vec<&str> {
    r.hits.iter().filter_map(|h| Some(h.target.issue()?.as_str())).collect()
}

#[sqlx::test(migrations = false)]
async fn db_api_search_text_and_snippets(pool: PgPool) -> R {
    let mut env = Env::new(pool).await;
    let crash = on_board(
        &mut env,
        3,
        "Crash on save",
        "Saving a large file panics in the writer.",
    )
    .await;
    let slow = on_board(&mut env, 4, "Slow startup", "Takes ages to open.").await;
    let c = env.gh.add_comment(
        &slow,
        Some(&env.alice_id),
        "Here is a flamegraph of the startup.",
    );
    env.deliver(
        "issue_comment",
        json!({"action": "created", "issue": {"node_id": slow}, "comment": {"node_id": c}}),
    )
    .await;
    env.search.index_now().await?;

    // The title outranks the body; the snippet comes from the title.
    let r = search(&env, "crash").await;
    assert!(r.semantic);
    assert_eq!(ids(&r)[0], crash);
    let hit = &r.hits[0];
    assert!(matches!(hit.matched, MatchedBy::Text | MatchedBy::Both));
    let snip = hit.snippet.as_ref().unwrap();
    assert_eq!(snip.source, SnippetSource::Title);
    let [s, e] = snip.highlights[0];
    assert_eq!(&snip.text[s as usize..e as usize], "Crash");

    // Stemming: "panic" finds "panics" in the body.
    let r = search(&env, "panic").await;
    assert_eq!(ids(&r)[0], crash);
    let snip = r.hits[0].snippet.as_ref().unwrap();
    assert_eq!(snip.source, SnippetSource::Body);
    assert!(snip.text.contains("panics"));

    // A comment matches, and the snippet says which.
    let r = search(&env, "flamegraph").await;
    assert_eq!(ids(&r)[0], slow);
    let snip = r.hits[0].snippet.as_ref().unwrap();
    assert_eq!(
        snip.source,
        SnippetSource::Comment {
            id: CommentId::from(c)
        }
    );

    // Nothing matches.
    assert!(search(&env, "kangaroo").await.hits.is_empty());
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_search_filters_refs_and_meaning(pool: PgPool) -> R {
    let mut env = Env::new(pool).await;
    let crash = on_board(&mut env, 3, "Crash", "").await;
    let closed = on_board(&mut env, 4, "Crash in the parser", "Stack overflow.").await;
    env.gh.close_issue(&closed, Some("COMPLETED"));
    env.edit_issue(&closed).await;
    env.search.index_now().await?;

    // A filter-only query lists the board in order.
    let r = search(&env, "is:open").await;
    assert_eq!(
        ids(&r),
        [env.i1.0.as_str(), env.i2.0.as_str(), crash.as_str()]
    );
    assert!(r.hits.iter().all(|h| h.matched == MatchedBy::Filter));
    let r = env.alice.search(&env.ws, "is:open", Some(1), None).await?;
    assert_eq!(ids(&r), [env.i1.0.as_str()]);

    // Filters apply to text results.
    let r = search(&env, "crash").await;
    assert_eq!(ids(&r).len(), 2);
    let r = search(&env, "crash is:closed").await;
    assert_eq!(ids(&r), [closed.as_str()]);

    // Words the text index can't match all of still find issues by meaning.
    let r = search(&env, "crash elephant").await;
    assert_eq!(ids(&r)[0], crash);
    assert_eq!(r.hits[0].matched, MatchedBy::Meaning);
    assert!(r.hits[0].snippet.is_none());

    // A reference comes first.
    let r = search(&env, "ci#2 crash").await;
    assert_eq!(ids(&r)[0], env.i2.0);
    assert_eq!(r.hits[0].matched, MatchedBy::Reference);

    // Bad queries are 422s with the term's range.
    let err = env
        .alice
        .search(&env.ws, "colour:red", None, None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), Code::QueryInvalid);
    let err = env
        .alice
        .search(&env.ws, "label:nope", None, None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), Code::QueryInvalid);

    // Outsiders can't search.
    assert!(
        env.mallory
            .search(&env.ws, "crash", None, None)
            .await
            .is_err()
    );
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_search_reindexes(pool: PgPool) -> R {
    let mut env = Env::new(pool).await;
    env.search.index_now().await?;
    assert_eq!(ids(&search(&env, "first").await), [env.i1.0.as_str()]);

    // An edit marks the issue dirty, and the next round reindexes it.
    let i1 = env.i1.0.clone();
    env.gh.edit_issue(&i1, "Renamed widget", "Body");
    env.edit_issue(&i1).await;
    let dirty: i64 = sqlx::query_scalar("SELECT count(*) FROM search_dirty")
        .fetch_one(&env.pool)
        .await?;
    assert_eq!(dirty, 1);
    env.search.index_now().await?;
    assert!(search(&env, "first").await.hits.is_empty());
    assert_eq!(ids(&search(&env, "widget").await), [i1.as_str()]);

    // An unchanged text keeps its embedding.
    let at: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT indexed_at FROM search_docs WHERE issue = $1")
            .bind(&i1)
            .fetch_one(&env.pool)
            .await?;
    sqlx::query("UPDATE search_docs SET embedding = NULL WHERE issue = $1")
        .bind(&i1)
        .execute(&env.pool)
        .await?;
    sqlx::query("INSERT INTO search_dirty (issue) VALUES ($1)")
        .bind(&i1)
        .execute(&env.pool)
        .await?;
    env.search.index_now().await?;
    let (at2, empty): (chrono::DateTime<chrono::Utc>, bool) =
        sqlx::query_as("SELECT indexed_at, embedding IS NULL FROM search_docs WHERE issue = $1")
            .bind(&i1)
            .fetch_one(&env.pool)
            .await?;
    assert!(at2 > at);
    assert!(
        empty,
        "the text didn't change, so the embedding wasn't recomputed"
    );

    // A different model marks everything dirty.
    sqlx::query("UPDATE search_docs SET model = 'older'")
        .execute(&env.pool)
        .await?;
    assert_eq!(env.search.check_model().await?, 2);
    env.search.index_now().await?;
    let stale: i64 =
        sqlx::query_scalar("SELECT count(*) FROM search_docs WHERE model IS DISTINCT FROM 'hash'")
            .fetch_one(&env.pool)
            .await?;
    assert_eq!(stale, 0);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_search_without_model(pool: PgPool) -> R {
    let env = Env::new(pool).await;
    let plain = Search::new(env.pool.clone(), None);
    plain.index_now().await?;
    let today = chrono::Utc::now().date_naive();
    let r = plain
        .search(&env.ws, "first", None, today, 50, None)
        .await?;
    assert!(!r.semantic);
    assert_eq!(ids(&r), [env.i1.0.as_str()]);
    assert_eq!(r.hits[0].matched, MatchedBy::Text);
    let embedded: i64 =
        sqlx::query_scalar("SELECT count(*) FROM search_docs WHERE embedding IS NOT NULL")
            .fetch_one(&env.pool)
            .await?;
    assert_eq!(embedded, 0);
    Ok(())
}

/// The real model, when `CIRCULAR_MODEL_DIR` points at it (the dev shell sets it): it loads,
/// and meaning finds what the words don't.
#[sqlx::test(migrations = false)]
async fn db_api_search_bge(pool: PgPool) -> R {
    let Some(dir) = std::env::var_os("CIRCULAR_MODEL_DIR") else {
        eprintln!("skipped: CIRCULAR_MODEL_DIR isn't set");
        return Ok(());
    };
    let embedder = Embedder::load(std::path::Path::new(&dir))?;
    let v = embedder.embed(&["hello".into()])?;
    assert_eq!(v[0].len(), circular_server::search::DIM);
    let norm: f32 = v[0].iter().map(|x| x * x).sum::<f32>().sqrt();
    assert!((norm - 1.0).abs() < 1e-4);

    let mut env = Env::new(pool).await;
    let crash = on_board(
        &mut env,
        3,
        "App crashes when saving",
        "Writing a big document makes the program quit unexpectedly.",
    )
    .await;
    on_board(
        &mut env,
        4,
        "Dark mode colors",
        "The sidebar is too bright at night.",
    )
    .await;
    let search = Search::new(env.pool.clone(), Some(embedder));
    search.index_now().await?;
    let today = chrono::Utc::now().date_naive();
    let r = search
        .search(
            &env.ws,
            "application terminates during file write",
            None,
            today,
            50,
            None,
        )
        .await?;
    assert_eq!(r.hits[0].target.issue().unwrap().as_str(), crash);
    assert_eq!(r.hits[0].matched, MatchedBy::Meaning);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_search_pull_requests(pool: PgPool) -> R {
    use circular_types::api::HitTarget;
    let mut env = Env::new(pool).await;
    let u = UpdateWorkspace {
        reviews: Some(ReviewConfig {
            enabled: true,
            ..ReviewConfig::default()
        }),
        ..UpdateWorkspace::default()
    };
    env.root.update_workspace(&env.ws, &u).await?;
    env.sync.drain().await?;
    let issue = on_board(&mut env, 3, "Flaky login test", "It fails one run in ten.").await;
    let pr = env.gh.add_pr(&env.repo, 71, "Fix the flaky login", "main", "flaky");
    env.gh.with_pr(&pr, |p| p.body = "Retries the websocket handshake.".into());
    let said = env.gh.add_comment(&pr, Some(&env.alice_id), "The timeout was far too short.");
    let payload = env.gh.pr_payload(&pr, "opened");
    env.deliver("pull_request", payload).await;
    env.sync.drain().await?;
    env.search.index_now().await?;
    let pulls = |r: &SearchResults| -> Vec<String> {
        r.hits.iter().filter_map(|h| Some(h.target.pull()?.to_string())).collect()
    };

    // The body, read once for search though no one opened the page, and the conversation.
    let r = search(&env, "handshake").await;
    assert_eq!(pulls(&r), std::slice::from_ref(&pr));
    assert_eq!(r.hits[0].snippet.as_ref().unwrap().source, SnippetSource::Body);
    let r = search(&env, "timeout").await;
    assert_eq!(pulls(&r), std::slice::from_ref(&pr));
    assert_eq!(
        r.hits[0].snippet.as_ref().unwrap().source,
        SnippetSource::Comment { id: CommentId::from(said) }
    );

    // Issues and pull requests rank together; `is:` picks one.
    let r = search(&env, "flaky").await;
    assert_eq!(ids(&r), [issue.as_str()]);
    assert_eq!(pulls(&r), std::slice::from_ref(&pr));
    let r = search(&env, "flaky is:pr").await;
    assert!(ids(&r).is_empty());
    assert_eq!(pulls(&r), std::slice::from_ref(&pr));
    let r = search(&env, "flaky is:issue").await;
    assert_eq!(ids(&r), [issue.as_str()]);
    assert!(pulls(&r).is_empty());
    // Pull request filters apply only to pull requests.
    let r = search(&env, "flaky is:draft").await;
    assert!(r.hits.is_empty());

    // Filters alone list pull requests, the latest updated first.
    let older = env.gh.add_pr(&env.repo, 72, "Older", "main", "older");
    let payload = env.gh.pr_payload(&older, "opened");
    env.deliver("pull_request", payload).await;
    env.gh.with_pr(&pr, |p| p.title = "Fix the flaky login for good".into());
    let payload = env.gh.pr_payload(&pr, "edited");
    env.deliver("pull_request", payload).await;
    let r = search(&env, "is:pr").await;
    assert_eq!(pulls(&r), [pr.clone(), older.clone()]);
    assert!(r.hits.iter().all(|h| h.matched == MatchedBy::Filter));

    // An edit reindexes it.
    env.search.index_now().await?;
    let r = search(&env, "good").await;
    assert_eq!(pulls(&r), std::slice::from_ref(&pr));
    let hit = &r.hits[0];
    assert_eq!(hit.target, HitTarget::Pull { pull: PullId::from(pr) });

    // Pull requests outside every review repo are not found.
    let u = UpdateWorkspace {
        reviews: Some(ReviewConfig::default()),
        ..UpdateWorkspace::default()
    };
    env.root.update_workspace(&env.ws, &u).await?;
    let r = search(&env, "flaky").await;
    assert_eq!(ids(&r), [issue.as_str()]);
    assert!(pulls(&r).is_empty());
    Ok(())
}
