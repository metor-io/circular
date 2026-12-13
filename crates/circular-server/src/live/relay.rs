//! Sessions across server instances (plan 13 §6.4, §9). Each instance relays to the streams
//! joined to it. What another instance did reaches it as a `NOTIFY` on [`DOCS_CHANNEL`]: new
//! ops are read from the log, while presence and a refresh travel inline. Each tick does the
//! same catch-up, in case a notification was lost.
//!
//! An instance holds a session-level advisory lock on its id for as long as it runs. A
//! participant whose instance's lock is free belongs to an instance that died, and the sweep
//! takes them out of the session.

use std::time::Duration;

use circular_types::DocId;
use circular_types::api::WatchFrame;
use circular_types::live::{self, DocClose, Presence};
use serde::{Deserialize, Serialize};
use sqlx::postgres::PgListener;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use super::store::{self, DOCS_CHANNEL};
use super::{Live, frame};
use crate::error::Result;

/// What one instance tells the others about a document.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum Note {
    /// The log has ops through `seq` in `epoch`.
    Ops { doc: DocId, epoch: u32, seq: i64 },
    /// A participant's presence, relayed as is.
    Presence {
        doc: DocId,
        epoch: u32,
        replica: u16,
        presence: Presence,
        instance: String,
    },
    /// The object changed in a way rooms cache: contributors after a save or ingest.
    Refresh { doc: DocId },
}

impl Note {
    /// Sends the note to every instance, this one included.
    pub(super) async fn send(&self, conn: &mut sqlx::PgConnection) -> Result<()> {
        let payload = serde_json::to_string(self).unwrap_or_default();
        sqlx::query("SELECT pg_notify($1, $2)")
            .bind(DOCS_CHANNEL)
            .bind(payload)
            .execute(conn)
            .await?;
        Ok(())
    }
}

/// The advisory-lock key of an instance.
fn instance_key(instance: &str) -> String {
    format!("circular-instance:{instance}")
}

impl Live {
    /// Takes this instance's lock, once, on a connection kept for its lifetime, so the sweep on
    /// other instances knows it is alive.
    pub(super) async fn hold_instance_lock(&self) -> Result<()> {
        let mut held = self.inner.instance_lock.lock().await;
        if held.is_some() {
            return Ok(());
        }
        let mut conn = self.pool().acquire().await?.detach();
        sqlx::query("SELECT pg_advisory_lock(hashtextextended($1, 0))")
            .bind(instance_key(&self.inner.instance))
            .execute(&mut conn)
            .await?;
        *held = Some(conn);
        Ok(())
    }

    /// Takes out of `doc`'s session every participant whose instance no longer runs.
    pub(super) async fn sweep(&self, doc: &live::Doc, id: &DocId) -> Result<()> {
        let Some(session) = &doc.session else { return Ok(()) };
        let mut dead = Vec::new();
        let mut conn = self.pool().acquire().await?;
        let mut others: Vec<&str> = session
            .participants
            .iter()
            .map(|p| p.instance.as_str())
            .filter(|i| *i != self.inner.instance)
            .collect();
        others.sort_unstable();
        others.dedup();
        for instance in others {
            let free: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock(hashtextextended($1, 0))")
                .bind(instance_key(instance))
                .fetch_one(&mut *conn)
                .await?;
            if free {
                sqlx::query("SELECT pg_advisory_unlock(hashtextextended($1, 0))")
                    .bind(instance_key(instance))
                    .execute(&mut *conn)
                    .await?;
                dead.push(instance.to_owned());
            }
        }
        if dead.is_empty() {
            return Ok(());
        }
        tracing::info!(doc = %id, ?dead, "removing participants of instances that stopped");
        store::update(self.pool(), id, |spec, now| {
            if let Some(s) = spec.session.as_mut() {
                s.participants.retain(|p| !dead.contains(&p.instance));
                if s.participants.is_empty() && s.left_at.is_none() {
                    s.left_at = Some(now);
                }
            }
            Ok(())
        })
        .await?;
        Ok(())
    }

    /// Starts listening for other instances' notes.
    pub(super) fn listen(&self, shutdown: CancellationToken, tracker: &TaskTracker) {
        let live = self.clone();
        tracker.spawn(async move {
            let mut backoff = Duration::from_millis(250);
            loop {
                let connected = async {
                    let mut l = PgListener::connect_with(live.pool()).await?;
                    l.listen(DOCS_CHANNEL).await?;
                    Ok::<_, sqlx::Error>(l)
                };
                let mut listener = tokio::select! {
                    () = shutdown.cancelled() => return,
                    l = connected => match l {
                        Ok(l) => l,
                        Err(e) => {
                            tracing::warn!(error = %e, "document listener cannot connect; retrying");
                            tokio::time::sleep(backoff).await;
                            backoff = (backoff * 2).min(Duration::from_secs(5));
                            continue;
                        }
                    },
                };
                backoff = Duration::from_millis(250);
                // Anything missed while disconnected.
                live.catch_up_all().await;
                loop {
                    let n = tokio::select! {
                        () = shutdown.cancelled() => return,
                        n = listener.try_recv() => n,
                    };
                    match n {
                        Ok(Some(n)) => match serde_json::from_str::<Note>(n.payload()) {
                            Ok(note) => live.heard(note).await,
                            Err(e) => tracing::debug!(error = %e, "ignoring a document note"),
                        },
                        Ok(None) => live.catch_up_all().await,
                        Err(e) => {
                            tracing::warn!(error = %e, "document listener failed; reconnecting");
                            break;
                        }
                    }
                }
            }
        });
    }

    /// Acts on another instance's note. Notes from this one change nothing: its rooms are
    /// current already.
    async fn heard(&self, note: Note) {
        let result = match note {
            Note::Ops { doc, .. } => self.catch_up(&doc).await,
            Note::Presence { doc, epoch, replica, presence, instance } => {
                if instance != self.inner.instance {
                    self.relay_presence(&doc, epoch, replica, presence).await;
                }
                Ok(())
            }
            Note::Refresh { doc } => self.reload_contributors(&doc).await,
        };
        if let Err(e) = result {
            tracing::warn!(error = %e, "relaying a document note failed");
        }
    }

    /// Catches every room on this instance up with the log.
    pub(super) async fn catch_up_all(&self) {
        let docs: Vec<DocId> = self.inner.rooms.lock().expect("rooms").keys().cloned().collect();
        for doc in docs {
            if let Err(e) = self.catch_up(&doc).await {
                tracing::warn!(error = %e, %doc, "catching a document up failed");
            }
        }
    }

    /// Relays to this instance's streams what the log holds past its room: ops other instances
    /// stored, or the end of the epoch if one of them snapshotted.
    pub(super) async fn catch_up(&self, doc: &DocId) -> Result<()> {
        let Some(room) = self.joined_room(doc) else { return Ok(()) };
        let mut room = room.lock().await;
        let mut conn = self.pool().acquire().await?;
        let current = crate::sync::store::find::<live::Doc>(&mut conn, doc).await?;
        let epoch = current.as_ref().and_then(|d| d.spec.session.as_ref()).map(|s| s.epoch);
        if epoch != Some(room.epoch) {
            let closed = frame(&WatchFrame::DocClosed { doc: doc.clone(), epoch: room.epoch, reason: DocClose::Snapshot });
            room.broadcast(None, closed).await;
            room.members.clear();
            drop(room);
            self.forget(doc);
            return Ok(());
        }
        let ops = store::ops(&mut conn, doc, room.epoch, room.seq).await?;
        let Some(seq) = ops.last().map(|(s, _)| *s) else { return Ok(()) };
        room.count += ops.len();
        room.seq = seq;
        let fresh: Vec<_> = ops.into_iter().map(|(_, op)| op).filter(|op| !room.text.version().observed(op.id())).collect();
        if fresh.is_empty() {
            return Ok(());
        }
        room.text.apply_all(fresh.clone());
        let epoch = room.epoch;
        room.broadcast(None, frame(&WatchFrame::DocOps { doc: doc.clone(), epoch, seq, ops: fresh })).await;
        Ok(())
    }

    /// Passes another instance's participant's presence to this one's streams.
    async fn relay_presence(&self, doc: &DocId, epoch: u32, replica: u16, presence: Presence) {
        let Some(room) = self.joined_room(doc) else { return };
        let mut room = room.lock().await;
        if room.epoch != epoch {
            return;
        }
        match presence.lamport == Default::default() {
            true => room.presence.remove(&replica),
            false => room.presence.insert(replica, presence.clone()),
        };
        room.broadcast(None, frame(&WatchFrame::DocPresence { doc: doc.clone(), replica, presence })).await;
    }

    /// Reads a room's cached contributors from the object again.
    async fn reload_contributors(&self, doc: &DocId) -> Result<()> {
        if self.joined_room(doc).is_none() {
            return Ok(());
        }
        let found = crate::sync::store::find::<live::Doc>(&mut *self.pool().acquire().await?, doc).await?;
        if let Some(found) = found {
            self.refresh(&found).await;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_round_trip() {
        let note = Note::Ops { doc: DocId::from("doc_1".to_owned()), epoch: 2, seq: 9 };
        let json = serde_json::to_string(&note).unwrap();
        assert_eq!(json, r#"{"kind":"ops","doc":"doc_1","epoch":2,"seq":9}"#);
        assert_eq!(serde_json::from_str::<Note>(&json).unwrap(), note);
    }
}
