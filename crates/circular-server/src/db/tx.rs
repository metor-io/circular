//! Write transactions over `objects`, `events` and `field_events`.
//!
//! [`Tx`] is the only caller of `nextval` and the only writer of those tables (D56). Every
//! version-bumping write appends its event and the field changes it made (D44), and
//! [`Tx::commit`] sends one `NOTIFY` for the highest sequence number written. This is the core
//! plan 01 needs; plan 04 extends it.

use std::future::Future;
use std::time::Duration;

use chrono::{DateTime, Utc};
use circular_types::{FieldChange, Object, ObjectType, Provenance, Spec};
use serde_json::Value;
use sqlx::{PgConnection, PgPool, Postgres, Transaction};

use super::convert::{ConvertError, ObjectRow, event_payload};
use super::sql;
use crate::error::{Result, ServerError};

const MAX_ATTEMPTS: u32 = 4;

/// Row-level lock mode for [`Tx::lock`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockMode {
    /// `FOR KEY SHARE`: prevents deletes only, so updates go on.
    KeyShare,
    /// `FOR SHARE`: prevents concurrent updates or deletes while allowing other shared locks.
    Share,
    /// `FOR NO KEY UPDATE`: serializes payload updates.
    NoKeyUpdate,
    /// `FOR UPDATE`: exclusive row lock used before deletes.
    Update,
}

impl LockMode {
    fn sql(self) -> &'static str {
        match self {
            Self::KeyShare => sql::LOCK_OBJECT_KEY_SHARE,
            Self::Share => sql::LOCK_OBJECT_SHARE,
            Self::NoKeyUpdate => sql::LOCK_OBJECT_NO_KEY_UPDATE,
            Self::Update => sql::LOCK_OBJECT_UPDATE,
        }
    }
}

/// Runs `f` in a fresh transaction, retrying on deadlocks and serialization failures.
///
/// `f` must call [`Tx::commit`] itself.
pub async fn with_retry<R, F, Fut>(pool: &PgPool, mut f: F) -> Result<R>
where
    F: FnMut(Tx) -> Fut,
    Fut: Future<Output = Result<R>> + Send,
{
    let mut attempt = 1;
    loop {
        let tx = Tx::begin(pool).await?;
        match f(tx).await {
            Err(e) if e.is_retryable() && attempt < MAX_ATTEMPTS => {
                let ms = rand::random_range(5..50) * u64::from(attempt);
                tracing::debug!(attempt, error = %e, "retrying transaction");
                tokio::time::sleep(Duration::from_millis(ms)).await;
                attempt += 1;
            }
            Err(e) if e.is_retryable() => return Err(ServerError::Contention),
            other => return other,
        }
    }
}

/// A write transaction. Dropping it without calling [`commit`](Self::commit) rolls it back.
pub struct Tx {
    txn: Transaction<'static, Postgres>,
    /// The server clock, read once per transaction.
    pub now: DateTime<Utc>,
    /// Whether the transaction has an xid yet; see [`Self::next_seq`].
    has_xid: bool,
    /// The highest event seq written so far.
    max_seq: Option<i64>,
}

impl std::fmt::Debug for Tx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tx")
            .field("now", &self.now)
            .field("max_seq", &self.max_seq)
            .finish_non_exhaustive()
    }
}

impl Tx {
    /// Begins a new write transaction on `pool`.
    pub async fn begin(pool: &PgPool) -> Result<Self> {
        Ok(Self {
            txn: pool.begin().await?,
            now: Utc::now(),
            has_xid: false,
            max_seq: None,
        })
    }

    /// Returns the underlying connection, for reads and kind-specific statements.
    pub fn conn(&mut self) -> &mut PgConnection {
        &mut self.txn
    }

    /// Notifies watchers of the highest sequence number written, if any, and commits.
    pub async fn commit(mut self) -> Result<()> {
        if let Some(seq) = self.max_seq {
            sqlx::query(sql::NOTIFY_EVENTS)
                .bind(seq.to_string())
                .execute(&mut *self.txn)
                .await?;
        }
        self.txn.commit().await?;
        Ok(())
    }

    /// Locks the `T` with `id`, failing with `not_found` if absent and with `version_conflict`
    /// if `expected` is given and differs from its version.
    pub async fn lock<T: Spec>(
        &mut self,
        id: &T::Id,
        mode: LockMode,
        expected: Option<i64>,
    ) -> Result<Object<T>> {
        let what = || format!("{} {id}", T::TYPE);
        let row = sqlx::query_as::<_, ObjectRow>(mode.sql())
            .bind(id.as_ref())
            .bind(T::TYPE.as_str())
            .fetch_optional(&mut *self.txn)
            .await?
            .ok_or_else(|| ServerError::NotFound { what: what() })?;
        match expected {
            Some(v) if v != row.version => Err(ServerError::VersionConflict {
                what: what(),
                expected: v,
                current: row.version,
            }),
            _ => Ok(Object::try_from(row)?),
        }
    }

    /// Inserts a new object, appends its `create` event and logs its fields.
    pub async fn insert<T: Spec>(
        &mut self,
        id: T::Id,
        spec: &T,
        provenance: &Provenance,
    ) -> Result<Object<T>> {
        let payload = serde_json::to_value(spec).map_err(ConvertError::Payload)?;
        let workspace = spec.workspace().map(|w| w.as_str().to_owned());
        let seq = self.next_seq().await?;
        let row = sqlx::query_as::<_, ObjectRow>(sql::INSERT_OBJECT)
            .bind(id.as_ref())
            .bind(T::TYPE.as_str())
            .bind(&workspace)
            .bind(&payload)
            .bind(seq)
            .fetch_one(&mut *self.txn)
            .await?;
        self.event(
            seq,
            T::TYPE,
            &row.id,
            workspace.as_deref(),
            "create",
            event_payload(&row),
        )
        .await?;
        self.mark_search(T::TYPE, &row.id, &payload).await?;
        let changes = FieldChange::diff(T::TYPE, None, Some(&payload));
        self.field_events(
            seq,
            T::TYPE,
            &row.id,
            workspace.as_deref(),
            &changes,
            provenance,
        )
        .await?;
        Ok(Object::try_from(row)?)
    }

    /// Replaces the spec of `old`, which must be locked, appends its `update` event and logs the
    /// fields that changed.
    ///
    /// A kind's workspace never changes; only the payload is written.
    pub async fn update<T: Spec>(
        &mut self,
        old: &Object<T>,
        spec: &T,
        provenance: &Provenance,
    ) -> Result<Object<T>> {
        let before = serde_json::to_value(&old.spec).map_err(ConvertError::Payload)?;
        let payload = serde_json::to_value(spec).map_err(ConvertError::Payload)?;
        let seq = self.next_seq().await?;
        let row = sqlx::query_as::<_, ObjectRow>(sql::UPDATE_OBJECT)
            .bind(old.id.as_ref())
            .bind(&payload)
            .bind(seq)
            .fetch_optional(&mut *self.txn)
            .await?
            .ok_or_else(|| ServerError::NotFound {
                what: format!("{} {}", T::TYPE, old.id),
            })?;
        let workspace = row.workspace.clone();
        self.event(
            seq,
            T::TYPE,
            &row.id,
            workspace.as_deref(),
            "update",
            event_payload(&row),
        )
        .await?;
        self.mark_search(T::TYPE, &row.id, &payload).await?;
        let changes = FieldChange::diff(T::TYPE, Some(&before), Some(&payload));
        self.field_events(
            seq,
            T::TYPE,
            &row.id,
            workspace.as_deref(),
            &changes,
            provenance,
        )
        .await?;
        Ok(Object::try_from(row)?)
    }

    /// Deletes `old`, which must be locked, appends its `delete` event and logs its fields as
    /// cleared.
    pub async fn delete<T: Spec>(
        &mut self,
        old: &Object<T>,
        provenance: &Provenance,
    ) -> Result<()> {
        let before = serde_json::to_value(&old.spec).map_err(ConvertError::Payload)?;
        let workspace = old.spec.workspace().map(|w| w.as_str().to_owned());
        let id = old.id.as_ref();
        let seq = self.next_seq().await?;
        sqlx::query(sql::DELETE_OBJECT)
            .bind(id)
            .execute(&mut *self.txn)
            .await?;
        self.event(seq, T::TYPE, id, workspace.as_deref(), "delete", None)
            .await?;
        self.mark_search(T::TYPE, id, &before).await?;
        let changes = FieldChange::diff(T::TYPE, Some(&before), None);
        self.field_events(seq, T::TYPE, id, workspace.as_deref(), &changes, provenance)
            .await
    }

    /// Marks the issue or pull request a write or its comment is about, or a document, for
    /// reindexing (plan 06 §3.2, plan 14 §7.2, plan 16 §10), in this transaction, so no write
    /// can skip the index. The indexer deletes the index entries of what is gone.
    async fn mark_search(&mut self, ty: ObjectType, id: &str, payload: &Value) -> Result<()> {
        if ty == ObjectType::Document {
            sqlx::query(
                "INSERT INTO search_dirty_docs (document) VALUES ($1)
                 ON CONFLICT (document) DO UPDATE SET since = now()",
            )
            .bind(id)
            .execute(&mut *self.txn)
            .await?;
            return Ok(());
        }
        // Pull requests are indexed beside issues, keyed by their own id (plan 16 §10).
        let subject = payload
            .pointer("/subject/issue")
            .or_else(|| payload.pointer("/subject/pull"))
            .and_then(Value::as_str);
        let issue = match ty {
            ObjectType::Issue | ObjectType::PullRequest => id,
            ObjectType::Comment => match subject {
                Some(i) => i,
                None => return Ok(()),
            },
            _ => return Ok(()),
        };
        sqlx::query("INSERT INTO search_dirty (issue) VALUES ($1) ON CONFLICT DO NOTHING")
            .bind(issue)
            .execute(&mut *self.txn)
            .await?;
        Ok(())
    }

    /// Allocates the next version and event sequence number.
    ///
    /// The transaction's xid is assigned before its first `nextval`. The watch horizon (plan 04)
    /// relies on this so that any sequence number held by an open transaction belongs to an xid
    /// visible to the horizon probe.
    async fn next_seq(&mut self) -> Result<i64> {
        if !self.has_xid {
            let _: i64 = sqlx::query_scalar(sql::ASSIGN_XID)
                .fetch_one(&mut *self.txn)
                .await?;
            self.has_xid = true;
        }
        let seq: i64 = sqlx::query_scalar(sql::NEXTVAL)
            .fetch_one(&mut *self.txn)
            .await?;
        self.max_seq = Some(seq);
        Ok(seq)
    }

    async fn event(
        &mut self,
        seq: i64,
        ty: ObjectType,
        id: &str,
        workspace: Option<&str>,
        op: &str,
        payload: Option<Value>,
    ) -> Result<()> {
        sqlx::query(sql::INSERT_EVENT)
            .bind(seq)
            .bind(ty.as_str())
            .bind(id)
            .bind(workspace)
            .bind(op)
            .bind(payload)
            .execute(&mut *self.txn)
            .await?;
        Ok(())
    }

    async fn field_events(
        &mut self,
        seq: i64,
        ty: ObjectType,
        id: &str,
        workspace: Option<&str>,
        changes: &[FieldChange],
        provenance: &Provenance,
    ) -> Result<()> {
        for c in changes {
            sqlx::query(sql::INSERT_FIELD_EVENT)
                .bind(seq)
                .bind(ty.as_str())
                .bind(id)
                .bind(workspace)
                .bind(c.field)
                .bind(&c.old)
                .bind(&c.new)
                .bind(provenance.actor.as_ref().map(|a| a.as_str()))
                .bind(provenance.source.as_str())
                .bind(provenance.github_at)
                .execute(&mut *self.txn)
                .await?;
        }
        Ok(())
    }
}
