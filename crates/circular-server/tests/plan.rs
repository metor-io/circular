//! Charts and auto-scheduling (plan 10 §8) against the fake, driven by `circular-client`. They
//! serve the API and watch streams, so they share the serial `db_api_` group.

mod support;

use std::time::Duration;

use chrono::NaiveDate;
use circular_client::{ChartEdit, Pending, Replica};
use circular_github::fake::Content;
use circular_server::sync::JobConfig;
use circular_types::api::{AnyEvent, FieldRole, WatchFrame};
use circular_types::codes::Code;
use circular_types::schedule::{Change, Outcome};
use circular_types::*;
use sqlx::PgPool;
use support::*;

fn id<T: From<String>>(s: &str) -> T {
    T::from(s.to_owned())
}

fn day(s: &str) -> NaiveDate {
    s.parse().unwrap()
}

async fn run_jobs(env: &Env) {
    let config = JobConfig {
        workers: 1,
        batch: 20,
        pause: Duration::ZERO,
    };
    env.sync.drain_jobs(&env.auth, config).await.unwrap();
}

/// The issues of a plan, by number: 1 and 2 are the board's, 3 is added.
struct Plan {
    env: Env,
    issues: Vec<(String, String)>,
}

impl Plan {
    /// Start and Target fields, and three dated issues: 2 blocked by 1, and 3 starting a day
    /// after 2 starts (an SS link with lag 1 in its metadata block).
    ///
    /// ```text
    /// 1  Jan 4 – Jan 8
    /// 2  Jan 11 – Jan 15   FS from 1
    /// 3  Jan 12 – Jan 13   SS +1 from 2
    /// ```
    async fn new(pool: PgPool) -> Self {
        let mut env = Env::new(pool).await;
        let roles = vec![FieldRole::Start, FieldRole::Target];
        env.root.create_fields(&env.ws, &CreateFields { roles }).await.unwrap();
        run_jobs(&env).await;
        let i3 = env.gh.add_issue(&env.repo, 3, "Third", "Body");
        let item3 = env.gh.add_item(&env.project, Content::Issue(i3.clone()));
        env.item_event("created", &item3).await;
        let issues = vec![env.i1.clone(), env.i2.clone(), (i3.clone(), item3)];
        let mapping = env.root.workspace(&env.ws).await.unwrap().spec.mapping;
        let (start, target) = (mapping.start.unwrap(), mapping.target.unwrap());
        for ((_, item), (s, t)) in issues.iter().zip([
            ("2027-01-04", "2027-01-08"),
            ("2027-01-11", "2027-01-15"),
            ("2027-01-12", "2027-01-13"),
        ]) {
            env.gh.set_date(item, start.as_str(), day(s));
            env.gh.set_date(item, target.as_str(), day(t));
            env.item_event("edited", item).await;
        }
        env.gh.add_blocked_by(&issues[1].0, &issues[0].0);
        env.edit_issue(&issues[1].0.clone()).await;
        let body = "Body\n\n<!-- circular\nversion = 1\n\n[[predecessors]]\nissue = \"metor-io/ci#2\"\nkind = \"ss\"\nlag_days = 1\n-->\n";
        env.gh.edit_issue(&i3, "Third", body);
        env.edit_issue(&i3).await;
        Self { env, issues }
    }

    fn issue(&self, n: usize) -> IssueId {
        id(&self.issues[n - 1].0)
    }

    /// The client's push of `change` on a fresh replica.
    async fn preview(&self, change: &Change) -> Result<Outcome, schedule::ScheduleError> {
        let replica = self.env.replica(&self.env.root).await;
        Pending::default().graph(&replica).push(change)
    }

    async fn request(&self, change: Change) -> Result<Object<WriteJob>, circular_client::Error> {
        let expect = self.preview(&change).await.unwrap().shifts;
        self.env
            .alice
            .schedule(&self.env.ws, &ScheduleRequest { change, expect })
            .await
    }

    fn dates(&self, replica: &Replica, n: usize) -> (Option<NaiveDate>, Option<NaiveDate>) {
        let item = replica.item_of(&self.issue(n)).unwrap();
        (item.spec.start, item.spec.target)
    }
}

fn span(s: &str, t: &str) -> (Option<NaiveDate>, Option<NaiveDate>) {
    (Some(day(s)), Some(day(t)))
}

#[sqlx::test(migrations = false)]
async fn db_api_schedule_push(pool: PgPool) -> R {
    let plan = Plan::new(pool).await;
    let env = &plan.env;
    let change = Change::Dates {
        issue: plan.issue(1),
        start: day("2027-01-07"),
        target: day("2027-01-13"),
    };

    // The client's push: 2 moves past 1's new target, and 3 follows 2's start.
    let outcome = plan.preview(&change).await?;
    let moved: Vec<_> = outcome.shifts.iter().map(|s| (s.issue.clone(), s.to)).collect();
    assert_eq!(moved.len(), 2, "{outcome:?}");
    assert_eq!(moved[0].0, plan.issue(2));
    assert_eq!((moved[0].1.start, moved[0].1.target), (day("2027-01-14"), day("2027-01-18")));
    assert_eq!((moved[1].1.start, moved[1].1.target), (day("2027-01-15"), day("2027-01-16")));

    // A stale expectation is answered with the server's outcome.
    let stale = ScheduleRequest {
        change: change.clone(),
        expect: outcome.shifts[..1].to_vec(),
    };
    let jobs = env.count("write_job").await;
    let err = env.alice.schedule(&env.ws, &stale).await.unwrap_err();
    assert_eq!(err.code(), Code::ScheduleStale);
    assert_eq!(err.schedule_outcome().map(|o| o.shifts), Some(outcome.shifts.clone()));
    assert_eq!(env.count("write_job").await, jobs, "nothing is queued");

    // The overlay shows the change and both moves at once.
    let replica = env.replica(&env.root).await;
    let mut pending = Pending::default();
    let shown = pending.schedule(&replica, &change, &outcome.shifts);
    assert_eq!(shown.len(), 3);
    let view = |n: usize| {
        let item = pending.view(&replica, &plan.issue(n)).unwrap().item;
        (item.start, item.target)
    };
    assert_eq!(view(1), span("2027-01-07", "2027-01-13"));
    assert_eq!(view(3), span("2027-01-15", "2027-01-16"));

    // The push is one job: the change, then each move.
    let job = env
        .alice
        .schedule(
            &env.ws,
            &ScheduleRequest {
                change: change.clone(),
                expect: outcome.shifts.iter().rev().cloned().collect(),
            },
        )
        .await?;
    assert_eq!((job.spec.total, job.spec.requested_by.as_ref()), (3, Some(&id(&env.alice_id))));
    env.gh.reset_calls();
    run_jobs(env).await;
    let job = env.alice.job(&env.ws, &job.id).await?;
    assert_eq!((job.spec.state, job.spec.done), (JobState::Done, 3), "{:?}", job.spec.failures);
    assert_eq!(env.gh.calls("Batch"), 1);
    let replica = env.replica(&env.root).await;
    assert_eq!(plan.dates(&replica, 1), span("2027-01-07", "2027-01-13"));
    assert_eq!(plan.dates(&replica, 2), span("2027-01-14", "2027-01-18"));
    assert_eq!(plan.dates(&replica, 3), span("2027-01-15", "2027-01-16"));
    pending.settle(&replica);
    for p in shown {
        pending.discard(p);
    }
    assert!(pending.is_empty());

    // Nothing left to push: a second request moves nothing.
    assert!(plan.preview(&change).await?.shifts.is_empty());
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_schedule_links(pool: PgPool) -> R {
    let plan = Plan::new(pool).await;
    let env = &plan.env;
    let (i1, i2, i3) = (plan.issue(1), plan.issue(2), plan.issue(3));
    let link = |kind, lag_days| Change::Link {
        successor: i3.clone(),
        predecessor: i1.clone(),
        kind,
        lag_days,
    };
    let held = async || {
        let r = env.replica(&env.root).await;
        let head = r.issues[&i3].spec.clone();
        let preds = head.meta.meta().unwrap().predecessors;
        let preds: Vec<_> = preds.into_iter().map(|p| (p.issue.number, p.kind, p.lag_days)).collect();
        (head.blocked_by, preds)
    };

    // An FS link with no lag is native; the block keeps its SS entry.
    plan.request(link(LinkKind::Fs, 0)).await?;
    run_jobs(env).await;
    assert_eq!(held().await, (vec![i1.clone()], vec![(2, LinkKind::Ss, 1)]));

    // With a lag it moves to the block, and the native link goes. The lag pushes 3.
    let lagged = link(LinkKind::Fs, 5);
    let outcome = plan.preview(&lagged).await?;
    assert_eq!(outcome.shifts.len(), 1);
    assert_eq!(outcome.shifts[0].to.start, day("2027-01-14"));
    let job = plan.request(lagged).await?;
    assert_eq!(job.spec.total, 2);
    run_jobs(env).await;
    assert_eq!(env.alice.job(&env.ws, &job.id).await?.spec.state, JobState::Done);
    assert_eq!(held().await, (vec![], vec![(2, LinkKind::Ss, 1), (1, LinkKind::Fs, 5)]));
    let body = env.gh.issue_json(i3.as_str())["body"].as_str().unwrap_or_default().to_owned();
    assert!(body.contains("metor-io/ci#1") && body.contains("lag_days = 5"), "{body}");

    // Changing the kind replaces the entry; back to FS with no lag replaces it with the native
    // link.
    plan.request(link(LinkKind::Ff, 0)).await?;
    run_jobs(env).await;
    assert_eq!(held().await, (vec![], vec![(2, LinkKind::Ss, 1), (1, LinkKind::Ff, 0)]));
    plan.request(link(LinkKind::Fs, 0)).await?;
    run_jobs(env).await;
    assert_eq!(held().await, (vec![i1.clone()], vec![(2, LinkKind::Ss, 1)]));

    // Unlinking removes both kinds of link for the pair.
    plan.request(Change::Unlink {
        successor: i3.clone(),
        predecessor: i2.clone(),
    })
    .await?;
    run_jobs(env).await;
    assert_eq!(held().await, (vec![i1.clone()], vec![]));

    // A link that closes a loop is refused, with its path, as is a self link.
    let cycle = Change::Link {
        successor: i1.clone(),
        predecessor: i3.clone(),
        kind: LinkKind::Ss,
        lag_days: 0,
    };
    assert!(plan.preview(&cycle).await.is_err());
    let r = ScheduleRequest {
        change: cycle,
        expect: Vec::new(),
    };
    let err = env.alice.schedule(&env.ws, &r).await.unwrap_err();
    assert_eq!(err.code(), Code::ScheduleCycle);
    let r = ScheduleRequest {
        change: Change::Link {
            successor: i1.clone(),
            predecessor: i1.clone(),
            kind: LinkKind::Fs,
            lag_days: 0,
        },
        expect: Vec::new(),
    };
    assert_eq!(env.alice.schedule(&env.ws, &r).await.unwrap_err().code(), Code::LinkSelf);
    // Members only.
    assert_eq!(env.mallory.schedule(&env.ws, &r).await.unwrap_err().code(), Code::Forbidden);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_chart_edits(pool: PgPool) -> R {
    let mut env = Env::new(pool).await;
    let (i1, i2): (IssueId, IssueId) = (id(&env.i1.0), id(&env.i2.0));
    let snapshot = env.replica(&env.root).await;
    let mut w = env.root.watch(&env.ws, Some(snapshot.version));

    // Create, refusing a blank name and issues outside the Project.
    let create = |name: &str, rows: Vec<IssueId>| CreateChart {
        name: name.into(),
        rows,
    };
    let err = env.alice.create_chart(&env.ws, &create("  ", vec![])).await.unwrap_err();
    assert_eq!(err.code(), Code::ChartNameEmpty);
    let err = env
        .alice
        .create_chart(&env.ws, &create("Launch", vec![i1.clone(), id("I_elsewhere")]))
        .await
        .unwrap_err();
    assert_eq!(err.code(), Code::ChartRowUnknown);
    let chart = env
        .alice
        .create_chart(&env.ws, &create(" Launch ", vec![i1.clone(), i2.clone(), i1.clone()]))
        .await?;
    assert_eq!((chart.spec.name.as_str(), &chart.spec.rows), ("Launch", &vec![i1.clone(), i2.clone()]));
    let frames = frames_until(&mut w, |f| {
        matches!(f, WatchFrame::Event { event: AnyEvent::Chart(e) } if e.object().is_some())
    })
    .await;
    assert!(!frames.is_empty());
    assert_eq!(env.replica(&env.root).await.charts.get(&chart.id), Some(&chart));
    assert!(env.mallory.create_chart(&env.ws, &create("Mine", vec![])).await.is_err());

    // Reorder through the overlay: shown at once, saved against the version it saw.
    let mut replica = env.replica(&env.root).await;
    let mut pending = Pending::default();
    let place = ChartEdit::Place {
        issues: vec![i2.clone()],
        after: None,
    };
    pending.edit_chart(&replica, &chart.id, place).unwrap();
    assert_eq!(pending.chart(&replica, &chart.id).unwrap().rows, vec![i2.clone(), i1.clone()]);
    let request = pending.chart_request(&replica, &chart.id).unwrap();
    assert_eq!(request.base_version, chart.version);
    assert!(pending.chart_request(&replica, &chart.id).is_none(), "one request at a time");
    let saved = env.alice.update_chart(&env.ws, &chart.id, &request).await?;
    assert!(!pending.chart_saved(&chart.id, Ok(&saved)));
    assert_eq!(pending.chart(&replica, &chart.id).unwrap().rows, vec![i2.clone(), i1.clone()]);
    replica = env.replica(&env.root).await;
    pending.settle(&replica);
    assert!(pending.is_empty());
    assert_eq!(replica.charts[&chart.id].spec.rows, vec![i2.clone(), i1.clone()]);

    // A stale version is refused with the current chart, and the edit replays on it.
    let stale = UpdateChart {
        base_version: chart.version,
        name: "Renamed".into(),
        rows: vec![i1.clone()],
    };
    let err = env.root.update_chart(&env.ws, &chart.id, &stale).await.unwrap_err();
    assert_eq!(err.code(), Code::ChartStale);
    assert_eq!(err.stale_chart(), Some(saved.clone()));
    let old = Replica::load(snapshot_with(&env, &chart).await).unwrap();
    pending.edit_chart(&old, &chart.id, ChartEdit::Rename("Renamed".into())).unwrap();
    let request = pending.chart_request(&old, &chart.id).unwrap();
    let err = env.alice.update_chart(&env.ws, &chart.id, &request).await.unwrap_err();
    assert!(pending.chart_saved(&chart.id, Err(&err)), "the edit replays");
    let request = pending.chart_request(&old, &chart.id).unwrap();
    assert_eq!((request.base_version, &request.rows), (saved.version, &vec![i2.clone(), i1.clone()]));
    let renamed = env.alice.update_chart(&env.ws, &chart.id, &request).await?;
    assert_eq!(renamed.spec.name, "Renamed");
    assert!(!pending.chart_saved(&chart.id, Ok(&renamed)));

    // An issue that leaves the Project stays; it can't be added anew.
    env.gh.delete_item(&env.i2.1);
    env.item_event("deleted", &env.i2.1.clone()).await;
    let keep = UpdateChart {
        base_version: renamed.version,
        name: "Renamed".into(),
        rows: vec![i1.clone(), i2.clone()],
    };
    let kept = env.alice.update_chart(&env.ws, &chart.id, &keep).await?;
    let readd = UpdateChart {
        base_version: kept.version,
        name: "Renamed".into(),
        rows: vec![i1.clone()],
    };
    let dropped = env.alice.update_chart(&env.ws, &chart.id, &readd).await?;
    let readd = UpdateChart {
        base_version: dropped.version,
        name: "Renamed".into(),
        rows: vec![i1.clone(), i2.clone()],
    };
    let err = env.alice.update_chart(&env.ws, &chart.id, &readd).await.unwrap_err();
    assert_eq!(err.code(), Code::ChartRowUnknown);

    // Delete.
    pending.delete_chart(&chart.id);
    assert!(pending.charts(&env.replica(&env.root).await).is_empty());
    env.alice.delete_chart(&env.ws, &chart.id).await?;
    pending.chart_deleted(&chart.id, Ok(()));
    let replica = env.replica(&env.root).await;
    assert!(replica.charts.is_empty());
    pending.settle(&replica);
    assert!(pending.is_empty());
    assert_eq!(
        env.alice.delete_chart(&env.ws, &chart.id).await.unwrap_err().code(),
        Code::NotFound
    );
    Ok(())
}

/// A replica's snapshot with `chart` as it was first created, to stand in for a client that
/// hasn't seen later versions.
async fn snapshot_with(env: &Env, chart: &Object<Chart>) -> Vec<api::SnapshotLine> {
    let mut lines = env.root.snapshot(&env.ws).await.unwrap();
    for l in &mut lines {
        if let api::SnapshotLine::Chart(c) = l
            && c.id == chart.id
        {
            *c = chart.clone();
        }
    }
    lines
}
