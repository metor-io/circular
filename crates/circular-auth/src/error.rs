use std::path::PathBuf;

use circular_types::coded_diagnostic;
use circular_types::codes::Code;

/// Everything that can go wrong with keys, tokens and sealing.
#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    /// The token didn't parse, isn't signed by this server, or lacks its claims.
    #[error("unauthenticated: {0}")]
    Unauthenticated(String),
    #[error("the token has expired")]
    TokenExpired,
    #[error("forbidden: {detail}")]
    Forbidden { detail: String },
    #[error("invalid key file {}: {reason}", path.display())]
    KeyFileInvalid { path: PathBuf, reason: String },
    #[error("{} already exists", .0.display())]
    KeyExists(PathBuf),
    /// Sealing or opening a stored secret failed: tampered, wrong key, or wrong object.
    #[error("couldn't open a sealed value: {0}")]
    Seal(String),
    #[error("couldn't mint a token: {0}")]
    Mint(String),
}

coded_diagnostic!(AuthError, |e| match e {
    AuthError::Unauthenticated(_) => Code::Unauthenticated,
    AuthError::TokenExpired => Code::TokenExpired,
    AuthError::Forbidden { .. } => Code::Forbidden,
    AuthError::KeyFileInvalid { .. } => Code::KeyFileInvalid,
    AuthError::KeyExists(_) => Code::KeyExists,
    AuthError::Seal(_) => Code::SealFailed,
    AuthError::Mint(_) => Code::MintFailed,
});
