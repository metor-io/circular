//! The replica reducer (plan 04 §7, §9).

use chrono::{DateTime, Utc};
use circular_client::Replica;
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

fn ws() -> WorkspaceId {
    WorkspaceId::from("ws_1".to_owned())
}

fn issue(id: &str, version: i64, title: &str) -> Object<Issue> {
    obj(
        IssueId::from(id.to_owned()),
        version,
        Issue {
            repo: RepoId::from("R_1".to_owned()),
            number: 1,
            former_refs: Vec::new(),
            title: title.into(),
            prose: format!("{title} body"),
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

fn head(i: Object<Issue>) -> Object<IssueHead> {
    i.into()
}

fn item(id: &str, version: i64, issue: &str, status: Option<&str>, position: &str) -> Object<ProjectItem> {
    obj(
        ProjectItemId::from(id.to_owned()),
        version,
        ProjectItem {
            workspace: ws(),
            issue: IssueId::from(issue.to_owned()),
            status: status.map(|s| OptionId::from(s.to_owned())),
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

fn event(e: AnyEvent) -> WatchFrame {
    WatchFrame::Event { event: e }
}

/// Two items in Todo, positions out of id order, and their issues.
fn loaded() -> Replica {
    Replica::load([
        SnapshotLine::Header {
            version: 10,
            workspace: ws(),
        },
        SnapshotLine::ProjectItem(item("PVTI_a", 3, "I_1", Some("todo"), "b")),
        SnapshotLine::ProjectItem(item("PVTI_b", 4, "I_2", Some("todo"), "a")),
        SnapshotLine::Issue(head(issue("I_1", 5, "One"))),
        SnapshotLine::Issue(head(issue("I_2", 6, "Two"))),
        SnapshotLine::End { count: 4 },
    ])
    .unwrap()
}

fn column(r: &Replica, status: &str) -> Vec<String> {
    r.column(Some(&OptionId::from(status.to_owned())))
        .map(|i| i.id.as_str().to_owned())
        .collect()
}

#[test]
fn loads_a_snapshot() {
    let r = loaded();
    assert_eq!(r.version, 10);
    assert_eq!((r.items.len(), r.issues.len()), (2, 2));
    // Board order is bytewise by position.
    assert_eq!(column(&r, "todo"), ["PVTI_b", "PVTI_a"]);
    assert_eq!(
        r.item_of(&IssueId::from("I_1".to_owned())).unwrap().id.as_str(),
        "PVTI_a"
    );
    assert!(Replica::load([SnapshotLine::End { count: 0 }]).is_err());
}

#[test]
fn drops_stale_and_duplicate_events() {
    let mut r = loaded();
    let update = |v, title| {
        event(AnyEvent::Issue(Event::Update {
            seq: v,
            object: head(issue("I_1", v, title)),
        }))
    };
    assert!(r.apply(&update(11, "New")));
    assert!(!r.apply(&update(11, "New")));
    assert!(!r.apply(&update(4, "Old")));
    assert_eq!(r.issues[&IssueId::from("I_1".to_owned())].spec.title, "New");
    assert_eq!(r.version, 11);
    // A fill at an older version than held is ignored too.
    let fill = WatchFrame::Fill {
        object: SnapshotLine::Issue(head(issue("I_1", 7, "Older"))),
    };
    assert!(!r.apply(&fill));
    assert!(!r.apply(&WatchFrame::Heartbeat { seq: 20 }));
    assert_eq!(r.version, 20);
}

#[test]
fn applies_each_kind() {
    let mut r = loaded();
    let label = obj(
        LabelId::from("LA_1".to_owned()),
        12,
        Label {
            repo: RepoId::from("R_1".to_owned()),
            name: "bug".into(),
            color: "ff0000".into(),
            description: None,
        },
    );
    assert!(r.apply(&WatchFrame::Fill {
        object: SnapshotLine::Label(label.clone())
    }));
    assert!(r.apply(&event(AnyEvent::Label(Event::Delete {
        seq: 13,
        id: label.id.clone(),
    }))));
    assert!(r.labels.is_empty());

    let user = obj(
        UserId::from("U_1".to_owned()),
        14,
        User {
            login: "alice".into(),
            name: None,
            avatar_url: String::new(),
            bot: false,
            reviewer: circular_types::pull::ReviewerKind::Human,
        },
    );
    assert!(r.apply(&event(AnyEvent::User(Event::Create {
        seq: 14,
        object: user
    }))));
    let member = obj(
        MemberId::from("mem_1".to_owned()),
        15,
        Member::new(
            ws(),
            UserId::from("U_1".to_owned()),
            MemberSources {
                members_team: true,
                ..MemberSources::default()
            },
        )
        .unwrap(),
    );
    assert!(r.apply(&event(AnyEvent::Member(Event::Create {
        seq: 15,
        object: member
    }))));
    assert_eq!((r.users.len(), r.members.len()), (1, 1));

    // A full issue stores its body; comments arrive for it.
    assert!(r.apply(&event(AnyEvent::IssueFull(Event::Update {
        seq: 16,
        object: issue("I_1", 16, "Open"),
    }))));
    let i1 = IssueId::from("I_1".to_owned());
    assert_eq!(r.bodies[&i1], (16, "Open body".to_owned()));
    let comment = obj(
        CommentId::from("IC_1".to_owned()),
        17,
        Comment {
            subject: i1.clone().into(),
            author: None,
            body: "Hi".into(),
            minimized: None,
            github_created_at: t(),
            github_updated_at: t(),
        },
    );
    assert!(r.apply(&event(AnyEvent::Comment(Event::Create {
        seq: 17,
        object: comment
    }))));
    assert_eq!(r.comments_on(&i1).len(), 1);
    r.forget_body(&i1);
    assert!(r.bodies.is_empty() && r.comments.is_empty());
}

#[test]
fn item_moves_and_deletes() {
    let mut r = loaded();
    // Moving an item to another column updates both.
    assert!(r.apply(&event(AnyEvent::ProjectItem(Event::Update {
        seq: 11,
        object: item("PVTI_a", 11, "I_1", Some("done"), "m"),
    }))));
    assert_eq!(column(&r, "todo"), ["PVTI_b"]);
    assert_eq!(column(&r, "done"), ["PVTI_a"]);
    // Deleting an item takes its issue out of the replica.
    assert!(r.apply(&event(AnyEvent::ProjectItem(Event::Delete {
        seq: 12,
        id: ProjectItemId::from("PVTI_a".to_owned()),
    }))));
    assert!(column(&r, "done").is_empty());
    assert!(!r.issues.contains_key(&IssueId::from("I_1".to_owned())));
    assert!(r.item_of(&IssueId::from("I_1".to_owned())).is_none());
}

#[test]
fn parent_and_blocker_indexes() {
    let mut r = loaded();
    let mut child = issue("I_2", 11, "Two");
    child.spec.parent = Some(IssueId::from("I_1".to_owned()));
    child.spec.blocked_by = vec![IssueId::from("I_1".to_owned())];
    r.apply(&event(AnyEvent::Issue(Event::Update {
        seq: 11,
        object: head(child.clone()),
    })));
    let i1 = IssueId::from("I_1".to_owned());
    assert_eq!(r.children(&i1).map(IssueId::as_str).collect::<Vec<_>>(), ["I_2"]);
    assert_eq!(r.blocking(&i1).map(IssueId::as_str).collect::<Vec<_>>(), ["I_2"]);
    child.spec.parent = None;
    child.spec.blocked_by.clear();
    child.version = 12;
    r.apply(&event(AnyEvent::Issue(Event::Update {
        seq: 12,
        object: head(child),
    })));
    assert_eq!(r.children(&i1).count(), 0);
    assert_eq!(r.blocking(&i1).count(), 0);
}

#[test]
fn deletes_are_remembered() {
    let mut r = loaded();
    let i3 = IssueId::from("I_3".to_owned());
    let create = |v, title| {
        event(AnyEvent::Issue(Event::Create {
            seq: v,
            object: head(issue("I_3", v, title)),
        }))
    };
    let delete = |v| {
        event(AnyEvent::Issue(Event::Delete {
            seq: v,
            id: IssueId::from("I_3".to_owned()),
        }))
    };
    // A replayed backlog: created and deleted, then the same frames again.
    let frames = [create(11, "Three"), delete(12)];
    for f in &frames {
        assert!(r.apply(f));
    }
    for f in &frames {
        assert!(!r.apply(f), "{f:?}");
    }
    assert!(!r.issues.contains_key(&i3));
    // Out of order: the delete first, then its create, then a fill from before the delete.
    let mut r2 = loaded();
    assert!(!r2.apply(&delete(12)));
    assert!(!r2.apply(&create(11, "Three")));
    let fill = WatchFrame::Fill {
        object: SnapshotLine::Issue(head(issue("I_3", 11, "Three"))),
    };
    assert!(!r2.apply(&fill));
    assert!(!r2.issues.contains_key(&i3));
    // Created again after the delete: it's back, and its old delete can't remove it.
    assert!(r.apply(&create(13, "Again")));
    assert!(!r.apply(&delete(12)));
    assert_eq!(r.issues[&i3].spec.title, "Again");
}
