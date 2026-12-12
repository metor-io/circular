//! One open workspace, kept live (plan 07 §4.2): its [`Replica`], the [`Pending`] overlay
//! beside it, and the task that loads the snapshot and follows the watch.
//!
//! Only the current workspace is live (gap-fill 6). Switching drops the entity, and with it the
//! task and its socket.

use std::time::Duration;

use circular_client::{Client, Pending, Replica, WatchEvent};
use circular_types::api::WatchFrame;
use circular_types::{UserId, WorkspaceId};
use gpui::{AsyncApp, Context, Task, WeakEntity};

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
    pub replica: Replica,
    pub pending: Pending,
    pub status: Status,
    _feed: Task<()>,
}

impl WorkspaceState {
    /// Opens workspace `id` as user `me` and starts following it.
    pub fn new(client: Client, id: WorkspaceId, me: UserId, cx: &mut Context<Self>) -> Self {
        let feed = cx.spawn({
            let id = id.clone();
            async move |this, cx| Self::feed(this, client, id, cx).await
        });
        Self {
            id,
            me,
            replica: Replica::default(),
            pending: Pending::default(),
            status: Status::Loading,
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
