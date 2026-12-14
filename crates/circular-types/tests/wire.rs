//! Golden tests pinning the wire format of every implemented kind.

use std::collections::BTreeMap;

use chrono::{DateTime, NaiveDate, Utc};
use circular_types::object::ENVELOPE_FIELDS;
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

fn ws() -> WorkspaceId {
    WorkspaceId::parse("ws_01JF8ZQK3V7W9X2Y4Z6A8B0C1D").unwrap()
}

/// Wraps `spec` in an envelope, checks it serializes to `want` and reads back unchanged.
fn golden<T: Spec>(id: &str, spec: T, want: Value) {
    let object = Object {
        id: T::Id::from(id.to_owned()),
        version: 7,
        created_at: t("2026-12-12T10:00:00Z"),
        updated_at: t("2026-12-12T10:05:00Z"),
        derived: T::Derived::default(),
        spec,
    };
    let got = serde_json::to_value(&object).unwrap();
    assert_eq!(got, want, "{}", T::TYPE);
    let back: Object<T> = serde_json::from_value(got).unwrap();
    assert_eq!(back, object);
    assert_eq!(object.spec.workspace().is_some(), T::TYPE.is_scoped());
    no_envelope_collisions(&object.spec);
}

fn envelope(id: &str, mut fields: Value) -> Value {
    let m = fields.as_object_mut().unwrap();
    m.insert("id".into(), id.into());
    m.insert("version".into(), 7.into());
    m.insert("created_at".into(), "2026-12-12T10:00:00Z".into());
    m.insert("updated_at".into(), "2026-12-12T10:05:00Z".into());
    m.insert("derived".into(), json!({}));
    fields
}

fn no_envelope_collisions<T: Serialize + DeserializeOwned>(spec: &T) {
    let v = serde_json::to_value(spec).unwrap();
    for k in v.as_object().unwrap().keys() {
        assert!(
            !ENVELOPE_FIELDS.contains(&k.as_str()),
            "spec field {k} collides"
        );
    }
}

#[test]
fn issue() {
    let meta = Meta {
        predecessors: vec![Predecessor {
            issue: IssueRef::parse("metor-io/ci#42").unwrap(),
            kind: LinkKind::Ss,
            lag_days: 2,
        }],
    };
    golden(
        "I_kwDOAbc",
        Issue {
            repo: node("R_kgDOrepo"),
            number: 12,
            former_refs: vec![IssueRef::parse("metor-io/old#12").unwrap()],
            title: "Ship it".into(),
            prose: "Do the thing.".into(),
            meta: MetaState::Valid(meta),
            state: IssueState::Closed {
                reason: CloseReason::NotPlanned,
            },
            author: Some(node("U_kgDOme")),
            assignees: vec![node("U_kgDOme")],
            labels: vec![node("LA_kwDObug")],
            milestone: Some(node("MI_kwDOv1")),
            issue_type: Some("Bug".into()),
            parent: Some(node("I_kwDOparent")),
            sub_issues: vec![node("I_kwDOchild")],
            blocked_by: vec![node("I_kwDOblocker")],
            comment_count: 3,
            github_created_at: t("2026-12-01T00:00:00Z"),
            github_updated_at: t("2026-12-02T00:00:00Z"),
            closed_at: Some(t("2026-12-03T00:00:00Z")),
        },
        envelope(
            "I_kwDOAbc",
            json!({
                "repo": "R_kgDOrepo",
                "number": 12,
                "former_refs": ["metor-io/old#12"],
                "title": "Ship it",
                "prose": "Do the thing.",
                "meta": {"state": "valid", "predecessors": [
                    {"issue": "metor-io/ci#42", "kind": "ss", "lag_days": 2}
                ]},
                "state": {"state": "closed", "reason": "not_planned"},
                "author": "U_kgDOme",
                "assignees": ["U_kgDOme"],
                "labels": ["LA_kwDObug"],
                "milestone": "MI_kwDOv1",
                "issue_type": "Bug",
                "parent": "I_kwDOparent",
                "sub_issues": ["I_kwDOchild"],
                "blocked_by": ["I_kwDOblocker"],
                "comment_count": 3,
                "github_created_at": "2026-12-01T00:00:00Z",
                "github_updated_at": "2026-12-02T00:00:00Z",
                "closed_at": "2026-12-03T00:00:00Z",
            }),
        ),
    );
}

#[test]
fn minimal_issue_omits_empty_optionals() {
    let v = json!({
        "id": "I_x", "version": 1,
        "created_at": "2026-12-12T10:00:00Z", "updated_at": "2026-12-12T10:00:00Z",
        "repo": "R_x", "number": 1, "title": "t", "prose": "",
        "meta": {"state": "absent"}, "state": {"state": "open"}, "comment_count": 0,
        "github_created_at": "2026-12-01T00:00:00Z", "github_updated_at": "2026-12-01T00:00:00Z",
    });
    let issue: Object<Issue> = serde_json::from_value(v).unwrap();
    assert!(issue.spec.assignees.is_empty() && issue.spec.parent.is_none());
    let back = serde_json::to_value(&issue.spec).unwrap();
    for absent in [
        "former_refs",
        "author",
        "milestone",
        "issue_type",
        "parent",
        "closed_at",
    ] {
        assert!(back.get(absent).is_none(), "{absent}");
    }
}

#[test]
fn project_item() {
    let fields = BTreeMap::from([
        (
            node::<FieldId>("PVTSSF_status"),
            FieldValue::SingleSelect {
                option: node("f75ad846"),
            },
        ),
        (
            node::<FieldId>("PVTF_estimate"),
            FieldValue::Number { number: 3.0 },
        ),
        (
            node::<FieldId>("PVTF_start"),
            FieldValue::Date {
                date: d("2027-01-04"),
            },
        ),
        (
            node::<FieldId>("PVTIF_cycle"),
            FieldValue::Iteration {
                iteration: node("cfc16e4d"),
            },
        ),
        (
            node::<FieldId>("PVTF_notes"),
            FieldValue::Text { text: "hi".into() },
        ),
    ]);
    golden(
        "PVTI_item",
        ProjectItem {
            workspace: ws(),
            issue: node("I_kwDOAbc"),
            status: Some(node("f75ad846")),
            priority: Some(Priority::High),
            estimate: Some(3.0),
            start: Some(d("2027-01-04")),
            target: Some(d("2027-01-06")),
            cycle: Some(node("cfc16e4d")),
            position: "a0".into(),
            fields,
            archived: false,
        },
        envelope(
            "PVTI_item",
            json!({
                "workspace": "ws_01JF8ZQK3V7W9X2Y4Z6A8B0C1D",
                "issue": "I_kwDOAbc",
                "status": "f75ad846",
                "priority": "high",
                "estimate": 3.0,
                "start": "2027-01-04",
                "target": "2027-01-06",
                "cycle": "cfc16e4d",
                "position": "a0",
                "fields": {
                    "PVTF_estimate": {"type": "number", "number": 3.0},
                    "PVTF_notes": {"type": "text", "text": "hi"},
                    "PVTF_start": {"type": "date", "date": "2027-01-04"},
                    "PVTIF_cycle": {"type": "iteration", "iteration": "cfc16e4d"},
                    "PVTSSF_status": {"type": "single_select", "option": "f75ad846"},
                },
                "archived": false,
            }),
        ),
    );
}

#[test]
fn small_mirror_kinds() {
    golden(
        "R_kgDOrepo",
        Repo {
            owner: "metor-io".into(),
            name: "ci".into(),
            former_names: vec!["metor-io/metor-ci".into()],
            private: true,
            archived: false,
        },
        envelope(
            "R_kgDOrepo",
            json!({"owner": "metor-io", "name": "ci", "former_names": ["metor-io/metor-ci"],
                   "private": true, "archived": false}),
        ),
    );
    golden(
        "U_kgDOme",
        User {
            login: "octo".into(),
            name: None,
            avatar_url: "https://avatars.example/u/1".into(),
            bot: false,
            reviewer: pull::ReviewerKind::Human,
        },
        envelope(
            "U_kgDOme",
            json!({"login": "octo", "avatar_url": "https://avatars.example/u/1", "bot": false}),
        ),
    );
    // As served to a workspace that classifies it (D158).
    golden(
        "BOT_kgDOai",
        User {
            login: "coderabbitai".into(),
            name: None,
            avatar_url: "https://avatars.example/in/2".into(),
            bot: true,
            reviewer: pull::ReviewerKind::Ai,
        },
        envelope(
            "BOT_kgDOai",
            json!({"login": "coderabbitai", "avatar_url": "https://avatars.example/in/2",
                   "bot": true, "reviewer": "ai"}),
        ),
    );
    golden(
        "LA_kwDObug",
        Label {
            repo: node("R_kgDOrepo"),
            name: "bug".into(),
            color: "d73a4a".into(),
            description: Some("Something's wrong".into()),
        },
        envelope(
            "LA_kwDObug",
            json!({"repo": "R_kgDOrepo", "name": "bug", "color": "d73a4a",
                   "description": "Something's wrong"}),
        ),
    );
    golden(
        "MI_kwDOv1",
        Milestone {
            repo: node("R_kgDOrepo"),
            number: 1,
            title: "v1".into(),
            due_on: Some(d("2027-03-01")),
            open: true,
        },
        envelope(
            "MI_kwDOv1",
            json!({"repo": "R_kgDOrepo", "number": 1, "title": "v1", "due_on": "2027-03-01",
                   "open": true}),
        ),
    );
    golden(
        "IC_kwDOc",
        Comment {
            subject: CommentSubject::Issue(node("I_kwDOAbc")),
            author: None,
            body: "LGTM".into(),
            minimized: None,
            github_created_at: t("2026-12-01T00:00:00Z"),
            github_updated_at: t("2026-12-01T00:00:00Z"),
        },
        envelope(
            "IC_kwDOc",
            json!({"subject": {"issue": "I_kwDOAbc"}, "body": "LGTM",
                   "github_created_at": "2026-12-01T00:00:00Z",
                   "github_updated_at": "2026-12-01T00:00:00Z"}),
        ),
    );
}

#[test]
fn workspace_and_member() {
    let ws_id = ws();
    golden(
        ws_id.as_str(),
        Workspace {
            name: "Metor".into(),
            slug: "metor".parse().unwrap(),
            former_slugs: vec!["metor-old".parse().unwrap()],
            project: ProjectRef {
                id: node("PVT_kwDOproj"),
                owner: "metor-io".into(),
                number: 3,
                title: "Roadmap".into(),
            },
            installation_id: 99,
            mapping: FieldMapping {
                status: Some(node("PVTSSF_status")),
                priority: Some(PriorityField {
                    field: node("PVTSSF_prio"),
                    options: BTreeMap::from([(Priority::Urgent, node("o1"))]),
                }),
                estimate: Some(node("PVTF_estimate")),
                start: None,
                target: None,
                cycle: None,
            },
            statuses: vec![StatusOption {
                id: node("f75ad846"),
                name: "Done".into(),
                color: "GREEN".into(),
                category: StatusCategory::Done,
            }],
            default_done: Some(node("f75ad846")),
            iterations: vec![Iteration {
                id: node("cfc16e4d"),
                title: "Cycle 1".into(),
                start: d("2027-01-04"),
                duration_days: 14,
            }],
            estimate_scale: EstimateScale::TShirt,
            auto_add_repos: vec![node("R_kgDOrepo")],
            access: Access {
                members_team: Some(TeamRef {
                    id: node("T_kwDOteam"),
                    slug: "eng".into(),
                }),
                admins_team: None,
            },
            issue_fields: BTreeMap::from([(
                node("PVTSSF_prio"),
                IssueFieldRef {
                    id: "IFSS_kwDOprio".into(),
                    options: BTreeMap::from([(node("o1"), "IFSSO_urgent".into())]),
                },
            )]),
            docs: Some(DocsConfig {
                enabled: true,
                repos: BTreeMap::from([(node("R_kgDOrepo"), vec!["docs".to_owned()])]),
            }),
            reviews: Some(ReviewConfig {
                enabled: true,
                repos: vec![node("R_kgDOrepo")],
                closed_days: 14,
                ai_reviewers: vec!["coderabbitai".into()],
            }),
        },
        envelope(
            ws_id.as_str(),
            json!({
                "name": "Metor",
                "slug": "metor",
                "former_slugs": ["metor-old"],
                "project": {"id": "PVT_kwDOproj", "owner": "metor-io",
                            "number": 3, "title": "Roadmap"},
                "installation_id": 99,
                "mapping": {
                    "status": "PVTSSF_status",
                    "priority": {"field": "PVTSSF_prio", "options": {"urgent": "o1"}},
                    "estimate": "PVTF_estimate",
                },
                "statuses": [{"id": "f75ad846", "name": "Done", "color": "GREEN",
                              "category": "done"}],
                "default_done": "f75ad846",
                "iterations": [{"id": "cfc16e4d", "title": "Cycle 1", "start": "2027-01-04",
                                "duration_days": 14}],
                "estimate_scale": "t_shirt",
                "auto_add_repos": ["R_kgDOrepo"],
                "access": {"members_team": {"id": "T_kwDOteam", "slug": "eng"}},
                "issue_fields": {"PVTSSF_prio": {"id": "IFSS_kwDOprio",
                                                 "options": {"o1": "IFSSO_urgent"}}},
                "docs": {"enabled": true, "repos": {"R_kgDOrepo": ["docs"]}},
                "reviews": {"enabled": true, "repos": ["R_kgDOrepo"], "closed_days": 14,
                            "ai_reviewers": ["coderabbitai"]},
            }),
        ),
    );
    golden(
        "mem_01JF8ZQK3V7W9X2Y4Z6A8B0C1D",
        Member {
            workspace: ws(),
            user: node("U_kgDOme"),
            role: Role::Admin,
            sources: MemberSources {
                admins_team: true,
                invited: Some(Role::Member),
                ..MemberSources::default()
            },
        },
        envelope(
            "mem_01JF8ZQK3V7W9X2Y4Z6A8B0C1D",
            json!({"workspace": "ws_01JF8ZQK3V7W9X2Y4Z6A8B0C1D", "user": "U_kgDOme",
                   "role": "admin", "sources": {"admins_team": true, "invited": "member"}}),
        ),
    );
}

#[test]
fn chart() {
    golden(
        "chart_01JF8ZQK3V7W9X2Y4Z6A8B0C1D",
        Chart {
            workspace: ws(),
            name: "Launch".into(),
            rows: vec![node("I_kwDOparent"), node("I_kwDOchild")],
        },
        envelope(
            "chart_01JF8ZQK3V7W9X2Y4Z6A8B0C1D",
            json!({"workspace": "ws_01JF8ZQK3V7W9X2Y4Z6A8B0C1D", "name": "Launch",
                   "rows": ["I_kwDOparent", "I_kwDOchild"]}),
        ),
    );
    // Chart requests.
    let create: CreateChart = serde_json::from_value(json!({"name": "Launch"})).unwrap();
    assert!(create.rows.is_empty());
    let update = UpdateChart {
        base_version: 7,
        name: "Launch".into(),
        rows: vec![node("I_kwDOchild")],
    };
    assert_eq!(
        serde_json::to_value(&update).unwrap(),
        json!({"base_version": 7, "name": "Launch", "rows": ["I_kwDOchild"]})
    );
}

#[test]
fn placeholders_and_private_kinds() {
    golden(
        "view_01JF8ZQK3V7W9X2Y4Z6A8B0C1D",
        View { workspace: ws() },
        envelope(
            "view_01JF8ZQK3V7W9X2Y4Z6A8B0C1D",
            json!({"workspace": "ws_01JF8ZQK3V7W9X2Y4Z6A8B0C1D"}),
        ),
    );
    golden(
        "ses_01JF8ZQK3V7W9X2Y4Z6A8B0C1D",
        Session {
            user: node("U_kgDOme"),
            login: "sphw".into(),
            client: ClientKind::Native,
            signed_in_at: "2026-12-12T10:00:00Z".parse().unwrap(),
            last_seen_at: "2026-12-12T11:00:00Z".parse().unwrap(),
            expires_at: "2027-01-11T11:00:00Z".parse().unwrap(),
        },
        envelope(
            "ses_01JF8ZQK3V7W9X2Y4Z6A8B0C1D",
            json!({"user": "U_kgDOme", "login": "sphw", "client": "native",
                   "signed_in_at": "2026-12-12T10:00:00Z", "last_seen_at": "2026-12-12T11:00:00Z",
                   "expires_at": "2027-01-11T11:00:00Z"}),
        ),
    );
    golden(
        "tok_01JF8ZQK3V7W9X2Y4Z6A8B0C1D",
        UserToken {
            user: node("U_kgDOme"),
            access: Sealed::new("k1:AAAA"),
            access_expires_at: Some("2026-12-12T18:00:00Z".parse().unwrap()),
            refresh: Some(Sealed::new("k1:BBBB")),
            refresh_expires_at: None,
        },
        envelope(
            "tok_01JF8ZQK3V7W9X2Y4Z6A8B0C1D",
            json!({"user": "U_kgDOme", "access": "k1:AAAA",
                   "access_expires_at": "2026-12-12T18:00:00Z", "refresh": "k1:BBBB"}),
        ),
    );
}

#[test]
fn derived_is_ignored_on_input() {
    let v = json!({
        "id": "U_x", "version": 1,
        "created_at": "2026-12-12T10:00:00Z", "updated_at": "2026-12-12T10:00:00Z",
        "derived": {"anything": 1},
        "login": "x", "avatar_url": "a", "bot": true,
    });
    let u: Object<User> = serde_json::from_value(v).unwrap();
    assert_eq!(u.derived, NoDerived {});
}

#[test]
fn event_shape() {
    let e: Event<User> = Event::Delete {
        seq: 9,
        id: node("U_x"),
    };
    assert_eq!(
        serde_json::to_value(&e).unwrap(),
        json!({"op": "delete", "seq": 9, "id": "U_x"})
    );
}

#[test]
fn slugs() {
    let ok = |s: &str| s.parse::<Slug>().map(|x| x.to_string());
    assert_eq!(ok("metor").unwrap(), "metor");
    assert_eq!(ok("a1-b2").unwrap(), "a1-b2");
    for bad in ["", "a", "Metor", "a--b", "-a", "a-", "a_b", "api", "settings", "ws-01", &"a".repeat(41)] {
        assert!(bad.parse::<Slug>().is_err(), "{bad:?} parsed");
    }
    assert_eq!(Slug::from_name("Metor CI: Roadmap!").as_str(), "metor-ci-roadmap");
    assert_eq!(Slug::from_name("  Ünïcode  ").as_str(), "n-code");
    assert_eq!(Slug::from_name("!!").as_str(), "workspace");
    assert_eq!(Slug::from_name("API").as_str(), "workspace");
    let long = Slug::from_name(&"abc-".repeat(20));
    assert!(long.as_str().len() <= 40 && !long.as_str().ends_with('-'));
    assert_eq!(long.with_suffix(12).as_str().len(), 40);
    assert!(long.with_suffix(12).as_str().ends_with("-12"));
    // Slugs are checked when read, and a missing one reads as empty.
    assert!(serde_json::from_value::<Slug>(json!("Bad Slug")).is_err());
    assert!(Slug::default().is_empty());
}

#[test]
fn text_ops() {
    use circular_types::text::{Anchor, Bias, Lamport, Op, Span, Version};
    let id = |value, replica| Lamport { value, replica };
    let mut version = Version::default();
    version.observe(id(4, 0));
    version.observe(id(9, 2));
    let edit = Op::Edit {
        id: id(10, 2),
        version: version.clone(),
        deletes: vec![Span { insertion: id(4, 0), start: 2, end: 5 }],
        after: Some(Anchor { insertion: id(4, 0), offset: 2, bias: Bias::Left }),
        text: "hi".into(),
    };
    let undo = Op::Undo { id: id(11, 2), version, counts: vec![(id(10, 2), 1)] };
    let want = json!([
        {
            "kind": "edit",
            "id": {"value": 10, "replica": 2},
            "version": [[0, 4], [2, 9]],
            "deletes": [{"insertion": {"value": 4, "replica": 0}, "start": 2, "end": 5}],
            "after": {"insertion": {"value": 4, "replica": 0}, "offset": 2, "bias": "left"},
            "text": "hi"
        },
        {
            "kind": "undo",
            "id": {"value": 11, "replica": 2},
            "version": [[0, 4], [2, 9]],
            "counts": [[{"value": 10, "replica": 2}, 1]]
        }
    ]);
    let ops = vec![edit, undo];
    assert_eq!(serde_json::to_value(&ops).unwrap(), want);
    assert_eq!(serde_json::from_value::<Vec<Op>>(want).unwrap(), ops);
}

#[test]
fn documents() {
    use circular_types::document::{ReadOnly, TextStyle};
    use circular_types::live::{CheckState, Doc, GithubVersion, Review, ReviewState, Target};
    golden(
        "docf_01JFAKE00000000000000000",
        Document {
            repo: node("R_kgDOrepo"),
            path: "docs/sync.md".into(),
            title: "Sync".into(),
            blob: "b1".into(),
            commit: "c1".into(),
            size: 42,
            style: TextStyle { crlf: true, bom: false, final_newline: true },
            read_only: Some(ReadOnly::TooLarge),
            updated_by: Some(node("U_a")),
            changed_at: t("2026-12-13T10:00:00Z"),
        },
        envelope(
            "docf_01JFAKE00000000000000000",
            json!({"repo": "R_kgDOrepo", "path": "docs/sync.md", "title": "Sync",
                   "blob": "b1", "commit": "c1", "size": 42,
                   "style": {"crlf": true, "bom": false, "final_newline": true},
                   "read_only": "too_large", "updated_by": "U_a",
                   "changed_at": "2026-12-13T10:00:00Z"}),
        ),
    );
    let mut doc = Doc::new(Target::RepoFile {
        repo: node("R_kgDOrepo"),
        branch: "circular/docs/docs/sync".into(),
        path: "docs/sync.md".into(),
    });
    doc.review = Some(Review {
        branch: "circular/docs/docs/sync".into(),
        id: "PR_1".into(),
        number: 12,
        url: "https://github.com/o/r/pull/12".into(),
        state: ReviewState::Draft,
        mergeable: Some(true),
        checks: Some(CheckState::Passing),
        approved: false,
        opened_by: node("U_a"),
    });
    assert_eq!(
        serde_json::to_value(&doc).unwrap(),
        json!({"doc_key": "repo_file:R_kgDOrepo:docs/sync.md", "epochs": 0, "saves": [],
               "target": {"kind": "repo_file", "repo": "R_kgDOrepo",
                          "branch": "circular/docs/docs/sync", "path": "docs/sync.md"},
               "review": {"branch": "circular/docs/docs/sync", "id": "PR_1", "number": 12,
                          "url": "https://github.com/o/r/pull/12", "state": "draft",
                          "mergeable": true, "checks": "passing", "approved": false,
                          "opened_by": "U_a"}})
    );
    let v = GithubVersion::RepoFile { commit: "c".into(), blob: "b".into() };
    assert_eq!(serde_json::to_value(&v).unwrap(), json!({"kind": "repo_file", "commit": "c", "blob": "b"}));
}

#[test]
fn live_docs() {
    use circular_types::live::{Doc, DocClose, DocCursor, GithubVersion, Participant, Presence, SaveRequest, Session, Target};
    use circular_types::api::{ClientFrame, WatchFrame};
    use circular_types::text::{Anchor, Lamport, Version};
    let at = chrono::DateTime::parse_from_rfc3339("2026-12-13T10:00:00Z").unwrap().to_utc();
    let issue = IssueId::from("I_1".to_owned());
    let doc_id = DocId::from("doc_01".to_owned());
    let alice = UserId::from("U_a".to_owned());
    let mut version = Version::default();
    version.observe(Lamport { value: 1, replica: 0 });
    let mut doc = Doc::new(Target::IssueBody { issue: issue.clone() });
    doc.epochs = 1;
    doc.session = Some(Session {
        epoch: 1,
        synced: GithubVersion::IssueBody { prose_sha256: "ab".into() },
        synced_at: version.clone(),
        dirty_since: Some(at),
        contributors: vec![alice.clone()],
        left_at: None,
        participants: vec![Participant { replica: 2, user: alice.clone(), writer: true, color: 0, instance: "i".into() }],
        replicas: 2,
        saving: None,
        error: None,
    });
    let frames = (
        WatchFrame::DocAck { doc: doc_id.clone(), epoch: 1, seq: 4, through: Lamport { value: 3, replica: 2 }, hash: Some(7) },
        WatchFrame::DocPresence {
            doc: doc_id.clone(),
            replica: 2,
            presence: Presence { focused: true, selections: vec![(Anchor::START, Anchor::END)], lamport: Lamport { value: 3, replica: 2 } },
        },
        WatchFrame::DocClosed { doc: doc_id.clone(), epoch: 1, reason: DocClose::Snapshot },
        ClientFrame::DocJoin {
            target: Target::IssueBody { issue },
            since: Some(DocCursor { doc: doc_id.clone(), epoch: 1, seq: 4, replica: 2 }),
        },
        ClientFrame::DocLeave { doc: doc_id },
        SaveRequest { epoch: 1, through: 4 },
    );
    let want = json!({
      "doc": {
        "doc_key": "issue_body:I_1",
        "epochs": 1,
        "saves": [],
        "session": {
          "contributors": [
            "U_a"
          ],
          "dirty_since": "2026-12-13T10:00:00Z",
          "epoch": 1,
          "participants": [
            {
              "color": 0,
              "instance": "i",
              "replica": 2,
              "user": "U_a",
              "writer": true
            }
          ],
          "replicas": 2,
          "synced": {
            "kind": "issue_body",
            "prose_sha256": "ab"
          },
          "synced_at": [
            [
              0,
              1
            ]
          ]
        },
        "target": {
          "issue": "I_1",
          "kind": "issue_body"
        }
      },
      "frames": [
        {
          "doc": "doc_01",
          "epoch": 1,
          "frame": "doc_ack",
          "hash": 7,
          "seq": 4,
          "through": {
            "replica": 2,
            "value": 3
          }
        },
        {
          "doc": "doc_01",
          "frame": "doc_presence",
          "presence": {
            "focused": true,
            "lamport": {
              "replica": 2,
              "value": 3
            },
            "selections": [
              [
                {
                  "bias": "left",
                  "insertion": {
                    "replica": 0,
                    "value": 0
                  },
                  "offset": 0
                },
                {
                  "bias": "right",
                  "insertion": {
                    "replica": 65535,
                    "value": 4_294_967_295u32
                  },
                  "offset": 0
                }
              ]
            ]
          },
          "replica": 2
        },
        {
          "doc": "doc_01",
          "epoch": 1,
          "frame": "doc_closed",
          "reason": "snapshot"
        },
        {
          "frame": "doc_join",
          "since": {
            "doc": "doc_01",
            "epoch": 1,
            "replica": 2,
            "seq": 4
          },
          "target": {
            "issue": "I_1",
            "kind": "issue_body"
          }
        },
        {
          "doc": "doc_01",
          "frame": "doc_leave"
        },
        {
          "epoch": 1,
          "through": 4
        }
      ]
    }
    );
    let got = json!({"doc": doc, "frames": frames});
    assert_eq!(got, want);
}

#[test]
fn pull_requests() {
    use circular_types::live::CheckState;
    use circular_types::pull::*;

    let head = PullHead {
        repo: node("R_kgDOrepo"),
        number: 7,
        title: "Speed up sync".into(),
        state: PullState::Open,
        draft: false,
        author: Some(node("U_kgDOme")),
        assignees: vec![node("U_kgDOme")],
        labels: vec![node("LA_kwDOx")],
        milestone: None,
        base: BranchTip {
            name: "main".into(),
            oid: "b1".into(),
        },
        head: HeadRef {
            name: "fast".into(),
            repo: Some(node("R_kgDOrepo")),
            owner: Some("metor-io".into()),
            oid: "h1".into(),
        },
        merge_base: None,
        revision: None,
        revisions: 0,
        changed_files: 3,
        additions: 10,
        deletions: 2,
        mergeable: Mergeable::Mergeable,
        merge_state: Some(MergeState::Blocked),
        review_decision: Some(ReviewDecision::ReviewRequired),
        requests: vec![
            ReviewRequest {
                reviewer: Reviewer::User(node("U_kgDOyou")),
                requested_at: Some(t("2026-12-01T00:00:00Z")),
                by: Some(node("U_kgDOme")),
            },
            ReviewRequest {
                reviewer: Reviewer::Team {
                    id: node("T_kwDOteam"),
                    slug: "eng".into(),
                },
                requested_at: None,
                by: None,
            },
        ],
        latest_reviews: vec![ReviewSummary {
            review: node("PRR_1"),
            author: node("U_kgDOthem"),
            state: ReviewState::Commented,
            commit: Some("h0".into()),
            submitted_at: t("2026-12-02T00:00:00Z"),
        }],
        threads: ThreadSummary {
            total: 2,
            unresolved: 1,
        },
        checks: Some(CheckSummary {
            state: CheckState::Failing,
            total: 4,
            failing: 1,
            pending: 1,
            required_failing: 1,
        }),
        queue: Some(QueueEntry {
            position: 2,
            state: QueueState::AwaitingChecks,
            enqueued_at: t("2026-12-03T00:00:00Z"),
            eta_secs: Some(600),
        }),
        auto_merge: Some(AutoMerge {
            method: MergeMethod::Squash,
            enabled_by: Some(node("U_kgDOme")),
            enabled_at: None,
        }),
        merge_methods: vec![MergeMethod::Merge, MergeMethod::Squash],
        queue_required: true,
        stack: Some(StackPlace {
            stack: "ST_1".into(),
            position: 1,
            size: 2,
        }),
        closes: vec![node("I_kwDOAbc")],
        comment_count: 3,
        github_created_at: t("2026-12-01T00:00:00Z"),
        github_updated_at: t("2026-12-03T00:00:00Z"),
        closed_at: None,
        merged_at: None,
        merged_by: None,
    };
    let head_json = json!({
        "repo": "R_kgDOrepo", "number": 7, "title": "Speed up sync", "state": "open",
        "draft": false, "author": "U_kgDOme", "assignees": ["U_kgDOme"], "labels": ["LA_kwDOx"],
        "base": {"name": "main", "oid": "b1"},
        "head": {"name": "fast", "repo": "R_kgDOrepo", "owner": "metor-io", "oid": "h1"},
        "revisions": 0, "changed_files": 3, "additions": 10, "deletions": 2,
        "mergeable": "mergeable", "merge_state": "blocked", "review_decision": "review_required",
        "requests": [
            {"reviewer": {"user": "U_kgDOyou"}, "requested_at": "2026-12-01T00:00:00Z",
             "by": "U_kgDOme"},
            {"reviewer": {"team": {"id": "T_kwDOteam", "slug": "eng"}}},
        ],
        "latest_reviews": [{"review": "PRR_1", "author": "U_kgDOthem", "state": "commented",
                            "commit": "h0", "submitted_at": "2026-12-02T00:00:00Z"}],
        "threads": {"total": 2, "unresolved": 1},
        "checks": {"state": "failing", "total": 4, "failing": 1, "pending": 1,
                   "required_failing": 1},
        "queue": {"position": 2, "state": "awaiting_checks",
                  "enqueued_at": "2026-12-03T00:00:00Z", "eta_secs": 600},
        "auto_merge": {"method": "squash", "enabled_by": "U_kgDOme"},
        "merge_methods": ["merge", "squash"], "queue_required": true,
        "stack": {"stack": "ST_1", "position": 1, "size": 2},
        "closes": ["I_kwDOAbc"],
        "comment_count": 3,
        "github_created_at": "2026-12-01T00:00:00Z",
        "github_updated_at": "2026-12-03T00:00:00Z",
    });
    golden("PR_kwDO7", head.clone(), envelope("PR_kwDO7", head_json.clone()));
    let mut full_json = head_json;
    full_json["body"] = json!("Faster.");
    full_json["body_at"] = json!("2026-12-03T00:00:00Z");
    golden(
        "PR_kwDO7",
        PullRequest {
            fields: head,
            body: "Faster.".into(),
            body_at: Some(t("2026-12-03T00:00:00Z")),
        },
        envelope("PR_kwDO7", full_json),
    );
    golden(
        "PRR_1",
        PullReview {
            pull: node("PR_kwDO7"),
            author: Some(node("U_kgDOthem")),
            state: ReviewState::ChangesRequested,
            body: "Needs tests.".into(),
            commit: Some("h0".into()),
            submitted_at: t("2026-12-02T00:00:00Z"),
        },
        envelope(
            "PRR_1",
            json!({"pull": "PR_kwDO7", "author": "U_kgDOthem", "state": "changes_requested",
                   "body": "Needs tests.", "commit": "h0",
                   "submitted_at": "2026-12-02T00:00:00Z"}),
        ),
    );
    golden(
        "PRRT_1",
        ReviewThread {
            pull: node("PR_kwDO7"),
            path: "src/sync.rs".into(),
            subject: ThreadSubject::Line {
                side: Side::Right,
                line: 12,
                start: Some(LineRef {
                    side: Side::Right,
                    line: 10,
                }),
            },
            original: ThreadSubject::File,
            original_commit: Some("h0".into()),
            outdated: false,
            resolved: true,
            resolved_by: Some(node("U_kgDOme")),
            comments: vec![node("PRRC_1")],
        },
        envelope(
            "PRRT_1",
            json!({"pull": "PR_kwDO7", "path": "src/sync.rs",
                   "subject": {"on": "line", "side": "right", "line": 12,
                               "start": {"side": "right", "line": 10}},
                   "original": {"on": "file"}, "original_commit": "h0",
                   "outdated": false, "resolved": true, "resolved_by": "U_kgDOme",
                   "comments": ["PRRC_1"]}),
        ),
    );
    golden(
        "PRRC_1",
        ReviewComment {
            pull: node("PR_kwDO7"),
            thread: node("PRRT_1"),
            review: Some(node("PRR_1")),
            author: Some(node("U_kgDOthem")),
            body: "Why?".into(),
            commit: Some("h0".into()),
            minimized: Some("outdated".into()),
            github_created_at: t("2026-12-02T00:00:00Z"),
            github_updated_at: t("2026-12-02T00:00:00Z"),
        },
        envelope(
            "PRRC_1",
            json!({"pull": "PR_kwDO7", "thread": "PRRT_1", "review": "PRR_1",
                   "author": "U_kgDOthem", "body": "Why?", "commit": "h0",
                   "minimized": "outdated",
                   "github_created_at": "2026-12-02T00:00:00Z",
                   "github_updated_at": "2026-12-02T00:00:00Z"}),
        ),
    );
    golden(
        "prv_01JF8ZQK3V7W9X2Y4Z6A8B0C1D",
        PullRevision {
            pull: node("PR_kwDO7"),
            ordinal: 2,
            head: "h1".into(),
            base_tip: "b1".into(),
            merge_base: "m1".into(),
            kind: RevisionKind::ForcePush,
            pushed_by: None,
            observed_at: t("2026-12-03T00:00:00Z"),
            files: vec![RevisionFile {
                path: "src/sync.rs".into(),
                previous_path: None,
                status: FileStatus::Modified,
                base_blob: Some("bb".into()),
                head_blob: Some("hb".into()),
                additions: 10,
                deletions: 2,
                size: 4096,
                binary: false,
                generated: false,
                hunks: Some(vec![Hunk {
                    old_start: 1,
                    old_lines: 3,
                    new_start: 1,
                    new_lines: 11,
                }]),
            }],
            truncated: false,
        },
        envelope(
            "prv_01JF8ZQK3V7W9X2Y4Z6A8B0C1D",
            json!({"pull": "PR_kwDO7", "ordinal": 2, "head": "h1", "base_tip": "b1",
                   "merge_base": "m1", "kind": "force_push",
                   "observed_at": "2026-12-03T00:00:00Z",
                   "files": [{"path": "src/sync.rs", "status": "modified", "base_blob": "bb",
                              "head_blob": "hb", "additions": 10, "deletions": 2, "size": 4096,
                              "binary": false, "generated": false,
                              "hunks": [{"old_start": 1, "old_lines": 3, "new_start": 1,
                                         "new_lines": 11}]}],
                   "truncated": false}),
        ),
    );
    golden(
        "pvw_01JF8ZQK3V7W9X2Y4Z6A8B0C1D",
        PullViewer {
            owner: node("U_kgDOme"),
            pull: node("PR_kwDO7"),
            viewed: BTreeMap::from([("src/sync.rs".to_owned(), ViewedState::Viewed)]),
            pending: Some(PendingReview {
                id: "PRR_pending".into(),
                body: String::new(),
                commit: "h1".into(),
                threads: vec![PendingThread {
                    id: "PRRC_p".into(),
                    path: "src/sync.rs".into(),
                    subject: ThreadSubject::File,
                    body: "Hm".into(),
                }],
                replies: vec![PendingReply {
                    id: "PRRC_r".into(),
                    thread: node("PRRT_1"),
                    body: "Ok".into(),
                }],
            }),
            can: ViewerCan {
                update: true,
                ..ViewerCan::default()
            },
            permission: RepoPermission::Write,
            head: "h1".into(),
            read_at: t("2026-12-03T00:00:00Z"),
            opened_at: t("2026-12-02T00:00:00Z"),
        },
        envelope(
            "pvw_01JF8ZQK3V7W9X2Y4Z6A8B0C1D",
            json!({"owner": "U_kgDOme", "pull": "PR_kwDO7",
                   "viewed": {"src/sync.rs": "viewed"},
                   "pending": {"id": "PRR_pending", "body": "", "commit": "h1",
                               "threads": [{"id": "PRRC_p", "path": "src/sync.rs",
                                            "subject": {"on": "file"}, "body": "Hm"}],
                               "replies": [{"id": "PRRC_r", "thread": "PRRT_1", "body": "Ok"}]},
                   "can": {"update": true, "merge_as_admin": false, "enable_auto_merge": false,
                           "apply_suggestions": false},
                   "permission": "write", "head": "h1", "read_at": "2026-12-03T00:00:00Z",
                   "opened_at": "2026-12-02T00:00:00Z"}),
        ),
    );
    golden(
        "IC_kwDOpr",
        Comment {
            subject: CommentSubject::Pull(node("PR_kwDO7")),
            author: None,
            body: "Ship it".into(),
            minimized: Some("resolved".into()),
            github_created_at: t("2026-12-01T00:00:00Z"),
            github_updated_at: t("2026-12-01T00:00:00Z"),
        },
        envelope(
            "IC_kwDOpr",
            json!({"subject": {"pull": "PR_kwDO7"}, "body": "Ship it", "minimized": "resolved",
                   "github_created_at": "2026-12-01T00:00:00Z",
                   "github_updated_at": "2026-12-01T00:00:00Z"}),
        ),
    );
}
