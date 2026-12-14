//! Sync against the fake GitHub (plan 02 §8.1). Each test runs in its own database.

use std::collections::BTreeMap;

use circular_github::fake::{self, Content, FakeGitHub};
use circular_server::db::{Tx, migrate};
use circular_server::sync::{SyncConfig, SyncEngine};
use circular_types::*;
use http::StatusCode;
use serde_json::{Value, json};
use sqlx::PgPool;

type R = Result<(), Box<dyn std::error::Error + Send + Sync>>;

struct Env {
    gh: FakeGitHub,
    sync: SyncEngine,
    pool: PgPool,
    ws: WorkspaceId,
    project: String,
    repo: String,
    deliveries: u32,
}

impl Env {
    /// A migrated database, a fake org with one repo and a Project whose Status field has
    /// Todo, In Progress and Done, and a workspace for it.
    async fn new(pool: PgPool) -> Self {
        migrate(&pool).await.unwrap();
        let gh = FakeGitHub::start().await;
        let repo = gh.add_repo("metor-io", "ci");
        let project = gh.add_project("metor-io", 1, "Roadmap", &["Todo", "In Progress", "Done"]);
        let ws = WorkspaceId::from_ulid(ulid::Ulid::new());
        let spec = Workspace {
            name: "Metor".into(),
            slug: Default::default(),
            former_slugs: Vec::new(),
            project: ProjectRef {
                id: ProjectId::from(project.clone()),
                owner: "metor-io".into(),
                number: 1,
                title: "Roadmap".into(),
            },
            installation_id: fake::INSTALLATION,
            mapping: FieldMapping {
                status: Some(FieldId::from(gh.field(&project, "Status"))),
                ..FieldMapping::default()
            },
            statuses: Vec::new(),
            default_done: None,
            iterations: Vec::new(),
            estimate_scale: EstimateScale::default(),
            auto_add_repos: Vec::new(),
            access: Default::default(),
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
        Self {
            gh,
            sync,
            pool,
            ws,
            project,
            repo,
            deliveries: 0,
        }
    }

    /// Adds an issue to the repo and the board.
    fn issue_on_board(&self, number: u64, title: &str) -> (String, String) {
        let issue = self.gh.add_issue(&self.repo, number, title, "Body");
        let item = self
            .gh
            .add_item(&self.project, Content::Issue(issue.clone()));
        (issue, item)
    }

    /// Sends a signed delivery with a fresh id and returns the status `receive` answered.
    async fn deliver(&mut self, event: &str, mut payload: Value) -> StatusCode {
        self.deliveries += 1;
        payload["installation"] = json!({"id": fake::INSTALLATION});
        payload["sender"] = json!({"node_id": "U_sender", "login": "sender"});
        let id = format!("delivery-{}", self.deliveries);
        let (headers, body) = FakeGitHub::delivery(&id, event, &payload);
        self.sync.receive(&headers, &body).await
    }

    async fn get<T: Spec>(&self, id: &str) -> Option<Object<T>> {
        const SQL: &str = "SELECT id, type::text AS type, workspace, version, payload, created_at, updated_at \
             FROM objects WHERE id = $1 AND type = $2::object_type";
        let row = sqlx::query_as::<_, circular_server::db::ObjectRow>(SQL)
            .bind(id)
            .bind(T::TYPE.as_str())
            .fetch_optional(&self.pool)
            .await
            .unwrap();
        row.map(|r| Object::try_from(r).unwrap())
    }

    async fn count(&self, ty: &str) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM objects WHERE type = $1::object_type")
            .bind(ty)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    /// Item id to position, for the workspace.
    async fn positions(&self) -> BTreeMap<String, String> {
        sqlx::query_as::<_, (String, String)>(
            "SELECT id, payload->>'position' FROM objects WHERE type = 'project_item'",
        )
        .fetch_all(&self.pool)
        .await
        .unwrap()
        .into_iter()
        .collect()
    }

    async fn versions(&self) -> BTreeMap<String, i64> {
        sqlx::query_as::<_, (String, i64)>("SELECT id, version FROM objects")
            .fetch_all(&self.pool)
            .await
            .unwrap()
            .into_iter()
            .collect()
    }
}

fn issue_payload(action: &str, id: &str) -> Value {
    json!({"action": action, "issue": {"node_id": id}})
}

fn item_payload(action: &str, item: &str, project: &str, content: &str) -> Value {
    json!({"action": action, "projects_v2_item": {
        "node_id": item, "project_node_id": project, "content_type": content}})
}

/// Item ids sorted by position, compared bytewise as the keys require.
fn board(positions: &BTreeMap<String, String>) -> Vec<String> {
    let mut v: Vec<(&String, &String)> = positions.iter().collect();
    v.sort_by(|a, b| a.1.as_bytes().cmp(b.1.as_bytes()));
    v.into_iter().map(|(id, _)| id.clone()).collect()
}

#[sqlx::test(migrations = false)]
async fn db_sync_bootstrap(pool: PgPool) -> R {
    let env = Env::new(pool).await;
    let ann = env.gh.add_user("ann");
    let bug = env.gh.add_label(&env.repo, "bug", "d73a4a");
    let (i1, it1) = env.issue_on_board(1, "First");
    let (i2, it2) = env.issue_on_board(2, "Second");
    let (i3, it3) = env.issue_on_board(3, "Third");
    env.gh.add_item(&env.project, Content::PullRequest);
    env.gh.add_item(&env.project, Content::Draft);
    env.gh
        .set_people_and_labels(&i1, Some(&ann), &[&ann], &[&bug], None);
    env.gh.add_comment(&i1, Some(&ann), "Looks good");
    env.gh.add_comment(&i1, None, "From a ghost");
    let todo = env.gh.option(&env.project, "Status", "Todo");
    env.gh
        .set_select(&it2, &env.gh.field(&env.project, "Status"), &todo);
    env.gh.close_issue(&i3, Some("NOT_PLANNED"));

    env.sync.bootstrap(&env.ws).await?;

    assert_eq!(env.count("project_item").await, 3);
    assert_eq!(env.count("issue").await, 3);
    assert_eq!(env.count("comment").await, 2);
    assert_eq!(env.count("repo").await, 1);
    assert_eq!(env.count("user").await, 1);
    assert_eq!(env.count("label").await, 1);

    let ws = env.get::<Workspace>(env.ws.as_str()).await.unwrap();
    let cats: Vec<_> = ws
        .spec
        .statuses
        .iter()
        .map(|s| (s.name.as_str(), s.category))
        .collect();
    assert_eq!(
        cats,
        [
            ("Todo", StatusCategory::Unstarted),
            ("In Progress", StatusCategory::Started),
            ("Done", StatusCategory::Done),
        ]
    );

    let first = env.get::<Issue>(&i1).await.unwrap().spec;
    assert_eq!(first.title, "First");
    assert_eq!(
        first.author.as_ref().map(UserId::as_str),
        Some(ann.as_str())
    );
    assert_eq!(first.labels.len(), 1);
    assert_eq!(first.comment_count, 2);
    let third = env.get::<Issue>(&i3).await.unwrap().spec;
    assert_eq!(
        third.state,
        IssueState::Closed {
            reason: CloseReason::NotPlanned
        }
    );
    let item2 = env.get::<ProjectItem>(&it2).await.unwrap().spec;
    assert_eq!(
        item2.status.as_ref().map(OptionId::as_str),
        Some(todo.as_str())
    );
    assert_eq!(item2.issue.as_str(), i2);

    // The board keeps GitHub's order, with short evenly spaced keys.
    assert_eq!(board(&env.positions().await), [it1, it2, it3]);

    // Field events record the first sync as reconciliation.
    let sources: Vec<String> =
        sqlx::query_scalar("SELECT DISTINCT source FROM field_events WHERE object_id = $1")
            .bind(&i1)
            .fetch_all(&env.pool)
            .await?;
    assert_eq!(sources, ["reconcile"]);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_sync_burst_coalesces(pool: PgPool) -> R {
    let mut env = Env::new(pool).await;
    let (i1, _) = env.issue_on_board(1, "First");
    env.sync.bootstrap(&env.ws).await?;
    env.gh.reset_calls();
    env.gh.edit_issue(&i1, "Renamed", "New body");
    for _ in 0..5 {
        assert_eq!(
            env.deliver("issues", issue_payload("edited", &i1)).await,
            StatusCode::ACCEPTED
        );
    }
    env.sync.drain().await?;
    assert_eq!(env.gh.calls("Issue"), 1);
    let issue = env.get::<Issue>(&i1).await.unwrap().spec;
    assert_eq!(
        (issue.title.as_str(), issue.prose.as_str()),
        ("Renamed", "New body")
    );
    // The write is attributed to the delivery's sender.
    let actors: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT actor FROM field_events WHERE object_id = $1 AND field = 'title' AND source = 'webhook'",
    )
    .bind(&i1)
    .fetch_all(&env.pool)
    .await?;
    assert_eq!(actors, [Some("U_sender".to_owned())]);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_sync_deliveries_are_checked_and_deduplicated(pool: PgPool) -> R {
    let env = Env::new(pool).await;
    let payload =
        json!({"action": "edited", "issue": {"node_id": "I_x"}, "installation": {"id": 1}});
    let (headers, body) = FakeGitHub::delivery("same-id", "issues", &payload);
    assert_eq!(
        env.sync.receive(&headers, &body).await,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        env.sync.receive(&headers, &body).await,
        StatusCode::ACCEPTED
    );
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM webhook_deliveries")
        .fetch_one(&env.pool)
        .await?;
    assert_eq!(n, 1);

    let mut tampered = body.clone();
    tampered.push(b' ');
    assert_eq!(
        env.sync.receive(&headers, &tampered).await,
        StatusCode::UNAUTHORIZED
    );
    let mut unsigned = headers.clone();
    unsigned.remove("x-hub-signature-256");
    assert_eq!(
        env.sync.receive(&unsigned, &body).await,
        StatusCode::UNAUTHORIZED
    );
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_sync_item_lifecycle(pool: PgPool) -> R {
    let mut env = Env::new(pool).await;
    let (_, it) = env.issue_on_board(1, "First");
    env.sync.bootstrap(&env.ws).await?;
    let project = env.project.clone();
    let status = env.gh.field(&project, "Status");
    let doing = env.gh.option(&project, "Status", "In Progress");

    env.gh.set_select(&it, &status, &doing);
    env.deliver(
        "projects_v2_item",
        item_payload("edited", &it, &project, "Issue"),
    )
    .await;
    env.sync.drain().await?;
    let item = env.get::<ProjectItem>(&it).await.unwrap().spec;
    assert_eq!(
        item.status.as_ref().map(OptionId::as_str),
        Some(doing.as_str())
    );

    env.gh.set_archived(&it, true);
    env.deliver(
        "projects_v2_item",
        item_payload("archived", &it, &project, "Issue"),
    )
    .await;
    env.sync.drain().await?;
    assert!(env.get::<ProjectItem>(&it).await.unwrap().spec.archived);

    env.gh.set_archived(&it, false);
    env.deliver(
        "projects_v2_item",
        item_payload("restored", &it, &project, "Issue"),
    )
    .await;
    env.sync.drain().await?;
    assert!(!env.get::<ProjectItem>(&it).await.unwrap().spec.archived);

    env.gh.delete_item(&it);
    env.deliver(
        "projects_v2_item",
        item_payload("deleted", &it, &project, "Issue"),
    )
    .await;
    env.sync.drain().await?;
    assert!(env.get::<ProjectItem>(&it).await.is_none());

    // A new item arrives, and its issue with it.
    let (i2, it2) = env.issue_on_board(2, "Second");
    env.deliver(
        "projects_v2_item",
        item_payload("created", &it2, &project, "Issue"),
    )
    .await;
    env.sync.drain().await?;
    assert!(env.get::<ProjectItem>(&it2).await.is_some());
    assert_eq!(env.get::<Issue>(&i2).await.unwrap().spec.title, "Second");

    // Pull requests and items of other Projects are ignored.
    let pr = env.gh.add_item(&project, Content::PullRequest);
    env.deliver(
        "projects_v2_item",
        item_payload("created", &pr, &project, "PullRequest"),
    )
    .await;
    env.deliver(
        "projects_v2_item",
        item_payload("created", "PVTI_other", "PVT_other", "Issue"),
    )
    .await;
    env.sync.drain().await?;
    assert_eq!(env.count("project_item").await, 1);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_sync_issue_transferred(pool: PgPool) -> R {
    let mut env = Env::new(pool).await;
    let other = env.gh.add_repo("metor-io", "elodin");
    let (moved, it) = env.issue_on_board(1, "Moves");
    let body = "Waits\n\n<!-- circular\nversion = 1\n\n[[predecessors]]\nissue = \"metor-io/ci#1\"\nkind = \"ss\"\n-->\n";
    let waiting = env.gh.add_issue(&env.repo, 2, "Waits", body);
    env.gh
        .add_item(&env.project, Content::Issue(waiting.clone()));
    env.gh.add_comment(&moved, None, "note");
    env.sync.bootstrap(&env.ws).await?;
    let old_ref = IssueRef::parse("metor-io/ci#1")?;
    assert_eq!(
        env.sync
            .resolve(&old_ref)
            .await?
            .map(|i| i.as_str().to_owned()),
        Some(moved.clone())
    );

    // Number 1 again in the new repo, so the new issue reuses a (repo, number) pair shape the
    // unique index sees.
    let new = env.gh.transfer_issue(&moved, &other, 1);
    let payload = json!({"action": "transferred", "issue": {"node_id": moved},
        "changes": {"new_issue": {"node_id": new}, "new_repository": {"node_id": other}}});
    env.deliver("issues", payload).await;
    env.sync.drain().await?;

    assert!(env.get::<Issue>(&moved).await.is_none());
    let issue = env.get::<Issue>(&new).await.unwrap().spec;
    assert_eq!(issue.former_refs, std::slice::from_ref(&old_ref));
    assert_eq!(issue.repo.as_str(), other);
    // The old reference still resolves, now to the new node.
    assert_eq!(
        env.sync
            .resolve(&old_ref)
            .await?
            .map(|i| i.as_str().to_owned()),
        Some(new.clone())
    );
    assert_eq!(
        env.get::<ProjectItem>(&it)
            .await
            .unwrap()
            .spec
            .issue
            .as_str(),
        new
    );
    // Comments moved with it under new ids.
    let comments: Vec<String> =
        sqlx::query_scalar("SELECT payload->'subject'->>'issue' FROM objects WHERE type = 'comment'")
            .fetch_all(&env.pool)
            .await?;
    assert_eq!(comments, std::slice::from_ref(&new));

    // A later transfer back to number 1 of the first repo is no collision either.
    let back = env.gh.transfer_issue(&new, &env.repo, 1);
    let payload = json!({"action": "transferred", "issue": {"node_id": new},
        "changes": {"new_issue": {"node_id": back}}});
    env.deliver("issues", payload).await;
    env.sync.drain().await?;
    let issue = env.get::<Issue>(&back).await.unwrap().spec;
    assert_eq!(issue.former_refs, [IssueRef::parse("metor-io/elodin#1")?]);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_sync_repo_renamed(pool: PgPool) -> R {
    let mut env = Env::new(pool).await;
    let (i1, _) = env.issue_on_board(4, "First");
    env.sync.bootstrap(&env.ws).await?;
    let repo = env.repo.clone();
    env.gh.rename_repo(&repo, "metor-io", "circular");
    env.deliver(
        "repository",
        json!({"action": "renamed", "repository": {"node_id": repo}}),
    )
    .await;
    env.sync.drain().await?;
    let r = env.get::<Repo>(&repo).await.unwrap().spec;
    assert_eq!(r.full_name(), "metor-io/circular");
    assert_eq!(r.former_names, ["metor-io/ci"]);
    let found = env.sync.resolve(&IssueRef::parse("metor-io/ci#4")?).await?;
    assert_eq!(found.map(|i| i.as_str().to_owned()), Some(i1));
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_sync_comments(pool: PgPool) -> R {
    let mut env = Env::new(pool).await;
    let (i1, _) = env.issue_on_board(1, "First");
    env.sync.bootstrap(&env.ws).await?;
    let bob = env.gh.add_user("bob");
    let c = env.gh.add_comment(&i1, Some(&bob), "Hello");
    let payload = json!({"action": "created", "issue": {"node_id": i1}, "comment": {"node_id": c}});
    env.deliver("issue_comment", payload).await;
    env.sync.drain().await?;
    let comment = env.get::<Comment>(&c).await.unwrap().spec;
    assert_eq!(comment.body, "Hello");
    assert_eq!(
        comment.author.as_ref().map(UserId::as_str),
        Some(bob.as_str())
    );
    assert_eq!(env.get::<Issue>(&i1).await.unwrap().spec.comment_count, 1);

    env.gh.delete_comment(&c);
    let payload = json!({"action": "deleted", "issue": {"node_id": i1}, "comment": {"node_id": c}});
    env.deliver("issue_comment", payload).await;
    env.sync.drain().await?;
    assert!(env.get::<Comment>(&c).await.is_none());
    assert_eq!(env.get::<Issue>(&i1).await.unwrap().spec.comment_count, 0);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_sync_reorder_rewrites_one_key(pool: PgPool) -> R {
    let mut env = Env::new(pool).await;
    let items: Vec<String> = (1..=5).map(|n| env.issue_on_board(n, "x").1).collect();
    env.sync.bootstrap(&env.ws).await?;
    let before = env.versions().await;
    // Drag the last card to the top.
    env.gh.move_item(&items[4], None);
    let project = env.project.clone();
    env.deliver(
        "projects_v2_item",
        item_payload("reordered", &items[4], &project, "Issue"),
    )
    .await;
    env.sync.drain().await?;
    let after = env.versions().await;
    let changed: Vec<&String> = after
        .iter()
        .filter(|(id, v)| before.get(*id) != Some(v))
        .map(|(id, _)| id)
        .collect();
    assert_eq!(changed, [&items[4]]);
    let expected = [&items[4], &items[0], &items[1], &items[2], &items[3]];
    assert_eq!(
        board(&env.positions().await).iter().collect::<Vec<_>>(),
        expected
    );
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_sync_incremental_finds_drift(pool: PgPool) -> R {
    let env = Env::new(pool).await;
    let (i1, _) = env.issue_on_board(1, "First");
    let (_, it2) = env.issue_on_board(2, "Second");
    env.sync.bootstrap(&env.ws).await?;
    // Changes whose webhooks were lost.
    env.gh.edit_issue(&i1, "Edited quietly", "Body");
    let (i3, it3) = env.issue_on_board(3, "Added quietly");
    env.gh.delete_item(&it2);
    let todo = env.gh.option(&env.project, "Status", "Todo");
    env.gh
        .set_select(&it3, &env.gh.field(&env.project, "Status"), &todo);

    env.sync
        .incremental(&env.ws, FieldSource::Reconcile)
        .await?;
    env.sync.drain().await?;
    assert_eq!(
        env.get::<Issue>(&i1).await.unwrap().spec.title,
        "Edited quietly"
    );
    assert_eq!(
        env.get::<Issue>(&i3).await.unwrap().spec.title,
        "Added quietly"
    );
    let item3 = env.get::<ProjectItem>(&it3).await.unwrap().spec;
    assert_eq!(
        item3.status.as_ref().map(OptionId::as_str),
        Some(todo.as_str())
    );
    assert!(env.get::<ProjectItem>(&it2).await.is_none());

    // A second pass with nothing new changes nothing.
    let before = env.versions().await;
    env.sync
        .incremental(&env.ws, FieldSource::Reconcile)
        .await?;
    env.sync.drain().await?;
    assert_eq!(env.versions().await, before);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_sync_sweep_collects_orphans(pool: PgPool) -> R {
    let env = Env::new(pool).await;
    let ann = env.gh.add_user("ann");
    let only = env.gh.add_label(&env.repo, "only-here", "000000");
    let (kept, _) = env.issue_on_board(1, "Kept");
    let (dropped, dropped_item) = env.issue_on_board(2, "Dropped");
    // A predecessor outside the board is mirrored and kept while something names it.
    let outside = env.gh.add_issue(&env.repo, 9, "Outside", "Body");
    let body = "Kept\n\n<!-- circular\nversion = 1\n\n[[predecessors]]\nissue = \"metor-io/ci#9\"\nkind = \"ss\"\n-->\n";
    env.gh.edit_issue(&kept, "Kept", body);
    env.gh
        .set_people_and_labels(&dropped, Some(&ann), &[], &[&only], None);
    env.gh.add_comment(&dropped, Some(&ann), "bye");
    env.sync.bootstrap(&env.ws).await?;
    assert!(env.get::<Issue>(&outside).await.is_some());
    assert_eq!(env.count("user").await, 1);

    // The issue leaves the board but stays on GitHub.
    env.gh.delete_item(&dropped_item);
    env.sync.full_sweep().await?;
    env.sync.drain().await?;
    assert!(env.get::<Issue>(&kept).await.is_some());
    assert!(env.get::<Issue>(&outside).await.is_some());
    assert!(env.get::<Issue>(&dropped).await.is_none());
    assert_eq!(env.count("comment").await, 0);
    assert_eq!(env.count("label").await, 0);
    assert_eq!(env.count("user").await, 0);
    assert_eq!(env.count("repo").await, 1);

    // Once nothing names it, the outside issue goes too.
    env.gh.edit_issue(&kept, "Kept", "No predecessors");
    env.sync.full_sweep().await?;
    assert!(env.get::<Issue>(&outside).await.is_none());
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_sync_new_status_option(pool: PgPool) -> R {
    let mut env = Env::new(pool).await;
    env.sync.bootstrap(&env.ws).await?;
    let project = env.project.clone();
    let canceled = env.gh.add_option(&project, "Status", "Won't do");
    let todo = env.gh.option(&project, "Status", "Todo");
    env.gh.remove_option(&project, "Status", &todo);
    env.deliver(
        "projects_v2",
        json!({"action": "edited", "projects_v2": {"node_id": project}}),
    )
    .await;
    env.sync.drain().await?;
    let ws = env.get::<Workspace>(env.ws.as_str()).await.unwrap().spec;
    let new = ws
        .statuses
        .iter()
        .find(|s| s.id.as_str() == canceled)
        .unwrap();
    assert_eq!(new.category, StatusCategory::Canceled);
    assert!(ws.statuses.iter().all(|s| s.id.as_str() != todo));
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_sync_noop_refetch_keeps_versions(pool: PgPool) -> R {
    let mut env = Env::new(pool).await;
    let (i1, it1) = env.issue_on_board(1, "First");
    env.gh.add_comment(&i1, None, "c");
    env.sync.bootstrap(&env.ws).await?;
    let before = env.versions().await;
    let project = env.project.clone();
    env.deliver("issues", issue_payload("edited", &i1)).await;
    env.deliver(
        "projects_v2_item",
        item_payload("edited", &it1, &project, "Issue"),
    )
    .await;
    env.deliver(
        "projects_v2",
        json!({"action": "edited", "projects_v2": {"node_id": project}}),
    )
    .await;
    env.sync.drain().await?;
    env.sync.full_sweep().await?;
    assert_eq!(env.versions().await, before);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_sync_label_edit_refreshes_issues(pool: PgPool) -> R {
    let mut env = Env::new(pool).await;
    let bug = env.gh.add_label(&env.repo, "bug", "d73a4a");
    let (i1, _) = env.issue_on_board(1, "First");
    env.gh.set_people_and_labels(&i1, None, &[], &[&bug], None);
    env.sync.bootstrap(&env.ws).await?;
    env.gh.rename_label(&bug, "defect");
    env.deliver(
        "label",
        json!({"action": "edited", "label": {"node_id": bug}}),
    )
    .await;
    env.sync.drain().await?;
    assert_eq!(env.get::<Label>(&bug).await.unwrap().spec.name, "defect");
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_sync_paging(pool: PgPool) -> R {
    let env = Env::new(pool).await;
    env.gh.set_page_size(2);
    let items: Vec<String> = (1..=5).map(|n| env.issue_on_board(n, "x").1).collect();
    let (i1, _) = (env.gh.add_issue(&env.repo, 9, "Many", "Body"), ());
    env.gh.add_item(&env.project, Content::Issue(i1.clone()));
    for n in 0..5 {
        env.gh.add_comment(&i1, None, &format!("c{n}"));
    }
    env.sync.bootstrap(&env.ws).await?;
    assert_eq!(env.count("project_item").await, 6);
    assert_eq!(env.count("comment").await, 5);
    assert_eq!(board(&env.positions().await)[..5], items[..]);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_sync_workers_end_to_end(pool: PgPool) -> R {
    let mut env = Env::new(pool).await;
    let (i1, _) = env.issue_on_board(1, "First");
    let handle = env.sync.spawn();
    // The scheduler runs the first sweep on its own.
    wait_for(|| async {
        let settled: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM sync_state WHERE last_full IS NOT NULL)
               AND NOT EXISTS (SELECT 1 FROM sync_targets)",
        )
        .fetch_one(&env.pool)
        .await
        .unwrap();
        settled && env.get::<Issue>(&i1).await.is_some()
    })
    .await;
    let calls = env.gh.calls("Issue");
    env.gh.edit_issue(&i1, "Through the workers", "Body");
    assert_eq!(
        env.deliver("issues", issue_payload("edited", &i1)).await,
        StatusCode::ACCEPTED
    );
    wait_for(|| async {
        env.get::<Issue>(&i1)
            .await
            .is_some_and(|i| i.spec.title == "Through the workers")
    })
    .await;
    assert_eq!(env.gh.calls("Issue"), calls + 1);
    handle.shutdown().await;
    let pending: i64 =
        sqlx::query_scalar("SELECT count(*) FROM webhook_deliveries WHERE processed_at IS NULL")
            .fetch_one(&env.pool)
            .await?;
    assert_eq!(pending, 0);
    Ok(())
}

/// Polls `f` for up to 15 seconds.
async fn wait_for<F, Fut>(f: F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = bool>,
{
    for _ in 0..150 {
        if f().await {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("condition not met in time");
}
