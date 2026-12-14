//! Schema smoke tests (plan 01 §7). Each runs in its own database (`#[sqlx::test]`).

use chrono::NaiveDate;
use circular_server::db::{FieldEventRow, Migrator, ObjectRow, Tx, migrate, sql};
use circular_server::error::ServerError;
use circular_types::*;
use sea_orm::SqlxPostgresConnector;
use sea_orm_migration::MigratorTrait;
use serde_json::{Value, json};
use sqlx::PgPool;

type R = Result<(), Box<dyn std::error::Error + Send + Sync>>;

const WS: &str = "ws_01JF8ZQK3V7W9X2Y4Z6A8B0C1D";

fn sqlstate(e: &sqlx::Error) -> Option<String> {
    Some(e.as_database_error()?.code()?.into_owned())
}

fn node<T: From<String>>(s: &str) -> T {
    T::from(s.to_owned())
}

fn d(s: &str) -> NaiveDate {
    s.parse().unwrap()
}

fn webhook() -> Provenance {
    Provenance {
        source: FieldSource::Webhook,
        actor: Some(node("U_kgDOme")),
        github_at: Some("2026-12-12T09:00:00Z".parse().unwrap()),
    }
}

fn item(issue: &str) -> ProjectItem {
    ProjectItem {
        workspace: WorkspaceId::parse(WS).unwrap(),
        issue: node(issue),
        status: Some(node("todo")),
        priority: None,
        estimate: None,
        start: None,
        target: None,
        cycle: None,
        position: "a0".into(),
        fields: Default::default(),
        archived: false,
    }
}

fn issue(number: u64) -> Issue {
    Issue {
        repo: node("R_repo"),
        number,
        former_refs: vec![],
        title: "Title".into(),
        prose: "Body".into(),
        meta: MetaState::Absent,
        state: IssueState::Open,
        author: None,
        assignees: vec![],
        labels: vec![],
        milestone: None,
        issue_type: None,
        parent: None,
        sub_issues: vec![],
        blocked_by: vec![],
        comment_count: 0,
        github_created_at: "2026-12-01T00:00:00Z".parse().unwrap(),
        github_updated_at: "2026-12-01T00:00:00Z".parse().unwrap(),
        closed_at: None,
    }
}

async fn field_events(
    pool: &PgPool,
    id: &str,
) -> Result<Vec<FieldEvent>, Box<dyn std::error::Error + Send + Sync>> {
    let rows: Vec<FieldEventRow> = sqlx::query_as(sql::FIELD_EVENTS_FOR_OBJECT)
        .bind(id)
        .fetch_all(pool)
        .await?;
    Ok(rows
        .into_iter()
        .map(FieldEvent::try_from)
        .collect::<Result<_, _>>()?)
}

/// Inserts a row outside `Tx`, with a fresh version.
async fn raw_insert(
    pool: &PgPool,
    id: &str,
    ty: &str,
    workspace: Option<&str>,
    payload: Value,
) -> Result<ObjectRow, sqlx::Error> {
    let version: i64 = sqlx::query_scalar(sql::NEXTVAL).fetch_one(pool).await?;
    sqlx::query_as(sql::INSERT_OBJECT)
        .bind(id)
        .bind(ty)
        .bind(workspace)
        .bind(payload)
        .bind(version)
        .fetch_one(pool)
        .await
}

#[sqlx::test(migrations = false)]
async fn db_migrate_up_down_up(pool: PgPool) -> R {
    migrate(&pool).await?;
    let db = SqlxPostgresConnector::from_sqlx_postgres_pool(pool.clone());
    let exists = "SELECT to_regclass('field_events') IS NOT NULL";
    assert!(
        sqlx::query_scalar::<_, bool>(exists)
            .fetch_one(&pool)
            .await?
    );
    Migrator::down(&db, None).await?;
    assert!(
        !sqlx::query_scalar::<_, bool>(exists)
            .fetch_one(&pool)
            .await?
    );
    let seq = "SELECT to_regclass('circular_version_seq') IS NOT NULL";
    assert!(!sqlx::query_scalar::<_, bool>(seq).fetch_one(&pool).await?);
    Migrator::up(&db, None).await?;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM event_watermark")
        .fetch_one(&pool)
        .await?;
    assert_eq!(count, 1);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_enum_matches_object_types(pool: PgPool) -> R {
    migrate(&pool).await?;
    let labels: Vec<String> =
        sqlx::query_scalar("SELECT unnest(enum_range(NULL::object_type))::text")
            .fetch_all(&pool)
            .await?;
    let want: Vec<&str> = ObjectType::ALL.iter().map(|t| t.as_str()).collect();
    assert_eq!(labels, want);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_workspace_column_matches_scope(pool: PgPool) -> R {
    migrate(&pool).await?;
    for ty in ObjectType::ALL {
        let wrong = if ty.is_scoped() { None } else { Some(WS) };
        let err = raw_insert(&pool, &format!("x_{ty}"), ty.as_str(), wrong, json!({}))
            .await
            .unwrap_err();
        assert_eq!(sqlstate(&err).as_deref(), Some("23514"), "{ty}");
    }
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_insert_without_version_fails(pool: PgPool) -> R {
    migrate(&pool).await?;
    let err = sqlx::query("INSERT INTO objects (id, type, payload) VALUES ('U_x', 'user', '{}')")
        .execute(&pool)
        .await
        .unwrap_err();
    assert_eq!(sqlstate(&err).as_deref(), Some("23502"));
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_unique_indexes(pool: PgPool) -> R {
    migrate(&pool).await?;
    let unique = |e: sqlx::Error| assert_eq!(sqlstate(&e).as_deref(), Some("23505"));

    // One issue per repo and number.
    raw_insert(
        &pool,
        "I_1",
        "issue",
        None,
        json!({"repo": "R_a", "number": 1}),
    )
    .await?;
    raw_insert(
        &pool,
        "I_2",
        "issue",
        None,
        json!({"repo": "R_a", "number": 2}),
    )
    .await?;
    raw_insert(
        &pool,
        "I_3",
        "issue",
        None,
        json!({"repo": "R_b", "number": 1}),
    )
    .await?;
    unique(
        raw_insert(
            &pool,
            "I_4",
            "issue",
            None,
            json!({"repo": "R_a", "number": 1}),
        )
        .await
        .unwrap_err(),
    );

    // One item per workspace and issue.
    let other = "ws_01JF8ZQK3V7W9X2Y4Z6A8B0C1E";
    raw_insert(
        &pool,
        "PVTI_1",
        "project_item",
        Some(WS),
        json!({"issue": "I_1"}),
    )
    .await?;
    raw_insert(
        &pool,
        "PVTI_2",
        "project_item",
        Some(other),
        json!({"issue": "I_1"}),
    )
    .await?;
    unique(
        raw_insert(
            &pool,
            "PVTI_3",
            "project_item",
            Some(WS),
            json!({"issue": "I_1"}),
        )
        .await
        .unwrap_err(),
    );

    // One membership per workspace and user.
    raw_insert(&pool, "mem_1", "member", Some(WS), json!({"user": "U_a"})).await?;
    unique(
        raw_insert(&pool, "mem_2", "member", Some(WS), json!({"user": "U_a"}))
            .await
            .unwrap_err(),
    );

    // Repo names ignore case.
    raw_insert(
        &pool,
        "R_a",
        "repo",
        None,
        json!({"owner": "metor-io", "name": "ci"}),
    )
    .await?;
    unique(
        raw_insert(
            &pool,
            "R_b",
            "repo",
            None,
            json!({"owner": "Metor-IO", "name": "CI"}),
        )
        .await
        .unwrap_err(),
    );
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_tx_logs_field_changes(pool: PgPool) -> R {
    migrate(&pool).await?;
    let id: ProjectItemId = node("PVTI_1");

    let mut tx = Tx::begin(&pool).await?;
    let created = tx.insert(id.clone(), &item("I_1"), &webhook()).await?;
    tx.commit().await?;
    let log = field_events(&pool, id.as_str()).await?;
    // A new item logs its set fields: status and archived.
    let fields: Vec<&str> = log.iter().map(|e| e.field.as_str()).collect();
    assert_eq!(fields, ["status", "archived"]);
    assert!(
        log.iter()
            .all(|e| e.seq == created.version && e.old.is_none())
    );
    assert_eq!(log[0].workspace.as_ref().map(|w| w.as_str()), Some(WS));
    assert_eq!(log[0].actor, Some(node("U_kgDOme")));
    assert_eq!(log[0].source, FieldSource::Webhook);
    assert!(log[0].github_at.is_some());

    // A move on the board alone logs nothing; a status and date change logs two rows.
    let mut tx = Tx::begin(&pool).await?;
    let old = tx
        .lock::<ProjectItem>(
            &id,
            circular_server::db::LockMode::NoKeyUpdate,
            Some(created.version),
        )
        .await?;
    let moved = ProjectItem {
        position: "a1".into(),
        ..old.spec.clone()
    };
    let after_move = tx
        .update(&old, &moved, &Provenance::new(FieldSource::Circular))
        .await?;
    let changed = ProjectItem {
        status: Some(node("doing")),
        start: Some(d("2027-01-04")),
        ..moved
    };
    let after = tx
        .update(
            &after_move,
            &changed,
            &Provenance::new(FieldSource::Circular),
        )
        .await?;
    tx.commit().await?;
    let log = field_events(&pool, id.as_str()).await?;
    let new: Vec<_> = log.iter().filter(|e| e.seq == after.version).collect();
    assert_eq!(log.len(), 4);
    assert_eq!(new.len(), 2);
    assert_eq!(
        (
            new[0].field.as_str(),
            new[0].old.clone(),
            new[0].new.clone()
        ),
        ("status", Some(json!("todo")), Some(json!("doing")))
    );
    assert_eq!(
        (new[1].field.as_str(), new[1].new.clone()),
        ("start", Some(json!("2027-01-04")))
    );
    assert!(
        new.iter()
            .all(|e| e.source == FieldSource::Circular && e.actor.is_none())
    );

    // A no-op update bumps the version but logs nothing.
    let mut tx = Tx::begin(&pool).await?;
    let old = tx
        .lock::<ProjectItem>(&id, circular_server::db::LockMode::NoKeyUpdate, None)
        .await?;
    let same = tx
        .update(
            &old,
            &old.spec.clone(),
            &Provenance::new(FieldSource::Reconcile),
        )
        .await?;
    tx.commit().await?;
    assert!(same.version > old.version);
    assert_eq!(field_events(&pool, id.as_str()).await?.len(), 4);

    // A delete logs each set field as cleared.
    let mut tx = Tx::begin(&pool).await?;
    let old = tx
        .lock::<ProjectItem>(&id, circular_server::db::LockMode::Update, None)
        .await?;
    tx.delete(&old, &Provenance::new(FieldSource::Webhook))
        .await?;
    tx.commit().await?;
    let log = field_events(&pool, id.as_str()).await?;
    let cleared: Vec<_> = log[4..]
        .iter()
        .map(|e| (e.field.as_str(), e.new.clone()))
        .collect();
    assert_eq!(
        cleared,
        [("status", None), ("start", None), ("archived", None)]
    );
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_issue_body_changes_log_no_text(pool: PgPool) -> R {
    migrate(&pool).await?;
    let id: IssueId = node("I_1");
    let mut tx = Tx::begin(&pool).await?;
    let created = tx.insert(id.clone(), &issue(1), &webhook()).await?;
    let edited = Issue {
        prose: "a secret".into(),
        ..issue(1)
    };
    tx.update(&created, &edited, &webhook()).await?;
    tx.commit().await?;
    let log = field_events(&pool, id.as_str()).await?;
    let body: Vec<_> = log.iter().filter(|e| e.field == "body").collect();
    assert_eq!(body.len(), 2);
    assert!(body.iter().all(|e| e.old.is_none() && e.new.is_none()));
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_events_and_versions(pool: PgPool) -> R {
    migrate(&pool).await?;
    let mut tx = Tx::begin(&pool).await?;
    let a = tx
        .insert(
            node::<UserId>("U_a"),
            &User {
                login: "a".into(),
                name: None,
                avatar_url: "x".into(),
                bot: false,
                reviewer: circular_types::pull::ReviewerKind::Human,
            },
            &webhook(),
        )
        .await?;
    let s = tx
        .insert(
            SessionId::parse("ses_01JF8ZQK3V7W9X2Y4Z6A8B0C1D")?,
            &Session {
                user: node("U_a"),
                login: "a".into(),
                client: ClientKind::Web,
                signed_in_at: chrono::Utc::now(),
                last_seen_at: chrono::Utc::now(),
                expires_at: chrono::Utc::now(),
            },
            &Provenance::new(FieldSource::Circular),
        )
        .await?;
    tx.commit().await?;
    assert!(s.version > a.version);

    let rows: Vec<circular_server::db::EventRow> = sqlx::query_as(sql::EVENTS_FOR_OBJECT)
        .bind("U_a")
        .fetch_all(&pool)
        .await?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].seq, a.version);
    let event = Event::<User>::try_from(rows[0].clone())?;
    assert_eq!(event.object(), Some(&a));

    // Private kinds are versioned, but their events carry nothing and can't be read back.
    let rows: Vec<circular_server::db::EventRow> = sqlx::query_as(sql::EVENTS_FOR_OBJECT)
        .bind(s.id.as_str())
        .fetch_all(&pool)
        .await?;
    assert_eq!(rows.len(), 1);
    assert!(rows[0].payload.is_none());
    assert!(Event::<Session>::try_from(rows[0].clone()).is_err());

    // The schema refuses a private payload even outside Tx.
    let err = sqlx::query("INSERT INTO events (seq, object_type, object_id, op, payload) VALUES (999, 'session', 'ses_x', 'create', '{}')")
        .execute(&pool)
        .await
        .unwrap_err();
    assert_eq!(sqlstate(&err).as_deref(), Some("23514"));
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_lock_checks_version_and_type(pool: PgPool) -> R {
    migrate(&pool).await?;
    let mut tx = Tx::begin(&pool).await?;
    let created = tx
        .insert(node::<IssueId>("I_1"), &issue(1), &webhook())
        .await?;
    tx.commit().await?;

    let mut tx = Tx::begin(&pool).await?;
    let mode = circular_server::db::LockMode::Share;
    let err = tx
        .lock::<Issue>(&created.id, mode, Some(created.version + 1))
        .await
        .unwrap_err();
    assert!(matches!(err, ServerError::VersionConflict { .. }));
    let err = tx
        .lock::<Comment>(&node("I_1"), mode, None)
        .await
        .unwrap_err();
    assert!(matches!(err, ServerError::NotFound { .. }));
    assert_eq!(
        tx.lock::<Issue>(&created.id, mode, Some(created.version))
            .await?,
        created
    );
    Ok(())
}

/// Two writers creating the same mirrored object: the loser's error is retryable, so
/// `with_retry` runs it again and it finds the row (plan 04 implementation note 13).
#[sqlx::test(migrations = false)]
async fn db_lost_insert_race_is_retryable(pool: PgPool) -> R {
    migrate(&pool).await?;
    let user = User {
        login: "a".into(),
        name: None,
        avatar_url: "x".into(),
        bot: false,
        reviewer: circular_types::pull::ReviewerKind::Human,
    };
    let id: UserId = node("U_race");
    let mut first = Tx::begin(&pool).await?;
    first.insert(id.clone(), &user, &webhook()).await?;
    first.commit().await?;
    let mut second = Tx::begin(&pool).await?;
    let e = second.insert(id, &user, &webhook()).await.unwrap_err();
    assert!(e.is_unique_violation());
    assert!(e.is_retryable(), "{e}");

    // Other unique violations aren't: a retry would hit them again.
    let other = ServerError::Sqlx(
        sqlx::raw_sql("CREATE TEMP TABLE t (x int UNIQUE); INSERT INTO t VALUES (1), (1)")
            .execute(&pool)
            .await
            .unwrap_err(),
    );
    assert!(other.is_unique_violation());
    assert!(!other.is_retryable());
    Ok(())
}
