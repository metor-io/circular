//! Sign-in routes over plan 03's `Auth` (plan 04 §4).

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::Json;
use circular_types::api::{Exchange, LoginParams, TokenResponse};
use serde::Deserialize;

use super::AppState;
use super::extract::{Body, Query};
use crate::error::{Result, ServerError};

/// `GET /auth/github/login`: redirects to GitHub.
pub(super) async fn login(State(s): State<AppState>, Query(p): Query<LoginParams>) -> Result<Redirect> {
    let url = s.auth.begin(&p.return_to, &p.challenge).await?;
    Ok(Redirect::to(url.as_str()))
}

#[derive(Deserialize)]
pub(super) struct CallbackParams {
    state: String,
    code: Option<String>,
}

/// `GET /auth/github/callback`: back to `return_to`, or a plain page when the sign-in can't be
/// matched to an attempt, since there is then nowhere trusted to send the browser.
pub(super) async fn callback(State(s): State<AppState>, Query(p): Query<CallbackParams>) -> Response {
    match s.auth.callback(&p.state, p.code.as_deref()).await {
        Ok(url) => Redirect::to(url.as_str()).into_response(),
        Err(e @ ServerError::SigninExpired) => (
            StatusCode::BAD_REQUEST,
            format!("{e}. Start signing in again from Circular."),
        )
            .into_response(),
        Err(e) => e.into_response(),
    }
}

/// `POST /auth/exchange`.
pub(super) async fn exchange(State(s): State<AppState>, Body(x): Body<Exchange>) -> Result<Json<TokenResponse>> {
    let token = s.auth.exchange(&x.code, &x.verifier).await?;
    Ok(Json(TokenResponse { token }))
}
