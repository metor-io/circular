//! Workspace setup and administration (plan 04 §6, D83).

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use circular_auth::Operation;
use circular_types::api::{CreateWorkspace, FindProject, Invite, ProjectCandidate, ProjectField, SetTeams, UpdateWorkspace};
use circular_types::codes::Code;
use circular_types::{
    Chart, DocsConfig, FieldSource, Member, Object, ProjectItem, Provenance, Slug, Spec, UserId, View, Workspace,
    WorkspaceId, WriteJob,
};
use serde_json::json;

use super::AppState;
use super::extract::{Body, Caller, Path};
use crate::db::{LockMode, Tx};
use crate::error::{Result, ServerError};
use crate::sync::store::{self, select_objects};

fn by(caller: &Caller) -> Provenance {
    Provenance {
        source: FieldSource::Circular,
        actor: Some(caller.0.user.clone()),
        github_at: None,
    }
}

/// Runs a new workspace's first sync in the background (plan 02 §5.6).
fn spawn_bootstrap(s: &AppState, ws: WorkspaceId) {
    let sync = s.sync.clone();
    tokio::spawn(async move {
        if let Err(e) = sync.bootstrap(&ws).await {
            tracing::error!(error = %e, %ws, "workspace bootstrap failed");
        }
    });
}

/// Re-reads every item after a mapping change, in the background.
fn spawn_sweep(s: &AppState, ws: WorkspaceId) {
    let sync = s.sync.clone();
    tokio::spawn(async move {
        if let Err(e) = sync.sweep_workspace(&ws).await {
            tracing::error!(error = %e, %ws, "workspace sweep failed");
        }
    });
}

/// `POST /api/v1/setup/projects`.
pub(super) async fn find_project(
    State(s): State<AppState>,
    caller: Caller,
    Body(f): Body<FindProject>,
) -> Result<Json<ProjectCandidate>> {
    caller.check_server(&s)?;
    let found = s.sync.find_project(&f.owner, f.number).await?;
    Ok(Json(found.candidate(&f.owner)))
}

/// `POST /api/v1/workspaces`: stores the workspace and starts its first sync.
pub(super) async fn create(
    State(s): State<AppState>,
    caller: Caller,
    Body(c): Body<CreateWorkspace>,
) -> Result<(StatusCode, Json<Object<Workspace>>)> {
    caller.check_server(&s)?;
    if c.name.trim().is_empty() {
        return Err(ServerError::api(Code::BadRequest, "a workspace needs a name"));
    }
    let found = s.sync.find_project(&c.project.owner, c.project.number).await?;
    found.validate(&c.mapping)?;
    let mut spec = found.draft(&c.project.owner, c.mapping, c.statuses, c.default_done);
    spec.name = c.name.trim().to_owned();
    spec.estimate_scale = c.estimate_scale;
    spec.auto_add_repos = c.auto_add_repos;
    let create_fields = c.create_fields;
    let mut tx = Tx::begin(&s.pool).await?;
    // One workspace per Project (D6).
    if store::workspace_for_project(tx.conn(), spec.project.id.as_str())
        .await?
        .is_some()
    {
        return Err(ServerError::api(
            Code::BadRequest,
            "a workspace for this Project already exists",
        ));
    }
    let id = WorkspaceId::from_ulid(ulid::Ulid::new());
    spec.slug = claim_slug(&mut tx, &id, c.slug, &spec.name, &by(&caller)).await?;
    let slug = spec.slug.clone();
    let created = tx
        .insert(id.clone(), &spec, &by(&caller))
        .await
        .map_err(|e| taken_on_race(e, &slug))?;
    tx.commit().await.map_err(|e| taken_on_race(e, &slug))?;
    if !create_fields.is_empty() {
        let kind = circular_types::JobKind::CreateFields {
            roles: create_fields,
        };
        s.sync.enqueue_job(&id, kind, Some(&caller.0.user)).await?;
    }
    spawn_bootstrap(&s, id);
    Ok((StatusCode::CREATED, Json(created)))
}

/// `PATCH /api/v1/workspaces/{ws}`.
pub(super) async fn update(
    State(s): State<AppState>,
    caller: Caller,
    Path(ws): Path<WorkspaceId>,
    Body(u): Body<UpdateWorkspace>,
) -> Result<Json<Object<Workspace>>> {
    caller.check(&s, Operation::Configure, &ws)?;
    let current = {
        let mut conn = s.pool.acquire().await?;
        store::find::<Workspace>(&mut conn, &ws).await?
    }
    .ok_or_else(|| ServerError::NotFound {
        what: format!("workspace {ws}"),
    })?;
    let mut spec = current.spec.clone();
    if let Some(name) = u.name {
        if name.trim().is_empty() {
            return Err(ServerError::api(Code::BadRequest, "a workspace needs a name"));
        }
        spec.name = name.trim().to_owned();
    }
    let remap = u.mapping.as_ref().is_some_and(|m| *m != spec.mapping);
    if u.mapping.is_some() || u.statuses.is_some() || u.default_done.is_some() {
        let project = s
            .sync
            .project_definition(spec.installation_id, spec.project.id.as_str())
            .await?
            .ok_or_else(|| ServerError::api(Code::ProjectNotFound, "the Project is gone"))?;
        let found = crate::sync::FoundProject {
            installation: spec.installation_id,
            project,
        };
        let mapping = u.mapping.unwrap_or_else(|| spec.mapping.clone());
        found.validate(&mapping)?;
        let statuses = u.statuses.unwrap_or_else(|| spec.statuses.clone());
        let default_done = u.default_done.unwrap_or_else(|| spec.default_done.clone());
        if let Some(d) = &default_done
            && statuses
                .iter()
                .find(|s| &s.id == d)
                .is_none_or(|s| s.category != circular_types::StatusCategory::Done)
        {
            return Err(ServerError::api(
                Code::MappingInvalid,
                "the default done status must be a status in the done category",
            ));
        }
        let draft = found.draft(&spec.project.owner, mapping, statuses, default_done);
        spec.mapping = draft.mapping;
        spec.statuses = draft.statuses;
        spec.default_done = draft.default_done;
        spec.iterations = draft.iterations;
    }
    if let Some(scale) = u.estimate_scale {
        spec.estimate_scale = scale;
    }
    if let Some(repos) = u.auto_add_repos {
        spec.auto_add_repos = repos;
    }
    if let Some(mut docs) = u.docs {
        let turned_on = docs.enabled && !spec.docs.as_ref().is_some_and(|d| d.enabled);
        if turned_on {
            pin_docs_folders(&s, &ws, spec.installation_id, &mut docs).await;
        }
        spec.docs = Some(docs);
    }
    if let Some(mut reviews) = u.reviews {
        if reviews.enabled && reviews.repos.is_empty() {
            reviews.repos = workspace_repos(&s, &ws).await?;
        }
        let was = spec.reviews.as_ref().filter(|r| r.enabled);
        let added: Vec<_> = reviews
            .repos
            .iter()
            .filter(|r| reviews.enabled && !was.is_some_and(|w| w.repos.contains(r)))
            .cloned()
            .collect();
        s.sync.check_review_access(spec.installation_id, &added).await?;
        spec.reviews = Some(reviews);
    }
    let mut tx = Tx::begin(&s.pool).await?;
    let old = tx
        .lock::<Workspace>(&ws, LockMode::NoKeyUpdate, Some(current.version))
        .await?;
    if let Some(wanted) = u.slug
        && wanted != old.spec.slug
    {
        let slug = claim_slug(&mut tx, &ws, Some(wanted), &spec.name, &by(&caller)).await?;
        let previous = std::mem::replace(&mut spec.slug, slug);
        spec.former_slugs.retain(|s| *s != spec.slug && *s != previous);
        if !previous.is_empty() {
            spec.former_slugs.insert(0, previous);
        }
    }
    let slug = spec.slug.clone();
    let docs_changed = spec.docs != old.spec.docs;
    let old_docs = old.spec.docs.clone();
    let reviews_changed = spec.reviews != old.spec.reviews;
    let saved = if spec == old.spec {
        old
    } else {
        tx.update(&old, &spec, &by(&caller))
            .await
            .map_err(|e| taken_on_race(e, &slug))?
    };
    tx.commit().await.map_err(|e| taken_on_race(e, &slug))?;
    if remap {
        spawn_sweep(&s, ws);
    }
    if reviews_changed || docs_changed {
        // Bootstraps the review and docs repos (D180); ones turned off are collected by the
        // next sweep.
        s.sync.bootstrap_reviews(&saved).await?;
    }
    if docs_changed {
        // Both the old repos and the new: one no longer covered loses its mirror.
        let repos: std::collections::BTreeSet<&circular_types::RepoId> = [&old_docs, &saved.spec.docs]
            .into_iter()
            .flatten()
            .flat_map(|d| d.repos.keys())
            .collect();
        s.sync.enqueue_docs(saved.spec.installation_id, repos, &by(&caller)).await?;
    }
    Ok(Json(saved))
}

/// The repos of the workspace's issues, which review covers unless told otherwise (plan 16
/// §2.5).
async fn workspace_repos(s: &AppState, ws: &WorkspaceId) -> Result<Vec<circular_types::RepoId>> {
    let repos: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT i.payload->>'repo' FROM objects i
          WHERE i.type = 'issue' AND i.id IN (
            SELECT payload->>'issue' FROM objects WHERE type = 'project_item' AND workspace = $1)
          ORDER BY 1",
    )
    .bind(ws.as_str())
    .fetch_all(&s.pool)
    .await?;
    Ok(repos.into_iter().map(circular_types::RepoId::from).collect())
}

/// Pins `docs` in each repo of `config` that has that folder and pins nothing yet (gap-fill
/// 1). With no repos, the workspace's repos are offered first. GitHub failing leaves a repo
/// unpinned.
async fn pin_docs_folders(s: &AppState, ws: &WorkspaceId, installation: u64, config: &mut DocsConfig) {
    if config.repos.is_empty() {
        let repos: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT i.payload->>'repo' FROM objects i
              WHERE i.type = 'issue' AND i.id IN (
                SELECT payload->>'issue' FROM objects WHERE type = 'project_item' AND workspace = $1)",
        )
        .bind(ws.as_str())
        .fetch_all(&s.pool)
        .await
        .unwrap_or_default();
        for r in repos {
            config.repos.entry(circular_types::RepoId::from(r)).or_default();
        }
    }
    let github = s.sync.github();
    for (repo, folders) in config.repos.iter_mut().filter(|(_, f)| f.is_empty()) {
        let Ok(head) = crate::live::files::RepoHead::read(github, installation, repo).await else {
            continue;
        };
        let listed = github.list_folder(installation, &head.full_name, &head.head, "docs").await;
        if listed.is_ok_and(|l| !l.is_empty()) {
            folders.push("docs".to_owned());
        }
    }
}

async fn delete_scoped<T: Spec>(tx: &mut Tx, ws: &WorkspaceId, p: &Provenance) -> Result<()> {
    const SQL: &str = select_objects!("WHERE workspace = $1 AND type = $2::object_type");
    let rows: Vec<crate::db::ObjectRow> = sqlx::query_as(SQL)
        .bind(ws.as_str())
        .bind(T::TYPE.as_str())
        .fetch_all(tx.conn())
        .await?;
    for row in rows {
        let o = Object::<T>::try_from(row)?;
        let o = tx.lock::<T>(&o.id, LockMode::Update, None).await?;
        tx.delete(&o, p).await?;
    }
    Ok(())
}

/// `DELETE /api/v1/workspaces/{ws}`: the workspace and its scoped objects. Shared objects are
/// left to sync's garbage collection (gap-fill 9).
pub(super) async fn remove(
    State(s): State<AppState>,
    caller: Caller,
    Path(ws): Path<WorkspaceId>,
) -> Result<StatusCode> {
    caller.check_server(&s)?;
    let p = by(&caller);
    let mut tx = Tx::begin(&s.pool).await?;
    let old = tx.lock::<Workspace>(&ws, LockMode::Update, None).await?;
    delete_scoped::<ProjectItem>(&mut tx, &ws, &p).await?;
    delete_scoped::<Member>(&mut tx, &ws, &p).await?;
    delete_scoped::<View>(&mut tx, &ws, &p).await?;
    delete_scoped::<Chart>(&mut tx, &ws, &p).await?;
    delete_scoped::<WriteJob>(&mut tx, &ws, &p).await?;
    tx.delete(&old, &p).await?;
    for sql in [
        "DELETE FROM sync_state WHERE workspace = $1",
        "DELETE FROM sync_targets WHERE workspace = $1",
    ] {
        sqlx::query(sql).bind(ws.as_str()).execute(tx.conn()).await?;
    }
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `PUT /api/v1/workspaces/{ws}/teams`.
pub(super) async fn set_teams(
    State(s): State<AppState>,
    caller: Caller,
    Path(ws): Path<WorkspaceId>,
    Body(t): Body<SetTeams>,
) -> Result<StatusCode> {
    caller.check_server(&s)?;
    s.auth
        .set_teams(
            &ws,
            t.members_team.as_deref(),
            t.admins_team.as_deref(),
            &caller.0.user,
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/v1/workspaces/{ws}/invites`: answers with the invited user's id.
pub(super) async fn invite(
    State(s): State<AppState>,
    caller: Caller,
    Path(ws): Path<WorkspaceId>,
    Body(i): Body<Invite>,
) -> Result<(StatusCode, Json<serde_json::Value>)> {
    caller.check(&s, Operation::Configure, &ws)?;
    let user = s.auth.invite(&ws, &i.login, i.role, &caller.0.user).await?;
    Ok((StatusCode::CREATED, Json(json!({ "user": user }))))
}

/// `DELETE /api/v1/workspaces/{ws}/invites/{user}`.
pub(super) async fn uninvite(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, user)): Path<(WorkspaceId, UserId)>,
) -> Result<StatusCode> {
    caller.check(&s, Operation::Configure, &ws)?;
    s.auth.uninvite(&ws, &user, &caller.0.user).await?;
    Ok(StatusCode::NO_CONTENT)
}

// --- Slugs (D99) -------------------------------------------------------------------------------

fn slug_taken(slug: &Slug) -> ServerError {
    ServerError::api(Code::SlugTaken, format!("another workspace uses the slug {slug:?}"))
}

/// A unique-index race on slugs reads as `slug_taken`.
fn taken_on_race(e: ServerError, slug: &Slug) -> ServerError {
    if e.is_unique_violation() {
        slug_taken(slug)
    } else {
        e
    }
}

/// Picks the slug for `ws` inside `tx`: `wanted`, or one derived from `name` that no other
/// workspace uses now or used before. A wanted slug may be another workspace's former slug,
/// which that workspace then loses: current slugs win.
async fn claim_slug(
    tx: &mut Tx,
    ws: &WorkspaceId,
    wanted: Option<Slug>,
    name: &str,
    p: &Provenance,
) -> Result<Slug> {
    let others: Vec<Object<Workspace>> = store::workspaces(tx.conn())
        .await?
        .into_iter()
        .filter(|w| w.id != *ws)
        .collect();
    let current = |s: &Slug| others.iter().any(|w| w.spec.slug == *s);
    let slug = match wanted {
        Some(s) if current(&s) => return Err(slug_taken(&s)),
        Some(s) => s,
        None => {
            let base = Slug::from_name(name);
            let former = |s: &Slug| others.iter().any(|w| w.spec.former_slugs.contains(s));
            std::iter::once(base.clone())
                .chain((2..).map(|n| base.with_suffix(n)))
                .find(|s| !current(s) && !former(s))
                .unwrap_or(base)
        }
    };
    for w in others.iter().filter(|w| w.spec.former_slugs.contains(&slug)) {
        let old = tx.lock::<Workspace>(&w.id, LockMode::NoKeyUpdate, None).await?;
        let mut spec = old.spec.clone();
        spec.former_slugs.retain(|s| *s != slug);
        tx.update(&old, &spec, p).await?;
    }
    Ok(slug)
}

/// Gives every workspace stored before slugs a slug derived from its name. Runs at startup;
/// a no-op once all have one.
pub async fn backfill_slugs(pool: &sqlx::PgPool) -> Result<()> {
    let missing: Vec<WorkspaceId> = {
        let mut conn = pool.acquire().await?;
        store::workspaces(&mut conn)
            .await?
            .into_iter()
            .filter(|w| w.spec.slug.is_empty())
            .map(|w| w.id)
            .collect()
    };
    let p = Provenance {
        source: FieldSource::Circular,
        actor: None,
        github_at: None,
    };
    for ws in missing {
        let mut tx = Tx::begin(pool).await?;
        let old = tx.lock::<Workspace>(&ws, LockMode::NoKeyUpdate, None).await?;
        if !old.spec.slug.is_empty() {
            continue;
        }
        let slug = claim_slug(&mut tx, &ws, None, &old.spec.name, &p).await?;
        let mut spec = old.spec.clone();
        spec.slug = slug.clone();
        tx.update(&old, &spec, &p).await?;
        tx.commit().await?;
        tracing::info!(%ws, %slug, "gave a workspace a slug");
    }
    Ok(())
}

/// `GET /api/v1/workspaces/{ws}/fields`: the Project's fields with their options, read live,
/// for remapping them in settings.
pub(super) async fn fields(
    State(s): State<AppState>,
    caller: Caller,
    Path(ws): Path<WorkspaceId>,
) -> Result<Json<Vec<ProjectField>>> {
    caller.check(&s, Operation::Configure, &ws)?;
    let spec = {
        let mut conn = s.pool.acquire().await?;
        store::find::<Workspace>(&mut conn, &ws).await?
    }
    .ok_or_else(|| ServerError::NotFound {
        what: format!("workspace {ws}"),
    })?
    .spec;
    let project = s
        .sync
        .project_definition(spec.installation_id, spec.project.id.as_str())
        .await?
        .ok_or_else(|| ServerError::api(Code::ProjectNotFound, "the Project is gone"))?;
    let found = crate::sync::FoundProject {
        installation: spec.installation_id,
        project,
    };
    Ok(Json(found.fields()))
}
