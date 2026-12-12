//! The server's error type.

use circular_types::coded_diagnostic;
use circular_types::codes::Code;
use sea_orm::DbErr;

use crate::db::convert::ConvertError;

/// Convenience result alias defaulting to [`ServerError`].
pub type Result<T, E = ServerError> = std::result::Result<T, E>;

/// Every error the server produces. Plan 04 adds the wire form.
#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    #[error("{what} not found")]
    NotFound { what: String },
    /// A compare-and-set on the version lost: the object changed since it was read.
    #[error("{what} is at version {current}, not {expected}")]
    VersionConflict {
        what: String,
        expected: i64,
        current: i64,
    },
    #[error("too much contention; retry")]
    Contention,
    #[error(transparent)]
    Convert(#[from] ConvertError),
    /// A database error from sqlx; classified by SQLSTATE.
    #[error("database error: {0}")]
    Sqlx(#[from] sqlx::Error),
    #[error("migration failed: {0}")]
    Migration(DbErr),
    #[error(transparent)]
    GitHub(#[from] circular_github::GitHubError),
    #[error(transparent)]
    Auth(#[from] circular_auth::AuthError),
    /// The session was signed out, revoked or has expired.
    #[error("the session has ended")]
    SessionEnded,
    #[error("GitHub sign-in failed: {0}")]
    SigninFailed(String),
    #[error("{login} isn't a member of any workspace, invited, or a server admin")]
    SigninNotMember { login: String },
    #[error("the sign-in expired or was already used")]
    SigninExpired,
    #[error("return_to must be a path on this server or http://127.0.0.1:<port>/…, not {0:?}")]
    ReturnToInvalid(String),
    #[error("no usable GitHub token for {user}")]
    UserTokenMissing { user: String },
    /// An error with a code and message chosen by the handler.
    #[error("{message}")]
    Api {
        code: Code,
        message: String,
        details: serde_json::Value,
    },
    #[error("configuration: {0}")]
    Config(String),
    /// The embedding model couldn't be loaded or run.
    #[error("embedding model: {0}")]
    Model(String),
    #[error("serving http: {0}")]
    Io(#[from] std::io::Error),
}

coded_diagnostic!(ServerError, |e| e.code());

impl ServerError {
    /// The registered error code for this error.
    pub fn code(&self) -> Code {
        use circular_types::Coded;
        match self {
            Self::NotFound { .. } => Code::NotFound,
            Self::VersionConflict { .. } => Code::VersionConflict,
            Self::Contention => Code::Unavailable,
            Self::Convert(e) => e.code(),
            Self::Sqlx(_) => Code::Database,
            Self::Migration(_) => Code::MigrationFailed,
            Self::GitHub(e) => e.code(),
            Self::Auth(e) => e.code(),
            Self::SessionEnded => Code::SessionEnded,
            Self::SigninFailed(_) => Code::SigninFailed,
            Self::SigninNotMember { .. } => Code::SigninNotMember,
            Self::SigninExpired => Code::SigninExpired,
            Self::ReturnToInvalid(_) => Code::ReturnToInvalid,
            Self::UserTokenMissing { .. } => Code::UserTokenMissing,
            Self::Api { code, .. } => *code,
            Self::Config(_) => Code::ServerConfig,
            Self::Model(_) => Code::ModelInvalid,
            Self::Io(_) => Code::ServerIo,
        }
    }

    /// An error with `code` and `message`.
    pub fn api(code: Code, message: impl Into<String>) -> Self {
        Self::Api {
            code,
            message: message.into(),
            details: serde_json::Value::Null,
        }
    }

    /// The wire form of this error. Server-side failures keep their detail out of the message.
    pub fn to_api(&self) -> circular_types::api::ApiError {
        let code = self.code();
        let message = if code.http_status() >= 500 && !matches!(self, Self::GitHub(_) | Self::SigninFailed(_)) {
            tracing::error!(error = %self, "request failed");
            "internal error; see the server logs".to_owned()
        } else {
            self.to_string()
        };
        let e = circular_types::api::ApiError::new(code, message);
        match self {
            Self::Api { details, .. } => e.with_details(details.clone()),
            _ => e,
        }
    }

    /// Whether GitHub rejected the server token of token mode (D112). The GitHub client logs
    /// that once per streak, so loops that retry needn't log it again.
    pub fn is_token_rejected(&self) -> bool {
        matches!(self, Self::GitHub(e) if e.is_token_rejected())
    }

    /// Returns `true` for errors a fresh transaction may not hit: deadlocks, serialization
    /// failures, lock timeouts, and losing an insert race on `objects_pkey`. In that last case
    /// another transaction created the same mirrored object first; on retry the writer finds it and
    /// updates it instead.
    pub fn is_retryable(&self) -> bool {
        match self.sqlstate().as_deref() {
            Some("40P01" | "40001" | "55P03") => true,
            Some("23505") => self.constraint() == Some("objects_pkey"),
            _ => false,
        }
    }

    /// Returns `true` if this error is a Postgres unique-constraint violation (`23505`).
    pub fn is_unique_violation(&self) -> bool {
        self.sqlstate().as_deref() == Some("23505")
    }

    fn constraint(&self) -> Option<&str> {
        match self {
            Self::Sqlx(sqlx::Error::Database(d)) => d.constraint(),
            _ => None,
        }
    }

    fn sqlstate(&self) -> Option<std::borrow::Cow<'_, str>> {
        match self {
            Self::Sqlx(sqlx::Error::Database(d)) => d.code(),
            _ => None,
        }
    }
}
