//! Pull-request review, phase 1 (plan 16 §12): read-only sync of pull requests, their reviews,
//! threads, checks and merge queues, the replica and watch scope, and the pull request routes.
//! `db_pulls_` tests exercise sync; `db_api_pulls_` ones the API and watch streams.

mod support;

use chrono::{Duration, Utc};
use circular_github::fake::{FakeCheck, FakeReviewer};
use circular_types::api::{AnyEvent, UpdateWorkspace, WatchFrame};
use circular_types::codes::Code;
use circular_types::live::CheckState;
use circular_types::pull::{
    CommentSubject, PullHead, PullState, QueueState, ReviewConfig, ReviewDecision, ReviewState,
    Reviewer,
};
use circular_types::*;
use serde_json::json;
use sqlx::PgPool;
use support::*;

/// An env with review turned on for its repo, which the workspace's issues fill in.
async fn with_reviews(pool: PgPool) -> Env {
    let env = Env::new(pool).await;
    enable(&env).await.unwrap();
    env.sync.drain().await.unwrap();
    env
}

async fn enable(env: &Env) -> Result<Object<Workspace>, circular_client::Error> {
    let u = UpdateWorkspace {
        reviews: Some(ReviewConfig {
            enabled: true,
            ..ReviewConfig::default()
        }),
        ..UpdateWorkspace::default()
    };
    env.root.update_workspace(&env.ws, &u).await
}

async fn stored(env: &Env, pull: &str) -> Option<PullHead> {
    let payload: Option<serde_json::Value> =
        sqlx::query_scalar("SELECT payload FROM objects WHERE type = 'pull_request' AND id = $1")
            .bind(pull)
            .fetch_optional(&env.pool)
            .await
            .unwrap();
    payload.map(|p| serde_json::from_value(p).unwrap())
}

async fn pulls_in(env: &Env, c: &circular_client::Client) -> Vec<u64> {
    let r = env.replica(c).await;
    let mut v: Vec<u64> = r.pulls.values().map(|p| p.spec.number).collect();
    v.sort_unstable();
    v
}

#[sqlx::test(migrations = false)]
async fn db_pulls_scope(pool: PgPool) -> R {
    let env = Env::new(pool).await;
    let open = env.gh.add_pr(&env.repo, 10, "Open one", "main", "a");
    let old = env.gh.add_pr(&env.repo, 11, "Closed long ago", "main", "b");
    env.gh.with_pr(&old, |p| {
        p.state = "CLOSED".into();
        p.closed_at = Some(Utc::now() - Duration::days(30));
    });
    let recent = env.gh.add_pr(&env.repo, 12, "Merged lately", "main", "c");
    env.gh.with_pr(&recent, |p| p.state = "MERGED".into());
    let other = env.gh.add_repo(ORG, "web");
    let linked = env.gh.add_pr(&other, 1, "Fixes the first", "main", "d");
    env.gh.with_pr(&linked, |p| p.closes = vec![env.i1.0.clone()]);
    let stray = env.gh.add_pr(&other, 2, "Unrelated", "main", "e");

    // Turning review on fills in the issues' repo and bootstraps it.
    let ws = enable(&env).await?;
    assert_eq!(ws.spec.reviews.unwrap().repos, [RepoId::from(env.repo.clone())]);
    env.sync.drain().await?;
    assert!(stored(&env, &open).await.is_some());
    assert!(stored(&env, &recent).await.is_some());
    assert!(stored(&env, &old).await.is_none(), "outside the window");
    assert!(stored(&env, &linked).await.is_none(), "not found yet");

    // An issue's refetch finds the pull request that closes it, in a repo nobody reviews.
    let mut env = env;
    let i1 = env.i1.0.clone();
    env.edit_issue(&i1).await;
    let l = stored(&env, &linked).await.expect("linked pull request stored");
    assert_eq!(l.closes, [IssueId::from(i1.clone())]);

    // A delivery for a pull request no workspace covers is dropped unread.
    env.gh.reset_calls();
    let payload = env.gh.pr_payload(&stray, "opened");
    env.deliver("pull_request", payload).await;
    assert_eq!(env.gh.calls("PullHead"), 0);
    assert!(stored(&env, &stray).await.is_none());

    // The replica holds the window and the linked one; the client finds the link both ways.
    assert_eq!(pulls_in(&env, &env.alice).await, [1, 10, 12]);
    let r = env.replica(&env.alice).await;
    let closing: Vec<u64> = r
        .pulls_closing(&IssueId::from(i1))
        .iter()
        .map(|p| p.spec.number)
        .collect();
    assert_eq!(closing, [1]);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_pulls_reviews_threads_and_requests(pool: PgPool) -> R {
    let mut env = with_reviews(pool).await;
    let bob = env.gh.add_user("bob");
    let carol = env.gh.add_user("carol");
    let pr = env.gh.add_pr(&env.repo, 20, "Review me", "main", "f");
    env.gh.with_pr(&pr, |p| p.author = Some(bob.clone()));
    env.gh.request_pr_review(&pr, FakeReviewer::User(env.alice_id.clone()), Some(&bob));
    env.gh.request_pr_review(&pr, FakeReviewer::User(carol.clone()), Some(&bob));
    let payload = env.gh.pr_payload(&pr, "opened");
    env.deliver("pull_request", payload).await;

    let head = stored(&env, &pr).await.unwrap();
    assert_eq!(head.review_decision, Some(ReviewDecision::ReviewRequired));
    assert_eq!(head.requests.len(), 2);
    let asked = &head.requests[0];
    assert_eq!(asked.reviewer, Reviewer::User(UserId::from(env.alice_id.clone())));
    assert_eq!(asked.by, Some(UserId::from(bob.clone())));
    assert!(asked.requested_at.is_some());

    // Carol comments on a line, then approves; her request goes.
    let review = env.gh.add_pr_review(&pr, &carol, "COMMENTED", "");
    let (thread, _) = env.gh.add_pr_thread(&pr, Some(&review), &carol, "src/lib.rs", 4, "Why?");
    env.gh.reply_pr_thread(&thread, &bob, "Because.");
    env.gh.add_pr_review(&pr, &carol, "APPROVED", "Fine.");
    let payload = env.gh.pr_review_payload(&pr, "submitted");
    env.deliver("pull_request_review", payload).await;

    let head = stored(&env, &pr).await.unwrap();
    assert_eq!(head.review_decision, Some(ReviewDecision::Approved));
    assert_eq!(head.requests.len(), 1);
    assert_eq!(head.latest_reviews.len(), 1);
    assert_eq!(head.latest_reviews[0].state, ReviewState::Approved);
    assert_eq!(head.threads.total, 1);
    assert_eq!(head.threads.unresolved, 1);
    assert_eq!(env.count("pull_review").await, 2);
    assert_eq!(env.count("review_thread").await, 1);
    assert_eq!(env.count("review_comment").await, 2);

    // Resolving updates the summary; a deleted thread goes with its comments.
    env.gh.resolve_pr_thread(&thread, Some(&bob));
    let payload = env.gh.pr_review_payload(&pr, "resolved");
    env.deliver("pull_request_review_thread", payload).await;
    assert_eq!(stored(&env, &pr).await.unwrap().threads.unresolved, 0);
    let ids: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM objects WHERE type = 'review_comment' ORDER BY payload->>'github_created_at'",
    )
    .fetch_all(&env.pool)
    .await?;
    for c in &ids {
        env.gh.delete_pr_comment(c);
    }
    let payload = env.gh.pr_review_payload(&pr, "deleted");
    env.deliver("pull_request_review_comment", payload).await;
    assert_eq!(env.count("review_thread").await, 0);
    assert_eq!(env.count("review_comment").await, 0);
    assert_eq!(stored(&env, &pr).await.unwrap().threads.total, 0);

    // The state changes are logged (gap-fill 6).
    let logged: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT field FROM field_events WHERE object_id = $1 ORDER BY field",
    )
    .bind(&pr)
    .fetch_all(&env.pool)
    .await?;
    assert_eq!(logged, ["draft", "requests", "review_decision", "state"]);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_pulls_check_bursts_coalesce(pool: PgPool) -> R {
    let mut env = with_reviews(pool).await;
    let pr = env.gh.add_pr(&env.repo, 30, "CI", "main", "g");
    let payload = env.gh.pr_payload(&pr, "opened");
    env.deliver("pull_request", payload).await;

    env.gh.set_pr_checks(
        &pr,
        vec![
            FakeCheck::run("build", "SUCCESS"),
            FakeCheck::run("test", "FAILURE").required(),
            FakeCheck::run("lint", "IN_PROGRESS"),
        ],
    );
    for (n, fork) in [(1, false), (2, false), (3, true), (4, false)] {
        let mut payload = env.gh.check_run_payload(&pr, fork);
        payload["installation"] = json!({"id": circular_github::fake::INSTALLATION});
        let (headers, body) = circular_github::fake::FakeGitHub::delivery(&format!("c-{n}"), "check_run", &payload);
        assert_eq!(env.sync.receive(&headers, &body).await, http::StatusCode::ACCEPTED);
    }
    env.sync.drain_inbox().await?;
    let queued: Vec<(String, f64)> = sqlx::query_as(
        "SELECT kind, extract(epoch FROM not_before - now())::float8 FROM sync_targets",
    )
    .fetch_all(&env.pool)
    .await?;
    assert_eq!(queued.len(), 1, "{queued:?}");
    assert_eq!(queued[0].0, "pull");
    assert!(queued[0].1 > 8.0, "waits about 10 s: {queued:?}");

    env.gh.reset_calls();
    env.sync.drain().await?;
    assert_eq!(env.gh.calls("PullHead"), 1);
    let checks = stored(&env, &pr).await.unwrap().checks.unwrap();
    assert_eq!(checks.state, CheckState::Failing);
    assert_eq!((checks.total, checks.failing, checks.pending, checks.required_failing), (3, 1, 1, 1));
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_pulls_queue_positions_move(pool: PgPool) -> R {
    let mut env = with_reviews(pool).await;
    let prs: Vec<String> = (40..43)
        .map(|n| env.gh.add_pr(&env.repo, n, "Queued", "main", &format!("q{n}")))
        .collect();
    for pr in &prs {
        env.gh.enqueue_pr(pr);
        let payload = env.gh.pr_payload(pr, "enqueued");
        env.deliver("pull_request", payload).await;
    }
    let position = async |env: &Env, pr: &str| stored(env, pr).await.unwrap().queue.map(|q| q.position);
    assert_eq!(position(&env, &prs[2]).await, Some(3));
    assert_eq!(
        stored(&env, &prs[0]).await.unwrap().queue.unwrap().state,
        QueueState::Queued
    );

    // The first leaves: one delivery about it moves the rest.
    env.gh.dequeue_pr(&prs[0]);
    let payload = env.gh.pr_payload(&prs[0], "dequeued");
    env.deliver("pull_request", payload).await;
    assert_eq!(position(&env, &prs[0]).await, None);
    assert_eq!(position(&env, &prs[1]).await, Some(1));
    assert_eq!(position(&env, &prs[2]).await, Some(2));

    // A merge group delivery refreshes the queue too.
    env.gh.dequeue_pr(&prs[1]);
    let payload = env.gh.merge_group_payload(&env.repo, "main", "destroyed");
    env.deliver("merge_group", payload).await;
    assert_eq!(position(&env, &prs[1]).await, None);
    assert_eq!(position(&env, &prs[2]).await, Some(1));
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_pulls_reconciliation_repairs_missed_deliveries(pool: PgPool) -> R {
    let env = with_reviews(pool).await;
    let kept = env.gh.add_pr(&env.repo, 50, "Before", "main", "r1");
    let gone = env.gh.add_pr(&env.repo, 51, "Spam", "main", "r2");
    let closing = env.gh.add_pr(&env.repo, 52, "Old", "main", "r3");
    env.sync.incremental(&env.ws, FieldSource::Reconcile).await?;
    env.sync.drain().await?;
    assert!(stored(&env, &gone).await.is_some());

    // Changes with no deliveries: a retitle, a new pull request, a deletion.
    env.gh.with_pr(&kept, |p| p.title = "After".into());
    let new = env.gh.add_pr(&env.repo, 53, "New", "main", "r4");
    env.gh.delete_pr(&gone);
    env.sync.incremental(&env.ws, FieldSource::Reconcile).await?;
    env.sync.drain().await?;
    assert_eq!(stored(&env, &kept).await.unwrap().title, "After");
    assert!(stored(&env, &new).await.is_some());
    assert!(stored(&env, &gone).await.is_none());

    // Closed long enough ago, a pull request nothing links is collected.
    env.gh.with_pr(&closing, |p| {
        p.state = "CLOSED".into();
        p.closed_at = Some(Utc::now() - Duration::days(20));
    });
    env.sync.incremental(&env.ws, FieldSource::Reconcile).await?;
    env.sync.drain().await?;
    assert_eq!(stored(&env, &closing).await.unwrap().state, PullState::Closed);
    env.sync.collect_garbage().await?;
    assert!(stored(&env, &closing).await.is_none());
    assert!(stored(&env, &kept).await.is_some());
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_pulls_snapshot_watch_and_open(pool: PgPool) -> R {
    let mut env = with_reviews(pool).await;
    let carol = env.gh.add_user("carol");
    let pr = env.gh.add_pr(&env.repo, 60, "Watch me", "main", "w");
    env.gh.with_pr(&pr, |p| {
        p.body = "The body.".into();
        p.author = Some(carol.clone());
    });
    let payload = env.gh.pr_payload(&pr, "opened");
    env.deliver("pull_request", payload).await;

    let r = env.replica(&env.alice).await;
    let head = &r.pulls[&PullId::from(pr.clone())];
    assert_eq!(head.spec.title, "Watch me");
    assert!(r.users.contains_key(&UserId::from(carol.clone())), "the author comes along");

    let mut w = env.alice.watch(&env.ws, Some(r.version));
    frames_until(&mut w, caught_up).await;

    // A pull request outside every review repo stays off the stream.
    let other = env.gh.add_repo(ORG, "web");
    let stray = env.gh.add_pr(&other, 1, "Elsewhere", "main", "x");
    let payload = env.gh.pr_payload(&stray, "opened");
    env.deliver("pull_request", payload).await;
    env.gh.with_pr(&pr, |p| p.title = "Watched".into());
    let payload = env.gh.pr_payload(&pr, "edited");
    env.deliver("pull_request", payload).await;
    let frames = frames_until(&mut w, |f| pull_event(f, &pr)).await;
    assert!(!frames.iter().any(|f| pull_event(f, &stray)));
    assert!(matches!(
        frames.last(),
        Some(WatchFrame::Event { event: AnyEvent::PullRequest(_) })
    ));

    // Opened, it carries its body, threads and conversation.
    w.open_pull(PullId::from(pr.clone())).await?;
    // Opening queues the body's read (gap-fill 9); tests run the queue by hand.
    env.wait_for(async |e| {
        sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT 1 FROM sync_targets WHERE kind = 'pull_body')")
            .fetch_one(&e.pool)
            .await
            .unwrap()
    })
    .await;
    env.sync.drain().await?;
    frames_until(&mut w, |f| {
        matches!(f, WatchFrame::Event { event: AnyEvent::PullRequestFull(e) } if e.object().is_some_and(|o| o.spec.body == "The body."))
    })
    .await;
    let (thread, _) = env.gh.add_pr_thread(&pr, None, &carol, "README.md", 1, "Typo");
    let payload = env.gh.pr_review_payload(&pr, "created");
    env.deliver("pull_request_review_comment", payload).await;
    let frames = frames_until(&mut w, |f| {
        matches!(f, WatchFrame::Event { event: AnyEvent::ReviewComment(_) })
    })
    .await;
    assert!(frames.iter().any(|f| matches!(
        f,
        WatchFrame::Event { event: AnyEvent::ReviewThread(e) } if e.id().as_str() == thread
    )));
    let comment = env.alice.add_pull_comment(&env.ws, &PullId::from(pr.clone()), "Looks good").await?;
    assert_eq!(comment.spec.subject, CommentSubject::Pull(PullId::from(pr.clone())));
    frames_until(&mut w, |f| {
        matches!(f, WatchFrame::Event { event: AnyEvent::Comment(e) } if e.id() == &comment.id)
    })
    .await;
    let head = stored(&env, &pr).await.unwrap();
    assert_eq!(head.comment_count, 1);
    // Who last wrote, and when the head arrived, for For me's turns (D190).
    let said: Vec<&str> = head.said.iter().map(|s| s.user.as_str()).collect();
    assert_eq!(said.len(), 2, "{said:?}");
    assert!(said.contains(&carol.as_str()) && said.contains(&env.alice_id.as_str()), "{said:?}");
    assert!(head.pushed_at.is_some());
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_pulls_detail_checks_and_scope(pool: PgPool) -> R {
    let mut env = with_reviews(pool).await;
    let carol = env.gh.add_user("carol");
    let pr = env.gh.add_pr(&env.repo, 70, "Detailed", "main", "dt");
    env.gh.with_pr(&pr, |p| p.body = "Details.".into());
    let review = env.gh.add_pr_review(&pr, &carol, "CHANGES_REQUESTED", "Not yet.");
    env.gh.add_pr_thread(&pr, Some(&review), &carol, "src/a.rs", 2, "Here");
    env.gh.add_comment(&pr, Some(&carol), "Conversation");
    env.gh.set_pr_checks(&pr, vec![FakeCheck::run("build", "SUCCESS").required()]);
    let payload = env.gh.pr_payload(&pr, "opened");
    env.deliver("pull_request", payload).await;

    let id = PullId::from(pr.clone());
    let d = env.alice.pull_detail(&env.ws, &id).await?;
    assert_eq!(d.pull.spec.body, "Details.");
    assert_eq!(d.reviews.len(), 1);
    assert_eq!(d.threads.len(), 1);
    assert_eq!(d.comments.len(), 1);
    assert_eq!(d.conversation.len(), 1);
    assert_eq!(d.conversation[0].spec.body, "Conversation");
    let mut r = env.replica(&env.alice).await;
    assert!(r.put_pull_detail(d));
    assert_eq!(r.threads_on(&id).len(), 1);
    assert_eq!(r.comments_on_pull(&id).len(), 1);
    assert_eq!(r.pull_bodies[&id].1, "Details.");
    r.forget_pull(&id);
    assert!(r.threads.is_empty() && r.pull_bodies.is_empty());

    assert_eq!(env.alice.pull(&env.ws, &id).await?.spec.body, "Details.");
    let checks = env.alice.pull_checks(&env.ws, &id).await?;
    assert_eq!(checks.checks.len(), 1);
    assert_eq!(checks.checks[0].name, "build");
    assert!(checks.checks[0].required);
    assert_eq!(checks.checks[0].state, CheckState::Passing);
    assert_eq!(env.alice.pull_comments(&env.ws, &id).await?.len(), 1);

    // Outside the replica, or not a member: not found or forbidden.
    let other = env.gh.add_repo(ORG, "web");
    let stray = PullId::from(env.gh.add_pr(&other, 1, "Elsewhere", "main", "x"));
    let e = env.alice.pull_detail(&env.ws, &stray).await.unwrap_err();
    assert_eq!(e.code(), Code::NotFound);
    let e = env.alice.add_pull_comment(&env.ws, &stray, "hi").await.unwrap_err();
    assert_eq!(e.code(), Code::NotFound);
    let e = env.mallory.pull(&env.ws, &id).await.unwrap_err();
    assert_eq!(e.code(), Code::Forbidden);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_pulls_refused_without_permissions(pool: PgPool) -> R {
    let env = Env::new(pool).await;
    env.gh.deny_review_reads(&env.repo);
    let e = enable(&env).await.unwrap_err();
    assert_eq!(e.code(), Code::ReviewsNotPermitted);
    let ws = env.root.workspace(&env.ws).await?;
    assert!(ws.spec.reviews.is_none());
    Ok(())
}

fn pull_event(f: &WatchFrame, id: &str) -> bool {
    match f {
        WatchFrame::Event { event: AnyEvent::PullRequest(e) } => e.id().as_str() == id,
        WatchFrame::Event { event: AnyEvent::PullRequestFull(e) } => e.id().as_str() == id,
        _ => false,
    }
}
