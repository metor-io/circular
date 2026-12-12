//! The live suite (plan 02 §8.2): every sync query against a real test Project, asserting only
//! on shape. Each test returns early unless these are set:
//!
//! - `CIRCULAR_LIVE_APP_ID`, `CIRCULAR_LIVE_KEY_PATH`: the test App
//! - `CIRCULAR_LIVE_INSTALLATION_ID`: its installation on the test org
//! - `CIRCULAR_LIVE_PROJECT_ID`: the test Project's node id
//!
//! `CIRCULAR_LIVE_TEAM`, optional, names a team in the test org as `org/slug` with at least one
//! member, for the team queries (plan 03 §8).
//!
//! `CIRCULAR_LIVE_BOARD_ORDER`, optional, lists the issue numbers of the Project's first items
//! as the board shows them (`3,1,2`), to check gap-fill 7: that `orderBy: POSITION` is the
//! board's manual order. The tests never write.
//!
//! Run with `cargo nextest run -E 'test(/^live_/)'`.

use chrono::{TimeDelta, Utc};
use circular_github::queries::*;
use circular_github::{AppCredentials, GitHub, Query};

struct Live {
    gh: GitHub,
    installation: u64,
    project: String,
}

impl Live {
    fn new() -> Option<Self> {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let app_id = var("CIRCULAR_LIVE_APP_ID")?;
        let key = var("CIRCULAR_LIVE_KEY_PATH")?;
        let installation = var("CIRCULAR_LIVE_INSTALLATION_ID")?;
        let project = var("CIRCULAR_LIVE_PROJECT_ID")?;
        let pem = std::fs::read(key).expect("read CIRCULAR_LIVE_KEY_PATH");
        let creds = AppCredentials::from_pem(app_id.parse().expect("app id"), &pem).expect("key");
        let gh = GitHub::new("https://api.github.com".parse().unwrap(), creds).expect("client");
        Some(Self {
            gh,
            installation: installation.parse().expect("installation id"),
            project,
        })
    }

    async fn node<Q, T>(&self, id: &str, typename: &str) -> Option<T>
    where
        Q: Query<Vars = ById, Data = NodeData<T>>,
        T: serde::de::DeserializeOwned,
    {
        let data = self
            .gh
            .graphql::<Q>(self.installation, &ById::new(id))
            .await
            .unwrap();
        data.into_node(typename).unwrap()
    }

    async fn items(&self) -> Vec<GhItem> {
        let p = self
            .node::<ProjectItemsQuery, _>(&self.project, "ProjectV2")
            .await
            .expect("project reachable");
        p.items.items().cloned().collect()
    }

    /// The first issue on the board, for the issue-shaped queries.
    async fn first_issue(&self) -> GhIssue {
        let items = self.items().await;
        let id = items
            .iter()
            .find_map(GhItem::issue)
            .expect("the test Project needs at least one issue")
            .to_owned();
        self.node::<IssueQuery, _>(&id, "Issue")
            .await
            .expect("issue")
    }
}

macro_rules! live {
    () => {
        match Live::new() {
            Some(l) => l,
            None => {
                eprintln!("live tests skipped: CIRCULAR_LIVE_* unset");
                return;
            }
        }
    };
}

#[tokio::test]
async fn live_project_definition_and_items() {
    let l = live!();
    let p = l
        .node::<ProjectDefinitionQuery, GhProject>(&l.project, "ProjectV2")
        .await
        .expect("definition");
    assert!(
        p.fields
            .items()
            .any(|f| matches!(f, GhField::SingleSelect { name, .. } if name == "Status"))
    );
    let items = l.items().await;
    let stubs = l
        .node::<ProjectItemIdsQuery, ProjectItems<GhItemStub>>(&l.project, "ProjectV2")
        .await
        .expect("ids");
    let ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
    let stub_ids: Vec<&str> = stubs.items.items().map(|i| i.id.as_str()).collect();
    assert_eq!(ids, stub_ids, "both item queries list the same order");
    if let Some(first) = items.first() {
        let one = l
            .node::<ProjectItemQuery, GhItem>(&first.id, "ProjectV2Item")
            .await
            .expect("item");
        assert_eq!(one.id, first.id);
    }
}

#[tokio::test]
async fn live_issue_queries() {
    let l = live!();
    let issue = l.first_issue().await;
    let vars = ByIds {
        ids: vec![issue.id.clone()],
    };
    let batch =
        l.gh.graphql::<IssuesQuery>(l.installation, &vars)
            .await
            .unwrap();
    assert_eq!(batch.nodes.len(), 1);
    let by_ref = ByRef {
        owner: issue.repository.owner.login.clone(),
        name: issue.repository.name.clone(),
        number: issue.number,
    };
    let found =
        l.gh.graphql::<IssueByRefQuery>(l.installation, &by_ref)
            .await
            .unwrap();
    assert_eq!(
        found.repository.and_then(|r| r.issue).map(|i| i.id),
        Some(issue.id.clone())
    );
    let id = issue.id.as_str();
    l.node::<IssueAssigneesPage, _>(id, "Issue")
        .await
        .expect("assignees page");
    l.node::<IssueLabelsPage, _>(id, "Issue")
        .await
        .expect("labels page");
    l.node::<IssueSubIssuesPage, _>(id, "Issue")
        .await
        .expect("sub-issues page");
    l.node::<IssueBlockedByPage, _>(id, "Issue")
        .await
        .expect("blocked-by page");
    let comments = l
        .node::<IssueCommentsQuery, IssueComments>(id, "Issue")
        .await
        .expect("comments");
    if let Some(c) = comments.comments.items().next() {
        let one = l
            .node::<CommentQuery, GhComment>(&c.id, "IssueComment")
            .await
            .expect("comment");
        assert_eq!(one.issue.id, issue.id);
    }
    // A missing node reads as None, not an error.
    let gone = l
        .node::<IssueQuery, GhIssue>("I_kwDOAAAAAAAAAAAA", "Issue")
        .await;
    assert!(gone.is_none());
}

#[tokio::test]
async fn live_repo_queries() {
    let l = live!();
    let issue = l.first_issue().await;
    let repo = l
        .node::<RepoQuery, GhRepo>(&issue.repository.id, "Repository")
        .await
        .expect("repo");
    assert_eq!(repo.name, issue.repository.name);
    let vars = IssuesSince {
        id: repo.id.clone(),
        since: Utc::now() - TimeDelta::days(3650),
        after: None,
    };
    let data =
        l.gh.graphql::<RepoIssuesSinceQuery>(l.installation, &vars)
            .await
            .unwrap();
    let page = data.into_node("Repository").unwrap().expect("repo");
    let stamps: Vec<_> = page.issues.items().map(|i| i.updated_at).collect();
    assert!(
        stamps.windows(2).all(|w| w[0] <= w[1]),
        "oldest update first"
    );
}

/// Gap-fill 7: `items(orderBy: POSITION)` is the board's manual order.
#[tokio::test]
async fn live_position_order_matches_board() {
    let l = live!();
    let items = l.items().await;
    let mut numbers = Vec::new();
    for item in &items {
        if let Some(id) = item.issue() {
            let issue = l
                .node::<IssueQuery, GhIssue>(id, "Issue")
                .await
                .expect("issue");
            numbers.push(issue.number);
        }
    }
    eprintln!("POSITION order of issue numbers: {numbers:?}");
    let Some(expected) = std::env::var("CIRCULAR_LIVE_BOARD_ORDER")
        .ok()
        .filter(|v| !v.is_empty())
    else {
        eprintln!(
            "CIRCULAR_LIVE_BOARD_ORDER unset; compare the order above with the board by hand"
        );
        return;
    };
    let expected: Vec<u64> = expected
        .split(',')
        .map(|n| n.trim().parse().expect("issue number"))
        .collect();
    assert_eq!(numbers[..expected.len().min(numbers.len())], expected[..]);
}

#[tokio::test]
async fn live_team() {
    let l = live!();
    let Some(team) = std::env::var("CIRCULAR_LIVE_TEAM")
        .ok()
        .filter(|v| !v.is_empty())
    else {
        eprintln!("skipping: CIRCULAR_LIVE_TEAM not set");
        return;
    };
    let (org, slug) = team
        .split_once('/')
        .expect("CIRCULAR_LIVE_TEAM is org/slug");
    let vars = OrgTeam {
        org: org.into(),
        slug: slug.into(),
    };
    let found =
        l.gh.graphql::<TeamBySlugQuery>(l.installation, &vars)
            .await
            .unwrap()
            .organization
            .and_then(|o| o.team)
            .expect("team found");
    let t = l
        .node::<TeamQuery, _>(&found.id, "Team")
        .await
        .expect("team by id");
    assert_eq!(t.slug, found.slug);
    let member = t
        .members
        .items()
        .next()
        .expect("the team needs a member")
        .clone();
    assert!(
        l.gh.team_member(l.installation, org, slug, &member.login)
            .await
            .unwrap()
    );
    let u =
        l.gh.user(l.installation, &member.login)
            .await
            .unwrap()
            .expect("user");
    assert_eq!(u.id, member.id);
    assert!(
        !l.gh
            .team_member(l.installation, org, slug, "ghost")
            .await
            .unwrap()
    );
}
