//! Each user's own state on a pull request (plan 16 §8, D150): viewed marks, the pending
//! review and `viewerCan*`, read with the user's token into one `PullViewer` per user and pull
//! request. Only its owner's streams see it.
//!
//! A `pull_viewer` target is keyed `owner:pull`; `previous` is `open` when the owner opened the
//! pull request, which moves `opened_at`.

use std::time::Duration;

use chrono::{TimeDelta, Utc};
use circular_github::Secret;
use circular_github::pulls::{GhPendingComment, GhPullViewer, PullViewerQuery, ViewerPage};
use circular_types::pull::{
    PendingReply, PendingReview, PendingThread, PullViewer, RepoPermission, ViewedState, ViewerCan,
};
use circular_types::{
    FieldSource, Object, Provenance, PullId, ReviewComment, ReviewCommentId, UserId, ViewerId,
};
use sqlx::PgConnection;

use super::store::{self, Kind, Target, select_objects};
use super::SyncEngine;
use crate::db::{LockMode, Tx, with_retry};
use crate::error::{Result, ServerError};

/// A viewer read this recently isn't read again when its pull request opens.
pub(crate) const FRESH: TimeDelta = TimeDelta::seconds(10);
/// How often the poll runs.
pub(super) const POLL_EVERY: Duration = Duration::from_secs(15 * 60);
/// The poll covers pull requests their owner opened this recently.
const POLL_WINDOW: TimeDelta = TimeDelta::days(7);
/// The most viewers the poll reads per user in one pass.
const POLL_CAP: u32 = 100;
/// Reads after a push are spread over this long.
const PUSH_SPREAD: Duration = Duration::from_secs(60);
/// What `previous` says when the owner opened the pull request.
pub(crate) const OPENED: &str = "open";

/// A `pull_viewer` target's key.
pub(crate) fn key(owner: &UserId, pull: &PullId) -> String {
    format!("{owner}:{pull}")
}

/// The pull_viewer target for `owner` on `pull`. `opened` marks the owner opening it.
pub(crate) fn target(owner: &UserId, pull: &PullId, opened: bool) -> Target {
    let mut t = Target::new(
        Kind::PullViewer,
        key(owner, pull),
        0,
        Provenance::new(FieldSource::Reconcile),
    );
    t.previous = opened.then(|| OPENED.to_owned());
    t
}

/// `owner`'s viewer of `pull`, if stored.
pub(crate) async fn find(
    conn: &mut PgConnection,
    owner: &UserId,
    pull: &PullId,
) -> Result<Option<Object<PullViewer>>> {
    const SQL: &str = select_objects!(
        "WHERE type = 'pull_viewer' AND payload->>'owner' = $1 AND payload->>'pull' = $2"
    );
    let row = sqlx::query_as::<_, crate::db::ObjectRow>(SQL)
        .bind(owner.as_str())
        .bind(pull.as_str())
        .fetch_optional(conn)
        .await?;
    Ok(row.map(Object::try_from).transpose()?)
}

/// Deletes the viewers `sql` selects, binding `arg`. Their events carry no payload.
async fn remove_where(tx: &mut Tx, sql: &'static str, arg: &str, p: &Provenance) -> Result<usize> {
    let viewers = store::list::<PullViewer>(tx.conn(), sql, arg).await?;
    for v in &viewers {
        store::remove::<PullViewer>(tx, &v.id, p).await?;
    }
    Ok(viewers.len())
}

/// Deletes every viewer of `pull`, which left every workspace or GitHub.
pub(crate) async fn remove_of_pull(tx: &mut Tx, pull: &PullId, p: &Provenance) -> Result<()> {
    const SQL: &str = select_objects!("WHERE type = 'pull_viewer' AND payload->>'pull' = $1");
    remove_where(tx, SQL, pull.as_str(), p).await.map(drop)
}

/// Deletes every viewer `user` owns, whose token was revoked.
pub(crate) async fn remove_of_user(tx: &mut Tx, user: &UserId, p: &Provenance) -> Result<()> {
    const SQL: &str = select_objects!("WHERE type = 'pull_viewer' AND payload->>'owner' = $1");
    remove_where(tx, SQL, user.as_str(), p).await.map(drop)
}

/// Deletes `user`'s viewers of pull requests no workspace they belong to still holds, after
/// they left one.
pub(crate) async fn prune_of_member(tx: &mut Tx, user: &UserId, p: &Provenance) -> Result<()> {
    const SQL: &str = select_objects!("WHERE type = 'pull_viewer' AND payload->>'owner' = $1");
    for v in store::list::<PullViewer>(tx.conn(), SQL, user.as_str()).await? {
        if !crate::replica::pull_in_any(tx.conn(), v.spec.pull.as_str(), Some(user)).await? {
            store::remove::<PullViewer>(tx, &v.id, p).await?;
        }
    }
    Ok(())
}

/// Queues a read of every viewer of `pull`, after a push that may have reset viewed marks,
/// spread over a minute.
pub(super) async fn after_push(conn: &mut PgConnection, pull: &PullId) -> Result<()> {
    const SQL: &str = "SELECT payload->>'owner' FROM objects
         WHERE type = 'pull_viewer' AND payload->>'pull' = $1 ORDER BY id";
    let owners: Vec<String> = sqlx::query_scalar(SQL).bind(pull.as_str()).fetch_all(&mut *conn).await?;
    let n = u32::try_from(owners.len()).unwrap_or(u32::MAX).max(1);
    for (i, owner) in owners.into_iter().enumerate() {
        let delay = PUSH_SPREAD * u32::try_from(i).unwrap_or(0) / n;
        store::enqueue(conn, &target(&UserId::from(owner), pull, false), delay).await?;
    }
    Ok(())
}

/// The permission GitHub names.
fn permission(p: Option<&str>) -> RepoPermission {
    match p {
        Some("ADMIN") => RepoPermission::Admin,
        Some("MAINTAIN") => RepoPermission::Maintain,
        Some("WRITE") => RepoPermission::Write,
        Some("TRIAGE") => RepoPermission::Triage,
        Some("READ") => RepoPermission::Read,
        _ => RepoPermission::None,
    }
}

impl SyncEngine {
    /// Runs a `pull_viewer` target: reads the viewer with its owner's token. Without a token
    /// the viewer goes, since nothing can keep it current.
    pub(super) async fn refetch_viewer(&self, key: &str, previous: Option<&str>, p: &Provenance) -> Result<()> {
        let Some((owner, pull)) = key.split_once(':') else {
            return Ok(());
        };
        let (owner, pull) = (UserId::from(owner.to_owned()), PullId::from(pull.to_owned()));
        let Some(auth) = self.inner.auth.get() else {
            return Ok(());
        };
        let token = match auth.user_token(&owner).await {
            Ok(t) => t,
            Err(ServerError::UserTokenMissing { .. }) => {
                return with_retry(self.pool(), |mut tx| {
                    let (owner, pull) = (&owner, &pull);
                    async move {
                        if let Some(v) = find(tx.conn(), owner, pull).await? {
                            store::remove::<PullViewer>(&mut tx, &v.id, p).await?;
                        }
                        tx.commit().await
                    }
                })
                .await;
            }
            Err(e) => return Err(e),
        };
        self.refresh_viewer(&token, &owner, &pull, previous == Some(OPENED), p)
            .await
            .map(drop)
    }

    /// Reads `owner`'s state on `pull` with their `token` and writes their viewer. `opened`
    /// records the owner opening or writing to it. `None` if the pull request isn't stored or
    /// GitHub no longer has it; the viewer then goes.
    pub async fn refresh_viewer(
        &self,
        token: &Secret,
        owner: &UserId,
        pull: &PullId,
        opened: bool,
        p: &Provenance,
    ) -> Result<Option<Object<PullViewer>>> {
        let mut conn = self.pool().acquire().await?;
        if store::find::<circular_types::PullRequest>(&mut conn, pull).await?.is_none() {
            return Ok(None);
        }
        drop(conn);
        let mut vars = ViewerPage {
            id: pull.to_string(),
            files: None,
        };
        let mut first: Option<GhPullViewer> = None;
        let mut viewed = std::collections::BTreeMap::new();
        loop {
            let data = self.github().graphql_as_user::<PullViewerQuery>(token, &vars).await?;
            let Some(gh) = data.into_node("PullRequest")? else {
                break;
            };
            let files = gh.files.as_ref();
            for f in files.into_iter().flat_map(|c| c.items()) {
                let state = match f.viewer_viewed_state.as_str() {
                    "VIEWED" => ViewedState::Viewed,
                    "DISMISSED" => ViewedState::Dismissed,
                    _ => ViewedState::Unviewed,
                };
                viewed.insert(f.path.clone(), state);
            }
            vars.files = files.and_then(|c| c.next()).map(str::to_owned);
            first.get_or_insert(gh);
            if vars.files.is_none() {
                break;
            }
        }
        let Some(gh) = first else {
            with_retry(self.pool(), |mut tx| async move {
                if let Some(v) = find(tx.conn(), owner, pull).await? {
                    store::remove::<PullViewer>(&mut tx, &v.id, p).await?;
                }
                tx.commit().await
            })
            .await?;
            return Ok(None);
        };
        let pending = match gh.reviews.as_ref().and_then(|r| r.items().next()) {
            Some(r) => {
                let mut conn = self.pool().acquire().await?;
                let mut review = PendingReview {
                    id: r.id.clone(),
                    body: r.body.clone(),
                    commit: r.commit.as_ref().map(|c| c.oid.clone()).unwrap_or_default(),
                    threads: Vec::new(),
                    replies: Vec::new(),
                };
                for c in r.comments.items() {
                    pend(&mut conn, &mut review, c, gh.sides_of(&c.id)).await?;
                }
                Some(review)
            }
            None => None,
        };
        let now = Utc::now();
        let spec = PullViewer {
            owner: owner.clone(),
            pull: pull.clone(),
            viewed,
            pending,
            can: ViewerCan {
                update: gh.viewer_can_update,
                merge_as_admin: gh.viewer_can_merge_as_admin,
                enable_auto_merge: gh.viewer_can_enable_auto_merge,
                apply_suggestions: gh.viewer_can_apply_suggestion,
            },
            permission: permission(gh.repository.viewer_permission.as_deref()),
            head: gh.head_ref_oid.clone(),
            read_at: now,
            opened_at: now,
        };
        with_retry(self.pool(), |mut tx| {
            let mut spec = spec.clone();
            async move {
                // The unique index on (owner, pull) serializes concurrent first reads.
                let held = find(tx.conn(), owner, pull).await?;
                let out = match held {
                    Some(old) => {
                        let old = tx.lock::<PullViewer>(&old.id, LockMode::NoKeyUpdate, None).await?;
                        if !opened {
                            spec.opened_at = old.spec.opened_at;
                        }
                        tx.update(&old, &spec, p).await?
                    }
                    None => tx.insert(ViewerId::from_ulid(ulid::Ulid::new()), &spec, p).await?,
                };
                tx.commit().await?;
                Ok(out)
            }
        })
        .await
        .map(Some)
    }

    /// Queues reads of the viewers whose owners opened them in the last 7 days, on open pull
    /// requests, at most `cap` per user, oldest read first (plan 16 §8). Returns how many. The
    /// 15-minute poll passes 100.
    pub async fn poll_viewers(&self, cap: u32) -> Result<usize> {
        const SQL: &str = "SELECT owner, pull FROM (
             SELECT v.payload->>'owner' AS owner, v.payload->>'pull' AS pull,
               row_number() OVER (PARTITION BY v.payload->>'owner'
                                  ORDER BY v.payload->>'read_at', v.id) AS n
             FROM objects v JOIN objects pr ON pr.id = v.payload->>'pull' AND pr.type = 'pull_request'
             WHERE v.type = 'pull_viewer' AND pr.payload->>'state' = 'open'
               AND (v.payload->>'opened_at')::timestamptz > $1) ranked
           WHERE n <= $2";
        let mut conn = self.pool().acquire().await?;
        let due: Vec<(String, String)> = sqlx::query_as(SQL)
            .bind(Utc::now() - POLL_WINDOW)
            .bind(i64::from(cap))
            .fetch_all(&mut *conn)
            .await?;
        for (owner, pull) in &due {
            let t = target(&UserId::from(owner.clone()), &PullId::from(pull.clone()), false);
            store::enqueue(&mut conn, &t, Duration::ZERO).await?;
        }
        Ok(due.len())
    }

    /// Runs [`Self::poll_viewers`] if 15 minutes passed since it last ran.
    pub(super) async fn poll_viewers_due(&self) -> Result<()> {
        {
            let mut last = self.inner.viewer_poll.lock().expect("poll lock");
            if last.is_some_and(|t| t.elapsed() < POLL_EVERY) {
                return Ok(());
            }
            *last = Some(std::time::Instant::now());
        }
        self.poll_viewers(POLL_CAP).await.map(drop)
    }
}

/// Files a pending comment `c` under `review`: a reply when it answers a stored comment, else a
/// new thread, on the `sides` its thread holds (the right side when GitHub listed none).
async fn pend(
    conn: &mut PgConnection,
    review: &mut PendingReview,
    c: &GhPendingComment,
    sides: Option<(Option<&str>, Option<&str>)>,
) -> Result<()> {
    if let Some(to) = &c.reply_to {
        let stored = store::find::<ReviewComment>(conn, &ReviewCommentId::from(to.id.clone())).await?;
        // A reply to a thread that is itself still a draft, or not yet synced, stays out.
        if let Some(stored) = stored {
            review.replies.push(PendingReply {
                id: c.id.clone(),
                thread: stored.spec.thread,
                body: c.body.clone(),
            });
        }
        return Ok(());
    }
    let file = c.subject_type.as_deref() == Some("FILE");
    // A line comment the head no longer holds keeps the line it was written on, rather than
    // passing for a comment on the whole file.
    let outdated = !file && (c.outdated || c.line.is_none());
    let (line, start) = match outdated {
        true => (c.original_line, c.original_start_line),
        false => (c.line, c.start_line),
    };
    review.threads.push(PendingThread {
        id: c.id.clone(),
        path: c.path.clone(),
        subject: super::pulls::subject(file, sides.and_then(|s| s.0), line, sides.and_then(|s| s.1), start),
        body: c.body.clone(),
        outdated,
        original_commit: c.original_commit.as_ref().filter(|_| outdated).map(|o| o.oid.clone()),
    });
    Ok(())
}
