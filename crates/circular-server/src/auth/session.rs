//! Authenticating and authorizing requests (plan 03 §6.3).

use std::time::{Duration, Instant, SystemTime};

use chrono::{TimeDelta, Utc};
use circular_auth::{Operation, RequestFacts, Resource, VerifiedToken};
use circular_types::{
    FieldSource, Object, Provenance, Role, Session, SessionId, UserId, WorkspaceId,
};
use sqlx::PgPool;

use super::{Auth, members};
use crate::db::{LockMode, Tx};
use crate::error::{Result, ServerError};
use crate::sync::store::{find, list, lock, select_objects};

/// How long a verified session and its memberships are reused (gap-fill 6).
const CACHE_TTL: Duration = Duration::from_secs(30);
/// How often a session's expiry slides: at most one write per session an hour (D77).
const SLIDE_EVERY: TimeDelta = TimeDelta::hours(1);

/// The signed-in caller of one request.
#[derive(Clone, Debug)]
pub struct Principal {
    pub session: SessionId,
    pub user: UserId,
    pub login: String,
    /// Computed from config at each read, so removing a login takes effect at once (D78).
    pub server_admin: bool,
    /// The caller's memberships, as of the cache.
    pub roles: Vec<(WorkspaceId, Role)>,
    token: VerifiedToken,
}

/// A cache entry: the session as read and when it was read.
pub(super) struct Cached {
    at: Instant,
    session: Object<Session>,
    roles: Vec<(WorkspaceId, Role)>,
}

impl Auth {
    /// Authenticates a bearer token: checks the biscuit, then that its session still exists
    /// and hasn't expired, sliding the expiry at most hourly (plan 03 §6.3).
    pub async fn authenticate(&self, bearer: &str) -> Result<Principal> {
        let token = self.session_key.verify(bearer)?;
        let id = token.claims.session.clone();
        let cached = {
            let cache = self.cache.lock().expect("auth cache");
            cache
                .get(&id)
                .filter(|c| c.at.elapsed() < CACHE_TTL)
                .map(|c| (c.session.clone(), c.roles.clone()))
        };
        let (session, roles) = match cached {
            Some(hit) => hit,
            None => {
                let (session, roles) = self.load(&id).await?;
                self.cache.lock().expect("auth cache").insert(
                    id.clone(),
                    Cached {
                        at: Instant::now(),
                        session: session.clone(),
                        roles: roles.clone(),
                    },
                );
                (session, roles)
            }
        };
        if session.spec.expires_at <= Utc::now() {
            self.evict(&id);
            return Err(ServerError::SessionEnded);
        }
        if session.spec.user != token.claims.user {
            return Err(ServerError::SessionEnded);
        }
        Ok(Principal {
            session: id,
            user: session.spec.user.clone(),
            server_admin: self.config.is_admin(&session.spec.login),
            login: session.spec.login,
            roles,
            token,
        })
    }

    /// Whether `p` may do `op` to `resource` (in `workspace`). Runs the policy with the
    /// caller's memberships as facts, plus any checks attenuated onto their token.
    pub fn authorize(
        &self,
        p: &Principal,
        op: Operation,
        resource: Resource,
        workspace: Option<&WorkspaceId>,
    ) -> Result<()> {
        let facts = RequestFacts {
            op,
            resource,
            workspace,
            roles: &p.roles,
            server_admin: p.server_admin,
            now: SystemTime::now(),
        };
        Ok(p.token.authorize(&facts)?)
    }

    /// Ends `p`'s session: deletes it, so its token stops working at the next request
    /// (gap-fill 5).
    pub async fn sign_out(&self, p: &Principal) -> Result<()> {
        self.evict(&p.session);
        let mut tx = Tx::begin(&self.pool).await?;
        if let Some(s) = lock::<Session>(&mut tx, &p.session, LockMode::Update).await? {
            let provenance = Provenance {
                source: FieldSource::Circular,
                actor: Some(p.user.clone()),
                github_at: None,
            };
            tx.delete(&s, &provenance).await?;
        }
        tx.commit().await?;
        self.evict(&p.session);
        Ok(())
    }

    /// Ends `user`'s session `id`; `not_found` if it isn't theirs.
    pub async fn end_session(&self, user: &UserId, id: &SessionId) -> Result<()> {
        self.evict(id);
        let mut tx = Tx::begin(&self.pool).await?;
        let s = lock::<Session>(&mut tx, id, LockMode::Update)
            .await?
            .filter(|s| s.spec.user == *user)
            .ok_or_else(|| ServerError::NotFound {
                what: format!("session {id}"),
            })?;
        let provenance = Provenance {
            source: FieldSource::Circular,
            actor: Some(user.clone()),
            github_at: None,
        };
        tx.delete(&s, &provenance).await?;
        tx.commit().await?;
        self.evict(id);
        Ok(())
    }

    /// `user`'s live sessions, newest first.
    pub async fn sessions(&self, user: &UserId) -> Result<Vec<Object<Session>>> {
        const SQL: &str =
            select_objects!("WHERE type = 'session' AND payload->>'user' = $1 ORDER BY id DESC");
        let mut conn = self.pool.acquire().await?;
        let now = Utc::now();
        Ok(list::<Session>(&mut conn, SQL, user.as_str())
            .await?
            .into_iter()
            .filter(|s| s.spec.expires_at > now)
            .collect())
    }

    /// Drops every cached session, so the next request of each reads the database.
    pub fn clear_cache(&self) {
        self.cache.lock().expect("auth cache").clear();
    }

    fn evict(&self, id: &SessionId) {
        self.cache.lock().expect("auth cache").remove(id);
    }

    /// Reads a session and its user's memberships, sliding the expiry if an hour has passed.
    async fn load(&self, id: &SessionId) -> Result<(Object<Session>, Vec<(WorkspaceId, Role)>)> {
        let mut conn = self.pool.acquire().await?;
        let session = find::<Session>(&mut conn, id)
            .await?
            .ok_or(ServerError::SessionEnded)?;
        let now = Utc::now();
        if session.spec.expires_at <= now {
            return Err(ServerError::SessionEnded);
        }
        let roles = members::memberships(&mut conn, &session.spec.user)
            .await?
            .into_iter()
            .map(|m| (m.spec.workspace, m.spec.role))
            .collect();
        drop(conn);
        if now - session.spec.last_seen_at < SLIDE_EVERY {
            return Ok((session, roles));
        }
        let mut tx = Tx::begin(&self.pool).await?;
        let Some(current) = lock::<Session>(&mut tx, id, LockMode::NoKeyUpdate).await? else {
            return Err(ServerError::SessionEnded);
        };
        let mut spec = current.spec.clone();
        spec.last_seen_at = tx.now;
        spec.expires_at = tx.now + self.ttl();
        let slid = tx
            .update(&current, &spec, &Provenance::new(FieldSource::Circular))
            .await?;
        tx.commit().await?;
        Ok((slid, roles))
    }

    pub(super) fn ttl(&self) -> TimeDelta {
        TimeDelta::days(i64::from(self.config.session_ttl_days))
    }
}

/// Deletes sessions past their expiry.
pub(super) async fn prune_expired(pool: &PgPool) -> Result<u64> {
    const SQL: &str = select_objects!(
        "WHERE type = 'session' AND (payload->>'expires_at')::timestamptz < now() AND $1 = $1"
    );
    let mut conn = pool.acquire().await?;
    let expired = list::<Session>(&mut conn, SQL, "").await?;
    drop(conn);
    let mut n = 0;
    for s in expired {
        let mut tx = Tx::begin(pool).await?;
        if let Some(s) = lock::<Session>(&mut tx, &s.id, LockMode::Update).await?
            && s.spec.expires_at < tx.now
        {
            tx.delete(&s, &Provenance::new(FieldSource::Circular))
                .await?;
            n += 1;
        }
        tx.commit().await?;
    }
    Ok(n)
}
