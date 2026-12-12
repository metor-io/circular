//! Errors as responses: every non-2xx body is an `ApiError` (plan 04 §3).

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use circular_types::codes::Code;

use crate::error::ServerError;

impl IntoResponse for ServerError {
    fn into_response(self) -> Response {
        let e = self.to_api();
        let status = StatusCode::from_u16(self.code().http_status())
            .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        (status, Json(e)).into_response()
    }
}

/// The fallback for unknown routes.
pub(super) async fn not_found() -> ServerError {
    ServerError::api(Code::NotFound, "no such route")
}

/// Rejections from axum's extractors, as `bad_request`.
pub(super) fn bad_request(e: impl std::fmt::Display) -> ServerError {
    ServerError::api(Code::BadRequest, e.to_string())
}
