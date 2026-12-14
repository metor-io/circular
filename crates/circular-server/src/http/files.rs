

//! Repo files as documents (plan 14 §2.4, plan 18): browsing a docs repo's folders, reading a
//! file as published or in a pull request, opening the pull request a document is edited in,
//! and creating, moving and deleting documents (D140).

use axum::Json;
use axum::extract::State;
use circular_auth::Operation;
use circular_github::Writer;
use circular_types::api::{
    CreateDocument, DeleteDocument, DocPull, DocumentChanged, EntryKind, FileRead, MoveDocument, OpenDocPull,
    TreeEntry,
};
use circular_types::codes::Code;
use circular_types::{Document, FieldSource, Object, Provenance, RepoId, UserId, Workspace, WorkspaceId};
use serde::Deserialize;

use super::AppState;
use super::extract::{Body, Caller, Path, Query};
use crate::error::{Result, ServerError};
use crate::live::files::{self, DocCommitted};
use crate::sync::store;

/// `?path=`, from the repo's root.
#[derive(Deserialize)]
pub(super) struct PathParam {
    #[serde(default)]
    path: String,
}

/// The workspace, if its Docs section covers `repo`.
async fn covering(s: &AppState, ws: &WorkspaceId, repo: &RepoId) -> Result<Object<Workspace>> {
    let found = store::find::<Workspace>(&mut *s.pool.acquire().await?, ws).await?;
    found
        .filter(|w| w.spec.docs.as_ref().is_some_and(|d| d.covers(repo)))
        .ok_or_else(|| ServerError::NotFound { what: format!("docs repo {repo}") })
}

/// GitHub refusing the App's contents reads means the installation hasn't approved them.
fn not_permitted(e: ServerError) -> ServerError {
    match e.code() {
        Code::GithubForbidden => ServerError::api(
            Code::DocsNotPermitted,
            "the GitHub App can't read this repository's files; an owner must approve its Contents permission",
        ),
        _ => e,
    }
}

pub(super) async fn tree(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, repo)): Path<(WorkspaceId, RepoId)>,
    Query(p): Query<PathParam>,
) -> Result<Json<Vec<TreeEntry>>> {
    caller.check(&s, Operation::Read, &ws)?;
    covering(&s, &ws, &repo).await?;
    let github = s.sync.github();
    let head = files::repo_head(github, &mut *s.pool.acquire().await?, &repo).await?;
    let folder = p.path.trim_matches('/');
    let listed = github
        .list_folder(head.installation, &head.full_name, &head.head, folder)
        .await
        .map_err(|e| not_permitted(e.into()))?;
    let mut entries: Vec<TreeEntry> = listed
        .into_iter()
        .map(|e| TreeEntry {
            kind: match e.kind.as_str() {
                "dir" => EntryKind::Folder,
                _ if Document::is_markdown(&e.name) => EntryKind::Markdown,
                _ => EntryKind::File,
            },
            name: e.name,
            path: e.path,
            size: e.size,
        })
        .collect();
    // Files that so far exist only in an open pull request (gap-fill 6, D180): ones its
    // revision adds, and ones being edited on its branch.
    let reviewed: Vec<String> = sqlx::query_scalar(
        "SELECT d->>'path' FROM objects p, jsonb_array_elements(COALESCE(p.payload->'docs', '[]'::jsonb)) d
          WHERE p.type = 'pull_request' AND p.payload->>'repo' = $1 AND p.payload->>'state' = 'open'
            AND d->>'status' = 'added'
         UNION
         SELECT d.payload->'target'->>'path' FROM objects d, objects p
          WHERE d.type = 'doc' AND d.payload->'target'->>'repo' = $1
            AND p.type = 'pull_request' AND p.payload->>'repo' = $1 AND p.payload->>'state' = 'open'
            AND p.payload->'head'->>'name' = d.payload->'target'->>'branch'",
    )
    .bind(repo.as_str())
    .fetch_all(&s.pool)
    .await?;
    for path in reviewed {
        let parent = path.rsplit_once('/').map_or("", |(p, _)| p);
        if parent == folder && !entries.iter().any(|e| e.path == path) {
            let name = path.rsplit('/').next().unwrap_or(&path).to_owned();
            entries.push(TreeEntry { name, path, kind: EntryKind::Markdown, size: 0 });
        }
    }
    entries.sort_by(|a, b| {
        (a.kind != EntryKind::Folder)
            .cmp(&(b.kind != EntryKind::Folder))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(Json(entries))
}

/// `?path=&pr=`: a file, from the repo's root, and the pull request to read it from.
#[derive(Deserialize)]
pub(super) struct ReadParams {
    #[serde(default)]
    path: String,
    #[serde(default)]
    pr: Option<u64>,
}

pub(super) async fn read(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, repo)): Path<(WorkspaceId, RepoId)>,
    Query(p): Query<ReadParams>,
) -> Result<Json<FileRead>> {
    caller.check(&s, Operation::Read, &ws)?;
    covering(&s, &ws, &repo).await?;
    let path = p.path.trim_matches('/').to_owned();
    let github = s.sync.github();
    let mut conn = s.pool.acquire().await?;
    let head = files::repo_head(github, &mut conn, &repo).await?;
    let document = crate::sync::docs_by_path(&mut conn, &repo).await?.remove(&path);
    // The published text, or a pull request's (D181). A fork's head is read by its commit,
    // since its branch isn't in this repo.
    let pull = match p.pr {
        Some(n) => Some(
            files::pull_numbered(&mut conn, &repo, n)
                .await?
                .ok_or_else(|| ServerError::NotFound { what: format!("pull request #{n}") })?,
        ),
        None => None,
    };
    drop(conn);
    let (branch, file) = match &pull {
        Some(pr) if pr.spec.head_in_repo() && pr.spec.is_open() => {
            let branch = pr.spec.head.name.clone();
            (branch.clone(), files::read_at(github, &head, &branch, &path).await)
        }
        Some(pr) => {
            let at = files::RepoHead { head: pr.spec.head.oid.clone(), default: pr.spec.head.name.clone(), ..head.clone() };
            (pr.spec.head.name.clone(), files::read_at(github, &at, &at.default, &path).await)
        }
        None => (head.default.clone(), files::read_at(github, &head, &head.default, &path).await),
    };
    let file = file.map_err(not_permitted)?;
    let blob = file.blob.ok_or_else(|| ServerError::NotFound { what: format!("file {path}") })?;
    Ok(Json(FileRead {
        document,
        text: file.text,
        blob,
        branch,
        pull: pull.map(|p| p.spec.number),
        read_only: file.read_only,
    }))
}

/// The pull request `branch` of `repo` heads, as a command answers it. One the command just
/// opened (`opened`, its node id) is read from GitHub first, so the replica has it at once
/// (D103).
async fn doc_pull(s: &AppState, repo: &RepoId, branch: &str, opened: Option<&str>, by: &UserId) -> Result<DocPull> {
    if let Some(id) = opened {
        let installation = files::installation_for(&mut *s.pool.acquire().await?, repo)
            .await?
            .unwrap_or_default();
        let p = Provenance { actor: Some(by.clone()), ..Provenance::new(FieldSource::Circular) };
        s.sync.refetch_pull(installation, id, &p).await?;
    }
    let found = files::pull_at(&mut *s.pool.acquire().await?, repo, branch).await?;
    let pr = found.ok_or_else(|| ServerError::api(Code::GithubUnexpected, "the pull request isn't synced yet"))?;
    Ok(DocPull { pull: pr.id, number: pr.spec.number, branch: branch.to_owned() })
}

async fn changed(s: &AppState, repo: &RepoId, c: DocCommitted, by: &UserId) -> Result<Json<DocumentChanged>> {
    let path = c.doc.spec.target.file().map(|(_, p)| p.to_owned()).unwrap_or_default();
    let pull = doc_pull(s, repo, &c.committed.branch, c.committed.opened.as_deref(), by).await?;
    Ok(Json(DocumentChanged { doc: c.doc, path, pull }))
}

/// `POST …/docs/pull`: opens the pull request a document is edited in, or answers the one
/// Circular already opened for it (D179).
pub(super) async fn open_pull(
    State(s): State<AppState>,
    caller: Caller,
    Path(ws): Path<WorkspaceId>,
    Body(req): Body<OpenDocPull>,
) -> Result<Json<DocPull>> {
    caller.check(&s, Operation::Write, &ws)?;
    covering(&s, &ws, &req.repo).await?;
    let path = req.path.trim_matches('/');
    if !Document::is_markdown(path) {
        return Err(ServerError::api(Code::DocNotMarkdown, "only Markdown files open as documents"));
    }
    if req.title.trim().is_empty() {
        return Err(ServerError::api(Code::BadRequest, "a pull request needs a title"));
    }
    let user = &caller.0.user;
    let token = s.auth.user_token(user).await?;
    let (id, branch, created) = s
        .hub
        .live()
        .open_pull(s.sync.github(), &req.repo, path, &req.title, Writer::User(&token))
        .await?;
    let opened = created.then_some(id.as_str());
    Ok(Json(doc_pull(&s, &req.repo, &branch, opened, user).await?))
}

pub(super) async fn create(
    State(s): State<AppState>,
    caller: Caller,
    Path(ws): Path<WorkspaceId>,
    Body(req): Body<CreateDocument>,
) -> Result<Json<DocumentChanged>> {
    caller.check(&s, Operation::Write, &ws)?;
    covering(&s, &ws, &req.repo).await?;
    if req.title.trim().is_empty() {
        return Err(ServerError::api(Code::BadRequest, "a document needs a title"));
    }
    let user = &caller.0.user;
    let token = s.auth.user_token(user).await?;
    let live = s.hub.live();
    let done = live
        .create_document(s.sync.github(), &req.repo, &req.folder, &req.title, Writer::User(&token))
        .await?;
    changed(&s, &req.repo, done, user).await
}

pub(super) async fn relocate(
    State(s): State<AppState>,
    caller: Caller,
    Path(ws): Path<WorkspaceId>,
    Body(req): Body<MoveDocument>,
) -> Result<Json<DocumentChanged>> {
    caller.check(&s, Operation::Write, &ws)?;
    covering(&s, &ws, &req.repo).await?;
    let user = &caller.0.user;
    let token = s.auth.user_token(user).await?;
    let done = s
        .hub
        .live()
        .move_document(s.sync.github(), &req.repo, req.from.trim_matches('/'), &req.to, Writer::User(&token))
        .await?;
    changed(&s, &req.repo, done, user).await
}

pub(super) async fn delete(
    State(s): State<AppState>,
    caller: Caller,
    Path(ws): Path<WorkspaceId>,
    Body(req): Body<DeleteDocument>,
) -> Result<Json<DocumentChanged>> {
    caller.check(&s, Operation::Write, &ws)?;
    covering(&s, &ws, &req.repo).await?;
    let user = &caller.0.user;
    let token = s.auth.user_token(user).await?;
    let done = s
        .hub
        .live()
        .delete_document(s.sync.github(), &req.repo, req.path.trim_matches('/'), Writer::User(&token))
        .await?;
    changed(&s, &req.repo, done, user).await
}

/// `GET …/issues/{id}/mentions`: the documents whose text mentions the issue (plan 14 §6.3).
pub(super) async fn mentions(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, issue)): Path<(WorkspaceId, circular_types::IssueId)>,
) -> Result<Json<Vec<circular_types::DocumentId>>> {
    caller.check(&s, Operation::Read, &ws)?;
    Ok(Json(s.search.mentioned_in(&ws, &issue).await?))
}
