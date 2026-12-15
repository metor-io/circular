//! Pull request writes in the optimistic overlay (plan 16 §9, D103).

use chrono::{DateTime, Utc};
use circular_client::{Pending, PullEdit, Replica};
use circular_types::api::{AnyEvent, SnapshotLine, WatchFrame};
use circular_types::pull::{MergeMethod, QueueState};
use circular_types::pull::{PullHead, PullViewer, ThreadSubject, ViewedState};
use circular_types::review::{
    EnableAutoMerge, Enqueue, MarkViewed, MergePull, NewReply, NewThread, ReviewEvent, SubmitReview,
};
use circular_types::*;
use serde_json::json;

fn t() -> DateTime<Utc> {
    "2026-12-12T10:00:00Z".parse().unwrap()
}

fn obj<T: Spec>(id: T::Id, version: i64, spec: T) -> Object<T> {
    Object {
        id,
        version,
        created_at: t(),
        updated_at: t(),
        derived: Default::default(),
        spec,
    }
}

fn id<T: From<String>>(s: &str) -> T {
    T::from(s.to_owned())
}

fn head(title: &str) -> PullHead {
    serde_json::from_value(json!({
        "repo": "R_1", "number": 9, "title": title, "state": "open", "draft": false,
        "base": {"name": "main", "oid": "b"}, "head": {"name": "fix", "oid": "h"},
        "requests": [{"reviewer": {"user": "U_bob"}}],
        "changed_files": 2, "additions": 1, "deletions": 0, "mergeable": "mergeable",
        "comment_count": 0,
        "github_created_at": "2026-12-01T00:00:00Z", "github_updated_at": "2026-12-10T00:00:00Z",
    }))
    .unwrap()
}

fn viewer(version: i64, marks: serde_json::Value) -> Object<PullViewer> {
    obj(
        id("pvw_01JF8ZQK3V7W9X2Y4Z6A8B0C1D"),
        version,
        serde_json::from_value(json!({
            "owner": "U_me", "pull": "PR_1", "viewed": marks,
            "can": {"update": true, "merge_as_admin": false, "enable_auto_merge": false,
                    "apply_suggestions": false},
            "permission": "write", "head": "h",
            "read_at": "2026-12-12T10:00:00Z", "opened_at": "2026-12-12T10:00:00Z"}))
        .unwrap(),
    )
}

fn thread(version: i64, resolved: bool) -> Object<ReviewThread> {
    obj(
        id("PRRT_1"),
        version,
        ReviewThread {
            pull: id("PR_1"),
            path: "a.rs".into(),
            subject: ThreadSubject::File,
            original: ThreadSubject::File,
            original_commit: None,
            outdated: false,
            resolved,
            resolved_by: None,
            comments: Vec::new(),
        },
    )
}

fn replica() -> Replica {
    Replica::load([
        SnapshotLine::Header {
            version: 3,
            workspace: id("ws_1"),
        },
        SnapshotLine::PullRequest(obj(id("PR_1"), 2, head("Fix"))),
        SnapshotLine::PullViewer(viewer(2, json!({"a.rs": "viewed", "b.rs": "unviewed"}))),
        SnapshotLine::ReviewThread(thread(2, false)),
        SnapshotLine::End { count: 3 },
    ])
    .unwrap()
}

fn answer(pull_version: i64, viewer: Option<Object<PullViewer>>) -> PullWriteResult {
    PullWriteResult {
        pull: obj(
            id("PR_1"),
            pull_version,
            PullRequest {
                fields: head("Fix"),
                body: String::new(),
                body_at: None,
            },
        ),
        viewer,
        reviews: Vec::new(),
        threads: Vec::new(),
        comments: Vec::new(),
    }
}

fn update<T: Spec>(o: Object<T>) -> Event<T> {
    Event::Update {
        seq: o.version,
        object: o,
    }
}

#[test]
fn patch_and_reviewers_show_at_once_and_undo() {
    let r = replica();
    let pr: PullId = id("PR_1");
    let me: UserId = id("U_me");
    let mut p = Pending::default();
    let patch = PullPatch {
        title: Some("Better".into()),
        draft: Some(true),
        ..PullPatch::default()
    };
    let a = p.apply_pull(&r, &pr, PullEdit::Patch(patch), &me, t()).unwrap();
    let edit = circular_types::review::ReviewersEdit {
        add: circular_types::review::ReviewerSet {
            users: vec![id("U_cat")],
            teams: Vec::new(),
        },
        remove: circular_types::review::ReviewerSet {
            users: vec![id("U_bob")],
            teams: Vec::new(),
        },
    };
    let b = p.apply_pull(&r, &pr, PullEdit::Reviewers(edit), &me, t()).unwrap();
    let (shown, _) = p.pull(&r, &pr).unwrap();
    assert_eq!(shown.title, "Better");
    assert!(shown.draft);
    assert_eq!(shown.requests.len(), 1);
    assert_eq!(r.pulls[&pr].spec.title, "Fix", "the replica is untouched");

    let Some((_, PullEdit::Patch(undo))) = p.undo_pull(a) else {
        panic!("a patch undoes with a patch");
    };
    assert_eq!(undo.title.as_deref(), Some("Fix"));
    assert_eq!(undo.draft, Some(false));
    let Some((_, PullEdit::Reviewers(undo))) = p.undo_pull(b) else {
        panic!("a reviewers edit undoes with one");
    };
    assert_eq!(undo.add.users, [id::<UserId>("U_bob")]);
    assert_eq!(undo.remove.users, [id::<UserId>("U_cat")]);
    assert!(p.apply_pull(&r, &id("PR_missing"), PullEdit::Discard, &me, t()).is_none());
}

#[test]
fn failure_rolls_back_and_success_waits_for_the_replica() {
    let mut r = replica();
    let pr: PullId = id("PR_1");
    let me: UserId = id("U_me");
    let mut p = Pending::default();
    let resolve = PullEdit::Resolve {
        thread: id("PRRT_1"),
        resolved: true,
    };
    let a = p.apply_pull(&r, &pr, resolve.clone(), &me, t()).unwrap();
    assert!(p.thread(&r, &id("PRRT_1")).unwrap().resolved);
    p.resolve_pull(a, Err::<&PullWriteResult, ()>(()));
    assert!(!p.thread(&r, &id("PRRT_1")).unwrap().resolved);
    assert!(p.is_empty());

    let b = p.apply_pull(&r, &pr, resolve, &me, t()).unwrap();
    let mut ok = answer(2, None);
    ok.threads.push(thread(5, true));
    p.resolve_pull(b, Ok::<_, ()>(&ok));
    p.settle(&r);
    assert!(p.touches_pull(&pr), "dropped before the replica caught up");
    r.apply(&WatchFrame::Event {
        event: AnyEvent::ReviewThread(update(thread(5, true))),
    });
    p.settle(&r);
    assert!(p.is_empty());
    assert!(p.thread(&r, &id("PRRT_1")).unwrap().resolved);
}

#[test]
fn viewed_marks_and_drafts_show_in_the_viewer() {
    let mut r = replica();
    let pr: PullId = id("PR_1");
    let me: UserId = id("U_me");
    let mut p = Pending::default();
    let marks = PullEdit::Viewed(MarkViewed {
        paths: vec!["a.rs".into(), "b.rs".into()],
        viewed: true,
    });
    let a = p.apply_pull(&r, &pr, marks, &me, t()).unwrap();
    let shown = p.viewer(&r, &pr).unwrap();
    assert_eq!(shown.viewed_count(), (2, 2));
    // Only b.rs changed, so only b.rs goes back.
    let Some((_, PullEdit::Viewed(undo))) = p.undo_pull(a) else {
        panic!("viewed marks undo");
    };
    assert_eq!(undo.paths, ["b.rs"]);
    assert!(!undo.viewed);

    let draft = PullEdit::DraftThread(NewThread {
        path: "a.rs".into(),
        subject: ThreadSubject::File,
        body: "Why?".into(),
    });
    let b = p.apply_pull(&r, &pr, draft, &me, t()).unwrap();
    let reply = PullEdit::Reply {
        thread: id("PRRT_1"),
        reply: NewReply {
            body: "Agreed".into(),
            pending: true,
        },
    };
    p.apply_pull(&r, &pr, reply, &me, t()).unwrap();
    let now = PullEdit::Reply {
        thread: id("PRRT_1"),
        reply: NewReply {
            body: "Posted".into(),
            pending: false,
        },
    };
    p.apply_pull(&r, &pr, now, &me, t()).unwrap();
    let pending = p.viewer(&r, &pr).unwrap().pending.unwrap();
    assert_eq!(pending.threads.len(), 1);
    assert_eq!(pending.threads[0].body, "Why?");
    assert_eq!(pending.replies.len(), 1);
    assert_eq!(p.replies(&r, &id("PRRT_1")), ["Posted"]);
    assert!(p.undo_pull(b).is_none(), "a draft isn't undone by another edit");

    // The answer's viewer holds the draft; once the replica has it, the stand-in goes.
    let mut held = viewer(6, json!({"a.rs": "viewed", "b.rs": "viewed"}));
    held.spec.pending = Some(circular_types::pull::PendingReview {
        id: "PRR_9".into(),
        body: String::new(),
        commit: "h".into(),
        threads: vec![circular_types::pull::PendingThread {
            id: "PRRC_9".into(),
            path: "a.rs".into(),
            subject: ThreadSubject::File,
            body: "Why?".into(),
            outdated: false,
            original_commit: None,
        }],
        replies: Vec::new(),
    });
    // The watch brings GitHub's copy before the answer: it shows once, not beside the
    // stand-in.
    r.put_pull_write(answer(2, Some(held.clone())));
    let early = p.viewer(&r, &pr).unwrap().pending.unwrap();
    assert_eq!(early.threads.len(), 1, "the draft shows once before the answer");
    assert_eq!(early.threads[0].id, "PRRC_9");
    p.resolve_pull(b, Ok::<_, ()>(&answer(2, Some(held))));
    let pending = p.viewer(&r, &pr).unwrap().pending.unwrap();
    assert_eq!(pending.id, "PRR_9");
    assert_eq!(pending.threads.len(), 1, "the draft shows once, not twice");

    // Submitting clears the drafts at once.
    let submit = PullEdit::Submit(SubmitReview {
        event: ReviewEvent::Approve,
        body: String::new(),
    });
    p.apply_pull(&r, &pr, submit, &me, t()).unwrap();
    assert!(p.viewer(&r, &pr).unwrap().pending.is_none());
    assert_eq!(
        r.viewer_of(&pr).unwrap().spec.viewed["b.rs"],
        ViewedState::Viewed
    );
}

#[test]
fn a_viewer_shows_before_the_replica_has_one() {
    let r = Replica::load([
        SnapshotLine::Header {
            version: 3,
            workspace: id("ws_1"),
        },
        SnapshotLine::PullRequest(obj(id("PR_1"), 2, head("Fix"))),
        SnapshotLine::End { count: 1 },
    ])
    .unwrap();
    let pr: PullId = id("PR_1");
    let mut p = Pending::default();
    assert!(p.viewer(&r, &pr).is_none());
    let marks = PullEdit::Viewed(MarkViewed {
        paths: vec!["a.rs".into()],
        viewed: true,
    });
    p.apply_pull(&r, &pr, marks, &id("U_me"), t()).unwrap();
    let v = p.viewer(&r, &pr).unwrap();
    assert_eq!(v.owner, id::<UserId>("U_me"));
    assert_eq!(v.viewed["a.rs"], ViewedState::Viewed);
}

#[test]
fn merging_queueing_and_auto_merge_show_at_once() {
    let r = replica();
    let pr: PullId = id("PR_1");
    let me: UserId = id("U_me");
    let mut p = Pending::default();
    let merge = MergePull {
        method: MergeMethod::Squash,
        expected_head: "h".into(),
        headline: None,
        body: None,
    };
    let m = p
        .apply_pull(&r, &pr, PullEdit::Merge(merge), &me, t())
        .unwrap();
    assert!(p.merging(&pr));
    assert!(p.undo_pull(m).is_none(), "a merge has no undo");
    p.resolve_pull(m, Err::<&PullWriteResult, ()>(()));
    assert!(!p.merging(&pr));

    let enqueue = Enqueue {
        expected_head: "h".into(),
        jump: false,
    };
    let q = p
        .apply_pull(&r, &pr, PullEdit::Enqueue(enqueue), &me, t())
        .unwrap();
    let auto = EnableAutoMerge {
        method: MergeMethod::Rebase,
        include_stack: false,
        expected_head: None,
    };
    let a = p
        .apply_pull(&r, &pr, PullEdit::EnableAutoMerge(auto), &me, t())
        .unwrap();
    let (shown, _) = p.pull(&r, &pr).unwrap();
    let queued = shown.queue.unwrap();
    assert_eq!((queued.position, queued.state), (0, QueueState::Queued));
    let auto = shown.auto_merge.unwrap();
    assert_eq!(
        (auto.method, auto.enabled_by),
        (MergeMethod::Rebase, Some(me.clone()))
    );
    assert!(matches!(p.undo_pull(q), Some((_, PullEdit::Dequeue))));
    assert!(matches!(
        p.undo_pull(a),
        Some((_, PullEdit::DisableAutoMerge))
    ));
}
