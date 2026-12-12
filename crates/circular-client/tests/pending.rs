//! The optimistic overlay (plan 05 §7).

use chrono::{DateTime, Utc};
use circular_client::{Pending, Replica};
use circular_types::api::{AnyEvent, IssueHead, SnapshotLine, WatchFrame};
use circular_types::*;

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

fn head(id_: &str, version: i64, title: &str) -> Object<IssueHead> {
    obj(
        id(id_),
        version,
        IssueHead {
            repo: id("R_1"),
            number: 1,
            former_refs: Vec::new(),
            title: title.into(),
            meta: MetaState::Absent,
            state: IssueState::Open,
            author: None,
            assignees: Vec::new(),
            labels: Vec::new(),
            milestone: None,
            issue_type: None,
            parent: None,
            sub_issues: Vec::new(),
            blocked_by: Vec::new(),
            comment_count: 0,
            github_created_at: t(),
            github_updated_at: t(),
            closed_at: None,
        },
    )
}

fn item(id_: &str, version: i64, issue: &str, status: &str, position: &str) -> Object<ProjectItem> {
    obj(
        id(id_),
        version,
        ProjectItem {
            workspace: id("ws_1"),
            issue: id(issue),
            status: Some(id(status)),
            priority: None,
            estimate: None,
            start: None,
            target: None,
            cycle: None,
            position: position.into(),
            fields: Default::default(),
            archived: false,
        },
    )
}

fn replica() -> Replica {
    Replica::load([
        SnapshotLine::Header {
            version: 3,
            workspace: id("ws_1"),
        },
        SnapshotLine::ProjectItem(item("PVTI_1", 1, "I_1", "todo", "a1")),
        SnapshotLine::ProjectItem(item("PVTI_2", 2, "I_2", "todo", "a2")),
        SnapshotLine::ProjectItem(item("PVTI_3", 2, "I_3", "todo", "a3")),
        SnapshotLine::Issue(head("I_1", 1, "One")),
        SnapshotLine::Issue(head("I_2", 2, "Two")),
        SnapshotLine::Issue(head("I_3", 3, "Three")),
        SnapshotLine::End { count: 6 },
    ])
    .unwrap()
}

fn title(t: &str) -> IssuePatch {
    IssuePatch {
        title: Some(t.into()),
        ..IssuePatch::default()
    }
}

fn update<T: Spec>(o: Object<T>) -> Event<T> {
    Event::Update {
        seq: o.version,
        object: o,
    }
}

#[test]
fn overlay_applies_in_order_and_undoes() {
    let r = replica();
    let i1: IssueId = id("I_1");
    let mut p = Pending::default();
    let a = p.apply(&r, &i1, title("A")).unwrap();
    let b = p
        .apply(
            &r,
            &i1,
            IssuePatch {
                status: Some(Some(id("doing"))),
                ..title("B")
            },
        )
        .unwrap();
    let view = p.view(&r, &i1).unwrap();
    assert_eq!(view.issue.title, "B");
    assert_eq!(view.item.status, Some(id("doing")));
    // The replica itself is untouched.
    assert_eq!(r.issues[&i1].spec.title, "One");

    // Each undo restores what that edit replaced.
    assert_eq!(p.undo(b).unwrap().1.title.as_deref(), Some("A"));
    assert_eq!(p.undo(b).unwrap().1.status, Some(Some(id("todo"))));
    assert_eq!(p.undo(a).unwrap().1.title.as_deref(), Some("One"));
    assert!(p.apply(&r, &id("I_missing"), title("x")).is_none());
}

#[test]
fn failure_rolls_back() {
    let r = replica();
    let i1: IssueId = id("I_1");
    let mut p = Pending::default();
    let a = p.apply(&r, &i1, title("A")).unwrap();
    p.resolve(a, Err::<&WriteResult, ()>(()));
    assert_eq!(p.view(&r, &i1).unwrap().issue.title, "One");
    assert!(p.is_empty());
}

#[test]
fn success_holds_until_the_replica_catches_up() {
    let mut r = replica();
    let i1: IssueId = id("I_1");
    let mut p = Pending::default();
    let a = p.apply(&r, &i1, title("A")).unwrap();
    let answer = WriteResult {
        issue: head("I_1", 7, "A"),
        item: item("PVTI_1", 1, "I_1", "todo", "a1"),
    };
    p.resolve(a, Ok::<_, ()>(&answer));
    p.settle(&r);
    assert!(p.touches(&i1), "dropped before the replica caught up");
    assert_eq!(p.view(&r, &i1).unwrap().issue.title, "A");

    r.apply(&WatchFrame::Event {
        event: AnyEvent::Issue(update(head("I_1", 7, "A"))),
    });
    p.settle(&r);
    assert!(p.is_empty());
    assert_eq!(p.view(&r, &i1).unwrap().issue.title, "A");
}

#[test]
fn moves_and_bodies() {
    let mut r = replica();
    let i1: IssueId = id("I_1");
    r.bodies.insert(i1.clone(), (1, "Old".into()));
    let mut p = Pending::default();

    // After I_2: between I_2 and I_3.
    let m = p
        .apply(
            &r,
            &i1,
            IssuePatch {
                position: Some(Move {
                    after: Some(id("I_2")),
                }),
                body: Some(BodyEdit {
                    base: "Old".into(),
                    prose: "New".into(),
                }),
                ..IssuePatch::default()
            },
        )
        .unwrap();
    let view = p.view(&r, &i1).unwrap();
    assert!(view.item.position.as_str() > "a2" && view.item.position.as_str() < "a3");
    assert_eq!(view.prose.as_deref(), Some("New"));

    // Undo moves it back to the top and restores the prose, with the edit as its base.
    let (_, undo) = p.undo(m).unwrap();
    assert_eq!(undo.position, Some(Move { after: None }));
    assert_eq!(
        undo.body,
        Some(BodyEdit {
            base: "New".into(),
            prose: "Old".into(),
        })
    );
}

/// A created issue shows as a draft until the replica holds the real one (D103).
#[test]
fn drafts_show_until_the_issue_arrives() {
    let mut r = replica();
    let mut p = Pending::default();
    let create = CreateIssue {
        repo: id("R_1"),
        title: "New".into(),
        prose: String::new(),
        patch: IssuePatch {
            status: Some(Some(id("doing"))),
            ..IssuePatch::default()
        },
    };
    let draft = p.draft(&r, &create, &id("ws_1"), t());
    let view = p.view(&r, &draft).unwrap();
    assert_eq!(view.issue.title, "New");
    assert_eq!(view.item.status, Some(id("doing")));
    assert!(p.is_draft(&draft));
    // At the top, where the server puts a created issue.
    assert!(r.items.values().all(|o| view.item.position < o.spec.position));
    assert_eq!(p.drafts().count(), 1);
    // A draft isn't on GitHub, so it takes no edits.
    assert!(p.apply(&r, &draft, title("x")).is_none());

    // Created: shown until the replica has the issue and its item.
    let answer = WriteResult {
        issue: head("I_4", 9, "New"),
        item: item("PVTI_4", 9, "I_4", "doing", "a3"),
    };
    p.created(&draft, Ok::<_, ()>(&answer));
    p.settle(&r);
    assert!(p.is_draft(&draft));
    r.apply(&WatchFrame::Event {
        event: AnyEvent::Issue(update(head("I_4", 9, "New"))),
    });
    r.apply(&WatchFrame::Event {
        event: AnyEvent::ProjectItem(update(item("PVTI_4", 9, "I_4", "doing", "a3"))),
    });
    p.settle(&r);
    assert!(p.is_empty());

    // A failure drops the draft at once.
    let failed = p.draft(&r, &create, &id("ws_1"), t());
    p.created(&failed, Err::<&WriteResult, ()>(()));
    assert!(p.view(&r, &failed).is_none());
}

/// A bulk edit's entries go when its job is done, whatever versions the replica reached.
#[test]
fn discard_drops_an_edit() {
    let r = replica();
    let i1: IssueId = id("I_1");
    let mut p = Pending::default();
    let a = p.apply(&r, &i1, title("A")).unwrap();
    p.discard(a);
    assert!(p.is_empty());
    assert_eq!(p.view(&r, &i1).unwrap().issue.title, "One");
}

/// A card placed after another pending move lands after where that card shows, as a board
/// drop of several cards needs (plan 08 §8.5).
#[test]
fn moves_chain_against_the_overlay() {
    let r = replica();
    let (i1, i2, i3): (IssueId, IssueId, IssueId) = (id("I_1"), id("I_2"), id("I_3"));
    let after = |a: &IssueId| IssuePatch {
        position: Some(Move { after: Some(a.clone()) }),
        ..IssuePatch::default()
    };
    let mut p = Pending::default();
    p.apply(&r, &i1, after(&i3)).unwrap();
    let second = p.apply(&r, &i2, after(&i1)).unwrap();
    let key = |i: &IssueId| p.view(&r, i).unwrap().item.position;
    assert!(key(&i3) < key(&i1) && key(&i1) < key(&i2), "{} {} {}", key(&i3), key(&i1), key(&i2));
    // Undoing the second puts I_2 back first: I_1 no longer shows before it.
    let (_, undo) = p.undo(second).unwrap();
    assert_eq!(undo.position, Some(Move { after: None }));
}
