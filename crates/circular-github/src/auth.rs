//! Server authentication: a GitHub App's JWT and the installation tokens minted with it (D3),
//! or, in token mode, one personal access token (D112).

use std::collections::HashMap;

use chrono::{DateTime, TimeDelta, Utc};
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::error::GitHubError;
use crate::secret::Secret;

/// How long an app JWT is valid. GitHub allows at most 10 minutes.
const JWT_LIFETIME: TimeDelta = TimeDelta::minutes(9);
/// How far a JWT's `iat` is backdated, against clock skew.
const JWT_BACKDATE: TimeDelta = TimeDelta::seconds(60);
/// An installation token is refreshed once it has less than this left.
pub(crate) const TOKEN_REFRESH_MARGIN: TimeDelta = TimeDelta::minutes(5);

/// A GitHub App's id and private key.
#[derive(Clone)]
pub struct AppCredentials {
    pub app_id: u64,
    key: EncodingKey,
}

impl std::fmt::Debug for AppCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppCredentials")
            .field("app_id", &self.app_id)
            .finish_non_exhaustive()
    }
}

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
pub(crate) struct Claims {
    pub iat: i64,
    pub exp: i64,
    pub iss: String,
}

impl AppCredentials {
    /// Reads the PEM private key GitHub generated for the App.
    pub fn from_pem(app_id: u64, pem: &[u8]) -> Result<Self, GitHubError> {
        let key =
            EncodingKey::from_rsa_pem(pem).map_err(|e| GitHubError::PrivateKey(e.to_string()))?;
        Ok(Self { app_id, key })
    }

    /// An RS256 app JWT valid from a minute before `now` for 9 minutes.
    pub(crate) fn jwt(&self, now: DateTime<Utc>) -> Result<String, GitHubError> {
        let claims = Claims {
            iat: (now - JWT_BACKDATE).timestamp(),
            exp: (now + JWT_LIFETIME).timestamp(),
            iss: self.app_id.to_string(),
        };
        jsonwebtoken::encode(&Header::new(Algorithm::RS256), &claims, &self.key)
            .map_err(|e| GitHubError::PrivateKey(e.to_string()))
    }
}

/// How the server authenticates its own calls: sync reads and system writes.
#[derive(Clone, Debug)]
pub enum Credentials {
    /// A GitHub App, whose installation tokens are minted with its JWT (D3).
    App(AppCredentials),
    /// Token mode (D112): one personal access token, fine-grained or classic, that stands in
    /// for every installation. The installation ids the server passes are ignored.
    Token(Secret),
}

impl From<AppCredentials> for Credentials {
    fn from(app: AppCredentials) -> Self {
        Self::App(app)
    }
}

/// A minted installation token and when it expires.
#[derive(Clone, Debug)]
pub(crate) struct InstallationToken {
    pub token: Secret,
    pub expires_at: DateTime<Utc>,
}

/// Installation tokens by installation id, reused until close to expiry.
#[derive(Debug, Default)]
pub(crate) struct TokenCache {
    tokens: Mutex<HashMap<u64, InstallationToken>>,
}

impl TokenCache {
    /// The cached token for `installation`, minting one with `mint` when there's none or it's
    /// about to expire. The lock is held while minting, so concurrent callers mint once.
    pub async fn get<F, Fut>(
        &self,
        installation: u64,
        now: DateTime<Utc>,
        mint: F,
    ) -> Result<Secret, GitHubError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<InstallationToken, GitHubError>>,
    {
        let mut tokens = self.tokens.lock().await;
        if let Some(t) = tokens.get(&installation)
            && t.expires_at - now > TOKEN_REFRESH_MARGIN
        {
            return Ok(t.token.clone());
        }
        let fresh = mint().await?;
        let token = fresh.token.clone();
        tokens.insert(installation, fresh);
        Ok(token)
    }

    /// Forgets `installation`'s token, after GitHub rejected it.
    pub async fn forget(&self, installation: u64) {
        self.tokens.lock().await.remove(&installation);
    }
}

#[cfg(test)]
mod tests {
    use jsonwebtoken::{DecodingKey, Validation};

    use super::*;

    const KEY: &[u8] = include_bytes!("../tests/fixtures/test-app-key.pem");
    const PUB: &[u8] = include_bytes!("../tests/fixtures/test-app-key.pub.pem");

    #[test]
    fn jwt_claims_and_signature() {
        let creds = AppCredentials::from_pem(42, KEY).unwrap();
        let now = Utc::now();
        let jwt = creds.jwt(now).unwrap();
        let mut v = Validation::new(Algorithm::RS256);
        v.set_issuer(&["42"]);
        let data =
            jsonwebtoken::decode::<Claims>(&jwt, &DecodingKey::from_rsa_pem(PUB).unwrap(), &v)
                .unwrap();
        assert_eq!(data.claims.iat, (now - JWT_BACKDATE).timestamp());
        assert_eq!(data.claims.exp, (now + JWT_LIFETIME).timestamp());
    }

    #[test]
    fn bad_key_is_a_private_key_error() {
        let err = AppCredentials::from_pem(1, b"not a key").unwrap_err();
        assert!(matches!(err, GitHubError::PrivateKey(_)));
    }

    #[tokio::test]
    async fn tokens_are_cached_until_near_expiry() {
        let cache = TokenCache::default();
        let now = Utc::now();
        let mint = |n: &'static str, ttl: TimeDelta| {
            move || async move {
                Ok(InstallationToken {
                    token: Secret::new(n),
                    expires_at: now + ttl,
                })
            }
        };
        let a = cache
            .get(1, now, mint("a", TimeDelta::hours(1)))
            .await
            .unwrap();
        let b = cache
            .get(1, now, mint("b", TimeDelta::hours(1)))
            .await
            .unwrap();
        assert_eq!((a.expose(), b.expose()), ("a", "a"));
        // Near expiry, a new one is minted.
        let later = now + TimeDelta::minutes(56);
        let c = cache
            .get(1, later, mint("c", TimeDelta::hours(2)))
            .await
            .unwrap();
        assert_eq!(c.expose(), "c");
        // Other installations have their own.
        let d = cache
            .get(2, now, mint("d", TimeDelta::hours(1)))
            .await
            .unwrap();
        assert_eq!(d.expose(), "d");
        cache.forget(1).await;
        let e = cache
            .get(1, now, mint("e", TimeDelta::hours(1)))
            .await
            .unwrap();
        assert_eq!(e.expose(), "e");
    }
}
