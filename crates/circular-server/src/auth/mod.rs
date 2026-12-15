//! Sign-in, sessions, membership and stored GitHub user tokens (plan 03 §6).
//!
//! People sign in through the GitHub App's OAuth flow (D3), or in token mode through a plain
//! OAuth App's (D112). A session is an object named by a biscuit that carries only the session
//! and user (D76); every request reads the session and the user's memberships, cached for 30 s,
//! and runs `circular-auth`'s policy.

pub(crate) mod members;
mod session;
mod signin;
mod token;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

use circular_auth::{DataKey, SessionKey};
use circular_github::{GitHub, GitHubError, OAuthApp, Secret};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use url::Url;

use crate::error::Result;

pub use session::Principal;
pub use signin::check_return_to;

/// The scopes a plain OAuth App asks for in token mode (D112): `repo` for issues, comments
/// and the lookups, `project` for Project items. Users write as themselves (D3, D28). Team
/// checks use the server token, so users need no `read:org`.
pub const TOKEN_MODE_SCOPES: &str = "repo project";

/// `[server.auth]` (plan 03 §2).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct AuthConfig {
    /// Where the server is reached; the OAuth callback is `{public_url}/auth/github/callback`.
    pub public_url: Url,
    /// The OAuth client id: the GitHub App's, or in token mode a plain OAuth App's (D112).
    pub client_id: String,
    pub client_secret_path: PathBuf,
    /// GitHub's web origin, `https://github.com` unless tests point it at the fake.
    #[serde(default = "default_oauth_url")]
    pub oauth_url: Url,
    pub session_key_path: PathBuf,
    pub data_key_path: PathBuf,
    /// GitHub logins of server admins (D78), compared case-insensitively.
    #[serde(default)]
    pub admins: Vec<String>,
    /// How long a session lives after its last use (D77).
    #[serde(default = "default_ttl")]
    pub session_ttl_days: u32,
}

fn default_oauth_url() -> Url {
    Url::parse("https://github.com").expect("valid URL")
}
const fn default_ttl() -> u32 {
    30
}

impl AuthConfig {
    /// A config with every default, for the App whose OAuth client is `client_id`.
    pub fn new(
        public_url: Url,
        client_id: impl Into<String>,
        client_secret_path: PathBuf,
        session_key_path: PathBuf,
        data_key_path: PathBuf,
    ) -> Self {
        Self {
            public_url,
            client_id: client_id.into(),
            client_secret_path,
            oauth_url: default_oauth_url(),
            session_key_path,
            data_key_path,
            admins: Vec::new(),
            session_ttl_days: default_ttl(),
        }
    }

    fn redirect_uri(&self) -> String {
        let mut u = self.public_url.clone();
        let path = format!("{}/auth/github/callback", u.path().trim_end_matches('/'));
        u.set_path(&path);
        u.to_string()
    }

    /// GitHub's web origin, `oauth_url` without a trailing slash.
    pub fn github_url(&self) -> String {
        self.oauth_url.as_str().trim_end_matches('/').to_owned()
    }

    fn is_admin(&self, login: &str) -> bool {
        self.admins.iter().any(|a| a.eq_ignore_ascii_case(login))
    }
}

/// Everything sign-in and request authentication need. One per server process.
pub struct Auth {
    pool: PgPool,
    github: GitHub,
    oauth: OAuthApp,
    session_key: SessionKey,
    data_key: DataKey,
    config: AuthConfig,
    /// Verified sessions and their memberships, for 30 s (gap-fill 6).
    cache: Mutex<HashMap<circular_types::SessionId, session::Cached>>,
}

impl std::fmt::Debug for Auth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Auth")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl Auth {
    /// An `Auth` over `pool`, checking teams and users through `github`.
    pub fn new(
        pool: PgPool,
        github: GitHub,
        oauth: OAuthApp,
        session_key: SessionKey,
        data_key: DataKey,
        config: AuthConfig,
    ) -> Self {
        Self {
            pool,
            github,
            oauth,
            session_key,
            data_key,
            config,
            cache: Mutex::new(HashMap::new()),
        }
    }

    /// Reads the client secret and both keys from the files `config` names. In token mode
    /// (D112) the client is a plain OAuth App, which asks for [`TOKEN_MODE_SCOPES`].
    pub fn from_config(pool: PgPool, github: GitHub, config: AuthConfig) -> Result<Self> {
        let secret = std::fs::read_to_string(&config.client_secret_path).map_err(|e| {
            GitHubError::Config(format!("{}: {e}", config.client_secret_path.display()))
        })?;
        let mut oauth = OAuthApp::new(
            config.client_id.clone(),
            Secret::new(secret.trim()),
            config.oauth_url.clone(),
        )?;
        if github.is_token_mode() {
            oauth = oauth.with_scopes(TOKEN_MODE_SCOPES);
        }
        let session_key = SessionKey::load(&config.session_key_path)?;
        let data_key = DataKey::load(&config.data_key_path)?;
        Ok(Self::new(
            pool,
            github,
            oauth,
            session_key,
            data_key,
            config,
        ))
    }

    pub fn config(&self) -> &AuthConfig {
        &self.config
    }
}

/// Deletes expired sign-in attempts, one-time codes and sessions. The inbox worker runs it
/// hourly, alongside pruning deliveries.
pub(crate) async fn prune(pool: &PgPool) -> Result<u64> {
    let attempts =
        sqlx::query("DELETE FROM signin_attempts WHERE created_at < now() - interval '10 minutes'")
            .execute(pool)
            .await?
            .rows_affected();
    let codes = sqlx::query("DELETE FROM signin_codes WHERE expires_at < now()")
        .execute(pool)
        .await?
        .rows_affected();
    let sessions = session::prune_expired(pool).await?;
    Ok(attempts + codes + sessions)
}
