//! Membership (plan 03 §6.5): members derive from a workspace's GitHub teams and from invites
//! (D74). A `Member` exists while some source grants it.

use circular_github::queries::{GhUser, OrgTeam, TeamBySlugQuery};
use circular_types::{
    FieldSource, Member, MemberId, MemberSources, Object, Provenance, Role, Session, TeamId,
    TeamRef, UserId, UserToken, Workspace, WorkspaceId,
};
use sqlx::PgConnection;

use super::Auth;
use crate::db::{LockMode, Tx};
use crate::error::{Result, ServerError};
use crate::sync::store::{find, list, lock, select_objects};

/// Which of a workspace's teams a source comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TeamSlot {
    Members,
    Admins,
}

impl TeamSlot {
    fn get(self, access: &circular_types::Access) -> Option<&TeamRef> {
        match self {
            Self::Members => access.members_team.as_ref(),
            Self::Admins => access.admins_team.as_ref(),
        }
    }

    fn set(self, sources: &mut MemberSources, on: bool) {
        match self {
            Self::Members => sources.members_team = on,
            Self::Admins => sources.admins_team = on,
        }
    }

    fn has(self, sources: &MemberSources) -> bool {
        match self {
            Self::Members => sources.members_team,
            Self::Admins => sources.admins_team,
        }
    }

    pub(crate) const ALL: [Self; 2] = [Self::Members, Self::Admins];

    /// The slots in which `ws` uses `team`.
    pub(crate) fn of(ws: &Workspace, team: &str) -> Vec<Self> {
        Self::ALL
            .into_iter()
            .filter(|s| s.get(&ws.access).is_some_and(|t| t.id.as_str() == team))
            .collect()
    }
}

/// The `user`'s membership of `ws`, if any.
pub(crate) async fn member_of(
    conn: &mut PgConnection,
    ws: &WorkspaceId,
    user: &UserId,
) -> Result<Option<Object<Member>>> {
    const SQL: &str =
        select_objects!("WHERE type = 'member' AND workspace = $1 AND payload->>'user' = $2");
    let row = sqlx::query_as::<_, crate::db::convert::ObjectRow>(SQL)
        .bind(ws.as_str())
        .bind(user.as_str())
        .fetch_optional(conn)
        .await?;
    Ok(row.map(Object::try_from).transpose()?)
}

/// Every membership `user` holds.
pub(crate) async fn memberships(
    conn: &mut PgConnection,
    user: &UserId,
) -> Result<Vec<Object<Member>>> {
    const SQL: &str =
        select_objects!("WHERE type = 'member' AND payload->>'user' = $1 ORDER BY id");
    list(conn, SQL, user.as_str()).await
}

/// Every member of `ws`.
pub(crate) async fn members(
    conn: &mut PgConnection,
    ws: &WorkspaceId,
) -> Result<Vec<Object<Member>>> {
    const SQL: &str = select_objects!("WHERE type = 'member' AND workspace = $1 ORDER BY id");
    list(conn, SQL, ws.as_str()).await
}

/// Serializes membership writes to `ws` until the transaction ends, so concurrent sign-ins and
/// team syncs never race on one user's sources.
pub(crate) async fn lock_members(tx: &mut Tx, ws: &WorkspaceId) -> Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('members:' || $1, 0))")
        .bind(ws.as_str())
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Changes `user`'s sources in `ws` with `f`, creating, updating or deleting the `Member` as
/// the result requires. The caller holds [`lock_members`]. Returns the role left, if any.
pub(crate) async fn set_sources(
    tx: &mut Tx,
    ws: &WorkspaceId,
    user: &UserId,
    p: &Provenance,
    f: impl FnOnce(&mut MemberSources),
) -> Result<Option<Role>> {
    let current = member_of(tx.conn(), ws, user).await?;
    let mut sources = current.as_ref().map(|m| m.spec.sources).unwrap_or_default();
    f(&mut sources);
    let next = Member::new(ws.clone(), user.clone(), sources);
    match (current, &next) {
        (None, None) => {}
        (None, Some(m)) => {
            tx.insert(MemberId::from_ulid(ulid::Ulid::new()), m, p)
                .await?;
        }
        (Some(old), None) => {
            let old = tx.lock::<Member>(&old.id, LockMode::Update, None).await?;
            tx.delete(&old, p).await?;
            crate::sync::viewer::prune_of_member(tx, user, p).await?;
        }
        (Some(old), Some(m)) if old.spec != *m => {
            let old = tx
                .lock::<Member>(&old.id, LockMode::NoKeyUpdate, None)
                .await?;
            tx.update(&old, m, p).await?;
        }
        (Some(_), Some(_)) => {}
    }
    Ok(next.map(|m| m.role))
}

/// Sets or clears the team source `slot` for `user` in `ws`. The caller holds
/// [`lock_members`].
pub(crate) async fn set_team_source(
    tx: &mut Tx,
    ws: &WorkspaceId,
    user: &UserId,
    slot: TeamSlot,
    on: bool,
    p: &Provenance,
) -> Result<()> {
    set_sources(tx, ws, user, p, |s| slot.set(s, on))
        .await
        .map(drop)
}

/// Brings the team source `slot` of every member of `ws` in line with `team_members`: users in
/// the team gain it and members outside it lose it (plan 03 §6.5). The caller holds
/// [`lock_members`].
pub(crate) async fn reconcile_team_source(
    tx: &mut Tx,
    ws: &WorkspaceId,
    slot: TeamSlot,
    team_members: &[UserId],
    p: &Provenance,
) -> Result<()> {
    for m in members(tx.conn(), ws).await? {
        if slot.has(&m.spec.sources) && !team_members.contains(&m.spec.user) {
            set_team_source(tx, ws, &m.spec.user, slot, false, p).await?;
        }
    }
    for u in team_members {
        set_team_source(tx, ws, u, slot, true, p).await?;
    }
    Ok(())
}

/// Deletes `user`'s stored token and every session they hold, after they revoked the App's
/// authorization on GitHub (gap-fill 8).
pub(crate) async fn revoke_user(tx: &mut Tx, user: &UserId, p: &Provenance) -> Result<()> {
    const TOKENS: &str = select_objects!("WHERE type = 'user_token' AND payload->>'user' = $1");
    const SESSIONS: &str = select_objects!("WHERE type = 'session' AND payload->>'user' = $1");
    for t in list::<UserToken>(tx.conn(), TOKENS, user.as_str()).await? {
        if let Some(t) = lock::<UserToken>(tx, &t.id, LockMode::Update).await? {
            tx.delete(&t, p).await?;
        }
    }
    for s in list::<Session>(tx.conn(), SESSIONS, user.as_str()).await? {
        if let Some(s) = lock::<Session>(tx, &s.id, LockMode::Update).await? {
            tx.delete(&s, p).await?;
        }
    }
    crate::sync::viewer::remove_of_user(tx, user, p).await?;
    Ok(())
}

impl Auth {
    /// Sets the teams that admit members to `ws` (plan 03 §6.5): slugs in the Project owner's
    /// organization, or `None` to clear one. A cleared or replaced team's source is removed from
    /// every member at once; the new teams are queued for an immediate sync. Only server admins
    /// may call this.
    pub async fn set_teams(
        &self,
        ws: &WorkspaceId,
        members_team: Option<&str>,
        admins_team: Option<&str>,
        actor: &UserId,
    ) -> Result<()> {
        let mut conn = self.pool.acquire().await?;
        let workspace =
            find::<Workspace>(&mut conn, ws)
                .await?
                .ok_or_else(|| ServerError::NotFound {
                    what: format!("workspace {ws}"),
                })?;
        drop(conn);
        let installation = workspace.spec.installation_id;
        let org = workspace.spec.project.owner.clone();
        let resolve = async |slug: Option<&str>| -> Result<Option<TeamRef>> {
            let Some(slug) = slug else { return Ok(None) };
            let vars = OrgTeam {
                org: org.clone(),
                slug: slug.to_owned(),
            };
            let team = self
                .github
                .graphql::<TeamBySlugQuery>(installation, &vars)
                .await?
                .organization
                .and_then(|o| o.team)
                .ok_or_else(|| ServerError::NotFound {
                    what: format!("team {org}/{slug}"),
                })?;
            Ok(Some(TeamRef {
                id: TeamId::from(team.id),
                slug: team.slug,
            }))
        };
        let access = circular_types::Access {
            members_team: resolve(members_team).await?,
            admins_team: resolve(admins_team).await?,
        };
        let p = Provenance {
            source: FieldSource::Circular,
            actor: Some(actor.clone()),
            github_at: None,
        };
        let mut tx = Tx::begin(&self.pool).await?;
        let old = tx
            .lock::<Workspace>(ws, LockMode::NoKeyUpdate, None)
            .await?;
        lock_members(&mut tx, ws).await?;
        for slot in TeamSlot::ALL {
            let before = slot.get(&old.spec.access).map(|t| &t.id);
            if before.is_some() && before != slot.get(&access).map(|t| &t.id) {
                reconcile_team_source(&mut tx, ws, slot, &[], &p).await?;
            }
        }
        let mut spec = old.spec.clone();
        spec.access = access.clone();
        if spec != old.spec {
            tx.update(&old, &spec, &p).await?;
        }
        for team in [&access.members_team, &access.admins_team]
            .into_iter()
            .flatten()
        {
            crate::sync::enqueue_team(tx.conn(), &team.id, installation, &p).await?;
        }
        tx.commit().await
    }

    /// Invites the GitHub user `login` to `ws` with `role`, or changes their invited role
    /// (plan 03 §6.5). The caller must hold the workspace's `admin` role.
    pub async fn invite(
        &self,
        ws: &WorkspaceId,
        login: &str,
        role: Role,
        actor: &UserId,
    ) -> Result<UserId> {
        let workspace = {
            let mut conn = self.pool.acquire().await?;
            find::<Workspace>(&mut conn, ws).await?
        }
        .ok_or_else(|| ServerError::NotFound {
            what: format!("workspace {ws}"),
        })?;
        let gh = self
            .github
            .user(workspace.spec.installation_id, login)
            .await?
            .ok_or_else(|| ServerError::NotFound {
                what: format!("GitHub user {login}"),
            })?;
        let p = circular_actor(actor);
        let mut tx = Tx::begin(&self.pool).await?;
        let user = crate::sync::upsert_user(&mut tx, &GhUser::from(gh), &p).await?;
        lock_members(&mut tx, ws).await?;
        set_sources(&mut tx, ws, &user, &p, |s| s.invited = Some(role)).await?;
        tx.commit().await?;
        Ok(user)
    }

    /// Withdraws `user`'s invite to `ws`. Team sources stay.
    pub async fn uninvite(&self, ws: &WorkspaceId, user: &UserId, actor: &UserId) -> Result<()> {
        let p = circular_actor(actor);
        let mut tx = Tx::begin(&self.pool).await?;
        lock_members(&mut tx, ws).await?;
        set_sources(&mut tx, ws, user, &p, |s| s.invited = None).await?;
        tx.commit().await
    }
}

fn circular_actor(actor: &UserId) -> Provenance {
    Provenance {
        source: FieldSource::Circular,
        actor: Some(actor.clone()),
        github_at: None,
    }
}
