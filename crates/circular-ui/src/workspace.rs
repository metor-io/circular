//! One open workspace, kept live (plan 07 §4.2): its [`Replica`], the [`Pending`] overlay
//! beside it, and the task that loads the snapshot and follows the watch.
//!
//! Only the current workspace is live (gap-fill 6). Switching drops the entity, and with it the
//! task and its socket.

use std::collections::HashMap;
use std::time::Duration;

use circular_client::{Client, Pending, PendingId, Replica, WatchEvent};
use circular_types::api::WatchFrame;
use circular_types::history::FieldEvent;
use circular_types::schedule::{Change, Outcome, Shift};
use circular_types::{BulkPatch, CreateIssue, IssueId, IssuePatch, JobState, ScheduleRequest, UserId, WorkspaceId, WriteJobId, WriteResult};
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
