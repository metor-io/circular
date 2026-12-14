//! Pure mappings from GitHub's responses to Circular's objects (plan 02 §4).

use std::collections::BTreeMap;

use circular_github::queries::{
    GhActor, GhComment, GhField, GhFieldValue, GhIssue, GhIssueFieldValue, GhIssueState, GhItem, GhLabel, GhMilestone,
    GhProject, GhRepo, GhUser,
};
use circular_types::pull::{CommentSubject, ReviewerKind};
use circular_types::{
    CloseReason, Comment, PullId, CommentId, FieldId, FieldValue, Issue, IssueFieldRef, IssueId, IssueRef, IssueState,
    Iteration, IterationId, Label, LabelId, MetaState, Milestone, MilestoneId, OptionId,
    ProjectItem, Repo, RepoId, StatusCategory, StatusOption, User, UserId, Workspace, WorkspaceId,
};

/// An issue's own `owner/repo#N`.
pub fn issue_ref(gh: &GhIssue) -> IssueRef {
    IssueRef {
        owner: gh.repository.owner.login.clone(),
        repo: gh.repository.name.clone(),
        number: gh.number,
    }
}

/// The issue, keeping the `former_refs` sync has collected (D60).
///
/// `gh`'s connections must already be complete.
pub fn issue(gh: &GhIssue, former_refs: Vec<IssueRef>) -> Issue {
    let own = issue_ref(gh);
    let (prose, meta) = MetaState::split(&gh.body, Some(&own));
    let ids = |c: &circular_github::queries::Connection<circular_github::queries::Node>| {
        c.items().map(|n| IssueId::from(n.id.clone())).collect()
    };
    Issue {
        repo: RepoId::from(gh.repository.id.clone()),
        number: gh.number,
        former_refs,
        title: gh.title.clone(),
        prose,
        meta,
        state: state(gh.state, gh.state_reason.as_deref()),
        author: gh.author.as_ref().and_then(actor_id),
        assignees: gh
            .assignees
            .items()
            .map(|u| UserId::from(u.id.clone()))
            .collect(),
        labels: gh
            .labels
            .iter()
            .flat_map(|c| c.items())
            .map(|l| LabelId::from(l.id.clone()))
            .collect(),
        milestone: gh
            .milestone
            .as_ref()
            .map(|m| MilestoneId::from(m.id.clone())),
        issue_type: gh.issue_type.as_ref().map(|t| t.name.clone()),
        parent: gh.parent.as_ref().map(|p| IssueId::from(p.id.clone())),
        sub_issues: ids(&gh.sub_issues),
        blocked_by: ids(&gh.blocked_by),
        comment_count: gh.comments.total_count,
        github_created_at: gh.created_at,
        github_updated_at: gh.updated_at,
        closed_at: gh.closed_at,
    }
}

/// A missing reason on a closed issue reads as completed (gap-fill 10).
fn state(state: GhIssueState, reason: Option<&str>) -> IssueState {
    match state {
        GhIssueState::Open => IssueState::Open,
        GhIssueState::Closed => IssueState::Closed {
            reason: match reason {
                Some("NOT_PLANNED") => CloseReason::NotPlanned,
                Some("DUPLICATE") => CloseReason::Duplicate,
                _ => CloseReason::Completed,
            },
        },
    }
}

/// The repo, with `stored`'s former names and its old name added if it was renamed (D60).
pub fn repo(gh: &GhRepo, stored: Option<&Repo>) -> Repo {
    let mut former_names = stored.map(|r| r.former_names.clone()).unwrap_or_default();
    let new = Repo {
        owner: gh.owner.login.clone(),
        name: gh.name.clone(),
        former_names: Vec::new(),
        private: gh.is_private,
        archived: gh.is_archived,
    };
    if let Some(old) = stored {
        let old_name = old.full_name();
        if !old_name.eq_ignore_ascii_case(&new.full_name()) {
            former_names.retain(|n| !n.eq_ignore_ascii_case(&old_name));
            former_names.insert(0, old_name);
        }
    }
    // A repo renamed back drops the name it has again.
    former_names.retain(|n| !n.eq_ignore_ascii_case(&new.full_name()));
    Repo {
        former_names,
        ..new
    }
}

/// The user behind an author, if it is an account GitHub still has. Deleted accounts read as
/// the "ghost" user with no node, or as null.
pub fn actor(a: &GhActor) -> Option<(UserId, User)> {
    let id = actor_id(a)?;
    let user = User {
        login: a.login.clone(),
        name: None,
        avatar_url: a.avatar_url.clone(),
        bot: a.typename == "Bot",
        reviewer: ReviewerKind::Human,
    };
    Some((id, user))
}

pub(super) fn actor_id(a: &GhActor) -> Option<UserId> {
    a.id.as_ref()
        .filter(|_| a.login != "ghost")
        .map(|id| UserId::from(id.clone()))
}

/// An assignee.
pub fn user(u: &GhUser) -> (UserId, User) {
    let user = User {
        login: u.login.clone(),
        name: u.name.clone().filter(|n| !n.is_empty()),
        avatar_url: u.avatar_url.clone(),
        bot: false,
        reviewer: ReviewerKind::Human,
    };
    (UserId::from(u.id.clone()), user)
}

pub fn label(l: &GhLabel, repo: &RepoId) -> (LabelId, Label) {
    let label = Label {
        repo: repo.clone(),
        name: l.name.clone(),
        color: l.color.clone(),
        description: l.description.clone().filter(|d| !d.is_empty()),
    };
    (LabelId::from(l.id.clone()), label)
}

pub fn milestone(m: &GhMilestone, repo: &RepoId) -> (MilestoneId, Milestone) {
    let milestone = Milestone {
        repo: repo.clone(),
        number: m.number,
        title: m.title.clone(),
        due_on: m.due_on.map(|d| d.date_naive()),
        open: m.state == GhIssueState::Open,
    };
    (MilestoneId::from(m.id.clone()), milestone)
}

pub fn comment(c: &GhComment) -> (CommentId, Comment) {
    let comment = Comment {
        subject: match &c.pull_request {
            Some(pr) => CommentSubject::Pull(PullId::from(pr.id.clone())),
            None => CommentSubject::Issue(IssueId::from(c.issue.id.clone())),
        },
        author: c.author.as_ref().and_then(actor_id),
        body: c.body.clone(),
        minimized: c
            .is_minimized
            .then(|| c.minimized_reason.clone().unwrap_or_default().to_lowercase()),
        github_created_at: c.created_at,
        github_updated_at: c.updated_at,
    };
    (CommentId::from(c.id.clone()), comment)
}

/// A Project item holding `issue`, with every field value kept by field id and the typed
/// fields resolved through the workspace's mapping. A value of the wrong type for its role
/// stays in `fields` only.
pub fn item(
    gh: &GhItem,
    issue: IssueId,
    workspace: (&WorkspaceId, &Workspace),
    position: String,
) -> ProjectItem {
    let (ws_id, ws) = workspace;
    let mut fields = BTreeMap::new();
    for v in gh.field_values.items() {
        if let Some((field, value)) = field_value(v, ws) {
            fields.insert(field, value);
        }
    }
    let m = &ws.mapping;
    let get = |f: &Option<FieldId>| f.as_ref().and_then(|f| fields.get(f));
    let select = |v: Option<&FieldValue>| match v {
        Some(FieldValue::SingleSelect { option }) => Some(option.clone()),
        _ => None,
    };
    let date = |v: Option<&FieldValue>| match v {
        Some(FieldValue::Date { date }) => Some(*date),
        _ => None,
    };
    let priority = m
        .priority
        .as_ref()
        .and_then(|p| select(fields.get(&p.field)).and_then(|o| p.level(&o)));
    ProjectItem {
        workspace: ws_id.clone(),
        issue,
        status: select(get(&m.status)),
        priority,
        estimate: match get(&m.estimate) {
            Some(FieldValue::Number { number }) => Some(*number),
            _ => None,
        },
        start: date(get(&m.start)),
        target: date(get(&m.target)),
        cycle: match get(&m.cycle) {
            Some(FieldValue::Iteration { iteration }) => Some(iteration.clone()),
            _ => None,
        },
        position,
        archived: gh.is_archived,
        fields,
    }
}

fn field_value(v: &GhFieldValue, ws: &Workspace) -> Option<(FieldId, FieldValue)> {
    let (field, value) = match v {
        GhFieldValue::Issue { field, value } => {
            let id = FieldId::from(field.id.clone()?);
            let value = match value.as_ref()? {
                GhIssueFieldValue::Text { text } => FieldValue::Text { text: text.clone() },
                GhIssueFieldValue::Number { number } => FieldValue::Number { number: *number },
                GhIssueFieldValue::Date { date } => FieldValue::Date { date: *date },
                // The issue field's option, as the Project option of the same name.
                GhIssueFieldValue::SingleSelect { option_id } => {
                    let theirs = option_id.as_deref()?;
                    let option = ws
                        .issue_fields
                        .get(&id)
                        .and_then(|f| f.options.iter().find(|(_, o)| o.as_str() == theirs))
                        .map_or_else(|| OptionId::from(theirs.to_owned()), |(ours, _)| ours.clone());
                    FieldValue::SingleSelect { option }
                }
                GhIssueFieldValue::Other => return None,
            };
            return Some((id, value));
        }
        GhFieldValue::Text { text, field } => (
            field,
            FieldValue::Text {
                text: text.clone()?,
            },
        ),
        GhFieldValue::Number { number, field } => {
            (field, FieldValue::Number { number: (*number)? })
        }
        GhFieldValue::Date { date, field } => (field, FieldValue::Date { date: (*date)? }),
        GhFieldValue::SingleSelect { option_id, field } => (
            field,
            FieldValue::SingleSelect {
                option: OptionId::from(option_id.clone()?),
            },
        ),
        GhFieldValue::Iteration {
            iteration_id,
            field,
        } => (
            field,
            FieldValue::Iteration {
                iteration: IterationId::from(iteration_id.clone()?),
            },
        ),
        GhFieldValue::Other => return None,
    };
    Some((FieldId::from(field.id.clone()?), value))
}

/// The workspace with its Project's definition refreshed (plan 02 §4).
pub fn definition(gh: &GhProject, stored: &Workspace) -> Workspace {
    let mut ws = stored.clone();
    ws.project.title = gh.title.clone();
    let fields: BTreeMap<&str, &GhField> = gh
        .fields
        .items()
        .filter_map(|f| Some((f.id()?, f)))
        .collect();

    // Unmap fields deleted on GitHub.
    let m = &mut ws.mapping;
    for slot in [
        &mut m.status,
        &mut m.estimate,
        &mut m.start,
        &mut m.target,
        &mut m.cycle,
    ] {
        if let Some(f) = slot
            && !fields.contains_key(f.as_str())
        {
            tracing::warn!(field = %f, project = %gh.id, "mapped field deleted on GitHub; unmapping");
            *slot = None;
        }
    }
    if let Some(p) = &mut m.priority {
        match fields.get(p.field.as_str()) {
            Some(GhField::SingleSelect { options, .. }) => {
                p.options
                    .retain(|_, o| options.iter().any(|x| x.id == o.as_str()));
            }
            _ => {
                tracing::warn!(field = %p.field, project = %gh.id, "priority field deleted on GitHub; unmapping");
                m.priority = None;
            }
        }
    }

    let status = m.status.as_ref().and_then(|f| fields.get(f.as_str()));
    ws.statuses = match status {
        Some(GhField::SingleSelect { options, .. }) => options
            .iter()
            .map(|o| {
                let id = OptionId::from(o.id.clone());
                let category = stored
                    .status(&id)
                    .map_or_else(|| guess_category(&o.name), |s| s.category);
                StatusOption {
                    id,
                    name: o.name.clone(),
                    color: o.color.clone(),
                    category,
                }
            })
            .collect(),
        _ => Vec::new(),
    };
    if let Some(d) = &ws.default_done
        && ws
            .status(d)
            .is_none_or(|s| s.category != StatusCategory::Done)
    {
        ws.default_done = None;
    }

    let cycle = ws
        .mapping
        .cycle
        .as_ref()
        .and_then(|f| fields.get(f.as_str()));
    ws.iterations = match cycle {
        Some(GhField::Iteration { configuration, .. }) => {
            let mut all: Vec<Iteration> = configuration
                .completed_iterations
                .iter()
                .chain(&configuration.iterations)
                .map(|i| Iteration {
                    id: IterationId::from(i.id.clone()),
                    title: i.title.clone(),
                    start: i.start_date,
                    duration_days: i.duration,
                })
                .collect();
            all.sort_by_key(|i| i.start);
            all
        }
        _ => Vec::new(),
    };
    ws.issue_fields = issue_fields(gh);
    ws
}

/// The Project's fields that issue fields back, each with its options matched by name.
fn issue_fields(gh: &GhProject) -> BTreeMap<FieldId, IssueFieldRef> {
    gh.fields
        .items()
        .filter_map(|f| {
            let (id, theirs, options) = match f {
                GhField::Plain { id, issue_field, .. } => (id, issue_field.as_ref()?, &[][..]),
                GhField::SingleSelect { id, issue_field, options, .. } => {
                    (id, issue_field.as_ref()?, options.as_slice())
                }
                _ => return None,
            };
            let options = options
                .iter()
                .filter_map(|o| {
                    let matched = theirs.options.iter().find(|t| t.name == o.name)?;
                    Some((OptionId::from(o.id.clone()), matched.id.clone()))
                })
                .collect();
            Some((FieldId::from(id.clone()), IssueFieldRef { id: theirs.id.clone(), options }))
        })
        .collect()
}

/// A category for a status option sync hasn't seen, from its name (gap-fill 3).
pub fn guess_category(name: &str) -> StatusCategory {
    let n: String = name
        .chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace() || *c == '\'')
        .collect::<String>()
        .trim()
        .to_lowercase();
    match n.as_str() {
        "backlog" => StatusCategory::Backlog,
        "todo" | "to do" | "planned" | "ready" => StatusCategory::Unstarted,
        "done" | "complete" | "completed" => StatusCategory::Done,
        "won't do" | "wont do" | "duplicate" => StatusCategory::Canceled,
        _ if n.starts_with("cancel") => StatusCategory::Canceled,
        _ => StatusCategory::Started,
    }
}

#[cfg(test)]
mod tests {
    use circular_types::{EstimateScale, FieldMapping, Priority, PriorityField, ProjectRef};
    use serde_json::json;

    use super::*;

    fn gh_issue(extra: serde_json::Value) -> GhIssue {
        let mut v = json!({
            "id": "I_1", "number": 7, "title": "Fix it", "body": "Prose",
            "state": "OPEN", "stateReason": null,
            "createdAt": "2026-12-01T00:00:00Z", "updatedAt": "2026-12-02T00:00:00Z", "closedAt": null,
            "repository": {"id": "R_1", "name": "ci", "owner": {"login": "metor-io"},
                           "isPrivate": false, "isArchived": false},
            "author": {"__typename": "User", "login": "ann", "avatarUrl": "a", "id": "U_1"},
            "assignees": {"totalCount": 0, "nodes": []},
            "labels": {"totalCount": 1, "nodes": [{"id": "LA_1", "name": "bug", "color": "f00", "description": ""}]},
            "milestone": null, "issueType": {"name": "Bug"}, "parent": null,
            "subIssues": {"totalCount": 0, "nodes": []},
            "blockedBy": {"totalCount": 1, "nodes": [{"id": "I_9"}]},
            "comments": {"totalCount": 3},
            "projectItems": {"nodes": []}
        });
        for (k, val) in extra.as_object().unwrap() {
            v[k] = val.clone();
        }
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn issue_fields() {
        let body = "Prose\n\n<!-- circular\nversion = 1\n\n[[predecessors]]\nissue = \"metor-io/ci#3\"\nkind = \"ss\"\n-->\n";
        let i = issue(&gh_issue(json!({"body": body})), Vec::new());
        assert_eq!(i.prose, "Prose");
        assert!(matches!(i.meta, MetaState::Valid(_)), "{:?}", i.meta);
        assert_eq!(i.author.as_ref().map(UserId::as_str), Some("U_1"));
        assert_eq!(i.labels, [LabelId::from("LA_1".to_owned())]);
        assert_eq!(i.blocked_by, [IssueId::from("I_9".to_owned())]);
        assert_eq!(i.issue_type.as_deref(), Some("Bug"));
        assert_eq!(i.comment_count, 3);
        assert_eq!(i.state, IssueState::Open);
    }

    #[test]
    fn close_reasons() {
        let closed = |r: serde_json::Value| {
            issue(
                &gh_issue(json!({"state": "CLOSED", "stateReason": r})),
                Vec::new(),
            )
            .state
        };
        let c = |reason| IssueState::Closed { reason };
        assert_eq!(closed(json!("NOT_PLANNED")), c(CloseReason::NotPlanned));
        assert_eq!(closed(json!("DUPLICATE")), c(CloseReason::Duplicate));
        assert_eq!(closed(json!("COMPLETED")), c(CloseReason::Completed));
        assert_eq!(closed(json!(null)), c(CloseReason::Completed));
    }

    #[test]
    fn ghost_and_bot_authors() {
        let a = |typename: &str, login: &str, id: Option<&str>| GhActor {
            typename: typename.into(),
            login: login.into(),
            avatar_url: "a".into(),
            id: id.map(str::to_owned),
        };
        assert!(actor(&a("User", "ghost", Some("U_0"))).is_none());
        assert!(actor(&a("Mannequin", "old", None)).is_none());
        assert!(actor(&a("Bot", "dependabot", Some("BOT_1"))).unwrap().1.bot);
        assert!(!actor(&a("User", "ann", Some("U_1"))).unwrap().1.bot);
        let i = issue(&gh_issue(json!({"author": null})), Vec::new());
        assert_eq!(i.author, None);
    }

    #[test]
    fn repo_renames_collect_former_names() {
        let gh = |owner: &str, name: &str| GhRepo {
            id: "R_1".into(),
            name: name.into(),
            owner: circular_github::queries::Login {
                login: owner.into(),
            },
            is_private: false,
            is_archived: false,
        };
        let r1 = repo(&gh("o", "a"), None);
        assert!(r1.former_names.is_empty());
        let r2 = repo(&gh("o", "b"), Some(&r1));
        assert_eq!(r2.former_names, ["o/a"]);
        let r3 = repo(&gh("p", "b"), Some(&r2));
        assert_eq!(r3.former_names, ["o/b", "o/a"]);
        // Same name in another case is no rename; renaming back drops the current name.
        assert_eq!(repo(&gh("P", "B"), Some(&r3)).former_names, ["o/b", "o/a"]);
        assert_eq!(repo(&gh("o", "a"), Some(&r3)).former_names, ["p/b", "o/b"]);
    }

    fn workspace() -> Workspace {
        Workspace {
            name: "W".into(),
            slug: "metor".parse().unwrap(),
            former_slugs: Vec::new(),
            project: ProjectRef {
                id: "PVT_1".to_owned().into(),
                owner: "metor-io".into(),
                number: 1,
                title: "Old".into(),
            },
            installation_id: 1,
            mapping: FieldMapping {
                status: Some(FieldId::from("F_status".to_owned())),
                priority: Some(PriorityField {
                    field: FieldId::from("F_prio".to_owned()),
                    options: [(Priority::High, OptionId::from("p_hi".to_owned()))].into(),
                }),
                estimate: Some(FieldId::from("F_est".to_owned())),
                start: Some(FieldId::from("F_start".to_owned())),
                target: None,
                cycle: None,
            },
            statuses: vec![StatusOption {
                id: OptionId::from("s_doing".to_owned()),
                name: "Doing".into(),
                color: "BLUE".into(),
                category: StatusCategory::Unstarted,
            }],
            default_done: None,
            iterations: Vec::new(),
            estimate_scale: EstimateScale::default(),
            reviews: None,
            auto_add_repos: Vec::new(),
            access: Default::default(),
            issue_fields: Default::default(),
            docs: None,
        }
    }

    #[test]
    fn item_typed_fields() {
        let gh: GhItem = serde_json::from_value(json!({
            "id": "PVTI_1", "type": "ISSUE", "isArchived": false, "updatedAt": "2026-12-02T00:00:00Z",
            "project": {"id": "PVT_1"}, "content": {"__typename": "Issue", "id": "I_1"},
            "fieldValues": {"nodes": [
                {"__typename": "ProjectV2ItemFieldSingleSelectValue", "optionId": "s_doing", "field": {"id": "F_status"}},
                {"__typename": "ProjectV2ItemFieldSingleSelectValue", "optionId": "p_hi", "field": {"id": "F_prio"}},
                {"__typename": "ProjectV2ItemFieldNumberValue", "number": 3.0, "field": {"id": "F_est"}},
                // Wrong type for the start role: kept, but not typed.
                {"__typename": "ProjectV2ItemFieldTextValue", "text": "soon", "field": {"id": "F_start"}},
                {"__typename": "ProjectV2ItemFieldTextValue", "text": "note", "field": {"id": "F_other"}},
                {"__typename": "ProjectV2ItemFieldRepositoryValue"}
            ]}
        }))
        .unwrap();
        let ws_id = WorkspaceId::parse("ws_01JF0000000000000000000000").unwrap();
        let it = item(
            &gh,
            IssueId::from("I_1".to_owned()),
            (&ws_id, &workspace()),
            "V".into(),
        );
        assert_eq!(it.status.as_ref().map(OptionId::as_str), Some("s_doing"));
        assert_eq!(it.priority, Some(Priority::High));
        assert_eq!(it.estimate, Some(3.0));
        assert_eq!(it.start, None);
        assert_eq!(it.fields.len(), 5);
        assert_eq!(it.position, "V");
    }

    #[test]
    fn definition_refresh() {
        let gh: GhProject = serde_json::from_value(json!({
            "id": "PVT_1", "title": "Roadmap", "number": 1, "owner": {"login": "metor-io"},
            "fields": {"nodes": [
                {"__typename": "ProjectV2SingleSelectField", "id": "F_status", "name": "Status", "options": [
                    {"id": "s_doing", "name": "Doing", "color": "RED"},
                    {"id": "s_done", "name": "✅ Done", "color": "GREEN"},
                    {"id": "s_back", "name": "Backlog", "color": "GRAY"}
                ]},
                {"__typename": "ProjectV2Field", "id": "F_est", "name": "Estimate", "dataType": "NUMBER"}
            ]},
            "workflows": {"nodes": []}
        }))
        .unwrap();
        let mut stored = workspace();
        stored.default_done = Some(OptionId::from("s_gone".to_owned()));
        let ws = definition(&gh, &stored);
        assert_eq!(ws.project.title, "Roadmap");
        let cats: Vec<_> = ws
            .statuses
            .iter()
            .map(|s| (s.id.as_str(), s.category))
            .collect();
        assert_eq!(
            cats,
            [
                // Existing options keep their category; the color follows GitHub.
                ("s_doing", StatusCategory::Unstarted),
                ("s_done", StatusCategory::Done),
                ("s_back", StatusCategory::Backlog),
            ]
        );
        assert_eq!(ws.statuses[0].color, "RED");
        assert_eq!(ws.default_done, None);
        // Deleted fields are unmapped.
        assert_eq!(ws.mapping.priority, None);
        assert_eq!(ws.mapping.start, None);
        assert!(ws.mapping.estimate.is_some());
    }

    /// GitHub backs priority and start with issue fields: the definition records them, item
    /// values read through them, and writes go to the issue.
    #[test]
    fn issue_backed_fields() {
        let gh: GhProject = serde_json::from_value(json!({
            "id": "PVT_1", "title": "Roadmap", "number": 1, "owner": {"login": "metor-io"},
            "fields": {"nodes": [
                {"__typename": "ProjectV2SingleSelectField", "id": "F_status", "name": "Status",
                 "options": [{"id": "s_doing", "name": "Doing", "color": "RED"}], "issueField": null},
                {"__typename": "ProjectV2SingleSelectField", "id": "F_prio", "name": "Priority",
                 "options": [{"id": "p_hi", "name": "High", "color": "RED"}],
                 "issueField": {"id": "IFSS_prio", "options": [{"id": "IFO_hi", "name": "High"}]}},
                {"__typename": "ProjectV2Field", "id": "F_est", "name": "Estimate", "dataType": "NUMBER"},
                {"__typename": "ProjectV2Field", "id": "F_start", "name": "Start", "dataType": "DATE",
                 "issueField": {"id": "IFD_start"}}
            ]},
            "workflows": {"nodes": []}
        }))
        .unwrap();
        let ws = definition(&gh, &workspace());
        let prio = FieldId::from("F_prio".to_owned());
        let start = FieldId::from("F_start".to_owned());
        assert_eq!(ws.issue_fields.keys().collect::<Vec<_>>(), [&prio, &start]);
        assert_eq!(ws.issue_fields[&prio].id, "IFSS_prio");
        assert_eq!(ws.issue_fields[&prio].options[&OptionId::from("p_hi".to_owned())], "IFO_hi");

        let item_gh: GhItem = serde_json::from_value(json!({
            "id": "PVTI_1", "type": "ISSUE", "isArchived": false, "updatedAt": "2026-12-02T00:00:00Z",
            "project": {"id": "PVT_1"}, "content": {"__typename": "Issue", "id": "I_1"},
            "fieldValues": {"nodes": [
                {"__typename": "ProjectV2ItemIssueFieldValue", "field": {"id": "F_prio"},
                 "issueFieldValue": {"__typename": "IssueFieldSingleSelectValue", "optionId": "IFO_hi"}},
                {"__typename": "ProjectV2ItemIssueFieldValue", "field": {"id": "F_start"},
                 "issueFieldValue": {"__typename": "IssueFieldDateValue", "date": "2026-12-14"}}
            ]}
        }))
        .unwrap();
        let ws_id = WorkspaceId::parse("ws_01JF0000000000000000000000").unwrap();
        let it = item(&item_gh, IssueId::from("I_1".to_owned()), (&ws_id, &ws), "V".into());
        assert_eq!(it.priority, Some(Priority::High));
        assert_eq!(it.start, chrono::NaiveDate::from_ymd_opt(2026, 12, 14));

        use super::super::edit::field_mutation;
        use circular_github::mutation::{FieldInput, Mutation};
        let set = |f: &FieldId, v| field_mutation(&ws, "PVTI_1", "I_1", f, v);
        assert_eq!(
            set(&prio, Some(FieldInput::SingleSelect("p_hi".into()))),
            Mutation::SetIssueField {
                issue: "I_1".into(),
                field: "IFSS_prio".into(),
                value: Some(FieldInput::SingleSelect("IFO_hi".into())),
            }
        );
        assert_eq!(
            set(&start, None),
            Mutation::SetIssueField { issue: "I_1".into(), field: "IFD_start".into(), value: None }
        );
        assert!(matches!(
            set(&FieldId::from("F_status".to_owned()), Some(FieldInput::SingleSelect("s_doing".into()))),
            Mutation::SetField { .. }
        ));
    }

    #[test]
    fn category_guesses() {
        use StatusCategory::*;
        for (name, cat) in [
            ("Backlog", Backlog),
            ("📋 Todo", Unstarted),
            ("To Do", Unstarted),
            ("Ready", Unstarted),
            ("In Progress", Started),
            ("In review", Started),
            ("Done", Done),
            ("Completed", Done),
            ("Canceled", Canceled),
            ("Cancelled", Canceled),
            ("Won't do", Canceled),
            ("Duplicate", Canceled),
        ] {
            assert_eq!(guess_category(name), cat, "{name}");
        }
    }
}
