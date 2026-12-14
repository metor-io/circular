//! [`Replica`]: a workspace's objects, loaded from a snapshot and kept current by watch frames
//! (plan 04 §7). Pure and synchronous: the GUI wraps it in an entity (plan 07).

use std::collections::{BTreeMap, BTreeSet};

use chrono::NaiveDate;
use circular_types::api::{AnyEvent, IssueHead, PullDetail, SnapshotLine, WatchFrame};
use circular_types::pull::{FileStatus, PullHead, PullViewer, ReviewerKind};
use circular_types::query::{Context, Resolved};
use circular_types::{
    Chart, Comment, DocsConfig, Event, Issue, IssueId, IssueRef, Label, Member, Milestone, Object, ObjectType, OptionId,
    ProjectItem, ProjectItemId, PullId, PullRequest, PullReview, PullRevision, Repo, RepoId, ReviewComment,
    ReviewThread, Spec, User, UserId, Workspace, WorkspaceId, WriteJob,
};
use circular_types::pull::CommentSubject;

use crate::{Error, Result};

/// One kind's objects by id.
pub type Table<T> = BTreeMap<<T as Spec>::Id, Object<T>>;

/// Items in one status column, in board order: position bytewise (D11), then id.
pub type Column = BTreeSet<(String, ProjectItemId)>;

/// A snapshot's header and objects, before they become a [`Replica`].
pub type Snapshot = Vec<SnapshotLine>;

/// A workspace replica.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Replica {
    /// Every event with `seq <= version` is reflected.
    pub version: i64,
    pub workspace: Option<Object<Workspace>>,
    pub members: Table<Member>,
    pub items: Table<ProjectItem>,
    pub issues: Table<IssueHead>,
    pub repos: Table<Repo>,
    pub users: Table<User>,
    pub labels: Table<Label>,
    pub milestones: Table<Milestone>,
    /// Bodies of issues read in full or open on the watch, with the version they're from.
    pub bodies: BTreeMap<IssueId, (i64, String)>,
    /// Comments of issues read or open on the watch.
    pub comments: Table<Comment>,
    /// Queued and recent writes (D92).
    pub jobs: Table<WriteJob>,
    /// Charts (plan 10 §3).
    pub charts: Table<Chart>,
    /// The pinned documents of the workspace's docs repos (plan 14).
    pub documents: Table<circular_types::Document>,
    /// Live documents of the workspace's issues (plan 13).
    pub docs: Table<circular_types::live::Doc>,
    /// Pull requests of the workspace's review repos and those linked to its issues (plan 16).
    pub pulls: Table<PullHead>,
    /// Bodies of pull requests read in full or open on the watch, with the version they're from.
    pub pull_bodies: BTreeMap<PullId, (i64, String)>,
    /// Reviews of pull requests read in full or open on the watch.
    pub reviews: Table<PullReview>,
    /// Review threads of pull requests read in full or open on the watch.
    pub threads: Table<ReviewThread>,
    /// Review comments of pull requests read in full or open on the watch.
    pub review_comments: Table<ReviewComment>,
    /// Revisions of pull requests read in full or open on the watch.
    pub revisions: Table<PullRevision>,
    /// The caller's own state on pull requests (D150).
    pub viewers: Table<PullViewer>,
    index: Index,
    deleted: Tombstones,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Index {
    /// Items by status option; `None` is no status.
    by_status: BTreeMap<Option<OptionId>, Column>,
    item_of: BTreeMap<IssueId, ProjectItemId>,
    children: BTreeMap<IssueId, BTreeSet<IssueId>>,
    /// Issues each issue blocks.
    blocking: BTreeMap<IssueId, BTreeSet<IssueId>>,
    /// Issues by repo and number, for resolving references.
    numbered: BTreeMap<(RepoId, u64), IssueId>,
}

/// The seq each deleted object was deleted at, so a create or update replayed after its delete
/// can't bring it back.
///
/// A resumed watch can replay changes the snapshot already shows, since a snapshot's version
/// may trail what it read (plan 04 §5.1). In order, the replay ends where the snapshot was; out
/// of order or applied twice, a create after its delete would resurrect the object. Tombstones
/// last as long as the replica: a resync builds a new one.
#[derive(Clone, Debug, Default, PartialEq)]
struct Tombstones(BTreeMap<(ObjectType, String), i64>);

impl Tombstones {
    /// Whether `id` was deleted at `version` or later.
    fn buries<T: Spec>(&self, id: &T::Id, version: i64) -> bool {
        self.0
            .get(&(T::TYPE, id.as_ref().to_owned()))
            .is_some_and(|seq| *seq >= version)
    }

    /// Applies `e` to `table` if it's newer than the stored object and any delete of it.
    /// Returns the object it replaced or removed, and whether anything changed.
    fn apply<T: Spec>(
        &mut self,
        table: &mut Table<T>,
        e: Event<T>,
    ) -> (Option<Object<T>>, bool) {
        let seq = e.seq();
        match e {
            Event::Create { object, .. } | Event::Update { object, .. } => {
                self.upsert(table, object)
            }
            Event::Delete { id, .. } => {
                let held = table.get(&id).is_some_and(|o| o.version >= seq);
                if held || self.buries::<T>(&id, seq) {
                    return (None, false);
                }
                self.0.insert((T::TYPE, id.as_ref().to_owned()), seq);
                let old = table.remove(&id);
                let changed = old.is_some();
                (old, changed)
            }
        }
    }

    /// Stores `o` unless the table holds this version or a newer one, or `o` was deleted since.
    fn upsert<T: Spec>(
        &mut self,
        table: &mut Table<T>,
        o: Object<T>,
    ) -> (Option<Object<T>>, bool) {
        let held = table.get(&o.id).is_some_and(|x| x.version >= o.version);
        if held || self.buries::<T>(&o.id, o.version) {
            return (None, false);
        }
        // Newer than its delete: it was created again.
        self.0.remove(&(T::TYPE, o.id.as_ref().to_owned()));
        (table.insert(o.id.clone(), o), true)
    }
}
impl Replica {
    /// A replica from a snapshot's lines, `header` first. Fails with `client_decode` if the
    /// header is missing.
    pub fn load(lines: impl IntoIterator<Item = SnapshotLine>) -> Result<Self> {
        let mut lines = lines.into_iter();
        let Some(SnapshotLine::Header { version, .. }) = lines.next() else {
            return Err(Error::Decode("a snapshot starts with its header".into()));
        };
        let mut r = Self {
            version,
            ..Self::default()
        };
        for line in lines {
            r.put(line);
        }
        Ok(r)
    }

    /// The workspace's id, once loaded.
    pub fn workspace_id(&self) -> Option<&WorkspaceId> {
        self.workspace.as_ref().map(|w| &w.id)
    }

    /// Applies a watch frame. Returns whether the replica changed.
    pub fn apply(&mut self, frame: &WatchFrame) -> bool {
        match frame {
            WatchFrame::Event { event } => {
                let seq = event.seq();
                let changed = self.event(event.clone());
                self.version = self.version.max(seq);
                changed
            }
            WatchFrame::Fill { object } => self.put(object.clone()),
            WatchFrame::CaughtUp { seq } | WatchFrame::Heartbeat { seq } => {
                self.version = self.version.max(*seq);
                false
            }
            WatchFrame::ResyncRequired { .. }
            | WatchFrame::Error { .. }
            | WatchFrame::DocState { .. }
            | WatchFrame::DocOps { .. }
            | WatchFrame::DocAck { .. }
            | WatchFrame::DocPresence { .. }
            | WatchFrame::DocClosed { .. } => false,
        }
    }

    /// The live document of `issue`'s description, if it has one.
    pub fn doc_of(&self, issue: &IssueId) -> Option<&Object<circular_types::live::Doc>> {
        self.docs.values().find(|d| d.spec.target.issue() == Some(issue))
    }

    /// Stores a full issue read with `GET …/issues/{id}`.
    pub fn put_issue(&mut self, issue: Object<Issue>) -> bool {
        self.full(issue)
    }

    /// Stores comments read with `GET …/issues/{id}/comments`.
    pub fn put_comments(&mut self, comments: impl IntoIterator<Item = Object<Comment>>) -> bool {
        let mut changed = false;
        for c in comments {
            changed |= self.deleted.upsert(&mut self.comments, c).1;
        }
        changed
    }

    /// Forgets an issue's body and comments, when the view showing it closes.
    pub fn forget_body(&mut self, issue: &IssueId) {
        self.bodies.remove(issue);
        self.comments
            .retain(|_, c| c.spec.subject != CommentSubject::Issue(issue.clone()));
    }

    // Indexes.

    /// The items in a status column, in board order.
    pub fn column(&self, status: Option<&OptionId>) -> impl Iterator<Item = &Object<ProjectItem>> {
        self.index
            .by_status
            .get(&status.cloned())
            .into_iter()
            .flatten()
            .filter_map(|(_, id)| self.items.get(id))
    }

    /// What the query language resolves against (D94), or `None` before the header.
    pub fn context<'a>(&'a self, me: Option<&'a UserId>, today: NaiveDate) -> Option<Context<'a>> {
        Some(Context {
            workspace: &self.workspace.as_ref()?.spec,
            issues: &self.issues,
            items: &self.items,
            repos: &self.repos,
            users: &self.users,
            labels: &self.labels,
            milestones: &self.milestones,
            me,
            today,
        })
    }

    /// The items whose issues pass `query`, in board order. Archived items are left out.
    pub fn filter(&self, query: &Resolved) -> Vec<&Object<ProjectItem>> {
        let mut out: Vec<&Object<ProjectItem>> = self
            .items
            .values()
            .filter(|i| !i.spec.archived)
            .filter(|i| {
                self.issues
                    .get(&i.spec.issue)
                    .is_some_and(|issue| query.matches(&i.spec.issue, &issue.spec, &i.spec))
            })
            .collect();
        out.sort_by(|a, b| a.spec.position.cmp(&b.spec.position));
        out
    }

    /// The item that holds `issue` in this workspace.
    pub fn item_of(&self, issue: &IssueId) -> Option<&Object<ProjectItem>> {
        self.items.get(self.index.item_of.get(issue)?)
    }

    /// Sub-issues of `parent` that are in the replica.
    pub fn children(&self, parent: &IssueId) -> impl Iterator<Item = &IssueId> {
        self.index.children.get(parent).into_iter().flatten()
    }

    /// Issues that `blocker` blocks.
    pub fn blocking(&self, blocker: &IssueId) -> impl Iterator<Item = &IssueId> {
        self.index.blocking.get(blocker).into_iter().flatten()
    }

    /// The issue `r` names: by its repo's name or a former one, then by the issue's former
    /// references (D60). `None` for an issue the replica doesn't hold.
    pub fn resolve(&self, r: &IssueRef) -> Option<IssueId> {
        let full = format!("{}/{}", r.owner, r.repo);
        let named = self.repos.values().filter(|o| {
            (o.spec.owner.eq_ignore_ascii_case(&r.owner) && o.spec.name.eq_ignore_ascii_case(&r.repo))
                || o.spec.former_names.iter().any(|f| f.eq_ignore_ascii_case(&full))
        });
        for repo in named {
            if let Some(id) = self.index.numbered.get(&(repo.id.clone(), r.number)) {
                return Some(id.clone());
            }
        }
        self.issues
            .values()
            .find(|i| i.spec.former_refs.iter().any(|f| f.same_issue(r)))
            .map(|i| i.id.clone())
    }

    /// The reference that names `issue` now, `owner/repo#n`.
    pub fn issue_ref(&self, issue: &IssueId) -> Option<IssueRef> {
        let head = &self.issues.get(issue)?.spec;
        let repo = &self.repos.get(&head.repo)?.spec;
        Some(IssueRef {
            owner: repo.owner.clone(),
            repo: repo.name.clone(),
            number: head.number,
        })
    }

    /// Jobs that haven't finished, oldest first.
    pub fn active_jobs(&self) -> impl Iterator<Item = &Object<WriteJob>> {
        self.jobs.values().filter(|j| !j.spec.is_finished())
    }

    /// Comments on `issue`, oldest first.
    pub fn comments_on(&self, issue: &IssueId) -> Vec<&Object<Comment>> {
        let mut v: Vec<_> = self
            .comments
            .values()
            .filter(|c| c.spec.subject.issue() == Some(issue))
            .collect();
        v.sort_by(|a, b| {
            (a.spec.github_created_at, &a.id).cmp(&(b.spec.github_created_at, &b.id))
        });
        v
    }

    // Pull requests (plan 16).

    /// Stores a pull request read with `GET …/pulls/{id}`.
    pub fn put_pull(&mut self, pull: Object<PullRequest>) -> bool {
        self.full_pull(pull)
    }

    /// Stores everything `GET …/pulls/{id}/detail` returns.
    pub fn put_pull_detail(&mut self, detail: PullDetail) -> bool {
        let mut changed = self.full_pull(detail.pull);
        for o in detail.reviews {
            changed |= self.deleted.upsert(&mut self.reviews, o).1;
        }
        for o in detail.threads {
            changed |= self.deleted.upsert(&mut self.threads, o).1;
        }
        for o in detail.comments {
            changed |= self.deleted.upsert(&mut self.review_comments, o).1;
        }
        for o in detail.revisions {
            changed |= self.deleted.upsert(&mut self.revisions, o).1;
        }
        changed | self.put_comments(detail.conversation)
    }

    /// Stores what a pull request write answered (plan 16 §9): what GitHub holds now, so it
    /// can show before the stream brings it.
    pub fn put_pull_write(&mut self, r: circular_types::PullWriteResult) -> bool {
        let mut changed = self.full_pull(r.pull);
        if let Some(v) = r.viewer {
            changed |= self.put_viewer(v);
        }
        for o in r.reviews {
            changed |= self.deleted.upsert(&mut self.reviews, o).1;
        }
        for o in r.threads {
            changed |= self.deleted.upsert(&mut self.threads, o).1;
        }
        for o in r.comments {
            changed |= self.deleted.upsert(&mut self.review_comments, o).1;
        }
        changed
    }

    /// Stores the caller's viewer of a pull request, read with `GET …/pulls/{id}/viewer`.
    pub fn put_viewer(&mut self, viewer: Object<PullViewer>) -> bool {
        self.deleted.upsert(&mut self.viewers, viewer).1
    }

    /// The caller's own state on `pull`: viewed marks, the pending review and what GitHub lets
    /// them do (D150).
    pub fn viewer_of(&self, pull: &PullId) -> Option<&Object<PullViewer>> {
        self.viewers.values().find(|v| v.spec.pull == *pull)
    }

    /// How the workspace classifies `user` as a reviewer (D158), from the workspace's AI
    /// reviewer list as it is now: unknown users are human. Prefer this to the served
    /// [`User::reviewer`], which a change to the list doesn't resend.
    pub fn reviewer_kind(&self, user: &UserId) -> ReviewerKind {
        let ai = self
            .workspace
            .as_ref()
            .and_then(|w| w.spec.reviews.as_ref())
            .map_or(&[][..], |r| r.ai_reviewers.as_slice());
        self.users
            .get(user)
            .map_or(ReviewerKind::Human, |u| ReviewerKind::of(&u.spec, ai))
    }

    /// Forgets a pull request's body, reviews, threads, comments and revisions, when the view
    /// showing it closes. Its head stays.
    pub fn forget_pull(&mut self, pull: &PullId) {
        self.pull_bodies.remove(pull);
        self.reviews.retain(|_, o| o.spec.pull != *pull);
        self.threads.retain(|_, o| o.spec.pull != *pull);
        self.review_comments.retain(|_, o| o.spec.pull != *pull);
        self.revisions.retain(|_, o| o.spec.pull != *pull);
        self.comments
            .retain(|_, c| c.spec.subject != CommentSubject::Pull(pull.clone()));
    }

    /// Pull requests that close `issue` on merge, newest first.
    pub fn pulls_closing(&self, issue: &IssueId) -> Vec<&Object<PullHead>> {
        let mut v: Vec<_> = self
            .pulls
            .values()
            .filter(|p| p.spec.closes.contains(issue))
            .collect();
        v.sort_by_key(|p| std::cmp::Reverse(p.spec.github_created_at));
        v
    }

    /// The pull request numbered `number` in `repo`.
    pub fn pull_numbered(&self, repo: &RepoId, number: u64) -> Option<&Object<PullHead>> {
        self.pulls.values().find(|p| &p.spec.repo == repo && p.spec.number == number)
    }

    /// The open pull requests that change `path` of `repo`, or in which it is being edited,
    /// by number (D181).
    pub fn doc_pulls(&self, repo: &RepoId, path: &str) -> Vec<&Object<PullHead>> {
        let mut v: Vec<_> = self
            .pulls
            .values()
            .filter(|p| p.spec.is_open() && &p.spec.repo == repo)
            .filter(|p| p.spec.changes_doc(path).is_some() || self.edited_in(&p.spec, path))
            .collect();
        v.sort_by_key(|p| p.spec.number);
        v
    }

    /// Whether `path` has a live document on `pull`'s head branch.
    fn edited_in(&self, pull: &PullHead, path: &str) -> bool {
        let target = circular_types::live::Target::RepoFile {
            repo: pull.repo.clone(),
            branch: pull.head.name.clone(),
            path: path.to_owned(),
        };
        let key = target.key();
        self.docs.values().any(|d| d.spec.doc_key == key)
    }

    /// The documents only open pull requests have (D180): Markdown files they add under the
    /// pinned folders of `docs`, and files a live document edits on a pull request's branch
    /// before its revision lists them. Each comes with the pull requests that have it, by
    /// number; sorted by repo and path.
    pub fn pull_documents(&self, docs: &DocsConfig) -> Vec<PullDocument> {
        let mut found: BTreeMap<(RepoId, String), BTreeSet<u64>> = BTreeMap::new();
        let open: Vec<&PullHead> = self
            .pulls
            .values()
            .map(|p| &p.spec)
            .filter(|p| p.is_open() && docs.covers(&p.repo))
            .collect();
        for pull in &open {
            for change in pull.docs.iter().filter(|c| c.status == FileStatus::Added) {
                found.entry((pull.repo.clone(), change.path.clone())).or_default().insert(pull.number);
            }
        }
        for doc in self.docs.values() {
            let circular_types::live::Target::RepoFile { repo, branch, path } = &doc.spec.target else {
                continue;
            };
            let on = open.iter().find(|p| &p.repo == repo && &p.head.name == branch);
            if let Some(pull) = on {
                found.entry((repo.clone(), path.clone())).or_default().insert(pull.number);
            }
        }
        found
            .into_iter()
            .filter(|((repo, path), _)| docs.pinned(repo, path))
            .filter(|((repo, path), _)| !self.documents.values().any(|d| &d.spec.repo == repo && &d.spec.path == path))
            .map(|((repo, path), pulls)| PullDocument { repo, path, pulls: pulls.into_iter().collect() })
            .collect()
    }

    /// Conversation comments on `pull`, oldest first.
    pub fn comments_on_pull(&self, pull: &PullId) -> Vec<&Object<Comment>> {
        let mut v: Vec<_> = self
            .comments
            .values()
            .filter(|c| c.spec.subject.pull() == Some(pull))
            .collect();
        v.sort_by(|a, b| {
            (a.spec.github_created_at, &a.id).cmp(&(b.spec.github_created_at, &b.id))
        });
        v
    }

    /// Review threads on `pull`, by path, then line, then id.
    pub fn threads_on(&self, pull: &PullId) -> Vec<&Object<ReviewThread>> {
        let mut v: Vec<_> = self.threads.values().filter(|t| t.spec.pull == *pull).collect();
        v.sort_by(|a, b| (&a.spec.path, &a.id).cmp(&(&b.spec.path, &b.id)));
        v
    }

    /// The pull requests that pass `query`, most recently updated first.
    pub fn filter_pulls(&self, query: &Resolved) -> Vec<&Object<PullHead>> {
        let mut v: Vec<_> = self
            .pulls
            .values()
            .filter(|p| query.matches_pull_with(&p.spec, self.viewer_of(&p.id).map(|v| &v.spec)))
            .collect();
        v.sort_by_key(|p| std::cmp::Reverse(p.spec.github_updated_at));
        v
    }

    // Reducers.

    fn put(&mut self, line: SnapshotLine) -> bool {
        match line {
            SnapshotLine::Header { .. } | SnapshotLine::End { .. } => false,
            SnapshotLine::Workspace(w) => {
                if self.workspace.as_ref().is_some_and(|x| x.version >= w.version) {
                    return false;
                }
                self.workspace = Some(w);
                true
            }
            SnapshotLine::Member(m) => self.deleted.upsert(&mut self.members, m).1,
            SnapshotLine::ProjectItem(i) => {
                let new = i.clone();
                let (old, changed) = self.deleted.upsert(&mut self.items, i);
                if changed {
                    self.reindex_item(old.as_ref(), Some(&new));
                }
                changed
            }
            SnapshotLine::Issue(i) => {
                let new = i.clone();
                let (old, changed) = self.deleted.upsert(&mut self.issues, i);
                if changed {
                    self.reindex_issue(old.as_ref(), Some(&new));
                }
                changed
            }
            SnapshotLine::Repo(o) => self.deleted.upsert(&mut self.repos, o).1,
            SnapshotLine::User(o) => self.deleted.upsert(&mut self.users, o).1,
            SnapshotLine::Label(o) => self.deleted.upsert(&mut self.labels, o).1,
            SnapshotLine::Milestone(o) => self.deleted.upsert(&mut self.milestones, o).1,
            SnapshotLine::WriteJob(o) => self.deleted.upsert(&mut self.jobs, o).1,
            SnapshotLine::Chart(o) => self.deleted.upsert(&mut self.charts, o).1,
            SnapshotLine::Doc(o) => self.deleted.upsert(&mut self.docs, o).1,
            SnapshotLine::Document(o) => self.deleted.upsert(&mut self.documents, o).1,
            SnapshotLine::PullRequest(o) => self.deleted.upsert(&mut self.pulls, o).1,
            SnapshotLine::PullReview(o) => self.deleted.upsert(&mut self.reviews, o).1,
            SnapshotLine::ReviewThread(o) => self.deleted.upsert(&mut self.threads, o).1,
            SnapshotLine::ReviewComment(o) => self.deleted.upsert(&mut self.review_comments, o).1,
            SnapshotLine::PullRevision(o) => self.deleted.upsert(&mut self.revisions, o).1,
            SnapshotLine::PullViewer(o) => self.deleted.upsert(&mut self.viewers, o).1,
        }
    }

    fn event(&mut self, e: AnyEvent) -> bool {
        match e {
            AnyEvent::Workspace(e) => {
                let seq = e.seq();
                if self.workspace.as_ref().is_some_and(|w| w.version >= seq) {
                    return false;
                }
                self.workspace = e.object().cloned();
                true
            }
            AnyEvent::Member(e) => self.deleted.apply(&mut self.members, e).1,
            AnyEvent::ProjectItem(e) => {
                let new = e.object().cloned();
                let (old, changed) = self.deleted.apply(&mut self.items, e);
                if !changed {
                    return false;
                }
                self.reindex_item(old.as_ref(), new.as_ref());
                // An item leaving the workspace takes its issue with it (plan 04 §5.3).
                if new.is_none()
                    && let Some(old) = old
                {
                    let issue = old.spec.issue;
                    if let Some(head) = self.issues.remove(&issue) {
                        self.reindex_issue(Some(&head), None);
                    }
                    self.forget_body(&issue);
                }
                true
            }
            AnyEvent::Issue(e) => {
                let new = e.object().cloned();
                let (old, changed) = self.deleted.apply(&mut self.issues, e);
                if changed {
                    self.reindex_issue(old.as_ref(), new.as_ref());
                }
                changed
            }
            AnyEvent::IssueFull(e) => match e {
                Event::Create { object, .. } | Event::Update { object, .. } => self.full(object),
                Event::Delete { seq, id } => self.event(AnyEvent::Issue(Event::Delete { seq, id })),
            },
            AnyEvent::Comment(e) => self.deleted.apply(&mut self.comments, e).1,
            AnyEvent::Repo(e) => self.deleted.apply(&mut self.repos, e).1,
            AnyEvent::User(e) => self.deleted.apply(&mut self.users, e).1,
            AnyEvent::Label(e) => self.deleted.apply(&mut self.labels, e).1,
            AnyEvent::Milestone(e) => self.deleted.apply(&mut self.milestones, e).1,
            AnyEvent::WriteJob(e) => self.deleted.apply(&mut self.jobs, e).1,
            AnyEvent::Chart(e) => self.deleted.apply(&mut self.charts, e).1,
            AnyEvent::Doc(e) => self.deleted.apply(&mut self.docs, e).1,
            AnyEvent::Document(e) => self.deleted.apply(&mut self.documents, e).1,
            AnyEvent::PullRequest(e) => {
                let gone = matches!(e, Event::Delete { .. }).then(|| e.id().clone());
                let changed = self.deleted.apply(&mut self.pulls, e).1;
                if let Some(id) = gone.filter(|_| changed) {
                    self.forget_pull(&id);
                }
                changed
            }
            AnyEvent::PullRequestFull(e) => match e {
                Event::Create { object, .. } | Event::Update { object, .. } => self.full_pull(object),
                Event::Delete { seq, id } => self.event(AnyEvent::PullRequest(Event::Delete { seq, id })),
            },
            AnyEvent::PullReview(e) => self.deleted.apply(&mut self.reviews, e).1,
            AnyEvent::ReviewThread(e) => self.deleted.apply(&mut self.threads, e).1,
            AnyEvent::ReviewComment(e) => self.deleted.apply(&mut self.review_comments, e).1,
            AnyEvent::PullRevision(e) => self.deleted.apply(&mut self.revisions, e).1,
            AnyEvent::PullViewer(e) => self.deleted.apply(&mut self.viewers, e).1,
        }
    }

    fn full_pull(&mut self, pull: Object<PullRequest>) -> bool {
        let stale_body = self
            .pull_bodies
            .get(&pull.id)
            .is_some_and(|(v, _)| *v >= pull.version);
        if !stale_body {
            self.pull_bodies
                .insert(pull.id.clone(), (pull.version, pull.spec.body.clone()));
        }
        let changed = self.deleted.upsert(&mut self.pulls, pull.into()).1;
        changed || !stale_body
    }

    fn full(&mut self, issue: Object<Issue>) -> bool {
        let stale_body = self
            .bodies
            .get(&issue.id)
            .is_some_and(|(v, _)| *v >= issue.version);
        if !stale_body {
            self.bodies
                .insert(issue.id.clone(), (issue.version, issue.spec.prose.clone()));
        }
        let head: Object<IssueHead> = issue.into();
        let new = head.clone();
        let (old, changed) = self.deleted.upsert(&mut self.issues, head);
        if changed {
            self.reindex_issue(old.as_ref(), Some(&new));
        }
        changed || !stale_body
    }

    fn reindex_item(&mut self, old: Option<&Object<ProjectItem>>, new: Option<&Object<ProjectItem>>) {
        let ix = &mut self.index;
        if let Some(o) = old {
            if let Some(col) = ix.by_status.get_mut(&o.spec.status) {
                col.remove(&(o.spec.position.clone(), o.id.clone()));
            }
            if ix.item_of.get(&o.spec.issue) == Some(&o.id) {
                ix.item_of.remove(&o.spec.issue);
            }
        }
        if let Some(n) = new {
            ix.by_status
                .entry(n.spec.status.clone())
                .or_default()
                .insert((n.spec.position.clone(), n.id.clone()));
            ix.item_of.insert(n.spec.issue.clone(), n.id.clone());
        }
    }

    fn reindex_issue(&mut self, old: Option<&Object<IssueHead>>, new: Option<&Object<IssueHead>>) {
        let ix = &mut self.index;
        if let Some(o) = old {
            if let Some(p) = &o.spec.parent
                && let Some(set) = ix.children.get_mut(p)
            {
                set.remove(&o.id);
            }
            for b in &o.spec.blocked_by {
                if let Some(set) = ix.blocking.get_mut(b) {
                    set.remove(&o.id);
                }
            }
            let key = (o.spec.repo.clone(), o.spec.number);
            if ix.numbered.get(&key) == Some(&o.id) {
                ix.numbered.remove(&key);
            }
        }
        if let Some(n) = new {
            if let Some(p) = &n.spec.parent {
                ix.children.entry(p.clone()).or_default().insert(n.id.clone());
            }
            for b in &n.spec.blocked_by {
                ix.blocking.entry(b.clone()).or_default().insert(n.id.clone());
            }
            ix.numbered
                .insert((n.spec.repo.clone(), n.spec.number), n.id.clone());
        }
    }
}

/// A document only open pull requests have (plan 18): a Markdown file they add under a pinned
/// folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullDocument {
    pub repo: RepoId,
    pub path: String,
    /// The pull requests that have it, by number.
    pub pulls: Vec<u64>,
}
