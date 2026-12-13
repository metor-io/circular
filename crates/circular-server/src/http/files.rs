//! Repo files as documents (plan 14 §2.4): browsing a docs repo's folders, reading a file at
//! its document's branch, and creating, moving and deleting documents (D140).

use axum::Json;
use axum::extract::State;
use circular_auth::Operation;
use circular_github::Writer;
use circular_types::api::{
    CreateDocument, DeleteDocument, DocumentChanged, EntryKind, FileRead, MoveDocument, TreeEntry,
};
use circular_types::codes::Code;
use circular_types::live::Target;
use circular_types::{Document, Object, RepoId, Workspace, WorkspaceId};
use serde::Deserialize;

use super::AppState;
use super::extract::{Body, Caller, Path, Query};
use crate::error::{Result, ServerError};
use crate::live::files::{self, Committed};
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
    // Files that so far exist only on an open review, such as a new document (gap-fill 6).
    let reviewed: Vec<String> = sqlx::query_scalar(
        "SELECT payload->'target'->>'path' FROM objects
          WHERE type = 'doc' AND payload->'target'->>'repo' = $1
            AND payload->'review'->>'state' IN ('draft', 'open')",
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

pub(super) async fn read(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, repo)): Path<(WorkspaceId, RepoId)>,
    Query(p): Query<PathParam>,
) -> Result<Json<FileRead>> {
    caller.check(&s, Operation::Read, &ws)?;
    covering(&s, &ws, &repo).await?;
    let path = p.path.trim_matches('/').to_owned();
    let github = s.sync.github();
    let mut conn = s.pool.acquire().await?;
    let head = files::repo_head(github, &mut conn, &repo).await?;
    let document = crate::sync::docs_by_path(&mut conn, &repo).await?.remove(&path);
    let target = Target::RepoFile { repo: repo.clone(), branch: String::new(), path: path.clone() };
    let doc = crate::live::store::find_by_target(&mut conn, &target).await?;
    drop(conn);
    let branch = doc
        .and_then(|d| d.spec.review.filter(|r| r.open()))
        .map_or(head.default.clone(), |r| r.branch);
    let file = files::read_at(github, &head, &branch, &path).await.map_err(not_permitted)?;
    let blob = file.blob.ok_or_else(|| ServerError::NotFound { what: format!("file {path}") })?;
    Ok(Json(FileRead {
        document,
        text: file.text,
        blob,
        branch,
        read_only: file.read_only,
    }))
}

fn changed(c: Committed) -> Json<DocumentChanged> {
    let path = c.doc.spec.target.file().map(|(_, p)| p.to_owned()).unwrap_or_default();
    Json(DocumentChanged { doc: c.doc, path })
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
        .create_document(s.sync.github(), &req.repo, &req.folder, &req.title, user, Writer::User(&token))
        .await?;
    Ok(changed(done))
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
        .move_document(s.sync.github(), &req.repo, req.from.trim_matches('/'), &req.to, user, Writer::User(&token))
        .await?;
    Ok(changed(done))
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
        .delete_document(s.sync.github(), &req.repo, req.path.trim_matches('/'), user, Writer::User(&token))
        .await?;
    Ok(changed(done))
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
