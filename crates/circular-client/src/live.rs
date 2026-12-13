//! [`LiveDoc`]: one live document as a client holds it (plan 13 §3.3). Pure: the host feeds it
//! the watch's frames and the editor's edits, and sends the frames it gives back.

use std::collections::BTreeMap;
use std::ops::Range;

use circular_types::api::{ClientFrame, WatchFrame};
use circular_types::live::{DocClose, DocCursor, MAX_BATCH_BYTES, Presence, SaveRequest, Target};
use circular_types::text::{Bias, Change, Doc as Text, Lamport, Op, Version};
use circular_types::DocId;

/// A live document.
///
/// Before the server's state arrives it holds the text it was opened with, and edits made
/// meanwhile are kept as text. Each full state (a join, a new epoch, a recovery) is merged
/// with what this client had that the server didn't, so nothing typed is lost (§3.3).
#[derive(Clone, Debug)]
pub struct LiveDoc {
    pub target: Target,
    /// The document, once joined.
    pub doc: Option<DocId>,
    pub epoch: u32,
    text: Text,
    /// Whether `text` holds the server's state, not just the opening text.
    joined: bool,
    /// The visible text the server has from this client: the base a rebase merges from.
    base: String,
    /// The last seq applied.
    seq: i64,
    /// Ops sent and not yet acknowledged, oldest first.
    unacked: Vec<Op>,
    /// Ops not yet sent.
    unsent: Vec<Op>,
    /// Collaborators' carets and selections, by replica.
    pub presence: BTreeMap<u16, Presence>,
    /// Why the server stopped the session for this client, if it did and won't take it back.
    pub closed: Option<DocClose>,
    /// Counts this client's presence updates, so the newest wins.
    shared: u32,
}

impl LiveDoc {
    /// A document for `target`, showing `text` until the server's state arrives.
    pub fn new(target: Target, text: &str) -> Self {
        let mut doc = Text::new(0);
        doc.edit_as(circular_types::text::GITHUB, &Version::default(), &[(0..0, text)]);
        Self {
            target,
            doc: None,
            epoch: 0,
            text: doc,
            joined: false,
            base: text.to_owned(),
            seq: -1,
            unacked: Vec::new(),
            unsent: Vec::new(),
            presence: BTreeMap::new(),
            closed: None,
            shared: 0,
        }
    }

    /// A document opened from `base` with `text` typed over it that never reached the server,
    /// as a tab kept it while offline. Joining merges it like any text typed before the join.
    pub fn restore(target: Target, base: &str, text: &str) -> Self {
        let mut doc = Self::new(target, base);
        let changes: Vec<(Range<usize>, String)> =
            Change::between(base, text).into_iter().map(|c| (c.range, c.text)).collect();
        let edits: Vec<(Range<usize>, &str)> = changes.iter().map(|(r, t)| (r.clone(), t.as_str())).collect();
        doc.edit(&edits, 0);
        doc
    }

    /// What the server doesn't have yet, as the text it has and the text here: what a client
    /// keeps in storage so closing it offline loses nothing. `None` once everything has
    /// arrived.
    pub fn unsent(&self) -> Option<(&str, &str)> {
        match self.settled() || (!self.joined && self.base == self.text()) {
            true => None,
            false => Some((&self.base, self.text())),
        }
    }

    /// The text to show.
    pub fn text(&self) -> &str {
        self.text.text()
    }

    /// Whether the server has this client's state.
    pub fn joined(&self) -> bool {
        self.joined
    }

    /// This client's replica, once joined.
    pub fn replica(&self) -> Option<u16> {
        self.joined.then(|| self.text.replica())
    }

    /// Whether everything typed here has reached the server.
    pub fn settled(&self) -> bool {
        self.joined && self.unacked.is_empty() && self.unsent.is_empty()
    }

    /// The frame that joins, or rejoins from where this client was.
    pub fn join(&self) -> ClientFrame {
        let since = match (&self.doc, self.joined) {
            (Some(doc), true) => Some(DocCursor {
                doc: doc.clone(),
                epoch: self.epoch,
                seq: self.seq,
                replica: self.text.replica(),
            }),
            _ => None,
        };
        ClientFrame::DocJoin {
            target: self.target.clone(),
            since,
        }
    }

    /// The frame that leaves.
    pub fn leave(&self) -> Option<ClientFrame> {
        Some(ClientFrame::DocLeave { doc: self.doc.clone()? })
    }

    /// Applies the editor's `edits`, each in the text left by the ones before. `now` is the
    /// clock in milliseconds, which groups them into undo steps.
    pub fn edit(&mut self, edits: &[(Range<usize>, &str)], now: u64) {
        if self.joined {
            let ops = self.text.edit(edits, now);
            self.unsent.extend(ops);
        } else {
            // Kept as text: the join merges it.
            self.text.edit_as(0, &self.text.version().clone(), edits);
        }
    }

    /// Undoes this client's latest step. Returns how the text changed.
    pub fn undo(&mut self) -> Option<Vec<Change>> {
        let (op, changes) = self.joined.then(|| self.text.undo()).flatten()?;
        self.unsent.push(op);
        Some(changes)
    }

    /// Redoes the step last undone.
    pub fn redo(&mut self) -> Option<Vec<Change>> {
        let (op, changes) = self.joined.then(|| self.text.redo()).flatten()?;
        self.unsent.push(op);
        Some(changes)
    }

    /// Ends the current undo step, as moving the caret elsewhere does.
    pub fn break_group(&mut self) {
        self.text.break_group();
    }

    /// The next batch to send, if anything is waiting and the server is listening.
    pub fn outgoing(&mut self) -> Option<ClientFrame> {
        let doc = self.doc.clone().filter(|_| self.joined && self.closed.is_none())?;
        if self.unsent.is_empty() {
            return None;
        }
        let mut size = 0;
        let mut take = 0;
        for op in &self.unsent {
            size += serde_json::to_string(op).map_or(MAX_BATCH_BYTES, |s| s.len() + 1);
            if take > 0 && size > MAX_BATCH_BYTES * 3 / 4 {
                break;
            }
            take += 1;
        }
        let ops: Vec<Op> = self.unsent.drain(..take).collect();
        self.unacked.extend(ops.iter().cloned());
        Some(ClientFrame::DocOps { doc, epoch: self.epoch, ops })
    }

    /// The frame that shares this client's selection, from `tail` to the caret at `head`, or
    /// that it left the editor.
    pub fn presence_frame(&mut self, focused: bool, tail: usize, head: usize) -> Option<ClientFrame> {
        let doc = self.doc.clone().filter(|_| self.joined)?;
        self.shared += 1;
        let selections = match focused {
            true => vec![(self.text.anchor(tail, Bias::Left), self.text.anchor(head, Bias::Left))],
            false => Vec::new(),
        };
        Some(ClientFrame::DocPresence {
            doc,
            epoch: self.epoch,
            presence: Presence {
                focused,
                selections,
                lamport: Lamport { value: self.shared, replica: self.text.replica() },
            },
        })
    }

    /// Collaborators' selections in the current text: replica, range and caret.
    pub fn remote(&self) -> Vec<(u16, Range<usize>, usize)> {
        self.presence
            .iter()
            .filter(|(_, p)| p.focused)
            .flat_map(|(replica, p)| {
                p.selections.iter().map(move |(tail, head)| {
                    let (tail, head) = (self.text.resolve_anchor(tail), self.text.resolve_anchor(head));
                    (*replica, tail.min(head)..tail.max(head), head)
                })
            })
            .collect()
    }

    /// What a save asks for: everything this client has, once the server has it all.
    pub fn save_request(&self) -> Option<SaveRequest> {
        self.settled().then_some(SaveRequest {
            epoch: self.epoch,
            through: self.seq,
        })
    }

    /// Whether `frame` is about this document.
    pub fn concerns(&self, frame: &WatchFrame) -> bool {
        match frame {
            WatchFrame::DocState { target, .. } => *target == self.target,
            WatchFrame::DocOps { doc, .. }
            | WatchFrame::DocAck { doc, .. }
            | WatchFrame::DocPresence { doc, .. }
            | WatchFrame::DocClosed { doc, .. } => self.doc.as_ref() == Some(doc),
            _ => false,
        }
    }

    /// Applies a frame about this document. Returns how the text changed, oldest first, for
    /// the editor to follow, and whether the hash an acknowledgement carried disagreed, in
    /// which case the host rejoins from nothing.
    pub fn apply(&mut self, frame: &WatchFrame) -> Applied {
        let mut out = Applied::default();
        if !self.concerns(frame) {
            return out;
        }
        match frame {
            WatchFrame::DocState { doc, epoch, replica, from, seq, ops, .. } => {
                let resume = *from > 0 && self.joined && self.doc.as_ref() == Some(doc) && self.epoch == *epoch;
                self.doc = Some(doc.clone());
                self.closed = None;
                if resume {
                    out.changes = self.text.apply_all(ops.iter().cloned());
                    self.seq = *seq;
                    // What the old stream sent may not have arrived; the server skips repeats.
                    let mut again = std::mem::take(&mut self.unacked);
                    again.append(&mut self.unsent);
                    self.unsent = again;
                    self.base = self.acked_text();
                    return out;
                }
                let before = self.text.text().to_owned();
                let ours = before.clone();
                let mut fresh = Text::new(*replica);
                fresh.apply_all(ops.iter().cloned());
                let theirs = fresh.text().to_owned();
                let merged = Text::merge(&self.base, &ours, &theirs);
                let edits: Vec<(Range<usize>, String)> =
                    Change::between(&theirs, &merged).into_iter().map(|c| (c.range, c.text)).collect();
                let edits: Vec<(Range<usize>, &str)> = edits.iter().map(|(r, t)| (r.clone(), t.as_str())).collect();
                self.unsent = fresh.edit(&edits, 0);
                fresh.break_group();
                self.unacked.clear();
                self.text = fresh;
                self.epoch = *epoch;
                self.seq = *seq;
                self.joined = true;
                self.base = theirs;
                self.presence.clear();
                out.changes = Change::between(&before, self.text.text()).into_iter().collect();
            }
            WatchFrame::DocOps { epoch, seq, ops, .. } => {
                if *epoch != self.epoch || !self.joined {
                    return out;
                }
                out.changes = self.text.apply_all(ops.iter().cloned());
                self.seq = self.seq.max(*seq);
                self.base = self.acked_text();
            }
            WatchFrame::DocAck { epoch, seq, through, hash, .. } => {
                if *epoch != self.epoch || !self.joined {
                    return out;
                }
                self.unacked.retain(|op| op.id().value > through.value);
                self.seq = self.seq.max(*seq);
                self.base = self.acked_text();
                // The hash is of the server's text, which matches when nothing else is in flight.
                if let Some(hash) = hash
                    && self.unacked.is_empty()
                    && self.unsent.is_empty()
                    && *hash != self.text.hash()
                {
                    out.diverged = true;
                }
            }
            WatchFrame::DocPresence { replica, presence, .. } => {
                // The server's leave notice has no lamport; otherwise the newest set wins.
                let newer = self.presence.get(replica).is_none_or(|p| p.lamport.value < presence.lamport.value);
                if presence.lamport == Lamport::default() {
                    self.presence.remove(replica);
                } else if newer {
                    self.presence.insert(*replica, presence.clone());
                }
                out.presence = true;
            }
            WatchFrame::DocClosed { epoch, reason, .. } => {
                if *epoch != self.epoch {
                    return out;
                }
                match reason {
                    // The next state is merged with what this client has.
                    DocClose::Snapshot | DocClose::Diverged => {
                        self.base = self.acked_text();
                        self.joined_as_text();
                        out.rejoin = true;
                    }
                    other => self.closed = Some(*other),
                }
            }
            _ => {}
        }
        out
    }

    /// Recovers from a disagreeing hash: the next state is merged like a new epoch's.
    pub fn diverged(&mut self) {
        self.base = self.acked_text();
        self.joined_as_text();
    }

    /// Keeps the text and forgets the session: what a full state is merged into.
    fn joined_as_text(&mut self) {
        self.joined = false;
        self.unacked.clear();
        self.unsent.clear();
        self.text.forget_history();
    }

    /// The text without this client's unacknowledged ops.
    fn acked_text(&self) -> String {
        if self.unacked.is_empty() && self.unsent.is_empty() {
            return self.text.text().to_owned();
        }
        let mine = self.text.replica();
        let first = self.unacked.first().or(self.unsent.first()).map_or(u32::MAX, |op| op.id().value);
        let mut version = Version::default();
        for (replica, value) in self.text.version().iter() {
            let value = if replica == mine { value.min(first.saturating_sub(1)) } else { value };
            if value > 0 {
                version.observe(circular_types::text::Lamport { value, replica });
            }
        }
        self.text.text_at(&version)
    }
}

/// What applying a frame did.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Applied {
    /// How the text changed, oldest first.
    pub changes: Vec<Change>,
    /// Collaborators' presence changed.
    pub presence: bool,
    /// Join again: the session moved on, or this copy disagrees with the server's.
    pub rejoin: bool,
    /// The text disagrees with the server's: call [`LiveDoc::diverged`] and rejoin.
    pub diverged: bool,
}

#[cfg(test)]
mod tests {
    use circular_types::IssueId;
    use circular_types::text::Doc as Text;

    use super::*;

    fn target() -> Target {
        Target::IssueBody { issue: IssueId::from("I_1".to_owned()) }
    }

    fn state(doc: &str, epoch: u32, replica: u16, ops: Vec<Op>) -> WatchFrame {
        let seq = ops.len() as i64 - 1;
        WatchFrame::DocState {
            doc: DocId::from(doc.to_owned()),
            target: target(),
            epoch,
            replica,
            from: 0,
            seq,
            ops,
        }
    }

    #[test]
    fn typing_before_the_state_arrives_is_merged_into_it() {
        let mut live = LiveDoc::new(target(), "hello world");
        live.edit(&[(11..11, "!")], 0);
        let (ops, _) = Text::snapshot("hello world", "Hello world");
        live.apply(&state("doc_1", 1, 2, ops));
        assert_eq!(live.text(), "Hello world!");
        let Some(ClientFrame::DocOps { ops, .. }) = live.outgoing() else { panic!("no ops") };
        assert_eq!(ops.len(), 1);
        assert!(!live.settled());
    }

    #[test]
    fn text_kept_offline_is_merged_on_the_next_join() {
        let live = LiveDoc::new(target(), "draft");
        assert!(live.unsent().is_none());
        let mut restored = LiveDoc::restore(target(), "draft", "draft, offline");
        assert_eq!(restored.unsent(), Some(("draft", "draft, offline")));
        let (ops, _) = Text::snapshot("draft", "a draft");
        restored.apply(&state("doc_1", 1, 2, ops));
        assert_eq!(restored.text(), "a draft, offline");
    }

    #[test]
    fn an_ack_settles_and_a_save_names_the_seq() {
        let mut live = LiveDoc::new(target(), "a");
        let (ops, _) = Text::snapshot("a", "a");
        live.apply(&state("doc_1", 1, 2, ops));
        live.edit(&[(1..1, "b")], 0);
        let Some(ClientFrame::DocOps { ops, .. }) = live.outgoing() else { panic!("no ops") };
        assert!(live.save_request().is_none());
        live.apply(&WatchFrame::DocAck {
            doc: DocId::from("doc_1".to_owned()),
            epoch: 1,
            seq: 1,
            through: ops[0].id(),
            hash: None,
        });
        assert_eq!(live.save_request(), Some(SaveRequest { epoch: 1, through: 1 }));
    }

    #[test]
    fn a_new_epoch_keeps_what_was_not_acknowledged() {
        let mut live = LiveDoc::new(target(), "one");
        let (ops, _) = Text::snapshot("one", "one");
        live.apply(&state("doc_1", 1, 2, ops));
        live.edit(&[(3..3, " two")], 0);
        live.outgoing();
        let closed = live.apply(&WatchFrame::DocClosed {
            doc: DocId::from("doc_1".to_owned()),
            epoch: 1,
            reason: DocClose::Snapshot,
        });
        assert!(closed.rejoin);
        // Someone else's edit made it into the snapshot; ours didn't.
        let (ops, _) = Text::snapshot("one", "zero one");
        let applied = live.apply(&state("doc_1", 2, 3, ops));
        assert_eq!(live.text(), "zero one two");
        assert!(!applied.changes.is_empty());
        assert!(live.outgoing().is_some());
    }
}
