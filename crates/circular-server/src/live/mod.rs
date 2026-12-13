//! Live documents (plan 13): sessions, the relay between joined streams, the edit log,
//! snapshots and ingesting edits made on GitHub. Saving to GitHub is in [`save`].
//!
//! A session's ops are stored in `doc_ops` before anyone hears of them, in the order a
//! per-document advisory lock gives, so the log is the truth and every in-memory room can be
//! rebuilt from it. A room is this instance's view of a session with streams joined here.

pub mod files;
mod relay;
mod save;
pub mod store;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use circular_types::api::WatchFrame;
use circular_types::live::{
    DocClose, DocCursor, MAX_BATCH_BYTES, MAX_BODY_CHARS, Participant, Presence, Session, Target,
};
use circular_types::text::{Change, Doc as Text, FIRST_USER, GITHUB, Op};
use circular_types::{DocId, Issue, Object, UserId, live};
use sqlx::PgPool;
use tokio::sync::{Mutex, mpsc};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::error::{Result, ServerError};
use crate::hub::Out;
use crate::sync::store as objects;

pub use save::Saved;

/// `[server.live]`: timings and limits.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields, default)]
pub struct LiveConfig {
    /// Seconds a draft waits, unsaved and with nobody in it, before it saves itself (D129).
    pub autosave_idle_secs: u64,
    /// Seconds a clean session with nobody in it lasts before it ends.
    pub linger_secs: u64,
    /// How many ops an epoch holds before a snapshot compacts it.
    pub snapshot_ops: usize,
    /// Milliseconds between the workers' passes: edits made on GitHub, autosaves, ending sessions.
    pub tick_ms: u64,
}

impl Default for LiveConfig {
    fn default() -> Self {
        Self {
            autosave_idle_secs: 30 * 60,
            linger_secs: 10 * 60,
            snapshot_ops: 5_000,
            tick_ms: 5_000,
        }
    }
}

impl LiveConfig {
    fn autosave_idle(&self) -> Duration {
        Duration::from_secs(self.autosave_idle_secs)
    }

    fn linger(&self) -> Duration {
        Duration::from_secs(self.linger_secs)
    }
}

/// What checking a writer needs: the user's token and GitHub.
#[derive(Clone)]
pub struct Access {
    pub auth: Arc<crate::auth::Auth>,
    pub github: circular_github::GitHub,
}

/// How long GitHub's answer to whether someone may edit an issue is trusted.
const WRITER_TTL: Duration = Duration::from_secs(10 * 60);

/// A stream's handle for its documents' frames.
#[derive(Clone, Debug)]
pub struct Member {
    /// Unique per stream on this instance.
    pub stream: u64,
    pub tx: mpsc::Sender<Out>,
    pub user: UserId,
    /// Whether the caller may type (D131).
    pub writer: bool,
}

/// Live documents on this instance. Cheap to clone.
#[derive(Clone)]
pub struct Live {
    inner: Arc<Inner>,
}

struct Inner {
    pool: PgPool,
    /// This process, as participants record it.
    instance: String,
    config: LiveConfig,
    rooms: std::sync::Mutex<HashMap<DocId, Arc<Mutex<Room>>>>,
    /// Whether each user may edit each issue, and when GitHub said so.
    writers: std::sync::Mutex<HashMap<(UserId, String), (bool, std::time::Instant)>>,
    /// The connection holding this instance's advisory lock, once a stream has joined.
    instance_lock: Mutex<Option<sqlx::PgConnection>>,
}

/// A session with streams joined on this instance.
struct Room {
    target: Target,
    epoch: u32,
    text: Text,
    /// The last seq applied.
    seq: i64,
    /// Ops in this epoch, for compaction.
    count: usize,
    members: HashMap<u64, Joined>,
    presence: HashMap<u16, Presence>,
    /// Who has unsaved edits, as the object last said, so only a first edit writes it.
    contributors: Vec<UserId>,
    /// The most characters the draft may hold: GitHub's limit less the metadata block.
    limit: usize,
}

struct Joined {
    tx: mpsc::Sender<Out>,
    user: UserId,
    replica: u16,
    writer: bool,
}

fn frame(f: &WatchFrame) -> Out {
    Out::Text(serde_json::to_string(f).unwrap_or_default())
}

impl std::fmt::Debug for Live {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Live").field("instance", &self.inner.instance).finish_non_exhaustive()
    }
}

impl Live {
    pub fn new(pool: PgPool, config: LiveConfig) -> Self {
        Self {
            inner: Arc::new(Inner {
                pool,
                instance: ulid::Ulid::new().to_string(),
                config,
                rooms: Default::default(),
                writers: Default::default(),
                instance_lock: Mutex::new(None),
            }),
        }
    }

    pub fn config(&self) -> &LiveConfig {
        &self.inner.config
    }

    fn pool(&self) -> &PgPool {
        &self.inner.pool
    }

    /// Whether `user` may type in `issue`'s description: whether GitHub lets them edit it
    /// (D131), asked with their token and trusted for ten minutes. Without a token they can't
    /// save, so they can't type; a GitHub failure lets them, since a save checks again.
    pub async fn can_write(&self, access: &Access, user: &UserId, issue: &circular_types::IssueId) -> bool {
        let key = (user.clone(), issue.to_string());
        if let Some((writer, at)) = self.inner.writers.lock().expect("writers").get(&key)
            && at.elapsed() < WRITER_TTL
        {
            return *writer;
        }
        let writer = match access.auth.user_token(user).await {
            Err(e) => {
                tracing::debug!(error = %e, %user, "no token, so not a writer");
                false
            }
            Ok(token) => {
                let vars = circular_github::queries::ById { id: issue.to_string(), after: None };
                let answer = access
                    .github
                    .graphql_as_user::<circular_github::queries::CanUpdateIssueQuery>(&token, &vars)
                    .await
                    .map_err(ServerError::from)
                    .and_then(|d| Ok(d.into_node("Issue")?));
                match answer {
                    Ok(node) => node.is_some_and(|n| n.viewer_can_update),
                    Err(e) => {
                        tracing::warn!(error = %e, %issue, "couldn't ask GitHub who may edit; allowing");
                        true
                    }
                }
            }
        };
        self.inner.writers.lock().expect("writers").insert(key, (writer, std::time::Instant::now()));
        writer
    }

    /// Whether `user` may type in files of `repo`: whether they can push to it (D131),
    /// trusted for ten minutes like [`Self::can_write`].
    pub async fn can_write_file(&self, access: &Access, user: &UserId, repo: &circular_types::RepoId) -> bool {
        let key = (user.clone(), repo.to_string());
        if let Some((writer, at)) = self.inner.writers.lock().expect("writers").get(&key)
            && at.elapsed() < WRITER_TTL
        {
            return *writer;
        }
        let writer = self.can_push(&access.github, &access.auth, user, repo).await;
        self.inner.writers.lock().expect("writers").insert(key, (writer, std::time::Instant::now()));
        writer
    }

    /// The room for `doc`, loaded from the log if this instance has none.
    async fn room(&self, doc: &Object<live::Doc>) -> Result<Arc<Mutex<Room>>> {
        if let Some(room) = self.inner.rooms.lock().expect("rooms").get(&doc.id) {
            return Ok(room.clone());
        }
        let session = doc.spec.session.as_ref().ok_or_else(not_live)?;
        let mut conn = self.pool().acquire().await?;
        let (text, seq) = store::load(&mut conn, &doc.id, session.epoch).await?;
        let limit = match doc.spec.target.issue() {
            Some(issue) => {
                let meta = objects::find::<Issue>(&mut conn, issue).await?.map_or(0, |i| {
                    i.spec.meta.join("").map_or(0, |b| b.chars().count())
                });
                MAX_BODY_CHARS.saturating_sub(meta)
            }
            None => MAX_BODY_CHARS,
        };
        let room = Arc::new(Mutex::new(Room {
            target: doc.spec.target.clone(),
            epoch: session.epoch,
            count: (seq + 1).max(0) as usize,
            text,
            seq,
            members: HashMap::new(),
            presence: HashMap::new(),
            contributors: session.contributors.clone(),
            limit,
        }));
        let mut rooms = self.inner.rooms.lock().expect("rooms");
        Ok(rooms.entry(doc.id.clone()).or_insert(room).clone())
    }

    fn forget(&self, doc: &DocId) {
        self.inner.rooms.lock().expect("rooms").remove(doc);
    }

    /// Starts a session from GitHub's text if `doc` has none, and returns it current.
    async fn ensure_session(&self, doc: Object<live::Doc>, github: &circular_github::GitHub) -> Result<Object<live::Doc>> {
        if doc.spec.session.is_some() {
            return Ok(doc);
        }
        // A file's text comes from GitHub, read before the transaction.
        let file = match doc.spec.target.issue() {
            Some(_) => None,
            None => Some(self.file_start(github, &doc.spec.target).await?),
        };
        let issue = doc.spec.target.issue().cloned();
        let id = doc.id.clone();
        crate::db::with_retry(self.pool(), |mut tx| {
            let (id, issue, file) = (&id, &issue, &file);
            async move {
                let old = tx.lock::<live::Doc>(id, crate::db::LockMode::NoKeyUpdate, None).await?;
                if old.spec.session.is_some() {
                    tx.commit().await?;
                    return Ok(old);
                }
                let (prose, synced) = match (issue, file) {
                    (Some(issue), _) => {
                        let prose = objects::find::<Issue>(tx.conn(), issue)
                            .await?
                            .map(|i| i.spec.prose)
                            .unwrap_or_default();
                        let synced = live::GithubVersion::IssueBody {
                            prose_sha256: store::sha256(&prose),
                        };
                        (prose, synced)
                    }
                    (None, Some((text, version))) => (text.clone(), version.clone()),
                    (None, None) => return Err(not_live()),
                };
                let epoch = old.spec.epochs + 1;
                let (ops, synced_at) = Text::snapshot(&prose, &prose);
                store::append(tx.conn(), id, epoch, &ops).await?;
                let mut spec = old.spec.clone();
                spec.epochs = epoch;
                spec.session = Some(Session {
                    epoch,
                    synced,
                    synced_at,
                    dirty_since: None,
                    contributors: Vec::new(),
                    left_at: None,
                    participants: Vec::new(),
                    replicas: 0,
                    saving: None,
                    error: None,
                });
                let doc = tx.update(&old, &spec, &store::provenance()).await?;
                tx.commit().await?;
                Ok(doc)
            }
        })
        .await
    }

    /// Joins `member` to `target`'s document, or rejoins it from `since`, and sends the epoch.
    pub async fn join(
        &self,
        member: &Member,
        target: Target,
        since: Option<DocCursor>,
        github: &circular_github::GitHub,
    ) -> Result<()> {
        if target.issue().is_none() && target.file().is_none() {
            return Err(ServerError::api(circular_types::codes::Code::Forbidden, "only issue descriptions and files are live"));
        }
        self.hold_instance_lock().await?;
        let doc = store::find_or_create(self.pool(), &target).await?;
        let doc = self.ensure_session(doc, github).await?;
        let room = self.room(&doc).await?;
        let mut room = room.lock().await;
        if room.epoch != doc.spec.session.as_ref().map_or(0, |s| s.epoch) {
            // A snapshot happened on another instance: reload.
            drop(room);
            self.forget(&doc.id);
            return Box::pin(self.join(member, target, since, github)).await;
        }
        let keep = since
            .as_ref()
            .filter(|s| s.doc == doc.id && s.epoch == room.epoch)
            .map(|s| (s.replica, s.seq));
        // A second join on one stream replaces the first.
        let previous = room.members.get(&member.stream).map(|j| j.replica);
        let instance = self.inner.instance.clone();
        let (user, writer) = (member.user.clone(), member.writer);
        let epoch = room.epoch;
        let floor = room.text.version().iter().map(|(r, _)| r).max().unwrap_or(0);
        let doc = store::update(self.pool(), &doc.id, |spec, _| {
            let session = spec.session.as_mut().ok_or_else(not_live)?;
            if session.epoch != epoch {
                return Err(not_live());
            }
            // A rejoin keeps its replica, so ops it hadn't heard acknowledged keep their ids.
            let replica = match keep {
                Some((replica, _)) if replica >= FIRST_USER && replica <= session.replicas => replica,
                _ => {
                    session.replicas = session.replicas.max(floor).max(FIRST_USER - 1) + 1;
                    session.replicas
                }
            };
            session.participants.retain(|p| p.replica != replica && !(Some(p.replica) == previous && p.instance == instance));
            let color = (0u8..).find(|c| !session.participants.iter().any(|p| p.color == *c && p.user != user)).unwrap_or(0);
            let color = session.participants.iter().find(|p| p.user == user).map_or(color, |p| p.color);
            session.participants.push(Participant {
                replica,
                user: user.clone(),
                writer,
                color,
                instance: instance.clone(),
            });
            session.left_at = None;
            Ok(())
        })
        .await?;
        let session = doc.spec.session.as_ref().ok_or_else(not_live)?;
        let replica = match keep {
            Some((replica, _)) if replica >= FIRST_USER && replica <= session.replicas => replica,
            _ => session.replicas,
        };
        let from = keep.map_or(-1, |(_, seq)| seq);
        let ops = {
            let mut conn = self.pool().acquire().await?;
            store::ops(&mut conn, &doc.id, room.epoch, from).await?
        };
        let seq = ops.last().map_or(from.max(room.seq), |(s, _)| *s);
        let state = WatchFrame::DocState {
            doc: doc.id.clone(),
            target: room.target.clone(),
            epoch: room.epoch,
            replica,
            from: from + 1,
            seq,
            ops: ops.into_iter().map(|(_, op)| op).collect(),
        };
        let _ = member.tx.send(frame(&state)).await;
        for (r, presence) in &room.presence {
            let f = WatchFrame::DocPresence { doc: doc.id.clone(), replica: *r, presence: presence.clone() };
            let _ = member.tx.send(frame(&f)).await;
        }
        room.contributors = session.contributors.clone();
        room.members.insert(
            member.stream,
            Joined {
                tx: member.tx.clone(),
                user: member.user.clone(),
                replica,
                writer: member.writer,
            },
        );
        Ok(())
    }

    /// The room `stream` is joined to for `doc`.
    fn joined_room(&self, doc: &DocId) -> Option<Arc<Mutex<Room>>> {
        self.inner.rooms.lock().expect("rooms").get(doc).cloned()
    }

    /// Stores a joined stream's ops, relays them and acknowledges them.
    pub async fn ops(&self, stream: u64, doc: &DocId, epoch: u32, ops: Vec<Op>) -> Result<()> {
        let Some(room) = self.joined_room(doc) else { return Ok(()) };
        let mut room = room.lock().await;
        let Some(joined) = room.members.get(&stream) else { return Ok(()) };
        let tx = joined.tx.clone();
        if epoch != room.epoch {
            let closed = WatchFrame::DocClosed { doc: doc.clone(), epoch, reason: DocClose::Snapshot };
            let _ = tx.send(frame(&closed)).await;
            return Ok(());
        }
        let (user, replica, writer) = (joined.user.clone(), joined.replica, joined.writer);
        if !writer || ops.is_empty() || ops.iter().any(|op| op.id().replica != replica) {
            tracing::debug!(%doc, "ignoring ops from a reader or for another replica");
            return Ok(());
        }
        let bytes = serde_json::to_string(&ops).map_or(usize::MAX, |s| s.len());
        let mut trial = room.text.clone();
        trial.apply_all(ops.iter().cloned());
        if bytes > MAX_BATCH_BYTES || trial.text().chars().count() > room.limit {
            room.members.remove(&stream);
            let closed = WatchFrame::DocClosed { doc: doc.clone(), epoch, reason: DocClose::TooLarge };
            let _ = tx.send(frame(&closed)).await;
            return Ok(());
        }
        let (seq, added) = {
            let mut conn = self.pool().begin().await?;
            let r = store::append(&mut conn, doc, epoch, &ops).await?;
            conn.commit().await?;
            r
        };
        let through = ops.iter().map(Op::id).max().unwrap_or_default();
        let fresh: Vec<Op> = ops.into_iter().filter(|op| !room.text.version().observed(op.id())).collect();
        room.text.apply_all(fresh.clone());
        let before = room.count;
        room.count += added;
        room.seq = seq;
        if added > 0 && !room.contributors.contains(&user) {
            let who = user.clone();
            let doc = store::update(self.pool(), doc, |spec, now| {
                if let Some(s) = spec.session.as_mut() {
                    s.dirty_since.get_or_insert(now);
                    if !s.contributors.contains(&who) {
                        s.contributors.push(who.clone());
                    }
                }
                Ok(())
            })
            .await?;
            room.contributors = doc.spec.session.map(|s| s.contributors).unwrap_or_default();
        }
        let hash = (before / 100 != room.count / 100).then(|| room.text.hash());
        let ack = WatchFrame::DocAck { doc: doc.clone(), epoch, seq, through, hash };
        let _ = tx.send(frame(&ack)).await;
        if !fresh.is_empty() {
            let relay = frame(&WatchFrame::DocOps { doc: doc.clone(), epoch, seq, ops: fresh });
            room.broadcast(Some(stream), relay).await;
        }
        if room.count > self.inner.config.snapshot_ops {
            let doc = doc.clone();
            drop(room);
            self.snapshot(&doc, true).await?;
        }
        Ok(())
    }

    /// Relays a joined stream's presence to the others.
    pub async fn presence(&self, stream: u64, doc: &DocId, epoch: u32, presence: Presence) {
        let Some(room) = self.joined_room(doc) else { return };
        let mut room = room.lock().await;
        let Some(replica) = room.members.get(&stream).map(|j| j.replica) else { return };
        if epoch != room.epoch {
            return;
        }
        room.presence.insert(replica, presence.clone());
        let f = frame(&WatchFrame::DocPresence { doc: doc.clone(), replica, presence: presence.clone() });
        room.broadcast(Some(stream), f).await;
        drop(room);
        self.tell_presence(doc, epoch, replica, presence).await;
    }

    /// Takes `stream` out of `doc`. The last one out of a draft with unsaved edits snapshots
    /// it, so it rests as two rows (§6.3).
    pub async fn leave(&self, stream: u64, doc: &DocId) -> Result<()> {
        let Some(room) = self.joined_room(doc) else { return Ok(()) };
        let mut room = room.lock().await;
        let Some(joined) = room.members.remove(&stream) else { return Ok(()) };
        room.presence.remove(&joined.replica);
        let gone = WatchFrame::DocPresence { doc: doc.clone(), replica: joined.replica, presence: Presence::default() };
        room.broadcast(None, frame(&gone)).await;
        self.tell_presence(doc, room.epoch, joined.replica, Presence::default()).await;
        let empty = room.members.is_empty();
        let instance = self.inner.instance.clone();
        let replica = joined.replica;
        let after = store::update(self.pool(), doc, |spec, now| {
            if let Some(s) = spec.session.as_mut() {
                s.participants.retain(|p| !(p.replica == replica && p.instance == instance));
                if s.participants.is_empty() {
                    s.left_at = Some(now);
                }
            }
            Ok(())
        })
        .await?;
        drop(room);
        if empty {
            self.forget(doc);
        }
        let Some(session) = after.spec.session else { return Ok(()) };
        if session.participants.is_empty() && session.dirty_since.is_some() {
            self.snapshot(doc, false).await?;
        }
        Ok(())
    }

    /// Brings this instance's room up to `doc`'s contributors after a save or an ingest, so
    /// the next edit marks the draft dirty again.
    /// Tells other instances about a participant's presence.
    async fn tell_presence(&self, doc: &DocId, epoch: u32, replica: u16, presence: Presence) {
        let note = relay::Note::Presence { doc: doc.clone(), epoch, replica, presence, instance: self.inner.instance.clone() };
        let sent = match self.pool().acquire().await {
            Ok(mut conn) => note.send(&mut conn).await,
            Err(e) => Err(e.into()),
        };
        if let Err(e) = sent {
            tracing::debug!(error = %e, %doc, "couldn't relay presence to other instances");
        }
    }

    /// Tells every instance, this one included, to refresh the room's cached contributors.
    pub(crate) async fn tell_refresh(&self, doc: &DocId) {
        let sent = match self.pool().acquire().await {
            Ok(mut conn) => relay::Note::Refresh { doc: doc.clone() }.send(&mut conn).await,
            Err(e) => Err(e.into()),
        };
        if let Err(e) = sent {
            tracing::debug!(error = %e, %doc, "couldn't tell other instances about a save");
        }
    }

    pub(crate) async fn refresh(&self, doc: &Object<live::Doc>) {
        if let Some(room) = self.joined_room(&doc.id) {
            room.lock().await.contributors = doc.spec.session.as_ref().map(|s| s.contributors.clone()).unwrap_or_default();
        }
    }

    /// Takes `stream` out of every document, as its socket closing does.
    pub async fn leave_all(&self, stream: u64) {
        let rooms: Vec<(DocId, Arc<Mutex<Room>>)> =
            self.inner.rooms.lock().expect("rooms").iter().map(|(d, r)| (d.clone(), r.clone())).collect();
        for (doc, room) in rooms {
            if room.lock().await.members.contains_key(&stream)
                && let Err(e) = self.leave(stream, &doc).await
            {
                tracing::warn!(error = %e, %doc, "leaving a document failed");
            }
        }
    }

    /// Compacts the epoch into a new one holding GitHub's text and the draft (§6.3), and closes
    /// it for anyone joined, who rejoin. `busy` is a mid-session compaction.
    async fn snapshot(&self, doc: &DocId, busy: bool) -> Result<()> {
        let room = self.joined_room(doc);
        let mut guard = match &room {
            Some(r) => Some(r.lock().await),
            None => None,
        };
        let id = doc.clone();
        let (old_epoch, new_epoch) = crate::db::with_retry(self.pool(), |mut tx| {
            let id = &id;
            async move {
                let old = tx.lock::<live::Doc>(id, crate::db::LockMode::NoKeyUpdate, None).await?;
                let Some(session) = old.spec.session.clone() else {
                    tx.commit().await?;
                    return Ok((0, 0));
                };
                let (text, _) = store::load(tx.conn(), id, session.epoch).await?;
                let github = text.text_at(&session.synced_at);
                let (ops, synced_at) = Text::snapshot(&github, text.text());
                let epoch = old.spec.epochs + 1;
                store::append(tx.conn(), id, epoch, &ops).await?;
                store::drop_epoch(tx.conn(), id, session.epoch).await?;
                let mut spec = old.spec.clone();
                spec.epochs = epoch;
                if let Some(s) = spec.session.as_mut() {
                    s.epoch = epoch;
                    s.synced_at = synced_at;
                    s.replicas = 0;
                    if !busy {
                        s.participants.clear();
                    }
                }
                tx.update(&old, &spec, &store::provenance()).await?;
                tx.commit().await?;
                Ok((session.epoch, epoch))
            }
        })
        .await?;
        if new_epoch == 0 {
            return Ok(());
        }
        if let Some(room) = guard.as_mut() {
            let closed = frame(&WatchFrame::DocClosed { doc: doc.clone(), epoch: old_epoch, reason: DocClose::Snapshot });
            room.broadcast(None, closed).await;
            room.members.clear();
        }
        drop(guard);
        self.forget(doc);
        Ok(())
    }

    /// Merges GitHub's `prose`, at `version`, into the draft as replica 0's edits, made at the
    /// version GitHub last matched, so the draft's own edits survive beside them (§7.3,
    /// D132). Does nothing without a session, or when `version` is what GitHub was known to
    /// hold.
    pub async fn observed(&self, doc: &DocId, prose: &str, version: live::GithubVersion) -> Result<bool> {
        let room = self.joined_room(doc);
        let mut guard = match &room {
            Some(r) => Some(r.lock().await),
            None => None,
        };
        let id = doc.clone();
        let ingested = crate::db::with_retry(self.pool(), |mut tx| {
            let (id, version) = (&id, &version);
            async move {
                let old = tx.lock::<live::Doc>(id, crate::db::LockMode::NoKeyUpdate, None).await?;
                let Some(session) = old.spec.session.clone() else {
                    tx.commit().await?;
                    return Ok(None);
                };
                let sha = store::sha256(prose);
                let known = files::same_text(&session.synced, version)
                    || session.saving.as_ref().is_some_and(|s| s.sha256 == sha);
                if known {
                    tx.commit().await?;
                    return Ok(None);
                }
                let (mut text, _) = store::load(tx.conn(), id, session.epoch).await?;
                let github = text.text_at(&session.synced_at);
                let hunks = Change::hunks(&github, prose);
                let edits: Vec<(std::ops::Range<usize>, &str)> =
                    hunks.iter().map(|c| (c.range.clone(), c.text.as_str())).collect();
                let ops = text.edit_as(GITHUB, &session.synced_at, &edits);
                let (seq, _) = store::append(tx.conn(), id, session.epoch, &ops).await?;
                let mut spec = old.spec.clone();
                if let Some(s) = spec.session.as_mut() {
                    s.synced = version.clone();
                    s.synced_at = Text::version_after(&session.synced_at, &ops);
                    if session.dirty_since.is_none() {
                        s.contributors.clear();
                    }
                }
                let doc = tx.update(&old, &spec, &store::provenance()).await?;
                tx.commit().await?;
                Ok(Some((session.epoch, seq, ops, doc)))
            }
        })
        .await?;
        let Some((epoch, seq, ops, after)) = ingested else { return Ok(false) };
        self.tell_refresh(doc).await;
        if let Some(room) = guard.as_mut()
            && room.epoch == epoch
        {
            room.contributors = after.spec.session.map(|s| s.contributors).unwrap_or_default();
            room.text.apply_all(ops.clone());
            room.seq = seq;
            room.count += ops.len();
            let relay = frame(&WatchFrame::DocOps { doc: doc.clone(), epoch, seq, ops });
            room.broadcast(None, relay).await;
        }
        Ok(true)
    }

    /// Starts the workers: ingest of edits made on GitHub, the autosave and ending idle
    /// sessions.
    pub fn spawn(&self, sync: crate::sync::SyncEngine, auth: Arc<crate::auth::Auth>, shutdown: CancellationToken, tracker: &TaskTracker) {
        sync.attach_live(self.clone());
        self.listen(shutdown.clone(), tracker);
        let live = self.clone();
        tracker.spawn(async move {
            let mut every = tokio::time::interval(Duration::from_millis(live.inner.config.tick_ms));
            loop {
                tokio::select! {
                    () = shutdown.cancelled() => return,
                    _ = every.tick() => {
                        if let Err(e) = live.tick(&sync, &auth).await {
                            tracing::warn!(error = %e, "live documents tick failed");
                        }
                    }
                }
            }
        });
    }

    /// One pass of the workers.
    pub async fn tick(&self, sync: &crate::sync::SyncEngine, auth: &crate::auth::Auth) -> Result<()> {
        self.catch_up_all().await;
        let docs = store::with_sessions(&mut *self.pool().acquire().await?).await?;
        let now = chrono::Utc::now();
        for doc in docs {
            if let Err(e) = self.sweep(&doc.spec, &doc.id).await {
                tracing::warn!(error = %e, doc = %doc.id, "sweeping participants failed");
            }
            let Some(session) = doc.spec.session.clone() else { continue };
            if session.saving.as_ref().is_some_and(|s| now - s.since < chrono::Duration::minutes(2)) {
                continue;
            }
            if let Some(issue) = doc.spec.target.issue() {
                let prose = {
                    let mut conn = self.pool().acquire().await?;
                    objects::find::<Issue>(&mut conn, issue).await?.map(|i| i.spec.prose)
                };
                let known = |p: &str| matches!(&session.synced, live::GithubVersion::IssueBody { prose_sha256 } if *prose_sha256 == store::sha256(p));
                if let Some(prose) = prose
                    && !known(&prose)
                    && self.observed(&doc.id, &prose, live::GithubVersion::IssueBody { prose_sha256: store::sha256(&prose) }).await?
                {
                    continue;
                }
            }
            if !session.participants.is_empty() {
                continue;
            }
            let idle = |at: Option<chrono::DateTime<chrono::Utc>>, wait: Duration| {
                at.is_some_and(|t| (now - t).to_std().unwrap_or_default() >= wait)
            };
            if session.dirty_since.is_some() {
                let newest = store::newest_at(&mut *self.pool().acquire().await?, &doc.id, session.epoch).await?;
                let wait = self.inner.config.autosave_idle();
                if idle(session.left_at, wait)
                    && (newest.is_none() || idle(newest, wait))
                    && let Err(e) = self.autosave(sync, auth, &doc).await
                {
                    tracing::warn!(error = %e, doc = %doc.id, "autosave failed");
                }
            } else if idle(session.left_at, self.inner.config.linger()) {
                self.end(&doc.id).await?;
            }
        }
        Ok(())
    }

    /// Ends a clean session nobody is in: its log goes and the document rests.
    async fn end(&self, doc: &DocId) -> Result<()> {
        let id = doc.clone();
        crate::db::with_retry(self.pool(), |mut tx| {
            let id = &id;
            async move {
                let old = tx.lock::<live::Doc>(id, crate::db::LockMode::NoKeyUpdate, None).await?;
                let Some(s) = old.spec.session.clone() else {
                    tx.commit().await?;
                    return Ok(());
                };
                if !s.participants.is_empty() || s.dirty_since.is_some() {
                    tx.commit().await?;
                    return Ok(());
                }
                store::drop_epoch(tx.conn(), id, s.epoch).await?;
                let mut spec = old.spec.clone();
                spec.session = None;
                tx.update(&old, &spec, &store::provenance()).await?;
                tx.commit().await
            }
        })
        .await?;
        self.forget(doc);
        Ok(())
    }
}

impl Room {
    /// Sends `out` to every member but `except`, dropping members whose stream has gone.
    async fn broadcast(&mut self, except: Option<u64>, out: Out) {
        let mut gone = Vec::new();
        for (stream, joined) in &self.members {
            if Some(*stream) == except {
                continue;
            }
            let sent = tokio::time::timeout(Duration::from_secs(5), joined.tx.send(out.clone())).await;
            if !matches!(sent, Ok(Ok(()))) {
                gone.push(*stream);
            }
        }
        for stream in gone {
            self.members.remove(&stream);
        }
    }
}

fn not_live() -> ServerError {
    ServerError::api(circular_types::codes::Code::DocNotLive, "the draft has no session in that epoch; rejoin it")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_defaults_follow_the_plan() {
        let c = LiveConfig::default();
        assert_eq!(c.autosave_idle(), Duration::from_secs(1800));
        assert_eq!(c.linger(), Duration::from_secs(600));
        assert_eq!(c.snapshot_ops, 5000);
    }
}
