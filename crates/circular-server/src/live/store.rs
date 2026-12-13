//! The edit log, `doc_ops`, and the `doc` object's reads and writes.

use chrono::{DateTime, Utc};
use circular_types::live::{Doc, Target};
use circular_types::text::{Doc as Text, Op};
use circular_types::{DocId, FieldSource, Object, Provenance};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};

use crate::db::convert::{ConvertError, ObjectRow};
use crate::db::{LockMode, with_retry};
use crate::error::Result;

/// The channel each batch notifies, for other instances' sessions (plan 13 §6.4).
pub const DOCS_CHANNEL: &str = "circular_docs";

/// The hex SHA-256 of `text`.
pub fn sha256(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

/// The provenance of Circular's own writes to a document.
pub fn provenance() -> Provenance {
    Provenance::new(FieldSource::Circular)
}

/// The document for `target`, if one exists.
pub async fn find_by_target(conn: &mut PgConnection, target: &Target) -> Result<Option<Object<Doc>>> {
    let row = sqlx::query_as::<_, ObjectRow>(
        "SELECT id, type::text AS type, workspace, version, payload, created_at, updated_at \
         FROM objects WHERE payload->>'doc_key' = $1 AND type = 'doc'",
    )
    .bind(target.key())
    .fetch_optional(conn)
    .await?;
    Ok(row.map(Object::try_from).transpose()?)
}

/// The document for `target`, created if there is none yet. Two creators race on the unique
/// key; the loser reads the winner's.
pub async fn find_or_create(pool: &PgPool, target: &Target) -> Result<Object<Doc>> {
    if let Some(doc) = find_by_target(&mut *pool.acquire().await?, target).await? {
        return Ok(doc);
    }
    let created = with_retry(pool, |mut tx| async move {
        let doc = tx
            .insert(DocId::from_ulid(ulid::Ulid::new()), &Doc::new(target.clone()), &provenance())
            .await?;
        tx.commit().await?;
        Ok(doc)
    })
    .await;
    match created {
        Ok(doc) => Ok(doc),
        Err(e) => match find_by_target(&mut *pool.acquire().await?, target).await? {
            Some(doc) => Ok(doc),
            None => Err(e),
        },
    }
}

/// Locks document `id`, lets `change` edit its spec, and writes it back if it changed.
pub async fn update<F>(pool: &PgPool, id: &DocId, change: F) -> Result<Object<Doc>>
where
    F: Fn(&mut Doc, DateTime<Utc>) -> Result<()> + Sync,
{
    with_retry(pool, |mut tx| {
        let change = &change;
        async move {
            let old = tx.lock::<Doc>(id, LockMode::NoKeyUpdate, None).await?;
            let mut spec = old.spec.clone();
            change(&mut spec, tx.now)?;
            let doc = match spec == old.spec {
                true => old,
                false => tx.update(&old, &spec, &provenance()).await?,
            };
            tx.commit().await?;
            Ok(doc)
        }
    })
    .await
}

/// Appends `ops` to the epoch's log, after any other writer's, and notifies other instances.
/// Ops already stored are skipped. Returns the last seq of the epoch and how many were new.
pub async fn append(conn: &mut PgConnection, doc: &DocId, epoch: u32, ops: &[Op]) -> Result<(i64, usize)> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(doc.as_str())
        .execute(&mut *conn)
        .await?;
    let mut seq: i64 = sqlx::query_scalar("SELECT coalesce(max(seq), -1) FROM doc_ops WHERE doc = $1 AND epoch = $2")
        .bind(doc.as_str())
        .bind(epoch as i32)
        .fetch_one(&mut *conn)
        .await?;
    let mut added = 0;
    for op in ops {
        let id = op.id();
        let json = serde_json::to_value(op).map_err(ConvertError::Payload)?;
        let inserted = sqlx::query(
            "INSERT INTO doc_ops (doc, epoch, seq, replica, lamport, op) VALUES ($1, $2, $3, $4, $5, $6) \
             ON CONFLICT (doc, epoch, lamport, replica) DO NOTHING",
        )
        .bind(doc.as_str())
        .bind(epoch as i32)
        .bind(seq + 1)
        .bind(i32::from(id.replica))
        .bind(i64::from(id.value))
        .bind(json)
        .execute(&mut *conn)
        .await?
        .rows_affected();
        if inserted == 1 {
            seq += 1;
            added += 1;
        }
    }
    if added > 0 {
        let note = serde_json::json!({"doc": doc, "epoch": epoch, "seq": seq}).to_string();
        sqlx::query("SELECT pg_notify($1, $2)")
            .bind(DOCS_CHANNEL)
            .bind(note)
            .execute(&mut *conn)
            .await?;
    }
    Ok((seq, added))
}

/// The epoch's ops after `after`, in seq order, with their seqs.
pub async fn ops(conn: &mut PgConnection, doc: &DocId, epoch: u32, after: i64) -> Result<Vec<(i64, Op)>> {
    let rows: Vec<(i64, serde_json::Value)> =
        sqlx::query_as("SELECT seq, op FROM doc_ops WHERE doc = $1 AND epoch = $2 AND seq > $3 ORDER BY seq")
            .bind(doc.as_str())
            .bind(epoch as i32)
            .bind(after)
            .fetch_all(conn)
            .await?;
    rows.into_iter()
        .map(|(seq, op)| Ok((seq, serde_json::from_value(op).map_err(ConvertError::Payload)?)))
        .collect()
}

/// The epoch's text as a server replica, which never edits as itself, and its last seq.
pub async fn load(conn: &mut PgConnection, doc: &DocId, epoch: u32) -> Result<(Text, i64)> {
    let mut text = Text::new(u16::MAX);
    let ops = ops(conn, doc, epoch, -1).await?;
    let seq = ops.last().map_or(-1, |(s, _)| *s);
    text.apply_all(ops.into_iter().map(|(_, op)| op));
    Ok((text, seq))
}

/// Deletes an epoch's log.
pub async fn drop_epoch(conn: &mut PgConnection, doc: &DocId, epoch: u32) -> Result<()> {
    sqlx::query("DELETE FROM doc_ops WHERE doc = $1 AND epoch = $2")
        .bind(doc.as_str())
        .bind(epoch as i32)
        .execute(conn)
        .await?;
    Ok(())
}

/// When the epoch's newest op was stored.
pub async fn newest_at(conn: &mut PgConnection, doc: &DocId, epoch: u32) -> Result<Option<DateTime<Utc>>> {
    Ok(sqlx::query_scalar("SELECT max(at) FROM doc_ops WHERE doc = $1 AND epoch = $2")
        .bind(doc.as_str())
        .bind(epoch as i32)
        .fetch_one(conn)
        .await?)
}

/// Every document with a session.
pub async fn with_sessions(conn: &mut PgConnection) -> Result<Vec<Object<Doc>>> {
    let rows = sqlx::query_as::<_, ObjectRow>(
        "SELECT id, type::text AS type, workspace, version, payload, created_at, updated_at \
         FROM objects WHERE type = 'doc' AND payload ? 'session'",
    )
    .fetch_all(conn)
    .await?;
    Ok(rows.into_iter().map(Object::try_from).collect::<Result<_, _>>()?)
}
