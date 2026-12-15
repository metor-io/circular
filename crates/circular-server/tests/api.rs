//! The HTTP API against the fake GitHub, driven by `circular-client` (plan 04 §9). Each test
//! serves the real router on an ephemeral port over its own database.

mod support;

use std::time::Duration;

use circular_client::{Client, Error, Replica, WatchEvent};
use circular_github::fake::Content;
use circular_server::db::{Tx, prune_events};
use circular_types::api::{
    AnyEvent, CreateWorkspace, FindProject, Invite, SetTeams, SnapshotLine, UpdateWorkspace,
    WatchFrame,
};
use circular_types::codes::Code;
use circular_types::*;
use serde_json::json;
use sqlx::PgPool;
use support::*;

#[sqlx::test(migrations = false)]
async fn db_api_signin_and_me(pool: PgPool) -> R {
    let env = Env::new(pool).await;
    let me = env.alice.me().await?;
    assert_eq!(me.login, "alice");
    assert!(!me.server_admin);
    assert_eq!(me.workspaces.len(), 1);
    assert_eq!(me.workspaces[0].role, Role::Member);
    let root = env.root.me().await?;
    assert!(root.server_admin);
    assert_eq!(root.workspaces[0].role, Role::Admin);

    let sessions = env.alice.sessions().await?;
    assert_eq!(sessions.len(), 1);
    assert!(sessions[0].current);
    env.alice.sign_out().await?;
    let e = env.alice.me().await.unwrap_err();
    assert!(e.is(Code::SessionEnded) || e.is(Code::Unauthenticated), "{e}");
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_setup(pool: PgPool) -> R {
    let env = Env::new(pool).await;
    // The candidate maps Status by name and lists what's missing.
    let c = env
        .root
        .find_project(&FindProject {
            owner: ORG.into(),
            number: 1,
        })
        .await?;
    assert_eq!(c.mapping.status.as_ref().map(FieldId::as_str), Some(env.gh.field(&env.project, "Status").as_str()));
    assert_eq!(c.statuses.len(), 3);
    assert!(c.default_done.is_some());
    assert!(!c.missing.is_empty());
    let e = env
        .root
        .find_project(&FindProject {
            owner: ORG.into(),
            number: 9,
        })
        .await
        .unwrap_err();
    assert!(e.is(Code::ProjectNotFound), "{e}");
    let e = env
        .root
        .find_project(&FindProject {
            owner: "nobody".into(),
            number: 1,
        })
        .await
        .unwrap_err();
    assert!(e.is(Code::AppNotInstalled), "{e}");

    // One workspace per Project.
    let e = env
        .root
        .create_workspace(&CreateWorkspace {
            name: "Again".into(),
            slug: None,
            project: FindProject {
                owner: ORG.into(),
                number: 1,
            },
            mapping: c.mapping.clone(),
            statuses: Vec::new(),
            default_done: None,
            estimate_scale: EstimateScale::default(),
            auto_add_repos: Vec::new(),
            create_fields: Vec::new(),
        })
        .await
        .unwrap_err();
    assert!(e.is(Code::BadRequest), "{e}");

    // Members can't create or configure.
    let e = env.alice.find_project(&FindProject { owner: ORG.into(), number: 1 }).await.unwrap_err();
    assert!(e.is(Code::Forbidden), "{e}");
    let rename = UpdateWorkspace {
        name: Some("Renamed".into()),
        ..UpdateWorkspace::default()
    };
    let e = env.alice.update_workspace(&env.ws, &rename).await.unwrap_err();
    assert!(e.is(Code::Forbidden), "{e}");

    // A bad mapping is refused.
    let mut bad = c.mapping.clone();
    bad.estimate = bad.status.clone();
    let e = env
        .root
        .update_workspace(
            &env.ws,
            &UpdateWorkspace {
                mapping: Some(bad),
                ..UpdateWorkspace::default()
            },
        )
        .await
        .unwrap_err();
    assert!(e.is(Code::MappingInvalid), "{e}");

    // Mapping a new Priority field re-reads item values.
    let priority = env.gh.add_select_field(&env.project, "Priority", &["Urgent", "High", "Medium", "Low"]);
    let high = env.gh.option(&env.project, "Priority", "High");
    env.gh.set_select(&env.i1.1, &priority, &high);
    let c = env.root.find_project(&FindProject { owner: ORG.into(), number: 1 }).await?;
    let p = c.mapping.priority.clone().expect("priority guessed");
    assert_eq!(p.options.len(), 4);
    let ws = env
        .root
        .update_workspace(
            &env.ws,
            &UpdateWorkspace {
                name: Some("Renamed".into()),
                mapping: Some(c.mapping),
                ..UpdateWorkspace::default()
            },
        )
        .await?;
    assert_eq!(ws.spec.name, "Renamed");
    env.wait_for(async |e| {
        let r = e.replica(&e.root).await;
        r.items
            .get(&ProjectItemId::from(e.i1.1.clone()))
            .is_some_and(|i| i.spec.priority == Some(Priority::High))
    })
    .await;
    Ok(())
}

/// A browser asks for compression, and the compression layer polls the snapshot body again
/// after it ends; that once panicked the server task and cut the response short.
#[sqlx::test(migrations = false)]
async fn db_api_snapshot_compressed(pool: PgPool) -> R {
    let env = Env::new(pool).await;
    let url = env.base.join(&format!("api/v1/workspaces/{}/snapshot", env.ws))?;
    let r = reqwest::Client::new()
        .get(url)
        .bearer_auth(env.alice.token().unwrap())
        .header("accept-encoding", "gzip")
        .send()
        .await?;
    assert!(r.status().is_success(), "{}", r.status());
    assert_eq!(r.headers()["content-encoding"], "gzip");
    let body = r.bytes().await?;
    // A gzip stream ends with its CRC and length, which only a finished body writes.
    assert!(body.len() > 18, "{} bytes", body.len());
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_snapshot(pool: PgPool) -> R {
    let mut env = Env::new(pool).await;
    // Labels, users and a milestone on i1.
    let bug = env.gh.add_label(&env.repo, "bug", "ff0000");
    let ms = env.gh.add_milestone(&env.repo, 1, "v1");
    let bob = env.gh.add_user("bob");
    env.gh.set_people_and_labels(&env.i1.0, Some(&bob), &[&env.alice_id], &[&bug], Some(&ms));
    let i1 = env.i1.0.clone();
    env.edit_issue(&i1).await;

    // A second workspace shares i1 and has i3 of its own.
    let p2 = env.gh.add_project(ORG, 2, "Other", &["Todo"]);
    env.gh.add_item(&p2, Content::Issue(env.i1.0.clone()));
    let i3 = env.gh.add_issue(&env.repo, 3, "Third", "Body");
    env.gh.add_item(&p2, Content::Issue(i3.clone()));
    let c = env.root.find_project(&FindProject { owner: ORG.into(), number: 2 }).await?;
    let ws2 = env
        .root
        .create_workspace(&CreateWorkspace {
            name: "Other".into(),
            slug: None,
            project: FindProject { owner: ORG.into(), number: 2 },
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

    let lines = env.alice.snapshot(&env.ws).await?;
    let SnapshotLine::Header { version, workspace } = &lines[0] else {
        panic!("no header")
    };
    assert_eq!(workspace, &env.ws);
    assert!(*version > 0);
    let r = Replica::load(lines)?;
    let ids = |t: &[String]| t.iter().cloned().collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        r.issues.keys().map(|i| i.as_str().to_owned()).collect::<std::collections::BTreeSet<_>>(),
        ids(&[env.i1.0.clone(), env.i2.0.clone()])
    );
    assert_eq!(r.items.len(), 2);
    assert_eq!(r.repos.len(), 1);
    assert_eq!(r.labels.len(), 1);
    assert_eq!(r.milestones.len(), 1);
    // bob (author), alice (assignee and member).
    let users: Vec<_> = r.users.values().map(|u| u.spec.login.clone()).collect();
    assert!(users.contains(&"bob".to_owned()) && users.contains(&"alice".to_owned()), "{users:?}");
    assert!(r.members.values().all(|m| m.spec.workspace == env.ws));
    assert!(r.issues.values().all(|i| i.version > 0));

    // The shared issue is in both; i3 only in the second.
    let r2 = env.replica_of(&env.root, &ws2).await;
    assert!(r2.issues.contains_key(&IssueId::from(env.i1.0.clone())));
    assert!(r2.issues.contains_key(&IssueId::from(i3.clone())));
    assert!(!r.issues.contains_key(&IssueId::from(i3)));

    // A body comes from the issue route, not the snapshot.
    let full = env.alice.issue(&env.ws, &IssueId::from(env.i1.0.clone())).await?;
    assert_eq!(full.spec.prose, "Body");
    let e = env.alice.issue(&env.ws, &IssueId::from("I_nope".to_owned())).await.unwrap_err();
    assert!(e.is(Code::NotFound), "{e}");
    let history = env.alice.history(&env.ws, &IssueId::from(env.i1.0.clone()), None, None).await?;
    assert!(!history.is_empty());
    Ok(())
}

impl Env {
    async fn replica_of(&self, c: &Client, ws: &WorkspaceId) -> Replica {
        self.settled().await;
        Replica::load(c.snapshot(ws).await.unwrap()).unwrap()
    }
}

#[sqlx::test(migrations = false)]
async fn db_api_watch(pool: PgPool) -> R {
    let mut env = Env::new(pool).await;
    let mut r = env.replica(&env.alice).await;
    let version = r.version;

    // A change made after the snapshot arrives, as backlog or live depending on how far the
    // hub's head had got when the watch started.
    let (i1, i2) = (env.i1.0.clone(), env.i2.0.clone());
    env.gh.edit_issue(&i1, "First, edited", "New body");
    env.edit_issue(&i1).await;
    let mut w = env.alice.watch(&env.ws, Some(version));
    let frames = frames_until(&mut w, |f| issue_event(f, &i1)).await;
    for f in &frames {
        r.apply(f);
    }
    let head = &r.issues[&IssueId::from(i1.clone())];
    assert_eq!(head.spec.title, "First, edited");
    // Re-applying is a no-op: duplicates drop by version.
    for f in &frames {
        assert!(!r.apply(f), "re-applied {f:?}");
    }

    // Live: a new label arrives as a fill before the issue that uses it.
    let bug = env.gh.add_label(&env.repo, "bug", "ff0000");
    env.gh.set_people_and_labels(&i2, None, &[], &[&bug], None);
    env.edit_issue(&i2).await;
    let frames = frames_until(&mut w, |f| issue_event(f, &i2)).await;
    let fill = frames
        .iter()
        .position(|f| matches!(f, WatchFrame::Fill { object: SnapshotLine::Label(l) } if l.id.as_str() == bug))
        .unwrap_or_else(|| panic!("no label fill: {frames:#?}"));
    assert!(fill < frames.len() - 1);
    for f in &frames {
        r.apply(f);
    }
    assert!(r.labels.contains_key(&LabelId::from(bug.clone())));

    // An open issue gets its body and comments; a closed one doesn't.
    w.open(IssueId::from(i1.clone())).await?;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let c = env.gh.add_comment(&i1, Some(&env.alice_id), "Hello");
    env.deliver("issue_comment", json!({"action": "created", "issue": {"node_id": i1}, "comment": {"node_id": c}}))
        .await;
    let c2 = env.gh.add_comment(&i2, Some(&env.alice_id), "Elsewhere");
    env.deliver("issue_comment", json!({"action": "created", "issue": {"node_id": i2}, "comment": {"node_id": c2}}))
        .await;
    let frames = frames_until(&mut w, |f| issue_event(f, &i2)).await;
    let comments: Vec<_> = frames
        .iter()
        .filter_map(|f| match f {
            WatchFrame::Event { event: AnyEvent::Comment(e) } => Some(e.id().as_str().to_owned()),
            _ => None,
        })
        .collect();
    assert_eq!(comments, vec![c.clone()]);
    assert!(frames.iter().any(|f| matches!(f, WatchFrame::Event { event: AnyEvent::IssueFull(e) } if e.id().as_str() == i1)));
    assert!(frames.iter().any(|f| matches!(f, WatchFrame::Event { event: AnyEvent::Issue(e) } if e.id().as_str() == i2)));
    for f in &frames {
        r.apply(f);
    }
    assert_eq!(r.comments_on(&IssueId::from(i1.clone())).len(), 1);
    assert_eq!(r.bodies[&IssueId::from(i1.clone())].1, "New body");

    // An item delete takes the issue out of the replica.
    let it2 = env.i2.1.clone();
    env.gh.delete_item(&it2);
    env.item_event("deleted", &it2).await;
    let frames = frames_until(&mut w, |f| {
        matches!(f, WatchFrame::Event { event: AnyEvent::ProjectItem(Event::Delete { .. }) })
    })
    .await;
    for f in &frames {
        r.apply(f);
    }
    assert!(!r.issues.contains_key(&IssueId::from(i2.clone())));
    // Its issue's later changes aren't delivered.
    env.gh.edit_issue(&i2, "Gone", "x");
    env.edit_issue(&i2).await;
    env.gh.edit_issue(&i1, "Still here", "x");
    env.edit_issue(&i1).await;
    let frames = frames_until(&mut w, |f| issue_event(f, &i1)).await;
    assert!(!frames.iter().any(|f| issue_event(f, &i2)), "{frames:#?}");

    // The replica now matches a fresh snapshot, objects and versions alike.
    for f in &frames {
        r.apply(f);
    }
    frames_until(&mut w, heartbeat).await;
    let fresh = env.replica(&env.alice).await;
    assert_eq!(r.items, fresh.items);
    assert_eq!(r.issues, fresh.issues);
    assert_eq!(r.members, fresh.members);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_watch_resume_after_snapshot(pool: PgPool) -> R {
    let mut env = Env::new(pool).await;
    let mut r = env.replica(&env.alice).await;
    // Changes after the snapshot, with no watch running.
    let i1 = env.i1.0.clone();
    for n in 0..3 {
        env.gh.edit_issue(&i1, &format!("Edit {n}"), "Body");
        env.edit_issue(&i1).await;
    }
    let mut w = env.alice.watch(&env.ws, Some(r.version));
    let frames = frames_until(&mut w, caught_up).await;
    let seqs: Vec<i64> = frames
        .iter()
        .filter_map(|f| match f {
            WatchFrame::Event { event } => Some(event.seq()),
            _ => None,
        })
        .collect();
    assert!(seqs.windows(2).all(|w| w[0] < w[1]), "{seqs:?}");
    assert!(seqs.iter().all(|s| *s > r.version));
    for f in &frames {
        r.apply(f);
    }
    assert_eq!(r.issues[&IssueId::from(i1)].spec.title, "Edit 2");
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_horizon(pool: PgPool) -> R {
    let env = Env::new(pool).await;
    let mut w = env.root.watch(&env.ws, None);
    frames_until(&mut w, caught_up).await;
    let member = |login: &str| {
        Member::new(
            env.ws.clone(),
            UserId::from(format!("U_{login}")),
            MemberSources {
                invited: Some(Role::Member),
                ..MemberSources::default()
            },
        )
        .unwrap()
    };
    let by = Provenance::new(FieldSource::Circular);
    // A takes the lower seq and stays open while B commits.
    let mut a = Tx::begin(&env.pool).await?;
    let ma = a.insert(MemberId::from_ulid(ulid::Ulid::new()), &member("a"), &by).await?;
    let mut b = Tx::begin(&env.pool).await?;
    let mb = b.insert(MemberId::from_ulid(ulid::Ulid::new()), &member("b"), &by).await?;
    assert!(ma.version < mb.version);
    b.commit().await?;
    // B is held back behind A: only heartbeats arrive.
    let ours = |f: &WatchFrame| match f {
        WatchFrame::Event {
            event: AnyEvent::Member(e),
        } => *e.id() == ma.id || *e.id() == mb.id,
        _ => false,
    };
    let held = frames_until(&mut w, heartbeat).await;
    let held = [held, frames_until(&mut w, heartbeat).await].concat();
    assert!(!held.iter().any(ours), "{held:#?}");
    a.commit().await?;
    let mut got = Vec::new();
    while got.len() < 2 {
        for f in frames_until(&mut w, |f| matches!(f, WatchFrame::Event { .. })).await {
            if ours(&f)
                && let WatchFrame::Event { event: AnyEvent::Member(e) } = f
            {
                got.push(e.seq());
            }
        }
    }
    assert_eq!(got, vec![ma.version, mb.version]);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_access(pool: PgPool) -> R {
    let mut env = Env::new(pool).await;
    // Without a token every route is 401.
    let anon = Client::new(env.base.clone());
    let i = IssueId::from(env.i1.0.clone());
    let errs = vec![
        anon.me().await.map(drop).unwrap_err(),
        anon.sessions().await.map(drop).unwrap_err(),
        anon.workspace(&env.ws).await.map(drop).unwrap_err(),
        anon.snapshot(&env.ws).await.map(drop).unwrap_err(),
        anon.issue(&env.ws, &i).await.map(drop).unwrap_err(),
        anon.comments(&env.ws, &i).await.map(drop).unwrap_err(),
        anon.history(&env.ws, &i, None, None).await.map(drop).unwrap_err(),
        anon.find_project(&FindProject { owner: ORG.into(), number: 1 }).await.map(drop).unwrap_err(),
        anon.delete_workspace(&env.ws).await.unwrap_err(),
    ];
    for e in errs {
        assert!(matches!(e, Error::Api { status: 401, .. }), "{e}");
    }
    // A non-member is 403 on every workspace route.
    let m = &env.mallory;
    let errs = vec![
        m.workspace(&env.ws).await.map(drop).unwrap_err(),
        m.snapshot(&env.ws).await.map(drop).unwrap_err(),
        m.issue(&env.ws, &i).await.map(drop).unwrap_err(),
        m.comments(&env.ws, &i).await.map(drop).unwrap_err(),
        m.history(&env.ws, &i, None, None).await.map(drop).unwrap_err(),
        m.invite(&env.ws, &Invite { login: "x".into(), role: Role::Member }).await.map(drop).unwrap_err(),
        m.delete_workspace(&env.ws).await.unwrap_err(),
        m.set_teams(&env.ws, &SetTeams::default()).await.unwrap_err(),
    ];
    for e in errs {
        assert!(matches!(e, Error::Api { status: 403, .. }), "{e}");
    }
    let mut w = env.mallory.watch(&env.ws, None);
    let e = w.next().await.unwrap().unwrap_err();
    assert!(e.is(Code::Forbidden), "{e}");

    // Leaving the members team ends alice's stream with CIR-2003.
    let mut w = env.alice.watch(&env.ws, None);
    frames_until(&mut w, caught_up).await;
    env.gh.remove_team_member(&env.members_team, &env.alice_id);
    let (team, alice) = (env.members_team.clone(), env.alice_id.clone());
    env.deliver(
        "membership",
        json!({"action": "removed", "scope": "team", "team": {"node_id": team}, "member": {"node_id": alice}}),
    )
    .await;
    let end = tokio::time::timeout(WAIT, async {
        loop {
            match w.next().await {
                Some(Ok(_)) => {}
                Some(Err(e)) => return e,
                None => panic!("ended without an error"),
            }
        }
    })
    .await?;
    assert!(end.is(Code::Forbidden), "{end}");
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_retention(pool: PgPool) -> R {
    let mut env = Env::new(pool).await;
    let r = env.replica(&env.alice).await;
    let i1 = env.i1.0.clone();
    env.gh.edit_issue(&i1, "Edited", "Body");
    env.edit_issue(&i1).await;
    sqlx::query("UPDATE events SET created_at = now() - interval '30 days'")
        .execute(&env.pool)
        .await?;
    assert!(prune_events(&env.pool, 7).await? > 0);
    let mut w = env.alice.watch(&env.ws, Some(r.version));
    match w.next().await.unwrap()? {
        WatchEvent::Resync { oldest_seq } => assert!(oldest_seq > r.version),
        other => panic!("expected resync, got {other:?}"),
    }
    assert!(w.next().await.is_none());

    // A fresh snapshot resumes fine once its version passes the watermark. This test prunes
    // up to the head, and the hub's head can trail it while other databases in the cluster hold
    // transactions open; in production the watermark is days behind.
    let wm: i64 = sqlx::query_scalar("SELECT pruned_through FROM event_watermark")
        .fetch_one(&env.pool)
        .await?;
    let mut fresh = env.replica(&env.alice).await;
    let deadline = tokio::time::Instant::now() + WAIT;
    while fresh.version < wm && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        fresh = env.replica(&env.alice).await;
    }
    let mut w = env.alice.watch(&env.ws, Some(fresh.version));
    frames_until(&mut w, caught_up).await;
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_errors(pool: PgPool) -> R {
    let env = Env::new(pool).await;
    let http = reqwest::Client::new();
    // Unknown routes, bad ids and bad bodies are ApiErrors whose status matches the code.
    let cases = [
        (http.get(env.base.join("api/v1/nope")?), 404),
        // Paths outside /api, /auth, /github and /healthz belong to the GUI (plan 07 §3.2).
        (http.get(env.base.join("auth/nope")?), 404),
        (http.post(env.base.join("auth/exchange")?).body("{"), 400),
        (http.get(env.base.join("auth/github/login?return_to=//evil")?), 400),
    ];
    for (req, status) in cases {
        let r = req.send().await?;
        assert_eq!(r.status().as_u16(), status);
        let e: circular_types::api::ApiError = r.json().await?;
        assert_eq!(e.typed_code().http_status(), status, "{e}");
    }
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_delete_workspace(pool: PgPool) -> R {
    let env = Env::new(pool).await;
    let mut w = env.alice.watch(&env.ws, None);
    frames_until(&mut w, caught_up).await;
    env.root.delete_workspace(&env.ws).await?;
    let end = tokio::time::timeout(WAIT, async {
        loop {
            match w.next().await {
                Some(Ok(_)) => {}
                Some(Err(e)) => return e,
                None => panic!("ended without an error"),
            }
        }
    })
    .await?;
    assert!(end.is(Code::NotFound) || end.is(Code::Forbidden), "{end}");
    assert_eq!(env.count("project_item").await, 0);
    assert_eq!(env.count("workspace").await, 0);
    Ok(())
}
