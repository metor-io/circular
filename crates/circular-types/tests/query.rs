//! The query language (plan 06 §2): parsing, resolution and matching.

use chrono::{DateTime, NaiveDate, Utc};
use circular_types::api::IssueHead;
use circular_types::query::{Cmp, Context, Key, Map, Query, RefTerm};
use circular_types::*;
use serde::de::DeserializeOwned;
use serde_json::json;

fn t(s: &str) -> DateTime<Utc> {
    s.parse().unwrap()
}

fn node<T: From<String>>(s: &str) -> T {
    T::from(s.to_owned())
}

fn obj<T: Spec>(id: &str, spec: T) -> (T::Id, Object<T>)
where
    T::Id: From<String>,
{
    let o = Object {
        id: node(id),
        version: 1,
        created_at: t("2026-12-01T00:00:00Z"),
        updated_at: t("2026-12-01T00:00:00Z"),
        derived: Default::default(),
        spec,
    };
    (o.id.clone(), o)
}

fn from<T: DeserializeOwned>(v: serde_json::Value) -> T {
    serde_json::from_value(v).unwrap()
}

fn workspace() -> Workspace {
    from(json!({
        "name": "Metor",
        "installation_id": 1,
        "project": {"id": "PVT_1", "owner": "metor", "number": 1, "title": "Roadmap"},
        "statuses": [
            {"id": "todo", "name": "Todo", "color": "GRAY", "category": "unstarted"},
            {"id": "triage", "name": "Triage", "color": "GRAY", "category": "unstarted"},
            {"id": "doing", "name": "In Progress", "color": "BLUE", "category": "started"},
            {"id": "done", "name": "Done", "color": "GREEN", "category": "done"}
        ],
        "mapping": {"status": "PVTSSF_status"},
        "iterations": [
            {"id": "it1", "title": "Cycle 1", "start": "2026-11-30", "duration_days": 7},
            {"id": "it2", "title": "Cycle 2", "start": "2026-12-07", "duration_days": 7},
            {"id": "it3", "title": "Cycle 3", "start": "2026-12-14", "duration_days": 7}
        ],
        "default_done": "done",
        "estimate_scale": "t_shirt"
    }))
}

struct World {
    workspace: Workspace,
    issues: Map<IssueHead>,
    items: Map<ProjectItem>,
    repos: Map<Repo>,
    users: Map<User>,
    labels: Map<Label>,
    milestones: Map<Milestone>,
    me: UserId,
}

impl World {
    fn new() -> Self {
        let repo = |owner: &str, name: &str| -> Repo {
            from(json!({"owner": owner, "name": name, "private": false, "archived": false}))
        };
        let user = |login: &str| -> User {
            from(json!({"login": login, "avatar_url": "https://x/a.png", "bot": false}))
        };
        let label = |repo: &str, name: &str| -> Label {
            from(json!({"repo": repo, "name": name, "color": "fff"}))
        };
        let head = |repo: &str, number: u64, title: &str| IssueHead {
            repo: node(repo),
            number,
            former_refs: Vec::new(),
            title: title.into(),
            meta: MetaState::Absent,
            state: IssueState::Open,
            author: Some(node("U_ann")),
            assignees: Vec::new(),
            labels: Vec::new(),
            milestone: None,
            issue_type: None,
            parent: None,
            sub_issues: Vec::new(),
            blocked_by: Vec::new(),
            comment_count: 0,
            github_created_at: t("2026-11-01T00:00:00Z"),
            github_updated_at: t("2026-12-10T00:00:00Z"),
            closed_at: None,
        };
        let item = |issue: &str, status: Option<&str>, position: &str| ProjectItem {
            workspace: node("ws_1"),
            issue: node(issue),
            status: status.map(node),
            priority: None,
            estimate: None,
            start: None,
            target: None,
            cycle: None,
            position: position.into(),
            fields: Default::default(),
            archived: false,
        };

        // I_1: core#1, open, todo, assigned to me, bug, urgent, M, current cycle.
        let mut i1 = head("R_core", 1, "Crash on save");
        i1.assignees = vec![node("U_me")];
        i1.labels = vec![node("LA_bug_core")];
        i1.blocked_by = vec![node("I_2")];
        let mut p1 = item("I_1", Some("todo"), "a0");
        p1.priority = Some(Priority::Urgent);
        p1.estimate = Some(3.0);
        p1.cycle = Some(node("it2"));
        p1.target = Some(NaiveDate::from_ymd_opt(2026, 12, 20).unwrap());

        // I_2: web#1, open, doing, a parent, blocking I_1, low, stale, milestone.
        let mut i2 = head("R_web", 1, "Redesign settings");
        i2.sub_issues = vec![node("I_3")];
        i2.labels = vec![node("LA_bug_web")];
        i2.milestone = Some(node("MI_v1"));
        i2.github_updated_at = t("2026-10-01T00:00:00Z");
        i2.issue_type = Some("Feature".into());
        let mut p2 = item("I_2", Some("doing"), "a1");
        p2.priority = Some(Priority::Low);
        p2.estimate = Some(8.0);

        // I_3: core#2, closed, done, a child of I_2, no status fields.
        let mut i3 = head("R_core", 2, "Old thing");
        i3.state = IssueState::Closed {
            reason: CloseReason::Completed,
        };
        i3.parent = Some(node("I_2"));
        i3.author = Some(node("U_me"));
        let p3 = item("I_3", Some("done"), "a2");

        // I_4: web#2, open, no status.
        let i4 = head("R_web", 2, "Triage me");
        let p4 = item("I_4", None, "a3");

        Self {
            workspace: workspace(),
            issues: [
                obj("I_1", i1),
                obj("I_2", i2),
                obj("I_3", i3),
                obj("I_4", i4),
            ]
            .into(),
            items: [
                obj("PVTI_1", p1),
                obj("PVTI_2", p2),
                obj("PVTI_3", p3),
                obj("PVTI_4", p4),
            ]
            .into(),
            repos: [
                obj("R_core", repo("metor", "core")),
                obj("R_web", repo("metor", "web")),
            ]
            .into(),
            users: [obj("U_me", user("me-login")), obj("U_ann", user("ann"))].into(),
            labels: [
                obj("LA_bug_core", label("R_core", "bug")),
                obj("LA_bug_web", label("R_web", "Bug")),
                obj("LA_docs", label("R_web", "docs")),
            ]
            .into(),
            milestones: [obj(
                "MI_v1",
                from::<Milestone>(
                    json!({"repo": "R_web", "number": 1, "title": "v1", "open": true}),
                ),
            )]
            .into(),
            me: node("U_me"),
        }
    }

    fn ctx(&self) -> Context<'_> {
        Context {
            workspace: &self.workspace,
            issues: &self.issues,
            items: &self.items,
            repos: &self.repos,
            users: &self.users,
            labels: &self.labels,
            milestones: &self.milestones,
            me: Some(&self.me),
            // Inside Cycle 2.
            today: NaiveDate::from_ymd_opt(2026, 12, 12).unwrap(),
        }
    }

    /// The issues `q` matches, as ids sorted.
    fn run(&self, q: &str) -> Vec<String> {
        let ctx = self.ctx();
        let r = Query::parse(q).unwrap().resolve(&ctx).unwrap();
        let mut out: Vec<String> = self
            .items
            .values()
            .filter(|i| r.matches(&i.spec.issue, &self.issues[&i.spec.issue].spec, &i.spec))
            .map(|i| i.spec.issue.as_str().to_owned())
            .collect();
        out.sort();
        out
    }

    fn error(&self, q: &str) -> String {
        match Query::parse(q) {
            Err(e) => e.message,
            Ok(p) => p.resolve(&self.ctx()).unwrap_err().message,
        }
    }
}

#[test]
fn parse_splits_filters_and_text() {
    let q = Query::parse(r#"crash -label:bug,"won't fix" priority:>=high core#12 #7 "save file""#)
        .unwrap();
    assert_eq!(q.text, r#"crash core#12 #7 "save file""#);
    assert_eq!(q.filters.len(), 2);
    let label = &q.filters[0];
    assert!(label.negated);
    assert_eq!(label.key, Key::Label);
    let vals: Vec<&str> = label.values.iter().map(|v| v.text.as_str()).collect();
    assert_eq!(vals, ["bug", "won't fix"]);
    assert_eq!(label.range, 6..28);
    assert_eq!(q.filters[1].values[0].cmp, Cmp::Ge);
    assert_eq!(q.filters[1].values[0].text, "high");
    assert_eq!(
        q.refs,
        [
            RefTerm::InRepo {
                repo: "core".into(),
                number: 12
            },
            RefTerm::Number(7)
        ]
    );
    assert!(q.has_text());
    assert!(!Query::parse("is:open").unwrap().has_text());
}

#[test]
fn parse_errors_carry_ranges() {
    let e = Query::parse("fix colour:red").unwrap_err();
    assert_eq!(e.range, 4..14);
    assert!(e.message.contains("colour"), "{}", e.message);
    let e = Query::parse(r#"a "open"#).unwrap_err();
    assert_eq!(e.range, 2..7);
    let e = Query::parse("label:").unwrap_err();
    assert!(e.message.contains("needs a value"), "{}", e.message);
    // URLs and colons in prose stay text.
    let q = Query::parse("see https://example.com/x note: later").unwrap();
    assert!(q.filters.is_empty());
    assert_eq!(q.text, "see https://example.com/x note: later");
}

#[test]
fn status_by_name_category_and_none() {
    let w = World::new();
    assert_eq!(w.run("status:todo"), ["I_1"]);
    assert_eq!(w.run(r#"status:"in progress""#), ["I_2"]);
    assert_eq!(w.run("status:unstarted"), ["I_1"]);
    assert_eq!(w.run("status:started,done"), ["I_2", "I_3"]);
    assert_eq!(w.run("status:none"), ["I_4"]);
    assert_eq!(w.run("-status:none"), ["I_1", "I_2", "I_3"]);
    assert!(w.error("status:shipped").contains("no status `shipped`"));
}

#[test]
fn is_filters() {
    let w = World::new();
    assert_eq!(w.run("is:open"), ["I_1", "I_2", "I_4"]);
    assert_eq!(w.run("is:closed"), ["I_3"]);
    assert_eq!(w.run("is:blocked"), ["I_1"]);
    assert_eq!(w.run("is:blocking"), ["I_2"]);
    assert_eq!(w.run("is:parent"), ["I_2"]);
    assert_eq!(w.run("is:child"), ["I_3"]);
    assert_eq!(w.run("is:stale"), ["I_2"]);
    assert!(w.error("is:weird").contains("expected open"));
}

#[test]
fn people_repos_labels_milestones() {
    let w = World::new();
    assert_eq!(w.run("assignee:@me"), ["I_1"]);
    assert_eq!(w.run("assignee:me-login"), ["I_1"]);
    assert_eq!(w.run("assignee:none"), ["I_2", "I_3", "I_4"]);
    assert_eq!(w.run("author:ann"), ["I_1", "I_2", "I_4"]);
    assert_eq!(w.run("author:@me"), ["I_3"]);
    assert_eq!(w.run("repo:web"), ["I_2", "I_4"]);
    assert_eq!(w.run("repo:metor/core"), ["I_1", "I_3"]);
    // One name, two repos: both labels match, case ignored.
    assert_eq!(w.run("label:BUG"), ["I_1", "I_2"]);
    assert_eq!(w.run("label:none"), ["I_3", "I_4"]);
    assert_eq!(w.run("milestone:v1"), ["I_2"]);
    assert_eq!(w.run("-milestone:none"), ["I_2"]);
    assert!(w.error("assignee:nobody").contains("no user"));
    assert!(w.error("label:wontfix").contains("no label"));
    assert!(w.error("repo:mobile").contains("no repo"));
}

#[test]
fn ordered_fields() {
    let w = World::new();
    assert_eq!(w.run("priority:urgent"), ["I_1"]);
    assert_eq!(w.run("priority:>=medium"), ["I_1"]);
    assert_eq!(w.run("priority:<high"), ["I_2"]);
    assert_eq!(w.run("priority:none"), ["I_3", "I_4"]);
    assert_eq!(w.run("estimate:M"), ["I_1"]);
    assert_eq!(w.run("estimate:>3"), ["I_2"]);
    assert_eq!(w.run("estimate:<=xl"), ["I_1", "I_2"]);
    assert_eq!(w.run("target:<2027-01-01"), ["I_1"]);
    assert_eq!(w.run("target:>=today"), ["I_1"]);
    assert_eq!(w.run("target:none"), ["I_2", "I_3", "I_4"]);
    assert!(w.error("priority:p0").contains("expected urgent"));
    assert!(w.error("target:soon").contains("a date"));
}

#[test]
fn cycles_has_parent_type() {
    let w = World::new();
    assert_eq!(w.run("cycle:current"), ["I_1"]);
    assert_eq!(w.run(r#"cycle:"cycle 2""#), ["I_1"]);
    assert_eq!(w.run("cycle:next"), Vec::<String>::new());
    assert_eq!(w.run("cycle:none"), ["I_2", "I_3", "I_4"]);
    assert_eq!(w.run("has:estimate"), ["I_1", "I_2"]);
    assert_eq!(w.run("-has:parent"), ["I_1", "I_2", "I_4"]);
    assert_eq!(w.run("parent:web#1"), ["I_3"]);
    assert_eq!(w.run("parent:metor/web#1"), ["I_3"]);
    assert_eq!(w.run("type:feature"), ["I_2"]);
    assert!(w.error("cycle:99").contains("no cycle"));
    // #1 is in both repos, so it's ambiguous.
    assert!(w.error("parent:#1").contains("no issue"));
}

#[test]
fn filters_combine() {
    let w = World::new();
    assert_eq!(w.run("is:open repo:core"), ["I_1"]);
    assert_eq!(w.run("is:open -label:bug"), ["I_4"]);
    assert_eq!(w.run("label:bug,docs priority:low"), ["I_2"]);
    assert_eq!(w.run("crash"), ["I_1", "I_2", "I_3", "I_4"]);
}

#[test]
fn refs_resolve_when_unambiguous() {
    let w = World::new();
    let ctx = w.ctx();
    let refs = |q: &str| -> Vec<String> {
        Query::parse(q)
            .unwrap()
            .resolve(&ctx)
            .unwrap()
            .refs
            .iter()
            .map(|i| i.as_str().to_owned())
            .collect()
    };
    assert_eq!(refs("core#2 web#1"), ["I_3", "I_2"]);
    assert_eq!(refs("metor/web#2"), ["I_4"]);
    assert!(refs("#1").is_empty());
    assert!(refs("core#99").is_empty());
}

#[test]
fn pull_request_filters() {
    use circular_types::pull::PullHead;

    let w = World::new();
    let pull = |extra: serde_json::Value| -> PullHead {
        let mut v = json!({
            "repo": "R_core", "number": 9, "title": "Fix", "state": "open", "draft": false,
            "author": "U_ann",
            "base": {"name": "main", "oid": "b"}, "head": {"name": "fix", "oid": "h"},
            "changed_files": 1, "additions": 1, "deletions": 0, "mergeable": "mergeable",
            "comment_count": 0,
            "github_created_at": "2026-12-01T00:00:00Z", "github_updated_at": "2026-12-10T00:00:00Z",
        });
        for (k, x) in extra.as_object().unwrap() {
            v[k] = x.clone();
        }
        from(v)
    };
    let pulls = [
        ("asked", pull(json!({"requests": [{"reviewer": {"user": "U_me"}}],
                               "review_decision": "review_required",
                               "checks": {"state": "failing", "total": 2, "failing": 1,
                                          "pending": 0, "required_failing": 1}}))),
        ("draft", pull(json!({"draft": true, "author": "U_me", "repo": "R_web"}))),
        ("merged", pull(json!({"state": "merged", "merged_at": "2026-12-09T00:00:00Z",
                               "latest_reviews": [{"review": "PRR_1", "author": "U_me",
                                   "state": "approved", "submitted_at": "2026-12-08T00:00:00Z"}],
                               "review_decision": "approved"}))),
        ("queued", pull(json!({"queue": {"position": 1, "state": "awaiting_checks",
                                         "enqueued_at": "2026-12-09T00:00:00Z"},
                               "stack": {"stack": "S", "position": 1, "size": 2},
                               "labels": ["LA_bug_core"]}))),
    ];
    let ctx = w.ctx();
    let run = |q: &str| -> Vec<&str> {
        let r = Query::parse(q).unwrap().resolve(&ctx).unwrap();
        pulls
            .iter()
            .filter(|(_, p)| r.matches_pull(p))
            .map(|(name, _)| *name)
            .collect()
    };
    assert_eq!(run("is:pr"), ["asked", "draft", "merged", "queued"]);
    assert_eq!(run("is:open"), ["asked", "draft", "queued"]);
    assert_eq!(run("is:merged"), ["merged"]);
    assert_eq!(run("state:merged"), ["merged"]);
    assert_eq!(run("state:closed"), ["merged"]);
    assert_eq!(run("is:draft"), ["draft"]);
    assert_eq!(run("draft:no"), ["asked", "merged", "queued"]);
    assert_eq!(run("review:requested"), ["asked"]);
    assert_eq!(run("review:approved"), ["merged"]);
    assert_eq!(run("reviewer:@me"), ["asked"]);
    assert_eq!(run("reviewed-by:@me"), ["merged"]);
    assert_eq!(run("involves:@me"), ["asked", "draft", "merged"]);
    assert_eq!(run("author:@me"), ["draft"]);
    assert_eq!(run("checks:failing"), ["asked"]);
    assert_eq!(run("queue:yes"), ["queued"]);
    assert_eq!(run("queue:awaiting_checks"), ["queued"]);
    assert_eq!(run("stack:yes"), ["queued"]);
    assert_eq!(run("repo:web"), ["draft"]);
    assert_eq!(run("label:bug"), ["queued"]);
    // Issue-only filters leave pull requests out, negated or not.
    assert!(run("status:todo").is_empty());
    assert!(run("-status:todo").is_empty());
    assert!(run("is:issue").is_empty());
    assert!(Query::parse("is:pr").unwrap().resolve(&ctx).unwrap().pulls_only());
    // And pull request filters leave issues out.
    assert!(w.run("is:pr").is_empty());
    assert!(w.run("review:requested").is_empty());
    assert_eq!(w.run("is:issue"), ["I_1", "I_2", "I_3", "I_4"]);
    assert_eq!(w.run("involves:@me"), ["I_1", "I_3"]);
}

#[test]
fn viewed_filter_reads_the_callers_viewer() {
    use circular_types::pull::{PullHead, PullViewer};

    let w = World::new();
    let pull: PullHead = from(json!({
        "repo": "R_core", "number": 9, "title": "Fix", "state": "open", "draft": false,
        "base": {"name": "main", "oid": "b"}, "head": {"name": "fix", "oid": "h"},
        "changed_files": 2, "additions": 1, "deletions": 0, "mergeable": "mergeable",
        "comment_count": 0,
        "github_created_at": "2026-12-01T00:00:00Z", "github_updated_at": "2026-12-10T00:00:00Z",
    }));
    let viewer = |marks: serde_json::Value| -> PullViewer {
        from(json!({"owner": "U_me", "pull": "PR_1", "viewed": marks,
                    "can": {"update": true, "merge_as_admin": false, "enable_auto_merge": false,
                            "apply_suggestions": false},
                    "permission": "write", "head": "h",
                    "read_at": "2026-12-10T00:00:00Z", "opened_at": "2026-12-10T00:00:00Z"}))
    };
    let all = viewer(json!({"a.rs": "viewed", "b.rs": "viewed"}));
    let some = viewer(json!({"a.rs": "viewed", "b.rs": "dismissed"}));
    let none = viewer(json!({"a.rs": "unviewed", "b.rs": "dismissed"}));
    let ctx = w.ctx();
    let check = |q: &str, v: Option<&PullViewer>| {
        Query::parse(q).unwrap().resolve(&ctx).unwrap().matches_pull_with(&pull, v)
    };
    assert!(check("viewed:all", Some(&all)));
    assert!(!check("viewed:all", Some(&some)));
    assert!(check("viewed:some", Some(&some)));
    assert!(check("viewed:none", Some(&none)));
    assert!(check("viewed:none", None));
    assert!(check("-viewed:all", Some(&some)));
    // Without the caller's state, nothing counts as viewed.
    let r = Query::parse("viewed:all").unwrap().resolve(&ctx).unwrap();
    assert!(!r.matches_pull(&pull));
    assert!(Query::parse("viewed:maybe").unwrap().resolve(&ctx).is_err());
    // An issue has no viewed files.
    assert!(w.run("viewed:none").is_empty());
}
