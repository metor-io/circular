//! Team sync (plan 03 §6.5): a `team` target pages the team's members and brings the matching
//! member source of every workspace that names the team in line with them.

use circular_github::queries::{ById, TeamQuery};
use circular_types::{Provenance, TeamId, UserId, Workspace};

use super::{SyncEngine, store, upsert_user};
use crate::auth::members::{self, TeamSlot};
use crate::db::{LockMode, Tx};
use crate::error::Result;

impl SyncEngine {
    /// Refetches the team `id` and updates every workspace that uses it. A deleted team reads
    /// as empty, so its members lose the source while the mapping stays (gap-fill 11).
    pub(super) async fn refetch_team(
        &self,
        installation: u64,
        id: &str,
        p: &Provenance,
    ) -> Result<()> {
        let workspaces: Vec<_> = {
            let mut conn = self.pool().acquire().await?;
            store::workspaces(&mut conn).await?
        }
        .into_iter()
        .filter(|w| !TeamSlot::of(&w.spec, id).is_empty())
        .collect();
        if workspaces.is_empty() {
            return Ok(());
        }

        let mut team_members = Vec::new();
        let mut slug = None;
        let mut after: Option<String> = None;
        loop {
            let data = self
                .github()
                .graphql::<TeamQuery>(installation, &ById::page(id, after.as_deref()))
                .await?;
            let Some(team) = data.into_node("Team")? else {
                break;
            };
            slug = Some(team.slug.clone());
            team_members.extend(team.members.items().cloned());
            match team.members.next() {
                Some(next) => after = Some(next.to_owned()),
                None => break,
            }
        }

        let mut tx = Tx::begin(self.pool()).await?;
        let mut ids: Vec<UserId> = Vec::with_capacity(team_members.len());
        for u in &team_members {
            ids.push(upsert_user(&mut tx, u, p).await?);
        }
        tx.commit().await?;

        for ws in workspaces {
            let mut tx = Tx::begin(self.pool()).await?;
            let Some(current) =
                store::lock::<Workspace>(&mut tx, &ws.id, LockMode::NoKeyUpdate).await?
            else {
                continue;
            };
            members::lock_members(&mut tx, &ws.id).await?;
            for slot in TeamSlot::of(&current.spec, id) {
                members::reconcile_team_source(&mut tx, &ws.id, slot, &ids, p).await?;
            }
            // Keep the stored slug current after a rename.
            if let Some(slug) = &slug {
                let mut spec = current.spec.clone();
                for t in [&mut spec.access.members_team, &mut spec.access.admins_team]
                    .into_iter()
                    .flatten()
                {
                    if t.id.as_str() == id {
                        t.slug.clone_from(slug);
                    }
                }
                if spec != current.spec {
                    tx.update(&current, &spec, p).await?;
                }
            }
            tx.commit().await?;
        }
        Ok(())
    }

    /// Deletes a user's token and sessions after they revoked the App (gap-fill 8).
    pub(super) async fn revoke(&self, user: &str, p: &Provenance) -> Result<()> {
        let mut tx = Tx::begin(self.pool()).await?;
        crate::auth::members::revoke_user(&mut tx, &UserId::from(user.to_owned()), p).await?;
        tx.commit().await
    }
}

/// The teams workspaces on `installation` name, or every workspace's with `None`.
pub(super) fn teams_of(
    workspaces: &[circular_types::Object<Workspace>],
    installation: Option<u64>,
) -> Vec<(TeamId, u64)> {
    let mut out: Vec<(TeamId, u64)> = Vec::new();
    for w in workspaces {
        if installation.is_some_and(|i| i != w.spec.installation_id) {
            continue;
        }
        for t in [&w.spec.access.members_team, &w.spec.access.admins_team]
            .into_iter()
            .flatten()
        {
            if !out.iter().any(|(id, _)| id == &t.id) {
                out.push((t.id.clone(), w.spec.installation_id));
            }
        }
    }
    out
}
