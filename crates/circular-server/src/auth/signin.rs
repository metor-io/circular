//! Signing in through the GitHub App (plan 03 §6.2).

use std::time::SystemTime;

use chrono::{TimeDelta, Utc};
use circular_auth::{Pkce, SessionClaims, random_token};
use circular_github::queries::GhUser;
use circular_types::{
    ClientKind, Code, FieldSource, Provenance, Session, SessionId, Workspace, WorkspaceId,
};
use sha2::{Digest, Sha256};
use url::Url;

use super::Auth;
use super::members::{self, TeamSlot};
use crate::db::Tx;
use crate::error::{Result, ServerError};
use crate::sync::store::workspaces;

/// How long a one-time code may wait for its exchange.
const CODE_TTL: TimeDelta = TimeDelta::seconds(60);
/// How long the browser may spend at GitHub.
const ATTEMPT_TTL: TimeDelta = TimeDelta::minutes(10);

/// Checks `return_to`: a path on this server, or a loopback URL with a port for native apps
/// and the CLI (D42). Anything else would make the server an open redirect. From metor-ci.
pub fn check_return_to(return_to: &str) -> Result<ClientKind> {
    let bad = || ServerError::ReturnToInvalid(return_to.to_owned());
    if return_to.contains(['#', '\\']) || return_to.chars().any(char::is_control) {
        return Err(bad());
    }
    if return_to.starts_with('/') && !return_to.starts_with("//") {
        return Ok(ClientKind::Web);
    }
    let url = Url::parse(return_to).map_err(|_| bad())?;
    let loopback = match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain(d)) => d == "localhost",
        None => false,
    };
    if url.scheme() == "http"
        && loopback
        && url.port().is_some()
        && url.username().is_empty()
        && url.password().is_none()
    {
        return Ok(ClientKind::Native);
    }
    Err(bad())
}

/// A row of `signin_attempts`.
#[derive(sqlx::FromRow)]
struct Attempt {
    pkce_verifier: String,
    client_challenge: String,
    return_to: String,
    created_at: chrono::DateTime<Utc>,
}

/// A row of `signin_codes`.
#[derive(sqlx::FromRow)]
struct CodeRow {
    session: String,
    client_challenge: String,
    expires_at: chrono::DateTime<Utc>,
}

/// What sign-in learned about a user's teams in one workspace: for each slot the workspace
/// uses, whether the user is in that team.
struct TeamCheck {
    ws: WorkspaceId,
    slots: Vec<(TeamSlot, bool)>,
}

impl Auth {
    /// Starts a sign-in (plan 03 §6.2): checks `return_to`, stores the attempt with the
    /// client's PKCE challenge, and returns GitHub's authorize URL to redirect to.
    pub async fn begin(&self, return_to: &str, client_challenge: &str) -> Result<Url> {
        check_return_to(return_to)?;
        let challenge_ok = (43..=128).contains(&client_challenge.len())
            && client_challenge
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        if !challenge_ok {
            return Err(ServerError::SigninFailed(
                "the client's PKCE challenge must be 43 to 128 base64url characters".into(),
            ));
        }
        let state = random_token();
        let pkce = Pkce::default();
        sqlx::query(
            "INSERT INTO signin_attempts (state, pkce_verifier, client_challenge, return_to)
             VALUES ($1, $2, $3, $4)",
        )
        .bind(&state)
        .bind(&pkce.verifier)
        .bind(client_challenge)
        .bind(return_to)
        .execute(&self.pool)
        .await?;
        Ok(self
            .oauth
            .authorize_url(&state, &pkce.challenge(), &self.config.redirect_uri()))
    }

    /// Finishes a sign-in at GitHub's callback and returns where to redirect the browser:
    /// `return_to` with a one-time `code`, or with `error` and `message` if sign-in was refused.
    /// `code` is `None` when GitHub reported an error, such as the user declining.
    ///
    /// An unknown, used or expired `state` is `signin_expired`: with no attempt there is no
    /// trusted place to redirect to.
    pub async fn callback(&self, state: &str, code: Option<&str>) -> Result<Url> {
        let attempt = sqlx::query_as::<_, Attempt>(
            "DELETE FROM signin_attempts WHERE state = $1
             RETURNING pkce_verifier, client_challenge, return_to, created_at",
        )
        .bind(state)
        .fetch_optional(&self.pool)
        .await?
        .filter(|a| Utc::now() - a.created_at < ATTEMPT_TTL)
        .ok_or(ServerError::SigninExpired)?;
        let client = check_return_to(&attempt.return_to)?;
        let return_to = self.absolute(&attempt.return_to)?;
        let outcome = match code {
            Some(code) => self.finish(&attempt, client, code).await,
            None => Err(ServerError::SigninFailed(
                "GitHub didn't authorize the sign-in".into(),
            )),
        };
        let mut url = return_to;
        match outcome {
            Ok(one_time) => {
                url.query_pairs_mut().append_pair("code", &one_time);
            }
            Err(e) => {
                tracing::info!(error = %e, "sign-in refused");
                let code: Code = e.code();
                url.query_pairs_mut()
                    .append_pair("error", &code.to_string())
                    .append_pair("message", &e.to_string());
            }
        }
        Ok(url)
    }

    /// Redeems a one-time code with the client's PKCE verifier for a session token. Any
    /// failure is `signin_expired`, so a guess learns nothing.
    pub async fn exchange(&self, code: &str, verifier: &str) -> Result<String> {
        let row = sqlx::query_as::<_, CodeRow>(
            "DELETE FROM signin_codes WHERE code_hash = $1
             RETURNING session, client_challenge, expires_at",
        )
        .bind(Sha256::digest(code.as_bytes()).as_slice())
        .fetch_optional(&self.pool)
        .await?
        .ok_or(ServerError::SigninExpired)?;
        if row.expires_at <= Utc::now() || !Pkce::verify(verifier, &row.client_challenge) {
            return Err(ServerError::SigninExpired);
        }
        let id = SessionId::parse(&row.session).map_err(|_| ServerError::SigninExpired)?;
        let session = {
            let mut conn = self.pool.acquire().await?;
            crate::sync::store::find::<Session>(&mut conn, &id).await?
        }
        .ok_or(ServerError::SigninExpired)?;
        let claims = SessionClaims {
            session: id,
            user: session.spec.user,
        };
        Ok(self.session_key.mint(&claims, SystemTime::now())?)
    }

    /// Steps 2–5 of the callback: exchange GitHub's code, identify the user, resolve their
    /// access, and store the session, token and one-time code. Returns the one-time code.
    async fn finish(&self, attempt: &Attempt, client: ClientKind, code: &str) -> Result<String> {
        let failed = |e: circular_github::GitHubError| ServerError::SigninFailed(e.to_string());
        let tokens = self
            .oauth
            .exchange(code, &attempt.pkce_verifier, &self.config.redirect_uri())
            .await
            .map_err(failed)?;
        let viewer = self.github.viewer(&tokens.access).await.map_err(failed)?;
        let login = viewer.login.clone();
        let admin = self.config.is_admin(&login);
        let checks = self.check_teams(&login).await.map_err(|e| match e {
            ServerError::GitHub(e) => failed(e),
            e => e,
        })?;

        let p = Provenance::new(FieldSource::Circular);
        let mut tx = Tx::begin(&self.pool).await?;
        let user = crate::sync::upsert_user(&mut tx, &GhUser::from(viewer), &p).await?;
        let p = Provenance {
            actor: Some(user.clone()),
            ..p
        };
        for check in &checks {
            members::lock_members(&mut tx, &check.ws).await?;
            members::set_sources(&mut tx, &check.ws, &user, &p, |s| {
                for &(slot, on) in &check.slots {
                    match slot {
                        TeamSlot::Members => s.members_team = on,
                        TeamSlot::Admins => s.admins_team = on,
                    }
                }
            })
            .await?;
        }
        let member = !members::memberships(tx.conn(), &user).await?.is_empty();
        if !admin && !member {
            // Dropping the transaction stores nothing for them (gap-fill 2).
            return Err(ServerError::SigninNotMember { login });
        }

        let session_id = SessionId::from_ulid(ulid::Ulid::new());
        let session = Session {
            user: user.clone(),
            login,
            client,
            signed_in_at: tx.now,
            last_seen_at: tx.now,
            expires_at: tx.now + self.ttl(),
        };
        tx.insert(session_id.clone(), &session, &p).await?;
        self.store_tokens(&mut tx, &user, &tokens, &p).await?;
        let one_time = random_token();
        sqlx::query(
            "INSERT INTO signin_codes (code_hash, session, client_challenge, expires_at)
             VALUES ($1, $2, $3, $4)",
        )
        .bind(Sha256::digest(one_time.as_bytes()).as_slice())
        .bind(session_id.as_str())
        .bind(&attempt.client_challenge)
        .bind(tx.now + CODE_TTL)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(one_time)
    }

    /// Checks `login` against every team any workspace names, with each workspace's
    /// installation token.
    async fn check_teams(&self, login: &str) -> Result<Vec<TeamCheck>> {
        let all: Vec<circular_types::Object<Workspace>> = {
            let mut conn = self.pool.acquire().await?;
            workspaces(&mut conn).await?
        };
        let mut checks = Vec::new();
        for ws in all {
            let mut slots = Vec::new();
            for (slot, team) in [
                (TeamSlot::Members, &ws.spec.access.members_team),
                (TeamSlot::Admins, &ws.spec.access.admins_team),
            ] {
                let Some(team) = team else { continue };
                let on = self
                    .github
                    .team_member(
                        ws.spec.installation_id,
                        &ws.spec.project.owner,
                        &team.slug,
                        login,
                    )
                    .await?;
                slots.push((slot, on));
            }
            if !slots.is_empty() {
                checks.push(TeamCheck { ws: ws.id, slots });
            }
        }
        Ok(checks)
    }

    /// `return_to` as an absolute URL: a path resolves against `public_url`.
    fn absolute(&self, return_to: &str) -> Result<Url> {
        let bad = || ServerError::ReturnToInvalid(return_to.to_owned());
        if return_to.starts_with('/') {
            let mut base = self.config.public_url.clone();
            let prefix = base.path().trim_end_matches('/').to_owned();
            base.set_path("");
            let joined = format!("{}{prefix}{return_to}", base.as_str().trim_end_matches('/'));
            return Url::parse(&joined).map_err(|_| bad());
        }
        Url::parse(return_to).map_err(|_| bad())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn return_to_is_local_or_loopback() {
        for (ok, kind) in [
            ("/login", ClientKind::Web),
            ("/issues?x=1", ClientKind::Web),
            ("http://127.0.0.1:53124/done", ClientKind::Native),
            ("http://localhost:9000/", ClientKind::Native),
            ("http://[::1]:9000/x", ClientKind::Native),
        ] {
            assert_eq!(check_return_to(ok).unwrap(), kind, "{ok}");
        }
        for bad in [
            "//evil.example.com",
            "https://evil.example.com/",
            "http://127.0.0.1/no-port",
            "http://user@127.0.0.1:1/",
            "http://:pw@127.0.0.1:1/",
            "https://127.0.0.1:1/",
            "/a#b",
            "/a\\b",
            "/a\nb",
            "http://127.0.0.2.evil.com:1/",
            "http://localhost.evil.com:1/",
            "",
        ] {
            assert!(
                matches!(check_return_to(bad), Err(ServerError::ReturnToInvalid(_))),
                "{bad}"
            );
        }
    }
}
