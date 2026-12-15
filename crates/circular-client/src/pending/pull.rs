//! Pull request writes in the overlay (plan 16 §9, D103): each shows at once and stays shown
//! until the replica reaches the versions its answer carried, as an issue edit does.

use chrono::{DateTime, Utc};
use circular_types::pull::{
    AutoMerge, PendingReply, PendingReview, PendingThread, PullHead, PullViewer, QueueEntry,
    QueueState, RepoPermission, ReviewThread, ViewedState, ViewerCan,
};
use circular_types::review::{
    ApplySuggestions, EnableAutoMerge, Enqueue, MarkViewed, MergePull, NewReply, NewThread,
    ReviewersEdit, SubmitReview,
};
use circular_types::{PullId, PullPatch, PullReviewId, PullWriteResult, ThreadId, UserId};

use super::{Pending, PendingId};
use crate::Replica;

/// One write to a pull request, as the overlay shows it and [`Client::pull_edit`] sends it.
///
/// [`Client::pull_edit`]: crate::Client::pull_edit
#[derive(Clone, Debug, PartialEq)]
pub enum PullEdit {
    /// Title, description, people, labels, milestone, draft or open state.
    Patch(PullPatch),
    /// Viewed marks on files.
    Viewed(MarkViewed),
    /// A new thread in the caller's pending review.
    DraftThread(NewThread),
    /// A reply in a thread: a draft in the pending review, or posted at once.
    Reply { thread: ThreadId, reply: NewReply },
    Resolve { thread: ThreadId, resolved: bool },
    Reviewers(ReviewersEdit),
    /// Submits the pending review, which leaves the caller's drafts.
    Submit(SubmitReview),
    /// Discards the pending review with its drafts.
    Discard,
    /// Merges now; [`Pending::merging`] holds until the replica shows it merged.
    Merge(MergePull),
    /// Adds it to the merge queue; shown queued with no position (0) until the queue's read.
    Enqueue(Enqueue),
    Dequeue,
    EnableAutoMerge(EnableAutoMerge),
    DisableAutoMerge,
    /// Commits suggestions and resolves their threads; [`Pending::applying`] holds meanwhile.
    ApplySuggestions(ApplySuggestions),
}

/// The versions a write's answer carried, which the replica must reach before it drops.
#[derive(Clone, Debug, Default, PartialEq)]
struct Landed {
    pull: i64,
    viewer: Option<i64>,
    reviews: Vec<(PullReviewId, i64)>,
    threads: Vec<(ThreadId, i64)>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct PullEntry {
    id: PendingId,
    pull: PullId,
    edit: PullEdit,
    /// The edit that undoes this one, if one can: drafts, submitting and discarding can't be
    /// undone by another edit.
    inverse: Option<PullEdit>,
    /// The caller, who owns the viewer the edit changes.
    me: UserId,
    /// When it was applied, for a viewer the replica doesn't hold yet.
    at: DateTime<Utc>,
    landed: Option<Landed>,
}

impl Pending {
    /// Shows `edit` on `pull` at once, made by `me` at `now`. Returns `None` if the replica
    /// doesn't hold the pull request.
    pub fn apply_pull(
        &mut self,
        replica: &Replica,
        pull: &PullId,
        edit: PullEdit,
        me: &UserId,
        now: DateTime<Utc>,
    ) -> Option<PendingId> {
        let (head, _) = self.pull(replica, pull)?;
        let inverse = match &edit {
            PullEdit::Patch(p) => Some(PullEdit::Patch(p.inverse(&head))),
            PullEdit::Reviewers(e) => Some(PullEdit::Reviewers(e.inverse(&head))),
            PullEdit::Resolve { thread, resolved } => Some(PullEdit::Resolve {
                thread: thread.clone(),
                resolved: !resolved,
            }),
            PullEdit::Viewed(m) => {
                // Only the paths this changes go back.
                let viewer = self.viewer(replica, pull);
                let was = |p: &String| {
                    viewer
                        .as_ref()
                        .and_then(|v| v.viewed.get(p))
                        .is_some_and(|s| *s == ViewedState::Viewed)
                };
                let paths: Vec<String> = m.paths.iter().filter(|p| was(p) != m.viewed).cloned().collect();
                (!paths.is_empty()).then_some(PullEdit::Viewed(MarkViewed {
                    paths,
                    viewed: !m.viewed,
                }))
            }
            PullEdit::Enqueue(_) => Some(PullEdit::Dequeue),
            PullEdit::Dequeue => head.queue.as_ref().map(|_| {
                PullEdit::Enqueue(Enqueue {
                    expected_head: head.head.oid.clone(),
                    jump: false,
                })
            }),
            // Undoing restores the method auto-merge had, or turns it off again.
            PullEdit::EnableAutoMerge(_) | PullEdit::DisableAutoMerge => match &head.auto_merge {
                Some(was) => Some(PullEdit::EnableAutoMerge(EnableAutoMerge {
                    method: was.method,
                    include_stack: false,
                    expected_head: None,
                })),
                None if matches!(edit, PullEdit::EnableAutoMerge(_)) => {
                    Some(PullEdit::DisableAutoMerge)
                }
                None => None,
            },
            PullEdit::DraftThread(_)
            | PullEdit::Reply { .. }
            | PullEdit::Submit(_)
            | PullEdit::Discard
            | PullEdit::Merge(_)
            | PullEdit::ApplySuggestions(_) => None,
        };
        let id = PendingId(self.next);
        self.next += 1;
        self.pull_entries.push(PullEntry {
            id,
            pull: pull.clone(),
            edit,
            inverse,
            me: me.clone(),
            at: now,
            landed: None,
        });
        Some(id)
    }

    /// Records the server's answer to pull request edit `id`. A success stays shown until
    /// [`Self::settle`] sees the replica reach what it answered; a failure is dropped, which
    /// rolls the view back.
    pub fn resolve_pull<E>(&mut self, id: PendingId, result: Result<&PullWriteResult, E>) {
        match result {
            Ok(r) => {
                if let Some(e) = self.pull_entries.iter_mut().find(|e| e.id == id) {
                    e.landed = Some(Landed {
                        pull: r.pull.version,
                        viewer: r.viewer.as_ref().map(|v| v.version),
                        reviews: r.reviews.iter().map(|o| (o.id.clone(), o.version)).collect(),
                        threads: r.threads.iter().map(|o| (o.id.clone(), o.version)).collect(),
                    });
                }
            }
            Err(_) => self.pull_entries.retain(|e| e.id != id),
        }
    }

    /// Drops confirmed pull request edits the replica has caught up with.
    pub(super) fn settle_pulls(&mut self, replica: &Replica) {
        self.pull_entries.retain(|e| {
            let Some(l) = &e.landed else {
                return true;
            };
            let pull = replica.pulls.get(&e.pull).is_some_and(|o| o.version >= l.pull);
            let viewer = l
                .viewer
                .is_none_or(|v| replica.viewer_of(&e.pull).is_some_and(|o| o.version >= v));
            let reviews = l
                .reviews
                .iter()
                .all(|(id, v)| replica.reviews.get(id).is_some_and(|o| o.version >= *v));
            let threads = l
                .threads
                .iter()
                .all(|(id, v)| replica.threads.get(id).is_some_and(|o| o.version >= *v));
            !(pull && viewer && reviews && threads)
        });
    }

    /// The edit that undoes pull request edit `id`, to send as a new one. `None` for one that
    /// can't be undone so: a draft, a submission or a discard.
    pub fn undo_pull(&self, id: PendingId) -> Option<(PullId, PullEdit)> {
        let e = self.pull_entries.iter().find(|e| e.id == id)?;
        Some((e.pull.clone(), e.inverse.clone()?))
    }

    /// Whether any edit to `pull` is still pending.
    pub fn touches_pull(&self, pull: &PullId) -> bool {
        self.pull_entries.iter().any(|e| e.pull == *pull)
    }

    /// `pull`'s head and description from the replica, with pending edits applied in order.
    pub fn pull(&self, replica: &Replica, pull: &PullId) -> Option<(PullHead, Option<String>)> {
        let mut head = replica.pulls.get(pull)?.spec.clone();
        let mut body = replica.pull_bodies.get(pull).map(|(_, b)| b.clone());
        for e in self.pull_entries.iter().filter(|e| e.pull == *pull) {
            match &e.edit {
                PullEdit::Patch(p) => p.apply(&mut head, &mut body),
                PullEdit::Reviewers(r) => r.apply(&mut head),
                PullEdit::Enqueue(_) => {
                    head.queue.get_or_insert(QueueEntry {
                        position: 0,
                        state: QueueState::Queued,
                        enqueued_at: e.at,
                        eta_secs: None,
                    });
                }
                PullEdit::Dequeue => head.queue = None,
                PullEdit::EnableAutoMerge(a) => {
                    head.auto_merge = Some(AutoMerge {
                        method: a.method,
                        enabled_by: Some(e.me.clone()),
                        enabled_at: Some(e.at),
                    });
                }
                PullEdit::DisableAutoMerge => head.auto_merge = None,
                _ => {}
            }
        }
        Some((head, body))
    }

    /// The caller's state on `pull` with pending edits applied: viewed marks, and drafts in
    /// the pending review. A draft shown before GitHub has it has an id starting `pending_`.
    pub fn viewer(&self, replica: &Replica, pull: &PullId) -> Option<PullViewer> {
        let entries: Vec<&PullEntry> = self.pull_entries.iter().filter(|e| e.pull == *pull).collect();
        let mut viewer = match (replica.viewer_of(pull), entries.first()) {
            (Some(v), _) => v.spec.clone(),
            (None, Some(e)) => PullViewer {
                owner: e.me.clone(),
                pull: pull.clone(),
                viewed: Default::default(),
                pending: None,
                can: ViewerCan::default(),
                permission: RepoPermission::None,
                head: String::new(),
                read_at: e.at,
                opened_at: e.at,
            },
            (None, None) => return None,
        };
        // The watch can bring GitHub's copy of a draft before the write's answer does. A draft
        // in flight that the replica's viewer already holds (same place and text, not yet
        // matched to another) shows once, as GitHub's, so nothing appears twice and then goes.
        let landed = viewer.pending.clone();
        let mut threads_seen = vec![false; landed.as_ref().map_or(0, |p| p.threads.len())];
        let mut replies_seen = vec![false; landed.as_ref().map_or(0, |p| p.replies.len())];
        let claim = |seen: &mut Vec<bool>, at: Option<usize>| match at {
            Some(i) => {
                seen[i] = true;
                true
            }
            None => false,
        };
        for e in entries {
            match &e.edit {
                PullEdit::Viewed(m) => {
                    let state = if m.viewed { ViewedState::Viewed } else { ViewedState::Unviewed };
                    for p in &m.paths {
                        viewer.viewed.insert(p.clone(), state);
                    }
                }
                // Once GitHub answers, the viewer it answered holds the draft.
                PullEdit::DraftThread(t) if !e.in_replica(replica) => {
                    let at = landed.as_ref().and_then(|p| {
                        p.threads.iter().enumerate().position(|(i, l)| {
                            !threads_seen[i] && l.path == t.path && l.subject == t.subject && l.body == t.body
                        })
                    });
                    if claim(&mut threads_seen, at) {
                        continue;
                    }
                    draft(&mut viewer, e.id).threads.push(PendingThread {
                        id: format!("pending_{}", e.id.0),
                        path: t.path.clone(),
                        subject: t.subject.clone(),
                        body: t.body.clone(),
                        outdated: false,
                        original_commit: None,
                    });
                }
                PullEdit::Reply { thread, reply } if reply.pending && !e.in_replica(replica) => {
                    let at = landed.as_ref().and_then(|p| {
                        p.replies.iter().enumerate().position(|(i, l)| {
                            !replies_seen[i] && l.thread == *thread && l.body == reply.body
                        })
                    });
                    if claim(&mut replies_seen, at) {
                        continue;
                    }
                    draft(&mut viewer, e.id).replies.push(PendingReply {
                        id: format!("pending_{}", e.id.0),
                        thread: thread.clone(),
                        body: reply.body.clone(),
                    });
                }
                PullEdit::Submit(_) | PullEdit::Discard => viewer.pending = None,
                _ => {}
            }
        }
        Some(viewer)
    }

    /// Thread `id` from the replica with pending resolves applied. Applying a suggestion in it
    /// resolves it, as the write will.
    pub fn thread(&self, replica: &Replica, id: &ThreadId) -> Option<ReviewThread> {
        let mut thread = replica.threads.get(id)?.spec.clone();
        for e in &self.pull_entries {
            match &e.edit {
                PullEdit::Resolve {
                    thread: t,
                    resolved,
                } if t == id => thread.resolved = *resolved,
                PullEdit::ApplySuggestions(a)
                    if a.comments.iter().any(|c| {
                        replica
                            .review_comments
                            .get(c)
                            .is_some_and(|c| c.spec.thread == *id)
                    }) =>
                {
                    thread.resolved = true;
                }
                _ => {}
            }
        }
        Some(thread)
    }

    /// Whether a merge of `pull` is in flight: the GUI shows "Merging…" until the replica
    /// shows it merged.
    pub fn merging(&self, pull: &PullId) -> bool {
        self.pull_entries
            .iter()
            .any(|e| e.pull == *pull && matches!(e.edit, PullEdit::Merge(_)))
    }

    /// Whether suggestions are being applied to `pull`, for "Applying…".
    pub fn applying(&self, pull: &PullId) -> bool {
        self.pull_entries
            .iter()
            .any(|e| e.pull == *pull && matches!(e.edit, PullEdit::ApplySuggestions(_)))
    }

    /// Replies posted at once in thread `id` that the replica doesn't hold yet, oldest first.
    pub fn replies(&self, replica: &Replica, id: &ThreadId) -> Vec<&str> {
        // As with drafts, the watch can bring the posted reply before the answer does: one the
        // thread already holds, by the same person with the same text and written since the
        // edit began, shows once. A minute of slack covers clocks that disagree.
        let posted: Vec<(&UserId, &str, DateTime<Utc>)> = replica
            .threads
            .get(id)
            .into_iter()
            .flat_map(|t| t.spec.comments.iter())
            .filter_map(|c| replica.review_comments.get(c))
            .filter_map(|c| Some((c.spec.author.as_ref()?, c.spec.body.as_str(), c.spec.github_created_at)))
            .collect();
        let mut seen = vec![false; posted.len()];
        self.pull_entries
            .iter()
            .filter_map(|e| match &e.edit {
                PullEdit::Reply { thread, reply } if thread == id && !reply.pending && e.landed.is_none() => {
                    let since = e.at - chrono::Duration::minutes(1);
                    let at = posted.iter().enumerate().position(|(i, (who, body, when))| {
                        !seen[i] && **who == e.me && *body == reply.body && *when >= since
                    });
                    match at {
                        Some(i) => {
                            seen[i] = true;
                            None
                        }
                        None => Some(reply.body.as_str()),
                    }
                }
                _ => None,
            })
            .collect()
    }
}

impl PullEntry {
    /// Whether the replica holds the viewer the answer carried, which shows the draft.
    fn in_replica(&self, replica: &Replica) -> bool {
        let landed = self.landed.as_ref().and_then(|l| l.viewer);
        landed.is_some_and(|v| replica.viewer_of(&self.pull).is_some_and(|o| o.version >= v))
    }
}

/// The viewer's pending review, started as a stand-in named after edit `id` if it has none.
fn draft(v: &mut PullViewer, id: PendingId) -> &mut PendingReview {
    v.pending.get_or_insert_with(|| PendingReview {
        id: format!("pending_{}", id.0),
        body: String::new(),
        commit: String::new(),
        threads: Vec::new(),
        replies: Vec::new(),
    })
}
