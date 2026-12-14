//! `IssuePatch` and `WriteJob`: wire goldens, apply and inverse, and validation (plan 05 §2).

use chrono::{DateTime, NaiveDate, Utc};
use circular_types::api::{ApiError, IssueHead, SnapshotLine};
use circular_types::*;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

fn t(s: &str) -> DateTime<Utc> {
    s.parse().unwrap()
}

fn d(s: &str) -> NaiveDate {
    s.parse().unwrap()
}

fn node<T: From<String>>(s: &str) -> T {
    T::from(s.to_owned())
}

fn golden<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(v: T, want: Value) {
    let got = serde_json::to_value(&v).unwrap();
    assert_eq!(got, want);
    let back: T = serde_json::from_value(got).unwrap();
    assert_eq!(back, v);
}

fn workspace() -> Workspace {
    serde_json::from_value(json!({
        "name": "Metor",
        "installation_id": 1,
        "project": {"id": "PVT_1", "owner": "metor", "number": 1, "title": "Roadmap"},
        "statuses": [
            {"id": "todo", "name": "Todo", "color": "GRAY", "category": "unstarted"},
            {"id": "doing", "name": "Doing", "color": "BLUE", "category": "started"},
            {"id": "done", "name": "Done", "color": "GREEN", "category": "done"}
        ],
        "mapping": {
            "status": "PVTSSF_status",
            "priority": {"field": "PVTSSF_prio", "options": {"urgent": "p0", "high": "p1"}},
            "estimate": "PVTF_est",
            "start": "PVTF_start",
            "target": "PVTF_target"
        },
        "iterations": [],
        "default_done": "done",
        "estimate_scale": "fibonacci"
    }))
    .unwrap()
}

fn head() -> IssueHead {
    IssueHead {
        repo: node("R_1"),
        number: 4,
        former_refs: Vec::new(),
        title: "Ship it".into(),
        meta: MetaState::Absent,
        state: IssueState::Open,
        author: None,
        assignees: vec![node("U_a")],
        labels: vec![node("LA_bug")],
        milestone: Some(node("MI_1")),
        issue_type: None,
        parent: None,
        sub_issues: Vec::new(),
        blocked_by: vec![node("I_9")],
        comment_count: 0,
        github_created_at: t("2026-12-01T10:00:00Z"),
        github_updated_at: t("2026-12-01T10:00:00Z"),
        closed_at: None,
    }
}

fn item() -> ProjectItem {
    ProjectItem {
        workspace: WorkspaceId::parse("ws_01JF8ZQK3V7W9X2Y4Z6A8B0C1D").unwrap(),
        issue: node("I_4"),
        status: Some(node("todo")),
        priority: None,
        estimate: Some(3.0),
        start: None,
        target: Some(d("2027-01-15")),
        cycle: None,
        position: "a0".into(),
        fields: Default::default(),
        archived: false,
    }
}

fn own_ref() -> IssueRef {
    IssueRef::parse("metor/circular#4").unwrap()
}

#[test]
fn patch_wire() {
    golden(
        IssuePatch {
            title: Some("New".into()),
            body: Some(BodyEdit {
                base: "old".into(),
                prose: "new".into(),
            }),
            state: Some(StateChange::Closed {
                reason: CloseReason::NotPlanned,
            }),
            assignees: Some(SetEdit::Set(vec![node("U_a")])),
            labels: Some(SetEdit::Change {
                add: vec![node("LA_x")],
                remove: vec![node("LA_bug")],
            }),
            milestone: Some(None),
            parent: Some(Some(node("I_1"))),
            status: Some(Some(node("doing"))),
            priority: Some(Some(Priority::High)),
            estimate: Some(None),
            target: Some(Some(d("2027-02-01"))),
            position: Some(Move { after: None }),
            ..IssuePatch::default()
        },
        json!({
            "title": "New",
            "body": {"base": "old", "prose": "new"},
            "state": {"state": "closed", "reason": "not_planned"},
            "assignees": {"set": ["U_a"]},
            "labels": {"change": {"add": ["LA_x"], "remove": ["LA_bug"]}},
            "milestone": null,
            "parent": "I_1",
            "status": "doing",
            "priority": "high",
            "estimate": null,
            "target": "2027-02-01",
            "position": {"after": null}
        }),
    );
    golden(
        IssuePatch {
            reset_meta: true,
            state: Some(StateChange::Open),
            ..IssuePatch::default()
        },
        json!({"state": {"state": "open"}, "reset_meta": true}),
    );
    // Absent and null differ for clearable fields.
    let p: IssuePatch = serde_json::from_value(json!({"status": null})).unwrap();
    assert_eq!(p.status, Some(None));
    let p: IssuePatch = serde_json::from_value(json!({})).unwrap();
    assert!(p.is_empty());
}

#[test]
fn job_wire() {
    let job = WriteJob {
        workspace: WorkspaceId::parse("ws_01JF8ZQK3V7W9X2Y4Z6A8B0C1D").unwrap(),
        task: JobKind::Patch {
            issues: vec![node("I_1"), node("I_2")],
            patch: Box::new(IssuePatch {
                status: Some(Some(node("done"))),
                ..IssuePatch::default()
            }),
        },
        requested_by: Some(node("U_a")),
        state: JobState::Failed,
        total: 2,
        done: 2,
        failures: vec![JobFailure {
            issue: Some(node("I_2")),
            error: ApiError {
                code: "CIR-4013".into(),
                name: "github_forbidden".into(),
                message: "no access".into(),
                details: Value::Null,
            },
        }],
        attempts: 0,
        finished_at: Some(t("2026-12-12T10:00:00Z")),
    };
    let line = serde_json::to_value(SnapshotLine::WriteJob(Object {
        id: node("wj_01JF8ZQK3V7W9X2Y4Z6A8B0C1D"),
        version: 1,
        created_at: t("2026-12-12T10:00:00Z"),
        updated_at: t("2026-12-12T10:00:00Z"),
        derived: Default::default(),
        spec: job.clone(),
    }))
    .unwrap();
    // A field named `kind` would collide with the snapshot line's tag.
    let back: SnapshotLine = serde_json::from_value(line).unwrap();
    assert!(matches!(back, SnapshotLine::WriteJob(j) if j.spec == job));
    golden(
        job,
        json!({
            "workspace": "ws_01JF8ZQK3V7W9X2Y4Z6A8B0C1D",
            "task": {"kind": "patch", "issues": ["I_1", "I_2"], "patch": {"status": "done"}},
            "requested_by": "U_a",
            "state": "failed",
            "total": 2,
            "done": 2,
            "failures": [{"issue": "I_2", "error": {"code": "CIR-4013", "name": "github_forbidden", "message": "no access"}}],
            "attempts": 0,
            "finished_at": "2026-12-12T10:00:00Z"
        }),
    );
    golden(
        JobKind::StatusSync {
            issue: node("I_1"),
            change: StatusSync::Close {
                reason: CloseReason::Completed,
            },
        },
        json!({"kind": "status_sync", "issue": "I_1", "change": {"action": "close", "reason": "completed"}}),
    );
    golden(
        JobKind::Reassert {
            item: node("PVTI_1"),
            option: node("doing"),
        },
        json!({"kind": "reassert", "item": "PVTI_1", "option": "doing"}),
    );
    let fields = WriteJob::new(
        WorkspaceId::parse("ws_01JF8ZQK3V7W9X2Y4Z6A8B0C1D").unwrap(),
        JobKind::CreateFields {
            roles: vec![api::FieldRole::Priority, api::FieldRole::Cycle],
        },
        None,
    );
    assert_eq!((fields.total, fields.state), (2, JobState::Queued));
    assert!(!fields.is_finished());
}

#[test]
fn schedule_wire() {
    use circular_types::schedule::{Change, Outcome, Shift, Skip, Span};
    let span = |a: &str, b: &str| Span {
        start: d(a),
        target: d(b),
    };
    let moves = vec![Shift {
        issue: node("I_2"),
        from: span("2027-01-04", "2027-01-08"),
        to: span("2027-01-11", "2027-01-15"),
    }];
    let moves_json = json!([{"issue": "I_2",
        "from": {"start": "2027-01-04", "target": "2027-01-08"},
        "to": {"start": "2027-01-11", "target": "2027-01-15"}}]);
    golden(
        ScheduleRequest {
            change: Change::Dates {
                issue: node("I_1"),
                start: d("2027-01-04"),
                target: d("2027-01-10"),
            },
            expect: moves.clone(),
        },
        json!({"change": {"type": "dates", "issue": "I_1", "start": "2027-01-04", "target": "2027-01-10"},
               "expect": moves_json}),
    );
    golden(
        Change::Link {
            successor: node("I_2"),
            predecessor: node("I_1"),
            kind: LinkKind::Ss,
            lag_days: -2,
        },
        json!({"type": "link", "successor": "I_2", "predecessor": "I_1", "kind": "ss", "lag_days": -2}),
    );
    golden(
        Change::Unlink {
            successor: node("I_2"),
            predecessor: node("I_1"),
        },
        json!({"type": "unlink", "successor": "I_2", "predecessor": "I_1"}),
    );
    let job = WriteJob::new(
        WorkspaceId::parse("ws_01JF8ZQK3V7W9X2Y4Z6A8B0C1D").unwrap(),
        JobKind::Schedule {
            change: Change::Unlink {
                successor: node("I_2"),
                predecessor: node("I_1"),
            },
            moves: moves.clone(),
        },
        Some(node("U_a")),
    );
    assert_eq!(job.total, 2);
    golden(
        job.task,
        json!({"kind": "schedule", "change": {"type": "unlink", "successor": "I_2", "predecessor": "I_1"},
               "moves": moves_json}),
    );
    // The details of a `schedule_stale` refusal.
    golden(
        Outcome {
            shifts: moves,
            skipped: vec![(node("I_3"), Skip::Closed), (node("I_4"), Skip::Stub)],
        },
        json!({"shifts": moves_json, "skipped": [["I_3", "closed"], ["I_4", "stub"]]}),
    );
}

#[test]
fn apply_then_inverse_restores() {
    let patches = [
        IssuePatch {
            title: Some("Renamed".into()),
            state: Some(StateChange::Closed {
                reason: CloseReason::Completed,
            }),
            ..IssuePatch::default()
        },
        IssuePatch {
            assignees: Some(SetEdit::Change {
                add: vec![node("U_b")],
                remove: vec![node("U_a")],
            }),
            labels: Some(SetEdit::Set(Vec::new())),
            milestone: Some(None),
            parent: Some(Some(node("I_1"))),
            blocked_by: Some(SetEdit::Change {
                add: vec![node("I_8")],
                remove: Vec::new(),
            }),
            ..IssuePatch::default()
        },
        IssuePatch {
            status: Some(Some(node("done"))),
            priority: Some(Some(Priority::Urgent)),
            estimate: Some(None),
            start: Some(Some(d("2027-01-01"))),
            target: Some(None),
            ..IssuePatch::default()
        },
    ];
    for p in patches {
        let (mut h, mut i) = (head(), item());
        let inverse = p.inverse(&h, &i);
        p.apply(&mut h, &mut i);
        assert_ne!((&h, &i), (&head(), &item()), "{p:?} changed nothing");
        inverse.apply(&mut h, &mut i);
        assert_eq!((h, i), (head(), item()), "{p:?}");
    }
}

#[test]
fn body_inverse_swaps_base_and_prose() {
    let p = IssuePatch {
        body: Some(BodyEdit {
            base: "before".into(),
            prose: "after".into(),
        }),
        ..IssuePatch::default()
    };
    let inv = p.inverse(&head(), &item());
    assert_eq!(
        inv.body,
        Some(BodyEdit {
            base: "after".into(),
            prose: "before".into(),
        })
    );
}

#[test]
fn validation() {
    let ws = workspace();
    let id: IssueId = node("I_4");
    let own = Some((&id, &own_ref(), &MetaState::Absent));
    let check = |p: IssuePatch, bulk: bool| p.validate(&ws, own, bulk);
    let invalid = |p: IssuePatch| check(p, false).unwrap_err();

    assert_eq!(invalid(IssuePatch::default()), PatchError::Empty);
    assert_eq!(
        invalid(IssuePatch {
            title: Some("  ".into()),
            ..IssuePatch::default()
        }),
        PatchError::BlankTitle
    );
    assert_eq!(
        invalid(IssuePatch {
            cycle: Some(None),
            ..IssuePatch::default()
        }),
        PatchError::NotMapped { field: "cycle" }
    );
    assert!(matches!(
        invalid(IssuePatch {
            status: Some(Some(node("nope"))),
            ..IssuePatch::default()
        }),
        PatchError::UnknownOption { field: "status", .. }
    ));
    assert!(matches!(
        invalid(IssuePatch {
            priority: Some(Some(Priority::Low)),
            ..IssuePatch::default()
        }),
        PatchError::UnknownOption { field: "priority", .. }
    ));
    assert_eq!(
        invalid(IssuePatch {
            estimate: Some(Some(4.0)),
            ..IssuePatch::default()
        }),
        PatchError::OffScale { value: 4.0 }
    );
    assert_eq!(
        invalid(IssuePatch {
            start: Some(Some(d("2027-02-01"))),
            target: Some(Some(d("2027-01-01"))),
            ..IssuePatch::default()
        }),
        PatchError::DatesReversed
    );
    assert_eq!(
        invalid(IssuePatch {
            parent: Some(Some(node("I_4"))),
            ..IssuePatch::default()
        }),
        PatchError::SelfReference { field: "parent" }
    );
    assert_eq!(
        invalid(IssuePatch {
            blocked_by: Some(SetEdit::Change {
                add: vec![node("I_4")],
                remove: Vec::new(),
            }),
            ..IssuePatch::default()
        }),
        PatchError::SelfReference { field: "blocker" }
    );
    assert!(matches!(
        invalid(IssuePatch {
            predecessors: Some(vec![Predecessor {
                issue: own_ref(),
                kind: LinkKind::Ss,
                lag_days: 0,
            }]),
            ..IssuePatch::default()
        }),
        PatchError::Meta(_)
    ));

    // Bulk edits can't touch per-issue fields.
    assert_eq!(
        check(
            IssuePatch {
                title: Some("x".into()),
                ..IssuePatch::default()
            },
            true
        )
        .unwrap_err(),
        PatchError::NotInBulk { field: "title" }
    );
    assert!(
        check(
            IssuePatch {
                status: Some(Some(node("done"))),
                estimate: Some(Some(5.0)),
                ..IssuePatch::default()
            },
            true
        )
        .is_ok()
    );

    // An invalid block: predecessors need a reset in the same edit.
    let broken = MetaState::split("text\n\n<!-- circular\nversion = 1\nnonsense\n-->\n", None).1;
    assert!(broken.meta().is_none());
    let preds = IssuePatch {
        predecessors: Some(Vec::new()),
        ..IssuePatch::default()
    };
    assert_eq!(
        preds.validate(&ws, Some((&id, &own_ref(), &broken)), false),
        Err(PatchError::MetaInvalid)
    );
    let reset = IssuePatch {
        reset_meta: true,
        ..preds
    };
    assert!(reset.validate(&ws, Some((&id, &own_ref(), &broken)), false).is_ok());
}

#[test]
fn set_edit_applies() {
    let current: Vec<UserId> = vec![node("U_a"), node("U_b")];
    let change = SetEdit::Change {
        add: vec![node("U_c"), node("U_a")],
        remove: vec![node("U_b")],
    };
    assert_eq!(change.applied(&current), vec![node::<UserId>("U_a"), node("U_c")]);
    assert!(change.is_change());
    assert_eq!(
        SetEdit::Set(vec![node::<UserId>("U_z")]).applied(&current),
        vec![node::<UserId>("U_z")]
    );
}

#[test]
fn review_wire() {
    use circular_types::pull::{LineRef, Side, ThreadSubject};
    use circular_types::review::*;

    golden(
        MarkViewed {
            paths: vec!["src/a.rs".into(), "src/b.rs".into()],
            viewed: true,
        },
        json!({"paths": ["src/a.rs", "src/b.rs"], "viewed": true}),
    );
    golden(
        NewThread {
            path: "src/a.rs".into(),
            subject: ThreadSubject::Line {
                side: Side::Right,
                line: 12,
                start: Some(LineRef {
                    side: Side::Right,
                    line: 10,
                }),
            },
            body: "Why?".into(),
        },
        json!({"path": "src/a.rs",
               "subject": {"on": "line", "side": "right", "line": 12,
                           "start": {"side": "right", "line": 10}},
               "body": "Why?"}),
    );
    golden(
        NewReply {
            body: "Done".into(),
            pending: true,
        },
        json!({"body": "Done", "pending": true}),
    );
    golden(
        NewReply {
            body: "Done".into(),
            pending: false,
        },
        json!({"body": "Done"}),
    );
    golden(
        SubmitReview {
            event: ReviewEvent::RequestChanges,
            body: "See inline".into(),
        },
        json!({"event": "request_changes", "body": "See inline"}),
    );
    golden(
        ReviewersEdit {
            add: ReviewerSet {
                users: vec![node("U_ann")],
                teams: Vec::new(),
            },
            remove: ReviewerSet {
                users: Vec::new(),
                teams: vec![node("T_core")],
            },
        },
        json!({"add": {"users": ["U_ann"]}, "remove": {"teams": ["T_core"]}}),
    );
    golden(
        PullPatch {
            title: Some("Fix".into()),
            body: Some(BodyEdit {
                base: "old".into(),
                prose: "new".into(),
            }),
            milestone: Some(None),
            draft: Some(false),
            state: Some(PullStateChange::Closed),
            ..PullPatch::default()
        },
        json!({"title": "Fix", "body": {"base": "old", "prose": "new"}, "milestone": null,
               "draft": false, "state": "closed"}),
    );
    golden(PullPatch::default(), json!({}));
}

#[test]
fn pull_patch_apply_then_inverse_restores() {
    use circular_types::pull::PullHead;
    use circular_types::review::{PullStateChange, ReviewerSet, ReviewersEdit};

    let before: PullHead = serde_json::from_value(json!({
        "repo": "R_core", "number": 9, "title": "Fix", "state": "open", "draft": true,
        "base": {"name": "main", "oid": "b"}, "head": {"name": "fix", "oid": "h"},
        "assignees": ["U_ann"], "labels": ["LA_1"],
        "requests": [{"reviewer": {"user": "U_bob"}}],
        "changed_files": 1, "additions": 1, "deletions": 0, "mergeable": "mergeable",
        "comment_count": 0,
        "github_created_at": "2026-12-01T00:00:00Z", "github_updated_at": "2026-12-10T00:00:00Z",
    }))
    .unwrap();
    let patch = PullPatch {
        title: Some("Better fix".into()),
        body: Some(BodyEdit {
            base: "old".into(),
            prose: "new".into(),
        }),
        assignees: Some(SetEdit::Change {
            add: vec![node("U_cat")],
            remove: vec![node("U_ann")],
        }),
        labels: Some(SetEdit::Set(Vec::new())),
        milestone: Some(Some(node("MI_1"))),
        draft: Some(false),
        state: Some(PullStateChange::Closed),
    };
    let inverse = patch.inverse(&before);
    let (mut head, mut body) = (before.clone(), Some("old".to_owned()));
    patch.apply(&mut head, &mut body);
    assert_eq!(head.title, "Better fix");
    assert_eq!(head.assignees, [node::<UserId>("U_cat")]);
    assert!(!head.draft && !head.is_open());
    assert_eq!(body.as_deref(), Some("new"));
    inverse.apply(&mut head, &mut body);
    assert_eq!(head, before);
    assert_eq!(body.as_deref(), Some("old"));
    assert_eq!(inverse.body.unwrap().base, "new");

    let edit = ReviewersEdit {
        add: ReviewerSet {
            users: vec![node("U_cat"), node("U_bob")],
            teams: Vec::new(),
        },
        remove: ReviewerSet {
            users: vec![node("U_bob")],
            teams: Vec::new(),
        },
    };
    let undo = edit.inverse(&before);
    let mut head = before.clone();
    edit.apply(&mut head);
    undo.apply(&mut head);
    let asked = |h: &PullHead| -> Vec<String> {
        let mut v: Vec<String> = h.requests.iter().map(|r| format!("{:?}", r.reviewer)).collect();
        v.sort();
        v
    };
    assert_eq!(asked(&head), asked(&before));
}
