//! Request extractors: the signed-in caller, and JSON and query bodies whose rejections are
//! `ApiError`s.

use axum::extract::{FromRequest, FromRequestParts, Request};
use axum::http::header::{AUTHORIZATION, SEC_WEBSOCKET_PROTOCOL};
use axum::http::request::Parts;
use circular_auth::{Operation, Resource};
use circular_types::WorkspaceId;
use circular_types::codes::Code;
use serde::de::DeserializeOwned;

use super::AppState;
use super::error::bad_request;
use crate::auth::Principal;
use crate::error::{Result, ServerError};

/// The signed-in caller, from `Authorization: Bearer` or, for WebSockets, the
/// `bearer.<token>` subprotocol.
#[derive(Clone, Debug)]
pub struct Caller(pub Principal);

impl FromRequestParts<AppState> for Caller {
    type Rejection = ServerError;

    async fn from_request_parts(parts: &mut Parts, s: &AppState) -> Result<Self> {
        let header = parts
            .headers
            .get(AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(str::to_owned);
        let protocol = || {
            parts
                .headers
                .get(SEC_WEBSOCKET_PROTOCOL)?
                .to_str()
                .ok()?
                .split(',')
                .map(str::trim)
                .find_map(|p| p.strip_prefix("bearer."))
                .map(str::to_owned)
        };
        let token = header.or_else(protocol).ok_or_else(|| {
            ServerError::api(Code::Unauthenticated, "send Authorization: Bearer <token>")
        })?;
        Ok(Self(s.auth.authenticate(&token).await?))
    }
}

impl Caller {
    /// Checks the caller may do `op` in workspace `ws`.
    pub fn check(&self, s: &AppState, op: Operation, ws: &WorkspaceId) -> Result<()> {
        s.auth.authorize(&self.0, op, Resource::Workspace, Some(ws))
    }

    /// Checks the caller is a server admin.
    pub fn check_server(&self, s: &AppState) -> Result<()> {
        s.auth
            .authorize(&self.0, Operation::Configure, Resource::Server, None)
    }
}

/// A JSON body whose rejection is `bad_request`.
pub struct Body<T>(pub T);

impl<T: DeserializeOwned, S: Send + Sync> FromRequest<S> for Body<T> {
    type Rejection = ServerError;

    async fn from_request(req: Request, state: &S) -> Result<Self> {
        let axum::Json(v) = axum::Json::<T>::from_request(req, state)
            .await
            .map_err(|e| match e.status().as_u16() {
                413 => ServerError::api(Code::PayloadTooLarge, e.body_text()),
                _ => bad_request(e.body_text()),
            })?;
        Ok(Self(v))
    }
}

/// A query string whose rejection is `bad_request`.
pub struct Query<T>(pub T);

impl<T: DeserializeOwned, S: Send + Sync> FromRequestParts<S> for Query<T> {
    type Rejection = ServerError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self> {
        let axum::extract::Query(v) = axum::extract::Query::<T>::from_request_parts(parts, state)
            .await
            .map_err(|e| bad_request(e.body_text()))?;
        Ok(Self(v))
    }
}

/// Path parameters whose rejection is `bad_request`.
pub struct Path<T>(pub T);

impl<T: DeserializeOwned + Send, S: Send + Sync> FromRequestParts<S> for Path<T> {
    type Rejection = ServerError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self> {
        let axum::extract::Path(v) = axum::extract::Path::<T>::from_request_parts(parts, state)
            .await
            .map_err(|e| bad_request(e.body_text()))?;
        Ok(Self(v))
    }
}
