//! Golden tests pinning the API's wire format (plan 04 §3).

use chrono::{DateTime, Utc};
use circular_types::api::*;
use circular_types::*;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

fn t(s: &str) -> DateTime<Utc> {
    s.parse().unwrap()
}

fn node<T: From<String>>(s: &str) -> T {
    T::from(s.to_owned())
}

/// Checks `v` serializes to `want` and reads back unchanged.
fn golden<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(v: T, want: Value) {
    let got = serde_json::to_value(&v).unwrap();
    assert_eq!(got, want);
    let back: T = serde_json::from_value(got).unwrap();
    assert_eq!(back, v);
}

fn issue() -> Object<Issue> {
    Object {
        id: node("I_1"),
        version: 9,
        created_at: t("2026-12-12T10:00:00Z"),
        updated_at: t("2026-12-12T10:05:00Z"),
        derived: NoDerived {},
        spec: Issue {
            repo: node("R_1"),
            number: 4,
            former_refs: Vec::new(),
            title: "Ship it".into(),
            prose: "Body text".into(),
            meta: MetaState::Absent,
            state: IssueState::Open,
            author: Some(node("U_1")),
            assignees: vec![node("U_1")],
            labels: vec![node("LA_1")],
            milestone: None,
            issue_type: None,
            parent: None,
            sub_issues: Vec::new(),
            blocked_by: vec![node("I_2")],
            comment_count: 1,
            github_created_at: t("2026-12-01T00:00:00Z"),
            github_updated_at: t("2026-12-02T00:00:00Z"),
            closed_at: None,
        },
    }
}

#[test]
fn issue_head_is_issue_without_prose() {
    let full = serde_json::to_value(issue()).unwrap();
    let head = serde_json::to_value(Object::<IssueHead>::from(issue())).unwrap();
    let mut expected = full.clone();
    expected.as_object_mut().unwrap().remove("prose");
    assert_eq!(head, expected);
    // A full issue reads as a head, ignoring the body.
    let read: Object<IssueHead> = serde_json::from_value(full).unwrap();
    assert_eq!(read, Object::<IssueHead>::from(issue()));
}

#[test]
fn snapshot_lines() {
    golden(
        SnapshotLine::Header {
            version: 41,
            workspace: WorkspaceId::parse("ws_01JF8ZQK3V7W9X2Y4Z6A8B0C1D").unwrap(),
        },
        json!({"kind": "header", "version": 41, "workspace": "ws_01JF8ZQK3V7W9X2Y4Z6A8B0C1D"}),
    );
    let mut want = serde_json::to_value(Object::<IssueHead>::from(issue())).unwrap();
    want["kind"] = json!("issue");
    golden(SnapshotLine::Issue(issue().into()), want);
    golden(SnapshotLine::End { count: 3 }, json!({"kind": "end", "count": 3}));
}

#[test]
fn watch_frames() {
    golden(
        WatchFrame::CaughtUp { seq: 5 },
        json!({"frame": "caught_up", "seq": 5}),
    );
    golden(
        WatchFrame::Heartbeat { seq: 6 },
        json!({"frame": "heartbeat", "seq": 6}),
    );
    golden(
        WatchFrame::ResyncRequired { oldest_seq: 100 },
        json!({"frame": "resync_required", "oldest_seq": 100}),
    );
    golden(
        WatchFrame::Event {
            event: AnyEvent::ProjectItem(Event::Delete {
                seq: 7,
                id: node("PVTI_1"),
            }),
        },
        json!({"frame": "event", "event": {"kind": "project_item", "op": "delete", "seq": 7, "id": "PVTI_1"}}),
    );
    let mut object = serde_json::to_value(issue()).unwrap();
    let event = AnyEvent::IssueFull(Event::Update {
        seq: 9,
        object: issue(),
    });
    assert_eq!(event.seq(), 9);
    golden(
        WatchFrame::Event { event },
        json!({"frame": "event", "event": {"kind": "issue_full", "op": "update", "seq": 9,
               "object": object.take()}}),
    );
    golden(
        WatchFrame::Error {
            error: ApiError::new(Code::Forbidden, "no"),
        },
        json!({"frame": "error", "error": {"code": "CIR-2003", "name": "forbidden", "message": "no"}}),
    );
    golden(
        WatchFrame::Fill {
            object: SnapshotLine::Label(Object {
                id: node("LA_1"),
                version: 3,
                created_at: t("2026-12-12T10:00:00Z"),
                updated_at: t("2026-12-12T10:00:00Z"),
                derived: NoDerived {},
                spec: Label {
                    repo: node("R_1"),
                    name: "bug".into(),
                    color: "ff0000".into(),
                    description: None,
                },
            }),
        },
        json!({"frame": "fill", "object": {"kind": "label", "id": "LA_1", "version": 3,
               "created_at": "2026-12-12T10:00:00Z", "updated_at": "2026-12-12T10:00:00Z",
               "derived": {}, "repo": "R_1", "name": "bug", "color": "ff0000"}}),
    );
    golden(
        ClientFrame::Open { issue: node("I_1") },
        json!({"frame": "open", "issue": "I_1"}),
    );
    golden(
        ClientFrame::OpenPull { pull: node("PR_1") },
        json!({"frame": "open_pull", "pull": "PR_1"}),
    );
    golden(
        ClientFrame::ClosePull { pull: node("PR_1") },
        json!({"frame": "close_pull", "pull": "PR_1"}),
    );
    golden(
        WatchFrame::Event {
            event: AnyEvent::PullRequest(Event::Delete {
                seq: 11,
                id: node("PR_1"),
            }),
        },
        json!({"frame": "event", "event": {"kind": "pull_request", "op": "delete", "seq": 11, "id": "PR_1"}}),
    );
    golden(
        WatchFrame::Event {
            event: AnyEvent::ReviewThread(Event::Delete {
                seq: 12,
                id: node("PRRT_1"),
            }),
        },
        json!({"frame": "event", "event": {"kind": "review_thread", "op": "delete", "seq": 12, "id": "PRRT_1"}}),
    );
}

#[test]
fn api_error() {
    let e = ApiError::new(Code::ResyncRequired, "pruned").with_details(json!({"oldest_seq": 3}));
    golden(
        e.clone(),
        json!({"code": "CIR-3009", "name": "resync_required", "message": "pruned",
               "details": {"oldest_seq": 3}}),
    );
    assert_eq!(e.typed_code(), Code::ResyncRequired);
    let unknown: ApiError =
        serde_json::from_value(json!({"code": "CIR-9999", "name": "x", "message": "m"})).unwrap();
    assert_eq!(unknown.typed_code(), Code::Unknown);
}

#[test]
fn update_workspace_distinguishes_null() {
    let absent: UpdateWorkspace = serde_json::from_value(json!({"name": "x"})).unwrap();
    assert_eq!(absent.default_done, None);
    let cleared: UpdateWorkspace = serde_json::from_value(json!({"default_done": null})).unwrap();
    assert_eq!(cleared.default_done, Some(None));
    golden(
        UpdateWorkspace {
            default_done: Some(Some(node("o1"))),
            ..UpdateWorkspace::default()
        },
        json!({"default_done": "o1"}),
    );
    golden(
        UpdateWorkspace {
            reviews: Some(circular_types::ReviewConfig {
                enabled: true,
                ..Default::default()
            }),
            ..UpdateWorkspace::default()
        },
        json!({"reviews": {"enabled": true, "repos": [], "closed_days": 14}}),
    );
    let reviews: UpdateWorkspace =
        serde_json::from_value(json!({"reviews": {"enabled": true}})).unwrap();
    assert_eq!(reviews.reviews.unwrap().closed_days, 14);
    golden(
        Invite {
            login: "octo".into(),
            role: Role::Admin,
        },
        json!({"login": "octo", "role": "admin"}),
    );
}

#[test]
fn secrets_are_redacted() {
    let x = Exchange {
        code: "c".into(),
        verifier: "v".into(),
    };
    assert_eq!(format!("{x:?}"), "Exchange(***)");
    let t = TokenResponse { token: "tok".into() };
    assert!(!format!("{t:?}").contains("tok"));
}

#[test]
fn search_results() {
    golden(
        SearchResults {
            hits: vec![
                SearchHit {
                    target: HitTarget::Issue { issue: node("I_1") },
                    score: 0.5,
                    matched: MatchedBy::Both,
                    snippet: Some(Snippet {
                        source: SnippetSource::Comment { id: node("IC_1") },
                        text: "the crash again".into(),
                        highlights: vec![[4, 9]],
                    }),
                },
                SearchHit {
                    target: HitTarget::Issue { issue: node("I_2") },
                    score: 1.0,
                    matched: MatchedBy::Reference,
                    snippet: None,
                },
                SearchHit {
                    target: HitTarget::Document {
                        document: node("docf_1"),
                        section: Section { headings: vec!["Sync".into(), "Retries".into()], offset: 120 },
                    },
                    score: 0.25,
                    matched: MatchedBy::Text,
                    snippet: Some(Snippet {
                        source: SnippetSource::Section,
                        text: "retry with backoff".into(),
                        highlights: vec![[0, 5]],
                    }),
                },
                SearchHit {
                    target: HitTarget::Pull { pull: node("PR_1") },
                    score: 0.125,
                    matched: MatchedBy::Meaning,
                    snippet: None,
                },
            ],
            semantic: true,
        },
        json!({
            "hits": [
                {"kind": "issue", "issue": "I_1", "score": 0.5, "matched": "both", "snippet": {
                    "source": {"in": "comment", "id": "IC_1"},
                    "text": "the crash again",
                    "highlights": [[4, 9]]}},
                {"kind": "issue", "issue": "I_2", "score": 1.0, "matched": "reference"},
                {"kind": "document", "document": "docf_1",
                 "section": {"headings": ["Sync", "Retries"], "offset": 120},
                 "score": 0.25, "matched": "text", "snippet": {
                    "source": {"in": "section"}, "text": "retry with backoff",
                    "highlights": [[0, 5]]}},
                {"kind": "pull", "pull": "PR_1", "score": 0.125, "matched": "meaning"}
            ],
            "semantic": true
        }),
    );
    golden(SnippetSource::Title, json!({"in": "title"}));
}

#[test]
fn blobs() {
    golden(
        BlobsRequest { oids: vec!["aa".into(), "bb".into()] },
        json!({"oids": ["aa", "bb"]}),
    );
    golden(
        BlobText {
            oid: "aa".into(),
            size: 4,
            binary: false,
            text: Some("one\n".into()),
            missing: false,
        },
        json!({"oid": "aa", "size": 4, "binary": false, "text": "one\n"}),
    );
    golden(
        BlobText {
            oid: "bb".into(),
            size: 0,
            binary: false,
            text: None,
            missing: true,
        },
        json!({"oid": "bb", "size": 0, "binary": false, "missing": true}),
    );
    golden(
        BlobPath { commit: "c1".into(), path: "src/a.rs".into() },
        json!({"commit": "c1", "path": "src/a.rs"}),
    );
    golden(
        BlobAt { oid: "aa".into(), size: 4, binary: true },
        json!({"oid": "aa", "size": 4, "binary": true}),
    );
}
