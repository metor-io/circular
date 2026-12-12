//! The live write suite (plan 05 §10): the mutations against a real test org, checking the
//! input names and per-alias errors the fake can only assume. Needs everything the read suite
//! (`live.rs`) needs, plus:
//!
//! - `CIRCULAR_LIVE_USER_TOKEN`: a user's token (`ghu_…` from the App's sign-in, or a token
//!   with issue and Project write access) for user-authored writes
//! - `CIRCULAR_LIVE_REPO_ID`: the node id of a repository in the test org to write issues in
//!
//! **It writes.** Each run creates two issues, adds them to the test Project, edits and
//! comments on them, and closes both as not planned. GitHub's API can't delete them.
//!
//! Run with `cargo nextest run -E 'test(/^live_/)'`.

use circular_github::queries::*;
use circular_github::{
    AppCredentials, FieldInput, GitHub, Mutation, MutationError, Secret, Writer,
};

struct Live {
    gh: GitHub,
    installation: u64,
    project: String,
    repo: String,
    user: Secret,
}

impl Live {
    fn new() -> Option<Self> {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let app_id = var("CIRCULAR_LIVE_APP_ID")?;
        let key = var("CIRCULAR_LIVE_KEY_PATH")?;
        let installation = var("CIRCULAR_LIVE_INSTALLATION_ID")?;
        let project = var("CIRCULAR_LIVE_PROJECT_ID")?;
        let user = var("CIRCULAR_LIVE_USER_TOKEN")?;
        let repo = var("CIRCULAR_LIVE_REPO_ID")?;
        let pem = std::fs::read(key).expect("read CIRCULAR_LIVE_KEY_PATH");
        let creds = AppCredentials::from_pem(app_id.parse().expect("app id"), &pem).expect("key");
        let gh = GitHub::new("https://api.github.com".parse().unwrap(), creds).expect("client");
        Some(Self {
            gh,
            installation: installation.parse().expect("installation id"),
            project,
            repo,
            user: Secret::new(user),
        })
    }

    fn as_user(&self) -> Writer<'_> {
        Writer::User(&self.user)
    }

    fn as_app(&self) -> Writer<'_> {
        Writer::Installation(self.installation)
    }

    /// Sends one mutation and returns what it created.
    async fn one(&self, writer: Writer<'_>, m: Mutation) -> Option<String> {
        let label = format!("{m:?}");
        let mut r = self.gh.mutate(writer, &[m]).await.expect("request");
        r.pop()
            .expect("one result")
            .unwrap_or_else(|e| panic!("{label}: {e:?}"))
    }

    async fn issue(&self, id: &str) -> GhIssue {
        self.gh
            .graphql::<IssueQuery>(self.installation, &ById::new(id))
            .await
            .unwrap()
            .into_node("Issue")
            .unwrap()
            .expect("issue")
    }

    async fn item(&self, id: &str) -> GhItem {
        self.gh
            .graphql::<ProjectItemQuery>(self.installation, &ById::new(id))
            .await
            .unwrap()
            .into_node("ProjectV2Item")
            .unwrap()
            .expect("item")
    }

    /// The Status field and its options.
    async fn status(&self) -> (String, Vec<GhOption>) {
        let p: GhProject = self
            .gh
            .graphql::<ProjectDefinitionQuery>(self.installation, &ById::new(&self.project))
            .await
            .unwrap()
            .into_node("ProjectV2")
            .unwrap()
            .expect("project");
        p.fields
            .items()
            .find_map(|f| match f {
                GhField::SingleSelect { id, name, options, .. } if name == "Status" => {
                    Some((id.clone(), options.clone()))
                }
                _ => None,
            })
            .expect("the test Project has a Status field")
    }
}

macro_rules! live {
    () => {
        match Live::new() {
            Some(l) => l,
            None => {
                eprintln!("live write tests skipped: CIRCULAR_LIVE_* unset");
                return;
            }
        }
    };
}

fn selected(item: &GhItem, field: &str) -> Option<String> {
    item.field_values.items().find_map(|v| match v {
        GhFieldValue::SingleSelect { option_id, field: f } if f.id.as_deref() == Some(field) => {
            option_id.clone()
        }
        _ => None,
    })
}

#[tokio::test]
async fn live_writes() {
    let l = live!();
    let stamp = chrono::Utc::now().format("%Y-%m-%d %H:%M:%S");

    // Create as the user, add to the Project as the App.
    let create = |title: String| Mutation::CreateIssue {
        repo: l.repo.clone(),
        title,
        body: "Written by Circular's live suite.".into(),
        assignees: Vec::new(),
        labels: Vec::new(),
        milestone: None,
        parent: None,
    };
    let a = l
        .one(l.as_user(), create(format!("Live A {stamp}")))
        .await
        .expect("issue id");
    let b = l
        .one(l.as_user(), create(format!("Live B {stamp}")))
        .await
        .expect("issue id");
    let add = |content: &str| Mutation::AddItem {
        project: l.project.clone(),
        content: content.to_owned(),
    };
    let item_a = l.one(l.as_app(), add(&a)).await.expect("item id");
    let item_b = l.one(l.as_app(), add(&b)).await.expect("item id");

    // An inline edit: issue fields, relations, a status and a move, in one aliased request.
    let (field, options) = l.status().await;
    let option = options.last().expect("a status option").id.clone();
    let batch = vec![
        Mutation::UpdateIssue {
            id: a.clone(),
            title: Some(format!("Live A {stamp}, edited")),
            body: Some("Edited.\n\n<!-- circular\nversion = 1\n-->\n".into()),
            assignees: None,
            labels: None,
            milestone: Some(None),
        },
        Mutation::AddSubIssue {
            parent: a.clone(),
            child: b.clone(),
        },
        Mutation::AddBlockedBy {
            issue: a.clone(),
            blocker: b.clone(),
        },
        Mutation::SetField {
            project: l.project.clone(),
            item: item_a.clone(),
            field: field.clone(),
            value: FieldInput::SingleSelect(option.clone()),
        },
        Mutation::MoveItem {
            project: l.project.clone(),
            item: item_b.clone(),
            after: Some(item_a.clone()),
        },
    ];
    let results = l.gh.mutate(l.as_user(), &batch).await.expect("request");
    for (m, r) in batch.iter().zip(&results) {
        assert!(r.is_ok(), "{m:?}: {r:?}");
    }
    let issue = l.issue(&a).await;
    assert!(issue.title.ends_with(", edited"));
    assert!(issue.body.starts_with("Edited."));
    assert!(issue.sub_issues.items().any(|n| n.id == b));
    assert!(issue.blocked_by.items().any(|n| n.id == b));
    assert_eq!(selected(&l.item(&item_a).await, &field), Some(option));

    // Undo the relations and the status.
    let undo = vec![
        Mutation::RemoveSubIssue {
            parent: a.clone(),
            child: b.clone(),
        },
        Mutation::RemoveBlockedBy {
            issue: a.clone(),
            blocker: b.clone(),
        },
        Mutation::ClearField {
            project: l.project.clone(),
            item: item_a.clone(),
            field: field.clone(),
        },
    ];
    for r in l.gh.mutate(l.as_user(), &undo).await.expect("request") {
        r.expect("undo");
    }
    assert_eq!(selected(&l.item(&item_a).await, &field), None);

    // One bad mutation fails alone, reported under its own alias.
    let mixed = vec![
        Mutation::UpdateIssue {
            id: "I_kwDOAAAAAAAAAAAA".into(),
            title: Some("nope".into()),
            body: None,
            assignees: None,
            labels: None,
            milestone: None,
        },
        Mutation::UpdateIssue {
            id: b.clone(),
            title: Some(format!("Live B {stamp}, edited")),
            body: None,
            assignees: None,
            labels: None,
            milestone: None,
        },
    ];
    let r = l.gh.mutate(l.as_user(), &mixed).await.expect("request");
    let err: &MutationError = r[0].as_ref().expect_err("a missing issue fails");
    eprintln!("missing-node error: {err:?}");
    assert!(r[1].is_ok(), "{:?}", r[1]);

    // Comments: add, edit, delete.
    let comment = l
        .one(
            l.as_user(),
            Mutation::AddComment {
                subject: a.clone(),
                body: "A live comment.".into(),
            },
        )
        .await
        .expect("comment id");
    l.one(
        l.as_user(),
        Mutation::UpdateComment {
            id: comment.clone(),
            body: "A live comment, edited.".into(),
        },
    )
    .await;
    l.one(l.as_user(), Mutation::DeleteComment { id: comment }).await;

    // Close both, as the App, the way status sync does.
    for id in [&a, &b] {
        l.one(
            l.as_app(),
            Mutation::CloseIssue {
                id: id.clone(),
                reason: "NOT_PLANNED",
            },
        )
        .await;
    }
    let closed = l.issue(&a).await;
    assert_eq!(closed.state_reason.as_deref(), Some("NOT_PLANNED"));
}
