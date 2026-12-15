//! Pull-request review, phase 3 (plan 16 §12): each user's own state on a pull request and the
//! review writes. `db_pull_viewer_` tests exercise the viewer's sync, routing and lifetime;
//! `db_api_reviews_` ones the write routes.

mod support;

use circular_github::fake::FakeGitHub;
use circular_types::api::{AnyEvent, SnapshotLine, UpdateWorkspace, WatchFrame};
use circular_types::codes::Code;
use circular_types::pull::{
    LineRef, PullViewer, ReviewConfig, Reviewer, Side, ThreadSubject, ViewedState,
};
use circular_types::review::{
    MarkViewed, NewReply, NewThread, PullStateChange, ReviewEvent, ReviewerSet, ReviewersEdit,
    SubmitReview,
};
use circular_types::*;
use serde_json::json;
use sqlx::PgPool;
use support::*;

/// An env with review turned on for its repo.
async fn with_reviews(pool: PgPool) -> Env {
    let env = Env::new(pool).await;
    let u = UpdateWorkspace {
        reviews: Some(ReviewConfig {
            enabled: true,
            ..ReviewConfig::default()
        }),
        ..UpdateWorkspace::default()
    };
    env.root.update_workspace(&env.ws, &u).await.unwrap();
    env.sync.drain().await.unwrap();
    env
}

/// Opens pull request `n`, which adds `pr-{n}.txt`, and delivers `opened`.
async fn opened(env: &mut Env, n: u64) -> PullId {
    let repo = env.repo.clone();
    let pr = env.gh.add_pr(&repo, n, "Feature", "main", &format!("feat-{n}"));
    let payload = env.gh.pr_payload(&pr, "opened");
    env.deliver("pull_request", payload).await;
    PullId::from(pr)
}

async fn viewers(env: &Env, owner: &str) -> Vec<PullViewer> {
    let rows: Vec<serde_json::Value> = sqlx::query_scalar(
        "SELECT payload FROM objects WHERE type = 'pull_viewer' AND payload->>'owner' = $1 ORDER BY id",
    )
    .bind(owner)
    .fetch_all(&env.pool)
    .await
    .unwrap();
    rows.into_iter().map(|p| serde_json::from_value(p).unwrap()).collect()
}

fn viewer_event(f: &WatchFrame) -> bool {
    matches!(f, WatchFrame::Event { event: AnyEvent::PullViewer(_) })
}

fn mark(path: &str, viewed: bool) -> MarkViewed {
    MarkViewed {
        paths: vec![path.into()],
        viewed,
    }
}

#[sqlx::test(migrations = false)]
async fn db_pull_viewer_reaches_only_its_owner(pool: PgPool) -> R {
    let mut env = with_reviews(pool).await;
    let pr = opened(&mut env, 10).await;
    let root_id = env.root.me().await?.user;

    // Opening the pull request on a stream reads the owner's state.
    let r = env.replica(&env.alice).await;
    let mut alice = env.alice.watch(&env.ws, Some(r.version));
    frames_until(&mut alice, caught_up).await;
    let r = env.replica(&env.root).await;
    let mut root = env.root.watch(&env.ws, Some(r.version));
    frames_until(&mut root, caught_up).await;
    alice.open_pull(pr.clone()).await?;
    env.wait_for(async |e| {
        sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT 1 FROM sync_targets WHERE kind = 'pull_viewer')")
            .fetch_one(&e.pool)
            .await
            .unwrap()
    })
    .await;
    env.sync.drain().await?;
    let frames = frames_until(&mut alice, viewer_event).await;
    let Some(WatchFrame::Event { event: AnyEvent::PullViewer(e) }) = frames.last() else {
        unreachable!()
    };
    let v = e.object().unwrap();
    assert_eq!(v.spec.owner.as_str(), env.alice_id);
    assert_eq!(v.spec.viewed.get("pr-10.txt"), Some(&ViewedState::Unviewed));
    assert!(v.spec.can.update);

    // A mark is the owner's alone: in their snapshot and stream, nobody else's.
    let w = env.alice.mark_viewed(&env.ws, &pr, &mark("pr-10.txt", true)).await?;
    assert_eq!(w.viewer.unwrap().spec.viewed["pr-10.txt"], ViewedState::Viewed);
    assert_eq!(env.gh.viewed_marks(pr.as_str(), &env.alice_id)["pr-10.txt"], "VIEWED");
    frames_until(&mut alice, viewer_event).await;
    let frames = frames_until(&mut root, heartbeat).await;
    assert!(!frames.iter().any(viewer_event), "{frames:#?}");
    let lines = env.root.snapshot(&env.ws).await?;
    assert!(!lines.iter().any(|l| matches!(l, SnapshotLine::PullViewer(_))));
    let r = env.replica(&env.alice).await;
    assert_eq!(r.viewer_of(&pr).unwrap().spec.viewed_count(), (1, 1));
    // The client's `viewed:` filter reads it.
    let ctx = r.context(None, chrono::Utc::now().date_naive()).unwrap();
    let all = circular_types::query::Query::parse("viewed:all")?.resolve(&ctx)?;
    assert_eq!(r.filter_pulls(&all).len(), 1);
    assert!(viewers(&env, root_id.as_str()).await.is_empty());

    // The viewer route answers the caller's own.
    let own = env.root.pull_viewer(&env.ws, &pr).await?;
    assert_eq!(own.spec.owner, root_id);
    assert_eq!(own.spec.viewed["pr-10.txt"], ViewedState::Unviewed);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_pull_viewer_push_refreshes_marks(pool: PgPool) -> R {
    let mut env = with_reviews(pool).await;
    let pr = opened(&mut env, 11).await;
    env.alice.mark_viewed(&env.ws, &pr, &mark("pr-11.txt", true)).await?;
    let (before, after) = env.gh.push_pr(pr.as_str(), &[("pr-11.txt", Some("2\n")), ("more.txt", Some("x\n"))]);
    let payload = env.gh.synchronize_payload(pr.as_str(), &before, &after);
    env.deliver("pull_request", payload).await;
    let v = &viewers(&env, &env.alice_id).await[0];
    assert_eq!(v.viewed["pr-11.txt"], ViewedState::Dismissed);
    assert_eq!(v.viewed["more.txt"], ViewedState::Unviewed);
    assert_eq!(v.head, after);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_pull_viewer_poll_takes_the_oldest_recently_opened(pool: PgPool) -> R {
    let mut env = with_reviews(pool).await;
    let mut prs = Vec::new();
    for n in 20..24 {
        let pr = opened(&mut env, n).await;
        env.alice.pull_viewer(&env.ws, &pr).await?;
        prs.push(pr);
    }
    // One opened long ago drops out; one closed drops out.
    sqlx::query(
        "UPDATE objects SET payload = jsonb_set(payload, '{opened_at}', '\"2026-01-01T00:00:00Z\"')
         WHERE type = 'pull_viewer' AND payload->>'pull' = $1",
    )
    .bind(prs[0].as_str())
    .execute(&env.pool)
    .await?;
    env.gh.with_pr(prs[1].as_str(), |p| p.state = "CLOSED".into());
    let payload = env.gh.pr_payload(prs[1].as_str(), "closed");
    env.deliver("pull_request", payload).await;

    let due = async |env: &Env| -> Vec<String> {
        sqlx::query_scalar("SELECT node_id FROM sync_targets WHERE kind = 'pull_viewer' ORDER BY node_id")
            .fetch_all(&env.pool)
            .await
            .unwrap()
    };
    assert_eq!(env.sync.poll_viewers(1).await?, 1);
    assert_eq!(due(&env).await, [format!("{}:{}", env.alice_id, prs[2])], "oldest read first");
    env.sync.drain().await?;
    assert_eq!(env.sync.poll_viewers(100).await?, 2);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_pull_viewer_goes_with_scope_membership_and_token(pool: PgPool) -> R {
    let mut env = with_reviews(pool).await;
    let pr = opened(&mut env, 30).await;
    let other = opened(&mut env, 31).await;
    env.alice.pull_viewer(&env.ws, &pr).await?;
    env.alice.pull_viewer(&env.ws, &other).await?;
    let root_id = env.root.me().await?.user;
    env.root.pull_viewer(&env.ws, &pr).await?;

    // The pull request leaves GitHub: every viewer of it goes, with no payload.
    env.gh.delete_pr(pr.as_str());
    let payload = env.gh.pr_payload(other.as_str(), "edited");
    let mut gone = payload.clone();
    gone["pull_request"]["node_id"] = json!(pr.as_str());
    env.deliver("pull_request", gone).await;
    assert_eq!(viewers(&env, &env.alice_id).await.len(), 1);
    assert!(viewers(&env, root_id.as_str()).await.is_empty());
    let payloads: Vec<Option<serde_json::Value>> = sqlx::query_scalar(
        "SELECT payload FROM events WHERE object_type = 'pull_viewer' AND op = 'delete'",
    )
    .fetch_all(&env.pool)
    .await?;
    assert_eq!(payloads.len(), 2);
    assert!(payloads.iter().all(Option::is_none));

    // A member who leaves keeps no viewer of pull requests only that workspace holds.
    let invite = circular_types::api::Invite {
        login: "mallory".into(),
        role: Role::Member,
    };
    let mallory = env.root.invite(&env.ws, &invite).await?;
    env.mallory.pull_viewer(&env.ws, &other).await?;
    assert_eq!(viewers(&env, mallory.as_str()).await.len(), 1);
    env.root.uninvite(&env.ws, &mallory).await?;
    assert!(viewers(&env, mallory.as_str()).await.is_empty());

    // Revoking the App takes the rest.
    let payload = json!({"action": "revoked", "sender": {"node_id": env.alice_id, "login": "alice"}});
    let (headers, body) = FakeGitHub::delivery("revoke-1", "github_app_authorization", &payload);
    env.sync.receive(&headers, &body).await;
    env.sync.drain().await?;
    assert!(viewers(&env, &env.alice_id).await.is_empty());
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_reviews_viewer_needs_a_token(pool: PgPool) -> R {
    let mut env = with_reviews(pool).await;
    let pr = opened(&mut env, 40).await;
    sqlx::query("DELETE FROM objects WHERE type = 'user_token' AND payload->>'user' = $1")
        .bind(&env.alice_id)
        .execute(&env.pool)
        .await?;
    env.auth.clear_cache();
    let e = env.alice.pull_viewer(&env.ws, &pr).await.unwrap_err();
    assert_eq!(e.code(), Code::UserTokenMissing);
    // The pull request itself still reads.
    env.alice.pull_detail(&env.ws, &pr).await?;
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_reviews_drafts_and_submit(pool: PgPool) -> R {
    let mut env = with_reviews(pool).await;
    let pr = opened(&mut env, 50).await;
    let line = NewThread {
        path: "pr-50.txt".into(),
        subject: ThreadSubject::Line {
            side: Side::Right,
            line: 1,
            start: None,
        },
        body: "Why one?".into(),
    };

    // The first draft starts a pending review; the second joins it.
    let w = env.alice.add_review_thread(&env.ws, &pr, &line).await?;
    let pending = w.viewer.unwrap().spec.pending.unwrap();
    assert_eq!(pending.threads.len(), 1);
    assert_eq!(pending.threads[0].subject, line.subject);
    let file = NewThread {
        subject: ThreadSubject::File,
        body: "And the name?".into(),
        ..line.clone()
    };
    let w = env.alice.add_review_thread(&env.ws, &pr, &file).await?;
    let second = w.viewer.unwrap().spec.pending.unwrap();
    assert_eq!(second.id, pending.id);
    assert_eq!(second.threads.len(), 2);
    assert_eq!(env.gh.pending_review(pr.as_str(), &env.alice_id), Some(pending.id.clone()));

    // A push past a draft's line outdates it: it keeps the line it was written on, rather
    // than passing for a comment on the whole file.
    let first = pending.threads[0].id.clone();
    env.gh.outdate_pr_thread(&env.gh.pr_thread_of(&first));
    let w = env.alice.add_review_thread(&env.ws, &pr, &file).await?;
    let third = w.viewer.unwrap().spec.pending.unwrap();
    let outdated = third.threads.iter().find(|t| t.id == first).expect("the first draft");
    assert!(outdated.outdated);
    assert_eq!(outdated.subject, line.subject);
    assert!(outdated.original_commit.is_some());
    assert_eq!(third.threads.iter().filter(|t| t.outdated).count(), 1);

    // Only its author sees it: not another member, nor the installation's sync.
    let root = env.root.pull_viewer(&env.ws, &pr).await?;
    assert!(root.spec.pending.is_none());
    let detail = env.root.pull_detail(&env.ws, &pr).await?;
    assert!(detail.threads.is_empty());
    assert!(detail.reviews.is_empty());

    // Lines GitHub won't take are refused before it's asked.
    let outside = NewThread {
        subject: ThreadSubject::Line {
            side: Side::Right,
            line: 7,
            start: Some(LineRef {
                side: Side::Right,
                line: 1,
            }),
        },
        ..line.clone()
    };
    let e = env.alice.add_review_thread(&env.ws, &pr, &outside).await.unwrap_err();
    assert_eq!(e.code(), Code::LineNotCommentable);
    let elsewhere = NewThread {
        path: "README.md".into(),
        ..line.clone()
    };
    let e = env.alice.add_review_thread(&env.ws, &pr, &elsewhere).await.unwrap_err();
    assert_eq!(e.code(), Code::LineNotCommentable);

    // Submitting shows the review to everyone at once.
    let r = env.replica(&env.root).await;
    let mut root = env.root.watch(&env.ws, Some(r.version));
    frames_until(&mut root, caught_up).await;
    root.open_pull(pr.clone()).await?;
    env.sync.drain().await?;
    let submit = SubmitReview {
        event: ReviewEvent::RequestChanges,
        body: "A few things".into(),
    };
    let w = env.alice.submit_review(&env.ws, &pr, &submit).await?;
    assert!(w.viewer.unwrap().spec.pending.is_none());
    assert_eq!(w.reviews.len(), 1);
    assert_eq!(w.reviews[0].spec.state, pull::ReviewState::ChangesRequested);
    assert_eq!(env.gh.review_state(&pending.id).as_deref(), Some("CHANGES_REQUESTED"));
    frames_until(&mut root, |f| {
        matches!(f, WatchFrame::Event { event: AnyEvent::PullReview(e) } if e.id().as_str() == pending.id)
    })
    .await;
    let detail = env.root.pull_detail(&env.ws, &pr).await?;
    assert_eq!(detail.threads.len(), 3);
    let latest = &detail.pull.spec.fields.latest_reviews;
    assert_eq!(latest.len(), 1);
    // Written as alice, with her token.
    assert!(env.gh.writes().contains(&("submitPullRequestReview".to_owned(), env.alice_id.clone())));

    // A pending reply starts a new review; discarding drops it.
    let thread = detail.threads[0].id.clone();
    let reply = NewReply {
        body: "Draft reply".into(),
        pending: true,
    };
    let w = env.alice.reply_to_thread(&env.ws, &pr, &thread, &reply).await?;
    let p = w.viewer.unwrap().spec.pending.unwrap();
    assert_eq!(p.replies.len(), 1);
    assert_eq!(p.replies[0].thread, thread);
    let w = env.alice.discard_review(&env.ws, &pr).await?;
    assert!(w.viewer.unwrap().spec.pending.is_none());
    assert!(env.gh.pending_review(pr.as_str(), &env.alice_id).is_none());

    // A reply posted at once is everyone's.
    let reply = NewReply {
        body: "Fixed".into(),
        pending: false,
    };
    let w = env.alice.reply_to_thread(&env.ws, &pr, &thread, &reply).await?;
    assert_eq!(w.comments.len(), 1);
    assert_eq!(w.comments[0].spec.body, "Fixed");
    let edited = env
        .alice
        .edit_review_comment(&env.ws, &pr, &w.comments[0].id, "Fixed now")
        .await?;
    assert_eq!(edited.comments[0].spec.body, "Fixed now");
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_reviews_resolve_viewed_and_reviewers(pool: PgPool) -> R {
    let mut env = with_reviews(pool).await;
    let pr = opened(&mut env, 60).await;
    let bob = env.gh.add_user("bob");
    let carol = env.gh.add_user("carol");
    let (thread, _) = env.gh.add_pr_thread(pr.as_str(), None, &bob, "pr-60.txt", 1, "Hm");
    let payload = env.gh.pr_review_payload(pr.as_str(), "created");
    env.deliver("pull_request_review_comment", payload).await;
    let thread = ThreadId::from(thread);

    let w = env.alice.resolve_thread(&env.ws, &pr, &thread, true).await?;
    assert!(w.threads[0].spec.resolved);
    assert_eq!(w.threads[0].spec.resolved_by.as_ref().map(UserId::as_str), Some(env.alice_id.as_str()));
    let w = env.alice.resolve_thread(&env.ws, &pr, &thread, false).await?;
    assert!(!w.threads[0].spec.resolved);
    assert!(!env.gh.thread_resolved(thread.as_str()));

    // Several marks go as one batch.
    env.gh.push_pr(pr.as_str(), &[("b.txt", Some("b\n"))]);
    let both = MarkViewed {
        paths: vec!["pr-60.txt".into(), "b.txt".into()],
        viewed: true,
    };
    let w = env.alice.mark_viewed(&env.ws, &pr, &both).await?;
    assert_eq!(w.viewer.unwrap().spec.viewed_count(), (2, 2));
    let w = env.alice.mark_viewed(&env.ws, &pr, &mark("b.txt", false)).await?;
    assert_eq!(w.viewer.unwrap().spec.viewed["b.txt"], ViewedState::Unviewed);

    // Reviewers: asked with a union, removed by REST.
    let add = ReviewersEdit {
        add: ReviewerSet {
            users: vec![UserId::from(bob.clone()), UserId::from(carol.clone())],
            teams: Vec::new(),
        },
        remove: ReviewerSet::default(),
    };
    let w = env.alice.edit_reviewers(&env.ws, &pr, &add).await?;
    let asked: Vec<&Reviewer> = w.pull.spec.fields.requests.iter().map(|r| &r.reviewer).collect();
    assert_eq!(asked.len(), 2);
    assert_eq!(w.pull.spec.fields.requests[0].by.as_ref().map(UserId::as_str), Some(env.alice_id.as_str()));
    let remove = ReviewersEdit {
        add: ReviewerSet::default(),
        remove: ReviewerSet {
            users: vec![UserId::from(bob.clone())],
            teams: Vec::new(),
        },
    };
    let w = env.alice.edit_reviewers(&env.ws, &pr, &remove).await?;
    assert_eq!(
        w.pull.spec.fields.requests.iter().map(|r| &r.reviewer).collect::<Vec<_>>(),
        [&Reviewer::User(UserId::from(carol))]
    );
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_reviews_pull_patch(pool: PgPool) -> R {
    let mut env = with_reviews(pool).await;
    let pr = opened(&mut env, 70).await;
    env.gh.with_pr(pr.as_str(), |p| p.body = "Old body".into());

    let patch = PullPatch {
        title: Some("Better title".into()),
        body: Some(BodyEdit {
            base: "Old body".into(),
            prose: "New body".into(),
        }),
        assignees: Some(SetEdit::Set(vec![UserId::from(env.alice_id.clone())])),
        draft: Some(true),
        ..PullPatch::default()
    };
    let w = env.alice.edit_pull(&env.ws, &pr, &patch).await?;
    assert_eq!(w.pull.spec.fields.title, "Better title");
    assert_eq!(w.pull.spec.body, "New body");
    assert!(w.pull.spec.fields.draft);
    assert_eq!(w.pull.spec.fields.assignees, [UserId::from(env.alice_id.clone())]);
    assert_eq!(env.gh.pr(pr.as_str()).body, "New body");

    // Someone edits the description on GitHub: a stale base is refused with what's there.
    env.gh.with_pr(pr.as_str(), |p| p.body = "Theirs".into());
    let stale = PullPatch {
        body: Some(BodyEdit {
            base: "New body".into(),
            prose: "Mine".into(),
        }),
        ..PullPatch::default()
    };
    let e = env.alice.edit_pull(&env.ws, &pr, &stale).await.unwrap_err();
    assert_eq!(e.code(), Code::EditConflict);
    let circular_client::Error::Api { error, .. } = &e else {
        unreachable!()
    };
    assert_eq!(error.details["prose"], "Theirs");
    assert_eq!(env.gh.pr(pr.as_str()).body, "Theirs");

    // Ready, then closed and reopened.
    let ready = PullPatch {
        draft: Some(false),
        state: Some(PullStateChange::Closed),
        ..PullPatch::default()
    };
    let w = env.alice.edit_pull(&env.ws, &pr, &ready).await?;
    assert!(!w.pull.spec.fields.draft);
    assert!(!w.pull.spec.fields.is_open());
    let reopen = PullPatch {
        state: Some(PullStateChange::Open),
        ..PullPatch::default()
    };
    let w = env.alice.edit_pull(&env.ws, &pr, &reopen).await?;
    assert!(w.pull.spec.fields.is_open());
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_reviews_ai_reviewers_are_classified(pool: PgPool) -> R {
    let mut env = with_reviews(pool).await;
    let mut ws = env.root.workspace(&env.ws).await?.spec;
    let reviews = ws.reviews.as_mut().unwrap();
    reviews.ai_reviewers = vec!["acme-review".into()];
    let u = UpdateWorkspace {
        reviews: Some(reviews.clone()),
        ..UpdateWorkspace::default()
    };
    env.root.update_workspace(&env.ws, &u).await?;
    let pr = opened(&mut env, 80).await;
    let rabbit = env.gh.add_bot("coderabbitai");
    let ci = env.gh.add_bot("ci-helper");
    let acme = env.gh.add_user("acme-review");
    let bob = env.gh.add_user("bob");
    for who in [&rabbit, &ci, &acme] {
        env.gh.add_pr_review(pr.as_str(), who, "COMMENTED", "Notes");
    }
    let (_, hidden) = env.gh.add_pr_thread(pr.as_str(), None, &rabbit, "pr-80.txt", 1, "Nit: naming");
    env.gh.minimize_pr_comment(&hidden, "OUTDATED");
    let said = env.gh.add_comment(pr.as_str(), Some(&rabbit), "Summary of changes");
    env.gh.minimize_comment(&said, "RESOLVED");
    let payload = env.gh.pr_review_payload(pr.as_str(), "submitted");
    env.deliver("pull_request_review", payload).await;
    let payload = env.gh.pr_comment_payload(pr.as_str(), &said, "created");
    env.deliver("issue_comment", payload).await;

    // The snapshot serves each user's kind; the store keeps none.
    let r = env.replica(&env.alice).await;
    let kind = |id: &str| r.users[&UserId::from(id.to_owned())].spec.reviewer;
    assert_eq!(kind(&rabbit), pull::ReviewerKind::Ai);
    assert_eq!(kind(&ci), pull::ReviewerKind::Bot);
    assert_eq!(kind(&acme), pull::ReviewerKind::Ai);
    assert_eq!(r.reviewer_kind(&UserId::from(ci.clone())), pull::ReviewerKind::Bot);
    assert_eq!(r.reviewer_kind(&UserId::from(bob)), pull::ReviewerKind::Human);
    let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM objects WHERE type = 'user' AND payload ? 'reviewer'")
        .fetch_one(&env.pool)
        .await?;
    assert_eq!(stored, 0);

    // `reviewer:` takes a kind.
    let ctx = r.context(None, chrono::Utc::now().date_naive()).unwrap();
    let ai = circular_types::query::Query::parse("reviewer:ai")?.resolve(&ctx)?;
    assert_eq!(r.filter_pulls(&ai).len(), 1);
    let human = circular_types::query::Query::parse("reviewer:human")?.resolve(&ctx)?;
    assert!(r.filter_pulls(&human).is_empty());

    // GitHub's minimized state is kept on review and conversation comments.
    let detail = env.alice.pull_detail(&env.ws, &pr).await?;
    let c = detail.comments.iter().find(|c| c.id.as_str() == hidden).unwrap();
    assert_eq!(c.spec.minimized.as_deref(), Some("outdated"));
    let c = detail.conversation.iter().find(|c| c.id.as_str() == said).unwrap();
    assert_eq!(c.spec.minimized.as_deref(), Some("resolved"));
    Ok(())
}

/// The `details` of an API error.
fn details(e: &circular_client::Error) -> serde_json::Value {
    let circular_client::Error::Api { error, .. } = e else {
        panic!("not an API error: {e:?}")
    };
    error.details.clone()
}

/// Delivers `edited`, so sync reads the pull request again.
async fn edited(env: &mut Env, pr: &PullId) {
    let payload = env.gh.pr_payload(pr.as_str(), "edited");
    env.deliver("pull_request", payload).await;
}

async fn head_of(env: &Env, pr: &PullId) -> String {
    env.alice
        .pull(&env.ws, pr)
        .await
        .unwrap()
        .spec
        .fields
        .head
        .oid
}

#[sqlx::test(migrations = false)]
async fn db_api_reviews_merge(pool: PgPool) -> R {
    use pull::{MergeMethod, PullState};
    use review::MergePull;
    let mut env = with_reviews(pool).await;
    let pr = opened(&mut env, 90).await;
    let head = head_of(&env, &pr).await;
    let w = env.alice.pull(&env.ws, &pr).await?;
    assert_eq!(
        w.spec.fields.merge_methods,
        [MergeMethod::Merge, MergeMethod::Squash, MergeMethod::Rebase]
    );
    assert!(!w.spec.fields.queue_required);

    // Someone pushes while alice looks: the merge is refused with the new head.
    let (_, after) = env.gh.push_pr(pr.as_str(), &[("pr-90.txt", Some("2\n"))]);
    let stale = MergePull {
        method: MergeMethod::Squash,
        expected_head: head.clone(),
        headline: None,
        body: None,
    };
    let e = env
        .alice
        .merge_pull(&env.ws, &pr, &stale)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Code::PullHeadMoved);
    assert_eq!(details(&e)["head"], after);
    assert_eq!(env.gh.pr(pr.as_str()).state, "OPEN");

    // GitHub's rules refuse with its message: a method the repo disallows, a blocking rule.
    env.gh.set_merge_methods(&env.repo, true, false, true);
    let squash = MergePull {
        expected_head: after.clone(),
        ..stale
    };
    let e = env
        .alice
        .merge_pull(&env.ws, &pr, &squash)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Code::MergeRefused);
    assert!(
        details(&e)["message"]
            .as_str()
            .unwrap()
            .contains("Squash merges"),
        "{e:?}"
    );
    env.gh
        .with_pr(pr.as_str(), |p| p.merge_state = "BLOCKED".into());
    let merge = MergePull {
        method: MergeMethod::Merge,
        headline: Some("Merge it".into()),
        ..squash
    };
    let e = env
        .alice
        .merge_pull(&env.ws, &pr, &merge)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Code::MergeRefused);
    assert!(
        details(&e)["message"]
            .as_str()
            .unwrap()
            .contains("approving review")
    );

    // Once clean it merges, as alice, and the answer shows it merged.
    env.gh
        .with_pr(pr.as_str(), |p| p.merge_state = "CLEAN".into());
    let w = env.alice.merge_pull(&env.ws, &pr, &merge).await?;
    assert_eq!(w.pull.spec.fields.state, PullState::Merged);
    assert_eq!(
        w.pull.spec.fields.merge_methods,
        [MergeMethod::Merge, MergeMethod::Rebase]
    );
    assert_eq!(
        w.pull.spec.fields.merged_by.as_ref().map(UserId::as_str),
        Some(env.alice_id.as_str())
    );
    assert!(
        env.gh
            .writes()
            .contains(&("mergePullRequest".to_owned(), env.alice_id.clone()))
    );
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_reviews_merge_queue(pool: PgPool) -> R {
    use pull::{MergeMethod, QueueState};
    use review::{Enqueue, MergePull};
    let mut env = with_reviews(pool).await;
    let first = opened(&mut env, 91).await;
    let second = opened(&mut env, 92).await;
    for pr in [&first, &second] {
        env.gh.with_pr(pr.as_str(), |p| p.queue_required = true);
        edited(&mut env, pr).await;
    }
    let w = env.alice.pull(&env.ws, &first).await?;
    assert!(w.spec.fields.queue_required);
    let head = w.spec.fields.head.oid;

    // A queued branch merges only through the queue.
    let merge = MergePull {
        method: MergeMethod::Merge,
        expected_head: head.clone(),
        headline: None,
        body: None,
    };
    let e = env
        .alice
        .merge_pull(&env.ws, &first, &merge)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Code::MergeRefused);

    let enqueue = Enqueue {
        expected_head: head,
        jump: false,
    };
    let w = env.alice.enqueue_pull(&env.ws, &first, &enqueue).await?;
    let q = w.pull.spec.fields.queue.unwrap();
    assert_eq!((q.position, q.state), (1, QueueState::Queued));
    // Jumping goes first, and the one behind moves back.
    let jump = Enqueue {
        expected_head: head_of(&env, &second).await,
        jump: true,
    };
    let w = env.alice.enqueue_pull(&env.ws, &second, &jump).await?;
    assert_eq!(w.pull.spec.fields.queue.unwrap().position, 1);
    assert_eq!(
        env.alice
            .pull(&env.ws, &first)
            .await?
            .spec
            .fields
            .queue
            .unwrap()
            .position,
        2
    );
    let payload = env
        .gh
        .merge_group_payload(&env.repo, "main", "checks_requested");
    env.deliver("merge_group", payload).await;

    // Leaving moves the rest up.
    let w = env.alice.dequeue_pull(&env.ws, &second).await?;
    assert!(w.pull.spec.fields.queue.is_none());
    assert_eq!(
        env.alice
            .pull(&env.ws, &first)
            .await?
            .spec
            .fields
            .queue
            .unwrap()
            .position,
        1
    );
    assert!(
        env.gh
            .writes()
            .contains(&("dequeuePullRequest".to_owned(), env.alice_id.clone()))
    );
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_reviews_auto_merge(pool: PgPool) -> R {
    use pull::MergeMethod;
    use review::EnableAutoMerge;
    let mut env = with_reviews(pool).await;
    let lower = opened(&mut env, 93).await;
    let upper = opened(&mut env, 94).await;
    let enable = EnableAutoMerge {
        method: MergeMethod::Squash,
        include_stack: false,
        expected_head: Some(head_of(&env, &upper).await),
    };
    // A clean pull request merges now rather than waiting.
    let e = env
        .alice
        .enable_auto_merge(&env.ws, &upper, &enable)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Code::MergeRefused);
    assert!(
        details(&e)["message"]
            .as_str()
            .unwrap()
            .contains("clean status")
    );

    // Blocked layers of a stack wait together.
    for (pr, at) in [(&lower, 1), (&upper, 2)] {
        env.gh.with_pr(pr.as_str(), |p| {
            p.merge_state = "BLOCKED".into();
            p.stack = Some(("ST_1".into(), at, 2));
        });
        edited(&mut env, pr).await;
    }
    let stack = EnableAutoMerge {
        include_stack: true,
        ..enable
    };
    let w = env.alice.enable_auto_merge(&env.ws, &upper, &stack).await?;
    let auto = w.pull.spec.fields.auto_merge.unwrap();
    assert_eq!(auto.method, MergeMethod::Squash);
    assert_eq!(
        auto.enabled_by.as_ref().map(UserId::as_str),
        Some(env.alice_id.as_str())
    );
    assert!(
        env.alice
            .pull(&env.ws, &lower)
            .await?
            .spec
            .fields
            .auto_merge
            .is_some()
    );

    let w = env.alice.disable_auto_merge(&env.ws, &upper).await?;
    assert!(w.pull.spec.fields.auto_merge.is_none());
    assert!(env.gh.pr(lower.as_str()).auto_merge.is_some());
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_reviews_apply_suggestions(pool: PgPool) -> R {
    use review::ApplySuggestions;
    let mut env = with_reviews(pool).await;
    let pr = opened(&mut env, 95).await;
    let (before, after) = env.gh.push_pr(
        pr.as_str(),
        &[
            ("pr-95.txt", Some("one\ntwo\nthree\n")),
            ("b.txt", Some("x\ny\n")),
        ],
    );
    let payload = env.gh.synchronize_payload(pr.as_str(), &before, &after);
    env.deliver("pull_request", payload).await;
    let bob = env.gh.add_user("bob");
    let carol = env.gh.add_user("carol");
    let (t1, c1) = env.gh.add_pr_thread(
        pr.as_str(),
        None,
        &bob,
        "pr-95.txt",
        2,
        "```suggestion\nTWO\n```",
    );
    let (t2, c2) = env.gh.add_pr_thread(
        pr.as_str(),
        None,
        &carol,
        "b.txt",
        1,
        "Better:\n```suggestion\nX\n```",
    );
    let (t3, c3) =
        env.gh
            .add_pr_thread(pr.as_str(), None, &bob, "b.txt", 2, "```suggestion\nY\n```");
    env.gh.outdate_pr_thread(&t3);
    let payload = env.gh.pr_review_payload(pr.as_str(), "created");
    env.deliver("pull_request_review_comment", payload).await;
    let id = |s: &str| ReviewCommentId::from(s.to_owned());

    // An outdated thread is refused before anything is written.
    let apply = ApplySuggestions {
        comments: vec![id(&c1), id(&c3)],
        expected_head: after.clone(),
        message: None,
    };
    let e = env
        .alice
        .apply_suggestions(&env.ws, &pr, &apply)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Code::ThreadOutdated);
    assert_eq!(details(&e)["comment"], c3);
    assert_eq!(env.gh.pr(pr.as_str()).head_oid, after);

    // One commit as alice, crediting the suggestions' authors, then the threads resolve.
    let apply = ApplySuggestions {
        comments: vec![id(&c1), id(&c2)],
        ..apply
    };
    let w = env.alice.apply_suggestions(&env.ws, &pr, &apply).await?;
    let head = env.gh.pr(pr.as_str()).head_oid;
    assert_ne!(head, after);
    assert_eq!(w.pull.spec.fields.head.oid, head);
    let branch = env.gh.pr(pr.as_str()).head;
    assert_eq!(
        env.gh.file(&env.repo, &branch, "pr-95.txt").as_deref(),
        Some("one\nTWO\nthree\n")
    );
    assert_eq!(
        env.gh.file(&env.repo, &branch, "b.txt").as_deref(),
        Some("X\ny\n")
    );
    let (message, author) = env.gh.commit_message(&head);
    assert_eq!(author, env.alice_id);
    assert!(
        message.starts_with("Apply suggestions from code review\n\n"),
        "{message}"
    );
    let noreply = env.gh.client().noreply_domain();
    assert!(
        message.contains(&format!("Co-authored-by: bob <bob@{noreply}>")),
        "{message}"
    );
    assert!(
        message.contains(&format!("Co-authored-by: carol <carol@{noreply}>")),
        "{message}"
    );
    assert!(env.gh.thread_resolved(&t1) && env.gh.thread_resolved(&t2));
    assert_eq!(w.threads.len(), 2);
    assert!(w.threads.iter().all(|t| t.spec.resolved));
    // The new head becomes a revision once sync runs the target the refetch queued.
    env.sync.drain().await?;
    assert_eq!(env.alice.pull(&env.ws, &pr).await?.spec.fields.revisions, 3);

    // The old head again is refused with the new one.
    let e = env
        .alice
        .apply_suggestions(&env.ws, &pr, &apply)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Code::PullHeadMoved);
    assert_eq!(details(&e)["head"], head);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_reviews_apply_suggestions_to_a_fork(pool: PgPool) -> R {
    use review::ApplySuggestions;
    let mut env = with_reviews(pool).await;
    let pr = opened(&mut env, 96).await;
    let fork = env.gh.add_repo("someone", "fork");
    env.gh.with_pr(pr.as_str(), |p| {
        p.head_repo = Some(fork.clone());
        p.maintainer_can_modify = false;
    });
    let bob = env.gh.add_user("bob");
    let (_, c) = env.gh.add_pr_thread(
        pr.as_str(),
        None,
        &bob,
        "pr-96.txt",
        1,
        "```suggestion\n2\n```",
    );
    let payload = env.gh.pr_review_payload(pr.as_str(), "created");
    env.deliver("pull_request_review_comment", payload).await;
    let apply = ApplySuggestions {
        comments: vec![ReviewCommentId::from(c)],
        expected_head: head_of(&env, &pr).await,
        message: Some("Take bob's fix".into()),
    };
    let e = env
        .alice
        .apply_suggestions(&env.ws, &pr, &apply)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Code::HeadNotWritable);
    assert_eq!(details(&e)["repo"], "someone/fork");
    assert!(
        !env.gh
            .writes()
            .iter()
            .any(|(f, _)| f == "createCommitOnBranch")
    );
    Ok(())
}
