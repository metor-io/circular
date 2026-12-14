//! Blobs for diffs (plan 16 §6.3, D152, D153): one blob's bytes, many blobs' text as NDJSON for
//! the first paint of a pull request, and the blob a file had at a commit. Each answers 404 for
//! a repo the workspace's replica doesn't cover.

use std::collections::BTreeSet;

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use circular_auth::Operation;
use circular_types::api::{BlobAt, BlobPath, BlobText, BlobsRequest};
use circular_types::codes::Code;
use circular_types::{RepoId, Workspace, WorkspaceId};
use tokio::sync::mpsc;

use super::AppState;
use super::extract::{Body as JsonBody, Caller, Path, Query};
use crate::error::{Result, ServerError};
use crate::sync::{Blob, store};

/// Blobs never change, so a client keeps them as long as it likes.
const IMMUTABLE: &str = "private, max-age=31536000, immutable";

/// The installation of `ws`, once its replica is known to cover `repo`.
async fn check_repo(s: &AppState, ws: &WorkspaceId, repo: &RepoId) -> Result<u64> {
    let mut conn = s.pool.acquire().await?;
    let missing = || ServerError::NotFound {
        what: format!("repo {repo} in workspace {ws}"),
    };
    if !crate::replica::covers_repo(&mut conn, ws, repo.as_str()).await? {
        return Err(missing());
    }
    let workspace = store::find::<Workspace>(&mut conn, ws).await?.ok_or_else(missing)?;
    Ok(workspace.spec.installation_id)
}

fn too_large(oid: &str) -> ServerError {
    ServerError::api(
        Code::BlobTooLarge,
        format!("blob {oid} is over 10 MiB, which Circular never reads"),
    )
}

/// `GET …/repos/{repo}/blobs/{oid}`: the raw bytes, cached by the client for good.
pub(super) async fn blob(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, repo, oid)): Path<(WorkspaceId, RepoId, String)>,
    headers: HeaderMap,
) -> Result<Response> {
    caller.check(&s, Operation::Read, &ws)?;
    let installation = check_repo(&s, &ws, &repo).await?;
    let etag = format!("\"{oid}\"");
    let cached = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|t| t.trim() == etag));
    if cached {
        return Ok((StatusCode::NOT_MODIFIED, [(header::ETAG, etag)]).into_response());
    }
    let Some(found) = s.sync.blob(installation, &repo, &oid).await? else {
        return Err(ServerError::NotFound {
            what: format!("blob {oid} in repo {repo}"),
        });
    };
    let bytes = found.bytes.ok_or_else(|| too_large(&oid))?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
            (header::CACHE_CONTROL, IMMUTABLE.to_owned()),
            (header::ETAG, etag),
        ],
        bytes,
    )
        .into_response())
}

/// One NDJSON line for `b`.
fn line(b: Blob) -> BlobText {
    let text = b
        .bytes
        .filter(|_| !b.binary)
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
    BlobText {
        oid: b.oid,
        size: b.size,
        binary: b.binary,
        text,
        missing: false,
    }
}

/// `POST …/repos/{repo}/blobs {oids}`: NDJSON of [`BlobText`], cached blobs first, the rest as
/// GitHub answers, so the first files paint before the last arrive (gap-fill 12). A blob the
/// repo doesn't have answers `missing`; a stream cut short by a GitHub failure ends early.
pub(super) async fn batch(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, repo)): Path<(WorkspaceId, RepoId)>,
    JsonBody(req): JsonBody<BlobsRequest>,
) -> Result<Response> {
    caller.check(&s, Operation::Read, &ws)?;
    let installation = check_repo(&s, &ws, &repo).await?;
    if req.oids.len() > BlobsRequest::MAX {
        return Err(ServerError::api(
            Code::BadRequest,
            format!("ask for at most {} blobs at once", BlobsRequest::MAX),
        ));
    }
    let mut seen = BTreeSet::new();
    let oids: Vec<String> = req.oids.into_iter().filter(|o| seen.insert(o.clone())).collect();
    let stored = s.sync.stored_blobs(&repo, &oids).await?;
    let (tx, rx) = mpsc::channel::<BlobText>(64);
    let sync = s.sync.clone();
    tokio::spawn(async move {
        let have: BTreeSet<String> = stored.iter().map(|b| b.oid.clone()).collect();
        for b in stored {
            if tx.send(line(b)).await.is_err() {
                return;
            }
        }
        let rest: Vec<String> = oids.into_iter().filter(|o| !have.contains(o)).collect();
        for chunk in rest.chunks(circular_github::GitHub::BLOBS_PER_CALL) {
            let found = match sync.read_blobs(installation, &repo, chunk).await {
                Ok(f) => f,
                Err(e) => {
                    tracing::warn!(%repo, error = %e, "reading blobs through");
                    return;
                }
            };
            for (oid, b) in found {
                let l = b.map_or_else(
                    || BlobText {
                        oid,
                        size: 0,
                        binary: false,
                        text: None,
                        missing: true,
                    },
                    line,
                );
                if tx.send(l).await.is_err() {
                    return;
                }
            }
        }
    });
    // Fused, because the compression layer polls the body again after it ends.
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        let l = rx.recv().await?;
        let mut v = serde_json::to_vec(&l).unwrap_or_default();
        v.push(b'\n');
        Some((Ok::<_, std::io::Error>(Bytes::from(v)), rx))
    });
    let stream = futures_util::StreamExt::fuse(stream);
    Ok((
        [(header::CONTENT_TYPE, "application/x-ndjson")],
        Body::from_stream(stream),
    )
        .into_response())
}

/// `GET …/repos/{repo}/blob?commit=&path=`: the blob `path` had at `commit`.
pub(super) async fn at(
    State(s): State<AppState>,
    caller: Caller,
    Path((ws, repo)): Path<(WorkspaceId, RepoId)>,
    Query(q): Query<BlobPath>,
) -> Result<Json<BlobAt>> {
    caller.check(&s, Operation::Read, &ws)?;
    let installation = check_repo(&s, &ws, &repo).await?;
    s.sync
        .blob_at(installation, &repo, &q.commit, &q.path)
        .await?
        .map(Json)
        .ok_or_else(|| ServerError::NotFound {
            what: format!("{} at {} in repo {repo}", q.path, q.commit),
        })
}
