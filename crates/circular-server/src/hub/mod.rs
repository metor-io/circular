//! The watch hub (plan 04 §5): delivers committed events to workspace streams in seq order,
//! gap-free. Adapted from metor-ci (D32).
//!
//! `horizon` decides which seqs are final, `listener` broadcasts them, and `stream` backfills
//! from the table, follows the broadcast, and routes each event to its workspace.

mod horizon;
mod listener;
mod stream;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::Duration;

use circular_types::WorkspaceId;
use circular_types::api::{ApiError, ClientFrame, HEARTBEAT_SECS};
use circular_types::codes::Code;
use sqlx::PgPool;
use tokio::sync::{Notify, broadcast, mpsc, watch};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::auth::Principal;
use crate::db::convert::EventRow;
use crate::error::{Result, ServerError};

/// The hub's SQL.
mod sql {
    /// Horizon statement A: the sequence's last value.
    pub const HORIZON_SEQ: &str = "SELECT coalesce(pg_sequence_last_value('circular_version_seq'), 0)";
    /// Horizon statement B: a freshly assigned xid and the snapshot's xmin.
    pub const HORIZON_PROBE: &str = "SELECT pg_current_xact_id()::text::bigint, \
         pg_snapshot_xmin(pg_current_snapshot())::text::bigint";
    /// The snapshot's xmin, allocating no xid.
    pub const HORIZON_XMIN: &str = "SELECT pg_snapshot_xmin(pg_current_snapshot())::text::bigint";
    pub const EVENTS_MAX_SEQ: &str = "SELECT coalesce(max(seq), 0) FROM events";
    pub const EVENTS_RANGE: &str = "SELECT seq, object_type::text AS object_type, object_id, workspace, op, payload, created_at \
         FROM events WHERE seq > $1 AND seq <= $2 ORDER BY seq ASC LIMIT $3";
    pub const WATERMARK: &str = "SELECT pruned_through FROM event_watermark";
}

/// The `LISTEN`/`NOTIFY` channel for object events, which `Tx::commit` notifies.
pub const EVENTS_CHANNEL: &str = "circular_events";

/// What a stream hands to the WebSocket pump.
#[derive(Debug, Clone, PartialEq)]
pub enum Out {
    /// A serialized frame.
    Text(String),
    /// Close with this code and reason; nothing follows.
    Close(u16, String),
}

/// The hub's shared state.
pub(crate) struct Inner {
    tx: broadcast::Sender<Arc<EventRow>>,
    /// Stored before a batch is broadcast: every event `<= head` is final.
    head: AtomicI64,
    /// Stored after a batch is broadcast: every event `<= sent` is in every receiver.
    sent: AtomicI64,
    ready: watch::Sender<bool>,
    listener_ok: AtomicBool,
    stalled: AtomicBool,
    wake: Notify,
    /// Cancelled when the server shuts down; streams then close with 1001.
    shutdown: CancellationToken,
    pool: PgPool,
}

impl Inner {
    fn head(&self) -> i64 {
        self.head.load(Ordering::Acquire)
    }

    async fn watermark(&self) -> Result<i64> {
        Ok(sqlx::query_scalar(sql::WATERMARK)
            .fetch_one(&self.pool)
            .await?)
    }
}

/// Handle to the hub, shared by handlers.
#[derive(Clone)]
pub struct Hub {
    inner: Arc<Inner>,
    heartbeat: Duration,
    /// Live documents, whose frames ride the same streams (plan 13 §3.2).
    live: crate::live::Live,
}

impl std::fmt::Debug for Hub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hub")
            .field("head", &self.head())
            .field("listener_ok", &self.listener_ok())
            .finish_non_exhaustive()
    }
}

/// A running workspace stream: frames for the client, ending with [`Out::Close`], and a sender
/// for the client's own frames.
pub struct Stream {
    pub out: mpsc::Receiver<Out>,
    pub control: mpsc::Sender<ClientFrame>,
}

impl Hub {
    /// A hub over `pool`. It delivers nothing until [`Hub::start`].
    pub fn new(pool: PgPool) -> Self {
        let (tx, _) = broadcast::channel(1024);
        Self {
            inner: Arc::new(Inner {
                tx,
                head: AtomicI64::new(0),
                sent: AtomicI64::new(0),
                ready: watch::channel(false).0,
                listener_ok: AtomicBool::new(false),
                stalled: AtomicBool::new(false),
                wake: Notify::new(),
                shutdown: CancellationToken::new(),
                pool: pool.clone(),
            }),
            heartbeat: Duration::from_secs(HEARTBEAT_SECS),
            live: crate::live::Live::new(pool.clone(), crate::live::LiveConfig::default()),
        }
    }

    /// Replaces live documents, to give them other timings.
    #[must_use]
    pub fn with_live(mut self, live: crate::live::Live) -> Self {
        self.live = live;
        self
    }

    /// Live documents.
    pub fn live(&self) -> &crate::live::Live {
        &self.live
    }

    /// Overrides the idle heartbeat interval, for tests.
    #[must_use]
    pub fn with_heartbeat(mut self, every: Duration) -> Self {
        self.heartbeat = every;
        self
    }

    /// Starts the listener and delivery loop on `tracker`; both stop when `shutdown` fires.
    pub fn start(&self, shutdown: CancellationToken, tracker: &TaskTracker) {
        let streams = self.inner.shutdown.clone();
        let stop = shutdown.clone();
        tracker.spawn(async move {
            stop.cancelled().await;
            streams.cancel();
        });
        listener::start(self.inner.clone(), shutdown, tracker);
    }

    /// Every event with `seq <= head()` is final: the snapshot's version and a safe resume
    /// point.
    pub fn head(&self) -> i64 {
        self.inner.head()
    }

    /// Waits until the delivery loop has set the first head, up to 10 s.
    pub async fn ready(&self) -> Result<()> {
        let mut ready = self.inner.ready.subscribe();
        match tokio::time::timeout(Duration::from_secs(10), ready.wait_for(|r| *r)).await {
            Ok(Ok(_)) => Ok(()),
            _ => Err(ServerError::api(Code::Unavailable, "the watch hub is starting")),
        }
    }

    pub fn listener_ok(&self) -> bool {
        self.inner.listener_ok.load(Ordering::Acquire)
    }

    /// Whether a long transaction is holding delivery back.
    pub fn stalled(&self) -> bool {
        self.inner.stalled.load(Ordering::Acquire)
    }

    /// Starts a stream of workspace `ws` for `caller`, resuming after `since` (or live from the
    /// head). A `since` older than the kept events fails with `resync_required` here, so the
    /// handler can answer before upgrading.
    pub async fn subscribe(
        &self,
        ws: WorkspaceId,
        caller: Principal,
        since: Option<i64>,
        access: crate::live::Access,
    ) -> Result<Stream> {
        stream::start(self.inner.clone(), (self.live.clone(), access), self.heartbeat, ws, caller, since).await
    }
}

/// `resync_required` for a watermark of `pruned_through`.
pub(crate) fn resync_error(pruned_through: i64) -> ServerError {
    ServerError::Api {
        code: Code::ResyncRequired,
        message: format!("events up to {pruned_through} were pruned; reload the snapshot"),
        details: serde_json::json!({ "oldest_seq": pruned_through + 1 }),
    }
}

fn frame(f: &circular_types::api::WatchFrame) -> Out {
    Out::Text(serde_json::to_string(f).unwrap_or_default())
}

fn error_frame(e: ApiError) -> Out {
    frame(&circular_types::api::WatchFrame::Error { error: e })
}
