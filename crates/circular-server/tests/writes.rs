//! Writes to GitHub against the fake, driven by `circular-client` (plan 05 §10). They serve the
//! API and watch streams, so they share the serial `db_api_` group.

mod support;

use std::time::Duration;

use circular_github::fake::Content;
use circular_server::sync::JobConfig;
use circular_client::Replica;
use circular_types::api::{
    AnyEvent, CreateWorkspace, FieldRole, FindProject, UpdateWorkspace, WatchFrame,
};
use circular_types::codes::Code;
use circular_types::*;
use serde_json::json;
use sqlx::PgPool;
use support::*;

fn id<T: From<String>>(s: &str) -> T {
    T::from(s.to_owned())
}

fn status(env: &Env, name: &str) -> OptionId {
    OptionId::from(env.gh.option(&env.project, "Status", name))
}

/// Runs every queued job and refetch, without pauses between requests.
async fn run_jobs(env: &Env) {
    let config = JobConfig {
        workers: 1,
        batch: 20,
        pause: Duration::ZERO,
    };
    env.sync.drain_jobs(&env.auth, config).await.unwrap();
}

async fn stored_status(env: &Env, issue: &str) -> Option<OptionId> {
    let r = env.replica(&env.root).await;
    r.item_of(&id(issue)).and_then(|i| i.spec.status.clone())
}

fn set_status(option: OptionId) -> IssuePatch {
    IssuePatch {
        status: Some(Some(option)),
        ..IssuePatch::default()
    }
}

fn job_event(f: &WatchFrame) -> Option<&Object<WriteJob>> {
    match f {
        WatchFrame::Event {
            event: AnyEvent::WriteJob(e),
        } => e.object(),
        _ => None,
    }
}

#[sqlx::test(migrations = false)]
async fn db_api_write_inline(pool: PgPool) -> R {
    let env = Env::new(pool).await;
    let ((i1, item1), (i2, item2)) = (env.i1.clone(), env.i2.clone());
    let snapshot = env.replica(&env.root).await;
    let mut w = env.root.watch(&env.ws, Some(snapshot.version));
    env.gh.reset_calls();

    let patch = IssuePatch {
        title: Some("Renamed".into()),
        assignees: Some(SetEdit::Set(vec![id(&env.alice_id)])),
        status: Some(Some(status(&env, "In Progress"))),
        position: Some(Move {
            after: Some(id(&i2)),
        }),
        ..IssuePatch::default()
    };
    let r = env.alice.edit_issue(&env.ws, &id(&i1), &patch).await?;
    assert_eq!(r.issue.spec.title, "Renamed");
    assert_eq!(r.issue.spec.assignees, vec![id::<UserId>(&env.alice_id)]);
    assert_eq!(r.item.spec.status, Some(status(&env, "In Progress")));

    // GitHub holds it, written in one request as alice.
    assert_eq!(env.gh.issue_json(&i1)["title"], "Renamed");
    assert_eq!(env.gh.order(&env.project), vec![item2, item1]);
    assert_eq!(env.gh.calls("Batch"), 1);
    // The move stored its key after its new neighbour without paging the order (D111).
    assert_eq!(env.gh.calls("ProjectItemIds"), 0);
    let replica = env.replica(&env.root).await;
    let key = |issue: &str| replica.item_of(&id(issue)).map(|i| i.spec.position.clone());
    assert!(key(&i1) > key(&i2), "{:?} after {:?}", key(&i1), key(&i2));
    assert!(env.gh.writes().iter().all(|(_, actor)| *actor == env.alice_id));

    // The field log names alice and Circular.
    let (actor, source): (Option<String>, String) = sqlx::query_as(
        "SELECT actor, source FROM field_events WHERE object_id = $1 AND field = 'title'
         ORDER BY id DESC LIMIT 1",
    )
    .bind(&i1)
    .fetch_one(&env.pool)
    .await?;
    assert_eq!((actor.as_deref(), source.as_str()), (Some(env.alice_id.as_str()), "circular"));

    // Another member sees it on their stream.
    frames_until(&mut w, |f| issue_event(f, &i1)).await;

    // A field the workspace doesn't map is refused before GitHub is called.
    let err = env
        .alice
        .edit_issue(
            &env.ws,
            &id(&i1),
            &IssuePatch {
                estimate: Some(Some(2.0)),
                ..IssuePatch::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), Code::PatchInvalid);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_write_body(pool: PgPool) -> R {
    let mut env = Env::new(pool).await;
    let i1 = env.i1.0.clone();
    let issue: IssueId = id(&i1);
    let body = |base: &str, prose: &str| IssuePatch {
        body: Some(BodyEdit {
            base: base.into(),
            prose: prose.into(),
        }),
        ..IssuePatch::default()
    };
    let preds = |p: Vec<Predecessor>| IssuePatch {
        predecessors: Some(p),
        ..IssuePatch::default()
    };

    env.alice.edit_issue(&env.ws, &issue, &body("Body", "New body")).await?;
    assert_eq!(env.gh.issue_json(&i1)["body"], "New body");

    // Predecessors go in a block after the prose, which stays as it was.
    let pred = Predecessor {
        issue: IssueRef::parse(&format!("{ORG}/ci#2"))?,
        kind: LinkKind::Ss,
        lag_days: 2,
    };
    env.alice
        .edit_issue(&env.ws, &issue, &preds(vec![pred.clone()]))
        .await?;
    let written = env.gh.issue_json(&i1)["body"].as_str().unwrap().to_owned();
    assert!(written.starts_with("New body") && written.contains("<!-- circular"), "{written}");
    let full = env.alice.issue(&env.ws, &issue).await?;
    assert_eq!(full.spec.prose, "New body");
    assert_eq!(
        full.spec.meta,
        MetaState::Valid(Meta {
            predecessors: vec![pred.clone()]
        })
    );

    // A base GitHub no longer has is a conflict, with the current prose to merge into.
    env.gh.edit_issue(&i1, "First", "Changed on GitHub");
    let err = env
        .alice
        .edit_issue(&env.ws, &issue, &body("New body", "Mine"))
        .await
        .unwrap_err();
    assert_eq!(err.code(), Code::EditConflict);
    let circular_client::Error::Api { status, error } = err else {
        panic!("not an API error");
    };
    assert_eq!((status, error.details["prose"].as_str()), (409, Some("Changed on GitHub")));
    assert_eq!(env.gh.issue_json(&i1)["body"], "Changed on GitHub");

    // An empty set of predecessors removes the block.
    env.alice
        .edit_issue(&env.ws, &issue, &preds(vec![pred]))
        .await?;
    env.alice.edit_issue(&env.ws, &issue, &preds(Vec::new())).await?;
    assert_eq!(env.gh.issue_json(&i1)["body"], "Changed on GitHub");

    // An invalid block is refused until the edit resets it.
    env.gh
        .edit_issue(&i1, "First", "Text\n\n<!-- circular\nversion = 1\nnonsense\n-->\n");
    env.edit_issue(&i1).await;
    let err = env
        .alice
        .edit_issue(&env.ws, &issue, &preds(Vec::new()))
        .await
        .unwrap_err();
    assert_eq!(err.code(), Code::PatchInvalid);
    let reset = IssuePatch {
        reset_meta: true,
        ..preds(Vec::new())
    };
    env.alice.edit_issue(&env.ws, &issue, &reset).await?;
    assert_eq!(env.gh.issue_json(&i1)["body"], "Text");
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_write_forbidden(pool: PgPool) -> R {
    let env = Env::new(pool).await;
    let i1 = env.i1.0.clone();
    env.gh.deny_writes(&env.alice_id);
    let patch = IssuePatch {
        title: Some("Nope".into()),
        ..IssuePatch::default()
    };
    let err = env
        .alice
        .edit_issue(&env.ws, &id(&i1), &patch)
        .await
        .unwrap_err();
    assert_eq!(err.code(), Code::GithubForbidden);
    assert_eq!(env.gh.issue_json(&i1)["title"], "First");
    let stored = env.alice.issue(&env.ws, &id(&i1)).await?;
    assert_eq!(stored.spec.title, "First");
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_write_create_and_comments(pool: PgPool) -> R {
    let mut env = Env::new(pool).await;
    let create = |title: &str, patch: IssuePatch| CreateIssue {
        repo: id(&env.repo),
        title: title.into(),
        prose: "Made in Circular".into(),
        patch,
    };

    // No status: the first unstarted one, at the top of the board.
    let r = env
        .alice
        .create_issue(&env.ws, &create("Third", IssuePatch::default()))
        .await?;
    assert_eq!(r.issue.spec.title, "Third");
    assert_eq!(r.item.spec.status, Some(status(&env, "Todo")));
    assert_eq!(env.gh.order(&env.project)[0], r.item.id.as_str());
    let created = env.gh.issue_json(r.issue.id.as_str());
    assert_eq!(created["author"]["login"], "alice");
    assert_eq!(created["body"], "Made in Circular");
    assert!(
        env.gh
            .writes()
            .contains(&("addProjectV2ItemById".into(), "installation".into()))
    );

    let r = env
        .alice
        .create_issue(
            &env.ws,
            &create("Fourth", set_status(status(&env, "In Progress"))),
        )
        .await?;
    assert_eq!(r.item.spec.status, Some(status(&env, "In Progress")));

    // Auto-add picks up an issue opened on GitHub in a listed repo.
    let update = UpdateWorkspace {
        auto_add_repos: Some(vec![id(&env.repo)]),
        ..UpdateWorkspace::default()
    };
    env.root.update_workspace(&env.ws, &update).await?;
    let fresh = env.gh.add_issue(&env.repo, 50, "Fresh", "");
    env.deliver("issues", json!({"action": "opened", "issue": {"node_id": fresh}}))
        .await;
    run_jobs(&env).await;
    let r = env.replica(&env.root).await;
    assert!(r.item_of(&id(&fresh)).is_some());

    // Comments: add, edit, delete.
    let issue: IssueId = id(&env.i1.0);
    let c = env.alice.add_comment(&env.ws, &issue, "Hello").await?;
    assert_eq!(c.spec.body, "Hello");
    let c = env
        .alice
        .edit_comment(&env.ws, &issue, &c.id, "Hello again")
        .await?;
    assert_eq!(c.spec.body, "Hello again");
    assert_eq!(env.alice.comments(&env.ws, &issue).await?.len(), 1);
    env.alice.delete_comment(&env.ws, &issue, &c.id).await?;
    assert!(env.alice.comments(&env.ws, &issue).await?.is_empty());
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_write_bulk(pool: PgPool) -> R {
    let env = Env::new(pool).await;
    for n in 3..=45 {
        let issue = env.gh.add_issue(&env.repo, n, &format!("Issue {n}"), "Body");
        env.gh.add_item(&env.project, Content::Issue(issue));
    }
    env.sync.sweep_workspace(&env.ws).await?;
    env.sync.drain().await?;
    let snapshot = env.replica(&env.root).await;
    assert_eq!(snapshot.items.len(), 45);
    let mut issues: Vec<IssueId> = snapshot.issues.keys().cloned().collect();
    issues.push(id("I_missing"));
    let mut w = env.root.watch(&env.ws, Some(snapshot.version));

    let doing = status(&env, "In Progress");
    let bulk = BulkPatch {
        issues: issues.clone(),
        patch: set_status(doing.clone()),
    };
    let job = env.alice.bulk_edit(&env.ws, &bulk).await?;
    assert_eq!((job.spec.state, job.spec.total), (JobState::Queued, 46));
    env.gh.reset_calls();
    run_jobs(&env).await;

    // Three requests of at most 20 mutations; the missing issue fails alone.
    assert_eq!(env.gh.calls("Batch"), 3);
    let job = env.alice.job(&env.ws, &job.id).await?;
    assert_eq!((job.spec.state, job.spec.done), (JobState::Failed, 46));
    let failed: Vec<_> = job.spec.failures.iter().map(|f| f.issue.clone()).collect();
    assert_eq!(failed, vec![Some(id("I_missing"))]);
    assert!(
        snapshot
            .issues
            .keys()
            .all(|i| env.gh.item_json(snapshot.item_of(i).unwrap().id.as_str())["fieldValues"]
                .to_string()
                .contains(doing.as_str()))
    );

    // Progress arrives on the stream once per batch.
    let frames = frames_until(&mut w, |f| job_event(f).is_some_and(|j| j.spec.is_finished())).await;
    let progress: Vec<u32> = frames.iter().filter_map(job_event).map(|j| j.spec.done).collect();
    assert!(progress.contains(&20) && progress.contains(&40), "{progress:?}");

    // Retry runs only what failed.
    let retried = env.alice.retry_job(&env.ws, &job.id).await?;
    assert_eq!((retried.spec.state, retried.spec.total), (JobState::Queued, 1));
    run_jobs(&env).await;
    let job = env.alice.job(&env.ws, &job.id).await?;
    assert_eq!((job.spec.state, job.spec.failures.len()), (JobState::Failed, 1));

    // A canceled job writes nothing.
    let i1: IssueId = id(&env.i1.0);
    let todo = BulkPatch {
        issues: vec![i1.clone()],
        patch: set_status(status(&env, "Todo")),
    };
    let canceled = env.alice.bulk_edit(&env.ws, &todo).await?;
    let canceled = env.alice.cancel_job(&env.ws, &canceled.id).await?;
    assert_eq!(canceled.spec.state, JobState::Canceled);
    run_jobs(&env).await;
    assert_eq!(stored_status(&env, &env.i1.0).await, Some(doing.clone()));

    // A lease held by a worker that died is taken over once it runs out.
    let job = env.alice.bulk_edit(&env.ws, &todo).await?;
    sqlx::query("UPDATE write_job_leases SET leased_until = now() + interval '1 hour' WHERE job = $1")
        .bind(job.id.as_str())
        .execute(&env.pool)
        .await?;
    run_jobs(&env).await;
    assert_eq!(env.alice.job(&env.ws, &job.id).await?.spec.state, JobState::Queued);
    sqlx::query("UPDATE write_job_leases SET leased_until = now() - interval '1 second' WHERE job = $1")
        .bind(job.id.as_str())
        .execute(&env.pool)
        .await?;
    run_jobs(&env).await;
    assert_eq!(env.alice.job(&env.ws, &job.id).await?.spec.state, JobState::Done);
    assert_eq!(stored_status(&env, &env.i1.0).await, Some(status(&env, "Todo")));
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_write_status_sync(pool: PgPool) -> R {
    let mut env = Env::new(pool).await;
    let (i1, i2) = (env.i1.0.clone(), env.i2.0.clone());
    let (todo, doing, done) = (
        status(&env, "Todo"),
        status(&env, "In Progress"),
        status(&env, "Done"),
    );

    // Done in Circular closes the issue as completed, with the installation token.
    env.alice
        .edit_issue(&env.ws, &id(&i1), &set_status(done.clone()))
        .await?;
    run_jobs(&env).await;
    let gh = env.gh.issue_json(&i1);
    assert_eq!((gh["state"].as_str(), gh["stateReason"].as_str()), (Some("CLOSED"), Some("COMPLETED")));
    assert!(env.gh.writes().contains(&("closeIssue".into(), "installation".into())));

    // Moving out of done reopens it.
    env.alice
        .edit_issue(&env.ws, &id(&i1), &set_status(doing.clone()))
        .await?;
    run_jobs(&env).await;
    assert_eq!(env.gh.issue_json(&i1)["state"], "OPEN");

    // Closed on GitHub as not planned, with no canceled status: the default done.
    env.alice
        .edit_issue(&env.ws, &id(&i2), &set_status(doing.clone()))
        .await?;
    env.gh.close_issue(&i2, Some("NOT_PLANNED"));
    env.edit_issue(&i2).await;
    run_jobs(&env).await;
    assert_eq!(stored_status(&env, &i2).await, Some(done.clone()));
    assert_eq!(env.gh.issue_json(&i2)["state"], "CLOSED");

    // Reopened on GitHub: back to the status before done (D90).
    env.gh.reopen_issue(&i2);
    env.edit_issue(&i2).await;
    run_jobs(&env).await;
    assert_eq!(stored_status(&env, &i2).await, Some(doing.clone()));

    // With no earlier status, reopening goes to the first unstarted one.
    let i3 = env.gh.add_issue(&env.repo, 3, "Third", "");
    let item3 = env.gh.add_item(&env.project, Content::Issue(i3.clone()));
    env.gh.set_select(&item3, &env.gh.field(&env.project, "Status"), done.as_str());
    env.gh.close_issue(&i3, Some("COMPLETED"));
    env.item_event("created", &item3).await;
    env.gh.reopen_issue(&i3);
    env.edit_issue(&i3).await;
    run_jobs(&env).await;
    assert_eq!(stored_status(&env, &i3).await, Some(todo));

    // Everything agrees now: nothing is left to queue.
    let open: i64 = sqlx::query_scalar("SELECT count(*) FROM write_job_leases")
        .fetch_one(&env.pool)
        .await?;
    assert_eq!(open, 0);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_write_reassert(pool: PgPool) -> R {
    let mut env = Env::new(pool).await;
    let (i1, item1) = env.i1.clone();
    let field = env.gh.field(&env.project, "Status");
    let (todo, doing) = (status(&env, "Todo"), status(&env, "In Progress"));
    env.alice
        .edit_issue(&env.ws, &id(&i1), &set_status(doing.clone()))
        .await?;

    // A workflow overwrites the status within the window: Circular writes it back once.
    env.gh.set_select(&item1, &field, todo.as_str());
    env.item_event("edited", &item1).await;
    run_jobs(&env).await;
    assert_eq!(stored_status(&env, &i1).await, Some(doing.clone()));

    // A second overwrite wins.
    env.gh.set_select(&item1, &field, todo.as_str());
    env.item_event("edited", &item1).await;
    run_jobs(&env).await;
    assert_eq!(stored_status(&env, &i1).await, Some(todo));
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_write_fields(pool: PgPool) -> R {
    let env = Env::new(pool).await;
    let roles = vec![
        FieldRole::Priority,
        FieldRole::Estimate,
        FieldRole::Start,
        FieldRole::Target,
        FieldRole::Cycle,
    ];
    let job = env
        .root
        .create_fields(&env.ws, &CreateFields { roles })
        .await?;
    run_jobs(&env).await;
    assert_eq!(env.root.job(&env.ws, &job.id).await?.spec.state, JobState::Done);
    let ws = env.root.workspace(&env.ws).await?.spec;
    let m = &ws.mapping;
    assert_eq!(m.priority.as_ref().map(|p| p.options.len()), Some(4));
    assert!(m.estimate.is_some() && m.start.is_some() && m.target.is_some() && m.cycle.is_some());
    assert!(!ws.iterations.is_empty());

    // Admins read the Project's fields with their options, to remap priority levels; members
    // can't.
    let fields = env.root.project_fields(&env.ws).await?;
    let priority = fields.iter().find(|f| Some(&f.id) == m.priority.as_ref().map(|p| &p.field)).expect("priority");
    assert_eq!(priority.options.len(), 4);
    assert!(env.alice.project_fields(&env.ws).await.is_err());

    // The new fields take edits.
    let patch = IssuePatch {
        priority: Some(Some(Priority::High)),
        estimate: Some(Some(2.0)),
        target: Some(Some("2027-03-01".parse()?)),
        cycle: Some(Some(ws.iterations[0].id.clone())),
        ..IssuePatch::default()
    };
    let r = env.alice.edit_issue(&env.ws, &id(&env.i1.0), &patch).await?;
    assert_eq!(r.item.spec.priority, Some(Priority::High));
    assert_eq!(r.item.spec.estimate, Some(2.0));
    assert_eq!(r.item.spec.cycle, Some(ws.iterations[0].id.clone()));

    // Settings list the Project's workflows; members can't read them.
    env.gh.add_workflow(&env.project, "Item closed", true);
    let workflows = env.root.workflows(&env.ws).await?;
    assert_eq!(
        workflows,
        vec![Workflow {
            name: "Item closed".into(),
            enabled: true
        }]
    );
    assert!(env.alice.workflows(&env.ws).await.is_err());
    Ok(())
}

/// Mapping another field as Status closes nothing: the items didn't move, the mapping did.
#[sqlx::test(migrations = false)]
async fn db_api_write_status_remap(pool: PgPool) -> R {
    let mut env = Env::new(pool).await;
    let (i1, item1) = env.i1.clone();
    let (i2, item2) = env.i2.clone();
    let stage = env.gh.add_select_field(&env.project, "Stage", &["Todo", "Done"]);
    let done = env.gh.option(&env.project, "Stage", "Done");
    env.gh.set_select(&item1, &stage, &done);
    env.item_event("edited", &item1).await;

    let mut mapping = env.replica(&env.root).await.workspace.expect("workspace").spec.mapping;
    mapping.status = Some(id(&stage));
    let update = UpdateWorkspace {
        mapping: Some(mapping),
        ..UpdateWorkspace::default()
    };
    env.root.update_workspace(&env.ws, &update).await?;
    env.sync.sweep_workspace(&env.ws).await?;
    env.sync.drain().await?;
    run_jobs(&env).await;
    assert_eq!(stored_status(&env, &i1).await, Some(id(&done)));
    assert_eq!(env.gh.issue_json(&i1)["state"], "OPEN");
    assert!(!env.gh.writes().iter().any(|(m, _)| m == "closeIssue"));

    // A move in the new field still closes.
    env.gh.set_select(&item2, &stage, &done);
    env.item_event("edited", &item2).await;
    run_jobs(&env).await;
    assert_eq!(env.gh.issue_json(&i2)["state"], "CLOSED");
    Ok(())
}

/// A bulk edit naming more issues than `max_bulk_issues` is refused before anything is queued.
#[sqlx::test(migrations = false)]
async fn db_api_write_bulk_cap(pool: PgPool) -> R {
    let env = Env::new(pool).await;
    let bulk = |n: usize| BulkPatch {
        issues: (0..n).map(|i| id(&format!("I_{i}"))).collect(),
        patch: set_status(status(&env, "In Progress")),
    };
    let err = env.alice.bulk_edit(&env.ws, &bulk(201)).await.unwrap_err();
    assert_eq!(err.code(), Code::BulkTooLarge);
    assert_eq!(env.count("write_job").await, 0);
    let job = env.alice.bulk_edit(&env.ws, &bulk(200)).await?;
    assert_eq!(job.spec.total, 200);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_write_status_sync_shared(pool: PgPool) -> R {
    let mut env = Env::new(pool).await;
    let i1 = env.i1.0.clone();

    // A second workspace whose Project also holds the first issue (D55).
    let other = env
        .gh
        .add_project(ORG, 2, "Other", &["Todo", "In Progress", "Done"]);
    env.gh.add_item(&other, Content::Issue(i1.clone()));
    let find = FindProject {
        owner: ORG.into(),
        number: 2,
    };
    let c = env.root.find_project(&find).await?;
    let ws2 = env
        .root
        .create_workspace(&CreateWorkspace {
            name: "Other".into(),
            slug: None,
            project: find,
            mapping: c.mapping,
            statuses: c.statuses,
            default_done: c.default_done,
            estimate_scale: EstimateScale::default(),
            auto_add_repos: Vec::new(),
            create_fields: Vec::new(),
        })
        .await?
        .id;
    env.bootstrapped(&ws2).await;
    let done2 = OptionId::from(env.gh.option(&other, "Status", "Done"));
    let status_in = async |env: &Env, ws: &WorkspaceId| {
        let r = Replica::load(env.root.snapshot(ws).await.unwrap()).unwrap();
        r.item_of(&id(&i1)).and_then(|i| i.spec.status.clone())
    };

    // Done in one workspace closes the issue once; the other workspace's status follows.
    env.alice
        .edit_issue(&env.ws, &id(&i1), &set_status(status(&env, "Done")))
        .await?;
    run_jobs(&env).await;
    let closes = env
        .gh
        .writes()
        .iter()
        .filter(|(f, _)| f == "closeIssue")
        .count();
    assert_eq!(closes, 1);
    assert_eq!(env.gh.issue_json(&i1)["state"], "CLOSED");
    assert_eq!(status_in(&env, &ws2).await, Some(done2));

    // Reopened on GitHub: each workspace moves its own item back.
    env.gh.reopen_issue(&i1);
    env.edit_issue(&i1).await;
    run_jobs(&env).await;
    let todo2 = OptionId::from(env.gh.option(&other, "Status", "Todo"));
    assert_eq!(status_in(&env, &env.ws).await, Some(status(&env, "Todo")));
    assert_eq!(status_in(&env, &ws2).await, Some(todo2));
    let reopens = env
        .gh
        .writes()
        .iter()
        .filter(|(f, _)| f == "reopenIssue")
        .count();
    assert_eq!(reopens, 0, "GitHub reopened it; Circular shouldn't");
    Ok(())
}
