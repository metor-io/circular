//! One workspace stream: backfill, `caught_up`, live events routed to the workspace, fill-ins
//! for newly referenced objects, open issues and heartbeats (plan 04 §5.2–5.4).
//!
//! Why a stream sees no gaps and no duplicates (from metor-ci):
//!
//! - Every event with `seq <= head` is final and visible, so a backfill over `(since, head]` is
//!   complete.
//! - The delivery loop stores the head before broadcasting the events it covers, and a stream
//!   subscribes to the broadcast before reading the head. So any event above the head it read
//!   arrives on its receiver.
//! - `last` only increases, and live events with `seq <= last` are dropped.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use circular_types::api::{
    AnyEvent, ApiError, CLOSE_ERROR, CLOSE_RESYNC, ClientFrame, IssueHead, MAX_OPEN, SnapshotLine,
    WatchFrame,
};
use circular_types::codes::Code;
use circular_types::pull::{PullHead, ReviewConfig};
use circular_types::{PullRequest, PullReview, PullRevision, ReviewComment, ReviewThread};
use circular_types::{
    Chart, Comment, Event, Issue, Label, Member, Milestone, ObjectType, ProjectItem, Repo, Spec, User,
    Workspace, WorkspaceId, WriteJob,
};
use serde_json::Value;
use tokio::sync::broadcast::error::{RecvError, TryRecvError};
use tokio::sync::{broadcast, mpsc};
use tokio::time::{Instant, sleep_until};

use super::{Inner, Out, Stream, error_frame, frame, resync_error, sql};
use crate::auth::Principal;
use crate::db::convert::{ConvertError, EventRow};
use crate::error::{Result, ServerError};
use crate::replica;

const PAGE: i64 = 500;

/// Numbers streams on this instance, for live documents.
static STREAMS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub(super) async fn start(
    inner: Arc<Inner>,
    (live, access): (crate::live::Live, crate::live::Access),
    heartbeat: Duration,
    ws: WorkspaceId,
    caller: Principal,
    since: Option<i64>,
) -> Result<Stream> {
    let mut ready = inner.ready.subscribe();
    if !matches!(
        tokio::time::timeout(Duration::from_secs(10), ready.wait_for(|r| *r)).await,
        Ok(Ok(_))
    ) {
        return Err(ServerError::api(Code::Unavailable, "the watch hub is starting"));
    }
    // Subscribe first, then read the head: see the module docs.
    let rx = inner.tx.subscribe();
    let head = inner.head();
    if let Some(since) = since {
        let wm = inner.watermark().await?;
        if since < wm {
            return Err(resync_error(wm));
        }
    }
    let backfill_to = match since {
        Some(since) if since < head => Some(head),
        _ => None,
    };
    let (items, known) = {
        let mut conn = inner.pool.acquire().await?;
        replica::routing(&mut conn, &ws).await?
    };
    let (tx, out) = mpsc::channel(64);
    let (control, ctl) = mpsc::channel(16);
    let issues = items.values().cloned().collect();
    let doc_repos = replica::doc_repos(&mut *inner.pool.acquire().await?, &ws).await?;
    let pulls = replica::pulls(&mut *inner.pool.acquire().await?, &ws).await?;
    let viewers = replica::viewers(&mut *inner.pool.acquire().await?, &ws, &caller.user).await?;
    let workspace =
        crate::sync::store::find::<Workspace>(&mut *inner.pool.acquire().await?, &ws).await?;
    let (reviews, docs, installation) = workspace
        .map(|w| (w.spec.reviews, w.spec.docs, w.spec.installation_id))
        .unwrap_or_default();
    let w = Watcher {
        live,
        access,
        stream: STREAMS.fetch_add(1, Ordering::Relaxed),
        last: since.unwrap_or(head),
        inner,
        ws,
        caller,
        tx,
        items,
        issues,
        doc_repos,
        known,
        sent: HashSet::new(),
        open: HashSet::new(),
        open_comments: HashMap::new(),
        reviews,
        docs,
        installation,
        pulls,
        open_pulls: HashSet::new(),
        open_pull_parts: HashMap::new(),
        viewers,
    };
    tokio::spawn(w.run(rx, ctl, backfill_to, heartbeat));
    Ok(Stream { out, control })
}

/// Why a stream ended.
enum Stop {
    /// The client went away.
    Gone,
    /// The events to replay were pruned; carries `pruned_through`.
    Resync(i64),
    /// Fatal for this client: access lost, workspace deleted, session ended. Boxed, like
    /// `Failed`, so every `Result` here stays small.
    Fatal(Box<ApiError>),
    Failed(Box<ServerError>),
}

impl Stop {
    fn fatal(e: ApiError) -> Self {
        Self::Fatal(Box::new(e))
    }
}

impl From<ServerError> for Stop {
    fn from(e: ServerError) -> Self {
        Self::Failed(Box::new(e))
    }
}

impl From<sqlx::Error> for Stop {
    fn from(e: sqlx::Error) -> Self {
        Self::Failed(Box::new(e.into()))
    }
}

impl From<ConvertError> for Stop {
    fn from(e: ConvertError) -> Self {
        Self::Failed(Box::new(e.into()))
    }
}

struct Watcher {
    inner: Arc<Inner>,
    /// What checking a writer needs.
    access: crate::live::Access,
    live: crate::live::Live,
    /// This stream's number, which live documents know it by.
    stream: u64,
    ws: WorkspaceId,
    caller: Principal,
    tx: mpsc::Sender<Out>,
    /// Every event `<= last` was sent or routed away.
    last: i64,
    /// The workspace's items, item id to issue id.
    items: HashMap<String, String>,
    /// The issues those items hold.
    issues: HashSet<String>,
    /// The repos the Docs section covers, whose documents and file drafts are routed.
    doc_repos: HashSet<String>,
    /// Shared objects the client holds: updates to these are routed (plan 04 §5.3).
    known: HashSet<String>,
    /// Objects sent as fill-ins on this stream. Starts empty, so each referenced object is sent
    /// once per stream; a resumed client may lack ones referenced since its snapshot.
    sent: HashSet<String>,
    open: HashSet<String>,
    /// Comments sent for open issues and pull requests, comment id to subject id, so deletes
    /// can be routed.
    open_comments: HashMap<String, String>,
    /// The workspace's review settings, for pull requests joining the replica (plan 16 §6.1).
    reviews: Option<ReviewConfig>,
    /// The workspace's docs settings, for its docs repos' pull requests (D180).
    docs: Option<circular_types::DocsConfig>,
    /// The workspace's installation, for reading an opened pull request's body.
    installation: u64,
    /// The pull requests in the replica.
    pulls: HashSet<String>,
    /// Pull requests open on this stream (plan 16 §6.2).
    open_pulls: HashSet<String>,
    /// Reviews, threads and review comments of open pull requests, id to pull request, so
    /// deletes can be routed.
    open_pull_parts: HashMap<String, String>,
    /// The caller's own viewers of pull requests in the replica (plan 16 §8), so deletes,
    /// which carry no payload, can be routed.
    viewers: HashSet<String>,
}

impl Watcher {
    async fn run(
        mut self,
        rx: broadcast::Receiver<Arc<EventRow>>,
        ctl: mpsc::Receiver<ClientFrame>,
        backfill_to: Option<i64>,
        heartbeat: Duration,
    ) {
        let served = self.serve(rx, ctl, backfill_to, heartbeat).await;
        self.live.leave_all(self.stream).await;
        let end = match served {
            Ok(()) => Out::Close(1001, "server shutting down".into()),
            Err(Stop::Gone) => return,
            Err(Stop::Resync(pruned)) => {
                let _ = self
                    .tx
                    .send(frame(&WatchFrame::ResyncRequired {
                        oldest_seq: pruned + 1,
                    }))
                    .await;
                Out::Close(CLOSE_RESYNC, "resync required".into())
            }
            Err(Stop::Fatal(e)) => {
                let reason = e.name.clone();
                let _ = self.tx.send(error_frame(*e)).await;
                Out::Close(CLOSE_ERROR, reason)
            }
            Err(Stop::Failed(e)) => {
                tracing::warn!(error = %e, ws = %self.ws, "watch failed");
                let error = ApiError::new(Code::Unavailable, "watch failed; reconnect");
                let _ = self.tx.send(error_frame(error)).await;
                Out::Close(1011, "internal error".into())
            }
        };
        let _ = self.tx.send(end).await;
    }

    async fn send(&self, out: Out) -> Result<(), Stop> {
        self.tx.send(out).await.map_err(|_| Stop::Gone)
    }

    async fn serve(
        &mut self,
        mut rx: broadcast::Receiver<Arc<EventRow>>,
        mut ctl: mpsc::Receiver<ClientFrame>,
        backfill_to: Option<i64>,
        heartbeat: Duration,
    ) -> Result<(), Stop> {
        if let Some(to) = backfill_to {
            self.backfill(to).await?;
        }
        self.send(frame(&WatchFrame::CaughtUp { seq: self.last }))
            .await?;
        let tx = self.tx.clone();
        let mut next_hb = Instant::now() + heartbeat;
        loop {
            tokio::select! {
                () = tx.closed() => return Err(Stop::Gone),
                () = self.inner.shutdown.cancelled() => return Ok(()),
                c = ctl.recv() => match c {
                    Some(c) => self.control(c).await?,
                    None => return Err(Stop::Gone),
                },
                r = rx.recv() => match r {
                    Ok(e) => {
                        if self.on_event(&e).await? {
                            next_hb = Instant::now() + heartbeat;
                        }
                    }
                    Err(RecvError::Lagged(n)) => self.lagged(n).await?,
                    Err(RecvError::Closed) => return Ok(()),
                },
                () = sleep_until(next_hb) => {
                    // Every event `<= sent` was broadcast before `sent` was stored, so once `rx`
                    // is drained they have all been handled.
                    let sent = self.inner.sent.load(Ordering::Acquire);
                    loop {
                        match rx.try_recv() {
                            Ok(e) => {
                                self.on_event(&e).await?;
                            }
                            Err(TryRecvError::Lagged(n)) => self.lagged(n).await?,
                            Err(TryRecvError::Empty) => break,
                            Err(TryRecvError::Closed) => return Ok(()),
                        }
                    }
                    self.last = self.last.max(sent);
                    self.send(frame(&WatchFrame::Heartbeat { seq: self.last })).await?;
                    next_hb = Instant::now() + heartbeat;
                }
            }
        }
    }

    /// Handles one live event; true if a frame was sent.
    async fn on_event(&mut self, e: &EventRow) -> Result<bool, Stop> {
        if e.seq <= self.last {
            return Ok(false);
        }
        self.last = e.seq;
        self.route(e).await
    }

    async fn lagged(&mut self, skipped: u64) -> Result<(), Stop> {
        tracing::debug!(skipped, "stream lagged; backfilling");
        let head = self.inner.head();
        self.backfill(head).await
    }

    /// Replays events in `(last, to]` from the table; every seq `<= to` is final. The watermark
    /// is checked before and after, since the pruner may run meanwhile.
    async fn backfill(&mut self, to: i64) -> Result<(), Stop> {
        let from = self.last;
        let wm = self.inner.watermark().await?;
        if from < wm {
            return Err(Stop::Resync(wm));
        }
        while self.last < to {
            let rows: Vec<EventRow> = sqlx::query_as(sql::EVENTS_RANGE)
                .bind(self.last)
                .bind(to)
                .bind(PAGE)
                .fetch_all(&self.inner.pool)
                .await?;
            let full = rows.len() as i64 == PAGE;
            for row in rows {
                self.last = row.seq;
                self.route(&row).await?;
            }
            if !full {
                break;
            }
        }
        let wm = self.inner.watermark().await?;
        if from < wm {
            return Err(Stop::Resync(wm));
        }
        self.last = self.last.max(to);
        Ok(())
    }

    async fn control(&mut self, c: ClientFrame) -> Result<(), Stop> {
        match c {
            ClientFrame::Open { issue } => {
                let id = issue.as_str().to_owned();
                if !self.issues.contains(&id) || self.open.contains(&id) {
                    return Ok(());
                }
                if self.open.len() + self.open_pulls.len() >= MAX_OPEN {
                    tracing::debug!(ws = %self.ws, "open limit reached; ignoring open");
                    return Ok(());
                }
                self.track_comments(&id).await?;
                self.open.insert(id);
            }
            ClientFrame::Close { issue } => {
                let id = issue.as_str();
                self.open.remove(id);
                self.open_comments.retain(|_, i| i != id);
            }
            ClientFrame::OpenPull { pull } => {
                let id = pull.as_str().to_owned();
                if !self.pulls.contains(&id) || self.open_pulls.contains(&id) {
                    return Ok(());
                }
                if self.open.len() + self.open_pulls.len() >= MAX_OPEN {
                    tracing::debug!(ws = %self.ws, "open limit reached; ignoring open");
                    return Ok(());
                }
                self.track_comments(&id).await?;
                let parts: Vec<String> = sqlx::query_scalar(
                    "SELECT id FROM objects WHERE payload->>'pull' = $1
                       AND type IN ('pull_review', 'review_thread', 'review_comment', 'pull_revision')",
                )
                .bind(&id)
                .fetch_all(&self.inner.pool)
                .await?;
                for p in parts {
                    self.open_pull_parts.insert(p, id.clone());
                }
                self.open_pulls.insert(id);
                // Its body is read lazily (gap-fill 9); a fresh one arrives as an event.
                let t = crate::sync::Target::new(
                    crate::sync::Kind::PullBody,
                    pull.as_str(),
                    self.installation,
                    circular_types::Provenance::new(circular_types::FieldSource::Reconcile),
                );
                let mut conn = self.inner.pool.acquire().await?;
                crate::sync::store::enqueue(&mut conn, &t, Duration::ZERO).await?;
                // The caller's own state, if not read in the last few seconds (plan 16 §8).
                let viewer = crate::sync::viewer::find(&mut conn, &self.caller.user, &pull).await?;
                let stale = viewer.is_none_or(|v| chrono::Utc::now() - v.spec.read_at > crate::sync::viewer::FRESH);
                if stale {
                    let t = crate::sync::viewer::target(&self.caller.user, &pull, true);
                    crate::sync::store::enqueue(&mut conn, &t, Duration::ZERO).await?;
                }
            }
            ClientFrame::ClosePull { pull } => {
                let id = pull.as_str();
                self.open_pulls.remove(id);
                self.open_comments.retain(|_, i| i != id);
                self.open_pull_parts.retain(|_, p| p != id);
            }
            ClientFrame::DocJoin { target, since } => {
                let file = target.file().filter(|(repo, path)| {
                    self.doc_repos.contains(repo.as_str()) && circular_types::Document::is_markdown(path)
                });
                let allowed = target.issue().is_some_and(|i| self.issues.contains(i.as_str())) || file.is_some();
                if !allowed {
                    tracing::debug!(ws = %self.ws, "ignoring a join for a target outside the replica");
                    return Ok(());
                }
                let writer = match (target.issue(), file) {
                    (Some(issue), _) => self.live.can_write(&self.access, &self.caller.user, issue).await,
                    (None, Some((repo, _))) => self.live.can_write_file(&self.access, &self.caller.user, repo).await,
                    (None, None) => false,
                };
                let member = crate::live::Member {
                    stream: self.stream,
                    tx: self.tx.clone(),
                    user: self.caller.user.clone(),
                    writer,
                };
                if let Err(e) = self.live.join(&member, target, since, &self.access.github).await {
                    tracing::warn!(error = %e, ws = %self.ws, "joining a document failed");
                }
            }
            ClientFrame::DocOps { doc, epoch, ops } => {
                if let Err(e) = self.live.ops(self.stream, &doc, epoch, ops).await {
                    tracing::warn!(error = %e, %doc, "storing a document's ops failed");
                }
            }
            ClientFrame::DocPresence { doc, epoch, presence } => {
                self.live.presence(self.stream, &doc, epoch, presence).await;
            }
            ClientFrame::DocLeave { doc } => {
                if let Err(e) = self.live.leave(self.stream, &doc).await {
                    tracing::warn!(error = %e, %doc, "leaving a document failed");
                }
            }
        }
        Ok(())
    }

    /// Delivers `row` if it belongs to this stream's replica, with fill-ins first.
    async fn route(&mut self, row: &EventRow) -> Result<bool, Stop> {
        let Some(ty) = ObjectType::parse(&row.object_type) else {
            return Ok(false);
        };
        let deleted = row.op == "delete";
        let in_ws = row.workspace.as_deref() == Some(self.ws.as_str());
        let id = row.object_id.as_str();
        let payload = row.payload.as_ref();
        let str_at = |k: &str| payload.and_then(|p| p.get(k)?.as_str()).map(str::to_owned);
        let event = match ty {
            ObjectType::Session if deleted && id == self.caller.session.as_str() => {
                return Err(Stop::fatal(ApiError::new(
                    Code::SessionEnded,
                    "the session was signed out or revoked",
                )));
            }
            ObjectType::Workspace if id == self.ws.as_str() => {
                if deleted {
                    return Err(Stop::fatal(ApiError::new(
                        Code::NotFound,
                        "the workspace was deleted",
                    )));
                }
                let ws = typed::<Workspace>(row)?;
                let docs = ws.object().and_then(|o| o.spec.docs.as_ref()).filter(|d| d.enabled);
                let repos: HashSet<String> = docs.map(|d| d.repos.keys().map(|r| r.to_string()).collect()).unwrap_or_default();
                let added: Vec<_> = repos.difference(&self.doc_repos).map(|r| (ObjectType::Repo, r.clone())).collect();
                self.doc_repos = repos;
                self.fill(&added).await?;
                if let Some(o) = ws.object() {
                    self.reviews = o.spec.reviews.clone();
                    self.docs = o.spec.docs.clone();
                    let repos = self.reviews.iter().filter(|r| r.enabled).flat_map(|r| &r.repos);
                    let added: Vec<_> = repos.map(|r| (ObjectType::Repo, r.to_string())).collect();
                    self.fill(&added).await?;
                }
                AnyEvent::Workspace(ws)
            }
            ObjectType::Member if in_ws => {
                self.check_access().await?;
                if let Some(u) = str_at("user") {
                    self.fill(&[(ObjectType::User, u)]).await?;
                }
                AnyEvent::Member(typed::<Member>(row)?)
            }
            ObjectType::WriteJob if in_ws => AnyEvent::WriteJob(typed::<WriteJob>(row)?),
            ObjectType::Chart if in_ws => AnyEvent::Chart(typed::<Chart>(row)?),
            ObjectType::ProjectItem if in_ws => {
                if deleted {
                    if let Some(issue) = self.items.remove(id) {
                        self.issues.remove(&issue);
                        self.open.remove(&issue);
                        self.open_comments.retain(|_, i| *i != issue);
                    }
                } else if let Some(issue) = str_at("issue") {
                    self.items.insert(id.to_owned(), issue.clone());
                    self.issues.insert(issue.clone());
                    self.fill(&[(ObjectType::Issue, issue)]).await?;
                }
                AnyEvent::ProjectItem(typed::<ProjectItem>(row)?)
            }
            ObjectType::Issue if self.issues.contains(id) => {
                if let Some(p) = payload {
                    self.fill(&issue_refs(p)).await?;
                }
                if self.open.contains(id) {
                    AnyEvent::IssueFull(typed::<Issue>(row)?)
                } else {
                    AnyEvent::Issue(typed::<IssueHead>(row)?)
                }
            }
            ObjectType::Doc => {
                let target = payload.and_then(|p| p.get("target"));
                let issue = target.and_then(|t| t.get("issue")?.as_str());
                let repo = target.and_then(|t| t.get("repo")?.as_str());
                let ours = issue.is_some_and(|i| self.issues.contains(i)) || repo.is_some_and(|r| self.doc_repos.contains(r));
                if !ours {
                    return Ok(false);
                }
                AnyEvent::Doc(typed::<circular_types::live::Doc>(row)?)
            }
            ObjectType::Document => {
                if !str_at("repo").is_some_and(|r| self.doc_repos.contains(&r)) {
                    return Ok(false);
                }
                if let Some(u) = str_at("updated_by") {
                    self.fill(&[(ObjectType::User, u)]).await?;
                }
                AnyEvent::Document(typed::<circular_types::Document>(row)?)
            }
            ObjectType::Comment => {
                let on_open = if deleted {
                    self.open_comments.remove(id).is_some()
                } else {
                    let subject = payload.and_then(|p| {
                        let s = p.get("subject")?;
                        s.get("issue").or_else(|| s.get("pull"))?.as_str()
                    });
                    match subject {
                        Some(s) if self.open.contains(s) || self.open_pulls.contains(s) => {
                            self.open_comments.insert(id.to_owned(), s.to_owned());
                            true
                        }
                        _ => false,
                    }
                };
                if !on_open {
                    return Ok(false);
                }
                if let Some(a) = str_at("author") {
                    self.fill(&[(ObjectType::User, a)]).await?;
                }
                AnyEvent::Comment(typed::<Comment>(row)?)
            }
            ObjectType::PullRequest => {
                if deleted {
                    if !self.pulls.remove(id) {
                        return Ok(false);
                    }
                    self.open_pulls.remove(id);
                    self.open_comments.retain(|_, s| s != id);
                    self.open_pull_parts.retain(|_, p| p != id);
                    AnyEvent::PullRequest(typed::<PullHead>(row)?)
                } else {
                    let head = typed::<PullHead>(row)?;
                    let Some(o) = head.object() else {
                        return Ok(false);
                    };
                    let joins = self.reviews.as_ref().is_some_and(|r| r.includes(&o.spec, chrono::Utc::now()))
                        || self.docs.as_ref().is_some_and(|d| d.includes(&o.spec, chrono::Utc::now()))
                        || o.spec.closes.iter().any(|i| self.issues.contains(i.as_str()));
                    if !joins && !self.pulls.contains(id) {
                        return Ok(false);
                    }
                    self.pulls.insert(id.to_owned());
                    let refs = pull_refs(&o.spec);
                    self.fill(&refs).await?;
                    if self.open_pulls.contains(id) {
                        AnyEvent::PullRequestFull(typed::<PullRequest>(row)?)
                    } else {
                        AnyEvent::PullRequest(head)
                    }
                }
            }
            ObjectType::PullReview | ObjectType::ReviewThread | ObjectType::ReviewComment | ObjectType::PullRevision => {
                let open = if deleted {
                    self.open_pull_parts.remove(id).is_some()
                } else {
                    match str_at("pull") {
                        Some(pull) if self.open_pulls.contains(&pull) => {
                            self.open_pull_parts.insert(id.to_owned(), pull);
                            true
                        }
                        _ => false,
                    }
                };
                if !open {
                    return Ok(false);
                }
                for k in ["author", "resolved_by", "pushed_by"] {
                    if let Some(u) = str_at(k) {
                        self.fill(&[(ObjectType::User, u)]).await?;
                    }
                }
                match ty {
                    ObjectType::PullReview => AnyEvent::PullReview(typed::<PullReview>(row)?),
                    ObjectType::ReviewThread => AnyEvent::ReviewThread(typed::<ReviewThread>(row)?),
                    ObjectType::ReviewComment => AnyEvent::ReviewComment(typed::<ReviewComment>(row)?),
                    _ => AnyEvent::PullRevision(typed::<PullRevision>(row)?),
                }
            }
            ObjectType::PullViewer => {
                if deleted {
                    if !self.viewers.remove(id) {
                        return Ok(false);
                    }
                } else {
                    let mine = str_at("owner").as_deref() == Some(self.caller.user.as_str());
                    if !mine || !str_at("pull").is_some_and(|p| self.pulls.contains(&p)) {
                        return Ok(false);
                    }
                    self.viewers.insert(id.to_owned());
                }
                AnyEvent::PullViewer(typed::<circular_types::pull::PullViewer>(row)?)
            }
            ObjectType::Repo | ObjectType::User | ObjectType::Label | ObjectType::Milestone
                if self.known.contains(id) =>
            {
                if deleted {
                    self.known.remove(id);
                    self.sent.remove(id);
                } else {
                    self.sent.insert(id.to_owned());
                }
                match ty {
                    ObjectType::Repo => AnyEvent::Repo(typed::<Repo>(row)?),
                    ObjectType::User => {
                        let mut e = typed::<User>(row)?;
                        if let Event::Create { object, .. } | Event::Update { object, .. } = &mut e {
                            object.spec.classify(self.reviews.as_ref());
                        }
                        AnyEvent::User(e)
                    }
                    ObjectType::Label => AnyEvent::Label(typed::<Label>(row)?),
                    _ => AnyEvent::Milestone(typed::<Milestone>(row)?),
                }
            }
            _ => return Ok(false),
        };
        self.send(frame(&WatchFrame::Event { event })).await?;
        Ok(true)
    }

    /// Notes the comments on `subject`, an issue or pull request being opened, so their
    /// deletes are routed.
    async fn track_comments(&mut self, subject: &str) -> Result<(), Stop> {
        let comments: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM objects WHERE type = 'comment'
               AND (payload->'subject'->>'issue' = $1 OR payload->'subject'->>'pull' = $1)",
        )
        .bind(subject)
        .fetch_all(&self.inner.pool)
        .await?;
        for c in comments {
            self.open_comments.insert(c, subject.to_owned());
        }
        Ok(())
    }

    /// Sends each object in `refs` that this stream hasn't sent yet, at its current version.
    async fn fill(&mut self, refs: &[(ObjectType, String)]) -> Result<(), Stop> {
        for (ty, id) in refs {
            if self.sent.contains(id) {
                continue;
            }
            let mut conn = self.inner.pool.acquire().await?;
            let line = replica::line(&mut conn, *ty, id).await?;
            drop(conn);
            self.sent.insert(id.clone());
            if *ty != ObjectType::Issue {
                self.known.insert(id.clone());
            }
            if let Some(mut object) = line {
                if let SnapshotLine::User(u) = &mut object {
                    u.spec.classify(self.reviews.as_ref());
                }
                self.send(frame(&WatchFrame::Fill { object })).await?;
            }
        }
        Ok(())
    }

    /// Re-checks the caller's access to the workspace after a membership change (plan 03
    /// §6.6).
    async fn check_access(&self) -> Result<(), Stop> {
        if self.caller.server_admin {
            return Ok(());
        }
        let mut conn = self.inner.pool.acquire().await?;
        let member =
            crate::auth::members::member_of(&mut conn, &self.ws, &self.caller.user).await?;
        if member.is_none() {
            return Err(Stop::fatal(ApiError::new(
                Code::Forbidden,
                "you are no longer a member of this workspace",
            )));
        }
        Ok(())
    }
}

fn typed<T: Spec>(row: &EventRow) -> Result<Event<T>, ConvertError> {
    Event::<T>::try_from(row.clone())
}

/// The shared objects a pull request references, its repo included.
fn pull_refs(p: &PullHead) -> Vec<(ObjectType, String)> {
    let users = p.people().map(|u| (ObjectType::User, u.to_string()));
    let labels = p.labels.iter().map(|l| (ObjectType::Label, l.to_string()));
    let milestone = p.milestone.iter().map(|m| (ObjectType::Milestone, m.to_string()));
    std::iter::once((ObjectType::Repo, p.repo.to_string()))
        .chain(users)
        .chain(labels)
        .chain(milestone)
        .collect()
}

/// The shared objects an issue payload references, plus its repo.
fn issue_refs(p: &Value) -> Vec<(ObjectType, String)> {
    let mut out = Vec::new();
    let mut one = |ty, v: Option<&Value>| {
        if let Some(s) = v.and_then(Value::as_str) {
            out.push((ty, s.to_owned()));
        }
    };
    one(ObjectType::Repo, p.get("repo"));
    one(ObjectType::User, p.get("author"));
    one(ObjectType::Milestone, p.get("milestone"));
    for (ty, k) in [(ObjectType::User, "assignees"), (ObjectType::Label, "labels")] {
        for v in p.get(k).and_then(Value::as_array).into_iter().flatten() {
            if let Some(s) = v.as_str() {
                out.push((ty, s.to_owned()));
            }
        }
    }
    out
}
