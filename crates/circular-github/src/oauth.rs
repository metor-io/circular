//! The user OAuth flow (D3, plan 03 §4): the authorize redirect, the code exchange with PKCE,
//! and refreshing expiring user tokens. The client is a GitHub App's or, in token mode, a plain
//! OAuth App's (D112), whose tokens carry scopes and don't expire.

use std::time::Duration;

use serde::Deserialize;
use url::Url;

use crate::error::GitHubError;
use crate::secret::Secret;

/// An OAuth client: its client id and secret, GitHub's web origin, and the scopes it asks for.
pub struct OAuthApp {
    client_id: String,
    /// Space-separated scopes, for a plain OAuth App; empty for a GitHub App.
    scopes: String,
    client_secret: Secret,
    oauth_url: Url,
    http: reqwest::Client,
}

impl std::fmt::Debug for OAuthApp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OAuthApp")
            .field("client_id", &self.client_id)
            .field("oauth_url", &self.oauth_url.as_str())
            .finish_non_exhaustive()
    }
}

/// A user token and its refresh token, as GitHub issued them. Lifetimes are in seconds;
/// `None` means the token doesn't expire.
#[derive(Clone, Debug)]
pub struct UserTokens {
    pub access: Secret,
    pub expires_in: Option<u64>,
    pub refresh: Option<Secret>,
    pub refresh_expires_in: Option<u64>,
}

#[derive(Deserialize)]
struct TokenBody {
    access_token: Option<String>,
    expires_in: Option<u64>,
    refresh_token: Option<String>,
    refresh_token_expires_in: Option<u64>,
    error: Option<String>,
    error_description: Option<String>,
}

impl OAuthApp {
    /// The OAuth client for the App with `client_id`. `oauth_url` is `https://github.com` for
    /// github.com.
    pub fn new(
        client_id: impl Into<String>,
        client_secret: Secret,
        oauth_url: Url,
    ) -> Result<Self, GitHubError> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|source| GitHubError::Transport {
                what: "OAuth client setup".into(),
                source,
            })?;
        Ok(Self {
            client_id: client_id.into(),
            scopes: String::new(),
            client_secret,
            oauth_url,
            http,
        })
    }

    /// Asks for `scopes`, space-separated, as a plain OAuth App must (D112). A GitHub App's
    /// permissions come from the App, so it asks for none.
    #[must_use]
    pub fn with_scopes(mut self, scopes: impl Into<String>) -> Self {
        self.scopes = scopes.into();
        self
    }

    /// Where to send the browser to sign in. The challenge is S256.
    pub fn authorize_url(&self, state: &str, challenge: &str, redirect_uri: &str) -> Url {
        let mut u = self.endpoint("login/oauth/authorize");
        u.query_pairs_mut()
            .append_pair("client_id", &self.client_id)
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("state", state)
            .append_pair("code_challenge", challenge)
            .append_pair("code_challenge_method", "S256");
        if !self.scopes.is_empty() {
            u.query_pairs_mut().append_pair("scope", &self.scopes);
        }
        u
    }

    /// Exchanges a callback's code for a user token.
    pub async fn exchange(
        &self,
        code: &str,
        verifier: &str,
        redirect_uri: &str,
    ) -> Result<UserTokens, GitHubError> {
        self.token(&[
            ("code", code),
            ("code_verifier", verifier),
            ("redirect_uri", redirect_uri),
        ])
        .await
    }

    /// Trades a refresh token for a new user token and refresh token. GitHub invalidates the old
    /// pair, so callers must serialize refreshes per user.
    pub async fn refresh(&self, refresh: &Secret) -> Result<UserTokens, GitHubError> {
        self.token(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh.expose()),
        ])
        .await
    }

    fn endpoint(&self, path: &str) -> Url {
        let mut base = self.oauth_url.clone();
        if !base.path().ends_with('/') {
            base.set_path(&format!("{}/", base.path()));
        }
        base.join(path).expect("relative path")
    }

    /// POSTs to the token endpoint. GitHub reports failures as `200 {"error": …}`.
    async fn token(&self, params: &[(&str, &str)]) -> Result<UserTokens, GitHubError> {
        let mut form = vec![
            ("client_id", self.client_id.as_str()),
            ("client_secret", self.client_secret.expose()),
        ];
        form.extend_from_slice(params);
        let resp = self
            .http
            .post(self.endpoint("login/oauth/access_token"))
            .header(reqwest::header::ACCEPT, "application/json")
            .header(reqwest::header::USER_AGENT, "circular")
            .form(&form)
            .send()
            .await
            .map_err(|source| GitHubError::Transport {
                what: "OAuth token".into(),
                source,
            })?;
        let status = resp.status();
        let body: TokenBody = resp
            .json()
            .await
            .map_err(|e| GitHubError::OAuth(format!("HTTP {status}: {e}")))?;
        if let Some(error) = body.error {
            let detail = body.error_description.unwrap_or_default();
            return Err(GitHubError::OAuth(format!("{error}: {detail}")));
        }
        let access = body
            .access_token
            .ok_or_else(|| GitHubError::OAuth(format!("HTTP {status} without a token")))?;
        Ok(UserTokens {
            access: Secret::new(access),
            expires_in: body.expires_in,
            refresh: body.refresh_token.map(Secret::new),
            refresh_expires_in: body.refresh_token_expires_in,
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    async fn app(server: &MockServer) -> OAuthApp {
        OAuthApp::new("Iv1.abc", Secret::new("shh"), server.uri().parse().unwrap()).unwrap()
    }

    #[tokio::test]
    async fn errors_arrive_as_200() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/login/oauth/access_token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "error": "bad_verification_code",
                "error_description": "The code passed is incorrect or expired."})))
            .mount(&server)
            .await;
        let err = app(&server)
            .await
            .exchange("c", "v", "http://x/cb")
            .await
            .unwrap_err();
        assert!(matches!(&err, GitHubError::OAuth(m) if m.starts_with("bad_verification_code")));
    }

    #[tokio::test]
    async fn exchange_and_refresh() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/login/oauth/access_token"))
            .and(body_string_contains("code_verifier=v"))
            .and(body_string_contains("client_secret=shh"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": "ghu_1", "expires_in": 28800, "refresh_token": "ghr_1",
                "refresh_token_expires_in": 15811200, "token_type": "bearer", "scope": ""})))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/login/oauth/access_token"))
            .and(body_string_contains("grant_type=refresh_token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": "ghu_2", "token_type": "bearer", "scope": ""})))
            .mount(&server)
            .await;
        let app = app(&server).await;
        let t = app.exchange("c", "v", "http://x/cb").await.unwrap();
        assert_eq!(t.access.expose(), "ghu_1");
        assert_eq!(t.expires_in, Some(28800));
        assert_eq!(t.refresh.as_ref().map(Secret::expose), Some("ghr_1"));
        // A token that doesn't expire carries no lifetime.
        let t = app.refresh(&Secret::new("ghr_1")).await.unwrap();
        assert_eq!(
            (t.access.expose(), t.expires_in, t.refresh.is_none()),
            ("ghu_2", None, true)
        );
        let u = app.authorize_url("st", "ch", "http://x/cb");
        assert_eq!(u.path(), "/login/oauth/authorize");
        assert!(u.query().unwrap().contains("code_challenge_method=S256"));
        assert!(!u.query().unwrap().contains("scope="));
        let app = app.with_scopes("repo project");
        let u = app.authorize_url("st", "ch", "http://x/cb");
        assert!(u.query().unwrap().contains("scope=repo+project"), "{u}");
        assert!(!format!("{app:?}").contains("shh"));
    }
}
