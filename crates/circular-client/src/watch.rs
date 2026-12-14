//! [`Watch`]: a workspace's event stream, resumed across reconnects (plan 04 §5.2, §7).

use std::collections::{BTreeMap, BTreeSet};
use std::pin::pin;
use std::time::Duration;

use circular_types::api::{CLIENT_SILENCE_SECS, CLOSE_RESYNC, ClientFrame, MAX_OPEN, WatchFrame};
use circular_types::codes::Code;
use circular_types::{DocId, IssueId, PullId, WorkspaceId};
use circular_types::live::Target;
use futures_channel::mpsc;
use futures_util::StreamExt;
use futures_util::future::{Either, select};

use crate::backoff::Backoff;
use crate::ws::{Frame, Socket};
use crate::{Client, Error, Result, time};

const SILENCE: Duration = Duration::from_secs(CLIENT_SILENCE_SECS);

/// What [`Watch::next`] produced.
#[derive(Clone, Debug, PartialEq)]
pub enum WatchEvent {
    /// A frame for the replica: an event, a fill-in, `caught_up` or a heartbeat.
    Frame(Box<WatchFrame>),
    /// The events since the watch's seq were pruned: reload the snapshot and start a new watch
    /// from its version. The watch has ended.
    Resync { oldest_seq: i64 },
    /// The connection dropped; the watch is reconnecting from its seq.
    Reconnecting { reason: String },
}

/// A workspace watch. Reconnects with backoff, resumes after the last seq it saw, and re-sends
/// the open set on each connection. Ends with [`WatchEvent::Resync`] or a terminal error.
pub struct Watch {
    client: Client,
    ws: WorkspaceId,
    since: Option<i64>,
    open: BTreeSet<IssueId>,
    /// Pull requests open on this watch; they count toward [`MAX_OPEN`] with issues.
    open_pulls: BTreeSet<PullId>,
    socket: Option<Socket>,
    /// Whether the current socket has delivered a frame; the open set goes out on the first.
    heard: bool,
    /// Frames the host sends through [`Outbox`]es: live documents' (plan 13 §3.2).
    outbox: (mpsc::UnboundedSender<ClientFrame>, mpsc::UnboundedReceiver<ClientFrame>),
    /// Documents joined, by target key, and the id once known: rejoined on each connection.
    docs: BTreeMap<String, (Target, Option<DocId>)>,
    backoff: Backoff,
    done: bool,
}

impl std::fmt::Debug for Watch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Watch")
            .field("ws", &self.ws)
            .field("since", &self.since)
            .field("open", &self.open)
            .field("connected", &self.socket.is_some())
            .finish_non_exhaustive()
    }
}

impl Watch {
    pub(crate) fn new(client: Client, ws: WorkspaceId, since: Option<i64>) -> Self {
        Self {
            client,
            ws,
            since,
            open: BTreeSet::new(),
            open_pulls: BTreeSet::new(),
            socket: None,
            heard: false,
            outbox: mpsc::unbounded(),
            docs: BTreeMap::new(),
            backoff: Backoff::default(),
            done: false,
        }
    }

    /// The seq the watch resumes after.
    pub fn since(&self) -> Option<i64> {
        self.since
    }

    /// The issues open on this watch.
    pub fn open_issues(&self) -> &BTreeSet<IssueId> {
        &self.open
    }

    /// Opens `issue`: its events carry the body, and its comments are delivered (plan 04 §5.4).
    /// Past [`MAX_OPEN`] the server ignores further opens.
    pub async fn open(&mut self, issue: IssueId) -> Result<()> {
        if self.open.len() + self.open_pulls.len() >= MAX_OPEN || !self.open.insert(issue.clone()) {
            return Ok(());
        }
        self.send(&ClientFrame::Open { issue }).await
    }

    /// Closes `issue`.
    pub async fn close(&mut self, issue: IssueId) -> Result<()> {
        if !self.open.remove(&issue) {
            return Ok(());
        }
        self.send(&ClientFrame::Close { issue }).await
    }

    /// The pull requests open on this watch.
    pub fn open_pulls(&self) -> &BTreeSet<PullId> {
        &self.open_pulls
    }

    /// Opens `pull`: its events carry the body, and its reviews, threads, review comments,
    /// revisions and conversation are delivered (plan 16 §6.2).
    pub async fn open_pull(&mut self, pull: PullId) -> Result<()> {
        if self.open.len() + self.open_pulls.len() >= MAX_OPEN || !self.open_pulls.insert(pull.clone()) {
            return Ok(());
        }
        self.send(&ClientFrame::OpenPull { pull }).await
    }

    /// Closes `pull`.
    pub async fn close_pull(&mut self, pull: PullId) -> Result<()> {
        if !self.open_pulls.remove(&pull) {
            return Ok(());
        }
        self.send(&ClientFrame::ClosePull { pull }).await
    }

    /// A handle that sends frames on this watch from elsewhere, such as live documents' ops.
    /// Frames sent while the socket is down are dropped, except joins, which are remembered
    /// and sent on every connection; a document resends what wasn't acknowledged when it
    /// rejoins.
    pub fn outbox(&self) -> Outbox {
        Outbox(self.outbox.0.clone())
    }

    /// Notes a frame going out, so joins and open pull requests survive reconnects.
    fn track(&mut self, f: &ClientFrame) {
        match f {
            ClientFrame::DocJoin { target, .. } => {
                self.docs.entry(target.key()).or_insert((target.clone(), None));
            }
            ClientFrame::DocLeave { doc } => self.docs.retain(|_, (_, d)| d.as_ref() != Some(doc)),
            // A pull request opened through an outbox is resent on reconnect, as `open_pull`'s.
            ClientFrame::OpenPull { pull } => {
                self.open_pulls.insert(pull.clone());
            }
            ClientFrame::ClosePull { pull } => {
                self.open_pulls.remove(pull);
            }
            _ => {}
        }
    }

    async fn send(&mut self, f: &ClientFrame) -> Result<()> {
        let Some(socket) = self.socket.as_mut().filter(|_| self.heard) else {
            // Sent with the open set once the next connection is up.
            return Ok(());
        };
        let text = serde_json::to_string(f).map_err(|e| Error::Decode(e.to_string()))?;
        if let Err(e) = socket.send(text).await {
            tracing::debug!(error = %e, "watch send failed; reconnecting");
            self.socket = None;
        }
        Ok(())
    }

    fn url(&self) -> Result<url::Url> {
        let mut url = self.client.url(&format!("api/v1/workspaces/{}/watch", self.ws))?;
        if let Some(since) = self.since {
            url.query_pairs_mut().append_pair("since", &since.to_string());
        }
        let scheme = if url.scheme() == "https" { "wss" } else { "ws" };
        let _ = url.set_scheme(scheme);
        Ok(url)
    }

    /// The next frame, resync or reconnect notice. After `Resync` or an error, the watch has
    /// ended and returns `None`.
    pub async fn next(&mut self) -> Option<Result<WatchEvent>> {
        if self.done {
            return None;
        }
        let out = self.step().await;
        if matches!(out, Err(_) | Ok(WatchEvent::Resync { .. })) {
            self.done = true;
            self.socket = None;
        }
        Some(out)
    }

    async fn step(&mut self) -> Result<WatchEvent> {
        loop {
            if self.socket.is_none() {
                match Socket::connect(self.url()?, self.client.token()).await {
                    Ok(s) => {
                        self.socket = Some(s);
                        self.heard = false;
                    }
                    Err(e) if e.is(Code::ResyncRequired) => {
                        return Ok(WatchEvent::Resync {
                            oldest_seq: oldest(&e),
                        });
                    }
                    Err(e) if e.is_terminal() => return Err(e),
                    Err(e) => {
                        self.backoff.sleep().await;
                        return Ok(WatchEvent::Reconnecting {
                            reason: e.to_string(),
                        });
                    }
                }
            }
            let Some(socket) = self.socket.as_mut() else {
                continue;
            };
            let picked = {
                let read = pin!(time::timeout(SILENCE, socket.next()));
                let queued = pin!(self.outbox.1.next());
                match select(read, queued).await {
                    Either::Left((read, _)) => Either::Left(read),
                    Either::Right((f, _)) => Either::Right(f),
                }
            };
            let read = match picked {
                Either::Left(read) => read,
                Either::Right(Some(f)) => {
                    self.track(&f);
                    self.send(&f).await?;
                    continue;
                }
                Either::Right(None) => continue,
            };
            let frame = match read {
                Err(time::Elapsed) => Frame::Closed {
                    code: None,
                    reason: format!("no frame for {CLIENT_SILENCE_SECS}s"),
                },
                Ok(None) => Frame::Closed {
                    code: None,
                    reason: "connection closed".into(),
                },
                Ok(Some(f)) => f,
            };
            match frame {
                Frame::Other => {}
                Frame::Text(text) => {
                    let frame: WatchFrame =
                        serde_json::from_str(&text).map_err(|e| Error::Decode(e.to_string()))?;
                    if !self.heard {
                        self.heard = true;
                        self.backoff.reset();
                        for issue in self.open.clone() {
                            self.send(&ClientFrame::Open { issue }).await?;
                        }
                        for pull in self.open_pulls.clone() {
                            self.send(&ClientFrame::OpenPull { pull }).await?;
                        }
                        // Joins with no cursor: the document merges the state it gets with what
                        // it has, so the host never joins twice.
                        let docs: Vec<Target> = self.docs.values().map(|(t, _)| t.clone()).collect();
                        for target in docs {
                            self.send(&ClientFrame::DocJoin { target, since: None }).await?;
                        }
                    }
                    match &frame {
                        WatchFrame::CaughtUp { seq } | WatchFrame::Heartbeat { seq } => {
                            self.since = Some(self.since.map_or(*seq, |s| s.max(*seq)));
                        }
                        WatchFrame::Event { event } => {
                            self.since = Some(self.since.map_or(event.seq(), |s| s.max(event.seq())));
                        }
                        WatchFrame::DocState { doc, target, .. } => {
                            if let Some(entry) = self.docs.get_mut(&target.key()) {
                                entry.1 = Some(doc.clone());
                            }
                        }
                        WatchFrame::Fill { .. }
                        | WatchFrame::DocOps { .. }
                        | WatchFrame::DocAck { .. }
                        | WatchFrame::DocPresence { .. }
                        | WatchFrame::DocClosed { .. } => {}
                        WatchFrame::ResyncRequired { oldest_seq } => {
                            return Ok(WatchEvent::Resync {
                                oldest_seq: *oldest_seq,
                            });
                        }
                        WatchFrame::Error { error } => {
                            return Err(Error::Api {
                                status: 0,
                                error: Box::new(error.clone()),
                            });
                        }
                    }
                    return Ok(WatchEvent::Frame(Box::new(frame)));
                }
                Frame::Closed { code, reason } => {
                    self.socket = None;
                    if code == Some(CLOSE_RESYNC) {
                        return Ok(WatchEvent::Resync { oldest_seq: 0 });
                    }
                    if !self.heard
                        && let Err(e) = self.client.me().await
                        && e.is_terminal()
                    {
                        // A browser hides a refused upgrade's status; `me` tells a bad token
                        // from a network failure.
                        return Err(e);
                    }
                    self.backoff.sleep().await;
                    return Ok(WatchEvent::Reconnecting { reason });
                }
            }
        }
    }
}

fn oldest(e: &Error) -> i64 {
    match e {
        Error::Api { error, .. } => error
            .details
            .get("oldest_seq")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0),
        _ => 0,
    }
}

/// Sends frames on a [`Watch`] from elsewhere. Cheap to clone.
#[derive(Clone, Debug)]
pub struct Outbox(mpsc::UnboundedSender<ClientFrame>);

impl Outbox {
    /// Queues `frame`. Returns `false` if the watch has gone.
    pub fn send(&self, frame: ClientFrame) -> bool {
        self.0.unbounded_send(frame).is_ok()
    }
}
