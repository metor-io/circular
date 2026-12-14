//! Pull-request review, phase 2 (plan 16 §12): revisions with their merge bases, files, hunks
//! and blob ids; force pushes, rebases and base changes; reconstruction; reconciliation of a
//! missed push; the blob cache's prefetch and pruning; and the blob routes. `db_pulls_` tests
//! exercise sync, `db_api_pulls_` ones the API and watch streams.

mod support;

use circular_types::api::{AnyEvent, UpdateWorkspace, WatchFrame};
use circular_types::codes::Code;
use circular_types::pull::{FileStatus, Hunk, PullHead, ReviewConfig, RevisionKind};
use circular_types::*;
use sqlx::PgPool;
use support::*;

const LIB: &str = "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n";
const LIB2: &str = "1\n2\n3\n4\nfive\n6\n7\n8\n9\n10\n";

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

async fn head(env: &Env, pull: &str) -> PullHead {
    let payload: serde_json::Value =
        sqlx::query_scalar("SELECT payload FROM objects WHERE type = 'pull_request' AND id = $1")
            .bind(pull)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    serde_json::from_value(payload).unwrap()
}

/// A pull request's revisions, oldest first.
async fn revisions(env: &Env, pull: &str) -> Vec<(RevisionId, PullRevision)> {
    let rows: Vec<(String, serde_json::Value)> = sqlx::query_as(
        "SELECT id, payload FROM objects WHERE type = 'pull_revision' AND payload->>'pull' = $1
         ORDER BY (payload->>'ordinal')::int",
    )
    .bind(pull)
    .fetch_all(&env.pool)
    .await
    .unwrap();
    rows.into_iter()
        .map(|(id, p)| (RevisionId::parse(&id).unwrap(), serde_json::from_value(p).unwrap()))
        .collect()
}

async fn blob_rows(env: &Env) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM git_blobs")
        .fetch_one(&env.pool)
        .await
        .unwrap()
}

async fn has_blob(env: &Env, oid: &str) -> bool {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM git_blobs WHERE oid = $1)")
        .bind(oid)
        .fetch_one(&env.pool)
        .await
        .unwrap()
}

/// Opens pull request `n` from `branch` onto `main`, after `main` gets a library, two plain
/// files and a `.gitattributes`, and delivers `opened`.
async fn opened(env: &mut Env, n: u64, branch: &str) -> String {
    let repo = env.repo.clone();
    env.gh.push_file(&repo, "main", "src/lib.rs", LIB);
    env.gh.push_file(&repo, "main", "old.txt", "keep me\n");
    env.gh.push_file(&repo, "main", "gone.txt", "bye\n");
    env.gh.push_file(&repo, "main", ".gitattributes", "gen/** linguist-generated\n");
    let pr = env.gh.add_pr(&repo, n, "Feature", "main", branch);
    let payload = env.gh.pr_payload(&pr, "opened");
    env.deliver("pull_request", payload).await;
    pr
}

#[sqlx::test(migrations = false)]
async fn db_pulls_push_records_revision(pool: PgPool) -> R {
    let mut env = with_reviews(pool).await;
    let pr = opened(&mut env, 70, "feat").await;
    let main = env.gh.head(&env.repo, "main").unwrap();

    // First sight: revision 1 at the head, on the base's tip.
    let revs = revisions(&env, &pr).await;
    assert_eq!(revs.len(), 1);
    let (first_id, first) = &revs[0];
    assert_eq!((first.ordinal, first.kind), (1, RevisionKind::Opened));
    assert_eq!(first.merge_base, main);
    assert_eq!(first.base_tip, main);
    assert_eq!(first.files.len(), 1);
    assert_eq!(first.files[0].path, "pr-70.txt");
    assert_eq!(first.files[0].status, FileStatus::Added);
    assert_eq!(first.files[0].base_blob, None);
    let h = head(&env, &pr).await;
    assert_eq!((h.revision.as_ref(), h.revisions), (Some(first_id), 1));
    assert_eq!(h.merge_base.as_deref(), Some(main.as_str()));

    // A push: an edit, a rename, a deletion, generated files and a binary.
    let (before, after) = env.gh.push_pr(
        &pr,
        &[
            ("src/lib.rs", Some(LIB2)),
            ("old.txt", None),
            ("new.txt", Some("keep me\n")),
            ("gone.txt", None),
            ("gen/out.rs", Some("x\n")),
            ("Cargo.lock", Some("lock\n")),
            ("img.bin", Some("\0png")),
        ],
    );
    let payload = env.gh.synchronize_payload(&pr, &before, &after);
    env.deliver("pull_request", payload).await;

    let revs = revisions(&env, &pr).await;
    assert_eq!(revs.len(), 2);
    let (second_id, second) = &revs[1];
    assert_eq!((second.ordinal, second.kind), (2, RevisionKind::Push));
    assert_eq!(second.head, after);
    assert_eq!(second.merge_base, main);
    assert_eq!(second.pushed_by, Some(UserId::from("U_sender".to_owned())));
    let paths: Vec<&str> = second.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(
        paths,
        ["Cargo.lock", "gen/out.rs", "gone.txt", "img.bin", "new.txt", "pr-70.txt", "src/lib.rs"]
    );
    let file = |p: &str| second.files.iter().find(|f| f.path == p).unwrap();

    let lib = file("src/lib.rs");
    assert_eq!(lib.status, FileStatus::Modified);
    assert_eq!((lib.additions, lib.deletions), (1, 1));
    assert_eq!(
        lib.hunks.as_deref(),
        Some(&[Hunk { old_start: 2, old_lines: 7, new_start: 2, new_lines: 7 }][..])
    );
    assert!(!lib.generated && !lib.binary);
    assert_eq!(lib.size, LIB2.len() as u64);
    let renamed = file("new.txt");
    assert_eq!(renamed.status, FileStatus::Renamed);
    assert_eq!(renamed.previous_path.as_deref(), Some("old.txt"));
    assert!(renamed.base_blob.is_some() && renamed.base_blob == renamed.head_blob);
    let gone = file("gone.txt");
    assert_eq!(gone.status, FileStatus::Removed);
    assert!(gone.base_blob.is_some() && gone.head_blob.is_none());
    assert!(file("gen/out.rs").generated, "linguist-generated in .gitattributes");
    assert!(file("Cargo.lock").generated, "a known lockfile");
    let bin = file("img.bin");
    assert!(bin.binary);
    assert_eq!(bin.hunks, None, "file-level comments only");

    // The blob ids name the merge base's and the head's contents.
    let repo = RepoId::from(env.repo.clone());
    let base = env.alice.blob(&env.ws, &repo, lib.base_blob.as_deref().unwrap()).await?;
    let new = env.alice.blob(&env.ws, &repo, lib.head_blob.as_deref().unwrap()).await?;
    assert_eq!((base.as_slice(), new.as_slice()), (LIB.as_bytes(), LIB2.as_bytes()));

    // The pull request points at the new revision.
    let h = head(&env, &pr).await;
    assert_eq!((h.revision.as_ref(), h.revisions), (Some(second_id), 2));

    // Prefetch stored the text blobs, and skipped generated and binary ones.
    assert!(has_blob(&env, lib.base_blob.as_deref().unwrap()).await);
    assert!(has_blob(&env, gone.base_blob.as_deref().unwrap()).await);
    assert!(!has_blob(&env, file("gen/out.rs").head_blob.as_deref().unwrap()).await);
    assert!(!has_blob(&env, file("Cargo.lock").head_blob.as_deref().unwrap()).await);
    assert!(!has_blob(&env, bin.head_blob.as_deref().unwrap()).await);
    // "1\n", "bye\n", "keep me\n", LIB and LIB2.
    assert_eq!(blob_rows(&env).await, 5);

    // Redelivered, the same head records nothing new.
    let payload = env.gh.synchronize_payload(&pr, &before, &after);
    env.deliver("pull_request", payload).await;
    assert_eq!(revisions(&env, &pr).await.len(), 2);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_pulls_force_push_rebase_and_base_change(pool: PgPool) -> R {
    let mut env = with_reviews(pool).await;
    let pr = opened(&mut env, 71, "feat").await;
    let repo = env.repo.clone();
    let first_base = env.gh.head(&repo, "main").unwrap();

    // A rewrite of the branch is a force push.
    let (before, after) = env.gh.force_push_pr(&pr, &[("src/lib.rs", Some(LIB2))]);
    let payload = env.gh.synchronize_payload(&pr, &before, &after);
    env.deliver("pull_request", payload).await;
    let revs = revisions(&env, &pr).await;
    assert_eq!(revs[1].1.kind, RevisionKind::ForcePush);
    assert_eq!(revs[1].1.merge_base, first_base);

    // A rebase onto a moved base is a force push with a new merge base.
    let moved = env.gh.push_file(&repo, "main", "upstream.txt", "new upstream\n");
    let (before, after) = env.gh.rebase_pr(&pr);
    let payload = env.gh.synchronize_payload(&pr, &before, &after);
    env.deliver("pull_request", payload).await;
    let revs = revisions(&env, &pr).await;
    assert_eq!(revs.len(), 3);
    let (rebased_id, rebased) = &revs[2];
    assert_eq!((rebased.kind, rebased.ordinal), (RevisionKind::ForcePush, 3));
    assert_eq!(rebased.merge_base, moved);
    assert!(rebased.files.iter().all(|f| f.path != "upstream.txt"), "upstream changes aren't the PR's");
    let h = head(&env, &pr).await;
    assert_eq!(h.revision.as_ref(), Some(rebased_id));
    assert_eq!(h.merge_base.as_deref(), Some(moved.as_str()));

    // A stacked pull request retargeted from its parent's branch to main: same head, a new
    // merge base, recorded on the revision as a base change.
    let child = env.gh.add_pr(&repo, 72, "On top", "feat", "feat-2");
    let payload = env.gh.pr_payload(&child, "opened");
    env.deliver("pull_request", payload).await;
    let revs = revisions(&env, &child).await;
    assert_eq!(revs.len(), 1);
    assert_eq!(revs[0].1.merge_base, after, "the parent's head");
    assert_eq!(revs[0].1.files.len(), 1);
    let from = env.gh.retarget_pr(&child, "main");
    let payload = env.gh.pr_payload(&child, "edited");
    env.deliver("pull_request", payload).await;
    let payload = env.gh.base_changed_payload(&child, &from);
    env.deliver("pull_request", payload).await;
    let revs = revisions(&env, &child).await;
    assert_eq!(revs.len(), 1, "one head, one revision");
    assert_eq!(revs[0].1.kind, RevisionKind::BaseChanged);
    assert_eq!(revs[0].1.merge_base, moved);
    assert!(revs[0].1.files.iter().any(|f| f.path == "pr-71.txt"), "the parent's changes now show");
    assert_eq!(head(&env, &child).await.merge_base.as_deref(), Some(moved.as_str()));
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_pulls_reconstruction(pool: PgPool) -> R {
    let mut env = with_reviews(pool).await;
    let carol = env.gh.add_user("carol");
    let repo = env.repo.clone();
    env.gh.push_file(&repo, "main", "a.txt", "a\n");
    // History from before Circular saw the pull request: a review on the first head, a force
    // push, a push, then a force push away from a commit GitHub has since collected.
    let pr = env.gh.add_pr(&repo, 80, "Old", "main", "old");
    let h1 = env.gh.pr(&pr).head_oid;
    env.gh.add_pr_review(&pr, &carol, "COMMENTED", "First look");
    let (_, h2) = env.gh.force_push_pr(&pr, &[("a.txt", Some("b\n"))]);
    let (_, h3) = env.gh.push_pr(&pr, &[("c.txt", Some("c\n"))]);
    let (_, h4) = env.gh.force_push_pr(&pr, &[("d.txt", Some("d\n"))]);
    env.gh.forget_commit(&h3);

    let payload = env.gh.pr_payload(&pr, "reopened");
    env.deliver("pull_request", payload).await;
    let revs = revisions(&env, &pr).await;
    let got: Vec<(u32, &str, RevisionKind)> =
        revs.iter().map(|(_, r)| (r.ordinal, r.head.as_str(), r.kind)).collect();
    assert_eq!(
        got,
        [
            (1, h1.as_str(), RevisionKind::Reconstructed),
            (2, h4.as_str(), RevisionKind::Opened),
        ],
        "h2 was never a review's or a force push's before; h3 is gone"
    );
    assert!(revs[0].1.observed_at < revs[1].1.observed_at, "dated by commit");
    assert_ne!(h2, h1);
    assert_eq!(head(&env, &pr).await.revisions, 2);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_pulls_hourly_reconciliation_repairs_a_missed_push(pool: PgPool) -> R {
    let mut env = with_reviews(pool).await;
    let pr = opened(&mut env, 73, "feat").await;
    env.sync.incremental(&env.ws, FieldSource::Reconcile).await?;
    env.sync.drain().await?;

    // A push with no delivery.
    let (_, after) = env.gh.push_pr(&pr, &[("src/lib.rs", Some(LIB2))]);
    env.sync.incremental(&env.ws, FieldSource::Reconcile).await?;
    env.sync.drain().await?;
    let revs = revisions(&env, &pr).await;
    assert_eq!(revs.len(), 2);
    assert_eq!((revs[1].1.head.as_str(), revs[1].1.kind), (after.as_str(), RevisionKind::Push));
    assert_eq!(revs[1].1.pushed_by, None, "nobody known pushed it");
    let h = head(&env, &pr).await;
    assert_eq!(h.revision.as_ref(), Some(&revs[1].0));
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_pulls_large_pull_reads_its_file_listing(pool: PgPool) -> R {
    let mut env = with_reviews(pool).await;
    env.gh.set_compare_limit(2);
    let pr = opened(&mut env, 74, "feat").await;
    let (before, after) = env
        .gh
        .push_pr(&pr, &[("x.txt", Some("x\n")), ("y.txt", Some("y\n")), ("z.txt", Some("z\n"))]);
    env.gh.reset_calls();
    let payload = env.gh.synchronize_payload(&pr, &before, &after);
    env.deliver("pull_request", payload).await;
    assert!(env.gh.calls("rest:pulls") > 0, "past the compare's limit, the PR's files");
    let revs = revisions(&env, &pr).await;
    let current = &revs[1].1;
    assert_eq!(current.files.len(), 4);
    assert!(!current.truncated);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_pulls_blob_prefetch_and_pruning(pool: PgPool) -> R {
    let mut env = with_reviews(pool).await;
    let pr = opened(&mut env, 75, "feat").await;
    // Text over GraphQL's limit comes whole by REST.
    let big = "y".repeat(150_000);
    let (before, after) = env.gh.push_pr(&pr, &[("big.txt", Some(&big))]);
    env.gh.reset_calls();
    let payload = env.gh.synchronize_payload(&pr, &before, &after);
    env.deliver("pull_request", payload).await;
    assert!(env.gh.calls("rest:git/blobs") > 0);
    let revs = revisions(&env, &pr).await;
    let oid = revs[1].1.files.iter().find(|f| f.path == "big.txt").unwrap().head_blob.clone().unwrap();
    let len: i32 = sqlx::query_scalar("SELECT length(bytes) FROM git_blobs WHERE oid = $1")
        .bind(&oid)
        .fetch_one(&env.pool)
        .await?;
    assert_eq!(len, 150_000);

    // Pruning: unread rows go unless an open pull request's recent revision names them.
    sqlx::query("INSERT INTO git_blobs (repo, oid, size, is_binary, bytes) VALUES ($1, 'orphan', 1, false, '\\x61')")
        .bind(&env.repo)
        .execute(&env.pool)
        .await?;
    sqlx::query("UPDATE git_blobs SET read_at = now() - interval '40 days'")
        .execute(&env.pool)
        .await?;
    let kept = blob_rows(&env).await - 1;
    assert_eq!(env.sync.prune_blobs().await?, 1);
    assert_eq!(blob_rows(&env).await, kept);
    assert!(!has_blob(&env, "orphan").await);

    // Reading marks a row read, at most hourly.
    let repo = RepoId::from(env.repo.clone());
    env.sync.stored_blobs(&repo, std::slice::from_ref(&oid)).await?;
    let fresh: bool = sqlx::query_scalar("SELECT read_at > now() - interval '1 minute' FROM git_blobs WHERE oid = $1")
        .bind(&oid)
        .fetch_one(&env.pool)
        .await?;
    assert!(fresh);

    // Closed, its blobs are only as safe as their last read.
    env.gh.with_pr(&pr, |p| p.state = "CLOSED".into());
    let payload = env.gh.pr_payload(&pr, "closed");
    env.deliver("pull_request", payload).await;
    assert_eq!(env.sync.prune_blobs().await?, (kept - 1) as u64);
    assert_eq!(blob_rows(&env).await, 1, "the one just read");
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_pulls_blob_routes(pool: PgPool) -> R {
    let mut env = with_reviews(pool).await;
    let pr = opened(&mut env, 76, "feat").await;
    let (before, after) = env.gh.push_pr(
        &pr,
        &[("src/lib.rs", Some(LIB2)), ("gen/out.rs", Some("generated\n"))],
    );
    let payload = env.gh.synchronize_payload(&pr, &before, &after);
    env.deliver("pull_request", payload).await;
    let revs = revisions(&env, &pr).await;
    let rev = &revs[1].1;
    let file = |p: &str| rev.files.iter().find(|f| f.path == p).unwrap();
    let lib = file("src/lib.rs").head_blob.clone().unwrap();
    let generated = file("gen/out.rs").head_blob.clone().unwrap();
    let repo = RepoId::from(env.repo.clone());

    // One blob: its bytes, cached for good.
    let url = env
        .base
        .join(&format!("api/v1/workspaces/{}/repos/{}/blobs/{lib}", env.ws, env.repo))?;
    let http = reqwest::Client::new();
    let token = env.alice.token().unwrap().to_owned();
    let resp = http.get(url.clone()).bearer_auth(&token).send().await?;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["etag"], format!("\"{lib}\"").as_str());
    assert!(resp.headers()["cache-control"].to_str()?.contains("immutable"));
    assert_eq!(resp.bytes().await?.as_ref(), LIB2.as_bytes());
    let resp = http
        .get(url)
        .bearer_auth(&token)
        .header("if-none-match", format!("\"{lib}\""))
        .send()
        .await?;
    assert_eq!(resp.status(), 304);

    // Many at once: cached, read through (generated files aren't prefetched) and missing.
    assert!(!has_blob(&env, &generated).await);
    let oids = vec![lib.clone(), generated.clone(), "0123456789abcdef0123456789abcdef01234567".to_owned()];
    let mut got = env.alice.blobs(&env.ws, &repo, &oids).await?;
    got.sort_by(|a, b| a.oid.cmp(&b.oid));
    assert_eq!(got.len(), 3);
    let by = |oid: &str| got.iter().find(|b| b.oid == oid).unwrap();
    assert_eq!(by(&lib).text.as_deref(), Some(LIB2));
    assert_eq!(by(&generated).text.as_deref(), Some("generated\n"));
    assert!(by("0123456789abcdef0123456789abcdef01234567").missing);
    assert!(has_blob(&env, &generated).await, "read through and kept");

    // A file at a commit, as an outdated thread needs.
    let at = env.alice.blob_at(&env.ws, &repo, &before, "src/lib.rs").await?;
    assert_eq!(at.oid, file("src/lib.rs").base_blob.clone().unwrap());
    let e = env.alice.blob_at(&env.ws, &repo, &before, "nope.rs").await.unwrap_err();
    assert_eq!(e.code(), Code::NotFound);

    // Over 10 MiB: never read.
    let huge = "z".repeat(10 * 1024 * 1024 + 1);
    let (before, after) = env.gh.push_pr(&pr, &[("huge.txt", Some(&huge))]);
    let payload = env.gh.synchronize_payload(&pr, &before, &after);
    env.deliver("pull_request", payload).await;
    let revs = revisions(&env, &pr).await;
    let huge_oid = revs[2].1.files.iter().find(|f| f.path == "huge.txt").unwrap().head_blob.clone().unwrap();
    let e = env.alice.blob(&env.ws, &repo, &huge_oid).await.unwrap_err();
    assert_eq!(e.code(), Code::BlobTooLarge);

    // Outside the replica's repos, or not a member: not found or forbidden.
    let other = RepoId::from(env.gh.add_repo(ORG, "web"));
    let e = env.alice.blob(&env.ws, &other, &lib).await.unwrap_err();
    assert_eq!(e.code(), Code::NotFound);
    let e = env.alice.blobs(&env.ws, &other, &oids).await.unwrap_err();
    assert_eq!(e.code(), Code::NotFound);
    let e = env.alice.blob(&env.ws, &repo, "ffffffffffffffffffffffffffffffffffffffff").await.unwrap_err();
    assert_eq!(e.code(), Code::NotFound);
    let e = env.mallory.blob(&env.ws, &repo, &lib).await.unwrap_err();
    assert_eq!(e.code(), Code::Forbidden);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_pulls_open_pull_delivers_revisions(pool: PgPool) -> R {
    let mut env = with_reviews(pool).await;
    let pr = opened(&mut env, 77, "feat").await;
    let id = PullId::from(pr.clone());
    let detail = env.alice.pull_detail(&env.ws, &id).await?;
    assert_eq!(detail.revisions.len(), 1);

    let r = env.replica(&env.alice).await;
    let mut w = env.alice.watch(&env.ws, Some(r.version));
    frames_until(&mut w, caught_up).await;
    // Opening loads what is stored through `detail`; the stream brings what comes after.
    w.open_pull(id.clone()).await?;
    env.wait_for(async |e| {
        sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT 1 FROM sync_targets WHERE kind = 'pull_body')")
            .fetch_one(&e.pool)
            .await
            .unwrap()
    })
    .await;
    env.sync.drain().await?;

    let (before, after) = env.gh.push_pr(&pr, &[("src/lib.rs", Some(LIB2))]);
    let payload = env.gh.synchronize_payload(&pr, &before, &after);
    env.deliver("pull_request", payload).await;
    frames_until(&mut w, |f| {
        matches!(f, WatchFrame::Event { event: AnyEvent::PullRevision(e) }
            if e.object().is_some_and(|o| o.spec.head == after && o.spec.ordinal == 2))
    })
    .await;
    let detail = env.alice.pull_detail(&env.ws, &id).await?;
    assert_eq!(detail.revisions.len(), 2);
    assert_eq!(detail.pull.spec.fields.revision.as_ref(), Some(&detail.revisions[1].id));
    Ok(())
}
