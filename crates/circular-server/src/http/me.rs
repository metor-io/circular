//! The caller's own profile and sessions.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use circular_types::api::{Me, MeWorkspace, SessionInfo};
use circular_types::{Role, SessionId};

use super::extract::{Caller, Path};
use super::AppState;
use crate::error::Result;
use crate::sync::store;

/// `GET /api/v1/me`. Server admins see every workspace as admin (plan 03 gap-fill 9).
pub(super) async fn me(State(s): State<AppState>, Caller(p): Caller) -> Result<Json<Me>> {
    let mut conn = s.pool.acquire().await?;
    let all = store::workspaces(&mut conn).await?;
    let workspaces = all
        .into_iter()
        .filter_map(|w| {
            let role = if p.server_admin {
                Some(Role::Admin)
            } else {
                p.roles.iter().find(|(id, _)| *id == w.id).map(|(_, r)| *r)
            }?;
            Some(MeWorkspace {
                id: w.id,
                name: w.spec.name,
                slug: w.spec.slug,
                former_slugs: w.spec.former_slugs,
                role,
            })
        })
        .collect();
    Ok(Json(Me {
        user: p.user,
        login: p.login,
        server_admin: p.server_admin,
        workspaces,
        github_url: s.auth.config().github_url(),
    }))
}

/// `GET /api/v1/me/sessions`.
pub(super) async fn sessions(State(s): State<AppState>, Caller(p): Caller) -> Result<Json<Vec<SessionInfo>>> {
    let list = s.auth.sessions(&p.user).await?;
    Ok(Json(
        list.into_iter()
            .map(|o| SessionInfo {
                current: o.id == p.session,
                id: o.id,
                client: o.spec.client,
                signed_in_at: o.spec.signed_in_at,
                last_seen_at: o.spec.last_seen_at,
                expires_at: o.spec.expires_at,
            })
            .collect(),
    ))
}

/// `DELETE /api/v1/me/sessions/{id}`: ends one of the caller's sessions.
pub(super) async fn end_session(
    State(s): State<AppState>,
    Caller(p): Caller,
    Path(id): Path<SessionId>,
) -> Result<StatusCode> {
    s.auth.end_session(&p.user, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/v1/me/sign-out`: ends the calling session.
pub(super) async fn sign_out(State(s): State<AppState>, Caller(p): Caller) -> Result<StatusCode> {
    s.auth.sign_out(&p).await?;
    Ok(StatusCode::NO_CONTENT)
}
