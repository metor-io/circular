//! One open workspace, kept live (plan 07 §4.2): its [`Replica`], the [`Pending`] overlay
//! beside it, and the task that loads the snapshot and follows the watch.
//!
//! Only the current workspace is live (gap-fill 6). Switching drops the entity, and with it the
//! task and its socket.

use std::collections::HashMap;
use std::time::Duration;

use circular_client::{ChartEdit, Client, LiveDoc, Outbox, Pending, PendingId, Replica, WatchEvent};
use circular_types::api::{
    ClientFrame, CreateDocument, DeleteDocument, DocPull, DocumentChanged, MoveDocument, OpenDocPull, WatchFrame,
};
use circular_types::history::FieldEvent;
use circular_types::live::{Doc, Target};
use circular_types::schedule::{Change, Outcome, Shift};
use circular_types::pull::ReviewConfig;
use circular_types::{BulkPatch, Chart, ChartId, CreateChart, CreateIssue, DocsConfig, IssueId, PullId, IssuePatch, JobState, Object, RepoId, ScheduleRequest, UserId, WorkspaceId, WriteJobId, WriteResult};
use gpui::{AsyncApp, Context, Task, WeakEntity};
use metor_gpui::{StateTone, Toasts};

use crate::session::Session;

/// How long to wait before loading the snapshot again after a failure.
const RETRY: Duration = Duration::from_secs(5);

/// Where the live view stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// The first snapshot hasn't arrived.
    Loading,
    /// Caught up and following events.
    Live,
    /// The socket dropped; the watch is resuming.
    Reconnecting,
    /// The server no longer holds the events after this replica's version, so a fresh snapshot
    /// is loading. Pending edits are kept.
    Resyncing,
    /// The snapshot couldn't be loaded; it is retried.
    Failed(String),
}

/// The open workspace, as an entity. Views observe it.
pub struct WorkspaceState {
    pub id: WorkspaceId,
    pub me: UserId,
    pub client: Client,
    pub replica: Replica,
    pub pending: Pending,
    pub status: Status,
    /// How many open views read each issue's description, so closing one keeps it for the rest.
    viewers: HashMap<IssueId, usize>,
    /// How many open views show each pull request, so closing one keeps it open for the rest.
    pull_viewers: HashMap<PullId, usize>,
    /// Sends frames on the current watch, once it is up.
    outbox: Option<Outbox>,
    /// Live documents joined (plan 13), by [`Target::key`], and how many views hold each.
    live: HashMap<String, (LiveDoc, usize)>,
    /// Documents to save once everything typed has reached the server, by key.
    saves: Vec<String>,
    /// When each collaborator last typed in each document, which shows their name flag.
    typed: HashMap<(String, u16), chrono::DateTime<chrono::Utc>>,
    /// Review comments edited or deleted and not back from GitHub yet, shown at once.
    pub comment_edits: crate::review::thread::CommentEdits,
    /// GitHub refused the caller's token (`user_token_missing`): viewed marks and drafts can't
    /// be read or written until they sign in again (plan 17 §3.4).
    pub token_missing: bool,
    _feed: Task<()>,
}

impl WorkspaceState {
    /// Opens workspace `id` as user `me` and starts following it.
    pub fn new(client: Client, id: WorkspaceId, me: UserId, cx: &mut Context<Self>) -> Self {
        let feed = cx.spawn({
            let id = id.clone();
            let client = client.clone();
            async move |this, cx| Self::feed(this, client, id, cx).await
        });
        Self {
            id,
            me,
            client,
            replica: Replica::default(),
            pending: Pending::default(),
            status: Status::Loading,
            viewers: HashMap::new(),
            pull_viewers: HashMap::new(),
            outbox: None,
            live: HashMap::new(),
            saves: Vec::new(),
            typed: HashMap::new(),
            comment_edits: Default::default(),
            token_missing: false,
            _feed: feed,
        }
    }

    /// Loads a snapshot, follows the watch from its version, and starts over on a resync.
    /// Returns when the entity is dropped or the session ends.
    async fn feed(this: WeakEntity<Self>, client: Client, ws: WorkspaceId, cx: &mut AsyncApp) {
        loop {
            let lines = match client.snapshot(&ws).await {
                Ok(lines) => lines,
                Err(e) => {
                    if cx.update(|cx| Session::expire(&e, cx)) {
                        return;
                    }
                    let failed = this.update(cx, |w, cx| {
                        w.status = Status::Failed(e.to_string());
                        cx.notify();
                    });
                    if failed.is_err() {
                        return;
                    }
                    cx.background_executor().timer(RETRY).await;
                    continue;
                }
            };
            let replica = match Replica::load(lines) {
                Ok(r) => r,
                Err(e) => {
                    let _ = this.update(cx, |w, cx| {
                        w.status = Status::Failed(e.to_string());
                        cx.notify();
                    });
                    cx.background_executor().timer(RETRY).await;
                    continue;
                }
            };
            let since = replica.version;
            let alive = this.update(cx, |w, cx| {
                w.replica = replica;
                w.pending.settle(&w.replica);
                cx.notify();
            });
            if alive.is_err() {
                return;
            }
            let mut watch = client.watch(&ws, Some(since));
            let outbox = watch.outbox();
            let _ = this.update(cx, |w, _| w.connected(outbox));
            while let Some(event) = watch.next().await {
                let step = match event {
                    Ok(WatchEvent::Frame(frame)) => this.update(cx, |w, cx| w.frame(&frame, cx)),
                    Ok(WatchEvent::Reconnecting { .. }) => this.update(cx, |w, cx| {
                        w.status = Status::Reconnecting;
                        cx.notify();
                    }),
                    Ok(WatchEvent::Resync { .. }) => this.update(cx, |w, cx| {
                        w.status = Status::Resyncing;
                        cx.notify();
                    }),
                    Err(e) => {
                        if cx.update(|cx| Session::expire(&e, cx)) {
                            return;
                        }
                        this.update(cx, |w, cx| {
                            w.status = Status::Failed(e.to_string());
                            cx.notify();
                        })
                    }
                };
                if step.is_err() {
                    return;
                }
            }
            // The watch ended: a resync or a terminal error. Start over from a snapshot.
            if !matches!(
                this.update(cx, |w, _| w.status.clone()),
                Ok(Status::Resyncing)
            ) {
                cx.background_executor().timer(RETRY).await;
            }
        }
    }

    fn frame(&mut self, frame: &WatchFrame, cx: &mut Context<Self>) {
        if self.doc_frame(frame, cx) {
            return;
        }
        let changed = self.replica.apply(frame);
        let live = match frame {
            WatchFrame::CaughtUp { .. } => true,
            // Anything arriving after a reconnect means the socket is back.
            _ => self.status == Status::Reconnecting,
        };
        if live {
            self.status = Status::Live;
        }
        if changed {
            self.pending.settle(&self.replica);
            self.settle_comments();
        }
        if changed || live {
            cx.notify();
        }
    }

    /// The banner the status calls for, if any.
    pub fn banner(&self) -> Option<&'static str> {
        match self.status {
            Status::Reconnecting => Some("Reconnecting…"),
            Status::Resyncing => Some("Catching up…"),
            Status::Failed(_) => Some("Couldn't load the workspace. Retrying…"),
            Status::Loading | Status::Live => None,
        }
    }
}

impl WorkspaceState {
    /// Writes `patch` to `issue`, showing it at once through the overlay (plan 05 §7). A failure
    /// rolls the view back and says why in a toast.
    pub fn edit(&mut self, issue: &IssueId, patch: IssuePatch, cx: &mut Context<Self>) {
        let save = self.save(issue, patch, cx);
        cx.spawn(async move |_, cx| {
            if let Err(Some(e)) = save.await {
                cx.update(|cx| Toasts::push(StateTone::Failure, format!("Couldn't save: {e}"), cx));
            }
        })
        .detach();
    }

    /// Writes `patch` to `issue` through the overlay, like [`edit`](Self::edit), and answers
    /// with the failure for the caller to show. `Err(None)` means there was nothing to say:
    /// the issue is gone, or the session ended and the sign-in page says so.
    pub fn save(
        &mut self,
        issue: &IssueId,
        patch: IssuePatch,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), Option<circular_client::Error>>> {
        let Some(pending) = self.pending.apply(&self.replica, issue, patch.clone()) else {
            return Task::ready(Err(None));
        };
        cx.notify();
        let (client, ws, issue) = (self.client.clone(), self.id.clone(), issue.clone());
        cx.spawn(async move |this, cx| {
            let result = client.edit_issue(&ws, &issue, &patch).await;
            if let Err(e) = &result
                && cx.update(|cx| Session::expire(e, cx))
            {
                return Err(None);
            }
            let _ = this.update(cx, |w, cx| {
                w.pending.resolve(pending, result.as_ref());
                w.pending.settle(&w.replica);
                cx.notify();
            });
            result.map(drop).map_err(Some)
        })
    }

    /// Writes a drop's patches (plan 08 §8.5). All of them show at once; they are sent one at a
    /// time, in order, since each card is placed after the one before it. When one fails, it
    /// and every later one are rolled back, and earlier ones stay.
    pub fn move_cards(&mut self, moves: Vec<(IssueId, IssuePatch)>, cx: &mut Context<Self>) {
        let applied: Vec<(PendingId, IssueId, IssuePatch)> = moves
            .into_iter()
            .filter_map(|(issue, patch)| {
                let id = self.pending.apply(&self.replica, &issue, patch.clone())?;
                Some((id, issue, patch))
            })
            .collect();
        if applied.is_empty() {
            return;
        }
        cx.notify();
        let (client, ws) = (self.client.clone(), self.id.clone());
        cx.spawn(async move |this, cx| {
            for (n, (pending, issue, patch)) in applied.iter().enumerate() {
                let result = client.edit_issue(&ws, issue, patch).await;
                if let Err(e) = &result
                    && cx.update(|cx| Session::expire(e, cx))
                {
                    return;
                }
                let failed = result.as_ref().err().map(ToString::to_string);
                let _ = this.update(cx, |w, cx| {
                    w.pending.resolve(*pending, result.as_ref());
                    if let Some(e) = &failed {
                        for (later, ..) in &applied[n + 1..] {
                            w.pending.discard(*later);
                        }
                        let key = w.key_of(issue).unwrap_or_else(|| "the card".into());
                        Toasts::push(StateTone::Failure, format!("Couldn't move {key}: {e}"), cx);
                    }
                    w.pending.settle(&w.replica);
                    cx.notify();
                });
                if failed.is_some() {
                    return;
                }
            }
        })
        .detach();
    }

    /// An issue's key as people write it, `repo#123`.
    pub fn key_of(&self, issue: &IssueId) -> Option<String> {
        let head = self.replica.issues.get(issue)?;
        let repo = self.replica.repos.get(&head.spec.repo)?;
        Some(format!("{}#{}", repo.spec.name, head.spec.number))
    }

    /// Reads `issue`'s description, and its field history, for a view that shows them. The
    /// description stays in the replica, kept current by the watch, until [`forget`](Self::forget).
    pub fn load_issue(
        &mut self,
        issue: &IssueId,
        cx: &mut Context<Self>,
    ) -> Task<Result<Vec<FieldEvent>, circular_client::Error>> {
        *self.viewers.entry(issue.clone()).or_default() += 1;
        let (client, ws, issue) = (self.client.clone(), self.id.clone(), issue.clone());
        cx.spawn(async move |this, cx| {
            let full = client.issue(&ws, &issue).await;
            if let Err(e) = &full {
                cx.update(|cx| Session::expire(e, cx));
            }
            let full = full?;
            let _ = this.update(cx, |w, cx| {
                if w.replica.put_issue(full) {
                    cx.notify();
                }
            });
            client.history(&ws, &issue, None, Some(50)).await
        })
    }

    /// Drops what [`load_issue`](Self::load_issue) read, once no view shows `issue` any more.
    pub fn forget(&mut self, issue: &IssueId) {
        let Some(n) = self.viewers.get_mut(issue) else {
            return;
        };
        *n -= 1;
        if *n == 0 {
            self.viewers.remove(issue);
            self.replica.forget_body(issue);
        }
    }

    /// Creates an issue (plan 05 §5), shown at once as a draft row until GitHub has made it
    /// (D103). `Err(None)` means the session ended.
    pub fn create(
        &mut self,
        create: CreateIssue,
        cx: &mut Context<Self>,
    ) -> Task<Result<WriteResult, Option<circular_client::Error>>> {
        let draft = self.pending.draft(&self.replica, &create, &self.id, crate::platform::now());
        cx.notify();
        let (client, ws) = (self.client.clone(), self.id.clone());
        cx.spawn(async move |this, cx| {
            let result = client.create_issue(&ws, &create).await;
            let _ = this.update(cx, |w, cx| {
                w.pending.created(&draft, result.as_ref());
                w.pending.settle(&w.replica);
                cx.notify();
            });
            if let Err(e) = &result
                && cx.update(|cx| Session::expire(e, cx))
            {
                return Err(None);
            }
            result.map_err(Some)
        })
    }

    /// Writes `patch` to every issue in `issues`: one edit for one issue, otherwise a bulk job
    /// whose progress a toast follows from the replica's jobs (D92). The patch shows on every
    /// issue at once (D103) until the job has finished; by then the replica holds what it wrote,
    /// since the job's state arrives on the stream after its issues.
    pub fn edit_all(&mut self, mut issues: Vec<IssueId>, patch: IssuePatch, cx: &mut Context<Self>) {
        issues.retain(|i| !self.pending.is_draft(i));
        if let [issue] = issues.as_slice() {
            self.edit(issue, patch, cx);
            return;
        }
        if issues.is_empty() {
            return;
        }
        let shown: Vec<PendingId> = issues
            .iter()
            .filter_map(|i| self.pending.apply(&self.replica, i, patch.clone()))
            .collect();
        cx.notify();
        let n = issues.len();
        let (client, ws) = (self.client.clone(), self.id.clone());
        cx.spawn(async move |this, cx| {
            let job = match client.bulk_edit(&ws, &BulkPatch { issues, patch }).await {
                Ok(job) => job.id,
                Err(e) => {
                    let _ = this.update(cx, |w, cx| w.discard(&shown, cx));
                    if !cx.update(|cx| Session::expire(&e, cx)) {
                        cx.update(|cx| {
                            Toasts::push(StateTone::Failure, format!("Couldn't update {n} issues: {e}"), cx)
                        });
                    }
                    return;
                }
            };
            Self::follow(this.clone(), job, n, cx).await;
            let _ = this.update(cx, |w, cx| w.discard(&shown, cx));
        })
        .detach();
    }

    /// Writes a push (plan 10 §5.2): the change and every move show at once (D103), and one
    /// job writes them, which a toast follows. When the server's push differs from `moves`, it
    /// answers with its own, which the returned task gives back for the preview to show;
    /// nothing is written then.
    pub fn schedule(&mut self, change: Change, moves: Vec<Shift>, cx: &mut Context<Self>) -> Task<Option<Outcome>> {
        let shown = self.pending.schedule(&self.replica, &change, &moves);
        cx.notify();
        let n = moves.len() + 1;
        let (client, ws) = (self.client.clone(), self.id.clone());
        cx.spawn(async move |this, cx| {
            let request = ScheduleRequest { change, expect: moves };
            let job = match client.schedule(&ws, &request).await {
                Ok(job) => job.id,
                Err(e) => {
                    let _ = this.update(cx, |w, cx| w.discard(&shown, cx));
                    if let Some(outcome) = e.schedule_outcome() {
                        return Some(outcome);
                    }
                    if !cx.update(|cx| Session::expire(&e, cx)) {
                        cx.update(|cx| Toasts::push(StateTone::Failure, format!("Couldn't reschedule: {e}"), cx));
                    }
                    return None;
                }
            };
            Self::follow(this.clone(), job, n, cx).await;
            let _ = this.update(cx, |w, cx| w.discard(&shown, cx));
            None
        })
    }

    /// Every chart as it should show (plan 10 §3), by name.
    pub fn charts(&self) -> Vec<(ChartId, Chart)> {
        let mut charts: Vec<_> = self.pending.charts(&self.replica).into_iter().collect();
        charts.sort_by(|a, b| a.1.name.to_lowercase().cmp(&b.1.name.to_lowercase()).then(a.0.cmp(&b.0)));
        charts
    }

    /// Chart `id` as it should show, with its pending edits.
    pub fn chart(&self, id: &ChartId) -> Option<Chart> {
        self.pending.chart(&self.replica, id)
    }

    /// Creates a chart, which shows once the server answers: creating never waits on GitHub,
    /// so this is quick (plan 10 note 9). The task gives its id.
    pub fn create_chart(&mut self, name: String, rows: Vec<IssueId>, cx: &mut Context<Self>) -> Task<Option<ChartId>> {
        let (client, ws) = (self.client.clone(), self.id.clone());
        cx.spawn(async move |this, cx| {
            match client.create_chart(&ws, &CreateChart { name, rows }).await {
                Ok(chart) => {
                    let id = chart.id.clone();
                    let _ = this.update(cx, |w, cx| {
                        w.pending.chart_saved(&id, Ok(&chart));
                        cx.notify();
                    });
                    Some(id)
                }
                Err(e) => {
                    if !cx.update(|cx| Session::expire(&e, cx)) {
                        cx.update(|cx| Toasts::push(StateTone::Failure, format!("Couldn't create the chart: {e}"), cx));
                    }
                    None
                }
            }
        })
    }

    /// Shows `edit` on chart `id` at once (D103) and saves it. Edits made while a save is in
    /// flight go in the next one; a stale chart is replayed by the overlay.
    pub fn edit_chart(&mut self, id: &ChartId, edit: ChartEdit, cx: &mut Context<Self>) {
        if self.pending.edit_chart(&self.replica, id, edit).is_none() {
            return;
        }
        cx.notify();
        self.send_chart(id.clone(), cx);
    }

    fn send_chart(&mut self, id: ChartId, cx: &mut Context<Self>) {
        let Some(update) = self.pending.chart_request(&self.replica, &id) else {
            return;
        };
        let (client, ws) = (self.client.clone(), self.id.clone());
        cx.spawn(async move |this, cx| {
            let result = client.update_chart(&ws, &id, &update).await;
            if let Err(e) = &result
                && e.stale_chart().is_none()
                && !cx.update(|cx| Session::expire(e, cx))
            {
                cx.update(|cx| Toasts::push(StateTone::Failure, format!("Couldn't save the chart: {e}"), cx));
            }
            let _ = this.update(cx, |w, cx| {
                if w.pending.chart_saved(&id, result.as_ref()) {
                    w.send_chart(id, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Hides chart `id` at once and deletes it; a failure shows it again.
    pub fn delete_chart(&mut self, id: &ChartId, cx: &mut Context<Self>) {
        self.pending.delete_chart(id);
        cx.notify();
        let (client, ws, id) = (self.client.clone(), self.id.clone(), id.clone());
        cx.spawn(async move |this, cx| {
            let result = client.delete_chart(&ws, &id).await;
            if let Err(e) = &result
                && !cx.update(|cx| Session::expire(e, cx))
            {
                cx.update(|cx| Toasts::push(StateTone::Failure, format!("Couldn't delete the chart: {e}"), cx));
            }
            let _ = this.update(cx, |w, cx| {
                w.pending.chart_deleted(&id, result.as_ref().map(|_| ()));
                cx.notify();
            });
        })
        .detach();
    }

    /// Drops pending edits `ids` from the view.
    fn discard(&mut self, ids: &[PendingId], cx: &mut Context<Self>) {
        for id in ids {
            self.pending.discard(*id);
        }
        cx.notify();
    }

    /// Waits for job `id` to finish in the replica, then says how it went.
    async fn follow(this: WeakEntity<Self>, id: WriteJobId, n: usize, cx: &mut AsyncApp) {
        loop {
            cx.background_executor().timer(Duration::from_millis(250)).await;
            let state = this.update(cx, |w, _| {
                w.replica
                    .jobs
                    .get(&id)
                    .map(|j| (j.spec.state, j.spec.failures.len()))
            });
            let Ok(state) = state else { return };
            let (message, tone) = match state {
                Some((JobState::Done, 0)) => (format!("Updated {n} issues"), StateTone::Success),
                Some((JobState::Done | JobState::Failed, failed)) => (
                    format!("{failed} of {n} issues couldn't be updated"),
                    StateTone::Failure,
                ),
                Some((JobState::Canceled, _)) => (
                    format!("The update of {n} issues was canceled"),
                    StateTone::Cancelled,
                ),
                _ => continue,
            };
            cx.update(|cx| Toasts::push(tone, message, cx));
            return;
        }
    }
}

/// Live descriptions (plan 13): joined while a view shows one that has a session or edits it,
/// fed by the watch, and saved to GitHub only when asked (D129).
impl WorkspaceState {
    /// A new watch is up: every live description joins on it.
    fn connected(&mut self, outbox: Outbox) {
        for pull in self.pull_viewers.keys() {
            outbox.send(ClientFrame::OpenPull { pull: pull.clone() });
        }
        for (doc, _) in self.live.values() {
            outbox.send(doc.join());
        }
        self.outbox = Some(outbox);
    }

    /// Feeds a document frame to its description. Returns whether it was one.
    fn doc_frame(&mut self, frame: &WatchFrame, cx: &mut Context<Self>) -> bool {
        if !matches!(
            frame,
            WatchFrame::DocState { .. }
                | WatchFrame::DocOps { .. }
                | WatchFrame::DocAck { .. }
                | WatchFrame::DocPresence { .. }
                | WatchFrame::DocClosed { .. }
        ) {
            return false;
        }
        let Some((key, (doc, _))) = self.live.iter_mut().find(|(_, (d, _))| d.concerns(frame)) else {
            return true;
        };
        let key = key.clone();
        let target = doc.target.clone();
        if let WatchFrame::DocOps { ops, .. } = frame {
            let now = crate::platform::now();
            for op in ops {
                self.typed.insert((key.clone(), op.id().replica), now);
            }
        }
        let applied = doc.apply(frame);
        if applied.diverged {
            doc.diverged();
        }
        if let Some(outbox) = &self.outbox {
            if applied.rejoin || applied.diverged {
                outbox.send(doc.join());
            }
            while let Some(f) = doc.outgoing() {
                outbox.send(f);
            }
        }
        if let WatchFrame::DocClosed { reason, .. } = frame
            && let Some(why) = closed_reason(*reason)
        {
            Toasts::push(StateTone::Failure, why, cx);
        }
        self.keep_offline(&target);
        if self.saves.contains(&key) && doc_settled(&self.live, &key) {
            self.saves.retain(|k| *k != key);
            self.save_doc(&target, cx);
        }
        cx.notify();
        true
    }

    /// The live document of `target`, if joined.
    pub fn live_doc(&self, target: &Target) -> Option<&LiveDoc> {
        self.live.get(&target.key()).map(|(d, _)| d)
    }

    /// The `doc` object of `target`, if the replica has one.
    pub fn doc_of(&self, target: &Target) -> Option<&Object<Doc>> {
        let key = target.key();
        self.replica.docs.values().find(|d| d.spec.doc_key == key)
    }

    /// Joins `target`'s document for a view, starting from the text it shows now.
    pub fn join_doc(&mut self, target: &Target, text: &str) {
        let key = target.key();
        if let Some((_, n)) = self.live.get_mut(&key) {
            *n += 1;
            return;
        }
        let kept = crate::platform::load(crate::platform::Store::Local, &self.offline_key(target))
            .and_then(|json| serde_json::from_str::<(String, String)>(&json).ok());
        let doc = match kept {
            Some((base, kept)) => LiveDoc::restore(target.clone(), &base, &kept),
            None => LiveDoc::new(target.clone(), text),
        };
        if let Some(outbox) = &self.outbox {
            outbox.send(doc.join());
        }
        self.live.insert(key, (doc, 1));
    }

    /// A view lets go of `target`'s document; the last one leaves it.
    pub fn leave_doc(&mut self, target: &Target) {
        let key = target.key();
        let Some((doc, n)) = self.live.get_mut(&key) else {
            return;
        };
        *n -= 1;
        if *n > 0 {
            return;
        }
        // What wasn't sent yet goes first, so nothing typed is lost.
        if let Some(outbox) = &self.outbox {
            while let Some(f) = doc.outgoing() {
                outbox.send(f);
            }
            if let Some(f) = doc.leave() {
                outbox.send(f);
            }
        }
        self.live.remove(&key);
        self.saves.retain(|k| *k != key);
    }

    /// Applies the editor's edits to `target`'s document and sends them.
    pub fn live_edit(&mut self, target: &Target, edits: &[(std::ops::Range<usize>, &str)], cx: &mut Context<Self>) {
        let Some((doc, _)) = self.live.get_mut(&target.key()) else {
            return;
        };
        let now = u64::try_from(crate::platform::now().timestamp_millis()).unwrap_or_default();
        doc.edit(edits, now);
        if let Some(outbox) = &self.outbox {
            while let Some(f) = doc.outgoing() {
                outbox.send(f);
            }
        }
        self.keep_offline(target);
        cx.notify();
    }

    /// Undoes (or with `redo`, redoes) this client's latest step in `target`'s document.
    /// Returns whether there was one.
    pub fn live_undo(&mut self, target: &Target, redo: bool, cx: &mut Context<Self>) -> bool {
        let Some((doc, _)) = self.live.get_mut(&target.key()) else {
            return false;
        };
        let done = match redo {
            true => doc.redo(),
            false => doc.undo(),
        };
        if done.is_none() {
            return false;
        }
        if let Some(outbox) = &self.outbox {
            while let Some(f) = doc.outgoing() {
                outbox.send(f);
            }
        }
        self.keep_offline(target);
        cx.notify();
        true
    }

    /// Where this browser keeps `target`'s unsent text (plan 13 §9). An issue's key is its
    /// id, as it was before files were live.
    fn offline_key(&self, target: &Target) -> String {
        match target {
            Target::IssueBody { issue } => format!("circular.draft.{}.{issue}", self.id),
            other => format!("circular.draft.{}.{}", self.id, other.key()),
        }
    }

    /// Keeps what the server doesn't have of `target`'s document in the browser's storage, so
    /// closing the tab while offline loses nothing, and forgets it once the server has it all.
    fn keep_offline(&self, target: &Target) {
        let Some((doc, _)) = self.live.get(&target.key()) else {
            return;
        };
        let key = self.offline_key(target);
        match doc.unsent() {
            Some(kept) => {
                let json = serde_json::to_string(&kept).unwrap_or_default();
                crate::platform::save(crate::platform::Store::Local, &key, &json);
            }
            None => crate::platform::remove(crate::platform::Store::Local, &key),
        }
    }

    /// Whether this browser kept text for `target` that never reached the server.
    pub fn has_offline_draft(&self, target: &Target) -> bool {
        crate::platform::load(crate::platform::Store::Local, &self.offline_key(target)).is_some()
    }

    /// When `replica` last typed in `target`'s document, as this client heard it.
    pub fn typed_at(&self, target: &Target, replica: u16) -> Option<chrono::DateTime<chrono::Utc>> {
        self.typed.get(&(target.key(), replica)).copied()
    }

    /// Shares this client's selection in `target`'s document, from `tail` to the caret at
    /// `head`, or that it left the editor.
    pub fn live_presence(&mut self, target: &Target, focused: bool, tail: usize, head: usize) {
        let Some((doc, _)) = self.live.get_mut(&target.key()) else {
            return;
        };
        if let (Some(outbox), Some(f)) = (&self.outbox, doc.presence_frame(focused, tail, head)) {
            outbox.send(f);
        }
    }

    /// Ends the current undo step in `target`'s document.
    pub fn live_break(&mut self, target: &Target) {
        if let Some((doc, _)) = self.live.get_mut(&target.key()) {
            doc.break_group();
        }
    }

    /// Saves `target`'s draft to GitHub as this user (plan 13 §7.2), once the server has all
    /// of it: a description through sync, a file as a commit on its pull request's branch (D179).
    /// The pill shows the save in flight; a failure is also a toast.
    pub fn save_doc(&mut self, target: &Target, cx: &mut Context<Self>) {
        let key = target.key();
        let Some((doc, _)) = self.live.get(&key) else {
            return;
        };
        let (Some(id), Some(req)) = (doc.doc.clone(), doc.save_request()) else {
            if !self.saves.contains(&key) {
                self.saves.push(key);
            }
            return;
        };
        let what = match target {
            Target::IssueBody { .. } => "the description",
            Target::RepoFile { .. } => "the document",
        };
        let (client, ws) = (self.client.clone(), self.id.clone());
        cx.spawn(async move |_, cx| {
            let Err(e) = client.save_doc(&ws, &id, &req).await else {
                return;
            };
            if cx.update(|cx| Session::expire(&e, cx)) {
                return;
            }
            let message = match e.is(circular_types::codes::Code::DocChanged) {
                true => "Merged changes from GitHub: check and save again".to_owned(),
                false => format!("Couldn't save {what}: {e}"),
            };
            cx.update(|cx| Toasts::push(StateTone::Failure, message, cx));
        })
        .detach();
    }
}

/// What to tell the user when the server stops a description for them, if anything.
fn closed_reason(reason: circular_types::live::DocClose) -> Option<&'static str> {
    use circular_types::live::DocClose;
    match reason {
        DocClose::TooLarge => Some("The description is too long for GitHub; the last edit wasn't kept"),
        DocClose::Forbidden => Some("You can't edit this description on GitHub"),
        DocClose::Ended | DocClose::Snapshot | DocClose::Diverged => None,
    }
}

/// Whether the document under `key` has reached the server whole.
fn doc_settled(live: &HashMap<String, (LiveDoc, usize)>, key: &str) -> bool {
    live.get(key).is_some_and(|(d, _)| d.settled())
}

/// Documents (plan 14): the workspace's docs settings and the commands that commit on a
/// document's review branch (D140).
impl WorkspaceState {
    /// The docs settings, while documents are on.
    pub fn docs(&self) -> Option<&DocsConfig> {
        self.replica.workspace.as_ref()?.spec.docs.as_ref().filter(|d| d.enabled)
    }

    /// Runs a document command, answering its result, or `None` after a toast saying why it
    /// failed.
    fn doc_command<T: 'static, F>(&self, what: &'static str, run: F, cx: &mut Context<Self>) -> Task<Option<T>>
    where
        F: AsyncFnOnce(Client, WorkspaceId) -> Result<T, circular_client::Error> + 'static,
    {
        let (client, ws) = (self.client.clone(), self.id.clone());
        cx.spawn(async move |_, cx| match run(client, ws).await {
            Ok(changed) => Some(changed),
            Err(e) => {
                if !cx.update(|cx| Session::expire(&e, cx)) {
                    let message = format!("Couldn't {what}: {e}");
                    cx.update(|cx| Toasts::push(StateTone::Failure, message, cx));
                }
                None
            }
        })
    }

    /// Opens the pull request `path` of `repo` is edited in, titled `title`, or answers the
    /// one Circular already opened for it (D179).
    pub fn open_doc_pull(&self, repo: RepoId, path: String, title: String, cx: &mut Context<Self>) -> Task<Option<DocPull>> {
        let req = OpenDocPull { repo, path, title };
        self.doc_command("open a pull request", async move |c, ws| c.open_doc_pull(&ws, &req).await, cx)
    }

    /// Creates a document titled `title` in `folder` of `repo`.
    pub fn create_document(&self, repo: RepoId, folder: String, title: String, cx: &mut Context<Self>) -> Task<Option<DocumentChanged>> {
        let req = CreateDocument { repo, folder, title };
        self.doc_command("create the document", async move |c, ws| c.create_document(&ws, &req).await, cx)
    }

    /// Moves or renames the document at `from` to `to`.
    pub fn move_document(&self, repo: RepoId, from: String, to: String, cx: &mut Context<Self>) -> Task<Option<DocumentChanged>> {
        let req = MoveDocument { repo, from, to };
        self.doc_command("move the document", async move |c, ws| c.move_document(&ws, &req).await, cx)
    }

    /// Deletes the document at `path`.
    pub fn delete_document(&self, repo: RepoId, path: String, cx: &mut Context<Self>) -> Task<Option<DocumentChanged>> {
        let req = DeleteDocument { repo, path };
        self.doc_command("delete the document", async move |c, ws| c.delete_document(&ws, &req).await, cx)
    }
}

impl WorkspaceState {
    /// Changes the docs settings: turns documents on or off, or pins and unpins folders.
    pub fn set_docs(&self, docs: DocsConfig, cx: &mut Context<Self>) {
        let (client, ws) = (self.client.clone(), self.id.clone());
        let update = circular_types::api::UpdateWorkspace { docs: Some(docs), ..Default::default() };
        cx.spawn(async move |_, cx| {
            let Err(e) = client.update_workspace(&ws, &update).await else {
                return;
            };
            if !cx.update(|cx| Session::expire(&e, cx)) {
                let message = format!("Couldn't change the docs settings: {e}");
                cx.update(|cx| Toasts::push(StateTone::Failure, message, cx));
            }
        })
        .detach();
    }
}

/// Pull requests (plan 16, plan 17): the review settings, and pull requests open in a view.
impl WorkspaceState {
    /// The workspace's review settings, while review is on.
    pub fn reviews(&self) -> Option<&ReviewConfig> {
        self.replica.workspace.as_ref()?.spec.reviews.as_ref().filter(|r| r.enabled)
    }

    /// Opens `pull` for a view: the watch delivers its reviews, threads, revisions and
    /// conversation from now on, and its detail is read at once. The task answers when the
    /// detail is in the replica.
    pub fn open_pull(&mut self, pull: &PullId, cx: &mut Context<Self>) -> Task<Result<(), circular_client::Error>> {
        let n = self.pull_viewers.entry(pull.clone()).or_default();
        *n += 1;
        if *n == 1
            && let Some(outbox) = &self.outbox
        {
            outbox.send(ClientFrame::OpenPull { pull: pull.clone() });
        }
        // The viewer comes with the watch too, but only this read says the token is gone.
        if *self.pull_viewers.get(pull).unwrap_or(&0) == 1 {
            self.read_viewer(pull, cx);
        }
        let (client, ws, pull) = (self.client.clone(), self.id.clone(), pull.clone());
        cx.spawn(async move |this, cx| {
            let detail = client.pull_detail(&ws, &pull).await;
            if let Err(e) = &detail {
                cx.update(|cx| Session::expire(e, cx));
            }
            let detail = detail?;
            let _ = this.update(cx, |w, cx| {
                // A view that closed while the read was out has nothing to show it to.
                if w.pull_viewers.contains_key(&pull) && w.replica.put_pull_detail(detail) {
                    cx.notify();
                }
            });
            Ok(())
        })
    }

    /// Closes what [`open_pull`](Self::open_pull) opened, once no view shows `pull` any more.
    pub fn close_pull(&mut self, pull: &PullId) {
        let Some(n) = self.pull_viewers.get_mut(pull) else {
            return;
        };
        *n -= 1;
        if *n > 0 {
            return;
        }
        self.pull_viewers.remove(pull);
        if let Some(outbox) = &self.outbox {
            outbox.send(ClientFrame::ClosePull { pull: pull.clone() });
        }
        self.replica.forget_pull(pull);
    }

    /// Whether a view has `pull` open.
    pub fn is_pull_open(&self, pull: &PullId) -> bool {
        self.pull_viewers.contains_key(pull)
    }

    /// Posts a conversation comment on `pull` (D163). It joins the replica once GitHub has
    /// it; the caller shows it as sending until then.
    pub fn comment_on_pull(
        &mut self,
        pull: &PullId,
        body: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), Option<circular_client::Error>>> {
        let (client, ws, pull) = (self.client.clone(), self.id.clone(), pull.clone());
        cx.spawn(async move |this, cx| {
            let result = client.add_pull_comment(&ws, &pull, &body).await;
            if let Err(e) = &result
                && cx.update(|cx| Session::expire(e, cx))
            {
                return Err(None);
            }
            let comment = result.map_err(Some)?;
            let _ = this.update(cx, |w, cx| {
                if w.replica.put_comments([comment]) {
                    cx.notify();
                }
            });
            Ok(())
        })
    }
}

/// What a review write's failure leaves to say: nothing when the session ended or the token
/// is gone (a banner says that), otherwise the error.
pub type PullWrite = Task<Result<circular_types::PullWriteResult, Option<circular_client::Error>>>;

/// Review writes (plan 17 §8): each shows at once through the overlay, lands in the replica
/// with what GitHub answered, and rolls back on failure.
impl WorkspaceState {
    /// The caller's state on `pull` with pending writes applied: viewed marks and drafts.
    pub fn viewer(&self, pull: &PullId) -> Option<circular_types::pull::PullViewer> {
        self.pending.viewer(&self.replica, pull)
    }

    /// Reads the caller's viewer of `pull` from GitHub. Without a working token it notes so,
    /// for the sign-in banner, rather than ending the session.
    pub fn read_viewer(&mut self, pull: &PullId, cx: &mut Context<Self>) {
        let (client, ws, pull) = (self.client.clone(), self.id.clone(), pull.clone());
        cx.spawn(async move |this, cx| {
            let result = client.pull_viewer(&ws, &pull).await;
            let _ = this.update(cx, |w, cx| {
                match result {
                    Ok(v) => {
                        w.token_missing = false;
                        if w.replica.put_viewer(v) {
                            w.pending.settle(&w.replica);
                        }
                    }
                    Err(e) if e.is(circular_types::codes::Code::UserTokenMissing) => w.token_missing = true,
                    Err(_) => return,
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Notes what a failed review write says about the session: `None` when there is
    /// nothing more to say, as when the token is gone and the banner shows.
    fn pull_failure(&mut self, e: circular_client::Error, cx: &mut Context<Self>) -> Option<circular_client::Error> {
        if e.is(circular_types::codes::Code::UserTokenMissing) {
            self.token_missing = true;
            return Some(e);
        }
        if Session::expire(&e, cx) {
            return None;
        }
        Some(e)
    }

    /// Sends `edit` to `pull`, showing it at once (D103). The answer lands in the replica; a
    /// failure rolls the overlay back and is answered for the caller to show.
    pub fn pull_write(&mut self, pull: &PullId, edit: circular_client::PullEdit, cx: &mut Context<Self>) -> PullWrite {
        let now = crate::platform::now();
        let Some(pending) = self.pending.apply_pull(&self.replica, pull, edit.clone(), &self.me, now) else {
            return Task::ready(Err(None));
        };
        cx.notify();
        let (client, ws, pull) = (self.client.clone(), self.id.clone(), pull.clone());
        cx.spawn(async move |this, cx| {
            let result = client.pull_edit(&ws, &pull, &edit).await;
            this.update(cx, |w, cx| {
                w.pending.resolve_pull(pending, result.as_ref());
                let out = match result {
                    Ok(r) => {
                        w.token_missing = false;
                        w.replica.put_pull_write(r.clone());
                        Ok(r)
                    }
                    Err(e) => Err(w.pull_failure(e, cx)),
                };
                w.pending.settle(&w.replica);
                cx.notify();
                out
            })
            .unwrap_or(Err(None))
        })
    }

    /// [`pull_write`](Self::pull_write), with a failure said in a toast: "Couldn't {what}: …".
    pub fn pull_edit(&mut self, pull: &PullId, edit: circular_client::PullEdit, what: &'static str, cx: &mut Context<Self>) {
        let task = self.pull_write(pull, edit, cx);
        cx.spawn(async move |_, cx| {
            if let Err(Some(e)) = task.await {
                cx.update(|cx| Toasts::push(StateTone::Failure, format!("Couldn't {what}: {e}"), cx));
            }
        })
        .detach();
    }

    /// Replaces the text of the caller's review comment `comment`, a draft's or a posted
    /// one's. The new text shows at once; a failure puts the old one back.
    pub fn edit_review_comment(&mut self, pull: &PullId, comment: &str, body: String, cx: &mut Context<Self>) -> PullWrite {
        self.comment_edits.edited.insert(comment.to_owned(), body.clone());
        cx.notify();
        let (client, ws, pull, id) = (self.client.clone(), self.id.clone(), pull.clone(), comment.to_owned());
        cx.spawn(async move |this, cx| {
            let result = client.edit_review_comment(&ws, &pull, &id.clone().into(), &body).await;
            this.update(cx, |w, cx| {
                // GitHub's answer holds the text now, as it holds it.
                w.comment_edits.edited.remove(&id);
                let out = match result {
                    Ok(r) => {
                        w.replica.put_pull_write(r.clone());
                        Ok(r)
                    }
                    Err(e) => Err(w.pull_failure(e, cx)),
                };
                w.pending.settle(&w.replica);
                cx.notify();
                out
            })
            .unwrap_or(Err(None))
        })
    }

    /// Deletes the caller's review comment `comment`, a draft or a posted one. It goes at
    /// once; a failure brings it back.
    pub fn delete_review_comment(&mut self, pull: &PullId, comment: &str, cx: &mut Context<Self>) -> PullWrite {
        self.comment_edits.deleted.insert(comment.to_owned());
        cx.notify();
        let (client, ws, pull, id) = (self.client.clone(), self.id.clone(), pull.clone(), comment.to_owned());
        cx.spawn(async move |this, cx| {
            let result = client.delete_review_comment(&ws, &pull, &id.clone().into()).await;
            this.update(cx, |w, cx| {
                let out = match result {
                    Ok(r) => {
                        w.replica.put_pull_write(r.clone());
                        Ok(r)
                    }
                    Err(e) => {
                        w.comment_edits.deleted.remove(&id);
                        Err(w.pull_failure(e, cx))
                    }
                };
                w.settle_comments();
                w.pending.settle(&w.replica);
                cx.notify();
                out
            })
            .unwrap_or(Err(None))
        })
    }

    /// Forgets deletions the replica has caught up with: the comment is gone from it and
    /// from the caller's drafts.
    fn settle_comments(&mut self) {
        if self.comment_edits.deleted.is_empty() {
            return;
        }
        let drafts: std::collections::HashSet<String> = self
            .replica
            .viewers
            .values()
            .filter_map(|v| v.spec.pending.as_ref())
            .flat_map(|p| p.threads.iter().map(|t| t.id.clone()).chain(p.replies.iter().map(|r| r.id.clone())))
            .collect();
        let replica = &self.replica;
        self.comment_edits
            .deleted
            .retain(|id| drafts.contains(id) || replica.review_comments.contains_key(&id.clone().into()));
    }
}
