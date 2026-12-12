//! Errors talking to GitHub.

use circular_types::coded_diagnostic;
use circular_types::codes::Code;

/// Everything that can go wrong talking to GitHub or reading what it sends.
#[derive(Debug, thiserror::Error)]
pub enum GitHubError {
    /// A non-success status that retries didn't cure.
    #[error("GitHub returned {status} for {what}: {message}")]
    Http {
        status: u16,
        what: String,
        message: String,
    },
    /// A GraphQL response with errors other than NOT_FOUND.
    #[error("GitHub GraphQL {operation} failed: {}", messages.join("; "))]
    GraphQl {
        operation: &'static str,
        messages: Vec<String>,
    },
    #[error("GitHub rate limit exhausted for {what}")]
    RateLimited { what: String },
    /// GitHub refused the App JWT or the installation.
    #[error("GitHub refused the App credentials: {0}")]
    Auth(String),
    /// GitHub rejected the server token of token mode (D112) with a 401, or the client is
    /// backing off after such a rejection.
    #[error("GitHub rejected the server token for {what}: it is invalid or revoked")]
    TokenRejected { what: String },
    #[error("invalid GitHub App private key: {0}")]
    PrivateKey(String),
    #[error("webhook signature doesn't match")]
    SignatureInvalid,
    #[error("malformed webhook delivery: {0}")]
    BadPayload(String),
    /// A response that parsed as HTTP but not as what the query expects.
    #[error("unexpected GitHub response for {what}: {message}")]
    Unexpected { what: String, message: String },
    /// GitHub refused an OAuth code exchange or refresh.
    #[error("GitHub OAuth: {0}")]
    OAuth(String),
    /// `[server.github]` is incomplete, or a file it names couldn't be read.
    #[error("GitHub configuration: {0}")]
    Config(String),
    /// The request never got a response.
    #[error("couldn't reach GitHub for {what}: {source}")]
    Transport {
        what: String,
        #[source]
        source: reqwest::Error,
    },
}

coded_diagnostic!(GitHubError, |e| match e {
    GitHubError::Http { .. } | GitHubError::Transport { .. } => Code::GithubHttp,
    GitHubError::GraphQl { .. } => Code::GithubGraphql,
    GitHubError::RateLimited { .. } => Code::GithubRateLimited,
    GitHubError::Auth(_) => Code::GithubAuth,
    GitHubError::TokenRejected { .. } => Code::GithubTokenRejected,
    GitHubError::PrivateKey(_) => Code::GithubPrivateKey,
    GitHubError::SignatureInvalid => Code::WebhookSignatureInvalid,
    GitHubError::BadPayload(_) => Code::WebhookBadPayload,
    GitHubError::Unexpected { .. } => Code::GithubUnexpected,
    GitHubError::Config(_) => Code::GithubConfig,
    GitHubError::OAuth(_) => Code::GithubOauth,
});

impl GitHubError {
    /// Whether GitHub answered 404, which some REST endpoints use for "no such membership".
    pub fn is_not_found(&self) -> bool {
        matches!(self, Self::Http { status: 404, .. })
    }

    /// Whether GitHub rejected the credentials (401), such as a revoked user token.
    pub fn is_unauthorized(&self) -> bool {
        matches!(self, Self::Http { status: 401, .. })
    }

    /// Whether GitHub rejected the server token of token mode, or the client is backing off
    /// after it did. The client has logged it once for the streak, so callers needn't.
    pub fn is_token_rejected(&self) -> bool {
        matches!(self, Self::TokenRejected { .. })
    }
}
