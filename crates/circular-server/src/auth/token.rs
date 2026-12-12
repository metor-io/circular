//! Stored GitHub user tokens (plan 03 §6.4, D41): sealed at rest, refreshed under a row lock
//! because GitHub's refresh tokens rotate.

use chrono::{DateTime, TimeDelta, Utc};
use circular_github::{GitHubError, Secret, UserTokens};
use circular_types::{FieldSource, Object, Provenance, UserId, UserToken, UserTokenId};

use super::Auth;
use crate::db::{LockMode, Tx};
use crate::error::{Result, ServerError};
use crate::sync::store::{list, select_objects};

/// A token with less than this left is refreshed before use.
const REFRESH_MARGIN: TimeDelta = TimeDelta::minutes(5);

const BY_USER: &str = select_objects!("WHERE type = 'user_token' AND payload->>'user' = $1");

fn expiry(now: DateTime<Utc>, secs: Option<u64>) -> Option<DateTime<Utc>> {
    secs.map(|s| now + TimeDelta::seconds(i64::try_from(s).unwrap_or(i64::MAX / 2)))
}

fn fresh(t: &UserToken, now: DateTime<Utc>) -> bool {
    t.access_expires_at.is_none_or(|e| e - now > REFRESH_MARGIN)
}

impl Auth {
    /// `user`'s GitHub token, for writes made as them (plan 05). Refreshes it if it has less than
    /// five minutes left. With no token, or a refresh GitHub refuses, it is
    /// `user_token_missing`: the user must sign in again to write.
    pub async fn user_token(&self, user: &UserId) -> Result<Secret> {
        let missing = || ServerError::UserTokenMissing {
            user: user.to_string(),
        };
        let stored = {
            let mut conn = self.pool.acquire().await?;
            list::<UserToken>(&mut conn, BY_USER, user.as_str())
                .await?
                .pop()
        }
        .ok_or_else(missing)?;
        if fresh(&stored.spec, Utc::now()) {
            return self.open(&stored);
        }

        // Only one refresh may run: the old refresh token dies on use (gap-fill 7).
        let mut tx = Tx::begin(&self.pool).await?;
        let Ok(current) = tx
            .lock::<UserToken>(&stored.id, LockMode::NoKeyUpdate, None)
            .await
        else {
            return Err(missing());
        };
        if fresh(&current.spec, tx.now) {
            return self.open(&current);
        }
        let refresh = match &current.spec.refresh {
            Some(r) if current.spec.refresh_expires_at.is_none_or(|e| e > tx.now) => {
                Secret::new(self.data_key.open(r, current.id.as_str())?)
            }
            _ => {
                tx.delete(&current, &Provenance::new(FieldSource::Circular))
                    .await?;
                tx.commit().await?;
                return Err(missing());
            }
        };
        let tokens = match self.oauth.refresh(&refresh).await {
            Ok(t) => t,
            Err(GitHubError::OAuth(e)) => {
                tracing::info!(%user, error = %e, "GitHub refused a token refresh");
                tx.delete(&current, &Provenance::new(FieldSource::Circular))
                    .await?;
                tx.commit().await?;
                return Err(missing());
            }
            Err(e) => return Err(e.into()),
        };
        let spec = self.seal(&current.id, user, &tokens, tx.now)?;
        tx.update(&current, &spec, &Provenance::new(FieldSource::Circular))
            .await?;
        tx.commit().await?;
        Ok(tokens.access)
    }

    /// Stores `tokens` as `user`'s token, replacing any earlier one.
    pub(super) async fn store_tokens(
        &self,
        tx: &mut Tx,
        user: &UserId,
        tokens: &UserTokens,
        p: &Provenance,
    ) -> Result<()> {
        match list::<UserToken>(tx.conn(), BY_USER, user.as_str())
            .await?
            .pop()
        {
            Some(old) => {
                let old = tx
                    .lock::<UserToken>(&old.id, LockMode::NoKeyUpdate, None)
                    .await?;
                let spec = self.seal(&old.id, user, tokens, tx.now)?;
                tx.update(&old, &spec, p).await?;
            }
            None => {
                let id = UserTokenId::from_ulid(ulid::Ulid::new());
                let spec = self.seal(&id, user, tokens, tx.now)?;
                tx.insert(id, &spec, p).await?;
            }
        }
        Ok(())
    }

    fn seal(
        &self,
        id: &UserTokenId,
        user: &UserId,
        t: &UserTokens,
        now: DateTime<Utc>,
    ) -> Result<UserToken> {
        let aad = id.as_str();
        Ok(UserToken {
            user: user.clone(),
            access: self.data_key.seal(t.access.expose(), aad)?,
            access_expires_at: expiry(now, t.expires_in),
            refresh: t
                .refresh
                .as_ref()
                .map(|r| self.data_key.seal(r.expose(), aad))
                .transpose()?,
            refresh_expires_at: expiry(now, t.refresh_expires_in),
        })
    }

    fn open(&self, t: &Object<UserToken>) -> Result<Secret> {
        Ok(Secret::new(
            self.data_key.open(&t.spec.access, t.id.as_str())?,
        ))
    }
}
